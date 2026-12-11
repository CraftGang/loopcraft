//! Automation curves as data for the framework's value line: the points, keys, sampled trace and bends of an
//! automation clip ([`line`]), the commands each edit of the line runs ([`apply`], [`straighten`]), and the menu of a
//! point. The playlist's automation clips and the automation editor both host the line over this data, so the pencil,
//! bend, point menu and straighten rules exist once.

use craft::behavior::{EditEvent, EditEvents};
use craft::time::Tick;
use craft::timeline::ui::ValueLineEdit;
use craft::timeline::{ValueBend, ValueKey, ValueLineInfo};
use craft::ui::contract::{Props as _, Show as _};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use egui::Ui;
use loopcraft_engine::autoedit::Tool;
use loopcraft_project::{AutoPoint, AutomationClip, CurveMode, Project, STEP};
use serde_json::{Value, json};

use crate::autoedit::{PENCIL_BURST, PENCIL_STEP};
use crate::{LoopcraftApp, gesture, grid};

/// The ticks between two samples of a curve's trace, and the most samples one stretch is drawn with.
const STEP_TICKS: f32 = 1.5;
const MAX_SAMPLES: f32 = 2048.0;
/// How far the middle of a stretch between two points at one level moves for a bend handle dragged a whole level:
/// with nothing to be half way up, the handle is a slider then.
const SLIDER: f32 = 2.0;
/// The step counts the menu of a stairs or pulse stretch offers.
const STEPS: [u8; 8] = [2, 3, 4, 6, 8, 12, 16, 32];

/// The grid line nearest `tick`.
pub fn nearest(tick: f32, grid: u32) -> u32 {
    grid::snap(tick + grid.max(1) as f32 / 2.0, grid.max(1))
}

/// What the playlist remembers of its curves between frames.
#[derive(Default)]
pub struct Picked {
    /// The point (automation clip, index) the open point menu is for.
    pub menu: Option<(usize, usize)>,
    /// The point the last click added: a double-click opens the editor and takes it back.
    pub added: Option<(usize, usize)>,
    /// The point of the automation editor's clip its open point menu is for: the editor's own, so a playlist clip of
    /// the same curve opens no menu with it.
    pub point: Option<usize>,
}

/// An automation clip's curve as data: the owned points and keys, the trace sampled from the curve the clip draws (and,
/// with its LFO on, the one the song hears), one bend per stretch that can be bent, and the line's automation key. A
/// host lends it to the framework's value line through [`Line::info`].
pub(crate) struct Line {
    points: Vec<(Tick, f32)>,
    keys: Vec<ValueKey>,
    trace: Vec<(Tick, f32)>,
    heard: Option<Vec<(Tick, f32)>>,
    bends: Vec<ValueBend>,
    key: String,
}

impl Line {
    /// Lends the line as the framework's `ValueLineInfo`: the drawn curve as its trace, the heard one over it while the
    /// LFO is on, and the bends. The selection is the host's to chain (`selected`).
    pub(crate) fn info(&self) -> ValueLineInfo<'_> {
        let info = ValueLineInfo::new(&self.points, &self.keys, &self.key).trace(&self.trace).bends(&self.bends);
        match &self.heard {
            Some(heard) => info.heard(heard),
            None => info,
        }
    }
}

/// The line of automation clip `automation`, keyed `key`, with the curve's time `origin` ticks along its host's axis
/// (a playlist clip's start less its offset; zero in the editor): an empty line for a clip that is gone.
pub(crate) fn line(project: &Project, automation: usize, key: &str, origin: Tick) -> Line {
    let mut line = Line { points: Vec::new(), keys: Vec::new(), trace: Vec::new(), heard: None, bends: Vec::new(), key: key.to_owned() };
    let Some(auto) = project.automation.get(automation) else { return line };
    line.points = auto.points.iter().map(|point| (grid::tick(point.tick as f32) + origin, point.value)).collect();
    line.keys = line.points.iter().map(|&(at, position)| ValueKey::new(at, position)).collect();
    let (trace, heard) = sampled(auto, project.tempo, origin);
    line.trace = trace;
    line.heard = auto.lfo.on.then_some(heard);
    line.bends = auto
        .points
        .windows(2)
        .enumerate()
        .filter_map(|(segment, pair)| {
            let (a, b) = (pair.first()?, pair.get(1)?);
            // A stretch that holds has nothing to bend.
            (a.mode != CurveMode::Hold).then(|| {
                let at = grid::tick((a.tick as f32 + b.tick as f32) / 2.0) + origin;
                ValueBend::new(segment, at, a.value + (b.value - a.value) * a.shape(0.5))
            })
        })
        .collect();
    line
}

/// The curve of `auto` from its first point to its last, sampled closely enough in ticks to follow each stretch's
/// shape (and the LFO's wave): the drawn levels and the levels the song hears at the same ticks, placed `origin` along.
fn sampled(auto: &AutomationClip, tempo: f32, origin: Tick) -> (Vec<(Tick, f32)>, Vec<(Tick, f32)>) {
    let (mut drawn, mut heard) = (Vec::new(), Vec::new());
    let mut push = |tick: f64, level: f32| {
        let at = grid::tick(tick as f32) + origin;
        drawn.push((at, level));
        heard.push((at, auto.lfo.apply(level, tick, tempo)));
    };
    for pair in auto.points.windows(2) {
        let (Some(a), Some(b)) = (pair.first(), pair.get(1)) else { continue };
        let span = b.tick.saturating_sub(a.tick) as f32;
        let samples = (span / STEP_TICKS).ceil().clamp(1.0, MAX_SAMPLES) as u32;
        // The stretch's end is the next stretch's start: it is sampled there, or as the last point below.
        for n in 0..samples {
            let part = n as f32 / samples as f32;
            push(f64::from(a.tick) + f64::from(span * part), a.value + (b.value - a.value) * a.shape(part));
        }
    }
    if let Some(last) = auto.points.last() {
        push(f64::from(last.tick), last.value);
    }
    (drawn, heard)
}

/// The host that ran a line, which says how the line's reports read.
#[derive(Clone, Copy)]
pub(crate) enum LineHost<'a> {
    /// A playlist clip's lane: a key's move names the key by its place in time order, and a stroke is the pencil's.
    Lane,
    /// The automation editor under `tool`, its selection `selected`: under Select a key's move names the held key's
    /// place in `selected` and moves the whole selection, and under Line a stroke lays one straight line.
    Editor { tool: Tool, selected: &'a [usize] },
}

/// The line an edit is for: automation clip `automation`, its curve `origin` ticks along the host's axis, as `host`
/// ran it.
#[derive(Clone, Copy)]
struct Target<'a> {
    automation: usize,
    origin: Tick,
    host: LineHost<'a>,
}

/// Runs the automation commands for one edit of a playlist lane's line of automation clip `automation`, whose curve
/// starts `origin` ticks along the lane (`line`): [`apply_as`] for [`LineHost::Lane`].
pub(crate) fn apply(app: &mut LoopcraftApp, automation: usize, edit: &EditEvent<ValueLineEdit>, key: &str, origin: Tick) {
    apply_as(app, automation, edit, key, origin, LineHost::Lane);
}

/// Runs the automation commands for one edit of the line of automation clip `automation` that `host` ran, its curve
/// `origin` ticks along the host's axis, its undo merge key made of `key` and the edit's gesture (`gesture::steps`): a
/// key's move, a bend, or a stroke of the pencil or the line tool.
pub(crate) fn apply_as(app: &mut LoopcraftApp, automation: usize, edit: &EditEvent<ValueLineEdit>, key: &str, origin: Tick, host: LineHost<'_>) {
    let mut events = EditEvents::new();
    events.push(edit.clone());
    let click = matches!(edit, EditEvent::Set { .. });
    let commit = matches!(edit, EditEvent::Commit { .. });
    let target = Target { automation, origin, host };
    for (step, drag) in gesture::steps(&events, key) {
        run(app, target, &step, drag, click, commit);
    }
}

/// Straightens the stretch after point `segment` of automation clip `automation`: the menu of a bend handle.
pub(crate) fn straighten(app: &mut LoopcraftApp, automation: usize, segment: usize) {
    app.exec("automation.shape", json!({"automation": automation, "index": segment, "tension": 0}));
}

/// `params` with the merge key `drag` when the step has one.
pub(crate) fn merged(mut params: Value, drag: &Option<String>) -> Value {
    if let Some(drag) = drag {
        params["drag"] = json!(drag);
    }
    params
}

/// One step of a line edit as commands. `click` marks a one-step stroke (a click with no drag), `commit` the end of
/// a gesture.
fn run(app: &mut LoopcraftApp, target: Target<'_>, edit: &ValueLineEdit, drag: Option<String>, click: bool, commit: bool) {
    let Target { automation, origin, host } = target;
    let snap = app.session.view.automation.snap;
    let bar = app.session.project.bar_ticks().max(1);
    // The line reports frame-snapped ticks on the host's axis; points land on the nearest line of the snap grid in the
    // curve's own time.
    let grid = if snap { app.snap_grid(STEP, bar) } else { 1 };
    let at = |t: Tick| nearest(grid::app_tick(t - origin), grid);
    let points = app.session.project.automation.get(automation).map(|auto| auto.points.clone()).unwrap_or_default();
    match edit {
        ValueLineEdit::MoveKey { to, position, index, .. } => match host {
            // The point held goes under the pointer and the rest of the selection with it.
            LineHost::Editor { tool: Tool::Select, selected } => {
                let Some(point) = selected.get(*index).and_then(|i| points.get(*i)) else { return };
                let (dtick, dvalue) = (i64::from(at(*to)) - i64::from(point.tick), position - point.value);
                if (dtick, dvalue) != (0, 0.0) {
                    app.exec("automation.movePoints", merged(json!({"automation": automation, "dtick": dtick, "dvalue": dvalue}), &drag));
                }
            }
            _ => {
                let params = json!({"automation": automation, "index": index, "tick": at(*to), "value": position});
                app.exec("automation.point", merged(params, &drag));
            }
        },
        ValueLineEdit::Bend { segment, position, .. } => {
            let (Some(a), Some(b)) = (points.get(*segment), points.get(segment + 1)) else { return };
            let rise = b.value - a.value;
            // The tension that puts the middle of the stretch where the pointer is.
            let mid = if rise.abs() > 1e-3 { (position - a.value) / rise } else { 0.5 + (a.value - position) * SLIDER };
            let params = json!({"automation": automation, "index": segment, "tension": AutoPoint::tension_for(mid)});
            app.exec("automation.shape", merged(params, &drag));
        }
        // Delete on a focused key.
        ValueLineEdit::DeleteKey { at: gone, .. } => {
            if let Some(index) = points.iter().position(|point| grid::tick(point.tick as f32) + origin == *gone) {
                app.exec("automation.removePoint", json!({"automation": automation, "index": index}));
            }
        }
        ValueLineEdit::Stroke { points: stroke, .. } => {
            let placed: Vec<(u32, f32)> = stroke.iter().map(|&(t, level)| (at(t), level.clamp(0.0, 1.0))).collect();
            match placed.as_slice() {
                [] => {}
                // A click with no drag adds a point.
                [(tick, level)] if click => drop(app.exec("automation.point", json!({"automation": automation, "tick": tick, "value": level}))),
                // The line tool lays its line once, at the release, in place of what lay under it.
                [first, .., last] if matches!(host, LineHost::Editor { tool: Tool::Line, .. }) => {
                    if commit && first.0 != last.0 {
                        let line = json!([[first.0, first.1], [last.0, last.1]]);
                        app.exec("automation.draw", merged(json!({"automation": automation, "points": line}), &drag));
                    }
                }
                _ => {
                    // The pencil writes the stroke's newest stretches. The one before the newest is written again:
                    // the stroke's first stretch arrives with its second, and writing a stretch again changes nothing.
                    let from = placed.len().saturating_sub(3);
                    let tail = placed.get(from..).unwrap_or_default();
                    let mut written = Vec::new();
                    match tail {
                        [only] => written.push(vec![[f64::from(only.0), f64::from(only.1)]]),
                        _ => written.extend(tail.windows(2).filter_map(|pair| Some(pencil(*pair.first()?, *pair.get(1)?, grid)))),
                    }
                    for points in written {
                        app.exec("automation.draw", merged(json!({"automation": automation, "points": points}), &drag));
                    }
                }
            }
        }
        _ => {}
    }
}

/// The points the pencil writes from `from` to `to` (tick, level): one on every grid line it passes (every
/// `PENCIL_STEP` with snap off, at most `PENCIL_BURST`), along a straight line, and its two ends. From 100 to 400 on a
/// grid of 96 that is 192, 288 and 384, then 100 and 400.
fn pencil(from: (u32, f32), to: (u32, f32), grid: u32) -> Vec<[f64; 2]> {
    let ((start, was), (tick, level)) = (from, to);
    let step = if grid > 1 { grid } else { PENCIL_STEP };
    let (lo, hi) = (start.min(tick), start.max(tick));
    let passed = (lo / step + 1..hi.div_ceil(step)).take(PENCIL_BURST as usize).map(|n| n * step);
    let along = |on: u32| was + (level - was) * (on as f32 - start as f32) / (tick as f32 - start as f32);
    let mut points: Vec<[f64; 2]> = passed.map(|on| [f64::from(on), f64::from(along(on))]).collect();
    points.extend((start != tick).then_some([f64::from(start), f64::from(was)]));
    points.push([f64::from(tick), f64::from(level)]);
    points
}

/// The right-click menu of point `index`: the shape of the stretch after it, its level typed in or copied and
/// pasted, and Delete. Its entries are `<menu>.<item>` for agents.
pub fn point_menu(app: &mut LoopcraftApp, ui: &mut Ui, menu: &str, automation: usize, index: usize) {
    let project = app.session.project.clone();
    let Some((auto, point)) = project.automation.get(automation).and_then(|auto| Some((auto, *auto.points.get(index)?))) else { return };
    let at = json!({"automation": automation, "index": index});
    let with = |key: &str, value: Value| {
        let mut params = at.clone();
        params[key] = value;
        params
    };
    let row = |ui: &mut Ui, item: &str, label: &str, enabled: bool| {
        MenuItem::new(label.to_owned()).enabled(enabled).automation_key(format!("{menu}.{item}")).show(ui).ran
    };
    let mut shape = None;
    let _ = Menu::submenu_row_keyed(ui, "Mode", format!("{menu}.mode"), true, None, |ui, _| {
        for mode in CurveMode::ALL {
            let id = json!(mode);
            if row(ui, &format!("mode.{}", id.as_str().unwrap_or_default()), mode.label(), point.mode != mode) {
                shape = Some(with("mode", id));
            }
        }
    });
    if point.mode.stepped() {
        let _ = Menu::submenu_row_keyed(ui, "Steps", format!("{menu}.steps"), true, None, |ui, _| {
            for steps in STEPS {
                if row(ui, &format!("steps.{steps}"), &steps.to_string(), point.stairs() != steps) {
                    shape = Some(with("steps", json!(steps)));
                }
            }
        });
    }
    if row(ui, "straighten", "Reset tension", point.bend() != 0.0) {
        shape = Some(with("tension", json!(0)));
    }
    if let Some(params) = shape {
        app.exec("automation.shape", params);
    }
    let _ = Divider::horizontal().show(ui);
    if row(ui, "typeValue", "Type in value…", true) {
        let shown = loopcraft_engine::autoedit::readout(&project, &auto.target, point.value);
        app.ask("Point value", &shown, "automation.pointValue", at.clone());
    }
    if row(ui, "copyValue", "Copy value", true) {
        app.exec("automation.copyValue", at.clone());
    }
    if row(ui, "pasteValue", "Paste value", app.session.view.automation.value.is_some()) {
        app.exec("automation.pasteValue", at.clone());
    }
    let _ = Divider::horizontal().show(ui);
    if row(ui, "delete", "Delete", true) {
        app.exec("automation.removePoint", at);
    }
}
