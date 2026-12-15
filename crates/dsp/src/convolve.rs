//! Convolution with a long impulse response, with no latency. The first [`BLOCK`] taps are applied
//! directly, sample by sample; the rest in the frequency domain, a block at a time: uniformly
//! partitioned overlap-save, the spectra of the past input blocks kept in a delay line and each
//! multiplied by its partition of the response (Stockham, "High-speed convolution and correlation",
//! 1966; Gardner, "Efficient convolution without input-output delay", JAES 43, 1995). What a block
//! of input adds to the tail is only due a block later, which is what leaves the time to work it out.
//!
//! The transform runs once per [`BLOCK`] samples, so the work comes in bursts rather than evenly.
//! shortcut: equal partitions cost in proportion to the response's length (and the direct part to
//! the block's); move to Gardner's growing partitions if long responses at high rates cost too much.

use crate::Fft;

/// Samples per partition, and the taps applied directly.
pub const BLOCK: usize = 512;
/// The bins kept of a block's spectrum: the upper half of a real signal's mirrors the lower.
const BINS: usize = BLOCK + 1;

fn finite(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

/// The sum of the products, in eight lanes so it is worked out eight at a time. Both are whole
/// runs of eight (what is left over is ignored).
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut lanes = [0.0f32; 8];
    for (a, b) in a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0.iter()) {
        for ((lane, a), b) in lanes.iter_mut().zip(a).zip(b) {
            *lane += a * b;
        }
    }
    lanes.iter().sum()
}

/// An impulse response made ready to convolve with: slow to make (a transform per [`BLOCK`]
/// taps), so never on the audio thread.
pub struct Impulse {
    /// The first [`BLOCK`] taps.
    head: Vec<f32>,
    /// The spectra of the partitions after them, [`BINS`] each.
    re: Vec<f32>,
    im: Vec<f32>,
}

impl Impulse {
    pub fn new(taps: &[f32]) -> Self {
        let fft = Fft::new(2 * BLOCK);
        let mut head = vec![0.0; BLOCK];
        for (h, tap) in head.iter_mut().zip(taps) {
            *h = finite(*tap);
        }
        let tail = taps.get(BLOCK..).unwrap_or(&[]);
        let (mut re, mut im) = (Vec::with_capacity(tail.len().div_ceil(BLOCK) * BINS), Vec::with_capacity(tail.len().div_ceil(BLOCK) * BINS));
        let (mut a, mut b) = (vec![0.0; 2 * BLOCK], vec![0.0; 2 * BLOCK]);
        for part in tail.chunks(BLOCK) {
            a.fill(0.0);
            b.fill(0.0);
            for (x, tap) in a.iter_mut().zip(part) {
                *x = finite(*tap);
            }
            fft.forward(&mut a, &mut b);
            re.extend(a.iter().take(BINS));
            im.extend(b.iter().take(BINS));
        }
        Impulse { head, re, im }
    }

    /// Its length in taps, rounded up to whole blocks.
    pub fn taps(&self) -> usize {
        BLOCK + self.re.len() / BINS * BLOCK
    }
}

/// One channel's memory of a convolution. It belongs to no response: the one to convolve with is
/// named sample by sample. Changed from one sample to the next, the tail steps to the new one; to
/// get there without a step, both are played for a while and the output goes over from the one to
/// the other ([`Convolver::fade_in`], [`Convolver::process_fading`], [`Convolver::faded`]), which
/// costs the direct part and the tail's sum twice while it lasts and no memory.
pub struct Convolver {
    fft: Fft,
    /// The last [`BLOCK`] inputs, newest first from `newest`, each written twice a block apart so
    /// that run never wraps.
    recent: Vec<f32>,
    newest: usize,
    /// The block of input before this one and this one, as far as it has come (`at`).
    window: Vec<f32>,
    at: usize,
    /// What the tail adds to the block now playing, and what that of a response being faded in does.
    due: Vec<f32>,
    rising: Vec<f32>,
    /// The spectra of the past input blocks, newest in `slot`, [`BINS`] each.
    past: [Vec<f32>; 2],
    slot: usize,
    slots: usize,
    /// Scratch: a block's transform and the sum of the products.
    work: [Vec<f32>; 2],
    sum: [Vec<f32>; 2],
}

impl Convolver {
    /// With room for responses of up to `max_taps` (a longer one is cut short).
    pub fn new(max_taps: usize) -> Self {
        let slots = max_taps.saturating_sub(BLOCK).div_ceil(BLOCK).max(1);
        let zeros = |n: usize| vec![0.0; n];
        Convolver {
            fft: Fft::new(2 * BLOCK),
            recent: zeros(2 * BLOCK),
            newest: 0,
            window: zeros(2 * BLOCK),
            at: 0,
            due: zeros(BLOCK),
            rising: zeros(BLOCK),
            past: [zeros(slots * BINS), zeros(slots * BINS)],
            slot: 0,
            slots,
            work: [zeros(2 * BLOCK), zeros(2 * BLOCK)],
            sum: [zeros(BINS), zeros(BINS)],
        }
    }

    /// The next sample of `x` convolved with `ir`.
    pub fn process(&mut self, ir: &Impulse, x: f32) -> f32 {
        self.take(x);
        let y = self.direct(ir) + self.due.get(self.at).copied().unwrap_or(0.0);
        if self.step() {
            self.tail(ir, false);
        }
        y
    }

    /// Starts a fade to `to`: works out what its tail adds to the block now playing.
    pub fn fade_in(&mut self, to: &Impulse) {
        self.tail(to, true);
    }

    /// The next sample of `x` convolved with `from` and with `to`, `mix` (0..1) of the way from
    /// the one to the other, after [`Convolver::fade_in`] and until [`Convolver::faded`].
    pub fn process_fading(&mut self, from: &Impulse, to: &Impulse, mix: f32, x: f32) -> f32 {
        self.take(x);
        let tail = |due: &[f32]| due.get(self.at).copied().unwrap_or(0.0);
        let (old, new) = (self.direct(from) + tail(&self.due), self.direct(to) + tail(&self.rising));
        if self.step() {
            self.tail(from, false);
            self.tail(to, true);
        }
        old + (new - old) * mix
    }

    /// Ends a fade: the response faded to is the one [`Convolver::process`] is given from here on.
    pub fn faded(&mut self) {
        std::mem::swap(&mut self.due, &mut self.rising);
    }

    /// Takes `x` in as the newest input.
    fn take(&mut self, x: f32) {
        let x = finite(x);
        self.newest = (self.newest + BLOCK - 1) % BLOCK;
        for at in [self.newest, self.newest + BLOCK] {
            if let Some(s) = self.recent.get_mut(at) {
                *s = x;
            }
        }
        if let Some(s) = self.window.get_mut(BLOCK + self.at) {
            *s = x;
        }
    }

    /// What the first [`BLOCK`] taps of `ir` make of the newest inputs.
    fn direct(&self, ir: &Impulse) -> f32 {
        self.recent.get(self.newest..self.newest + BLOCK).map_or(0.0, |recent| dot(recent, &ir.head))
    }

    /// Moves on a sample. Answers whether a block of input is complete: its spectrum then joins
    /// the past ones, and the tails for the next block are due.
    fn step(&mut self) -> bool {
        self.at += 1;
        if self.at < BLOCK {
            return false;
        }
        self.at = 0;
        let Convolver { fft, window, past: [past_re, past_im], slot, slots, work: [re, im], .. } = self;
        re.clone_from(window);
        im.fill(0.0);
        fft.forward(re, im);
        *slot = (*slot + *slots - 1) % *slots;
        for (past, now) in [(&mut *past_re, &*re), (&mut *past_im, &*im)] {
            for (kept, bin) in past.iter_mut().skip(*slot * BINS).zip(now.iter().take(BINS)) {
                *kept = *bin;
            }
        }
        window.copy_within(BLOCK.., 0);
        true
    }

    /// Works out what the tail of `ir` adds to the block now playing: of the response played, or
    /// of the one being faded in (`rising`).
    fn tail(&mut self, ir: &Impulse, rising: bool) {
        let Convolver { fft, past: [past_re, past_im], slot, slots, work: [re, im], sum: [sum_re, sum_im], .. } = self;
        sum_re.fill(0.0);
        sum_im.fill(0.0);
        // Partition `n` of the response meets the input of `n` blocks ago.
        for (n, (h_re, h_im)) in ir.re.as_chunks::<BINS>().0.iter().zip(ir.im.as_chunks::<BINS>().0.iter()).take(*slots).enumerate() {
            let from = (*slot + n) % *slots * BINS;
            let (Some(x_re), Some(x_im)) = (past_re.get(from..from + BINS), past_im.get(from..from + BINS)) else { break };
            let bins = x_re.iter().zip(x_im).zip(h_re.iter().zip(h_im));
            for ((sum_re, sum_im), ((x_re, x_im), (h_re, h_im))) in sum_re.iter_mut().zip(sum_im.iter_mut()).zip(bins) {
                *sum_re += x_re * h_re - x_im * h_im;
                *sum_im += x_re * h_im + x_im * h_re;
            }
        }
        for (k, (sum_re, sum_im)) in sum_re.iter().zip(sum_im.iter()).enumerate() {
            for (at, sign) in [(k, 1.0), (2 * BLOCK - k, -1.0)] {
                if let (Some(re), Some(im)) = (re.get_mut(at), im.get_mut(at)) {
                    (*re, *im) = (*sum_re, *sum_im * sign);
                }
            }
        }
        fft.inverse(re, im);
        // The second half of the circular result is the part no wrap-around has touched.
        let due = if rising { &mut self.rising } else { &mut self.due };
        for (due, y) in due.iter_mut().zip(self.work[0].iter().skip(BLOCK)) {
            *due = finite(*y);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Noise;

    fn noise(seed: u32, len: usize) -> Vec<f32> {
        let mut noise = Noise(seed);
        (0..len).map(|_| noise.next()).collect()
    }

    /// The convolution as its definition has it.
    fn naive(x: &[f32], h: &[f32]) -> Vec<f32> {
        (0..x.len()).map(|n| h.iter().take(n + 1).enumerate().map(|(m, tap)| f64::from(*tap) * f64::from(x[n - m])).sum::<f64>() as f32).collect()
    }

    fn apart(a: &[f32], b: &[f32]) -> f32 {
        assert_eq!(a.len(), b.len());
        a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
    }

    #[test]
    fn the_partitioned_convolution_matches_the_direct_one_with_no_latency() {
        let x = noise(7, 4000);
        // Shorter than the direct part, one tap into the tail, part of a partition, several.
        for taps in [1, 100, BLOCK, BLOCK + 1, 1300, 2600] {
            let h: Vec<f32> = noise(taps as u32, taps).iter().map(|tap| tap * 0.1).collect();
            let (ir, mut c) = (Impulse::new(&h), Convolver::new(4000));
            let y: Vec<f32> = x.iter().map(|s| c.process(&ir, *s)).collect();
            assert!(apart(&y, &naive(&x, &h)) < 2e-3, "{taps} taps: {}", apart(&y, &naive(&x, &h)));
            assert!(ir.taps() >= taps && ir.taps() < taps + 2 * BLOCK);
        }
    }

    #[test]
    fn a_fade_goes_from_one_response_to_another_as_if_both_had_played_all_along() {
        let x = noise(11, 6000);
        let (h, g): (Vec<f32>, Vec<f32>) = (noise(1, 2600).iter().map(|tap| tap * 0.1).collect(), noise(2, 1900).iter().map(|tap| tap * 0.1).collect());
        let (from, to, mut c) = (Impulse::new(&h), Impulse::new(&g), Convolver::new(4000));
        // The fade starts in the middle of a block and takes 1000 samples; then `to` plays alone.
        let (start, len) = (2 * BLOCK + 300, 1000);
        let y: Vec<f32> = (0..x.len())
            .map(|n| {
                if n == start {
                    c.fade_in(&to);
                } else if n == start + len {
                    c.faded();
                }
                match n {
                    n if n < start => c.process(&from, x[n]),
                    n if n < start + len => c.process_fading(&from, &to, (n - start) as f32 / len as f32, x[n]),
                    n => c.process(&to, x[n]),
                }
            })
            .collect();
        let (old, new) = (naive(&x, &h), naive(&x, &g));
        let want: Vec<f32> = (0..x.len()).map(|n| old[n] + (new[n] - old[n]) * ((n as f32 - start as f32) / len as f32).clamp(0.0, 1.0)).collect();
        assert!(apart(&y, &want) < 2e-3, "{}", apart(&y, &want));
    }

    #[test]
    fn an_impulse_plays_the_response_and_a_response_too_long_or_broken_input_is_safe() {
        let h = noise(3, 3000);
        let (ir, mut c) = (Impulse::new(&h), Convolver::new(3000));
        let y: Vec<f32> = (0..3200).map(|i| c.process(&ir, if i == 0 { 1.0 } else { 0.0 })).collect();
        assert!(apart(&y[..3000], &h) < 1e-4 && y[3000..].iter().all(|s| s.abs() < 1e-4));

        // Room for 1024 taps only: the response is cut there. Input that is not a number counts as silence.
        let mut small = Convolver::new(2 * BLOCK);
        let y: Vec<f32> = (0..3200).map(|i| small.process(&ir, [1.0, f32::NAN, f32::INFINITY].get(i).copied().unwrap_or(0.0))).collect();
        assert!(apart(&y[..2 * BLOCK], &h[..2 * BLOCK]) < 1e-4 && y[2 * BLOCK..].iter().all(|s| s.abs() < 1e-4));
        let broken = Impulse::new(&[f32::NAN, 0.5]);
        assert_eq!((0..3).map(|i| small.process(&broken, if i == 0 { 1.0 } else { 0.0 })).collect::<Vec<_>>()[..2], [0.0, 0.5]);
    }
}
