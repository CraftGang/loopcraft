//! The file library behind the browser: folders the user has added, listed and searched on
//! demand, the files they marked as favourites, and audio files auditioned straight to the output
//! (never through the mix).

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use loopcraft_project::PluginKind;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{Command, cmd, flag, index, path_of, text};
use crate::scope::Scoped;
use crate::{Error, Result, Session, autosave, presets};

pub const COMMANDS: &[Command] = &[
    cmd("browser.addFolder", "Add folder to browser", "", "", "path", add_folder),
    cmd("browser.removeFolder", "Remove folder from browser", "", "", "path", remove_folder),
    cmd("browser.folders", "List browser folders", "", "", "", |_, _| Ok(json!(folders()))),
    cmd("browser.list", "List a folder", "", "", "path", list),
    cmd("browser.search", "Search the browser", "", "", "query, limit? (200)", search),
    cmd(
        "browser.favorite",
        "Favourite a browser item",
        "",
        "",
        "path (a file) | item (a browser row's id, for what is no file; an automation clip is starred with automation.favorite), on? (toggles when omitted)",
        favorite,
    ),
    cmd("browser.favorites", "List favourites", "", "", "", |s, _| {
        // The user's own (no automation row: those are the project's), then the open project's:
        // its starred automation clips, by their rows' ids.
        let items = favorite_items().into_iter().filter(|item| !automation_row(item)).collect();
        let clips = s.project.automation.iter().enumerate().filter(|(_, clip)| clip.favorite).map(|(i, _)| format!("{AUTOMATION_ROW}{i}"));
        Ok(json!([favorites(), items, clips.collect()].concat()))
    }),
    cmd(
        "browser.tag",
        "Tag a browser item",
        "",
        "",
        "key (a file's path or a browser row's id), tag (or name, as a prompt gives it), on? (toggles when omitted)",
        tag,
    ),
    cmd("browser.tags", "List browser tags", "", "", "", |_, _| Ok(json!(tags()))),
    cmd("browser.preview", "Preview audio file", "", "", "path", preview),
    cmd("browser.stopPreview", "Stop preview", "", "", "", |s, _| {
        s.with_renderer(|r| r.preview(None));
        Ok(Value::Null)
    }),
    cmd("tools.browserFind", "Browser find", "Tools/Browser find", "Ctrl+F", "query?", find),
    cmd("file.relink", "Relink missing file", "", "", "from (the saved path), to (replacement file) or page (zero-based candidate page)", relink),
];

/// Entries returned for one folder; a bigger folder is cut off there and says so.
const MAX_ENTRIES: usize = 2000;
/// Longest file auditioned whole (decoded size is what costs, not seconds).
const MAX_PREVIEW_BYTES: u64 = 200 * 1024 * 1024;
/// Entries one search looks at before it gives up, so a huge folder cannot stall the caller.
const MAX_WALK: usize = 20_000;
/// How far below an added folder a search goes.
const MAX_DEPTH: usize = 8;

/// What the user keeps in the browser, each list in the order they added to it.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Library {
    folders: Vec<String>,
    favorites: Vec<String>,
    /// Favourites that are no file (a plugin, a preset), by the id of their row in the browser.
    items: Vec<String>,
    /// The user's tags, by a file's path or a row's id.
    tags: BTreeMap<String, Vec<String>>,
}

fn store() -> Option<PathBuf> {
    Some(autosave::data_dir()?.join("library.json"))
}

/// The stored library; a file from before favourites is the bare folder list.
fn parse(bytes: &[u8]) -> Option<Library> {
    serde_json::from_slice(bytes).ok().or_else(|| Some(Library { folders: serde_json::from_slice(bytes).ok()?, ..Library::default() }))
}

/// The library as last read or written, so asking for it every frame costs a clone, not a file read.
static LIBRARY: Scoped<Option<Library>> = Scoped::new();

fn with<T>(f: impl FnOnce(&mut Library) -> T) -> T {
    LIBRARY.with(|library| f(library.get_or_insert_with(|| store().and_then(|p| crate::read_file(p).ok()).and_then(|bytes| parse(&bytes)).unwrap_or_default())))
}

/// Forgets the library as last read: the next ask reads it from the data folder again, as a new start of the app would.
pub fn reload() {
    LIBRARY.with(|library| *library = None);
}

/// The folders the user added, in the order they added them.
pub fn folders() -> Vec<String> {
    with(|l| l.folders.clone())
}

/// The files the user marked as favourites, in the order they marked them.
pub fn favorites() -> Vec<String> {
    with(|l| l.favorites.clone())
}

/// The browser rows that are no file the user marked as favourites, by id, in the order they marked them.
pub fn favorite_items() -> Vec<String> {
    with(|l| l.items.clone())
}

/// The user's tags, by a file's path or a browser row's id.
pub fn tags() -> BTreeMap<String, Vec<String>> {
    with(|l| l.tags.clone())
}

/// The longest tag.
const MAX_TAG: usize = 32;

/// Changes the library and writes it down; when it cannot be written it stays as it was.
fn edit(change: impl FnOnce(&mut Library)) -> Result<()> {
    with(|library| {
        let mut next = library.clone();
        change(&mut next);
        let path = store().ok_or_else(|| Error::Io("no user data folder to remember the browser's folders and favourites in".into()))?;
        let io = |e: std::io::Error| Error::Io(format!("{}: {e}", path.display()));
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        std::fs::write(&path, serde_json::to_vec_pretty(&next).map_err(|e| Error::Io(e.to_string()))?).map_err(io)?;
        *library = next;
        Ok(())
    })
}

/// Puts `path` on `list` (once) or takes it off.
fn keep(list: &mut Vec<String>, path: &str, on: bool) {
    list.retain(|f| f != path);
    if on {
        list.push(path.to_string());
    }
}

fn add_folder(_: &mut Session, p: &Value) -> Result<Value> {
    let path = path_of(p)?;
    if !Path::new(path).is_dir() {
        return Err(Error::NotFound(format!("folder {path}")));
    }
    if !folders().iter().any(|f| f == path) {
        edit(|l| keep(&mut l.folders, path, true))?;
    }
    Ok(json!(folders()))
}

fn remove_folder(_: &mut Session, p: &Value) -> Result<Value> {
    let path = path_of(p)?;
    edit(|l| keep(&mut l.folders, path, false))?;
    Ok(json!(folders()))
}

/// The id of an automation clip's browser row (`browser.automation<i>`). Such a row's star is the
/// clip's own, in the project (`automation.favorite`), never in the user's list.
fn automation_row(item: &str) -> bool {
    item.starts_with(AUTOMATION_ROW)
}

const AUTOMATION_ROW: &str = "browser.automation";

fn favorite(_: &mut Session, p: &Value) -> Result<Value> {
    if let Some(item) = text(p, "item").filter(|item| !item.is_empty()) {
        if automation_row(item) {
            return Err(Error::BadParam(format!("{item} is an automation clip: star it with automation.favorite, which keeps the star in the project")));
        }
        let on = flag(p, "on").unwrap_or(!favorite_items().iter().any(|f| f == item));
        edit(|l| keep(&mut l.items, item, on))?;
        return Ok(json!(favorite_items()));
    }
    let path = path_of(p)?;
    let marked = favorites().iter().any(|f| f == path);
    let on = flag(p, "on").unwrap_or(!marked);
    // A favourite that has since gone missing can still be taken off the list.
    if on && !Path::new(path).is_file() {
        return Err(Error::NotFound(format!("file {path}")));
    }
    if on != marked {
        edit(|l| keep(&mut l.favorites, path, on))?;
    }
    Ok(json!(favorites()))
}

fn tag(_: &mut Session, p: &Value) -> Result<Value> {
    let key = text(p, "key").filter(|key| !key.is_empty()).ok_or_else(|| Error::BadParam("'key' (a path or a row id) is required".into()))?;
    let tag: String = text(p, "tag")
        .or_else(|| text(p, "name"))
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .ok_or_else(|| Error::BadParam("'tag' is required".into()))?
        .chars()
        .take(MAX_TAG)
        .collect();
    let on = flag(p, "on").unwrap_or(!tags().get(key).is_some_and(|had| had.contains(&tag)));
    edit(|l| {
        let had = l.tags.entry(key.to_string()).or_default();
        keep(had, &tag, on);
        if had.is_empty() {
            l.tags.remove(key);
        }
    })?;
    Ok(json!(tags().get(key).cloned().unwrap_or_default()))
}

fn find(s: &mut Session, p: &Value) -> Result<Value> {
    s.view.browser = true;
    s.view.tools.find = Some(text(p, "query").unwrap_or("").to_string());
    Ok(Value::Null)
}

/// Points everything that plays the file at `from` to the file at `to`: the choice among the files
/// of a missing file's name that the browser's folders hold.
fn relink(s: &mut Session, p: &Value) -> Result<Value> {
    let from = text(p, "from").filter(|f| !f.is_empty()).ok_or_else(|| Error::BadParam("'from' (the path the project plays) is required".into()))?;
    if p.get("page").is_some() {
        if p.get("to").is_some() {
            return Err(Error::BadParam("choose either 'page' or 'to'".into()));
        }
        let page = index(p, "page", 0)?;
        let file = s.missing_files.get(from).ok_or_else(|| Error::NotFound(format!("no pending replacements for {from}")))?;
        return Ok(json!({"page": page, "pages": file.pages(), "matches": file.page(page)}));
    }
    let to = text(p, "to")
        .filter(|t| t.len() <= loopcraft_project::MAX_PATH)
        .ok_or_else(|| Error::BadParam("'to' (the path of the file to play instead) is required".into()))?;
    if !Path::new(to).is_file() {
        return Err(Error::NotFound(format!("file {to}")));
    }
    let impulse = s.project.plugins().any(|p| p.kind == PluginKind::Convolution && p.files().any(|f| f == from));
    s.relink(from, to)?;
    let mut warnings = s.load_samples();
    if impulse {
        let rate = s.with_renderer(|r| r.sample_rate()) as u32;
        warnings.extend(s.impulse_warning(to, rate));
    }
    Ok(json!({"warnings": warnings}))
}

/// A part of the plugin database the browser can be asked to open on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Every instrument and effect.
    Plugins,
    Presets,
}

pub(crate) fn open_at(s: &mut Session, place: Place) -> Result<Value> {
    s.view.browser = true;
    s.view.tools.place = Some(place);
    Ok(Value::Null)
}

/// What a file is to LoopCraft, by extension.
pub fn kind_of(path: &Path) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        e if loopcraft_audiofile::EXTENSIONS.contains(&e) => "audio",
        "mid" | "midi" => "midi",
        "sf2" => "soundfont",
        e if e == crate::PROJECT_EXTENSION => "project",
        _ => "other",
    }
}

/// One entry of a folder: whether it is a folder itself, its name, full path and kind. Hidden
/// entries and files LoopCraft can do nothing with stay out of the way.
fn usable(entry: &std::fs::DirEntry, dir: bool) -> Option<(bool, String, String, &'static str)> {
    let name = entry.file_name().to_string_lossy().into_owned();
    let full = entry.path();
    let kind = if dir { "folder" } else { kind_of(&full) };
    (!name.starts_with('.') && kind != "other").then(|| (dir, name, full.to_string_lossy().into_owned(), kind))
}

fn describe((_, name, path, kind): (bool, String, String, &'static str)) -> Value {
    json!({"name": name, "path": path, "kind": kind})
}

fn list(_: &mut Session, p: &Value) -> Result<Value> {
    let path = path_of(p)?;
    let mut entries: Vec<_> =
        std::fs::read_dir(path).map_err(|e| Error::Io(format!("{path}: {e}")))?.flatten().filter_map(|e| usable(&e, e.path().is_dir())).collect();
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())));
    let truncated = entries.len() > MAX_ENTRIES;
    entries.truncate(MAX_ENTRIES);
    Ok(json!({"entries": entries.into_iter().map(describe).collect::<Vec<_>>(), "truncated": truncated}))
}

#[derive(Default)]
struct Walk {
    files: Vec<Value>,
    truncated: bool,
    limited: bool,
    unavailable: bool,
}

/// Where the files a project plays at `paths` may have gone, now they are not there: for each,
/// the files of its name (any case) under the added folders, nearest the top first, each once.
/// The folders are walked once for them all. A notice explains why the list may be incomplete.
pub(crate) fn moved(paths: &[&str]) -> (BTreeMap<String, Arc<Vec<String>>>, Option<&'static str>) {
    // (A project saved on another system may use either separator.)
    let name = |path: &str| path.rsplit(['/', '\\']).next().unwrap_or(path).to_lowercase();
    let names: std::collections::HashSet<String> = paths.iter().map(|p| name(p)).collect();
    let mut seen = std::collections::HashSet::new();
    // Recovery keeps every match within the folder walk's entry budget.
    let found = walk(|file| names.contains(&file.to_lowercase()), MAX_WALK);
    let mut notice = if found.limited || found.truncated {
        Some("Browser search incomplete: folder scan limit reached")
    } else if found.unavailable {
        Some("Browser search incomplete: some folders or files could not be read")
    } else {
        None
    };
    let mut by_name = BTreeMap::<String, Arc<Vec<String>>>::new();
    for file in found.files {
        let Some(path) = file["path"].as_str() else { continue };
        if path.len() > loopcraft_project::MAX_PATH {
            notice.get_or_insert("Browser search incomplete: some paths are too long");
        } else {
            let name = name(path);
            if seen.insert((name.clone(), std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path)))) {
                Arc::make_mut(by_name.entry(name).or_default()).push(path.to_string());
            }
        }
    }
    let mut matches = BTreeMap::new();
    for path in paths {
        matches.entry(path.to_string()).or_insert_with(|| by_name.get(&name(path)).cloned().unwrap_or_default());
    }
    (matches, notice)
}

fn walk(hit: impl Fn(&str) -> bool, limit: usize) -> Walk {
    let mut queue: VecDeque<(PathBuf, usize)> = folders().into_iter().map(|f| (PathBuf::from(f), 0)).collect();
    let mut result = Walk::default();
    let mut budget = MAX_WALK;
    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            result.unavailable = true;
            continue;
        };
        for entry in entries {
            if budget == 0 {
                result.limited = true;
                return result;
            }
            budget -= 1;
            let Ok(entry) = entry else {
                result.unavailable = true;
                continue;
            };
            let Ok(metadata) = entry.path().metadata() else {
                result.unavailable = true;
                continue;
            };
            match usable(&entry, metadata.is_dir()) {
                Some((true, ..)) if depth < MAX_DEPTH => queue.push_back((entry.path(), depth + 1)),
                Some((true, ..)) => result.limited = true,
                Some(file) if !file.0 && hit(&file.1) => {
                    if result.files.len() == limit {
                        result.truncated = true;
                        return result;
                    }
                    result.files.push(describe(file));
                }
                _ => {}
            }
        }
    }
    result
}

/// Everything the browser shows whose name contains the query, whatever the case: patterns,
/// automation clips, channels, plugins, presets, then files in the added folders.
fn search(s: &mut Session, p: &Value) -> Result<Value> {
    let query = text(p, "query").map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty());
    let query = query.ok_or_else(|| Error::BadParam("'query' (the text to look for) is required".into()))?;
    let limit = index(p, "limit", 200)?.clamp(1, MAX_ENTRIES);
    let hit = |name: &str| name.to_lowercase().contains(&query);
    let named = |name: &str, kind: &str, key: &str, value: Value| json!({"name": name, "kind": kind, key: value});
    let project = &s.project;
    let mut matches: Vec<Value> =
        (project.patterns.iter().enumerate().filter(|(_, pat)| hit(&pat.name)).map(|(i, pat)| named(&pat.name, "pattern", "pattern", json!(i))))
            .chain(project.automation.iter().enumerate().filter(|(_, a)| hit(&a.name)).map(|(i, a)| named(&a.name, "automation", "automation", json!(i))))
            .chain(project.channels.iter().enumerate().filter(|(_, ch)| hit(&ch.name)).map(|(i, ch)| named(&ch.name, "channel", "channel", json!(i))))
            .chain(
                PluginKind::ALL
                    .iter()
                    .filter(|k| hit(k.label()))
                    .map(|k| named(k.label(), if k.is_generator() { "generator" } else { "effect" }, "plugin", json!(k.id()))),
            )
            .chain(presets::FACTORY.iter().filter(|pr| hit(pr.name)).map(|pr| named(pr.name, "preset", "plugin", json!(pr.kind.id()))))
            .collect();
    let files = walk(hit, limit.saturating_sub(matches.len()));
    let truncated = files.truncated || matches.len() > limit;
    matches.extend(files.files);
    matches.truncate(limit);
    Ok(json!({"matches": matches, "truncated": truncated, "unavailable": files.unavailable, "limited": files.limited}))
}

fn preview(s: &mut Session, p: &Value) -> Result<Value> {
    let path = path_of(p)?;
    let size = std::fs::metadata(path).map_err(|e| Error::Io(format!("{path}: {e}")))?.len();
    if size > MAX_PREVIEW_BYTES {
        return Err(Error::BadParam(format!("{path} is too large to preview ({} MB)", size / (1024 * 1024))));
    }
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    let bytes = crate::read_file(path).map_err(|e| Error::Io(format!("{path}: {e}")))?;
    let audio = loopcraft_audiofile::decode(bytes, ext.as_deref()).map_err(|e| Error::Io(format!("{path}: {e}")))?;
    let seconds = audio.frames() as f64 / f64::from(audio.sample_rate.max(1));
    let info = json!({"seconds": seconds, "sample_rate": audio.sample_rate, "channels": audio.channels.len()});
    let audio = std::sync::Arc::new(audio);
    s.with_renderer(|r| r.preview(Some(audio)));
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_list_and_preview() {
        let dir = std::env::temp_dir().join(format!("loopcraft-library-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Drums")).unwrap();
        let tone = loopcraft_dsp::AudioBuffer { sample_rate: 8000, channels: vec![(0..4000).map(|i| (i as f32 * 0.3).sin() * 0.5).collect()] };
        std::fs::write(dir.join("b tone.wav"), loopcraft_audiofile::encode_wav(&tone, loopcraft_audiofile::WavFormat::Pcm16)).unwrap();
        std::fs::write(dir.join("A song.mid"), b"MThd").unwrap();
        std::fs::write(dir.join("c piano.SF2"), b"RIFF").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        std::fs::write(dir.join(".hidden.wav"), b"x").unwrap();
        let path = dir.to_str().unwrap();

        let mut s = Session::default();
        let listed = s.execute("browser.list", &json!({"path": path})).unwrap();
        let names: Vec<_> =
            listed["entries"].as_array().unwrap().iter().map(|e| (e["name"].as_str().unwrap().to_string(), e["kind"].as_str().unwrap().to_string())).collect();
        assert_eq!(
            names,
            [
                ("Drums".into(), "folder".into()),
                ("A song.mid".into(), "midi".into()),
                ("b tone.wav".into(), "audio".into()),
                ("c piano.SF2".into(), "soundfont".into())
            ]
        );

        let info = s.execute("browser.preview", &json!({"path": dir.join("b tone.wav").to_str().unwrap()})).unwrap();
        assert_eq!(info["seconds"], 0.5);
        let mut block = vec![0.0f32; 2000];
        s.with_renderer(|r| r.render(&mut block));
        assert!(block.iter().any(|x| x.abs() > 0.05), "the preview is audible while the transport is stopped");
        assert_eq!(s.with_renderer(|r| r.peaks[0]), [0.0, 0.0], "and stays out of the mix");
        s.execute("browser.stopPreview", &json!({})).unwrap();
        s.with_renderer(|r| r.render(&mut block));
        assert!(block.iter().all(|x| *x == 0.0));

        assert!(s.execute("browser.addFolder", &json!({"path": path})).unwrap().as_array().unwrap().iter().any(|f| f == path));
        assert!(folders().iter().any(|f| f == path));
        assert!(!s.execute("browser.removeFolder", &json!({"path": path})).unwrap().as_array().unwrap().iter().any(|f| f == path));
        for (id, bad) in [
            ("browser.addFolder", json!({"path": dir.join("nope").to_str().unwrap()})),
            ("browser.list", json!({"path": dir.join("nope").to_str().unwrap()})),
            ("browser.preview", json!({"path": dir.join("A song.mid").to_str().unwrap()})),
            ("browser.preview", json!({})),
        ] {
            assert!(s.execute(id, &bad).is_err(), "{id} {bad}");
        }
        assert!(!s.can_undo(), "browsing is not an edit");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn search_favorites_and_find() {
        let dir = std::env::temp_dir().join(format!("loopcraft-library-search-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Deep/Deeper")).unwrap();
        for file in ["Zebra 808.wav", "Deep/Deeper/soft ZEBRA.WAV", "zebra notes.txt", "snare.wav"] {
            std::fs::write(dir.join(file), b"x").unwrap();
        }
        let (path, wav) = (dir.to_str().unwrap(), dir.join("Zebra 808.wav").to_string_lossy().into_owned());

        let mut s = Session::default();
        s.execute("browser.addFolder", &json!({"path": path})).unwrap();
        let found = s.execute("browser.search", &json!({"query": " zebra "})).unwrap();
        let names: Vec<_> = found["matches"].as_array().unwrap().iter().filter(|m| m["kind"] == "audio").map(|m| m["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Zebra 808.wav", "soft ZEBRA.WAV"], "any case, any depth, nearest first, only files LoopCraft can use");
        assert_eq!(found["truncated"], false);
        assert_eq!(found["unavailable"], false);
        assert!(found["matches"].as_array().unwrap().iter().any(|m| m["path"] == wav.as_str()));
        let one = s.execute("browser.search", &json!({"query": "zebra", "limit": 1})).unwrap();
        assert!(one["matches"].as_array().unwrap().len() == 1 && one["truncated"] == true);
        // Plugins and presets are found by name too.
        let saw = s.execute("browser.search", &json!({"query": "saw bass"})).unwrap();
        assert!(saw["matches"].as_array().unwrap().iter().any(|m| m["kind"] == "preset" && m["plugin"] == PluginKind::TripleOsc.id()));
        let osc = s.execute("browser.search", &json!({"query": PluginKind::TripleOsc.label()})).unwrap();
        assert!(osc["matches"].as_array().unwrap().iter().any(|m| m["kind"] == "generator"));

        let count = |list: Value| list.as_array().unwrap().iter().filter(|f| *f == wav.as_str()).count();
        assert_eq!(count(s.execute("browser.favorite", &json!({"path": wav})).unwrap()), 1);
        assert_eq!(count(s.execute("browser.favorite", &json!({"path": wav, "on": true})).unwrap()), 1, "marked once");
        assert_eq!(count(s.execute("browser.favorites", &json!({})).unwrap()), 1);
        assert!(parse(&std::fs::read(store().unwrap()).unwrap()).unwrap().favorites.contains(&wav), "and written down");
        assert_eq!(count(s.execute("browser.favorite", &json!({"path": wav})).unwrap()), 0, "toggles off");
        assert_eq!(parse(br#"["C:/Samples"]"#).unwrap().folders, ["C:/Samples"], "a list from before favourites still loads");

        s.view.browser = false;
        s.execute("tools.browserFind", &json!({"query": "zebra"})).unwrap();
        assert!(s.view.browser && s.view.tools.find.take().as_deref() == Some("zebra"));

        for (id, bad) in [
            ("browser.search", json!({})),
            ("browser.search", json!({"query": "  "})),
            ("browser.favorite", json!({})),
            ("browser.favorite", json!({"path": dir.join("nope.wav").to_str().unwrap(), "on": true})),
        ] {
            assert!(s.execute(id, &bad).is_err(), "{id} {bad}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
        let offline = s.execute("browser.search", &json!({"query": "offline-sample-pack"})).unwrap();
        assert_eq!(offline["matches"], json!([]));
        assert_eq!(offline["unavailable"], true);
        assert_eq!(offline["truncated"], false);
        s.execute("browser.removeFolder", &json!({"path": path})).unwrap();
        assert!(!s.can_undo(), "searching and starring are not edits");
    }

    #[test]
    fn a_moved_sample_is_found_in_the_browser_folders() {
        let dir = std::env::temp_dir().join(format!("loopcraft-library-moved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["old", "Samples/Kicks", "Other/A", "Other/B"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let tone = loopcraft_dsp::AudioBuffer { sample_rate: 8000, channels: vec![(0..800).map(|i| (i as f32 * 0.3).sin() * 0.5).collect()] };
        let wav = loopcraft_audiofile::encode_wav(&tone, loopcraft_audiofile::WavFormat::Pcm16);
        // (Joined part by part, as a walk of the folders spells them.)
        let at = |path: &str| path.split('/').fold(dir.clone(), |d, part| d.join(part)).to_string_lossy().into_owned();
        let (old, moved) = (at("old/Kick.wav"), at("Samples/Kicks/kick.WAV"));
        std::fs::write(&old, &wav).unwrap();
        // The two samplers added last.
        let samples = |s: &Session| s.project.channels.iter().rev().take(2).map(|c| c.plugin.sample.clone()).collect::<Vec<_>>();
        let warnings = |out: Value| out["warnings"].as_array().unwrap().iter().map(|w| w.as_str().unwrap().to_string()).collect::<Vec<_>>();

        // Two samplers share one file, and the project is saved and closed.
        let mut s = Session::default();
        s.execute("file.new", &json!({})).unwrap();
        for _ in 0..2 {
            s.execute("channel.add", &json!({"kind": "sampler", "sample": old})).unwrap();
        }
        let project = s.execute("file.save", &json!({"path": at("song")})).unwrap()["path"].as_str().unwrap().to_string();
        assert_eq!(samples(&s), [old.clone(), old.clone()]);

        // Gone, and found nowhere: it is reported, as before, and the project is left as it was.
        s.execute("file.new", &json!({})).unwrap();
        std::fs::rename(&old, &moved).unwrap();
        let mut fresh = Session::default();
        let said = warnings(fresh.execute("file.open", &json!({"path": project})).unwrap());
        assert!(said.len() == 1 && said[0].starts_with(&format!("{old}: ")), "{said:?}");
        assert!(samples(&fresh) == [old.clone(), old.clone()] && !fresh.dirty);

        // Moved into an added folder (deeper down, another case): both play it, unasked.
        std::fs::write(at("Other/notes.txt"), b"x").unwrap();
        for folder in ["Samples", "Samples/Kicks"] {
            s.execute("browser.addFolder", &json!({"path": at(folder)})).unwrap();
        }
        fresh.execute("channel.add", &json!({"kind": "triple-osc", "at": 0})).unwrap();
        assert_eq!(samples(&fresh), [old.clone(), old.clone()], "adding a synth leaves missing sample paths alone");
        fresh.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(samples(&fresh), [old.clone(), old.clone()]);
        fresh.execute("file.open", &json!({"path": project})).unwrap();
        assert_eq!(samples(&fresh), [moved.clone(), moved.clone()]);
        assert!(s.sample(&old).is_some());
        assert_eq!(warnings(s.execute("file.open", &json!({"path": project})).unwrap()), Vec::<String>::new(), "one file, though two folders reach it");
        assert_eq!(samples(&s), [moved.clone(), moved.clone()]);
        assert!(s.sample(&moved).is_some() && s.dirty, "it plays, and the project wants saving");
        s.execute("file.save", &json!({})).unwrap();
        // Saved, it opens straight from there, the folders no help any more.
        s.execute("browser.removeFolder", &json!({"path": at("Samples")})).unwrap();
        s.execute("browser.removeFolder", &json!({"path": at("Samples/Kicks")})).unwrap();
        let mut s = Session::default();
        assert_eq!(warnings(s.execute("file.open", &json!({"path": project})).unwrap()), Vec::<String>::new());
        assert!(samples(&s) == [moved.clone(), moved.clone()] && !s.dirty);

        // Two different files of its name: they are offered, and nothing is changed until one is chosen.
        std::fs::rename(&moved, &old).unwrap();
        s.execute("file.relink", &json!({"from": moved, "to": old})).unwrap();
        s.execute("file.save", &json!({})).unwrap();
        std::fs::remove_file(&old).unwrap();
        let (a, b) = (at("Other/A/kick.wav"), at("Other/B/KICK.wav"));
        std::fs::write(&a, &wav).unwrap();
        s.execute("browser.addFolder", &json!({"path": at("Other")})).unwrap();
        // One visible match cannot establish uniqueness if a subtree was skipped.
        let deep = (0..=MAX_DEPTH).fold(dir.join("Other"), |d, _| d.join("d"));
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("kick.wav"), &wav).unwrap();
        let opened = s.execute("file.open", &json!({"path": project})).unwrap();
        assert_eq!(opened["matches"][&old], 1);
        assert_eq!(s.execute("file.relink", &json!({"from": old, "page": 0})).unwrap()["matches"], json!([a]));
        assert!(warnings(opened)[0].contains("incomplete"));
        assert!(samples(&s) == [old.clone(), old.clone()] && !s.dirty);
        std::fs::remove_dir_all(dir.join("Other/d")).unwrap();

        std::fs::write(&a, b"broken").unwrap();
        let said = warnings(s.execute("file.open", &json!({"path": project})).unwrap());
        assert!(said.len() == 1 && said[0].contains(&a), "{said:?}");
        assert!(samples(&s) == [old.clone(), old.clone()] && !s.dirty);
        std::fs::write(&b, &wav).unwrap();
        let said = warnings(s.execute("file.open", &json!({"path": project})).unwrap());
        assert!(said.len() == 1 && said[0].starts_with(&format!("{old}: ")) && said[0].contains("file.relink"), "{said:?}");
        let page = s.execute("file.relink", &json!({"from": old, "page": 0})).unwrap();
        let choices = page["matches"].as_array().unwrap();
        assert!(choices.contains(&json!(a)) && choices.contains(&json!(b)));
        assert!(samples(&s) == [old.clone(), old.clone()] && !s.dirty);
        let error = s.execute("file.relink", &json!({"from": old, "to": a})).unwrap_err();
        assert!(error.to_string().contains(&a));
        assert!(samples(&s) == [old.clone(), old.clone()] && !s.dirty);
        let out = s.execute("file.relink", &json!({"from": old, "to": b})).unwrap();
        assert_eq!(warnings(out), Vec::<String>::new());
        assert!(samples(&s) == [b.clone(), b.clone()] && s.sample(&b).is_some() && s.dirty);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(samples(&s), [old.clone(), old.clone()], "a choice is undone as one step");

        for bad in [json!({"to": b}), json!({"from": old}), json!({"from": old, "to": at("Other/C/kick.wav")}), json!({"from": at("nothing.wav"), "to": b})] {
            assert!(s.execute("file.relink", &bad).is_err(), "{bad}");
        }
        s.execute("browser.removeFolder", &json!({"path": at("Other")})).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_paths_share_candidate_storage_and_page_the_last_match() {
        use loopcraft_project::{Channel, Plugin, Project};

        let dir = std::env::temp_dir().join(format!("loopcraft-recovery-pages-{}", std::process::id()));
        let audio = loopcraft_dsp::AudioBuffer { sample_rate: 48000, channels: vec![vec![0.0; 128]] };
        let wav = loopcraft_audiofile::encode_wav(&audio, loopcraft_audiofile::WavFormat::Pcm16);
        let packs = dir.join("packs");
        for i in 0..65 {
            let pack = packs.join(i.to_string());
            std::fs::create_dir_all(&pack).unwrap();
            std::fs::write(pack.join("kick.wav"), &wav).unwrap();
        }
        let mut project = Project::default();
        for i in 0..100 {
            let mut plugin = Plugin::new(PluginKind::Sampler);
            plugin.sample = dir.join("gone").join(i.to_string()).join("kick.wav").to_str().unwrap().to_owned();
            project.add_channel(Channel { plugin, ..Channel::default() }).unwrap();
        }
        let from = project.channels.last().unwrap().plugin.sample.clone();
        let mut s = Session::new(project);
        let saved = s.execute("file.save", &json!({"path": dir.join("test")})).unwrap();
        s.execute("browser.addFolder", &json!({"path": packs})).unwrap();
        let opened = s.execute("file.open", &json!({"path": saved["path"]})).unwrap();
        let counts = opened["matches"].as_object().unwrap();
        assert_eq!(counts.len(), 100);
        assert!(counts.values().all(|n| n == &json!(65)));
        assert!(opened["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).all(|w| !w.contains(packs.to_str().unwrap())));
        let candidates = &s.missing_files[&from].candidates;
        assert!(s.missing_files.values().all(|file| Arc::ptr_eq(candidates, &file.candidates)));
        let first = s.execute("file.relink", &json!({"from": from, "page": 0})).unwrap();
        let pages = first["pages"].as_u64().unwrap();
        assert!(pages > 1 && first["matches"].as_array().unwrap().len() < 65);
        let last = s.execute("file.relink", &json!({"from": from, "page": pages - 1})).unwrap();
        let to = last["matches"].as_array().unwrap().last().unwrap();
        assert!(s.execute("file.relink", &json!({"from": from, "page": -1})).is_err());
        assert!(s.execute("file.relink", &json!({"from": from, "page": 0, "to": to})).is_err());
        assert_eq!(s.execute("file.relink", &json!({"from": from, "page": pages})).unwrap()["matches"], json!([]));
        s.execute("file.relink", &json!({"from": from, "to": to})).unwrap();
        assert_eq!(s.project.channels.last().unwrap().plugin.sample, to.as_str().unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn choosing_a_silent_impulse_reports_the_reverb_fallback() {
        let dir = std::env::temp_dir().join(format!("loopcraft-relinked-impulse-{}", std::process::id()));
        let from = dir.join("old").join("hall.wav");
        let mut s = Session::default();
        s.execute("mixer.addEffect", &json!({"insert": 1, "kind": "convolution"})).unwrap();
        s.execute("mixer.effect", &json!({"insert": 1, "slot": 0, "sample": from})).unwrap();
        for (pack, value) in [("silent", 0.0), ("echo", 0.5)] {
            let folder = dir.join(pack);
            std::fs::create_dir_all(&folder).unwrap();
            let impulse = loopcraft_dsp::AudioBuffer { sample_rate: 48000, channels: vec![vec![value; 128]] };
            std::fs::write(folder.join("hall.wav"), loopcraft_audiofile::encode_wav(&impulse, loopcraft_audiofile::WavFormat::Pcm16)).unwrap();
        }
        let saved = s.execute("file.save", &json!({"path": dir.join("project")})).unwrap();
        s.execute("browser.addFolder", &json!({"path": dir})).unwrap();
        let opened = s.execute("file.open", &json!({"path": saved["path"]})).unwrap();
        assert_eq!(opened["matches"][from.to_str().unwrap()], 2);
        let to = dir.join("silent").join("hall.wav");
        let result = s.execute("file.relink", &json!({"from": from, "to": to})).unwrap();
        let warnings = result["warnings"].as_array().unwrap();
        assert!(warnings.iter().filter_map(Value::as_str).any(|w| w.contains(to.to_str().unwrap()) && w.contains("synthesised space")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn differently_named_symlinks_are_candidates_for_each_name() {
        let dir = std::env::temp_dir().join(format!("loopcraft-recovery-alias-{}", std::process::id()));
        let pack = dir.join("pack");
        std::fs::create_dir_all(&pack).unwrap();
        let (kick, drum) = (pack.join("kick.wav"), pack.join("drum.wav"));
        std::fs::write(&kick, b"sample").unwrap();
        std::os::unix::fs::symlink(&kick, &drum).unwrap();
        let mut s = Session::default();
        for root in [&dir, &pack] {
            s.execute("browser.addFolder", &json!({"path": root})).unwrap();
        }
        let (found, notice) = moved(&["old/kick.wav", "old/drum.wav"]);
        assert!(notice.is_none());
        assert_eq!(found["old/kick.wav"].as_slice(), [kick.to_str().unwrap()]);
        assert_eq!(found["old/drum.wav"].as_slice(), [drum.to_str().unwrap()]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn automation_clips_are_searched_and_listed_with_the_favourites() {
        let mut s = Session::default();
        for name in ["Filter sweep", "Tempo ramp", "Sweep back"] {
            s.execute("automation.add", &json!({"target": {"type": "tempo"}, "name": name})).unwrap();
        }
        // Found by name, any case, by their place in the project's list.
        let found = s.execute("browser.search", &json!({"query": "SWEEP"})).unwrap();
        let clips: Vec<_> = found["matches"].as_array().unwrap().iter().filter(|m| m["kind"] == "automation").cloned().collect();
        assert_eq!(
            clips,
            [json!({"name": "Filter sweep", "kind": "automation", "automation": 0}), json!({"name": "Sweep back", "kind": "automation", "automation": 2})]
        );
        // The starred ones are among the favourites, by their rows' ids, and only while starred.
        let clips = |s: &mut Session| {
            let all = s.execute("browser.favorites", &json!({})).unwrap();
            all.as_array().unwrap().iter().filter_map(Value::as_str).filter(|f| f.starts_with("browser.automation")).map(str::to_string).collect::<Vec<_>>()
        };
        assert!(clips(&mut s).is_empty());
        s.execute("automation.favorite", &json!({"automation": 1})).unwrap();
        assert_eq!(clips(&mut s), ["browser.automation1"]);
        s.execute("automation.remove", &json!({"automation": 0})).unwrap();
        assert_eq!(clips(&mut s), ["browser.automation0"], "the star went where the clip went");
        // An automation row is no item of the user's list: it is starred in the project only, and
        // listed once.
        let before = favorite_items();
        let refused = s.execute("browser.favorite", &json!({"item": "browser.automation0", "on": true})).unwrap_err().to_string();
        assert!(refused.contains("automation.favorite"), "{refused}");
        assert_eq!(favorite_items(), before, "the user's list is left as it was");
        assert_eq!(clips(&mut s), ["browser.automation0"], "once");
        // Another project's clip in the same place is no favourite.
        s.execute("file.new", &json!({})).unwrap();
        s.execute("automation.add", &json!({"target": {"type": "tempo"}, "name": "Other"})).unwrap();
        assert!(clips(&mut s).is_empty());
        s.execute("automation.favorite", &json!({"automation": 0})).unwrap();
        assert_eq!(clips(&mut s), ["browser.automation0"]);
        s.execute("automation.favorite", &json!({"automation": 0})).unwrap();
        assert!(clips(&mut s).is_empty());
    }
}
