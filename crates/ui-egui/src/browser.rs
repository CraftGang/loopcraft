//! The browser: tabs and a search field over a tree of the current project, the plugin database
//! and the user's folders. Clicking a folder opens or closes it, an instrument adds a channel, an
//! effect goes onto the selected mixer track, an audio file is auditioned (and loaded on a
//! double-click). With the tree or the search field holding the keys, the arrow keys walk the rows
//! and Enter loads. Audio files, SoundFonts, plugins and patterns can be dragged out, onto the
//! channel rack, the playlist or a mixer track: [`DragPayload`]'s methods say what a drop does
//! where.
//!
//! Its title bar has the options menu, Collapse all and Back (to the row selected before). Any
//! file, instrument, effect or preset can be starred (from its menu, or the star at its right
//! end under the pointer) to keep it in the Favourites tab, and tagged from its menu; the TAGS
//! key in the footer narrows the tree to what carries the tags chosen. A file selected shows its
//! title, date, size and path over the footer.

use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

use craft::behavior::{DisplayOrder, ItemSource, Selection, SelectionChange};
use craft::i18n::{TimePrecision, utc_stamp};
use craft::theme::variant::Tone;
use craft::ui::buttons::{Button, IconButton};
use craft::ui::contract::{
    Bind, CollectionEvent, LeadSource, ListDrag, Props as _, SelectMode, Show as _, ShowCollection as _, ShowContainer as _, SizeLimits, Sizing, Tracked,
    Trigger, bind_tracked,
};
use craft::ui::display::Text;
use craft::ui::docking::PanelSpec;
use craft::ui::form::{Field, FieldGroup};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::{List, ListRow, RowEvent, RowInk, TrailingFace, TrailingPart};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::env::Env;
use craft::ui::runtime::focus::FocusRequest;
use craft::ui::tabs::{Tab as TabFace, TabKind, TabStrip};
use craft::ui::text::TextField;
use egui::{Ui, vec2};
use loopcraft_engine::library;
use serde_json::json;

mod actions;
pub(crate) mod model;

use actions::Choice;
pub(crate) use model::Tab;
use model::{Act, Kind, Node, Section, Tree};

use crate::glyphs::Icon;
use crate::widgets::menu_id;
use crate::{DragPayload, LoopcraftApp};

/// The browser's state on one carrier: the tab, the closed sections, the cursor row, the selected
/// file's facts, the open folders' entries, the search and its reply, the last audition's note,
/// the Back history and the tag filter. The tree itself is not kept: it is built each pass.
#[derive(Default)]
pub(crate) struct Browser {
    /// The tab shown.
    pub tab: Tab,
    /// The sections closed, by their keys (`patterns`, `files`, …).
    pub closed: Vec<&'static str>,
    /// The id of the row the keyboard is on (`browser.channel0`).
    pub cursor: Option<String>,
    /// What the panel over the footer says about the file the cursor is on; set when the cursor
    /// moves, never per pass.
    pub about: Option<About>,
    /// The open folders on disk and what was listed in each.
    pub listing: model::Listing,
    /// What the search field holds. Tracked, so the tree built from it reruns the pass when the field edits it.
    pub query: Tracked<String>,
    /// The files the search found, for the query and the folders it was made over.
    pub found: Option<model::Found>,
    /// The file auditioned last and what its decode said about it: that row's tooltip.
    pub info: Option<(String, String)>,
    /// The rows the cursor was on before, the last last (Back).
    pub back: Vec<String>,
    /// The tags the tree is narrowed to: it shows what carries any of them.
    pub filter: Tracked<Vec<String>>,
}

/// What the panel over the footer says about the selected file.
pub(crate) struct About {
    /// Where the file is.
    pub path: String,
    /// When it was last changed, in UTC to the minute.
    pub date: String,
    /// How big it is, in the user's units.
    pub size: String,
}

/// The key of the divider between the browser and the workspace.
pub(crate) const DIVIDER_KEY: &str = "dock.browser";

/// The least width the browser's column narrows to.
const LEAST_WIDTH: f32 = 150.0;

/// The tabs in the order the tab row shows them: the tab, the name in its key, what assistive
/// technology calls it, its glyph and its tooltip.
const TABS: [(Tab, &str, &str, Icon, &str); 5] = [
    (Tab::All, "all", "All", Icon::Wave, "All: the project, the plugins and your folders"),
    (Tab::Project, "project", "Project", Icon::File, "Current project: its patterns, history and channels"),
    (Tab::Plugins, "plugins", "Plugins", Icon::Speaker, "Plugin database: the instruments and effects, and their presets"),
    (Tab::Files, "files", "Files", Icon::Folder, "Files: the folders you have added"),
    (Tab::Favorites, "favorites", "Favourites", Icon::Star, "Favourites: every file, instrument, effect and preset you starred"),
];

/// The star at a row's end that keeps it in the Favourites tab.
const STAR: TrailingPart = TrailingPart::new(0);

/// The dock spec of the browser panel: least width 150.
pub(crate) fn spec() -> PanelSpec {
    PanelSpec::new("Browser").limits(SizeLimits::at_least(vec2(LEAST_WIDTH, 0.0)))
}

/// The tone of a section's glyphs: the closest semantic tone to the colour production gave it.
fn tone(section: Section) -> Tone {
    match section {
        Section::Project | Section::Favorites => Tone::Accent,
        Section::Patterns | Section::History => Tone::Warn,
        Section::Channels => Tone::Info,
        Section::Plugins => Tone::Bad,
        Section::Effects => Tone::Good,
        Section::Files | Section::Dim => Tone::Neutral,
    }
}

/// Whether `node` is starred: a file among the `favorites`, a plugin or preset among the `items`.
fn is_favorite(node: &Node, favorites: &[String], items: &[String]) -> bool {
    match node.star() {
        Some(("path", path)) => favorites.iter().any(|f| f == path),
        Some((_, item)) => items.iter().any(|f| f == item),
        None => false,
    }
}

/// The row of `node`, keyed by its id. Its tooltip is where a file is, or what the file auditioned
/// last (`info`) holds; a row that can be starred has the star at its end, shown under the pointer
/// or while it is starred (`<row>.star`).
fn row<'r>(node: &Node, favorite: bool, info: Option<&(String, String)>) -> ListRow<'r> {
    let hint = match (&node.kind, info) {
        (Kind::File(path, _), Some((of, said))) if of == path => said.clone(),
        _ => node.hint().to_string(),
    };
    // `List::current` marks one key, and the tree has several current rows (the pattern, the channel, the history step), so each takes the row's highlight look.
    let mut row = ListRow::new(node.text.clone()).tone(tone(node.section)).highlight(node.current).tooltip(hint).automation_key(node.id.clone());
    if let Some(icon) = node.icon {
        row = row.icon(IconSpec::svg(icon.id()));
    }
    if node.section == Section::Dim {
        row = row.ink(RowInk::Muted);
    }
    if node.star().is_some() {
        let face = TrailingFace::Icon(IconSpec::svg(Icon::Star.id()));
        row = if favorite {
            row.trailing_part(STAR, face, "Take it out of the favourites").trailing_key(format!("{}.star", node.id)).trailing_tone(Tone::Accent)
        } else {
            row.trailing_part_revealed(STAR, face, "Star it: keep it in the Favourites tab").trailing_key(format!("{}.star", node.id))
        };
    }
    row
}

/// The tabs, keyed by their place in [`TABS`].
struct Tabs;

impl DisplayOrder<usize> for Tabs {
    fn len(&self) -> usize {
        TABS.len()
    }

    fn key(&self, at: usize) -> usize {
        at
    }

    fn index_of(&self, key: &usize) -> Option<usize> {
        (*key < TABS.len()).then_some(*key)
    }

    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        TABS.get(at).map(|(_, _, name, ..)| Cow::Borrowed(*name))
    }
}

impl ItemSource<usize> for Tabs {}

/// The title bar: the options key and its menu, Collapse all, Back and the title. Returns the row
/// Back went to, to bring into view.
fn header(app: &mut LoopcraftApp, ui: &mut Ui) -> Option<String> {
    let (tab, back, tagged) = (app.browser.tab, !app.browser.back.is_empty(), !app.browser.filter.is_empty());
    let mut chosen = None;
    let _ = Row::new().show(ui, |ui, _| {
        let opener = IconButton::new(Icon::Down.id())
            .label("Browser options")
            .tooltip("Browser options: which tab shows, collapse all, back, add a folder")
            .automation_key("browser.options")
            .show(ui);
        if let Some(choice) = actions::options(ui, &opener.response, tab, back, tagged) {
            chosen = Some(choice);
        }
        let collapse = IconButton::new(Icon::Up.id()).label("Collapse all").tooltip("Collapse all: close every open folder").automation_key("browser.collapse");
        if collapse.show(ui).clicked() {
            chosen = Some(Choice::Item("collapseAll"));
        }
        let before = IconButton::new(Icon::Left.id()).label("Back").tooltip("Back: to the row selected before").enabled(back).automation_key("browser.back");
        if before.show(ui).clicked() {
            chosen = Some(Choice::Item("back"));
        }
        let _ = Text::new("Browser").show(ui);
    });
    chosen.and_then(|choice| actions::choose(app, choice))
}

/// The row of tabs, each a glyph: a click shows its tab.
fn tabs(app: &mut LoopcraftApp, ui: &mut Ui) {
    let shown = TABS.iter().position(|(tab, ..)| *tab == app.browser.tab).unwrap_or(0);
    let out = TabStrip::new("Browser tabs").kind(TabKind::Icon).shown(shown).automation_key("browser.tabs").show_items(ui, &Tabs, &mut |key, _| {
        let Some(&(_, id, name, icon, hint)) = TABS.get(*key) else { return TabFace::new("") };
        TabFace::new(name).icon(icon.id()).tooltip(hint).automation_key(format!("browser.tab.{id}"))
    });
    // A click (or Space or Enter on the lead) selects a tab; the overflow menu picks one.
    let selected = out.response.events.iter().rev().find_map(|event| match event {
        CollectionEvent::Selection { change: SelectionChange::Set(keys), .. } => keys.last().copied(),
        CollectionEvent::Selection { change: SelectionChange::Toggle(key), .. } => Some(*key),
        _ => None,
    });
    if let Some((tab, ..)) = out.picked.or(selected).and_then(|at| TABS.get(at)) {
        app.browser.tab = *tab;
    }
}

/// The tree of this pass. The search's files are brought up to date first: the folders are walked
/// again only when the query or the folders differ from the ones `found` was made for, so an
/// agent's `browser.addFolder` (which changes the folders without a click here) is searched too.
fn build(app: &mut LoopcraftApp) -> Tree {
    let query = app.browser.query.trim().to_lowercase();

    if !query.is_empty() && matches!(app.browser.tab, Tab::All | Tab::Files) {
        let roots = library::folders();
        if !app.browser.found.as_ref().is_some_and(|found| found.is_for(&query, &roots)) {
            let reply = app.exec("browser.search", json!({"query": query, "limit": model::MAX_FOUND})).unwrap_or_default();
            app.browser.found = Some(model::Found::new(query, roots, &reply));
        }
    }
    model::build(app, &app.browser)
}

/// What the search field reported in this pass.
#[derive(Default)]
struct Typed {
    /// Up (`Some(true)`) or Down (`Some(false)`) in the field.
    up_down: Option<bool>,
    /// Enter in the field.
    submitted: bool,
    /// Escape in the field.
    escaped: bool,
}

/// The footer: the TAGS key and its menu, the search field, the Find key and the Reveal key (on
/// platforms with a file manager). `focus` gives the search field the caret, in the pass Tools ▸
/// Browser find asked for it. Escape clears the search; a tag picked narrows the tree to it.
fn footer(app: &mut LoopcraftApp, ui: &mut Ui, tree: &Tree, focus: bool) -> Typed {
    let mut all: Vec<String> = library::tags().into_values().flatten().collect();
    all.sort();
    all.dedup();
    // A tag that is gone narrows nothing.
    if app.browser.filter.iter().any(|tag| !all.contains(tag)) {
        app.browser.filter.retain(|tag| all.contains(tag));
    }
    let filter = app.browser.filter.to_vec();
    let place = app.browser.cursor.as_deref().and_then(|key| tree.get(key)).and_then(|node| match &node.kind {
        Kind::File(path, _) | Kind::Dir { path, .. } => Some(path.clone()),
        _ => None,
    });
    let file_system = actions::file_system(ui);
    // A tag to tick or untick, or `None` to clear them all.
    let mut picked: Option<Option<String>> = None;
    let mut typed = Typed::default();
    let mut reveal = false;
    let _ = Row::new().show(ui, |ui, _| {
        let opener = Button::new("TAGS")
            .selected(!filter.is_empty())
            .tooltip("Tags: show only what carries the tags you choose (tag a row from its menu)")
            .automation_key("browser.tags")
            .show(ui);
        let shown = Menu::new("Tags").opened_by(&opener.response, Trigger::Click).show(ui, |ui, _| {
            let mut chosen = None;
            let _ = MenuItem::heading(if all.is_empty() { "No tags yet: tag a row from its menu" } else { "Show what carries" }).show(ui);
            for tag in &all {
                let item = MenuItem::new(tag.clone()).check(filter.contains(tag)).automation_key(format!("browser.tags.menu.{}", menu_id(tag)));
                if item.show(ui).ran {
                    chosen = Some(Some(tag.clone()));
                }
            }
            if MenuItem::new("Clear").enabled(!filter.is_empty()).automation_key("browser.tags.menu.clear").show(ui).ran {
                chosen = Some(None);
            }
            chosen
        });
        if let Some(chosen) = shown.inner.flatten() {
            picked = Some(chosen);
        }
        let mut field = TextField::new("Search", bind_tracked!(app.browser.query))
            .placeholder("Search…")
            .up_down_reports()
            .submits()
            .sizing(Sizing::Fill)
            .tooltip("Search the project, the plugins and your folders")
            .automation_key("browser.search");
        if focus {
            field = field.request_focus(FocusRequest::Take);
        }
        let edit = field.show(ui);
        typed = Typed { up_down: edit.up_down, submitted: edit.submitted, escaped: edit.escaped };
        // The Find key is Tools ▸ Browser find: its tooltip shows the command's shortcut.
        let _ = IconButton::command(Icon::Search.id(), "tools.browserFind").label("Search").automation_key("browser.find").show(ui);
        if file_system {
            let key = IconButton::new(Icon::Folder.id())
                .label("Show the selected file or folder in the file manager")
                .enabled(place.is_some())
                .automation_key("browser.reveal");
            reveal |= key.show(ui).clicked();
        }
    });
    if typed.escaped && !app.browser.query.is_empty() {
        app.browser.query.clear();
    }
    match picked {
        Some(Some(tag)) if app.browser.filter.contains(&tag) => app.browser.filter.retain(|chosen| *chosen != tag),
        Some(Some(tag)) => app.browser.filter.push(tag),
        Some(None) => app.browser.filter.clear(),
        None => {}
    }
    if reveal && let Some(path) = &place {
        crate::jobs::reveal(app, ui, Path::new(path));
    }
    typed
}

/// The row an arrow key in the search field moves the cursor to: the one before it (`up`) or after
/// it in this pass's tree, clamped to the first and the last; the first row when the cursor is on
/// none shown.
fn step(tree: &Tree, cursor: Option<&str>, up: bool) -> Option<String> {
    let last = tree.len().checked_sub(1)?;
    let at = cursor.and_then(|key| tree.nodes().iter().position(|node| node.id == key));
    let to = match at {
        Some(at) if up => at.saturating_sub(1),
        Some(at) => (at + 1).min(last),
        None => 0,
    };
    Some(tree.key(to))
}

/// The panel over the footer about the file the cursor is on: its title, date, size and path.
fn details(app: &LoopcraftApp, ui: &mut Ui) {
    let Some(about) = &app.browser.about else { return };
    let title = Path::new(&about.path).file_stem().and_then(|stem| stem.to_str()).unwrap_or(&about.path).to_string();
    let lines = [("Title", title.as_str()), ("Date", about.date.as_str()), ("Size", about.size.as_str()), ("Path", about.path.as_str())];
    let _ = FieldGroup::new("Selected file").tooltip("The selected file: its title, date, size and where it is").automation_key("browser.about").show(
        ui,
        |ui, _| {
            for (label, value) in lines {
                let _ = Field::new(label).value(value).show(ui, |_, _| {});
            }
        },
    );
}

/// What the panel over the footer says about the row `cursor` of `tree`: the file's facts, or
/// nothing for a row that is no file.
fn facts(ui: &Ui, tree: &Tree, cursor: Option<&str>) -> Option<About> {
    let node = tree.get(cursor?)?;
    let Kind::File(path, _) = &node.kind else { return None };
    let meta = std::fs::metadata(path).ok();
    let modified = meta.as_ref().and_then(|m| m.modified().ok()).and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok());
    Some(About {
        path: path.clone(),
        date: modified.map_or_else(|| "?".into(), |since| utc_stamp(i64::try_from(since.as_secs()).unwrap_or(i64::MAX), TimePrecision::Minutes)),
        size: meta.map_or_else(|| "?".into(), |m| Env::of(ui).view().units().file_size(m.len())),
    })
}

/// Moves the cursor to the row `key` of `tree` and does `act` to it. The row the cursor was on
/// before (`last`) goes on Back's list when it is another one.
fn act_on(app: &mut LoopcraftApp, ui: &Ui, tree: &Tree, last: &mut Option<String>, key: &str, act: Act) {
    let Some(node) = tree.get(key) else { return };
    if let Some(before) = last.take().filter(|before| before != key) {
        let back = &mut app.browser.back;
        back.push(before);
        let over = back.len().saturating_sub(actions::MAX_BACK);
        back.drain(..over);
    }
    *last = Some(key.to_string());
    app.browser.cursor = Some(key.to_string());
    actions::apply(app, ui, node, act);
}

/// The tree as one list: rows keyed by their ids, the cursor as the keyboard's lead, the rows that
/// drag carrying their payloads, and `reveal` brought into view. Returns what was done to which
/// rows, in order; a star clicked and a tag picked from a row's menu are done here.
fn tree_list(app: &mut LoopcraftApp, ui: &mut Ui, tree: &Tree, reveal: Option<String>) -> Vec<(String, Act)> {
    let favorites = library::favorites();
    let items = library::favorite_items();
    let info = app.browser.info.clone();
    let carried: Arc<Vec<(String, DragPayload)>> = Arc::new(tree.nodes().iter().filter_map(|node| Some((node.id.clone(), node.payload()?))).collect());
    let selection = app.browser.cursor.clone().map_or_else(Selection::default, Selection::single);
    let mut list = List::<String>::new("Browser")
        .tree(true)
        .select(SelectMode::Single)
        .selection(Bind::given(selection))
        .keyboard_lead(Bind::bound(&mut app.browser.cursor))
        .drag_payload(move |drag: &ListDrag<String>| carried.iter().find(|(id, _)| *id == drag.grabbed).map(|(_, payload)| payload.clone()))
        .sizing(Sizing::Fill)
        .automation_key("browser.tree");
    if let Some(key) = reveal {
        list = list.reveal(key);
    }
    // PLAN: `Tree::get` scans every row; browser-w4's `build` should keep a key-to-position index for `get` and `index_of`.
    let out = list.show_items(ui, tree, &mut |key, icx| {
        let Some(node) = tree.get(key) else { return ListRow::new("") };
        row(node, is_favorite(node, &favorites, &items), info.as_ref()).state(icx.row.clone())
    });

    let mut acts = Vec::new();
    // A click on a folder's disclosure reports the open change; the click it also is does not
    // toggle the folder back.
    let mut opened: Vec<&String> = Vec::new();
    for event in &out.events {
        match event {
            CollectionEvent::Open(change) => {
                opened.push(&change.key);
                acts.push((change.key.clone(), if change.open { Act::Expand } else { Act::Collapse }));
            }
            CollectionEvent::LeadMoved { key, by: LeadSource::Keys, .. } => acts.push((key.clone(), Act::Arrive)),
            CollectionEvent::Selection { change: SelectionChange::Set(keys), by: LeadSource::Pointer, .. } => {
                if let Some(key) = keys.last() {
                    acts.push((key.clone(), Act::Click));
                }
            }
            CollectionEvent::Selection { change: SelectionChange::Toggle(key), by: LeadSource::Pointer, .. } | CollectionEvent::Picked { key, .. } => {
                acts.push((key.clone(), Act::Click));
            }
            CollectionEvent::Activate(key) => acts.push((key.clone(), Act::Open)),
            CollectionEvent::Item(key, RowEvent::Trailing { part, .. }) if *part == STAR => {
                if let Some((param, star)) = tree.get(key).and_then(Node::star) {
                    app.exec("browser.favorite", json!({param: star}));
                }
            }
            _ => {}
        }
    }
    acts.retain(|(key, act)| !(*act == Act::Click && opened.contains(&key)));
    if let Some(request) = &out.menu
        && let Some(node) = tree.get(&request.key)
        && let Some(act) = actions::menu(app, ui, &out.response, node, is_favorite(node, &favorites, &items))
    {
        acts.push((node.id.clone(), act));
    }
    acts
}

/// The browser panel's body, for the dock (`Panel::Browser`): the title bar and the tabs at the
/// top, the footer and the panel about the selected file at the bottom, the tree between them. The
/// dock draws the panel's surface and edge.
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui) {
    let asked = actions::search_requests(app);
    let _ = Stack::new().fill().show(ui, |ui, _| {
        let mut reveal = asked.reveal.clone();
        if let Some(row) = header(app, ui) {
            reveal = Some(row);
        }
        tabs(app, ui);

        // The cursor row as the pass began: a row acted on that is not it puts it on Back's list, and a
        // cursor that moved tells the panel over the footer about its file.
        let before = app.browser.cursor.clone();
        let mut last = before.clone();
        let tree = build(app);
        let acts = tree_list(app, ui, &tree, reveal);
        details(app, ui);
        let typed = footer(app, ui, &tree, asked.focus);
        if let Some(up) = typed.up_down
            && let Some(key) = step(&tree, app.browser.cursor.as_deref(), up)
        {
            act_on(app, ui, &tree, &mut last, &key, Act::Arrive);
        }
        if typed.submitted
            && let Some(key) = app.browser.cursor.clone()
        {
            act_on(app, ui, &tree, &mut last, &key, Act::Open);
        }
        for (key, act) in acts {
            act_on(app, ui, &tree, &mut last, &key, act);
        }
        if app.browser.cursor != before {
            app.browser.about = facts(ui, &tree, app.browser.cursor.as_deref());
        }
    });
}

#[cfg(test)]
mod tests {
    use egui::{Key, Pos2, pos2, vec2};
    use loopcraft_engine::Session;
    use loopcraft_project::{ClipSource, PluginKind};
    use serde_json::json;

    use super::model::Tab;

    use crate::rig::Rig;

    /// The key on screen of the browser row whose key ends in `tail`.
    fn row(rig: &Rig, tail: &str) -> String {
        let keys = rig.keys("browser.");
        keys.iter().find(|key| key.ends_with(tail)).cloned().unwrap_or_else(|| panic!("no row '…{tail}' in {keys:?}"))
    }

    /// The channels' names, in the rack's order.
    fn names(rig: &Rig) -> Vec<String> {
        rig.app().session.project.channels.iter().map(|c| c.name.clone()).collect()
    }

    /// The middle of the control `key`.
    fn centre(rig: &Rig, key: &str) -> Pos2 {
        rig.rect(key).center()
    }

    /// The line between the rack's rows `above` and `below`.
    fn between(rig: &Rig, above: &str, below: &str) -> Pos2 {
        let (a, b) = (rig.rect(above), rig.rect(below));
        pos2(a.center().x, (a.bottom() + b.top()) / 2.0)
    }

    #[test]
    fn search_takes_the_keyboard_and_the_arrows_walk_the_rows() {
        // On the rig's tiled desk, where the rack, the mixer and the playlist are all in sight to drop onto.
        let mut rig = Rig::with(Session::default(), 1.0 / 60.0);

        // Typing in Find narrows the tree and plays nothing on the typing keyboard.
        rig.run("tools.browserFind", json!({}));
        rig.text("zzzz");
        rig.h.key_down(Key::Z);
        rig.frames(3);
        assert_eq!(rig.value("browser.search").as_deref(), Some("zzzz"));
        assert!(rig.app().held.is_empty(), "no note while the search field has the caret");
        assert!(rig.has("browser.found.none"), "{:?}", rig.keys("browser."));
        rig.h.key_up(Key::Z);
        rig.frames(1);
        // Escape clears the search and hands the keyboard back.
        rig.key("Escape");
        assert_eq!(rig.app().browser.query.as_str(), "");
        rig.h.key_down(Key::X);
        rig.frames(3);
        assert_eq!(rig.app().held.len(), 1, "and the typing keyboard plays again");
        rig.h.key_up(Key::X);
        rig.frames(1);

        // A click gives the tree the keys (and closes the section clicked). Up and Down walk the
        // rows; Right and Left open and close a folder.
        rig.click("browser.folder.project");
        let at = |rig: &Rig| {
            (
                rig.app().browser.cursor.clone().unwrap_or_default(),
                rig.app().browser.closed.contains(&"project"),
                rig.app().browser.closed.contains(&"patterns"),
            )
        };
        assert_eq!(at(&rig), ("browser.folder.project".to_string(), true, false));
        for (key, cursor, project, patterns) in [
            ("ArrowRight", "browser.folder.project", false, false),
            ("ArrowDown", "browser.folder.patterns", false, false),
            ("ArrowLeft", "browser.folder.patterns", false, true),
            ("ArrowRight", "browser.folder.patterns", false, false),
            ("ArrowUp", "browser.folder.project", false, false),
        ] {
            rig.key(key);
            assert_eq!(at(&rig), (cursor.to_string(), project, patterns), "{key}");
        }

        // A SoundFont in an added folder: Enter on its row adds a channel that plays it.
        let dir = std::env::temp_dir().join(format!("loopcraft-ui-browser-sf2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Keys.sf2"), b"RIFF").unwrap();
        // A tenth of a second of 16-bit mono, for the drags further down.
        let (rate, frames) = (48_000u32, 4_800u32);
        let mut wav = [&b"RIFF"[..], &(36 + frames * 2).to_le_bytes(), b"WAVEfmt ", &16u32.to_le_bytes(), &1u16.to_le_bytes(), &1u16.to_le_bytes()].concat();
        wav.extend(
            [&rate.to_le_bytes()[..], &(rate * 2).to_le_bytes(), &2u16.to_le_bytes(), &16u16.to_le_bytes(), b"data", &(frames * 2).to_le_bytes()].concat(),
        );
        wav.extend((0..frames).flat_map(|i| (((i as f32 * 0.05).sin() * 9000.0) as i16).to_le_bytes()));
        for name in ["Boom.wav", "Tick.wav"] {
            std::fs::write(dir.join(name), &wav).unwrap();
        }
        let folder = dir.to_string_lossy().into_owned();
        rig.run("browser.addFolder", json!({"path": folder}));
        rig.h.state_mut().browser.tab = Tab::Files;
        rig.frames(3);
        rig.click(&format!("browser.dir.{folder}"));
        let keys = row(&rig, "Keys.sf2");
        rig.click(&keys);
        let channels = rig.app().session.project.channels.len();
        rig.key("Enter");
        let project = &rig.app().session.project;
        let added = project.channels.last().unwrap();
        assert_eq!(project.channels.len(), channels + 1);
        assert_eq!((added.name.as_str(), added.plugin.kind), ("Keys", PluginKind::SoundFont));
        assert!(added.plugin.sample.ends_with("Keys.sf2"), "{}", added.plugin.sample);

        // Rows drag out of the browser. An audio file let go between the second and third rows is
        // a new sampler channel there.
        let (boom, tick) = (row(&rig, "Boom.wav"), row(&rig, "Tick.wav"));
        rig.drag(centre(&rig, &boom), between(&rig, "rack.1.name", "rack.2.name"));
        assert_eq!(names(&rig), ["Kick", "Clap", "Boom", "Hat", "Snare", "Keys"]);
        // On the middle of a sampler's row it replaces the sample; on a drum synth's it cannot, and is a new channel.
        rig.drag(centre(&rig, &tick), centre(&rig, "rack.2.name"));
        let project = rig.app().session.project.clone();
        assert!(project.channels.len() == 6 && project.channels[2].plugin.sample.ends_with("Tick.wav"), "{:?}", names(&rig));
        rig.drag(centre(&rig, &tick), centre(&rig, "rack.0.name"));
        assert_eq!(names(&rig)[..2], ["Kick", "Tick"]);
        // A SoundFont only loads into a SoundFont player; anywhere else it brings its own.
        rig.drag(centre(&rig, &keys), centre(&rig, "rack.3.name"));
        assert_eq!((names(&rig).len(), names(&rig)[4].as_str()), (8, "Keys"));
        // On the playlist an audio file is a channel and its clip on the track and the beat under the pointer.
        let beat = crate::playlist::View::default().px_per_tick() * 96.0;
        let on_track = |rig: &Rig, track: &str, beats: f32| pos2(rig.rect("playlist.ruler").left() + beats * beat, rig.rect(track).center().y);
        rig.drag(centre(&rig, &boom), on_track(&rig, "playlist.track2.name", 2.3));
        let project = rig.app().session.project.clone();
        let (clip, take) = (project.clips.last().unwrap(), project.channels.last().unwrap());
        assert_eq!((project.channels.len(), take.name.as_str(), clip.track, clip.start), (9, "Boom", 2, 192));
        assert_eq!(clip.source, ClipSource::Audio { channel: take.id });
        // Outside any panel that takes it, a drag does nothing.
        rig.drag(centre(&rig, &boom), centre(&rig, "browser.search"));
        assert_eq!(rig.app().session.project.channels.len(), 9);

        // A pattern goes onto the playlist as a clip of it; an instrument onto the rack, an effect onto a mixer track.
        rig.h.state_mut().browser.tab = Tab::All;
        rig.h.state_mut().browser.closed.extend(["files", "channels", "history", "generators"]);
        rig.frames(3);
        rig.drag(centre(&rig, "browser.pattern0"), on_track(&rig, "playlist.track4.name", 4.1));
        let project = rig.app().session.project.clone();
        let clip = project.clips.last().unwrap();
        assert_eq!((clip.track, clip.start, &clip.source), (4, 384, &ClipSource::Pattern { index: 0 }));
        rig.drag(centre(&rig, "browser.plugin.reverb"), centre(&rig, "mixer.2.volume"));
        let project = rig.app().session.project.clone();
        assert_eq!(project.mixer[2].effects.iter().map(|fx| fx.plugin.kind).collect::<Vec<_>>(), [PluginKind::Reverb]);
        // An effect is nothing to the rack, and an instrument nothing to the mixer.
        rig.drag(centre(&rig, "browser.plugin.reverb"), centre(&rig, "rack.0.name"));
        rig.h.state_mut().browser.closed.retain(|key| *key != "generators");
        rig.h.state_mut().browser.closed.push("effects");
        rig.frames(3);
        rig.drag(centre(&rig, "browser.plugin.pluck"), centre(&rig, "mixer.2.volume"));
        let project = rig.app().session.project.clone();
        assert_eq!((project.channels.len(), project.mixer[2].effects.len()), (9, 1));
        rig.drag(centre(&rig, "browser.plugin.pluck"), centre(&rig, "rack.0.name") + vec2(0.0, -14.0));
        assert_eq!((names(&rig).len(), names(&rig)[0].as_str()), (10, "Pluck"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
