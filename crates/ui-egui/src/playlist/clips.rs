//! Clip lane data for one track, and the commands its events run: what each clip shows (its name
//! with the gain and frozen suffixes, its own colour, an audio clip's sample, gain and fades, an
//! automation clip's curve), the painter of what lies inside a clip (the notes of a pattern, the
//! waveform and fade ramps of a sound, the X where two clips cross over, a group's bracket), the
//! gain and fade handles' edits, and the clip menu.

use std::sync::Arc;

use craft::behavior::{EditEvent, EditEvents, SelectionChange};
use craft::time::{Tick, TimeRange};
use craft::timeline::ui::stack::TrackEvent;
use craft::timeline::ui::{ClipContent, ClipFace, ClipHandleEdit, ContextTarget, LineOwner, ValueLineEdit};
use craft::timeline::{ClipEdge, ClipEdit, ClipHandles, ClipId, ClipInfo, TrackId, TrimKind, ValueLineInfo};
use craft::ui::contract::{Props as _, Show as _};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::primitives::{ContentPainterCx, PaintShape, StrokeWidth};
use craft::ui::runtime::env::Label;
use craft::ui::style::DataColor;
use egui::{Pos2, Rect, Ui, pos2, vec2};
use loopcraft_dsp::AudioBuffer;
use loopcraft_engine::views::Tool;
use loopcraft_project::{CLIP_GAIN_DB, Clip, ClipSource, FadeCurve, PPQ, Project};
use serde_json::{Value, json};

use super::ClipMenuAt;
use crate::{LoopcraftApp, Panel, autocurve, gesture, grid, plots, rack};

/// The clip menu's rows are `playlist.menu.<item>`; an automation point's are `playlist.point.<item>`.
const MENU: &str = "playlist.menu";
const POINT_MENU: &str = "playlist.point";
/// The gains the clip menu offers (dB).
const CLIP_GAINS: [f32; 6] = [-12.0, -6.0, -3.0, 0.0, 3.0, 6.0];
/// The cut at which a clip's gain line has reached the foot of the clip: the gain handle's 0 to 1
/// position runs from 0 dB at the top to this at the foot.
const GAIN_FLOOR: f32 = -24.0;
/// How far an Alt-drag on a fade handle goes up or down before the fade bends, in the −1 to 1
/// travel the lane reports (6 points of a snap reach of about 12): up bends it to equal power,
/// down to an S, and inside the band it is a straight line.
const BEND: f32 = 0.5;
/// The straight pieces a bent fade is drawn in.
const FADE_STEPS: usize = 12;
/// The most peak columns one waveform is reduced to, however far the view is zoomed in.
const MAX_COLUMNS: usize = 4096;
/// How far a group's bracket rises at each end, as a share of the clip picture's height.
const BRACKET_LEG: f32 = 0.25;
/// The hint of an automation clip under the pencil: it is drawn in, not moved about.
const CURVE_HINT: &str = "Automation clip: click to add a point, drag a point, drag the middle of a stretch to bend it. Right-click a point for its menu; double-click opens the curve's editor";

/// What one shown clip of the lane owns for the `ClipInfo` that borrows it.
struct Shown {
    /// The clip's index in the project: its `ClipId` and its key `playlist.clip<i>`.
    index: usize,
    /// The name, with the gain and frozen suffixes.
    name: String,
    /// The free colour of what the clip plays.
    color: [u8; 3],
    /// Neither the clip nor its track is muted.
    enabled: bool,
    /// An audio clip's sample.
    buffer: Option<Arc<AudioBuffer>>,
}

/// Owns what the clip lane of one track borrows for a pass: the clips' names and colours, the
/// audio clips' samples, the automation clips' curves (`autocurve::Line`) and the crossfades, with
/// the project they were read from. The lane borrows them through [`clips`](Self::clips),
/// [`line_of`](Self::line_of), [`hint_of`](Self::hint_of) and [`content`](Self::content).
pub(super) struct ClipLaneData {
    project: Arc<Project>,
    track: usize,
    shown: Vec<Shown>,
    lines: Vec<(ClipId, autocurve::Line)>,
    /// The strip's tool is the pencil, under which an automation clip is drawn in.
    drawing: bool,
    /// Clip pairs (fading out, fading in) that cross over: the second starts inside the first,
    /// which fades out into it.
    crossings: Vec<(usize, usize)>,
}

impl ClipLaneData {
    /// The clips of the lane in the project's order, borrowed per call: a `ClipInfo` borrows the
    /// names this struct owns.
    pub(super) fn clips(&self) -> Vec<ClipInfo<'_>> {
        let project = &self.project;
        self.shown
            .iter()
            .filter_map(|shown| {
                let clip = project.clips.get(shown.index)?;
                let audio = matches!(clip.source, ClipSource::Audio { .. });
                Some(ClipInfo {
                    id: ClipId(shown.index as u64),
                    track: TrackId(self.track as u64),
                    range: TimeRange::from_bounds(grid::tick(clip.start as f32), grid::tick(clip.end() as f32)),
                    name: &shown.name,
                    enabled: shown.enabled,
                    // The whole sample under an audio clip: the lane's trim and slip stop at it.
                    source: shown.buffer.as_deref().map(|buf| sample_range(project, clip, buf)),
                    handles: audio.then(|| {
                        ClipHandles::new(gain_position(clip.audio.gain), grid::tick(clip.audio.fade_in as f32), grid::tick(clip.audio.fade_out as f32))
                    }),
                    custom: Some(shown.color),
                    ..Default::default()
                })
            })
            .collect()
    }

    /// The curve of automation clip `clip` as the lane's value line; `None` for any other clip.
    pub(super) fn line_of(&self, clip: ClipId) -> Option<ValueLineInfo<'_>> {
        self.lines.iter().find(|(id, _)| *id == clip).map(|(_, line)| line.info())
    }

    /// The hint of clip `clip` while the pointer is on it: under the pencil, how an automation
    /// clip's curve is drawn; `None` for any other clip, which shows the lane's own hint.
    pub(super) fn hint_of(&self, clip: ClipId) -> Option<Label> {
        (self.drawing && self.lines.iter().any(|(id, _)| *id == clip)).then(|| Label::from(CURVE_HINT))
    }

    /// What the lane paints inside each clip, over the fill and under the name.
    pub(super) fn content(&self) -> ClipContent<'_> {
        ClipContent::new(move |cx, face, body, info| self.paint(cx, face, body, info))
    }

    /// Paints clip `info` inside its `body` (the part in view): the notes of a pattern clip at the
    /// pattern's length shifted by the clip's trim; the waveform, fade ramps and gain line of an
    /// audio clip; the X where it crosses over another; and a group's bracket along its foot.
    fn paint(&self, cx: &ContentPainterCx<'_>, face: &ClipFace, body: Rect, info: &ClipInfo<'_>) {
        let index = info.id.0 as usize;
        let Some(clip) = self.project.clips.get(index) else { return };
        let picture = face.picture;
        // The picture spans the whole clip, its start to its end, so this is the zoom.
        let ppt = picture.width() / clip.len.max(1) as f32;
        if !(ppt.is_finite() && ppt > 0.0) {
            return;
        }
        cx.clipped(body, |cx| {
            match clip.source {
                ClipSource::Pattern { index: pattern } if pattern < self.project.patterns.len() => {
                    let len = self.project.pattern_len(pattern);
                    let inner = Rect::from_min_size(pos2(picture.left() - clip.offset as f32 * ppt, picture.top()), vec2(len as f32 * ppt, picture.height()));
                    rack::mini_notes(cx, inner, &self.project, pattern, None, cx.ink().gamma_multiply(0.85));
                }
                ClipSource::Audio { .. } => self.paint_audio(cx, face, index, clip, ppt),
                _ => {}
            }
            self.paint_crossings(cx, picture, index, clip, ppt);
            if clip.group != 0 {
                // A bracket along the foot, inside the picture by its own width: this clip moves with its group.
                let inset = cx.stroke_width(StrokeWidth::Medium);
                let (left, right) = (picture.left_bottom() + vec2(inset, -inset), picture.right_bottom() + vec2(-inset, -inset));
                let leg = vec2(0.0, picture.height() * BRACKET_LEG);
                cx.with_draw(|draw| {
                    let bracket = PaintShape::Path(vec![left - leg, left, right, right - leg]);
                    draw.stroke(&bracket, StrokeWidth::Medium, draw.role(|c| c.accent.solid));
                });
            }
        });
    }

    /// An audio clip's sample at the length the clip plays it in song time, shifted by its trim;
    /// what each fade takes away, shaded under the ramp the level follows to where the lane's fade
    /// handle stands; and its gain line through the gain handle.
    fn paint_audio(&self, cx: &ContentPainterCx<'_>, face: &ClipFace, index: usize, clip: &Clip, ppt: f32) {
        let picture = face.picture;
        if let Some(buf) = self.shown.iter().find(|shown| shown.index == index).and_then(|shown| shown.buffer.as_deref()) {
            let ticks = sample_ticks(&self.project, clip, buf);
            let inner = Rect::from_min_size(pos2(picture.left() - lead(clip, ticks) * ppt, picture.top()), vec2((ticks * ppt).max(1.0), picture.height()));
            let columns = (inner.width().ceil() as usize).clamp(1, MAX_COLUMNS);
            plots::waveform_from(cx, inner, &plots::peak_columns(buf, columns), clip.audio.reversed);
        }
        let (audio, top, floor) = (clip.audio, picture.top(), picture.bottom());
        // The fade-in square's start edge and the fade-out square's end edge are where the fades end.
        let reach_in = face.handles.map_or(audio.fade_in as f32 * ppt, |squares| squares[1].left() - picture.left());
        let reach_out = face.handles.map_or(-(audio.fade_out as f32) * ppt, |squares| squares[2].right() - picture.right());
        let ink = DataColor::from(cx.ink());
        cx.with_draw(|draw| {
            for (fade, corner, reach, shape) in
                [(audio.fade_in, picture.left(), reach_in, audio.curve_in), (audio.fade_out, picture.right(), reach_out, audio.curve_out)]
            {
                if fade == 0 || reach == 0.0 {
                    continue;
                }
                let ramp = fade_line(corner, reach, top, floor, shape);
                // What the fade takes away: the room between the clip's top and the ramp.
                let mut taken = ramp.clone();
                taken.push(pos2(corner, top));
                draw.fill(&PaintShape::Polygon(taken), draw.role(|c| c.surface.scrim));
                draw.stroke(&PaintShape::Path(ramp), StrokeWidth::Thin, ink);
            }
            if audio.gain != 0.0 {
                // A line across the clip, lower the quieter.
                let y = face.handles.map_or(top + picture.height() * gain_position(audio.gain), |squares| squares[0].center().y);
                draw.stroke(&PaintShape::Path(vec![pos2(picture.left(), y), pos2(picture.right(), y)]), StrokeWidth::Thin, draw.role(|c| c.accent.solid));
            }
        });
    }

    /// The X of each crossfade clip `index` takes part in: where a clip fades out into the next of
    /// its sound, both fades are drawn again over the overlap. Each of the two paints it, so it shows
    /// whichever of them covers the other.
    fn paint_crossings(&self, cx: &ContentPainterCx<'_>, picture: Rect, index: usize, clip: &Clip, ppt: f32) {
        let x = |tick: u32| picture.left() + (tick as f32 - clip.start as f32) * ppt;
        for &(a, b) in self.crossings.iter().filter(|(a, b)| *a == index || *b == index) {
            let (Some(a), Some(b)) = (self.project.clips.get(a), self.project.clips.get(b)) else { continue };
            let overlap = Rect::from_min_max(pos2(x(b.start), picture.top()), pos2(x(a.end()), picture.bottom()));
            cx.clipped(overlap, |cx| {
                let ink = DataColor::from(cx.ink());
                let fades = [(x(a.end()), -(a.audio.fade_out as f32), a.audio.curve_out), (x(b.start), b.audio.fade_in as f32, b.audio.curve_in)];
                cx.with_draw(|draw| {
                    for (corner, ticks, shape) in fades {
                        draw.stroke(&PaintShape::Path(fade_line(corner, ticks * ppt, picture.top(), picture.bottom(), shape)), StrokeWidth::Thin, ink);
                    }
                });
            });
        }
    }
}

/// The lane data of `track`: one clip per shown clip of the track (a frozen track's originals
/// stay out of sight, and out of the pointer's way), named as `clip_name` names it with the gain
/// and "(frozen)" suffixes, in its own colour, faint when it or its track is muted; an audio clip
/// with its sample and its handles; an automation clip with its curve, from where the clip's
/// trim puts the curve's start on the song's axis.
pub(super) fn lane_data(app: &mut LoopcraftApp, project: &Project, track: usize) -> ClipLaneData {
    let track_muted = project.tracks.get(track).is_some_and(|row| row.muted);
    let (mut shown, mut lines) = (Vec::new(), Vec::new());
    for (i, clip) in project.clips.iter().enumerate().filter(|(_, clip)| clip.track == track && !clip.frozen_original()) {
        let (mut name, color) = super::clip_name(project, &clip.source);
        if clip.audio.gain != 0.0 {
            name = format!("{name}  {:+.1} dB", clip.audio.gain);
        }
        if clip.audio.frozen != 0 {
            name = format!("{name}  (frozen)");
        }
        let buffer = match clip.source {
            ClipSource::Audio { channel } => project.channels.iter().find(|c| c.id == channel).and_then(|c| app.session.sample(&c.plugin.sample)).cloned(),
            _ => None,
        };
        if let ClipSource::Automation { index } = clip.source
            && index < project.automation.len()
        {
            lines.push((ClipId(i as u64), autocurve::line(project, index, &format!("playlist.clip{i}.curve"), curve_origin(clip))));
        }
        shown.push(Shown { index: i, name, color, enabled: !(clip.muted || track_muted), buffer });
    }
    // A clip that fades out crosses into the next clip of its sound on its track that starts inside it and ends after it.
    let mut crossings = Vec::new();
    for a in shown.iter().filter_map(|s| Some((s.index, project.clips.get(s.index)?))).filter(|(_, a)| a.audio.fade_out > 0) {
        let follows = |b: &Clip| b.track == a.1.track && b.source == a.1.source && b.start > a.1.start && b.start < a.1.end() && b.end() > a.1.end();
        if let Some(b) = shown.iter().map(|s| s.index).find(|b| project.clips.get(*b).is_some_and(follows)) {
            crossings.push((a.0, b));
        }
    }
    let drawing = app.session.view.arrange.tool == Tool::Draw;
    ClipLaneData { project: app.session.project.clone(), track, shown, lines, drawing, crossings }
}

/// Where automation clip `clip` puts its curve's start on the lane's axis: the clip's start less
/// its trim.
fn curve_origin(clip: &Clip) -> Tick {
    grid::tick(clip.start as f32 - clip.offset as f32)
}

/// Runs the commands of track `track`'s row event on its clips. It applies only what this pass's
/// row reported, so a second pass of a frame (which reports nothing) changes nothing.
///
/// - A gain handle's position becomes decibels, a double click on it 0 dB; a fade handle sets the
///   fade's length, an Alt-drag on it the fade's shape; each drag is one undo step. A press with no
///   move reports what the clip has, which changes nothing.
/// - A value-line edit of an automation clip goes to `autocurve::apply`; the point a click adds is
///   remembered, so the double click it starts takes it back.
/// - A double click opens a pattern in the piano roll, a sound in the audio editor, a curve in the
///   automation editor.
/// - A context request on a clip (its secondary click or its menu key) opens the clip menu, on a
///   curve's point or bend the point menu.
pub(super) fn events(app: &mut LoopcraftApp, project: &Project, event: &TrackEvent, track: usize, shift: bool) {
    clip_edits(app, &event.clip, shift);
    let on_track = |id: ClipId| Some(id.0 as usize).filter(|i| project.clips.get(*i).is_some_and(|clip| clip.track == track));
    if let Some((id, edit)) = &event.handle
        && let Some(clip) = on_track(*id)
    {
        handle(app, clip, edit);
    }
    // The double click's second click may report a key added too: the click before it already added one, taken back here.
    let opened = event.open.and_then(on_track);
    if let Some(clip) = opened {
        open(app, project, clip);
    }
    let curve_opened = opened.is_some_and(|i| matches!(project.clips.get(i).map(|c| &c.source), Some(ClipSource::Automation { .. })));
    if let Some((LineOwner::Clip(id), edit)) = &event.line
        && let Some(clip) = on_track(*id)
        && let Some(c) = project.clips.get(clip)
        && let ClipSource::Automation { index } = c.source
    {
        let adds = matches!(edit.value().or(edit.landed()), Some(ValueLineEdit::AddKey { .. }));
        if !(curve_opened && adds) {
            // A gesture's steps share its merge key; a lone `Set` is its own step.
            let key = edit.id().map(|id| gesture::drag_key("curve", id)).unwrap_or_default();
            autocurve::apply(app, index, edit, &key, curve_origin(c));
            app.curves.added = match edit.landed() {
                Some(ValueLineEdit::AddKey { at, .. }) => {
                    let now = app.session.project.clone();
                    now.clips.get(clip).and_then(|c| point_at(&now, c, index, *at)).map(|point| (index, point))
                }
                _ => None,
            };
        }
    } else if event.select.is_some() && opened.is_none() {
        // Any other click lets the added point be: only the click just before a double click takes it back.
        app.curves.added = None;
    }
    if let Some(change) = &event.select {
        let index = |id: &ClipId| Some(id.0 as usize).filter(|i| project.clips.get(*i).is_some());
        let mut picked = app.playlist.selected.clone();
        match change {
            SelectionChange::Set(ids) => picked = ids.iter().filter_map(index).collect(),
            SelectionChange::Toggle(id) => {
                if let Some(i) = index(id) {
                    match picked.iter().position(|held| *held == i) {
                        Some(at) => drop(picked.remove(at)),
                        None => picked.push(i),
                    }
                }
            }
            SelectionChange::Clear => picked.clear(),
            _ => {}
        }
        // A clip's linked partners come with it unless Cmd or Ctrl was held at the pick.
        app.playlist.selected = if event.unlinked { picked } else { loopcraft_engine::workspace::grouped(project, picked) };
    }
    if let Some((target, rect, _)) = &event.context {
        context(app, project, target, *rect, event.context_at, track);
    }
}

/// Applies the moves and edge trims a row reported as the steps of their gesture (one undo step
/// per gesture). An edit carries its shift since the press, so each step applies the part not
/// yet applied (`Playlist::dragged`). Shift on the end of an audio clip stretches what it plays.
fn clip_edits(app: &mut LoopcraftApp, edits: &EditEvents<ClipEdit>, shift: bool) {
    for (edit, key) in gesture::steps(edits, "clip") {
        #[cfg(test)]
        if shift {
            eprintln!("DIAG an_audio_clip_is_stretched_slipped_faded_and_crossed_over_by_hand: step {edit:?} key {key:?}");
        }
        let (done_t, done_k) = match (&key, &app.playlist.dragged) {
            (Some(now), Some((held, t, k))) if now == held => (*t, *k),
            _ => (0, 0),
        };
        let at = |t: Tick| grid::app_tick(t).round() as i64;
        let mut params = serde_json::Map::new();
        let (command, total) = match edit {
            ClipEdit::Move { clips, delta, track_delta, .. } => {
                let (d, k) = (at(delta), i64::from(track_delta));
                let clips: Vec<usize> = clips.iter().map(|id| id.0 as usize).filter(|i| app.session.project.clips.get(*i).is_some()).collect();
                if clips.is_empty() || (d == done_t && k == done_k) {
                    continue;
                }
                params.insert("clips".into(), json!(clips));
                params.insert("dstart".into(), json!(d - done_t));
                params.insert("dtrack".into(), json!(k - done_k));
                ("playlist.moveClips", (d, k))
            }
            ClipEdit::Trim { clip, edge, kind, delta, .. } => {
                let i = clip.0 as usize;
                let Some(c) = app.session.project.clips.get(i).cloned() else { continue };
                let d = at(delta);
                let by = d - done_t;
                if by == 0 {
                    continue;
                }
                params.insert("clip".into(), json!(i));
                let audio = matches!(c.source, ClipSource::Audio { .. });
                let command = if edge == ClipEdge::Out {
                    let len = (i64::from(c.len) + by).clamp(1, i64::from(u32::MAX)) as u32;
                    params.insert("len".into(), json!(len));
                    if audio && (shift || kind == TrimKind::Stretch) { "playlist.clipProps" } else { "playlist.setClip" }
                } else {
                    // The start gives up or takes back what the clip plays, which stays where it is.
                    let by = by.clamp(-i64::from(c.offset), i64::from(c.len) - 1);
                    params.insert("start".into(), json!((i64::from(c.start) + by) as u32));
                    params.insert("len".into(), json!((i64::from(c.len) - by) as u32));
                    params.insert("offset".into(), json!((i64::from(c.offset) + by) as u32));
                    "playlist.setClip"
                };
                (command, (d, 0))
            }
            _ => continue,
        };
        if let Some(key) = &key {
            params.insert("drag".into(), json!(key));
        }
        if app.clip_command(command, Value::Object(params)).is_some() {
            app.playlist.dragged = key.map(|key| (key, total.0, total.1));
        }
    }
}

/// Applies one handle edit of clip `clip` as `playlist.clipProps` steps, each with its gesture's merge key.
fn handle(app: &mut LoopcraftApp, clip: usize, edit: &EditEvent<ClipHandleEdit>) {
    for (step, drag) in gesture::steps(&EditEvents::from(edit.clone()), "clipHandle") {
        // What the clip has now, after the steps before this one.
        let Some(audio) = app.session.project.clips.get(clip).map(|c| c.audio) else { return };
        let mut params = json!({"clip": clip});
        match step {
            ClipHandleEdit::Gain(position) => {
                if (position - gain_position(audio.gain)).abs() <= f32::EPSILON {
                    continue;
                }
                params["gain"] = json!(gain_db(position));
            }
            ClipHandleEdit::GainReset => {
                if audio.gain == 0.0 {
                    continue;
                }
                params["gain"] = json!(0.0);
            }
            ClipHandleEdit::FadeLength { edge, length, .. } => {
                let (param, now) = if edge == ClipEdge::In { ("fade_in", audio.fade_in) } else { ("fade_out", audio.fade_out) };
                let length = grid::app_tick(length).round().clamp(0.0, u32::MAX as f32) as u32;
                if length == now {
                    continue;
                }
                params[param] = json!(length);
            }
            ClipHandleEdit::FadeBend { edge, bend, .. } => {
                let (param, now) = if edge == ClipEdge::In { ("curve_in", audio.curve_in) } else { ("curve_out", audio.curve_out) };
                let shape = bent(bend);
                if shape == now {
                    continue;
                }
                params[param] = json!(shape);
            }
            _ => continue,
        }
        if let Some(drag) = drag {
            params["drag"] = json!(drag);
        }
        app.clip_command("playlist.clipProps", params);
    }
}

/// A double click on clip `clip`: a pattern opens in the piano roll on the first channel with
/// notes in it (else the selected one) and brings the roll forward; a sound opens in the audio
/// editor; a curve opens in the automation editor, and the point its first click added goes again.
fn open(app: &mut LoopcraftApp, project: &Project, clip: usize) {
    let Some(source) = project.clips.get(clip).map(|c| c.source.clone()) else { return };
    match source {
        ClipSource::Pattern { index } => {
            app.playlist.source = None;
            app.exec("pattern.select", json!({"pattern": index}));
            let notes = project.patterns.get(index).map(|pat| &pat.notes);
            let played = project.channels.iter().position(|ch| notes.and_then(|n| n.get(&ch.id)).is_some_and(|n| !n.is_empty()));
            if let Some(channel) = played {
                app.exec("channel.select", json!({"channel": channel}));
            }
            app.desk.show_window(Panel::PianoRoll);
        }
        ClipSource::Audio { channel } => {
            if let Some(at) = project.channels.iter().position(|ch| ch.id == channel) {
                app.exec("audio.edit", json!({"channel": at}));
            }
        }
        ClipSource::Automation { index } => {
            if let Some((automation, point)) = app.curves.added.take() {
                app.exec("automation.removePoint", json!({"automation": automation, "index": point}));
            }
            app.exec("automation.edit", json!({"automation": index}));
        }
    }
}

/// Opens the menu a context request on track `track` asks for, hung from `rect`: on a clip's body
/// or edge (its secondary click, or its menu key) the clip menu, opened at the grid line nearest
/// the time the lane reports for the request (`at`; at the playhead for a request with no
/// pointer); on a key or a bend of an automation clip's curve the menu of that point, or of the
/// point the bent stretch follows.
fn context(app: &mut LoopcraftApp, project: &Project, target: &ContextTarget, rect: Rect, at: Option<Tick>, track: usize) {
    let owner = |line: &LineOwner| match line {
        LineOwner::Clip(id) => Some(id.0 as usize),
        _ => None,
    };
    let (clip, point) = match target {
        ContextTarget::Clip(id) | ContextTarget::Edge { clip: id, .. } => (id.0 as usize, None),
        ContextTarget::Key { line, at, .. } => {
            let Some(clip) = owner(line) else { return };
            let Some(c) = project.clips.get(clip) else { return };
            let ClipSource::Automation { index } = c.source else { return };
            (clip, point_at(project, c, index, *at).map(|point| (index, point)))
        }
        ContextTarget::Bend { line, segment, .. } => {
            let Some(clip) = owner(line) else { return };
            let Some(ClipSource::Automation { index }) = project.clips.get(clip).map(|c| c.source.clone()) else { return };
            (clip, Some((index, *segment)))
        }
        _ => return,
    };
    if project.clips.get(clip).is_none_or(|c| c.track != track) {
        return;
    }
    let grid_cell = app.snap_grid(project.beat_ticks(), project.bar_ticks());
    let tick = at.map_or(app.transport.tick as f32, |at| autocurve::nearest(grid::app_tick(at).max(0.0), grid_cell) as f32);
    (app.playlist.clip_menu, app.curves.menu) = (Some(ClipMenuAt { clip, at: grid::tick(tick), rect }), point);
}

/// The point of automation clip `automation` that `clip` shows at time `at` on the lane's axis, or
/// the nearest.
fn point_at(project: &Project, clip: &Clip, automation: usize, at: Tick) -> Option<usize> {
    let from_start = grid::app_tick(at) - grid::app_tick(curve_origin(clip));
    let points = &project.automation.get(automation)?.points;
    points.iter().enumerate().min_by(|(_, a), (_, b)| (a.tick as f32 - from_start).abs().total_cmp(&(b.tick as f32 - from_start).abs())).map(|(i, _)| i)
}

/// The clip menu of clip `clip`, opened at time `at` on the lane's axis, as the body of the menu the host shows
/// (`playlist.menu.<item>`, an audio clip's submenus `playlist.menu.gain` and
/// `playlist.menu.fadeCurve`); with a point of an automation curve picked, that point's menu
/// (`playlist.point.<item>`).
///
/// Mute and duplicate take the whole selection when the clip is part of it, else the clip; Slice
/// cuts where the menu was opened when that is inside the clip, else at the playhead; Group makes
/// the selection one group and Ungroup lets the clip leave its group; the takes show for a clip of
/// a loop recording; the tools that ask for numbers open their dialog on what the clip has.
pub(super) fn menu(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project, clip: usize, at: Tick) {
    if let Some((automation, index)) = app.curves.menu {
        return autocurve::point_menu(app, ui, POINT_MENU, automation, index);
    }
    let Some(c) = project.clips.get(clip) else { return };
    let tick = grid::app_tick(at).round().clamp(0.0, u32::MAX as f32) as u32;
    let group = if app.playlist.selected.contains(&clip) { app.playlist.selected.clone() } else { vec![clip] };
    let playhead = app.transport.tick as u32;
    let mut action: Option<(&str, Value)> = None;
    // A tool that asks for numbers first: its dialog, and what it opens on.
    let mut dialog: Option<(&str, Value)> = None;
    let mut alike = false;
    let item = |ui: &mut Ui, id: &str, label: &str, enabled: bool| {
        MenuItem::new(label.to_owned()).automation_key(format!("{MENU}.{id}")).enabled(enabled).show(ui).ran
    };
    if item(ui, "mute", if c.muted { "Unmute" } else { "Mute" }, true) {
        action = Some(("playlist.muteClips", json!({"clips": group, "muted": !c.muted})));
    }
    if item(ui, "duplicate", "Duplicate", true) {
        action = Some(("playlist.duplicateClips", json!({"clips": group})));
    }
    let cut = [tick, playhead].into_iter().find(|at| *at > c.start && *at < c.end());
    if item(ui, "slice", if cut == Some(tick) { "Slice here" } else { "Slice at the playhead" }, cut.is_some()) {
        action = Some(("playlist.sliceClip", json!({"clip": clip, "tick": cut})));
    }
    if item(ui, "split", "Split selected at the playhead", true) {
        action = Some(("playlist.split", json!({"clips": group, "tick": playhead})));
    }
    if matches!(c.source, ClipSource::Pattern { .. }) && item(ui, "unique", "Make unique", true) {
        action = Some(("playlist.makeUnique", json!({"clip": clip})));
    }
    if item(ui, "group", "Group", group.len() > 1) {
        action = Some(("playlist.group", json!({"clips": group})));
    }
    if item(ui, "ungroup", "Ungroup", c.group != 0) {
        action = Some(("playlist.ungroup", json!({"clips": [clip]})));
    }
    if !matches!(c.source, ClipSource::Automation { .. }) && item(ui, "consolidate", "Consolidate selected clips to audio…", true) {
        dialog = Some(("consolidate", json!({"clips": group, "effects": true})));
    }
    if let ClipSource::Audio { channel } = c.source {
        Divider::horizontal().show(ui);
        let audio = c.audio;
        // The takes of one loop recording lie over each other in one group, all muted but one.
        let lies_over = |other: &Clip| other.group == c.group && other.track == c.track && other.start < c.end() && c.start < other.end();
        if c.group != 0 && project.clips.iter().filter(|other| lies_over(other)).count() > 1 {
            for (id, label, enabled, step) in
                [("useTake", "Use this take", c.muted, 0), ("nextTake", "Use next take", true, 1), ("previousTake", "Use previous take", true, -1)]
            {
                if item(ui, id, label, enabled) {
                    action = Some(("playlist.useTake", json!({"clip": clip, "step": step})));
                }
            }
            if item(ui, "deleteOtherTakes", "Delete other takes", true) {
                action = Some(("playlist.deleteOtherTakes", json!({"clip": clip})));
            }
            Divider::horizontal().show(ui);
        }
        if item(ui, "edit", "Edit sample…", true) {
            action = Some(("audio.edit", json!({"channel": project.channels.iter().position(|ch| ch.id == channel)})));
        }
        if item(ui, "reverse", if audio.reversed { "Play forwards" } else { "Reverse" }, true) {
            action = Some(("playlist.clipProps", json!({"clip": clip, "reversed": !audio.reversed})));
        }
        Menu::submenu_row_keyed(ui, "Gain".to_owned(), format!("{MENU}.gain"), true, None, |ui, _| {
            for db in CLIP_GAINS {
                if item(ui, &format!("gain{db}"), &format!("{db:+} dB"), audio.gain != db) {
                    action = Some(("playlist.clipProps", json!({"clip": clip, "gain": db})));
                }
            }
        });
        if item(ui, "removeFades", "Remove fades", audio.fade_in > 0 || audio.fade_out > 0) {
            action = Some(("playlist.clipProps", json!({"clip": clip, "fade_in": 0, "fade_out": 0})));
        }
        Menu::submenu_row_keyed(ui, "Fade curve".to_owned(), format!("{MENU}.fadeCurve"), true, None, |ui, _| {
            for (shape, label) in FadeCurve::ALL.into_iter().zip(["Straight", "Equal power", "S-curve"]) {
                if item(ui, &format!("curve{shape:?}"), label, (audio.curve_in, audio.curve_out) != (shape, shape)) {
                    action = Some(("playlist.clipProps", json!({"clip": clip, "curve_in": shape, "curve_out": shape})));
                }
            }
        });
        if item(ui, "crossfade", "Crossfade", true) {
            action = Some(("playlist.crossfade", super::crossing(&group)));
        }
        Divider::horizontal().show(ui);
        if item(ui, "pitch", "Pitch and stretch…", true) {
            dialog = Some(("clipPitch", json!({"clip": clip, "transpose": audio.transpose, "fine": audio.fine, "stretch": audio.stretch})));
        }
        if item(ui, "fitBars", "Fit to bars…", true) {
            let bar = project.bars().at(c.start).len.max(1);
            dialog = Some(("fitBars", json!({"clip": clip, "bars": (c.len as f32 / bar as f32).round().max(1.0)})));
        }
        if item(ui, "resetStretch", "Reset stretch", audio.stretched()) {
            action = Some(("playlist.clipProps", json!({"clip": clip, "stretch": 1})));
        }
        if item(ui, "chop", "Chop at transients…", !audio.reversed) {
            dialog = Some(("chopClip", json!({"clip": clip})));
        }
        if item(ui, "stripSilence", "Strip silence…", !audio.reversed) {
            dialog = Some(("stripSilence", json!({"clip": clip})));
        }
    }
    if let ClipSource::Automation { index } = c.source {
        Divider::horizontal().show(ui);
        if item(ui, "editCurve", "Edit curve…", true) {
            action = Some(("automation.edit", json!({"automation": index})));
        }
        if item(ui, "properties", "Properties and LFO…", true) {
            action = Some(("automation.props", json!({"automation": index})));
        }
    }
    Divider::horizontal().show(ui);
    if item(ui, "selectSource", "Select all of this source", true) {
        alike = true;
    }
    if let Some((command, params)) = action {
        app.clip_command(command, params);
    }
    if let Some((tool, given)) = dialog {
        crate::pianotools::open(app, tool, &given);
    }
    if alike {
        app.playlist.selected = project.clips.iter().enumerate().filter(|(_, other)| other.source == c.source).map(|(i, _)| i).collect();
    }
}

/// The gain handle's 0 to 1 position for a gain in decibels: 0 dB and louder at the top, the
/// [`GAIN_FLOOR`] and quieter at the foot. The one map between the two, both ways ([`gain_db`]).
fn gain_position(db: f32) -> f32 {
    if db.is_finite() { (db / GAIN_FLOOR).clamp(0.0, 1.0) } else { 0.0 }
}

/// The gain in decibels at a gain handle `position`, to a tenth of a decibel.
fn gain_db(position: f32) -> f32 {
    let position = if position.is_finite() { position.clamp(0.0, 1.0) } else { 0.0 };
    // (+ 0.0 makes the top's −0 a plain 0.)
    ((position * GAIN_FLOOR * 10.0).round() / 10.0 + 0.0).clamp(CLIP_GAIN_DB.0, CLIP_GAIN_DB.1)
}

/// The shape an Alt-drag on a fade handle gives the fade: up past [`BEND`] equal power, down past
/// it an S, between a straight line.
fn bent(bend: f32) -> FadeCurve {
    if bend > BEND {
        FadeCurve::EqualPower
    } else if bend < -BEND {
        FadeCurve::SCurve
    } else {
        FadeCurve::Linear
    }
}

/// The ticks of song `buf` takes as `clip` plays it.
fn sample_ticks(project: &Project, clip: &Clip, buf: &AudioBuffer) -> f32 {
    let seconds = buf.frames() as f32 / buf.sample_rate.max(1) as f32;
    let ticks = seconds * project.tempo * PPQ as f32 / 60.0 / clip.audio.speed() as f32;
    if ticks.is_finite() { ticks.max(0.0) } else { 0.0 }
}

/// How far the sample `ticks` long begins before `clip` does: its trim; reversed, it plays what it
/// shows forwards from the far end back, so the mirrored sample lies with the end of that part at
/// the clip's start.
fn lead(clip: &Clip, ticks: f32) -> f32 {
    if clip.audio.reversed { ticks - (clip.offset.saturating_add(clip.len) as f32).min(ticks) } else { clip.offset as f32 }
}

/// The whole sample under `clip`, on the song's axis.
fn sample_range(project: &Project, clip: &Clip, buf: &AudioBuffer) -> TimeRange {
    let ticks = sample_ticks(project, clip, buf);
    let start = clip.start as f32 - lead(clip, ticks);
    TimeRange::from_bounds(grid::tick(start), grid::tick(start + ticks))
}

/// The line a fade's level follows: from nothing at the clip's `corner` (at `floor`) to full
/// level `reach` points into the clip (at `top`), shaped as the fade is.
fn fade_line(corner: f32, reach: f32, top: f32, floor: f32, shape: FadeCurve) -> Vec<Pos2> {
    let steps = if shape == FadeCurve::Linear { 1 } else { FADE_STEPS };
    let at = |step: usize| step as f32 / steps as f32;
    (0..=steps).map(|step| pos2(corner + reach * at(step), floor + (top - floor) * shape.level(f64::from(at(step))) as f32)).collect()
}
