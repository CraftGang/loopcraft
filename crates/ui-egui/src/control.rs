//! The control channel: how agents (the MCP server, the CLI bridge, the snapshot harness) drive
//! the running UI. Every connection signs in first with the control token: `loopcraft --control
//! <port>` prints the one it generated, `--control-token-file <file>` fixes one. Methods:
//!
//! | Method | Params | Result |
//! |---|---|---|
//! | `engine.execute` | `command`, `params?` | the command's result |
//! | `engine.commands` | | every command: id, label, menu, shortcut, params |
//! | `engine.inspect` | | project, selection, transport, view, file state, meters |
//! | `ui.widgets` | `prefix?` | automation key (`id`) and rect (`x`, `y`, `w`, `h`) of every control in the window's access tree; `value`, where a control has one, is what a screen reader is told of it (`+3.2 dB` on a fader or a peak read-out, `Position: 5:01:00` on the transport's display, `Voices: 3` in the performance monitor, a knob's setting in its units); `hint: false` on a control that shows nothing in the hint bar |
//! | `ui.click` | `id` (an automation key) or `x`,`y`; `button?` (left, right, middle), `count?` (2 is a double click), `hold?`, modifiers | |
//! | `ui.move` | `id` or `x`,`y`; `rest?` | moves the pointer there without pressing (hover: hints, tool cursors) |
//! | `ui.drag` | `from`, `to`, `steps?`, `button?`, modifiers | |
//! | `ui.wheel` | `id` or `x`,`y`; `dx?`, `dy?`, `unit?`, modifiers | |
//! | `ui.key` | `key`, `hold?`, modifiers | a key that is held (a note of the typing keyboard) comes up with `ui.release` |
//! | `ui.release` | `button?` or `key?` | |
//! | `ui.type` | `text` | |
//! | `ui.focus`, `ui.drop`, `ui.ime`, `ui.capsLock` | as the framework's input methods take them | |
//! | `ui.find` | `control` or `id` | the control's description from the access tree |
//! | `ui.dock.apply` | `action` | the panels the action closed |
//! | `ui.dialog.set`, `ui.dialog.confirm`, `ui.dialog.cancel` | `dialog` (`top` or an id), `field`/`value`, `choice?` | |
//! | `ui.pick` | one of `files`, `folder`, `save`, `cancel` | answers the open file chooser |
//! | `ui.screenshot` | `path?`, `region?` | a PNG of the window, written to `path` or inlined as base64 |
//! | `harness.advance` | `seconds` (up to 60) | plays that much of the song into nothing, and renders that much of each background job a frame is the clock of: `tick`, `playing` |
//!
//! The `ui.*` input methods are the framework's (craft-automation's `synthetic`): input is queued
//! and plays back over the following passes, one step a pass, exactly as a person's input would
//! arrive, and the reply comes once the app has processed all of it. Modifiers are the booleans
//! `ctrl`, `shift`, `alt`, `command`.
//!
//! `harness.advance` is the clock of a host without an audio device (the snapshot harness, tests):
//! there nothing moves the playhead, so recording, automation and the meters stand still until it
//! is called. With a device running it skips the song ahead. What follows the playhead is read once
//! a frame: while recording, advance by less than the pattern at a time, so a wrap is seen.
//!
//! A request by key for a control the window does not show yet is brought into it first: an entry
//! of the main menu (`menu.<name>.…`) opens its menu, and a row of the scripts output, the welcome
//! window or the log (`scripts.<n>`, `welcome.<column>.<n>`, `log.<n>`) is scrolled into its list.
//! The request waits that one pass, then runs; a key still missing is an error. A control that is
//! in the window but scrolled out of sight is scrolled to by the click itself.
//!
//! # Ids of menus and lists
//!
//! The entries of an open menu or list are controls too, listed by `ui.widgets` while it is open:
//!
//! | What | Id | Example |
//! |---|---|---|
//! | The right-click (or click) menu of a control, or of the row or strip it is in | `<control>.menu.<item>` | `rack.0.menu.rotateLeft`, `mixer.3.menu.color5`, `playlist.track2.menu.rename`, `pattern.picker.menu.mergeWithNext`, `playlist.marker.<id>.menu.loop`, `mixer.slot1.menu.reverb`, `plugin.Channel(0).presets.menu.<preset>` |
//! | An entry of a submenu of such a menu | `<control>.menu.<submenu>.<item>`, after a click on `<control>.menu.<submenu>` | `mixer.slot0.menu.replace.delay` |
//! | The rows of a drop-down | `<control>.<n>`, counted from 0 | `piano.channel.2`, `pattern.picker.1` |
//! | The lines of the welcome window, by column (`start`, `recent`, `learn`) | `welcome.<column>.<n>` | `welcome.learn.0` |
//! | The main menu bar | `menu.<name>` | `menu.file`, `menu.help` |
//! | A command in the main menu | `menu.<command id>` | `menu.file.save`, `menu.view.mixer` |
//! | A submenu of the main menu | `menu.<name>.sub.<submenu>` | `menu.file.sub.export` |
//! | An instrument in the Add menu, a link in the Help menu | `menu.add.<kind>`, `menu.<link id>` | `menu.add.pluck`, `menu.help.discord` |
//!
//! `<item>` is the entry's label in camel case (`Rotate left` is `rotateLeft`), or the id of what
//! it stands for (a plugin kind, `color<n>`). The menus of an editor's grid are not named after one
//! control, because they belong to whatever was clicked there: a clip's menu in the playlist is
//! `playlist.menu.<item>`, an automation point's `playlist.point.<item>`, and the piano roll's
//! (its Tools key and a right-click on empty space) `piano.menu.<item>`. The piano roll's View key
//! lists its entries as `piano.view.<item>`.

use craft::automation::access::{NO_TREE, NodeTarget, access_method};
use craft::automation::control::{ControlChannel, ControlRequest, Reply};
use craft::automation::dialogs::dialog_reply;
use craft::automation::files::pick_method;
use craft::automation::screenshot::{ScreenshotParams, settle_ms};
use craft::automation::synthetic::{input_method, is_input_method};
use craft::ui::runtime::motion;
use craft::ui::runtime::windows::WindowHost;
use egui::{Modifiers, ViewportId};
use serde_json::{Value, json};

use crate::LoopcraftApp;

/// The framework control channel the app answers on, the running server that feeds it (held so the
/// server stops when the app drops) and the scripted request held until its answer can be given.
pub(crate) struct Control {
    channel: ControlChannel,

    #[cfg(not(target_arch = "wasm32"))]
    _listening: Option<craft::automation::server::Listening>,
    held: Option<ControlRequest>,
    /// Counts the screenshots admitted, so each `Reply::screenshot` token differs from every pending capture's.
    shots: u64,
}

/// The most `harness.advance` plays in one request.

const MAX_ADVANCE_SECS: f64 = 60.0;

/// The window the control channel drives: the app's main window.
const WINDOW: ViewportId = ViewportId::ROOT;

/// The lists whose rows exist only while they are scrolled into view, by the prefix of their keys.
const LIST_ROWS: [&str; 3] = ["scripts.", "welcome.", "log."];

/// How a control that a request names by key, and that the window's tree lacks, comes into it.
enum Reveal {
    /// An entry of the main menu: its menu title (`menu.<name>`), which the window shows, is clicked.
    Menu(String),
    /// A row of one of the [`LIST_ROWS`] lists: the list scrolls to it ([`Control::revealing`]).
    Row,
}

impl Reveal {
    /// The way `key` is revealed, from its shape alone: `menu.file.save` opens `menu.file`, and a key
    /// of a [`LIST_ROWS`] list that ends in a row number (`welcome.learn.0`, `log.12`) is a row.
    fn of(key: &str) -> Option<Reveal> {
        if let Some(rest) = key.strip_prefix("menu.") {
            let (name, _) = rest.split_once('.')?;
            return Some(Reveal::Menu(format!("menu.{name}")));
        }
        let row = key.rsplit('.').next().is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        (row && LIST_ROWS.iter().any(|prefix| key.starts_with(prefix))).then_some(Reveal::Row)
    }
}

/// LoopCraft has no document canvas: no point is given in document coordinates.
fn no_document(_page: usize, _at: egui::Pos2) -> Option<egui::Pos2> {
    None
}

/// The reveal `request` needs: it is an input request that names a control by key, the window's tree
/// lacks that key, and the key has a way in (for a menu entry, a menu title the tree has). `None`
/// lets the request run as it is, and a key still missing is the framework's error.
fn needs_reveal(request: &ControlRequest, host: &WindowHost) -> Option<Reveal> {
    if !is_input_method(request) {
        return None;
    }
    let Ok(Some(NodeTarget::Key(key))) = NodeTarget::from_params(&request.params) else { return None };
    let tree = host.access_tree_view(WINDOW)?;
    if !tree.find_key(&key).is_empty() {
        return None;
    }
    match Reveal::of(&key)? {
        Reveal::Menu(title) => (!tree.find_key(&title).is_empty()).then_some(Reveal::Menu(title)),
        Reveal::Row => Some(Reveal::Row),
    }
}

/// The reply of a framework input method: queued input replies once the app has processed it.
/// `None` for a method that is not an input method.
fn input_reply(method: &str, params: &Value, host: &WindowHost) -> Option<Reply> {
    input_method(method, params, host, WINDOW, &no_document).map(|queued| match queued {
        Ok(()) => Reply::AfterInput,
        Err(error) => Reply::from_result(Err(error)),
    })
}

/// `ui.widgets`: every keyed control of the window's access tree, with its rect, the value it tells
/// and whether it shows a hint; `prefix` keeps the keys that start with it.
fn widgets(host: &WindowHost, p: &Value) -> Result<Value, String> {
    let prefix = p.get("prefix").and_then(Value::as_str).unwrap_or("");
    let tree = host.access_tree_view(WINDOW).ok_or_else(|| NO_TREE.to_owned())?;
    let listed = tree.keys().into_iter().filter_map(|node| {
        let id = tree.key_of(node).filter(|id| id.starts_with(prefix))?;
        let r = tree.bounds_of(node)?;
        let mut widget = json!({"id": id, "x": r.left(), "y": r.top(), "w": r.width(), "h": r.height()});
        if let Some(value) = tree.value_of(node) {
            widget["value"] = json!(value);
        }
        if !tree.hinted(node) {
            widget["hint"] = json!(false);
        }
        Some(widget)
    });
    Ok(listed.collect())
}

/// Writes a screenshot's PNG where its request asked.
fn write_png(path: &str, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("{path}: {e}"))
}

/// The settle delay of a screenshot admitted now: popups that animate in have finished.
fn settle_delay(ctx: &egui::Context) -> f64 {
    settle_ms(ctx.global_style().animation_time)
}

impl Control {
    /// The control state over `channel`, holding the server that feeds it when the launcher started one.
    pub(crate) fn new(channel: ControlChannel, #[cfg(not(target_arch = "wasm32"))] listening: Option<craft::automation::server::Listening>) -> Self {
        Control {
            channel,
            #[cfg(not(target_arch = "wasm32"))]
            _listening: listening,
            held: None,
            shots: 0,
        }
    }

    /// The key of the request held while its control is brought into the window. A list whose rows
    /// have the key's prefix passes it as its `reveal`, so the row is scrolled into view.
    pub(crate) fn revealing(&self) -> Option<&str> {
        self.held.as_ref()?.params.get("id")?.as_str()
    }
}

/// `Ctrl+Shift+S` → an egui shortcut (Ctrl is Cmd on macOS).
pub(crate) fn parse_shortcut(text: &str) -> Option<egui::KeyboardShortcut> {
    let mut modifiers = Modifiers::NONE;
    let mut key = None;
    for part in text.split('+') {
        match part {
            "Ctrl" => modifiers |= Modifiers::COMMAND,
            "Shift" => modifiers |= Modifiers::SHIFT,
            "Alt" => modifiers |= Modifiers::ALT,
            name => key = egui::Key::from_name(name),
        }
    }
    Some(egui::KeyboardShortcut::new(modifiers, key?))
}

/// The other way: the one spelling the preferences keep (`Ctrl+Shift+Alt+Key`, keys by name).
pub(crate) fn format_shortcut(modifiers: Modifiers, key: egui::Key) -> String {
    let held = [(modifiers.command, "Ctrl"), (modifiers.shift, "Shift"), (modifiers.alt, "Alt")];
    held.into_iter().filter_map(|(held, name)| held.then_some(name)).chain([key.name()]).collect::<Vec<_>>().join("+")
}

impl LoopcraftApp {
    /// Before the frame: the input requests at the front of the queue start in the frame about to
    /// run. One that waits for its control to be revealed, and everything behind a held request,
    /// stays for [`Self::serve_control`], so requests run in the order they came.
    pub(crate) fn take_control_input(&mut self, ctx: &egui::Context) {
        let Some(control) = self.control.as_mut() else { return };
        if control.held.is_some() {
            return;
        }
        let (host, settle) = (WindowHost::of(ctx), settle_delay(ctx));
        while let Some(request) = control.channel.next_request_if(|request| is_input_method(request) && needs_reveal(request, &host).is_none()) {
            let reply = input_reply(&request.method, &request.params, &host).unwrap_or_else(|| unknown(&request.method));
            control.channel.settle(request, reply, None, settle);
        }
    }

    /// The logic phase of a pass: finished screenshots and answered dialogs reply, then the requests
    /// that arrived run through the method table ([`Self::answer`]).
    ///
    /// A request whose control must first be revealed waits in `held`, and nothing behind it runs
    /// meanwhile. It runs at the first later call that finds no injected input still queued: a list
    /// row a pass later (the list scrolled to it in the pass that held it), a menu entry once the
    /// click on its title, which starts in the next pass, has been applied. Each call takes only
    /// the requests that arrived since the one before, so a frame that runs a second pass applies
    /// nothing twice; the second pass only counts as the pass a held request waits.
    pub(crate) fn serve_control(&mut self, ctx: &egui::Context) {
        let Some(mut control) = self.control.take() else { return };
        let (host, settle) = (WindowHost::of(ctx), settle_delay(ctx));
        control.channel.captures.note_windows(&host, None);
        let finished = control.channel.captures.drain(motion::now(), None);
        control.channel.finish_captures(finished, &mut write_png);
        control.channel.poll_held(&self.dialogs);
        control.channel.poll_access_trees(ctx);
        if let Some(request) = control.held.take() {
            if host.injected_idle() {
                let reply = self.answer(&request, &host, ctx, &mut control);
                control.channel.settle(request, reply, None, settle);
            } else {
                control.held = Some(request);
            }
        }
        while control.held.is_none()
            && let Some(request) = control.channel.next_request()
        {
            let reveal = needs_reveal(&request, &host);
            let held = match &reveal {
                Some(Reveal::Menu(title)) => matches!(input_reply("ui.click", &json!({"id": title}), &host), Some(Reply::AfterInput)),
                Some(Reveal::Row) => true,
                None => false,
            };
            if held {
                control.held = Some(request);
            } else {
                let reply = self.answer(&request, &host, ctx, &mut control);
                control.channel.settle(request, reply, None, settle);
            }
        }
        if control.held.is_some() {
            ctx.request_repaint();
        }
        self.control = Some(control);
    }

    /// The end of the root UI pass: due screenshots are issued, and input that the pass finished
    /// processing replies. Passes keep coming while a screenshot is pending, as its pixels arrive
    /// only with a later frame.
    pub(crate) fn control_pass_end(&mut self, ctx: &egui::Context) {
        let Some(control) = self.control.as_mut() else { return };
        let host = WindowHost::of(ctx);
        control.channel.captures.note_pass();
        let finished = control.channel.captures.issue(&host, motion::now(), None);
        control.channel.finish_captures(finished, &mut write_png);
        control.channel.poll_input(&host);
        if control.channel.captures.any_pending() {
            ctx.request_repaint();
        }
    }

    /// The method table: the session's `engine.*` methods, the app's own, then the framework's
    /// input, access, dock, dialog and pick methods, each of which passes on a method it lacks.
    fn answer(&mut self, request: &ControlRequest, host: &WindowHost, ctx: &egui::Context, control: &mut Control) -> Reply {
        let (method, p) = (request.method.as_str(), &request.params);
        if let Some(result) = self.session.control(method, p) {
            return Reply::from_result(result);
        }
        match method {
            "ui.widgets" => return Reply::from_result(widgets(host, p)),
            "ui.screenshot" => {
                return match ScreenshotParams::from_params(p) {
                    Ok(params) => {
                        control.shots += 1;
                        Reply::screenshot(control.shots, params, WINDOW)
                    }
                    Err(error) => Reply::from_result(Err(error)),
                };
            }
            "harness.advance" => return Reply::from_result(self.advance(p)),
            _ => {}
        }
        if let Some(reply) = input_reply(method, p, host) {
            return reply;
        }
        if let Some(result) = access_method(method, p, host, WINDOW) {
            return Reply::from_result(result);
        }
        // PLAN: assumed `crate::dock::Desk::dock_method(app: &mut LoopcraftApp, method: &str, params: &Value) -> Option<Result<Value, String>>` (shell-w8, L-104).
        if let Some(result) = crate::dock::Desk::dock_method(self, method, p) {
            return Reply::from_result(result);
        }
        if let Some(reply) = dialog_reply(&mut self.dialogs, ctx, method, p) {
            return reply;
        }

        if let Some(result) = pick_method(self.host.files(), method, p) {
            return Reply::from_result(result);
        }
        unknown(method)
    }

    /// `harness.advance`: plays `seconds` of the song into nothing.
    fn advance(&mut self, p: &Value) -> Result<Value, String> {
        let seconds = p.get("seconds").and_then(Value::as_f64).filter(|s| s.is_finite() && *s >= 0.0).ok_or("'seconds' is required (0 or more)")?;
        let mut frames = (seconds.min(MAX_ADVANCE_SECS) * f64::from(self.session.with_renderer(|r| r.sample_rate()))) as usize;
        // Renders in the background that no thread has move with the clock.
        self.session.advance_jobs(frames);
        // A block at a time, as a device would ask for it; what is played is let go.
        let mut block = [0.0f32; 2048];
        while frames > 0 {
            let now = frames.min(block.len() / 2);
            self.session.with_renderer(|r| r.render(&mut block[..now * 2]));
            frames -= now;
        }
        let (tick, playing) = self.session.with_renderer(|r| (r.pos_ticks(), r.playing));
        Ok(json!({"tick": tick, "playing": playing}))
    }
}

/// The reply to a method no part of the table has.
fn unknown(method: &str) -> Reply {
    Reply::from_result(Err(format!("unknown method '{method}'")))
}
