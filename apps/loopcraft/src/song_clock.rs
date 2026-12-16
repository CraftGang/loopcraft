//! Where a take and the song part ways. While the output is gone (its device failed, or its
//! settings changed) nothing renders, so the song stands still, but the input is a stream of its
//! own and goes on filling the take: what it captured meanwhile belongs nowhere in the song. The
//! two callbacks note here how far each is, and what is to be left out of the take comes of it
//! ([`SongClock::end`]).
//!
//! How long the song stood still is measured by time, not by the input's frames, which come a
//! buffer at a time: what follows is back in place to within the jitter of the callbacks. An output
//! still gone as the take ends costs the take nothing: nothing follows that has to be in place.

use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The song stood still. Times in microseconds.
struct Pause {
    /// Frames captured as the block before it began, and how long that block is.
    at: u64,
    block: u64,
    /// From the end of that block, how long; and the frames captured by then.
    time: u64,
    captured: u64,
}

/// Atomics and a channel: neither callback waits.
pub struct SongClock {
    epoch: Instant,
    /// The input's: frames of the take captured so far, and in its latest block.
    captured: AtomicU64,
    input_block: AtomicU64,
    /// The output's latest block: frames captured as it began, how long it is, and when it ends.
    at: AtomicU64,
    block: AtomicU64,
    until: AtomicU64,
    paused: Sender<Pause>,
    /// Read only where a take begins and ends, off the callbacks.
    pauses: Mutex<Receiver<Pause>>,
}

impl Default for SongClock {
    fn default() -> Self {
        let (paused, pauses) = mpsc::channel();
        let zero = AtomicU64::default;
        SongClock { epoch: Instant::now(), captured: zero(), input_block: zero(), at: zero(), block: zero(), until: zero(), paused, pauses: Mutex::new(pauses) }
    }
}

impl SongClock {
    /// The time now, as the others take it.
    pub fn now(&self) -> Duration {
        self.epoch.elapsed()
    }

    /// The input's callback: the take grew by `frames`.
    pub fn capture(&self, frames: usize) {
        self.input_block.store(frames as u64, Relaxed);
        self.captured.fetch_add(frames as u64, Relaxed);
    }

    /// The output's callback: the song moves on by a block of `secs` seconds. `first`: the first
    /// that this stream renders, so the song stood still since the last one of the stream before.
    pub fn render(&self, now: Duration, secs: f64, first: bool) {
        let (now, captured) = (micros(now), self.captured.load(Relaxed));
        if first {
            // (The receiver is in `self`: it is there.)
            let _ = self.paused.send(Pause {
                at: self.at.load(Relaxed),
                block: self.block.load(Relaxed),
                time: now.saturating_sub(self.until.load(Relaxed)),
                captured,
            });
        }
        let block = (secs * 1e6) as u64;
        self.at.store(captured, Relaxed);
        self.block.store(block, Relaxed);
        self.until.store(now.saturating_add(block), Relaxed);
    }

    /// A take begins, with no frame captured yet.
    pub fn begin(&self, now: Duration) {
        self.pauses.lock().unwrap_or_else(PoisonError::into_inner).try_iter().for_each(drop);
        for count in [&self.captured, &self.at, &self.block] {
            count.store(0, Relaxed);
        }
        self.until.store(micros(now), Relaxed);
    }

    /// The take ends: the frames of it, at the input's `rate`, captured while the song stood still.
    pub fn end(&self, rate: u32) -> Vec<Range<u64>> {
        let pauses: Vec<Pause> = self.pauses.lock().unwrap_or_else(PoisonError::into_inner).try_iter().collect();
        let frames = |time: u64| (time as f64 * f64::from(rate) / 1e6).round() as u64;
        let slack = self.input_block.load(Relaxed);
        let ranges = pauses.into_iter().map(|pause| {
            let from = pause.at.saturating_add(frames(pause.block));
            // An input that went down with the output captured less than the time that passed.
            let most = pause.captured.saturating_sub(from).saturating_add(slack);
            from..from.saturating_add(frames(pause.time).min(most))
        });
        ranges.filter(|range| !range.is_empty()).collect()
    }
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
            clock.capture(BLOCK as usize);
        }
    }

    fn input_alone(clock: &SongClock, blocks: u64) {
        (0..blocks).for_each(|_| clock.capture(BLOCK as usize));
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
            clock.capture(BLOCK as usize);
        });
        input_alone(&clock, 200);
        both(&clock, 6000, 7000);
        // The output fails again and is still gone as the take ends: what was played on is kept.
        input_alone(&clock, 50);
        let cut = clock.end(48000);
        assert!(cut.len() == 1 && cut[0] == (100 * BLOCK..300 * BLOCK), "{cut:?}");
    }

    #[test]
    fn a_take_begun_with_no_output_starts_with_the_song_and_a_dead_input_loses_nothing() {
        let clock = SongClock::default();
        clock.begin(ms(1000));
        input_alone(&clock, 50);
        both(&clock, 1500, 2000);
        assert_eq!(clock.end(48000).first(), Some(&(0..50 * BLOCK)));

        // The input stopped with the output, and only the output came back.
        clock.begin(ms(3000));
        clock.render(ms(3000), 0.01, false);
        clock.capture(BLOCK as usize);
        clock.render(ms(5000), 0.01, true);
        let cut: u64 = clock.end(48000).iter().map(|gap| gap.end - gap.start).sum();
        assert!(cut <= BLOCK, "{cut} frames cut that were never captured");
    }
}
