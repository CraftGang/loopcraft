//! The channel rack: a header with the group filter, then one row per instrument with mute, pan,
//! volume, mixer routing, the channel button (drag it to reorder), the selection light and the
//! step sequencer (or a miniature of the piano roll when the channel has melodic notes), and
//! under the rows the graph editor: a bar per step of the selected channel. Files and
//! instruments dragged out of the browser land on a row or between two.

use std::sync::Arc;

use craft::audio::ui::step_lane::{BeatGroups, StepCells, StepEdit, StepFace, StepLane, StepValue};
use craft::behavior::{DropOperation, EditEvents, NavShape, Roving, Sense};
use craft::ui::buttons::{Button, ButtonOutput, IconButton, ToggleButton};
use craft::ui::choice::{GroupStyle, Switch, SwitchLook};
use craft::ui::contract::{Bind, Common, Component, Container, ContainerProps, Cx, Entry, Gap, Props as _, Role, Show as _, ShowContainer as _, Trigger};
use craft::ui::display::{Divider, Lamp, Picture};
use craft::ui::layout::RowAlign;
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::ThumbAspect;
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::pickers::Select;
use craft::ui::primitives::{ContentPainterCx, PaintShape};
use craft::ui::runtime::drag::{self, DragPreview, DropMark, DropTarget, DropZone};
use craft::ui::runtime::env::{WheelScope, with_env};
use craft::ui::runtime::measure;
use craft::ui::style::{DataColor, StyleCx};
use craft::ui::text::{NumberFace, NumberField};
use craft::ui::value_drag::{AngleDial, DialDrag, DialFill, DialSize};
use egui::{CornerRadius, Pos2, Rect, Response, Ui, pos2, vec2};
use loopcraft_audio::channel::{MAX_EVENTS, Played, expand};
use loopcraft_engine::{Session, steps};
use loopcraft_project::{Channel, ClipSource, Note, PluginKind, Project, ROOT_KEY, STEP, drum_pads};
use serde_json::{Value, json};

use crate::dialogs::Then;
use crate::glyphs::Icon;
use crate::payload::DragPayload;
use crate::widgets::built_apart;
use crate::{FileDialog, LoopcraftApp, PluginTarget, gesture, mixer, widgets};

/// The lengths the header's length control steps through, in bars; 0 follows the notes.
const LENGTHS: [u32; 5] = [0, 1, 2, 4, 8];
/// The most steps a row shows (four bars of 4/4); longer patterns are edited in the piano roll.
const MAX_STEPS: u32 = 64;

/// The row's lit steps as a bit mask, when its notes are steps: none longer than a step and no
/// two in one cell, at any key and however late within the cell. `None` means melodic notes,
/// which the row shows as a miniature of the piano roll.
fn step_mask(notes: &[Note]) -> Option<u64> {
    notes.iter().try_fold(0u64, |mask, n| {
        // Steps past the last one a row can show have no bit, and nothing to collide with.
        let bit = 1u64.checked_shl(n.start / STEP).unwrap_or(0);
        (n.len <= STEP && mask & bit == 0).then_some(mask | bit)
    })
}

/// What the graph editor's bars edit.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum Graph {
    #[default]
    Velocity,
    Pan,
    Pitch,
    Shift,
}

impl Graph {
    const ALL: [Graph; 4] = [Graph::Velocity, Graph::Pan, Graph::Pitch, Graph::Shift];

    /// The label, and the `step.set` parameter it stands for.
    fn names(self) -> (&'static str, &'static str) {
        match self {
            Graph::Velocity => ("Velocity", "velocity"),
            Graph::Pan => ("Pan", "pan"),
            Graph::Pitch => ("Pitch", "pitch"),
            Graph::Shift => ("Shift", "shift"),
        }
    }

    /// Whether bars grow from a centre line.
    fn bipolar(self) -> bool {
        matches!(self, Graph::Pan | Graph::Pitch)
    }

    /// The note's value as a fraction of the bar's height.
    fn frac(self, n: &Note) -> f32 {
        match self {
            Graph::Velocity => n.vel,
            Graph::Pan => (n.pan + 1.0) / 2.0,
            Graph::Pitch => (f32::from(n.key) - f32::from(ROOT_KEY) + 24.0) / 48.0,
            Graph::Shift => (n.start % STEP) as f32 / STEP as f32,
        }
        .clamp(0.0, 1.0)
    }

    /// A height on the bar as the parameter's own value.
    fn value(self, frac: f32) -> f32 {
        match self {
            Graph::Velocity | Graph::Shift => frac,
            Graph::Pan => frac * 2.0 - 1.0,
            Graph::Pitch => (frac * 48.0 - 24.0).round(),
        }
    }
}

/// The channels the rack shows, by index: all of them, or the ones in the group its filter names
/// (a group that is gone shows them all).
fn shown(session: &Session) -> Vec<usize> {
    let channels = &session.project.channels;
    let filter = session.view.rack.filter.as_deref().filter(|group| group.is_empty() || channels.iter().any(|c| c.group == *group));
    channels.iter().enumerate().filter(|(_, c)| filter.is_none_or(|group| c.group == group)).map(|(i, _)| i).collect()
}

/// The most keys of a chord one arpeggio runs over, as the renderer has it.
const MAX_CHORD: usize = 16;

/// The ids of the channels that play a note at `tick`: the ones with a note written under the
/// playhead, and the ones a written note reaches as the renderer plays it ([`expand`]: the
/// channels layered under its own, the steps of its arpeggio, its echoes). The row lights go by
/// the notes, not by what is heard, so they show a channel playing however it is mixed.
/// shortcut: swing and a channel's time offset are left out (a light is at most a fraction of a
/// step early), and an echo that outlasts its pattern or clip is not followed past the end.
fn sounding(session: &Session, tick: f64) -> Vec<u32> {
    let (project, tick) = (&session.project, tick.max(0.0));
    let channels = &project.channels;
    let (mut ids, mut events, mut chord) = (Vec::new(), Vec::with_capacity(MAX_EVENTS), Vec::with_capacity(MAX_CHORD));
    // The notes of a pattern written from `from` on, with the playhead `at` ticks into it.
    let mut pattern = |index: usize, from: u32, at: f64| {
        for (id, notes) in project.patterns.get(index).into_iter().flat_map(|p| &p.notes) {
            // A channel that is muted (or not the soloed one) plays none of its notes, layers and all.
            let Some((row, channel)) = channels.iter().enumerate().find(|(i, c)| c.id == *id && project.channel_audible(*i)) else { continue };
            let sounds = |n: &&Note| !n.muted && !n.slide;
            for n in notes.iter().filter(sounds).filter(|n| n.start >= from && f64::from(n.start) <= at) {
                chord.clear();
                if channel.settings.arp() != 0 {
                    // A chord is one arpeggio: its first note plays it, over the keys that start with it.
                    let mut together = notes.iter().filter(sounds).filter(|m| m.start == n.start);
                    if together.next().is_some_and(|first| !std::ptr::eq(first, n)) {
                        continue;
                    }
                    chord.extend(std::iter::once(n).chain(together).take(MAX_CHORD).map(|m| m.key));
                    chord.sort_unstable();
                    chord.dedup();
                }
                let seed = n.start.wrapping_mul(131).wrapping_add(*id);
                let played = Played { key: n.key, vel: n.vel, pan: n.pan, fine: n.fine.clamp(-100.0, 100.0) / 100.0, len: f64::from(n.len.max(1)), seed };
                events.clear();
                expand(channels, row, &played, &chord, &mut events);
                // A step lights for a whole sixteenth, however short its note.
                let lit = events.iter().filter(|e| {
                    let start = f64::from(n.start) + e.at;
                    start <= at && at < start + e.len.max(f64::from(STEP))
                });
                for id in lit.filter_map(|e| channels.get(e.channel)).map(|c| c.id) {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
        }
    };
    if !session.song_mode {
        pattern(session.pattern, 0, tick % f64::from(project.pattern_len(session.pattern).max(1)));
        return ids;
    }
    let mut audio = Vec::new();
    for clip in project.clips.iter().filter(|c| !c.muted && f64::from(c.start) <= tick && tick < f64::from(c.end())) {
        match clip.source {
            ClipSource::Pattern { index } => pattern(index, clip.offset, tick - f64::from(clip.start) + f64::from(clip.offset)),
            ClipSource::Audio { channel } => audio.push(channel),
            ClipSource::Automation { .. } => {}
        }
    }
    ids.extend(audio.into_iter().filter(|id| channels.iter().position(|c| c.id == *id).is_some_and(|i| project.channel_audible(i))));
    ids
}

/// What the rack's controls asked for in one pass, run once the pass's controls are all shown (a body that runs
/// twice, measuring first, asks twice; only the run that counts is applied).
enum Act {
    /// Runs a command.
    Run(&'static str, Value),
    /// Selects channel `channel` and opens the instrument of the channel with id `id`.
    Open { channel: usize, id: u32 },
    /// Asks for a text that the command takes as its `name`.
    Ask { title: &'static str, text: String, command: &'static str, params: Value },
    /// A row-menu item of channel `channel`: the channel is selected first, and a state file is picked before the
    /// command runs.
    Menu { channel: usize, command: &'static str, params: Value },
    /// The graph editor edits this.
    Graph(Graph),
}

/// Runs what the controls asked for. In a measuring run nothing runs; on a second pass of a frame the controls report
/// only that pass's own input, which is none, so nothing runs twice.
fn apply(app: &mut LoopcraftApp, ui: &Ui, acts: Vec<Act>) {
    if acts.is_empty() || !measure::effect(ui.ctx(), "rack::apply") {
        return;
    }
    for act in acts {
        match act {
            Act::Run(command, params) => {
                app.exec(command, params);
            }
            Act::Open { channel, id } => {
                app.exec("channel.select", json!({"channel": channel}));
                app.open_plugin(PluginTarget::Channel(id));
            }
            Act::Ask { title, text, command, params } => app.ask(title, &text, command, params),
            Act::Menu { channel, command, params } => {
                app.exec("channel.select", json!({"channel": channel}));
                // The state files are picked in the host's dialog; the answer runs the command with its `path`.
                match FileDialog::of_state(command) {
                    Some(dialog) => app.pick(dialog, Then::Run(command, params, false)),
                    None => {
                        app.exec(command, params);
                    }
                }
            }
            Act::Graph(kind) => app.rack_graph_kind = kind,
        }
    }
}

/// The rack's tools in its group header: the group filter, the swing, the pattern length and the graph editor's
/// switch.
pub fn tools(app: &mut LoopcraftApp, ui: &mut Ui) {
    #[cfg(test)]
    crate::tests_stack::diag_probe("rack tools");
    let project = app.session.project.clone();
    let pattern = app.session.pattern;
    let groups = steps::groups(&project);
    let options: Vec<String> = ["All", "Unsorted"].into_iter().chain(groups.iter().copied()).map(str::to_string).collect();
    let current = match app.session.view.rack.filter.as_deref() {
        None => 0,
        Some("") => 1,
        Some(group) => groups.iter().position(|name| *name == group).map_or(0, |n| n + 2),
    };
    let mut acts = Vec::new();
    // (How many of the channels it shows, when not all, is in its tooltip.)
    let count = shown(&app.session).len();
    let hint = if count < project.channels.len() {
        format!("Channel group: the channels the rack shows ({count} of {} channels)", project.channels.len())
    } else {
        "Channel group: the channels the rack shows".to_string()
    };
    let entries: Vec<Entry<usize>> = options.iter().enumerate().map(|(n, label)| Entry::new(n, label.clone()).key(n.to_string())).collect();
    let filter = Select::new("Channel group", Bind::given(current), &entries).automation_key("rack.filter").tooltip(hint).show(ui);
    if let Some(n) = filter.value().copied().filter(|n| *n != current) {
        let group = match n {
            0 => json!({}),
            1 => json!({"group": ""}),
            n => json!({"group": options.get(n)}),
        };
        acts.push(Act::Run("channel.filter", group));
    }

    #[cfg(test)]
    crate::tests_stack::diag_probe("rack tools swing");
    let swing = with_env(
        ui,
        |overrides| {
            overrides.values.set(DialSize::Small);
        },
        |ui| {
            #[cfg(test)]
            crate::tests_stack::diag_probe("rack tools swing env body");
            AngleDial::new(Bind::given(f64::from(project.swing)))
                .label("Swing")
                .range(0.0..=1.0)
                .step(0.01)
                .drag(DialDrag::Relative)
                .sweep(135.0)
                .fill(DialFill::FromStart)
                .value_text(format!("{:.0}%", project.swing * 100.0))
                .automation_key("rack.swing")
                .tooltip("Swing: how late every second step plays")
                .show(ui)
        },
    );
    for (amount, key) in gesture::steps(&swing.events, "rack.swing") {
        acts.push(Act::Run("transport.swing", json!({"amount": amount, "drag": key})));
    }

    let bars = project.pattern_len(pattern) / project.bar_ticks().max(1);
    let set = project.patterns.get(pattern).map_or(0, |pat| pat.bars);
    let bars_label = |bars: u32| format!("{bars} bar{}", if bars == 1 { "" } else { "s" });
    let shown_as = if set == 0 { format!("Auto {bars}") } else { bars_label(bars) };
    let hint = "Pattern length: click for the next of auto, 1, 2, 4 and 8 bars; right-click to choose. Auto follows the notes";
    let length = Button::new(shown_as).automation_key("rack.length").tooltip(hint).show(ui);
    // A length that is none of the steps (set by a command) goes back to auto.
    let mut wanted = length.clicked().then(|| LENGTHS.iter().position(|len| *len == set).and_then(|at| LENGTHS.get(at + 1)).copied().unwrap_or(0));
    let menu = Menu::context("Pattern length", &length.response).automation_key("rack.length.menu").show(ui, |ui, _| {
        let mut picked = None;
        for len in LENGTHS {
            let label = if len == 0 { "Auto: follow the notes".to_string() } else { bars_label(len) };
            if MenuItem::new(label).automation_key(format!("rack.length.menu.{len}")).enabled(len != set).show(ui).ran {
                picked = Some(len);
            }
        }
        picked
    });
    wanted = wanted.or(menu.inner.flatten());
    if let Some(len) = wanted {
        acts.push(Act::Run("pattern.length", json!({"pattern": pattern, "bars": len})));
    }

    // The flag is the app's, so the body shows the strip in the same frame as the click.
    let _ = ToggleButton::new("Graph editor: velocity, pan, pitch and shift of the selected channel's steps", Bind::bound(&mut app.rack_graph))
        .icon(Icon::Mixer.id())
        .icon_only()
        .automation_key("rack.graph")
        .show(ui);
    apply(app, ui, acts);
}

/// What the rack shows this pass, read from the app before the controls run, so the bodies borrow nothing of it.
struct RackView {
    project: Arc<Project>,
    pattern: usize,
    /// The channels on show, by index.
    rows: Vec<usize>,
    selected: Vec<usize>,
    /// The ids of the channels playing now.
    lit: Vec<u32>,
    /// The channel the rack is on.
    channel: usize,
    groups: Vec<String>,
    /// Steps a row shows.
    steps: u32,
    beats: BeatGroups,
    graph: bool,
    kind: Graph,
}

impl RackView {
    fn of(app: &LoopcraftApp) -> Self {
        let project = app.session.project.clone();
        let pattern = app.session.pattern;
        let beat = (project.beat_ticks() / STEP).max(1) as usize;
        let bar = (project.bar_ticks() / STEP).max(1) as usize;
        RackView {
            pattern,
            rows: shown(&app.session),
            selected: steps::selection(&app.session),
            lit: if app.transport.playing { sounding(&app.session, app.transport.tick) } else { Vec::new() },
            channel: app.session.channel,
            groups: steps::groups(&project).iter().map(|group| group.to_string()).collect(),
            // One step per sixteenth of the pattern's length, which is whole bars of the time signature.
            steps: (project.pattern_len(pattern) / STEP).clamp(1, MAX_STEPS),
            beats: BeatGroups::new(beat, bar),
            graph: app.rack_graph,
            kind: app.rack_graph_kind,
            project,
        }
    }

    /// What a row's own controls work on: the selection when the row is part of it.
    fn targets(&self, i: usize) -> Vec<usize> {
        if self.selected.contains(&i) { self.selected.clone() } else { vec![i] }
    }

    /// The notes channel `id` has in the pattern shown.
    fn notes_of(&self, id: u32) -> &[Note] {
        self.project.patterns.get(self.pattern).and_then(|pat| pat.notes.get(&id)).map_or(&[], Vec::as_slice)
    }
}

/// The rack's body: the rows, the graph editor when it is open, and the footer that adds a channel.
pub fn show(app: &mut LoopcraftApp, ui: &mut Ui) {
    let view = RackView::of(app);
    let body = Stack::new().show(ui, |ui, _| {
        #[cfg(test)]
        crate::tests_stack::diag_probe("rack stack body");
        let mut acts = Vec::new();
        let grid = RackGrid::new(view.steps as usize).show(ui, |ui, _| {
            #[cfg(test)]
            crate::tests_stack::diag_probe("rack grid body");
            let mut acts = Vec::new();
            // Only the rows in sight are built and described: the first row measures the height every row has,
            // and a row wholly out of the visible region is left as that much room.
            let mut row_height: Option<f32> = None;
            for &i in &view.rows {
                if let Some(ch) = view.project.channels.get(i) {
                    let (top, view_rect) = (ui.cursor().top(), ui.clip_rect());
                    if let Some(height) = row_height
                        && (top > view_rect.bottom() || top + height < view_rect.top())
                    {
                        ui.allocate_space(egui::vec2(ui.available_width(), height));
                        continue;
                    }
                    acts.extend(row(ui, &view, i, ch));
                    if row_height.is_none() {
                        row_height = Some((ui.cursor().top() - top).max(1.0));
                    }
                }
            }
            acts
        });
        acts.extend(grid.inner.into_iter().flatten());
        if view.graph {
            acts.extend(graph(ui, &view));
        }
        acts.extend(footer(ui));
        acts
    });
    apply(app, ui, body.inner.unwrap_or_default());
}

/// One row of the rack: channel `i`'s controls, then its steps or its notes' miniature.
fn row(ui: &mut Ui, view: &RackView, i: usize, ch: &Channel) -> Vec<Act> {
    #[cfg(test)]
    crate::tests_stack::diag_probe("rack row");
    let shown = built_apart(|| Row::new().align(RowAlign::Center)).show(ui, |ui, _| {
        #[cfg(test)]
        crate::tests_stack::diag_probe("rack row body");
        let mut acts = Vec::new();
        let id = |what: &str| format!("rack.{i}.{what}");
        // To a screen reader every control of a row leads with the channel's name.
        let named = |what: &str| format!("{}, {what}", ch.name);

        let audible = view.project.channel_audible(i);
        let mute = Switch::new(Bind::given(audible))
            .look(SwitchLook::Lamp)
            .label(named("audible"))
            .automation_key(id("mute"))
            .tooltip("Mute: click to mute, right-click to solo")
            .show(ui);
        if mute.value().is_some() {
            acts.push(Act::Run("channel.set", json!({"channels": view.targets(i), "muted": !ch.muted})));
        }
        let solo = Menu::context(named("solo"), &mute.response)
            .automation_key(id("mute.menu"))
            .show(ui, |ui, _| MenuItem::new(if ch.solo { "Unsolo" } else { "Solo" }).automation_key(id("mute.menu.solo")).show(ui).ran);
        if solo.inner.unwrap_or(false) {
            acts.push(Act::Run("channel.set", json!({"channels": view.targets(i), "solo": !ch.solo})));
        }

        let pan = AngleDial::new(Bind::given(f64::from(ch.pan)))
            .label(named("panning"))
            .range(-1.0..=1.0)
            .step(0.01)
            .drag(DialDrag::Relative)
            .sweep(135.0)
            .fill(DialFill::FromCentre)
            .value_text(mixer::pan_reading(ch.pan))
            .automation_key(id("pan"))
            .tooltip("Channel panning")
            .show(ui);
        for (v, key) in gesture::steps(&pan.events, &id("pan")) {
            acts.push(Act::Run("channel.set", json!({"channel": i, "pan": v, "drag": key})));
        }
        let menu = Menu::context(named("panning"), &pan.response)
            .automation_key(id("pan.menu"))
            .show(ui, |ui, _| mixer::target_menu(ui, &id("pan"), json!({"type": "channel-pan", "channel": ch.id})));
        acts.extend(menu.inner.flatten().map(|(command, params)| Act::Run(command, params)));

        let volume = AngleDial::new(Bind::given(f64::from(ch.volume)))
            .label(named("volume"))
            .range(0.0..=1.0)
            .step(0.01)
            .drag(DialDrag::Relative)
            .sweep(135.0)
            .fill(DialFill::FromStart)
            .value_text(format!("{:.0}%", ch.volume * 100.0))
            .automation_key(id("volume"))
            .tooltip("Channel volume")
            .show(ui);
        for (v, key) in gesture::steps(&volume.events, &id("volume")) {
            acts.push(Act::Run("channel.set", json!({"channel": i, "volume": v, "drag": key})));
        }
        let menu = Menu::context(named("volume"), &volume.response)
            .automation_key(id("volume.menu"))
            .show(ui, |ui, _| mixer::target_menu(ui, &id("volume"), json!({"type": "channel-volume", "channel": ch.id})));
        acts.extend(menu.inner.flatten().map(|(command, params)| Act::Run(command, params)));

        let last = view.project.mixer.len().saturating_sub(1);
        // The wheel turns the routing box under the pointer, focused or not.
        let insert = with_env(
            ui,
            |overrides| overrides.wheel = Some(WheelScope::Free),
            |ui| {
                NumberField::new(named("mixer track"), Bind::given(Some(ch.insert as f64)))
                    .range(0.0..=last as f64)
                    .step(1.0)
                    .floor_text("—")
                    .face(NumberFace::Readout)
                    .scrub_axis(craft::behavior::Axis::Y)
                    .automation_key(id("insert"))
                    .tooltip("Target mixer track: drag up or down, or turn the wheel; — is the master")
                    .show(ui)
            },
        );
        for (v, key) in gesture::steps(&insert.edit.events, &id("insert")) {
            let target = v.map(|v| (v.round().max(0.0) as usize).min(last));
            if let Some(target) = target.filter(|target| *target != ch.insert) {
                acts.push(Act::Run("channel.set", json!({"channel": i, "insert": target, "drag": key})));
            }
        }

        acts.extend(channel_button(ui, view, i, ch));
        Lamp::new(named("playing"), if view.lit.contains(&ch.id) { 1.0 } else { 0.0 }).show(ui);

        let on = view.selected.contains(&i);
        let select = Button::new(named("selected"))
            .painted("")
            .tight()
            .selected(on)
            .automation_key(id("select"))
            .tooltip("Channel selector: click to select, Ctrl+click to add or take away, Shift+click up to here, right-click for all")
            .show(ui);
        if let Some(picked) = selection(view, i, &select) {
            // The row clicked takes the focus, unless the click took it out of the selection.
            acts.push(Act::Run("channel.selectMany", json!({"channels": picked, "channel": picked.contains(&i).then_some(i)})));
        }

        let notes = view.notes_of(ch.id);
        match step_mask(notes) {
            Some(mask) => {
                let bools: Vec<bool> = (0..view.steps).map(|step| mask >> step & 1 == 1).collect();
                let lane = StepLane::new(format!("{}, channel {}", ch.name, i + 1), StepCells::Toggles(&bools))
                    .beats(view.beats)
                    .automation_key(format!("rack.{i}"))
                    .tooltip("Step: click or drag across to switch on, with the right button to switch off")
                    .show(ui);
                for (edit, key) in lane.edit.map(|edit| gesture::steps(&EditEvents::from(edit), &format!("rack.{i}.steps"))).unwrap_or_default() {
                    for (step, value) in edit.changed {
                        if let StepValue::On(on) = value {
                            acts.push(Act::Run("channel.step", json!({"channel": i, "step": step, "on": on, "drag": key})));
                        }
                    }
                }
            }
            None => {
                let project = Arc::clone(&view.project);
                let (pattern, color) = (view.pattern, egui::Color32::from(widgets::srgba_of(ch.color)));
                let aspect = ThumbAspect::from_ratio(view.steps as f32 / 4.0);
                let miniature = Picture::painter(named("notes"), aspect, move |cx, rect| mini_notes(cx, rect, &project, pattern, Some(ch.id), color));
                let notes = Button::new(named("notes"))
                    .painted("")
                    .picture(aspect, miniature)
                    .automation_key(id("notes"))
                    .tooltip("Click to edit these notes in the piano roll")
                    .show(ui);
                if notes.clicked() {
                    acts.push(Act::Run("channel.select", json!({"channel": i})));
                    acts.push(Act::Run("view.pianoRoll", json!({"open": true})));
                }
            }
        }
        acts
    });
    let mut acts = shown.inner.unwrap_or_default();
    // The row takes drops over its own rect as laid out; a measuring run has no place to take one at.
    if measure::effect(ui.ctx(), "rack::row_drop") {
        let next = view.rows.iter().skip_while(|row| **row != i).nth(1).copied().unwrap_or(i + 1);
        let target = RowDrop { rect: shown.output.rect, channel: i, kind: ch.plugin.kind, next };
        let (owner, zone) = (shown.output.id.with("drop"), DropZone::new(ui.layer_id(), target.rect));
        let payload = drag::zone_target::<DragPayload, _>(ui, owner, zone, &target);
        let moved = drag::zone_target::<RowMove, _>(ui, owner, zone, &target);
        acts.extend(payload.or(moved).map(|dropped| Act::Run(dropped.command, dropped.params)));
    }
    acts
}

/// The rows the selector's click picks, or `None` when it was not clicked: right-click picks all the rows on show (again,
/// back to this one), Shift+click the rows from the focused one to this, Ctrl+click adds or takes this one away (never
/// leaving none), and a plain click this one alone.
fn selection(view: &RackView, i: usize, select: &ButtonOutput) -> Option<Vec<usize>> {
    let selected = &view.selected;
    if select.context {
        return Some(if view.rows.iter().all(|row| selected.contains(row)) { vec![i] } else { view.rows.clone() });
    }
    if !select.clicked() {
        return None;
    }
    if select.mods.shift {
        let (from, to) = (view.channel.min(i), view.channel.max(i));
        return Some(view.rows.iter().copied().filter(|row| (from..=to).contains(row)).collect());
    }
    if select.mods.cmd {
        let kept: Vec<usize> = selected.iter().copied().filter(|row| *row != i).collect();
        return Some(if selected.contains(&i) { kept } else { selected.iter().copied().chain([i]).collect() }).filter(|rows| !rows.is_empty());
    }
    Some(vec![i])
}

/// The channel button of row `i`: a click selects the channel and opens its instrument, a drag moves the row where
/// the line shows (a `RowMove` drag that the rack's grid takes), and a right-click opens the row menu.
fn channel_button(ui: &mut Ui, view: &RackView, i: usize, ch: &Channel) -> Vec<Act> {
    let mut acts = Vec::new();
    let name = Button::new(format!("{}, channel {}", ch.name, i + 1))
        .painted(ch.name.clone())
        .selected(view.channel == i)
        .drag_source(RowMove(i), DragPreview::Named(ch.name.clone().into()))
        .automation_key(format!("rack.{i}.name"))
        .tooltip("Channel: click to open the instrument, drag up or down to move it, right-click for more")
        .show(ui);
    if name.clicked() {
        acts.push(Act::Open { channel: i, id: ch.id });
    }
    let menu = format!("rack.{i}.menu");
    let picked = Menu::context(format!("{}, channel {}", ch.name, i + 1), &name.response)
        .automation_key(menu.clone())
        .show(ui, |ui, _| row_menu(ui, view, i, ch, &menu));
    match picked.inner.flatten() {
        Some(RowPick::Run(command, params)) => acts.push(Act::Menu { channel: i, command, params }),
        Some(RowPick::Rename) => acts.push(Act::Ask { title: "Rename channel", text: ch.name.clone(), command: "channel.set", params: json!({"channel": i}) }),
        Some(RowPick::NewGroup) => {
            acts.push(Act::Ask { title: "New channel group", text: String::new(), command: "channel.group", params: json!({"channels": view.targets(i)}) })
        }
        None => {}
    }
    acts
}

/// What the row menu picked.
enum RowPick {
    Run(&'static str, Value),
    Rename,
    NewGroup,
}

/// The rows of channel `i`'s menu `menu`; the item picked.
fn row_menu(ui: &mut Ui, view: &RackView, i: usize, ch: &Channel, menu: &str) -> Option<RowPick> {
    let project = &view.project;
    let targets = view.targets(i);
    let mut picked = None;
    let item = |ui: &mut Ui, key: &str, label: &str| MenuItem::new(label.to_string()).automation_key(format!("{menu}.{key}")).show(ui).ran;
    if item(ui, "rename", "Rename…") {
        picked = Some(RowPick::Rename);
    }
    if let Some(color) = widgets::color_menu(ui, menu, ch.color) {
        picked = Some(RowPick::Run("channel.set", json!({"channels": targets, "color": color})));
    }
    let mut moved = None;
    Menu::submenu_row_keyed(ui, "Move to group", format!("{menu}.group"), true, None, |ui, _| {
        for (n, group) in ["Unsorted"].into_iter().chain(view.groups.iter().map(String::as_str)).enumerate() {
            if MenuItem::new(group.to_string()).automation_key(format!("{menu}.group{n}")).show(ui).ran {
                moved = Some(RowPick::Run("channel.group", json!({"channels": targets, "group": if n == 0 { "" } else { group }})));
            }
        }
        Divider::horizontal().show(ui);
        if MenuItem::new("New group…").automation_key(format!("{menu}.newGroup")).show(ui).ran {
            moved = Some(RowPick::NewGroup);
        }
    });
    picked = moved.or(picked);
    // The channels layered under this one, by index, and with the selected ones added.
    let layer: Vec<usize> = ch.settings.layer.iter().filter_map(|child| project.channels.iter().position(|c| c.id == *child)).collect();
    let layered: Vec<usize> = layer.iter().chain(&view.selected).copied().filter(|child| *child != i).collect();
    for (label, command, params) in [
        ("", "", json!(null)),
        ("Piano roll", "view.pianoRoll", json!({"open": true})),
        ("", "", json!(null)),
        ("Fill each 2 steps", "channel.fillSteps", json!({"channel": i, "every": 2})),
        ("Fill each 4 steps", "channel.fillSteps", json!({"channel": i, "every": 4})),
        ("Rotate left", "step.rotate", json!({"channel": i, "by": -1})),
        ("Rotate right", "step.rotate", json!({"channel": i, "by": 1})),
        ("Randomize", "step.randomize", json!({"channel": i, "density": 0.4})),
        ("", "", json!(null)),
        ("Copy steps", "step.copyRow", json!({"channel": i})),
        ("Paste steps", "step.pasteRow", json!({"channel": i})),
        ("Clear steps", "step.clear", json!({"channel": i})),
        ("Clear notes in this pattern", "note.clear", json!({"channel": i})),
        ("", "", json!(null)),
        ("Layer selected channels under this one", "channel.layer", json!({"channel": i, "children": layered})),
        ("Clear layer", "channel.layer", json!({"channel": i, "children": []})),
        ("", "", json!(null)),
        // With the row among several selected ones, these work on them all.
        ("Route to free mixer track", "channel.routeToFree", json!({"channels": targets})),
        ("Move up", "channel.moveUp", json!({"channels": targets})),
        ("Move down", "channel.moveDown", json!({"channels": targets})),
        ("Clone", "channel.clone", json!({"channels": targets})),
        ("Delete", "channel.remove", json!({"channels": targets})),
        ("", "", json!(null)),
        ("Save state…", "channel.saveState", json!({"channel": i})),
        ("Load state…", "channel.loadState", json!({"channel": i})),
    ] {
        if label.is_empty() {
            Divider::horizontal().show(ui);
        } else if item(ui, &widgets::menu_id(label), label) {
            picked = Some(RowPick::Run(command, params));
        }
    }
    // A kit comes apart into a sampler channel a pad.
    if ch.plugin.kind == PluginKind::DrumPads && item(ui, "splitKitIntoChannels", "Split kit into channels") {
        picked = Some(RowPick::Run("pads.toChannels", json!({"channel": i})));
    }
    // Several samplers with a sample, selected together, go into one kit, a pad each.
    let one_shots = targets.iter().all(|c| project.channels.get(*c).is_some_and(|ch| ch.plugin.kind == PluginKind::Sampler && !ch.plugin.sample.is_empty()));
    if (2..=drum_pads::PADS).contains(&targets.len()) && one_shots && item(ui, "makeADrumKitOfTheSelected", "Make a drum kit of the selected") {
        picked = Some(RowPick::Run("pads.fromChannels", json!({"channels": targets})));
    }
    picked
}

/// The graph editor: what the bars edit, then a bar per step of the selected channel.
fn graph(ui: &mut Ui, view: &RackView) -> Vec<Act> {
    let shown = built_apart(|| Row::new().align(RowAlign::Center)).show(ui, |ui, _| {
        let mut acts = Vec::new();
        let kind = view.kind;
        // The entries stand for the kinds by their place in `Graph::ALL`.
        let current = Graph::ALL.iter().position(|g| *g == kind).unwrap_or(0);
        let entries: Vec<Entry<usize>> = Graph::ALL.iter().enumerate().map(|(n, g)| Entry::new(n, g.names().0).key(g.names().1)).collect();
        let picked = Select::new("What the graph's bars edit", Bind::given(current), &entries).automation_key("rack.graph.kind").show(ui);
        if let Some(g) = picked.value().copied().filter(|n| *n != current).and_then(|n| Graph::ALL.get(n)) {
            acts.push(Act::Graph(*g));
        }
        let channel = view.channel;
        let Some(ch) = view.project.channels.get(channel) else { return acts };
        let notes = view.notes_of(ch.id);
        let values: Vec<Option<f64>> = (0..view.steps).map(|step| notes.iter().find(|n| n.start / STEP == step).map(|n| f64::from(kind.frac(n)))).collect();
        let face = if kind.bipolar() { StepFace::SignedBars } else { StepFace::Bars };
        let lane = StepLane::new(format!("{}, {}", ch.name, kind.names().0), StepCells::Values(&values))
            .beats(view.beats)
            .face(face)
            .value_range(0.0..=1.0)
            .automation_key("rack.graph.bars")
            .tooltip("Graph: click or drag across the bars to set each step's value")
            .show(ui);
        let param = kind.names().1;
        for (edit, key) in lane.edit.map(|edit| gesture::steps::<StepEdit>(&EditEvents::from(edit), "rack.graph.bars")).unwrap_or_default() {
            for (step, value) in edit.changed {
                if let StepValue::Value(frac) = value {
                    let mut params = json!({"channel": channel, "step": step, "drag": key});
                    params[param] = json!(kind.value(frac as f32));
                    acts.push(Act::Run("step.set", params));
                }
            }
        }
        acts
    });
    shown.inner.unwrap_or_default()
}

/// The footer: the button that adds a channel, with its menu of instruments.
fn footer(ui: &mut Ui) -> Vec<Act> {
    let add = IconButton::new(Icon::Plus.id()).label("Add a channel").automation_key("rack.add").show(ui);
    let menu = Menu::new("Add a channel").automation_key("rack.add.menu").opened_by(&add.response, Trigger::Press).show(ui, |ui, _| {
        let mut kind = None;
        for k in loopcraft_engine::workspace::visible_kinds().iter().filter(|k| k.is_generator()) {
            if MenuItem::new(k.label()).automation_key(format!("rack.add.menu.{}", k.id())).show(ui).ran {
                kind = Some(*k);
            }
        }
        kind
    });
    menu.inner.flatten().map(|k| Act::Run("channel.add", json!({"kind": k.id()}))).into_iter().collect()
}

/// A row dragged by its channel button: the channel's index.
#[derive(Clone, Copy, Debug, PartialEq)]
struct RowMove(usize);

/// A drop the rack takes: where it shows and the command it runs.
#[derive(Clone, Debug)]
struct Dropped {
    mark: DropMark,
    command: &'static str,
    params: Value,
}

/// The rack's drop target over one row on show, at the row's own rect: what is dragged out of the browser, and a row
/// dragged by its channel button. The row's top half is the line over it and its bottom half the line under it; the
/// middle half of a row whose instrument loads the payload is the row itself.
struct RowDrop {
    rect: Rect,
    /// The row's channel index and instrument.
    channel: usize,
    kind: PluginKind,
    /// The channel index a row put on the line under this one takes: the next row's on show, or past this one's. With
    /// the group filter showing channels 0, 3 and 5, it is 3 under the first row and 6 under the last.
    next: usize,
}

impl RowDrop {
    /// How far down the row `y` is, 0 at its top and 1 at its bottom.
    fn along(&self, y: f32) -> f32 {
        (y - self.rect.top()) / self.rect.height().max(1.0)
    }

    /// The line nearest `y`: the channel index a row put there takes, and the line's height.
    fn line(&self, y: f32) -> (usize, f32) {
        if self.along(y) < 0.5 { (self.channel, self.rect.top()) } else { (self.next, self.rect.bottom()) }
    }

    fn line_mark(&self, y: f32) -> DropMark {
        DropMark::line(pos2(self.rect.left(), y), pos2(self.rect.right(), y))
    }
}

impl DropTarget<DragPayload> for RowDrop {
    type Drop = Dropped;

    /// Onto the middle of a row that plays such a file, else on the nearer line as a new channel. Both numbers the
    /// payload gets are channel indices: with channels 0, 3 and 5 on show, the middle of the third row is channel 5.
    fn accept(&self, payload: &DragPayload, at: Pos2, _: DropOperation) -> Option<Dropped> {
        let into = (0.25..0.75).contains(&self.along(at.y)) && payload.loads_into(self.kind);
        let (index, y) = self.line(at.y);
        let (command, params) = payload.on_rack(into.then_some(self.channel), index)?;
        let mark = if into { DropMark::Into(self.rect) } else { self.line_mark(y) };
        Some(Dropped { mark, command, params })
    }

    fn mark(&self, drop: &Dropped) -> DropMark {
        drop.mark
    }
}

impl DropTarget<RowMove> for RowDrop {
    type Drop = Dropped;

    /// On the nearer line; the line right over or under the moved row itself moves nothing and takes no drop. Rows 0 to
    /// 3 on show, row 0 let go under the third goes to index 2: after the rows that were under it move up.
    fn accept(&self, payload: &RowMove, at: Pos2, _: DropOperation) -> Option<Dropped> {
        let from = payload.0;
        let (to, y) = self.line(at.y);
        let to = if to > from { to - 1 } else { to };
        (to != from).then(|| Dropped { mark: self.line_mark(y), command: "channel.move", params: json!({"channel": from, "to": to}) })
    }

    fn mark(&self, drop: &Dropped) -> DropMark {
        drop.mark
    }
}

/// The rows of the rack as one keyboard grid: each row a stop, and the arrows along a row and to the same place in the
/// rows beside it.
#[derive(craft::ui::contract::Component)]
#[component(container, unregistered)]
struct RackGrid {
    #[common]
    common: Common,
    #[container]
    props: ContainerProps,
}

impl RackGrid {
    fn new(steps: usize) -> Self {
        let roving = Roving::new(NavShape::bounded_grid(steps)).row_stops(true).vertical_members(true).keeps_lead_moves();
        RackGrid { common: Common::new(), props: ContainerProps::new().roving(roving).body_gap(Gap::None) }.label("Channel rack")
    }
}

impl Component for RackGrid {
    const ROLE: Role = Role::GROUP;
    type Style = GroupStyle;
    type Output = Response;

    fn style(_: &StyleCx<'_>, _: RackGridStyleKey) -> GroupStyle {
        GroupStyle::default()
    }

    fn sense(&self) -> Sense {
        Sense::empty()
    }

    fn finish(self, cx: Cx<'_, Self>) -> Response {
        cx.response.clone()
    }
}

impl Container for RackGrid {}

/// The notes of a pattern (every channel's, or only `channel`'s) drawn to fit `rect`: time across, pitch (over the
/// notes' own range) up, in `color` (the channel's colour in the rack, the text ink in the playlist). A settled region
/// replays its paint, so nothing is cached here.
pub(crate) fn mini_notes(cx: &ContentPainterCx<'_>, rect: Rect, project: &Arc<Project>, pattern: usize, channel: Option<u32>, color: egui::Color32) {
    let notes: Vec<&Note> = project
        .patterns
        .get(pattern)
        .into_iter()
        .flat_map(|pat| &pat.notes)
        .filter(|(id, _)| channel.is_none_or(|only| only == **id))
        .flat_map(|(_, notes)| notes)
        .collect();
    let len = project.pattern_len(pattern).max(1) as f32;
    let (lo, hi) = notes.iter().fold((127u8, 0u8), |(lo, hi), n| (lo.min(n.key), hi.max(n.key)));
    let span = f32::from(hi.saturating_sub(lo)).max(1.0) + 1.0;
    let h = (rect.height() / span).clamp(1.0, 4.0);
    cx.clipped(rect, |cx| {
        cx.with_draw(|draw| {
            for n in &notes {
                let x = rect.left() + rect.width() * n.start as f32 / len;
                let w = (rect.width() * n.len as f32 / len - 1.0).max(1.5);
                let y = rect.bottom() - (f32::from(n.key.saturating_sub(lo)) + 1.0) / span * rect.height();
                draw.data_fill(&PaintShape::Rect(Rect::from_min_size(pos2(x, y), vec2(w, h)), CornerRadius::ZERO), DataColor::new(color));
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rig::Rig;

    #[test]
    fn the_row_lights_follow_the_notes_under_the_playhead() {
        let mut s = Session::default();
        s.execute("channel.step", &json!({"channel": 0, "step": 4})).unwrap();
        let muted = Note { start: 96, muted: true, ..Note::default() };
        std::sync::Arc::make_mut(&mut s.project).patterns[0].notes.insert(3, vec![muted]);
        assert_eq!(sounding(&s, 99.0), [1], "the step is lit for its sixteenth; a muted note lights nothing");
        assert!(sounding(&s, 95.0).is_empty() && sounding(&s, 120.0).is_empty() && sounding(&s, -5.0).is_empty());
        assert_eq!(sounding(&s, 384.0 + 100.0), [1], "the pattern loops");
        // In song mode the clips decide: the pattern where its clip lies, an audio clip's own channel.
        s.execute("playlist.addClip", &json!({"start": 768})).unwrap();
        s.execute("transport.mode", &json!({"mode": "song"})).unwrap();
        assert!(sounding(&s, 100.0).is_empty());
        assert_eq!(sounding(&s, 768.0 + 100.0), [1]);
        // A muted channel plays nothing, whatever is written for it.
        s.execute("transport.mode", &json!({"mode": "pattern"})).unwrap();
        s.execute("channel.set", &json!({"channel": 0, "muted": true})).unwrap();
        assert!(sounding(&s, 99.0).is_empty());
    }

    #[test]
    fn the_row_lights_follow_layers_arpeggios_and_echoes_as_the_renderer_plays_them() {
        let mut s = Session::default();
        let ids: Vec<u32> = s.project.channels.iter().map(|c| c.id).collect();
        // One long note on the first channel, which also plays the second and the third.
        s.execute("note.add", &json!({"channel": 0, "start": 0, "len": 96, "key": 60})).unwrap();
        s.execute("channel.layer", &json!({"channel": 0, "children": [1, 2]})).unwrap();
        assert_eq!(sounding(&s, 10.0), ids[..3], "the parent and what is layered under it");
        s.execute("channel.set", &json!({"channel": 1, "muted": true})).unwrap();
        assert_eq!(sounding(&s, 10.0), [ids[0], ids[2]], "a muted child stays dark");
        assert!(sounding(&s, 200.0).is_empty());

        // Echoes: the note is over, and comes back after each echo time.
        s.execute("channel.layer", &json!({"channel": 0, "children": []})).unwrap();
        s.execute("note.set", &json!({"channel": 0, "index": 0, "len": 12})).unwrap();
        s.execute("channel.settings", &json!({"channel": 0, "echoes": 2, "echo_time": "2 steps"})).unwrap();
        let lit: Vec<bool> = [0.0, 30.0, 50.0, 80.0, 100.0, 130.0, 150.0].into_iter().map(|tick| sounding(&s, tick) == [ids[0]]).collect();
        assert_eq!(lit, [true, false, true, false, true, false, false], "the note, then its two echoes two steps apart");

        // An arpeggio: a step at a time for as long as the note is held, and dark between a short gate's steps.
        s.execute("channel.settings", &json!({"channel": 0, "echoes": 0, "arp": "up", "arp_rate": "2 steps", "arp_gate": 0.25})).unwrap();
        s.execute("note.set", &json!({"channel": 0, "index": 0, "len": 96})).unwrap();
        assert!(sounding(&s, 2.0) == [ids[0]] && sounding(&s, 50.0) == [ids[0]] && sounding(&s, 97.0).is_empty());
    }

    #[test]
    fn rows_select_together_move_by_dragging_and_the_footer_sets_the_length() {
        let mut session = Session::default();
        session.view.browser = false;
        let mut rig = Rig::with(session, 1.0 / 60.0);
        let selected = |rig: &Rig| steps::selection(&rig.app().session);
        let muted = |rig: &Rig| rig.app().session.project.channels.iter().map(|c| c.muted).collect::<Vec<_>>();
        let names = |rig: &Rig| rig.app().session.project.channels.iter().map(|c| c.name.clone()).collect::<Vec<_>>();

        rig.click("rack.0.select");
        rig.send("ui.click", json!({"id": "rack.2.select", "ctrl": true}));
        assert_eq!(selected(&rig), [0, 2], "Ctrl+click adds a row");
        // A row's mute lamp works on the selection the row is part of; another row's on its own.
        rig.click("rack.0.mute");
        assert_eq!(muted(&rig), [true, false, true, false]);
        rig.click("rack.1.mute");
        assert_eq!(muted(&rig), [true, true, true, false]);
        rig.send("ui.click", json!({"id": "rack.3.select", "shift": true}));
        assert_eq!(selected(&rig), [2, 3], "Shift+click reaches from the focused row");
        rig.send("ui.click", json!({"id": "rack.1.select", "button": "secondary"}));
        assert_eq!(selected(&rig), [0, 1, 2, 3], "a right-click selects every row on show");
        rig.click("rack.1.select");
        assert_eq!(selected(&rig), [1], "a plain click selects the one row");

        // The first row dragged to under the third: one undo step.
        let under = rig.rect("rack.2.name").center_bottom() + vec2(0.0, 3.0);
        let from = rig.rect("rack.0.name").center();
        rig.drag(from, under);
        assert_eq!(names(&rig), ["Clap", "Hat", "Kick", "Snare"]);
        rig.run("edit.undo", json!({}));
        assert_eq!(names(&rig), ["Kick", "Clap", "Hat", "Snare"]);

        // The length steps from auto to one bar to two.
        rig.click("rack.length");
        assert_eq!(rig.app().session.project.patterns[0].bars, 1);
        rig.click("rack.length");
        assert_eq!(rig.app().session.project.patterns[0].bars, 2);

        // The wheel over the routing box moves the channel a mixer track on.
        let before = rig.app().session.project.channels[1].insert;
        rig.send("ui.scroll", json!({"id": "rack.1.insert", "dy": 40}));
        assert_ne!(rig.app().session.project.channels[1].insert, before, "the wheel turned the channel's mixer track");

        // The header's filter leaves only the rows of the group.
        rig.run("channel.group", json!({"channels": [0], "group": "Drums"}));
        rig.click("rack.filter");
        rig.click("rack.filter.2");
        assert_eq!(rig.app().session.view.rack.filter.as_deref(), Some("Drums"));
        assert!(rig.has("rack.0.name") && !rig.has("rack.1.name"), "only the group's rows are on show");
    }

    #[test]
    fn a_bar_of_three_four_shows_twelve_steps_and_the_row_menu_goes_by_id() {
        let mut session = Session::default();
        session.view.browser = false;
        session.execute("pattern.timeSignature", &json!({"numerator": 3, "denominator": 4})).unwrap();
        session.execute("channel.step", &json!({"channel": 0, "step": 11})).unwrap();
        let mut rig = Rig::with(session, 1.0 / 60.0);
        assert!(rig.has("rack.0.step11") && !rig.has("rack.0.step12"), "a bar of 3/4 is twelve steps");

        let name = rig.rect("rack.0.name").center();
        rig.click_at(name, json!({"button": "secondary"}));
        assert!(rig.has("rack.0.menu.rename") && rig.has("rack.0.menu.color") && rig.has("rack.0.menu.clearNotesInThisPattern"));
        rig.click("rack.0.menu.rotateRight");
        let project = &rig.app().session.project;
        let starts: Vec<u32> = project.patterns[0].notes[&project.channels[0].id].iter().map(|n| n.start).collect();
        assert_eq!(starts, [0], "the last step of the 3/4 bar wraps to the first");
        assert!(!rig.has("rack.0.menu.rotateRight"), "choosing an item closes the menu");
    }

    #[test]
    fn selected_samplers_become_a_kit_from_the_row_menu() {
        let mut session = Session::default();
        for name in ["kick", "snare"] {
            session.add_sample(name, loopcraft_dsp::AudioBuffer { sample_rate: 8000, channels: vec![vec![0.5; 800]] });
            session.execute("channel.add", &json!({"kind": "sampler", "sample": name})).unwrap();
        }
        let last = session.project.channels.len() - 1;
        let mut rig = crate::rig::Rig::with(session, 1.0 / 60.0);
        let row = |rig: &crate::rig::Rig, n: usize| rig.rect(&format!("rack.{n}.name")).center();
        // One sampler alone, or one that is not a sampler among them, makes no kit.
        rig.click_at(row(&rig, last), json!({"button": "secondary"}));
        assert!(rig.has(&format!("rack.{last}.menu.rename")) && !rig.has(&format!("rack.{last}.menu.makeADrumKitOfTheSelected")));
        rig.key("Escape");
        rig.run("channel.selectMany", json!({"channels": [0, last - 1, last], "channel": last}));
        rig.click_at(row(&rig, last), json!({"button": "secondary"}));
        assert!(!rig.has(&format!("rack.{last}.menu.makeADrumKitOfTheSelected")));
        rig.key("Escape");
        rig.run("channel.selectMany", json!({"channels": [last - 1, last], "channel": last}));
        rig.pick(row(&rig, last), &format!("rack.{last}.menu"), "makeADrumKitOfTheSelected");
        let project = &rig.app().session.project;
        let kit = &project.channels[last - 1].plugin;
        assert!(project.channels.len() == last && kit.kind == PluginKind::DrumPads && kit.samples[..2] == ["kick", "snare"], "{}", rig.app().status);
    }
}
