//! The MIDI import dialog: what File ▸ Import ▸ MIDI file…, a MIDI file opened from the browser
//! and one dropped on the window open instead of importing blindly. It edits the options in
//! `Session::view.midi_import` (so `inspect` shows them, and `view.midiImport` sets them), and
//! Import runs `file.importMidi` with them.

use craft::ui::buttons::Button;
use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::form::{Field, FieldGroup};
use craft::ui::sections::{DialogRole, FooterButton};
use egui::Ui;
use loopcraft_engine::midiio::{Dialog, Mode, Patterns, Split};
use serde_json::json;

use crate::LoopcraftApp;
use crate::export::{lamp, pick};
use crate::widgets;

/// Opens the dialog on the MIDI file at `path`: set to make a project of it when the open one is
/// untouched, to add it otherwise. A file that cannot be read says why in the hint bar.
pub fn open(app: &mut LoopcraftApp, path: &str) {
    let project = &app.session.project;
    let untouched = project.clips.is_empty() && project.patterns.iter().all(|pattern| pattern.notes.is_empty());
    app.exec("view.midiImport", json!({"path": path, "mode": if untouched { Mode::NewProject } else { Mode::AppendChannels }}));
}

/// The MIDI import tool window: a modeless dialog with the import's rows.
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui) {
    let Some(mut dialog) = app.session.view.midi_import.clone() else { return };
    let split = dialog.options.split;
    let mut open = true;
    let buttons = [FooterButton::new("Cancel", DialogRole::Cancel).key("cancel"), FooterButton::new("Import", DialogRole::Accept).key("go").stays_open(true)];
    let shown = widgets::tool_window("midiImport", "Import MIDI file", &mut open).buttons(buttons).show(ui, |ui, _| body(ui, &mut dialog));
    if !open || (shown.picked == Some(1) && import(app, &dialog)) {
        app.session.view.midi_import = None;
        return;
    }
    let resplit = (dialog.options.split != split).then(|| json!({"split": dialog.options.split}));
    app.session.view.midi_import = Some(dialog);
    // The split decides what the parts of the file are: it is read again for their names.
    if let Some(split) = resplit {
        app.exec("view.midiImport", split);
    }
}

/// Runs the import. Returns whether the dialog is done with: an import that is refused (its
/// reason is in the hint bar) keeps it open.
fn import(app: &mut LoopcraftApp, dialog: &Dialog) -> bool {
    let mut params = json!(dialog.options);
    params["path"] = json!(dialog.path);
    app.status.clear();
    // (A new project asks about unsaved work first, as File ▸ Open does.)
    app.invoke_with("file.importMidi", params);
    app.status.is_empty()
}

/// The dialog's rows; what is clicked is applied to its options.
fn body(ui: &mut Ui, dialog: &mut Dialog) {
    Text::new(dialog.summary.clone()).shade(Shade::Faint).show(ui);
    let (o, parts) = (&mut dialog.options, &dialog.parts);
    FieldGroup::new("Import options").show(ui, |ui, _| {
        let modes =
            [(Mode::NewProject, "new", "New project"), (Mode::AppendChannels, "append", "Add to project"), (Mode::IntoPattern, "pattern", "Into pattern")];
        let hint = "A project of its own, channels and clips added to this one, or notes for the selected channel in the selected pattern";
        pick(ui, "midiImport", "mode", "Import as", &mut o.mode, &modes, hint, true);
        let arranged = o.mode != Mode::IntoPattern;

        let splits = [
            (None, "auto", "Auto"),
            (Some(Split::ByTrack), "track", "By track"),
            (Some(Split::ByChannel), "channel", "By channel"),
            (Some(Split::Single), "single", "Merged"),
        ];
        let hint =
            "What becomes a channel: each track of the file, each MIDI channel, or all of it. Auto goes by track, and by channel for a file of one track";
        pick(ui, "midiImport", "split", "Channels", &mut o.split, &splits, hint, true);

        // (A count of bars that is none of these, set by a command, lights none of them.)
        let mut cut = (o.patterns, if o.patterns == Patterns::PerBars { o.bars } else { 0 });
        let cuts = [
            ((Patterns::One, 0), "one", "One"),
            ((Patterns::PerBars, 4), "4", "4 bars"),
            ((Patterns::PerBars, 8), "8", "8 bars"),
            ((Patterns::PerBars, 16), "16", "16 bars"),
            ((Patterns::ByMarkers, 0), "markers", "Markers"),
        ];
        let hint = "One pattern for the whole file, one every so many bars (stretches that repeat share a pattern), or one from each marker to the next";
        pick(ui, "midiImport", "patterns", "Patterns", &mut cut, &cuts, hint, arranged);
        (o.patterns, o.bars) = (cut.0, if cut.1 == 0 { o.bars } else { cut.1 });

        let mut tempo = arranged && o.tempo.unwrap_or(true);
        lamp(ui, "midiImport", "tempo", "Tempo", &mut tempo, "Take the file's tempo, and its tempo changes as a tempo automation clip", arranged);
        if arranged {
            o.tempo = Some(tempo);
        }

        let grids = [(0, "off", "Off"), (6, "64", "1/64"), (12, "32", "1/32"), (24, "16", "1/16"), (48, "8", "1/8")];
        pick(ui, "midiImport", "quantize", "Quantize", &mut o.quantize, &grids, "Moves the start of every note to the nearest line of this grid", true);

        // Into a pattern: the whole file, or one part of it. One button that goes round them.
        let choosing = !arranged && parts.len() > 1;
        let caption = match o.part.filter(|_| choosing).and_then(|part| Some((part, parts.get(part)?))) {
            Some((part, name)) => format!("{name} ({} of {})", part + 1, parts.len()),
            None if parts.len() == 1 => parts.first().cloned().unwrap_or_default(),
            None => format!("All {} parts", parts.len()),
        };
        Field::new("Take").id_salt("part").enabled(choosing).show(ui, |ui, _| {
            let hint = "Click for the next: every part of the file merged, or one track or channel of it";
            if Button::new(caption.clone()).automation_key("midiImport.part").description(hint).show(ui).clicked() {
                o.part = match o.part {
                    None => Some(0),
                    Some(part) => Some(part + 1).filter(|next| *next < parts.len()),
                };
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use craft::host::Picked;
    use loopcraft_engine::Session;

    use super::*;
    use crate::rig::{Rig, sandbox};

    /// A kick and a lead over two bars, with a marker at the second bar: a song written to a file.
    fn file(dir: &std::path::Path) -> String {
        let path = dir.join("tune.mid").to_str().unwrap().to_string();
        let mut s = Session::default();
        let mut run = |id: &str, params: serde_json::Value| s.execute(id, &params).unwrap();
        run("channel.add", json!({"kind": "triple-osc", "name": "Lead"}));
        for (channel, start, key) in [(0, 0, 60), (0, 96, 60), (4, 0, 60), (4, 384, 64)] {
            run("note.add", json!({"channel": channel, "start": start, "key": key, "len": 96}));
        }
        run("playlist.addClip", json!({"start": 0, "len": 768}));
        run("marker.add", json!({"tick": 384, "name": "Verse"}));
        run("file.exportMidi", json!({"path": path}));
        path
    }

    #[test]
    fn the_menu_item_opens_the_dialog_and_import_does_what_it_is_set_to() {
        let dir = sandbox("midiimport");
        std::fs::create_dir_all(&dir).unwrap();
        let path = file(&dir);
        let mut rig = Rig::with(Session::default(), 0.05);
        // Nothing is imported until Import: the item asks for the file and opens the dialog on it.
        rig.files().queue(Picked::Paths(vec![path.clone().into()]));
        rig.h.state_mut().invoke("file.importMidi");
        rig.frames(3);
        let shown = rig.app().session.view.midi_import.clone().unwrap();
        assert_eq!(
            (shown.path.as_str(), shown.options.mode, &shown.parts[..]),
            (path.as_str(), Mode::NewProject, &["Kick".to_string(), "Lead".to_string()][..])
        );
        assert!(!shown.summary.is_empty() && rig.app().session.project.channels.len() == 4 && rig.has("midiImport.go"));

        // The options are buttons; what does not apply to them is out of reach.
        rig.click("midiImport.patterns.markers");
        rig.click("midiImport.mode.append");
        // Merged, the file is one part: the dialog reads it again for that.
        rig.click("midiImport.split.single");
        assert_eq!(rig.app().session.view.midi_import.as_ref().unwrap().parts, ["tune"]);
        rig.click("midiImport.split.track");
        rig.click("midiImport.mode.pattern");
        rig.click("midiImport.patterns.one");
        assert_eq!(rig.app().session.view.midi_import.as_ref().unwrap().options.patterns, Patterns::ByMarkers, "patterns do not apply to notes for a pattern");
        rig.click("midiImport.part");
        rig.click("midiImport.part");
        assert_eq!(rig.app().session.view.midi_import.as_ref().unwrap().options.part, Some(1));

        // Import: the second part's notes land in the selected channel, and the dialog is gone.
        rig.click("midiImport.go");
        let session = &rig.app().session;
        let notes = &session.project.patterns[0].notes[&session.project.channels[session.channel].id];
        assert_eq!((notes.iter().map(|n| (n.start, n.key)).collect::<Vec<_>>(), session.view.midi_import.is_none()), (vec![(0, 60), (384, 64)], true));

        // Added to the project by markers: two channels, a pattern and a clip from each marker on.
        crate::payload::open_file(rig.h.state_mut(), &path, "midi");
        rig.frames(3);
        assert_eq!(rig.app().session.view.midi_import.as_ref().unwrap().options.mode, Mode::AppendChannels, "the project has notes now");
        rig.click("midiImport.patterns.markers");
        rig.click("midiImport.go");
        let session = &rig.app().session;
        assert_eq!(
            (session.project.channels.len(), session.project.patterns.len(), session.project.clips.len(), session.view.midi_import.is_none()),
            (6, 3, 2, true)
        );
        assert_eq!(session.project.markers.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["Verse"]);

        // As a new project it replaces unsaved work only after asking; Cancel closes without a trace.
        crate::payload::open_file(rig.h.state_mut(), &path, "midi");
        rig.frames(3);
        rig.click("midiImport.mode.new");
        rig.click("midiImport.go");
        assert!(rig.has("confirm.dontSave") && rig.app().session.project.channels.len() == 6);
        rig.click("confirm.dontSave");
        let session = &rig.app().session;
        assert_eq!((session.project.channels.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), session.song_mode), (vec!["Kick", "Lead"], true));
        crate::payload::open_file(rig.h.state_mut(), &path, "midi");
        rig.frames(3);
        rig.click("midiImport.cancel");
        assert!(rig.app().session.view.midi_import.is_none() && !rig.has("midiImport.go") && rig.app().session.project.channels.len() == 2);

        // A file that is no MIDI file opens nothing and says why.
        std::fs::write(dir.join("not.mid"), b"nothing of the kind").unwrap();
        crate::payload::open_file(rig.h.state_mut(), dir.join("not.mid").to_str().unwrap(), "midi");
        assert!(rig.app().session.view.midi_import.is_none() && rig.app().status.contains("not a Standard MIDI File"), "{}", rig.app().status);

        // In the browser, a click on the file says in the hint bar what it holds.
        let folder = dir.to_string_lossy().into_owned();
        rig.run("browser.addFolder", json!({"path": folder}));
        rig.h.state_mut().browser.tab = crate::browser::Tab::Files;
        rig.frames(3);
        let row = |rig: &Rig, tail: &str| rig.keys("browser.").into_iter().find(|key| key.ends_with(tail)).unwrap_or_else(|| panic!("no row '…{tail}'"));
        rig.click(&row(&rig, &format!("browser.dir.{folder}")));
        rig.click(&row(&rig, "tune.mid"));
        let summary = rig.run("file.midiInfo", json!({"path": path}))["summary"].as_str().unwrap_or_default().to_string();
        assert_eq!(rig.app().hint(&rig.h.ctx), summary);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_midi_file_dragged_out_of_the_browser_lands_where_it_is_let_go() {
        let dir = sandbox("mididrop");
        std::fs::create_dir_all(&dir).unwrap();
        let path = file(&dir);
        let mut app = LoopcraftApp::new(Session::default());
        app.exec("transport.tempo", json!({"bpm": 99}));
        let dragged = crate::DragPayload::File(path.clone(), "midi".into());
        let drop = |app: &mut LoopcraftApp, offer: Option<(&'static str, serde_json::Value)>| offer.and_then(|(command, params)| app.exec(command, params));

        // On the rack: a channel for each track, after the ones that are there; the project keeps its tempo.
        drop(&mut app, dragged.on_rack(None, 1)).unwrap();
        let project = app.session.project.clone();
        assert_eq!((project.channels.iter().skip(4).map(|c| c.name.as_str()).collect::<Vec<_>>(), project.tempo), (vec!["Kick", "Lead"], 99.0));
        assert_eq!(project.clips.iter().map(|c| (c.track, c.start)).collect::<Vec<_>>(), [(0, 0)]);
        // On the playlist: the same, with the clip on the track and the tick under the pointer.
        drop(&mut app, dragged.on_playlist(7, 768)).unwrap();
        let project = app.session.project.clone();
        assert_eq!((project.channels.len(), project.clips.iter().map(|c| (c.track, c.start)).collect::<Vec<_>>()), (8, vec![(0, 0), (7, 768)]));
        assert_eq!(project.markers.iter().map(|m| m.tick).collect::<Vec<_>>(), [384, 1152]);

        // On the piano roll: a file of several tracks asks which, set to this channel's pattern…
        drop(&mut app, dragged.on_piano(2)).unwrap();
        let shown = app.session.view.midi_import.take().unwrap();
        assert_eq!((shown.options.mode, shown.options.channel, shown.parts.len(), app.session.project.channels.len()), (Mode::IntoPattern, Some(2), 2, 8));
        // …and one of a single track goes straight in.
        let alone = dir.join("alone.mid").to_str().unwrap().to_string();
        let mut one = Session::default();
        for start in [0, 96] {
            one.execute("note.add", &json!({"channel": 0, "start": start, "key": 60})).unwrap();
        }
        one.execute("file.exportMidi", &json!({"path": alone, "what": "pattern"})).unwrap();
        drop(&mut app, crate::DragPayload::File(alone, "midi".into()).on_piano(2)).unwrap();
        let (project, pattern) = (&app.session.project, app.session.pattern);
        assert_eq!((project.patterns[pattern].notes[&project.channels[2].id].len(), app.session.view.midi_import.is_none()), (2, true));

        // Anything else is nothing to the piano roll, and as it was to the rack and the playlist.
        let audio = crate::DragPayload::File("a.wav".into(), "audio".into());
        assert!(audio.on_piano(0).is_none() && crate::DragPayload::Pattern(0).on_piano(0).is_none());
        assert_eq!((audio.on_rack(None, 0).map(|offer| offer.0), audio.on_playlist(0, 0).map(|offer| offer.0)), (Some("channel.add"), Some("record.import")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
