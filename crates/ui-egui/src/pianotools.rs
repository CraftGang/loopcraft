//! The piano roll's tool dialog: one small window for whichever note tool takes numbers
//! (quantize, strum, randomize, the LFO, a note's properties…). [`TOOLS`] says what each tool's
//! command takes; the dialog edits those parameters in `Session::view.piano.dialog` (so `inspect`
//! shows them) and Apply runs the command on what the piano roll's tools act on: the selected
//! notes, else the time selection, else every note.
//!
//! The playlist's clip tools that take numbers (consolidating, a clip's pitch and stretch, chopping
//! and stripping silence) use the same window: their commands are not `note.*`, the clip or clips
//! they work on ride along as a fixed parameter, and Apply runs the command as the playlist does.

use craft::ui::contract::Bind;
use craft::ui::dialog::dialog_id;
use craft::ui::patterns::form_dialogs::{DialogFields, FieldValue, HostedParamDialog, Param, ParamDialog, ParamKind};
use craft::ui::runtime::env::Label;
use loopcraft_engine::pianoroll::{Dialog, SHAPES};
use serde_json::{Map, Value, json};

use crate::{LoopcraftApp, piano};

/// The key the dialog's rows and buttons are found under: `piano.dialog.<param>`, `.go`, `.cancel`.
const DIALOG_KEY: &str = "piano.dialog";

/// The control a parameter gets.
#[derive(Clone, Copy)]
pub(crate) enum Input {
    /// A number: the least, the most, where it starts and what a press of its keys changes it by.
    Number(f64, f64, f64, f64),
    /// One of these names; it starts on the first.
    Choice(&'static [&'static str]),
    /// On or off.
    Switch,
    /// On, off, or left as each note has it.
    Maybe,
    /// Always on, and not shown: what makes this tool differ from another on the same command.
    Fixed,
}

pub(crate) struct Tool {
    /// The interface's name for the tool: its menu entry is `piano.menu.dialog.<id>`.
    pub id: &'static str,
    pub label: &'static str,
    pub command: &'static str,
    /// Each parameter: its key, its caption and its control.
    pub fields: &'static [(&'static str, &'static str, Input)],
}

/// The properties of one note, and of several at once (as changes to each note's own).
pub(crate) const PROPS: &str = "props";
pub(crate) const PROPS_MANY: &str = "propsMany";

/// More ticks than a pattern is ever long.
const TICKS: f64 = 1e6;
const GRID: (&str, &str, Input) = ("grid", "Grid (ticks)", Input::Number(1.0, 384.0, 24.0, 6.0));
const SEED: (&str, &str, Input) = ("seed", "Seed", Input::Number(0.0, 9999.0, 1.0, 1.0));
const LEVEL: (&str, &str, Input) = ("field", "Level", Input::Choice(&["velocity", "pan", "fine"]));
const TIMING: f64 = 96.0;
/// What a clip tool works on: handed over as the dialog opens, and not shown.
const CLIP: (&str, &str, Input) = ("clip", "", Input::Fixed);
const CLIPS: (&str, &str, Input) = ("clips", "", Input::Fixed);

pub(crate) const TOOLS: &[Tool] = &[
    Tool {
        id: "quantize",
        label: "Quantize",
        command: "note.quantize",
        fields: &[GRID, ("strength", "Strength", Input::Number(0.0, 1.0, 1.0, 0.05)), ("ends", "Ends too", Input::Switch)],
    },
    Tool { id: "staccato", label: "Staccato", command: "note.staccato", fields: &[("factor", "Length", Input::Number(0.0, 1.0, 0.5, 0.05))] },
    Tool {
        id: "arpeggiate",
        label: "Arpeggiate",
        command: "note.arpeggiate",
        fields: &[GRID, ("direction", "Pattern", Input::Choice(&["up", "down", "updown"])), ("range", "Octaves", Input::Number(1.0, 4.0, 1.0, 1.0))],
    },
    Tool { id: "strum", label: "Strum", command: "note.strum", fields: &[("amount", "Ticks apart", Input::Number(-TIMING, TIMING, 6.0, 1.0))] },
    Tool { id: "chop", label: "Chop", command: "note.chop", fields: &[GRID, ("gate", "Gate", Input::Number(0.0, 1.0, 1.0, 0.05))] },
    Tool {
        id: "claw",
        label: "Claw machine",
        command: "note.claw",
        fields: &[
            ("period", "Period (beats)", Input::Choice(&["1", "2", "4", "8", "16"])),
            ("parts", "Parts", Input::Choice(&["4", "3", "2", "none"])),
            ("cut", "Cut part", Input::Number(1.0, 4.0, 4.0, 1.0)),
            ("spread", "Time spread", Input::Number(-1.0, 1.0, 0.0, 0.05)),
            ("close_up", "Close up", Input::Switch),
            ("keep_short", "Keep short notes", Input::Switch),
        ],
    },
    Tool {
        id: "flam",
        label: "Flam",
        command: "note.flam",
        fields: &[
            ("ms", "Apart (ms)", Input::Number(-100.0, 100.0, -33.0, 1.0)),
            ("early", "Early", Input::Switch),
            ("velocity", "Velocity", Input::Number(0.0, 1.0, 0.66, 0.01)),
        ],
    },
    Tool {
        id: "thin",
        label: "Thin out",
        command: "note.thin",
        fields: &[("every", "Drop one in", Input::Number(2.0, 64.0, 2.0, 1.0)), ("offset", "Starting at", Input::Number(0.0, 63.0, 0.0, 1.0))],
    },
    Tool {
        id: "randomize",
        label: "Randomize",
        command: "note.randomize",
        fields: &[("velocity", "Velocity", Input::Number(0.0, 1.0, 0.2, 0.05)), ("timing", "Timing (ticks)", Input::Number(0.0, TIMING, 0.0, 1.0)), SEED],
    },
    Tool {
        id: "humanize",
        label: "Humanize",
        command: "note.humanize",
        fields: &[("velocity", "Velocity", Input::Number(0.0, 1.0, 0.08, 0.01)), ("timing", "Timing (ticks)", Input::Number(0.0, TIMING, 4.0, 1.0)), SEED],
    },
    Tool {
        id: "scaleLevels",
        label: "Scale levels",
        command: "note.scaleLevels",
        fields: &[
            LEVEL,
            ("multiply", "Multiply", Input::Number(0.0, 4.0, 1.0, 0.05)),
            ("offset", "Offset", Input::Number(-1.0, 1.0, 0.0, 0.05)),
            ("tension", "Tension", Input::Number(-1.0, 1.0, 0.0, 0.05)),
        ],
    },
    Tool {
        id: "lfo",
        label: "LFO",
        command: "note.lfo",
        fields: &[
            LEVEL,
            ("shape", "Shape", Input::Choice(SHAPES)),
            ("rate", "Beats a cycle", Input::Number(0.0625, 64.0, 1.0, 0.25)),
            ("depth", "Depth", Input::Number(0.0, 1.0, 0.3, 0.05)),
            ("phase", "Phase", Input::Number(0.0, 1.0, 0.0, 0.05)),
            SEED,
        ],
    },
    Tool { id: "transpose", label: "Transpose", command: "note.transpose", fields: &[("semitones", "Semitones", Input::Number(-48.0, 48.0, 0.0, 1.0))] },
    Tool { id: "length", label: "Length", command: "note.setLength", fields: &[("len", "Ticks", Input::Number(1.0, TICKS, 24.0, 6.0))] },
    Tool { id: "fine", label: "Fine pitch", command: "note.fine", fields: &[("cents", "Cents", Input::Number(-100.0, 100.0, 0.0, 5.0))] },
    Tool {
        id: "consolidate",
        label: "Consolidate to audio",
        command: "playlist.consolidate",
        fields: &[
            CLIPS,
            ("background", "", Input::Fixed),
            ("tail", "Tail (seconds)", Input::Number(0.0, 60.0, 0.0, 0.5)),
            ("effects", "Through effects", Input::Switch),
        ],
    },
    Tool {
        id: "clipPitch",
        label: "Clip pitch and stretch",
        command: "playlist.clipProps",
        fields: &[
            CLIP,
            ("transpose", "Transpose (semitones)", Input::Number(-24.0, 24.0, 0.0, 1.0)),
            ("fine", "Fine pitch (cents)", Input::Number(-100.0, 100.0, 0.0, 5.0)),
            ("stretch", "Stretch (times)", Input::Number(0.25, 4.0, 1.0, 0.05)),
        ],
    },
    Tool { id: "fitBars", label: "Fit to bars", command: "playlist.clipProps", fields: &[CLIP, ("bars", "Bars", Input::Number(1.0, 64.0, 1.0, 1.0))] },
    Tool {
        id: "chopClip",
        label: "Chop at transients",
        command: "playlist.chop",
        fields: &[CLIP, ("sensitivity", "Sensitivity", Input::Number(0.0, 1.0, 0.5, 0.05))],
    },
    Tool {
        id: "stripSilence",
        label: "Strip silence",
        command: "playlist.stripSilence",
        fields: &[
            CLIP,
            ("threshold", "Threshold (dB)", Input::Number(-90.0, 0.0, -48.0, 1.0)),
            ("min", "Shortest silence (ms)", Input::Number(10.0, 5000.0, 100.0, 10.0)),
        ],
    },
    Tool {
        id: PROPS,
        label: "Note properties",
        command: "note.props",
        fields: &[
            ("velocity", "Velocity", Input::Number(0.0, 1.0, 0.8, 0.05)),
            ("pan", "Pan", Input::Number(-1.0, 1.0, 0.0, 0.05)),
            ("fine", "Fine pitch (cents)", Input::Number(-100.0, 100.0, 0.0, 5.0)),
            ("start", "Start (ticks)", Input::Number(0.0, TICKS, 0.0, 6.0)),
            ("len", "Length (ticks)", Input::Number(1.0, TICKS, 24.0, 6.0)),
            ("muted", "Muted", Input::Maybe),
            ("slide", "Slide", Input::Maybe),
        ],
    },
    Tool {
        id: PROPS_MANY,
        label: "Note properties: change by",
        command: "note.props",
        fields: &[
            ("relative", "", Input::Fixed),
            ("velocity", "Velocity", Input::Number(-1.0, 1.0, 0.0, 0.05)),
            ("pan", "Pan", Input::Number(-2.0, 2.0, 0.0, 0.05)),
            ("fine", "Fine pitch (cents)", Input::Number(-200.0, 200.0, 0.0, 5.0)),
            ("start", "Start (ticks)", Input::Number(-TICKS, TICKS, 0.0, 6.0)),
            ("len", "Length (ticks)", Input::Number(-TICKS, TICKS, 0.0, 6.0)),
            ("muted", "Muted", Input::Maybe),
            ("slide", "Slide", Input::Maybe),
        ],
    },
];

pub(crate) fn tool(id: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|tool| tool.id == id)
}

/// A number as the commands take it: whole where its tool steps by whole numbers (ticks, counts
/// and seeds are integers).
fn stored(value: f64, step: f64) -> Value {
    if step >= 1.0 { json!(value.round() as i64) } else { json!(value) }
}

/// Opens the dialog of the tool `id` on its defaults, with what `given` says of its parameters
/// over them.
pub(crate) fn open(app: &mut LoopcraftApp, id: &str, given: &Value) {
    let Some(tool) = tool(id) else { return };
    let start = |input: &Input| match *input {
        Input::Number(_, _, start, step) => stored(start, step),
        Input::Choice(names) => json!(names.first()),
        Input::Switch => json!(false),
        Input::Maybe => Value::Null,
        Input::Fixed => json!(true),
    };
    let params = tool.fields.iter().map(|(key, _, input)| (key.to_string(), given.get(*key).cloned().unwrap_or_else(|| start(input)))).collect();
    app.session.view.piano.dialog = Some(Dialog { tool: id.to_string(), params });
}

/// The values of a tool's shown fields as the dialog holds them. The one place that maps a
/// command parameter to a form value; [`params_of`] is its inverse.
fn fields_of(tool: &Tool, params: &Map<String, Value>) -> DialogFields {
    let mut fields = DialogFields::new();
    for (key, _, input) in tool.fields {
        if let Some(value) = params.get(*key).and_then(|value| field_of(input, value)) {
            fields.set(*key, value);
        }
    }
    fields
}

/// One command parameter as the form value its row holds; `None` for a fixed parameter, which has
/// no row, and for a value the row cannot hold.
fn field_of(input: &Input, value: &Value) -> Option<FieldValue> {
    match input {
        Input::Number(..) => value.as_f64().map(Into::into),
        Input::Choice(_) => value.as_str().map(Into::into),
        Input::Switch => value.as_bool().map(Into::into),
        Input::Maybe => Some(
            match value.as_bool() {
                Some(true) => "on",
                Some(false) => "off",
                None => "keep",
            }
            .into(),
        ),
        Input::Fixed => None,
    }
}

/// One command parameter as the form holds it under `key`; the inverse of [`field_of`].
fn value_of(input: &Input, fields: &DialogFields, key: &str) -> Option<Value> {
    match *input {
        Input::Number(_, _, _, step) => fields.number(key).map(|number| stored(number, step)),
        Input::Choice(_) => fields.text(key).map(|text| json!(text)),
        Input::Switch => fields.bool(key).map(Value::Bool),
        Input::Maybe => fields.text(key).map(|text| match text {
            "on" => json!(true),
            "off" => json!(false),
            _ => Value::Null,
        }),
        Input::Fixed => None,
    }
}

/// `base` (which carries the fixed parameters) with every shown parameter read from `fields`.
fn params_of(tool: &Tool, base: &Map<String, Value>, fields: &DialogFields) -> Map<String, Value> {
    let mut params = base.clone();
    for (key, _, input) in tool.fields {
        if let Some(value) = value_of(input, fields, key) {
            params.insert((*key).to_string(), value);
        }
    }
    params
}

/// The rows of a tool's form: one per shown field.
fn rows(tool: &Tool) -> Vec<Param> {
    let option = |name: &str, label: String| (name.to_string(), Label::from(label));
    tool.fields
        .iter()
        .filter_map(|(key, caption, input)| {
            let kind = match *input {
                Input::Number(min, max, start, step) => ParamKind::number(Some(min), Some(max), start, step, if step >= 1.0 { 0 } else { 2 }),
                Input::Choice(names) => {
                    ParamKind::choice(names.iter().map(|name| option(name, piano::title(name))).collect(), names.first().map(|name| name.to_string()))
                }
                Input::Switch => ParamKind::bool(false),
                Input::Maybe => {
                    ParamKind::choice(vec![option("keep", "Keep".into()), option("on", "On".into()), option("off", "Off".into())], Some("keep".to_string()))
                }
                Input::Fixed => return None,
            };
            Some(Param::new(*key, *caption, kind))
        })
        .collect()
}

/// The form of `tool` over the values the host keeps. OK is Apply and the second button Close.
fn build<'b>(tool: &'static Tool, fields: &'b mut DialogFields) -> ParamDialog<'b> {
    ParamDialog::new(DIALOG_KEY, tool.label, rows(tool))
        .values(Bind::bound(fields))
        .ok_key("go")
        .ok_label(Label::from("Apply"))
        .cancel_label(Label::from("Close"))
}

/// What the tool acts on, as the line under the rows says it.
fn target_line(app: &LoopcraftApp, tool: &Tool, params: &Map<String, Value>) -> String {
    let clips = params.get("clips").and_then(Value::as_array).map_or(1, Vec::len);
    match app.note_targets() {
        _ if on_clips(tool) && clips == 1 => "On the clip".to_string(),
        _ if on_clips(tool) => format!("On the {clips} selected clips"),
        Some(notes) if app.piano.selected.is_empty() => format!("On the {} notes in the time selection", notes.len()),
        Some(notes) if notes.len() == 1 => "On the selected note".to_string(),
        Some(notes) => format!("On the {} selected notes", notes.len()),
        None => "On every note".to_string(),
    }
}

/// The note tools' dialog, shown in the hub's workspace pass: the one tool `view.piano.dialog`
/// names has a form open, and every other tool's is closed. The session mirror and the form's
/// values agree after each pass: an edit in the form writes the mirror, and a mirror set from
/// outside (`open`, automation) is pushed into the form. Apply runs the tool's command; a command
/// that refuses keeps the form open on the reason.
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut egui::Ui) {
    let wanted = app.session.view.piano.dialog.clone();
    let wanted_tool = wanted.as_ref().and_then(|dialog| tool(&dialog.tool));
    if wanted.is_some() && wanted_tool.is_none() {
        app.session.view.piano.dialog = None;
    }
    for other in TOOLS.iter().filter(|other| Some(other.id) != wanted_tool.map(|tool| tool.id)) {
        let id = dialog_id((DIALOG_KEY, other.id));
        app.dialogs.close_by_id(id);
        // What a closed form left is no answer to anything.
        drop(app.dialogs.take_by_id::<HostedParamDialog>(id));
    }
    let (Some(shown), Some(tool)) = (wanted, wanted_tool) else { return };
    let id = dialog_id((DIALOG_KEY, tool.id));
    // Close, Escape and the title's close action end the sitting; so does a closed Apply.
    if app.dialogs.take_by_id::<HostedParamDialog>(id).is_some() {
        app.session.view.piano.dialog = None;
        return;
    }
    if app.dialogs.get_mut_by_id::<HostedParamDialog>(id).is_none() {
        let line = target_line(app, tool, &shown.params);
        let mut form = HostedParamDialog::new(ui.ctx(), DIALOG_KEY, fields_of(tool, &shown.params), move |fields| build(tool, fields));
        form.set_notes(vec![line.into()]);
        app.dialogs.open(form.modeless().held_ok().instance(tool.id));
        return;
    }
    let line = target_line(app, tool, &shown.params);
    let Some(form) = app.dialogs.get_mut_by_id::<HostedParamDialog>(id) else { return };
    let mut params = shown.params.clone();
    if form.take_edited().is_empty() {
        for (key, _, input) in tool.fields {
            let held = value_of(input, form.fields(), key);
            if let Some(want) = params.get(*key).and_then(|value| field_of(input, value)).filter(|_| held.as_ref() != params.get(*key)) {
                form.set_field(*key, want);
            }
        }
    } else {
        params = params_of(tool, &params, form.fields());
    }
    form.set_notes(vec![line.into()]);
    let filed = form.take_ok().map(|ok| params_of(tool, &params, &ok.fields));
    app.session.view.piano.dialog = Some(Dialog { params: params.clone(), ..shown });
    let Some(params) = filed else { return };
    // A command that refuses its parameters keeps the dialog open on the reason (in the status).
    let done =
        if on_clips(tool) { app.clip_command(tool.command, Value::Object(params)).is_some() } else { app.note_tool(tool.command, Value::Object(params)) };
    let answer = if done { Ok(()) } else { Err(Label::from(app.status.clone())) };
    if let Some(form) = app.dialogs.get_mut_by_id::<HostedParamDialog>(id) {
        form.answer_ok(answer);
    }
    if done {
        app.session.view.piano.dialog = None;
    }
}

/// Whether the tool is one of the playlist's, on clips, not one of the piano roll's, on notes.
fn on_clips(tool: &Tool) -> bool {
    !tool.command.starts_with("note.")
}
