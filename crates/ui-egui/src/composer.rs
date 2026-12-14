//! The generator windows of the Tools menu: the riff machine and the chord progression tool.
//!
//! Each edits its settings in `Session::view.composer` (so `inspect` shows them) and makes no
//! notes itself: the chord tool runs `tools.chordProgression` when asked to, and the riff
//! machine runs `tools.riffMachine` on every change, under one undo-merge key for the sitting,
//! so what is heard is always what the settings say and Cancel takes all of it back.

use std::fmt::Display;

use craft::ui::buttons::Button;
use craft::ui::choice::{Segmented, Switch, SwitchLook};
use craft::ui::contract::{Bind, BodyCx, Entry, Props as _, Show as _, ShowContainer as _, SideLabel};
use craft::ui::display::{Shade, Text};
use craft::ui::form::FieldGroup;
use craft::ui::layout_components::Row;
use craft::ui::pickers::Select;
use craft::ui::sections::{DialogRole, FooterButton};
use craft::ui::text::TextField;
use egui::Ui;
use loopcraft_engine::composer::{self, Harmony, PROGRESSIONS, RiffParams};
use loopcraft_engine::pianoroll::SCALES;
use serde_json::json;

use crate::LoopcraftApp;
use crate::piano::{NOTE_NAMES, title};
use crate::widgets::tool_window;

/// Longest progression typed.
const MAX_TYPED: usize = 96;

/// The composer tool windows, shown in the hub's workspace pass.
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut egui::Ui) {
    riff(app, ui);
    chords(app, ui);
}

/// What the generators write to, as the footer says it.
fn target(app: &LoopcraftApp) -> String {
    let session = &app.session;
    let channel = session.project.channels.get(session.channel).map_or("no channel", |ch| ch.name.as_str());
    let pattern = session.project.patterns.get(session.pattern).map_or("no pattern", |pat| pat.name.as_str());
    format!("Replaces the notes of {channel} in {pattern}")
}

/// What a window's footer buttons said: `Some(true)` to go ahead, `Some(false)` to leave, which
/// Escape and the title's close action say too; `None` while neither happened. `picked` is the
/// index of the button clicked, in the order the buttons were given (go first).
fn answer(picked: Option<usize>, closed: bool) -> Option<bool> {
    match picked {
        Some(0) => Some(true),
        Some(_) => Some(false),
        None => closed.then_some(false),
    }
}

/// The footer buttons of a generator window: `go` and `leave` are each a caption and a hint. The
/// go button never closes the window itself: a generator that cannot write stays open on the
/// reason, and the caller ends the sitting when it did.
fn buttons(go: (&'static str, &'static str), leave: (&'static str, &'static str)) -> [FooterButton; 2] {
    [
        FooterButton::new(go.0, DialogRole::Accept).key("go").stays_open(true).tooltip(go.1),
        FooterButton::new(leave.0, DialogRole::Cancel).key("cancel").tooltip(leave.1),
    ]
}

/// A section's heading. With `dice` (a key and a hint) it has a button that throws them:
/// returns whether that was clicked. The button is `<prefix>.<key>`.
fn section(ui: &mut Ui, prefix: &str, name: &str, dice: Option<(&str, &'static str)>) -> bool {
    let mut thrown = false;
    Row::new().show(ui, |ui, _| {
        Text::new(name.to_uppercase()).shade(Shade::Muted).show(ui);
        if let Some((key, hint)) = dice {
            thrown = Button::new("Throw dice").automation_key(format!("{prefix}.{key}")).tooltip(hint).show(ui).clicked();
        }
    });
    thrown
}

/// A row of segments, one per choice (value, caption) with `value` lit. The row is
/// `<prefix>.<key>` and each segment `<prefix>.<key>.<value>`. Returns whether a segment was picked.
fn pick<T>(
    ui: &mut Ui,
    cx: &mut BodyCx<'_>,
    (prefix, key): (&str, &str),
    caption: &'static str,
    value: &mut T,
    choices: &[(T, &'static str)],
    hint: &'static str,
) -> bool
where
    T: Copy + PartialEq + Display + Send + Sync + 'static,
{
    let entries: Vec<Entry<T>> = choices.iter().map(|(choice, name)| Entry::new(*choice, *name).key(choice.to_string())).collect();
    let before = *value;
    let row = Segmented::new(caption, Bind::bound(&mut *value), &entries).automation_key(format!("{prefix}.{key}")).tooltip(hint);
    cx.labelled(ui, key, caption.into(), SideLabel::new(), row);
    *value != before
}

/// [`pick`] over a setting that is a name from a table of (name, caption).
fn pick_name(
    ui: &mut Ui,
    cx: &mut BodyCx<'_>,
    at: (&str, &str),
    caption: &'static str,
    value: &mut String,
    choices: &[(&'static str, &'static str)],
    hint: &'static str,
) {
    let mut name = choices.iter().map(|choice| choice.0).find(|name| *name == value.as_str()).unwrap_or("");
    if pick(ui, cx, at, caption, &mut name, choices, hint) {
        *value = name.to_string();
    }
}

/// A drop-down over `entries` (their values are indices), showing the one at `current`, or
/// `unlisted` when there is none. Returns the entry picked.
fn choose(
    ui: &mut Ui,
    cx: &mut BodyCx<'_>,
    (prefix, key): (&str, &str),
    caption: &'static str,
    (entries, current, unlisted): (Vec<Entry<usize>>, Option<usize>, String),
    hint: &'static str,
) -> Option<usize> {
    let mut at = current.unwrap_or(usize::MAX);
    let before = at;
    let field = Select::new(caption, Bind::bound(&mut at), &entries).unlisted_label(unlisted).automation_key(format!("{prefix}.{key}")).tooltip(hint);
    cx.labelled(ui, key, caption.into(), SideLabel::new(), field);
    (at != before).then_some(at)
}

/// The rows both generators share: key, scale and progression, then how the chords are laid
/// out. `seed` is the riff machine's: with it the progression has dice to throw.
fn harmony(ui: &mut Ui, cx: &mut BodyCx<'_>, prefix: &str, h: &mut Harmony, seed: Option<&mut u32>) {
    let dice = seed.is_some().then_some(("dice.progression", "Throws another progression"));
    if let (true, Some(seed)) = (section(ui, prefix, "Progression", dice), seed) {
        *seed = composer::roll(*seed);
        h.progression = composer::thrown(*seed).to_string();
    }
    let keys: Vec<Entry<usize>> = NOTE_NAMES.iter().enumerate().map(|(n, name)| Entry::new(n, *name).key(n.to_string())).collect();
    if let Some(root) = choose(ui, cx, (prefix, "root"), "Key", (keys, Some(usize::from(h.root)), String::new()), "The note the scale starts on")
        .and_then(|n| u8::try_from(n).ok())
    {
        h.root = root;
    }
    let scales: Vec<Entry<usize>> = SCALES.iter().enumerate().map(|(n, scale)| Entry::new(n, title(scale.0)).key(scale.0)).collect();
    let current = SCALES.iter().position(|scale| scale.0 == h.scale);
    let picked = choose(ui, cx, (prefix, "scale"), "Scale", (scales, current, title(&h.scale)), "Every note written is in this scale");
    if let Some(scale) = picked.and_then(|n| SCALES.get(n)) {
        h.scale = scale.0.to_string();
    }
    let presets: Vec<Entry<usize>> = PROGRESSIONS.iter().enumerate().map(|(n, preset)| Entry::new(n, preset.0).key(n.to_string())).collect();
    let current = PROGRESSIONS.iter().position(|preset| preset.1 == h.progression.trim());
    let unlisted = if h.progression.trim().is_empty() { "Picked by the dice" } else { "Your own" };
    let picked = choose(ui, cx, (prefix, "preset"), "Progression", (presets, current, unlisted.to_string()), "Well-worn chord progressions");
    if let Some(preset) = picked.and_then(|n| PROGRESSIONS.get(n)) {
        h.progression = preset.1.to_string();
    }
    let typed = TextField::new("Chords", Bind::bound(&mut h.progression))
        .limit(MAX_TYPED)
        .automation_key(format!("{prefix}.progression"))
        .tooltip("The chords by scale degree, 1 to 7, as digits or roman numerals: 1 5 6 4");
    cx.labelled(ui, "progression", "Chords".into(), SideLabel::new(), typed);

    section(ui, prefix, "Chords", None);
    let voicings = [("triad", "Triad"), ("seventh", "Seventh"), ("open", "Open"), ("power", "Power")];
    pick_name(ui, cx, (prefix, "voicing"), "Voicing", &mut h.voicing, &voicings, "Three tones, four, a triad spread wide, or root and fifth");
    let inversions = [(0u8, "Root"), (1, "1st"), (2, "2nd"), (3, "3rd")];
    pick(ui, cx, (prefix, "inversion"), "Inversion", &mut h.inversion, &inversions, "How many of a chord's lowest tones go up an octave");
    let octaves = [(3u8, "3"), (4, "4"), (5, "5"), (6, "6"), (7, "7")];
    pick(ui, cx, (prefix, "octave"), "Octave", &mut h.octave, &octaves, "The octave the chords are built in");
    let lengths = [(1u32, "1 bar"), (2, "2 bars"), (4, "4 bars")];
    pick(ui, cx, (prefix, "chordBars"), "Each chord", &mut h.chord_bars, &lengths, "How long a chord lasts");
    let levels = [(0.5f32, "50%"), (0.65, "65%"), (0.78, "78%"), (0.9, "90%"), (1.0, "100%")];
    pick(ui, cx, (prefix, "velocity"), "Velocity", &mut h.velocity, &levels, "How hard the notes are played");
}

/// Tools ▸ Chord progression tool: Write puts the chords into the selected channel and pattern.
fn chords(app: &mut LoopcraftApp, ui: &mut Ui) {
    let Some(mut h) = app.session.view.composer.chords.clone() else { return };
    let (note, mut open) = (target(app), true);
    let shown = tool_window("chords", "Chord progression", &mut open)
        .footer(|ui, _| {
            Text::new(note.clone()).shade(Shade::Muted).show(ui);
        })
        .buttons(buttons(("Write", "Write the chords, as one step to undo"), ("Close", "Close without writing")))
        .show(ui, |ui, _| {
            FieldGroup::new("Chord progression").show(ui, |ui, cx| harmony(ui, cx, "chords", &mut h, None));
        });
    let done = answer(shown.output.picked, shown.output.closed.is_some() || !open);
    // A progression that cannot be written keeps the window open on the reason (in the status).
    let close = match done {
        Some(true) => app.exec("tools.chordProgression", json!(h)).is_some(),
        Some(false) => true,
        None => false,
    };
    app.session.view.composer.chords = (!close).then_some(h);
}

/// The riff machine's own half: arpeggio, mirrors, levels and length.
fn riff_rows(ui: &mut Ui, cx: &mut BodyCx<'_>, p: &mut RiffParams) {
    if section(ui, "riff", "Arpeggio", Some(("dice.arp", "Throws another random order of the chord's tones"))) {
        (p.arp, p.arp_seed) = ("random".into(), composer::roll(p.arp_seed));
    }
    let patterns = [("off", "Off"), ("up", "Up"), ("down", "Down"), ("updown", "Up-down"), ("random", "Random")];
    pick_name(ui, cx, ("riff", "arp"), "Pattern", &mut p.arp, &patterns, "Chords played whole, or tone by tone in this order");
    let ranges = [(1u8, "1 octave"), (2, "2"), (3, "3"), (4, "4")];
    pick(ui, cx, ("riff", "range"), "Range", &mut p.range, &ranges, "How many octaves the arpeggio climbs through");
    let steps = [(96u32, "1/4"), (48, "1/8"), (24, "1/16"), (12, "1/32")];
    pick(ui, cx, ("riff", "step"), "Step", &mut p.step, &steps, "The time from one arpeggio note to the next");
    let gates = [(0.25f32, "25%"), (0.5, "50%"), (0.75, "75%"), (1.0, "100%")];
    pick(ui, cx, ("riff", "gate"), "Gate", &mut p.gate, &gates, "How much of its step a note sounds for");

    section(ui, "riff", "Mirror", None);
    for (key, name, on, hint) in [
        ("flipTime", "Flip in time", &mut p.flip_time, "Plays the riff backwards"),
        ("flipPitch", "Flip in pitch", &mut p.flip_pitch, "Turns the riff upside down, within the scale"),
    ] {
        let lamp = Switch::new(Bind::bound(on)).look(SwitchLook::Lamp).automation_key(format!("riff.{key}")).tooltip(hint);
        cx.labelled(ui, key, name.into(), SideLabel::new(), lamp);
    }

    if section(ui, "riff", "Levels", Some(("dice.levels", "Throws other velocities"))) {
        p.level_seed = composer::roll(p.level_seed);
        // Dice thrown at steady levels would show nothing.
        if p.humanize <= 0.0 {
            p.humanize = 0.25;
        }
    }
    let accents = [(0u32, "Off"), (2, "2nd"), (3, "3rd"), (4, "4th"), (8, "8th")];
    pick(ui, cx, ("riff", "accent"), "Accent", &mut p.accent, &accents, "Which steps of a bar are played harder");
    let strays = [(0.0f32, "Off"), (0.1, "10%"), (0.25, "25%"), (0.5, "50%")];
    pick(ui, cx, ("riff", "humanize"), "Randomise", &mut p.humanize, &strays, "How far velocities stray from note to note");

    section(ui, "riff", "Fit", None);
    let lengths = [(1u32, "1 bar"), (2, "2"), (4, "4"), (8, "8"), (16, "16")];
    pick(ui, cx, ("riff", "bars"), "Length", &mut p.bars, &lengths, "The progression goes round until the riff is this long");
}

/// Tools ▸ Riff machine: every change is written at once, into one undo step for the sitting.
fn riff(app: &mut LoopcraftApp, ui: &mut Ui) {
    let Some(shown) = app.session.view.composer.riff.clone() else { return };
    let mut p = shown.clone();
    let (note, mut open) = (target(app), true);
    let sat = tool_window("riff", "Riff machine", &mut open)
        .footer(|ui, _| {
            Text::new(note.clone()).shade(Shade::Muted).show(ui);
        })
        .buttons(buttons(("Accept", "Keep the riff: one step to undo"), ("Cancel", "Take the riff back out and close")))
        .show(ui, |ui, _| {
            Row::new().show(ui, |ui, _| {
                let RiffParams { harmony: h, seed, .. } = &mut p;
                FieldGroup::new("Progression").show(ui, |ui, cx| harmony(ui, cx, "riff", h, Some(&mut *seed)));
                FieldGroup::new("Riff").show(ui, |ui, cx| riff_rows(ui, cx, &mut p));
            });
        });
    let done = answer(sat.output.picked, sat.output.closed.is_some() || !open);
    let drag = format!("riff{}", app.session.view.composer.sitting);
    let write = |app: &mut LoopcraftApp, p: &RiffParams| {
        let mut params = json!(p);
        params["drag"] = json!(drag);
        app.exec("tools.riffMachine", params).is_some()
    };
    match done {
        Some(false) => drop(app.exec("tools.riffMachine", json!({"cancel": true, "drag": drag}))),
        // Accept writes what is shown (into the preview's step, when there is one) and closes;
        // a riff that cannot be written keeps the window open on the reason.
        Some(true) => app.session.view.composer.riff = (!write(app, &p)).then_some(p),
        None if p != shown => {
            app.session.view.composer.riff = Some(p.clone());
            write(app, &p);
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use loopcraft_engine::Session;

    use super::*;
    use crate::rig::Rig;

    fn rig() -> Rig {
        // Without the browser: what commands ask of it waits process-wide for the first browser
        // to draw, and the browser's own test must be the one to take it.
        let mut session = Session::default();
        session.view.browser = false;
        Rig::with(session, 1.0 / 60.0)
    }

    fn notes(rig: &Rig) -> usize {
        let session = &rig.app().session;
        session.project.patterns[0].notes.get(&session.project.channels[session.channel].id).map_or(0, Vec::len)
    }

    #[test]
    fn the_riff_machine_previews_each_change_and_cancel_or_accept_ends_the_sitting() {
        let mut rig = rig();
        rig.run("tools.riffMachine", json!({}));
        rig.frames(3);
        assert!(notes(&rig) == 0 && !rig.app().session.can_undo(), "opening writes nothing");

        // Each control clicked writes the riff anew, all of it one step to undo.
        rig.click("riff.bars.2");
        assert_eq!((notes(&rig), rig.app().session.view.composer.riff.as_ref().map(|p| p.bars)), (32, Some(2)));
        rig.click("riff.arp.off");
        rig.click("riff.flipPitch");
        let shown = rig.app().session.view.composer.riff.clone().unwrap();
        assert_eq!((shown.arp.as_str(), shown.flip_pitch, notes(&rig)), ("off", true, 6));
        assert_eq!(rig.app().session.history().0, ["Riff machine"]);
        // The dice change what they are for, and say so in the settings.
        rig.click("riff.dice.progression");
        rig.click("riff.dice.arp");
        rig.click("riff.dice.levels");
        let thrown = rig.app().session.view.composer.riff.clone().unwrap();
        assert_eq!((thrown.harmony.progression.as_str(), thrown.arp.as_str(), thrown.humanize), (composer::thrown(thrown.seed), "random", 0.25));
        assert!(thrown.seed != shown.seed && thrown.arp_seed != shown.arp_seed && thrown.level_seed != shown.level_seed);

        rig.click("riff.cancel");
        assert!(notes(&rig) == 0 && !rig.app().session.can_undo() && rig.app().session.view.composer.riff.is_none(), "Cancel leaves no trace");

        // Accept alone writes what the window shows.
        rig.run("tools.riffMachine", json!({}));
        rig.frames(3);
        rig.click("riff.go");
        assert_eq!((notes(&rig), rig.app().session.history().0.len(), rig.app().session.view.composer.riff.is_none()), (64, 1, true));
    }

    #[test]
    fn the_chord_tool_writes_only_when_asked_and_stays_open_on_what_it_cannot_write() {
        let mut rig = rig();
        rig.run("tools.chordProgression", json!({}));
        rig.frames(3);
        rig.click("chords.voicing.seventh");
        rig.click("chords.chordBars.2");
        assert!(notes(&rig) == 0, "nothing is written until Write");
        // A progression the engine refuses, typed into the field as a user types it.
        rig.click("chords.progression");
        rig.key("Ctrl+A");
        rig.text("1 9");
        rig.click("chords.go");
        let app = rig.app();
        assert!(notes(&rig) == 0 && app.session.view.composer.chords.is_some() && app.status.contains("progression"), "{}", app.status);
        rig.click("chords.progression");
        rig.key("Ctrl+A");
        rig.text("2 5 1");
        eprintln!(
            "DIAG the_chord_tool_writes_only_when_asked_and_stays_open_on_what_it_cannot_write: typed {:?} field {:?}",
            rig.app().session.view.composer.chords.as_ref().map(|h| h.progression.clone()),
            rig.value("chords.progression")
        );
        rig.click("chords.go");
        eprintln!(
            "DIAG the_chord_tool_writes_only_when_asked_and_stays_open_on_what_it_cannot_write: after go status {:?} chords {:?}",
            rig.app().status,
            rig.app().session.view.composer.chords.as_ref().map(|h| h.progression.clone())
        );
        assert_eq!((notes(&rig), rig.app().session.view.composer.chords.is_none(), rig.app().session.history().0), (12, true, vec!["Chord progression tool"]));
        // The Patterns menu's requests reach the playlist's selection.
        rig.run("playlist.addClip", json!({"start": 0}));
        rig.run("playlist.addClip", json!({"start": 768}));
        rig.run("pattern.selectInPlaylist", json!({}));
        rig.frames(2);
        assert_eq!(rig.app().playlist.selected, [0, 1]);
    }
}
