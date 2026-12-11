//! Controllers: the Remote control window (which hardware controller moves which parameter), the
//! Touch controller window (an on-screen keyboard and pads), what the MIDI inputs' controllers and
//! clock do, and what goes to the MIDI output port.
//!
//! What is linked, what waits for a controller and which switches are on is the engine's to say
//! (`loopcraft_engine::controllers`, `controllers` in `engine.inspect`); here is only what the
//! frontend has to remember from one frame to the next.

use craft::audio::ui::pads::{Pad, PadEvent, PadGrid, PadOrder, pad_key};
use craft::audio::ui::piano_keys::{KeyEdge, PianoKeys, PianoKeysAxis};
use craft::behavior::keyed;
use craft::theme::variant::Tone;
use craft::ui::buttons::{Button, ButtonOutput};
use craft::ui::choice::{Switch, SwitchLook};
use craft::ui::contract::{Bind, CollectionEvent, Props, SelectMode, Show, ShowCollection, ShowContainer, Sizing};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::Row;
use craft::ui::list::{List, ListRow};
use egui::Ui;
use loopcraft_engine::controllers::{Switches, source_name, target_name};
use loopcraft_midi::sync::{Cue, Follower, Rate, SyncMessage};
use loopcraft_project::{ClipSource, Project, ROOT_KEY};
use serde_json::json;

use crate::midi::MidiControl;
use crate::{LoopcraftApp, piano};

/// The touch controller: a 4×4 grid of pads beside two octaves of keys, both from C5 up.
const PADS: u8 = 16;
/// Pads per row of the touch controller.
const PAD_COLUMNS: usize = 4;
/// The keys of the touch controller: two octaves.
const KEYS: u8 = 24;
/// The softest a key or pad plays, pressed at its very top; its foot plays full.
const SOFTEST: f32 = 0.3;

/// A note of what plays, in ticks of the transport.
struct Span {
    start: f64,
    end: f64,
    /// The MIDI channel: the channel's place in the rack, wrapped into the sixteen there are.
    channel: u8,
    key: u8,
    vel: u8,
}

#[derive(Default)]
pub(crate) struct State {
    /// The transport as MIDI output last saw it: whether the song moved, and where it was.
    transport: (bool, f64),
    /// The notes of what plays, and the (project revision, song mode, pattern) they were read at.
    notes: (Option<(u64, bool, usize)>, Vec<Span>),
    /// Notes sent and not yet ended: MIDI channel, key, and the tick each ends at.
    sounding: Vec<(u8, u8, f64)>,
    /// The key or pad the pointer holds on the touch controller.
    touch: Option<u8>,
    /// How many parameters waited for a controller last frame.
    waiting: usize,
    /// The tempo of an external clock, from when its clocks came.
    follower: Follower,
}

/// The notes `project` plays in song mode or as `pattern`: what is muted, and the slides that
/// only bend other notes, are left out.
fn spans(project: &Project, song: bool, pattern: usize) -> Vec<Span> {
    let mut out = Vec::new();
    // The notes of a pattern laid down at `at` that start inside `from..to`.
    let mut lay = |pattern: usize, at: f64, (from, to): (f64, f64)| {
        let Some(pattern) = project.patterns.get(pattern) else { return };
        for (index, channel) in project.channels.iter().enumerate().filter(|(index, _)| project.channel_audible(*index)) {
            for note in pattern.notes.get(&channel.id).into_iter().flatten().filter(|n| !n.muted && !n.slide) {
                let start = at + f64::from(note.start);
                if (from..to).contains(&start) {
                    let vel = ((note.vel * 127.0).round() as u8).clamp(1, 127);
                    out.push(Span { start, end: (start + f64::from(note.len)).min(to), channel: (index % 16) as u8, key: note.key.min(127), vel });
                }
            }
        }
    };
    if song {
        for clip in project.clips.iter().filter(|c| !c.muted && !project.tracks.get(c.track).is_some_and(|track| track.muted)) {
            if let ClipSource::Pattern { index } = clip.source {
                lay(index, f64::from(clip.start) - f64::from(clip.offset), (f64::from(clip.start), f64::from(clip.end())));
            }
        }
    } else {
        lay(pattern, 0.0, (0.0, f64::from(project.pattern_len(pattern))));
    }
    out
}

impl LoopcraftApp {
    /// MIDI output, once a frame: with Options ▸ Enable MIDI output the notes that the playing
    /// pattern or song starts and ends go to the output port, each channel on the MIDI channel of
    /// its place in the rack. The output host is told where the transport is ([`Cue`]) and times
    /// the sync on a clock of its own: with Enable MIDI master sync start, continue, stop, the
    /// song position and the clock, 24 to the quarter note; with Send MIDI time code the time code.
    ///
    /// shortcut: the notes are read off the transport on the UI thread, so one leaves up to a
    /// frame late (16 ms at 60 Hz). Swing is not applied, notes played live are not sent, and the
    /// sync goes at the project's tempo, not a tempo clip's. Have the renderer collect the events
    /// into a bounded queue (it knows the sample each falls on) when a device needs better.
    pub(crate) fn midi_output(&mut self) {
        let Switches { midi_output, midi_sync, midi_timecode, timecode_fps, .. } = self.session.controllers.switches;
        let (rolling, tick) = (self.rolling(), self.transport.tick);
        let (was, last) = std::mem::replace(&mut self.controllers.transport, (rolling, tick));
        let (settings, state, session) = (&mut self.settings, &mut self.controllers, &self.session);
        let project = &session.project;
        // As the renderer loops: the loop region in song mode when one is set, else the whole pattern or song.
        let whole = if session.song_mode { project.song_len() } else { project.pattern_len(session.pattern) };
        let (start, end) = session.loop_range.filter(|(start, end)| session.song_mode && end > start).unwrap_or((0, whole));
        let (start, end) = (f64::from(start), f64::from(end));
        let timecode = midi_timecode.then(|| Rate::of(timecode_fps));
        settings.midi_cue(Cue { clock: midi_sync, timecode, rolling, tick, bpm: f64::from(project.tempo), wrap: Some((start, end)) });
        if !midi_output && state.sounding.is_empty() {
            return;
        }
        let mut send = |message: &[u8]| settings.midi_send(message);
        // What was played since the last frame, as `from..to` stretches in ticks: one, or two
        // when the loop came round. None when nothing moves, or the playhead was moved by hand
        // (further than a beat in a frame is taken for that).
        let reach = f64::from(project.beat_ticks());
        let from = if was { last } else { last.min(tick) };
        // The renderer turns back at the first block that begins at or past the end, so the
        // playhead may be seen a little beyond it.
        let wrap = (tick < from && tick >= start && from < end + reach).then_some((start, end));
        let from = if wrap.is_some() { from.min(end) } else { from };
        let played = match wrap {
            _ if !rolling => Vec::new(),
            Some((start, end)) if end - from + tick - start <= reach => vec![(from, end), (start, tick)],
            None if (0.0..=reach).contains(&(tick - from)) => vec![(from, tick.min(end))],
            _ => Vec::new(),
        };
        if midi_output && !played.is_empty() {
            let read_at = (session.revision, session.song_mode, session.pattern);
            if state.notes.0 != Some(read_at) {
                state.notes = (Some(read_at), spans(project, session.song_mode, session.pattern));
            }
        }
        for (lap, &(from, to)) in played.iter().enumerate() {
            if let (1, Some((start, end))) = (lap, wrap) {
                // On the new lap, what still sounds ends a loop's length earlier.
                state.sounding.iter_mut().for_each(|held| held.2 -= end - start);
            }
            for note in state.notes.1.iter().filter(|note| midi_output && (from..to).contains(&note.start)) {
                send(&[0x90 | note.channel, note.key, note.vel]);
                state.sounding.push((note.channel, note.key, note.end));
            }
        }
        // Nothing is left hanging: a note ends when it is over, and all of them when the song
        // stops, jumps, or the output is switched off.
        let all = played.is_empty() || !midi_output;
        state.sounding.retain(|&(channel, key, end)| {
            let over = all || end <= tick;
            if over {
                send(&[0x80 | channel, key, 0]);
            }
            !over
        });
    }
}

/// The controllers that moved on the MIDI inputs this frame, each where it stands by now: with
/// remote control on, a linked one moves its parameter, and one that was waited for is linked.
pub(crate) fn moved(app: &mut LoopcraftApp, controls: &[MidiControl]) {
    if !app.session.controllers.switches.midi_remote {
        return;
    }
    for control in controls {
        app.exec("controller.input", json!({"channel": control.channel, "cc": control.cc, "value": control.value}));
    }
}

/// What an external clock sent: with Follow external MIDI clock on the transport starts, stops and
/// moves where it says, and takes the tempo worked out from when its clocks came.
pub(crate) fn clocked(app: &mut LoopcraftApp, message: SyncMessage, micros: u64) {
    if !app.session.controllers.switches.midi_clock_in {
        // Switched on again, the tempo is worked out afresh and answered.
        app.controllers.follower = Follower::default();
        return;
    }
    let follow = match message {
        SyncMessage::Clock => match app.controllers.follower.clock(micros) {
            Some(bpm) => json!({"message": "tempo", "bpm": bpm}),
            None => return,
        },
        SyncMessage::Start => json!({"message": "start"}),
        SyncMessage::Continue => json!({"message": "continue"}),
        SyncMessage::Stop => json!({"message": "stop"}),
        SyncMessage::Position(sixteenths) => json!({"message": "position", "sixteenths": sixteenths}),
    };
    app.exec("controller.clock", follow);
}

/// Says in the hint bar what the controllers are waited for, and what the one that came now moves.
fn announce(app: &mut LoopcraftApp) {
    let session = &app.session;
    let waiting = session.controllers.learning.len();
    let before = std::mem::replace(&mut app.controllers.waiting, waiting);
    if waiting > before
        && let Some(next) = session.controllers.learning.front()
    {
        app.notice = format!("Move a knob or slider on your controller to link it to {}", target_name(session, next));
    } else if waiting < before
        && let Some(link) = session.project.controllers.last()
    {
        app.notice = format!("{} now moves {}", source_name(link), target_name(session, &link.target));
    }
}

/// The per-frame non-UI work: announcements, and the release of the note the touch controller holds when its
/// window is closed (a closed body is not drawn, so no release event reaches it).
pub(crate) fn follow(app: &mut LoopcraftApp) {
    announce(app);
    if !app.session.view.touch_controller
        && let Some(old) = app.controllers.touch.take()
    {
        app.play(old, false, None);
    }
}

/// The Remote control tool-window body: the two switches, what is waiting for a controller, and the links with a
/// button to remove each.
pub(crate) fn body_remote(app: &mut LoopcraftApp, ui: &mut Ui) {
    let session = &app.session;
    let (remote_on, multilink) = (session.controllers.switches.midi_remote, session.controllers.multilink);
    let links: Vec<(String, String)> = session.project.controllers.iter().map(|link| (source_name(link), target_name(session, &link.target))).collect();
    let waiting = session.controllers.learning.len();
    let (line, accent) = match session.controllers.learning.front() {
        Some(next) if waiting > 1 => (format!("Waiting for a controller: {} (and {} more)", target_name(session, next), waiting - 1), true),
        Some(next) => (format!("Waiting for a controller: {}", target_name(session, next)), true),
        None if links.is_empty() => ("Right-click a knob or fader and choose Link to controller…".to_string(), false),
        None if !remote_on => ("Remote control is off: the links below are not heard".to_string(), false),
        None => (format!("{} linked", if links.len() == 1 { "1 controller".to_string() } else { format!("{} controllers", links.len()) }), false),
    };
    let switches = [
        ("remote.enabled", "options.midiRemote", "Remote control", remote_on, "Linked controllers move their parameters"),
        (
            "remote.multilink",
            "options.multilink",
            "Multilink",
            multilink,
            "While on, every control you tweak waits for a controller: move one for each, in the same order",
        ),
    ];

    let mut flipped = [false; 2];
    Row::new().show(ui, |ui, _| {
        for (n, (key, _, caption, on, hint)) in switches.iter().enumerate() {
            let mut value = *on;
            Switch::new(Bind::bound(&mut value)).look(SwitchLook::Lamp).label(*caption).description(*hint).automation_key(*key).show(ui);
            flipped[n] = value != *on;
        }
    });
    for ((_, command, ..), flipped) in switches.iter().zip(flipped) {
        if flipped {
            app.exec(command, json!({}));
        }
    }

    let mut cancel = false;
    Row::new().show(ui, |ui, _| {
        let text = Text::new(line.clone());
        let text = if accent { text.tone(Tone::Accent) } else { text.shade(Shade::Muted) };
        text.show(ui);
        if waiting > 0 {
            cancel = Button::new("Cancel").automation_key("remote.cancel").description("Stop waiting for a controller").show(ui).clicks > 0;
        }
    });
    if cancel {
        app.exec("controller.learn", json!({"cancel": true}));
    }

    let removed = std::cell::Cell::new(None);
    let removed = &removed;
    let order: Vec<usize> = (0..links.len()).collect();
    List::new("Links").automation_key("remote.list").select(SelectMode::None).sizing(Sizing::Content).show_items(
        ui,
        &keyed(&order, |n| *n),
        &mut |n, _| {
            let n = *n;
            let (source, target) = links.get(n).cloned().unwrap_or_default();
            ListRow::new(target).detail(source).automation_key(format!("remote.{n}")).trailing_field(
                Button::new("Remove").automation_key(format!("remote.{n}.remove")).description("Remove this link"),
                move |out: ButtonOutput| {
                    if out.clicks > 0 {
                        removed.set(Some(n));
                    }
                },
            )
        },
    );
    if let Some(link) = removed.get() {
        app.exec("controller.unlink", json!({"link": link}));
    }
}

/// Plays `note` from the touch controller: one pointer, one note, so the note held before it ends first.
fn touch_strike(app: &mut LoopcraftApp, note: u8, vel: f32) {
    if let Some(old) = app.controllers.touch.replace(note) {
        app.play(old, false, None);
    }
    app.play(note, true, Some(vel));
}

/// Ends `note` of the touch controller, when it is the one held.
fn touch_release(app: &mut LoopcraftApp, note: u8) {
    if app.controllers.touch == Some(note) {
        app.controllers.touch = None;
        app.play(note, false, None);
    }
}

/// The Touch controller tool-window body: sixteen pads, the lowest note bottom left, beside two octaves of keys, both
/// from C5 up. A press plays the note on the selected channel, harder the lower it lands on a pad and the further
/// along a key, until the pointer lets go.
pub(crate) fn body_touch(app: &mut LoopcraftApp, ui: &mut Ui) {
    let notes: Vec<u8> = (ROOT_KEY..ROOT_KEY + PADS).collect();
    let sounding: Vec<u8> = app.held.iter().map(|held| held.0).chain(app.controllers.touch).collect();
    let (pads, keys) = Row::new()
        .show(ui, |ui, _| {
            let pads = PadGrid::new("Pads").automation_key("touch.pads").in_columns(PAD_COLUMNS).order(PadOrder::BottomUp).show_items(
                ui,
                &keyed(&notes, |note| *note),
                &mut |note, _| {
                    Pad::new(piano::key_name(*note)).lit(sounding.contains(note)).automation_key(pad_key("touch.pads", usize::from(*note - ROOT_KEY)))
                },
            );
            let keys = PianoKeys::new("Keys", ROOT_KEY..=ROOT_KEY + KEYS - 1).automation_key("touch").axis(PianoKeysAxis::Horizontal).held(&sounding).show(ui);
            (pads.events, keys.edges)
        })
        .inner
        .unwrap_or_default();
    for event in pads {
        match event {
            // `at.y` is up: the lower the press, the harder.
            CollectionEvent::Item(note, PadEvent::Strike { at, .. }) => touch_strike(app, note, SOFTEST + (1.0 - SOFTEST) * (1.0 - at.y)),
            CollectionEvent::Item(note, PadEvent::Release) => touch_release(app, note),
            _ => {}
        }
    }
    for edge in keys {
        match edge {
            KeyEdge::Strike { key, at, .. } => touch_strike(app, key, SOFTEST + (1.0 - SOFTEST) * at),
            KeyEdge::Release { key, .. } => touch_release(app, key),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::rc::Rc;

    use loopcraft_engine::Session;
    use loopcraft_project::{ControllerLink, PITCH_BEND, PPQ, Target};
    use serde_json::Value;

    use loopcraft_midi::sync::{CLOCK, CONTINUE, Master, START, STOP};

    use super::*;
    use crate::Transport;
    use crate::rig::Rig;
    use crate::midi::{MidiEvent, MidiInputHost, MidiOutputHost};

    /// A MIDI input that delivers what the test puts in.
    #[derive(Clone, Default)]
    struct Feed(Rc<RefCell<Vec<[u8; 3]>>>);

    impl MidiInputHost for Feed {
        fn ports(&self) -> Vec<String> {
            vec!["Knobs".into()]
        }

        fn open(&mut self, _: &BTreeSet<String>) -> Result<(), String> {
            Ok(())
        }

        fn poll(&mut self) -> Vec<(std::sync::Arc<str>, MidiEvent)> {
            self.0.borrow_mut().drain(..).filter_map(|message| Some(("Feed".into(), MidiEvent::parse(&message)?))).collect()
        }
    }

    /// A MIDI output that keeps what it is sent, and times the sync as a host does, on a clock
    /// the test moves on (seconds).
    #[derive(Clone)]
    struct Sent(Rc<RefCell<Vec<Vec<u8>>>>, Rc<RefCell<(Master, f64)>>);

    impl Default for Sent {
        fn default() -> Self {
            Sent(Rc::default(), Rc::new(RefCell::new((Master::new(PPQ), 0.0))))
        }
    }

    impl MidiOutputHost for Sent {
        fn ports(&self) -> Vec<String> {
            vec!["Synth".into()]
        }

        fn open(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }

        fn send(&mut self, message: &[u8]) {
            self.0.borrow_mut().push(message.to_vec());
        }

        fn cue(&mut self, cue: Cue) {
            let (master, now) = &mut *self.1.borrow_mut();
            let mut out = |message: &[u8]| self.0.borrow_mut().push(message.to_vec());
            master.cue(cue, *now, &mut out);
            master.due(*now, &mut out);
        }
    }

    impl Sent {
        /// How many of what was sent since the last call start with each of `statuses`.
        fn take<const N: usize>(&self, statuses: [u8; N]) -> [usize; N] {
            let sent = std::mem::take(&mut *self.0.borrow_mut());
            statuses.map(|status| sent.iter().filter(|message| message[0] == status).count())
        }
    }

    #[test]
    fn a_controller_is_learned_from_the_midi_input_and_moves_its_parameter() {
        let feed = Feed::default();
        let mut app = LoopcraftApp::new(Session::default());
        app.attach_midi_input(Box::new(feed.clone()));
        let turn = |app: &mut LoopcraftApp, messages: &[[u8; 3]]| {
            feed.0.borrow_mut().extend_from_slice(messages);
            app.midi_input();
        };
        let volume = |app: &LoopcraftApp| app.session.project.channels[0].volume;
        let was = volume(&app);

        // Remote control is off: a controller is not heard, and a note still plays.
        turn(&mut app, &[[0xB0, 7, 127], [0x90, 60, 100]]);
        assert!(volume(&app) == was && app.session.project.controllers.is_empty() && app.held.len() == 1);
        turn(&mut app, &[[0x80, 60, 0]]);

        // "Link to controller…" waits for the next controller; a sweep of it is one link, and the
        // parameter ends where the controller did.
        app.exec("controller.learn", json!({"target": {"type": "channel-volume", "channel": 1}}));
        announce(&mut app);
        assert!(app.notice.contains("link it to Kick volume") && app.status.is_empty(), "a notice, not an error: {}", app.notice);
        let revision = app.session.revision;
        turn(&mut app, &[[0xB0, 7, 10], [0xB0, 7, 64], [0xB0, 7, 127]]);
        assert_eq!(app.session.project.controllers, [ControllerLink { channel: 0, cc: 7, target: Target::ChannelVolume { channel: 1 } }]);
        assert_eq!((volume(&app), app.session.revision), (1.0, revision + 1), "one command for the frame's sweep");
        announce(&mut app);
        assert_eq!(app.notice, "CC 7 (ch 1) now moves Kick volume");
        turn(&mut app, &[[0xB0, 7, 0]]);
        assert_eq!(volume(&app), 0.0);
        assert!(!app.session.can_undo(), "controller moves are not undo steps");

        // The pitch wheel and other MIDI channels are controllers of their own.
        app.exec("controller.learn", json!({"target": {"type": "tempo"}}));
        turn(&mut app, &[[0xE2, 0x7F, 0x7F]]);
        assert_eq!(app.session.project.controllers[1], ControllerLink { channel: 2, cc: PITCH_BEND, target: Target::Tempo });
        assert_eq!(app.session.project.tempo, loopcraft_project::TEMPO_RANGE.1);
        turn(&mut app, &[[0xB1, 7, 127]]);
        assert_eq!(volume(&app), 0.0, "controller 7 on another MIDI channel is not the linked one");

        // Switched off, the links stay and nothing follows them.
        app.exec("options.midiRemote", json!({"on": false}));
        turn(&mut app, &[[0xB0, 7, 127]]);
        assert_eq!((volume(&app), app.session.project.controllers.len()), (0.0, 2));
    }

    /// The audio device plays `frames` (at 48 kHz, as the output's clock moves on) and the next
    /// frame of the app sends its MIDI.
    fn advance(app: &mut LoopcraftApp, sent: &Sent, frames: usize) {
        let (playing, tick) = app.session.with_renderer(|r| {
            r.render(&mut vec![0.0; frames * 2]);
            (r.playing, r.pos_ticks())
        });
        sent.1.borrow_mut().1 += frames as f64 / 48_000.0;
        app.transport = Transport { playing, tick };
        app.midi_output();
    }

    #[test]
    fn the_midi_output_gets_the_clock_and_each_note_of_the_playing_pattern_once() {
        let sent = Sent::default();
        let mut app = LoopcraftApp::new(Session::default());
        app.attach_midi_output(Box::new(sent.clone()));
        let run = |app: &mut LoopcraftApp, id: &str, p: Value| app.session.execute(id, &p).unwrap();
        // 120 BPM at 48 kHz: 250 frames a tick, a quarter note every half second, a bar in two.
        run(&mut app, "transport.tempo", json!({"bpm": 120}));
        run(&mut app, "note.add", json!({"channel": 0, "start": 0, "key": 60, "len": 24, "vel": 1.0}));
        run(&mut app, "note.add", json!({"channel": 1, "start": 96, "key": 62, "len": 48}));
        run(&mut app, "note.add", json!({"channel": 2, "start": 300, "key": 64, "len": 24}));
        const ON: [u8; 3] = [0x90, 0x91, 0x92];
        const OFF: [u8; 3] = [0x80, 0x81, 0x82];

        // Both switches off: the song plays and nothing is sent.
        run(&mut app, "transport.play", json!({}));
        advance(&mut app, &sent, 4800);
        run(&mut app, "transport.stop", json!({}));
        advance(&mut app, &sent, 0);
        assert!(sent.0.borrow().is_empty());

        // Sync: start, then 24 clocks to the quarter note, timed by the output. Just short of a
        // second (the 49th clock is due at the second itself) is two quarter notes: 48.
        run(&mut app, "options.midiSync", json!({}));
        run(&mut app, "options.midiOutput", json!({}));
        run(&mut app, "transport.play", json!({}));
        for _ in 0..10 {
            advance(&mut app, &sent, 4790);
        }
        assert_eq!(sent.0.borrow()[0], [START]);
        assert_eq!(sent.take([START, CLOCK, CONTINUE, STOP]), [1, 48, 0, 0]);

        // The rest of the bar and the first quarter of the next lap: by then every note has
        // started and ended once, and the first one a second time, each on its channel's MIDI channel.
        run(&mut app, "transport.stop", json!({}));
        advance(&mut app, &sent, 0);
        assert_eq!(sent.take([STOP]), [1]);
        run(&mut app, "transport.play", json!({}));
        for _ in 0..49 {
            advance(&mut app, &sent, 2400);
        }
        assert!((app.transport.tick - 86.4).abs() < 1.0, "a bar and most of a quarter: {}", app.transport.tick);
        let messages = sent.0.borrow().clone();
        assert_eq!(messages.iter().find(|m| m[0] == 0x90), Some(&vec![0x90, 60, 127]));
        assert_eq!(messages.iter().filter(|m| ON.contains(&m[0])).map(|m| m[0]).collect::<Vec<_>>(), [0x90, 0x91, 0x92, 0x90]);
        assert_eq!(messages.iter().filter(|m| OFF.contains(&m[0])).map(|m| m[0]).collect::<Vec<_>>(), [0x80, 0x81, 0x82, 0x80]);
        assert_eq!(sent.take([START, CLOCK]), [1, 96 + 22], "a bar of clock, and on round the loop without a gap or a double");

        // A muted channel sends nothing; stopping mid-note ends the note; Play from there continues,
        // from the song position at the next sixteenth.
        run(&mut app, "transport.stop", json!({}));
        run(&mut app, "channel.set", json!({"channel": 0, "muted": true}));
        run(&mut app, "transport.seek", json!({"tick": 90}));
        advance(&mut app, &sent, 0);
        assert_eq!(sent.0.borrow().last(), Some(&vec![0xF2, 4, 0]), "a seek is a song position");
        sent.take([]);
        run(&mut app, "transport.play", json!({}));
        advance(&mut app, &sent, 2400);
        assert_eq!(sent.take([CONTINUE, 0x91, 0x81]), [1, 1, 0]);
        run(&mut app, "transport.stop", json!({}));
        advance(&mut app, &sent, 0);
        assert_eq!(sent.take([STOP, 0x81, 0x90]), [1, 1, 0]);

        // Time code instead of the clock: a full frame where the song stands, then quarter frames.
        run(&mut app, "options.midiSync", json!({"on": false}));
        run(&mut app, "options.midiTimecode", json!({"fps": 24}));
        run(&mut app, "transport.play", json!({}));
        advance(&mut app, &sent, 2400);
        let messages = std::mem::take(&mut *sent.0.borrow_mut());
        assert_eq!(messages.iter().find(|m| m[0] == 0xF0).map(|m| m[5..9].to_vec()), Some(vec![0, 0, 0, 0]), "{messages:?}");
        assert_eq!(messages.iter().filter(|m| m[0] == 0xF1).count(), 5, "24 frames a second, 4 quarter frames each, for 50 ms");
        assert!(!messages.iter().any(|m| [START, CLOCK].contains(&m[0])));
    }

    #[test]
    fn an_external_clock_starts_the_transport_and_sets_the_tempo() {
        let mut app = LoopcraftApp::new(Session::default());
        let clock = |app: &mut LoopcraftApp, from: u64, n: u64| {
            for i in 0..n {
                clocked(app, SyncMessage::Clock, from + i * 1_000_000 / 56);
            }
        };
        // Switched off: not followed.
        clocked(&mut app, SyncMessage::Start, 0);
        clock(&mut app, 0, 48);
        assert!(!app.session.with_renderer(|r| r.playing) && app.session.project.tempo != 140.0);

        app.exec("options.midiClockIn", json!({}));
        clocked(&mut app, SyncMessage::Start, 0);
        clock(&mut app, 0, 48);
        assert!(app.session.with_renderer(|r| r.playing));
        assert_eq!((app.session.project.tempo, app.session.controllers.clock_in), (140.0, Some(140.0)));
        clocked(&mut app, SyncMessage::Stop, 1_000_000);
        clocked(&mut app, SyncMessage::Position(16), 1_000_000);
        assert_eq!(app.session.with_renderer(|r| (r.playing, r.pos_ticks())), (false, 384.0));
    }

    #[test]
    fn the_touch_controller_plays_and_records_through_the_selected_channel() {
        let mut session = Session::default();
        session.view.browser = false;
        let mut rig = Rig::with(session, 1.0 / 60.0);
        rig.run("view.touchController", json!({}));
        rig.frames(3);
        let voices = |rig: &Rig| rig.app().session.with_renderer(|r| r.voice_count());

        // A pad sounds while it is held, harder the lower it is pressed; step edit writes it down.
        rig.run("options.stepEdit", json!({}));
        rig.run("transport.record", json!({}));
        rig.frames(2);
        assert!(rig.has("touch.pads.pad2") && rig.has("touch.key61"));
        rig.send("ui.click", json!({"id": "touch.pads.pad2", "fy": 0.97, "hold": true}));
        assert_eq!((rig.app().controllers.touch, voices(&rig)), (Some(ROOT_KEY + 2), 1));
        rig.send("ui.release", json!({}));
        assert!(rig.app().controllers.touch.is_none() && rig.app().held.is_empty());
        // A key plays its note, softer at its back edge than the pad was struck near its foot.
        rig.send("ui.click", json!({"id": "touch.key61"}));
        let notes: Vec<(u8, f32)> = rig.app().session.project.patterns[0].notes.values().flatten().map(|n| (n.key, n.vel)).collect();
        assert_eq!(notes.iter().map(|n| n.0).collect::<Vec<_>>(), [ROOT_KEY + 2, ROOT_KEY + 1]);
        assert!(notes[0].1 > notes[1].1, "{notes:?}");

        // Closing the window while a note is held lets it go.
        rig.send("ui.click", json!({"id": "touch.key60", "hold": true}));
        assert_eq!(rig.app().controllers.touch, Some(ROOT_KEY));
        rig.run("view.touchController", json!({}));
        rig.frames(2);
        assert!(rig.app().controllers.touch.is_none() && rig.app().held.is_empty());
        rig.send("ui.release", json!({}));
    }
}
