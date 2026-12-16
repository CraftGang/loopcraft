//! Where a take and the song part ways. While the output is gone (its device failed, or its
//! settings changed) nothing renders, so the song stands still, but the input is a stream of its
//! own and goes on filling the take: what it captured meanwhile belongs nowhere in the song. The
//! two callbacks note here how far each is, and what is to be left out of the take comes of it
//! ([`SongClock::end`]).
//!
//! How long the song stood still is measured by time, not by the input's frames, which come a
//! buffer at a time: what follows is back in place to within the jitter of the callbacks. That holds
//! for an input that ran on. One that stood still as well (both streams of one device, a sound
//! server that went) captured less than the time that passed, and the time would cut into what came
//! after: then no more is cut than was captured by the time the output was back. Which it was shows
//! in the input's lag: how far the frames of the take are behind the clock, which stays the same
//! for as long as the input runs ([`SongClock::capture`]).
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

/// How many of the input's blocks after a pause tell their lag: one block may come late, and those
/// after it catch up.
const WATCHED: u32 = 8;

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

/// The song stood still. Times in microseconds.
struct Pause {
    /// Frames captured as the block before it began, and how long that block is.
    at: u64,
    block: u64,
    /// From the end of that block, how long; and the frames captured by then.
    time: u64,
    captured: u64,
    /// The input's lag as that block began.
    lag: i64,
}

impl Pause {
    /// The frames of the take (at `rate`, in blocks of `input_block`) captured during the pause,
    /// after which the input's lag was `lag`, if it came back at all.
    fn cut(&self, lag: Option<i64>, rate: u32, input_block: u64) -> Range<u64> {
        let frames = |time: u64| (time as f64 * f64::from(rate) / 1e6).round() as u64;
        let from = self.at.saturating_add(frames(self.block));
        let half_block = (input_block as f64 * 5e5 / f64::from(rate.max(1))) as u64;
        let slack = JITTER.min(half_block).saturating_add(self.time / DRIFT);
        let ran_on = lag.is_some_and(|lag| lag.saturating_sub(self.lag) <= i64::try_from(slack).unwrap_or(i64::MAX));
        let most = if ran_on { u64::MAX } else { self.captured.saturating_sub(from) };
        from..from.saturating_add(frames(self.time).min(most))
    }
}

/// Atomics and a channel: neither callback waits.
pub struct SongClock {
    epoch: Instant,
    /// The input's: frames of the take captured so far, and in its latest block; its lag
    /// (microseconds), and how many more blocks tell theirs.
    captured: AtomicU64,
    input_block: AtomicU64,
    lag: AtomicI64,
    watched: AtomicU32,
    /// The output's latest block: frames captured and the input's lag as it began, how long it is,
    /// and when it ends.
    at: AtomicU64,
    at_lag: AtomicI64,
    block: AtomicU64,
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
            lag: AtomicI64::default(),
            watched: AtomicU32::default(),
            at: zero(),
            at_lag: AtomicI64::default(),
            block: zero(),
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
        self.lag.store(lag, Relaxed);
        // (The receiver is in `self`: it is there.)
        let left = self.watched.load(Acquire);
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
            let _ = self.tell.send(Note::Pause(Pause {
                at: self.at.load(Relaxed),
                block: self.block.load(Relaxed),
                time: now.saturating_sub(self.until.load(Relaxed)),
                captured,
                lag: self.at_lag.load(Relaxed),
            }));
            // (After the pause is told, so the lags that are told next are the ones after it.)
            self.watched.store(WATCHED, Release);
        }
        let block = (secs * 1e6) as u64;
        self.at.store(captured, Relaxed);
        self.at_lag.store(self.lag.load(Relaxed), Relaxed);
        self.block.store(block, Relaxed);
        self.until.store(now.saturating_add(block), Relaxed);
    }

    /// A take begins, with no frame captured yet.
    pub fn begin(&self, now: Duration) {
        self.watched.store(0, Relaxed);
        self.told.lock().unwrap_or_else(PoisonError::into_inner).try_iter().for_each(drop);
        for count in [&self.captured, &self.at, &self.block] {
            count.store(0, Relaxed);
        }
        [&self.lag, &self.at_lag].into_iter().for_each(|lag| lag.store(signed(micros(now)), Relaxed));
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
        let block = self.input_block.load(Relaxed);
        pauses.into_iter().map(|(pause, lag)| pause.cut(lag, rate, block)).filter(|range| !range.is_empty()).collect()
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
        assert!(cut.len() == 1 && cut[0] == (100 * BLOCK..300 * BLOCK), "{cut:?}");
    }

    #[test]
    fn a_take_begun_with_no_output_starts_with_the_song_and_a_dead_input_loses_nothing() {
        let clock = SongClock::default();
        clock.begin(ms(1000));
        input_alone(&clock, 1000, 50);
        both(&clock, 1500, 2000);
        assert_eq!(clock.end(48000).first(), Some(&(0..50 * BLOCK)));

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
        assert!(cut.len() == 1 && cut[0] == (100 * BLOCK..150 * BLOCK), "{cut:?}");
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
        assert!(cut.len() == 1 && cut[0] == (100 * BLOCK..100 * BLOCK + 504 * 48), "{cut:?}");
    }
}
