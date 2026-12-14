//! The desk bar along the top of the window, two rows read left to right. Row one: the project
//! well, the transport, the tempo, the metronome and recording switches, the song position, the
//! output monitor with the engine's load, undo and redo, and the quick actions. Row two: the menus,
//! master volume and pitch, the song position slider, typing keyboard and step edit, snap, the
//! pattern selector, the window buttons and the hint well. With custom chrome the bar is the
//! window's title bar (its empty part moves the window, the captions sit at its end); with the
//! system's chrome it is the shell's fixed options bar.
//!
//! When the window is too narrow, groups leave whole in production's give-way order (the lowest
//! `fit_rank` first): on row one the load graph, the monitor, the actions, the history, the
//! metronome, then the position; on row two the seek slider, the modes, the pitch, then the volume
//! (which takes the pitch with it). The transport, tempo, snap, pattern selector and window buttons
//! never leave by rank. A group hidden in View ▸ Toolbars is not built at all.
//!
//! Every control reads its state from the session each pass and edits through the command path, so
//! a second pass of a frame shows the same bar and applies only that pass's own events.

use std::hash::{Hash as _, Hasher as _};
use std::num::NonZeroU8;

use craft::audio::ui::load::LoadHistory;
use craft::audio::ui::meter::{LevelMeter, MeterZones};
use craft::audio::ui::response::{PlotAxis, PlotCurve, PlotKind, ResponsePlot};
use craft::behavior::{Axis, EditEvent};
use craft::theme::variant::Tone;
use craft::timeline::ui::{TransportBar, TransportButton};
use craft::ui::bars::{Bar, BarKind};
use craft::ui::buttons::{Button, IconButton};
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _, Sizing};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::runtime::open::{OpenRequest, request_open};
use craft::ui::shell::TitleBar;
use craft::ui::style::SurfaceKind;
use craft::ui::text::{NumberFace, NumberField, StepArrows};
use craft::ui::value_drag::{AngleDial, DialDrag, DialFill, Slider};
use egui::Ui;
use loopcraft_engine::{LINKS, prefs};
use loopcraft_project::{MASTER_PITCH, STEP, TEMPO_RANGE};
use serde_json::{Value, json};

use crate::glyphs::Icon;
use crate::toolbar::{WARN, cents};
use crate::widgets::built_apart;
use crate::{LoopcraftApp, gesture, menus, mixer, patterns};

/// The sweep of the desk's dials, in degrees: production's knob travel.
const DIAL_SWEEP: f64 = 270.0;

/// The scale dots round the pitch dial: production's 20 ticks.
const PITCH_DOTS: u8 = 20;
/// The peak lanes' scale in dB: production's meter scale, red above full scale only.
const LANE_RANGE: std::ops::RangeInclusive<f32> = -48.0..=6.0;

/// The desk bar: in the title bar with custom chrome, else in the shell's options bar the hub shows
/// it in (`ui`). Called once per pass by the hub.
pub(crate) fn desk_bar(app: &mut LoopcraftApp, ui: &mut Ui) {
    #[cfg(test)]
    crate::tests_stack::diag_probe("desk_bar");
    if app.chrome {
        // The title bar owns the window's drag, its double-click maximise and the captions at its end;
        // its Close is only reported, so the app's exit path asks about unsaved changes.
        let close = TitleBar::new().show_fitted(ui, |ui, _| rows(app, ui), |_, _| {}).close_requested;
        if close {
            app.invoke("file.exit");
        }
    } else {
        rows(app, ui);
    }
}

/// The two rows of the bar.
fn rows(app: &mut LoopcraftApp, ui: &mut Ui) {
    // Two rows: `NonZeroU8::MIN` is one, and one more makes the second.
    let two = NonZeroU8::MIN.saturating_add(1);
    #[cfg(test)]
    crate::tests_stack::diag_probe("desk rows");
    built_apart(|| Bar::new("Desk", BarKind::Tool).rows(two)).show(ui, |ui, _| {
        #[cfg(test)]
        crate::tests_stack::diag_probe("desk bar body");
        built_apart(|| Row::new().fill_width()).show(ui, |ui, _| row_one(app, ui));
        built_apart(|| Row::new().fill_width()).show(ui, |ui, _| row_two(app, ui));
    });
}

/// Shows the group `id` (one of `views::TOOLBARS`) as a unit of its row ranked `rank` (`None`:
/// never leaves by rank), unless View ▸ Toolbars hides it.
fn group(ui: &mut Ui, id: &str, rank: Option<u8>, body: impl FnMut(&mut Ui)) {
    if !prefs::toolbar_shown(id) {
        return;
    }
    let mut body = body;
    let row = built_apart(|| match rank {
        Some(rank) => Row::new().fit_rank(rank),
        None => Row::new(),
    });
    row.show(ui, |ui, _| {
        #[cfg(test)]
        crate::tests_stack::diag_probe("desk group body");
        body(ui)
    });
}

/// `params` with the engine's undo merge key, when the edit has one (a one-step `Set` has none).
fn keyed(mut params: Value, key: Option<String>) -> Value {
    if let (Some(key), Some(map)) = (key, params.as_object_mut()) {
        map.insert("drag".into(), Value::String(key));
    }
    params
}

/// Row one: the project well, then the groups.
fn row_one(app: &mut LoopcraftApp, ui: &mut Ui) {
    project_well(app, ui);
    group(ui, "transport", None, |ui| transport(app, ui));
    group(ui, "tempo", None, |ui| tempo(app, ui));
    group(ui, "metronome", Some(4), |ui| {
        for (id, icon) in [
            ("options.metronome", Icon::Metronome),
            ("options.startOnInput", Icon::Hourglass),
            ("options.precount", Icon::Stopwatch),
            ("options.blendNotes", Icon::Blend),
            ("options.loopRecord", Icon::Loop),
            ("transport.panic", Icon::Panic),
        ] {
            IconButton::command(icon.id(), id).automation_key(id).show(ui);
        }
    });
    group(ui, "position", Some(5), |ui| position(app, ui));
    group(ui, "monitor", Some(1), |ui| monitor(app, ui));
    group(ui, "history", Some(3), |ui| {
        for (id, icon) in [("edit.undo", Icon::Undo), ("edit.redo", Icon::Redo)] {
            IconButton::command(icon.id(), id).automation_key(id).show(ui);
        }
    });
    group(ui, "actions", Some(2), |ui| {
        for (id, icon) in [
            ("edit.cut", Icon::Cut),
            ("options.recordAudio", Icon::Mic),
            ("help.index", Icon::Help),
            ("file.save", Icon::Save),
            ("file.export", Icon::Export),
            ("options.files", Icon::Info),
        ] {
            match LINKS.iter().find(|link| link.0 == id) {
                // A link opens its page; it is no command of the session.
                Some((_, label, url)) => {
                    if IconButton::new(icon.id()).label(*label).automation_key(id).show(ui).clicked() {
                        request_open(ui.ctx(), OpenRequest::url(*url, true));
                    }
                }
                None => {
                    IconButton::command(icon.id(), id).automation_key(id).show(ui);
                }
            }
        }
    });
}

/// The project well: the file (`[name] •` while there are unsaved changes) over the project's
/// title, and the key to the project settings.
fn project_well(app: &mut LoopcraftApp, ui: &mut Ui) {
    let file = app.session.path.as_deref().and_then(|path| std::path::Path::new(path).file_name()).and_then(|f| f.to_str()).unwrap_or("untitled");
    let dirty = if app.session.dirty { " •" } else { "" };
    let title = &app.session.project.title;
    let title = if title.is_empty() { "New project".to_owned() } else { title.clone() };
    let file = format!("[{file}]{dirty}");
    Row::new().show(ui, |ui, _| {
        built_apart(|| Stack::new().surface(SurfaceKind::Sunken)).show(ui, |ui, _| {
            Text::new(file.clone()).shade(Shade::Faint).automation_key("project.file").show(ui);
            Text::new(title.clone()).automation_key("project.title").show(ui);
        });
        IconButton::command(Icon::Settings.id(), "options.project").automation_key("options.project").show(ui);
    });
}

/// The transport capsule: the pattern/song switch, Play, Stop, and Record in its own slot. The
/// look (`TransportLook::Sequencer`) comes from the root env.
fn transport(app: &mut LoopcraftApp, ui: &mut Ui) {
    let buttons = [TransportButton::Mode, TransportButton::PlayStop, TransportButton::Stop, TransportButton::Record];
    // Play keeps production's key; the other buttons are keyed by their own ids.
    let ids = [(TransportButton::PlayStop, "play")];
    let out = TransportBar::new("Transport", &buttons)
        .song(app.session.song_mode)
        .playing(app.transport.playing)
        .recording(app.recording)
        .editable(false)
        .ids(&ids)
        .button_keys("transport")
        .show(ui);
    let command = match out.pressed {
        // Any click on the switch toggles the mode.
        Some(TransportButton::Mode) => "transport.mode",
        Some(TransportButton::PlayStop) => "transport.play",
        Some(TransportButton::Stop) => "transport.stop",
        Some(TransportButton::Record) => "transport.record",
        _ => return,
    };
    app.exec(command, json!({}));
}

/// The tempo well: the whole beats large and the thousandths small, step arrows at its end (a beat a
/// minute each), a drag of half a beat a minute per point, and a menu to tap it in or automate it.
fn tempo(app: &mut LoopcraftApp, ui: &mut Ui) {
    let bpm = f64::from(app.session.project.tempo);
    let (low, high) = TEMPO_RANGE;
    let out = NumberField::named("Tempo", Bind::<f64>::given(bpm))
        .range(f64::from(low)..=f64::from(high))
        .step(1.0)
        .scrub_step(0.5)
        .scrub_axis(Axis::Y)
        .face(NumberFace::SplitFraction)
        .step_arrows(StepArrows::Trailing)
        .commit_decimals(3)
        .tooltip("Tempo: drag up or down, right-click to tap it in or automate it")
        .automation_key("transport.tempo")
        .show(ui);
    for (to, key) in gesture::steps(&out.edit.events, "tempo") {
        app.exec("transport.tempo", keyed(json!({"bpm": to}), key));
    }
    // The menu's body cannot hold the app: what it picks runs once it has shown.
    let mut tap = false;
    let picked = Menu::context("Tempo", &out.edit.response)
        .show(ui, |ui, _| {
            tap |= MenuItem::new("Tap tempo").automation_key("transport.tempo.menu.tapTempo").show(ui).ran;
            mixer::target_menu(ui, "transport.tempo", json!({"type": "tempo"}))
        })
        .inner
        .flatten();
    if tap {
        // The tap is timed by `invoke`.
        app.invoke("view.tempoTapper");
    }
    if let Some((command, params)) = picked {
        app.exec(command, params);
    }
}

/// Where the playhead is, as bar, step and tick. A place in the song goes by the signature in force
/// there; one in a pattern by the project's own.
fn position(app: &mut LoopcraftApp, ui: &mut Ui) {
    let tick = app.transport.tick.max(0.0) as u32;
    let bars = app.session.project.bars();
    let metre = if app.session.song_mode { *bars.at(tick) } else { bars.base };
    let time = format!("{}:{:02}:{:02}", metre.bar_of(tick) + 1, metre.offset(tick) / STEP + 1, metre.offset(tick) % STEP);
    built_apart(|| Stack::new().surface(SurfaceKind::Sunken)).show(ui, |ui, _| {
        Text::new("B:S:T").shade(Shade::Faint).show(ui);
        Text::new(time.clone())
            .tone(Tone::Accent)
            .tooltip("Position: where the playhead is, as bar, step and tick")
            .automation_key("transport.position")
            .show(ui);
    });
}

/// The output monitor: the scope trace, the master's peak lanes, and the engine's load well.
fn monitor(app: &mut LoopcraftApp, ui: &mut Ui) {
    let scope = &app.heard.scope;
    let last = scope.len().saturating_sub(1);
    // With fewer than two samples the curve has no point and the plot draws its empty state.
    let samples = if scope.len() > 1 { scope.clone() } else { Vec::new() };
    let curve = PlotCurve::new(
        move |x: f64| {
            let at = x.round();
            (at >= 0.0).then(|| samples.get(at as usize).map(|s| f64::from(s.clamp(-1.0, 1.0)))).flatten()
        },
        // The curve changes with its samples only, so an idle monitor settles.
        {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            for sample in scope {
                sample.to_bits().hash(&mut hasher);
            }
            hasher.finish()
        },
    );
    ResponsePlot::new("Scope", PlotAxis::Linear(0.0..=last.max(1) as f64), -1.0..=1.0)
        .kind(PlotKind::Trace)
        .curve(curve)
        .automation_key("monitor.scope")
        .show(ui);
    // Left over right, each as long as its peak reads on the lanes' scale.
    let [left, right] = app.meters.first().copied().unwrap_or_default();
    built_apart(|| Stack::new().surface(SurfaceKind::Sunken)).show(ui, |ui, _| {
        for (name, key, level) in [("Left", "monitor.peak.left", left), ("Right", "monitor.peak.right", right)] {
            LevelMeter::new(name, 20.0 * level.max(1e-6).log10()).axis(Axis::X).range(LANE_RANGE).zones(MeterZones::new(0.0, 0.0)).automation_key(key).show(ui);
        }
    });
    load_well(app, ui);
}

/// The load well: the current load as a bar, its share and the memory (or, once clicked, the voices
/// and the rates), the graph of the last readings while the row has the room, and the dropouts.
fn load_well(app: &mut LoopcraftApp, ui: &mut Ui) {
    let (load, voices, rate) = (app.heard.load, app.heard.voices, app.heard.sample_rate as u32);
    let dt = ui.input(|i| i.stable_dt);
    // PLAN: shell-w4 takes the reading once a frame in `begin_frame`: `app.load_meter.sample(now, load.average)`; the well only shows it.
    let used = load.average.clamp(0.0, 1.0);
    let fps = (1.0 / dt.max(1e-3)).round();
    let memory = app.load_meter.memory().map_or_else(|| "\u{2014} MB".to_string(), |mb| format!("{mb:.0} MB"));
    let dropouts = load.dropouts();
    let details = app.load_meter.details;
    let summary = format!("Load {:.0}%, memory {memory}, dropouts {dropouts}, voices {voices}, {rate} Hz, {fps} fps", used * 100.0);
    let reading = if details { format!("{voices} voices, {rate} Hz, {fps} fps") } else { format!("{:.0}%", used * 100.0) };
    let mut toggled = false;
    built_apart(|| Stack::new().surface(SurfaceKind::Sunken)).show(ui, |ui, _| {
        Row::new().show(ui, |ui, _| {
            LevelMeter::new("Load", used).range(0.0..=1.0).zones(MeterZones::new(WARN, 1.0)).axis(Axis::Y).automation_key("monitor.load.bar").show(ui);

            toggled |= Button::new(reading.clone())
                .description(summary.clone())
                .tooltip("Engine load: the share of its time the audio thread takes and its last 15 seconds, the memory the app holds, the dropouts heard. Click for the voices and the frame rate")
                .automation_key("monitor.load")
                .show(ui)
                .clicked();
            if !details {
                Text::new(memory.clone()).shade(Shade::Faint).automation_key("monitor.memory").show(ui);
                // The graph leaves first when the row is short: it ranks below the monitor.
                built_apart(|| Row::new().fit_rank(0)).show(ui, |ui, _| {
                    #[cfg(test)]
                    crate::tests_stack::diag_probe("desk load graph body");
                    LoadHistory::new("Load", app.load_meter.readings()).warn_above(WARN).automation_key("monitor.graph").show(ui);
                });
            }
            if dropouts > 0 {
                let text = format!("{dropouts} dropout{}", if dropouts == 1 { "" } else { "s" });
                Text::new(text).tone(Tone::Bad).automation_key("monitor.dropouts").show(ui);
            }
        });
    });
    if toggled {
        app.load_meter.details = !app.load_meter.details;
    }
}

/// Row two: the menus, the groups, and the hint well in the room that is left.
fn row_two(app: &mut LoopcraftApp, ui: &mut Ui) {
    menus::menu_bar(app, ui);
    group(ui, "volume", Some(3), |ui| {
        master_volume(app, ui);
        // The pitch ranks below its group, so it leaves before the volume does.
        built_apart(|| Row::new().fit_rank(2)).show(ui, |ui, _| master_pitch(app, ui));
    });
    group(ui, "seek", Some(0), |ui| seek(app, ui));
    group(ui, "modes", Some(1), |ui| {
        for (id, icon) in [("options.typingKeyboard", Icon::Keyboard), ("options.stepEdit", Icon::StepEdit)] {
            IconButton::command(icon.id(), id).automation_key(id).show(ui);
        }
    });
    group(ui, "snap", None, |ui| {
        let snap = app.session.view.snap;
        let clicked = Button::new(snap.label())
            .icon(Icon::Magnet.id())
            .tooltip("Snap: what edits align to. Click for the next setting")
            .automation_key("snap")
            .show(ui)
            .clicked();
        if clicked {
            app.session.view.snap = snap.next();
        }
    });
    group(ui, "patterns", None, |ui| pattern_selector(app, ui));
    group(ui, "windows", None, |ui| {
        let v = &app.session.view;
        let windows = [
            ("view.playlist", Icon::Playlist, v.playlist),
            ("view.pianoRoll", Icon::PianoRoll, v.piano_roll),
            ("view.channelRack", Icon::Rack, v.channel_rack),
            ("view.mixer", Icon::Mixer, v.mixer),
            ("view.browser", Icon::Browser, v.browser),
            ("view.pluginPicker", Icon::Plug, v.tools.picker.is_some()),
        ];
        for (id, icon, open) in windows {
            // An open window shows its key in the accent.
            IconButton::command(icon.id(), id).selected(open).automation_key(id).show(ui);
        }
    });
    // Read where it is shown: a hint written later in the pass reruns the pass (sh.A9), so the
    // well shows this frame's hint.
    let hint = app.hint(ui.ctx());
    // No minimum width: the well takes whatever room the row leaves, down to nothing.
    Text::new(hint).sizing(Sizing::FillWidth).automation_key("hint").show(ui);
}

/// The master volume dial, on the mixer's fader scale; a drag is one undo step.
fn master_volume(app: &mut LoopcraftApp, ui: &mut Ui) {
    let gain = app.session.project.mixer.first().map_or(1.0, |insert| insert.volume);
    let level = f64::from(mixer::gain_to_fader(gain));
    // Reset to unity gain on the fader's own scale.
    let out = AngleDial::new(Bind::given(level).reset(f64::from(mixer::gain_to_fader(1.0))))
        .label("Master volume")
        .range(0.0..=1.0)
        .step(0.01)
        .sweep(DIAL_SWEEP)
        .drag(DialDrag::Relative)
        .fill(DialFill::FromStart)
        .scale(0)
        .value_text(mixer::db_reading(gain))
        .automation_key("master.volume")
        .show(ui);
    for (to, key) in gesture::steps(&out.events, "master.volume") {
        let volume = mixer::fader_to_gain(to as f32);
        app.exec("mixer.set", keyed(json!({"insert": 0, "volume": volume}), key));
    }
}

/// The master pitch dial: an octave either way from the middle, in whole cents, ticked along its
/// travel. The dial runs over 0..1 with no pitch at its middle, which a double click restores.
fn master_pitch(app: &mut LoopcraftApp, ui: &mut Ui) {
    const ID: &str = "transport.masterPitch";
    let pitch = app.session.project.master_pitch;
    let reading = cents(pitch);
    let at = f64::from((pitch / MASTER_PITCH + 1.0) / 2.0);
    let out = AngleDial::new(Bind::given(at).reset(0.5))
        .label("Master pitch")
        .range(0.0..=1.0)
        .step(1.0 / f64::from(2.0 * MASTER_PITCH))
        .sweep(DIAL_SWEEP)
        .drag(DialDrag::Relative)
        .fill(DialFill::FromCentre)
        .scale(PITCH_DOTS)
        .value_text(reading.clone())
        .tooltip(format!("Master pitch: {reading}. Drag to tune every instrument (audio clips keep theirs), double-click to reset"))
        .automation_key(ID)
        .show(ui);
    for (to, key) in gesture::steps(&out.events, "master.pitch") {
        let cents = ((to as f32 * 2.0 - 1.0) * MASTER_PITCH).round();
        app.exec(ID, keyed(json!({"cents": cents}), key));
    }
}

/// The song position slider over the song (song mode) or the pattern: a click or a drag moves the
/// playhead.
fn seek(app: &mut LoopcraftApp, ui: &mut Ui) {
    let project = &app.session.project;
    let len = if app.session.song_mode { project.song_len() } else { project.pattern_len(app.session.pattern) }.max(1) as f64;
    let tick = f64::from(app.transport.tick).clamp(0.0, len);
    let out = Slider::new(Bind::given(tick), 0.0..=len)
        .label("Song position")
        .tooltip("Song position: drag or click to move the playhead")
        .automation_key("transport.seek")
        .show(ui);
    // One seek a pass, to where the pass's last proposal or commit left the thumb.
    if let Some(to) = out.events.iter().rev().find_map(EditEvent::value) {
        app.exec("transport.seek", json!({"tick": to.clamp(0.0, len) as u32}));
    }
}

/// The pattern selector: previous, the current pattern's name opening the picker, next, and add.
fn pattern_selector(app: &mut LoopcraftApp, ui: &mut Ui) {
    if IconButton::new(Icon::Left.id()).label("Previous pattern").automation_key("pattern.prev").show(ui).clicked() {
        app.exec("pattern.select", json!({"delta": -1}));
    }
    let name = app.session.project.patterns.get(app.session.pattern).map_or_else(String::new, |pattern| pattern.name.clone());
    let opener = Button::new(name)
        .tooltip("Pattern selector: click to pick. In the list, drag a pattern to another place, right-click it for more")
        .automation_key("pattern.picker")
        .show(ui);
    patterns::picker(app, ui, &opener.response);
    if IconButton::new(Icon::Right.id()).label("Next pattern").automation_key("pattern.next").show(ui).clicked() {
        app.exec("pattern.select", json!({"delta": 1}));
    }
    IconButton::command(Icon::Plus.id(), "pattern.add").automation_key("pattern.add").show(ui);
}
