//! The export dialog: what File ▸ Export's WAV, FLAC, MP3, MIDI and stems items open instead of
//! rendering at once. It edits the [`RenderOptions`] in `Session::view.export` (so `inspect` shows
//! them), and Export asks the host where to write and then starts `file.export` with them in the
//! background: the dialog closes, and the render strip (`jobs.rs`) shows the export from there.

use std::path::PathBuf;

use craft::theme::variant::Tone;
use craft::ui::choice::{Segmented, SegmentedLook, Switch, SwitchLook};
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::form::{Field, FieldGroup};
use craft::ui::sections::{DialogRole, FooterButton};
use egui::Ui;
use loopcraft_engine::package::{Format, Range, RenderOptions, Split, Tail};
use serde_json::json;

use crate::dialogs::Then;
use crate::widgets;
use crate::{FileDialog, LoopcraftApp};

/// Opens the dialog on the format of export command `id`, keeping what is already set when it
/// is open. Returns whether `id` was such a command.
pub fn open(app: &mut LoopcraftApp, id: &str) -> bool {
    let (format, split) = match id {
        "file.export" => (Format::Wav, Split::Single),
        "file.exportFlac" => (Format::Flac, Split::Single),
        "file.exportMp3" => (Format::Mp3, Split::Single),
        "file.exportOgg" => (Format::Ogg, Split::Single),
        "file.exportMidi" => (Format::Midi, Split::Single),
        "file.exportStems" => (Format::Wav, Split::Channels),
        _ => return false,
    };
    let session = &mut app.session;
    // Dither is the right default for a person; commands keep it off so their output never changes.
    let mode = if session.project.clips.is_empty() { Range::Pattern } else { Range::Song };
    let options = session.view.export.unwrap_or(RenderOptions { mode, dither: true, ..RenderOptions::default() });
    session.view.export = Some(RenderOptions { format, split, ..options });
    true
}

/// What the export dialog's Export finishes with once the host has answered where to write.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pending {
    /// The file dialog that was asked.
    pub(crate) dialog: FileDialog,
    /// The options as they were when Export was clicked.
    pub(crate) options: RenderOptions,
}

/// The file dialog an export of `options` asks: one file in the format's own kind, else a folder.
fn dialog_of(options: &RenderOptions) -> FileDialog {
    match (options.format, options.split) {
        (Format::Midi, _) => FileDialog::ExportMidi,
        (Format::Wav, Split::Single) => FileDialog::ExportWav,
        (Format::Flac, Split::Single) => FileDialog::ExportFlac,
        (Format::Mp3, Split::Single) => FileDialog::ExportMp3,
        (Format::Ogg, Split::Single) => FileDialog::ExportOgg,
        _ => FileDialog::ExportFolder,
    }
}

/// Completes the suffix of the picked `path` and runs `file.export` with `background: true`. A started
/// export closes the dialog; a refused one (its reason is in the hint bar) leaves it open.
pub(crate) fn finish(app: &mut LoopcraftApp, pending: Pending, mut path: PathBuf) {
    // A name typed without an extension gets the format's, as a saved project gets its own: not
    // every host's file dialog adds it.
    if pending.dialog != FileDialog::ExportFolder && path.extension().is_none() {
        path.set_extension(match pending.options.format {
            Format::Wav => "wav",
            Format::Flac => "flac",
            Format::Mp3 => "mp3",
            Format::Ogg => "ogg",
            Format::Midi => "mid",
        });
    }
    let mut params = json!(pending.options);
    params["path"] = json!(path.to_string_lossy());
    // (A MIDI file is written at once: there is nothing to render.)
    params["background"] = json!(true);
    if app.exec("file.export", params).is_some() {
        app.session.view.export = None;
    }
}

/// The export tool window: a modeless dialog with the format's rows.
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui) {
    let Some(mut options) = app.session.view.export else { return };
    let estimate = estimate(app, &options);
    let mut open = true;
    let buttons = [
        FooterButton::new("Cancel", DialogRole::Cancel).key("cancel"),
        FooterButton::new("Export…", DialogRole::Accept).key("go").enabled(estimate.is_ok()).stays_open(true),
    ];
    let shown = widgets::tool_window("export", "Export", &mut open).buttons(buttons).show(ui, |ui, _| body(ui, &mut options, &estimate));
    if !open {
        app.session.view.export = None;
        return;
    }
    app.session.view.export = Some(options);
    if shown.picked == Some(1) {
        let dialog = dialog_of(&options);
        app.pick(dialog, Then::Export(Pending { dialog, options }));
    }
}

/// One row of choices: a caption and a segmented row of buttons with the current one lit, each button keyed
/// `<prefix>.<key>.<id>`. A row that does not apply keeps its value and is out of reach.
pub(crate) fn pick<T>(ui: &mut Ui, prefix: &str, key: &str, caption: &str, value: &mut T, choices: &[(T, &str, &str)], hint: &str, applies: bool)
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    let entries: Vec<Entry<T>> =
        choices.iter().map(|(choice, id, name)| Entry::new(choice.clone(), name.to_string()).full_key(format!("{prefix}.{key}.{id}"))).collect();
    Field::new(caption.to_string()).id_salt(key).enabled(applies).show(ui, |ui, _| {
        Segmented::new(caption.to_string(), Bind::bound(&mut *value), &entries).look(SegmentedLook::Buttons).description(hint.to_string()).show(ui);
    });
}

/// One on/off row: a caption and a lamp keyed `<prefix>.<key>`.
pub(crate) fn lamp(ui: &mut Ui, prefix: &str, key: &str, caption: &str, value: &mut bool, hint: &str, applies: bool) {
    Field::new(caption.to_string()).id_salt(key).enabled(applies).show(ui, |ui, _| {
        Switch::new(Bind::bound(&mut *value))
            .look(SwitchLook::Lamp)
            .label(caption.to_string())
            .automation_key(format!("{prefix}.{key}"))
            .description(hint.to_string())
            .show(ui);
    });
}

/// How long and how large the export will be, or why there is nothing to export.
fn estimate(app: &LoopcraftApp, o: &RenderOptions) -> Result<String, &'static str> {
    let seconds = o.seconds(&app.session).map_err(|_| "No loop region is set: mark one in the playlist first")?;
    if seconds <= 0.0 {
        return Err("Nothing to export yet: the playlist is empty");
    }
    let length = format!("Length {}:{:04.1}", (seconds / 60.0) as u32, seconds % 60.0);
    if o.format == Format::Midi {
        return Ok(length);
    }
    let rings = o.tail_mode == Tail::Leave && o.tail > 0.0;
    // An MP3 or Ogg Vorbis file is its bitrate (kilobits, so 125 bytes, a second); the others two channels of samples.
    let rate =
        if matches!(o.format, Format::Mp3 | Format::Ogg) { f64::from(o.bitrate) * 125.0 } else { f64::from(o.sample_rate) * 2.0 * f64::from(o.bits / 8) };
    let megabytes = (seconds + if rings { f64::from(o.tail) } else { 0.0 }) * rate / 1e6;
    // A tail ends when it is silent, and lossless packing depends on the music: both only shrink the file.
    Ok(format!(
        "{length}{}, {}{megabytes:.1} MB{}",
        if rings { format!(" + up to {} s tail", o.tail) } else { String::new() },
        if rings || o.format == Format::Flac { "up to " } else { "" },
        if o.split == Split::Single { "" } else { " per file" },
    ))
}

/// The dialog's rows; what is clicked is applied to `o`.
fn body(ui: &mut Ui, o: &mut RenderOptions, estimate: &Result<String, &'static str>) {
    FieldGroup::new("Export options").show(ui, |ui, _| {
        let formats = [
            (Format::Wav, "wav", "WAV"),
            (Format::Flac, "flac", "FLAC"),
            (Format::Mp3, "mp3", "MP3"),
            (Format::Ogg, "ogg", "OGG"),
            (Format::Midi, "midi", "MIDI"),
        ];
        let hint = "WAV and FLAC hold the sound exactly, MP3 and OGG a small copy of it, a MIDI file the notes";
        pick(ui, "export", "format", "Format", &mut o.format, &formats, hint, true);
        let (audio, mp3) = (o.format != Format::Midi, o.format == Format::Mp3);
        let lossy = mp3 || o.format == Format::Ogg;
        // What the format cannot hold falls back to what it can.
        if o.format == Format::Flac && o.bits == 32 {
            o.bits = 24;
        }
        if mp3 && o.sample_rate > 48000 {
            o.sample_rate = 48000;
        }
        if !audio && o.mode == Range::Loop {
            o.mode = Range::Song;
        }
        let ranges = [(Range::Song, "song", "Full song"), (Range::Pattern, "pattern", "Pattern"), (Range::Loop, "loop", "Loop region")];
        let ranges = ranges.get(..if audio { 3 } else { 2 }).unwrap_or_default();
        pick(ui, "export", "mode", "Range", &mut o.mode, ranges, "The whole playlist, the selected pattern or the loop region", true);

        let splits = [(Split::Single, "single", "One file"), (Split::Tracks, "tracks", "Mixer tracks"), (Split::Channels, "channels", "Channels")];
        let hint = "The mix in one file, or a folder with a file per mixer track or channel";
        pick(ui, "export", "split", "Files", &mut o.split, &splits, hint, audio);
        let rates = [(44100, "44100", "44.1 kHz"), (48000, "48000", "48 kHz"), (88200, "88200", "88.2 kHz"), (96000, "96000", "96 kHz")];
        let rates = rates.get(..if mp3 { 2 } else { 4 }).unwrap_or_default();
        pick(ui, "export", "rate", "Sample rate", &mut o.sample_rate, rates, "44.1 kHz is the standard for music, 48 kHz for video", audio);
        // A lossy file has a bitrate where the others have a depth.
        if lossy {
            let bitrates =
                [(128, "128", "128 kbit/s"), (160, "160", "160 kbit/s"), (192, "192", "192 kbit/s"), (256, "256", "256 kbit/s"), (320, "320", "320 kbit/s")];
            pick(ui, "export", "bitrate", "Bitrate", &mut o.bitrate, &bitrates, "More bits a second keep more of the sound in a larger file", audio);
        } else {
            let depths = [(16, "16", "16 bit"), (24, "24", "24 bit"), (32, "32", "32 bit float")];
            let depths = depths.get(..if o.format == Format::Flac { 2 } else { 3 }).unwrap_or_default();
            pick(ui, "export", "bits", "Bit depth", &mut o.bits, depths, "16 bit for release; 24 bit or float to work on further", audio);
        }
        // Dither is for 16 bits only: at other depths its light is out, and the choice kept.
        let dithers = audio && !lossy && o.bits == 16;
        let mut dither = o.dither && dithers;
        lamp(ui, "export", "dither", "Dither", &mut dither, "A trace of noise that hides the rounding to 16 bits", dithers);
        if dithers {
            o.dither = dither;
        }
        let tails = [(Tail::Cut, "cut", "Cut at the end"), (Tail::Leave, "leave", "Ring out"), (Tail::Wrap, "wrap", "Wrap to the start")];
        pick(ui, "export", "tail", "Tail", &mut o.tail_mode, &tails, "Sound past the end: cut off, left to ring, or mixed into the start", audio);
        let lengths = [(1.0, "1", "1 s"), (2.0, "2", "2 s"), (4.0, "4", "4 s"), (8.0, "8", "8 s"), (16.0, "16", "16 s")];
        let hint = "The tail ends at silence, or after this long";
        pick(ui, "export", "tailSecs", "Longest tail", &mut o.tail, &lengths, hint, audio && o.tail_mode != Tail::Cut);
        let peaks = [(None, "off", "Off"), (Some(0.0), "0", "0 dB"), (Some(-0.3), "0.3", "-0.3 dB"), (Some(-1.0), "1", "-1 dB"), (Some(-3.0), "3", "-3 dB")];
        pick(ui, "export", "normalize", "Normalise", &mut o.normalize, &peaks, "Brings the loudest peak of each file to this level", audio);
        lamp(ui, "export", "masterFx", "Master effects", &mut o.master_fx, "Off exports without the effects on the master track", audio);
    });
    match estimate {
        Ok(text) => Text::new(text.clone()).shade(Shade::Faint).show(ui),
        Err(why) => Text::new(*why).tone(Tone::Bad).show(ui),
    };
}

#[cfg(test)]
mod tests {
    use craft::host::{PickKind, Picked};
    use loopcraft_engine::Session;

    use super::*;
    use crate::rig::{Rig, sandbox};

    #[test]
    fn export_items_open_the_dialog_and_export_asks_for_the_path_then_runs_the_command() {
        let dir = sandbox("export");
        std::fs::create_dir_all(&dir).unwrap();
        let mut rig = Rig::with(Session::default(), 0.05);
        rig.run("channel.step", json!({"channel": 0, "step": 0}));
        // An export is carried on by the session here, not on a worker.
        rig.h.state_mut().session.jobs.sliced = true;

        // Nothing is asked and nothing rendered until Export: the items only open the dialog.
        rig.h.state_mut().invoke("file.exportFlac");
        rig.frames(3);
        let opened = rig.app().session.view.export.unwrap();
        assert_eq!((opened.format, opened.split, opened.mode, opened.dither), (Format::Flac, Split::Single, Range::Pattern, true));
        rig.h.state_mut().session.view.export = Some(RenderOptions { sample_rate: 8000, tail_mode: Tail::Cut, ..opened });
        rig.h.state_mut().invoke("file.exportStems");
        rig.frames(3);
        let options = rig.app().session.view.export.unwrap();
        assert_eq!((options.format, options.split, options.sample_rate), (Format::Wav, Split::Channels, 8000), "another item keeps what was set");
        assert!(rig.files().requests().is_empty() && !open(rig.h.state_mut(), "file.exportZip"));
        assert!(estimate(rig.app(), &options).is_ok());
        assert!(estimate(rig.app(), &RenderOptions { mode: Range::Loop, ..options }).is_err());
        let mp3 = RenderOptions { format: Format::Mp3, split: Split::Single, sample_rate: 44100, bitrate: 320, ..options };
        assert_ne!(estimate(rig.app(), &mp3).unwrap(), estimate(rig.app(), &RenderOptions { bitrate: 128, ..mp3 }).unwrap());

        // A cancelled file dialog leaves the dialog as it was.
        rig.click("export.go");
        rig.frames(3);
        let asked = rig.files().requests();
        assert!(asked.len() == 1 && matches!(asked[0].kind, PickKind::Folder));
        assert!(rig.app().session.view.export.is_some());

        // An export that is refused leaves it too, with the reason.
        let stems = dir.join("stems");
        let refused = Pending { dialog: FileDialog::ExportFolder, options: RenderOptions { mode: Range::Loop, ..options } };
        finish(rig.h.state_mut(), refused, stems.clone());
        assert!(rig.app().status.contains("loop region") && rig.app().session.view.export.is_some() && !stems.exists());

        // A started export renders in the background, and closes the dialog.
        rig.files().queue(Picked::Paths(vec![stems.clone()]));
        rig.click("export.go");
        rig.frames(3);
        eprintln!(
            "DIAG export_items_open_the_dialog_and_export_asks_for_the_path_then_runs_the_command: busy {}, stems exists {}, status {:?}, dialog open {}",
            rig.app().session.jobs.busy(),
            stems.exists(),
            rig.app().status,
            rig.app().session.view.export.is_some()
        );
        assert!(rig.app().session.jobs.busy() && !stems.exists(), "started, not yet made");
        while rig.app().session.jobs.busy() {
            rig.h.state_mut().session.poll_jobs();
        }
        assert!(stems.join("01 Kick.wav").is_file());
        assert!(rig.app().session.view.export.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
