//! Where a take and the song part ways. While the output is gone (its device failed, or its
//! settings changed) nothing renders, so the song stands still, but the input is a stream of its
//! own and goes on filling the take: what it captured meanwhile belongs nowhere in the song. The
//! two callbacks note here how far each is, and what is to be left out of the take comes of it
//! ([`SongClock::end`]).
//!
//! Where the song stopped in the take, and for how long, is measured by time, not by the frames
//! counted so far, which come a buffer at a time and the input's buffers may be longer than the
//! output's. What ties the two is the input's lag: how far the frames of the take are behind the
//! clock, which stays the same for as long as the input runs ([`SongClock::capture`]). What follows
//! is back in place to within the jitter of the callbacks. That holds for an input that ran on. One
//! that stood still as well (both streams of one device, a sound server that went) captured less than
//! the time that passed, and the time would cut into what came after: its lag has grown, and then no
//! more is cut than it had captured by the time the output was back. Nor does one that captured its
//! first frame only during the pause, or after it, lose more than it captured in it.
//!
//! An output still gone as the take ends costs the take nothing: nothing follows that has to be in
//! place.

use std::ops::Range;
use std::sync::atomic::{
    AtomicI64, AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How many of the input's blocks, before a pause and after it, tell its lag, which is the least of
/// theirs: one block may come late, and those after it catch up.
const WATCHED: u32 = 8;

/// No lag known: nothing is captured yet.
const UNKNOWN: i64 = i64::MAX;

/// The most an input's lag grows over a pause (microseconds) while it still counts as having run on:
/// the jitter of its callbacks (and no more than half a block of its own), and over a long pause
/// this part of it, for a device whose clock is not quite the computer's.
const JITTER: u64 = 5000;
const DRIFT: u64 = 5000;

/// What the callbacks tell, in the order it happened.
enum Note {
    Pause(Pause),
    /// The input's lag, after the pause told before it.
    Lag(i64),
}

/// The song stood still. Times in microseconds, on the clock.
struct Pause {
    /// When it stopped, and when it went on; and the frames captured by then.
    from: u64,
    to: u64,
    captured: u64,
    /// The input's lag before it stopped.
    lag: i64,
}

impl Pause {
    /// The frames of the take (at `rate`, in blocks of `input_block`) captured during the pause.
    /// `before` is the input's lag before it, and `after` the one after it, if it came back at all.
    fn cut(&self, before: i64, after: Option<i64>, rate: u32, input_block: u64) -> Range<u64> {
        let frames = |time: u64| (time as f64 * f64::from(rate) / 1e6).round() as u64;
        // The frames captured by a time, those of a block that is still to be handed over too.
        let by = |time: u64, lag: i64| frames(u64::try_from(signed(time).saturating_sub(lag)).unwrap_or(0));
        // An input that captured nothing until some time into the pause (its lag is when that was) lost
        // only what came from there on, and nothing if that was after it.
        let start = self.from.max(u64::try_from(before).unwrap_or(0));
        let (from, time) = (by(start, before), self.to.saturating_sub(start));
        let half_block = (input_block as f64 * 5e5 / f64::from(rate.max(1))) as u64;
        let slack = JITTER.min(half_block).saturating_add(time / DRIFT);
        let ran_on = after.is_some_and(|after| after.saturating_sub(before) <= signed(slack));
        let most = if ran_on {
            u64::MAX
        } else {
            // (An input that came back only after the output had captured no more than it had handed over.)
            after.map_or(0, |after| by(self.to, after)).max(self.captured).saturating_sub(from)
        };
        from..from.saturating_add(frames(time).min(most))
    }
}

/// Atomics and a channel: neither callback waits.
pub struct SongClock {
    epoch: Instant,
    /// The input's: frames of the take captured so far, and in its latest block; the lags
    /// (microseconds) of the take's first block and of the latest ones, and how many more blocks
    /// tell theirs.
    captured: AtomicU64,
    input_block: AtomicU64,
    first_lag: AtomicI64,
    lags: [AtomicI64; WATCHED as usize],
    watched: AtomicU32,
    /// The output's latest block: the input's lag as it began, and when it ends.
    at_lag: AtomicI64,
    until: AtomicU64,
    tell: Sender<Note>,
    /// Read only where a take begins and ends, off the callbacks.
    told: Mutex<Receiver<Note>>,
}

impl Default for SongClock {
    fn default() -> Self {
        let (tell, told) = mpsc::channel();
        let zero = AtomicU64::default;
        SongClock {
            epoch: Instant::now(),
            captured: zero(),
            input_block: zero(),
            first_lag: AtomicI64::new(UNKNOWN),
            lags: std::array::from_fn(|_| AtomicI64::new(UNKNOWN)),
            watched: AtomicU32::default(),
            at_lag: AtomicI64::new(UNKNOWN),
            until: zero(),
            tell,
            told: Mutex::new(told),
        }
    }
}

impl SongClock {
    /// The time now, as the others take it.
    pub fn now(&self) -> Duration {
        self.epoch.elapsed()
    }

    /// The input's callback: the take grew by `frames`, at `rate`.
    pub fn capture(&self, now: Duration, frames: usize, rate: f64) {
        self.input_block.store(frames as u64, Relaxed);
        let captured = self.captured.fetch_add(frames as u64, Relaxed).saturating_add(frames as u64);
        let lag = signed(micros(now)).saturating_sub((captured as f64 * 1e6 / rate.max(1.0)) as i64);
        let _ = self.first_lag.compare_exchange(UNKNOWN, lag, Relaxed, Relaxed);
        let left = self.watched.load(Acquire);
        // The input may have stood still over a pause: the lags before it say nothing of the next one.
        let afresh = left == WATCHED;
        if afresh {
            self.lags.iter().for_each(|slot| slot.store(UNKNOWN, Relaxed));
        }
        // The latest first, each of the others one further on.
        self.lags.iter().fold(lag, |lag, slot| slot.swap(lag, Relaxed));
        // (The receiver is in `self`: it is there.)
        if left != 0 {
            // (Where the output has just set it anew, that stands.)
            let _ = self.watched.compare_exchange(left, left - 1, Relaxed, Relaxed);
            let _ = self.tell.send(Note::Lag(lag));
        }
    }

    /// The output's callback: the song moves on by a block of `secs` seconds. `first`: the first
    /// that this stream renders, so the song stood still since the last one of the stream before.
    pub fn render(&self, now: Duration, secs: f64, first: bool) {
        let (now, captured) = (micros(now), self.captured.load(Relaxed));
        if first {
            let _ = self.tell.send(Note::Pause(Pause { from: self.until.load(Relaxed), to: now, captured, lag: self.at_lag.load(Relaxed) }));
            // (After the pause is told, so the lags that are told next are the ones after it.)
            self.watched.store(WATCHED, Release);
        }
        self.at_lag.store(self.lags.iter().map(|lag| lag.load(Relaxed)).min().unwrap_or(UNKNOWN), Relaxed);
        self.until.store(now.saturating_add((secs * 1e6) as u64), Relaxed);
    }

    /// A take begins, with no frame captured yet.
    pub fn begin(&self, now: Duration) {
        self.watched.store(0, Relaxed);
        self.told.lock().unwrap_or_else(PoisonError::into_inner).try_iter().for_each(drop);
        self.captured.store(0, Relaxed);
        self.lags.iter().chain([&self.first_lag, &self.at_lag]).for_each(|lag| lag.store(UNKNOWN, Relaxed));
        self.until.store(micros(now), Relaxed);
    }

    /// The take ends: the frames of it, at the input's `rate`, captured while the song stood still.
    pub fn end(&self, rate: u32) -> Vec<Range<u64>> {
        let mut pauses: Vec<(Pause, Option<i64>)> = Vec::new();
        for note in self.told.lock().unwrap_or_else(PoisonError::into_inner).try_iter() {
            match note {
                Note::Pause(pause) => pauses.push((pause, None)),
                Note::Lag(lag) => {
                    if let Some((_, least)) = pauses.last_mut() {
                        *least = Some(least.map_or(lag, |least| least.min(lag)));
                    }
                }
            }
        }
        let (block, first) = (self.input_block.load(Relaxed), self.first_lag.load(Relaxed));
        // (A song that stopped before the take's first block was handed over: that block tells the lag,
        // or those after the pause if it came late.)
        let before = |pause: &Pause, after: Option<i64>| if pause.lag == UNKNOWN { first.min(after.unwrap_or(first)) } else { pause.lag };
        pauses.into_iter().map(|(pause, after)| pause.cut(before(&pause, after), after, rate, block)).filter(|range| !range.is_empty()).collect()
    }
}

fn signed(time: u64) -> i64 {
    i64::try_from(time).unwrap_or(i64::MAX)
}

fn micros(time: Duration) -> u64 {
    u64::try_from(time.as_micros()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 10 ms blocks on both sides, the input at 48 kHz.
    const BLOCK: u64 = 480;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// Both streams run from `from` to `to` (ms), the output's first block being its stream's first.
    fn both(clock: &SongClock, from: u64, to: u64) {
        for at in (from..to).step_by(10) {
            clock.render(ms(at), 0.01, at == from);
            capture(clock, at);
        }
    }

    /// The input hands over the block it captured in the 10 ms up to `at`: a take that begins as it
    /// does so has that block before the song, and all that follows one block further on.
    fn capture(clock: &SongClock, at: u64) {
        clock.capture(ms(at), BLOCK as usize, 48000.0);
    }

    /// The input alone runs for `blocks` blocks from `from` (ms).
    fn input_alone(clock: &SongClock, from: u64, blocks: u64) {
        (0..blocks).for_each(|n| capture(clock, from + n * 10));
    }

    #[test]
    fn what_the_input_captured_while_the_output_was_gone_is_left_out() {
        let clock = SongClock::default();
        // An outage before the take is not the take's.
        both(&clock, 0, 100);
        both(&clock, 900, 1000);
        clock.begin(ms(1000));
        both(&clock, 1000, 2000);
        assert!(clock.end(48000).iter().all(|gap| gap.start == 0), "no outage, nothing cut from the middle");

        clock.begin(ms(3000));
        (0..100).for_each(|n| {
            clock.render(ms(3000 + n * 10), 0.01, false);
            capture(&clock, 3000 + n * 10);
        });
        input_alone(&clock, 4000, 200);
        both(&clock, 6000, 7000);
        // The output fails again and is still gone as the take ends: what was played on is kept.
        input_alone(&clock, 7000, 50);
        let cut = clock.end(48000);
        assert!(cut.len() == 1 && cut[0] == (101 * BLOCK..301 * BLOCK), "{cut:?}");
    }

    #[test]
    fn a_take_begun_with_no_output_starts_with_the_song_and_a_dead_input_loses_nothing() {
        let clock = SongClock::default();
        clock.begin(ms(1000));
        input_alone(&clock, 1000, 50);
        both(&clock, 1500, 2000);
        assert_eq!(clock.end(48000).first(), Some(&(BLOCK..51 * BLOCK)));

        // The input stopped with the output, and only the output came back.
        clock.begin(ms(3000));
        clock.render(ms(3000), 0.01, false);
        capture(&clock, 3000);
        clock.render(ms(5000), 0.01, true);
        let cut: u64 = clock.end(48000).iter().map(|gap| gap.end - gap.start).sum();
        assert!(cut <= BLOCK, "{cut} frames cut that were never captured");
    }

    #[test]
    fn nothing_captured_after_the_output_is_back_is_cut() {
        // Both streams stood still, for long or not, and the output is back first.
        for pause in [20, 2000] {
            let clock = SongClock::default();
            clock.begin(ms(0));
            (0..100).for_each(|n| {
                clock.render(ms(n * 10), 0.01, false);
                capture(&clock, n * 10);
            });
            both(&clock, 1000 + pause, 2000 + pause);
            assert_eq!(clock.end(48000), [], "a pause of {pause} ms");
        }

        // The input came back half a second before the output: that much of it, no more.
        let clock = SongClock::default();
        clock.begin(ms(0));
        (0..100).for_each(|n| {
            clock.render(ms(n * 10), 0.01, false);
            capture(&clock, n * 10);
        });
        input_alone(&clock, 2500, 50);
        both(&clock, 3000, 4000);
        let cut = clock.end(48000);
        assert!(cut.len() == 1 && cut[0] == (101 * BLOCK..151 * BLOCK), "{cut:?}");
    }

    #[test]
    fn a_late_block_does_not_pass_for_an_input_that_stood_still() {
        let clock = SongClock::default();
        clock.begin(ms(0));
        (0..100).for_each(|n| {
            clock.render(ms(n * 10), 0.01, false);
            capture(&clock, n * 10);
        });
        // Blocks a little out of step with the song's, as two devices' are: the pause ends inside one.
        input_alone(&clock, 1000, 50);
        clock.render(ms(1504), 0.01, true);
        // The first after it comes 8 ms late, the next on time.
        capture(&clock, 1508);
        capture(&clock, 1510);
        let cut = clock.end(48000);
        assert!(cut.len() == 1 && cut[0] == (101 * BLOCK..101 * BLOCK + 504 * 48), "{cut:?}");
    }

    /// Both streams run for a second and stand still until `back` (ms), the output in blocks of
    /// `output` ms and the input in blocks of `input` ms, the first of them captured by `input_back`.
    /// A block is handed over once captured, `late` ms late for the last one before the pause.
    fn unequal(output: u64, input: u64, late: u64, back: u64, input_back: u64) -> Vec<Range<u64>> {
        let clock = SongClock::default();
        clock.begin(ms(0));
        // (What falls at one time: the input first, or the output.)
        let mut calls: Vec<(u64, bool, bool)> = Vec::new();
        calls.extend((0..1000).step_by(output as usize).map(|at| (at, false, false)));
        calls.extend((input..=1000).step_by(input as usize).map(|at| (if at + input > 1000 { at + late } else { at }, true, false)));
        calls.extend((back..back + 1000).step_by(output as usize).map(|at| (at, false, at == back)));
        calls.extend((input_back + input..back + 1000).step_by(input as usize).map(|at| (at, true, false)));
        calls.sort();
        for (at, is_input, first) in calls {
            if is_input {
                clock.capture(ms(at), (input * 48) as usize, 48000.0);
            } else {
                clock.render(ms(at), output as f64 / 1000.0, first);
            }
        }
        clock.end(48000)
    }

    #[test]
    fn blocks_of_unequal_lengths_cut_nothing_the_song_played_to() {
        let one = |cut: Range<u64>| vec![cut];
        for (output, input) in [(10, 40), (40, 10), (10, 10), (20, 50), (50, 20)] {
            for late in [0, 8] {
                let blocks = format!("output {output} ms, input {input} ms, the last block {late} ms late");
                assert_eq!(unequal(output, input, late, 3000, 3000), [], "{blocks}: both stood still");
                assert_eq!(unequal(output, input, late, 3000, 3500), [], "{blocks}: the input is back last");
                assert_eq!(unequal(output, input, late, 3000, 1000), one(48000..3 * 48000), "{blocks}: the input ran on");
                // Back 505 ms before the output: that is cut, the part of a block not handed over yet too.
                assert_eq!(unequal(output, input, late, 3000, 2495), one(48000..48000 + 505 * 48), "{blocks}: the input is back first");
            }
        }
    }

    /// A take begins with the output gone until 2 s, and the input (blocks of `input` ms, the first
    /// `late` ms late) captures from `input_back` (ms) on.
    fn nothing_before(output: u64, input: u64, late: u64, input_back: u64) -> Vec<Range<u64>> {
        let clock = SongClock::default();
        clock.begin(ms(0));
        let mut calls: Vec<(u64, bool)> = (2000..4000).step_by(output as usize).map(|at| (at, false)).collect();
        let first = input_back + input;
        calls.extend((first..4000).step_by(input as usize).map(|at| (if at == first { at + late } else { at }, true)));
        calls.sort();
        for (at, is_input) in calls {
            if is_input {
                clock.capture(ms(at), (input * 48) as usize, 48000.0);
            } else {
                clock.render(ms(at), output as f64 / 1000.0, at == 2000);
            }
        }
        clock.end(48000)
    }

    #[test]
    fn an_input_first_heard_after_the_song_stopped_loses_only_what_it_captured_before_the_song_was_back() {
        for (output, input) in [(10, 40), (40, 10), (10, 10), (20, 50), (50, 20)] {
            for late in [0, 8] {
                // Back with the output or after it, shortly before it, a second before it, and there all along.
                for (input_back, cut) in [(2000, 0), (2500, 0), (1995, 5), (1000, 1000), (0, 2000)] {
                    let cuts = nothing_before(output, input, late, input_back);
                    let expected: Vec<_> = Some(0..cut * 48).into_iter().filter(|cut| !cut.is_empty()).collect();
                    assert_eq!(cuts, expected, "output {output} ms, input {input} ms from {input_back} ms, the first block {late} ms late");
                }
            }
        }
    }

    #[test]
    fn an_input_first_heard_in_a_second_outage_is_cut_for_that_one_only() {
        let clock = SongClock::default();
        clock.begin(ms(0));
        // The song plays from 1 s to 1.1 s with no input yet, which is back at 2 s, and the output at 3 s.
        (0..10).for_each(|n| clock.render(ms(1000 + n * 10), 0.01, n == 0));
        input_alone(&clock, 2010, 99);
        both(&clock, 3000, 4000);
        let cut = clock.end(48000);
        assert!(cut.len() == 1 && cut[0] == (0..48000), "{cut:?}");
    }
}
