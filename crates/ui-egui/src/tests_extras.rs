//! The playlist's track heights by Alt+wheel and its marker lane; the browser's favourites, tags,
//! Back and Collapse all.

use egui::{pos2, vec2};
use loopcraft_engine::{Session, library};
use serde_json::json;

use crate::browser::model::Tab;
use crate::rig::{Rig, scratch_data};

/// A sixtieth of a second a frame: the notches of one request are one turn of the wheel.
const STEP: f32 = 1.0 / 60.0;

fn heights(rig: &Rig) -> Vec<f32> {
    rig.app().session.project.tracks.iter().map(|track| track.height).collect()
}

#[test]
fn alt_wheel_sets_a_tracks_height_one_undo_step_a_turn_and_a_short_track_keeps_one_line() {
    let mut rig = Rig::with(Session::default(), STEP);
    let name = rig.rect("playlist.track2.name").center();
    // Three notches up over the header: 18 points taller, one undo step.
    rig.send("ui.scroll", json!({"x": name.x, "y": name.y, "dy": 120.0, "alt": true}));
    assert_eq!(heights(&rig)[1..4], [48.0, 66.0, 48.0]);
    rig.run("edit.undo", json!({}));
    assert!(heights(&rig).iter().all(|h| *h == 48.0));
    // Over the grid too, and without Alt the wheel scrolls instead.
    let grid = rig.rect("playlist.grid");
    let row = pos2(grid.center().x, rig.rect("playlist.track0.name").center().y);
    rig.send("ui.scroll", json!({"x": row.x, "y": row.y, "dy": -40.0, "alt": true}));
    assert_eq!(heights(&rig)[0], 42.0);
    rig.send("ui.scroll", json!({"x": row.x, "y": row.y, "dy": -40.0}));
    assert_eq!(heights(&rig)[0], 42.0, "no Alt, no height");
    rig.send("ui.scroll", json!({"x": row.x, "y": row.y, "dy": 400.0}));
    eprintln!(
        "DIAG alt_wheel_sets_a_tracks_height_one_undo_step_a_turn_and_a_short_track_keeps_one_line: before shift: {:?} name {name:?} track2 now {:?}",
        &heights(&rig)[..4],
        rig.rect("playlist.track2.name").center()
    );
    // Alt+Shift: every track, to the height of the one under the pointer and a notch more; held to the least.
    rig.send("ui.scroll", json!({"x": name.x, "y": name.y, "dy": 40.0, "alt": true, "shift": true}));
    assert!(heights(&rig).iter().all(|h| *h == 54.0), "{:?}", heights(&rig));
    rig.run("playlist.trackHeight", json!({"height": 54.0}));
    let top = rig.rect("playlist.track0.name").center();
    rig.send("ui.scroll", json!({"x": top.x, "y": top.y, "dy": -40.0 * 10.0, "alt": true}));
    assert_eq!(heights(&rig)[0], 16.0);

    // The menu key opens the track's menu, whose heights are the named ones.
    rig.click("playlist.track1.more");
    rig.click("playlist.track1.menu.height");
    rig.click("playlist.track1.menu.large");
    assert_eq!(heights(&rig)[1], 80.0);
}

#[test]
fn a_marker_tab_jumps_the_playhead_and_drags_on_the_grid_in_one_undo_step() {
    let mut rig = Rig::with(Session::default(), STEP);
    assert!(!rig.has("playlist.marker.0"), "no markers, no lane");
    rig.run("marker.add", json!({"tick": 768, "name": "Verse"}));
    rig.click("transport.mode");
    // The lane lies between the ruler and the first track.
    eprintln!(
        "DIAG a_marker_tab_jumps_the_playhead_and_drags_on_the_grid_in_one_undo_step: markers {:?} keys {:?}",
        rig.app().session.project.markers.len(),
        rig.keys("playlist.")
    );
    let tab = rig.rect("playlist.marker.0");
    assert!(tab.top() >= rig.rect("playlist.ruler").bottom() - 0.5 && tab.bottom() <= rig.rect("playlist.track0.name").top() + 0.5);
    rig.click("playlist.marker.0");
    assert_eq!(rig.app().transport.tick, 768.0);
    // Two beats and a little later: on the nearest beat of the grid.
    let beat = rig.app().playlist.px_per_tick() * 96.0;
    let from = tab.center();
    rig.drag(from, from + vec2(2.0 * beat + 3.0, 0.0));
    assert_eq!(rig.app().session.project.markers[0].tick, 960);
    rig.run("edit.undo", json!({}));
    assert_eq!(rig.app().session.project.markers[0].tick, 768, "the whole drag is one step");
    // A right-click opens its menu.
    rig.pick(rig.rect("playlist.marker.0").center(), "playlist.marker.menu", "delete");
    assert!(rig.app().session.project.markers.is_empty());
}

#[test]
fn favourites_are_starred_from_a_menu_or_the_star_and_kept_for_a_new_start() {
    scratch_data();
    let mut rig = Rig::with(Session::default(), STEP);
    rig.h.state_mut().browser.tab = Tab::Plugins;
    rig.h.state_mut().browser.closed.extend(["generators", "presets"]);
    rig.frames(3);
    let reverb = rig.rect("browser.plugin.reverb").center();
    rig.pick(reverb, "browser.plugin.reverb.menu", "addToFavourites");
    // The star shows on the row under the pointer.
    let delay = rig.rect("browser.plugin.delay");
    rig.h.event(egui::Event::PointerMoved(delay.center()));
    rig.frames(3);
    rig.click("browser.plugin.delay.star");
    assert_eq!(library::favorite_items(), ["browser.plugin.reverb", "browser.plugin.delay"]);
    drop(rig);

    // A new start reads them again, and the Favourites tab shows them.
    library::reload();
    let mut rig = Rig::with(Session::default(), STEP);
    rig.click("browser.tab.favorites");
    assert!(rig.has("browser.plugin.reverb") && rig.has("browser.plugin.delay") && !rig.has("browser.plugin.chorus"));
    // Its star takes one off again.
    rig.click("browser.plugin.delay.star");
    assert!(!rig.has("browser.plugin.delay") && rig.has("browser.plugin.reverb"));
}

#[test]
fn the_tags_key_narrows_the_tree_to_what_carries_the_tags_chosen() {
    scratch_data();
    let mut rig = Rig::with(Session::default(), STEP);
    rig.run("browser.tag", json!({"key": "browser.plugin.reverb", "tag": "Space"}));
    rig.run("browser.tag", json!({"key": "browser.plugin.pluck", "tag": "Keys"}));
    assert!(rig.has("browser.pattern0"));
    rig.click("browser.tags");
    rig.click("browser.tags.menu.space");
    assert!(rig.has("browser.plugin.reverb") && !rig.has("browser.plugin.pluck") && !rig.has("browser.pattern0") && !rig.has("browser.addFolder"));
    rig.click("browser.tags");
    rig.click("browser.tags.menu.keys");
    assert!(rig.has("browser.plugin.reverb") && rig.has("browser.plugin.pluck"));
    rig.click("browser.tags");
    rig.click("browser.tags.menu.clear");
    assert!(rig.has("browser.pattern0"));
    // A row's menu ticks a tag on it, from the tags there are.
    rig.pick(rig.rect("browser.pattern0").center(), "browser.pattern0.menu", "tags.keys");
    assert!(library::tags().get("browser.pattern0").is_some_and(|tags| tags == &["Keys"]));
}

#[test]
fn back_returns_to_the_row_selected_before_and_collapse_all_closes_every_folder() {
    let mut rig = Rig::with(Session::default(), STEP);
    let selected = |rig: &Rig| rig.app().browser.cursor.clone();
    rig.click("browser.back");
    assert_eq!(selected(&rig), None, "nothing to go back to");
    rig.click("browser.channel0");
    rig.click("browser.channel2");
    rig.click("browser.channel1");
    assert_eq!(selected(&rig).as_deref(), Some("browser.channel1"));
    rig.click("browser.back");
    assert_eq!(selected(&rig).as_deref(), Some("browser.channel2"));
    rig.click("browser.back");
    assert_eq!(selected(&rig).as_deref(), Some("browser.channel0"));

    rig.click("browser.collapse");
    let folders = rig.keys("browser.folder.");
    assert_eq!(folders, ["browser.folder.project", "browser.folder.plugins", "browser.folder.files"]);
    assert!(!rig.has("browser.channel0"));
    // The options menu shows a tab, and lists what the keys do.
    rig.click("browser.options");
    rig.click("browser.options.menu.plugins");
    assert_eq!(rig.app().browser.tab, Tab::Plugins);
}
