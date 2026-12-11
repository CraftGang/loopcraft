//! The Plugins tool window: installed plugins and where to look for them.

use craft::behavior::{ColumnKey, ColumnWidth, DisplayOrder, IconId, ItemSource};
use craft::theme::variant::Tone;
use craft::ui::buttons::Button;
use craft::ui::contract::{CollectionEvent, ColumnSpec, Props as _, Show as _, ShowCollection as _, ToggleColumn};
use craft::ui::display::Text;
use craft::ui::list::{List, ListRow, ToggleCell, ToggleFace, ToggleState};
use craft::ui::runtime::env::Label;
use egui::Ui;
use loopcraft_engine::{hosting, prefs};
use loopcraft_project::PluginKind;
use serde_json::{Map, Value, json};

use crate::dialogs::Then;
use crate::{FileDialog, LoopcraftApp};

const FAVORITE: ColumnKey = ColumnKey::new("favorite");
const NAME: ColumnKey = ColumnKey::new("name");
const SHOWN: ColumnKey = ColumnKey::new("shown");

/// The most extra folders the window lists.
const FOLDERS_SHOWN: usize = 4;

/// One row of a plugin list: its automation key, its name, the dimmer detail after it, and the two toggles.
pub(crate) struct Line {
    pub(crate) key: String,
    pub(crate) name: String,
    pub(crate) detail: String,
    pub(crate) favorite: bool,
    pub(crate) shown: bool,
}

/// The rows of a plugin list, keyed by position.
pub(crate) struct Lines(pub(crate) Vec<Line>);

impl DisplayOrder<usize> for Lines {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn key(&self, at: usize) -> usize {
        at
    }

    fn index_of(&self, key: &usize) -> Option<usize> {
        (*key < self.0.len()).then_some(*key)
    }

    fn text(&self, at: usize) -> Option<std::borrow::Cow<'_, str>> {
        self.0.get(at).map(|line| std::borrow::Cow::Borrowed(line.name.as_str()))
    }
}

impl ItemSource<usize> for Lines {
    fn toggled(&self, at: usize, column: &ColumnKey) -> bool {
        self.0.get(at).is_some_and(|line| if *column == FAVORITE { line.favorite } else { line.shown })
    }
}

/// Options ▸ Manage plugins: every instrument and effect with a star (listed first) and a lamp (lit while it is on
/// offer in the pickers, the browser and the menus), the folders of one's own, and the look for installed plugins.
pub(crate) fn body(app: &mut LoopcraftApp, ui: &mut Ui) {
    built_ins(app, ui);
    installed(app, ui);
    folders(app, ui);
    scan(app, ui);
}

/// The list of one section: a star column, the name and a lamp column for "on offer".
fn list<'a>(label: &'static str, name_header: &'static str) -> List<'a, usize> {
    List::<usize>::new(label).natural_height(true).columns(vec![
        ColumnSpec::toggle(FAVORITE, Label::Empty, ToggleColumn::sweepable()).icon(IconId::new("star")),
        ColumnSpec::new(NAME, name_header, ColumnWidth::fill(1.0)),
        ColumnSpec::toggle(SHOWN, "on offer", ToggleColumn::sweepable()),
    ])
}

/// A row with its star and lamp cells, keyed `<line.key>.favorite` and `<line.key>.shown`.
fn row<'a>(line: &Line, icx: &craft::ui::contract::ItemCx<'_, '_, usize>) -> ListRow<'a> {
    let star = ToggleFace::icons(IconId::new("star_filled"), IconId::new("star"));
    ListRow::new(line.name.clone())
        .cells(icx.cells())
        .state(icx.row.clone())
        .detail(line.detail.clone())
        .toggle(
            ToggleCell::new(FAVORITE, star, ToggleState::of(line.favorite), "List this plugin first")
                .key(format!("{}.favorite", line.key))
                .on_tone(Tone::Accent),
        )
        .toggle(
            ToggleCell::new(SHOWN, ToggleFace::Lamp, ToggleState::of(line.shown), "Offer this plugin in the pickers, the browser and the menus")
                .key(format!("{}.shown", line.key)),
        )
}

/// Runs `options.plugins` for each toggle that landed: `who` names the plugin of a row by the parameter it is
/// given under; the lamp is "on offer", so the command's `hidden` is its opposite.
fn toggles<E>(app: &mut LoopcraftApp, events: &[CollectionEvent<usize, E>], who: impl Fn(usize) -> Option<(&'static str, Value)>) {
    for event in events {
        let CollectionEvent::Toggle(edit) = event else { continue };
        let Some(cell) = edit.landed() else { continue };
        let Some((field, id)) = who(cell.key) else { continue };
        let mut params = Map::new();
        params.insert(field.to_string(), id);
        if cell.column == FAVORITE {
            params.insert("favorite".into(), json!(cell.on));
        } else {
            params.insert("hidden".into(), json!(!cell.on));
        }
        app.exec("options.plugins", Value::Object(params));
    }
}

/// LoopCraft's own instruments and effects: each offered or not, and a favourite or not.
fn built_ins(app: &mut LoopcraftApp, ui: &mut Ui) {
    let options = prefs::stored().workspace;
    let lines = Lines(
        PluginKind::ALL
            .iter()
            .map(|kind| Line {
                key: format!("plugins.{}", kind.id()),
                name: kind.label().to_string(),
                detail: if kind.is_generator() { "Instrument" } else { "Effect" }.to_string(),
                favorite: options.favorite_plugins.contains(kind.id()),
                shown: !options.hidden_plugins.contains(kind.id()),
            })
            .collect(),
    );
    let out = list("Built-in plugins", "Built-in (★ listed first)")
        .automation_key("plugins.list")
        .show_items(ui, &lines, &mut |key, icx| row(&lines.0[*key], icx));
    toggles(app, &out.events, |n| PluginKind::ALL.get(n).map(|kind| ("kind", json!(kind.id()))));
}

/// The plugins installed on the computer, each offered or not and a favourite or not.
fn installed(app: &mut LoopcraftApp, ui: &mut Ui) {
    let found = hosting::installed_plugins();
    let options = prefs::stored().workspace;
    let lines = Lines(
        found
            .iter()
            .enumerate()
            .map(|(n, f)| {
                let key = f.key();
                Line {
                    key: format!("plugins.installed.{n}"),
                    name: f.name.clone(),
                    detail: if f.vendor.is_empty() { f.format.label().to_string() } else { format!("{} · {}", f.vendor, f.format.label()) },
                    favorite: options.favorite_installed.contains(&key),
                    shown: !options.hidden_installed.contains(&key),
                }
            })
            .collect(),
    );
    let out = list("Installed plugins", "Installed (CLAP and VST3)")
        .empty("No installed plugins were found yet.")
        .automation_key("plugins.installed")
        .show_items(ui, &lines, &mut |key, icx| row(&lines.0[*key], icx));
    toggles(app, &out.events, |n| (n < found.len()).then(|| ("installed", json!(n))));
}

/// The folders of one's own the plugins are looked for in besides the standard ones, each with its button to drop it.
fn folders(app: &mut LoopcraftApp, ui: &mut Ui) {
    let folders = prefs::stored().workspace.plugin_folders;
    Text::new("Also look in").show(ui);
    for (n, folder) in folders.iter().enumerate().take(FOLDERS_SHOWN) {
        let dropped = ui
            .horizontal(|ui| {
                Text::new(folder.as_str()).show(ui);
                Button::new("×").automation_key(format!("plugins.folder.{n}.remove")).show(ui).clicked()
            })
            .inner;
        if dropped {
            app.exec("plugin.folders", json!({"remove": folder}));
        }
    }
}

/// Add a folder, look again, and what the last look found.
fn scan(app: &mut LoopcraftApp, ui: &mut Ui) {
    let status = hosting::scan_status();
    let count = hosting::installed_plugins().len();
    let said = match (status.busy, status.looked, status.skipped.len()) {
        (true, ..) => "Looking for plugins…".to_string(),
        (false, false, _) => String::new(),
        (false, true, 0) => format!("{count} found"),
        (false, true, left) => format!("{count} found, {left} left out"),
    };
    let hint = if status.skipped.is_empty() {
        "What the last look for installed plugins found".to_string()
    } else {
        format!("Left out:\n{}", status.skipped.join("\n"))
    };
    let (add, rescan) = ui
        .horizontal(|ui| {
            let add = Button::new("Add folder…").automation_key("plugins.addFolder").show(ui).clicked();
            let rescan = Button::new("Rescan").enabled(!status.busy).automation_key("plugins.rescan").show(ui).clicked();
            Text::new(said).automation_key("plugins.scanStatus").tooltip(hint).show(ui);
            (add, rescan)
        })
        .inner;
    if add {
        // The command adds the folder and looks again only when the folder was added.
        app.pick(FileDialog::PluginFolder, Then::Folder("plugin.addFolder", json!({})));
    }
    if rescan {
        app.exec("plugin.rescan", json!({}));
    }
}
