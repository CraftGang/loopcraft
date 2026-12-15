//! Preferences: what LoopCraft remembers between runs (theme, options, audio and MIDI devices,
//! keyboard shortcuts, UI scale), kept as JSON in the user's data folder, and the commands that read, change and reset them.
//!
//! The theme and the on/off options live in the [`Session`]; the rest has no place there (it
//! belongs to the machine, not to a session), so it is kept here, process-wide, the way the
//! browser's folder list is. Hosts watch [`revision`] to learn that something changed.

use std::collections::{BTreeMap, BTreeSet};

use loopcraft_project::Project;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{Command, cmd, flag, index, missing, no_history, text};
use crate::controllers::Switches;
use crate::recopts::RecordOptions;
use crate::scope::Scoped;
use crate::{COMMANDS as ALL, Error, Result, Session, Theme, autosave, bounce, views, workspace};

pub const COMMANDS: &[Command] = &[
    cmd("options.get", "Read the preferences", "", "", "", |s, _| Ok(json!(s.prefs()))),
    cmd(
        "options.set",
        "Change preferences",
        "",
        "",
        "any of: theme (charcoal|dark|light), layout (tiled|windows), metronome, typing_keyboard, record_audio, precount, start_on_input, blend_notes, loop_record, step_edit, \
         auto_scroll, record_automation, punch, output_device, input_device ('' = system default), \
         input_channel (the first input channel recorded, counted from 0), input_stereo (it and the next one, as a stereo pair), \
         mono_files (one channel is kept as a mono file), record_offset_ms (-500–500: takes are moved this much earlier on top of the reported latency), \
         monitor_track (the mixer track Options > Monitor input plays through; 0 = master), \
         buffer_size (frames, 0 = device default), sample_rate (Hz, 0 = device default), ui_scale (0.5–2.5), autosave_secs (5–3600), default_tempo (10–522), \
         midi_inputs (names of the MIDI input ports to listen to), midi_velocity (see options.velocity), midi_output_port ('' = none), midi_remote, midi_output, midi_sync, midi_clock_in, midi_timecode, timecode_fps (24|25|30), shortcuts (see options.shortcut), hidden_toolbars (see view.toolbars), \n         backups_keep (0–100), backup_folder ('' = in the user data folder), favorite_plugins, hidden_plugins (plugin ids), plugin_folders (folders looked through for installed plugins), favorite_installed, hidden_installed (keys of installed plugins: see plugin.installed), \n         background (shade|solid|grid), background_tone (desk|panel|well|deep|accent|mint), groups, \n         recent_projects (paths, newest first: see file.recent), reopen_last (open the newest of them on start), \n         show_welcome (the welcome window on start, when no project opens), \n         high_contrast, reduce_motion (Settings > General: stronger lettering and outlines; no fades, easing or smooth scrolling)",
        set,
    ),
    no_history(cmd(
        "file.recent",
        "Recent projects",
        "",
        "",
        "index? (opens that one; one whose file is gone is taken off the list), clear? (empties the list); with neither, lists them newest first",
        recent,
    )),
    // The projects worked on are no setting: the list of recent ones stays.
    cmd("options.reset", "Reset preferences to defaults", "", "", "", |s, _| commit(s, Prefs { recent_projects: recent_projects(), ..Prefs::default() })),
    cmd(
        "options.shortcut",
        "Change a keyboard shortcut",
        "",
        "",
        "command (its id), shortcut? (like Ctrl+Shift+K, keys by their egui names; '' = none; left out = the command's own)",
        shortcut,
    ),
    cmd("options.resetShortcuts", "Reset keyboard shortcuts", "", "", "", |s, _| {
        let prefs = Prefs { shortcuts: BTreeMap::new(), ..s.prefs() };
        commit(s, prefs)
    }),
    cmd(
        "options.velocity",
        "MIDI input velocity curve",
        "",
        "",
        "port (a MIDI input port's name), curve? (linear|soft|hard|fixed), amount? (0–1: how far soft or hard bends; the velocity fixed plays at)",
        velocity,
    ),
    cmd("options.midi", "MIDI settings", "Options/MIDI settings", "", "", |s, _| open(s, Tab::Midi)),
    cmd("options.audio", "Audio settings", "Options/Audio settings", "", "", |s, _| open(s, Tab::Audio)),
    cmd("options.general", "General settings", "Options/General settings", "", "", |s, _| open(s, Tab::General)),
    cmd("options.theme", "Theme settings", "Options/Theme settings", "", "theme? (charcoal|dark|light: also switches to it)", |s, p| {
        if let Some(theme) = text(p, "theme") {
            set(s, &json!({"theme": theme}))?;
        }
        open(s, Tab::Theme)
    }),
    cmd("options.keyboard", "Keyboard shortcuts", "Options/Keyboard shortcuts", "", "", |s, _| open(s, Tab::Keyboard)),
    cmd("options.nextTheme", "Next theme", "Options/Next theme", "", "", |s, _| {
        let theme = s.view.theme.next();
        set(s, &json!({"theme": theme}))?;
        Ok(json!({"theme": theme}))
    }),
];

/// What the preferences file says of its own shape. Before 2 there was another default theme:
/// a file from then starts on Charcoal once; before 3 the desk was laid out as windows by
/// default: a file from then starts tiled once. After that the user's choice holds again.
pub const PREFS_VERSION: u32 = 3;

/// A page of the settings window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tab {
    Audio,
    Midi,
    General,
    Keyboard,
    Theme,
}

impl Tab {
    pub const ALL: [Tab; 5] = [Tab::Audio, Tab::Midi, Tab::General, Tab::Keyboard, Tab::Theme];

    /// The tab's name in ids: `options.<id>` opens it.
    pub fn id(self) -> &'static str {
        match self {
            Tab::Audio => "audio",
            Tab::Midi => "midi",
            Tab::Keyboard => "keyboard",
            Tab::General => "general",
            Tab::Theme => "theme",
        }
    }
}

fn open(s: &mut Session, tab: Tab) -> Result<Value> {
    s.view.settings = Some(tab);
    Ok(json!({"settings": tab, "theme": s.view.theme}))
}

/// Everything remembered between runs. Missing fields take their defaults and unknown ones are
/// ignored, so files from older and newer versions both load.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// [`PREFS_VERSION`] of the file; one that has none is from before 1.
    #[serde(default)]
    pub version: u32,
    pub theme: Theme,
    /// How the workspace windows are laid out (`view.layout`).
    pub layout: views::Layout,
    pub metronome: bool,
    pub typing_keyboard: bool,
    /// With Record armed, Play also captures the audio input.
    pub record_audio: bool,
    /// The recording switches of the Options menu.
    #[serde(flatten)]
    pub record: RecordOptions,
    /// Device names as the system reports them; empty is the system default.
    pub output_device: String,
    pub input_device: String,
    /// Requested output buffer in frames; 0 leaves it to the device.
    pub buffer_size: u32,
    /// Requested output rate in Hz; 0 leaves it to the device.
    pub sample_rate: u32,
    /// The first channel of the input device that is recorded (from 0), and whether the next one
    /// is recorded with it as a stereo pair.
    pub input_channel: u32,
    pub input_stereo: bool,
    /// A take of one channel is kept as a mono file (off: as a stereo file, the same on both sides).
    pub mono_files: bool,
    /// Milliseconds a take is moved earlier on top of the latency the devices report, for
    /// interfaces that misreport it (negative: later).
    pub record_offset_ms: f64,
    /// The mixer track the monitored input plays through; 0 is the master.
    pub monitor_track: u32,
    pub ui_scale: f64,
    /// Seconds between recovery copies of unsaved work.
    pub autosave_secs: u32,
    /// Tempo of new projects.
    pub default_tempo: f64,
    /// The MIDI input ports that are listened to, by name. One that is not connected just waits.
    pub midi_inputs: BTreeSet<String>,
    /// How the notes of each MIDI input port are struck, by port name; one not named is linear.
    pub midi_velocity: BTreeMap<String, Velocity>,
    /// The MIDI output port notes and clock are sent to, by name; empty is none.
    pub midi_output_port: String,
    /// MIDI remote control, output, master sync, external clock and time code (the Options menu's switches).
    #[serde(flatten)]
    pub controllers: Switches,
    /// Keyboard shortcuts that differ from the commands' own: command id to shortcut; empty is none.
    pub shortcuts: BTreeMap<String, String>,
    /// The toolbar groups that are not shown, by id (see [`views::TOOLBARS`]).
    pub hidden_toolbars: BTreeSet<String>,
    /// Backups, the plugins on offer, the desk and clip groups.
    #[serde(flatten)]
    pub workspace: workspace::Options,
    /// The projects last opened or saved, newest first (File ▸ Recent).
    pub recent_projects: Vec<String>,
    /// The newest of them opens when LoopCraft starts.
    pub reopen_last: bool,
    /// The welcome window shows when LoopCraft starts on no project.
    pub show_welcome: bool,
    /// Lettering and the outlines of controls stand out more from what they are on.
    pub high_contrast: bool,
    /// Nothing fades, eases or scrolls smoothly.
    pub reduce_motion: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            version: PREFS_VERSION,
            theme: Theme::default(),
            layout: views::Layout::default(),
            metronome: false,
            typing_keyboard: true,
            record_audio: false,
            record: RecordOptions::default(),
            output_device: String::new(),
            input_device: String::new(),
            buffer_size: 0,
            sample_rate: 0,
            input_channel: 0,
            input_stereo: true,
            mono_files: true,
            record_offset_ms: 0.0,
            monitor_track: 0,
            ui_scale: 1.0,
            autosave_secs: 15,
            default_tempo: f64::from(Project::default().tempo),
            midi_inputs: BTreeSet::new(),
            midi_velocity: BTreeMap::new(),
            midi_output_port: String::new(),
            controllers: Switches::default(),
            shortcuts: BTreeMap::new(),
            hidden_toolbars: BTreeSet::new(),
            workspace: workspace::Options::default(),
            recent_projects: Vec::new(),
            reopen_last: false,
            show_welcome: true,
            high_contrast: false,
            reduce_motion: false,
        }
    }
}

/// Most projects File ▸ Recent remembers, and the longest path it keeps.
pub const MAX_RECENT: usize = 10;
const MAX_PATH: usize = 1024;
/// Longest device name kept.
const MAX_NAME: usize = 256;
/// The last input channel that can be chosen, and the furthest a take can be moved, in milliseconds.
const MAX_INPUT_CHANNEL: u32 = 63;
pub const MAX_OFFSET_MS: f64 = 500.0;
/// Most MIDI input ports remembered.
const MAX_PORTS: usize = 64;
const MODIFIERS: [&str; 3] = ["Ctrl", "Shift", "Alt"];

/// How hard the notes of a MIDI input port play, from how hard its keys are struck: what
/// [`Velocity::apply`] makes of a velocity, before the channel's own response to it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Velocity {
    pub curve: VelocityCurve,
    /// 0–1: how far a soft or hard curve bends, or the velocity a fixed one plays at.
    pub amount: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VelocityCurve {
    /// As struck.
    #[default]
    Linear,
    /// Light touches play louder.
    Soft,
    /// It takes a firmer strike to play loud.
    Hard,
    /// Every note at `amount`.
    Fixed,
}

impl Default for Velocity {
    fn default() -> Self {
        Velocity { curve: VelocityCurve::Linear, amount: 0.5 }
    }
}

impl Velocity {
    fn clamped(self) -> Self {
        Velocity { amount: if self.amount.is_finite() { self.amount.clamp(0.0, 1.0) } else { 0.5 }, ..self }
    }

    /// The MIDI velocity (1–127) a key struck at `vel` plays at; 0, a key let go, stays 0.
    pub fn apply(self, vel: u8) -> u8 {
        if vel == 0 {
            return 0;
        }
        let (x, amount) = (f64::from(vel.min(127)) / 127.0, self.clamped().amount);
        // Up to x^4 hard and x^(1/4) soft: at amount 0 both are linear.
        let y = match self.curve {
            VelocityCurve::Linear => x,
            VelocityCurve::Soft => x.powf(1.0 / (1.0 + 3.0 * amount)),
            VelocityCurve::Hard => x.powf(1.0 + 3.0 * amount),
            VelocityCurve::Fixed => amount,
        };
        (y * 127.0).round().clamp(1.0, 127.0) as u8
    }
}

/// The velocity curve of the MIDI input port `port`.
pub fn velocity_of(port: &str) -> Velocity {
    with(|prefs| prefs.midi_velocity.get(port).copied().unwrap_or_default())
}

fn velocity(s: &mut Session, p: &Value) -> Result<Value> {
    let port = text(p, "port").ok_or_else(|| Error::BadParam("'port' (a MIDI input port's name) is required".into()))?;
    let mut prefs = s.prefs();
    let mut velocity = prefs.midi_velocity.get(port).copied().unwrap_or_default();
    if let Some(curve) = p.get("curve") {
        velocity.curve = serde_json::from_value(curve.clone()).map_err(|_| Error::BadParam(format!("{curve} is not a curve: linear, soft, hard or fixed")))?;
    }
    if let Some(amount) = p.get("amount") {
        velocity.amount = amount.as_f64().ok_or_else(|| Error::BadParam(format!("'amount' is 0–1, not {amount}")))?;
    }
    prefs.midi_velocity.insert(port.to_string(), velocity);
    commit(s, prefs.clamped())
}

/// `shortcut` in its one spelling (`Ctrl+Shift+Alt+Key`), or `None` when it is not modifiers and
/// a key. Whether the key exists is the frontend's to say: the engine knows no keyboards.
fn spelled(shortcut: &str) -> Option<String> {
    let mut held: Vec<&str> = shortcut.split('+').collect();
    let key = held.pop().filter(|k| !k.is_empty() && k.len() <= 16 && k.chars().all(|c| c.is_ascii_alphanumeric()) && !MODIFIERS.contains(k))?;
    held.iter().all(|m| MODIFIERS.contains(m)).then(|| MODIFIERS.into_iter().filter(|m| held.contains(m)).chain([key]).collect::<Vec<_>>().join("+"))
}

fn own_shortcut(id: &str) -> Option<&'static str> {
    ALL.iter().find(|c| c.id == id).map(|c| c.shortcut)
}

impl Prefs {
    /// Every number brought into the range the app can honour: a hand-edited or hostile file (or
    /// command) cannot ask for a zero-frame buffer or a 90x interface.
    pub fn clamped(mut self) -> Self {
        let or_default = |v: u32, min: u32, max: u32| if v == 0 { 0 } else { v.clamp(min, max) };
        let finite = |v: f64, fallback: f64, min: f64, max: f64| if v.is_finite() { v.clamp(min, max) } else { fallback };
        let defaults = Prefs::default();
        if self.version < 2 {
            self.theme = Theme::Charcoal;
        }
        if self.version < PREFS_VERSION {
            (self.version, self.layout) = (PREFS_VERSION, views::Layout::Tiled);
        }
        self.buffer_size = or_default(self.buffer_size, 16, 8192);
        self.sample_rate = or_default(self.sample_rate, 8000, 192_000);
        self.input_channel = self.input_channel.min(MAX_INPUT_CHANNEL);
        self.record_offset_ms = finite(self.record_offset_ms, 0.0, -MAX_OFFSET_MS, MAX_OFFSET_MS);
        self.monitor_track = self.monitor_track.min(loopcraft_project::MAX_INSERTS as u32);
        self.ui_scale = finite(self.ui_scale, defaults.ui_scale, 0.5, 2.5);
        self.autosave_secs = self.autosave_secs.clamp(5, 3600);
        self.default_tempo = finite(self.default_tempo, defaults.default_tempo, 10.0, 522.0);
        self.controllers.timecode_fps = loopcraft_midi::sync::Rate::of(self.controllers.timecode_fps).fps();
        for name in [&mut self.output_device, &mut self.input_device, &mut self.midi_output_port] {
            if name.chars().count() > MAX_NAME {
                *name = name.chars().take(MAX_NAME).collect();
            }
        }
        self.midi_inputs = std::mem::take(&mut self.midi_inputs).into_iter().take(MAX_PORTS).map(|name| name.chars().take(MAX_NAME).collect()).collect();
        // Only what differs from linear is kept.
        self.midi_velocity = std::mem::take(&mut self.midi_velocity)
            .into_iter()
            .map(|(name, velocity)| (name.chars().take(MAX_NAME).collect(), velocity.clamped()))
            .filter(|(_, velocity)| *velocity != Velocity::default())
            .take(MAX_PORTS)
            .collect();
        // Only real commands and well-formed shortcuts survive a hand-edited file.
        self.shortcuts = std::mem::take(&mut self.shortcuts)
            .into_iter()
            .filter_map(|(id, keys)| Some((own_shortcut(&id).map(|_| id)?, if keys.is_empty() { keys } else { spelled(&keys)? })))
            .collect();
        self.hidden_toolbars.retain(|id| views::TOOLBARS.iter().any(|group| group.0 == id));
        self.workspace = self.workspace.clamped();
        // Each project once, where it was first named.
        let mut seen = BTreeSet::new();
        self.recent_projects.retain(|path| !path.is_empty() && path.chars().count() <= MAX_PATH && seen.insert(path.clone()));
        self.recent_projects.truncate(MAX_RECENT);
        self
    }

    /// The shortcut of the command `id`: the user's, else the command's own. Empty is none.
    pub fn shortcut_of(&self, id: &str) -> &str {
        self.shortcuts.get(id).map(String::as_str).or_else(|| own_shortcut(id)).unwrap_or_default()
    }
}

/// The preferences as last read or written, so asking costs a clone, not a file read.
#[derive(Default)]
struct Store {
    prefs: Option<Prefs>,
    revision: u64,
}

static STORE: Scoped<Store> = Scoped::new();

fn file() -> Option<std::path::PathBuf> {
    Some(autosave::data_dir()?.join("prefs.json"))
}

/// Bumped whenever the preferences change: hosts compare it instead of the whole struct.
pub fn revision() -> u64 {
    STORE.with(|store| store.revision)
}

/// Reads the saved preferences in place. A missing, unreadable or damaged file gives the defaults.
pub(crate) fn with<T>(read: impl FnOnce(&Prefs) -> T) -> T {
    STORE.with(|store| {
        read(store.prefs.get_or_insert_with(|| {
            file().and_then(|path| crate::read_file(path).ok()).and_then(|bytes| serde_json::from_slice::<Prefs>(&bytes).ok()).unwrap_or_default().clamped()
        }))
    })
}

/// The saved preferences.
pub fn stored() -> Prefs {
    with(Prefs::clone)
}

/// The shortcut that runs the command `id` (see [`Prefs::shortcut_of`]). The key dispatcher and
/// the menus both ask here, so what a menu shows is what the keyboard does.
pub fn shortcut_of(id: &str) -> String {
    with(|prefs| prefs.shortcut_of(id).to_string())
}

/// Whether the toolbar shows the group `id` (View ▸ Toolbars).
pub fn toolbar_shown(id: &str) -> bool {
    with(|prefs| !prefs.hidden_toolbars.contains(id))
}

fn store(prefs: Option<Prefs>) {
    STORE.with(|store| {
        store.prefs = prefs;
        store.revision += 1;
    });
}

/// Written atomically, so a crash mid-write leaves the old file.
fn save(prefs: &Prefs) -> Result<()> {
    let path = file().ok_or_else(|| Error::Io("no user data folder to keep preferences in".into()))?;
    let io = |e: std::io::Error| Error::Io(format!("{}: {e}", path.display()));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    let json = serde_json::to_vec_pretty(prefs).map_err(|e| Error::Io(e.to_string()))?;
    craft_atomic::atomic_write(&path, &json).map_err(io)
}

/// Puts the project at `path` first on the list of recent ones, in sessions that keep it. A list
/// that cannot be written is still good for this run.
pub(crate) fn remember(s: &Session, path: &str) {
    if !s.keep_recent {
        return;
    }
    // In full, so that it opens from wherever LoopCraft is started next.
    let path = std::path::absolute(path).map_or_else(|_| path.to_string(), |full| full.to_string_lossy().into_owned());
    let mut prefs = stored();
    prefs.recent_projects.insert(0, path);
    let prefs = prefs.clamped();
    let _ = save(&prefs);
    store(Some(prefs));
}

/// The projects last opened or saved, newest first.
pub fn recent_projects() -> Vec<String> {
    with(|prefs| prefs.recent_projects.clone())
}

/// The project the app starts on when it is given none: the last one opened or saved, for a user
/// who asked for that (Settings ▸ General) and still has the file.
pub fn reopen() -> Option<String> {
    with(|prefs| prefs.recent_projects.first().filter(|path| prefs.reopen_last && std::path::Path::new(path).is_file()).cloned())
}

/// Whether the app starts on the welcome window: when it `opened` no project (none was named, and
/// none was reopened) and the user has not turned the window off (Settings ▸ General).
pub fn welcome(opened: bool) -> bool {
    !opened && with(|prefs| prefs.show_welcome)
}

fn recent(s: &mut Session, p: &Value) -> Result<Value> {
    let mut prefs = s.prefs();
    if flag(p, "clear") == Some(true) {
        prefs.recent_projects.clear();
        commit(s, prefs)?;
        return Ok(json!({"recent": []}));
    }
    if p.get("index").is_none() {
        let listed = |path: &String| json!({"path": path, "exists": std::path::Path::new(path).is_file()});
        return Ok(json!({"recent": prefs.recent_projects.iter().map(listed).collect::<Vec<_>>()}));
    }
    let i = index(p, "index", 0)?;
    let path = prefs.recent_projects.get(i).cloned().ok_or_else(|| missing("recent project", i))?;
    if !std::path::Path::new(&path).is_file() {
        prefs.recent_projects.remove(i);
        commit(s, prefs)?;
        return Err(Error::Io(format!("{path} is no longer there: it was taken off the list of recent projects")));
    }
    bounce::sub(s, "file.open", &json!({"path": path}))
}

/// A new project as the user wants them to start.
pub(crate) fn new_project() -> Project {
    Project { tempo: stored().default_tempo as f32, ..Project::default() }
}

/// Applies and saves. Preferences that cannot be written (no data folder, a full disk) still
/// apply for this run; the result says why they will not be remembered.
fn commit(s: &mut Session, prefs: Prefs) -> Result<Value> {
    s.apply_prefs(&prefs);
    let mut out = json!(prefs);
    if let Err(e) = save(&prefs) {
        out["warning"] = json!(format!("not saved: {e}"));
    }
    Ok(out)
}

pub(crate) fn set(s: &mut Session, p: &Value) -> Result<Value> {
    let mut merged = json!(s.prefs());
    let (Some(fields), Some(given)) = (merged.as_object_mut(), p.as_object()) else {
        return Err(Error::BadParam("options.set takes an object of settings".into()));
    };
    let unknown: Vec<&str> = given.keys().map(String::as_str).filter(|key| !fields.contains_key(*key)).collect();
    if !unknown.is_empty() {
        let known: Vec<&str> = fields.keys().map(String::as_str).collect();
        return Err(Error::BadParam(format!("unknown setting {}; the settings are {}", unknown.join(", "), known.join(", "))));
    }
    fields.extend(given.clone());
    let prefs: Prefs = serde_json::from_value(merged).map_err(|e| Error::BadParam(e.to_string()))?;
    commit(s, prefs.clamped())
}

/// The keys a combination stands for where a place runs its own commands (a scope: see
/// `Command::scope`), which match keys as typed: = is the key with + on it, and Shift does not
/// count with + or −, which take it to type on some keyboards. Two combinations that stand for the
/// same keys there clash.
pub fn scoped_keys(shortcut: &str) -> String {
    let mut parts: Vec<&str> = shortcut.split('+').collect();
    if let Some(key) = parts.last_mut().filter(|key| **key == "Equals") {
        *key = "Plus";
    }
    if matches!(parts.last(), Some(&"Plus" | &"Minus")) {
        parts.retain(|part| *part != "Shift");
    }
    parts.join("+")
}

/// Binds a combination to a command, taking it from whichever command had it.
fn shortcut(s: &mut Session, p: &Value) -> Result<Value> {
    let id = text(p, "command").ok_or_else(|| Error::BadParam("'command' (a command id) is required".into()))?;
    let own = own_shortcut(id).ok_or_else(|| Error::UnknownCommand(id.to_string()))?;
    let wanted = match p.get("shortcut").map(Value::as_str) {
        None => own.to_string(),
        Some(Some("")) => String::new(),
        Some(given) => given.and_then(spelled).ok_or_else(|| Error::BadParam(format!("{} is not a shortcut: write it like Ctrl+Shift+K", p["shortcut"])))?,
    };
    let mut prefs = s.prefs();
    // A combination is taken only from a command whose shortcut works in the same place.
    let scope = ALL.iter().find(|c| c.id == id).map_or("", |c| c.scope);
    let keys = |shortcut: &str| if scope.is_empty() { shortcut.to_string() } else { scoped_keys(shortcut) };
    let clashes = |other: &Command| !wanted.is_empty() && other.id != id && other.scope == scope && keys(prefs.shortcut_of(other.id)) == keys(&wanted);
    let unbound: Vec<&str> = ALL.iter().filter(|other| clashes(other)).map(|c| c.id).collect();
    for (id, keys) in unbound.iter().map(|other| (*other, String::new())).chain([(id, wanted)]) {
        // Only what differs from the command's own is kept.
        if own_shortcut(id) == Some(keys.as_str()) {
            prefs.shortcuts.remove(id);
        } else {
            prefs.shortcuts.insert(id.to_string(), keys);
        }
    }
    let mut out = commit(s, prefs)?;
    out["unbound"] = json!(unbound);
    Ok(out)
}

impl Session {
    /// The preferences as they stand: the saved ones, with this session's theme and options.
    pub fn prefs(&self) -> Prefs {
        Prefs {
            theme: self.view.theme,
            layout: self.view.layout,
            metronome: self.metronome,
            typing_keyboard: self.typing_keyboard,
            record_audio: self.record_audio,
            record: self.record,
            controllers: self.controllers.switches,
            ..stored()
        }
    }

    /// Makes `prefs` current: the theme and options in this session, the rest for the host to
    /// pick up (see [`revision`]). Does not write the file.
    pub fn apply_prefs(&mut self, prefs: &Prefs) {
        self.view.theme = prefs.theme;
        crate::views::arrange(&mut self.view, prefs.layout);
        self.metronome = prefs.metronome;
        self.typing_keyboard = prefs.typing_keyboard;
        self.record_audio = prefs.record_audio;
        self.record = prefs.record;
        self.controllers.switches = prefs.controllers;
        store(Some(prefs.clone().clamped()));
        self.sync();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Part of the one test below.
    fn shortcuts(s: &mut Session) {
        s.execute("options.reset", &json!({})).unwrap();
        let bind = |s: &mut Session, p: Value| s.execute("options.shortcut", &p);
        assert_eq!((shortcut_of("file.save"), shortcut_of("options.get"), shortcut_of("no.such")), ("Ctrl+S".into(), String::new(), String::new()));

        // An override is spelled one way, wins over the command's own, and a later run finds it on disk.
        let out = bind(s, json!({"command": "options.get", "shortcut": "Shift+Ctrl+K"})).unwrap();
        assert_eq!((&out["shortcuts"], &out["unbound"]), (&json!({"options.get": "Ctrl+Shift+K"}), &json!([])));
        store(None);
        assert_eq!(shortcut_of("options.get"), "Ctrl+Shift+K");

        // A combination in use moves: the command that had it is left without one, and says so.
        let out = bind(s, json!({"command": "file.open", "shortcut": "Ctrl+S"})).unwrap();
        assert_eq!((&out["unbound"], shortcut_of("file.save"), shortcut_of("file.open")), (&json!(["file.save"]), String::new(), "Ctrl+S".into()));
        let out = bind(s, json!({"command": "edit.undo", "shortcut": "Ctrl+Shift+K"})).unwrap();
        assert_eq!((&out["unbound"], out["shortcuts"].get("options.get")), (&json!(["options.get"]), None), "back at its own: nothing to keep");

        // '' unbinds; leaving the shortcut out gives the command its own back, taking it from its holder.
        bind(s, json!({"command": "edit.undo", "shortcut": ""})).unwrap();
        assert_eq!(shortcut_of("edit.undo"), "");
        let out = bind(s, json!({"command": "file.save"})).unwrap();
        assert_eq!((&out["unbound"], &out["shortcuts"]), (&json!(["file.open"]), &json!({"file.open": "", "edit.undo": ""})));

        // A shortcut of the playlist's grid clashes only with the grid's: Alt+Left stays the marker's too.
        let out = bind(s, json!({"command": "playlist.cursorEarlier", "shortcut": "Ctrl+S"})).unwrap();
        assert_eq!((&out["unbound"], shortcut_of("file.save")), (&json!([]), "Ctrl+S".into()));
        let out = bind(s, json!({"command": "playlist.cursorDelete", "shortcut": "Ctrl+S"})).unwrap();
        assert_eq!((&out["unbound"], shortcut_of("playlist.cursorEarlier")), (&json!(["playlist.cursorEarlier"]), String::new()));
        let out = bind(s, json!({"command": "playlist.cursorEarlier"})).unwrap();
        assert_eq!((&out["unbound"], shortcut_of("marker.prev")), (&json!([]), "Alt+Left".into()));
        // There = is + and Shift does not count with + and −: such a key is taken from the command that had it.
        for (keys, had) in [("Equals", "playlist.cursorEndLater"), ("Shift+Plus", "playlist.cursorEndLater"), ("Shift+Minus", "playlist.cursorEndEarlier")] {
            bind(s, json!({"command": "playlist.cursorEndLater"})).unwrap();
            bind(s, json!({"command": "playlist.cursorEndEarlier"})).unwrap();
            let out = bind(s, json!({"command": "playlist.cursorDelete", "shortcut": keys})).unwrap();
            assert_eq!((&out["unbound"], shortcut_of(had)), (&json!([had]), String::new()), "{keys}");
        }
        bind(s, json!({"command": "playlist.cursorEndLater"})).unwrap();
        bind(s, json!({"command": "playlist.cursorEndEarlier"})).unwrap();
        bind(s, json!({"command": "playlist.cursorDelete"})).unwrap();
        assert_eq!(
            (scoped_keys("Alt+Shift+Equals"), scoped_keys("Shift+Left"), scoped_keys("Ctrl+Minus")),
            ("Alt+Plus".into(), "Shift+Left".into(), "Ctrl+Minus".into())
        );

        // A command that does not exist or a string that is no shortcut is an error, and changes nothing.
        let kept = s.prefs();
        assert!(matches!(bind(s, json!({"command": "no.such", "shortcut": "Ctrl+K"})), Err(Error::UnknownCommand(_))));
        for bad in [json!("Ctrl+"), json!("Ctrl"), json!("Hyper+K"), json!("+"), json!("Ctrl+K+L"), json!("Ctrl+ K"), json!(7), json!("K".repeat(40))] {
            let Err(Error::BadParam(why)) = bind(s, json!({"command": "file.save", "shortcut": bad})) else { panic!("{bad} was accepted") };
            assert!(why.contains("not a shortcut"), "{why}");
        }
        assert!(bind(s, json!({"shortcut": "Ctrl+K"})).is_err());
        assert_eq!(s.prefs(), kept);

        assert_eq!(s.execute("options.resetShortcuts", &json!({})).unwrap()["shortcuts"], json!({}));
        assert_eq!((shortcut_of("edit.undo"), shortcut_of("file.open")), ("Ctrl+Z".into(), "Ctrl+O".into()));
        store(None);
        assert!(stored().shortcuts.is_empty(), "the reset is on disk too");
    }

    /// Part of the one test below.
    fn velocities(s: &mut Session) {
        s.execute("options.reset", &json!({})).unwrap();
        let set = |s: &mut Session, p: Value| s.execute("options.velocity", &p);
        assert_eq!(velocity_of("Keys"), Velocity::default(), "a port not named plays as struck");
        let out = set(s, json!({"port": "Keys", "curve": "hard"})).unwrap();
        assert_eq!(out["midi_velocity"], json!({"Keys": {"curve": "hard", "amount": 0.5}}));
        set(s, json!({"port": "Keys", "amount": 7})).unwrap();
        store(None);
        assert_eq!(velocity_of("Keys"), Velocity { curve: VelocityCurve::Hard, amount: 1.0 }, "held to 0–1, and on disk");
        // Back to linear it is not kept; a bad curve or amount is an error that changes nothing.
        set(s, json!({"port": "Pads", "curve": "fixed", "amount": 0.25})).unwrap();
        let out = set(s, json!({"port": "Keys", "curve": "linear", "amount": 0.5})).unwrap();
        assert_eq!(out["midi_velocity"], json!({"Pads": {"curve": "fixed", "amount": 0.25}}));
        let kept = s.prefs();
        for bad in [json!({"port": "Pads", "curve": "steep"}), json!({"port": "Pads", "amount": "loud"}), json!({"curve": "soft"})] {
            assert!(matches!(set(s, bad.clone()), Err(Error::BadParam(_))), "{bad} was accepted");
        }
        assert_eq!(s.prefs(), kept);
    }

    #[test]
    fn velocity_curves_bend_how_hard_a_key_plays() {
        let curve = |curve, amount| Velocity { curve, amount };
        use VelocityCurve::*;
        for vel in [1, 40, 64, 100, 127] {
            assert_eq!(curve(Linear, 0.9).apply(vel), vel, "as struck");
            assert_eq!(curve(Soft, 0.0).apply(vel), vel, "a curve of nothing is linear");
            assert!(curve(Soft, 0.5).apply(vel) >= vel && curve(Hard, 0.5).apply(vel) <= vel);
            assert_eq!(curve(Fixed, 0.5).apply(vel), 64);
        }
        assert_eq!((curve(Soft, 1.0).apply(16), curve(Soft, 0.5).apply(16), curve(Hard, 0.5).apply(64), curve(Hard, 1.0).apply(64)), (76, 55, 23, 8));
        assert_eq!((curve(Soft, 1.0).apply(127), curve(Hard, 1.0).apply(127)), (127, 127), "a full strike stays full");
        assert_eq!((curve(Hard, 1.0).apply(1), curve(Fixed, 0.0).apply(100)), (1, 1), "a key that is struck sounds");
        assert_eq!((curve(Fixed, 1.0).apply(0), curve(Soft, f64::NAN).apply(0)), (0, 0), "a key let go stays let go");
        assert_eq!(curve(Soft, f64::NAN).apply(16), curve(Soft, 0.5).apply(16), "a damaged amount is the middle");
    }

    /// Part of the one test below.
    fn toolbars(s: &mut Session) {
        s.execute("options.reset", &json!({})).unwrap();
        let group = |s: &mut Session, p: Value| s.execute("view.toolbars", &p);
        assert!(views::TOOLBARS.iter().all(|group| toolbar_shown(group.0)));
        assert_eq!(group(s, json!({"group": "snap"})).unwrap(), json!({"group": "snap", "shown": false, "hidden": ["snap"]}));
        assert!(!toolbar_shown("snap") && toolbar_shown("tempo") && !s.view.tools.toolbars, "a group is hidden without opening the list");
        group(s, json!({"group": "tempo", "shown": false})).unwrap();
        store(None);
        assert_eq!(json!(stored().hidden_toolbars), json!(["snap", "tempo"]), "and a later run finds it on disk");
        assert_eq!(group(s, json!({"group": "snap"})).unwrap()["shown"], true);
        assert!(toolbar_shown("snap") && !toolbar_shown("tempo"));
        // A group that does not exist is an error from the command, and is dropped from a file.
        assert!(matches!(group(s, json!({"group": "nope"})), Err(Error::BadParam(_))));
        assert_eq!(s.execute("options.set", &json!({"hidden_toolbars": ["nope", "seek"]})).unwrap()["hidden_toolbars"], json!(["seek"]));
    }

    /// Part of the one test below.
    fn recents(s: &mut Session) {
        s.execute("options.reset", &json!({})).unwrap();
        let dir = std::env::temp_dir().join(format!("loopcraft-recent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let listed = |s: &mut Session| -> Vec<String> {
            let list = s.execute("file.recent", &json!({})).unwrap();
            list["recent"].as_array().unwrap().iter().map(|entry| entry["path"].as_str().unwrap().to_string()).collect()
        };
        // A session that does not keep the list (a headless run, every other test) leaves it alone.
        s.execute("file.save", &json!({"path": path("quiet")})).unwrap();
        assert!(listed(s).is_empty() && reopen().is_none());

        // Saved and opened projects go first, each once, and a later run finds them on disk.
        s.keep_recent = true;
        for name in ["one", "two", "one"] {
            s.execute("file.save", &json!({"path": path(name)})).unwrap();
        }
        s.execute("file.open", &json!({"path": path("quiet.loopproj")})).unwrap();
        let all = [path("quiet.loopproj"), path("one.loopproj"), path("two.loopproj")];
        assert_eq!(listed(s), all);
        store(None);
        assert_eq!(stored().recent_projects, all);
        assert!(reopen().is_none(), "only when asked for");
        s.execute("options.set", &json!({"reopen_last": true})).unwrap();
        assert_eq!(reopen(), Some(path("quiet.loopproj")));
        // The welcome window is for a start on nothing: an opened project comes first, and it can be turned off.
        assert!(welcome(false) && !welcome(true));
        s.execute("options.set", &json!({"show_welcome": false})).unwrap();
        store(None);
        assert!(!welcome(false), "and a later run finds that on disk");
        s.execute("options.set", &json!({"show_welcome": true})).unwrap();

        // By index it opens; one that is gone is taken off the list, with an error that says so.
        s.execute("file.recent", &json!({"index": 2})).unwrap();
        assert_eq!((s.path.clone(), listed(s).first().cloned()), (Some(path("two.loopproj")), Some(path("two.loopproj"))));
        std::fs::remove_file(path("quiet.loopproj")).unwrap();
        s.execute("transport.tempo", &json!({"bpm": 77})).unwrap();
        let Err(Error::Io(why)) = s.execute("file.recent", &json!({"index": 1})) else { panic!("a missing project opened") };
        assert!(why.contains("taken off the list") && s.project.tempo == 77.0, "{why}");
        assert_eq!(listed(s), [path("two.loopproj"), path("one.loopproj")]);
        // The list holds so many: the oldest go.
        for n in 0..MAX_RECENT + 2 {
            s.execute("file.save", &json!({"path": path(&format!("v{n}"))})).unwrap();
        }
        assert_eq!((listed(s).len(), listed(s).first().cloned()), (MAX_RECENT, Some(path(&format!("v{}.loopproj", MAX_RECENT + 1)))));
        assert!(s.execute("file.recent", &json!({"index": 99})).is_err());
        // Resetting the preferences leaves the list alone; clearing it is its own command.
        s.execute("options.reset", &json!({})).unwrap();
        assert_eq!(listed(s).len(), MAX_RECENT);
        assert_eq!(s.execute("file.recent", &json!({"clear": true})).unwrap(), json!({"recent": []}));
        s.keep_recent = false;
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn preferences_round_trip_clamp_and_survive_bad_input() {
        let path = file().unwrap();
        assert!(path.starts_with(std::env::temp_dir()), "tests never touch the real user folder");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(&path);
        store(None);
        let mut s = Session::default();
        assert_eq!(s.execute("options.get", &json!({})).unwrap(), json!(Prefs::default()));

        // Round trip: set, read back, and a later run finds it on disk.
        let mut wanted = json!({
            "theme": "light", "layout": "windows", "metronome": true, "typing_keyboard": false, "record_audio": true, "output_device": "Speakers", "input_device": "Mic",
            "precount": true, "start_on_input": true, "blend_notes": false, "loop_record": false, "step_edit": true, "auto_scroll": false, "record_automation": true,
            "buffer_size": 256, "sample_rate": 44100, "ui_scale": 1.25, "autosave_secs": 60, "default_tempo": 96.0,
            "midi_inputs": ["Keys", "Pads"], "midi_velocity": {"Keys": {"curve": "soft", "amount": 0.25}}, "shortcuts": {"file.save": "Ctrl+K"}, "hidden_toolbars": ["snap"],
            "backups_keep": 3, "backup_folder": "", "favorite_plugins": ["pluck"], "hidden_plugins": ["delay"],
            "background": "grid", "background_tone": "mint", "groups": true,
            "midi_output_port": "Synth", "midi_remote": true, "midi_output": true, "midi_sync": false,
            "recent_projects": ["a.loopproj", "b.loopproj"], "reopen_last": true, "show_welcome": false,
            "high_contrast": true, "reduce_motion": true, "version": PREFS_VERSION,
        });
        // (More than one `json!` takes at once.)
        let recording = json!({"punch": true, "input_channel": 2, "input_stereo": false, "mono_files": false, "record_offset_ms": 3.5, "monitor_track": 4});
        let sync = json!({"midi_clock_in": true, "midi_timecode": true, "timecode_fps": 30});
        let installed = json!({"plugin_folders": [], "favorite_installed": ["clap:c:/p/keys.clap:keys"], "hidden_installed": []});
        for more in [recording, sync, installed] {
            wanted.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        }
        assert_eq!(s.execute("options.set", &wanted).unwrap(), wanted);
        assert_eq!(s.execute("options.get", &json!({})).unwrap(), wanted);
        assert!(s.metronome && !s.typing_keyboard && s.record_audio && s.view.theme == Theme::Light && s.with_renderer(|r| r.metronome));
        assert!(s.record.precount && s.record.step_edit && !s.record.blend_notes && !s.record.auto_scroll);
        assert!(!s.can_undo() && !s.dirty, "preferences are not project edits");
        store(None);
        let mut next = Session::default();
        next.apply_prefs(&stored());
        assert_eq!(json!(next.prefs()), wanted);
        assert!(!path.with_extension("json.tmp").exists());
        // New projects start at the chosen tempo.
        next.execute("file.new", &json!({})).unwrap();
        assert_eq!(next.project.tempo, 96.0);
        next.execute("options.set", &json!({"default_tempo": Prefs::default().default_tempo})).unwrap();

        // The existing option commands and the preferences are one state.
        next.execute("options.metronome", &json!({"on": false})).unwrap();
        assert_eq!(next.execute("options.get", &json!({})).unwrap()["metronome"], false);

        // Clamping; 0 stays "device default".
        let before = revision();
        let out =
            next.execute("options.set", &json!({"buffer_size": 3, "sample_rate": 999_999, "ui_scale": 40, "autosave_secs": 0, "default_tempo": 5000})).unwrap();
        assert_eq!(
            (&out["buffer_size"], &out["sample_rate"], &out["ui_scale"], &out["autosave_secs"], &out["default_tempo"]),
            (&json!(16), &json!(192_000), &json!(2.5), &json!(5), &json!(522.0))
        );
        assert!(revision() > before);
        let out = next.execute("options.set", &json!({"record_offset_ms": -9999, "input_channel": 999, "monitor_track": 99999})).unwrap();
        assert_eq!((&out["record_offset_ms"], &out["input_channel"], &out["monitor_track"]), (&json!(-MAX_OFFSET_MS), &json!(63), &json!(126)));
        let out = next.execute("options.set", &json!({"buffer_size": 0, "sample_rate": 0, "output_device": "x".repeat(1000)})).unwrap();
        assert_eq!((&out["buffer_size"], &out["sample_rate"], out["output_device"].as_str().unwrap().len()), (&json!(0), &json!(0), MAX_NAME));

        // An unknown key or a wrong value is an error that names it, and changes nothing.
        let kept = next.prefs();
        for (bad, says) in [
            (json!({"volume": 1, "theme": "dark"}), "volume"),
            (json!({"theme": "neon"}), "neon"),
            (json!({"buffer_size": -4}), "-4"),
            (json!({"metronome": "yes"}), "yes"),
            (json!([1]), "object"),
        ] {
            let Err(Error::BadParam(why)) = next.execute("options.set", &bad) else { panic!("{bad} was accepted") };
            assert!(why.contains(says), "{why}");
            assert_eq!(next.prefs(), kept);
        }
        assert!(next.execute("options.theme", &json!({"theme": "neon"})).is_err() && next.view.settings.is_none());

        // The settings commands open the window on their tab.
        for tab in Tab::ALL {
            assert_eq!(next.execute(&format!("options.{}", tab.id()), &json!({})).unwrap()["settings"], tab.id());
            assert_eq!((next.view.settings, &next.inspect()["view"]["settings"]), (Some(tab), &json!(tab.id())));
        }
        assert_eq!(next.execute("options.theme", &json!({"theme": "dark"})).unwrap()["theme"], "dark");
        assert_eq!(stored().theme, Theme::Dark);

        // Files from other versions load; a damaged one is ignored, not fatal.
        std::fs::write(&path, br#"{"version": 2, "theme": "light", "buffer_size": 1, "from_the_future": [1, 2]}"#).unwrap();
        store(None);
        assert_eq!(stored(), Prefs { theme: Theme::Light, buffer_size: 16, ..Prefs::default() });
        // Shortcuts for commands that do not exist, and ones that are not shortcuts, are dropped.
        std::fs::write(&path, br#"{"shortcuts": {"no.such": "Ctrl+K", "file.save": "Ctrl+", "file.open": "Shift+Ctrl+J", "edit.undo": ""}}"#).unwrap();
        store(None);
        assert_eq!(json!(stored().shortcuts), json!({"file.open": "Ctrl+Shift+J", "edit.undo": ""}));
        // A file from before version 2 had another default theme: it starts on Charcoal once; a
        // theme of earlier versions that is gone loads as Charcoal; one from before version 3
        // starts on the tiled desk once. After that the choice holds.
        use crate::views::Layout::{Tiled, Windows};
        for (file, theme, layout) in [
            (&br#"{"theme": "dark"}"#[..], Theme::Charcoal, Tiled),
            (br#"{"version": 2, "theme": "slate"}"#, Theme::Charcoal, Tiled),
            (br#"{"version": 2, "theme": "dark", "layout": "windows"}"#, Theme::Dark, Tiled),
            (br#"{"version": 3, "theme": "dark", "layout": "windows"}"#, Theme::Dark, Windows),
        ] {
            std::fs::write(&path, file).unwrap();
            store(None);
            assert_eq!((stored().theme, stored().layout, stored().version), (theme, layout, PREFS_VERSION));
        }
        // The layout switched is kept.
        let mut desk = Session::default();
        desk.execute("view.layout", &json!({"tiled": false})).unwrap();
        assert_eq!((desk.view.layout, stored().layout), (Windows, Windows));
        desk.execute("view.layout", &json!({})).unwrap();
        assert_eq!((desk.view.layout, stored().layout), (Tiled, Tiled));
        for damaged in [&b"{ damaged"[..], br#"{"theme": 7}"#, b""] {
            std::fs::write(&path, damaged).unwrap();
            store(None);
            assert_eq!(stored(), Prefs::default());
        }

        shortcuts(&mut next);
        velocities(&mut next);
        toolbars(&mut next);
        recents(&mut next);
        workspace::tests::preferences(&mut next);
        assert_eq!(next.execute("options.reset", &json!({})).unwrap(), json!(Prefs::default()));
        assert_eq!((next.view.theme, serde_json::from_slice::<Prefs>(&std::fs::read(&path).unwrap()).unwrap()), (Theme::Charcoal, Prefs::default()));
        std::fs::remove_file(&path).unwrap();
        store(None);
    }
}
