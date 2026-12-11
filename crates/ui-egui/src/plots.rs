//! Waveforms, envelopes, spectra and the equaliser, on the framework's plot components.
//!
//! The sample wells of the sampler, the slicer and the drum pads are display-only waveform strips
//! whose grips are the parameters that are shares of the sample (start, end, the loop's ends): a
//! drag on one is one undo step, as every edit here is, through [`set_param`] with the merge key
//! [`gesture::steps`] gives it. The envelope a sampler page shapes, the analyser's spectrum and the
//! equaliser's response are response plots; the equaliser's bands are its nodes. The playlist's
//! clips paint their audio with [`waveform_from`] over [`peak_columns`], kept by [`kept_peaks`].

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

use craft::audio::ui::response::{NodeOutput, PlotAxis, PlotCurve, PlotKind, PlotNode, ResponsePlot};
use craft::behavior::Mixed;
use craft::keymap::Mods;
use craft::theme::Variant;
use craft::theme::variant::{Emphasis, Tone};
use craft::timeline::ui::{RegionLook, TimelineView, WaveData, WaveGrip, WaveRegion, WaveTool, WaveformStrip};
use craft::timeline::{Tick, TimeFormat, TimeRange, TimeView};
use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Elide, Shade, Text};
use craft::ui::layout_components::Row;
use craft::ui::primitives::ContentPainterCx;
use craft::ui::runtime::derived::derived;
use craft::ui::style::TypeRole;
use egui::{Rect, Shape, Stroke, Ui, pos2};
use loopcraft_dsp::{AudioBuffer, gain_to_db};
use loopcraft_project::{Plugin, PluginKind, analyser, drum_pads as dp, parametric_eq as peq, sampler, soundfont};
use serde_json::{Value, json};

use crate::dialogs::Then;
use crate::plugin::{Place, set_param};
use crate::{FileDialog, LoopcraftApp, PluginTarget, gesture, pads};

/// The equaliser's level axis: ±18 dB, a grid line every 12.
const EQ_DB: f64 = 18.0;
/// The sample rate the equaliser's curve is drawn for: across the audible band it looks alike at any real one.
const EQ_RATE: f32 = 48000.0;
/// How far one wheel notch turns a band's Q, in octaves: a notch scrolls about 40 points, and 120 points were an
/// octave of Q.
const Q_PER_NOTCH: f64 = 1.0 / 3.0;
/// A 96th of an octave: the spectrum shows the loudest bin this near each frequency where the bins crowd.
const NEAR: f64 = 1.007_246;

/// The lowest and highest sample of `buf`'s first channel in each of `columns` equal columns: the min/max picture of a
/// waveform, one column a point.
pub(crate) fn peak_columns(buf: &AudioBuffer, columns: usize) -> Vec<(f32, f32)> {
    let samples = buf.channels.first().map_or(&[][..], Vec::as_slice);
    let per = (samples.len() / columns.max(1)).max(1);
    let column = |chunk: &[f32]| chunk.iter().fold((0.0f32, 0.0f32), |(lo, hi), s| (lo.min(*s), hi.max(*s)));
    samples.chunks(per).take(columns.max(1)).map(column).collect()
}

/// The [`peak_columns`] of the sample the project names `name` (`buf`, at the session's `revision` of it), kept in the
/// framework's derived store under `id`: made when the sample is first shown at a width, then again only when the
/// sample or the width changes. A sample is known by its name and its revision, never by its address.
pub(crate) fn kept_peaks(ui: &Ui, id: egui::Id, (name, revision): (&str, u64), buf: &AudioBuffer, columns: usize) -> Arc<Vec<(f32, f32)>> {
    derived(ui.ctx(), id, &(name.to_owned(), revision, columns), || peak_columns(buf, columns))
}

/// Paints `peaks` as a waveform across `rect`, a column a point from the left edge, or from the right edge back when
/// `mirrored` (the samples as they play reversed), in the ink of the surface it is painted on. Columns outside the
/// painter's clip are skipped.
pub(crate) fn waveform_from(cx: &ContentPainterCx<'_>, rect: Rect, peaks: &[(f32, f32)], mirrored: bool) {
    let seen = cx.painter.clip_rect().x_range().expand(1.0);
    let y = |v: f32| rect.center().y - v.clamp(-1.0, 1.0) * rect.height() / 2.0;
    let stroke = Stroke::new(1.0, cx.ink());
    cx.painter.extend(peaks.iter().enumerate().filter_map(|(x, (lo, hi))| {
        let px = if mirrored { rect.right() - 1.0 - x as f32 } else { rect.left() + x as f32 };
        seen.contains(px).then(|| Shape::line_segment([pos2(px, y(*hi) - 0.5), pos2(px, y(*lo) + 0.5)], stroke))
    }));
}

/// The sample well of an instrument that plays a file: the sampler's waveform with its trim, loop and crossfade and
/// their grips (`{tag}.wave.start`, `.end`, and `.loopStart`, `.loopEnd` while it loops), the slicer's with its cuts,
/// the SoundFont player's preset. Its title (`{tag}.sample`) loads a file; the sampler's `{tag}.edit` opens the sample
/// in the audio editor.
pub(crate) fn sample_well(app: &mut LoopcraftApp, ui: &mut Ui, target: Place, plugin: &Plugin, tag: &str) {
    // Only an instrument plays a file.
    let Place::Channel(channel) = target else { return };
    let font = plugin.kind == PluginKind::SoundFont;
    let hint = if font { "Click to load a SoundFont" } else { "Click to load a sample" };
    let buf = if font { None } else { app.session.sample(&plugin.sample).cloned() };
    let secs = buf.as_deref().map_or(0.0, seconds);
    let (grips, regions, marks, trim): (&[Grip], _, _, _) = match plugin.kind {
        PluginKind::Sampler => {
            let looped = plugin.get(sampler::LOOP) > 0.0;
            let (start, end) = sampler::regions(plugin).0;
            (&SAMPLER_GRIPS[..if looped { 4 } else { 2 }], sample_regions(plugin, secs), Vec::new(), Some((start, end)))
        }
        _ => {
            let frames = buf.as_deref().map_or(0, AudioBuffer::frames);
            (&[], Vec::new(), slice_marks(&app.session.slice_frames(plugin), frames), None)
        }
    };
    let well = Well {
        key: tag.to_owned(),
        file: &plugin.sample,
        number: None,
        hint,
        grips: grips.to_vec(),
        regions,
        marks,
        reversed: false,
        trim,
        load: ("channel.sample", json!({"channel": channel})),
        edit: (plugin.kind == PluginKind::Sampler).then(|| json!({"channel": channel})),
    };
    let found = if font { app.session.soundfont(&plugin.sample).is_some() } else { buf.is_some() };
    header(app, ui, &well, found);
    if font {
        if let Some(sf) = app.session.soundfont(&plugin.sample) {
            // The preset the knob picks: its place in the file and its name.
            let index = (plugin.get(soundfont::PRESET).round().max(0.0) as usize).min(sf.presets.len().saturating_sub(1));
            let name = sf.preset(index).map_or("", |preset| preset.name.as_str());
            Text::new(format!("{} / {}  {name}", index + 1, sf.presets.len())).role(TypeRole::Title).elide(Elide::End).show(ui);
        }
        return;
    }
    strip(app, ui, target, plugin, buf.as_ref(), &well);
}

/// The sample of the drum pad the kit's window shows (`pads::selected`): what the pad plays of it between its start
/// and end, whose grips are `{tag}.pad<n>.wave.start` and `.end`, drawn end to start while the pad plays reversed. Its
/// title (`{tag}.pad<n>.sample`) loads a file onto the pad; `{tag}.pad<n>.edit` opens the sample in the audio editor.
pub(crate) fn pad_well(app: &mut LoopcraftApp, ui: &mut Ui, target: Place, plugin: &Plugin, tag: &str) {
    let Place::Channel(channel) = target else { return };
    let Some(id) = app.session.project.channels.get(channel).map(|c| c.id) else { return };
    let pad = pads::selected(app, id);
    let base = pad * dp::STRIDE;
    let file = plugin.samples.get(pad).map_or("", String::as_str);
    let buf = app.session.sample(file).cloned();
    let (a, b) = (plugin.get(base + dp::START), plugin.get(base + dp::END));
    let well = Well {
        key: format!("{tag}.pad{pad}"),
        file,
        number: Some(pad),
        hint: "Click to load a sample, or drop one on a pad",
        grips: vec![
            Grip { param: base + dp::START, name: "start", mark: Some("S"), end: false, accent: false },
            Grip { param: base + dp::END, name: "end", mark: Some("E"), end: true, accent: false },
        ],
        regions: Vec::new(),
        marks: Vec::new(),
        reversed: plugin.get(base + dp::REVERSE) >= 0.5,
        trim: Some((a.min(b), a.max(b))),
        load: ("pads.load", json!({"channel": channel, "pad": pad})),
        edit: Some(json!({"channel": channel, "pad": pad})),
    };
    header(app, ui, &well, buf.is_some());
    strip(app, ui, target, plugin, buf.as_ref(), &well);
}

/// The envelope the knobs of the sampler's page in sight shape, drawn over its length with the note held for a
/// quarter of the picture between the decay and the release; nothing on a page that shapes none.
pub(crate) fn envelope(app: &mut LoopcraftApp, ui: &mut Ui, target: Place, plugin: &Plugin, tag: &str) {
    let pages = plugin.kind.pages();
    let page = plugin_target(app, target).and_then(|target| app.plugin_pages.get(&target).copied()).unwrap_or(0);
    let Some((name, _)) = pages.get(page.min(pages.len().saturating_sub(1))) else { return };
    let Some(stages) = envelope_of(plugin, name) else { return };
    ResponsePlot::new("Envelope", PlotAxis::Linear(0.0..=stages.total()), 0.0..=1.0)
        .automation_key(format!("{tag}.envelope"))
        .kind(PlotKind::Standard)
        .y_labels(false)
        .y_step(0.25)
        .curve(PlotCurve::new(move |secs| Some(stages.level(secs)), revision(&plugin.params)))
        .show(ui);
}

/// The spectrum analyser's display: the level by frequency of what passes through the effect, as the renderer last
/// measured it, from full scale down over the effect's range. Where the bins crowd a frequency shows the loudest near
/// it.
pub(crate) fn spectrum(app: &mut LoopcraftApp, ui: &mut Ui, target: Place, plugin: &Plugin, tag: &str) {
    let Place::Effect(insert, slot) = target else { return };
    let range = f64::from(plugin.get(analyser::RANGE)).max(1.0);
    let measured = app.heard.spectra.iter().find(|(i, s, _)| (*i, *s) == (insert, slot)).map(|(.., levels)| levels.as_slice()).unwrap_or(&[]);
    let db: Vec<f64> = measured.iter().map(|level| f64::from(gain_to_db(*level))).collect();
    let bin_hz = f64::from(app.heard.sample_rate) / 2.0 / db.len().max(1) as f64;
    let sounding = db.iter().any(|db| *db > -range);
    let changed = revision(measured);
    ResponsePlot::new("Spectrum", PlotAxis::LogFrequency, -range..=0.0)
        .automation_key(format!("{tag}.spectrum"))
        .kind(PlotKind::Editor)
        .y_step(20.0)
        .curve(PlotCurve::new(move |hz| loudest_near(&db, bin_hz, hz), changed))
        .show(ui);
    // The display falls back after the sound has stopped: keep drawing until it is down.
    if sounding {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }
}

/// The parametric equaliser's display: the summed response of its bands, ±18 dB over 20 Hz to 20 kHz, and a node per
/// band (`{tag}.band<n>`, from 1). A drag takes a band's frequency across and its gain up and down; with Shift the
/// vertical drag scrubs its Q alone; the wheel sets its Q; a double click resets the three.
pub(crate) fn equalizer(app: &mut LoopcraftApp, ui: &mut Ui, target: Place, plugin: &Plugin, tag: &str) {
    let response = loopcraft_engine::presets::eq_response(plugin, EQ_RATE);
    let keys: Vec<String> = (0..peq::BANDS).map(|n| format!("{tag}.band{}", n + 1)).collect();
    let mut points: Vec<[Mixed<f64>; 2]> =
        (0..peq::BANDS).map(|n| [Mixed::Same(f64::from(plugin.get(peq::FREQ + n))), Mixed::Same(f64::from(plugin.get(peq::GAIN + n)))]).collect();
    let mut widths: Vec<f64> = (0..peq::BANDS).map(|n| f64::from(plugin.get(peq::Q + n))).collect();
    let nodes: Vec<PlotNode<'_>> = points
        .iter_mut()
        .zip(widths.iter_mut())
        .zip(&keys)
        .enumerate()
        // Whole hertz and tenths of a decibel: a value stored as `f32` stays the drag's proposal.
        .map(|(n, ((point, width), key))| {
            PlotNode::new(format!("band{n}"), (n + 1).to_string(), Bind::bound(point))
                .automation_key(key.as_str())
                .step(1.0, 0.1)
                .width(Bind::bound(width), Mods::SHIFT)
        })
        .collect();
    let shown = ResponsePlot::new("Equalizer", PlotAxis::LogFrequency, -EQ_DB..=EQ_DB)
        .automation_key(format!("{tag}.response"))
        .kind(PlotKind::Editor)
        .y_step(12.0)
        .curve(PlotCurve::new(move |hz| Some(f64::from(response(hz as f32))), revision(&plugin.params)))
        .nodes(nodes)
        .show(ui);
    for ((n, node), key) in shown.nodes.iter().enumerate().zip(&keys) {
        band(app, target, plugin, (n, key), node);
    }
}

/// What the node of band `n` did this pass, onto the band's parameters: its point's gesture onto the frequency and
/// gain, its width's (the Shift drag) onto the Q, each its own undo step. A pass applies only its own events: a second
/// pass of a frame reports none.
fn band(app: &mut LoopcraftApp, place: Place, plugin: &Plugin, (n, key): (usize, &str), node: &NodeOutput) {
    let params = plugin.kind.params();
    let (freq, gain, q) = (peq::FREQ + n, peq::GAIN + n, peq::Q + n);
    let set = |app: &mut LoopcraftApp, index: usize, value: f64, drag: Option<String>| {
        if let Some(d) = params.get(index) {
            set_param(app, place, d.id, value as f32, drag);
        }
    };
    if node.toggled {
        for index in [freq, gain, q] {
            if let Some(d) = params.get(index) {
                set_param(app, place, d.id, d.default, None);
            }
        }
        return;
    }
    for (point, drag) in gesture::steps(&node.edit.events, key) {
        let [Mixed::Same(hz), Mixed::Same(db)] = point else { continue };
        set(app, freq, hz, drag.clone());
        set(app, gain, db.clamp(-EQ_DB, EQ_DB), drag);
    }
    if let Some(width) = &node.width {
        for (value, drag) in gesture::steps(&width.events, &format!("{key}.q")) {
            set(app, q, value, drag);
        }
    }
    if node.wheel != 0 {
        set(app, q, f64::from(plugin.get(q)) * 2f64.powf(f64::from(node.wheel) * Q_PER_NOTCH), None);
    }
}

/// A grip of a sample well: the parameter it sets (a share of the sample), the last part of its key, the mark at its
/// foot, whether the mark stands before its line (a range's end), and whether it is the loop's (in the accent).
#[derive(Clone, Copy)]
struct Grip {
    param: usize,
    name: &'static str,
    mark: Option<&'static str>,
    end: bool,
    accent: bool,
}

/// The sampler's grips: its start and end, then its loop's.
const SAMPLER_GRIPS: [Grip; 4] = [
    Grip { param: sampler::START, name: "start", mark: Some("S"), end: false, accent: false },
    Grip { param: sampler::END, name: "end", mark: Some("E"), end: true, accent: false },
    Grip { param: sampler::LOOP_START, name: "loopStart", mark: None, end: false, accent: true },
    Grip { param: sampler::LOOP_END, name: "loopEnd", mark: None, end: true, accent: true },
];

/// A range of a sample well drawn over its waveform, as shares of the sample.
struct Region {
    from: f64,
    to: f64,
    look: RegionLook,
    caption: Option<&'static str>,
}

/// What a sample well shows and does, by whose it is: an instrument's or a pad's.
struct Well<'a> {
    /// The keys' prefix: `{tag}` for an instrument's well, `{tag}.pad<n>` for a pad's.
    key: String,
    /// The file, as the project names it.
    file: &'a str,
    /// The pad whose well it is, numbered in the title.
    number: Option<usize>,
    /// What the title says while there is no file.
    hint: &'static str,
    grips: Vec<Grip>,
    regions: Vec<Region>,
    /// Shares of the sample where a slice starts.
    marks: Vec<f64>,
    /// The waveform runs end to start.
    reversed: bool,
    /// The share of the sample that plays, from and to; outside it is shaded.
    trim: Option<(f32, f32)>,
    /// The command a picked file runs, with its parameters but the path.
    load: (&'static str, Value),
    /// The `audio.edit` parameters of a well whose sample the audio editor opens.
    edit: Option<Value>,
}

/// The well's title row: the file's name in the accent, which loads another file when clicked (the hint while there
/// is none, or while the file is not found), and `Edit` at its end while there is a sample to edit.
fn header(app: &mut LoopcraftApp, ui: &mut Ui, well: &Well<'_>, found: bool) {
    let name = Path::new(well.file).file_name().and_then(|name| name.to_str()).unwrap_or("");
    let title = match (found, name.is_empty()) {
        (true, _) => name.to_owned(),
        (false, true) => well.hint.to_owned(),
        (false, false) => format!("{name} not found: click to replace"),
    };
    let title = well.number.map_or_else(|| title.clone(), |pad| format!("{}  {title}", pad + 1));
    let (mut load, mut edit) = (false, false);
    Row::new().fill_width().show(ui, |ui, _| {
        load =
            Button::new(title.clone()).automation_key(format!("{}.sample", well.key)).variant(Variant::look(Emphasis::Ghost, Tone::Accent)).show(ui).clicks > 0;
        if found && well.edit.is_some() {
            edit = Button::new("Edit").automation_key(format!("{}.edit", well.key)).show(ui).clicks > 0;
        }
    });
    if load {
        app.pick(FileDialog::ImportAudio, Then::Run(well.load.0, well.load.1.clone(), false));
    }
    if let (true, Some(params)) = (edit, &well.edit) {
        app.exec("audio.edit", params.clone());
    }
}

/// The well's waveform: a display-only strip fitted to the sample, its regions, marks and grips; each grip's drag sets
/// its parameter, one undo step a press. Nothing while there is no sample.
fn strip(app: &mut LoopcraftApp, ui: &mut Ui, place: Place, plugin: &Plugin, buf: Option<&Arc<AudioBuffer>>, well: &Well<'_>) {
    let Some(buf) = buf else {
        Text::new(if well.file.is_empty() { well.hint } else { "Sample not found" }).shade(Shade::Muted).show(ui);
        return;
    };
    let secs = seconds(buf).max(1e-3);
    let width = ui.available_width().max(1.0);
    let sample = (well.file, app.session.sample_revision(well.file));
    let peaks = kept_peaks(ui, ui.id().with((well.key.as_str(), "peaks")), sample, buf, width as usize);
    let at = |share: f64| Tick::from_seconds_f64(share.clamp(0.0, 1.0) * secs);
    let regions: Vec<WaveRegion> = well
        .regions
        .iter()
        .map(|region| {
            let shown = WaveRegion::new(TimeRange::from_bounds(at(region.from), at(region.to)), region.look);
            match region.caption {
                Some(caption) => shown.caption(caption),
                None => shown,
            }
        })
        .collect();
    let marks: Vec<Tick> = well.marks.iter().map(|share| at(*share)).collect();
    let params = plugin.kind.params();
    let keys: Vec<String> = well.grips.iter().map(|grip| format!("{}.wave.{}", well.key, grip.name)).collect();
    let grips: Vec<WaveGrip> = well
        .grips
        .iter()
        .zip(&keys)
        .map(|(grip, key)| {
            let d = params.get(grip.param);
            let shown = WaveGrip::new(key.as_str(), d.map_or(grip.name, |d| d.name))
                .mark_end(grip.end)
                .accent(grip.accent)
                .reset(d.map_or(0.0, |d| f64::from(d.default)));
            match grip.mark {
                Some(mark) => shown.mark(mark),
                None => shown,
            }
        })
        .collect();
    let mut values: Vec<f64> = well.grips.iter().map(|grip| f64::from(plugin.get(grip.param).clamp(0.0, 1.0))).collect();
    let in_out = well.trim.map_or((None, None), |(from, to)| (Some(at(f64::from(from))), Some(at(f64::from(to)))));
    let end = Tick::from_seconds_f64(secs);
    // The well always shows the whole sample: the view is fitted each pass and kept by no one.
    let (mut view, mut fitted) = (TimeView::fit(TimeRange::from_bounds(Tick::ZERO, end), width, 0.0), true);
    let data = WaveData::buckets(&peaks, secs / peaks.len().max(1) as f64, Tick::ZERO);
    let strip_key = format!("{}.wave", well.key);
    let shown = TimelineView::new("Sample", Bind::bound(&mut view), TimeFormat::default(), end)
        .strip()
        .fitted(Bind::bound(&mut fitted))
        .fit_origin(Tick::ZERO)
        .show(ui, |ui, _| {
            WaveformStrip::new("Sample", data)
                .automation_key(strip_key.as_str())
                .tool(WaveTool::View)
                .in_out(in_out)
                .reversed(well.reversed)
                .regions(&regions)
                .marks(&marks)
                .grips(&grips, Bind::bound(&mut values))
                .show(ui)
        });
    let Some(out) = shown.inner else { return };
    for (n, (grip, key)) in well.grips.iter().zip(&keys).enumerate() {
        let Some(d) = params.get(grip.param) else { continue };
        let mut events = craft::behavior::EditEvents::default();
        for (_, event) in out.grips.iter().filter(|(index, _)| *index == n) {
            events.push(event.clone());
        }
        for (value, drag) in gesture::steps(&events, key) {
            set_param(app, place, d.id, value.clamp(0.0, 1.0) as f32, drag);
        }
    }
}

/// How long `buf` plays, in seconds.
fn seconds(buf: &AudioBuffer) -> f64 {
    buf.frames() as f64 / f64::from(buf.sample_rate.max(1))
}

/// The plugin at `place` as an open window names it: a channel by its id, an effect by its slot.
fn plugin_target(app: &LoopcraftApp, place: Place) -> Option<PluginTarget> {
    match place {
        Place::Channel(i) => app.session.project.channels.get(i).map(|c| PluginTarget::Channel(c.id)),
        Place::Effect(i, s) => Some(PluginTarget::Effect(i, s)),
    }
}

/// A revision of `values` for a plot's curve: it changes when any of them does.
fn revision(values: &[f32]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for value in values {
        value.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

/// The level the spectrum shows at `hz`, in dB, from the bins `db` (`bin_hz` apart, the first the DC bin, left out):
/// the loudest bin within a 96th of an octave of it where the bins crowd, else the line between the bins either side.
fn loudest_near(db: &[f64], bin_hz: f64, hz: f64) -> Option<f64> {
    if db.len() < 2 || bin_hz.is_nan() || bin_hz <= 0.0 {
        return None;
    }
    let at = hz / bin_hz;
    let (from, to) = ((at / NEAR).ceil().max(1.0) as usize, ((at * NEAR).floor().max(0.0) as usize).min(db.len() - 1));
    let loudest = db.get(from..=to).and_then(|near| near.iter().copied().reduce(f64::max));
    loudest.or_else(|| {
        let low = (at.floor().max(0.0) as usize).clamp(1, db.len() - 1);
        let high = (low + 1).min(db.len() - 1);
        let (a, b) = (db.get(low)?, db.get(high)?);
        Some(a + (b - a) * (at - low as f64).clamp(0.0, 1.0))
    })
}

/// The envelope the knobs of the sampler's page `page` shape, if they shape one.
fn envelope_of(plugin: &Plugin, page: &str) -> Option<Stages> {
    let g = |index: usize| plugin.get(index);
    match (plugin.kind, page) {
        (PluginKind::Sampler, "Amp") => Some(Stages {
            times: [g(sampler::ENV_DELAY), g(sampler::ATTACK), g(sampler::HOLD), g(sampler::DECAY), g(sampler::RELEASE)],
            sustain: g(sampler::SUSTAIN),
            linear: g(sampler::CURVE) >= 0.5,
        }),
        (PluginKind::Sampler, "Filter") => Some(Stages {
            times: [0.0, g(sampler::FILTER_ATTACK), 0.0, g(sampler::FILTER_DECAY), g(sampler::FILTER_RELEASE)],
            sustain: g(sampler::FILTER_SUSTAIN),
            linear: false,
        }),
        _ => None,
    }
}

/// An envelope to draw: its delay, attack, hold, decay and release in seconds, its sustain level (0..1), and whether
/// the decay and the release are straight lines rather than exponential.
#[derive(Clone, Copy)]
struct Stages {
    times: [f32; 5],
    sustain: f32,
    linear: bool,
}

impl Stages {
    /// How long the note is held in the picture: a quarter of it.
    fn held(&self) -> f64 {
        f64::from(self.times.iter().sum::<f32>().max(0.05)) / 3.0
    }

    /// How long the picture runs, in seconds.
    fn total(&self) -> f64 {
        f64::from(self.times.iter().sum::<f32>()) + self.held()
    }

    /// The envelope's level `secs` into the picture: up through the attack, held, down to the sustain, held for the
    /// note, then down through the release.
    fn level(&self, secs: f64) -> f64 {
        let [delay, attack, hold, decay, release] = self.times.map(|time| f64::from(time.max(0.0)));
        let (sustain, held) = (f64::from(self.sustain.clamp(0.0, 1.0)), self.held());
        let fall = |u: f64, from: f64, to: f64| if self.linear { from + (to - from) * u } else { to + (from - to) * (-5.0 * u).exp() };
        let share = |t: f64, length: f64| if length > 0.0 { (t / length).clamp(0.0, 1.0) } else { 1.0 };
        let mut t = secs;
        for (length, stage) in [(delay, 0), (attack, 1), (hold, 2), (decay, 3), (held, 4), (release, 5)] {
            if t < length || stage == 5 {
                return match stage {
                    0 => 0.0,
                    1 => share(t, length),
                    2 => 1.0,
                    3 => fall(share(t, length), 1.0, sustain),
                    4 => sustain,
                    _ => fall(share(t, length), sustain, 0.0),
                };
            }
            t -= length;
        }
        0.0
    }
}

/// The sampler's loop over its waveform (`secs` long), while it loops: a band named for the loop's mode, and with the
/// forward loop's crossfade a cross at each end of it.
fn sample_regions(plugin: &Plugin, secs: f64) -> Vec<Region> {
    let mode = plugin.get(sampler::LOOP) as usize;
    if mode == 0 {
        return Vec::new();
    }
    let (from, to) = sampler::regions(plugin).1;
    let (from, to) = (f64::from(from), f64::from(to));
    let caption = if mode == 2 { "PING-PONG" } else { "LOOP" };
    let mut regions = vec![Region { from, to, look: RegionLook::Band, caption: Some(caption) }];
    // The crossfade: the end of the loop going out over the start of it coming in.
    let cross = (f64::from(plugin.get(sampler::CROSSFADE)) / 1000.0 / secs.max(1e-6)).min((to - from) / 2.0);
    if mode == 1 && cross > 0.0 {
        regions.push(Region { from: to - cross, to, look: RegionLook::Cross, caption: None });
        regions.push(Region { from, to: from + cross, look: RegionLook::Cross, caption: None });
    }
    regions
}

/// The slicer's cuts, as shares of its sample (`frames` long): where every slice but the first starts.
fn slice_marks(slices: &[(usize, usize)], frames: usize) -> Vec<f64> {
    slices.iter().skip(1).map(|(from, _)| *from as f64 / frames.max(1) as f64).collect()
}
