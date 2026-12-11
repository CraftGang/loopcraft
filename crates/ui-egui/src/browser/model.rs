//! The browser's keyed projection over the shown nodes, rebuilt each pass: the tree of the
//! current project, the plugin database and the user's folders, narrowed by a search or tags.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use craft::behavior::{DisplayOrder, ItemSource};
use loopcraft_engine::{library, presets, userpresets};
use loopcraft_project::PluginKind;
use serde_json::{Value, json};

use super::Browser;
use crate::glyphs::Icon;
use crate::{DragPayload, LoopcraftApp};

/// How deep the file tree goes before a folder has to be added on its own.
const MAX_DEPTH: usize = 8;
/// File matches one search shows; past that it asks for a narrower one. The `limit` of the
/// `browser.search` request.
pub(crate) const MAX_FOUND: usize = 300;

/// A folder entry: name, path and kind ("folder", "audio", "midi", "soundfont" or "project").
pub(crate) type Entry = (String, String, String);

/// The entries in a `browser.list` or `browser.search` reply that are on disk.
fn entries(list: &Value) -> Vec<Entry> {
    let field = |e: &Value, key: &str| Some(e[key].as_str()?.to_string());
    list.as_array().into_iter().flatten().filter_map(|e| Some((field(e, "name")?, field(e, "path")?, field(e, "kind")?))).collect()
}

/// The browser's tabs: All, Project, Plugins, Files and Favourites.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Tab {
    /// The project, the plugins and the user's folders.
    #[default]
    All,
    /// The current project: its patterns, history and channels.
    Project,
    /// The plugin database: instruments, effects and their presets.
    Plugins,
    /// The folders the user added.
    Files,
    /// Every file, instrument, effect and preset the user starred.
    Favorites,
}

impl Tab {
    /// Every tab, in the order the tab row shows them.
    pub const ALL: [Tab; 5] = [Tab::All, Tab::Project, Tab::Plugins, Tab::Files, Tab::Favorites];
}

/// The part of the tree a row belongs to, which picks its tone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Section {
    /// The current project, and project files on disk.
    Project,
    /// The patterns, and MIDI files on disk.
    Patterns,
    /// The undo history.
    History,
    /// The channels.
    Channels,
    /// The plugin database, its instruments and presets.
    Plugins,
    /// The effects.
    Effects,
    /// The user's folders and their audio and SoundFont files.
    Files,
    /// The Favourites folder under Files.
    Favorites,
    /// Lettering that says something rather than being a thing: notes, "Add a folder…", the
    /// steps that can be redone.
    Dim,
}

/// What a row is, which decides what clicks, keys and its right-click menu do.
#[derive(Clone)]
pub(crate) enum Kind {
    /// A section of the tree, by its key in `Browser::closed`.
    Folder(&'static str),
    /// A folder on disk; the ones the user added (`root`) can be removed.
    Dir {
        /// Where it is.
        path: String,
        /// Whether the user added it, rather than it being listed in one.
        root: bool,
    },
    /// A file on disk: its path and kind.
    File(String, String),
    /// Runs a command; `menu` is what its right-click menu calls that (no menu when empty).
    Run {
        /// The command's id.
        command: &'static str,
        /// The command's parameters.
        params: Value,
        /// The label of the menu item that runs it.
        menu: &'static str,
    },
    /// Asks for a folder to add.
    AddFolder,
    /// Lettering only.
    Note,
}

/// A row of the tree.
#[derive(Clone)]
pub(crate) struct Node {
    /// The row's automation id and its key in the list (`browser.channel0`).
    pub id: String,
    /// How deep it is in the tree, 0 for a top section.
    pub depth: usize,
    /// Its glyph; a folder's open or closed flap is the list's disclosure glyph.
    pub icon: Option<Icon>,
    /// The section it belongs to, which picks its tone.
    pub section: Section,
    /// What it says.
    pub text: String,
    /// The selected pattern or channel, or where the project stands in its history.
    pub current: bool,
    /// Whether a folder is open; `None` for a row that holds nothing.
    pub open: Option<bool>,
    /// What it is.
    pub kind: Kind,
}

/// What was done to a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    /// The keyboard selection moved onto it.
    Arrive,
    /// A click.
    Click,
    /// A double-click or Enter.
    Open,
    /// Opened from the keyboard.
    Expand,
    /// Closed from the keyboard.
    Collapse,
    /// An item of its right-click menu, by label.
    Menu(&'static str),
}

impl Node {
    /// What the user's tags are kept by: a file's path, any other row's id.
    pub(crate) fn key(&self) -> &str {
        if let Kind::File(path, _) = &self.kind { path } else { &self.id }
    }

    /// How `browser.favorite` names the row, for a row that can be starred: a file by its `path`,
    /// an instrument, an effect or a preset as an `item`.
    pub(crate) fn star(&self) -> Option<(&'static str, &str)> {
        match &self.kind {
            Kind::File(path, _) => Some(("path", path)),
            Kind::Run { command: "channel.add" | "mixer.addEffect" | "preset.apply", .. } => Some(("item", &self.id)),
            _ => None,
        }
    }

    /// Whether the row is a thing the user can tag: a file, a pattern, a channel, a plugin or a preset (no step of the history).
    pub(crate) fn taggable(&self) -> bool {
        matches!(&self.kind, Kind::File(..)) || matches!(&self.kind, Kind::Run { command, .. } if *command != "edit.step")
    }

    /// What the hint bar says of the row. (A file says where it is instead, or what it holds.)
    pub(crate) fn hint(&self) -> &str {
        match &self.kind {
            Kind::Folder(_) => "Click to open or close this section",
            Kind::Dir { root: true, .. } => "One of your folders: click to open or close it, right-click to rescan it, process its audio files or remove it",
            Kind::Dir { .. } => "Folder: click to open or close it, right-click to rescan it or process its audio files",
            Kind::File(path, _) => path,
            Kind::Run { command, .. } => match *command {
                "pattern.select" => "Pattern: click to select it, or drag it onto the playlist",
                "channel.select" => "Channel: click to select it",
                "edit.step" => "History: click to go back or forward to this step",
                "channel.add" => "Instrument: click to add it as a channel, or drag it onto the channel rack",
                "mixer.addEffect" => "Effect: click to add it to the selected mixer track, or drag it onto a track",
                _ => "Preset: click to load it into the selected channel or mixer track; right-click for the same",
            },
            Kind::AddFolder => "Add a folder of yours: its audio, MIDI and project files are listed and searched here",
            // Lettering only: it says what it says.
            Kind::Note => &self.text,
        }
    }

    /// What dragging the row out of the browser carries: an audio file, a SoundFont or a MIDI
    /// file, a plugin or a pattern. The other rows stay where they are.
    pub(crate) fn payload(&self) -> Option<DragPayload> {
        match &self.kind {
            Kind::File(path, kind) if matches!(kind.as_str(), "audio" | "soundfont" | "midi") => Some(DragPayload::File(path.clone(), kind.clone())),
            Kind::Run { command: "channel.add" | "mixer.addEffect", params, .. } => {
                params["kind"].as_str().and_then(PluginKind::from_id).map(DragPayload::Plugin)
            }
            Kind::Run { command: "pattern.select", params, .. } => params["pattern"].as_u64().map(|i| DragPayload::Pattern(i as usize)),
            _ => None,
        }
    }
}

/// The folders on disk that are open, by path, with what was listed in each.
#[derive(Default)]
pub(crate) struct Listing {
    dirs: HashMap<String, Vec<Entry>>,
}

impl Listing {
    /// Opens the folder at `path` with what `listed`, its `browser.list` reply, holds.
    pub(crate) fn set(&mut self, path: String, listed: &Value) {
        self.dirs.insert(path, entries(&listed["entries"]));
    }

    /// Closes the folder at `path`.
    pub(crate) fn remove(&mut self, path: &str) {
        self.dirs.remove(path);
    }

    /// Whether the folder at `path` is open.
    pub(crate) fn contains(&self, path: &str) -> bool {
        self.dirs.contains_key(path)
    }

    /// The open folders, in no particular order.
    pub(crate) fn paths(&self) -> impl Iterator<Item = &str> {
        self.dirs.keys().map(String::as_str)
    }

    /// Keeps open only the folders `keep` says yes to.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.dirs.retain(|dir, _| keep(dir));
    }
}

/// The files one search found. The walk through the folders is made once, when the query or the
/// folders change, never per pass.
#[derive(Clone, Default)]
pub(crate) struct Found {
    query: String,
    roots: Vec<String>,
    files: Vec<Entry>,
    truncated: bool,
}

impl Found {
    /// What the `browser.search` `reply` found for `query` (trimmed and in lower case) over the
    /// folders `roots`.
    pub(crate) fn new(query: String, roots: Vec<String>, reply: &Value) -> Found {
        Found { query, roots, files: entries(&reply["matches"]), truncated: reply["truncated"] == true }
    }

    /// Whether this is the search for `query` (trimmed and in lower case) over `roots`.
    pub(crate) fn is_for(&self, query: &str, roots: &[String]) -> bool {
        self.query == query && self.roots == roots
    }
}

/// A row's glyph and section.
type Look = (Option<Icon>, Section);

/// The rows of the tree, top to bottom, as this pass shows them. Its `DisplayOrder` index is the
/// position in the rows, its key the row's id.
pub(crate) struct Tree {
    nodes: Vec<Node>,
    /// What is searched for, trimmed and in lower case; empty shows everything.
    query: String,
    closed: Vec<&'static str>,
    /// The user's tags by [`Node::key`], and the ones the tree is narrowed to (none: no narrowing).
    tags: BTreeMap<String, Vec<String>>,
    filter: Vec<String>,
}

impl Tree {
    fn new(browser: &Browser, closed: &[&'static str]) -> Tree {
        Tree { nodes: Vec::new(), query: browser.query.trim().to_lowercase(), closed: closed.to_vec(), tags: library::tags(), filter: browser.filter.to_vec() }
    }

    /// The rows, top to bottom.
    pub(crate) fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// The row with the id `id`, if this pass shows it.
    pub(crate) fn get(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|node| node.id == id)
    }

    /// Whether a search or tags narrow the tree: then every section is open, and the empty ones go.
    fn narrowed(&self) -> bool {
        !self.query.is_empty() || !self.filter.is_empty()
    }

    /// Adds a row, unless a search is on and its lettering does not match, or tags are chosen and it carries none of them.
    fn leaf(&mut self, id: String, depth: usize, look: Look, text: &str, current: bool, kind: Kind) {
        let (icon, section) = look;
        let node = Node { id, depth, icon, section, text: text.to_string(), current, open: None, kind };
        let tagged = self.filter.is_empty() || self.tags.get(node.key()).is_some_and(|tags| tags.iter().any(|tag| self.filter.contains(tag)));
        if tagged && (self.query.is_empty() || text.to_lowercase().contains(&self.query)) {
            self.nodes.push(node);
        }
    }

    /// Adds a row that is there whatever is searched for; `open` is a folder's state.
    fn fixed(&mut self, id: String, depth: usize, look: Look, text: &str, open: Option<bool>, kind: Kind) {
        let (icon, section) = look;
        self.nodes.push(Node { id, depth, icon, section, text: text.to_string(), current: false, open, kind });
    }

    /// Adds a section and says whether it is open; a search opens them all.
    fn folder(&mut self, key: &'static str, depth: usize, title: &str, section: Section) -> bool {
        let open = self.narrowed() || !self.closed.contains(&key);
        self.fixed(format!("browser.folder.{key}"), depth, (Some(Icon::Folder), section), title, Some(open), Kind::Folder(key));
        open
    }

    /// Adds a file; `list` tells the places one file can show up in apart (the folder tree, the
    /// favourites, the search results).
    fn file(&mut self, list: &str, depth: usize, name: &str, path: &str, kind: &str) {
        let look = match kind {
            "audio" => (Some(Icon::Audio), Section::Files),
            "midi" => (Some(Icon::Pattern), Section::Patterns),
            // An instrument on disk: the instruments' glyph in the files' tone.
            "soundfont" => (Some(Icon::Generator), Section::Files),
            _ => (Some(Icon::Generator), Section::Project),
        };
        self.leaf(format!("browser.{list}.{path}"), depth, look, name, false, Kind::File(path.to_string(), kind.to_string()));
    }

    /// Adds a folder on disk and, when it is open, what was listed in it. A folder listed empty is
    /// still open.
    fn directory(&mut self, listing: &Listing, path: &str, name: &str, depth: usize, root: bool) {
        let listed = listing.dirs.get(path);
        let look = (Some(Icon::Folder), Section::Files);
        self.fixed(format!("browser.dir.{path}"), depth, look, name, Some(listed.is_some()), Kind::Dir { path: path.to_string(), root });
        for (name, full, kind) in listed.into_iter().flatten() {
            if kind != "folder" {
                self.file("file", depth + 1, name, full, kind);
            } else if depth < MAX_DEPTH {
                self.directory(listing, full, name, depth + 1, false);
            }
        }
    }

    /// Drops the sections a search left empty: the ones with no deeper row kept after them.
    fn prune(&mut self) {
        let mut below = 0;
        let mut keep: Vec<bool> = (self.nodes.iter().rev())
            .map(|node| {
                let kept = !matches!(node.kind, Kind::Folder(_)) || below > node.depth;
                if kept {
                    below = node.depth;
                }
                kept
            })
            .collect();
        self.nodes.retain(|_| keep.pop().unwrap_or(true));
    }
}

/// The last part of `path`, or all of it when it has none.
pub(crate) fn file_name(path: &str) -> &str {
    Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or(path)
}

/// The tree of this pass, built from the app and the browser's state: the open tab with the
/// closed sections closed; with a search on or tags chosen, only what matches. The search's files
/// are `browser.found` as it is: the panel brings it up to date before it builds.
pub(crate) fn build(app: &LoopcraftApp, browser: &Browser) -> Tree {
    let favorites = library::favorites();
    if browser.tab == Tab::Favorites {
        return starred(app, browser, &favorites);
    }
    nodes(app, browser, browser.tab, &browser.closed, &favorites)
}

/// The Favourites tab: the files starred, then the instruments, effects and presets, in the
/// order they were starred, each as the other tabs show it.
fn starred(app: &LoopcraftApp, browser: &Browser, favorites: &[String]) -> Tree {
    let mut tree = Tree::new(browser, &[]);
    for path in favorites {
        tree.file("favorite", 0, file_name(path), path, library::kind_of(Path::new(path)));
    }
    // Everything there is, every section open, as the place to find the rest in.
    let mut everything = nodes(app, browser, Tab::All, &[], &[]).nodes;
    for item in library::favorite_items() {
        if let Some(at) = everything.iter().position(|node| node.id == item && node.star().is_some()) {
            tree.nodes.push(Node { depth: 0, ..everything.swap_remove(at) });
        }
    }
    if tree.nodes.is_empty() {
        let note = if tree.narrowed() { "Nothing matches" } else { "Star a file, an instrument, an effect or a preset to keep it here" };
        tree.fixed("browser.favorites.none".into(), 0, (None, Section::Dim), note, None, Kind::Note);
    }
    tree
}

/// The tree of `tab` (any but Favourites) with the sections `closed` closed and the files
/// `favorites` in the Favourites folder.
fn nodes(app: &LoopcraftApp, browser: &Browser, tab: Tab, closed: &[&'static str], favorites: &[String]) -> Tree {
    let project = &app.session.project;
    let mut tree = Tree::new(browser, closed);
    let searching = !tree.query.is_empty();
    let filtering = !tree.filter.is_empty();
    let run = |command, params| Kind::Run { command, params, menu: "" };
    if matches!(tab, Tab::All | Tab::Project) && tree.folder("project", 0, "Current project", Section::Project) {
        if tree.folder("patterns", 1, "Patterns", Section::Patterns) {
            for (i, pat) in project.patterns.iter().enumerate() {
                let look = (Some(Icon::Pattern), Section::Patterns);
                tree.leaf(format!("browser.pattern{i}"), 2, look, &pat.name, app.session.pattern == i, run("pattern.select", json!({"pattern": i})));
            }
        }
        // Undo history: every step by name. Click one to return to just after it. A search is
        // for things, not for what was done to them.
        if !tree.narrowed() && tree.folder("history", 1, "History", Section::History) {
            let (undo, redo) = app.session.history();
            let done = undo.len();
            let step = |steps: i64| if steps == 0 { Kind::Note } else { run("edit.step", json!({"steps": steps})) };
            let look = (Some(Icon::History), Section::History);
            tree.leaf("browser.history.start".into(), 2, look, "Project as opened", done == 0, step(-(done as i64)));
            for (i, label) in undo.iter().enumerate() {
                tree.leaf(format!("browser.history.{i}"), 2, look, label, i + 1 == done, step(-((done - 1 - i) as i64)));
            }
            for (j, label) in redo.iter().enumerate() {
                tree.leaf(format!("browser.history.redo{j}"), 2, (Some(Icon::History), Section::Dim), label, false, step(j as i64 + 1));
            }
        }
        if tree.folder("channels", 1, "Channels", Section::Channels) {
            for (i, ch) in project.channels.iter().enumerate() {
                let look = (Some(Icon::Channel), Section::Channels);
                tree.leaf(format!("browser.channel{i}"), 2, look, &ch.name, app.session.channel == i, run("channel.select", json!({"channel": i})));
            }
        }
    }
    if matches!(tab, Tab::All | Tab::Plugins) && tree.folder("plugins", 0, "Plugin database", Section::Plugins) {
        let look = |generator| if generator { (Some(Icon::Generator), Section::Plugins) } else { (Some(Icon::Effect), Section::Effects) };
        for (key, title, generators, command, menu) in [
            ("generators", "Generators", true, "channel.add", "Add as channel"),
            ("effects", "Effects", false, "mixer.addEffect", "Add to selected mixer track"),
        ] {
            let shown = look(generators);
            if tree.folder(key, 1, title, shown.1) {
                for kind in loopcraft_engine::workspace::visible_kinds().into_iter().filter(|k| k.is_generator() == generators) {
                    let params = json!({"kind": kind.id()});
                    let name = crate::workspace::kind_label(kind);
                    tree.leaf(format!("browser.plugin.{}", kind.id()), 2, shown, &name, false, Kind::Run { command, params, menu });
                }
            }
        }
        if tree.folder("presets", 1, "Presets", Section::Plugins) {
            // The factory presets, then the user's own (marked: they are saved, renamed and
            // deleted in the plugin's window).
            let own = userpresets::all();
            let factory = presets::FACTORY.iter().map(|preset| (preset.kind, preset.name, ""));
            for (kind, name, mark) in factory.chain(own.iter().map(|(kind, name)| (*kind, name.as_str(), "  (yours)"))) {
                // An instrument's preset goes to the selected channel, an effect's to the first
                // such effect on the selected mixer track.
                let (params, menu) = if kind.is_generator() {
                    (json!({"name": name}), "Load into selected channel")
                } else {
                    let effects = project.mixer.get(app.session.insert).map(|insert| &insert.effects);
                    let slot = effects.and_then(|fx| fx.iter().position(|slot| slot.plugin.kind == kind)).unwrap_or(0);
                    (json!({"name": name, "slot": slot}), "Load into selected mixer track")
                };
                let text = format!("{}: {name}{mark}", kind.label());
                let id = format!("browser.preset.{}.{name}", kind.id());
                tree.leaf(id, 2, look(kind.is_generator()), &text, false, Kind::Run { command: "preset.apply", params, menu });
            }
        }
    }
    if matches!(tab, Tab::All | Tab::Files) && tree.folder("files", 0, "Files", Section::Files) {
        if tree.folder("favorites", 1, "Favourites", Section::Favorites) {
            for path in favorites {
                tree.file("favorite", 2, file_name(path), path, library::kind_of(Path::new(path)));
            }
        }
        if searching {
            let found = browser.found.as_ref();
            for (name, path, kind) in found.into_iter().flat_map(|f| &f.files) {
                tree.file("found", 1, name, path, kind);
            }
            if found.is_some_and(|f| f.truncated) {
                let note = "More in your folders: narrow the search";
                tree.fixed("browser.found.more".into(), 1, (None, Section::Dim), note, None, Kind::Note);
            }
        } else if filtering {
            // The files that carry the tags, wherever they are: no folder is walked for them.
            let files: Vec<String> = tree.tags.keys().filter(|key| !key.starts_with("browser.")).cloned().collect();
            for path in files {
                tree.file("tagged", 1, file_name(&path), &path, library::kind_of(Path::new(&path)));
            }
        } else {
            for root in &library::folders() {
                tree.directory(&browser.listing, root, file_name(root), 1, true);
            }
            tree.fixed("browser.addFolder".into(), 1, (Some(Icon::Plus), Section::Dim), "Add a folder…", None, Kind::AddFolder);
        }
    }
    if tree.narrowed() {
        tree.prune();
        if tree.nodes.is_empty() {
            tree.fixed("browser.found.none".into(), 0, (None, Section::Dim), "Nothing matches", None, Kind::Note);
        }
    }
    tree
}

impl DisplayOrder<String> for Tree {
    fn len(&self) -> usize {
        self.nodes.len()
    }

    fn key(&self, at: usize) -> String {
        self.nodes.get(at).map(|node| node.id.clone()).unwrap_or_default()
    }

    fn depth(&self, at: usize) -> usize {
        self.nodes.get(at).map_or(0, |node| node.depth)
    }

    fn has_children(&self, at: usize) -> bool {
        self.nodes.get(at).is_some_and(|node| node.open.is_some())
    }

    fn open(&self, at: usize) -> bool {
        self.nodes.get(at).is_some_and(|node| node.open == Some(true))
    }

    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        self.nodes.get(at).map(|node| Cow::Borrowed(node.text.as_str()))
    }
}

impl ItemSource<String> for Tree {}
