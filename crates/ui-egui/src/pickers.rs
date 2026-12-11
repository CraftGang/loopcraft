//! The pickers and the small tool windows of the View and Options menus: the plugin and project
//! pickers (one host over the whole window), the generators and effects in use, the performance
//! monitor, the toolbar list, the debugging log and the script output (bodies in `in_use.rs` and
//! `scripts.rs`).
//!
//! Which of them is open is the engine's to say (`view.tools` in `engine.inspect`, see
//! `loopcraft_engine::views`); nothing here keeps state of its own.

use std::borrow::Cow;
use std::cell::Cell;

use craft::audio::ui::meter::{LevelMeter, MeterZones};
use craft::behavior::{Axis, ColumnKey, ColumnWidth, DisplayOrder, ItemSource, SelectionChange};
use craft::theme::variant::Tone;
use craft::ui::buttons::Button;
use craft::ui::choice::Switch;
use craft::ui::contract::overlay::{Dismiss, Outside};
use craft::ui::contract::{Bind, CollectionEvent, ColumnSpec, Props as _, SelectMode, Show as _, ShowCollection as _, ShowContainer as _};
use craft::ui::dialog::Dialog;
use craft::ui::display::Text;
use craft::ui::layout_components::Row;
use craft::ui::list::{CellStatus, List, ListRow, RowEvent};
use craft::ui::runtime::env::Label;
use craft::ui::runtime::focus::Initial;
use craft::ui::text::TextField;
use egui::{Align2, Ui, vec2};
use loopcraft_engine::views::{self, Arrange, Picker, Tools};
use serde_json::{Value, json};

use crate::toolbar::WARN;
use crate::{LoopcraftApp, in_use, mixer, plugin_picker, project_picker, scripts, widgets};

/// Where the first tool window opens, from the workspace's top left corner, and how far each next
/// one in [`Tool::ALL`] steps down and right.
const CASCADE_AT: egui::Vec2 = vec2(36.0, 36.0);
const CASCADE_STEP: f32 = 30.0;
/// The share of a read-out line its caption takes; the value has the rest.
const CAPTION_SHARE: f32 = 0.56;

const CAPTION: ColumnKey = ColumnKey::new("caption");
const VALUE: ColumnKey = ColumnKey::new("value");
const COMMAND: ColumnKey = ColumnKey::new("command");
const PARAMS: ColumnKey = ColumnKey::new("params");
const OUTCOME: ColumnKey = ColumnKey::new("outcome");

/// The tool windows, in the order they cascade.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    Generators,
    Effects,
    Performance,
    Toolbars,
    Log,
    Scripts,
}

impl Tool {
    const ALL: [Tool; 6] = [Tool::Generators, Tool::Effects, Tool::Performance, Tool::Toolbars, Tool::Log, Tool::Scripts];

    /// The window's automation prefix: its window is `tool.<id>`, its controls `<id>.…`.
    pub(crate) fn id(self) -> &'static str {
        match self {
            Tool::Generators => "generators",
            Tool::Effects => "effects",
            Tool::Performance => "performance",
            Tool::Toolbars => "toolbars",
            Tool::Log => "log",
            Tool::Scripts => "scripts",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Tool::Generators => "Generators in use",
            Tool::Effects => "Effects in use",
            Tool::Performance => "Performance monitor",
            Tool::Toolbars => "Toolbars",
            Tool::Log => "Debugging log",
            Tool::Scripts => "Script output",
        }
    }

    fn open(self, tools: &mut Tools) -> &mut bool {
        match self {
            Tool::Generators => &mut tools.generators,
            Tool::Effects => &mut tools.effects,
            Tool::Performance => &mut tools.performance,
            Tool::Toolbars => &mut tools.toolbars,
            Tool::Log => &mut tools.log,
            Tool::Scripts => &mut tools.script_output,
        }
    }
}

/// The open tool windows over the workspace `ui` has (its `max_rect`), each cascading from the
/// workspace's corner until it is moved, then the open picker. View ▸ Close all plugin editors is
/// taken here; aligning the editors and closing the unfocused windows are the desk's (`dock.rs`).
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui) {
    if app.session.view.tools.arrange == Some(Arrange::ClosePlugins) {
        app.session.view.tools.arrange = None;
        app.plugin_windows.clear();
    }
    let workspace = ui.max_rect();
    for (n, tool) in Tool::ALL.into_iter().enumerate() {
        let mut open = *tool.open(&mut app.session.view.tools);
        if !open {
            continue;
        }
        let at = workspace.min + CASCADE_AT + vec2(CASCADE_STEP, CASCADE_STEP) * n as f32;
        let window = widgets::tool_window(&format!("tool.{}", tool.id()), tool.title(), &mut open).first_place(at, Align2::LEFT_TOP);
        // The script prompt takes the focus as the window opens; the other bodies ask for none.
        let window = if tool == Tool::Scripts { window.initial_focus(Initial::Field) } else { window };
        let _ = window.show(ui, |ui, _| body(app, ui, tool));
        if !open {
            *tool.open(&mut app.session.view.tools) = false;
        }
    }
    overlay(app, ui);
}

fn body(app: &mut LoopcraftApp, ui: &mut Ui, tool: Tool) {
    #[cfg(test)]
    crate::tests_stack::diag_probe(&format!("tool body {}", tool.id()));
    match tool {
        Tool::Generators | Tool::Effects => in_use::body(app, ui, tool),
        Tool::Performance => performance(app, ui),
        Tool::Toolbars => toolbars(app, ui),
        Tool::Log => log(app, ui),
        Tool::Scripts => scripts::body(app, ui),
    }
}

/// The lines of a list, keyed by their place.
struct Lines<'a>(&'a [String]);

impl DisplayOrder<usize> for Lines<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn key(&self, at: usize) -> usize {
        at
    }

    fn index_of(&self, key: &usize) -> Option<usize> {
        (*key < self.0.len()).then_some(*key)
    }

    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        self.0.get(at).map(|line| Cow::Borrowed(line.as_str()))
    }
}

impl ItemSource<usize> for Lines<'_> {}

/// The line a click, a key or Enter picked in a single-selection list: what `Set` leads with, the
/// line `Toggle` names, the line clicked again; `Clear` picks none.
fn picked(events: &[CollectionEvent<usize, RowEvent>]) -> Option<usize> {
    events.iter().rev().find_map(|event| match event {
        CollectionEvent::Selection { change: SelectionChange::Set(keys), .. } => keys.last().copied(),
        CollectionEvent::Selection { change: SelectionChange::Toggle(key), .. } => Some(*key),
        CollectionEvent::Picked { key, .. } | CollectionEvent::Activate(key) => Some(*key),
        _ => None,
    })
}

/// How busy the audio thread is, what it is playing through, and where the effects are. The load
/// is the audio meter the desk's load well shows (1 is the whole of the time a block has), with
/// the same warning zone; each read-out is a line keyed `performance.<id>`, and each mixer track
/// with effects a line that selects it.
fn performance(app: &mut LoopcraftApp, ui: &mut Ui) {
    let (load, voices, rate) = (app.heard.load, app.heard.voices, app.heard.sample_rate);
    let average = format!("{:.0}%", load.average * 100.0);
    let _ = LevelMeter::new("Audio load", load.average)
        .range(0.0..=1.0)
        .zones(MeterZones::new(WARN, 1.0))
        .axis(Axis::X)
        .automation_key("performance.load")
        .show(ui);

    let block_ms = load.block as f32 * 1000.0 / rate.max(1.0);
    let output = if load.block == 0 { format!("{rate:.0} Hz") } else { format!("{rate:.0} Hz, {} frames ({block_ms:.1} ms)", load.block) };
    // The last two stand still on a healthy engine once it is warm: a block the callback could not
    // render because the renderer was held, and memory asked for on the render path, can each be heard.
    let read_outs = [
        ("average", "Audio load", average, "Audio load: the share of its time the engine takes to make the sound"),
        ("peak", "Peak load", format!("{:.0}%", load.peak * 100.0), "Peak load: the most a block has taken; at 100% it came late and can be heard"),
        ("voices", "Voices", voices.to_string(), "Voices: the notes and audio clips sounding now"),
        ("output", "Output", output, "Output: the device's sample rate and the size of the blocks it asks for"),
        (
            "contended",
            "Contended blocks",
            load.contended.to_string(),
            "Contended blocks: blocks left silent because the engine was held; it stands still on a healthy engine",
        ),
        (
            "allocations",
            "Allocation events",
            load.allocations.to_string(),
            "Allocation events: memory asked for while making sound; it stands still once the engine is warm",
        ),
    ];
    let captions: Vec<String> = read_outs.iter().map(|(_, caption, _, _)| (*caption).to_string()).collect();
    let columns = vec![
        ColumnSpec::new(CAPTION, Label::Empty, ColumnWidth::fill(CAPTION_SHARE)),
        ColumnSpec::new(VALUE, Label::Empty, ColumnWidth::fill(1.0 - CAPTION_SHARE)),
    ];
    let _ = List::<usize>::new("Read-outs").columns(columns).automation_key("performance.readouts").show_items(ui, &Lines(&captions), &mut |key, icx| {
        let (id, caption, value, hint) =
            read_outs.get(*key).map_or(("", "", String::new(), ""), |(id, caption, value, hint)| (*id, *caption, value.clone(), *hint));
        ListRow::new(caption).cells(icx.cells()).cell(VALUE, value).cell_tip(VALUE, hint).automation_key(format!("performance.{id}"))
    });

    let project = app.session.project.clone();
    let busy: Vec<(usize, usize)> = project.mixer.iter().enumerate().filter(|(_, m)| !m.effects.is_empty()).map(|(i, m)| (i, m.effects.len())).collect();
    let names: Vec<String> = busy.iter().map(|(insert, _)| mixer::insert_name(&app.session, *insert)).collect();
    if !busy.is_empty() {
        let _ = Text::new("Effects by mixer track").show(ui);
    }
    let current = busy.iter().position(|(insert, _)| *insert == app.session.insert);
    let selection = craft::behavior::Selection::new(current.into_iter().collect(), current, current);
    let columns = vec![
        ColumnSpec::new(CAPTION, Label::Empty, ColumnWidth::fill(CAPTION_SHARE)),
        ColumnSpec::new(VALUE, Label::Empty, ColumnWidth::fill(1.0 - CAPTION_SHARE)),
    ];
    let shown = List::<usize>::new("Effects by mixer track")
        .select(SelectMode::Single)
        .selection(Bind::given(selection))
        .columns(columns)
        .empty("No effects in the mixer")
        .automation_key("performance.list")
        .show_items(ui, &Lines(&names), &mut |key, icx| {
            let (insert, count) = busy.get(*key).copied().unwrap_or_default();
            let effects = format!("{count} effect{}", if count == 1 { "" } else { "s" });
            ListRow::new(names.get(*key).cloned().unwrap_or_default())
                .cells(icx.cells())
                .state(icx.row.clone())
                .cell(VALUE, effects)
                .automation_key(format!("performance.insert{insert}"))
        });
    if let Some((insert, _)) = picked(&shown.events).and_then(|key| busy.get(key).copied()) {
        app.exec("mixer.select", json!({"insert": insert}));
    }
    // The read-outs move while nothing else does.
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(150));
}

/// A switch per toolbar group: the ones on are on the toolbar.
fn toolbars(app: &mut LoopcraftApp, ui: &mut Ui) {
    let names: Vec<String> = views::TOOLBARS.iter().map(|(_, name)| (*name).to_string()).collect();
    let flipped: Cell<Option<&'static str>> = Cell::new(None);
    let _ = List::<usize>::new("Toolbars").automation_key("toolbars.list").show_items(ui, &Lines(&names), &mut |key, _| {
        let (id, name) = views::TOOLBARS.get(*key).copied().unwrap_or(("", ""));
        let on = loopcraft_engine::prefs::toolbar_shown(id);
        let switch = Switch::new(Bind::given(on)).label(name).automation_key(format!("toolbars.{id}"));
        let flipped = &flipped;
        ListRow::new(name).trailing_field(switch, move |edit| {
            if edit.value().is_some() {
                flipped.set(Some(id));
            }
        })
    });
    if let Some(group) = flipped.get() {
        app.exec("view.toolbars", json!({"group": group}));
    }
}

/// The commands that ran last, newest first: what each was given and how it ended, then how many
/// there are and a key that forgets them.
fn log(app: &mut LoopcraftApp, ui: &mut Ui) {
    let entries: Vec<views::LogEntry> = app.session.log().iter().rev().cloned().collect();
    let commands: Vec<String> =
        entries.iter().map(|entry| if entry.count > 1 { format!("{} ×{}", entry.command, entry.count) } else { entry.command.clone() }).collect();
    let columns = vec![
        ColumnSpec::new(COMMAND, Label::Empty, ColumnWidth::Content),
        ColumnSpec::new(PARAMS, Label::Empty, ColumnWidth::fill(1.0)),
        ColumnSpec::new(OUTCOME, Label::Empty, ColumnWidth::fill(1.0)),
    ];
    // A scripted click on a line scrolled out of sight scrolls the list to it first.
    let reveal = app.control.as_ref().and_then(|control| control.revealing()).and_then(|id| id.strip_prefix("log.")?.parse::<usize>().ok());
    let list = List::<usize>::new("Debugging log").columns(columns).empty("No command has run yet.").automation_key("log.list");
    let list = if let Some(key) = reveal { list.reveal(key) } else { list };
    let _ = list.show_items(ui, &Lines(&commands), &mut |key, icx| {
        let Some(entry) = entries.get(*key) else { return ListRow::new("") };
        let outcome = entry.error.clone().unwrap_or_else(|| "ok".to_string());
        // The whole of a line that does not fit reads in its tip.
        let whole = format!("{} {}: {outcome}", entry.command, entry.params);
        let row = ListRow::new(commands.get(*key).cloned().unwrap_or_default())
            .cells(icx.cells())
            .cell(PARAMS, entry.params.clone())
            .cell(OUTCOME, outcome)
            .cell_tip(PARAMS, whole)
            .automation_key(format!("log.{key}"));
        match &entry.error {
            Some(error) => row.cell_status(OUTCOME, CellStatus::new(Tone::Bad, error.clone())),
            None => row,
        }
    });
    let failed = entries.iter().filter(|e| e.error.is_some()).count();
    let count = format!("{} command{}, {failed} failed", entries.len(), if entries.len() == 1 { "" } else { "s" });
    let mut clear = false;
    let _ = Row::new().show(ui, |ui, _| {
        let _ = Text::new(count.clone()).show(ui);
        clear |= Button::new("Clear").automation_key("log.clear").show(ui).clicked();
    });
    if clear {
        app.exec("options.log", json!({"clear": true}));
    }
}

/// The open picker, the one host of both: a modal panel in the middle of the window, the project
/// picker under its own search field (the plugin picker filters its own). A pick runs here and
/// closes the picker; Escape and a press beside the panel close it.
fn overlay(app: &mut LoopcraftApp, ui: &mut Ui) {
    let Some(picker) = app.session.view.tools.picker else { return };
    let title = if picker == Picker::Plugin { "Plugin picker" } else { "Project picker" };
    let mut open = true;
    let mut shown = Dialog::new(title)
        .opened(Bind::bound(&mut open))
        .overlay(|overlay| overlay.dismiss(Dismiss::new().outside(Outside::Close)))
        .automation_key("picker.panel")
        .show(ui, |ui, _| match picker {
            Picker::Plugin => plugin_picker::show(app, ui),
            Picker::Project => {
                let _ =
                    TextField::new("Search", Bind::bound(&mut app.session.view.tools.search)).placeholder("Search…").limit(Some(views::MAX_SEARCH)).show(ui);
                let query = app.session.view.tools.search.trim().to_lowercase();
                project_picker::body(app, ui, &query)
            }
        });
    // The body may run twice in a pass; the pick is the real run's, taken once.
    let pick: Option<(&'static str, Value)> = shown.settle(|_, pick| pick.take()).flatten();
    if let Some((command, params)) = pick {
        app.exec(command, params);
        open = false;
    }
    if !open {
        app.session.view.tools.picker = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rig::Rig;
    use crate::{Panel, PluginTarget};
    use loopcraft_engine::Session;
    use loopcraft_project::PluginKind;

    fn rig() -> Rig {
        // Without the browser: what a command asks of it (`tools.browserFind`) waits process-wide
        // for the first browser to draw, and the browser's own test must be the one to take it.
        let mut session = Session::default();
        session.view.browser = false;
        Rig::with(session, 0.25)
    }

    #[test]
    fn an_installed_plugin_is_picked_like_a_built_in_one_and_its_window_offers_its_editor() {
        use loopcraft_engine::hosting::{Found, set_installed};
        let keys = Found {
            format: loopcraft_project::Format::Clap,
            path: "c:/plugins/maker.clap".into(),
            id: "maker.keys".into(),
            name: "Keys".into(),
            vendor: "Maker".into(),
            instrument: true,
        };
        set_installed(vec![keys]);
        let mut rig = rig();
        rig.run("view.pluginPicker", json!({"search": "keys"}));
        rig.click("picker.installed.0");
        let session = &rig.app().session;
        let added = session.project.channels.last().unwrap();
        assert_eq!((added.plugin.kind, added.plugin.name(), session.view.tools.picker), (PluginKind::HostedInstrument, "Keys", None));
        // Its window opened on what it is; this build loads no plugins, and says so when asked for the editor.
        let editor = rig.keys("plugin.").into_iter().find(|key| key.ends_with(".editor")).unwrap();
        rig.click(&editor);
        assert!(rig.app().status.contains("not loaded"), "{}", rig.app().status);
    }

    #[test]
    fn the_pickers_add_plugins_select_things_and_close() {
        let mut rig = rig();
        let channels = rig.app().session.project.channels.len();

        // Typing narrows the picker and plays nothing; a click on an instrument adds it and closes.
        rig.run("view.pluginPicker", json!({}));
        rig.text("plu");
        rig.key("Z");
        assert!(rig.app().held.is_empty(), "no note while the search box has the caret");
        assert_eq!(rig.keys("picker.plugin."), ["picker.plugin.pluck"]);
        rig.click("picker.plugin.pluck");
        let session = &rig.app().session;
        assert_eq!(
            (session.project.channels.len(), session.project.channels[channels].plugin.kind, session.view.tools.picker),
            (channels + 1, PluginKind::Pluck, None)
        );

        // An effect goes to the selected mixer track.
        rig.run("mixer.select", json!({"insert": 3}));
        rig.run("view.pluginPicker", json!({}));
        rig.click("picker.plugin.delay");
        assert_eq!(rig.app().session.project.mixer[3].effects.len(), 1);
        // A search that finds nothing says so; Esc closes.
        rig.run("view.pluginPicker", json!({"search": "zzzz"}));
        assert!(rig.keys("picker.").iter().any(|key| key.ends_with(".empty")), "{:?}", rig.keys("picker."));
        rig.key("Escape");
        assert_eq!(rig.app().session.view.tools.picker, None);
    }

    #[test]
    fn tool_windows_open_plugin_editors_and_the_menus_arrange_them() {
        let mut rig = rig();
        rig.run("mixer.addEffect", json!({"insert": 1, "kind": "reverb"}));
        rig.run("view.generatorsInUse", json!({}));
        rig.click("generators.0");
        rig.click("generators.2");
        rig.run("view.effectsInUse", json!({}));
        rig.click("effects.0");
        // (Channels by id: the first and the third of the new project are 1 and 3.)
        let editors = [PluginTarget::Channel(1), PluginTarget::Channel(3), PluginTarget::Effect(1, 0)];
        assert_eq!(rig.app().plugin_windows, editors);

        // Aligned, the editors stand side by side from the workspace's corner, none over another.
        rig.run("view.alignEditors", json!({}));
        let [a, b, c] = editors.map(|target| rig.rect(&format!("panel.plugin.{target:?}")));
        assert!(a.top() == b.top() && a.right() <= b.left() && !c.intersects(a) && !c.intersects(b), "{a:?} {b:?} {c:?}");
        assert_eq!(rig.app().plugin_windows, editors);

        // The window in front (the effect's editor, opened last) is the one that stays.
        rig.run("view.performanceMonitor", json!({}));
        rig.run("options.audio", json!({}));
        assert_eq!(rig.app().desk.front(), Some(Panel::Plugin(editors[2])));
        rig.run("view.closeUnfocused", json!({}));
        let app = rig.app();
        assert_eq!((app.plugin_windows.as_slice(), &app.session.view.tools, app.session.view.settings), (&editors[2..], &Tools::default(), None));
        assert!(app.session.view.playlist && app.session.view.mixer, "docked panels stay");

        // The editors close however the command arrives: here the way the control channel runs it.
        rig.run("view.closePlugins", json!({}));
        assert!(rig.app().plugin_windows.is_empty());
    }

    #[test]
    fn the_log_and_the_monitor_show_what_the_engine_holds() {
        let mut rig = rig();
        rig.run("transport.tempo", json!({"bpm": 99}));
        let failed = rig.request("engine.execute", json!({"command": "channel.select", "params": {"channel": 99}}));
        assert_ne!(failed["ok"], true, "{failed}");
        rig.run("options.log", json!({}));
        rig.run("view.performanceMonitor", json!({}));
        rig.h.state_mut().session.with_renderer(|r| r.took(0.02, 480));
        rig.frames(3);
        // A line per command the engine logged, the failing one among them, and the clearing key.
        let logged = rig.app().session.log().len();
        let lines = rig.keys("log.").into_iter().filter(|key| key.strip_prefix("log.").is_some_and(|n| n.parse::<usize>().is_ok())).count();
        assert_eq!(lines, logged);
        assert!(rig.app().session.log().iter().any(|entry| entry.error.is_some()), "the failing command is logged");
        assert!(rig.has("log.clear") && rig.has("performance.list"));
        rig.click("log.clear");
        assert_eq!(rig.app().session.log().len(), 1, "only the clearing itself is left");
    }
}
