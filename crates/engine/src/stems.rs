//! Stem separation (Tools ▸ Stem separation): a fully mixed audio clip split into its stems,
//! drums, bass, the other instruments and vocals (with guitar and piano too in the six-stem
//! [`Layout`]), each written as a WAV file and placed on a new playlist track of its own under
//! the clip, where the clip is: the stems played together sound as the clip did.
//!
//! The splitting is a [`Separator`]'s, a backend the host installs in [`Session::separator`].
//! None comes with LoopCraft yet (which model, and under which licence, is still to be decided):
//! until one is installed `tools.stems` says so and changes nothing.
//!
//! A separation runs as a job, as an export does: with `"background": true` it answers at once,
//! shows its progress in `job.list` and `inspect`, and can be cancelled (`job.cancel`). Nothing is
//! written and the project is left alone until the stems are all there; then the files, tracks,
//! channels and clips come in one undo step.

use std::path::Path;
use std::sync::Arc;

use loopcraft_dsp::AudioBuffer;
use loopcraft_project::{Channel, Clip, ClipSource, MAX_TRACKS};
use serde_json::{Map, Value, json};

use crate::arrange::clip_at;
use crate::bounce::{safe_name, sub};
use crate::commands::{Command, cmd, rack_full, room_in_rack};
use crate::jobs::{self, Job, Output, Progress, Stage};
use crate::{Error, Result, Session};

pub const COMMANDS: &[Command] = &[cmd(
    "tools.stems",
    "Stem separation",
    "Tools/Stem separation",
    "",
    "clip (an audio clip's index), stems? (4|6: drums, bass, instruments and vocals, and with 6 guitar and piano too; 4), background? (true answers at once with {job}: see job.list)",
    separate,
)];

/// The stems a mix is split into, in the order a [`Separator`] hands them back.
#[derive(Debug, PartialEq, Eq)]
pub struct Layout {
    pub stems: &'static [&'static str],
}

/// The layouts `tools.stems` offers: four stems, the first and the default, and six.
pub const LAYOUTS: &[Layout] =
    &[Layout { stems: &["Drums", "Bass", "Instruments", "Vocals"] }, Layout { stems: &["Drums", "Bass", "Guitar", "Piano", "Instruments", "Vocals"] }];

/// A stem separation backend: a model that splits a mix into the stems of a [`Layout`].
pub trait Separator: Send + Sync {
    /// Whether it can split a mix into the stems of `layout`.
    fn supports(&self, layout: &Layout) -> bool;

    /// Starts splitting `mix` into the stems of `layout`.
    fn start(&self, mix: Arc<AudioBuffer>, layout: &'static Layout) -> Result<Box<dyn Separation>>;
}

/// One mix being split, advanced a piece at a time so that it can run as a job.
pub trait Separation: Send {
    /// Works through at most some `frames` of the mix (`usize::MAX`: the rest of it). `Some` when
    /// it is done: one buffer per stem of the layout, in its order, each as long as the mix and
    /// at its rate.
    fn step(&mut self, frames: usize) -> Result<Option<Vec<AudioBuffer>>>;

    /// Frames of the mix worked through, of all of them.
    fn progress(&self) -> (usize, usize);
}

/// A separation as a job: hands back the stems, held to the mix's shape.
struct StemJob {
    separation: Box<dyn Separation>,
    /// (stems, sample rate, frames) of what the stems must be.
    shape: (usize, u32, usize),
}

impl StemJob {
    /// The stems as the project takes them: as many as the layout has, at the mix's rate and as
    /// long as it, never NaN and never louder than full scale (what plays is what the file holds).
    fn check(&self, mut stems: Vec<AudioBuffer>) -> Result<Vec<AudioBuffer>> {
        let (count, rate, frames) = self.shape;
        if stems.len() != count {
            return Err(Error::Io(format!("the separation made {} stems, not the {count} asked for", stems.len())));
        }
        for stem in &mut stems {
            if stem.sample_rate != rate || stem.channels.is_empty() {
                return Err(Error::Io(format!(
                    "the separation made a stem at {} Hz in {} channels of a mix at {rate} Hz",
                    stem.sample_rate,
                    stem.channels.len()
                )));
            }
            for channel in &mut stem.channels {
                channel.resize(frames, 0.0);
                for x in channel.iter_mut() {
                    *x = if x.is_finite() { x.clamp(-1.0, 1.0) } else { 0.0 };
                }
            }
        }
        Ok(stems)
    }
}

impl Job for StemJob {
    fn step(&mut self, frames: usize) -> Result<Option<Output>> {
        let Some(stems) = self.separation.step(frames)? else { return Ok(None) };
        Ok(Some(Output { stems: self.check(stems)?, ..Output::default() }))
    }

    fn progress(&self) -> Progress {
        let (done, total) = self.separation.progress();
        Progress { done, total, stage: Stage::Separating }
    }
}

fn layout(p: &Value) -> Result<&'static Layout> {
    match p.get("stems").filter(|v| !v.is_null()) {
        None => Ok(&LAYOUTS[0]),
        Some(v) => {
            LAYOUTS.iter().find(|layout| v.as_u64() == Some(layout.stems.len() as u64)).ok_or_else(|| Error::BadParam(format!("'stems' is 4 or 6, not {v}")))
        }
    }
}

fn installed(s: &Session, layout: &Layout) -> Result<Arc<dyn Separator>> {
    let separator = s.separator.clone().ok_or_else(|| Error::NotFound("a stem separation model: none is installed yet".into()))?;
    if !separator.supports(layout) {
        return Err(Error::BadParam(format!("the installed stem separation model does not make {} stems", layout.stems.len())));
    }
    Ok(separator)
}

/// Refuses stems the playlist or the rack has no room for, before anything is made.
fn room(s: &Session, layout: &Layout) -> Result<()> {
    let count = layout.stems.len();
    if s.project.tracks.len().saturating_add(count) > MAX_TRACKS {
        return Err(Error::BadParam(format!("the playlist has no room for {count} more tracks: it holds {MAX_TRACKS} at most")));
    }
    room_in_rack(s, count)
}

/// The audio clip `p` names, and the sample it plays.
fn source(s: &Session, p: &Value, layout: &Layout) -> Result<(Clip, String)> {
    installed(s, layout)?;
    let (i, clip) = clip_at(s, p)?;
    let ClipSource::Audio { channel } = clip.source else { return Err(Error::BadParam(format!("clip {i} is not an audio clip"))) };
    let sample = s.project.channels.iter().find(|c| c.id == channel).map(|c| c.plugin.sample.clone()).unwrap_or_default();
    if s.clip_audio(&clip).is_none() {
        return Err(Error::BadParam(format!("clip {i} has no audio loaded to separate")));
    }
    room(s, layout)?;
    Ok((clip, sample))
}

/// The clip and sample a separation in the background was started on, as it hands its stems back.
fn expected(p: &Value) -> Result<(Clip, String)> {
    let clip = p.get("expect").cloned().ok_or_else(|| Error::BadParam("'expect' (the clip the separation was started on) is required".into()))?;
    let clip = serde_json::from_value(clip).map_err(|e| Error::BadParam(format!("'expect': {e}")))?;
    let sample = p.get("sample").and_then(Value::as_str).ok_or_else(|| Error::BadParam("'sample' (the separated sample's path) is required".into()))?;
    Ok((clip, sample.to_string()))
}

/// Splits an audio clip's sample into stems, on a job, and places them ([`place`]).
fn separate(s: &mut Session, p: &Value) -> Result<Value> {
    let layout = layout(p)?;
    let (clip, sample) = if p.get("job").is_some() { expected(p)? } else { source(s, p, layout)? };
    // What the background run hands back here, to check the clip by when the stems are there.
    let mut asked = p.as_object().cloned().unwrap_or_else(Map::new);
    asked.insert("expect".into(), json!(clip));
    asked.insert("sample".into(), json!(sample));
    let label = format!("Separate {} stems", layout.stems.len());
    let made = jobs::run(s, &Value::Object(asked), label, Some("tools.stems"), |s| {
        let separator = installed(s, layout)?;
        let mix = s.sample(&sample).cloned().ok_or_else(|| Error::Io(format!("{sample}: the sample is not loaded")))?;
        let shape = (layout.stems.len(), mix.sample_rate, mix.frames());
        Ok(StemJob { separation: separator.start(mix, layout)?, shape })
    })?;
    if made.stems.is_empty() {
        return Ok(made.value);
    }
    place(s, layout, &clip, &sample, made.stems)
}

/// Writes each stem as a WAV file in the recordings folder, named after `base` and the stem.
/// One that cannot be written takes those written before it along.
fn write(s: &Session, base: &str, layout: &Layout, stems: &[AudioBuffer]) -> Result<Vec<String>> {
    let mut files = Vec::new();
    for (stem, audio) in layout.stems.iter().zip(stems) {
        match s.keep_wav(audio, |n| if n == 1 { format!("{base} {stem}.wav") } else { format!("{base} {stem} {n}.wav") }) {
            Ok(path) => files.push(path),
            Err(e) => {
                forget(&files);
                return Err(e);
            }
        }
    }
    Ok(files)
}

fn forget(files: &[String]) {
    for file in files {
        let _ = std::fs::remove_file(file);
    }
}

/// Places the stems of `clip`'s `sample`: each written as a file, played by a copy of the clip's
/// channel (its settings, routing and the part of the sample it plays the same) and put as a
/// copy of the clip on a new track of its own, the stems' tracks in the layout's order right
/// under the clip's. Were the clip or its channel changed while the stems were made, the files
/// are kept and the playlist is left as it is.
fn place(s: &mut Session, layout: &Layout, clip: &Clip, sample: &str, stems: Vec<AudioBuffer>) -> Result<Value> {
    let channel = match clip.source {
        ClipSource::Audio { channel } => s.project.channels.iter().find(|c| c.id == channel && c.plugin.sample == sample).cloned(),
        _ => None,
    };
    let file_name = Path::new(sample).file_stem().and_then(|n| n.to_str()).unwrap_or("Audio");
    let base = safe_name(channel.as_ref().map_or(file_name, |c| c.name.as_str()));
    let Some(channel) = channel.filter(|_| s.project.clips.contains(clip)) else {
        let files = write(s, &base, layout, &stems)?;
        let warning = "The clip changed while it was separated: the playlist is left as it is, and the stems are kept as files";
        return Ok(json!({"files": files, "tracks": [], "warning": warning}));
    };
    room(s, layout)?;
    let files = write(s, &base, layout, &stems)?;
    let placed = add(s, layout, clip, &channel, &files, stems);
    if placed.is_err() {
        forget(&files);
    }
    placed
}

fn add(s: &mut Session, layout: &Layout, clip: &Clip, channel: &Channel, files: &[String], stems: Vec<AudioBuffer>) -> Result<Value> {
    let (mut tracks, mut channels, mut clips) = (Vec::new(), Vec::new(), Vec::new());
    for (k, ((stem, path), audio)) in layout.stems.iter().zip(files).zip(stems).enumerate() {
        s.add_sample(path, audio);
        let track = clip.track.saturating_add(1 + k);
        sub(s, "playlist.insertTrack", &json!({"track": track}))?;
        let project = s.edit();
        if let Some(made) = project.tracks.get_mut(track) {
            made.name = (*stem).to_string();
        }
        let mut copy = Channel { name: format!("{} {stem}", channel.name).chars().take(64).collect(), ..channel.clone() };
        copy.plugin.sample.clone_from(path);
        let at = project.add_channel(copy).ok_or_else(rack_full)?;
        let id = project.channels.get(at).map_or(0, |c| c.id);
        let mut audio = clip.audio;
        audio.frozen = 0;
        project.clips.push(Clip { track, source: ClipSource::Audio { channel: id }, group: 0, audio, ..clip.clone() });
        clips.push(project.clips.len() - 1);
        channels.push(at);
        tracks.push(track);
    }
    Ok(json!({"stems": layout.stems, "files": files, "tracks": tracks, "channels": channels, "clips": clips}))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use loopcraft_audio::{PlayMode, render_offline};

    use super::*;

    /// A stand-in for a model: a chain of crossovers. Each stem but the last is the band between
    /// two cutoffs, the last everything above the highest, so the stems add up to the mix. One
    /// that `breaks` hands back a stem too few.
    struct Crossover {
        breaks: bool,
    }

    /// One-pole low-pass coefficients for the cutoffs between the stems, lowest first.
    fn cutoffs(count: usize, rate: u32) -> Vec<f32> {
        (1..count).map(|k| 1.0 - (-2.0 * std::f32::consts::PI * 80.0 * 4f32.powi(k as i32 - 1) / rate as f32).exp()).collect()
    }

    struct Split {
        mix: Arc<AudioBuffer>,
        at: usize,
        coefficients: Vec<f32>,
        /// Each channel's low-pass at each cutoff.
        lows: Vec<Vec<f32>>,
        stems: Vec<AudioBuffer>,
        breaks: bool,
    }

    impl Separator for Crossover {
        fn supports(&self, _: &Layout) -> bool {
            true
        }

        fn start(&self, mix: Arc<AudioBuffer>, layout: &'static Layout) -> Result<Box<dyn Separation>> {
            let count = layout.stems.len();
            let coefficients = cutoffs(count, mix.sample_rate);
            let empty = AudioBuffer { sample_rate: mix.sample_rate, channels: vec![Vec::new(); mix.channels.len()] };
            let lows = vec![vec![0.0; count - 1]; mix.channels.len()];
            Ok(Box::new(Split { mix, at: 0, coefficients, lows, stems: vec![empty; count], breaks: self.breaks }))
        }
    }

    impl Separation for Split {
        fn step(&mut self, frames: usize) -> Result<Option<Vec<AudioBuffer>>> {
            let end = self.at.saturating_add(frames).min(self.mix.frames());
            for (c, input) in self.mix.channels.iter().enumerate() {
                for &x in &input[self.at..end] {
                    let lows = &mut self.lows[c];
                    for (low, a) in lows.iter_mut().zip(&self.coefficients) {
                        *low += a * (x - *low);
                    }
                    let mut below = 0.0;
                    for (k, stem) in self.stems.iter_mut().enumerate() {
                        let low = lows.get(k).copied().unwrap_or(x);
                        stem.channels[c].push(low - below);
                        below = low;
                    }
                }
            }
            self.at = end;
            if self.at < self.mix.frames() {
                return Ok(None);
            }
            let mut stems = std::mem::take(&mut self.stems);
            if self.breaks {
                stems.pop();
            }
            Ok(Some(stems))
        }

        fn progress(&self) -> (usize, usize) {
            (self.at, self.mix.frames())
        }
    }

    const RATE: u32 = 48000;

    /// A second of four tones far apart, a stereo mix of known signals.
    fn mix() -> AudioBuffer {
        let tone = |hz: f32, i: usize| (2.0 * std::f32::consts::PI * hz * i as f32 / RATE as f32).sin() * 0.2;
        let channel = |shift: usize| (0..RATE as usize).map(|i| [50.0, 300.0, 1800.0, 9000.0].iter().map(|hz| tone(*hz, i + shift)).sum()).collect();
        AudioBuffer { sample_rate: RATE, channels: vec![channel(0), channel(7)] }
    }

    /// A session "saved" in a folder of its own, with the crossover installed, a pattern clip on
    /// track 0, the mix as an audio clip on track 1 at the second beat and a clip on track 2.
    /// Jobs are driven by `poll_jobs` alone. The audio clip's index too.
    fn session(name: &str) -> (Session, PathBuf, usize) {
        let dir = std::env::temp_dir().join(format!("loopcraft-stems-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Session { path: Some(dir.join("song.loopproj").to_str().unwrap().to_string()), ..Session::default() };
        s.separator = Some(Arc::new(Crossover { breaks: false }));
        s.jobs.sliced = true;
        s.execute("playlist.addClip", &json!({"track": 0, "start": 0})).unwrap();
        s.add_sample("mix.wav", mix());
        let clip = s.execute("record.import", &json!({"path": "mix.wav", "tick": 96, "track": 1})).unwrap()["clip"].as_u64().unwrap() as usize;
        s.execute("playlist.addClip", &json!({"track": 2, "start": 0})).unwrap();
        (s, dir, clip)
    }

    fn recordings(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir.join("recordings")).map(|entries| entries.map(|e| e.unwrap().path()).collect()).unwrap_or_default()
    }

    /// The song as it sounds with only the clips `keep` says sound.
    fn render(s: &Session, keep: impl Fn(&Clip) -> bool) -> AudioBuffer {
        let mut project = (*s.project).clone();
        project.clips.retain(|c| keep(c));
        render_offline(Arc::new(project), s.bank(), RATE, PlayMode::Song, 0.0)
    }

    #[test]
    fn the_stems_land_on_new_tracks_under_the_clip_and_add_up_to_it() {
        let (mut s, dir, i) = session("place");
        let before = s.project.clone();
        let source = before.clips[i].clone();
        let out = s.execute("tools.stems", &json!({"clip": i})).unwrap();

        // One new track per stem, right under the clip's, named for its stem; what was below moves down.
        let names: Vec<&str> = s.project.tracks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(s.project.tracks.len(), before.tracks.len() + 4);
        assert_eq!(names[2..6], ["Drums", "Bass", "Instruments", "Vocals"]);
        assert!(s.project.clips.iter().any(|c| c.track == 6) && !s.project.clips.iter().any(|c| c.track == 2 && c.source == before.clips[2].source));
        // Each holds one clip, where the source clip is and as long, playing a stem's channel.
        assert_eq!(s.project.clips[i], source, "the source clip stays as it was");
        for track in 2..6 {
            let on: Vec<&Clip> = s.project.clips.iter().filter(|c| c.track == track).collect();
            assert_eq!(on.len(), 1, "track {track}");
            assert_eq!((on[0].start, on[0].len, on[0].offset), (source.start, source.len, source.offset));
            assert!(on[0].source != source.source && s.clip_audio(on[0]).is_some());
        }

        // One WAV per stem, and together they are the mix (to 24-bit rounding).
        let files: Vec<&str> = out["files"].as_array().unwrap().iter().map(|f| f.as_str().unwrap()).collect();
        assert_eq!(files.len(), 4);
        let mix = mix();
        let mut sum = vec![vec![0.0f32; mix.frames()]; 2];
        for file in &files {
            let stem = loopcraft_audiofile::decode(std::fs::read(file).unwrap(), Some("wav")).unwrap();
            assert_eq!((stem.sample_rate, stem.frames()), (RATE, mix.frames()));
            for (into, from) in sum.iter_mut().zip(&stem.channels) {
                into.iter_mut().zip(from).for_each(|(a, b)| *a += b);
            }
        }
        let worst = sum.iter().flatten().zip(mix.channels.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(worst < 1e-4, "the stems are {worst} off the mix");
        // The low stem holds the low tone, not the high one.
        let drums = loopcraft_audiofile::decode(std::fs::read(files[0]).unwrap(), Some("wav")).unwrap();
        assert!(drums.peak() > 0.1 && drums.peak() < 0.3, "{}", drums.peak());

        // Played, the stems sound as the clip did.
        let stems_only = render(&s, |c| matches!(c.source, ClipSource::Audio { .. }) && c.track != 1);
        let clip_only = render(&s, |c| *c == source);
        assert!(clip_only.peak() > 0.1 && stems_only.frames() == clip_only.frames());
        let off = stems_only.channels.iter().flatten().zip(clip_only.channels.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(off < 1e-3, "the stems play {off} off the clip");

        // All of it is one undo step.
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(*s.project, *before);

        // Six stems on request.
        s.execute("tools.stems", &json!({"clip": i, "stems": 6})).unwrap();
        assert_eq!(s.project.tracks.len(), before.tracks.len() + 6);
        assert_eq!(s.project.tracks[3].name, "Bass");
        assert_eq!(s.project.tracks[5].name, "Piano");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn in_the_background_it_shows_progress_and_a_cancel_leaves_nothing() {
        let (mut s, dir, i) = session("background");
        let (before, steps) = (s.project.clone(), s.history().0.len());
        let started = s.execute("tools.stems", &json!({"clip": i, "background": true})).unwrap();
        let job = started["job"].as_u64().unwrap();
        assert!(Arc::ptr_eq(&s.project, &before) && recordings(&dir).is_empty(), "nothing yet");
        s.poll_jobs();
        let running = s.jobs();
        assert!(running.len() == 1 && running[0].stage == "Separating" && running[0].progress > 0.0 && running[0].progress < 1.0, "{running:?}");
        s.execute("job.cancel", &json!({"id": job})).unwrap();
        for _ in 0..10 {
            s.poll_jobs();
        }
        assert!(
            Arc::ptr_eq(&s.project, &before) && recordings(&dir).is_empty() && s.history().0.len() == steps,
            "a cancel leaves the project and the disk alone"
        );

        // Carried to its end it places the stems, as one undo step.
        s.execute("tools.stems", &json!({"clip": i, "background": true})).unwrap();
        while s.jobs.busy() {
            s.poll_jobs();
        }
        let finished = s.jobs.finished.last().unwrap();
        assert_eq!(finished.result.as_ref().unwrap()["tracks"], json!([2, 3, 4, 5]), "{finished:?}");
        assert_eq!(recordings(&dir).len(), 4);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(*s.project, *before);

        // A clip that changed meanwhile keeps the playlist as it is, and the stems as files.
        s.execute("tools.stems", &json!({"clip": i, "background": true})).unwrap();
        s.execute("playlist.moveClips", &json!({"clips": [i], "dstart": 96})).unwrap();
        let moved = s.project.clone();
        while s.jobs.busy() {
            s.poll_jobs();
        }
        let result = s.jobs.finished.last().unwrap().result.clone().unwrap();
        assert!(result["warning"].is_string() && Arc::ptr_eq(&s.project, &moved), "{result}");
        assert_eq!(recordings(&dir).len(), 8);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn what_cannot_be_separated_is_refused_and_changes_nothing() {
        let (mut s, dir, i) = session("refused");
        let before = s.project.clone();
        let refused = |s: &mut Session, p: Value| {
            let e = s.execute("tools.stems", &p).unwrap_err().to_string();
            assert!(Arc::ptr_eq(&s.project, &before), "{p}: {e}");
            e
        };
        assert!(refused(&mut s, json!({"clip": 0})).contains("not an audio clip"));
        assert!(refused(&mut s, json!({"clip": 99})).contains("clip"));
        assert!(refused(&mut s, json!({})).contains("clip"));
        assert!(refused(&mut s, json!({"clip": i, "stems": 5})).contains("4 or 6"));
        // A model that hands back too few stems.
        s.separator = Some(Arc::new(Crossover { breaks: true }));
        assert!(refused(&mut s, json!({"clip": i})).contains("3 stems"));
        // Without a model it says so.
        s.separator = None;
        assert!(refused(&mut s, json!({"clip": i})).contains("none is installed"));
        // A full playlist.
        s.separator = Some(Arc::new(Crossover { breaks: false }));
        s.edit().tracks.resize(MAX_TRACKS - 3, loopcraft_project::Track::default());
        let full = s.project.clone();
        assert!(s.execute("tools.stems", &json!({"clip": i})).unwrap_err().to_string().contains("no room"));
        assert!(Arc::ptr_eq(&s.project, &full));
        assert!(recordings(&dir).is_empty(), "no files are left behind");
        let _ = std::fs::remove_dir_all(dir);
    }
}
