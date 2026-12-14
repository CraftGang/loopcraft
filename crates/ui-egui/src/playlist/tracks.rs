//! Track header data for the playlist's track stack, and the commands its events run.

use craft::behavior::EditEvents;
use craft::timeline::ui::stack::{LOCK, MUTE, TrackEvent};
use craft::timeline::{ActionId, ActionKind, TrackAction, TrackId, TrackInfo, TrackKind};
use craft::ui::contract::{Props as _, Show as _};
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use egui::Ui;
use loopcraft_project::{Project, TRACK_HEIGHTS};
use serde_json::{Value, json};

use super::TrackMenu;
use super::strip::title;
use crate::{LoopcraftApp, gesture, widgets};

/// What a header shows of a track.
struct Row {
    color: [u8; 3],
    muted: bool,
    locked: bool,
    height: f32,
}

/// Owns the track names and actions that each `craft::timeline::TrackInfo` borrows.
pub(super) struct TrackRows {
    names: Vec<String>,
    actions: Vec<[TrackAction<'static>; 2]>,
    rows: Vec<Row>,
}

impl TrackRows {
    /// One `TrackInfo` per track, in the project's track order: the order the stack's cell cursor walks.
    pub(super) fn infos(&self) -> Vec<TrackInfo<'_>> {
        self.rows
            .iter()
            .zip(&self.names)
            .zip(&self.actions)
            .enumerate()
            .map(|(i, ((row, name), actions))| TrackInfo {
                id: TrackId(i as u64),
                kind: TrackKind::Other,
                name,
                height: Some(row.height),
                depth: 0,
                label: None,
                // The padlock shows only while the track is locked, and a click on it unlocks.
                locked: row.locked.then_some(true),
                targeted: None,
                sync_lock: None,
                enabled: None,
                muted: Some(row.muted),
                // Solo is in the track menu, so the header has no Solo column.
                solo: None,
                source_patch: None,
                actions,
                detail: None,
                custom: Some(row.color),
            })
            .collect()
    }
}

/// The name a track's header shows: its own, or `Track <n>`.
fn shown_name(project: &Project, track: usize) -> String {
    match project.tracks.get(track) {
        Some(row) if !row.name.is_empty() => row.name.clone(),
        _ => format!("Track {}", track + 1),
    }
}

/// The rows of the project's tracks; `armed` is the track armed for recording.
pub(super) fn rows(project: &Project, armed: Option<usize>) -> TrackRows {
    let names = (0..project.tracks.len()).map(|i| shown_name(project, i)).collect();
    let actions = (0..project.tracks.len())
        .map(|i| {
            [
                TrackAction::new(ActionId::new("more"), "more", "Track menu: rename, colour, mute, solo, lock, freeze, height, insert, delete, move"),
                TrackAction::new(
                    ActionId::new("arm"),
                    "circle_filled",
                    "Arm this track for recording: audio takes land on it, named after it. One track at a time",
                )
                .on(armed == Some(i))
                .kind(ActionKind::Record),
            ]
        })
        .collect();
    let rows = project.tracks.iter().map(|track| Row { color: track.color, muted: track.muted, locked: track.locked, height: track.height }).collect();
    TrackRows { names, actions, rows }
}

/// Runs the command of a track header event.
pub(super) fn events(app: &mut LoopcraftApp, project: &Project, event: &TrackEvent, track: usize) {
    if event.name_activated {
        app.ask("Rename track", &shown_name(project, track), "playlist.track", json!({"track": track}));
    }
    height_turn(app, &event.height_steps, track);
    match &event.action {
        Some((id, rect, _)) if id.0 == "more" => app.playlist.track_menu = Some(TrackMenu { track, at: *rect, colour: false }),
        Some((id, _, false)) if id.0 == "arm" => {
            app.exec("playlist.armTrack", json!({"track": track}));
        }
        _ => {}
    }
    if let Some(rect) = event.label_menu {
        app.playlist.track_menu = Some(TrackMenu { track, at: rect, colour: true });
    }
}

/// One turn of Alt+wheel over a row, for the row or, with Shift, for every track: the turn's whole notches so
/// far, which the engine counts from the heights the turn found under the turn's merge key, so a turn is one
/// undo step and a cancelled turn (its notches back to none) goes back to where it began.
fn height_turn(app: &mut LoopcraftApp, turn: &EditEvents<(f32, bool)>, track: usize) {
    for ((notches, every), drag) in gesture::steps(turn, "trackHeight") {
        // (A fraction of a notch, as a smooth wheel sends, turns nothing.)
        let mut params = json!({"notches": notches.trunc()});
        if !every {
            params["track"] = json!(track);
        }
        if let Some(key) = drag {
            // Every track goes to the pointed track's height as the turn found it, plus the notches.
            if app.playlist.turn.as_ref().is_none_or(|(held, _)| *held != key) {
                let found = app.session.project.tracks.get(track).map_or(0.0, |row| row.height);
                app.playlist.turn = Some((key.clone(), found));
            }
            if every && let Some((_, found)) = &app.playlist.turn {
                params["height"] = json!(found);
            }
            params["drag"] = json!(key);
        }
        app.exec("playlist.trackHeight", params);
    }
}

/// Runs the mute and lock switch edits that the stack reports as `CollectionEvent::Toggle`. A sweep across
/// several rows is one undo step.
pub(super) fn toggled(app: &mut LoopcraftApp, project: &Project, edit: &craft::behavior::EditEvent<craft::ui::contract::ToggleEdit<craft::timeline::TrackId>>) {
    let mut events = EditEvents::new();
    events.push(edit.clone());
    for (switch, drag) in gesture::steps(&events, "trackSwitch") {
        let track = switch.key.0 as usize;
        let field = match &switch.column {
            column if *column == MUTE => "muted",
            column if *column == LOCK => "locked",
            _ => continue,
        };
        if track >= project.tracks.len() {
            continue;
        }
        let mut params = json!({"track": track, field: switch.on});
        if let Some(key) = drag {
            params["drag"] = json!(key);
        }
        app.exec("playlist.track", params);
    }
}

/// The track's context menu (`playlist.track<i>.menu.<item>`), from a click on its menu key or a secondary
/// click on its header. Opened from the colour strip it holds only the colour rows. The menu is keyed
/// `playlist.track<i>.menu` by the caller that shows it, so a row's own key is its item name.
pub(super) fn menu(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project, track: usize) {
    let Some(row) = project.tracks.get(track) else { return };
    let colour_only = app.playlist.track_menu.as_ref().is_some_and(|open| open.colour);
    let on = |key: &str, value: Value| json!({"track": track, key: value});
    let mut rename = false;
    let mut action: Option<(&'static str, Value)> = None;
    if !colour_only {
        rename = MenuItem::new("Rename…").automation_key("rename").show(ui).ran;
    }
    if let Some(color) = widgets::color_menu(ui, &format!("playlist.track{track}.menu"), row.color) {
        action = Some(("playlist.track", on("color", json!(color))));
    }
    if !colour_only {
        let armed = app.session.view.arrange.armed == Some(track);
        // A frozen track plays one audio clip in place of its clips, which wait behind it.
        let frozen = project.clips.iter().any(|c| c.track == track && c.audio.frozen != 0);
        let freeze = if frozen {
            ("unfreeze", "Unfreeze", "playlist.unfreezeTrack", json!({"track": track}))
        } else {
            ("freeze", "Freeze to audio", "playlist.freezeTrack", json!({"track": track, "background": true}))
        };
        let groups = [
            vec![
                ("mute", if row.muted { "Unmute" } else { "Mute" }, true, "playlist.track", on("muted", json!(!row.muted))),
                ("solo", "Solo", true, "playlist.soloTrack", json!({"track": track})),
                ("arm", "Arm for recording", !armed, "playlist.armTrack", json!({"track": track})),
                ("lock", if row.locked { "Unlock from content" } else { "Lock to content" }, true, "playlist.track", on("locked", json!(!row.locked))),
                (freeze.0, freeze.1, true, freeze.2, freeze.3),
            ],
            vec![
                ("insert", "Insert track above", true, "playlist.insertTrack", json!({"track": track})),
                ("delete", "Delete track", project.tracks.len() > 1, "playlist.deleteTrack", json!({"track": track})),
                ("moveUp", "Move up", track > 0, "playlist.moveTrack", on("to", json!(track.saturating_sub(1)))),
                ("moveDown", "Move down", track + 1 < project.tracks.len(), "playlist.moveTrack", on("to", json!(track + 1))),
            ],
        ];
        for group in groups {
            Divider::horizontal().show(ui);
            for (item, label, enabled, command, params) in group {
                if MenuItem::new(label).enabled(enabled).automation_key(item).show(ui).ran {
                    action = Some((command, params));
                }
            }
        }
        Divider::horizontal().show(ui);
        // The heights by name; Alt+wheel over the track gives any other.
        Menu::submenu_row_keyed(ui, "Height", "height", true, None, |ui, _| {
            for (name, points) in TRACK_HEIGHTS {
                let item = MenuItem::new(title(name)).radio_mark(row.height == points).automation_key(format!("height.{name}"));
                if item.show(ui).ran {
                    action = Some(("playlist.trackHeight", json!({"track": track, "height": points})));
                }
            }
        });
    }
    if rename {
        app.ask("Rename track", &shown_name(project, track), "playlist.track", json!({"track": track}));
    }
    if let Some((command, params)) = action {
        app.exec(command, params);
    }
}
