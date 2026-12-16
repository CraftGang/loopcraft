//! Arrangements: several versions of the song in one project, each with playlist tracks, clips and
//! markers of its own over the patterns, channels and mixer they share. The playlist shows the
//! current one, and song playback and export play it ([`loopcraft_project::Arrangement`]).

use std::collections::{BTreeMap, BTreeSet};

use loopcraft_project::{Arrangement, Clip, MAX_ARRANGEMENTS, MAX_TICK, Marker, MarkerKind, Tick, Track};
use serde_json::{Value, json};

use crate::commands::{Command, cmd, fits_track, index, missing, text};
use crate::{Error, Result, Session};

pub const COMMANDS: &[Command] = &[
    cmd("arrangement.add", "Add arrangement", "", "", "name? (an empty one after the current one, which it becomes)", add),
    cmd("arrangement.clone", "Clone arrangement", "", "", "arrangement? (the current one when omitted; the copy follows it and becomes current)", clone),
    cmd(
        "arrangement.append",
        "Append arrangement",
        "",
        "",
        "arrangement (copy its clips and markers to the end of the current arrangement, keeping the source)",
        append,
    ),
    cmd("arrangement.select", "Switch arrangement", "", "", "arrangement (the one the playlist shows and the song plays)", select),
    cmd("arrangement.rename", "Rename arrangement", "", "", "arrangement? (the current one when omitted), name", rename),
    cmd("arrangement.remove", "Delete arrangement", "", "", "arrangement? (the current one when omitted; the last one stays)", remove),
    cmd("arrangement.move", "Move arrangement", "", "", "arrangement? (the current one when omitted), to (its new place in the list)", move_to),
];

/// The arrangement `p` names, which must exist: the current one when it names none.
fn place(s: &Session, p: &Value) -> Result<usize> {
    let i = index(p, "arrangement", s.project.arrangement)?;
    if i < s.project.arrangements.len() { Ok(i) } else { Err(missing("arrangement", i)) }
}

fn name(p: &Value) -> Option<String> {
    text(p, "name").map(|n| n.chars().take(64).collect())
}

/// Puts `arrangement` after the current one and makes it current.
fn insert(s: &mut Session, arrangement: Arrangement) -> Result<Value> {
    if s.project.arrangements.len() >= MAX_ARRANGEMENTS {
        return Err(Error::BadParam(format!("a project holds {MAX_ARRANGEMENTS} arrangements at most")));
    }
    let project = s.edit();
    let at = project.arrangement + 1;
    project.arrangements.insert(at, arrangement);
    project.switch_arrangement(at);
    Ok(json!({"arrangement": at}))
}

fn add(s: &mut Session, p: &Value) -> Result<Value> {
    let name = name(p).unwrap_or_else(|| format!("Arrangement {}", s.project.arrangements.len() + 1));
    insert(s, Arrangement::new(name))
}

fn clone(s: &mut Session, p: &Value) -> Result<Value> {
    let i = place(s, p)?;
    let mut copy = s.project.arrangement_at(i).ok_or_else(|| missing("arrangement", i))?;
    copy.name = name(p).unwrap_or_else(|| format!("{} (copy)", copy.name).chars().take(64).collect());
    insert(s, copy)
}

fn append(s: &mut Session, p: &Value) -> Result<Value> {
    let i = index(p, "arrangement", s.project.arrangement)?;
    if i == s.project.arrangement {
        return Err(Error::BadParam("'arrangement' must name another arrangement".into()));
    }
    let source = s.project.arrangements.get(i).ok_or_else(|| missing("arrangement", i))?;
    let at = s.project.clips.iter().map(Clip::end).fold(s.project.song_len(), Tick::max);
    if source.clips.is_empty() && source.markers.is_empty() {
        return Ok(json!({"arrangement": s.project.arrangement, "start": at, "clips": 0}));
    }
    let too_long = || Error::BadParam("the arrangement would extend past the timeline".into());
    let signatures = |markers: &[Marker]| markers.iter().filter(|m| m.kind == MarkerKind::Signature).map(|m| m.tick).collect::<BTreeSet<_>>();
    let destination_signatures = signatures(&s.project.markers);
    // Join after the destination's last signature change, so no later change of its own shifts the copy.
    let at = destination_signatures.last().map_or(at, |&last| at.max(last));
    let destination = *s.project.bars().at(at);
    let source_meter = s.project.bars_for(&source.markers).base;
    let change_meter = (source_meter.beats, source_meter.unit) != (destination.beats, destination.unit);
    // A signature change starts on a bar line: joining on one keeps the copied changes and the clips
    // after them on the source's bar lines.
    let at = if change_meter || !signatures(&source.markers).is_empty() { destination.ceil(at) } else { at };
    // The copy's own meter would replace a destination change at the join: start a bar after it instead.
    let at = if change_meter && destination_signatures.contains(&at) { destination.ceil(at.saturating_add(1)) } else { at };
    let shift = |tick: Tick| tick.checked_add(at).filter(|&t| t <= MAX_TICK).ok_or_else(too_long);
    let mut tracks = s.project.tracks.len();
    let mut clips = source.clips.clone();
    let used: BTreeSet<_> = s.project.clips.iter().filter(|c| c.audio.frozen != 0).map(|c| c.audio.freeze_instance).collect();
    let mut available = (1..=u32::MAX).filter(|id| !used.contains(id));
    let mut instances = BTreeMap::new();
    for clip in &mut clips {
        fits_track(&s.project, clip.track, &clip.source)?;
        clip.start = shift(clip.start)?;
        tracks = tracks.max(clip.track + 1);
        if clip.audio.frozen != 0 {
            // Keep each render with its originals, even when another copy uses the same channel.
            let instance = instances.entry(clip.audio.freeze_instance).or_insert_with(|| available.next());
            clip.audio.freeze_instance = instance.ok_or_else(|| Error::BadParam("no freeze instance available".into()))?;
        }
    }
    let mut markers = source.markers.clone();
    for marker in &mut markers {
        // An end at zero has no effect in the source. Keep its label without cutting off the copy.
        if marker.kind == MarkerKind::End && marker.tick == 0 {
            marker.kind = MarkerKind::Plain;
        }
        marker.tick = shift(marker.tick)?;
        if marker.kind == MarkerKind::Jump {
            marker.to = shift(marker.to)?;
        }
    }
    if change_meter && !markers.iter().any(|m| m.kind == MarkerKind::Signature && m.tick == at) {
        markers.push(Marker::signature(at, source_meter.beats, source_meter.unit));
    }
    // An explicit end would otherwise stop playback just as the copy starts.
    let end = markers.iter().find(|m| m.kind == MarkerKind::End && m.tick > at).map(|m| m.tick).or_else(|| clips.iter().map(Clip::end).max()).unwrap_or(at);
    if end > MAX_TICK {
        return Err(too_long());
    }
    let project = s.edit();
    project.tracks.resize_with(tracks, Track::default);
    let from = project.clips.len();
    project.clips.extend(clips);
    crate::workspace::fresh_groups(&mut project.clips, from);
    let mut moved_ends = BTreeSet::new();
    for marker in &mut project.markers {
        if marker.kind == MarkerKind::End && marker.tick > 0 && marker.tick < end {
            moved_ends.insert(marker.tick);
            marker.tick = end;
        }
    }
    for jump in project.markers.iter_mut().filter(|m| m.kind == MarkerKind::Jump && moved_ends.contains(&m.to)) {
        jump.to = end;
    }
    project.markers.extend(markers);
    project.markers.sort_by_key(|m| m.tick);
    project.settle_signatures();
    Ok(json!({"arrangement": project.arrangement, "start": at, "clips": project.clips.len() - from}))
}

fn select(s: &mut Session, p: &Value) -> Result<Value> {
    if p.get("arrangement").is_none() {
        return Err(Error::BadParam("'arrangement' is required".into()));
    }
    let i = place(s, p)?;
    if i != s.project.arrangement {
        s.edit().switch_arrangement(i);
    }
    Ok(json!({"arrangement": i}))
}

fn rename(s: &mut Session, p: &Value) -> Result<Value> {
    let i = place(s, p)?;
    let name = name(p).ok_or_else(|| Error::BadParam("'name' is required".into()))?;
    if let Some(a) = s.edit().arrangements.get_mut(i) {
        a.name = name;
    }
    Ok(json!({"arrangement": i}))
}

fn remove(s: &mut Session, p: &Value) -> Result<Value> {
    let i = place(s, p)?;
    let count = s.project.arrangements.len();
    if count < 2 {
        return Err(Error::BadParam("a project keeps one arrangement at least".into()));
    }
    let project = s.edit();
    // The current one goes after the playlist has moved on to its neighbour.
    if i == project.arrangement {
        project.switch_arrangement(if i + 1 < count { i + 1 } else { i - 1 });
    }
    project.arrangements.remove(i);
    if project.arrangement > i {
        project.arrangement -= 1;
    }
    Ok(json!({"arrangement": project.arrangement}))
}

fn move_to(s: &mut Session, p: &Value) -> Result<Value> {
    let from = place(s, p)?;
    let to = p.get("to").map(|_| index(p, "to", 0)).transpose()?.ok_or_else(|| Error::BadParam("'to' (a place in the list) is required".into()))?;
    let project = s.edit();
    let to = to.min(project.arrangements.len() - 1);
    let moved = project.arrangements.remove(from);
    project.arrangements.insert(to, moved);
    // The current one stays current, wherever the move leaves it.
    let current = project.arrangement;
    project.arrangement = match current {
        _ if current == from => to,
        _ if from < current && current <= to => current - 1,
        _ if to <= current && current < from => current + 1,
        _ => current,
    };
    Ok(json!({"arrangement": to}))
}

#[cfg(test)]
mod tests {
    use loopcraft_audio::{PlayMode, render_offline};
    use loopcraft_project::{ClipSource, Project};

    use super::*;

    fn run(s: &mut Session, id: &str, p: Value) -> Value {
        s.execute(id, &p).unwrap_or_else(|e| panic!("{id} {p}: {e}"))
    }

    fn names(s: &Session) -> Vec<&str> {
        s.project.arrangements.iter().map(|a| a.name.as_str()).collect()
    }

    #[test]
    fn arrangements_are_added_cloned_switched_and_each_plays_its_own() {
        let mut s = Session::default();
        run(&mut s, "file.openDemo", json!({}));
        let (clips, markers) = (s.project.clips.clone(), s.project.markers.clone());
        assert_eq!(run(&mut s, "arrangement.clone", json!({}))["arrangement"], 1);
        assert_eq!((names(&s), s.project.clips == clips), (vec!["Arrangement 1", "Arrangement 1 (copy)"], true));
        // The copy is edited apart from the original: the first clip goes, and a marker comes.
        run(&mut s, "playlist.removeClips", json!({"clips": [0]}));
        run(&mut s, "marker.add", json!({"tick": 384, "name": "Edit"}));
        assert_eq!(run(&mut s, "arrangement.select", json!({"arrangement": 0}))["arrangement"], 0);
        assert_eq!((s.project.clips == clips, s.project.markers == markers), (true, true), "the original is as it was");
        // A pattern deleted is gone from every arrangement's clips; the rest follow it to its place.
        let of = |s: &Session, index| s.project.all_clips().filter(|c| c.source == ClipSource::Pattern { index }).count();
        let (first, second, all) = (of(&s, 0), of(&s, 1), s.project.all_clips().count());
        assert!(first > s.project.clips.iter().filter(|c| c.source == ClipSource::Pattern { index: 0 }).count() && second > 0);
        run(&mut s, "pattern.remove", json!({"pattern": 0}));
        assert_eq!((s.project.all_clips().count(), of(&s, 0)), (all - first, second));
        assert!((*s.project).clone().sanitise().is_empty());
        // Song playback and export follow the current one: an empty arrangement plays nothing.
        let song = |s: &Session| render_offline(s.project.clone(), s.bank(), 8000, PlayMode::Song, 0.0).frames();
        let full = song(&s);
        run(&mut s, "arrangement.add", json!({"name": "Sketch"}));
        assert_eq!((names(&s)[1], s.project.arrangement, s.project.clips.len(), song(&s)), ("Sketch", 1, 0, 0));
        assert!(full > 0);
        // Each is one step to undo.
        run(&mut s, "edit.undo", json!({}));
        assert_eq!((s.project.arrangements.len(), s.project.arrangement), (2, 0));
        assert_eq!(s.inspect()["project"]["arrangements"][1]["name"], "Arrangement 1 (copy)");
    }

    #[test]
    fn append_keeps_both_arrangements_through_save_and_undo() {
        let mut s = Session::default();
        let bar = s.project.bars().at(0).len;
        run(&mut s, "playlist.addClip", json!({"start": 0, "len": 4 * bar}));
        run(&mut s, "marker.add", json!({"tick": 2 * bar, "kind": "end"}));
        let last = s.project.tracks.len();
        run(&mut s, "arrangement.add", json!({}));
        run(&mut s, "playlist.insertTrack", json!({}));
        for (track, start) in [(1, 0), (last, 2 * bar)] {
            run(&mut s, "playlist.addClip", json!({"track": track, "start": start, "pattern": 0, "len": bar}));
        }
        run(&mut s, "playlist.group", json!({"clips": [0, 1]}));
        run(&mut s, "marker.add", json!({"tick": 2 * bar, "kind": "jump", "to": 0}));
        let source = s.project.arrangement_at(1).unwrap();
        run(&mut s, "arrangement.select", json!({"arrangement": 0}));
        let before = s.project.clone();
        run(&mut s, "arrangement.append", json!({"arrangement": 1}));
        let mut opened: Project = serde_json::from_str(&serde_json::to_string(&*s.project).unwrap()).unwrap();
        assert!(opened.sanitise().is_empty());
        assert_eq!(opened.arrangement, 0);
        assert_eq!(opened.patterns, before.patterns);
        assert_eq!(opened.clips.len(), 3);
        assert_eq!(opened.clips[0], before.clips[0]);
        for (clip, original) in opened.clips[1..].iter().zip(&source.clips) {
            assert_eq!((clip.track, clip.start, &clip.source), (original.track, 4 * bar + original.start, &original.source));
            assert_ne!(clip.group, 0);
            assert_ne!(clip.group, original.group);
        }
        assert_eq!(opened.clips[1].group, opened.clips[2].group);
        assert_eq!((opened.markers[0].tick, opened.markers[0].to), (6 * bar, 4 * bar));
        assert_eq!(opened.song_len(), 7 * bar);
        assert!(opened.switch_arrangement(1));
        assert_eq!(opened.arrangement_at(1).unwrap(), source);
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(s.project, before);
    }

    #[test]
    fn append_starts_the_source_in_its_own_meter() {
        for short_by in [0, 24] {
            let mut s = Session::default();
            run(&mut s, "marker.signature", json!({"bar": 2, "numerator": 3, "denominator": 4}));
            let join = s.project.bars().bar_tick(4);
            run(&mut s, "playlist.addClip", json!({"start": 0, "len": join - short_by}));
            run(&mut s, "arrangement.add", json!({}));
            let third_bar = s.project.bars().bar_tick(2);
            for start in [0, third_bar] {
                run(&mut s, "playlist.addClip", json!({"start": start}));
            }
            run(&mut s, "arrangement.select", json!({"arrangement": 0}));
            assert_eq!(run(&mut s, "arrangement.append", json!({"arrangement": 1}))["start"], join);
            let bars = s.project.bars();
            assert_eq!((bars.at(join - 1).beats, bars.at(join).beats), (3, 4));
            assert_eq!(bars.locate(s.project.clips[1].start), (4, 0, 0));
            assert_eq!(bars.locate(s.project.clips[2].start), (6, 0, 0));
        }
    }

    #[test]
    fn append_keeps_later_signature_changes_on_bar_lines() {
        let mut s = Session::default();
        let join = s.project.bars().bar_tick(4);
        run(&mut s, "playlist.addClip", json!({"start": 0, "len": join - 96}));
        run(&mut s, "arrangement.add", json!({}));
        run(&mut s, "marker.signature", json!({"bar": 2, "numerator": 3, "denominator": 4}));
        run(&mut s, "playlist.addClip", json!({"start": s.project.bars().bar_tick(2)}));
        run(&mut s, "arrangement.select", json!({"arrangement": 0}));
        assert_eq!(run(&mut s, "arrangement.append", json!({"arrangement": 1}))["start"], join);
        let mut opened: Project = serde_json::from_str(&serde_json::to_string(&*s.project).unwrap()).unwrap();
        assert!(opened.sanitise().is_empty());
        let bars = opened.bars();
        let signature = opened.markers.iter().find(|m| m.kind == MarkerKind::Signature).map(|m| m.tick);
        assert_eq!(signature.map(|t| bars.locate(t)), Some((5, 0, 0)));
        assert_eq!((bars.at(join + bars.at(join).len).beats, bars.locate(opened.clips[1].start)), (3, (6, 0, 0)));
    }

    #[test]
    fn append_follows_a_destination_signature_after_its_last_clip() {
        let mut s = Session::default();
        run(&mut s, "playlist.addClip", json!({"start": 0, "len": s.project.bars().bar_tick(4)}));
        run(&mut s, "marker.signature", json!({"bar": 6, "numerator": 3, "denominator": 4}));
        let three_four = s.project.bars().bar_tick(5);
        run(&mut s, "arrangement.add", json!({}));
        run(&mut s, "marker.signature", json!({"bar": 3, "numerator": 5, "denominator": 4}));
        run(&mut s, "playlist.addClip", json!({"start": s.project.bars().bar_tick(2)}));
        run(&mut s, "arrangement.select", json!({"arrangement": 0}));
        // The 3/4 bar stays, and the copy starts in its own 4/4 on the bar line after it.
        assert_eq!(run(&mut s, "arrangement.append", json!({"arrangement": 1}))["start"], three_four + 288);
        let mut opened: Project = serde_json::from_str(&serde_json::to_string(&*s.project).unwrap()).unwrap();
        assert!(opened.sanitise().is_empty());
        let signatures: Vec<_> = opened.markers.iter().filter(|m| m.kind == MarkerKind::Signature).map(|m| (m.tick, m.numerator)).collect();
        let clip = opened.clips[1].start;
        assert_eq!(signatures, [(three_four, 3), (three_four + 288, 4), (clip, 5)]);
        assert_eq!(opened.bars().locate(clip), (8, 0, 0));
    }

    #[test]
    fn append_respects_locked_tracks_and_extends_the_song_end() {
        let mut s = Session::default();
        run(&mut s, "marker.add", json!({"tick": 384, "kind": "end"}));
        run(&mut s, "marker.add", json!({"tick": 96, "kind": "jump", "to": 384}));
        run(&mut s, "playlist.track", json!({"track": 1, "locked": true}));
        run(&mut s, "arrangement.add", json!({}));
        run(&mut s, "playlist.addClip", json!({"track": 1, "start": 96, "len": 384}));
        run(&mut s, "arrangement.select", json!({"arrangement": 0}));
        let before = s.project.clone();
        let history = s.history();
        for p in [json!({}), json!({"arrangement": 0}), json!({"arrangement": 1}), json!({"arrangement": 2})] {
            assert!(s.execute("arrangement.append", &p).is_err());
        }
        assert_eq!(s.project, before);
        assert_eq!(s.history(), history);
        run(&mut s, "playlist.track", json!({"track": 1, "locked": false}));
        run(&mut s, "arrangement.append", json!({"arrangement": 1}));
        assert_eq!((s.project.clips[0].start, s.project.song_len()), (480, 864));
        assert_eq!(s.project.markers[0].to, 864);
    }

    #[test]
    fn append_refuses_to_collapse_positions_at_the_timeline_limit() {
        let mut s = Session::default();
        run(&mut s, "playlist.addClip", json!({"start": 0, "len": MAX_TICK}));
        run(&mut s, "arrangement.add", json!({}));
        run(&mut s, "marker.add", json!({"tick": 0, "kind": "jump", "to": 1}));
        run(&mut s, "arrangement.select", json!({"arrangement": 0}));
        let before = s.project.clone();
        assert!(s.execute("arrangement.append", &json!({"arrangement": 1})).is_err());
        assert_eq!(s.project, before);
    }

    #[test]
    fn a_jump_marker_follows_the_marker_it_goes_to_and_jumps_wait_for_their_line() {
        let mut s = Session::default();
        run(&mut s, "marker.add", json!({"tick": 384, "name": "Chorus"}));
        run(&mut s, "marker.add", json!({"tick": 1536, "name": "Again", "kind": "jump", "to": 384}));
        let jump = |s: &Session| s.project.markers.iter().find(|m| m.kind == MarkerKind::Jump).map(|m| (m.tick, m.to));
        assert_eq!(jump(&s), Some((1536, 384)));
        // Moved, the marker takes the jump to it along; space put in before both moves both.
        run(&mut s, "marker.set", json!({"marker": 0, "tick": 768}));
        assert_eq!(jump(&s), Some((1536, 768)));
        run(&mut s, "playlist.insertSpace", json!({"tick": 0, "len": 384}));
        assert_eq!(jump(&s), Some((1920, 1152)));
        // Another kind names no place.
        run(&mut s, "marker.set", json!({"marker": 1, "kind": "skip"}));
        assert_eq!((s.project.markers[1].kind, s.project.markers[1].to), (MarkerKind::Skip, 0));
        assert!(s.execute("marker.set", &json!({"marker": 1, "kind": "teleport"})).is_err());
        // The line a jump waits for is the project's, one step to undo.
        assert_eq!(run(&mut s, "playlist.quantizeJumps", json!({"value": "bar"}))["value"], "bar");
        assert!(s.execute("playlist.quantizeJumps", &json!({"value": "3bars"})).is_err());
        run(&mut s, "edit.undo", json!({}));
        assert_eq!(s.project.jumps, loopcraft_project::perform::Quantize::None);
        assert!((*s.project).clone().sanitise().is_empty());
    }

    #[test]
    fn arrangements_are_renamed_moved_and_deleted_and_one_always_stays() {
        let mut s = Session::default();
        run(&mut s, "arrangement.add", json!({"name": "B"}));
        run(&mut s, "arrangement.add", json!({"name": "C"}));
        run(&mut s, "marker.add", json!({"tick": 0, "name": "in C", "kind": "stop"}));
        run(&mut s, "arrangement.rename", json!({"arrangement": 0, "name": "A"}));
        // C, the current one, moves to the front and stays current.
        run(&mut s, "arrangement.move", json!({"to": 0}));
        assert_eq!((names(&s), s.project.arrangement), (vec!["C", "A", "B"], 0));
        run(&mut s, "arrangement.move", json!({"arrangement": 2, "to": 0}));
        assert_eq!((names(&s), s.project.arrangement), (vec!["B", "C", "A"], 1));
        assert_eq!(s.project.markers[0].kind, MarkerKind::Stop);
        // Deleting the current one shows its neighbour; the last one stays.
        run(&mut s, "arrangement.remove", json!({}));
        assert_eq!((names(&s), s.project.arrangement, s.project.markers.len()), (vec!["B", "A"], 1, 0));
        run(&mut s, "arrangement.remove", json!({"arrangement": 0}));
        assert_eq!((names(&s), s.project.arrangement), (vec!["A"], 0));
        assert!(s.execute("arrangement.remove", &json!({})).is_err() && s.execute("arrangement.select", &json!({"arrangement": 3})).is_err());
        assert!(s.execute("arrangement.rename", &json!({})).is_err() && s.execute("arrangement.move", &json!({})).is_err());
        assert!((*s.project).clone().sanitise().is_empty());
    }
}
