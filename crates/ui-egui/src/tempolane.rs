//! The playlist's tempo and signature lane, under the ruler: the tempo along the song as a line
//! (the project's, and under a tempo automation clip that clip's curve) with the tempo and the
//! signature at the playhead beside it, and every change of time signature as a flag. Drag a flag
//! to move the change by bars, double-click it to type another signature, right-click it to
//! delete it; right-click the lane to add a signature or a tempo change there, or to open the
//! tempo curve in the automation editor. Everything it does is a command (`marker.signature`,
//! `marker.set`, `marker.remove`, `playlist.tempoChange`, `playlist.editTempo`).

use craft::behavior::EditEvent;
use craft::timeline::ui::{ClipLane, MarkerEdit, MarkerGestures, MarkerStrip, time_axis};
use craft::timeline::{ClipId, MarkerId, ValueLineInfo};
use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Divider, Text};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::runtime::env::Env;
use egui::Ui;
use loopcraft_engine::tempolane::tempo_at;
use loopcraft_engine::views::Snap;
use loopcraft_project::{Bars, MarkerKind, Project, Tick};
use serde_json::json;

use crate::{LoopcraftApp, grid, markerlane};

/// Points of the view's zoom between two readings of the tempo along the lane.
const STEP_PX: f32 = 3.0;
/// The flag of the signature the song starts in, which is no marker of the project: the strip
/// shows it at the start among the changes, keyed `playlist.tempo.signature.marker.<OWN>` as every
/// flag is. A marker's id is its place in the project's list, which never reaches `u64::MAX`.
const OWN: MarkerId = MarkerId(u64::MAX);
/// The flags' keys: `playlist.tempo.signature.marker.<i>`, `i` the change's place among the markers.
const FLAGS: &str = "playlist.tempo.signature";
const LANE_HINT: &str = "Tempo and time signature: right-click to add a signature or a tempo change here, or to edit the tempo curve";
const FLAG_HINT: &str = "Time signature: drag a change to move it by bars, double-click to type another, right-click for more";

/// No clip of the lane has a line of its own: the lane shows the tempo as its track's line.
fn no_clip_line<'a>(_: ClipId) -> Option<ValueLineInfo<'a>> {
    None
}

/// The tempo and signature lane the playlist places in its track stack: reads the time axis from
/// the `TimelineView` env.
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project) {
    let bars = project.bars();

    // The read-out: tempo and signature where the playhead is (the song's, in song mode).
    let playhead = if app.session.song_mode { app.transport.tick } else { 0.0 };
    let there = bars.at(playhead.max(0.0) as Tick);
    Text::new(format!("{:.1} BPM  {}/{}", tempo_at(project, playhead), there.beats, there.unit)).show(ui);

    flags(app, ui, project, &bars);

    // The tempo over the times the view shows, between the lowest and the highest of it, read every few points of
    // the view's zoom.
    let readings: Vec<(craft::time::Tick, f64)> = time_axis(&Env::of(ui).view())
        .map(|axis| {
            let (from, span) = (axis.visible.start.seconds(), axis.visible.duration.seconds().max(0.0));
            let steps = (span * axis.view.points_per_second / f64::from(STEP_PX)).ceil().clamp(1.0, f64::from(u32::MAX)) as u32;
            (0..=steps)
                .map(|n| craft::time::Tick::from_seconds_f64(from + span * f64::from(n) / f64::from(steps)))
                .map(|at| (at, tempo_at(project, f64::from(grid::app_tick(at).max(0.0)))))
                .collect()
        })
        .unwrap_or_default();
    let (low, high) = readings.iter().fold((f64::MAX, f64::MIN), |(low, high), (_, bpm)| (low.min(*bpm), high.max(*bpm)));
    let position = |bpm: f64| if high - low < 1e-6 { 0.5 } else { ((bpm - low) / (high - low)) as f32 };
    let trace: Vec<(craft::time::Tick, f32)> = readings.iter().map(|(at, bpm)| (*at, position(*bpm))).collect();
    let line = ValueLineInfo::new(&trace, &[], "playlist.tempo.line").name("Tempo").trace(&trace);
    let lane = ClipLane::new(&[]).tool(None).lines(&no_clip_line, Some(line)).automation_key("playlist.tempo").tooltip(LANE_HINT).show(ui);

    // The lane's menu, at the time it was opened at: the lane holds it while the menu is open.
    #[cfg(test)]
    if lane.events.context.is_some() || lane.context_held.is_some() {
        eprintln!(
            "DIAG the_lane_shows_adds_moves_and_changes_signatures_and_adds_tempo_changes: context {:?} held {:?}",
            lane.events.context.as_ref().map(|c| &c.0),
            lane.context_held
        );
    }
    let Some((_, Some(at))) = &lane.context_held else { return };
    let at = grid::app_tick(*at).max(0.0) as Tick;
    Menu::context("Tempo", &lane.response).show(ui, |ui, _| {
        if MenuItem::new("Add signature change here…").automation_key("playlist.tempo.menu.signature").show(ui).ran {
            let s = bars.at(at);
            app.ask("Time signature", &format!("{}/{}", s.beats, s.unit), "marker.signature", json!({"tick": at}));
        }
        if MenuItem::new("Add tempo change here").automation_key("playlist.tempo.menu.tempo").show(ui).ran {
            // On the beat it was opened in.
            let s = bars.at(at);
            app.exec("playlist.tempoChange", json!({"tick": at - s.offset(at) % s.beat.max(1)}));
        }
        Divider::horizontal().show(ui);
        if MenuItem::new("Edit tempo curve…").automation_key("playlist.tempo.menu.edit").show(ui).ran {
            app.exec("playlist.editTempo", json!({}));
        }
    });
}

/// The signature flags: the project's own at the start, which only a double click or its menu
/// changes, then one per signature marker, dragged by bars.
fn flags(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project, bars: &Bars) {
    let flag = |id: MarkerId, tick: Tick, name: String| craft::timeline::Marker {
        id,
        start: grid::tick(tick as f32),
        name,
        color: markerlane::color(MarkerKind::Signature),
        ..craft::timeline::Marker::default()
    };
    let own = flag(OWN, 0, format!("{}/{}", bars.base.beats, bars.base.unit));
    let changes = project.markers.iter().enumerate().filter(|(_, m)| m.kind == MarkerKind::Signature);
    let shown: Vec<craft::timeline::Marker> = std::iter::once(own).chain(changes.map(|(i, m)| flag(MarkerId(i as u64), m.tick, m.name.clone()))).collect();
    let targets = markerlane::song_targets(project, Snap::Bar, false);
    let out =
        MarkerStrip::new("Time signatures", &shown).gestures(MarkerGestures::Point).marker_keys(FLAGS).fixed(&[OWN]).snap(&targets).tooltip(FLAG_HINT).show(ui);
    let name_of = |id: MarkerId| shown.iter().find(|m| m.id == id).map(|m| m.name.clone());
    for edit in &out.edits {
        if let MarkerEdit::Open(id) = edit
            && let Some(name) = name_of(*id)
        {
            change(app, *id, &name);
        }
    }
    // One undo step a drag, applied on its release; a press that never moved commits no span.
    if let Some(EditEvent::Commit { after, .. }) = &out.span
        && let Ok(i) = usize::try_from(after.id.0)
        && let Some(to) = moved_to(project, bars, i, grid::app_tick(after.start).max(0.0) as Tick)
    {
        app.exec("marker.set", json!({"marker": i, "tick": to}));
    }
    // The strip holds the flag a right-click named for as long as the menu it opened stays open.
    let Some(id) = out.context_held else { return };
    let Some(name) = name_of(id) else { return };
    Menu::context("Time signature", &out.response).show(ui, |ui, _| {
        if MenuItem::new("Change…").automation_key(format!("{FLAGS}.menu.edit")).show(ui).ran {
            change(app, id, &name);
        }
        if id != OWN && MenuItem::new("Delete").automation_key(format!("{FLAGS}.menu.delete")).show(ui).ran {
            app.exec("marker.remove", json!({"marker": id.0}));
        }
    });
}

/// Asks for another signature for flag `id`: the project's own, or the change it is.
fn change(app: &mut LoopcraftApp, id: MarkerId, name: &str) {
    if id == OWN {
        app.ask("Time signature", name, "pattern.timeSignature", json!({}));
    } else {
        app.ask("Time signature", name, "marker.set", json!({"marker": id.0}));
    }
}

/// Where the signature change `i`, dropped at `tick`, moves: to the bar line of the signature
/// before it nearest `tick`, after that one's own first bar and before the next change, so that a
/// drag passes no other change (and replaces none). `None` when it stays where it is.
fn moved_to(project: &Project, bars: &Bars, i: usize, tick: Tick) -> Option<Tick> {
    let marker = project.markers.get(i).filter(|m| m.kind == MarkerKind::Signature)?;
    let before = bars.at(marker.tick.saturating_sub(1));
    let next = project.markers.iter().skip(i + 1).find(|m| m.kind == MarkerKind::Signature).map_or(Tick::MAX, |m| m.tick);
    let (first, last) = (before.tick.saturating_add(before.len), before.floor(next.saturating_sub(1)));
    let to = before.floor(tick.saturating_add(before.len / 2)).clamp(first, last.max(first));
    (to != marker.tick && to < next).then_some(to)
}

#[cfg(test)]
mod tests {
    use loopcraft_engine::Session;
    use loopcraft_project::MarkerKind;
    use serde_json::json;

    use crate::rig::Rig;

    #[test]
    fn the_lane_shows_adds_moves_and_changes_signatures_and_adds_tempo_changes() {
        crate::rig::scratch_data();
        let mut session = Session::default();
        session.view.browser = false;
        session.execute("playlist.addClip", &json!({"start": 0, "len": 3072})).unwrap();
        session.execute("transport.mode", &json!({"mode": "song"})).unwrap();
        let mut rig = Rig::with(session, 0.25);
        let signatures = |rig: &Rig| {
            let markers = &rig.app().session.project.markers;
            markers.iter().filter(|m| m.kind == MarkerKind::Signature).map(|m| (m.tick, m.name.clone())).collect::<Vec<_>>()
        };
        // The key in the tool strip switches the lane on: it lies between the ruler and the first track.
        assert!(!rig.has("playlist.tempo"));
        rig.click("playlist.tempoLane");
        eprintln!(
            "DIAG the_lane_shows_adds_moves_and_changes_signatures_and_adds_tempo_changes: lane_on {} keys {:?}",
            rig.app().session.view.arrange.tempo_lane,
            rig.keys("playlist.")
        );
        let (lane, ruler, ppt) = (rig.rect("playlist.tempo"), rig.rect("playlist.ruler"), rig.app().playlist.px_per_tick());
        assert!(rig.app().session.view.arrange.tempo_lane);
        assert!(lane.top() >= ruler.bottom() - 0.5 && lane.bottom() <= rig.rect("playlist.track0.name").top() + 0.5, "{lane:?} {ruler:?}");
        // A right-click in the fourth bar asks for a signature, which goes to the nearest bar line.
        let at = egui::pos2(lane.left() + 1200.0 * ppt, lane.center().y);
        rig.pick(at, "playlist.tempo.menu", "signature");
        let base = rig.app().session.project.bars().base;
        assert_eq!(rig.value("prompt.text"), Some(format!("{}/{}", base.beats, base.unit)), "the signature prompt opens on the one in force there");
        rig.text("3/4");
        rig.key("Enter");
        assert_eq!(signatures(&rig), [(1152, "3/4".to_string())]);
        // Its flag is dragged by bars: two bars of 4/4 on. It is one step to undo.
        assert!(!rig.has("playlist.marker.0"), "the lane shows it, not the marker lane");
        let flag = rig.rect("playlist.tempo.signature.marker.0").center();
        rig.drag(flag, flag + egui::vec2(2.0 * 384.0 * ppt, 0.0));
        assert_eq!(signatures(&rig), [(1920, "3/4".to_string())]);
        rig.run("edit.undo", json!({}));
        assert_eq!(signatures(&rig), [(1152, "3/4".to_string())]);
        // A drag back past the song's start stops after the first bar of the signature before it.
        let flag = rig.rect("playlist.tempo.signature.marker.0").center();
        rig.drag(flag, flag - egui::vec2(1152.0 * ppt, 0.0));
        assert_eq!(signatures(&rig), [(384, "3/4".to_string())]);
        rig.run("edit.undo", json!({}));
        // A double-click types another signature; the flag at the start is the project's own.
        rig.double_click("playlist.tempo.signature.marker.0");
        rig.text("7/8");
        rig.key("Enter");
        rig.double_click(&format!("playlist.tempo.signature.marker.{}", super::OWN.0));
        rig.text("2/4");
        rig.key("Enter");
        let project = rig.app().session.project.clone();
        assert_eq!(((project.beats_per_bar, project.beat_unit), signatures(&rig)), ((2, 4), vec![(1152, "7/8".to_string())]));
        // A tempo change lands on the beat that was clicked, on a tempo clip made for it over the song's bars; the editor opens on that clip.
        let at = egui::pos2(lane.left() + 1400.0 * ppt, lane.center().y);
        rig.pick(at, "playlist.tempo.menu", "tempo");
        let project = rig.app().session.project.clone();
        assert_eq!((project.automation.len(), project.automation[0].points.iter().map(|p| p.tick).collect::<Vec<_>>()), (1, vec![0, 1392, 3168]));
        rig.pick(at, "playlist.tempo.menu", "edit");
        assert_eq!(rig.app().session.view.automation.clip, Some(0));
        rig.run("automation.edit", json!({"open": false}));
        // The flag's own menu deletes the change; switched off, the lane is gone and a change is a marker of the ruler.
        let flag = rig.rect("playlist.tempo.signature.marker.0").center();
        rig.pick(flag, "playlist.tempo.signature.menu", "delete");
        assert_eq!(signatures(&rig), []);
        rig.run("marker.signature", json!({"bar": 3, "name": "5/4"}));
        rig.click("playlist.tempoLane");
        assert!(!rig.has("playlist.tempo") && rig.has("playlist.marker.0"));
    }
}
