//! The automation editor: one automation clip's curve at full size, with a pencil and a line
//! tool, a selection that moves as one, and a key for every edit; and the automation clip
//! properties, which hold the clip's LFO.
//!
//! What both show is `Session::view.automation` (so `inspect` shows it too), and every edit is an
//! `automation.*` command. The curve is the track line of a framework clip lane over
//! [`crate::autocurve`]'s data, with the target's level names in the view's level scale, run
//! through the same [`autocurve::apply_as`] as the playlist's clips.

use std::sync::Arc;

use craft::behavior::{EditEvents, SelectionChange};
use craft::time::Tick;
use craft::timeline::ui::{ClipLane, ContextTarget, Overlay, TimelineRuler, TimelineTool, TimelineView, ValueTool};
use craft::timeline::{ClipId, FollowMode, TimeDivisions, TrackId, ValueLineInfo};
use craft::ui::buttons::{Button, ToggleButton};
use craft::ui::choice::{Switch, SwitchLook};
use craft::ui::contract::overlay::Anchor;
use craft::ui::contract::{Bind, BodyCx, Commands as _, Entry, Props as _, Show as _, ShowContainer as _, Sizing, Trigger};
use craft::ui::display::Text;
use craft::ui::layout_components::{Row, Stack};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::pickers::Select;
use craft::ui::runtime::commands::{CommandState, EditCommands};
use craft::ui::runtime::env::Label;
use craft::ui::value_drag::{AngleDial, DialDrag, DialFill};
use egui::Ui;
use loopcraft_engine::autoedit::{Tool, readout};
use loopcraft_project::{AutomationClip, ClipSource, LFO_BEATS, LFO_HZ_RANGE, LfoShape, Project, STEP};
use serde_json::{Value, json};

use crate::autocurve::{self, LineHost};
use crate::grid::{self, MusicGrid};
use crate::widgets::tool_window;
use crate::{LoopcraftApp, gesture};

/// How far apart the pencil's points are with snap off, and the most it writes in one stretch.
pub(crate) const PENCIL_STEP: u32 = STEP / 4;
pub(crate) const PENCIL_BURST: u32 = 512;
/// What Simplify may be set to let a point be off by, and what Scale levels offers.
const TOLERANCES: [f32; 5] = [0.005, 0.01, 0.02, 0.05, 0.1];
const SCALES: [f32; 6] = [0.25, 0.5, 0.75, 1.25, 1.5, 2.0];
/// The levels the editor names in the target's own units.
const LEVELS: [f32; 5] = [0.0, 0.25, 0.5, 0.75, 1.0];
/// The merge key of the editor's line edits and of the LFO dials' drags.
const CURVE_DRAG: &str = "autoedit";
const LFO_DRAG: &str = "lfo";
/// The size of the editor's body.
const EDITOR_SIZE: egui::Vec2 = egui::vec2(940.0, 430.0);
/// The one track of the lane the curve is the line of.
const CURVE_TRACK: TrackId = TrackId(0);

type Body = fn(&mut LoopcraftApp, &mut Ui, &mut BodyCx<'_>, &Project, usize, &AutomationClip);

/// The automation editor and the automation clip properties, each a tool window over the
/// workspace while the session names a clip for it.
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui) {
    let project = app.session.project.clone();
    let shown = app.session.view.automation.clone();
    let windows: [(Option<usize>, &str, &str, &str, Body); 2] = [
        (shown.clip, "autoedit", "Automation editor", "automation.edit", editor),
        (shown.props, "autoprops", "Automation clip", "automation.props", properties),
    ];
    for (clip, key, title, command, body) in windows {
        let Some(clip) = clip else { continue };
        // The engine closes both with their clip; this is for a clip that went some other way.
        let Some(auto) = project.automation.get(clip) else {
            app.exec(command, json!({"open": false}));
            continue;
        };
        let title = format!("{title}: {}", auto.name);
        let mut open = true;
        // The editor is a fixed well, as it always was: its curve fills what the window gives it.
        let shown = tool_window(key, &title, &mut open).show(ui, |ui, cx| match key {
            "autoedit" => ui.allocate_ui(EDITOR_SIZE, |ui| body(app, ui, cx, &project, clip, auto)).inner,
            _ => body(app, ui, cx, &project, clip, auto),
        });
        open &= !app.escaped(ui.ctx(), shown.output.response.id);
        if !open {
            if key == "autoedit" {
                app.curves.point = None;
            }
            app.exec(command, json!({"open": false}));
        }
    }
}

/// `params` with the clip they are for.
fn of(clip: usize, mut params: Value) -> Value {
    params["automation"] = json!(clip);
    params
}

fn percent(part: f32) -> String {
    format!("{}%", (part * 1000.0).round() / 10.0)
}

/// A tick as the song counts it: `bar 2 · beat 3 · +12`.
fn position(project: &Project, tick: u32) -> String {
    let (bar, beat) = (project.bar_ticks().max(1), project.beat_ticks().max(1));
    format!("bar {} · beat {} · +{}", tick / bar + 1, tick % bar / beat + 1, tick % bar % beat)
}

/// The value line's tool for the editor's: the editor has no plain Edit tool, since its line keeps
/// its keys and bend handles draggable under every tool.
fn line_tool(tool: Tool) -> ValueTool {
    match tool {
        Tool::Draw => ValueTool::Draw,
        Tool::Line => ValueTool::Line,
        Tool::Select => ValueTool::Select,
    }
}

/// The curve's lane has no clips, so no clip line: the curve is the lane's track line.
fn no_clip_line<'a>(_: ClipId) -> Option<ValueLineInfo<'a>> {
    None
}

/// The selection after `change`, each point by its index (the line's keys are in time order, as
/// the clip's points are).
fn selection(selected: &[usize], change: SelectionChange<usize>) -> Option<Vec<usize>> {
    match change {
        SelectionChange::Set(points) => Some(points),
        SelectionChange::Toggle(point) => {
            let mut now = selected.to_vec();
            match now.iter().position(|s| *s == point) {
                Some(place) => drop(now.remove(place)),
                None => now.push(point),
            }
            Some(now)
        }
        SelectionChange::Clear => Some(Vec::new()),
        _ => None,
    }
}

fn editor(app: &mut LoopcraftApp, ui: &mut Ui, cx: &mut BodyCx<'_>, project: &Project, clip: usize, auto: &AutomationClip) {
    let state = app.session.view.automation.clone();
    // An undo may have left the selection naming points that are gone.
    let selected: Vec<usize> = state.selected.iter().copied().filter(|i| *i < auto.points.len()).collect();
    let bar_ticks = project.bar_ticks().max(1);
    let grid_ticks = if state.snap { app.snap_grid(STEP, bar_ticks) } else { 1 };

    // The bar: the tools and snap.
    let _ = Row::new().show(ui, |ui, _| {
        for (tool, id, caption, tip) in Tool::ALL {
            let pressed = ToggleButton::new(caption, Bind::given(state.tool == tool)).automation_key(format!("autoedit.tool.{id}")).tooltip(tip).show(ui);
            if pressed.clicks > 0 && state.tool != tool {
                app.exec("automation.edit", json!({"tool": id}));
            }
        }
        let snap = ToggleButton::new("Snap", Bind::given(state.snap))
            .automation_key("autoedit.snap")
            .tooltip("Points land on the grid the snap setting names")
            .show(ui);
        if let Some(on) = snap.value() {
            app.exec("automation.edit", json!({"snap": on}));
        }
    });

    // The well: the whole curve fits at first, as far as its last point or the longest clip that plays it, and no less
    // than four bars; the view keeps its zoom and scroll per clip from there.
    let played = project.clips.iter().filter(|c| c.source == ClipSource::Automation { index: clip }).map(|c| c.offset.saturating_add(c.len)).max();
    let total = auto.end().max(played.unwrap_or(0)).max(4 * bar_ticks) as f32 * 1.03;
    let line = autocurve::line(project, clip, "autoedit.curve", Tick::ZERO);
    let info = line.info().selected(&selected);
    let levels: Vec<(f32, Label)> = LEVELS.iter().map(|level| (*level, Label::from(readout(project, &auto.target, *level)))).collect();
    // The playhead, while the song is inside a clip that plays this curve.
    let song = app.transport.tick;
    let under = project.clips.iter().find(|c| c.source == ClipSource::Automation { index: clip } && f64::from(c.start) <= song && song < f64::from(c.end()));
    let playhead = under.filter(|_| app.session.song_mode).map(|c| grid::tick((song - f64::from(c.start) + f64::from(c.offset)) as f32));
    let divisions: Arc<dyn TimeDivisions> = Arc::new(MusicGrid::pattern(project, app.session.view.snap));
    let tool = line_tool(state.tool);
    // The view draws the playhead over the curve's time area, which the lane reports.
    let overlay = Overlay::default();
    let shown = TimelineView::new("Automation", Bind::kept(), grid::format(), grid::tick(total))
        .plain()
        .bar()
        .fitted(Bind::kept().reset(true))
        .divisions(divisions)
        .level_scale(&levels)
        .follow(FollowMode::None, false, playhead)
        .overlay(&overlay)
        .id_salt(("autoedit", clip))
        .show(ui, |ui, _| {
            let _ = TimelineRuler::new("Bars", Bind::given(playhead.unwrap_or(Tick::ZERO))).hide_playhead(playhead.is_none()).show(ui);
            let lane = ClipLane::new(&[])
                .track(CURVE_TRACK)
                .tool(TimelineTool::Selection)
                .line_tool(tool)
                .lines(&no_clip_line, Some(info.clone()))
                .label("Automation curve")
                .sizing(Sizing::Fill)
                .show(ui);
            overlay.panes(lane.time_area, lane.time_area.left());
            lane
        });
    let Some(lane) = shown.inner else { return };

    // What the line reported: a selection change first, since a drag of a key it picks moves the selection it makes.
    let events = lane.events;
    if let Some(now) = events.line_select.and_then(|(_, change)| selection(&selected, change)) {
        app.exec("automation.edit", json!({"select": now}));
    }
    if let Some((_, edit)) = &events.line {
        autocurve::apply_as(app, clip, edit, CURVE_DRAG, Tick::ZERO, LineHost::Editor { tool: state.tool, selected: &selected });
    }
    match events.context {
        Some((ContextTarget::Key { at, .. }, ..)) => app.curves.point = auto.points.iter().position(|point| grid::tick(point.tick as f32) == at),
        Some((ContextTarget::Bend { segment, .. }, ..)) => autocurve::straighten(app, clip, segment),
        _ => {}
    }
    // A point's menu, opened by its key's context request only.
    let point = app.curves.point;
    let mut open = point.is_some();
    let _ = Menu::new("Point").opened_by(&lane.response, Trigger::Manual).anchor(Anchor::Pointer).open(Bind::bound(&mut open)).show(ui, |ui, _| {
        if let Some(index) = point {
            autocurve::point_menu(app, ui, "autoedit.point", clip, index);
        }
    });
    if !open {
        app.curves.point = None;
    }

    // Select All and Delete reach the editor through its window's scope, on the whole curve and on the selection.
    cx.publish(EditCommands::SelectAll, CommandState::new().enabled(!auto.points.is_empty()));
    cx.publish(EditCommands::Delete, CommandState::new().enabled(!selected.is_empty()));
    while let Some((command, taken)) = cx.take_command::<EditCommands>() {
        match command {
            EditCommands::SelectAll => drop(app.exec("automation.edit", json!({"select": (0..auto.points.len()).collect::<Vec<_>>()}))),
            EditCommands::Delete if !selected.is_empty() => drop(app.exec("automation.removePoints", of(clip, json!({})))),
            // Undo, Redo and the rest are the app's.
            _ => app.run_fired(&taken),
        }
    }

    // The keys: an edit each, on the selected points or, with none selected, on the whole curve; and what the pointer
    // is on, in the target's own units.
    let edits = [
        (
            "simplify",
            "Simplify",
            "Drops the points a straight line between their neighbours already says, within the tolerance",
            "automation.simplify",
            json!({}),
        ),
        ("flipV", "Flip vertically", "Turns the levels over: what was high is low", "automation.flip", json!({"axis": "vertical"})),
        ("flipH", "Flip horizontally", "Turns the curve around in time, shapes and all", "automation.flip", json!({"axis": "horizontal"})),
        ("copy", "Copy", "Copies the points", "automation.copyPoints", json!({})),
        ("paste", "Paste", "Pastes the copied points after the curve's end, and selects them", "automation.pastePoints", json!({})),
        ("delete", "Delete", "Deletes the selected points (Delete)", "automation.removePoints", json!({})),
    ];
    let tolerances: Vec<Entry<usize>> = TOLERANCES.iter().enumerate().map(|(n, tolerance)| Entry::new(n, format!("Within {}", percent(*tolerance)))).collect();
    let tolerance = TOLERANCES.iter().position(|tolerance| *tolerance == state.tolerance).unwrap_or_default();
    let reading = match lane.hover {
        Some(hover) => {
            let at = position(project, autocurve::nearest(grid::app_tick(hover.at), grid_ticks));
            match hover.level {
                Some(level) => format!("{at}  ·  {}", readout(project, &auto.target, level)),
                None => at,
            }
        }
        None => format!("{} points", auto.points.len()),
    };
    let _ = Row::new().show(ui, |ui, _| {
        for (id, caption, tip, command, params) in &edits {
            if Button::new(*caption).automation_key(format!("autoedit.{id}")).tooltip(*tip).show(ui).clicked() {
                app.exec(command, of(clip, params.clone()));
            }
        }
        let picked = Select::new("Simplify tolerance", Bind::given(tolerance), &tolerances)
            .automation_key("autoedit.tolerance")
            .tooltip("How far off the curve Simplify lets a point be")
            .show(ui);
        if let Some(tolerance) = picked.value().and_then(|n| TOLERANCES.get(*n)) {
            app.exec("automation.edit", json!({"tolerance": tolerance}));
        }
        let scale = Button::new("Scale levels")
            .automation_key("autoedit.scale")
            .tooltip("Scale levels: makes the curve's swings about its middle larger or smaller")
            .show(ui);
        let _ = Menu::new("Scale levels").opened_by(&scale.response, Trigger::Press).show(ui, |ui, _| {
            for (n, levels) in SCALES.iter().enumerate() {
                if MenuItem::new(percent(*levels)).automation_key(format!("autoedit.scale.{n}")).show(ui).ran {
                    app.exec("automation.scale", of(clip, json!({"levels": levels})));
                }
            }
        });
        let lfo = ToggleButton::new("LFO…", Bind::given(auto.lfo.on))
            .automation_key("autoedit.lfo")
            .tooltip("The clip's properties: an LFO on top of the drawn curve")
            .show(ui);
        if lfo.clicks > 0 {
            app.exec("automation.props", of(clip, json!({})));
        }
        let _ = Text::new(reading.clone()).show(ui);
    });
}

/// A cycle length in beats as its drop-down names it.
fn beats_label(beats: f32) -> String {
    if beats < 1.0 {
        format!("1/{} beat", (1.0 / beats).round())
    } else if beats == 1.0 {
        "1 beat".into()
    } else {
        format!("{beats} beats")
    }
}

/// Where a rate in Hz sits on its knob (the knob's travel is even in octaves), and back.
fn hz_knob(hz: f32) -> f32 {
    (hz.clamp(LFO_HZ_RANGE.0, LFO_HZ_RANGE.1) / LFO_HZ_RANGE.0).ln() / (LFO_HZ_RANGE.1 / LFO_HZ_RANGE.0).ln()
}

fn knob_hz(at: f32) -> f32 {
    LFO_HZ_RANGE.0 * (LFO_HZ_RANGE.1 / LFO_HZ_RANGE.0).powf(at.clamp(0.0, 1.0))
}

/// One of the LFO's dials, under its name and over its value: the edits of a turn from `at` (0 to 1), which a
/// double click sets back to `default`.
fn dial(ui: &mut Ui, key: &str, name: &str, at: f32, default: f32, shown: &str, tip: &str) -> EditEvents<f64> {
    let cell = Stack::new().show(ui, |ui, _| {
        let _ = Text::new(name.to_owned()).show(ui);
        let turned = AngleDial::new(Bind::given(f64::from(at)).reset(f64::from(default)))
            .label(name.to_owned())
            .range(0.0..=1.0)
            .step(0.001)
            .drag(DialDrag::Relative)
            .sweep(270.0)
            .fill(DialFill::FromStart)
            .value_text(shown.to_owned())
            .automation_key(key.to_owned())
            .tooltip(tip.to_owned())
            .show(ui);
        let _ = Text::new(shown.to_owned()).show(ui);
        turned.events
    });
    cell.inner.unwrap_or_else(EditEvents::new)
}

fn properties(app: &mut LoopcraftApp, ui: &mut Ui, _: &mut BodyCx<'_>, project: &Project, clip: usize, auto: &AutomationClip) {
    let lfo = auto.lfo;
    let set = |app: &mut LoopcraftApp, params: Value| app.exec("automation.lfo", of(clip, params));

    // What the song hears, over the drawn curve: the whole clip at a glance.
    let line = autocurve::line(project, clip, "autoprops.preview", Tick::ZERO);
    let length = auto.end().max(project.bar_ticks());
    let _ = TimelineView::new("Preview", Bind::kept(), grid::format(), grid::tick(length as f32))
        .strip()
        .fitted(Bind::given(true))
        .id_salt(("autoprops", clip))
        .show(ui, |ui, _| ClipLane::new(&[]).track(CURVE_TRACK).tool(None).lines(&no_clip_line, Some(line.info())).label("Automation curve").show(ui));

    // The LFO: its switch and wave, and how it is timed.
    let _ = Row::new().show(ui, |ui, _| {
        let on = Switch::new(Bind::given(lfo.on))
            .look(SwitchLook::Lamp)
            .label("LFO")
            .automation_key("autoprops.lfo.on")
            .tooltip("LFO: an oscillation on top of the drawn curve")
            .show(ui);
        if let Some(on) = on.value() {
            set(app, json!({"on": on}));
        }
        let shapes: Vec<Entry<usize>> = LfoShape::ALL.iter().enumerate().map(|(n, shape)| Entry::new(n, shape.label())).collect();
        let current = LfoShape::ALL.iter().position(|shape| *shape == lfo.shape).unwrap_or_default();
        let picked = Select::new("LFO shape", Bind::given(current), &shapes).automation_key("autoprops.lfo.shape").tooltip("The LFO's wave").show(ui);
        if let Some(shape) = picked.value().and_then(|n| LfoShape::ALL.get(*n)) {
            set(app, json!({"shape": shape}));
        }
        let sync = ToggleButton::new("Sync", Bind::given(lfo.sync))
            .automation_key("autoprops.lfo.sync")
            .tooltip("Timed by the song's beats; off, by the clock in Hz")
            .show(ui);
        if let Some(sync) = sync.value() {
            set(app, json!({"sync": sync}));
        }
        let multiply = ToggleButton::new("Multiply", Bind::given(lfo.multiply))
            .automation_key("autoprops.lfo.multiply")
            .tooltip("Multiply: the LFO takes away from the drawn curve instead of swinging about it")
            .show(ui);
        if let Some(multiply) = multiply.value() {
            set(app, json!({"multiply": multiply}));
        }
    });

    // Rate, depth and phase.
    let _ = Row::new().show(ui, |ui, _| {
        if lfo.sync {
            let beats: Vec<Entry<usize>> = LFO_BEATS.iter().enumerate().map(|(n, beats)| Entry::new(n, beats_label(*beats))).collect();
            let current = LFO_BEATS.iter().position(|beats| *beats == lfo.beats).unwrap_or_default();
            let picked =
                Select::new("Rate", Bind::given(current), &beats).automation_key("autoprops.lfo.beats").tooltip("How long one cycle of the LFO takes").show(ui);
            if let Some(beats) = picked.value().and_then(|n| LFO_BEATS.get(*n)) {
                set(app, json!({"beats": beats}));
            }
        } else {
            let turned = dial(ui, "autoprops.lfo.hz", "Rate", hz_knob(lfo.hz), hz_knob(2.0), &format!("{:.2} Hz", lfo.hz), "How fast the LFO runs");
            for (at, drag) in gesture::steps(&turned, LFO_DRAG) {
                set(app, autocurve::merged(json!({"hz": knob_hz(at as f32)}), &drag));
            }
        }
        let turned = dial(ui, "autoprops.lfo.depth", "Depth", lfo.depth, 0.5, &format!("{:.0}%", lfo.depth * 100.0), "How far the LFO swings");
        for (depth, drag) in gesture::steps(&turned, LFO_DRAG) {
            set(app, autocurve::merged(json!({"depth": depth}), &drag));
        }
        let turned = dial(ui, "autoprops.lfo.phase", "Phase", lfo.phase, 0.0, &format!("{:.0}°", lfo.phase * 360.0), "Where in its cycle the LFO starts");
        for (phase, drag) in gesture::steps(&turned, LFO_DRAG) {
            set(app, autocurve::merged(json!({"phase": phase}), &drag));
        }
    });
}

#[cfg(test)]
mod tests {
    use egui::{Modifiers, PointerButton, Pos2, pos2, vec2};
    use loopcraft_engine::Session;
    use loopcraft_project::{AutoPoint, CurveMode};

    use super::*;
    use crate::rig::Rig;

    /// The app on a tempo curve from 0.2 up to 0.8 and down to 0.4 over two bars, placed at the
    /// start of the first playlist track.
    trait Curve: Sized {
        fn new() -> Self {
            Self::paced(0.25)
        }
        /// As [`Curve::new`], with `step` seconds from one frame to the next.
        fn paced(step: f32) -> Self;
        fn clip(&self) -> &AutomationClip;
        fn ticks(&self) -> Vec<u32>;
        fn state(&self) -> &loopcraft_engine::autoedit::State;
        fn in_playlist(&self, tick: f32, level: f32) -> Pos2;
    }

    impl Curve for Rig {
        fn paced(step: f32) -> Rig {
            let mut session = Session::default();
            session.view.browser = false;
            session.execute("automation.add", &json!({"target": {"type": "tempo"}, "place": true, "points": [[0, 0.2], [384, 0.8], [768, 0.4]]})).unwrap();
            Rig::with(session, step)
        }

        fn clip(&self) -> &AutomationClip {
            &self.h.state().session.project.automation[0]
        }

        fn ticks(&self) -> Vec<u32> {
            self.clip().points.iter().map(|pt| pt.tick).collect()
        }

        fn state(&self) -> &loopcraft_engine::autoedit::State {
            &self.h.state().session.view.automation
        }

        /// Where the playlist draws it: the clip spans the curve's two bars, its levels the clip's height.
        fn in_playlist(&self, tick: f32, level: f32) -> Pos2 {
            let clip = self.rect("playlist.clip.0");
            pos2(clip.left() + tick * clip.width() / 768.0, clip.bottom() - level * clip.height())
        }
    }

    /// Where the editor draws a tick and a level, read off the open editor on the starting curve:
    /// the line's first and third keys (ticks 0 and 768) give the time axis, its first and second
    /// keys (levels 0.2 and 0.8) the levels.
    struct Place {
        zero: f32,
        per_tick: f32,
        low: f32,
        per_level: f32,
    }

    impl Place {
        fn of(rig: &Rig) -> Place {
            eprintln!("DIAG the_editor_draws_bends_selects_and_types_levels: keys {:?}", rig.keys("autoedit"));
            let [first, second, third] = ["kf.0", "kf.1", "kf.2"].map(|key| rig.rect(&format!("autoedit.curve.{key}")).center());
            Place { zero: first.x, per_tick: (third.x - first.x) / 768.0, low: first.y, per_level: (second.y - first.y) / 0.6 }
        }

        fn at(&self, tick: f32, level: f32) -> Pos2 {
            pos2(self.zero + tick * self.per_tick, self.low + (level - 0.2) * self.per_level)
        }
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.02
    }

    #[test]
    fn the_editor_draws_bends_selects_and_types_levels() {
        let mut rig = Rig::new();
        rig.run("automation.edit", json!({"automation": 0}));
        let place = Place::of(&rig);
        // The pencil: a click adds a point on the grid, a drag on a point moves it.
        rig.click_at(place.at(1150.0, 0.6), json!({}));
        assert!(rig.ticks() == [0, 384, 768, 1152] && close(rig.clip().points[3].value, 0.6), "{:?}", rig.clip().points);
        rig.drag(place.at(384.0, 0.8), place.at(470.0, 0.5));
        assert!(rig.ticks()[1] == 480 && close(rig.clip().points[1].value, 0.5), "{:?}", rig.clip().points);

        // The handle half way along a stretch bends it: the curve follows the pointer. A right-click straightens it.
        let (from, to) = (place.at(240.0, 0.35), place.at(240.0, 0.25));
        rig.drag(from, to);
        assert!(rig.clip().points[0].tension > 0.2 && close(rig.clip().curve_at(240.0).unwrap(), 0.25), "{:?}", rig.clip().points[0]);
        rig.click_at(to, json!({"button": "secondary"}));
        assert_eq!(rig.clip().points[0].tension, 0.0);

        // A point's menu: the shape of the stretch after it, its level typed in the target's units, copied and pasted.
        let (first, second) = (place.at(0.0, 0.2), place.at(480.0, 0.5));
        rig.pick(second, "autoedit.point", "mode.hold");
        assert_eq!(rig.clip().points[1].mode, CurveMode::Hold);
        rig.pick(second, "autoedit.point", "typeValue");
        rig.send("ui.key", json!({"key": "A", "ctrl": true}));
        rig.send("ui.text", json!({"text": "138 BPM"}));
        rig.send("ui.key", json!({"key": "Enter"}));
        assert!(close(rig.clip().points[1].value, 0.25), "{:?} ({})", rig.clip().points[1], rig.h.state().status);
        let second = place.at(480.0, 0.25);
        rig.pick(second, "autoedit.point", "copyValue");
        rig.pick(first, "autoedit.point", "pasteValue");
        assert_eq!(rig.clip().points[0].value, rig.clip().points[1].value);
        rig.pick(place.at(0.0, 0.25), "autoedit.point", "delete");
        assert_eq!(rig.ticks(), [480, 768, 1152]);

        // The line tool lays a straight line over what was under it.
        rig.click("autoedit.tool.line");
        rig.drag(place.at(600.0, 0.9), place.at(1000.0, 0.1));
        assert_eq!((rig.ticks(), rig.state().tool), (vec![480, 600, 1008, 1152], Tool::Line));
        // The pencil writes a point on every grid line it passes, as one step to undo.
        rig.click("autoedit.tool.draw");
        let steps = rig.h.state().session.history().0.len();
        rig.drag(place.at(1200.0, 0.2), place.at(1400.0, 0.6));
        let drawn: Vec<AutoPoint> = rig.clip().points.iter().copied().filter(|pt| pt.tick >= 1200).collect();
        assert_eq!(drawn.iter().map(|pt| pt.tick).collect::<Vec<_>>(), (1200..=1392).step_by(24).collect::<Vec<_>>());
        assert!(drawn.windows(2).all(|w| w[0].value < w[1].value) && close(drawn[0].value, 0.2) && close(drawn[8].value, 0.6), "{drawn:?}");
        assert_eq!(rig.h.state().session.history().0.len(), steps + 1);

        // Select: a box takes the points inside it, and a drag on one of them moves them all.
        rig.click("autoedit.tool.select");
        rig.drag(place.at(550.0, 1.0), place.at(1050.0, 0.0));
        assert_eq!(rig.state().selected, [1, 2]);
        rig.drag(place.at(600.0, 0.9), place.at(650.0, 0.85));
        let moved = &rig.clip().points;
        assert!((moved[1].tick, moved[2].tick) == (648, 1056) && close(moved[1].value, 0.85) && close(moved[2].value, 0.05), "{moved:?}");
        // The keys work on the selection: Delete takes it away, Ctrl+A takes everything.
        rig.send("ui.key", json!({"key": "Delete"}));
        assert_eq!((rig.ticks().len(), rig.state().selected.len()), (11, 0));
        rig.send("ui.key", json!({"key": "A", "ctrl": true}));
        assert_eq!(rig.state().selected.len(), 11);
        let before: Vec<f32> = rig.clip().points.iter().map(|pt| pt.value).collect();
        rig.click("autoedit.flipV");
        assert!(rig.clip().points.iter().zip(&before).all(|(now, was)| close(now.value, 1.0 - was)));
        rig.click("autoedit.simplify");
        assert!(rig.ticks().len() < 6, "the pencil's ramp is two points again: {:?}", rig.ticks());
        rig.click("autoedit.snap");
        assert!(!rig.state().snap);

        // The LFO key opens the clip's properties, where the LFO is set.
        rig.click("autoedit.lfo");
        assert_eq!(rig.state().props, Some(0));
        for key in ["on", "sync", "multiply"] {
            rig.click(&format!("autoprops.lfo.{key}"));
        }
        rig.click("autoprops.lfo.shape");
        rig.click("autoprops.lfo.shape.3");
        let lfo = rig.clip().lfo;
        assert!(lfo.on && !lfo.sync && lfo.multiply && lfo.shape == LfoShape::Square, "{lfo:?}");
        // Unsynced, the rate is a dial in Hz; synced, a choice of beats.
        let knob = rig.rect("autoprops.lfo.hz").center();
        rig.drag(knob, knob - vec2(0.0, 40.0));
        assert!(rig.clip().lfo.hz > 2.5);
        rig.click("autoprops.lfo.sync");
        rig.click("autoprops.lfo.beats");
        rig.click("autoprops.lfo.beats.0");
        assert_eq!(rig.clip().lfo.beats, LFO_BEATS[0]);
        for command in ["automation.props", "automation.edit"] {
            rig.run(command, json!({"open": false}));
        }
        assert!(!rig.has("autoedit.curve") && rig.keys("autoedit.").is_empty() && rig.keys("autoprops.").is_empty());
    }

    #[test]
    fn the_playlist_bends_curves_opens_point_menus_and_the_editor() {
        // At a screen's pace: a double-click is two clicks within a third of a second.
        let mut rig = Rig::paced(1.0 / 60.0);
        // A point's menu opens on a right-click; Delete is in it.
        let top = rig.in_playlist(384.0, 0.8);
        rig.click_at(top, json!({"button": "secondary"}));
        eprintln!(
            "DIAG the_playlist_bends_curves_opens_point_menus_and_the_editor: at {top:?} kf1 {:?} kf0 {:?} clip {:?} menu {:?} point {:?} keys {:?}",
            rig.rect("playlist.clip0.curve.kf.1"),
            rig.rect("playlist.clip0.curve.kf.0"),
            rig.rect("playlist.clip.0"),
            rig.app().playlist.clip_menu.is_some(),
            rig.app().curves.menu,
            rig.keys("playlist.").into_iter().filter(|k| k.contains("menu") || k.contains("point") || k.contains("curve")).collect::<Vec<_>>()
        );
        rig.click("playlist.point.mode");
        rig.click("playlist.point.mode.smooth");
        assert_eq!(rig.clip().points[1].mode, CurveMode::Smooth);
        rig.pick(top, "playlist.point", "delete");
        assert_eq!(rig.ticks(), [0, 768]);
        // The handle of the stretch that is left bends it; a right-click on it straightens it.
        let (from, to) = (rig.in_playlist(384.0, 0.3), rig.in_playlist(384.0, 0.95));
        rig.drag(from, to);
        assert!(rig.clip().points[0].tension < -0.2, "{:?}", rig.clip().points[0]);
        let handle = rig.in_playlist(384.0, rig.clip().curve_at(384.0).unwrap());
        rig.click_at(handle, json!({"button": "secondary"}));
        assert_eq!((rig.clip().points[0].tension, rig.h.state().session.project.clips.len()), (0.0, 1));

        // The clip menu leads to the properties and the editor.
        let empty = rig.in_playlist(192.0, 0.9);
        rig.click_at(empty, json!({"button": "secondary", "alt": true}));
        rig.click("playlist.menu.properties");
        assert_eq!(rig.state().props, Some(0));
        rig.run("automation.props", json!({"open": false}));
        // A click on the clip adds a point; a double-click opens the editor instead, and leaves none behind.
        rig.click_at(empty, json!({}));
        assert_eq!(rig.ticks().len(), 3);
        let other = rig.in_playlist(576.0, 0.9);
        for click in 0..2 {
            // Each event takes a frame: the clicks are a twentieth of a second apart.
            rig.h.event(egui::Event::PointerMoved(other));
            for pressed in [true, false] {
                rig.h.event(egui::Event::PointerButton { pos: other, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
            }
            rig.h.step();
            assert_eq!(rig.ticks().len(), 4 - click, "the first click adds a point, the second takes it back");
        }
        rig.h.run_steps(3);
        assert_eq!((rig.ticks().len(), rig.state().clip), (3, Some(0)));
        assert!(rig.has("autoedit.curve"));
    }
}
