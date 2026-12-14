//! Stem separation (Tools ▸ Stem separation): a fully mixed audio clip split into its stems,
//! drums, bass, the other instruments and vocals (with guitar and piano too in the six-stem
//! [`Layout`]), each written as a WAV file and placed on a new playlist track of its own under
//! the clip, where the clip is: the stems played together sound as the clip did.
//!
//! The splitting is a [`Separator`]'s, a backend the host installs in [`Session::separator`].
//! None comes with LoopCraft yet (which model, and under which licence, is still to be decided):
//! until one is installed `tools.stems` says so and changes nothing.
//!
//! A separation runs as a job in the background, as an export does: it answers at once with the
//! job, shows its progress in `job.list` and `inspect` (separating, then writing the files), and
//! can be cancelled (`job.cancel`). The job starts the backend, splits the audio and writes the
//! WAV files under temporary names, which it gives names no other file has only once all of them
//! are written. Until the stems are placed the files belong to the job's result: a job that is
//! cancelled, even after it has ended, or fails leaves nothing behind. The project is left alone
//! until the job ends; then the tracks, channels and clips come in one undo step.
//! `"background": false` runs it all before answering.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use loopcraft_audiofile::{WavFormat, encode_wav};
use loopcraft_dsp::AudioBuffer;
use loopcraft_project::{Channel, Clip, ClipSource, MAX_TRACKS};
use serde_json::{Map, Value, json};

use crate::arrange::clip_at;
use crate::bounce::{safe_name, sub};
use crate::commands::{Command, cmd, flag, rack_full, room_in_rack};
use crate::jobs::{self, Job, Output, Progress, Stage, Staged};
use crate::{Error, Result, Session};

pub const COMMANDS: &[Command] = &[cmd(
    "tools.stems",
    "Stem separation",
    "Tools/Stem separation",
    "",
    "clip (an audio clip's index), stems? (4|6: drums, bass, instruments and vocals, and with 6 guitar and piano too; 4), background? (false waits for the stems; by default it answers at once with {job}: see job.list)",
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
    /// it is done: one buffer per stem of the layout, in its order, each with the mix's rate,
    /// channels and length.
    fn step(&mut self, frames: usize) -> Result<Option<Vec<AudioBuffer>>>;

    /// Frames of the mix worked through, of all of them.
    fn progress(&self) -> (usize, usize);
}

/// The shape every stem must have: that of the mix.
#[derive(Clone, Copy)]
struct Shape {
    rate: u32,
    channels: usize,
    frames: usize,
}

/// The most numbered names a file is tried under before the folder counts as full.
const MAX_NAMES: u32 = 9999;

/// A separation as a job: starts the backend, splits the mix, then writes each stem as a WAV file
/// under a temporary name, a file a step, and last gives the files their names. Dropped before
/// that, it removes what it wrote; after that the files go with its result ([`Staged`]).
struct StemJob {
    /// The backend, the mix and the layout, until the first step starts the separation: a model
    /// that takes long to load does so in the job, where it can be followed and cancelled.
    pending: Option<(Arc<dyn Separator>, Arc<AudioBuffer>, &'static Layout)>,
    separation: Option<Box<dyn Separation>>,
    shape: Shape,
    /// The recordings folder, and each stem's file name without its number and extension.
    dir: PathBuf,
    names: Vec<String>,
    /// How far the separation got, of how far it goes.
    separated: (usize, usize),
    stems: Vec<AudioBuffer>,
    /// How many stems are written.
    written: usize,
    /// The files written under temporary names and not yet given their own: this job's to remove.
    temps: Vec<PathBuf>,
    made_dir: bool,
    finished: bool,
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> Error + '_ {
    move |e| Error::Io(format!("{}: {e}", path.display()))
}

/// Makes a file that was not there: the first of `name(1)`, `name(2)`… in `dir` that is free. No
/// other job, nor another LoopCraft writing to the same folder, can be given the same one.
fn create_new(dir: &Path, name: impl Fn(u32) -> String) -> Result<(PathBuf, std::fs::File)> {
    for n in 1..=MAX_NAMES {
        let path = dir.join(name(n));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io(&path)(e)),
        }
    }
    Err(Error::Io(format!("{}: no free file name", dir.display())))
}

impl StemJob {
    /// The stems as the project takes them: as many as the layout has, each in the mix's shape
    /// (anything else would not add up to it), never NaN and never louder than full scale (what
    /// plays is what the file holds).
    fn check(&self, mut stems: Vec<AudioBuffer>) -> Result<Vec<AudioBuffer>> {
        let Shape { rate, channels, frames } = self.shape;
        if stems.len() != self.names.len() {
            return Err(Error::Io(format!("the separation made {} stems, not the {} asked for", stems.len(), self.names.len())));
        }
        for stem in &mut stems {
            if stem.sample_rate != rate || stem.channels.len() != channels || stem.channels.iter().any(|c| c.len() != frames) {
                return Err(Error::Io(format!(
                    "the separation made a stem of {} frames in {} channels at {} Hz from a mix of {frames} frames in {channels} channels at {rate} Hz",
                    stem.frames(),
                    stem.channels.len(),
                    stem.sample_rate
                )));
            }
            for x in stem.channels.iter_mut().flatten() {
                *x = if x.is_finite() { x.clamp(-1.0, 1.0) } else { 0.0 };
            }
        }
        Ok(stems)
    }

    /// Writes the next stem under a temporary name of its own (two jobs may write to one folder).
    fn write_next(&mut self) -> Result<()> {
        if !self.dir.is_dir() {
            std::fs::create_dir_all(&self.dir).map_err(io(&self.dir))?;
            self.made_dir = true;
        }
        let k = self.written;
        let (Some(audio), Some(name)) = (self.stems.get(k), self.names.get(k)) else { return Ok(()) };
        let (temp, mut file) = create_new(&self.dir, |n| format!("{name}.{n}.tmp"))?;
        self.temps.push(temp.clone());
        self.written += 1;
        // A WAV file is never empty: no bytes is an encoding that failed (audio at no sample rate).
        let bytes = encode_wav(audio, WavFormat::Pcm24);
        if bytes.is_empty() {
            return Err(Error::Io(format!("{name}: the stem could not be encoded as a WAV file ({} Hz)", audio.sample_rate)));
        }
        file.write_all(&bytes).map_err(io(&temp))
    }

    /// Gives the written files their own names, each one no other file has: it is made, empty, and
    /// then the written file takes its place. A temporary name renamed away is free again, so it
    /// is no longer this job's to remove. One that cannot be named takes those named before it along.
    fn publish(&mut self) -> Result<Staged> {
        let mut published = Staged::default();
        for name in &self.names {
            let Some(temp) = self.temps.first().cloned() else { break };
            let (file, reserved) = create_new(&self.dir, |n| if n == 1 { format!("{name}.wav") } else { format!("{name} {n}.wav") })?;
            drop(reserved);
            published.push(file.to_string_lossy().into_owned());
            std::fs::rename(&temp, &file).map_err(io(&file))?;
            self.temps.remove(0);
        }
        self.finished = true;
        Ok(published)
    }
}

impl Job for StemJob {
    fn step(&mut self, frames: usize) -> Result<Option<Output>> {
        if let Some((separator, mix, layout)) = self.pending.take() {
            self.separation = Some(separator.start(mix, layout)?);
            return Ok(None);
        }
        if let Some(separation) = &mut self.separation {
            let done = separation.step(frames)?;
            self.separated = separation.progress();
            if let Some(stems) = done {
                self.stems = self.check(stems)?;
                self.separation = None;
                self.separated.0 = self.separated.1;
            }
            return Ok(None);
        }
        if self.written < self.stems.len() {
            self.write_next()?;
            return Ok(None);
        }
        let staged = self.publish()?;
        Ok(Some(Output { value: json!({"files": staged.files()}), stems: std::mem::take(&mut self.stems), staged, ..Output::default() }))
    }

    /// Writing a stem counts as much as separating its share of the mix.
    fn progress(&self) -> Progress {
        let (done, total) = self.separated;
        let count = self.names.len().max(1);
        let unit = (total / count).max(1);
        let stage = if self.pending.is_some() || self.separation.is_some() { Stage::Separating } else { Stage::Writing };
        Progress { done: done.saturating_add(self.written.saturating_mul(unit)), total: total.saturating_add(count.saturating_mul(unit)), stage }
    }
}

impl Drop for StemJob {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        for temp in &self.temps {
            let _ = std::fs::remove_file(temp);
        }
        // (Only an empty folder goes.)
        if self.made_dir {
            let _ = std::fs::remove_dir(&self.dir);
        }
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

/// What a separation works on, and checks again when it places the stems: the clip, the sample
/// it plays, and the arrangement it is in, by its place in the list and the
/// [`Session::arrangement_era`] that place holds for.
struct Origin {
    clip: Clip,
    sample: String,
    arrangement: usize,
    era: u64,
}

/// The audio clip `p` names, with the sample it plays, in the arrangement in use.
fn source(s: &Session, p: &Value, layout: &Layout) -> Result<Origin> {
    installed(s, layout)?;
    let (i, clip) = clip_at(s, p)?;
    let ClipSource::Audio { channel } = clip.source else { return Err(Error::BadParam(format!("clip {i} is not an audio clip"))) };
    let sample = s.project.channels.iter().find(|c| c.id == channel).map(|c| c.plugin.sample.clone()).unwrap_or_default();
    if s.clip_audio(&clip).is_none() {
        return Err(Error::BadParam(format!("clip {i} has no audio loaded to separate")));
    }
    // A frozen track's audio plays as no other clip does (it opens at once): its stems would not
    // sound as it did.
    if clip.audio.frozen != 0 {
        return Err(Error::BadParam(format!("clip {i} is on a frozen track: unfreeze it (playlist.unfreezeTrack) to separate the clip")));
    }
    room(s, layout)?;
    Ok(Origin { clip, sample, arrangement: s.project.arrangement, era: s.arrangement_era })
}

/// What a separation in the background was started on, as it hands its stems back.
fn expected(p: &Value) -> Result<Origin> {
    let clip = p.get("expect").cloned().ok_or_else(|| Error::BadParam("'expect' (the clip the separation was started on) is required".into()))?;
    let clip = serde_json::from_value(clip).map_err(|e| Error::BadParam(format!("'expect': {e}")))?;
    let sample = p.get("sample").and_then(Value::as_str).ok_or_else(|| Error::BadParam("'sample' (the separated sample's path) is required".into()))?;
    let arrangement =
        p.get("arrangement").and_then(crate::commands::whole).ok_or_else(|| Error::BadParam("'arrangement' (where the clip was) is required".into()))?;
    let era = p.get("era").and_then(Value::as_u64).ok_or_else(|| Error::BadParam("'era' (when the arrangements were last reshaped) is required".into()))?;
    Ok(Origin { clip, sample: sample.to_string(), arrangement, era })
}

/// Splits an audio clip's sample into stems and writes them, on a job, and places them ([`place`]).
fn separate(s: &mut Session, p: &Value) -> Result<Value> {
    let layout = layout(p)?;
    // Only a job's id hands a job's stems back, as `jobs::run` takes it: anything else is no job.
    let origin = match p.get("job").filter(|job| !job.is_null()) {
        None => source(s, p, layout)?,
        Some(job) if job.as_u64().is_some() => expected(p)?,
        Some(job) => return Err(Error::BadParam(format!("'job' is a job's id, not {job}"))),
    };
    // What the background run hands back here, to check the clip by when the stems are there.
    let mut asked = p.as_object().cloned().unwrap_or_else(Map::new);
    asked.insert("expect".into(), json!(origin.clip));
    asked.insert("sample".into(), json!(origin.sample));
    asked.insert("arrangement".into(), json!(origin.arrangement));
    asked.insert("era".into(), json!(origin.era));
    if flag(p, "background").is_none() {
        asked.insert("background".into(), json!(true));
    }
    let label = format!("Separate {} stems", layout.stems.len());
    let made = jobs::run(s, &Value::Object(asked), label, Some("tools.stems"), |s| {
        let separator = installed(s, layout)?;
        let sample = &origin.sample;
        let mix = s.sample(sample).cloned().ok_or_else(|| Error::Io(format!("{sample}: the sample is not loaded")))?;
        let shape = Shape { rate: mix.sample_rate, channels: mix.channels.len(), frames: mix.frames() };
        // Named after the channel that plays the clip, else after its file.
        let named = match origin.clip.source {
            ClipSource::Audio { channel } => s.project.channels.iter().find(|c| c.id == channel).map(|c| c.name.clone()),
            _ => None,
        };
        let base = safe_name(&named.unwrap_or_else(|| Path::new(sample).file_stem().and_then(|n| n.to_str()).unwrap_or("Audio").to_string()));
        let names = layout.stems.iter().map(|stem| format!("{base} {stem}")).collect();
        let dir = s.recordings_dir()?;
        let pending = Some((separator, mix, layout));
        let separated = (0, shape.frames);
        Ok(StemJob {
            pending,
            separation: None,
            shape,
            dir,
            names,
            separated,
            stems: Vec::new(),
            written: 0,
            temps: Vec::new(),
            made_dir: false,
            finished: false,
        })
    })?;
    if made.stems.is_empty() {
        return Ok(made.value);
    }
    place(s, layout, &origin, made.staged, made.stems)
}

/// Places the stems (written as the `staged` files) of what `origin` names: each played by a
/// copy of the clip's channel (its settings, routing and the part of the sample it plays the
/// same) and put as a copy of the clip on a new track of its own, the stems' tracks in the
/// layout's order right under the clip's. Were the clip or its channel changed while the stems
/// were made, or another arrangement put in use or the arrangements reshaped, the files are kept
/// and the playlist is left as it is. Turned away, the files go.
fn place(s: &mut Session, layout: &Layout, origin: &Origin, staged: Staged, stems: Vec<AudioBuffer>) -> Result<Value> {
    let Origin { clip, sample, arrangement, era } = origin;
    let channel = match clip.source {
        ClipSource::Audio { channel } => s.project.channels.iter().find(|c| c.id == channel && c.plugin.sample == *sample).cloned(),
        _ => None,
    };
    if clip.audio.frozen != 0 {
        return Err(Error::BadParam("a clip on a frozen track is not separated: unfreeze it (playlist.unfreezeTrack) first".into()));
    }
    let same = s.arrangement_era == *era && s.project.arrangement == *arrangement && s.project.clips.contains(clip);
    let Some(channel) = channel.filter(|_| same) else {
        let warning =
            "The clip changed while it was separated, or another arrangement is in use: the playlist is left as it is, and the stems are kept as files";
        return Ok(json!({"files": staged.keep(), "tracks": [], "warning": warning}));
    };
    room(s, layout)?;
    let files = staged.files().to_vec();
    let (mut tracks, mut channels, mut clips) = (Vec::new(), Vec::new(), Vec::new());
    for (k, ((stem, path), audio)) in layout.stems.iter().zip(&files).zip(stems).enumerate() {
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
        project.clips.push(Clip { track, source: ClipSource::Audio { channel: id }, group: 0, ..clip.clone() });
        clips.push(project.clips.len() - 1);
        channels.push(at);
        tracks.push(track);
    }
    Ok(json!({"stems": layout.stems, "files": staged.keep(), "tracks": tracks, "channels": channels, "clips": clips}))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use loopcraft_audio::{PlayMode, render_offline};

    use super::*;

    /// How a stand-in model goes wrong.
    #[derive(Clone, Copy, PartialEq)]
    enum Fault {
        None,
        /// A stem too few.
        TooFew,
        /// Mono stems of a stereo mix.
        Mono,
        /// Stems a frame short.
        Short,
    }

    /// A stand-in for a model: a chain of crossovers. Each stem but the last is the band between
    /// two cutoffs, the last everything above the highest, so the stems add up to the mix. It
    /// counts the times it was started.
    struct Crossover {
        fault: Fault,
        starts: AtomicUsize,
    }

    fn model(fault: Fault) -> Arc<Crossover> {
        Arc::new(Crossover { fault, starts: AtomicUsize::new(0) })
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
        fault: Fault,
    }

    impl Separator for Crossover {
        fn supports(&self, _: &Layout) -> bool {
            true
        }

        fn start(&self, mix: Arc<AudioBuffer>, layout: &'static Layout) -> Result<Box<dyn Separation>> {
            self.starts.fetch_add(1, Ordering::Relaxed);
            let count = layout.stems.len();
            let coefficients = cutoffs(count, mix.sample_rate);
            let empty = AudioBuffer { sample_rate: mix.sample_rate, channels: vec![Vec::new(); mix.channels.len()] };
            let lows = vec![vec![0.0; count - 1]; mix.channels.len()];
            Ok(Box::new(Split { mix, at: 0, coefficients, lows, stems: vec![empty; count], fault: self.fault }))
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
            match self.fault {
                Fault::None => {}
                Fault::TooFew => drop(stems.pop()),
                Fault::Mono => stems.iter_mut().for_each(|stem| stem.channels.truncate(1)),
                Fault::Short => stems.iter_mut().flat_map(|stem| stem.channels.iter_mut()).for_each(|c| c.truncate(c.len().saturating_sub(1))),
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
        s.separator = Some(model(Fault::None));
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

    /// Starts a separation (in the background, as it runs by default) and carries it to its end:
    /// what it came to.
    fn separated(s: &mut Session, p: Value) -> std::result::Result<Value, String> {
        let job = s.execute("tools.stems", &p).unwrap()["job"].as_u64().unwrap();
        while s.jobs.busy() {
            s.poll_jobs();
        }
        s.jobs.finished.iter().find(|f| f.id == job).unwrap().result.clone()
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
        let out = separated(&mut s, json!({"clip": i})).unwrap();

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

        // One WAV per stem and nothing else, and together they are the mix (to 24-bit rounding).
        let files: Vec<&str> = out["files"].as_array().unwrap().iter().map(|f| f.as_str().unwrap()).collect();
        assert!(files.len() == 4 && recordings(&dir).len() == 4, "{files:?}");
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

        // Six stems on request; asked to wait, it answers with them placed.
        s.execute("tools.stems", &json!({"clip": i, "stems": 6, "background": false})).unwrap();
        assert_eq!(s.project.tracks.len(), before.tracks.len() + 6);
        assert_eq!(s.project.tracks[3].name, "Bass");
        assert_eq!(s.project.tracks[5].name, "Piano");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn it_runs_in_the_background_shows_progress_and_a_cancel_leaves_nothing() {
        let (mut s, dir, i) = session("background");
        let (before, steps) = (s.project.clone(), s.history().0.len());
        let crossover = model(Fault::None);
        s.separator = Some(crossover.clone());
        // A clip alone starts a job, which starts the model: the project and the disk are left
        // alone until it ends, and the answer does not wait for the model.
        let started = s.execute("tools.stems", &json!({"clip": i})).unwrap();
        let job = started["job"].as_u64().unwrap();
        assert!(Arc::ptr_eq(&s.project, &before) && recordings(&dir).is_empty(), "nothing yet");
        assert_eq!(crossover.starts.load(Ordering::Relaxed), 0, "the model is started in the job");
        assert!(s.jobs()[0].cancellable && s.jobs()[0].stage == "Separating");
        s.poll_jobs();
        assert_eq!(crossover.starts.load(Ordering::Relaxed), 1);
        s.poll_jobs();
        let running = s.jobs();
        assert!(running.len() == 1 && running[0].cancellable && running[0].stage == "Separating", "{running:?}");
        let first = running[0].progress;
        assert!(first > 0.0 && first < 1.0, "{first}");
        s.execute("job.cancel", &json!({"id": job})).unwrap();
        for _ in 0..10 {
            s.poll_jobs();
        }
        assert!(
            Arc::ptr_eq(&s.project, &before) && recordings(&dir).is_empty() && s.history().0.len() == steps,
            "a cancel leaves the project and the disk alone"
        );

        // The files are written in the job, a stem at a time; a cancel then takes them back.
        let job = s.execute("tools.stems", &json!({"clip": i})).unwrap()["job"].as_u64().unwrap();
        let mut seen = Vec::new();
        while !recordings(&dir).iter().any(|f| f.extension().is_some_and(|e| e == "tmp")) {
            s.poll_jobs();
            seen.push(s.jobs()[0].progress);
        }
        assert_eq!(s.jobs()[0].stage, "Writing");
        assert!(seen.windows(2).all(|w| w[0] <= w[1]), "progress only grows: {seen:?}");
        assert!(Arc::ptr_eq(&s.project, &before), "the files come before the project changes");
        s.execute("job.cancel", &json!({"id": job})).unwrap();
        assert!(Arc::ptr_eq(&s.project, &before) && recordings(&dir).is_empty(), "{:?}", recordings(&dir));

        // Carried to its end it places the stems, as one undo step.
        assert_eq!(separated(&mut s, json!({"clip": i})).unwrap()["tracks"], json!([2, 3, 4, 5]));
        assert_eq!(recordings(&dir).len(), 4);
        assert_eq!(s.history().0.len(), steps + 1);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(*s.project, *before);

        // A clip that changed meanwhile keeps the playlist as it is, and the stems as files.
        s.execute("tools.stems", &json!({"clip": i})).unwrap();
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
    fn the_stems_go_to_the_arrangement_the_clip_is_in() {
        let (mut s, dir, i) = session("arrangement");
        let tracks = s.project.tracks.len();
        // Separating, then working on a copy of the arrangement: its clips are the same.
        s.execute("tools.stems", &json!({"clip": i})).unwrap();
        s.execute("arrangement.clone", &json!({})).unwrap();
        let copy = s.project.clone();
        while s.jobs.busy() {
            s.poll_jobs();
        }
        let result = s.jobs.finished.last().unwrap().result.clone().unwrap();
        assert!(result["warning"].is_string() && Arc::ptr_eq(&s.project, &copy), "the copy gets no stems: {result}");
        s.execute("arrangement.select", &json!({"arrangement": 0})).unwrap();
        assert_eq!(s.project.tracks.len(), tracks, "nor does the one it was started in, behind the user's back");
        assert_eq!(recordings(&dir).len(), 4, "the stems are kept as files");

        // Separating, then cloning the arrangement and deleting the original: the copy takes its
        // place in the list, and still gets no stems.
        s.execute("tools.stems", &json!({"clip": i})).unwrap();
        s.execute("arrangement.clone", &json!({})).unwrap();
        s.execute("arrangement.remove", &json!({"arrangement": 0})).unwrap();
        assert_eq!(s.project.arrangement, 0);
        let copy = s.project.clone();
        while s.jobs.busy() {
            s.poll_jobs();
        }
        let result = s.jobs.finished.last().unwrap().result.clone().unwrap();
        assert!(result["warning"].is_string() && Arc::ptr_eq(&s.project, &copy), "{result}");
        assert_eq!(recordings(&dir).len(), 8);

        // Two arrangements with the very same playlist: separating in the first, moving it down
        // and putting the copy current in its old place gives the copy no stems.
        s.execute("arrangement.clone", &json!({})).unwrap();
        s.execute("arrangement.select", &json!({"arrangement": 0})).unwrap();
        s.execute("tools.stems", &json!({"clip": i})).unwrap();
        s.execute("arrangement.move", &json!({"arrangement": 0, "to": 1})).unwrap();
        s.execute("arrangement.select", &json!({"arrangement": 0})).unwrap();
        let copy = s.project.clone();
        while s.jobs.busy() {
            s.poll_jobs();
        }
        let result = s.jobs.finished.last().unwrap().result.clone().unwrap();
        assert!(result["warning"].is_string() && Arc::ptr_eq(&s.project, &copy), "{result}");
        assert_eq!(recordings(&dir).len(), 12);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_temporary_name_renamed_away_is_no_longer_the_jobs_to_remove() {
        let dir = std::env::temp_dir().join(format!("loopcraft-stems-release-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stem = AudioBuffer { sample_rate: RATE, channels: vec![vec![0.1; 10]] };
        let mut job = StemJob {
            pending: None,
            separation: None,
            shape: Shape { rate: RATE, channels: 1, frames: 10 },
            dir: dir.clone(),
            names: vec!["Loop Drums".into(), "Loop Bass".into()],
            separated: (10, 10),
            stems: vec![stem.clone(), stem],
            written: 0,
            temps: Vec::new(),
            made_dir: false,
            finished: false,
        };
        job.write_next().unwrap();
        job.write_next().unwrap();
        let first = job.temps[0].clone();
        // The second stem cannot be named: the first is named already, and its temporary name is free.
        job.names[1] = "Loop\0Bass".into();
        assert!(job.publish().is_err());
        // Another job writes under that name before this one is dropped.
        std::fs::write(&first, b"theirs").unwrap();
        drop(job);
        assert_eq!(std::fs::read(&first).unwrap(), b"theirs", "the other job's file stays");
        let left: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(left, [first], "what this job wrote and named is gone");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_frozen_tracks_clips_are_refused() {
        let (mut s, dir, i) = session("frozen");
        let track = s.project.clips[i].track;
        s.execute("playlist.freezeTrack", &json!({"track": track})).unwrap();
        let before = s.project.clone();
        let frozen: Vec<usize> = (0..s.project.clips.len()).filter(|k| s.project.clips[*k].audio.frozen != 0).collect();
        assert_eq!(frozen.len(), 2, "the frozen audio and the clip it stands for");
        let files = recordings(&dir).len();
        for k in frozen {
            let e = s.execute("tools.stems", &json!({"clip": k})).unwrap_err().to_string();
            assert!(e.contains("frozen") && Arc::ptr_eq(&s.project, &before) && !s.jobs.busy(), "{e}");
            // Nor does what only a job hands back start one: a job id that is none, or no job's.
            let clip = s.project.clips[k].clone();
            let ClipSource::Audio { channel } = clip.source else { panic!("{clip:?}") };
            let sample = s.project.channels.iter().find(|c| c.id == channel).unwrap().plugin.sample.clone();
            let era = s.arrangement_era;
            let handed = |job: Value| json!({"job": job, "expect": clip, "sample": sample, "arrangement": 0, "era": era});
            for job in [json!("1"), json!(-1), json!(1.5), json!(999)] {
                let e = s.execute("tools.stems", &handed(job.clone())).unwrap_err().to_string();
                assert!(Arc::ptr_eq(&s.project, &before) && !s.jobs.busy() && recordings(&dir).len() == files, "{job}: {e}");
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stems_that_cannot_be_encoded_fail_the_job_and_leave_nothing() {
        let (mut s, dir, _) = session("encode");
        // Audio at no sample rate splits, but makes no WAV file.
        let mut silent_rate = mix();
        silent_rate.sample_rate = 0;
        s.add_sample("norate.wav", silent_rate);
        let clip = s.execute("record.import", &json!({"path": "norate.wav", "tick": 0, "track": 4})).unwrap()["clip"].as_u64().unwrap() as usize;
        let before = s.project.clone();
        let e = separated(&mut s, json!({"clip": clip})).unwrap_err();
        assert!(e.contains("could not be encoded") && Arc::ptr_eq(&s.project, &before), "{e}");
        assert!(recordings(&dir).is_empty(), "{:?}", recordings(&dir));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn wavs(dir: &Path) -> usize {
        recordings(dir).iter().filter(|f| f.extension().is_some_and(|e| e == "wav")).count()
    }

    /// Waits up to half a minute for `done`.
    fn wait(mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_cancel_after_the_files_are_named_takes_them_back() {
        let (mut s, dir, i) = session("late-cancel");
        s.jobs.sliced = false;
        let before = s.project.clone();
        let job = s.execute("tools.stems", &json!({"clip": i})).unwrap()["job"].as_u64().unwrap();
        // The worker names the files and hands its result over; the session has not taken it yet.
        wait(|| wavs(&dir) == 4);
        assert_eq!(wavs(&dir), 4);
        std::thread::sleep(Duration::from_millis(200));
        s.execute("job.cancel", &json!({"id": job})).unwrap();
        wait(|| recordings(&dir).is_empty());
        assert!(recordings(&dir).is_empty(), "{:?}", recordings(&dir));
        s.poll_jobs();
        assert!(Arc::ptr_eq(&s.project, &before));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn separations_side_by_side_keep_files_of_their_own() {
        let (mut s, dir, i) = session("side-by-side");
        s.jobs.sliced = false;
        // A second clip, quieter, whose channel has the same name: its files are named alike.
        let mut quiet = mix();
        quiet.channels.iter_mut().flatten().for_each(|x| *x *= 0.5);
        s.add_sample("other/mix.wav", quiet.clone());
        let j = s.execute("record.import", &json!({"path": "other/mix.wav", "tick": 96, "track": 3})).unwrap()["clip"].as_u64().unwrap() as usize;
        let named = |s: &Session, k: usize| match s.project.clips[k].source {
            ClipSource::Audio { channel } => s.project.channels.iter().find(|c| c.id == channel).unwrap().name.clone(),
            _ => String::new(),
        };
        assert_eq!(named(&s, i), named(&s, j));
        let jobs: Vec<u64> = [i, j].iter().map(|k| s.execute("tools.stems", &json!({"clip": k})).unwrap()["job"].as_u64().unwrap()).collect();
        wait(|| {
            s.poll_jobs();
            !s.jobs.busy()
        });
        let files = |job: u64| -> Vec<String> {
            let result = s.jobs.finished.iter().find(|f| f.id == job).unwrap().result.clone().unwrap();
            result["files"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().to_string()).collect()
        };
        let (a, b) = (files(jobs[0]), files(jobs[1]));
        let mut all: Vec<&String> = a.iter().chain(&b).collect();
        all.sort();
        all.dedup();
        assert!(all.len() == 8 && wavs(&dir) == 8 && recordings(&dir).len() == 8, "{a:?} {b:?}");
        // Each job's files add up to its own clip.
        for (files, mix) in [(a, mix()), (b, quiet)] {
            let mut sum = vec![vec![0.0f32; mix.frames()]; 2];
            for file in &files {
                let stem = loopcraft_audiofile::decode(std::fs::read(file).unwrap(), Some("wav")).unwrap();
                for (into, from) in sum.iter_mut().zip(&stem.channels) {
                    into.iter_mut().zip(from).for_each(|(x, y)| *x += y);
                }
            }
            let worst = sum.iter().flatten().zip(mix.channels.iter().flatten()).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max);
            assert!(worst < 1e-4, "{files:?} are {worst} off their mix");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_name_is_never_given_twice() {
        let dir = std::env::temp_dir().join(format!("loopcraft-stems-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let name = |n: u32| if n == 1 { "Loop Drums.wav".to_string() } else { format!("Loop Drums {n}.wav") };
        // Named one after the other, before either is written, each gets a name of its own.
        let (first, _) = create_new(&dir, name).unwrap();
        let (second, _) = create_new(&dir, name).unwrap();
        assert!(first.ends_with("Loop Drums.wav") && second.ends_with("Loop Drums 2.wav"), "{first:?} {second:?}");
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
        // Without a model it says so.
        s.separator = None;
        assert!(refused(&mut s, json!({"clip": i})).contains("none is installed"));
        // A model whose stems are not the mix's: too few, mono of a stereo mix, a frame short.
        for (fault, says) in [(Fault::TooFew, "3 stems"), (Fault::Mono, "1 channels"), (Fault::Short, "47999 frames")] {
            s.separator = Some(model(fault));
            let e = separated(&mut s, json!({"clip": i})).unwrap_err();
            assert!(e.contains(says) && Arc::ptr_eq(&s.project, &before), "{e}");
            assert!(refused(&mut s, json!({"clip": i, "background": false})).contains(says));
        }
        // A full playlist.
        s.separator = Some(model(Fault::None));
        s.edit().tracks.resize(MAX_TRACKS - 3, loopcraft_project::Track::default());
        let full = s.project.clone();
        assert!(s.execute("tools.stems", &json!({"clip": i})).unwrap_err().to_string().contains("no room"));
        assert!(Arc::ptr_eq(&s.project, &full));
        assert!(recordings(&dir).is_empty(), "no files are left behind");
        let _ = std::fs::remove_dir_all(dir);
    }
}
