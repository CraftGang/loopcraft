//! The piano roll for the selected channel in the selected pattern. The strip in the panel's header
//! picks the tool (draw, paint, delete, mute, select, slice), the channel being edited, the scale to
//! highlight (and to snap to), whether the other channels' notes show through as ghosts (and can
//! be grabbed), the chord or scale run the draw tool stamps, the view and the note tools. With the
//! draw tool, click to add a note, drag to move, drag the right edge to resize; double-click or
//! Alt+click a note for its properties. Right-click opens the note tools; drag on the ruler selects
//! a stretch of time for them. The lane at the bottom edits velocity, pan or fine pitch, as the key
//! in its corner under the keyboard picks.
//!
//! What is switched on here beyond the tool in hand is `Session::view.piano` (so `inspect` shows
//! it); the tools that take numbers open the dialog in [`crate::pianotools`].

use std::ops::RangeInclusive;
use std::sync::Arc;

// PLAN: the roll and its gutter are craft-audio's `ui` feature: `crates/ui-egui/Cargo.toml` asks `craft` for `audio` beside `ui` (owner shell-w4, the P3 line there).
use craft::audio::ui::piano_keys::PianoKeys;
use craft::audio::ui::piano_roll::{NoteEdit, NoteLevels, NoteTool, PianoNote, PianoRoll, PianoRollOutput};
use craft::behavior::geometry::SnapSuspend;
use craft::behavior::{EditEvents, SelectionChange};
use craft::keymap::Mods;
use craft::time::{Tick, TimeRange};
use craft::timeline::ui::{RangeGrab, RulerSpan, TimeKeys, TimeMark, TimeMarkLook, TimelineRuler, TimelineView};
use craft::timeline::{FollowMode, SnapTargets, TimeDivisions, TimeView};
use craft::ui::buttons::{Button, ToggleButton};
use craft::ui::choice::Segmented;
use craft::ui::contract::{
    Bind, CommandSet, Commands as _, DropMark, DropOperation, DropTarget, DropZone, Entry, Props as _, Show as _, ShowContainer as _, Sizing, Trigger,
};
use craft::ui::display::Text;
use craft::ui::layout_components::{Row, Stack};
use craft::ui::menu::{Menu, MenuRow, menu_rows};
use craft::ui::pickers::Select;
use craft::ui::runtime::commands::{CommandState, EditCommands};
use craft::ui::runtime::drag;
use egui::{Pos2, Rect, Ui};
use loopcraft_engine::Held;
use loopcraft_engine::pianoroll::{CHORDS, KEY_HEIGHTS, SCALES, STAMP_RUN, in_scale, nearest_in_scale};
use loopcraft_engine::views::Tool;
use loopcraft_project::{MAX_TICK, Note, Project, STEP};
use serde_json::{Value, json};

use crate::grid::{self, MusicGrid};
use crate::pianotools::{self, PROPS, PROPS_MANY};
use crate::{DragPayload, LoopcraftApp, gesture, glyphs, readout};

pub(crate) const NOTE_NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
/// How far a press of the View menu's key-height entries goes.
const KEY_ZOOM: f32 = 1.25;

/// Each tool with its automation name and hint.
const TOOLS: [(Tool, &str, &str); 6] = [
    (Tool::Draw, "draw", "Draw: click to add a note (or the stamp), drag to move it or its right edge to resize"),
    (Tool::Paint, "paint", "Paint: drag to lay down a run of notes on the snap grid"),
    (Tool::Delete, "delete", "Delete: click or drag over notes to remove them"),
    (Tool::Mute, "mute", "Mute: click a note to silence it or bring it back"),
    (Tool::Select, "select", "Select: drag a box around notes, click one to pick it"),
    (Tool::Slice, "slice", "Slice: click a note to cut it in two"),
];

/// Semitone moves of the selection: the command that carries the shortcut, the semitones, the
/// automation name and the menu label.
const TRANSPOSE: [(PianoCommand, i32, &str, &str); 4] = [
    (PianoCommand::OctaveUp, 12, "octaveUp", "Octave up"),
    (PianoCommand::OctaveDown, -12, "octaveDown", "Octave down"),
    (PianoCommand::SemitoneUp, 1, "semitoneUp", "Semitone up"),
    (PianoCommand::SemitoneDown, -1, "semitoneDown", "Semitone down"),
];

/// Moves of the selection in time: the command that carries the shortcut, the direction, and
/// whether it goes a bar (Ctrl) rather than a grid step (Shift).
const NUDGES: [(PianoCommand, i64, bool); 4] =
    [(PianoCommand::StepLeft, -1, false), (PianoCommand::StepRight, 1, false), (PianoCommand::BarLeft, -1, true), (PianoCommand::BarRight, 1, true)];

/// The piano roll's own chords, taken in its command scope while focus is in the roll: the
/// nudges and transposes of [`NUDGES`] and [`TRANSPOSE`], and the note tools' shortcuts. Ctrl is the
/// platform's command key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, CommandSet)]
#[command(prefix = "pianoRoll", scope = "pianoRoll")]
enum PianoCommand {
    #[command(label = "Octave up", default = "Cmd+Up")]
    OctaveUp,
    #[command(label = "Octave down", default = "Cmd+Down")]
    OctaveDown,
    #[command(label = "Semitone up", default = "Shift+Up")]
    SemitoneUp,
    #[command(label = "Semitone down", default = "Shift+Down")]
    SemitoneDown,
    #[command(label = "Earlier by a grid step", default = "Shift+Left")]
    StepLeft,
    #[command(label = "Later by a grid step", default = "Shift+Right")]
    StepRight,
    #[command(label = "Earlier by a bar", default = "Cmd+Left")]
    BarLeft,
    #[command(label = "Later by a bar", default = "Cmd+Right")]
    BarRight,
    #[command(label = "Invert selection", default = "Cmd+I")]
    Invert,
    #[command(label = "Quantize", default = "Cmd+Q")]
    Quantize,
    #[command(label = "Legato", default = "Cmd+L")]
    Legato,
    #[command(label = "Chop", default = "Cmd+U")]
    Chop,
    #[command(label = "Randomize…", default = "Alt+R")]
    Randomize,
    #[command(label = "Claw…", default = "Alt+W")]
    Claw,
    #[command(label = "Flam…", default = "Alt+F")]
    Flam,
}

impl PianoCommand {
    const ALL: [PianoCommand; 15] = [
        PianoCommand::OctaveUp,
        PianoCommand::OctaveDown,
        PianoCommand::SemitoneUp,
        PianoCommand::SemitoneDown,
        PianoCommand::StepLeft,
        PianoCommand::StepRight,
        PianoCommand::BarLeft,
        PianoCommand::BarRight,
        PianoCommand::Invert,
        PianoCommand::Quantize,
        PianoCommand::Legato,
        PianoCommand::Chop,
        PianoCommand::Randomize,
        PianoCommand::Claw,
        PianoCommand::Flam,
    ];

    /// What the chord picks: a Shift nudge goes `step`, a Ctrl nudge a `bar`, and the quick tools
    /// work on `grid`.
    fn pick(self, step: u32, bar: u32, grid: u32) -> Pick {
        if let Some((_, semitones, ..)) = TRANSPOSE.iter().find(|row| row.0 == self) {
            return Pick::Run("note.transpose", json!({"semitones": semitones}));
        }
        if let Some((_, sign, by_bar)) = NUDGES.iter().find(|row| row.0 == self) {
            let by = i64::from(if *by_bar { bar } else { step });
            return Pick::Run("note.edit", json!({"dstart": sign * by}));
        }
        match self {
            PianoCommand::Quantize => Pick::Run("note.quantize", json!({"grid": grid})),
            PianoCommand::Legato => Pick::Run("note.legato", json!({})),
            PianoCommand::Chop => Pick::Run("note.chop", json!({"grid": grid})),
            PianoCommand::Randomize => Pick::Dialog("randomize"),
            PianoCommand::Claw => Pick::Dialog("claw"),
            PianoCommand::Flam => Pick::Dialog("flam"),
            _ => Pick::Invert,
        }
    }
}

/// What the lane under the grid edits.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Lane {
    #[default]
    Velocity,
    Pan,
    Fine,
}

impl Lane {
    const ALL: [Lane; 3] = [Lane::Velocity, Lane::Pan, Lane::Fine];

    /// The label and the automation name, which is also the level's name in the note tools.
    fn names(self) -> (&'static str, &'static str) {
        match self {
            Lane::Velocity => ("Velocity", "velocity"),
            Lane::Pan => ("Pan", "pan"),
            Lane::Fine => ("Fine pitch", "fine"),
        }
    }

    /// Pan and pitch rest in the middle of the lane.
    fn bipolar(self) -> bool {
        self != Lane::Velocity
    }

    /// The note's value as a height in the lane, 0..1.
    fn frac(self, n: &Note) -> f32 {
        match self {
            Lane::Velocity => n.vel,
            Lane::Pan => (n.pan + 1.0) / 2.0,
            Lane::Fine => (n.fine + 100.0) / 200.0,
        }
    }

    /// The command that gives note `index` the value at height `frac`.
    fn set(self, index: usize, frac: f32) -> (&'static str, Value) {
        match self {
            Lane::Velocity => ("note.set", json!({"index": index, "vel": frac})),
            Lane::Pan => ("note.set", json!({"index": index, "pan": frac * 2.0 - 1.0})),
            Lane::Fine => ("note.fine", json!({"indexes": [index], "cents": (frac * 200.0 - 100.0).round()})),
        }
    }
}

/// What was picked from the note tools, by menu or by key.
#[derive(Clone)]
enum Pick {
    /// A command to run on the notes the tools act on.
    Run(&'static str, Value),
    /// A tool of [`pianotools::TOOLS`] whose dialog to open.
    Dialog(&'static str),
    Props,
    SelectAll,
    Invert,
    /// Delete with focus in the roll's scope but not on the roll, which erases on its own.
    Erase,
    /// What the lane edits.
    Lane(Lane),
}

/// What was picked from the View menu.
#[derive(Clone, Copy)]
enum ViewPick {
    /// The pattern (`true`) or the notes the tools act on, across the grid.
    Zoom(bool),
    /// Key rows this many times as tall.
    Keys(f32),
    Shade,
    ClearRange,
}

pub(crate) struct View {
    /// The time axis the roll sits on: its zoom and scroll.
    pub view: TimeView,
    /// The key in the top row.
    pub top_key: f32,
    /// Length given to new notes: the last length drawn or resized to.
    pub note_len: u32,
    /// The note sounding while the pointer is held (channel, key).
    previewing: Option<(usize, u8)>,
    /// Selected note indexes, valid for `selected_in` (channel, pattern).
    pub selected: Vec<usize>,
    selected_in: (usize, usize),
    /// The project the selection was made or kept in: see [`Held`].
    pub held: Held,
    pub lane: Lane,
    /// The keyboard's cursor on the grid: a tick and a key.
    pub cursor: (Tick, u8),
    /// Where a selection made with Shift and the arrows began: the roll's `cursor_anchor`, held
    /// here from one key press to the next.
    anchor: Option<(Tick, u8)>,
    /// What the View menu asked to show; `show` takes it once and hands it to the view and the
    /// roll, which alone know the grid's width and its rows.
    fit: Option<Fit>,
}

/// A View menu request to bring a stretch of the pattern into view.
struct Fit {
    /// The span to show across the grid.
    span: TimeRange,
    /// The keys to bring into the rows, when the request is for notes.
    keys: Option<RangeInclusive<u8>>,
}

impl Default for View {
    fn default() -> Self {
        View {
            view: TimeView::default(),
            top_key: 84.0,
            note_len: STEP * 2,
            previewing: None,
            selected: Vec::new(),
            selected_in: (0, 0),
            held: Held::default(),
            lane: Lane::default(),
            cursor: (Tick(0), loopcraft_project::ROOT_KEY),
            anchor: None,
            fit: None,
        }
    }
}

impl View {
    /// The first tick the grid shows.
    pub fn scroll(&self) -> f32 {
        grid::app_tick(self.view.start)
    }

    /// Points a tick.
    pub fn px_per_tick(&self) -> f32 {
        (self.view.points_per_second * grid::tick(1.0).seconds()) as f32
    }

    /// The selection when note `i` is part of it, that note alone otherwise.
    fn group(&self, i: usize) -> Vec<usize> {
        if self.selected.contains(&i) { self.selected.clone() } else { vec![i] }
    }

    /// Selects `notes` of `project`, the project as a command run from outside the roll (a
    /// shortcut, a tool's dialog) left it and reported them in.
    pub(crate) fn select(&mut self, notes: Vec<usize>, project: &std::sync::Arc<Project>) {
        self.selected = notes;
        self.held.keep(project);
    }
}

/// The framework time of tick `t`.
fn at(t: u32) -> Tick {
    grid::tick(t as f32)
}

/// The tick of framework time `t`, held to the ticks a note can have.
fn ticks(t: Tick) -> u32 {
    grid::app_tick(t).round().clamp(0.0, MAX_TICK as f32) as u32
}

/// A framework span of time in ticks, either way.
fn delta(t: Tick) -> i64 {
    grid::app_tick(t).round() as i64
}

pub fn key_name(key: u8) -> String {
    format!("{}{}", NOTE_NAMES[usize::from(key % 12)], key / 12)
}

/// A command name as a label: `harmonic-minor` → `Harmonic minor`.
pub(crate) fn title(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars.map(|c| if c == '-' { ' ' } else { c })).collect()).unwrap_or_default()
}

/// The note indexes a command answered with.
pub(crate) fn indexes_of(result: &Value) -> Vec<usize> {
    result["indexes"].as_array().into_iter().flatten().filter_map(Value::as_u64).map(|i| i as usize).collect()
}

/// The notes that start in `from..to`, by index.
fn in_range(notes: &[Note], (from, to): (u32, u32)) -> Vec<usize> {
    notes.iter().enumerate().filter(|(_, n)| (from..to).contains(&n.start)).map(|(i, _)| i).collect()
}

/// The notes of `channel` (by id) in `pattern`. The selection names notes by their place: it
/// holds while these are as the roll left them, and goes when something else (an undo, a command
/// from elsewhere) has changed them.
fn shown(project: &Project, pattern: usize, channel: u32) -> Option<&Vec<Note>> {
    project.patterns.get(pattern)?.notes.get(&channel)
}

/// The grid the note tools work on: the snap grid, or steps when snap is off.
fn tool_grid(app: &LoopcraftApp, project: &Project) -> u32 {
    match app.snap_grid(STEP, project.bar_ticks()) {
        1 => STEP,
        grid => grid,
    }
}

/// The roll's tool for the app's.
fn note_tool(tool: Tool) -> NoteTool {
    match tool {
        Tool::Draw => NoteTool::Draw,
        Tool::Paint => NoteTool::Paint,
        Tool::Delete => NoteTool::Delete,
        Tool::Mute => NoteTool::Mute,
        Tool::Slice => NoteTool::Slice,
        Tool::Select => NoteTool::Select,
    }
}

/// The menu entry that opens the dialog of the tool `id`; `keys` names its shortcut, if it has one.
fn dialog_item(id: &str, keys: &'static str) -> Option<MenuRow<Pick>> {
    let tool = pianotools::tool(id)?;
    let entry = Entry::new(Pick::Dialog(tool.id), format!("{}…", tool.label)).key(format!("dialog.{id}"));
    Some(if keys.is_empty() { MenuRow::Entry(entry) } else { MenuRow::Shortcut(entry, keys.into()) })
}

/// A plain entry of the note tools, keyed `id` under the menu's key.
fn item(pick: Pick, id: &str, label: &'static str) -> MenuRow<Pick> {
    MenuRow::Entry(Entry::new(pick, label).key(id.to_owned()))
}

/// An entry of the note tools that shows its shortcut.
fn keyed(pick: Pick, id: &str, label: &'static str, keys: &'static str) -> MenuRow<Pick> {
    MenuRow::Shortcut(Entry::new(pick, label).key(id.to_owned()), keys.into())
}

/// The note tools: what a right-click on the roll and the strip's Tools key open, as rows of the
/// menu they show in. The quick ones work on `grid`; `scale` is the highlighted scale, as its root
/// and name.
fn tools_menu(ui: &mut Ui, grid: u32, scale: Option<(u8, &str)>) -> Option<Pick> {
    let on_grid = json!({"grid": grid});
    let quick = [
        keyed(Pick::Run("note.quantize", on_grid.clone()), "quantize", "Quantize", "Ctrl+Q"),
        keyed(Pick::Run("note.legato", json!({})), "legato", "Legato", "Ctrl+L"),
        keyed(Pick::Run("note.chop", on_grid), "chop", "Chop", "Ctrl+U"),
        item(Pick::Run("note.glue", json!({})), "glue", "Glue"),
    ];
    let mut pick = menu_rows(ui, &quick);
    let chords: Vec<MenuRow<Pick>> = CHORDS
        .iter()
        .map(|(kind, _)| MenuRow::Entry(Entry::new(Pick::Run("note.chord", json!({"kind": kind})), title(kind)).key(format!("chord.{kind}"))))
        .collect();
    let flips = [("time", "In time"), ("pitch", "In pitch")]
        .map(|(axis, label)| MenuRow::Entry(Entry::new(Pick::Run("note.flip", json!({"axis": axis})), label).key(format!("flip.{axis}"))));
    for (label, key, rows) in [("Chord", "piano.menu.chord", &chords[..]), ("Flip", "piano.menu.flip", &flips[..])] {
        Menu::submenu_row_keyed(ui, label, key, true, None, |ui, _| {
            if let Some(picked) = menu_rows(ui, rows) {
                pick = Some(picked);
            }
        });
    }
    let limit = match scale {
        Some((root, kind)) => {
            let label = format!("Limit to {} {}", NOTE_NAMES.get(usize::from(root)).copied().unwrap_or_default(), title(kind).to_lowercase());
            MenuRow::Entry(Entry::new(Pick::Run("note.limit", json!({"key": root, "scale": kind})), label).key("scale"))
        }
        None => MenuRow::Entry(Entry::new(Pick::Run("note.limit", Value::Null), "Limit to scale (pick a scale above)").key("scale").enabled(false)),
    };
    let mut rows = vec![limit, MenuRow::Entry(Entry::separator())];
    rows.extend(
        [
            ("quantize", ""),
            ("staccato", ""),
            ("arpeggiate", ""),
            ("strum", ""),
            ("chop", ""),
            ("claw", "Alt+W"),
            ("flam", "Alt+F"),
            ("thin", ""),
            ("randomize", "Alt+R"),
            ("humanize", ""),
            ("scaleLevels", ""),
            ("lfo", ""),
        ]
        .into_iter()
        .filter_map(|(id, keys)| dialog_item(id, keys)),
    );
    rows.push(MenuRow::Entry(Entry::separator()));
    rows.extend(
        [("mute", "Mute or unmute", "note.mute"), ("slide", "Slide on or off", "note.slide")]
            .map(|(id, label, command)| item(Pick::Run(command, json!({})), id, label)),
    );
    pick = menu_rows(ui, &rows).or(pick);
    let mut moves: Vec<MenuRow<Pick>> = TRANSPOSE
        .iter()
        .map(|(_, semitones, id, label)| item(Pick::Run("note.transpose", json!({"semitones": semitones})), &format!("transpose.{id}"), *label))
        .collect();
    moves.extend(dialog_item("transpose", ""));
    Menu::submenu_row_keyed(ui, "Transpose", "piano.menu.transpose", true, None, |ui, _| {
        if let Some(picked) = menu_rows(ui, &moves) {
            pick = Some(picked);
        }
    });
    let mut rest: Vec<MenuRow<Pick>> = ["length", "fine"].into_iter().filter_map(|id| dialog_item(id, "")).collect();
    rest.extend([
        keyed(Pick::Props, "props", "Properties…", "Alt+click a note"),
        MenuRow::Entry(Entry::separator()),
        keyed(Pick::SelectAll, "selectAll", "Select all", "Ctrl+A"),
        keyed(Pick::Invert, "invertSelection", "Invert selection", "Ctrl+I"),
    ]);
    menu_rows(ui, &rest).or(pick)
}

/// Opens the properties of the selection: one note's own values to set, or the amounts to change
/// several notes (every note, when none is selected) by.
fn open_props(app: &mut LoopcraftApp, notes: &[Note]) {
    let one = match *app.piano.selected {
        [i] => notes.get(i),
        _ => None,
    };
    match one {
        Some(n) => {
            let own = json!({"velocity": n.vel, "pan": n.pan, "fine": n.fine, "start": n.start, "len": n.len, "muted": n.muted, "slide": n.slide});
            pianotools::open(app, PROPS, &own);
        }
        None => pianotools::open(app, PROPS_MANY, &Value::Null),
    }
}

/// Runs what was picked from the note tools, by menu or by key, on the selected channel's notes.
fn run(app: &mut LoopcraftApp, pick: Pick) {
    let project = app.session.project.clone();
    let channel = app.session.channel;
    let Some(ch) = project.channels.get(channel) else { return };
    let notes = shown(&project, app.session.pattern, ch.id).map_or(&[][..], Vec::as_slice);
    let grid = tool_grid(app, &project);
    match pick {
        Pick::Run(command, params) => drop(app.note_tool(command, params)),
        // A dialog opens on the grid in use and on the level the lane shows, where its tool has those.
        Pick::Dialog(id) => {
            let given = json!({"grid": grid, "len": grid, "field": app.piano.lane.names().1});
            pianotools::open(app, id, &given);
        }
        Pick::Props => open_props(app, notes),
        // With a time selection, all is all of it.
        Pick::SelectAll => app.piano.selected = app.session.view.piano.range.map_or_else(|| (0..notes.len()).collect(), |range| in_range(notes, range)),
        Pick::Invert => app.piano.selected = (0..notes.len()).filter(|i| !app.piano.selected.contains(i)).collect(),
        Pick::Erase => {
            let group = std::mem::take(&mut app.piano.selected);
            if !group.is_empty() {
                app.exec("note.removeMany", json!({"channel": channel, "indexes": group}));
            }
        }
        Pick::Lane(lane) => app.piano.lane = lane,
    }
}

/// Shows the pattern, or the notes the tools act on, across the grid: the span of
/// `piano.rs`'s View menu, at least a step, and for the notes their keys, handed to the view and
/// the roll through [`View::fit`].
fn zoom(app: &mut LoopcraftApp, whole: bool) {
    let project = app.session.project.clone();
    let pattern = app.session.pattern;
    let Some(ch) = project.channels.get(app.session.channel) else { return };
    let notes = shown(&project, pattern, ch.id).map_or(&[][..], Vec::as_slice);
    // The selection is the notes the tools act on: its span in time, and in keys.
    let picked: Vec<&Note> = app.note_targets().map_or_else(|| notes.iter().collect(), |targets| targets.iter().filter_map(|i| notes.get(*i)).collect());
    let starts = picked.iter().map(|n| n.start).min();
    let ends = picked.iter().map(|n| n.start.saturating_add(n.len)).max();
    let (from, to) = match (whole, app.session.view.piano.range.filter(|_| app.piano.selected.is_empty())) {
        (true, _) => (0, project.pattern_len(pattern)),
        (false, Some(range)) => range,
        (false, None) => (starts.unwrap_or(0), ends.unwrap_or_else(|| project.pattern_len(pattern))),
    };
    let span = TimeRange::from_bounds(at(from), at(from.saturating_add(to.saturating_sub(from).max(STEP))));
    let keys = match (whole, picked.iter().map(|n| n.key).min(), picked.iter().map(|n| n.key).max()) {
        (false, Some(low), Some(high)) => Some(low..=high),
        _ => None,
    };
    app.piano.fit = Some(Fit { span, keys });
}

impl LoopcraftApp {
    /// Sounds `note` (channel, key) at `vel` (the channel's own when left out) until another, or none, is asked for.
    pub(crate) fn preview(&mut self, note: Option<(usize, u8)>, vel: Option<f32>) {
        if self.piano.previewing == note {
            return;
        }
        if let Some((channel, key)) = self.piano.previewing.take() {
            self.exec("channel.noteOff", json!({"channel": channel, "key": key}));
        }
        if let Some((channel, key)) = note {
            self.exec("channel.noteOn", json!({"channel": channel, "key": key, "vel": vel}));
            self.piano.previewing = note;
        }
    }

    /// What the note tools act on: the selection, else the notes that start in the time
    /// selection, else (`None`) every note.
    pub(crate) fn note_targets(&self) -> Option<Vec<usize>> {
        if !self.piano.selected.is_empty() {
            return Some(self.piano.selected.clone());
        }
        let (session, range) = (&self.session, self.session.view.piano.range?);
        let id = session.project.channels.get(session.channel)?.id;
        Some(in_range(session.project.patterns.get(session.pattern)?.notes.get(&id)?, range))
    }

    /// Runs a note command on [`Self::note_targets`] and keeps the selection on what it made.
    /// Returns whether the command went through.
    pub(crate) fn note_tool(&mut self, command: &str, mut params: Value) -> bool {
        let chosen = !self.piano.selected.is_empty();
        if let Some(targets) = self.note_targets() {
            params["indexes"] = json!(targets);
        }
        let Some(result) = self.exec(command, params) else { return false };
        // A command that removed notes renumbered the rest: only what it made is still known.
        if result["removed"].as_u64().unwrap_or(0) > 0 {
            self.piano.selected.clear();
        }
        if chosen {
            self.piano.selected.extend(indexes_of(&result));
        }
        // Run from the tools' dialog as well as from the roll: the selection is in line either way.
        self.piano.held.keep(&self.session.project);
        true
    }
}

/// The piano roll panel's header controls: the tools, the channel, the scale, the ghost notes, the
/// stamp, the view and the note tools. When the header is too narrow for them
/// the header's own overflow takes the rest.
pub(crate) fn tools(app: &mut LoopcraftApp, ui: &mut Ui) {
    let project = app.session.project.clone();
    let channel = app.session.channel;
    let grid = tool_grid(app, &project);
    let set = app.session.view.piano.clone();
    let tools: Vec<Entry<Tool>> = TOOLS.iter().map(|(tool, name, hint)| Entry::new(*tool, *hint).icon(glyphs::tool_icon(*tool).id()).key(*name)).collect();
    let channels: Vec<Entry<usize>> = project.channels.iter().enumerate().map(|(i, c)| Entry::new(i, c.name.clone()).key(i.to_string())).collect();
    // PLAN: the sheet keeps `cycled` (click for the next root or scale, right-click for the one before); the root and the scale are `Select`s by decision, so it has no caller left and goes, as `caption_key` does.
    let roots: Vec<Entry<u8>> = NOTE_NAMES.iter().enumerate().map(|(i, name)| Entry::new(i as u8, *name).key(i.to_string())).collect();
    // Off comes first, then the scales in their order.
    let kinds: Vec<Entry<String>> = std::iter::once(Entry::new(String::new(), "Scale: Off").key("0"))
        .chain(SCALES.iter().enumerate().map(|(i, scale)| Entry::new(scale.0.to_owned(), title(scale.0)).key((i + 1).to_string())))
        .collect();
    let stamp_name = |kind: &str| match kind {
        "" => "Stamp: Off".to_owned(),
        STAMP_RUN => "Stamp: Scale run".to_owned(),
        chord => format!("Stamp: {}", title(chord)),
    };
    let stamps: Vec<Entry<String>> = [""]
        .into_iter()
        .chain(CHORDS.iter().map(|c| c.0))
        .chain([STAMP_RUN])
        .enumerate()
        .map(|(n, kind)| Entry::new(kind.to_owned(), stamp_name(kind)).key(n.to_string()))
        .collect();
    let views = [
        MenuRow::Entry(Entry::new(ViewPick::Zoom(true), "Zoom to pattern").key("fit")),
        MenuRow::Entry(Entry::new(ViewPick::Zoom(false), "Zoom to selection").key("selection")),
        MenuRow::Shortcut(Entry::new(ViewPick::Keys(KEY_ZOOM), "Taller keys").key("taller"), "Ctrl+Alt+scroll".into()),
        MenuRow::Entry(Entry::new(ViewPick::Keys(1.0 / KEY_ZOOM), "Shorter keys").key("shorter")),
        MenuRow::Entry(Entry::new(ViewPick::Shade, "Velocity shading").key("shade").checked(set.velocity_shade)),
        MenuRow::Entry(Entry::new(ViewPick::ClearRange, "Clear the time selection").key("clearRange").enabled(set.range.is_some())),
    ];
    let scale = set.highlighted().map(|(kind, _)| (set.root, kind));

    let mut chosen = channel;
    let mut picks: Vec<Pick> = Vec::new();
    let mut viewed = None;
    let piano = &mut app.session.view.piano;
    Row::new().show(ui, |ui, _| {
        // A body may run twice in a pass: only the last run's picks count.
        picks.clear();
        Segmented::new("Tool", Bind::bound(&mut piano.tool), &tools).automation_key("piano.tool").show(ui);
        Select::new("Channel", Bind::bound(&mut chosen), &channels).automation_key("piano.channel").show(ui);
        Select::new("Scale root", Bind::bound(&mut piano.root), &roots).automation_key("piano.scale.root").show(ui);
        Select::new("Scale", Bind::bound(&mut piano.scale), &kinds).automation_key("piano.scale.kind").show(ui);
        ToggleButton::new("Snap", Bind::bound(&mut piano.snap_to_scale)).automation_key("piano.scale.snap").show(ui);
        ToggleButton::new("Ghosts", Bind::bound(&mut piano.ghosts)).automation_key("piano.ghosts").show(ui);
        ToggleButton::new("Lock", Bind::bound(&mut piano.ghost_lock)).automation_key("piano.ghosts.lock").show(ui);
        Select::new("Stamp", Bind::bound(&mut piano.stamp), &stamps).automation_key("piano.stamp").show(ui);
        let opener = Button::new("View").automation_key("piano.view").show(ui);
        viewed = Menu::new("View")
            .rows_key(Some("piano.view".into()))
            .opened_by(&opener.response, Trigger::Press)
            .show(ui, |ui, _| menu_rows(ui, &views))
            .inner
            .flatten();
        let opener = Button::new("Tools").automation_key("piano.tools").show(ui);
        let shown = Menu::new("Note tools")
            .rows_key(Some("piano.menu".into()))
            .opened_by(&opener.response, Trigger::Press)
            .show(ui, |ui, _| tools_menu(ui, grid, scale));
        picks.extend(shown.inner.flatten());
    });
    if chosen != channel {
        app.exec("channel.select", json!({"channel": chosen}));
    }
    match viewed {
        Some(ViewPick::Zoom(whole)) => zoom(app, whole),
        Some(ViewPick::Keys(by)) => {
            let piano = &mut app.session.view.piano;
            piano.key_height = (piano.key_height.clamp(*KEY_HEIGHTS.start(), *KEY_HEIGHTS.end()) * by).clamp(*KEY_HEIGHTS.start(), *KEY_HEIGHTS.end());
        }
        Some(ViewPick::Shade) => app.session.view.piano.velocity_shade ^= true,
        Some(ViewPick::ClearRange) => app.session.view.piano.range = None,
        None => {}
    }
    for pick in picks {
        run(app, pick);
    }
}

/// The browser's drop on the piano roll: what [`DragPayload::on_piano`] runs for the channel shown.
struct PianoDrop {
    channel: usize,
    /// The roll's body, where the drop goes.
    rect: Rect,
}

impl DropTarget<DragPayload> for PianoDrop {
    type Drop = (&'static str, Value);

    fn accept(&self, payload: &DragPayload, _: Pos2, _: DropOperation) -> Option<Self::Drop> {
        payload.on_piano(self.channel)
    }

    fn mark(&self, _: &Self::Drop) -> DropMark {
        DropMark::Into(self.rect)
    }
}

/// The rows of the lane-kind menu: what the lane edits, then the tools that work on its level.
fn lane_rows(lane: Lane) -> Vec<MenuRow<Pick>> {
    let mut rows: Vec<MenuRow<Pick>> = Lane::ALL
        .iter()
        .map(|l| {
            let (label, name) = l.names();
            MenuRow::Entry(Entry::new(Pick::Lane(*l), label).key(format!("lane.{name}")).checked(*l == lane))
        })
        .collect();
    rows.push(MenuRow::Entry(Entry::separator()));
    rows.extend(["lfo", "scaleLevels"].into_iter().filter_map(|id| dialog_item(id, "")));
    rows
}

/// The piano roll panel's body: the roll with its ruler on the pattern's time axis, in the roll's
/// command scope.
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui) {
    let project = app.session.project.clone();
    let (channel, pattern) = (app.session.channel, app.session.pattern);
    let Some(ch) = project.channels.get(channel) else {
        Text::new("Add a channel to edit its notes").show(ui);
        return;
    };
    let notes = shown(&project, pattern, ch.id).map_or(&[][..], Vec::as_slice);
    if app.piano.held.stale(&project, |then, now| shown(then, pattern, ch.id) == shown(now, pattern, ch.id)) {
        app.piano.selected.clear();
    }
    if app.piano.selected_in != (channel, pattern) {
        app.piano.selected.clear();
        app.piano.selected_in = (channel, pattern);
    }
    app.piano.selected.retain(|i| *i < notes.len());
    let set = app.session.view.piano.clone();
    let bar = project.bar_ticks();
    let grid = tool_grid(app, &project);
    let step = app.snap_grid(STEP, bar);
    let highlighted = set.highlighted();
    let lane = app.piano.lane;

    let divisions: Arc<dyn TimeDivisions> = Arc::new(MusicGrid::pattern(&project, app.session.view.snap));
    let mut targets = SnapTargets::new();
    targets.grid(Arc::clone(&divisions));
    // Alt places freely.
    targets.suspend(SnapSuspend::Alt.is_held(craft::ui::runtime::pointer::mods(ui.ctx()), craft::keymap::egui::platform(ui.ctx())));
    let rolled: Vec<PianoNote> = notes
        .iter()
        .enumerate()
        .map(|(i, n)| PianoNote::new(i as u64, at(n.start), at(n.len), n.key).level(lane.frac(n).clamp(0.0, 1.0)).muted(n.muted))
        .collect();
    // Ghost notes carry the channel they belong to as their id.
    let ghosts: Vec<PianoNote> = project
        .patterns
        .get(pattern)
        .filter(|_| set.ghosts)
        .into_iter()
        .flat_map(|pat| {
            project
                .channels
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != channel)
                .flat_map(move |(i, c)| pat.notes.get(&c.id).into_iter().flatten().map(move |n| PianoNote::new(i as u64, at(n.start), at(n.len), n.key)))
        })
        .collect();
    let selection: Vec<u64> = app.piano.selected.iter().map(|i| *i as u64).collect();
    let scale: Option<[bool; 12]> = highlighted.map(|(_, tones)| std::array::from_fn(|pc| in_scale(pc as u8, set.root, tones)));
    // A key of a kit is a pad, whatever its colour on a piano: it goes by the pad's name.
    let names = |key: u8| crate::pads::key_pad(&ch.plugin, key);
    let places = |start: Tick, len: Tick| readout::place(ticks(start), ticks(len), bar);
    let held: Vec<u8> = app.piano.previewing.filter(|(on, _)| *on == channel).map(|(_, key)| key).into_iter().collect();
    let levels = NoteLevels::new(lane.names().0, lane.bipolar());
    let sweeps = [(Mods::NONE, RulerSpan::InOut)];
    let in_out = set.range.map_or((None, None), |(from, to)| (Some(at(from)), Some(at(to) - at(1))));
    let playing = app.session.record.auto_scroll && !app.session.song_mode && app.transport.playing;
    let playhead = grid::tick(app.transport.tick as f32);
    let end = at(project.pattern_len(pattern));
    let (fit_span, fit_keys) = app.piano.fit.take().map_or((None, None), |fit| (Some(fit.span), fit.keys));
    let menu_scale = highlighted.map(|(kind, _)| (set.root, kind));
    // The pattern's end, and while step edit is on the step cursor, where it writes the next played note.
    let mut marks = vec![TimeMark::new("end", "Pattern end", end, TimeMarkLook::Flag)];
    if app.session.record.step_edit {
        marks.push(TimeMark::new("step", "Step edit position", at(app.session.live.step), TimeMarkLook::Line));
    }
    let lanes = lane_rows(lane);

    let mut report: Option<PianoRollOutput> = None;
    let mut fired: Vec<Pick> = Vec::new();
    let mut unhandled: Vec<craft::ui::runtime::commands::Fired> = Vec::new();
    let View { view, top_key, cursor, anchor, .. } = &mut app.piano;
    let body = crate::widgets::built_apart(|| Stack::new().sizing(Sizing::Fill).command_scope(<PianoCommand as CommandSet>::SCOPE)).show(ui, |ui, cx| {
        #[cfg(test)]
        crate::tests_stack::diag_probe("piano roll body");
        for command in PianoCommand::ALL {
            cx.publish(command, CommandState::new().enabled(true));
        }
        cx.publish(EditCommands::SelectAll, CommandState::new().enabled(true));
        cx.publish(EditCommands::Delete, CommandState::new().enabled(true));
        // Each command is taken once, whichever run of the body takes it.
        while let Some((command, _)) = cx.take_command::<PianoCommand>() {
            fired.push(command.pick(step, bar, grid));
        }
        while let Some((command, taken)) = cx.take_command::<EditCommands>() {
            match command {
                EditCommands::SelectAll => fired.push(Pick::SelectAll),
                EditCommands::Delete => fired.push(Pick::Erase),
                // Undo, Redo and the rest are the app's.
                _ => unhandled.push(taken),
            }
        }
        let timeline = TimelineView::new("Piano roll", Bind::bound(&mut *view), grid::format(), end)
            .divisions(Arc::clone(&divisions))
            .time_keys(TimeKeys::Cells)
            .follow(FollowMode::Page, playing, playhead)
            .marks(&marks[..]);
        let timeline = match fit_span.clone() {
            Some(range) => timeline.show_range(range),
            None => timeline,
        };
        let mut shown = timeline.show(ui, |ui, _| {
            let ruler = TimelineRuler::new("Ruler", Bind::given(playhead)).automation_key("piano.ruler").sweeps(&sweeps).in_out(in_out).snap(&targets);
            let keys = PianoKeys::new("Keys", 0..=127).names(&names).held(&held).automation_key("piano.keys");
            let corner = Button::new(lane.names().0).automation_key("piano.lane.kind");
            let roll = PianoRoll::new("Piano roll", &rolled[..], Bind::bound(&mut *top_key))
                .automation_key("piano")
                .sizing(Sizing::Fill)
                .ghosts(&ghosts[..])
                .ghosts_pickable(!set.ghost_lock)
                .selection(&selection[..])
                .tool(note_tool(set.tool))
                .key_height(set.key_height)
                .snap(&targets)
                .levels(levels.clone())
                .cursor(Bind::bound(&mut *cursor))
                .cursor_anchor(Bind::bound(&mut *anchor))
                .shade_by_level(set.velocity_shade)
                .keys(keys)
                .ruler(ruler)
                .lane_corner(corner)
                .places(&places);
            let roll = match scale {
                Some(scale) => roll.scale(scale),
                None => roll,
            };
            let roll = match fit_keys.clone() {
                Some(keys) => roll.show_keys(keys),
                None => roll,
            };
            Some(roll.show(ui))
        });
        shown.settle(|_, out| report = out.take());
        if let Some(roll) = &report {
            let menu = Menu::context("Note tools", &roll.response).automation_key("piano.menu").show(ui, |ui, _| tools_menu(ui, grid, menu_scale));
            fired.extend(menu.inner.flatten());
            if let Some(corner) = &roll.lane_corner {
                let menu =
                    Menu::new("Lane").rows_key(Some("piano.menu".into())).opened_by(&corner.response, Trigger::Press).show(ui, |ui, _| menu_rows(ui, &lanes));
                fired.extend(menu.inner.flatten());
            }
        }
    });
    // A file from the browser dropped anywhere on the roll.
    let zone = body.output.rect.intersect(ui.clip_rect());
    let dropped = drag::zone_target(ui, ui.id().with("piano.drop"), DropZone::new(ui.layer_id(), zone), &PianoDrop { channel, rect: zone });

    if let Some(mut out) = report {
        if let Some(ruler) = out.ruler.take() {
            let swept = ruler.in_out.as_ref().and_then(|event| event.value()).filter(|band| band.grab == RangeGrab::Sweep).map(|band| band.range);
            if let Some(range) = swept {
                let (a, b) = (ticks(range.start), ticks(range.end()));
                app.session.view.piano.range = (a != b).then_some((a.min(b), a.max(b)));
            }
            // A click on the ruler places the step cursor (where step edit writes the next played note).
            if let Some((RulerSpan::InOut, t)) = ruler.sweep_click {
                app.exec("options.stepEdit", json!({"at": ticks(t)}));
                app.session.view.piano.range = None;
            }
        }
        applied(app, out, (channel, notes), &set);
    }
    for pick in fired {
        run(app, pick);
    }
    for taken in &unhandled {
        app.run_fired(taken);
    }
    if let Some((command, params)) = dropped {
        app.exec(command, params);
    }
}

/// Runs what the roll reported on `notes` (as this pass showed them) of `channel`, through the
/// `note.*` commands.
fn applied(app: &mut LoopcraftApp, out: PianoRollOutput, (channel, notes): (usize, &[Note]), set: &loopcraft_engine::pianoroll::State) {
    match out.select {
        Some(SelectionChange::Set(ids)) => app.piano.selected = ids.into_iter().map(|id| id as usize).collect(),
        Some(SelectionChange::Toggle(id)) => {
            let selected = &mut app.piano.selected;
            match selected.iter().position(|i| *i as u64 == id) {
                Some(at) => drop(selected.remove(at)),
                None => selected.push(id as usize),
            }
        }
        Some(SelectionChange::Clear) => app.piano.selected.clear(),
        _ => {}
    }
    if let Some(event) = out.edit {
        let mut events = EditEvents::new();
        events.push(event);
        for (edit, key) in crate::gesture::steps(&events, "note") {
            edited(app, channel, edit, key);
        }
    }
    if let Some(event) = out.level {
        let mut events = EditEvents::new();
        events.push(event);
        let lane = app.piano.lane;
        for ((id, frac), key) in crate::gesture::steps(&events, lane.names().1) {
            // Near the centre line, pan and pitch settle on it.
            let frac = if lane.bipolar() && (frac - 0.5).abs() < 0.05 { 0.5 } else { frac };
            let (command, mut params) = lane.set(id as usize, frac);
            params["channel"] = json!(channel);
            if let Some(key) = key {
                params["drag"] = json!(key);
            }
            app.exec(command, params);
        }
    }
    // A key drawn to: on the highlighted scale, when notes snap to it.
    let highlighted = set.highlighted();
    let in_key = |key: u8| match highlighted.filter(|_| set.snap_to_scale) {
        Some((_, tones)) => nearest_in_scale(key, set.root, tones),
        None => key,
    };
    let stamping = set.tool == Tool::Draw && !set.stamp.is_empty();
    let run_scale = highlighted.map_or("major", |(name, _)| name);
    for (t, key, press) in out.place {
        let mut params = json!({"channel": channel, "start": ticks(t), "key": in_key(key), "len": app.piano.note_len});
        if stamping {
            // A stamp is one undo step, and stays selected so a drag moves all of it.
            (params["kind"], params["scale"]) = (json!(set.stamp), json!(run_scale));
            app.piano.selected = app.exec("note.stamp", params).map(|made| indexes_of(&made)).unwrap_or_default();
        } else {
            // Every cell of one press, a paint stroke's first included, is one undo step.
            if set.tool != Tool::Paint {
                app.piano.selected.clear();
            }
            params["drag"] = json!(gesture::drag_key("place", press));
            app.exec("note.add", params);
        }
    }
    if let Some((t, key)) = out.activate {
        app.exec("note.add", json!({"channel": channel, "start": ticks(t), "key": key, "len": app.piano.note_len}));
    }
    if let Some(id) = out.open {
        app.piano.selected = app.piano.group(id as usize);
        open_props(app, notes);
    }
    if !out.erase.is_empty() {
        app.piano.selected.clear();
        let indexes: Vec<usize> = out.erase.iter().map(|id| *id as usize).collect();
        app.exec("note.removeMany", json!({"channel": channel, "indexes": indexes}));
    }
    // A selected note takes the selection with it.
    if let Some(id) = out.mute {
        app.exec("note.mute", json!({"channel": channel, "indexes": app.piano.group(id as usize)}));
    }
    if let Some((id, t)) = out.slice {
        app.exec("note.slice", json!({"channel": channel, "indexes": [id], "tick": ticks(t)}));
    }
    if let Some(other) = out.ghost.filter(|_| !set.ghost_lock) {
        app.exec("channel.select", json!({"channel": other}));
    }
    // One note sounds at a time: a pressed note at its own velocity, a key of the gutter or the
    // grid at the channel's.
    match out.audition {
        Some(Some((key, note))) => app.preview(Some((channel, key)), note.and_then(|id| notes.get(id as usize)).map(|n| n.vel)),
        Some(None) => app.preview(None, None),
        None => {}
    }
    if let Some(height) = out.key_height {
        app.session.view.piano.key_height = height;
    }
}

/// Runs one step of a note edit; `key` is the drag's undo merge key, none for a step of its own.
fn edited(app: &mut LoopcraftApp, channel: usize, edit: NoteEdit, key: Option<String>) {
    match edit {
        // The roll reports the move since the press: under the drag's key the engine applies it to
        // the notes as the drag found them.
        NoteEdit::Move { notes, dt, dkey } => {
            if notes.is_empty() {
                return;
            }
            let mut params = json!({"channel": channel, "indexes": notes, "dstart": delta(dt), "dkey": i64::from(dkey)});
            if let Some(key) = key {
                params["drag"] = json!(key);
            }
            app.exec("note.edit", params);
        }
        NoteEdit::Resize { note, len } => {
            let len = ticks(len).max(1);
            app.piano.note_len = len;
            let mut params = json!({"channel": channel, "index": note, "len": len});
            if let Some(key) = key {
                params["drag"] = json!(key);
            }
            app.exec("note.set", params);
        }
        // With nothing selected or under the cursor, + and − lengthen the notes drawn next.
        NoteEdit::Lengthen { notes, by } if notes.is_empty() => {
            let step = i64::from(tool_grid(app, &app.session.project.clone()));
            app.piano.note_len = (i64::from(app.piano.note_len) + delta(by)).clamp(step, i64::from(MAX_TICK)) as u32;
        }
        NoteEdit::Lengthen { notes, by } => {
            app.exec("note.edit", json!({"channel": channel, "indexes": notes, "dlen": delta(by)}));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use egui::{Pos2, pos2};
    use loopcraft_engine::{Session, View};

    use super::*;
    use crate::rig::Rig;

    /// The piano roll alone on the desk, on the first channel of a new project. Alone, so that all
    /// of it stays on screen when another test makes the interface larger (the preferences are
    /// process-wide).
    fn rig() -> Rig {
        let mut session = Session::default();
        session.view = View { browser: false, channel_rack: false, mixer: false, playlist: false, piano_roll: true, ..View::default() };
        Rig::windows(session, 1.0 / 60.0, |app| app)
    }

    /// Where `key` at `tick` is on the grid: the key's row in the gutter, and the tick on the
    /// view's axis from the gutter's right edge, where the grid begins.
    fn cell(rig: &Rig, tick: u32, key: u8) -> Pos2 {
        eprintln!(
            "DIAG the_stamp_draws_a_chord_as_one_step_and_drawn_notes_snap_to_the_scale: piano {:?} keys {:?} size {:?} top {} kh {}",
            rig.rect("piano"),
            rig.rect("piano.keys"),
            rig.size(),
            rig.app().piano.top_key,
            rig.app().session.view.piano.key_height
        );
        let row = rig.rect(&format!("piano.keys.key{key}"));
        let view = &rig.app().piano;
        pos2(row.right() + (tick as f32 - view.scroll()) * view.px_per_tick(), row.center().y)
    }

    /// Where `tick` is on the ruler.
    fn on_ruler(rig: &Rig, tick: u32) -> Pos2 {
        let ruler = rig.rect("piano.ruler");
        let view = &rig.app().piano;
        pos2(ruler.left() + (tick as f32 - view.scroll()) * view.px_per_tick(), ruler.center().y)
    }

    /// A key pressed with `modifiers` held (`"shift"`, `"ctrl"`, `"alt"`).
    fn press(rig: &mut Rig, key: &str, modifiers: &[&str]) {
        let mut params = json!({"key": key});
        for held in modifiers {
            params[*held] = json!(true);
        }
        rig.send("ui.key", params);
    }

    /// The selected channel's notes, in stored order.
    fn notes(rig: &Rig) -> Vec<Note> {
        let session = &rig.app().session;
        let id = session.project.channels[session.channel].id;
        session.project.patterns[0].notes.get(&id).cloned().unwrap_or_default()
    }

    fn steps(rig: &Rig) -> usize {
        rig.app().session.history().0.len()
    }

    /// What a step of the number `field` of the note tool `tool` changes it by.
    fn step_of(tool: &str, field: &str) -> f64 {
        let fields = pianotools::tool(tool).map_or(&[][..], |tool| tool.fields);
        match fields.iter().find(|(key, ..)| *key == field).map(|(.., input)| *input) {
            Some(pianotools::Input::Number(.., step)) => step,
            _ => panic!("{tool} has no number {field}"),
        }
    }

    /// Types `value` over what the dialog's field `field` holds.
    fn type_into(rig: &mut Rig, field: &str, value: f64) {
        rig.click(&format!("piano.dialog.{field}"));
        press(rig, "A", &["ctrl"]);
        rig.text(&value.to_string());
        rig.key("Enter");
    }

    /// Picks `option` (`keep`, `on`, `off`) of the dialog's choice `field`.
    fn choose(rig: &mut Rig, field: &str, option: &str) {
        rig.click(&format!("piano.dialog.{field}"));
        rig.click(&format!("piano.dialog.{field}.{option}"));
    }

    #[test]
    fn the_stamp_draws_a_chord_as_one_step_and_drawn_notes_snap_to_the_scale() {
        let mut rig = rig();
        rig.click("piano.stamp");
        rig.click("piano.stamp.8");
        let (chord, intervals) = CHORDS[7];
        assert_eq!(rig.app().session.view.piano.stamp, chord);
        let before = steps(&rig);
        rig.click_at(cell(&rig, 100, 72), json!({}));
        let laid = notes(&rig);
        assert_eq!(laid.len(), intervals.len() + 1, "the whole chord at once");
        assert!(laid.iter().all(|n| n.start == laid[0].start && n.len == laid[0].len), "the chord's notes share a start and a length");
        assert!(laid[0].start <= 100, "the chord starts on the grid at or before the click");
        let keys: Vec<u8> = laid.iter().map(|n| n.key).collect();
        let wanted: Vec<u8> = [0].iter().chain(intervals).map(|i| 72 + i).collect();
        assert_eq!(keys, wanted, "the clicked key and the chord's intervals above it");
        assert_eq!(steps(&rig), before + 1, "one undo step");
        assert_eq!(rig.app().piano.selected, (0..laid.len()).collect::<Vec<_>>(), "and the chord stays selected");

        // The run goes up the highlighted scale; with Snap on, from the nearest key of it.
        rig.click("piano.stamp");
        rig.click(&format!("piano.stamp.{}", CHORDS.len() + 1));
        rig.click("piano.scale.kind");
        rig.click("piano.scale.kind.1");
        rig.click("piano.scale.snap");
        let piano = &rig.app().session.view.piano;
        assert!(piano.snap_to_scale && piano.scale == SCALES[0].0);
        let major = SCALES[0].1;
        let first = laid.len();
        rig.click_at(cell(&rig, 400, 73), json!({}));
        let run: Vec<u8> = notes(&rig)[first..].iter().map(|n| n.key).collect();
        assert!(run.len() > 1, "a run of notes");
        assert_eq!(run[0], nearest_in_scale(73, 0, major), "the run starts on the scale key nearest the click");
        assert!(run.windows(2).all(|pair| pair[0] < pair[1]), "the run climbs: {run:?}");
        assert!(run.iter().all(|key| in_scale(*key, 0, major)), "every key of the run is in C major: {run:?}");

        rig.click("piano.stamp");
        rig.click("piano.stamp.0");
        rig.click_at(cell(&rig, 800, 78), json!({}));
        assert_eq!(notes(&rig).last().map(|n| n.key), Some(77), "F# is not in C major: the note lands on F");
    }

    #[test]
    fn a_note_opens_its_properties_and_the_tools_keep_to_the_time_selection() {
        let mut rig = rig();
        for start in [0, 96, 192, 288] {
            rig.run("note.add", json!({"start": start, "key": 72, "len": 48}));
        }
        // Alt+click: the note's own values, to set.
        let own = notes(&rig)[1].clone();
        eprintln!("DIAG a_note_opens_its_properties_and_the_tools_keep_to_the_time_selection: keys {:?}", rig.keys("piano"));
        rig.click_at(rig.rect("piano.note1").center(), json!({"alt": true}));
        let dialog = rig.app().session.view.piano.dialog.clone().expect("the properties are open");
        assert_eq!((dialog.tool.as_str(), &dialog.params["start"], &dialog.params["muted"]), (PROPS, &json!(own.start), &json!(false)));
        let before = steps(&rig);
        type_into(&mut rig, "velocity", f64::from(own.vel) - step_of(PROPS, "velocity"));
        type_into(&mut rig, "len", f64::from(own.len) + step_of(PROPS, "len"));
        choose(&mut rig, "slide", "on");
        rig.click("piano.dialog.go");
        let changed = notes(&rig)[1].clone();
        assert!(changed.vel < own.vel && changed.len > own.len && changed.slide, "velocity lower, length longer, slide on");
        assert_eq!((rig.app().session.view.piano.dialog.is_none(), steps(&rig)), (true, before + 1), "as one undo step");

        // With a stretch of time selected on the ruler (and no notes), the tools and Select all
        // keep to it.
        rig.h.state_mut().piano.selected.clear();
        rig.drag(on_ruler(&rig, 80), on_ruler(&rig, 230));
        let range = rig.app().session.view.piano.range.expect("the drag selects time");
        let inside = in_range(&notes(&rig), range);
        assert_eq!(inside, [1, 2], "the time selection holds the notes at 96 and 192");
        assert_eq!(rig.app().note_targets(), Some(inside.clone()));
        // The Select tool's click on empty grid puts the focus in the roll without drawing.
        rig.click("piano.tool.select");
        rig.click_at(cell(&rig, 600, 80), json!({}));
        let starts: Vec<u32> = notes(&rig).iter().map(|n| n.start).collect();
        press(&mut rig, "ArrowRight", &["shift"]);
        let moved: Vec<u32> = notes(&rig).iter().map(|n| n.start).collect();
        assert!(moved[1] > starts[1] && moved[1] - starts[1] == moved[2] - starts[2], "the notes in the time selection move a grid step later");
        assert_eq!((moved[0], moved[3]), (starts[0], starts[3]), "the notes outside it stay");
        press(&mut rig, "A", &["ctrl"]);
        assert_eq!(rig.app().piano.selected, in_range(&notes(&rig), range), "Select all keeps to the selected time");

        // Several notes: amounts to change them by, from the menu.
        rig.h.state_mut().piano.selected = vec![0, 3];
        rig.click("piano.tools");
        rig.click("piano.menu.props");
        let opened = rig.app().session.view.piano.dialog.as_ref().map(|d| (d.tool.clone(), d.params["relative"].clone()));
        assert_eq!(opened, Some((PROPS_MANY.to_string(), json!(true))));
        let before = notes(&rig);
        type_into(&mut rig, "start", step_of(PROPS_MANY, "start"));
        choose(&mut rig, "muted", "on");
        press(&mut rig, "Enter", &[]);
        let after = notes(&rig);
        for i in [0, 3] {
            assert!(after[i].start > before[i].start && after[i].muted, "selected note {i} later and muted");
        }
        for i in [1, 2] {
            assert_eq!((after[i].start, after[i].muted), (before[i].start, before[i].muted), "note {i} unselected, unchanged");
        }
        // The quick tools and a tool's dialog, by key with the focus in the roll (a click on a
        // selected note keeps the selection) and from the menu.
        rig.click_at(rig.rect("piano.note0").center(), json!({}));
        let count = notes(&rig).len();
        press(&mut rig, "U", &["ctrl"]);
        assert_eq!(notes(&rig).len(), count + 2, "the two selected notes are chopped in two");
        press(&mut rig, "R", &["alt"]);
        assert_eq!(rig.app().session.view.piano.dialog.as_ref().map(|d| d.tool.as_str()), Some("randomize"));
        press(&mut rig, "Escape", &[]);
        rig.h.state_mut().piano.selected.clear();
        rig.h.state_mut().session.view.piano.range = None;
        let count = notes(&rig).len();
        rig.click("piano.tools");
        rig.click("piano.menu.dialog.thin");
        rig.click("piano.dialog.go");
        assert!(notes(&rig).len() < count && rig.app().session.view.piano.dialog.is_none(), "thinning took notes out");

        // The selection names notes by their place. When the notes change behind the roll (here
        // one goes and another comes, which leaves as many as before) it lets go of them.
        rig.h.state_mut().piano.selected = vec![0, 1];
        rig.frames(1);
        assert_eq!(rig.app().piano.selected, [0, 1]);
        let count = notes(&rig).len();
        rig.run("note.remove", json!({"index": 0}));
        rig.run("note.add", json!({"start": 960, "key": 84}));
        assert!(notes(&rig).len() == count && rig.app().piano.selected.is_empty());
    }

    #[test]
    fn a_shift_arrow_moves_the_keyboard_cursor_while_it_shows_and_the_selection_otherwise() {
        let mut rig = rig();
        for start in [0, 96] {
            rig.run("note.add", json!({"start": start, "key": 60, "len": 48}));
        }
        rig.h.state_mut().piano.selected = vec![0, 1];
        // Tab brings the keyboard to the roll: its cursor shows, and Shift and an arrow are the
        // cursor's, which selects from where it stood.
        for _ in 0..40 {
            if rig.focused().as_deref() == Some("piano") {
                break;
            }
            rig.key("Tab");
        }
        assert_eq!(rig.focused().as_deref(), Some("piano"), "Tab reaches the roll");
        let (starts, cursor) = (notes(&rig).iter().map(|n| n.start).collect::<Vec<_>>(), rig.app().piano.cursor);
        press(&mut rig, "ArrowRight", &["shift"]);
        assert_eq!(notes(&rig).iter().map(|n| n.start).collect::<Vec<_>>(), starts, "no note moved");
        assert!(rig.app().piano.cursor.0 > cursor.0, "the cursor went a step later");
        assert_eq!(rig.app().piano.selected, [0], "and selects the note it swept over");
    }
}
