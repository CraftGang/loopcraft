//! The settings window (Options ▸ Audio / MIDI / General / Theme settings and Keyboard shortcuts)
//! and the part of the app that follows the preferences: the autosave interval and, through the
//! hosts, the audio devices and MIDI input and output ports.
//!
//! The window owns no settings. Every control sends `options.set`, so a person, an agent and the
//! saved file all go through the same validation; what the engine then holds is applied here once
//! per change (see [`follow`]), whether it came from this window or from a command. Scale,
//! contrast and motion are read from the preferences by the root env each frame, not here.

use std::collections::BTreeSet;

use craft::audio::ui::meter::{LevelMeter, MeterZones};
use craft::behavior::{Axis, DragModifier, DragModifiers, EditEvent};
use craft::menu::shortcuts::{BindingEdit, DialogState, Options, ShortcutsPage};
use craft::theme::variant::Tone;
use craft::theme_store::ui::{ThemeChip, ThemeChipLook};
use craft::ui::buttons::{Button, ToggleButton};
use craft::ui::choice::{RadioGroup, Switch, SwitchLook};
use craft::ui::contract::{Bind, Entry, Pad, Props as _, Scroll, Show as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::form::Field;
use craft::ui::layout_components::{Row, Stack};
use craft::ui::patterns::preferences::{PageSpec, PrefValue, PreferencesLayout, PreferencesModel, PreferencesPage, PreferencesState};
use craft::ui::pickers::{Select, SelectLook};
use craft::ui::runtime::env::Label;
use craft::ui::style::SurfaceKind;
use craft::ui::text::{NumberFace, NumberField};
use egui::Ui;
use loopcraft_engine::prefs::{self, Tab};
use loopcraft_engine::{COMMANDS, Theme};
use serde_json::{Value, json};

use crate::midi::{MidiEvent, MidiInputHost, MidiOutputHost};
use crate::theme as t;
use crate::{AudioSettingsHost, LoopcraftApp, control};

/// How long the test tone sounds, in seconds.
const TONE: f64 = 0.4;

pub(crate) struct State {
    host: Option<Box<dyn AudioSettingsHost>>,
    /// The preferences revision that has been applied; `None` applies them on the next frame.
    seen: Option<u64>,
    /// The audio settings last handed to the host, and what it opened (or why it could not).
    applied: Option<Value>,
    opened: Option<Result<String, String>>,
    /// Whether the host is currently opening an audio output in the background.
    opening: bool,
    midi: Option<Box<dyn MidiInputHost>>,
    /// The MIDI input ports last handed to the host to open.
    midi_applied: Option<BTreeSet<String>>,
    midi_out: Option<Box<dyn MidiOutputHost>>,
    /// The MIDI output port last handed to the host to open.
    midi_out_applied: Option<String>,
    /// Audio output, audio input, MIDI input and MIDI output names, listed when a device tab opens and on Rescan.
    devices: Option<[Vec<String>; 4]>,
    /// Seconds between recovery copies.
    pub autosave_secs: f64,
    /// The test tone that is sounding: when to end it, and its channel.
    tone: Option<(f64, usize)>,
    /// The tabbed page's state: which tab it shows is written from `view.settings` each pass.
    page: PreferencesState,
    /// The Keyboard tab's search, scroll and the cell that is recording.
    shortcuts: DialogState,
    /// The number being scrubbed (keyed by its control) and the value it shows until the scrub
    /// lands; the setting is written once, when it does.
    number_preview: Option<(String, f64)>,
}

impl State {
    /// Follows the preferences from the next change on; what is saved is not applied (the
    /// snapshot harness and tests look the same on every machine).
    pub fn new() -> Self {
        State {
            host: None,
            seen: Some(prefs::revision()),
            applied: None,
            opened: None,
            opening: false,
            midi: None,
            midi_applied: None,
            midi_out: None,
            midi_out_applied: None,
            devices: None,
            autosave_secs: f64::from(prefs::Prefs::default().autosave_secs),
            tone: None,
            page: PreferencesState::default(),
            shortcuts: DialogState::default(),
            number_preview: None,
        }
    }

    /// For hosts with a real user: the saved preferences apply from the first frame, audio included.
    pub fn attach(&mut self, host: Box<dyn AudioSettingsHost>) {
        self.host = Some(host);
        self.seen = None;
    }

    /// The MIDI input ports the saved preferences switch on open from the first frame.
    pub fn attach_midi(&mut self, host: Box<dyn MidiInputHost>) {
        self.midi = Some(host);
        self.seen = None;
    }

    /// The MIDI output port the saved preferences name opens from the first frame.
    pub fn attach_midi_output(&mut self, host: Box<dyn MidiOutputHost>) {
        self.midi_out = Some(host);
        self.seen = None;
    }

    pub fn persistent(&self) -> bool {
        self.host.is_some()
    }

    /// How late what is played is heard, as far as the open output says.
    pub fn output_latency(&self) -> Option<crate::Latency> {
        self.host.as_ref().and_then(|host| host.latency())
    }

    /// What arrived on the MIDI inputs since the last frame.
    pub fn midi_events(&mut self) -> Vec<(std::sync::Arc<str>, MidiEvent)> {
        self.midi.as_mut().map(|host| host.poll()).unwrap_or_default()
    }

    /// Sends one message to the MIDI output port, where there is one.
    pub fn midi_send(&mut self, message: &[u8]) {
        if let Some(host) = self.midi_out.as_mut() {
            host.send(message);
        }
    }

    /// Tells the MIDI output where the transport is and what its sync sends.
    pub fn midi_cue(&mut self, cue: loopcraft_midi::sync::Cue) {
        if let Some(host) = self.midi_out.as_mut() {
            host.cue(cue);
        }
    }

    /// Lists the audio and MIDI devices again and reopens them.
    fn rescan(&mut self) {
        (self.devices, self.applied, self.opening, self.midi_applied, self.midi_out_applied, self.seen) = (None, None, false, None, None, None);
    }
}

/// Tone expiry, then once per prefs revision the autosave interval, the MIDI in and out opening
/// and the audio apply.
pub(crate) fn follow(app: &mut LoopcraftApp) {
    if let Some((_, channel)) = app.settings.tone.filter(|(until, _)| app.now >= *until) {
        app.settings.tone = None;
        app.exec("channel.noteOff", json!({"channel": channel, "key": loopcraft_project::ROOT_KEY}));
    }
    if let Some(opened) = app.settings.host.as_mut().and_then(|host| host.poll()) {
        if let Err(e) = &opened {
            // The app runs on, silent, and says why.
            app.status = format!("No audio: {e}");
        }
        app.settings.opening = false;
        app.settings.opened = Some(opened);
    }
    if app.session.view.settings.is_none() {
        // Listed again the next time the window opens: devices come and go.
        app.settings.devices = None;
    }
    let revision = prefs::revision();
    if app.settings.seen == Some(revision) {
        return;
    }
    app.settings.seen = Some(revision);
    let prefs = app.session.prefs();
    app.settings.autosave_secs = f64::from(prefs.autosave_secs);
    if app.settings.midi_applied.as_ref() != Some(&prefs.midi_inputs)
        && let Some(midi) = app.settings.midi.as_mut()
    {
        // A port that is switched on but not connected is no error: it is simply not heard.
        if let Err(e) = midi.open(&prefs.midi_inputs) {
            app.status = format!("MIDI input: {e}");
        }
        app.settings.midi_applied = Some(prefs.midi_inputs.clone());
    }
    if app.settings.midi_out_applied.as_ref() != Some(&prefs.midi_output_port)
        && let Some(midi) = app.settings.midi_out.as_mut()
    {
        if let Err(e) = midi.open(&prefs.midi_output_port) {
            app.status = format!("MIDI output: {e}");
        }
        app.settings.midi_out_applied = Some(prefs.midi_output_port.clone());
    }
    let audio = json!([prefs.output_device, prefs.input_device, prefs.buffer_size, prefs.sample_rate]);
    if app.settings.applied.as_ref() == Some(&audio) {
        return;
    }
    let Some(host) = app.settings.host.as_mut() else { return };
    app.settings.applied = Some(audio);
    match host.start_apply(&prefs) {
        Some(opened) => {
            if let Err(e) = &opened {
                // The app runs on, silent, and says why.
                app.status = format!("No audio: {e}");
            }
            app.settings.opening = false;
            app.settings.opened = Some(opened);
        }
        None => {
            app.settings.opening = true;
            app.settings.opened = None;
        }
    }
}

/// The Settings tool-window body: the tabbed preferences page and the Reset/Close footer.
///
/// Controls act on what their output reports. A body can run twice in a pass (a measuring run,
/// then the real one), and only the real run senses input, so an action is taken once.
pub(crate) fn body(app: &mut LoopcraftApp, ui: &mut Ui) {
    let Some(tab) = app.session.view.settings else { return };
    // The page binds its state while the pages borrow the app: it is lent out for the pass.
    let mut state = std::mem::take(&mut app.settings.page);
    state.selected = tab.id().to_string();
    let _ = PreferencesPage::new(Bind::bound(&mut state)).layout(PreferencesLayout::Tabs).automation_key("settings").show(ui, &mut Pages(&mut *app));
    // A tab press lands in the bound state; the tab shown is the session's, so it goes through the command.
    let pressed = Tab::ALL.into_iter().find(|other| *other != tab && other.id() == state.selected);
    app.settings.page = state;
    if let Some(other) = pressed {
        app.exec(&format!("options.{}", other.id()), json!({}));
    }

    let (reset, close) = Row::new()
        .fill_width()
        .show(ui, |ui, _| {
            let reset = Button::new("Reset to defaults").tooltip("Puts every setting back as it came").automation_key("settings.reset").show(ui).clicks > 0;
            let close = Button::new("Close").tooltip("Close the settings").automation_key("settings.close").show(ui).clicks > 0;
            (reset, close)
        })
        .inner
        .unwrap_or_default();
    if reset {
        app.exec("options.reset", json!({}));
    }
    if close {
        app.session.view.settings = None;
    }
}

/// The caption of a tab, in [`Tab::ALL`] order.
fn caption(tab: Tab) -> &'static str {
    match tab {
        Tab::Audio => "Audio",
        Tab::Midi => "MIDI",
        Tab::General => "General",
        Tab::Keyboard => "Keyboard",
        Tab::Theme => "Theme",
    }
}

/// The five pages over the app: each is drawn by the app, and each control sends its command.
struct Pages<'a>(&'a mut LoopcraftApp);

impl PreferencesModel for Pages<'_> {
    fn pages(&self) -> Vec<PageSpec<'_>> {
        Tab::ALL.into_iter().map(|tab| PageSpec::custom(tab.id(), caption(tab))).collect()
    }

    /// Every row is the app's own: nothing reaches the page's rows.
    fn set(&mut self, _: &str, _: PrefValue) {}

    fn custom_row(&mut self, _: &mut Ui, _: &str) -> bool {
        false
    }

    /// The edits go to the engine as commands; the page keeps no draft, so nothing changes in it.
    fn custom_page(&mut self, ui: &mut Ui, page: &str) -> bool {
        let Some(tab) = Tab::ALL.into_iter().find(|tab| tab.id() == page) else { return false };
        let current = json!(self.0.session.prefs());
        #[cfg(test)]
        crate::tests_stack::diag_probe(&format!("settings page {tab:?}"));
        match tab {
            Tab::Audio => audio_page(self.0, ui, &current),
            Tab::Midi => midi_page(self.0, ui, &current),
            Tab::General => general_page(self.0, ui, &current),
            Tab::Keyboard => keyboard_page(self.0, ui),
            Tab::Theme => theme_page(self.0, ui),
        }
        false
    }

    /// Reset to defaults is the footer's, over every page at once.
    fn reset_page(&mut self, _: &str) {}
}

/// The entries of a drop-down, keyed `0..n` so that the rows are `<id>.<n>`.
fn entries(options: &[(String, Value)]) -> Vec<Entry<Value>> {
    options.iter().enumerate().map(|(n, (name, value))| Entry::new(value.clone(), name.clone()).key(n.to_string())).collect()
}

/// A drop-down that shows which of `options` is `value`; the one picked from it. A device that is
/// saved but not plugged in keeps its name on show.
fn select(ui: &mut Ui, id: &str, caption: &'static str, value: &Value, options: &[(String, Value)], hint: &'static str) -> Option<Value> {
    #[cfg(test)]
    crate::tests_stack::diag_probe("settings select");
    let entries = entries(options);
    let saved = value.as_str().unwrap_or("?");
    Select::new(caption, Bind::given(value.clone()), &entries)
        .look(SelectLook::Field)
        .unlisted_label(Label::from(format!("{saved} (not connected)")))
        .tooltip(hint)
        .automation_key(id.to_owned())
        .show(ui)
        .value()
        .cloned()
}

/// A captioned drop-down over the setting `key`: the picked choice is sent as `options.set`.
fn choice_row(
    app: &mut LoopcraftApp,
    ui: &mut Ui,
    id: &str,
    caption: &'static str,
    key: &str,
    current: &Value,
    options: &[(String, Value)],
    hint: &'static str,
) {
    let picked = Field::new(caption).show(ui, |ui, _| select(ui, id, caption, &current[key], options, hint)).inner.flatten();
    if let Some(option) = picked {
        app.exec("options.set", json!({key: option}));
    }
}

/// A lamp switch showing `on`; whether it was pressed this pass.
fn switched(ui: &mut Ui, id: &str, label: Option<&'static str>, on: bool, hint: &'static str) -> bool {
    let switch = Switch::new(Bind::given(on)).look(SwitchLook::Lamp).tooltip(hint).automation_key(id.to_owned());
    let switch = match label {
        Some(label) => switch.label(label),
        None => switch,
    };
    switch.show(ui).value().is_some()
}

/// A captioned lamp over the boolean setting `key`.
fn lamp_row(app: &mut LoopcraftApp, ui: &mut Ui, id: &str, caption: &'static str, key: &str, current: &Value, hint: &'static str) {
    let on = current[key] == true;
    if Field::new(caption).show(ui, |ui, _| switched(ui, id, None, on, hint)).inner.unwrap_or(false) {
        app.exec("options.set", json!({key: !on}));
    }
}

/// A number in a display that is dragged up or down (Shift drags finely, an arrow key steps it):
/// in steps of `unit` between `min` and `max`, half a unit a point of travel. A running scrub
/// shows in `preview`; the value to write comes once, when the scrub or step lands, rounded to
/// `unit` and clamped. A press with no travel proposes nothing, so it writes nothing.
fn readout(
    preview: &mut Option<(String, f64)>,
    ui: &mut Ui,
    id: &str,
    caption: &'static str,
    stored: f64,
    (unit, min, max): (f64, f64, f64),
    show: &dyn Fn(f64) -> String,
    hint: &'static str,
) -> Option<f64> {
    let shown = preview.as_ref().filter(|(at, _)| at == id).map_or(stored, |(_, value)| *value);
    let out = NumberField::new(caption, Bind::given(Some(shown)))
        .face(NumberFace::Readout)
        .scrub_axis(Axis::Y)
        .range(min..=max)
        .step(unit)
        .scrub_step(unit * 0.5)
        .pointer_modifiers(DragModifiers::new(Some(DragModifier::Shift), None))
        .format(|value| show(value))
        .tooltip(hint)
        .automation_key(id.to_owned())
        .show(ui);
    let events = &out.edit.events;
    if let Some(value) = events.committed().copied().flatten() {
        *preview = None;
        return Some(((value / unit).round() * unit).clamp(min, max));
    }
    if matches!(events.ended(), Some(EditEvent::Cancel { .. })) {
        *preview = None;
    } else if let Some(Some(value)) = events.value() {
        *preview = Some((id.to_owned(), *value));
    }
    None
}

fn numbers(values: &[u32], default: &str, unit: &str) -> Vec<(String, Value)> {
    values.iter().map(|v| (if *v == 0 { default.to_string() } else { format!("{v} {unit}") }, json!(v))).collect()
}

/// The choices of a device drop-down: `none` (what an empty name means), then the devices.
fn devices(none: &str, names: &[String]) -> Vec<(String, Value)> {
    std::iter::once((none.to_string(), json!(""))).chain(names.iter().map(|n| (n.clone(), json!(n)))).collect()
}

/// The device names (audio outputs, audio inputs, MIDI inputs, MIDI outputs), asked of the hosts
/// when a device tab opens and on Rescan.
fn listed(state: &mut State) -> &[Vec<String>; 4] {
    state.devices.get_or_insert_with(|| {
        let [outputs, inputs] = state.host.as_ref().map(|h| [h.outputs(), h.inputs()]).unwrap_or_default();
        let midi = [state.midi.as_ref().map(|m| m.ports()), state.midi_out.as_ref().map(|m| m.ports())].map(Option::unwrap_or_default);
        let [midi_inputs, midi_outputs] = midi;
        [outputs, inputs, midi_inputs, midi_outputs]
    })
}

/// The Rescan button of the device tabs: whether it was pressed.
fn rescan_button(ui: &mut Ui, id: &str) -> bool {
    Button::new("Rescan devices").tooltip("Lists the audio and MIDI devices again and reopens them").automation_key(id.to_owned()).show(ui).clicks > 0
}

/// Lists the devices again, the audio input among them.
fn relist(app: &mut LoopcraftApp) {
    app.settings.rescan();
    app.rec.seen = None;
}

fn audio_page(app: &mut LoopcraftApp, ui: &mut Ui, current: &Value) {
    let listed = listed(&mut app.settings);
    let (outputs, inputs) = (devices("System default", &listed[0]), devices("System default", &listed[1]));
    choice_row(app, ui, "settings.audio.output", "Output device", "output_device", current, &outputs, "The device LoopCraft plays through");
    choice_row(app, ui, "settings.audio.input", "Input device", "input_device", current, &inputs, "The device audio is recorded from");
    let sizes = numbers(&[0, 64, 128, 256, 512, 1024, 2048, 4096], "Device default", "frames");
    choice_row(app, ui, "settings.audio.buffer", "Buffer size", "buffer_size", current, &sizes, "Smaller is more immediate, larger is safer from crackle");
    let rates = numbers(&[0, 44100, 48000, 88200, 96000], "Device default", "Hz");
    choice_row(app, ui, "settings.audio.rate", "Sample rate", "sample_rate", current, &rates, "The rate asked of the device; it may offer only its own");

    opened(app, ui);
    // A version without an audio input (the web) has nothing to record or monitor.
    if app.recorder.is_some() {
        recording_rows(app, ui, current);
    }

    let sounding = app.settings.tone.is_some();
    let (tone, again) = Row::new()
        .fill_width()
        .show(ui, |ui, _| {
            let tone = ToggleButton::new("Test tone", Bind::given(sounding))
                .tooltip("Plays a short note on the selected channel")
                .automation_key("settings.audio.test")
                .show(ui)
                .value()
                .is_some();
            (tone, rescan_button(ui, "settings.audio.rescan"))
        })
        .inner
        .unwrap_or_default();
    if tone && !sounding {
        let channel = app.session.channel;
        if app.exec("channel.noteOn", json!({"channel": channel, "key": loopcraft_project::ROOT_KEY})).is_some() {
            app.settings.tone = Some((app.now + TONE, channel));
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(TONE));
        }
    }
    if again {
        relist(app);
    }
}

/// What is actually open, which is not always what was asked for; under it, the input.
fn opened(app: &LoopcraftApp, ui: &mut Ui) {
    let (text, tone) = match (&app.settings.host, &app.settings.opened) {
        (None, _) => ("This version of LoopCraft plays through the system's own output.\nAudio devices cannot be chosen here.".to_string(), None),
        (_, Some(Ok(opened))) => (opened.clone(), Some(Tone::Good)),
        (_, Some(Err(e))) => (format!("No audio\n{e}"), Some(Tone::Bad)),
        (_, None) if app.settings.opening => ("Opening audio output…".to_string(), None),
        (_, None) => ("The output is not open yet".to_string(), None),
    };
    let input = match (app.rec.input, app.recorder.is_some()) {
        (Some(input), _) if input.latency.rate == 0 => format!("Input: {} ch", input.channels),
        (Some(input), _) => format!("Input: {} ch, {} Hz, about {:.1} ms latency", input.channels, input.latency.rate, input.latency.secs() * 1000.0),
        (None, true) => "Input: none found".to_string(),
        (None, false) => String::new(),
    };
    Stack::new()
        .surface(SurfaceKind::Well)
        .pad(Pad::Control)
        .fill_width()
        .tooltip("The audio output that is open, and the input")
        .automation_key("settings.audio.opened")
        .show(ui, |ui, _| {
            for (n, line) in text.lines().take(3).enumerate() {
                let line = Text::new(line.to_owned());
                // The first line says how it went; the others are plain.
                let line = match (n, tone) {
                    (0, Some(tone)) => line.tone(tone),
                    (0, None) => line.shade(Shade::Muted),
                    _ => line,
                };
                line.show(ui);
            }
            if !input.is_empty() {
                Text::new(input.clone()).show(ui);
            }
        });
}

/// The recording rows of the Audio tab: which input channels a take is made of, the recording
/// offset and the measurement that finds it, and input monitoring with the input's meter.
fn recording_rows(app: &mut LoopcraftApp, ui: &mut Ui, current: &Value) {
    let (stereo, first, mono) = (current["input_stereo"] == true, current["input_channel"].as_u64().unwrap_or(0) as usize, current["mono_files"] == true);
    // Every channel the device has, and the chosen one though it has not: a saved choice stays on show.
    let count = app.rec.input.map_or(2, |input| usize::from(input.channels)).saturating_sub(usize::from(stereo)).max(first + 1);
    let channels: Vec<(String, Value)> =
        (0..count).map(|n| (if stereo { format!("Channels {} + {}", n + 1, n + 2) } else { format!("Channel {}", n + 1) }, json!(n))).collect();
    let picked = Field::new("Input channels")
        .show(ui, |ui, _| {
            Row::new()
                .show(ui, |ui, _| {
                    let channel = select(
                        ui,
                        "settings.audio.channel",
                        "Input channel",
                        &current["input_channel"],
                        &channels,
                        "The input channel that is recorded and monitored",
                    );
                    let pair = switched(ui, "settings.audio.stereo", Some("Stereo pair"), stereo, "Record that channel and the next one as a stereo pair");
                    let hint = "Keep a take of one channel as a mono file; off, as a stereo file with it on both sides";
                    let files = switched(ui, "settings.audio.monoFiles", Some("Mono files"), mono, hint);
                    (channel, pair, files)
                })
                .inner
        })
        .inner
        .flatten();
    if let Some((channel, pair, files)) = picked {
        if let Some(channel) = channel {
            app.exec("options.set", json!({"input_channel": channel}));
        }
        if pair {
            app.exec("options.set", json!({"input_stereo": !stereo}));
        }
        if files {
            app.exec("options.set", json!({"mono_files": !mono}));
        }
    }

    // Listening for the sweep, then looking for it in what was heard (off the thread that draws).
    let (listening, finding) = (app.rec.measuring.is_some(), app.rec.analysis.is_some());
    let busy = listening || finding;
    let stored = current["record_offset_ms"].as_f64().unwrap_or_default();
    let preview = &mut app.settings.number_preview;
    let asked = Field::new("Recording offset")
        .show(ui, |ui, _| {
            Row::new()
                .show(ui, |ui, _| {
                    let hint = "Recording offset: takes are moved this much earlier on top of the latency the devices report. Drag up or down";
                    let range = (0.1, -prefs::MAX_OFFSET_MS, prefs::MAX_OFFSET_MS);
                    let offset = readout(preview, ui, "settings.audio.offset", "Recording offset", stored, range, &|ms| format!("{ms:+.1} ms"), hint);
                    let hint =
                        "Plays a short sweep through the output and listens for it on the input: join them with a cable, or hold the microphone to the speaker";
                    let caption = if busy { "Measuring…" } else { "Measure round trip" };
                    let measure = Button::new(caption).tooltip(hint).automation_key("settings.audio.measure").show(ui).clicks > 0;
                    (offset, measure)
                })
                .inner
        })
        .inner
        .flatten();
    if let Some((offset, measure)) = asked {
        if let Some(ms) = offset {
            app.exec("options.set", json!({"record_offset_ms": ms}));
        }
        if measure && !busy {
            app.measure_round_trip();
        }
    }

    // What the measurement found, and the offer to make the offset of it.
    let reported = crate::recording::reported(app) * 1000.0;
    let offered = match (listening, app.rec.measured.clone()) {
        (true, _) => {
            Text::new("Listening for the sweep…").tone(Tone::Accent).show(ui);
            None
        }
        _ if finding => {
            Text::new("Finding the sweep in what was heard…").tone(Tone::Accent).show(ui);
            None
        }
        (_, Some(Ok(found))) => {
            let found = found * 1000.0;
            let wanted = ((found - reported) * 10.0).round() / 10.0;
            let taken = Row::new()
                .fill_width()
                .show(ui, |ui, _| {
                    Text::new(format!("Round trip {found:.1} ms; {reported:.1} ms of it is reported")).tone(Tone::Good).show(ui);
                    let hint = "Sets the recording offset so that takes are moved earlier by the round trip that was measured";
                    Button::new(format!("Set offset to {wanted:+.1} ms")).tooltip(hint).automation_key("settings.audio.useMeasured").show(ui).clicks > 0
                })
                .inner
                .unwrap_or(false);
            taken.then_some(wanted)
        }
        (_, Some(Err(why))) => {
            Text::new(why).tone(Tone::Bad).show(ui);
            None
        }
        (_, None) => {
            Text::new(format!("Reported round trip: {reported:.1} ms. Measure it to find what is not reported.")).shade(Shade::Muted).show(ui);
            None
        }
    };
    if let Some(wanted) = offered {
        app.exec("options.set", json!({"record_offset_ms": wanted}));
        app.rec.measured = None;
    }

    let name = |i: usize, name: &str| {
        if i == 0 {
            "Master".to_string()
        } else if name.is_empty() {
            format!("Insert {i}")
        } else {
            name.to_string()
        }
    };
    let mut tracks: Vec<(String, Value)> = app.session.project.mixer.iter().enumerate().map(|(i, insert)| (name(i, &insert.name), json!(i))).collect();
    if let Some(gone) = current["monitor_track"].as_u64().filter(|track| *track as usize >= tracks.len()) {
        tracks.push((format!("Insert {gone} (not here: master)"), json!(gone)));
    }
    let monitored = app.session.monitor_input;
    let db = 20.0 * app.rec.level.max(1e-6).log10();
    // The clip latch is the recorder's (`recording::follow_input` sets it); a click on the meter's clip cell clears it.
    let clipped = &mut app.rec.clipped;
    let asked = Field::new("Monitor input")
        .show(ui, |ui, _| {
            Row::new()
                .show(ui, |ui, _| {
                    let hint =
                        "Monitor input: the live input is heard through the mixer track beside this. Use headphones: a microphone near the speakers feeds back";
                    let monitor = switched(ui, "settings.audio.monitor", None, monitored, hint);
                    let hint = "The mixer track the monitored input plays through, effects and all";
                    let track = select(ui, "settings.audio.monitorTrack", "Monitor track", &current["monitor_track"], &tracks, hint);
                    LevelMeter::new("Input level", db)
                        .axis(Axis::X)
                        .range(-48.0..=6.0)
                        .zones(MeterZones::new(-10.2, 0.0))
                        .clip_latch(Bind::bound(&mut *clipped))
                        .tooltip("The input's level. The clip light is lit once the input has clipped: turn the input down. Click it to put it out")
                        .automation_key("settings.audio.level")
                        .show(ui);
                    (monitor, track)
                })
                .inner
        })
        .inner
        .flatten();
    if let Some((monitor, track)) = asked {
        if monitor {
            app.exec("options.monitorInput", json!({}));
        }
        if let Some(track) = track {
            app.exec("options.set", json!({"monitor_track": track}));
        }
    }
    // The meter moves while the input is open.
    if app.session.monitor_input || busy || app.capture_wanted {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }
}

/// The MIDI input ports, each with its on/off light. A port that is switched on but not connected
/// stays listed, so that it can be switched off. Below them, the output port that notes and clock
/// are sent to (Options ▸ Enable MIDI output and Enable MIDI master sync).
fn midi_page(app: &mut LoopcraftApp, ui: &mut Ui, current: &Value) {
    let enabled: BTreeSet<&str> = current["midi_inputs"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let [_, _, connected, outputs] = listed(&mut app.settings).clone();
    let ports: Vec<(&str, bool)> = connected
        .iter()
        .map(|name| (name.as_str(), true))
        .chain(enabled.iter().filter(|name| !connected.iter().any(|c| c == *name)).map(|name| (*name, false)))
        .collect();
    let about = match (&app.settings.midi, ports.is_empty()) {
        (None, _) => "This version of LoopCraft has no MIDI input.",
        (_, true) => "No MIDI input ports found. Connect a keyboard, then rescan.",
        _ => "Input ports: the ones switched on play the selected channel",
    };
    Text::new(about).shade(Shade::Muted).show(ui);
    if !ports.is_empty() {
        Text::new("Velocity").shade(Shade::Muted).show(ui);
    }
    Stack::new().scroll(Scroll::vertical()).fill().automation_key("settings.midi.list").show(ui, |ui, _| {
        for (n, &(name, connected)) in ports.iter().enumerate() {
            let on = enabled.contains(name);
            let velocity = prefs::velocity_of(name);
            let preview = &mut app.settings.number_preview;
            let asked = Row::new()
                .fill_width()
                .show(ui, |ui, _| {
                    let listen = switched(ui, &format!("settings.midi.{n}"), None, on, "Listen to this MIDI input port");
                    let caption = if connected { Text::new(name.to_owned()) } else { Text::new(format!("{name} (not connected)")).shade(Shade::Muted) };
                    caption.show(ui);
                    // How hard its notes play: a curve, and how far it bends (or the one velocity of Fixed).
                    let hint =
                        "How hard this keyboard's notes play: Soft makes light touches louder, Hard asks for a firmer strike, Fixed plays every note alike";
                    let curve = select(ui, &format!("settings.midi.{n}.curve"), "Velocity curve", &json!(velocity.curve), &curves(), hint);
                    let amount = (velocity.curve != prefs::VelocityCurve::Linear)
                        .then(|| {
                            let hint = "How far the curve bends, or the velocity Fixed plays at. Drag up or down";
                            let show = |amount: f64| format!("{:.0}%", amount * 100.0);
                            readout(preview, ui, &format!("settings.midi.{n}.amount"), "Velocity amount", velocity.amount, (0.01, 0.0, 1.0), &show, hint)
                        })
                        .flatten();
                    (listen, curve, amount)
                })
                .inner;
            let Some((listen, curve, amount)) = asked else { continue };
            if listen {
                let wanted: Vec<&str> = enabled.iter().copied().filter(|other| *other != name).chain((!on).then_some(name)).collect();
                app.exec("options.set", json!({"midi_inputs": wanted}));
            }
            if let Some(curve) = curve {
                app.exec("options.velocity", json!({"port": name, "curve": curve}));
            }
            if let Some(amount) = amount {
                app.exec("options.velocity", json!({"port": name, "amount": amount}));
            }
        }
    });
    let outputs = devices("No MIDI output", &outputs);
    let (output, again) = Row::new()
        .fill_width()
        .show(ui, |ui, _| {
            let hint = "The MIDI output port: notes and clock go there when Options > Enable MIDI output and Enable MIDI master sync are on";
            let output = select(ui, "settings.midi.output", "MIDI output", &current["midi_output_port"], &outputs, hint);
            (output, rescan_button(ui, "settings.midi.rescan"))
        })
        .inner
        .unwrap_or_default();
    if let Some(port) = output {
        app.exec("options.set", json!({"midi_output_port": port}));
    }
    if again {
        relist(app);
    }
}

fn curves() -> [(String, Value); 4] {
    use prefs::VelocityCurve::*;
    [("Linear", Linear), ("Soft", Soft), ("Hard", Hard), ("Fixed", Fixed)].map(|(name, curve)| (name.to_string(), json!(curve)))
}

/// Every command with its shortcut. A cell records the next combination pressed; the page reports
/// each edit and the app applies it through `options.shortcut`, which also frees the combination
/// from the command that held it.
fn keyboard_page(app: &mut LoopcraftApp, ui: &mut Ui) {
    let options = Options::default().with(|o| o.backspace_clears = true);
    // The page reads the app's keymap while its state is the app's too: the state is lent out for the pass.
    let mut state = std::mem::take(&mut app.settings.shortcuts);
    let out = ShortcutsPage::new(app.keymap()).options(&options).automation_key("settings.keyboard").show(ui, &mut state);
    app.settings.shortcuts = state;
    for edit in out.edits {
        let shortcut = match &edit.to {
            BindingEdit::Set { to, .. } => {
                let pressed = to.trigger.chord.to_egui_shortcut();
                // macOS's Control key has no spelling here (Ctrl is its Command key): it binds nothing.
                if pressed.modifiers.ctrl && !pressed.modifiers.command {
                    app.notice = "Control is not a shortcut modifier here; use ⌘".to_string();
                    continue;
                }
                Some(control::format_shortcut(pressed.modifiers, pressed.logical_key))
            }
            // One shortcut a command: removing it and clearing the command both leave it with none.
            BindingEdit::Remove(_) | BindingEdit::Clear => Some(String::new()),
            BindingEdit::Default => None,
            _ => continue,
        };
        set_shortcut(app, &edit.command.id, shortcut);
    }
    if out.reset_all {
        app.exec("options.resetShortcuts", json!({}));
    }
}

/// Gives `command` the shortcut spelled `keys` (`""` for none, `None` for its own), and says in
/// the notice which commands it was taken from.
fn set_shortcut(app: &mut LoopcraftApp, command: &str, keys: Option<String>) {
    let params = match &keys {
        Some(keys) => json!({"command": command, "shortcut": keys}),
        None => json!({"command": command}),
    };
    let taken = app.exec("options.shortcut", params).map(|out| out["unbound"].clone());
    let labels: Vec<&str> =
        taken.iter().filter_map(Value::as_array).flatten().filter_map(|id| COMMANDS.iter().find(|c| Some(c.id) == id.as_str())).map(|c| c.label).collect();
    if !labels.is_empty() {
        let keys = keys.unwrap_or_else(|| prefs::shortcut_of(command));
        app.notice = format!("{keys} was the shortcut of {}: it has none now", labels.join(", "));
    }
}

fn general_page(app: &mut LoopcraftApp, ui: &mut Ui, current: &Value) {
    let scales: Vec<(String, Value)> = [0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0].iter().map(|s| (format!("{:.0}%", s * 100.0), json!(s))).collect();
    choice_row(app, ui, "settings.general.scale", "Interface scale", "ui_scale", current, &scales, "The size of everything on screen");
    let every: Vec<(String, Value)> =
        [5u32, 15, 30, 60, 120, 300].iter().map(|s| (if *s < 60 { format!("Every {s} seconds") } else { format!("Every {} min", s / 60) }, json!(s))).collect();
    choice_row(app, ui, "settings.general.autosave", "Recovery copy", "autosave_secs", current, &every, "How often unsaved work is copied for recovery");

    let stored = current["default_tempo"].as_f64().unwrap_or_default();
    let preview = &mut app.settings.number_preview;
    let tempo = Field::new("Tempo of new projects")
        .show(ui, |ui, _| {
            let hint = "Tempo of new projects: drag up or down";
            readout(preview, ui, "settings.general.tempo", "Tempo of new projects", stored, (1.0, 10.0, 522.0), &|tempo| format!("{tempo:.0} BPM"), hint)
        })
        .inner
        .flatten();
    if let Some(tempo) = tempo {
        app.exec("options.set", json!({"default_tempo": tempo}));
    }

    lamp_row(app, ui, "settings.general.typingKeyboard", "Typing keyboard", "typing_keyboard", current, "The computer keyboard plays the selected channel");
    lamp_row(app, ui, "settings.general.metronome", "Metronome", "metronome", current, "A click on every beat while playing");
    let hint = "When LoopCraft starts: open the project you last opened or saved, instead of a new one";
    lamp_row(app, ui, "settings.general.reopen", "Reopen last project", "reopen_last", current, hint);
    let hint = "When LoopCraft starts without a project: show the welcome window (Help ▸ Welcome)";
    lamp_row(app, ui, "settings.general.welcome", "Welcome on start", "show_welcome", current, hint);
    let hint = "High contrast: stronger lettering and outlines around every control, in the theme you use";
    lamp_row(app, ui, "settings.general.highContrast", "High contrast", "high_contrast", current, hint);
    let hint = "Reduce motion: nothing fades or eases in, lists do not scroll smoothly, and the meters do not fall back slowly";
    lamp_row(app, ui, "settings.general.reduceMotion", "Reduce motion", "reduce_motion", current, hint);
}

/// The three themes as miniatures, each in its own colours; the chosen one is outlined. A pick
/// goes to the preferences, and the root env takes the theme from there.
fn theme_page(app: &mut LoopcraftApp, ui: &mut Ui) {
    const THEMES: [(Theme, &str, &str); 3] = [(Theme::Charcoal, "charcoal", "Charcoal"), (Theme::Dark, "dark", "Dark"), (Theme::Light, "light", "Light")];
    let current = app.session.view.theme;
    let picked = RadioGroup::new("Theme", Bind::given(current))
        .show(ui, |ui, _| {
            Row::new().fill_width().show(ui, |ui, _| {
                for (theme, id, name) in THEMES {
                    // A theme whose file fails to parse has no def and no chip; the others still pick.
                    let Some((def, dark)) = t::def(theme) else { continue };
                    ThemeChip::new(def, dark)
                        .member(theme)
                        .look(ThemeChipLook::Sequencer)
                        .can_favorite(false)
                        .label(name)
                        .tooltip(format!("Use the {name} theme"))
                        .automation_key(format!("settings.theme.{id}"))
                        .show(ui);
                }
            });
        })
        .output
        .value()
        .copied();
    if let Some(theme) = picked.filter(|theme| *theme != current) {
        app.exec("options.set", json!({"theme": theme}));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::rig::{Rig, sandbox};

    #[test]
    fn a_shortcut_cell_takes_the_next_combination_without_running_anything() {
        let dir = sandbox("keys");
        // What a cell would write is what the commands already say: conflicts are found by spelling.
        for c in COMMANDS.iter().filter(|c| !c.shortcut.is_empty()) {
            let parsed = control::parse_shortcut(c.shortcut).unwrap_or_else(|| panic!("{}: {} is no shortcut", c.id, c.shortcut));
            assert_eq!(control::format_shortcut(parsed.modifiers, parsed.logical_key), c.shortcut, "{}", c.id);
        }

        let mut rig = Rig::with(loopcraft_engine::Session::default(), 0.01);
        let switches = |rig: &Rig| (rig.app().session.typing_keyboard, rig.app().session.metronome);
        let before = switches(&rig);
        let old = prefs::shortcut_of("options.typingKeyboard");
        let label = COMMANDS.iter().find(|c| c.id == "options.typingKeyboard").map(|c| c.label).unwrap_or_default();
        assert!(!old.is_empty() && !label.is_empty());

        // The typing keyboard's combination, pressed into the metronome's cell, moves there, and
        // neither command runs.
        rig.run("options.keyboard", json!({}));
        rig.click("settings.keyboard.cell.options.metronome");
        let parsed = control::parse_shortcut(&old).unwrap_or_else(|| panic!("{old} is no shortcut"));
        let press = json!({"key": parsed.logical_key.name(), "ctrl": parsed.modifiers.command, "shift": parsed.modifiers.shift, "alt": parsed.modifiers.alt});
        rig.send("ui.key", press.clone());
        assert_eq!((prefs::shortcut_of("options.metronome"), prefs::shortcut_of("options.typingKeyboard")), (old.clone(), String::new()));
        assert_eq!(switches(&rig), before, "neither command ran");
        let notice = rig.app().notice.clone();
        assert!(notice.contains(&old) && notice.contains(label), "the notice names the shortcut and the command it was taken from: {notice}");

        // From then on the dispatcher follows it, and the metronome's old combination does nothing.
        rig.click("settings.close");
        rig.send("ui.key", press);
        assert_eq!(switches(&rig), (before.0, !before.1));
        let own = COMMANDS.iter().find(|c| c.id == "options.metronome").map(|c| c.shortcut).unwrap_or_default();
        if let Some(own) = control::parse_shortcut(own) {
            rig.send("ui.key", json!({"key": own.logical_key.name(), "ctrl": own.modifiers.command, "shift": own.modifiers.shift, "alt": own.modifiers.alt}));
            assert_eq!(switches(&rig), (before.0, !before.1), "the old combination is no one's");
        }

        // A bare key is a shortcut too, and does not play the typing keyboard on its way in.
        rig.run("options.keyboard", json!({}));
        rig.click("settings.keyboard.cell.transport.panic");
        rig.send("ui.key", json!({"key": "Z"}));
        assert_eq!(prefs::shortcut_of("transport.panic"), "Z");
        assert!(rig.app().held.is_empty() && rig.app().session.with_renderer(|r| r.voice_count()) == 0, "no note was played");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two ports, "Keys" and "Pads"; a port delivers only while it is open.
    #[derive(Clone, Default)]
    struct Ports {
        open: Rc<RefCell<BTreeSet<String>>>,
        sent: Rc<RefCell<Vec<(&'static str, [u8; 3])>>>,
    }

    impl MidiInputHost for Ports {
        fn ports(&self) -> Vec<String> {
            vec!["Keys".into(), "Pads".into()]
        }

        fn open(&mut self, ports: &BTreeSet<String>) -> Result<(), String> {
            *self.open.borrow_mut() = ports.clone();
            if ports.contains("Busy") { Err("Busy: in use".into()) } else { Ok(()) }
        }

        fn poll(&mut self) -> Vec<(std::sync::Arc<str>, MidiEvent)> {
            let open = self.open.borrow();
            self.sent
                .borrow_mut()
                .drain(..)
                .filter(|(port, _)| open.contains(*port))
                .filter_map(|(port, message)| Some((port.into(), MidiEvent::parse(&message)?)))
                .collect()
        }
    }

    #[test]
    fn midi_notes_play_and_record_like_the_typing_keyboard_on_the_ports_switched_on() {
        let dir = sandbox("midi");
        let ports = Ports::default();
        let mut app = LoopcraftApp::new(loopcraft_engine::Session::default());
        app.attach_midi_input(Box::new(ports.clone()));
        let play = |app: &mut LoopcraftApp, port, message| {
            ports.sent.borrow_mut().push((port, message));
            app.midi_input();
        };
        let voices = |app: &LoopcraftApp| app.session.with_renderer(|r| r.voice_count());

        // Nothing is switched on yet. A saved port that is not connected is not an error.
        follow(&mut app);
        play(&mut app, "Keys", [0x90, 60, 100]);
        assert_eq!((voices(&app), ports.open.borrow().len()), (0, 0));
        app.exec("options.set", json!({"midi_inputs": ["Keys", "Unplugged"]}));
        follow(&mut app);
        assert!(app.status.is_empty() && ports.open.borrow().contains("Keys"));

        // The port that is on plays the selected channel; the other is not heard.
        play(&mut app, "Pads", [0x90, 64, 100]);
        assert_eq!(voices(&app), 0);
        play(&mut app, "Keys", [0x90, 60, 100]);
        play(&mut app, "Keys", [0xB0, 1, 64]);
        assert_eq!((voices(&app), app.held.len()), (1, 1));
        play(&mut app, "Keys", [0x80, 60, 0]);
        assert!(app.held.is_empty() && app.session.project.patterns[0].notes.is_empty(), "not recording: nothing written");

        // Record armed and the pattern playing: the note lands in it, as hard as it was struck.
        app.recording = true;
        app.transport = crate::Transport { playing: true, tick: 0.0 };
        play(&mut app, "Keys", [0x91, 62, 64]);
        app.transport.tick = 48.0;
        play(&mut app, "Keys", [0x91, 62, 0]);
        let notes: Vec<_> = app.session.project.patterns[0].notes.values().flatten().cloned().collect();
        assert_eq!(notes.len(), 1);
        assert_eq!((notes[0].key, notes[0].start, notes[0].len, notes[0].vel), (62, 0, 48, 64.0 / 127.0));

        // A port that will not open is a message; switched off, a port falls silent; Rescan opens again.
        app.exec("options.set", json!({"midi_inputs": ["Busy"]}));
        follow(&mut app);
        assert!(app.status.contains("MIDI input: Busy"), "{}", app.status);
        app.exec("options.set", json!({"midi_inputs": []}));
        follow(&mut app);
        play(&mut app, "Keys", [0x90, 65, 100]);
        assert!(app.held.is_empty() && ports.open.borrow().is_empty());
        app.exec("options.set", json!({"midi_inputs": ["Pads"]}));
        follow(&mut app);
        ports.open.borrow_mut().clear();
        app.settings.rescan();
        follow(&mut app);
        assert!(ports.open.borrow().contains("Pads") && listed(&mut app.settings)[2] == ["Keys", "Pads"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_keyboard_plays_like_an_instrument_its_pedal_wheel_and_pressure_and_its_curve() {
        let dir = sandbox("midi-play");
        let ports = Ports::default();
        let mut app = LoopcraftApp::new(loopcraft_engine::Session::default());
        app.attach_midi_input(Box::new(ports.clone()));
        let play = |app: &mut LoopcraftApp, port, message| {
            ports.sent.borrow_mut().push((port, message));
            app.midi_input();
        };
        let voices = |app: &LoopcraftApp| app.session.with_renderer(|r| r.voice_count());
        let notes = |app: &LoopcraftApp| app.session.project.patterns[0].notes.values().flatten().map(|n| (n.key, n.start, n.len, n.vel)).collect::<Vec<_>>();
        app.exec("options.set", json!({"midi_inputs": ["Keys", "Pads"]}));
        app.exec("options.velocity", json!({"port": "Pads", "curve": "fixed", "amount": 1.0}));
        follow(&mut app);
        app.recording = true;
        app.transport = crate::Transport { playing: true, tick: 0.0 };

        // The pedal (on any port) holds a key let go until it lifts, and the note is recorded that long.
        play(&mut app, "Pads", [0x90, 60, 10]);
        play(&mut app, "Keys", [0xB0, 64, 127]);
        app.transport.tick = 24.0;
        play(&mut app, "Pads", [0x80, 60, 0]);
        assert_eq!((voices(&app), app.held.len(), notes(&app).len()), (1, 1, 0), "still sounding");
        // A key struck again under the pedal ends the note it held and starts over; the typing keyboard is held too.
        app.transport.tick = 48.0;
        play(&mut app, "Keys", [0x90, 60, 127]);
        app.play(62, true, None);
        app.play(62, false, None);
        play(&mut app, "Keys", [0x80, 60, 0]);
        assert_eq!(notes(&app), [(60, 0, 48, 1.0)], "fixed at full, as Pads has it, though struck softly");
        assert_eq!(app.held.len(), 2);
        app.transport.tick = 96.0;
        play(&mut app, "Keys", [0xB0, 64, 0]);
        assert!(app.held.is_empty() && app.sustained.is_empty());
        let mut written = notes(&app);
        written.sort_by_key(|n| n.0);
        assert_eq!(written, [(60, 0, 48, 1.0), (60, 48, 48, 1.0), (62, 48, 48, 0.78)], "Keys plays as struck; the typing keyboard leaves it to the engine");
        app.recording = false;

        // The wheel bends the selected channel and lets it go when another is selected; pressure goes to it too.
        let last = |app: &LoopcraftApp| app.session.log().back().map(|line| (line.command.clone(), line.params.clone())).unwrap_or_default();
        play(&mut app, "Keys", [0xE0, 0x7F, 0x7F]);
        assert_eq!((app.bent, last(&app).0.as_str()), (Some(0), "channel.bend"));
        play(&mut app, "Keys", [0xA0, 60, 127]);
        assert_eq!(last(&app), ("channel.pressure".to_string(), json!({"channel": 0, "key": 60, "amount": 1.0, "drag": "pressure"}).to_string()));
        app.session.channel = 1;
        app.midi_input();
        assert_eq!((app.bent, last(&app)), (None, ("channel.bend".to_string(), json!({"channel": 0, "amount": 0}).to_string())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A host that notes which output it was asked for; the one called "gone" cannot be opened.
    struct Host(Rc<RefCell<Vec<String>>>);

    impl AudioSettingsHost for Host {
        fn outputs(&self) -> Vec<String> {
            vec!["Speakers".into()]
        }

        fn inputs(&self) -> Vec<String> {
            Vec::new()
        }

        fn apply(&mut self, prefs: &prefs::Prefs) -> Result<String, String> {
            self.0.borrow_mut().push(prefs.output_device.clone());
            if prefs.output_device == "gone" {
                Err("no such device".into())
            } else {
                Ok("Speakers
48000 Hz, 2 ch"
                    .into())
            }
        }
    }

    #[test]
    fn preferences_reach_the_host_once_per_change_and_a_failed_device_is_a_message() {
        let dir = sandbox("prefs");
        let calls = Rc::new(RefCell::new(Vec::new()));
        let mut app = LoopcraftApp::new(loopcraft_engine::Session::default());

        // Without a host nothing saved is applied, but a change still is.
        follow(&mut app);
        app.exec("options.set", json!({"autosave_secs": 60, "theme": "dark"}));
        follow(&mut app);
        assert_eq!((app.settings.autosave_secs, &app.settings.opened), (60.0, &None));

        // A host gets the saved settings on the first frame, then only what changes the audio.
        app = LoopcraftApp::new(loopcraft_engine::Session::default());
        app.attach_audio_settings(Box::new(Host(calls.clone())));
        assert_eq!(app.session.view.theme, Theme::Dark, "the saved theme is back");
        follow(&mut app);
        follow(&mut app);
        app.exec("options.set", json!({"metronome": true}));
        follow(&mut app);
        assert_eq!(
            (calls.borrow().as_slice(), &app.settings.opened),
            (
                &[String::new()][..],
                &Some(Ok("Speakers
48000 Hz, 2 ch"
                    .into()))
            )
        );

        app.exec("options.set", json!({"output_device": "gone"}));
        follow(&mut app);
        assert_eq!(calls.borrow().len(), 2);
        assert!(app.status.contains("No audio: no such device") && matches!(app.settings.opened, Some(Err(_))));

        // The test tone ends by itself.
        app.exec("channel.noteOn", json!({"key": loopcraft_project::ROOT_KEY}));
        app.settings.tone = Some((1.0, 0));
        app.now = 2.0;
        follow(&mut app);
        assert!(app.settings.tone.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn background_audio_open_reports_outcome_without_blocking_sync() {
        struct AsyncHost {
            pending: Rc<RefCell<Option<Result<String, String>>>>,
            starts: Rc<RefCell<usize>>,
        }

        impl AudioSettingsHost for AsyncHost {
            fn outputs(&self) -> Vec<String> {
                vec!["Speakers".into()]
            }

            fn inputs(&self) -> Vec<String> {
                Vec::new()
            }

            fn apply(&mut self, _: &prefs::Prefs) -> Result<String, String> {
                Err("follow must use non-blocking start_apply".into())
            }

            fn start_apply(&mut self, _: &prefs::Prefs) -> Option<Result<String, String>> {
                *self.starts.borrow_mut() += 1;
                None
            }

            fn poll(&mut self) -> Option<Result<String, String>> {
                self.pending.borrow_mut().take()
            }
        }

        let dir = sandbox("async_audio");
        let pending = Rc::new(RefCell::new(None));
        let starts = Rc::new(RefCell::new(0));
        let mut app = LoopcraftApp::new(loopcraft_engine::Session::default());
        app.attach_audio_settings(Box::new(AsyncHost { pending: pending.clone(), starts: starts.clone() }));

        // The first follow starts opening without blocking and leaves `opening` set.
        follow(&mut app);
        assert_eq!((*starts.borrow(), app.settings.opening, &app.settings.opened), (1, true, &None));

        // While the Audio tab is open and the output still opening, following again neither
        // restarts the open nor overwrites its state.
        app.session.view.settings = Some(Tab::Audio);
        follow(&mut app);
        follow(&mut app);
        assert_eq!((*starts.borrow(), app.settings.opening, &app.settings.opened), (1, true, &None));

        // Once the background open finishes, poll delivers the outcome even without a prefs change.
        *pending.borrow_mut() = Some(Ok("Speakers\n48000 Hz, 2 ch".into()));
        follow(&mut app);
        assert!(!app.settings.opening);
        assert_eq!(app.settings.opened, Some(Ok("Speakers\n48000 Hz, 2 ch".into())));

        // A failed background open sets the status message too.
        app.exec("options.set", json!({"output_device": "gone"}));
        follow(&mut app);
        assert_eq!((*starts.borrow(), app.settings.opening, &app.settings.opened), (2, true, &None));
        *pending.borrow_mut() = Some(Err("audio server busy".into()));
        follow(&mut app);
        assert!(!app.settings.opening);
        assert!(app.status.contains("No audio: audio server busy"));
        assert_eq!(app.settings.opened, Some(Err("audio server busy".into())));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
