//! What the browser's rows, keys and menus do: a row's right-click menu by its kind, what a click,
//! a key or a menu item does to a row, the requests other parts of the app leave for the browser,
//! and the options key's menu.

use std::path::Path;

use craft::host::target::Caps;
use craft::ui::contract::{Props as _, Show as _, ShowContainer as _, Trigger};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::runtime::env::Env;
use egui::{Response, Ui};
use loopcraft_engine::library;
use serde_json::json;

use super::TABS;
use super::model::{Act, Kind, Listing, Node, Tab, file_name};
use crate::dialogs::Then;
use crate::widgets::menu_id;
use crate::{FileDialog, LoopcraftApp};

/// The menu items that star a row and take its star off.
const STAR: &str = "Add to favourites";
const UNSTAR: &str = "Remove from favourites";
/// The menu item that shows a file in the system's file manager.
const REVEAL: &str = "Show in file manager";
/// A folder's menu item that opens the batch dialog of the audio editor on it.
const PROCESS: &str = "Process…";
/// The most rows Back remembers.
pub(super) const MAX_BACK: usize = 64;
/// Every section of the tree, by its key in `Browser::closed`: Collapse all closes them all.
const SECTIONS: [&str; 10] = ["project", "patterns", "history", "channels", "plugins", "generators", "effects", "presets", "files", "favorites"];

/// Whether the platform has folders to show files in and to write files into: the web build has
/// none, so its menus leave out Show in file manager and Process….
pub(super) fn file_system(ui: &Ui) -> bool {
    Env::of(ui).view().shell().caps.contains(Caps::FILE_SYSTEM)
}

/// What a row's menu or the options menu asked for.
pub(super) enum Choice {
    /// Something done to the row: an item of its menu, by label.
    Act(Act),
    /// A tag of the user's ticked or unticked on the row.
    Tag(String),
    /// The prompt for a new tag on the row.
    NewTag,
    /// The options menu's tab, shown from then on.
    Tab(Tab),
    /// An item of the options menu, by its id (`collapseAll`, `back`, `addFolder`, `clearTags`).
    Item(&'static str),
}

/// The items of `node`'s menu by its kind: a row that can be starred has Add to (or Remove from)
/// favourites, after what the row itself does.
fn items(node: &Node, favorite: bool, file_system: bool) -> Vec<&'static str> {
    let star: &[&str] = match node.star() {
        Some(_) if favorite => &[UNSTAR],
        Some(_) => &[STAR],
        None => &[],
    };
    let reveal: &[&str] = if file_system { &[REVEAL] } else { &[] };
    match &node.kind {
        Kind::File(_, kind) => {
            let own: &[&str] = match kind.as_str() {
                "audio" => &["Preview", "Load into selected channel", "Add as new channel"],
                "midi" => &["Import"],
                "soundfont" => &["Add as new channel"],
                _ => &["Open"],
            };
            [own, star, reveal].concat()
        }
        Kind::Dir { root, .. } => {
            let process: &[&str] = if file_system { &[PROCESS] } else { &[] };
            [&["Rescan"][..], process, if *root { &["Remove folder"] } else { &[] }].concat()
        }
        Kind::Run { menu, .. } if node.taggable() => std::iter::once(*menu).filter(|menu| !menu.is_empty()).chain(star.iter().copied()).collect(),
        _ => Vec::new(),
    }
}

/// The right-click menu of `node`, hung from the list's response `list` while the list reports the
/// row's request: what was chosen that is done to the row. Items are keyed
/// `<row id>.menu.<menu_id(label)>`; every row that is a thing has Tags, a submenu that ticks the
/// user's tags on it (`<row id>.menu.tags.<tag>`) and makes new ones (`<row id>.menu.tags.new`,
/// through the app's prompt). A tag ticked here runs `browser.tag` at once.
pub(super) fn menu(app: &mut LoopcraftApp, ui: &mut Ui, list: &Response, node: &Node, favorite: bool) -> Option<Act> {
    let items = items(node, favorite, file_system(ui));
    let taggable = node.taggable();
    if items.is_empty() && !taggable {
        return None;
    }
    let tags = library::tags();
    let mut all: Vec<String> = tags.values().flatten().cloned().collect();
    all.sort();
    all.dedup();
    let mine: Vec<String> = tags.get(node.key()).cloned().unwrap_or_default();
    let keyed = format!("{}.menu", node.id);
    let shown = Menu::context(node.text.clone(), list).show(ui, |ui, _| {
        let mut picked = None;
        for &item in &items {
            if MenuItem::new(item).automation_key(format!("{keyed}.{}", menu_id(item))).show(ui).ran {
                picked = Some(Choice::Act(Act::Menu(item)));
            }
        }
        if taggable {
            let sub = format!("{keyed}.tags");
            let _ = Menu::submenu_row_keyed(ui, "Tags", sub.clone(), true, None, |ui, _| {
                for tag in &all {
                    let row = MenuItem::new(tag.clone()).check(mine.contains(tag)).automation_key(format!("{sub}.{}", menu_id(tag)));
                    if row.show(ui).ran {
                        picked = Some(Choice::Tag(tag.clone()));
                    }
                }
                if MenuItem::new("New tag…").automation_key(format!("{sub}.new")).show(ui).ran {
                    picked = Some(Choice::NewTag);
                }
            });
        }
        picked
    });
    let key = node.key().to_string();
    match shown.inner.flatten() {
        Some(Choice::Act(act)) => Some(act),
        Some(Choice::Tag(tag)) => {
            app.exec("browser.tag", json!({"key": key, "tag": tag}));
            None
        }
        Some(Choice::NewTag) => {
            app.ask("New tag", "", "browser.tag", json!({"key": key, "on": true}));
            None
        }
        _ => None,
    }
}

/// Reads a folder on disk into the tree; one that cannot be read closes.
pub(super) fn list(app: &mut LoopcraftApp, path: &str) {
    match app.exec("browser.list", json!({"path": path})) {
        Some(listed) => app.browser.listing.set(path.to_string(), &listed),
        None => app.browser.listing.remove(path),
    }
}

/// Auditions an audio file and keeps what its decode said about it: the row's tooltip while it is
/// the file auditioned last.
pub(super) fn preview(app: &mut LoopcraftApp, path: &str) {
    app.browser.info = app.exec("browser.preview", json!({"path": path})).map(|info| {
        let channels = match info["channels"].as_u64() {
            Some(1) => "mono".to_string(),
            Some(2) => "stereo".to_string(),
            n => format!("{} channels", n.unwrap_or(0)),
        };
        (path.to_string(), format!("{} · {:.2} s · {} Hz · {channels}", file_name(path), info["seconds"].as_f64().unwrap_or(0.0), info["sample_rate"]))
    });
}

/// What `act` does to the file at `path` of kind `kind`: open it into the project, load it into
/// the selected channel, show it in the file manager, or audition it (a MIDI file says what it
/// holds instead).
pub(super) fn file(app: &mut LoopcraftApp, ui: &Ui, path: &str, kind: &str, act: Act) {
    match act {
        Act::Open | Act::Menu("Add as new channel" | "Import" | "Open") => {
            if kind == "audio" {
                app.exec("browser.stopPreview", json!({}));
            }
            crate::payload::open_file(app, path, kind);
        }
        Act::Menu("Load into selected channel") => {
            app.exec("channel.sample", json!({"path": path}));
        }
        Act::Menu(REVEAL) => crate::jobs::reveal(app, ui, Path::new(path)),
        Act::Arrive | Act::Click | Act::Menu(_) if kind == "audio" => preview(app, path),
        // A MIDI file says what it holds: tracks, notes, length, tempo.
        Act::Arrive | Act::Click | Act::Menu(_) if kind == "midi" => {
            app.browser.info =
                app.exec("file.midiInfo", json!({"path": path})).map(|info| (path.to_string(), info["summary"].as_str().unwrap_or_default().to_string()));
        }
        _ => {}
    }
}

/// Does to a row what a click, a key or its menu asked for.
pub(super) fn apply(app: &mut LoopcraftApp, ui: &Ui, node: &Node, act: Act) {
    // Whether a folder that is `open` should be after `act`.
    let wanted = |open: bool| match act {
        Act::Expand => true,
        Act::Collapse => false,
        _ => !open,
    };
    let under = |dir: &str, path: &str| Path::new(dir).starts_with(path);
    if let (Act::Menu(STAR | UNSTAR), Some((param, key))) = (act, node.star()) {
        app.exec("browser.favorite", json!({param: key}));
        return;
    }
    match (&node.kind, act) {
        (Kind::File(path, kind), _) => file(app, ui, path, kind, act),
        (Kind::Run { command, params, .. }, Act::Click | Act::Open | Act::Menu(_)) => {
            app.exec(command, params.clone());
        }
        (Kind::Dir { path, .. }, Act::Menu(PROCESS)) => crate::audioedit::process(app, path),
        (Kind::Dir { path, .. }, Act::Menu("Remove folder")) => {
            app.exec("browser.removeFolder", json!({"path": path}));
            app.browser.listing.retain(|dir| !under(dir, path));
        }
        // Rescan: everything open under it is read again. The search reads the folders again by
        // itself once they differ from the ones it was made over.
        (Kind::Dir { path, .. }, Act::Menu(_)) => {
            let open: Vec<String> = app.browser.listing.paths().filter(|dir| under(dir, path)).map(str::to_string).collect();
            for dir in open {
                list(app, &dir);
            }
        }
        (Kind::Dir { path, .. }, Act::Click | Act::Open | Act::Expand | Act::Collapse) => {
            let open = app.browser.listing.contains(path);
            if wanted(open) != open {
                if open {
                    app.browser.listing.remove(path);
                } else {
                    list(app, path);
                }
            }
        }
        (Kind::Folder(key), Act::Click | Act::Open | Act::Expand | Act::Collapse) => {
            let open = !app.browser.closed.contains(key);
            if wanted(open) != open {
                if open {
                    app.browser.closed.push(*key);
                } else {
                    app.browser.closed.retain(|k| k != key);
                }
            }
        }
        (Kind::AddFolder, Act::Click | Act::Open) => add_folder(app),
        _ => {}
    }
}

/// Asks the host for a folder to add; the answer runs `browser.addFolder` with its path a pass
/// later.
fn add_folder(app: &mut LoopcraftApp) {
    app.pick(FileDialog::ExportFolder, Then::Run("browser.addFolder", json!({}), false));
}

/// What the requests other parts of the app left for the browser ask of this pass.
#[derive(Default)]
pub(super) struct Asked {
    /// Tools ▸ Browser find: the search field takes the caret.
    pub focus: bool,
    /// The row to bring into view.
    pub reveal: Option<String>,
}

/// Takes what Tools ▸ Browser find (`view.tools.find`), View ▸ Plugin database and Add ▸ Browse
/// presets (`view.tools.place`) and Patterns ▸ Open in project browser (`view.composer.browse`)
/// asked of the browser, and shows it. Each request is taken, so it acts in the pass that takes it
/// and never again: a second pass of the frame finds nothing left and changes nothing.
pub(super) fn search_requests(app: &mut LoopcraftApp) -> Asked {
    let mut asked = Asked::default();
    // Tools ▸ Browser find puts the caret in the search field, over everything, with what it was
    // asked to look for.
    if let Some(query) = app.session.view.tools.find.take() {
        app.browser.tab = Tab::All;
        if !query.is_empty() {
            *app.browser.query = query;
        }
        asked.focus = true;
    }
    // View ▸ Plugin database and Add ▸ Browse presets open the plugins tab on what they name.
    if let Some(place) = app.session.view.tools.place.take() {
        app.browser.tab = Tab::Plugins;
        app.browser.query.clear();
        let (open, closed): (&[&'static str], &[&'static str]) = match place {
            library::Place::Plugins => (&["plugins", "generators", "effects"], &[]),
            library::Place::Presets => (&["plugins", "presets"], &["generators", "effects"]),
        };
        app.browser.closed.retain(|key| !open.contains(key) && !closed.contains(key));
        app.browser.closed.extend(closed);
    }
    // Patterns ▸ Open in project browser: the project tab, with the pattern's row the cursor row.
    if let Some(pattern) = app.session.view.composer.browse.take() {
        app.browser.tab = Tab::Project;
        app.browser.query.clear();
        app.browser.closed.retain(|key| !["project", "patterns"].contains(key));
        let row = format!("browser.pattern{pattern}");
        app.browser.cursor = Some(row.clone());
        asked.reveal = Some(row);
    }
    asked
}

/// The options key's menu (`browser.options.menu.<item>`), hung from the key `opener`: which tab
/// shows (`tab` is the one that does), Collapse all, Back (while `back` has a row), Add a folder and
/// Clear the tags chosen (while `tagged`). What was chosen.
pub(super) fn options(ui: &mut Ui, opener: &Response, tab: Tab, back: bool, tagged: bool) -> Option<Choice> {
    let keyed = "browser.options.menu";
    let shown = Menu::new("Browser options").opened_by(opener, Trigger::Click).show(ui, |ui, _| {
        let mut picked = None;
        let _ = MenuItem::heading("Show").show(ui);
        for (shows, id, name, ..) in TABS {
            if MenuItem::new(name).radio_mark(tab == shows).automation_key(format!("{keyed}.{id}")).show(ui).ran {
                picked = Some(Choice::Tab(shows));
            }
        }
        for (item, label, enabled) in [
            ("collapseAll", "Collapse all", true),
            ("back", "Back", back),
            ("addFolder", "Add a folder…", true),
            ("clearTags", "Clear the tags chosen", tagged),
        ] {
            if MenuItem::new(label).enabled(enabled).automation_key(format!("{keyed}.{item}")).show(ui).ran {
                picked = Some(Choice::Item(item));
            }
        }
        picked
    });
    shown.inner.flatten()
}

/// Does what the options menu or a header key chose. Returns the row Back went to, to bring into
/// view.
pub(super) fn choose(app: &mut LoopcraftApp, choice: Choice) -> Option<String> {
    match choice {
        Choice::Tab(tab) => app.browser.tab = tab,
        Choice::Item("collapseAll") => {
            app.browser.closed = SECTIONS.to_vec();
            app.browser.listing = Listing::default();
        }
        Choice::Item("back") => {
            let before = app.browser.back.pop()?;
            app.browser.cursor = Some(before.clone());
            return Some(before);
        }
        Choice::Item("addFolder") => add_folder(app),
        Choice::Item("clearTags") => app.browser.filter.clear(),
        _ => {}
    }
    None
}
