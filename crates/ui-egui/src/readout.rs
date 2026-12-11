//! Spoken musical readouts of cursors and items.

/// Where `tick` is in the words a musician counts in: `bar 2 beat 3`, and `bar 2 beat 3 step 2`
/// off the beat. `beat` and `bar` are their lengths in ticks; a zero length counts as one tick, so
/// nothing divides by zero.
pub fn beat_place(tick: u32, beat: u32, bar: u32) -> String {
    let (bar, beat) = (bar.max(1), beat.max(1));
    let (within, step) = (tick % bar, loopcraft_project::STEP);
    let said = format!("bar {} beat {}", tick / bar + 1, within / beat + 1);
    match within % beat {
        0 => said,
        rest if rest % step == 0 => format!("{said} step {}", rest / step + 1),
        rest => format!("{said} and {rest} ticks"),
    }
}

/// Where `tick` is and how long `len` ticks are, in the words of the grid: `bar 2 step 5, 2 steps`.
/// A zero `bar` counts as one tick, so nothing divides by zero.
pub fn place(tick: u32, len: u32, bar: u32) -> String {
    let (bar, step) = (bar.max(1), loopcraft_project::STEP);
    let long = match len {
        len if len % bar == 0 => format!("{} bars", len / bar),
        len if len % step == 0 => format!("{} steps", len / step),
        len => format!("{len} ticks"),
    };
    format!("bar {} step {}, {long}", tick / bar + 1, tick % bar / step + 1)
}
