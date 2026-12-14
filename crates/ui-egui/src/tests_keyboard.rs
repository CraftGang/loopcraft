//! The app's own keyboard and read-out wiring, driven as a person and an agent drive it: the rack
//! and the mixer as grids, the piano roll's and the playlist's cursors, the performance read-outs
//! and the hints, and the values `ui.widgets` gives. How a roving group, a Tab stop or a slider
//! answers its keys is the framework's, tried in its own suites; these trials check what the app
//! chose and what it does with the keys it is handed.

use craft::time::Tick;
use craft::timeline::TrackId;
use egui::accesskit::{Role, Toggled};
use egui::{Event, Key, Modifiers};
use egui_kittest::kittest::{NodeT, Queryable};
use loopcraft_engine::Session;
use loopcraft_project::STEP as TICKS;
use serde_json::json;

use crate::rig::Rig;

fn rig() -> Rig {
    Rig::with(Session::default(), 1.0 / 60.0)
}

/// Presses and lets go of a key, and runs the frames what it starts takes.
fn press(rig: &mut Rig, modifiers: Modifiers, key: Key) {
    rig.h.key_press_modifiers(modifiers, key);
    rig.frames(8);
}

/// Puts the keyboard on a control the way a screen reader does.
fn focus(rig: &mut Rig, role: Role, label: &str) {
    rig.h.get_by_role_and_label(role, label).focus();
    rig.frames(3);
}

/// Where the keyboard is, as the automation key of the control it is on ("" when nowhere).
fn at(rig: &Rig) -> String {
    rig.focused().unwrap_or_default()
}

/// Whether the switch of the first channel's row whose name ends in `, step <n>` is on, with its
/// place in the row: the lane's own label leads the name, so only the step is matched.
fn step(rig: &Rig, n: usize) -> (Option<usize>, Option<usize>, Option<Toggled>) {
    let tail = format!(", step {n}");
    let node = rig.h.get_by(|node| node.role() == Role::Switch && node.label().is_some_and(|label| label.starts_with("Kick") && label.ends_with(&tail)));
    let node = node.accesskit_node();
    (node.position_in_set(), node.size_of_set(), node.toggled())
}

fn toggled(rig: &Rig, n: usize) -> Option<Toggled> {
    step(rig, n).2
}

/// (start, key, len) of the first channel's notes in the first pattern, in order.
fn notes(rig: &Rig) -> Vec<(u32, u8, u32)> {
    let project = &rig.app().session.project;
    let mut notes: Vec<_> = project.patterns[0].notes.get(&project.channels[0].id).into_iter().flatten().map(|n| (n.start, n.key, n.len)).collect();
    notes.sort_unstable();
    notes
}

/// The text the hint well shows this frame.
fn hint(rig: &Rig) -> String {
    rig.app().hint(&rig.h.ctx)
}

#[test]
fn the_rack_and_the_mixer_are_grids_and_a_row_is_two_tab_stops() {
    let mut rig = rig();
    let (none, shift, ctrl) = (Modifiers::NONE, Modifiers::SHIFT, Modifiers::COMMAND);
    // Tab from a row's controls goes to its steps: the rack's rows are two stops each.
    focus(&mut rig, Role::Switch, "Kick, audible");
    press(&mut rig, none, Key::Tab);
    assert_eq!(at(&rig), "rack.0.step0");
    // Along the steps: Right a step, Ctrl+Right a beat; the step says where it is in its row.
    press(&mut rig, none, Key::ArrowRight);
    press(&mut rig, ctrl, Key::ArrowRight);
    assert_eq!(at(&rig), "rack.0.step5");
    assert_eq!(step(&rig, 6), (Some(6), Some(16), Some(Toggled::False)));
    press(&mut rig, none, Key::Space);
    assert_eq!(toggled(&rig, 6), Some(Toggled::True));
    let project = rig.app().session.project.clone();
    assert!(project.patterns[0].notes.get(&project.channels[0].id).into_iter().flatten().any(|n| n.start == 5 * TICKS), "Space wrote the step");
    // The rows are a grid: Down is the same step of the next row, Ctrl+Left a beat back.
    press(&mut rig, none, Key::ArrowDown);
    assert_eq!(at(&rig), "rack.1.step5");
    press(&mut rig, ctrl, Key::ArrowLeft);
    assert_eq!(at(&rig), "rack.1.step1");
    // Tab leaves the steps as one stop; Shift+Tab comes back to the step that was left.
    press(&mut rig, none, Key::Tab);
    assert_eq!(at(&rig), "rack.2.mute");
    press(&mut rig, shift, Key::Tab);
    assert_eq!(at(&rig), "rack.1.step1");
    press(&mut rig, shift, Key::Tab);
    assert_eq!(at(&rig), "rack.1.mute", "a stop not yet visited is entered at its first control");
    // The row controls are a grid too: Up is the same control of the row above.
    press(&mut rig, none, Key::ArrowUp);
    assert_eq!(at(&rig), "rack.0.mute");

    // The mixer: Left and Right are the same control of the next strip, to the last one, which is scrolled to.
    let last = rig.app().session.project.mixer.len() - 1;
    focus(&mut rig, Role::Slider, "Insert 1, volume");
    press(&mut rig, none, Key::ArrowLeft);
    assert_eq!(at(&rig), "mixer.0.volume");
    for _ in 0..last {
        press(&mut rig, none, Key::ArrowRight);
    }
    let fader = format!("mixer.{last}.volume");
    assert_eq!(at(&rig), fader);
    let lane = rig.rect("mixer.scroll");
    assert!(lane.x_range().contains(rig.rect(&fader).center().x), "the strip came into sight: {lane:?}, {:?}", rig.rect(&fader));
    // Off the fader the arrows walk the strip up and down, and Left is the same control of the strip before.
    focus(&mut rig, Role::Switch, &format!("Insert {last}, audible"));
    press(&mut rig, none, Key::ArrowUp);
    assert_eq!(at(&rig), format!("mixer.{last}.select"));
    press(&mut rig, none, Key::ArrowLeft);
    assert_eq!(at(&rig), format!("mixer.{}.select", last - 1));
    press(&mut rig, none, Key::ArrowDown);
    press(&mut rig, none, Key::ArrowDown);
    assert_eq!(at(&rig), format!("mixer.{}.pan", last - 1));
}

#[test]
fn notes_are_written_selected_moved_and_removed_with_the_piano_rolls_cursor() {
    let mut rig = rig();
    let (none, shift, alt, ctrl) = (Modifiers::NONE, Modifiers::SHIFT, Modifiers::ALT, Modifiers::COMMAND);
    let tick = |ticks: u32| Tick(i64::from(ticks));
    rig.run("view.pianoRoll", json!({"open": true}));
    rig.h.get_by_label_contains("Piano roll,").focus();
    rig.frames(3);
    // The cursor starts on C5 at the pattern's start, and is told; Enter writes a note there.
    assert_eq!((at(&rig), rig.value("piano").as_deref()), ("piano".to_string(), Some("C5, bar 1 beat 1")));
    press(&mut rig, none, Key::Enter);
    assert_eq!(notes(&rig), [(0, 60, 2 * TICKS)]);
    // Right is a step, Ctrl+Right a bar, Up a key, Ctrl+Down an octave.
    press(&mut rig, ctrl, Key::ArrowRight);
    for _ in 0..6 {
        press(&mut rig, none, Key::ArrowRight);
    }
    press(&mut rig, none, Key::ArrowUp);
    assert_eq!((rig.app().piano.cursor, rig.value("piano").as_deref()), ((tick(384 + 6 * TICKS), 61), Some("C#5, bar 2 beat 2 step 3")));
    press(&mut rig, ctrl, Key::ArrowDown);
    press(&mut rig, ctrl, Key::ArrowLeft);
    press(&mut rig, none, Key::ArrowUp);
    press(&mut rig, none, Key::Insert);
    assert_eq!(notes(&rig), [(0, 60, 2 * TICKS), (6 * TICKS, 50, 2 * TICKS)]);
    // Shift and the arrows select what lies between where the cursor stood and where it goes.
    for _ in 0..10 {
        press(&mut rig, shift, Key::ArrowUp);
    }
    assert_eq!(rig.app().piano.selected, [1]);
    for _ in 0..6 {
        press(&mut rig, shift, Key::ArrowLeft);
    }
    assert_eq!((rig.app().piano.selected.len(), rig.app().piano.cursor), (2, (tick(0), 60)));
    // Alt and the arrows take the selection along (and are no shortcut here: no marker, no channel moved).
    let channels: Vec<u32> = rig.app().session.project.channels.iter().map(|c| c.id).collect();
    press(&mut rig, alt, Key::ArrowRight);
    press(&mut rig, alt, Key::ArrowUp);
    assert_eq!(notes(&rig), [(TICKS, 61, 2 * TICKS), (7 * TICKS, 51, 2 * TICKS)]);
    let project = rig.app().session.project.clone();
    assert!(project.markers.is_empty() && project.channels.iter().map(|c| c.id).collect::<Vec<_>>() == channels);
    assert_eq!(rig.app().piano.cursor, (tick(TICKS), 61));
    // + and − make them a step longer and shorter.
    press(&mut rig, none, Key::Plus);
    press(&mut rig, none, Key::Equals);
    press(&mut rig, none, Key::Minus);
    assert_eq!(notes(&rig), [(TICKS, 61, 3 * TICKS), (7 * TICKS, 51, 3 * TICKS)]);
    // A plain arrow lets the selection go; then the keys are for what is under the cursor.
    press(&mut rig, none, Key::ArrowRight);
    assert!(rig.app().piano.selected.is_empty());
    press(&mut rig, none, Key::Delete);
    assert_eq!(notes(&rig), [(7 * TICKS, 51, 3 * TICKS)]);
    // Space plays, and the typing keyboard plays on: neither is the grid's.
    press(&mut rig, none, Key::Space);
    assert!(rig.app().transport.playing);
    press(&mut rig, none, Key::Space);
    rig.h.key_down(Key::Z);
    rig.frames(3);
    assert!(!rig.app().transport.playing && rig.app().held.len() == 1);
    rig.h.key_up(Key::Z);
    // Tab leaves the grid, and the arrows are the piano roll's own no longer.
    press(&mut rig, none, Key::Tab);
    let cursor = rig.app().piano.cursor;
    assert_ne!(at(&rig), "piano");
    press(&mut rig, none, Key::ArrowRight);
    assert_eq!(rig.app().piano.cursor, cursor);
}

#[test]
fn clips_are_placed_selected_moved_and_removed_with_the_playlists_cursor() {
    let mut rig = rig();
    let (none, shift, alt, ctrl) = (Modifiers::NONE, Modifiers::SHIFT, Modifiers::ALT, Modifiers::COMMAND);
    let tick = |ticks: i64| Tick(ticks);
    let clips = |rig: &Rig| rig.app().session.project.clips.iter().map(|c| (c.track, c.start, c.len)).collect::<Vec<_>>();
    rig.h.get_by_role_and_label(Role::Group, "Playlist").focus();
    rig.frames(3);
    // The cursor starts on the first track at the song's start; Enter places the selected pattern there.
    assert_eq!((at(&rig), rig.value("playlist.grid").as_deref()), ("playlist.grid".to_string(), Some("track 1, bar 1 beat 1")));
    press(&mut rig, none, Key::Enter);
    assert_eq!(clips(&rig), [(0, 0, 384)]);
    // Down is a track, Right a beat, Ctrl+Right a bar.
    press(&mut rig, none, Key::ArrowDown);
    press(&mut rig, ctrl, Key::ArrowRight);
    press(&mut rig, none, Key::ArrowRight);
    assert_eq!((rig.app().playlist.cursor, rig.value("playlist.grid").as_deref()), ((tick(480), TrackId(1)), Some("track 2, bar 2 beat 2")));
    press(&mut rig, none, Key::Insert);
    assert_eq!(clips(&rig), [(0, 0, 384), (1, 480, 384)]);
    // Shift and the arrows select what lies between; Alt and the arrows take the selection along.
    press(&mut rig, shift, Key::ArrowUp);
    assert_eq!(rig.app().playlist.selected, [1]);
    press(&mut rig, shift | ctrl, Key::ArrowLeft);
    assert_eq!((rig.app().playlist.selected.len(), rig.app().playlist.cursor), (2, (tick(96), TrackId(0))));
    press(&mut rig, alt, Key::ArrowRight);
    press(&mut rig, alt, Key::ArrowDown);
    assert_eq!(clips(&rig), [(1, 96, 384), (2, 576, 384)]);
    assert!(rig.app().session.project.markers.is_empty() && rig.app().playlist.selected.len() == 2);
    assert_eq!(rig.app().playlist.cursor, (tick(192), TrackId(1)));
    // − and + change their length by a beat, as one step to undo; Delete takes them away.
    press(&mut rig, none, Key::Minus);
    assert_eq!(clips(&rig), [(1, 96, 288), (2, 576, 288)]);
    rig.run("edit.undo", json!({}));
    assert_eq!(clips(&rig), [(1, 96, 384), (2, 576, 384)]);
    // (The undo changed the clips from outside: the selection went, and the keys are for the clip under the cursor.)
    press(&mut rig, none, Key::Plus);
    assert_eq!(clips(&rig), [(1, 96, 480), (2, 576, 384)]);
    press(&mut rig, none, Key::Delete);
    assert_eq!(clips(&rig), [(2, 576, 384)]);
    press(&mut rig, none, Key::Space);
    assert!(rig.app().transport.playing, "Space is the transport's on a grid");
    press(&mut rig, none, Key::Space);
    assert!(!rig.app().transport.playing);
}

#[test]
fn read_outs_are_told_small_controls_answer_around_their_drawing_and_an_automation_clip_says_how_it_is_drawn_in() {
    let mut rig = rig();
    // The performance monitor: each read-out is a line of text, its name and then what it reads.
    rig.run("view.performanceMonitor", json!({}));
    let read_outs = [
        ("load", "Audio load"),
        ("peak", "Peak load"),
        ("voices", "Voices"),
        ("output", "Output"),
        ("contended", "Contended blocks"),
        ("allocations", "Allocation events"),
    ];
    for (id, name) in read_outs {
        let key = format!("performance.{id}");
        let told = rig.value(&key);
        let reads = told.as_deref().and_then(|said| said.strip_prefix(name)).and_then(|rest| rest.strip_prefix(": "));
        assert!(rig.has(&key) && reads.is_some_and(|value| !value.trim().is_empty()), "{key}: {told:?}");
    }
    // While the pointer rests on a read-out, the hint well names it.
    rig.h.event(Event::PointerMoved(rig.rect("performance.voices").center()));
    rig.frames(3);
    assert!(hint(&rig).starts_with("Voices"), "{}", hint(&rig));
    rig.run("view.performanceMonitor", json!({}));

    // Nothing in a rack row answers where its neighbour does.
    let row = ["mute", "pan", "volume", "insert", "name", "select", "step0"].map(|part| rig.rect(&format!("rack.0.{part}")));
    assert!(row.windows(2).all(|pair| pair[0].right() <= pair[1].left() + 0.01), "{row:?}");

    // Under the pencil an automation clip says how its curve is drawn in, which is not what a pattern clip says.
    rig.run("playlist.addClip", json!({"track": 0, "start": 0}));
    rig.run("automation.add", json!({"target": {"type": "channel-volume", "channel": rig.app().session.project.channels[0].id}, "place": true}));
    let clips = rig.app().session.project.clips.clone();
    let curve = clips.iter().position(|clip| matches!(clip.source, loopcraft_project::ClipSource::Automation { .. }));
    let pattern = clips.iter().position(|clip| matches!(clip.source, loopcraft_project::ClipSource::Pattern { .. }));
    let (Some(curve), Some(pattern)) = (curve, pattern) else { panic!("both clips are in the playlist: {clips:?}") };
    let mut hover = |clip: usize| {
        rig.h.event(Event::PointerMoved(rig.rect(&format!("playlist.clip.{clip}")).center()));
        rig.frames(3);
        hint(&rig)
    };
    let (drawn_in, drawn) = (hover(curve), hover(pattern));
    assert!(!drawn_in.is_empty() && drawn_in != drawn, "automation clip: {drawn_in:?}, pattern clip: {drawn:?}");
}

#[test]
fn ui_widgets_gives_agents_the_values_a_screen_reader_is_told() {
    let mut rig = rig();
    rig.run("view.performanceMonitor", json!({}));
    let before = rig.send("ui.widgets", json!({}));
    let read = |listed: &serde_json::Value, id: &str| {
        listed.as_array().into_iter().flatten().find(|w| w["id"] == id).and_then(|w| w["value"].as_str()).map(str::to_string)
    };
    let fader_before = read(&before, "mixer.1.volume");
    rig.run("mixer.set", json!({"insert": 1, "volume": 0.5}));
    let listed = rig.send("ui.widgets", json!({}));
    let value = |id: &str| read(&listed, id);
    eprintln!(
        "DIAG ui_widgets_gives_agents_the_values_a_screen_reader_is_told: {:?}",
        listed.as_array().into_iter().flatten().filter(|w| w["id"].as_str().is_some_and(|id| id.starts_with("performance."))).collect::<Vec<_>>()
    );
    for id in ["transport.position", "performance.voices", "mixer.1.volume"] {
        assert!(value(id).is_some_and(|told| !told.trim().is_empty()), "{id} carries its value");
    }
    assert_ne!(value("mixer.1.volume"), fader_before, "the fader's value follows the volume");
    assert!(listed.as_array().into_iter().flatten().any(|w| w["id"] == "transport.play"), "the play key is listed");
    assert_eq!(value("transport.play"), None, "a button has no value");
}
