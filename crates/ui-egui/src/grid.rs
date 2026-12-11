//! The music grid of the timeline editors: song, pattern and sample divisions over linear ticks.
//!
//! A music timeline counts time in project ticks laid out linearly: one 96-PPQ tick is one frame of
//! [`format`], 192 to the framework's second whatever the tempo, so a bar is as wide on screen as
//! its ticks. The sample editor counts real seconds of its audio instead.

use craft::time::{FrameRate, Tick, TimeRange};
use craft::timeline::{Division, Phrase, TimeDivisions, TimeFormat};
use loopcraft_engine::views::Snap;
use loopcraft_project::{Bars, PPQ, Project, STEP, Section};

/// Project ticks a framework second on a music timeline: one tick a frame of [`format`].
const PER_SECOND: i64 = PPQ as i64 * 2;
/// Bars a phrase groups: the shaded runs of the song grid.
const PHRASE_BARS: u32 = 4;
/// The sample editor's steps between second lines, in milliseconds.
const STEPS_MS: [i64; 18] = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1_000, 2_000, 5_000, 10_000, 30_000, 60_000, 120_000, 300_000, 600_000];

/// Where the bars of a music grid lie: the song's sections, or one meter throughout.
enum Meter {
    /// The song: each signature change opens a section of its own.
    Song(Bars),
    /// A pattern: the project's own signature from tick 0 on.
    Base(Section),
}

impl Meter {
    /// The section in force at `tick`.
    fn at(&self, tick: u32) -> Section {
        match self {
            Meter::Song(bars) => *bars.at(tick),
            Meter::Base(base) => *base,
        }
    }

    /// Where the section `s` gives way to the next change; never for a pattern.
    fn end_of(&self, s: &Section) -> u32 {
        match self {
            Meter::Song(bars) => bars.sections().find(|next| next.tick > s.tick).map_or(u32::MAX, |next| next.tick),
            Meter::Base(_) => u32::MAX,
        }
    }

    /// The tick bar `bar` (from 0) starts at.
    fn bar_tick(&self, bar: u32) -> u32 {
        match self {
            Meter::Song(bars) => bars.bar_tick(bar),
            Meter::Base(base) => bar.saturating_mul(base.len),
        }
    }
}

/// What a grid counts in.
enum Kind {
    /// Bars and beats of the project's music; `steps` adds the sixteenths (the pattern editors), and
    /// `auto` is the cell `Snap::Auto` takes (`None`: the section's beat).
    Music { meter: Meter, snap: Snap, auto: Option<u32>, steps: bool },
    /// Seconds of audio at `rate` frames a second.
    Seconds { rate: u32 },
    /// The song's bars and beats laid over audio at its tempo, in seconds.
    SampleBars { rate: u32, bar: f64, beat: f64 },
}

/// The grid of a timeline: bars, beats and steps of the project's music, or seconds in the
/// sample editor.
pub(crate) struct MusicGrid {
    kind: Kind,
}

impl MusicGrid {
    /// Song divisions per section from the project's bars: a bar is level 0, a beat level 1, and
    /// `snap` picks the cell (the section's beat under `Snap::Auto`).
    pub(crate) fn song(project: &Project, snap: Snap) -> Self {
        MusicGrid { kind: Kind::Music { meter: Meter::Song(project.bars()), snap, auto: None, steps: false } }
    }

    /// Pattern divisions on the base meter: bars, beats and steps, a step the cell under `Snap::Auto`.
    pub(crate) fn pattern(project: &Project, snap: Snap) -> Self {
        MusicGrid { kind: Kind::Music { meter: Meter::Base(project.bars().base), snap, auto: Some(STEP), steps: true } }
    }

    /// The sample editor's divisions in seconds, snapping to a frame at `rate`.
    pub(crate) fn seconds(rate: u32) -> Self {
        MusicGrid { kind: Kind::Seconds { rate: rate.max(1) } }
    }

    /// The sample editor's divisions in bars and beats at the song's tempo, on frames at `rate`.
    pub(crate) fn sample_bars(project: &Project, rate: u32) -> Self {
        let per_tick = 60.0 / (f64::from(project.tempo.max(1.0)) * f64::from(PPQ));
        let (bar, beat) = (f64::from(project.bar_ticks().max(1)) * per_tick, f64::from(project.beat_ticks().max(1)) * per_tick);
        MusicGrid { kind: Kind::SampleBars { rate: rate.max(1), bar, beat } }
    }
}

impl TimeDivisions for MusicGrid {
    fn lines(&self, range: TimeRange, points_per_second: f64, min_gap: f32, label_room: f32) -> Vec<Division> {
        if !(points_per_second.is_finite() && points_per_second > 0.0) {
            return Vec::new();
        }
        let (gap, room) = (f64::from(min_gap.max(1.0)), f64::from(label_room));
        match &self.kind {
            Kind::Music { meter, steps, .. } => music_lines(meter, *steps, range, points_per_second / PER_SECOND as f64, gap, room),
            Kind::Seconds { .. } => second_lines(range, points_per_second, gap, room),
            Kind::SampleBars { rate, bar, beat } => sample_bar_lines(*rate, *bar, *beat, range, points_per_second, gap, room),
        }
    }

    fn cell_at(&self, t: Tick) -> TimeRange {
        match &self.kind {
            Kind::Music { meter, snap, auto, .. } => {
                let at_tick = app_floor(t);
                let s = meter.at(at_tick);
                let cell = snap_cell(*snap, auto.unwrap_or(s.beat), s.beat, s.len).max(1);
                let start = s.tick.saturating_add(at_tick.saturating_sub(s.tick) / cell * cell);
                // A cell that does not divide the section stops at the next change, never across it.
                let end = start.saturating_add(cell).min(meter.end_of(&s)).max(start.saturating_add(1));
                TimeRange::from_bounds(at(start), at(end))
            }
            Kind::Seconds { rate } | Kind::SampleBars { rate, .. } => {
                let frames = FrameRate::new(i64::from(*rate), 1);
                let frame = frames.frame_at(t);
                TimeRange::from_bounds(frames.tick_of(frame), frames.tick_of(frame.saturating_add(1)))
            }
        }
    }

    fn major_at(&self, t: Tick) -> TimeRange {
        match &self.kind {
            Kind::Music { meter, .. } => {
                let at_tick = app_floor(t);
                let s = meter.at(at_tick);
                let start = s.floor(at_tick);
                TimeRange::from_bounds(at(start), at(start.saturating_add(s.len)))
            }
            Kind::Seconds { .. } => {
                let second = t.to_units_floor(1);
                TimeRange::from_bounds(Tick::from_units(second, 1), Tick::from_units(second.saturating_add(1), 1))
            }
            Kind::SampleBars { rate, bar, .. } => {
                let n = (t.seconds() / bar).floor();
                TimeRange::from_bounds(on_frame(*rate, n * bar), on_frame(*rate, (n + 1.0) * bar))
            }
        }
    }

    /// Four bars a phrase counted from bar 1 through every change of meter, every second one shaded:
    /// bars 1-4 plain, 5-8 shaded (`b / 4 % 2 == 1` with `b` from 0). Only the song groups phrases.
    fn phrases(&self, range: TimeRange) -> Vec<Phrase> {
        let Kind::Music { meter: meter @ Meter::Song(_), .. } = &self.kind else {
            return Vec::new();
        };
        let (from, to) = (app_floor(range.start), app_floor(range.end()));
        let mut phrase = meter.at(from).bar_of(from) / PHRASE_BARS;
        let mut phrases = Vec::new();
        loop {
            let first = phrase.saturating_mul(PHRASE_BARS);
            let (start, end) = (meter.bar_tick(first), meter.bar_tick(first.saturating_add(PHRASE_BARS)));
            if start > to || end <= start {
                break;
            }
            if end > from {
                phrases.push(Phrase::new(TimeRange::from_bounds(at(start), at(end)), phrase % 2 == 1));
            }
            let Some(next) = phrase.checked_add(1) else { break };
            phrase = next;
        }
        phrases
    }
}

/// The bars between numbered ones, `wide` points apart: a power of two from `every` on, so that the
/// numbers stand at least `room` points apart; `None` when no count gives them that room (a grid
/// that draws no labels passes an infinite room).
fn numbered_every(wide: f64, every: u64, room: f64) -> Option<u64> {
    let mut numbered = every.max(1);
    while wide * (numbered as f64) < room && numbered < 1 << 20 {
        numbered *= 2;
    }
    (wide * (numbered as f64) >= room).then_some(numbered)
}

/// The bar, beat and (with `steps`) step lines of `meter` in `range` at `per_tick` points a tick:
/// bars thinned to one in a power of two while closer than `gap`, beats and steps while at least
/// `gap` apart, bar numbers at least `room` apart.
fn music_lines(meter: &Meter, steps: bool, range: TimeRange, per_tick: f64, gap: f64, room: f64) -> Vec<Division> {
    let (from, to) = (app_floor(range.start), app_floor(range.end()));
    let mut lines = Vec::new();
    let mut bar = meter.at(from).bar_of(from);
    loop {
        let start = meter.bar_tick(bar);
        if start > to {
            break;
        }
        let s = meter.at(start);
        let wide = f64::from(s.len.max(1)) * per_tick;
        // Powers of two, so a numbered bar starts a phrase whenever phrase starts are numbered.
        let every = ((gap / wide).ceil().max(1.0) as u32).next_power_of_two();
        let numbered = numbered_every(wide, u64::from(every), room);
        if bar % every == 0 && start >= from {
            let line = Division::new(at(start), 0);
            let labelled = numbered.is_some_and(|n| u64::from(bar) % n == 0);
            lines.push(if labelled { line.label(bar.saturating_add(1).to_string()) } else { line });
        }
        let fine = if steps && f64::from(STEP) * per_tick >= gap {
            STEP
        } else if f64::from(s.beat) * per_tick >= gap {
            s.beat
        } else {
            0
        };
        if fine > 0 {
            let end = start.saturating_add(s.len).min(meter.end_of(&s));
            for t in (start.saturating_add(fine)..end).step_by(fine as usize) {
                if t > to {
                    break;
                }
                if t >= from {
                    lines.push(Division::new(at(t), if (t - start) % s.beat.max(1) == 0 { 1 } else { 2 }));
                }
            }
        }
        let Some(next) = bar.checked_add(1) else { break };
        if meter.bar_tick(next) <= start {
            break;
        }
        bar = next;
    }
    lines
}

/// The sample editor's second lines: labelled steps at least `room` apart, and finer steps at least
/// `gap` apart between them.
fn second_lines(range: TimeRange, pps: f64, gap: f64, room: f64) -> Vec<Division> {
    let step_of = |room: f64| STEPS_MS.into_iter().find(|ms| *ms as f64 / 1000.0 * pps >= room).unwrap_or(600_000);
    let (major, minor) = (step_of(room), step_of(gap));
    // Where even the longest step lacks the room (a grid that draws no labels), nothing is labelled.
    let labelled = major as f64 / 1000.0 * pps >= room;
    let minor = minor.min(major);
    let decimals = STEPS_MS.iter().position(|ms| *ms == major).map_or(0, |n| 3usize.saturating_sub(n / 3));
    let (from, to) = (range.start.to_units_floor(1000).max(0), range.end().to_units_floor(1000));
    let mut lines = Vec::new();
    let mut ms = from.div_euclid(minor) * minor;
    while ms <= to {
        if ms >= from {
            let line = Division::new(Tick::from_units(ms, 1000), if ms % major == 0 { 0 } else { 1 });
            lines.push(if labelled && ms % major == 0 { line.label(format!("{:.decimals$}", ms as f64 / 1000.0)) } else { line });
        }
        ms = ms.saturating_add(minor);
    }
    lines
}

/// The song's bars (level 0, numbered from 1 at least `room` apart) and beats (level 1, while `gap`
/// apart) over audio, `bar` and `beat` seconds long, each on the nearest frame at `rate`.
fn sample_bar_lines(rate: u32, bar: f64, beat: f64, range: TimeRange, pps: f64, gap: f64, room: f64) -> Vec<Division> {
    let (from, to) = (range.start.seconds().max(0.0), range.end().seconds());
    let wide = bar * pps;
    let every = ((gap / wide).ceil().max(1.0) as u64).next_power_of_two();
    let numbered = numbered_every(wide, every, room);
    let beats = (bar / beat).round().max(1.0) as u64;
    let mut lines = Vec::new();
    let mut n = (from / bar).floor() as u64;
    while (n as f64) * bar <= to {
        let start = n as f64 * bar;
        if n % every == 0 && start >= from {
            let line = Division::new(on_frame(rate, start), 0);
            lines.push(if numbered.is_some_and(|every| n % every == 0) { line.label((n + 1).to_string()) } else { line });
        }
        if beat * pps >= gap {
            for k in 1..beats {
                let t = start + k as f64 * beat;
                if t >= from && t <= to {
                    lines.push(Division::new(on_frame(rate, t), 1));
                }
            }
        }
        n += 1;
    }
    lines
}

/// The frame of audio at `rate` nearest `seconds`.
fn on_frame(rate: u32, seconds: f64) -> Tick {
    FrameRate::new(i64::from(rate), 1).snap_nearest(Tick::from_seconds_f64(seconds))
}

/// The framework tick of whole project tick `t`, exact.
fn at(t: u32) -> Tick {
    Tick::from_units(i64::from(t), PER_SECOND)
}

/// The whole project tick at or before framework tick `t`, held to the project's range.
fn app_floor(t: Tick) -> u32 {
    t.to_units_floor(PER_SECOND).clamp(0, i64::from(u32::MAX)) as u32
}

/// The time format of the music timelines: linear ticks, one frame one 96-PPQ tick.
pub(crate) fn format() -> TimeFormat {
    TimeFormat::timecode(FrameRate::new(PER_SECOND, 1))
}

/// The framework tick of an app tick position.
pub(crate) fn tick(t: f32) -> Tick {
    Tick::from_seconds_f64(f64::from(t) / PER_SECOND as f64)
}

/// The app tick position of a framework tick.
pub(crate) fn app_tick(t: Tick) -> f32 {
    (t.seconds() * PER_SECOND as f64) as f32
}

/// The snap grid in ticks where a beat is `beat` ticks and a bar `bar`: `auto` is the calling
/// editor's own grid. (The playlist asks for each stretch of the song with its own signature.)
pub(crate) fn snap_cell(snap: Snap, auto: u32, beat: u32, bar: u32) -> u32 {
    match snap {
        Snap::Auto => auto,
        Snap::Step => STEP,
        Snap::Beat => beat,
        Snap::Bar => bar.max(1),
        Snap::None => 1,
    }
}

/// The grid line at or before `tick` on a grid of `grid` ticks, for the snaps outside a timeline
/// component (the record path, the automation curve).
pub(crate) fn snap(tick: f32, grid: u32) -> u32 {
    ((tick.max(0.0) / grid as f32).floor() as u32).saturating_mul(grid)
}

#[cfg(test)]
mod tests {
    use craft::timeline::TimeDivisions;
    use loopcraft_engine::views::Snap;
    use loopcraft_project::{Marker, Project};

    use super::{MusicGrid, app_floor, at};

    /// The whole project ticks of a range.
    fn ticks(range: craft::time::TimeRange) -> (u32, u32) {
        (app_floor(range.start), app_floor(range.end()))
    }

    #[test]
    fn a_meter_change_restarts_the_bars_and_snaps_in_its_own_cells() {
        // 4/4 for two bars, then 7/8 from bar 3 on.
        let mut project = Project::default();
        (project.beats_per_bar, project.beat_unit) = (4, 4);
        project.markers.push(Marker::signature(768, 7, 8));
        let (base, seven) = (project.bar_ticks(), 7 * 48);
        let change = 2 * base;
        let grid = MusicGrid::song(&project, Snap::Bar);

        // The bars restart at the change: bar 3 is numbered there and the next one a 7/8 bar on. Every bar has room
        // for its number at this zoom.
        let lines = grid.lines(craft::time::TimeRange::from_bounds(at(0), at(change + 4 * seven)), 192.0, 4.0, 36.0);
        let bars: Vec<(u32, Option<String>)> = lines.iter().filter(|l| l.level == 0).map(|l| (app_floor(l.at), l.label.clone())).collect();
        assert_eq!(bars[2], (change, Some("3".to_string())));
        assert_eq!(bars[3].0 - bars[2].0, seven);
        assert_eq!(bars[1].0 - bars[0].0, base);
        // Its beats are eighths, as wide as the 7/8 beat; the 4/4 ones quarters.
        let beats: Vec<u32> = lines.iter().filter(|l| l.level == 1).map(|l| app_floor(l.at)).collect();
        assert!(beats.contains(&(change + 48)) && !beats.contains(&(change - 48)));

        // A bar cell never crosses the change and is as long as the bar it is in.
        for t in (0..change + 2 * seven).step_by(17) {
            let (start, end) = ticks(grid.cell_at(at(t)));
            assert!(start <= t && t < end, "{t} in {start}..{end}");
            assert!(end <= change || start >= change, "{start}..{end} crosses {change}");
            assert_eq!(end - start, if t < change { base } else { seven });
            assert_eq!(ticks(grid.major_at(at(t))), (start, end), "the bar is the major cell");
        }
        // A beat cell follows the beat of its section.
        let beat = MusicGrid::song(&project, Snap::Beat);
        assert_eq!(ticks(beat.cell_at(at(change - 1))), (change - 96, change));
        assert_eq!(ticks(beat.cell_at(at(change + 50))), (change + 48, change + 96));

        // The phrases still group four bars each from bar 1, every second one shaded.
        let phrases = grid.phrases(craft::time::TimeRange::from_bounds(at(1), at(change + 9 * seven)));
        let starts: Vec<(u32, u32, bool)> = phrases.iter().map(|p| (ticks(p.range).0, ticks(p.range).1, p.shaded)).collect();
        assert_eq!(starts[0], (0, change + 2 * seven, false), "bars 1-4 start before the range and still count");
        assert_eq!(starts[1], (change + 2 * seven, change + 6 * seven, true));
        assert!(!starts[2].2, "bars 9-12 are plain again");
        assert!(starts.windows(2).all(|w| w[0].1 == w[1].0));
        assert!(MusicGrid::pattern(&project, Snap::Bar).phrases(craft::time::TimeRange::from_bounds(at(0), at(change))).is_empty());
    }
}
