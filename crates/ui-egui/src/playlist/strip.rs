//! The playlist header strip: its tool buttons and the pattern picker.

use craft::behavior::{Selection, SelectionChange, keyed};
use craft::ui::bars::{Bar, BarKind};
use craft::ui::buttons::{Button, ToggleButton};
use craft::ui::choice::Segmented;
use craft::ui::contract::{Bind, CollectionEvent, Entry, Props as _, SelectMode, Show as _, ShowCollection as _, ShowContainer as _, Trigger};
use craft::ui::display::Divider;
use craft::ui::list::{List, ListRow};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::primitives::StrokeWidth;
use craft::ui::style::DataColor;
use egui::{Color32, Ui};
use loopcraft_project::Project;
use serde_json::json;

use super::Tool;
use crate::LoopcraftApp;
use crate::glyphs::{self, Icon};

/// Each tool with its automation name and hint.
pub(super) const TOOLS: [(Tool, &str, &str); 6] = [
    (Tool::Draw, "draw", "Draw: click to place the selected pattern, drag a clip to move it or an edge to resize"),
    (Tool::Paint, "paint", "Paint: drag to lay copies of the selected pattern end to end along a track"),
    (Tool::Delete, "delete", "Delete: click or drag over clips to remove them"),
    (Tool::Mute, "mute", "Mute: click a clip to mute or unmute it"),
    (Tool::Slice, "slice", "Slice: click a clip to cut it in two at the grid"),
    (Tool::Select, "select", "Select: drag a box around clips, click one to pick it, drag the selection to move it"),
];

/// A row of the picker: a pattern or an automation clip, by its index in the project.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Source {
    Pattern(usize),
    Automation(usize),
}

/// `name` with its first letter in capitals: a menu label made of an automation name.
pub(super) fn title(name: &str) -> String {
    let mut letters = name.chars();
    letters.next().map_or_else(String::new, |first| first.to_uppercase().chain(letters).collect())
}

/// The tool buttons: the tools, Follow, the zooms, the tempo lane and the arrangement menu.
pub(super) fn tools(app: &mut LoopcraftApp, ui: &mut Ui) {
    let project = app.session.project.clone();
    let selected = app.playlist.selected.clone();
    #[cfg(test)]
    crate::tests_stack::diag_probe("playlist tools");
    Bar::new("Playlist tools", BarKind::Tool).show(ui, |ui, _| {
        #[cfg(test)]
        crate::tests_stack::diag_probe("playlist tools bar body");
        // The tool in hand is view state, so `inspect` shows it.
        let entries: Vec<Entry<Tool>> = TOOLS
            .iter()
            .map(|(tool, name, hint)| {
                Entry::new(*tool, title(name)).icon(glyphs::tool_icon(*tool).id()).description(*hint).full_key(format!("playlist.tool.{name}"))
            })
            .collect();
        let picked = Segmented::new("Tool", Bind::given(app.session.view.arrange.tool), &entries).automation_key("playlist.tool").show(ui);
        if let Some(tool) = picked.events.committed() {
            app.session.view.arrange.tool = *tool;
        }

        let follow = ToggleButton::new("Follow", Bind::given(app.session.record.auto_scroll))
            .icon(Icon::Follow.id())
            .icon_only()
            .tooltip("Follow the playhead: scroll along while the song plays")
            .automation_key("playlist.follow")
            .show(ui);
        if follow.events.committed().is_some() {
            app.exec("options.autoScroll", json!({}));
        }

        // The zooms, then the switch of the tempo and signature lane.
        for (key, caption, label, command) in [
            ("playlist.zoom.fit", "FIT", "Zoom to fit the song", "playlist.zoomFit"),
            ("playlist.zoom.selection", "SEL", "Zoom to the selected clips or time", "playlist.zoomSelection"),
        ] {
            if Button::new(caption).tooltip(label).automation_key(key).show(ui).clicked() {
                app.exec(command, json!({"clips": selected}));
            }
        }
        let lane = ToggleButton::new("BPM", Bind::given(app.session.view.arrange.tempo_lane))
            .tooltip("Tempo and time signature lane: the tempo along the song and its changes of signature, under the ruler")
            .automation_key("playlist.tempoLane")
            .show(ui);
        if lane.events.committed().is_some() {
            app.exec("playlist.tempoLane", json!({"clips": selected}));
        }

        arrangements(app, ui, &project);
    });
}

/// The arrangement key (`playlist.arrangement`). Its menu lists the arrangements with the current one
/// marked (`….<n>`), then makes a new one, clones, renames, moves or deletes the current one: each an
/// `arrangement.*` command.
fn arrangements(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project) {
    const KEY: &str = "playlist.arrangement";
    let opener = Button::new("ARR").tooltip("Arrangements: show and play another version of the song, or make one").automation_key(KEY).show(ui);
    let (current, count) = (project.arrangement, project.arrangements.len());
    Menu::new("Arrangements").rows_key(Some(KEY.into())).opened_by(&opener, Trigger::Click).show(ui, |ui, _| {
        for (n, arrangement) in project.arrangements.iter().enumerate() {
            if MenuItem::new(arrangement.name.clone()).radio_mark(n == current).automation_key(format!("{KEY}.{n}")).show(ui).ran {
                app.exec("arrangement.select", json!({"arrangement": n}));
            }
        }
        Divider::horizontal().show(ui);
        let up = current.checked_sub(1);
        let down = Some(current + 1).filter(|to| *to < count);
        for (item, label, command, params, enabled) in [
            ("add", "New arrangement", "arrangement.add", json!({}), true),
            ("clone", "Clone", "arrangement.clone", json!({}), true),
            ("left", "Move up", "arrangement.move", json!({"to": up}), up.is_some()),
            ("right", "Move down", "arrangement.move", json!({"to": down}), down.is_some()),
            ("delete", "Delete", "arrangement.remove", json!({}), count > 1),
        ] {
            if MenuItem::new(label).enabled(enabled).automation_key(format!("{KEY}.{item}")).show(ui).ran {
                app.exec(command, params);
            }
        }
        if MenuItem::new("Rename…").automation_key(format!("{KEY}.rename")).show(ui).ran {
            let name = project.arrangements.get(current).map_or("", |a| a.name.as_str());
            app.ask("Rename arrangement", name, "arrangement.rename", json!({}));
        }
    });
}

/// The pattern picker: a row per pattern, then one per automation clip, each with its colour as a stripe.
/// A pick makes the pattern the one a click on the grid places (`pattern.select`), or an automation clip
/// the source of those clicks.
pub(super) fn picker(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project) {
    // (An automation clip that went away can no longer be the source.)
    app.playlist.source = app.playlist.source.filter(|i| *i < project.automation.len());
    let rows: Vec<Source> = (0..project.patterns.len()).map(Source::Pattern).chain((0..project.automation.len()).map(Source::Automation)).collect();
    let current = app.playlist.source.map_or(Source::Pattern(app.session.pattern), Source::Automation);
    let colour = |[r, g, b]: [u8; 3]| DataColor::new(Color32::from_rgb(r, g, b));
    let events = List::new("Patterns")
        .select(SelectMode::Single)
        .selection(Bind::given(Selection::single(current)))
        .automation_key("playlist")
        .show_items(ui, &keyed(&rows, |row| *row), &mut |row, _| match *row {
            Source::Pattern(i) => {
                let pattern = project.patterns.get(i);
                ListRow::new(pattern.map_or_else(|| "?".to_owned(), |p| p.name.clone()))
                    .stripe(colour(pattern.map_or([90, 90, 90], |p| p.color)), StrokeWidth::Thick)
                    .tooltip("Pattern: click to select it, then click the grid to place it")
                    .automation_key(format!("playlist.pattern{i}"))
            }
            Source::Automation(i) => {
                let clip = project.automation.get(i);
                ListRow::new(clip.map_or_else(|| "?".to_owned(), |a| a.name.clone()))
                    .stripe(colour(clip.map_or([90, 90, 90], |a| a.color)), StrokeWidth::Thick)
                    .tooltip("Automation clip: click to select it, then click the grid to place it; right-click to delete")
                    .automation_key(format!("playlist.automation{i}"))
            }
        })
        .events;
    let (mut chosen, mut removed) = (None, None);
    for event in events {
        match event {
            CollectionEvent::Selection { change: SelectionChange::Set(keys), .. } => chosen = keys.last().copied().or(chosen),
            CollectionEvent::Selection { change: SelectionChange::Toggle(key), .. } => chosen = Some(key),
            // A click on the row that already is the pick, and Enter or a double click, pick it again.
            CollectionEvent::Picked { key, .. } | CollectionEvent::Activate(key) => chosen = Some(key),
            CollectionEvent::ContextMenu(request) => {
                if let Source::Automation(i) = request.key {
                    removed = Some(i);
                }
            }
            _ => {}
        }
    }
    match chosen {
        Some(Source::Pattern(i)) => {
            app.playlist.source = None;
            app.exec("pattern.select", json!({"pattern": i}));
        }
        Some(Source::Automation(i)) => app.playlist.source = Some(i),
        None => {}
    }
    if let Some(i) = removed {
        app.exec("automation.remove", json!({"automation": i}));
    }
}
