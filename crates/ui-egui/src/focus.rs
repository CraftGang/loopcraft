//! The keyboard on the painted controls, and what assistive technology is told about them.
//!
//! Every control registered through [`crate::widgets::hit`] can take egui's keyboard focus, and
//! egui does the walking: Tab and Shift+Tab go through the controls in the order they are
//! registered (which is panel by panel, in reading order), the arrow keys go to the nearest
//! control in their direction (along a row of steps, down a list, across the pads), Space and
//! Enter press the focused control, Escape lets go of it (and, when the control is in a tool
//! window, closes that window; in a docked panel it does nothing else). This module adds what egui
//! has no word for:
//!
//! - **the ring** around the focused control, in the theme's `FOCUS` colour;
//! - **panels**: Ctrl+F6 and Ctrl+Shift+F6 (F6 and Shift+F6 too, for a user who has taken F6 off
//!   the channel rack) put the focus on the first control of the next or previous panel (of a
//!   panel of tabs, the tab that is shown);
//! - **a key spent**: the Enter or Space that presses a control is used up by it, so the list or
//!   the window the press opens (laid out later in the same frame) takes the keyboard without
//!   taking that key as well;
//! - **sliders**: on a focused knob or fader the arrows turn it instead ([`Nudge`]): a step a
//!   press, a tenth of one with Shift, ten with Ctrl; Home and End go to the ends, Delete to the
//!   default;
//! - **menus**: Shift+F10 opens the focused control's right-click menu, and a menu or a tool
//!   window opened from the keyboard takes the focus, which goes back to what opened it when it
//!   closes; Tab with nothing focused goes back to the control the keyboard was last on;
//! - **the menu bar**: F10 puts the keyboard on it and Alt with a menu's first letter opens that
//!   menu (unless a command is bound to the combination: Alt+T adds a marker until it is
//!   rebound). In an open menu Up and Down walk the entries, Home and End go to its ends, a
//!   letter goes to the next entry that begins with it, Right opens a submenu (or the next menu
//!   of the bar), Left closes one (or opens the menu before), Escape closes one level;
//! - **grids** ([`Cell`]): the steps of a rack row, a row's own controls, the drum pads, the
//!   playlist's pattern list and its track headers (all of them together: Up and Down from track
//!   to track, Left and Right along a header) are each one Tab stop that remembers where the
//!   keyboard was in it. The arrows walk the cells (Ctrl+Left and Ctrl+Right a beat of steps, Home
//!   and End to the ends of the row); the mixer's strips are walked the same way, each control
//!   staying a Tab stop (a strip as one stop would trap the keyboard on its fader, which Up and
//!   Down turn). A knob or a fader in a grid is turned by Up and Down only: Left and Right go on to
//!   the cell beside it, Tab and Shift+Tab step off it;
//! - **canvases** ([`Focus::canvas`]): the grids of the piano roll and the playlist have a cursor
//!   of their own, moved and used by the keys listed there.
//!
//! **The rule for keys.** A control that has the focus keeps only the bare keys it answers to
//! itself: Space and Enter press it, Tab and the arrows move from it or adjust it, Home, End and
//! Delete set it, Escape lets it go. Every other shortcut runs as always and the typing keyboard
//! plays on, since a letter is never a control's: one stray Tab must not silence the transport.
//! A text field that is typed in keeps everything but the shortcuts with Ctrl. Escape (or a click
//! anywhere else) lets go of the focus and gives Space and the rest back. Two things with the
//! keyboard take more, and say so: an open menu takes the bare letters (they jump to its
//! entries), and a canvas takes the keys of its cursor ([`CANVAS_KEYS`], with any modifier) but
//! leaves Space to the transport, since it has nothing to press.
//!
//! What a screen reader hears is written into egui's AccessKit tree by `hit` ([`describe`]) and
//! refined by the helpers and call sites that know more ([`crate::widgets::access`]). All of it
//! runs only while assistive technology is listening: egui builds no tree otherwise.

use egui::accesskit::{self, Action, ActionData, Role};
use egui::containers::menu::SubMenu;
use egui::{Event, FocusDirection, Id, Key, LayerId, Modifiers, Popup, Rect, Response, Ui};

use crate::LoopcraftApp;
use crate::theme as t;

/// What one press of an arrow key is worth on a focused slider, as the pixels of a drag.
const STEP: f32 = 2.0;
/// The drag that takes a slider from one end to the other: an arrow press is a hundredth of it.
const TRAVEL: f32 = 200.0;

/// What the keyboard, or assistive technology, asks of a slider.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Nudge {
    /// Moved as by a drag of so many pixels, up being positive.
    By(f32),
    Min,
    Max,
    Default,
    /// Set to this much of its travel, 0 to 1.
    To(f32),
}

impl Nudge {
    /// Where it puts a slider that stands at `at` of its travel (0 to 1) and rests at `default`.
    pub fn of(self, at: f32, default: f32) -> f32 {
        let to = match self {
            Nudge::By(pixels) => at + pixels / TRAVEL,
            Nudge::Min => 0.0,
            Nudge::Max => 1.0,
            Nudge::Default => default,
            Nudge::To(to) => to,
        };
        if to.is_finite() { to.clamp(0.0, 1.0) } else { at }
    }

    /// For a value that is dragged by the pixel (a tempo): the pixels asked for, if it is a step.
    pub fn pixels(self) -> Option<f32> {
        if let Nudge::By(pixels) = self { Some(pixels) } else { None }
    }

    /// For a value that moves by steps of its own (a grid cell, half a decibel): the steps asked
    /// for, a tenth of one with Shift, if it is a step.
    pub fn steps(self) -> Option<f32> {
        self.pixels().map(|pixels| pixels / STEP)
    }

    /// A move by so many hundredths of a slider's travel, as assistive technology asks one
    /// ([`Asked::By`]).
    pub fn hundredths(by: f32) -> Nudge {
        Nudge::By(by / 100.0 * TRAVEL)
    }
}

/// A tool window or an open menu, and the control that had the keyboard when it opened.
struct Scope {
    id: Id,
    opener: Option<Id>,
    seen: bool,
}

/// A cell of a grid of controls: where it is, so that the arrows find its neighbours.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    grid: Id,
    /// The cells that are one Tab stop between them; none for a cell that is a Tab stop itself.
    stop: Option<Id>,
    col: i32,
    row: i32,
    /// The columns Ctrl+Left and Ctrl+Right go.
    stride: i32,
    /// A knob or a fader: Up and Down turn it and stay on it.
    slider: bool,
}

impl Cell {
    pub fn at(grid: Id, col: usize, row: usize) -> Self {
        Cell { grid, stop: None, col: col as i32, row: row as i32, stride: 1, slider: false }
    }

    /// One Tab stop with the other cells of `stop`.
    pub fn stop(self, stop: Id) -> Self {
        Cell { stop: Some(stop), ..self }
    }

    pub fn stride(self, columns: u32) -> Self {
        Cell { stride: columns.max(1) as i32, ..self }
    }

    pub fn slider(self) -> Self {
        Cell { slider: true, ..self }
    }
}

/// Where an arrow sends the keyboard in a grid: from one cell towards another, and the nearest
/// cell to that laid out so far.
struct Go {
    grid: Id,
    from: (i32, i32),
    to: (i32, i32),
    best: Option<(i64, Id)>,
}

/// What an entry of a menu is to the keyboard.
#[derive(Clone, Copy, PartialEq)]
pub enum Menu {
    Item,
    /// It opens a submenu.
    Sub,
    /// A title of the menu bar.
    Bar,
}

#[derive(Clone, Copy)]
struct Entry {
    id: Id,
    layer: LayerId,
    /// Its top left corner: the entries of a menu are walked as they are read, not as they were registered.
    at: egui::Pos2,
    kind: Menu,
    letter: Option<char>,
    enabled: bool,
}

/// The keys a canvas with the keyboard takes, with whatever modifiers are held.
pub const CANVAS_KEYS: [Key; 11] =
    [Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown, Key::Enter, Key::Insert, Key::Delete, Key::Backspace, Key::Plus, Key::Equals, Key::Minus];

/// The Tab stops whose last cell is remembered.
const KEPT: usize = 64;
/// More columns than a grid has: Home and End go that far, and land on the row's ends.
const FAR: i32 = 1 << 20;

#[derive(Default)]
pub struct Focus {
    /// Assistive technology is listening this frame: egui builds its tree, and the controls
    /// describe themselves ([`crate::widgets::access`]). Nothing of that runs otherwise.
    pub heard: bool,
    /// `ui.widgets` asked this frame: the values the controls tell assistive technology are noted
    /// as they are laid out ([`crate::widgets::access`]), screen reader or not, and kept for the
    /// answer in the next frame (`values`, the last value noted for a control being its own).
    pub(crate) reading: bool,
    noted: std::cell::Cell<Vec<(Id, String)>>,
    pub(crate) values: Vec<(Id, String)>,
    /// The control that had the keyboard when the frame began, and whether it has only just got it.
    at: Option<Id>,
    arrived: bool,
    /// The control it was last on: Tab with nothing focused goes back there.
    last: Option<Id>,
    /// What this frame's keys (or assistive technology) ask of which slider.
    /// (The keys' come first, marked as theirs; then each of assistive technology's, in the
    /// order it asked.)
    nudge: Vec<(accesskit::NodeId, Nudge, bool)>,
    /// Panels begun so far this frame, how many the last frame had, and the one the focus is in.
    panels: usize,
    panels_last: usize,
    panel_at: Option<usize>,
    /// The panel whose first control is to take the focus, and whether that panel is being laid out.
    enter: Option<usize>,
    entering: bool,
    /// The tool window being laid out, and the one the focused control was in last frame (`None`
    /// inside: a docked panel); unset while the keyboard is on no painted control.
    window: Option<Id>,
    home: Option<Option<Id>>,
    scopes: Vec<Scope>,
    /// The opener of a window or menu that has just closed, and the frames it is still kept for:
    /// what had the keyboard in there (a menu's entry that was chosen) is gone a frame or two later.
    restore: Option<(Id, u8)>,
    /// The control the keyboard is to go back to: that opener, or where it last was. Asked of
    /// egui as assistive technology asks ([`Focus::wanted`]).
    want: Option<Id>,
    /// Where the ring goes: the focused control's layer, clip and rect.
    ring: Option<(egui::LayerId, Rect, Rect)>,
    /// The control the ring was last drawn around.
    pub(crate) ringed: Option<Id>,
    /// The cell the keyboard was on when the frame began, the one it is found on as the frame is
    /// laid out, and the Tab stop it was in the frame before.
    on: Option<(Id, Cell)>,
    here: Option<(Id, Cell)>,
    stop_was: Option<Id>,
    /// Where this frame's arrow sends it.
    go: Option<Go>,
    /// Tab was pressed this frame, and the frame before.
    tab: bool,
    tabbed: bool,
    /// The Tab stop this frame's Tab leaves (backwards, if so), whether the focused cell has been
    /// laid out yet, and the last control before it that is no part of the stop.
    leave: Option<(Id, bool)>,
    passed: bool,
    before: Option<Id>,
    /// The first and the last control laid out that are no part of that stop.
    round: Option<(Id, Id)>,
    /// The focusable control laid out last, until it is known whether it is a cell.
    pending: Option<Id>,
    /// The Tab stop the keyboard has come into by Tab and the cell of it that takes it (the first,
    /// when there is none): noted in one frame, acted on in the next.
    enter_next: Option<(Id, Option<Id>)>,
    enter_stop: Option<(Id, Option<Id>)>,
    /// The cell each Tab stop was last left on.
    kept: Vec<(Id, Id)>,
    /// The entries of the menu bar and of the open menus, this frame and last.
    entries: Vec<Entry>,
    entries_last: Vec<Entry>,
    /// Frames a menu that opens is still waited for: its first entry takes the focus.
    enter_menu: u8,
    /// The thing drawn on a canvas whose edit menu a screen reader opened by pressing it, and
    /// whether the menu is still to be opened.
    acting: Option<Acting>,
    acting_opens: bool,
    /// The canvas that has the keyboard, the one that says it has while the frame is laid out,
    /// and the keys taken for it.
    canvas: Option<Id>,
    canvas_next: Option<Id>,
    keys: Vec<(Modifiers, Key)>,
}

fn popup() -> Id {
    Id::new("focus.popup")
}

/// What the events of a frame ask of sliders: the keys of the one that has the keyboard, then
/// each request from assistive technology, which names its own.
fn asked(input: &egui::InputState, at: Option<Id>, sideways: bool) -> Vec<(accesskit::NodeId, Nudge, bool)> {
    let (mut by, mut set, mut requests) = (0.0, None, Vec::new());
    for event in &input.events {
        match event {
            Event::Key { key, pressed: true, modifiers, .. } if at.is_some() && !modifiers.alt => {
                let step = STEP
                    * if modifiers.shift {
                        0.1
                    } else if modifiers.command {
                        10.0
                    } else {
                        1.0
                    };
                match key {
                    // (In a grid Left and Right go to the cell beside the slider.)
                    Key::ArrowLeft | Key::ArrowRight if !sideways => {}
                    Key::ArrowUp | Key::ArrowRight => by += step,
                    Key::ArrowDown | Key::ArrowLeft => by -= step,
                    Key::Home => set = Some(Nudge::Min),
                    Key::End => set = Some(Nudge::Max),
                    Key::Delete => set = Some(Nudge::Default),
                    _ => {}
                }
            }
            Event::AccessKitActionRequest(request) => {
                let nudge = match (&request.action, &request.data) {
                    (Action::Increment, _) => Nudge::By(STEP),
                    (Action::Decrement, _) => Nudge::By(-STEP),
                    // Sliders tell their place in hundredths ([`slider`]).
                    (Action::SetValue, Some(ActionData::NumericValue(value))) => Nudge::To(*value as f32 / 100.0),
                    _ => continue,
                };
                requests.push((request.target_node, nudge, false));
            }
            _ => {}
        }
    }
    let keys = at.zip(set.or((by != 0.0).then_some(Nudge::By(by)))).map(|(at, nudge)| (at.accesskit_id(), nudge, true));
    keys.into_iter().chain(requests).collect()
}

impl Focus {
    /// Start of a frame: where the keyboard is, and what its keys ask.
    pub fn begin(&mut self, ctx: &egui::Context) {
        self.heard = ctx.accesskit_node_builder(egui::accesskit_root_id(), |_| ()).is_some();
        self.values = self.noted.take();
        self.reading = false;
        let at = ctx.memory(|m| m.focused());
        // What a closed window or menu left the keyboard on went with it: back to what opened it.
        // (When the keyboard is somewhere that is still there, it stays.)
        self.want = None;
        if let Some((opener, frames)) = self.restore.take() {
            if at.is_none() {
                self.want = Some(opener);
            } else if frames > 0 {
                self.restore = Some((opener, frames - 1));
                ctx.request_repaint();
            }
        }
        // Tab with nothing focused: back to where the keyboard last was, if that is still there.
        let tab = at.is_none() && ctx.input(|i| i.key_pressed(Key::Tab) && !i.modifiers.command && !i.modifiers.alt);
        if let Some(last) = self.last.filter(|last| tab && ctx.read_response(*last).is_some()) {
            // The Tab that asked is answered: it does not also go to the first control there is.
            ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
            self.want = Some(last);
        }
        // Escape lets go of a control in a docked panel, and that is all it does: it is not also
        // the Escape that closes the tool window in front. (In such a window it closes it.)
        if self.home.take() == Some(None) && self.at.is_some() && at.is_none() {
            ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        }
        // (Escape has taken the keyboard off the entry of a menu it was on before anyone could ask: it is still that entry's key.)
        let in_menu = at.or(self.at.filter(|_| ctx.input(|i| i.key_pressed(Key::Escape))));
        self.arrived = at != self.at;
        self.at = at;
        self.last = at.or(self.last);
        let was = self.here.take();
        self.stop_was = was.and_then(|(_, cell)| cell.stop);
        self.on = was.filter(|(id, _)| Some(*id) == at);
        self.enter_stop = self.enter_next.take();
        (self.go, self.leave, self.passed, self.before, self.pending, self.round) = (None, None, false, None, None, None);
        let tab = ctx.input(|i| {
            i.events.iter().find_map(|event| match event {
                Event::Key { key: Key::Tab, pressed: true, modifiers, .. } if !modifiers.command && !modifiers.alt => Some(modifiers.shift),
                _ => None,
            })
        });
        self.tabbed = std::mem::replace(&mut self.tab, tab.is_some());
        std::mem::swap(&mut self.entries, &mut self.entries_last);
        self.entries.clear();
        self.canvas = self.canvas_next.take().filter(|id| Some(*id) == at);
        self.keys.clear();
        if let Some(entry) = self.entries_last.iter().copied().find(|entry| Some(entry.id) == in_menu) {
            self.menu_keys(ctx, entry);
        } else if self.canvas.is_some() {
            // The keys of its cursor are the canvas's whatever is held with them: no shortcut gets them.
            let keys = &mut self.keys;
            ctx.input_mut(|i| {
                i.events.retain(|event| match event {
                    Event::Key { key, pressed: true, modifiers, .. } if CANVAS_KEYS.contains(key) => {
                        keys.push((*modifiers, *key));
                        false
                    }
                    _ => true,
                });
            });
        } else if let Some((_, cell)) = self.on {
            self.grid_keys(ctx, cell, tab);
        }
        self.nudge = ctx.input(|i| asked(i, at, !self.on.is_some_and(|(_, cell)| cell.slider)));
        self.panels_last = std::mem::take(&mut self.panels);
        self.entering = false;
        for scope in &mut self.scopes {
            scope.seen = false;
        }
    }

    /// A panel begins: the toolbar, the browser, a docked or floating editor. The controls
    /// registered until the next one are its controls, in reading order.
    pub fn panel(&mut self) {
        self.panels += 1;
        self.window = None;
        // A panel with nothing to focus hands the request on to the next.
        self.entering |= self.enter.take_if(|panel| *panel == self.panels).is_some();
    }

    /// Whether the panel just begun is to take the focus: then it is the caller's to give, to the
    /// control it chooses (the tab shown, of a panel of tabs), and not the first one's.
    pub fn take_entry(&mut self) -> bool {
        std::mem::take(&mut self.entering)
    }

    /// Notes what the control `id` tells assistive technology as its value, while `ui.widgets` reads them.
    pub(crate) fn note(&self, id: Id, value: String) {
        let mut noted = self.noted.take();
        noted.push((id, value));
        self.noted.set(noted);
    }

    /// A tool window is shown (call before its controls): a panel that, opened while a control had
    /// the keyboard, takes the focus, and gives it back to that control when it closes.
    pub fn window(&mut self, id: Id) {
        self.panel();
        self.window = Some(id);
        self.entering |= self.scope(id, self.at) && self.at.is_some();
    }

    /// Notes that the window or menu `id` is open; one that has just opened (then the answer is
    /// yes) was opened from the control `from`, if the keyboard was on one.
    fn scope(&mut self, id: Id, from: Option<Id>) -> bool {
        if let Some(scope) = self.scopes.iter_mut().find(|scope| scope.id == id) {
            scope.seen = true;
            return false;
        }
        // What a menu entry opens was opened by what opened the menu: the entry itself is gone.
        let opener = self.scopes.iter().find(|scope| scope.id == popup()).map_or(from, |menu| menu.opener);
        self.scopes.push(Scope { id, opener, seen: true });
        true
    }

    /// A question or a prompt is shown: when it is answered the keyboard goes back to where it was.
    pub fn dialog(&mut self, id: Id) {
        self.scope(id, self.at);
    }

    /// Called by [`crate::widgets::hit`] for every painted control.
    pub fn control(&mut self, ui: &Ui, resp: &Response) {
        if let Some(before) = self.pending.take() {
            self.stop_seen(ui.ctx(), before, None);
        }
        self.pending = (self.leave.is_some() && resp.sense.is_focusable()).then_some(resp.id);
        // The key that pressed a control is spent on it: what the press opens (a list, a window)
        // is laid out later in the same frame and must not take that key as its own as well.
        if resp.clicked() && !resp.clicked_by(egui::PointerButton::Primary) {
            ui.ctx().input_mut(|i| {
                i.consume_key(Modifiers::NONE, Key::Enter);
                i.consume_key(Modifiers::NONE, Key::Space);
            });
        }
        if self.entering && resp.sense.is_focusable() {
            self.entering = false;
            resp.request_focus();
        }
        if self.at == Some(resp.id) {
            self.panel_at = Some(self.panels);
            self.home = Some(self.window);
            self.ring = Some((resp.layer_id, ui.clip_rect(), resp.rect));
            if self.arrived {
                ui.scroll_to_rect(resp.rect, None);
            }
        }
    }

    /// The request that puts the keyboard where [`Focus::begin`] or [`Focus::end`] want it, for the
    /// next frame's input. It is the request assistive technology makes, which egui grants only to
    /// a control that is there: asking for one that has gone is nothing, where focusing it by hand
    /// would name a missing node to the screen reader.
    pub fn wanted(&mut self) -> Option<Event> {
        let target_node = self.want.take()?.accesskit_id();
        Some(Event::AccessKitActionRequest(accesskit::ActionRequest { action: Action::Focus, target_node, target_tree: accesskit::TreeId::ROOT, data: None }))
    }

    /// A focusable control that is laid out while a Tab stop is being left: one of the stop's
    /// own cells is passed over, and the first that is not takes the keyboard (going back, the
    /// last one before the stop). With none there, the keyboard goes round at the frame's end.
    fn stop_seen(&mut self, ctx: &egui::Context, id: Id, stop: Option<Id>) {
        let Some((leaving, back)) = self.leave else { return };
        let to = if stop == Some(leaving) {
            self.passed |= self.at == Some(id);
            self.before.filter(|_| back && self.passed)
        } else {
            self.round = Some((self.round.map_or(id, |(first, _)| first), id));
            if back && !self.passed {
                self.before = Some(id);
            }
            (!back && self.passed).then_some(id)
        };
        if let Some(to) = to {
            self.leave = None;
            ctx.memory_mut(|m| m.request_focus(to));
        }
    }

    /// The control `id`, just registered through [`crate::widgets::hit`], is a cell of a grid.
    pub fn cell(&mut self, ui: &Ui, id: Id, cell: Cell) {
        let ctx = ui.ctx();
        if self.pending.take_if(|pending| *pending == id).is_some() {
            self.stop_seen(ctx, id, cell.stop);
        }
        if self.at == Some(id) {
            self.here = Some((id, cell));
            if let Some(stop) = cell.stop {
                let kept = self.kept.iter().find(|(of, _)| *of == stop).map(|(_, cell)| *cell);
                // Come into the stop by Tab: on to the cell it was last left on, or its first.
                if self.arrived && self.tabbed && self.stop_was != Some(stop) && kept != Some(id) {
                    self.enter_next = Some((stop, kept));
                    ctx.request_repaint();
                } else if kept != Some(id) {
                    self.kept.retain(|(of, _)| *of != stop);
                    self.kept.push((stop, id));
                    if self.kept.len() > KEPT {
                        self.kept.remove(0);
                    }
                }
            }
        }
        if self.enter_stop.is_some_and(|(stop, kept)| cell.stop == Some(stop) && kept.is_none_or(|kept| kept == id)) {
            self.enter_stop = None;
            ctx.memory_mut(|m| m.request_focus(id));
        }
        if let Some(go) = self.go.as_mut().filter(|go| go.grid == cell.grid) {
            let (across, down) = (i64::from(cell.col) - i64::from(go.to.0), i64::from(cell.row) - i64::from(go.to.1));
            // Along a row the cell nearest to where the arrow points, which at the row's end is the
            // one it is on; up or down the nearest row that way, and in it the nearest column.
            let that_way = if go.to.1 == go.from.1 { down == 0 } else { (cell.row - go.from.1).signum() == (go.to.1 - go.from.1).signum() };
            let apart = down.abs() * 4096 + across.abs();
            if that_way && go.best.is_none_or(|(best, _)| apart < best) {
                go.best = Some((apart, id));
            }
        }
    }

    /// Whether the cell at `row` (and `col`, if one is meant) of `grid` has the keyboard or is
    /// where an arrow sends it: such a one is laid out even when it is scrolled out of sight.
    pub fn keeps(&self, grid: Id, col: Option<usize>, row: usize) -> bool {
        let is = |at: (i32, i32)| at.1 == row as i32 && col.is_none_or(|col| col as i32 == at.0);
        self.on.is_some_and(|(_, cell)| cell.grid == grid && is((cell.col, cell.row))) || self.go.as_ref().is_some_and(|go| go.grid == grid && is(go.to))
    }

    /// The column and row of `grid` an arrow sends the keyboard to this frame: a grid that scrolls
    /// itself brings that cell into sight before laying it out.
    pub fn heading(&self, grid: Id) -> Option<(usize, usize)> {
        let go = self.go.as_ref().filter(|go| go.grid == grid)?;
        Some((usize::try_from(go.to.0).ok()?, usize::try_from(go.to.1).ok()?))
    }

    /// What the keys ask of a grid with the keyboard on `cell`: Tab leaves its Tab stop as one, an
    /// arrow goes to a neighbour (unless the cell is a slider that the arrow turns).
    fn grid_keys(&mut self, ctx: &egui::Context, cell: Cell, tab: Option<bool>) {
        if let (Some(back), Some(stop)) = (tab, cell.stop) {
            // egui's own Tab would go to the next cell of the stop.
            ctx.memory_mut(|m| m.move_focus(FocusDirection::None));
            self.leave = Some((stop, back));
            return;
        }
        let arrow = ctx.input(|i| {
            i.events.iter().find_map(|event| match event {
                Event::Key { key, pressed: true, modifiers, .. } if !modifiers.alt && !modifiers.shift => {
                    let by = if modifiers.command { cell.stride } else { 1 };
                    match key {
                        Key::ArrowLeft => Some((-by, 0)),
                        Key::ArrowRight => Some((by, 0)),
                        Key::ArrowUp if !cell.slider => Some((0, -1)),
                        Key::ArrowDown if !cell.slider => Some((0, 1)),
                        // (The ends of the row: the nearest cell to far away.)
                        Key::Home if !cell.slider => Some((-FAR, 0)),
                        Key::End if !cell.slider => Some((FAR, 0)),
                        _ => None,
                    }
                }
                _ => None,
            })
        });
        if let Some((across, down)) = arrow {
            // egui's own arrows go to whatever is nearest on screen.
            ctx.memory_mut(|m| m.move_focus(FocusDirection::None));
            self.go =
                Some(Go { grid: cell.grid, from: (cell.col, cell.row), to: (cell.col.saturating_add(across), cell.row.saturating_add(down)), best: None });
        }
    }

    /// An entry of the menu bar or of an open menu was laid out as `resp`, lettered `label`.
    pub fn entry(&mut self, resp: &Response, label: &str, kind: Menu) {
        let letter = label.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_ascii_uppercase());
        self.entries.push(Entry { id: resp.id, layer: resp.layer_id, at: resp.rect.min, kind, letter, enabled: resp.enabled() });
    }

    /// Opens the menu of the bar's title `title` with the keyboard on its first entry, closing
    /// whichever menu is open.
    fn open_bar(&mut self, ctx: &egui::Context, title: Entry) {
        if let Some(resp) = ctx.read_response(title.id) {
            Popup::open_id(ctx, Popup::default_response_id(&resp));
        }
        ctx.memory_mut(|m| m.request_focus(title.id));
        self.enter_menu = 3;
        ctx.request_repaint();
    }

    /// What the keys ask of the menus with the keyboard on the entry `on` (see the module's list).
    fn menu_keys(&mut self, ctx: &egui::Context, on: Entry) {
        let key = ctx.input(|i| {
            i.events.iter().find_map(|event| match event {
                Event::Key { key, pressed: true, modifiers, .. } if !modifiers.any() => Some(*key),
                _ => None,
            })
        });
        let Some(key) = key else { return };
        let all = self.entries_last.clone();
        let bars: Vec<Entry> = all.iter().copied().filter(|entry| entry.kind == Menu::Bar).collect();
        // The entries of the menu the keyboard is in, the entry that opened it if it is a submenu,
        // and the menu of the bar that is open.
        let mut level: Vec<Entry> = if on.kind == Menu::Bar {
            bars.clone()
        } else {
            all.iter().copied().filter(|entry| entry.layer == on.layer && entry.kind != Menu::Bar && entry.enabled).collect()
        };
        level.sort_by(|a, b| (a.at.y, a.at.x).partial_cmp(&(b.at.y, b.at.x)).unwrap_or(std::cmp::Ordering::Equal));
        let parent = all.iter().copied().find(|entry| entry.kind == Menu::Sub && SubMenu::id_from_widget_id(entry.id) == on.layer.id);
        let open = bars.iter().position(|bar| ctx.read_response(bar.id).is_some_and(|resp| Popup::is_id_open(ctx, Popup::default_response_id(&resp))));
        let step = |of: &[Entry], from: Option<usize>, by: isize| {
            let count = of.len() as isize;
            from.filter(|_| count > 0).and_then(|from| of.get((from as isize + by).rem_euclid(count) as usize)).copied()
        };
        let at = level.iter().position(|entry| entry.id == on.id);
        let focus = |entry: Option<Entry>| {
            if let Some(entry) = entry {
                ctx.memory_mut(|m| m.request_focus(entry.id));
            }
        };
        // Pressed as assistive technology presses: a submenu's own entry opens and closes it.
        let press = |entry: Entry| {
            let request =
                accesskit::ActionRequest { action: Action::Click, target_node: entry.id.accesskit_id(), target_tree: accesskit::TreeId::ROOT, data: None };
            ctx.input_mut(|i| i.events.push(Event::AccessKitActionRequest(request)));
        };
        let mut used = true;
        match (on.kind, key) {
            (Menu::Bar, Key::ArrowLeft | Key::ArrowRight) => {
                let to = step(&bars, at, if key == Key::ArrowLeft { -1 } else { 1 });
                match (open, to) {
                    (Some(_), Some(to)) => self.open_bar(ctx, to),
                    _ => focus(to),
                }
            }
            (Menu::Bar, Key::ArrowDown | Key::ArrowUp) => self.open_bar(ctx, on),
            (Menu::Bar, _) => used = false,
            (_, Key::ArrowDown) => focus(step(&level, at, 1)),
            (_, Key::ArrowUp) => focus(step(&level, at, -1)),
            (_, Key::Home) => focus(level.first().copied()),
            (_, Key::End) => focus(level.last().copied()),
            (Menu::Sub, Key::ArrowRight | Key::Enter | Key::Space) => {
                let inside = SubMenu::id_from_widget_id(on.id);
                match all.iter().copied().filter(|entry| entry.layer.id == inside && entry.enabled).min_by(|a, b| a.at.y.total_cmp(&b.at.y)) {
                    // Open already (the pointer is on it): the keyboard goes in.
                    Some(first) if key == Key::ArrowRight => focus(Some(first)),
                    _ => {
                        // (Enter and Space press it themselves.)
                        if key == Key::ArrowRight {
                            press(on);
                        }
                        self.enter_menu = 3;
                        used = key == Key::ArrowRight;
                    }
                }
            }
            // (An arrow with nowhere to go stays in the menu: it is not egui's to go wandering with.)
            (_, Key::ArrowRight) => step(&bars, open, 1).into_iter().for_each(|next| self.open_bar(ctx, next)),
            (_, Key::ArrowLeft | Key::Escape) if parent.is_some() => {
                focus(parent);
                parent.into_iter().for_each(press);
            }
            (_, Key::ArrowLeft) => step(&bars, open, -1).into_iter().for_each(|before| self.open_bar(ctx, before)),
            // A letter goes to the next entry that begins with it, and is no shortcut and no note
            // while the keyboard is in a menu.
            (_, key) => match key.name().chars().next().filter(|_| key.name().len() == 1) {
                Some(letter) => focus((1..=level.len() as isize).filter_map(|by| step(&level, at, by)).find(|entry| entry.letter == Some(letter))),
                None => used = false,
            },
        }
        if used {
            ctx.input_mut(|i| i.consume_key(Modifiers::NONE, key));
            ctx.memory_mut(|m| m.move_focus(FocusDirection::None));
            ctx.request_repaint();
        }
    }

    /// F10, and Alt with a letter. With no letter: puts the keyboard on the first title of the
    /// menu bar, or takes it off the menus when it is on them. With one: opens the menu whose title
    /// begins with it. Whether there was something to do.
    fn menu_bar(&mut self, ctx: &egui::Context, letter: Option<char>) -> bool {
        let bar =
            |wanted: Option<char>| self.entries_last.iter().copied().find(|entry| entry.kind == Menu::Bar && wanted.is_none_or(|_| entry.letter == wanted));
        let on = self.at.filter(|at| self.entries_last.iter().any(|entry| entry.id == *at));
        match (letter, on) {
            (Some(_), _) => match bar(letter) {
                Some(bar) => self.open_bar(ctx, bar),
                None => return false,
            },
            (None, Some(on)) => {
                Popup::close_all(ctx);
                ctx.memory_mut(|m| m.surrender_focus(on));
            }
            (None, None) => match bar(None) {
                Some(first) => ctx.memory_mut(|m| m.request_focus(first.id)),
                None => return false,
            },
        }
        true
    }

    /// The grid of an editor is laid out as `resp`: while it has the keyboard, the keys of its
    /// cursor ([`CANVAS_KEYS`]) are its own, held modifiers and all, and are handed over here.
    pub fn canvas(&mut self, ui: &Ui, resp: &Response) -> Vec<(Modifiers, Key)> {
        if self.at != Some(resp.id) {
            return Vec::new();
        }
        self.canvas_next = Some(resp.id);
        let arrows = egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
        ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, arrows));
        std::mem::take(&mut self.keys)
    }

    /// Whether a canvas has the keyboard: Space is not its own, and plays.
    pub fn on_canvas(&self) -> bool {
        self.canvas.is_some()
    }

    /// What is asked of the slider behind `resp` this frame. While it has the keyboard the arrows
    /// are its own: they do not move the focus.
    pub fn nudge(&self, ui: &Ui, resp: &Response) -> Option<Nudge> {
        let node = resp.id.accesskit_id();
        let nudge = self.nudge.iter().find(|(at, ..)| *at == node).map(|(_, nudge, _)| *nudge);
        if self.at == Some(resp.id) {
            let arrows = egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
            ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, arrows));
            // The keys that set it are spent on it: the panel under the pointer does not also take
            // them (Delete there would delete what is selected).
            if nudge.is_some() {
                ui.input_mut(|i| {
                    for key in [Key::Home, Key::End, Key::Delete] {
                        for modifiers in [Modifiers::NONE, Modifiers::SHIFT, Modifiers::COMMAND] {
                            i.consume_key(modifiers, key);
                        }
                    }
                });
            }
        }
        nudge
    }

    /// Opens the edit menu of the thing drawn on the canvas `canvas` whose node is `node`, at `at`,
    /// with `acts` in it ([`edit_menu`] shows it); the keyboard goes to its first entry.
    /// `was` is what the thing is (its note, its clip) and `revision` the project's: nodes are
    /// named by their place in a list, so the menu stays open only while the project is not
    /// edited at all (a list that lost an item can leave an equal one in its place, an
    /// arrangement switched to can hold an equal clip) and the node still names that.
    pub fn act_on(&mut self, canvas: Id, node: Id, at: Rect, acts: &'static [Act], was: serde_json::Value, revision: u64) {
        self.acting = Some(Acting { canvas, node, at, acts, was, revision });
        self.acting_opens = true;
        self.enter_menu = 3;
    }

    /// What this frame's keys alone ask of the slider behind `resp`. Call [`Focus::nudge`] for it
    /// as well: that keeps its keys its own.
    pub fn keyed(&self, resp: &Response) -> Option<Nudge> {
        let node = resp.id.accesskit_id();
        self.nudge.iter().find(|(at, _, keys)| *keys && *at == node).map(|(_, nudge, _)| *nudge)
    }

    /// Puts the focus on the first control of the next panel (the previous one, going `back`).
    fn cycle(&mut self, ctx: &egui::Context, back: bool) {
        let count = self.panels_last.max(1);
        // Panels count from one. From nowhere, the first press lands on the first (or the last).
        let from = self.panel_at.unwrap_or(if back { 1 } else { count });
        self.enter = Some(if back { (from + count - 2) % count + 1 } else { from % count + 1 });
        ctx.request_repaint();
    }

    /// End of a frame: the ring, and the windows and menus that opened or closed in it.
    pub fn end(&mut self, ctx: &egui::Context) {
        let now = ctx.memory(|m| m.focused());
        if egui::Popup::is_any_open(ctx) {
            // A click with the mouse took the keyboard off whatever had it: a menu that opens
            // with the keyboard still on a control was opened from there, by a key.
            if self.scope(popup(), now) && now.is_some() {
                self.enter_menu = 3;
                ctx.request_repaint();
            }
        }
        // A menu that has just opened from the keyboard: the keyboard goes to its first entry.
        if self.enter_menu > 0 {
            self.enter_menu -= 1;
            // (The frame a menu opens in only measures it: its entries cannot be pressed until the next.)
            let new =
                |entry: &&Entry| entry.kind != Menu::Bar && entry.enabled && !self.entries_last.iter().any(|last| last.layer == entry.layer && last.enabled);
            if let Some(first) = self.entries.iter().filter(new).min_by(|a, b| a.at.y.total_cmp(&b.at.y)) {
                ctx.memory_mut(|m| m.request_focus(first.id));
                self.enter_menu = 0;
            }
            ctx.request_repaint();
        }
        if let Some(last) = self.pending.take() {
            self.stop_seen(ctx, last, None);
        }
        // A stop that was the last thing (or, going back, the first) is left for the other end.
        if let (Some((_, back)), Some((first, last))) = (self.leave.take(), self.round.take()) {
            ctx.memory_mut(|m| m.request_focus(if back { last } else { first }));
        }
        if let Some((_, to)) = self.go.take().and_then(|go| go.best) {
            ctx.memory_mut(|m| m.request_focus(to));
            ctx.request_repaint();
        }
        self.enter_stop = None;
        // Of the ones that closed, the outermost opened first.
        let mut closed = None;
        self.scopes.retain(|scope| {
            if !scope.seen {
                closed = closed.or(Some(scope.opener));
            }
            scope.seen
        });
        if let Some(opener) = closed.flatten() {
            self.restore = Some((opener, 3));
            ctx.request_repaint();
        }
        // The ring is drawn, and a slider takes the arrows, from the frame after the focus came.
        if now != self.at {
            ctx.request_repaint();
        }
        // A request for a panel that was not there is not kept for one that opens later.
        self.enter = None;
        // egui's own widgets (the entries of a menu) are ringed as the painted controls are, and
        // only while the keyboard is on them: a press of the mouse draws none.
        let own = || now.filter(|_| !ctx.text_edit_focused()).and_then(|id| ctx.read_response(id)).map(|resp| (resp.layer_id, Rect::EVERYTHING, resp.rect));
        let ring = self.ring.take().or_else(own);
        self.ringed = now.filter(|_| ring.is_some());
        if let Some((layer, clip, rect)) = ring {
            let p = ctx.layer_painter(layer).with_clip_rect(clip.expand(4.0));
            let ring = rect.expand(2.0);
            // A dark seam under the ring keeps it in sight on a control of its own colour.
            p.rect_stroke(ring, 4.0, egui::Stroke::new(4.0, egui::Color32::from_black_alpha(150)), egui::StrokeKind::Middle);
            p.rect_stroke(ring, 4.0, egui::Stroke::new(2.0, t::FOCUS()), egui::StrokeKind::Middle);
        }
    }
}

/// The keys of the focus that are no control's own. Runs after the shortcuts, so F6 alone is the
/// focus's only when no command has it.
pub fn keys(app: &mut LoopcraftApp, ctx: &egui::Context) {
    let pressed = |modifiers: Modifiers, key: Key| ctx.input_mut(|i| i.consume_key(modifiers, key));
    // Alt with the first letter of a menu's title opens it.
    let lettered = ctx.input(|i| {
        i.events.iter().find_map(|event| match event {
            Event::Key { key, pressed: true, modifiers, .. } if modifiers.alt && !modifiers.command && !modifiers.shift => Some(*key),
            _ => None,
        })
    });
    if let Some(key) = lettered.filter(|key| key.name().len() == 1)
        && app.focus.menu_bar(ctx, key.name().chars().next())
    {
        pressed(Modifiers::ALT, key);
    }
    if !ctx.input(|i| i.key_pressed(Key::F6) || i.key_pressed(Key::F10)) {
        return;
    }
    // Shift first: a pattern without it matches a press with it.
    if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::F6) || pressed(Modifiers::SHIFT, Key::F6) {
        app.focus.cycle(ctx, true);
    } else if pressed(Modifiers::COMMAND, Key::F6) || pressed(Modifiers::NONE, Key::F6) {
        app.focus.cycle(ctx, false);
    }
    // The menu a right click would open, on the focused control.
    if let Some(at) = app.focus.at.and_then(|at| ctx.read_response(at)).filter(|_| pressed(Modifiers::SHIFT, Key::F10)) {
        let pos = at.rect.center();
        let button = |pressed| Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
        app.synthetic.extend([Event::PointerMoved(pos), button(true), button(false)]);
        ctx.request_repaint();
    } else if !ctx.input(|i| i.modifiers.any()) && pressed(Modifiers::NONE, Key::F10) && app.focus.menu_bar(ctx, None) {
        ctx.request_repaint();
    }
}

/// Whether a shortcut runs while a control has the keyboard (see the module's rule): any but the
/// bare keys a focused control answers to itself, which press it, move from it and adjust it.
/// Letters are never among those, so the typing keyboard plays on.
pub fn passes(shortcut: &egui::KeyboardShortcut) -> bool {
    use egui::Key as K;
    let own = matches!(
        shortcut.logical_key,
        K::Space | K::Enter | K::Tab | K::Escape | K::ArrowUp | K::ArrowDown | K::ArrowLeft | K::ArrowRight | K::Home | K::End | K::Delete
    );
    shortcut.modifiers.command || shortcut.modifiers.alt || !own
}

/// The name a hint leads with, and the shortcut it ends on: `Play (Space)` is Play and Space,
/// `Tempo: drag up or down` is Tempo.
fn name_of(hint: &str) -> (&str, Option<&str>) {
    let end = hint.find([':', '.', ',', ';', '(']).unwrap_or(hint.len());
    let (name, rest) = hint.split_at(end);
    (name.trim(), rest.strip_prefix('(').and_then(|keys| keys.strip_suffix(')')).filter(|keys| !keys.contains(' ')))
}

/// What assistive technology is told of a painted control from what `hit` is given: a button (a
/// handle, when it can only be dragged) named by its hint, or by its automation id when it has none.
pub fn describe(node: &mut accesskit::Node, id: &str, hint: &str, sense: egui::Sense) {
    let (name, keys) = name_of(hint);
    node.set_role(match (sense.senses_click(), sense.senses_drag()) {
        (true, _) => Role::Button,
        (false, true) => Role::Splitter,
        (false, false) => Role::Label,
    });
    if name.is_empty() {
        node.set_label(id.replace('.', " "));
    } else {
        node.set_label(name);
    }
    if hint.len() > name.len() {
        node.set_description(hint);
    }
    if let Some(keys) = keys {
        node.set_keyboard_shortcut(keys);
    }
}

/// A slider that stands at `at` of its travel (0 to 1), told in hundredths; `reading` is its value
/// in its own units (`-6.0 dB`), when the caller has it.
pub fn slider(node: &mut accesskit::Node, at: f32, reading: Option<String>) {
    node.set_role(Role::Slider);
    node.set_min_numeric_value(0.0);
    node.set_max_numeric_value(100.0);
    node.set_numeric_value_step(f64::from(100.0 * STEP / TRAVEL));
    node.set_numeric_value(f64::from(100.0 * at.clamp(0.0, 1.0)));
    for action in [Action::Increment, Action::Decrement, Action::SetValue] {
        node.add_action(action);
    }
    if let Some(reading) = reading {
        node.set_value(reading);
    }
}

/// What assistive technology can ask of something drawn on a canvas beyond focusing and
/// selecting it: offered as custom actions, named by [`Act::label`], and as the entries of the
/// menu that pressing it opens ([`edit_menu`]), for the screen readers that list no custom actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Delete,
    /// The whole of it a grid step earlier or later.
    Earlier,
    Later,
    /// Its start (the edge a drag takes hold of) a grid step earlier or later; what it ends on stays.
    StartEarlier,
    StartLater,
    /// Its end a grid step earlier or later.
    Shorter,
    Longer,
}

impl Act {
    const ALL: [Act; 7] = [Act::Delete, Act::Earlier, Act::Later, Act::StartEarlier, Act::StartLater, Act::Shorter, Act::Longer];

    pub fn label(self) -> &'static str {
        match self {
            Act::Delete => "Delete",
            Act::Earlier => "Move earlier",
            Act::Later => "Move later",
            Act::StartEarlier => "Start earlier",
            Act::StartLater => "Start later",
            Act::Shorter => "Shorter",
            Act::Longer => "Longer",
        }
    }

    /// The id it is offered under (its place in [`Act::ALL`], from one).
    pub fn id(self) -> i32 {
        Act::ALL.iter().position(|act| *act == self).map_or(0, |at| at as i32 + 1)
    }

    fn of(id: i32) -> Option<Act> {
        id.checked_sub(1).and_then(|at| usize::try_from(at).ok()).and_then(|at| Act::ALL.get(at)).copied()
    }

    /// Offers `acts` on `node`.
    fn offer(node: &mut accesskit::Node, acts: &[Act]) {
        if !acts.is_empty() {
            node.add_action(Action::CustomAction);
            node.set_custom_actions(acts.iter().map(|act| accesskit::CustomAction { id: act.id(), description: act.label().into() }).collect::<Vec<_>>());
        }
    }
}

/// Something drawn on a canvas whose edit menu is open: the canvas, its node, where it is and
/// what it offers.
struct Acting {
    canvas: Id,
    node: Id,
    at: Rect,
    acts: &'static [Act],
    was: serde_json::Value,
    revision: u64,
}

/// The edit menu of the thing drawn on the canvas behind `resp` that a screen reader pressed
/// ([`Focus::act_on`]): its [`Act`]s as entries of a menu (`<menu>.<act>` for agents), which every
/// platform's screen reader can press where not every one offers custom actions. Gives the node
/// and the act chosen.
///
/// `now` tells what the node names now (as [`Focus::act_on`] was told it): when the project has
/// been edited since the menu opened, or the node no longer names what it was opened on (the
/// pattern or the channel changed), the menu closes, so that it never acts on what has taken the
/// thing's place.
pub fn edit_menu(app: &mut LoopcraftApp, resp: &Response, menu: &str, now: impl FnOnce(&LoopcraftApp, Id) -> Option<serde_json::Value>) -> Option<(Id, Act)> {
    let (node, at, acts) = app.focus.acting.as_ref().filter(|acting| acting.canvas == resp.id).map(|acting| (acting.node, acting.at, acting.acts))?;
    let popup = Id::new(("focus.acts", resp.id));
    let edited = app.focus.acting.as_ref().is_some_and(|acting| acting.revision != app.session.revision);
    if edited || app.focus.acting.as_ref().map(|acting| &acting.was) != now(app, node).as_ref() {
        app.focus.acting = None;
        egui::Popup::close_id(&resp.ctx, popup);
        return None;
    }
    let opens = std::mem::take(&mut app.focus.acting_opens);
    let mut chosen = None;
    let shown = egui::Popup::menu(resp).id(popup).anchor(at).open_memory(opens.then_some(egui::SetOpenCommand::Bool(true))).show(|ui| {
        for act in acts {
            if crate::widgets::menu_item(app, ui, menu, &crate::widgets::menu_id(act.label()), act.label(), true) {
                chosen = Some((node, *act));
            }
        }
    });
    if shown.is_none() && !opens {
        app.focus.acting = None;
    }
    chosen
}

/// What assistive technology asks of something drawn on a canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Asked {
    /// The keyboard to it: the canvas's cursor goes there.
    Focus,
    /// It alone selected (the default action, as a click).
    Select,
    Act(Act),
    /// A slider's value moved by so many hundredths of its travel, or set to so many.
    By(f32),
    To(f32),
}

/// This frame's requests from assistive technology, by the node they are for. Empty, and nearly
/// free, unless a screen reader has asked something.
pub fn requests(ui: &Ui) -> Vec<(accesskit::NodeId, Asked)> {
    ui.input(|input| {
        let asked = |request: &accesskit::ActionRequest| match (&request.action, &request.data) {
            (Action::Focus, _) => Some(Asked::Focus),
            (Action::Click, _) => Some(Asked::Select),
            (Action::CustomAction, Some(ActionData::CustomAction(id))) => Act::of(*id).map(Asked::Act),
            (Action::Increment, _) => Some(Asked::By(100.0 * STEP / TRAVEL)),
            (Action::Decrement, _) => Some(Asked::By(-100.0 * STEP / TRAVEL)),
            (Action::SetValue, Some(ActionData::NumericValue(value))) if value.is_finite() => Some(Asked::To(*value as f32)),
            _ => None,
        };
        let told = |event: &Event| match event {
            Event::AccessKitActionRequest(request) => Some((request.target_node, asked(request)?)),
            _ => None,
        };
        input.events.iter().filter_map(told).collect()
    })
}

/// Where the control `id` was drawn last frame (nothing, if it was not).
pub(crate) fn drawn(app: &LoopcraftApp, id: &str) -> Rect {
    app.last_widgets.iter().rev().find(|(widget, _)| widget == id).map_or(Rect::NOTHING, |(_, rect)| *rect)
}

/// A selection of places in a list from which those at `removed` (in order) have gone: what is
/// left of it, at its places now.
pub fn renumber(selected: &mut Vec<usize>, removed: &[usize]) {
    *selected = selected.iter().filter_map(|at| moved(*at, removed)).collect();
}

/// Where the thing at place `at` of a list is once those at `removed` (in order) have gone:
/// nowhere, if it went with them.
pub fn moved(at: usize, removed: &[usize]) -> Option<usize> {
    removed.binary_search(&at).is_err().then(|| at - removed.partition_point(|gone| *gone < at))
}

/// Whether every thing of the list `old` is surely at the same place in `new`: only when the list
/// is as it was. (A list changed in any way may have lost or gained things before its end, even
/// one only longer with the same things first, as when an undo puts back the first of two alike:
/// only the edits known to leave everything where it was say otherwise.) A canvas tells a screen
/// reader of its things by their places, under a name that changes when this does not hold, so
/// that a request sent to one never reaches another that has taken its place.
pub fn same_places<T: PartialEq>(old: &[T], new: &[T]) -> bool {
    old == new
}

/// Which of `count` things drawn on a canvas, whose node ids `id` gives, `target` is: its own
/// node, or its edit button ([`edit_id`]), whose press is the thing's own.
pub fn which(target: accesskit::NodeId, count: usize, id: impl Fn(usize) -> Id) -> Option<usize> {
    (0..count).find(|i| id(*i).accesskit_id() == target || edit_id(id(*i)).accesskit_id() == target)
}

/// Something drawn on a canvas that is no control of its own (a note, a clip), told as an item of
/// a list under `id`: assistive technology can read what and where it is, focus it (the canvas's
/// cursor goes to it), select it by its default action (which also opens its [`edit_menu`]), and
/// ask the `acts` of it, which the canvas answers from [`requests`]. `told` gives its name and whether it is selected, and runs
/// only while a screen reader is listening.
pub fn item(app: &LoopcraftApp, ui: &Ui, id: Id, rect: Rect, acts: &[Act], told: impl FnOnce() -> (String, bool)) {
    let mut named = None;
    crate::widgets::access(app, ui, id, |node| {
        let (name, selected) = told();
        node.set_role(Role::ListItem);
        node.set_bounds(bounds(rect));
        node.set_label(name.as_str());
        node.set_selected(selected);
        node.add_action(Action::Focus);
        node.add_action(Action::Click);
        Act::offer(node, acts);
        named = Some(name);
    });
    // Beside it, a button that opens its edit menu: an item that tells whether it is selected is
    // pressed on some platforms only while it is not (UI Automation selects it instead).
    if let Some(name) = named.filter(|_| !acts.is_empty()) {
        crate::widgets::access(app, ui, edit_id(id), |node| {
            node.set_role(Role::Button);
            node.set_bounds(bounds(rect));
            node.set_label(format!("Edit {name}"));
            node.add_action(Action::Click);
        });
    }
}

/// The node of the button that opens the edit menu of the item whose node is `id`: pressing it
/// asks [`Asked::Select`] of the item.
pub fn edit_id(id: Id) -> Id {
    id.with("edit")
}

/// A handle drawn on a canvas that only a drag moves (a stem of the velocity lane, a point of a
/// curve), told as a slider under `id` that assistive technology can step, set and ask the `acts`
/// of (pressed, it opens its [`edit_menu`]). `told` gives its name, where it stands (0 to 1) and
/// its value in its own units.
pub fn handle(app: &LoopcraftApp, ui: &Ui, id: Id, rect: Rect, acts: &[Act], told: impl FnOnce() -> (String, f32, String)) {
    crate::widgets::access(app, ui, id, |node| {
        let (name, at, reading) = told();
        slider(node, at, Some(reading));
        node.set_bounds(bounds(rect));
        node.set_label(name);
        Act::offer(node, acts);
        // Pressed, it opens its edit menu.
        if !acts.is_empty() {
            node.add_action(Action::Click);
        }
    });
}

/// A rect as assistive technology is told of one.
pub fn bounds(rect: Rect) -> accesskit::Rect {
    accesskit::Rect { x0: rect.min.x.into(), y0: rect.min.y.into(), x1: rect.max.x.into(), y1: rect.max.y.into() }
}

/// Where `tick` is in the words a musician counts in: `bar 2 beat 3`, and `bar 2 beat 3 step 2`
/// off the beat. `beat` and `bar` are their lengths in ticks.
pub fn beat_place(tick: u32, beat: u32, bar: u32) -> String {
    let (bar, beat) = (bar.max(1), beat.max(1));
    let (within, step) = (tick % bar, loopcraft_project::STEP);
    let said = format!("bar {} beat {}", tick / bar + 1, within / beat + 1);
    match within % beat {
        0 => said,
        rest if rest % step == 0 => format!("{said} step {}", rest / step + 1),
        rest => format!("{said} and {rest} ticks"),
    }
}

/// Where `tick` is and how long `len` ticks are, in the words of the grid: `bar 2 step 5, 2 steps`.
pub fn place(tick: u32, len: u32, bar: u32) -> String {
    let (bar, step) = (bar.max(1), loopcraft_project::STEP);
    format!("bar {} step {}, {}", tick / bar + 1, tick % bar / step + 1, length(len, bar))
}

/// How long `len` ticks are, in the words of the grid: `2 bars`, `3 steps`, `10 ticks`.
pub fn length(len: u32, bar: u32) -> String {
    let (bar, step) = (bar.max(1), loopcraft_project::STEP);
    match len {
        len if len % bar == 0 => format!("{} bars", len / bar),
        len if len % step == 0 => format!("{} steps", len / step),
        len => format!("{len} ticks"),
    }
}

#[cfg(test)]
mod tests {
    use egui::accesskit::{ActionRequest, Toggled};
    use egui_kittest::kittest::{NodeT, Queryable};
    use loopcraft_engine::{Session, prefs};
    use loopcraft_project::STEP as TICKS;
    use serde_json::json;

    use super::*;
    use crate::rig::Rig;

    fn rig() -> Rig {
        Rig::with(Session::default(), 1.0 / 60.0)
    }

    /// Presses and lets go of a key, and runs the frames what it starts takes.
    fn press(rig: &mut Rig, modifiers: Modifiers, key: Key) {
        rig.h.key_press_modifiers(modifiers, key);
        rig.frames(8);
    }

    /// Puts the keyboard on a control the way a screen reader does.
    fn focus(rig: &mut Rig, role: Role, label: &str) {
        rig.h.get_by_role_and_label(role, label).focus();
        rig.frames(3);
    }

    /// The name of the control that has the keyboard, as a screen reader says it.
    fn focused(rig: &Rig) -> String {
        rig.h.query_by(|node| node.is_focused() && node.role() != Role::Window).and_then(|node| node.accesskit_node().label()).unwrap_or_default()
    }

    fn toggled(rig: &Rig, role: Role, label: &str) -> Option<Toggled> {
        rig.h.get_by_role_and_label(role, label).accesskit_node().toggled()
    }

    fn click(rig: &mut Rig, role: Role, label: &str) {
        rig.h.get_by_role_and_label(role, label).click_accesskit();
        rig.frames(4);
    }

    #[test]
    fn a_screen_reader_finds_the_controls_by_role_and_name_and_presses_them() {
        let mut rig = rig();
        // The transport: buttons named by their hints, a shortcut told as one; pressing Play by the default action plays.
        for name in ["Stop", "Record", "Pattern / song mode"] {
            rig.h.get_by_role_and_label(Role::Button, name);
        }
        assert_eq!(rig.h.get_by_role_and_label(Role::Button, "Stop sound").accesskit_node().data().keyboard_shortcut(), Some("Ctrl+H"));
        assert_eq!(toggled(&rig, Role::Button, "Play"), None);
        click(&mut rig, Role::Button, "Play");
        assert!(rig.app().transport.playing && toggled(&rig, Role::Button, "Play") == Some(Toggled::True));
        click(&mut rig, Role::Button, "Stop");
        assert!(!rig.app().transport.playing);

        // A step of the rack says whose it is and whether it is on.
        let step = "Kick, channel 1, step 5";
        assert_eq!(toggled(&rig, Role::Button, step), Some(Toggled::False));
        click(&mut rig, Role::Button, step);
        assert_eq!(toggled(&rig, Role::Button, step), Some(Toggled::True));
        let project = rig.app().session.project.clone();
        assert_eq!(project.patterns[0].notes[&project.channels[0].id][0].start, 4 * TICKS);
        // A light is a switch; its hit area is no smaller than the least there is room for.
        assert_eq!(toggled(&rig, Role::Switch, "Kick, audible"), Some(Toggled::True));
        assert!(rig.rect("rack.0.mute").size().min_elem() >= crate::widgets::MIN_HIT);

        // A mixer fader is a slider that reads in decibels, and takes a step when asked to.
        let fader = rig.h.get_by_role_and_label(Role::Slider, "Insert 1, volume");
        assert_eq!(
            (fader.value().as_deref(), fader.accesskit_node().numeric_value(), fader.accesskit_node().max_numeric_value()),
            (Some("+0.0 dB"), Some(80.0), Some(100.0))
        );
        let (target_node, target_tree) = fader.accesskit_node().locate();
        rig.h.event(Event::AccessKitActionRequest(ActionRequest { action: Action::Increment, target_node, target_tree, data: None }));
        rig.frames(3);
        assert_eq!(rig.h.get_by_role_and_label(Role::Slider, "Insert 1, volume").value().as_deref(), Some("+0.2 dB"));

        // The channel's button opens its instrument, whose knobs are sliders named by their parameter, with its value.
        click(&mut rig, Role::Button, "Kick, channel 1");
        let knob = loopcraft_project::PluginKind::DrumSynth.params().iter().find(|param| param.choices.is_empty()).unwrap();
        let knobs: Vec<_> = rig.h.query_all_by_role_and_label(Role::Slider, knob.name).collect();
        let told = knobs.first().unwrap_or_else(|| panic!("no slider called {}", knob.name));
        assert!(told.value().is_some_and(|value| value.parse::<f32>().is_ok()) && (0.0..=100.0).contains(&told.accesskit_node().numeric_value().unwrap()));

        // A menu entry is a menu item, and choosing it runs its command.
        rig.h.get_by_role_and_label(Role::Button, "Options").click_accesskit();
        rig.frames(4);
        rig.h.get_by(|node| node.role() == Role::MenuItem && node.label().is_some_and(|label| label.starts_with("General settings"))).click_accesskit();
        rig.frames(4);
        assert_eq!(rig.app().session.view.settings, Some(prefs::Tab::General));

        // The settings: a tab that says it is the one shown, switches that say how they stand, a button to close.
        assert!(rig.h.get_by_role_and_label(Role::Button, "General").accesskit_node().toggled() == Some(Toggled::True));
        assert_eq!(toggled(&rig, Role::Switch, "High contrast"), Some(Toggled::False));
        click(&mut rig, Role::Switch, "High contrast");
        assert!(toggled(&rig, Role::Switch, "High contrast") == Some(Toggled::True) && t::high_contrast() && t::TEXT() == egui::Color32::WHITE);
        click(&mut rig, Role::Switch, "Reduce motion");
        assert!(!t::eases() && rig.h.ctx.global_style().animation_time == 0.0);
        rig.run("options.set", json!({"high_contrast": false, "reduce_motion": false}));
        assert!(!t::high_contrast() && t::eases());
        click(&mut rig, Role::Button, "Close");
        assert_eq!(rig.app().session.view.settings, None);

        // A question's buttons are named by their words alone, and answer when pressed.
        rig.h.state_mut().invoke("file.new");
        rig.frames(3);
        for answer in ["Save", "Don't save"] {
            rig.h.get_by_role_and_label(Role::Button, answer);
        }
        click(&mut rig, Role::Button, "Cancel");
        assert!(rig.app().confirm.is_none() && rig.app().session.dirty);

        // The editors are drawings: each says what is on it, and tells of what is in sight as items of a list.
        rig.run("view.pianoRoll", json!({"open": true}));
        rig.h.get_by_label("Piano roll, 1 notes of Kick in Pattern 1, 0 selected");
        rig.h.get_by_role_and_label(Role::ListItem, "C5, bar 1 step 5, 1 steps");
        rig.run("playlist.addClip", json!({"track": 1, "start": 0}));
        rig.h.state_mut().dock.top_tab = crate::Panel::Playlist;
        rig.frames(3);
        rig.h.get_by_label_contains("Playlist, 1 clips on");
        rig.h.get_by_role_and_label(Role::ListItem, "Pattern 1, track 2, bar 1 step 1, 1 bars");
    }

    /// What a screen reader would send the node with `role` whose name begins with `name`.
    fn request(rig: &Rig, role: Role, name: &str, action: Action, data: Option<ActionData>) -> Event {
        let node = rig.h.get_by(|node| node.role() == role && node.label().is_some_and(|label| label.starts_with(name)));
        let acts = node.accesskit_node().data().custom_actions().iter().map(|act| act.description.to_string()).collect::<Vec<_>>();
        // (An id no act has is sent as it is.)
        if let Some(act) = data.as_ref().and_then(|data| if let ActionData::CustomAction(id) = data { Act::of(*id) } else { None }) {
            let act = act.label();
            assert!(acts.iter().any(|offered| offered == act), "{name} does not offer {act}: {acts:?}");
        }
        let (target_node, target_tree) = node.accesskit_node().locate();
        Event::AccessKitActionRequest(ActionRequest { action, target_node, target_tree, data })
    }

    /// Sends it, and runs the frames it takes.
    fn ask(rig: &mut Rig, role: Role, name: &str, action: Action, data: Option<ActionData>) {
        let event = request(rig, role, name, action, data);
        rig.h.event(event);
        rig.frames(3);
    }

    /// Sends requests in one frame, as a screen reader that asks quickly does.
    fn together(rig: &mut Rig, events: impl IntoIterator<Item = Event>) {
        rig.h.input_mut().events.extend(events);
        rig.frames(3);
    }

    fn act(rig: &mut Rig, role: Role, name: &str, act: Act) {
        ask(rig, role, name, Action::CustomAction, Some(ActionData::CustomAction(act.id())));
    }

    /// The way every platform's screen reader has: presses the node, then the entry of the edit
    /// menu that opens.
    fn through_menu(rig: &mut Rig, role: Role, name: &str, act: Act) {
        ask(rig, role, name, Action::Click, None);
        rig.frames(4);
        assert_eq!(focused(rig), Act::Delete.label(), "the menu takes the keyboard, on its first entry");
        rig.h.get_by_role_and_label(Role::MenuItem, act.label()).click_accesskit();
        rig.frames(3);
        assert!(rig.h.query_by_role(Role::MenuItem).is_none(), "the menu closes");
    }

    #[test]
    fn a_screen_reader_acts_on_the_notes_clips_and_handles_it_lists() {
        let mut session = Session::default();
        session.view.browser = false;
        // Ten seconds of a tone on an audio clip at bar 2, and a curve of three points.
        let tone = (0..80_000).map(|i| (i as f32 * 0.05).sin() * 0.4).collect();
        session.add_sample("take.wav", loopcraft_dsp::AudioBuffer { sample_rate: 8000, channels: vec![tone] });
        let channel = session.execute("channel.add", &json!({"kind": "sampler", "sample": "take.wav"})).unwrap()["channel"].clone();
        session.execute("playlist.addClip", &json!({"audio": channel, "start": 384, "len": 768})).unwrap();
        session.execute("automation.add", &json!({"target": {"type": "tempo"}, "place": true, "points": [[0, 0.2], [384, 0.8], [768, 0.4]]})).unwrap();
        session.execute("channel.select", &json!({"channel": 0})).unwrap();
        let mut rig = Rig::with(session, 1.0 / 60.0);
        rig.h.state_mut().dock.top_tab = crate::Panel::Playlist;
        rig.frames(3);
        let clip = |rig: &Rig| rig.app().session.project.clips[0].clone();
        // An audio clip goes by its instrument's name.
        let item = "Sampler, track 1".to_string();

        // A clip: focused, the playlist's cursor goes to it; selected by its default action.
        ask(&mut rig, Role::ListItem, &item, Action::Focus, None);
        assert_eq!(rig.app().playlist.cursor, (384, 0));
        assert!(focused(&rig).starts_with("Playlist, "), "{}", focused(&rig));
        ask(&mut rig, Role::ListItem, &item, Action::Click, None);
        assert_eq!(rig.app().playlist.selected, vec![0]);
        press(&mut rig, Modifiers::NONE, Key::Escape);
        // Moved and trimmed a cell (a beat) at a time; the start keeps what the clip plays in place.
        act(&mut rig, Role::ListItem, &item, Act::Later);
        assert_eq!((clip(&rig).start, clip(&rig).len), (480, 768));
        act(&mut rig, Role::ListItem, &item, Act::Earlier);
        act(&mut rig, Role::ListItem, &item, Act::StartLater);
        assert_eq!((clip(&rig).start, clip(&rig).len, clip(&rig).offset), (480, 672, 96));
        act(&mut rig, Role::ListItem, &item, Act::StartEarlier);
        act(&mut rig, Role::ListItem, &item, Act::StartEarlier);
        assert_eq!((clip(&rig).start, clip(&rig).len, clip(&rig).offset), (384, 768, 0), "no earlier than the start of the sample");
        act(&mut rig, Role::ListItem, &item, Act::Longer);
        assert_eq!(clip(&rig).len, 864);
        act(&mut rig, Role::ListItem, &item, Act::Shorter);
        assert_eq!(clip(&rig).len, 768);
        // The same by the edit menu its press opens, as a reader without custom actions does it.
        through_menu(&mut rig, Role::ListItem, &item, Act::StartLater);
        assert_eq!((clip(&rig).start, clip(&rig).len, clip(&rig).offset), (480, 672, 96));
        through_menu(&mut rig, Role::ListItem, &item, Act::StartEarlier);
        assert_eq!((clip(&rig).start, clip(&rig).len, clip(&rig).offset), (384, 768, 0));
        // A clip's menu closes when the project changes under it: switched to a cloned
        // arrangement, whose first clip is an equal one, it is no longer the clip it was opened on.
        let menu_open = |rig: &Rig| rig.h.query_all_by_role(Role::MenuItem).next().is_some();
        ask(&mut rig, Role::ListItem, &item, Action::Click, None);
        rig.frames(4);
        assert!(menu_open(&rig));
        rig.run("arrangement.clone", json!({}));
        rig.frames(4);
        assert!(!menu_open(&rig), "the menu closed with the arrangement switched");
        rig.run("arrangement.remove", json!({}));
        rig.frames(3);
        assert_eq!(rig.app().session.project.clips.len(), 2);
        // Nor does it stay open when a clip before it goes and an equal one takes its place.
        for track in [5, 4, 4] {
            rig.run("playlist.addClip", json!({"audio": channel, "track": track, "start": 0, "len": 384}));
        }
        rig.frames(3);
        let twin = rig.h.query_all_by(|node| node.role() == Role::ListItem && node.label().is_some_and(|label| label.starts_with("Sampler, track 5,"))).next();
        let (target_node, target_tree) = twin.map(|node| node.accesskit_node().locate()).unwrap();
        rig.h.event(Event::AccessKitActionRequest(ActionRequest { action: Action::Click, target_node, target_tree, data: None }));
        rig.frames(6);
        assert!(menu_open(&rig));
        rig.run("playlist.removeClips", json!({"clips": [2]}));
        rig.frames(4);
        assert!(!menu_open(&rig), "the menu closed with the list compacted");
        rig.run("playlist.removeClips", json!({"clips": [2, 3]}));
        rig.frames(3);
        assert_eq!(rig.app().session.project.clips.len(), 2);
        // An id no action has asks nothing, and breaks nothing.
        for id in [i32::MIN, 0, 99] {
            ask(&mut rig, Role::ListItem, &item, Action::CustomAction, Some(ActionData::CustomAction(id)));
            assert_eq!((clip(&rig).start, clip(&rig).len), (384, 768));
        }

        // Its fades and its gain are sliders named by the clip and its place, whose steps are told
        // as they are taken.
        let item = format!("{item}, {}", place(384, 768, 384));
        assert_eq!(item, "Sampler, track 1, bar 2 step 1, 2 bars");
        let fade_in = rig.h.get_by_role_and_label(Role::Slider, &format!("{item}, fade in")).accesskit_node().numeric_value_step();
        assert_eq!(fade_in, Some(12.5), "a beat of a clip of eight");
        ask(&mut rig, Role::Slider, &format!("{item}, fade in"), Action::Increment, None);
        assert_eq!(clip(&rig).audio.fade_in, 96);
        ask(&mut rig, Role::Slider, &format!("{item}, fade out"), Action::SetValue, Some(ActionData::NumericValue(25.0)));
        assert_eq!(clip(&rig).audio.fade_out, 192);
        let gain = format!("{item}, gain");
        let told = rig.h.get_by_role_and_label(Role::Slider, &gain);
        assert_eq!((told.value().as_deref(), told.accesskit_node().numeric_value_step()), (Some("+0.0 dB"), Some(f64::from(50.0_f32 / 72.0))));
        ask(&mut rig, Role::Slider, &gain, Action::Decrement, None);
        assert_eq!(clip(&rig).audio.gain, -0.5);
        assert_eq!(rig.h.get_by_role_and_label(Role::Slider, &gain).value().as_deref(), Some("-0.5 dB"));
        // Delete on the focused gain sets it to 0 dB, and with the clip selected and the pointer
        // over the playlist it deletes nothing, even with a screen reader's step asked of another
        // slider in the same frame.
        ask(&mut rig, Role::Slider, &gain, Action::Focus, None);
        assert_eq!(focused(&rig), gain);
        rig.h.state_mut().playlist.selected = vec![0];
        let over = rig.rect("playlist.grid").center();
        rig.h.event(Event::PointerMoved(over));
        rig.frames(2);
        let key = |pressed| Event::Key { key: Key::Delete, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
        // (Pressed and let go.)
        let arrow = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        let step = request(&rig, Role::Slider, &format!("{item}, fade in"), Action::Increment, None);
        together(&mut rig, [key(true), step, key(false)]);
        assert_eq!((rig.app().session.project.clips.len(), clip(&rig).audio.gain, clip(&rig).audio.fade_in), (2, 0.0, 192));
        press(&mut rig, Modifiers::NONE, Key::Escape);

        let item = "Sampler, track 1".to_string();

        // A point of a curve: its level set and stepped, moved a cell, and deleted.
        let point = |rig: &Rig, j: usize| rig.app().session.project.automation[0].points[j];
        let curve = rig.app().session.project.automation[0].name.clone();
        let (second, last) = (format!("{curve}, point 2 of 3"), format!("{curve}, point 3 of 3"));
        assert_eq!(rig.h.get_by(|node| node.label().is_some_and(|label| label.starts_with(&second))).value().as_deref(), Some("80%"));
        ask(&mut rig, Role::Slider, &second, Action::SetValue, Some(ActionData::NumericValue(50.0)));
        assert!((point(&rig, 1).value - 0.5).abs() < 1e-6);
        ask(&mut rig, Role::Slider, &second, Action::Increment, None);
        assert!((point(&rig, 1).value - 0.51).abs() < 1e-6);
        // Two steps asked in one frame are two steps.
        let twice = [0, 1].map(|_| request(&rig, Role::Slider, &second, Action::Increment, None));
        together(&mut rig, twice);
        assert!((point(&rig, 1).value - 0.53).abs() < 1e-6, "{}", point(&rig, 1).value);
        // The last point sits on the clip's right edge, and is told and set all the same.
        assert_eq!(clip(&rig).len, 768);
        ask(&mut rig, Role::Slider, &last, Action::SetValue, Some(ActionData::NumericValue(30.0)));
        assert!((point(&rig, 2).value - 0.3).abs() < 1e-6);
        // Moved no later than the clip's right edge, it stays in sight and can still be acted on.
        act(&mut rig, Role::Slider, &last, Act::Later);
        assert_eq!(point(&rig, 2).tick, 768);
        ask(&mut rig, Role::Slider, &last, Action::SetValue, Some(ActionData::NumericValue(40.0)));
        assert!((point(&rig, 2).value - 0.4).abs() < 1e-6);
        act(&mut rig, Role::Slider, &second, Act::Later);
        assert_eq!(point(&rig, 1).tick, 480);
        // In a playlist zoomed in so far that a step takes the point past the grid's right edge,
        // the playlist scrolls with it: it is still told, and can be moved back.
        let (zoom, scroll) = (rig.app().playlist.px_per_tick, rig.app().playlist.scroll);
        let curve_at = rig.app().session.project.clips.get(1).map_or(0, |c| c.start.saturating_sub(c.offset));
        let width = rig.rect("playlist.grid").width();
        rig.h.state_mut().playlist.px_per_tick = width / 200.0;
        rig.h.state_mut().playlist.scroll = curve_at as f32 + 480.0 - 190.0;
        rig.frames(3);
        act(&mut rig, Role::Slider, &second, Act::Later);
        assert_eq!(point(&rig, 1).tick, 576);
        act(&mut rig, Role::Slider, &second, Act::Earlier);
        assert_eq!(point(&rig, 1).tick, 480);
        let told = |rig: &Rig, name: &str| rig.h.query_all_by(|node| node.label().is_some_and(|label| label.starts_with(name))).next().is_some();
        // Where a neighbour stops it short of the step, the playlist scrolls to where it stopped.
        rig.run("automation.point", json!({"automation": 0, "tick": 490, "value": 0.5}));
        rig.h.state_mut().playlist.px_per_tick = width / 100.0;
        rig.h.state_mut().playlist.scroll = curve_at as f32 + 480.0 - 90.0;
        rig.frames(3);
        let crowded = format!("{curve}, point 2 of 4");
        act(&mut rig, Role::Slider, &crowded, Act::Later);
        let stopped = point(&rig, 1).tick;
        assert!(stopped > 480 && stopped <= 490 && told(&rig, &crowded), "{stopped}");
        let level = point(&rig, 1).value;
        rig.run("automation.removePoint", json!({"automation": 0, "index": 2}));
        rig.run("automation.point", json!({"automation": 0, "index": 1, "tick": 480, "value": level}));
        // A clip trimmed from its start and moved to the song's start draws its curve from before
        // the song: the playlist scrolls to where the point is drawn, not to its tick in the curve.
        let whole = rig.app().session.project.clips[1].clone();
        rig.run("playlist.setClip", json!({"clip": 1, "start": 0, "offset": 384, "len": 384}));
        rig.h.state_mut().playlist.scroll = 6.0;
        rig.frames(3);
        assert!(told(&rig, &second));
        act(&mut rig, Role::Slider, &second, Act::Later);
        assert!(point(&rig, 1).tick == 576 && told(&rig, &second));
        act(&mut rig, Role::Slider, &second, Act::Earlier);
        assert_eq!(point(&rig, 1).tick, 480);
        rig.run("playlist.setClip", json!({"clip": 1, "start": whole.start, "offset": whole.offset, "len": whole.len}));
        // While the song plays with the playhead followed, the page is the playhead's: a point a
        // step takes out of it is told again once the page comes to it.
        let kept = (rig.app().session.song_mode, rig.app().session.record.auto_scroll);
        rig.h.state_mut().playlist.scroll = curve_at as f32 + 480.0 - 90.0;
        rig.h.state_mut().session.record.auto_scroll = true;
        rig.run("transport.mode", json!({"mode": "song"}));
        rig.run("transport.seek", json!({"tick": curve_at + 400}));
        rig.run("transport.play", json!({}));
        rig.frames(3);
        assert!(rig.app().transport.playing && rig.app().session.song_mode);
        act(&mut rig, Role::Slider, &second, Act::Later);
        assert_eq!(point(&rig, 1).tick, 576);
        let (page, playhead) = (rig.app().playlist.scroll, rig.app().transport.tick as f32);
        assert!(page <= playhead && playhead < page + 100.0, "the playhead's page: {page}, {playhead}");
        rig.run("transport.stop", json!({}));
        rig.run("transport.mode", json!({"mode": if kept.0 { "song" } else { "pattern" }}));
        rig.h.state_mut().session.record.auto_scroll = kept.1;
        rig.h.state_mut().playlist.scroll = curve_at as f32 + 576.0 - 50.0;
        rig.frames(3);
        act(&mut rig, Role::Slider, &second, Act::Earlier);
        assert_eq!(point(&rig, 1).tick, 480);
        (rig.h.state_mut().playlist.px_per_tick, rig.h.state_mut().playlist.scroll) = (zoom, scroll);
        rig.frames(3);
        through_menu(&mut rig, Role::Slider, &second, Act::Delete);
        assert_eq!(rig.app().session.project.automation[0].points.len(), 2);
        // A point the pointer adds before another in the frame a screen reader deletes that one
        // takes nothing with it: the point asked of goes, the one added stays.
        let ticks = |rig: &Rig| rig.app().session.project.automation[0].points.iter().map(|p| p.tick).collect::<Vec<_>>();
        assert_eq!(ticks(&rig), [0, 768]);
        let middle = rig.rect("playlist.clip1").center();
        let gone = request(&rig, Role::Slider, &format!("{curve}, point 2 of 2"), Action::CustomAction, Some(ActionData::CustomAction(Act::Delete.id())));
        let button = |pressed| Event::PointerButton { pos: middle, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        together(&mut rig, [Event::PointerMoved(middle), gone, button(true), button(false)]);
        rig.h.event(Event::PointerGone);
        rig.frames(10);
        let now = ticks(&rig);
        assert!(now.len() == 2 && now[0] == 0 && now[1] > 0 && now[1] < 768, "{now:?}");
        rig.run("automation.removePoint", json!({"automation": 0, "index": 1}));
        rig.run("automation.point", json!({"automation": 0, "tick": 768, "value": 0.3}));
        rig.frames(3);
        assert_eq!(ticks(&rig), [0, 768]);
        // A click adds a point, a screen reader deletes the one before it, and a second click
        // (which takes back what the first added) takes the added point, not the one after it.
        let click = |rig: &mut Rig| together(rig, [Event::PointerMoved(middle), button(true), button(false)]);
        click(&mut rig);
        let added = ticks(&rig);
        assert!(added.len() == 3 && added[1] > 0 && added[1] < 768, "{added:?}");
        ask(&mut rig, Role::Slider, &format!("{curve}, point 1 of 3"), Action::CustomAction, Some(ActionData::CustomAction(Act::Delete.id())));
        assert_eq!(ticks(&rig), added[1..]);
        click(&mut rig);
        rig.h.event(Event::PointerGone);
        rig.frames(3);
        assert_eq!(ticks(&rig), [768], "the second click took back the point the first added");
        rig.run("automation.point", json!({"automation": 0, "tick": 0, "value": 0.2}));
        rig.h.state_mut().dock.top_tab = crate::Panel::Playlist;
        rig.frames(3);
        assert_eq!(ticks(&rig), [0, 768]);

        // The clip goes.
        act(&mut rig, Role::ListItem, &item, Act::Delete);
        let clips = &rig.app().session.project.clips;
        assert!(clips.len() == 1 && matches!(clips[0].source, loopcraft_project::ClipSource::Automation { .. }));

        // A clip deleted and another's gain stepped in one frame, the one by the grid's Delete key
        // or by a screen reader, the other by a screen reader: the step reaches the clip it was
        // asked of, not the one that takes its place; two steps of one gain are two steps.
        for track in [2, 3, 4] {
            rig.run("playlist.addClip", json!({"audio": channel, "track": track, "start": 384, "len": 768}));
        }
        rig.frames(3);
        let gains = |rig: &Rig| rig.app().session.project.clips.iter().skip(1).map(|c| (c.track, c.audio.gain)).collect::<Vec<_>>();
        let gain_of = |track: usize| format!("Sampler, track {track}, {}, gain", place(384, 768, 384));
        ask(&mut rig, Role::ListItem, "Sampler, track 3", Action::Focus, None);
        rig.h.state_mut().playlist.selected = vec![1];
        let step = request(&rig, Role::Slider, &gain_of(4), Action::Increment, None);
        together(&mut rig, [key(true), step, key(false)]);
        assert_eq!(gains(&rig), [(3, 0.5), (4, 0.0)], "the grid's Delete took the first");
        press(&mut rig, Modifiers::NONE, Key::Escape);
        let gone = request(&rig, Role::ListItem, "Sampler, track 4", Action::CustomAction, Some(ActionData::CustomAction(Act::Delete.id())));
        let step = request(&rig, Role::Slider, &gain_of(5), Action::Increment, None);
        together(&mut rig, [gone, step]);
        assert_eq!(gains(&rig), [(4, 0.5)]);
        let twice = [0, 1].map(|_| request(&rig, Role::Slider, &gain_of(5), Action::Increment, None));
        together(&mut rig, twice);
        assert_eq!(gains(&rig), [(4, 1.5)]);
        rig.run("playlist.removeClips", json!({"clips": [1]}));

        // The same with copies that are equal in every way: the grid's Delete takes the selected
        // one while a step goes to the other; a screen reader deletes one while stepping another
        // twice. Each request reaches the copy it was sent to, never one that looks the same.
        let copies = |rig: &Rig, n: usize| {
            let mut out = Vec::new();
            for node in rig.h.query_all_by(|node| node.role() == Role::Slider && node.label().is_some_and(|label| label == gain_of(7))) {
                out.push(node.accesskit_node().locate());
            }
            assert_eq!(out.len(), n);
            out
        };
        let sent = |(target_node, target_tree), action, data| Event::AccessKitActionRequest(ActionRequest { action, target_node, target_tree, data });
        for _ in 0..2 {
            rig.run("playlist.addClip", json!({"audio": channel, "track": 6, "start": 384, "len": 768}));
        }
        rig.frames(3);
        assert_eq!(rig.app().session.project.clips[1], rig.app().session.project.clips[2]);
        let item_of = |rig: &Rig| {
            let node =
                rig.h.query_all_by(|node| node.role() == Role::ListItem && node.label().is_some_and(|label| label.starts_with("Sampler, track 7"))).next();
            node.map(|node| node.accesskit_node().locate()).unwrap()
        };
        rig.h.event(sent(item_of(&rig), Action::Focus, None));
        rig.frames(3);
        rig.h.state_mut().playlist.selected = vec![1];
        let step = sent(copies(&rig, 2)[1], Action::Increment, None);
        together(&mut rig, [key(true), step, key(false)]);
        assert_eq!(gains(&rig), [(6, 0.5)], "the step reached the copy that stays");
        press(&mut rig, Modifiers::NONE, Key::Escape);
        rig.run("playlist.removeClips", json!({"clips": [1]}));
        for _ in 0..3 {
            rig.run("playlist.addClip", json!({"audio": channel, "track": 6, "start": 384, "len": 768}));
        }
        rig.frames(3);
        let [_, _, third] = <[_; 3]>::try_from(copies(&rig, 3)).unwrap();
        let gone = sent(item_of(&rig), Action::CustomAction, Some(ActionData::CustomAction(Act::Delete.id())));
        together(&mut rig, [gone, sent(third, Action::Increment, None), sent(third, Action::Increment, None)]);
        assert_eq!(gains(&rig), [(6, 0.0), (6, 1.0)], "two steps of the third, the first gone");
        rig.run("playlist.removeClips", json!({"clips": [1, 2]}));
        rig.run("playlist.addClip", json!({"audio": channel, "track": 4, "start": 384, "len": 768}));

        // Clips deleted in one frame in any order leave the selected clip between them selected.
        for track in [5, 6] {
            rig.run("playlist.addClip", json!({"audio": channel, "track": track, "start": 384, "len": 768}));
        }
        rig.frames(3);
        rig.h.state_mut().playlist.selected = vec![2];
        let tracks = |rig: &Rig| rig.app().session.project.clips.iter().skip(1).map(|c| c.track).collect::<Vec<_>>();
        let delete = |rig: &Rig, name: &str| request(rig, Role::ListItem, name, Action::CustomAction, Some(ActionData::CustomAction(Act::Delete.id())));
        let both = [delete(&rig, "Sampler, track 7"), delete(&rig, "Sampler, track 5")];
        together(&mut rig, both);
        assert_eq!((tracks(&rig), rig.app().playlist.selected.clone()), (vec![5], vec![1]));
        press(&mut rig, Modifiers::NONE, Key::Escape);

        // A gain handle held while a screen reader deletes a clip before its own lets go, whether
        // it was already dragged or only pressed: the clip that takes its place is never dragged.
        let hold = |pressed, pos| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        for dragged in [true, false] {
            rig.run("playlist.removeClips", json!({"clips": (1..rig.app().session.project.clips.len()).collect::<Vec<_>>()}));
            for track in [5, 2, 3] {
                rig.run("playlist.addClip", json!({"audio": channel, "track": track, "start": 384, "len": 768}));
            }
            rig.frames(3);
            assert_eq!(tracks(&rig), [5, 2, 3]);
            let at = rig.rect("playlist.clip2.gain").center();
            together(&mut rig, [Event::PointerMoved(at), hold(true, at)]);
            if dragged {
                rig.h.event(Event::PointerMoved(at - egui::vec2(0.0, 8.0)));
                rig.frames(3);
            }
            let gone = delete(&rig, "Sampler, track 6");
            rig.h.event(gone);
            rig.frames(3);
            assert_eq!(tracks(&rig), [2, 3]);
            let to = at - egui::vec2(0.0, 40.0);
            rig.h.event(Event::PointerMoved(to));
            rig.frames(3);
            rig.h.event(hold(false, to));
            rig.h.event(Event::PointerGone);
            rig.frames(3);
            assert_eq!(rig.app().session.project.clips[2].audio.gain, 0.0, "the clip that took the held one's place is untouched (dragged first: {dragged})");
        }

        // A double-click on a gain handle let go in the frame a screen reader deletes a clip
        // before its own does nothing to the clip that takes its place.
        rig.run("playlist.addClip", json!({"audio": channel, "track": 6, "start": 384, "len": 768}));
        rig.run("playlist.clipProps", json!({"clip": 3, "gain": 2.0}));
        rig.frames(3);
        assert_eq!(tracks(&rig), [2, 3, 6]);
        let at = rig.rect("playlist.clip2.gain").center();
        together(&mut rig, [Event::PointerMoved(at), hold(true, at), hold(false, at)]);
        together(&mut rig, [hold(true, at)]);
        let gone = delete(&rig, "Sampler, track 3");
        together(&mut rig, [hold(false, at), gone]);
        rig.h.event(Event::PointerGone);
        rig.frames(3);
        assert_eq!(tracks(&rig), [3, 6]);
        assert_eq!(rig.app().session.project.clips[2].audio.gain, 2.0, "the clip that took the clicked one's place keeps its gain");
        rig.run("playlist.removeClips", json!({"clips": [1, 2]}));
        for track in [2, 3] {
            rig.run("playlist.addClip", json!({"audio": channel, "track": track, "start": 384, "len": 768}));
        }
        rig.frames(3);

        // Requests a screen reader sent to a clip and to its fade and gain, held back until the
        // clip has gone and the list is drawn again, reach nothing: not the clip that has taken its
        // place.
        let fade_of = |track: usize| format!("Sampler, track {track}, {}, fade in", place(384, 768, 384));
        let saved = [
            delete(&rig, "Sampler, track 3"),
            request(&rig, Role::Slider, &gain_of(3), Action::Increment, None),
            request(&rig, Role::Slider, &fade_of(3), Action::SetValue, Some(ActionData::NumericValue(50.0))),
        ];
        rig.run("playlist.removeClips", json!({"clips": [1]}));
        rig.frames(3);
        together(&mut rig, saved);
        assert_eq!(tracks(&rig), [3]);
        let survivor = rig.app().session.project.clips[1].audio;
        assert_eq!((survivor.gain, survivor.fade_in), (0.0, 0));
        // So does one held back while a clip is consolidated: it goes, and the clip it plays comes
        // at the end of the list, which is as long as before.
        rig.run("playlist.addClip", json!({"audio": channel, "track": 4, "start": 384, "len": 768}));
        rig.frames(3);
        let saved = delete(&rig, "Sampler, track 4");
        rig.run("playlist.consolidate", json!({"clips": [1]}));
        rig.frames(3);
        let before = rig.app().session.project.clips.clone();
        assert_eq!((before.len(), before[1].track), (3, 4), "{before:?}");
        rig.h.event(saved);
        rig.frames(3);
        assert_eq!(rig.app().session.project.clips, before);
        rig.run("playlist.removeClips", json!({"clips": [1, 2]}));
        // (Consolidating selected the channel of what it made.)
        rig.run("channel.select", json!({"channel": 0}));
        rig.run("playlist.addClip", json!({"audio": channel, "track": 4, "start": 384, "len": 768}));
        // So do ones held back while the arrangement they were sent in is deleted, and a copy of it
        // with the very same clips takes its place.
        rig.run("arrangement.clone", json!({}));
        rig.run("arrangement.select", json!({"arrangement": 0}));
        rig.frames(3);
        let saved = [delete(&rig, "Sampler, track 5"), request(&rig, Role::Slider, &gain_of(5), Action::Increment, None)];
        rig.run("arrangement.remove", json!({}));
        rig.frames(3);
        let before = rig.app().session.project.clips.clone();
        assert_eq!((rig.app().session.project.arrangements.len(), before.len()), (1, 2));
        together(&mut rig, saved);
        assert_eq!(rig.app().session.project.clips, before, "the copy's clips are untouched");

        // A grouped clip moves with its group, which keeps its spacing.
        rig.run("playlist.addClip", json!({"audio": channel, "track": 1, "start": 0, "len": 384}));
        rig.run("playlist.group", json!({"clips": [1, 2]}));
        rig.frames(3);
        let starts = |rig: &Rig| rig.app().session.project.clips.iter().skip(1).map(|c| c.start).collect::<Vec<_>>();
        act(&mut rig, Role::ListItem, "Sampler, track 5", Act::Later);
        assert_eq!(starts(&rig), [480, 96]);
        act(&mut rig, Role::ListItem, "Sampler, track 5", Act::Earlier);
        act(&mut rig, Role::ListItem, "Sampler, track 5", Act::Earlier);
        assert_eq!(starts(&rig), [384, 0], "no earlier than the start of the song for the first");
        // A screen reader deletes a selected grouped clip, and its group goes with it, while the
        // grid's Delete key is pressed in the same frame with the cursor on another clip: the
        // selection is gone, so the key takes nothing, and the clip after the group stays.
        rig.run("playlist.addClip", json!({"audio": channel, "track": 6, "start": 0, "len": 384}));
        rig.frames(3);
        ask(&mut rig, Role::ListItem, "Sampler, track 7", Action::Focus, None);
        rig.h.state_mut().playlist.selected = vec![1, 2];
        let gone = request(&rig, Role::ListItem, "Sampler, track 5", Action::CustomAction, Some(ActionData::CustomAction(Act::Delete.id())));
        together(&mut rig, [arrow(Key::ArrowUp), arrow(Key::ArrowDown), key(true), gone, key(false), key(true), key(false)]);
        let tracks = rig.app().session.project.clips.iter().skip(1).map(|c| c.track).collect::<Vec<_>>();
        assert_eq!((tracks, rig.app().playlist.selected.clone()), (vec![6], vec![]));
        press(&mut rig, Modifiers::NONE, Key::Escape);
        rig.run("playlist.removeClips", json!({"clips": [1]}));

        // A note: focused, selected, moved, lengthened, its start moved with its end kept, its
        // velocity set from its stem, deleted.
        rig.run("note.add", json!({"channel": 0, "start": 96, "key": 60, "len": 24, "vel": 0.8}));
        rig.run("view.pianoRoll", json!({"open": true}));
        rig.frames(3);
        let notes = |rig: &Rig| {
            let project = &rig.app().session.project;
            project.patterns[0].notes.get(&project.channels[0].id).cloned().unwrap_or_default()
        };
        let note = |rig: &Rig| notes(rig).first().cloned();
        ask(&mut rig, Role::ListItem, "C5, bar 1", Action::Focus, None);
        assert_eq!(rig.app().piano.cursor, (96, 60));
        assert!(focused(&rig).starts_with("Piano roll, "), "{}", focused(&rig));
        ask(&mut rig, Role::ListItem, "C5, bar 1", Action::Click, None);
        assert_eq!(rig.app().piano.selected, vec![0]);
        press(&mut rig, Modifiers::NONE, Key::Escape);
        // The Edit button beside it opens its menu while it is selected, and again after Escape
        // (where an item's own press only selects it).
        for _ in 0..2 {
            ask(&mut rig, Role::Button, "Edit C5, bar 1", Action::Click, None);
            rig.frames(4);
            assert_eq!(focused(&rig), Act::Delete.label());
            press(&mut rig, Modifiers::NONE, Key::Escape);
            assert!(rig.h.query_by_role(Role::MenuItem).is_none(), "Escape closes it");
        }
        assert_eq!(rig.app().piano.selected, vec![0]);
        act(&mut rig, Role::ListItem, "C5, bar 1", Act::Later);
        act(&mut rig, Role::ListItem, "C5, bar 1", Act::Longer);
        assert_eq!(note(&rig).map(|n| (n.start, n.len)), Some((120, 48)));
        act(&mut rig, Role::ListItem, "C5, bar 1", Act::StartLater);
        assert_eq!(note(&rig).map(|n| (n.start, n.len)), Some((144, 24)), "the end stays");
        act(&mut rig, Role::ListItem, "C5, bar 1", Act::StartLater);
        assert_eq!(note(&rig).map(|n| (n.start, n.len)), Some((144, 24)), "no shorter than a step");
        through_menu(&mut rig, Role::ListItem, "C5, bar 1", Act::StartEarlier);
        assert_eq!(note(&rig).map(|n| (n.start, n.len)), Some((120, 48)), "the end stays");
        act(&mut rig, Role::ListItem, "C5, bar 1", Act::Shorter);
        act(&mut rig, Role::ListItem, "C5, bar 1", Act::Shorter);
        assert_eq!(note(&rig).map(|n| n.len), Some(24), "no shorter than a step");
        let stem = "C5, bar 1 step 6, 1 steps, velocity";
        assert_eq!(rig.h.get_by_role_and_label(Role::Slider, stem).value().as_deref(), Some("80%"));
        ask(&mut rig, Role::Slider, stem, Action::SetValue, Some(ActionData::NumericValue(50.0)));
        assert!(note(&rig).is_some_and(|n| (n.vel - 0.5).abs() < 1e-6));
        act(&mut rig, Role::ListItem, "C5, bar 1", Act::Delete);
        assert_eq!(note(&rig), None);

        // A stem in sight is told when its note is scrolled out of the grid, above or below.
        rig.run("note.add", json!({"channel": 0, "start": 0, "key": 120, "len": 24, "vel": 0.8}));
        rig.frames(3);
        let high = format!("{}, bar 1 step 1", crate::piano::key_name(120));
        assert!(rig.h.query_by(|node| node.role() == Role::ListItem && node.label().is_some_and(|label| label.starts_with(&high))).is_none());
        ask(&mut rig, Role::Slider, &high, Action::SetValue, Some(ActionData::NumericValue(25.0)));
        assert!(note(&rig).is_some_and(|n| (n.vel - 0.25).abs() < 1e-6));
        rig.run("note.remove", json!({"channel": 0, "index": 0}));

        // Requests sent together each reach the note they were sent to: deleting the first two of
        // three leaves the third, and two steps of a stem are two steps.
        for (start, key) in [(0, 60), (96, 62), (192, 64)] {
            rig.run("note.add", json!({"channel": 0, "start": start, "key": key, "len": 24, "vel": 0.5}));
        }
        rig.frames(3);
        let (first, second) = (notes(&rig)[0].clone(), notes(&rig)[1].clone());
        let named = |n: &loopcraft_project::Note| format!("{}, {}", crate::piano::key_name(n.key), place(n.start, n.len, 384));
        let both = [&first, &second].map(|n| request(&rig, Role::ListItem, &named(n), Action::CustomAction, Some(ActionData::CustomAction(Act::Delete.id()))));
        together(&mut rig, both);
        assert_eq!(notes(&rig).iter().map(|n| (n.start, n.key)).collect::<Vec<_>>(), [(192, 64)]);
        let stem = format!("{}, velocity", named(&notes(&rig)[0]));
        let twice = [0, 1].map(|_| request(&rig, Role::Slider, &stem, Action::Increment, None));
        together(&mut rig, twice);
        assert!(note(&rig).is_some_and(|n| (n.vel - 0.52).abs() < 1e-6), "{:?}", note(&rig));

        // The grid's Delete key takes the selected note while a screen reader deletes another and
        // steps the stem of a third, in one frame: of A, B and C, C stays, its velocity stepped.
        rig.run("note.remove", json!({"channel": 0, "index": 0}));
        for (start, key) in [(0, 60), (96, 62), (192, 64)] {
            rig.run("note.add", json!({"channel": 0, "start": start, "key": key, "len": 24, "vel": 0.5}));
        }
        rig.frames(3);
        let all = notes(&rig);
        ask(&mut rig, Role::ListItem, &named(&all[0]), Action::Focus, None);
        rig.h.state_mut().piano.selected = vec![0];
        let gone = request(&rig, Role::ListItem, &named(&all[1]), Action::CustomAction, Some(ActionData::CustomAction(Act::Delete.id())));
        let step = request(&rig, Role::Slider, &format!("{}, velocity", named(&all[2])), Action::Increment, None);
        together(&mut rig, [key(true), gone, step, key(false)]);
        let left = notes(&rig);
        assert_eq!(left.iter().map(|n| (n.start, n.key)).collect::<Vec<_>>(), [(192, 64)]);
        assert!((left[0].vel - 0.51).abs() < 1e-6, "{:?}", left[0]);

        // The other way about: A selected, the cursor on B, and the Delete key pressed in the frame
        // a screen reader deletes A. The key's target was A, which is gone; B stays.
        rig.run("note.remove", json!({"channel": 0, "index": 0}));
        for (start, key) in [(0, 60), (96, 62), (192, 64)] {
            rig.run("note.add", json!({"channel": 0, "start": start, "key": key, "len": 24, "vel": 0.5}));
        }
        rig.frames(3);
        let all = notes(&rig);
        ask(&mut rig, Role::ListItem, &named(&all[1]), Action::Focus, None);
        rig.h.state_mut().piano.selected = vec![0];
        let gone = request(&rig, Role::ListItem, &named(&all[0]), Action::CustomAction, Some(ActionData::CustomAction(Act::Delete.id())));
        together(&mut rig, [arrow(Key::ArrowUp), arrow(Key::ArrowDown), key(true), gone, key(false), key(true), key(false)]);
        assert_eq!(notes(&rig).iter().map(|n| (n.start, n.key)).collect::<Vec<_>>(), [(96, 62), (192, 64)]);
        assert!(rig.app().piano.selected.is_empty());
        press(&mut rig, Modifiers::NONE, Key::Escape);

        // A note held by the pointer while a screen reader deletes one before it is still the one
        // the drag moves; the note that takes its old place stays.
        rig.run("note.add", json!({"channel": 0, "start": 0, "key": 60, "len": 24, "vel": 0.5}));
        rig.frames(3);
        let held = rig.rect("piano.note1");
        assert_eq!(notes(&rig).iter().map(|n| (n.start, n.key)).collect::<Vec<_>>(), [(96, 62), (192, 64), (0, 60)]);
        let at = held.center();
        let to = at + egui::vec2(held.width() * 2.0, 0.0);
        let hold = |pressed, pos| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        together(&mut rig, [Event::PointerMoved(at), hold(true, at)]);
        rig.h.event(Event::PointerMoved(at + egui::vec2(4.0, 0.0)));
        rig.h.event(Event::PointerMoved(at + egui::vec2(8.0, 0.0)));
        rig.frames(3);
        assert_eq!(notes(&rig)[1].start, 192, "held, not yet moved");
        let gone = request(&rig, Role::ListItem, &named(&notes(&rig)[0]), Action::CustomAction, Some(ActionData::CustomAction(Act::Delete.id())));
        rig.h.event(gone);
        rig.frames(3);
        rig.h.event(Event::PointerMoved(to));
        rig.frames(3);
        rig.h.event(hold(false, to));
        rig.h.event(Event::PointerGone);
        rig.frames(3);
        let now = notes(&rig).iter().map(|n| (n.start, n.key)).collect::<Vec<_>>();
        assert!(now.len() == 2 && now[0].0 > 192 && now[0].1 == 64 && now[1] == (0, 60), "{now:?}");
        rig.run("note.remove", json!({"channel": 0, "index": 1}));

        // A stem's slider is the lane's: a request sent to the velocity's after the lane shows pan
        // changes neither.
        rig.frames(3);
        let stem = format!("{}, velocity", named(&notes(&rig)[0]));
        let set = request(&rig, Role::Slider, &stem, Action::SetValue, Some(ActionData::NumericValue(90.0)));
        rig.h.state_mut().piano.lane = crate::piano::Lane::Pan;
        rig.h.event(set);
        rig.frames(3);
        assert!(note(&rig).is_some_and(|n| (n.vel - 0.5).abs() < 1e-6 && n.pan == 0.0), "{:?}", note(&rig));
        rig.h.state_mut().piano.lane = crate::piano::Lane::Velocity;
        rig.frames(3);

        // A note's menu, opened in the frame a note before it goes, closes: it never acts on the
        // note that takes its place in the list.
        for (start, key) in [(0, 60), (96, 62)] {
            rig.run("note.add", json!({"channel": 0, "start": start, "key": key, "len": 24, "vel": 0.5}));
        }
        rig.frames(3);
        let (first, second) = (notes(&rig)[0].clone(), notes(&rig)[1].clone());
        let open = request(&rig, Role::ListItem, &named(&second), Action::Click, None);
        let gone = request(&rig, Role::ListItem, &named(&first), Action::CustomAction, Some(ActionData::CustomAction(Act::Delete.id())));
        together(&mut rig, [open, gone]);
        rig.frames(4);
        assert!(rig.h.query_by_role(Role::MenuItem).is_none(), "the menu closed");
        assert_eq!(notes(&rig).iter().map(|n| (n.start, n.key)).collect::<Vec<_>>(), [(0, 60), (96, 62)]);

        // Requests sent to a note and its stem, held back until the note has gone and the roll is
        // drawn again, reach nothing: not the note that has taken its place.
        let first = named(&notes(&rig)[0]);
        let saved = [
            request(&rig, Role::ListItem, &first, Action::CustomAction, Some(ActionData::CustomAction(Act::Delete.id()))),
            request(&rig, Role::Slider, &format!("{first}, velocity"), Action::SetValue, Some(ActionData::NumericValue(90.0))),
        ];
        rig.run("note.remove", json!({"channel": 0, "index": 0}));
        rig.frames(3);
        together(&mut rig, saved);
        let left = notes(&rig);
        assert_eq!(left.iter().map(|n| (n.start, n.key)).collect::<Vec<_>>(), [(96, 62)]);
        assert!((left[0].vel - 0.5).abs() < 1e-6, "{:?}", left[0]);

        // Requests held back while another project is opened in this one's place reach nothing in
        // it, even when it is a copy of the very same file opened into a session with nothing to
        // undo (which leaves the project and its revision as they were): neither in the first frame
        // after it opens nor once it is drawn.
        let dir = std::env::temp_dir().join(format!("loopcraft-screen-reader-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let [first, copy] = ["first", "copy"].map(|name| dir.join(format!("{name}.loopcraft")).to_string_lossy().to_string());
        rig.run("playlist.addClip", json!({"audio": channel, "track": 4, "start": 384, "len": 768}));
        rig.run("file.save", json!({"path": first}));
        std::fs::copy(&first, &copy).unwrap();
        rig.run("file.open", json!({"path": first}));
        rig.frames(3);
        assert!(!rig.app().session.dirty && !rig.app().session.can_undo());
        let opens = [(true, &copy), (false, &first)];
        for (at_once, path) in opens {
            let saved = request(&rig, Role::ListItem, &named(&notes(&rig)[0]), Action::CustomAction, Some(ActionData::CustomAction(Act::Delete.id())));
            let revision = rig.app().session.revision;
            // (Opened between two frames, as a menu's command is: the next frame is the first after it.)
            rig.h.state_mut().session.execute("file.open", &json!({"path": path})).unwrap();
            assert_eq!(rig.app().session.revision, revision, "the same project, as far as the revision goes");
            if !at_once {
                rig.frames(3);
            }
            let were = notes(&rig);
            assert_eq!(were.len(), 1);
            together(&mut rig, [saved]);
            assert_eq!(notes(&rig), were, "the note of the project opened stays (at once: {at_once})");
        }
        rig.run("view.pianoRoll", json!({"open": false}));
        rig.h.state_mut().dock.top_tab = crate::Panel::Playlist;
        rig.frames(3);
        for (at_once, path) in opens {
            let saved = [delete(&rig, "Sampler, track 5"), request(&rig, Role::Slider, &gain_of(5), Action::Increment, None)];
            rig.h.state_mut().session.execute("file.open", &json!({"path": path})).unwrap();
            if !at_once {
                rig.frames(3);
            }
            let before = rig.app().session.project.clips.clone();
            assert_eq!(before.len(), 2);
            together(&mut rig, saved);
            assert_eq!(rig.app().session.project.clips, before, "the clips of the project opened stay (at once: {at_once})");
        }
        let _ = std::fs::remove_dir_all(&dir);

        // Of two clips alike, the first deleted and put back by undo: a request held back for the
        // one that took its place (and then went back to its own) reaches neither.
        for _ in 0..2 {
            rig.run("playlist.addClip", json!({"audio": channel, "track": 6, "start": 384, "len": 768}));
        }
        rig.run("playlist.removeClips", json!({"clips": [2]}));
        rig.frames(3);
        let saved = request(&rig, Role::Slider, &gain_of(7), Action::Increment, None);
        rig.run("edit.undo", json!({}));
        rig.frames(3);
        let alike = rig.app().session.project.clips.clone();
        assert!(alike.len() == 4 && alike[2] == alike[3], "{alike:?}");
        rig.h.event(saved);
        rig.frames(3);
        assert_eq!(rig.app().session.project.clips, alike, "neither clip's gain moved");
    }

    #[test]
    fn things_keep_their_places_only_while_the_list_is_as_it_was() {
        let was = [1, 2, 2, 3];
        assert!(same_places(&was, &was));
        assert!(!same_places(&[2, 3], &[2, 2, 3]), "the first of two alike put back before the other");
        assert!(!same_places(&was, &[1, 2, 2, 3, 2]), "one more at the end: maybe another put back before");
        assert!(!same_places(&was, &[1, 5, 2, 3]), "changed some other way: maybe one gone and one come");
        assert!(!same_places(&was, &[2, 2, 3, 9]), "the first gone, another at the end");
        assert!(!same_places(&was, &[2, 2, 3]), "one gone");
        assert!(!same_places(&was, &[1, 2, 3, 2]), "two traded places");
        assert!(!same_places(&was, &[0, 1, 2, 2, 3]), "one put before them");
    }

    #[test]
    fn the_keyboard_walks_the_controls_turns_sliders_and_opens_menus_and_is_never_trapped() {
        let mut rig = rig();
        let none = Modifiers::NONE;
        // Tab from nowhere lands on the first thing read: the key of the project panel that opens the toolbar.
        press(&mut rig, none, Key::Tab);
        assert_eq!(focused(&rig), "Project settings");

        // Space presses the focused control once: the shortcut that is a bare Space does not run as well.
        focus(&mut rig, Role::Button, "Play");
        press(&mut rig, none, Key::Space);
        assert!(rig.app().transport.playing);
        press(&mut rig, none, Key::Tab);
        assert_eq!(focused(&rig), "Stop");
        press(&mut rig, none, Key::Enter);
        assert!(!rig.app().transport.playing);
        // The typing keyboard plays on while a control has the keys (a letter is never a control's).
        rig.h.key_down(Key::Z);
        rig.frames(3);
        assert!(!rig.app().held.is_empty());
        rig.h.key_up(Key::Z);
        press(&mut rig, none, Key::Escape);
        assert_eq!(focused(&rig), "");
        rig.h.key_down(Key::Z);
        rig.frames(3);
        assert_eq!(rig.app().held.len(), 1);
        rig.h.key_up(Key::Z);
        rig.frames(3);
        // Tab goes back to where the keyboard was; a function key is a shortcut all along.
        press(&mut rig, none, Key::Tab);
        assert_eq!(focused(&rig), "Stop");
        press(&mut rig, none, Key::F6);
        assert!(!rig.app().session.view.channel_rack);
        press(&mut rig, none, Key::F6);
        assert!(rig.app().session.view.channel_rack && focused(&rig) == "Stop");

        // On a slider the arrows turn it and stay on it: a hundredth of the travel, a tenth of that with Shift.
        let fader = |rig: &Rig| crate::mixer::gain_to_fader(rig.app().session.project.mixer[0].volume);
        focus(&mut rig, Role::Slider, "Master volume");
        press(&mut rig, none, Key::ArrowUp);
        assert!((fader(&rig) - 0.81).abs() < 1e-4 && focused(&rig) == "Master volume", "{}", fader(&rig));
        press(&mut rig, Modifiers::SHIFT, Key::ArrowDown);
        assert!((fader(&rig) - 0.809).abs() < 1e-4, "{}", fader(&rig));
        press(&mut rig, none, Key::Home);
        assert_eq!(fader(&rig), 0.0);
        press(&mut rig, none, Key::Delete);
        assert!((fader(&rig) - 0.8).abs() < 1e-4);
        let volume = |rig: &Rig| rig.app().session.project.channels[0].volume;
        focus(&mut rig, Role::Slider, "Kick, volume");
        press(&mut rig, none, Key::End);
        assert_eq!(volume(&rig), 1.0);
        press(&mut rig, Modifiers::COMMAND, Key::ArrowDown);
        assert!((volume(&rig) - 0.9).abs() < 1e-4 && focused(&rig) == "Kick, volume");

        // Elsewhere the arrows go to the neighbour: along a row of steps, and down to the next row.
        focus(&mut rig, Role::Button, "Kick, channel 1, step 1");
        press(&mut rig, none, Key::ArrowRight);
        assert_eq!(focused(&rig), "Kick, channel 1, step 2");
        press(&mut rig, none, Key::ArrowDown);
        assert_eq!(focused(&rig), "Clap, channel 2, step 2");
        press(&mut rig, none, Key::Enter);
        let project = rig.app().session.project.clone();
        assert_eq!(project.patterns[0].notes[&project.channels[1].id][0].start, TICKS);

        // Ctrl+F6 goes round the panels and comes back: toolbar, browser, rack, mixer, playlist.
        let panels = rig.app().focus.panels_last;
        let from = rig.app().focus.panel_at.unwrap();
        let round: Vec<usize> = (0..panels)
            .map(|_| {
                press(&mut rig, Modifiers::COMMAND, Key::F6);
                rig.app().focus.panel_at.unwrap()
            })
            .collect();
        assert!(panels >= 4 && round == (0..panels).map(|n| (from + n) % panels + 1).collect::<Vec<_>>(), "{round:?} of {panels} from {from}");
        press(&mut rig, Modifiers::COMMAND | Modifiers::SHIFT, Key::F6);
        assert_eq!(rig.app().focus.panel_at, Some((from + panels - 2) % panels + 1));

        // Shift+F10 opens the focused control's menu with the keyboard on its first entry; Escape closes it and goes back.
        focus(&mut rig, Role::Button, "Kick, channel 1");
        press(&mut rig, Modifiers::SHIFT, Key::F10);
        assert!(
            rig.has("rack.0.menu.rename")
                && rig.h.get_by(|node| node.is_focused() && node.role() == Role::MenuItem).accesskit_node().label().as_deref() == Some("Rename…")
        );
        press(&mut rig, none, Key::Escape);
        assert!(!rig.has("rack.0.menu.rename") && focused(&rig) == "Kick, channel 1");

        // Enter opens the instrument and the keyboard goes into its window; Escape closes it and goes back.
        press(&mut rig, none, Key::Enter);
        assert!(rig.app().plugin_windows.len() == 1 && !focused(&rig).is_empty() && focused(&rig) != "Kick, channel 1", "{}", focused(&rig));
        press(&mut rig, none, Key::Escape);
        assert!(rig.app().plugin_windows.is_empty() && focused(&rig) == "Kick, channel 1", "{}", focused(&rig));
        // On a control of a docked panel Escape only lets go: the window in front closes at the next.
        press(&mut rig, none, Key::Enter);
        focus(&mut rig, Role::Button, "Stop");
        press(&mut rig, none, Key::Escape);
        assert!(rig.app().plugin_windows.len() == 1 && focused(&rig).is_empty());
        press(&mut rig, none, Key::Escape);
        assert!(rig.app().plugin_windows.is_empty());
    }

    /// Where the keyboard is, as the automation id of the control it is on.
    fn at(rig: &Rig) -> String {
        let Some(rect) = rig.h.ctx.memory(|m| m.focused()).and_then(|id| rig.h.ctx.read_response(id)).map(|resp| resp.rect) else { return String::new() };
        rig.app().last_widgets.iter().rev().find(|(_, of)| *of == rect).map(|(id, _)| id.clone()).unwrap_or_default()
    }

    #[test]
    fn the_menu_bar_is_opened_walked_and_left_by_keys() {
        let mut rig = rig();
        let none = Modifiers::NONE;
        // F10 puts the keyboard on the bar, where Left and Right go round the titles.
        press(&mut rig, none, Key::F10);
        assert_eq!(at(&rig), "menu.file");
        press(&mut rig, none, Key::ArrowLeft);
        assert_eq!(at(&rig), "menu.help");
        press(&mut rig, none, Key::ArrowRight);
        press(&mut rig, none, Key::ArrowRight);
        assert_eq!((at(&rig).as_str(), rig.has("menu.file.new")), ("menu.edit", false));
        press(&mut rig, none, Key::ArrowLeft);
        // Down opens the menu with the keyboard on its first entry; Up and Down go round it, Home and End to its ends.
        press(&mut rig, none, Key::ArrowDown);
        assert_eq!(at(&rig), "menu.file.new");
        press(&mut rig, none, Key::ArrowUp);
        let (first, last) = (rig.rect("menu.file.new"), at(&rig));
        assert!(rig.rect(&last).top() > first.top() + 100.0 && rig.rect("menu.file.exit").top() <= rig.rect(&last).top(), "{last}");
        press(&mut rig, none, Key::ArrowDown);
        assert_eq!(at(&rig), "menu.file.new");
        press(&mut rig, none, Key::ArrowDown);
        let second = rig.rect(&at(&rig));
        assert!(second.top() > first.top() && second.top() < first.top() + 2.0 * first.height() + 8.0, "{}", at(&rig));
        press(&mut rig, none, Key::End);
        assert_eq!(at(&rig), last);
        press(&mut rig, none, Key::Home);
        assert_eq!(at(&rig), "menu.file.new");
        // A letter goes to the next entry that begins with it, and is neither a shortcut nor a note there.
        press(&mut rig, none, Key::S);
        assert!(at(&rig) == "menu.file.save" && rig.app().held.is_empty() && !rig.app().session.song_mode);
        press(&mut rig, none, Key::S);
        assert_eq!(at(&rig), "menu.file.saveAs");
        press(&mut rig, none, Key::L);
        assert!(at(&rig) == "menu.file.saveAs" && !rig.app().session.song_mode, "no entry begins with L, and L is no shortcut in a menu");
        // Right opens a submenu with the keyboard in it; Left closes it again, and so does Escape, one level at a time.
        press(&mut rig, none, Key::E);
        assert_eq!(at(&rig), "menu.file.sub.export");
        press(&mut rig, none, Key::ArrowRight);
        assert_eq!(at(&rig), "menu.file.export");
        press(&mut rig, none, Key::ArrowDown);
        assert!(at(&rig).starts_with("menu.file.export") && at(&rig) != "menu.file.export", "{}", at(&rig));
        press(&mut rig, none, Key::ArrowLeft);
        assert!(at(&rig) == "menu.file.sub.export" && !rig.has("menu.file.exportMp3") && rig.has("menu.file.new"));
        press(&mut rig, none, Key::Enter);
        assert_eq!(at(&rig), "menu.file.export", "Enter opens a submenu as Right does");
        press(&mut rig, none, Key::Escape);
        assert!(at(&rig) == "menu.file.sub.export" && !rig.has("menu.file.exportMp3") && rig.has("menu.file.new"), "{}", at(&rig));
        // On any other entry Right and Left open the next and the previous menu of the bar.
        press(&mut rig, none, Key::Home);
        press(&mut rig, none, Key::ArrowRight);
        assert!(at(&rig) == "menu.edit.undo" && !rig.has("menu.file.new"), "{}", at(&rig));
        press(&mut rig, none, Key::ArrowLeft);
        assert_eq!(at(&rig), "menu.file.new");
        // Escape closes the menu and the keyboard is back on the bar; F10 takes it off.
        press(&mut rig, none, Key::Escape);
        assert!(!rig.has("menu.file.new") && at(&rig) == "menu.file", "{}", at(&rig));
        press(&mut rig, none, Key::F10);
        assert_eq!(at(&rig), "");

        // Alt with a title's letter opens that menu; Enter chooses the entry the keyboard is on.
        press(&mut rig, Modifiers::ALT, Key::O);
        assert!(rig.has("menu.options.metronome") && at(&rig).starts_with("menu.options."), "{}", at(&rig));
        for _ in 0..4 {
            if at(&rig) != "menu.options.metronome" {
                press(&mut rig, none, Key::M);
            }
        }
        let was = rig.app().session.metronome;
        press(&mut rig, none, Key::Enter);
        assert!(rig.app().session.metronome != was && !rig.has("menu.options.metronome"));
        // A command bound to Alt and a letter keeps it: Alt+T adds a marker, and does not open Tools.
        press(&mut rig, Modifiers::ALT, Key::T);
        assert!(rig.app().session.project.markers.len() == 1 && !rig.has("menu.tools.riffMachine"));
    }

    #[test]
    fn the_ring_is_drawn_for_the_keyboard_and_not_for_a_press_of_the_mouse() {
        let mut rig = rig();
        let visuals = rig.h.ctx.global_style().visuals.clone();
        assert!(visuals.widgets.active.bg_stroke == visuals.widgets.hovered.bg_stroke && visuals.widgets.active.bg_stroke.color != t::FOCUS());
        // Held down on a menu title and on a painted key: nothing has the keyboard, and nothing is ringed.
        for id in ["menu.file", "transport.stop"] {
            let pos = rig.rect(id).center();
            let button = |pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            rig.h.event(Event::PointerMoved(pos));
            rig.h.event(button(true));
            rig.frames(3);
            assert!(rig.app().focus.ringed.is_none() && focused(&rig).is_empty(), "{id}");
            rig.h.event(button(false));
            rig.frames(3);
            assert!(rig.app().focus.ringed.is_none(), "{id}");
            press(&mut rig, Modifiers::NONE, Key::Escape);
        }
        // With the keyboard on them, both are: egui's own button and ours.
        press(&mut rig, Modifiers::NONE, Key::F10);
        assert!(at(&rig) == "menu.file" && rig.app().focus.ringed == rig.h.ctx.memory(|m| m.focused()));
        focus(&mut rig, Role::Button, "Stop");
        assert_eq!(rig.app().focus.ringed, Some(Id::new("transport.stop")));
    }

    #[test]
    fn the_rack_and_the_mixer_are_grids_and_a_row_is_two_tab_stops() {
        let mut rig = rig();
        let (none, shift) = (Modifiers::NONE, Modifiers::SHIFT);
        // Tab from a row's controls goes to its steps, and from those to the next row: two stops a row.
        focus(&mut rig, Role::Switch, "Kick, audible");
        press(&mut rig, none, Key::Tab);
        assert_eq!(at(&rig), "rack.0.step0");
        // Along the steps: Right a step, Ctrl+Right a beat; the step says where it is in its row.
        press(&mut rig, none, Key::ArrowRight);
        press(&mut rig, Modifiers::COMMAND, Key::ArrowRight);
        assert_eq!(at(&rig), "rack.0.step5");
        let step = rig.h.get_by_role_and_label(Role::Button, "Kick, channel 1, step 6");
        assert_eq!(
            (step.accesskit_node().position_in_set(), step.accesskit_node().size_of_set(), step.accesskit_node().toggled()),
            (Some(6), Some(16), Some(Toggled::False))
        );
        press(&mut rig, none, Key::Space);
        assert_eq!(toggled(&rig, Role::Button, "Kick, channel 1, step 6"), Some(Toggled::True));
        // Home and End are the ends of the row, where the arrows stay; Down is the same step of the next row.
        press(&mut rig, none, Key::Home);
        assert_eq!(at(&rig), "rack.0.step0");
        press(&mut rig, none, Key::End);
        press(&mut rig, Modifiers::COMMAND, Key::ArrowRight);
        assert_eq!(at(&rig), "rack.0.step15");
        press(&mut rig, none, Key::ArrowDown);
        assert_eq!(at(&rig), "rack.1.step15");
        press(&mut rig, Modifiers::COMMAND, Key::ArrowLeft);
        assert_eq!(at(&rig), "rack.1.step11");
        // Tab leaves the steps as one stop; Shift+Tab comes back to the step that was left.
        press(&mut rig, none, Key::Tab);
        assert_eq!(at(&rig), "rack.2.mute");
        press(&mut rig, shift, Key::Tab);
        assert_eq!(at(&rig), "rack.1.step11");
        press(&mut rig, shift, Key::Tab);
        assert_eq!(at(&rig), "rack.1.mute", "a stop not yet visited is entered at its first control");
        // Along a row's controls: a knob is turned by Up and Down, and Left and Right go past it.
        press(&mut rig, none, Key::ArrowRight);
        press(&mut rig, none, Key::ArrowRight);
        assert_eq!(at(&rig), "rack.1.volume");
        let volume = |rig: &Rig| rig.app().session.project.channels[1].volume;
        let before = volume(&rig);
        press(&mut rig, none, Key::ArrowUp);
        assert!((volume(&rig) - before - 0.01).abs() < 1e-4 && at(&rig) == "rack.1.volume");
        press(&mut rig, none, Key::ArrowRight);
        assert!((volume(&rig) - before - 0.01).abs() < 1e-4 && at(&rig) == "rack.1.insert");
        press(&mut rig, none, Key::ArrowUp);
        assert_eq!(at(&rig), "rack.0.insert");
        press(&mut rig, none, Key::ArrowRight);
        press(&mut rig, none, Key::ArrowRight);
        press(&mut rig, none, Key::ArrowRight);
        assert_eq!(at(&rig), "rack.0.select", "the row's last control: Right stays in the row");
        press(&mut rig, none, Key::Tab);
        assert_eq!(at(&rig), "rack.0.step15", "the steps are entered where they were left");

        // The mixer: Left and Right are the same control of the next strip, to the last one, which is scrolled to.
        let last = rig.app().session.project.mixer.len() - 1;
        focus(&mut rig, Role::Slider, "Insert 1, volume");
        press(&mut rig, none, Key::ArrowLeft);
        assert_eq!(at(&rig), "mixer.0.volume");
        for _ in 0..last {
            press(&mut rig, none, Key::ArrowRight);
        }
        assert_eq!(at(&rig), format!("mixer.{last}.volume"));
        let lane = rig.rect("mixer.scroll");
        assert!(lane.x_range().contains(rig.rect(&format!("mixer.{last}.volume")).center().x), "the strip came into sight");
        // On a fader Up turns it; Shift+Tab steps off it, and from there the arrows walk the strip.
        let gain = |rig: &Rig| rig.app().session.project.mixer[last].volume;
        let before = gain(&rig);
        press(&mut rig, none, Key::ArrowUp);
        assert!(gain(&rig) > before && at(&rig) == format!("mixer.{last}.volume"));
        focus(&mut rig, Role::Switch, &format!("Insert {last}, audible"));
        press(&mut rig, none, Key::ArrowUp);
        assert_eq!(at(&rig), format!("mixer.{last}.select"));
        press(&mut rig, none, Key::ArrowLeft);
        assert_eq!(at(&rig), format!("mixer.{}.select", last - 1));
        press(&mut rig, none, Key::ArrowDown);
        press(&mut rig, none, Key::ArrowDown);
        assert_eq!(at(&rig), format!("mixer.{}.pan", last - 1));
    }

    /// (start, key, len) of the first channel's notes in the first pattern, in order.
    fn notes(rig: &Rig) -> Vec<(u32, u8, u32)> {
        let project = &rig.app().session.project;
        let mut notes: Vec<_> = project.patterns[0].notes.get(&project.channels[0].id).into_iter().flatten().map(|n| (n.start, n.key, n.len)).collect();
        notes.sort_unstable();
        notes
    }

    #[test]
    fn notes_are_written_selected_moved_and_removed_with_the_piano_rolls_cursor() {
        let mut rig = rig();
        let (none, shift, alt, ctrl) = (Modifiers::NONE, Modifiers::SHIFT, Modifiers::ALT, Modifiers::COMMAND);
        rig.run("view.pianoRoll", json!({"open": true}));
        let grid = |rig: &Rig| rig.h.get_by_label_contains("Piano roll,").value();
        rig.h.get_by_label_contains("Piano roll,").focus();
        rig.frames(3);
        // The cursor starts on C5 at the pattern's start, and is told; Enter writes a note there.
        assert_eq!((at(&rig).as_str(), grid(&rig).as_deref()), ("piano.grid", Some("C5, bar 1 beat 1")));
        press(&mut rig, none, Key::Enter);
        assert_eq!(notes(&rig), [(0, 60, 2 * TICKS)]);
        // Right is a step, Ctrl+Right a bar, Up a key, Ctrl+Down an octave.
        press(&mut rig, ctrl, Key::ArrowRight);
        for _ in 0..6 {
            press(&mut rig, none, Key::ArrowRight);
        }
        press(&mut rig, none, Key::ArrowUp);
        assert_eq!((rig.app().piano.cursor, grid(&rig).as_deref()), ((384 + 6 * TICKS, 61), Some("C#5, bar 2 beat 2 step 3")));
        press(&mut rig, ctrl, Key::ArrowDown);
        press(&mut rig, ctrl, Key::ArrowLeft);
        press(&mut rig, none, Key::ArrowUp);
        press(&mut rig, none, Key::Insert);
        assert_eq!(notes(&rig), [(0, 60, 2 * TICKS), (6 * TICKS, 50, 2 * TICKS)]);
        // Shift and the arrows select what lies between where the cursor stood and where it goes.
        for _ in 0..10 {
            press(&mut rig, shift, Key::ArrowUp);
        }
        assert_eq!(rig.app().piano.selected, [1]);
        for _ in 0..6 {
            press(&mut rig, shift, Key::ArrowLeft);
        }
        assert!(rig.app().piano.selected.len() == 2 && rig.app().piano.cursor == (0, 60));
        // Alt and the arrows take the selection along (and are no shortcut here: no marker, no channel moved).
        let channels: Vec<u32> = rig.app().session.project.channels.iter().map(|c| c.id).collect();
        press(&mut rig, alt, Key::ArrowRight);
        press(&mut rig, alt, Key::ArrowUp);
        assert_eq!(notes(&rig), [(TICKS, 61, 2 * TICKS), (7 * TICKS, 51, 2 * TICKS)]);
        let project = rig.app().session.project.clone();
        assert!(project.markers.is_empty() && project.channels.iter().map(|c| c.id).collect::<Vec<_>>() == channels && rig.app().piano.cursor == (TICKS, 61));
        // + and − make them a step longer and shorter; Delete takes them away.
        press(&mut rig, none, Key::Plus);
        press(&mut rig, none, Key::Equals);
        press(&mut rig, none, Key::Minus);
        assert_eq!(notes(&rig), [(TICKS, 61, 3 * TICKS), (7 * TICKS, 51, 3 * TICKS)]);
        // A plain arrow lets the selection go; then the keys are for what is under the cursor.
        press(&mut rig, none, Key::ArrowRight);
        assert!(rig.app().piano.selected.is_empty());
        press(&mut rig, none, Key::Delete);
        assert_eq!(notes(&rig), [(7 * TICKS, 51, 3 * TICKS)]);
        // Space plays, and the typing keyboard plays on: neither is the grid's.
        press(&mut rig, none, Key::Space);
        assert!(rig.app().transport.playing);
        press(&mut rig, none, Key::Space);
        rig.h.key_down(Key::Z);
        rig.frames(3);
        assert!(!rig.app().transport.playing && rig.app().held.len() == 1);
        rig.h.key_up(Key::Z);
        // Tab leaves the grid, and the arrows are the piano roll's own no longer.
        press(&mut rig, none, Key::Tab);
        let cursor = rig.app().piano.cursor;
        assert_ne!(at(&rig), "piano.grid");
        press(&mut rig, none, Key::ArrowRight);
        assert_eq!(rig.app().piano.cursor, cursor);
    }

    #[test]
    fn clips_are_placed_selected_moved_and_removed_with_the_playlists_cursor() {
        let mut rig = rig();
        let (none, shift, alt, ctrl) = (Modifiers::NONE, Modifiers::SHIFT, Modifiers::ALT, Modifiers::COMMAND);
        let clips = |rig: &Rig| rig.app().session.project.clips.iter().map(|c| (c.track, c.start, c.len)).collect::<Vec<_>>();
        let grid = |rig: &Rig| rig.h.get_by_label_contains("Playlist,").value();
        rig.h.get_by_label_contains("Playlist,").focus();
        rig.frames(3);
        // The cursor starts on the first track at the song's start; Enter places the selected pattern there.
        assert_eq!((at(&rig).as_str(), grid(&rig).as_deref()), ("playlist.grid", Some("track 1, bar 1 beat 1")));
        press(&mut rig, none, Key::Enter);
        assert_eq!(clips(&rig), [(0, 0, 384)]);
        // Down is a track, Right a beat, Ctrl+Right a bar.
        press(&mut rig, none, Key::ArrowDown);
        press(&mut rig, ctrl, Key::ArrowRight);
        press(&mut rig, none, Key::ArrowRight);
        assert_eq!((rig.app().playlist.cursor, grid(&rig).as_deref()), ((480, 1), Some("track 2, bar 2 beat 2")));
        press(&mut rig, none, Key::Insert);
        assert_eq!(clips(&rig), [(0, 0, 384), (1, 480, 384)]);
        // Shift and the arrows select what lies between; Alt and the arrows take the selection along.
        press(&mut rig, shift, Key::ArrowUp);
        assert_eq!(rig.app().playlist.selected, [1]);
        press(&mut rig, shift | ctrl, Key::ArrowLeft);
        assert_eq!((rig.app().playlist.selected.len(), rig.app().playlist.cursor), (2, (96, 0)));
        press(&mut rig, alt, Key::ArrowRight);
        press(&mut rig, alt, Key::ArrowDown);
        assert_eq!(clips(&rig), [(1, 96, 384), (2, 576, 384)]);
        assert!(rig.app().session.project.markers.is_empty() && rig.app().playlist.selected.len() == 2 && rig.app().playlist.cursor == (192, 1));
        // − and + change their length by a beat, as one step to undo; Delete takes them away.
        press(&mut rig, none, Key::Minus);
        assert_eq!(clips(&rig), [(1, 96, 288), (2, 576, 288)]);
        rig.run("edit.undo", json!({}));
        assert_eq!(clips(&rig), [(1, 96, 384), (2, 576, 384)]);
        // (The undo changed the clips from outside: the selection went, and the keys are for the clip under the cursor.)
        press(&mut rig, none, Key::Plus);
        assert_eq!(clips(&rig), [(1, 96, 480), (2, 576, 384)]);
        press(&mut rig, none, Key::Delete);
        assert_eq!(clips(&rig), [(2, 576, 384)]);
        press(&mut rig, none, Key::Space);
        assert!(rig.app().transport.playing, "Space is the transport's on a grid");
        press(&mut rig, none, Key::Space);
    }

    #[test]
    fn read_outs_are_told_small_controls_answer_around_their_drawing_and_an_automation_clip_says_how_it_is_drawn_in() {
        let mut rig = rig();
        // The performance monitor: each read-out is a control with a name, a value and a hint.
        rig.run("view.performanceMonitor", json!({}));
        let read_outs = [
            ("load", "Audio load"),
            ("peak", "Peak load"),
            ("voices", "Voices"),
            ("output", "Output"),
            ("contended", "Contended blocks"),
            ("allocations", "Allocation events"),
        ];
        // (A read-out is a line of text: its name, then what it reads.)
        let told = |rig: &Rig, name: &str| {
            rig.h
                .query_by(|node| node.role() == Role::Label && node.value().is_some_and(|said| said.starts_with(name)))
                .and_then(|node| node.accesskit_node().value())
        };
        for (id, name) in read_outs {
            assert!(rig.has(&format!("performance.{id}")) && told(&rig, name).is_some_and(|said| said.len() > name.len() + 2), "{id}: {:?}", told(&rig, name));
        }
        assert_eq!(told(&rig, "Voices").as_deref(), Some("Voices: 0"));
        rig.h.event(Event::PointerMoved(rig.rect("performance.voices").center()));
        rig.frames(3);
        assert!(rig.app().hint_shown.starts_with("Voices: "), "{}", rig.app().hint_shown);
        rig.run("view.performanceMonitor", json!({}));

        // What is drawn small answers in the room around it.
        let size = |id: &str| rig.rect(id).size();
        assert!(size("rack.0.select").x >= 14.0 && size("rack.0.select").y >= crate::widgets::MIN_HIT);
        for id in ["rack.0.insert", "rack.length", "mixer.addInsert", "mixer.layout", "rack.0.mute", "mixer.1.mute"] {
            assert!(size(id).min_elem() >= crate::widgets::MIN_HIT, "{id}: {:?}", size(id));
        }
        // (And nothing answers where its neighbour does.)
        let row = ["mute", "pan", "volume", "insert", "name", "select", "step0"].map(|part| rig.rect(&format!("rack.0.{part}")));
        assert!(row.windows(2).all(|pair| pair[0].right() <= pair[1].left() + 0.01), "{row:?}");

        // Under the pencil an automation clip says how its curve is drawn in; a pattern clip says what the tool does.
        rig.run("playlist.addClip", json!({"track": 0, "start": 0}));
        rig.run("automation.add", json!({"target": {"type": "channel-volume", "channel": rig.app().session.project.channels[0].id}, "place": true}));
        let clips = rig.app().session.project.clips.clone();
        let curve = clips
            .iter()
            .position(|clip| matches!(clip.source, loopcraft_project::ClipSource::Automation { .. }))
            .expect("the automation clip is in the playlist");
        for (clip, hint) in [(curve, "Automation clip: click to add a point, drag a point, drag the middle of a stretch to bend it"), (0, "Draw: ")] {
            rig.h.event(Event::PointerMoved(rig.rect(&format!("playlist.clip{clip}")).center()));
            rig.frames(3);
            assert!(rig.app().hint_shown.starts_with(hint), "{clip}: {}", rig.app().hint_shown);
        }
    }

    #[test]
    fn the_playlists_track_headers_are_one_tab_stop_before_its_grid() {
        let mut rig = rig();
        let none = Modifiers::NONE;
        // The pattern list is one stop, and Tab from it is the first track's header.
        focus(&mut rig, Role::Button, "Pattern");
        assert_eq!(at(&rig), "playlist.pattern0");
        press(&mut rig, none, Key::Tab);
        assert_eq!(at(&rig), "playlist.track0.name");
        // Up and Down go from track to track, Left and Right along a header; Space presses.
        press(&mut rig, none, Key::ArrowDown);
        press(&mut rig, none, Key::ArrowRight);
        assert_eq!(at(&rig), "playlist.track1.more");
        press(&mut rig, none, Key::ArrowRight);
        assert_eq!(at(&rig), "playlist.track1.arm");
        press(&mut rig, none, Key::Space);
        assert_eq!(rig.app().session.view.arrange.armed, Some(1));
        press(&mut rig, none, Key::ArrowRight);
        assert_eq!(at(&rig), "playlist.track1.mute");
        // A track scrolled out of sight is brought into it.
        let last = rig.app().session.project.tracks.len() - 1;
        for _ in 1..last {
            press(&mut rig, none, Key::ArrowDown);
        }
        let mute = format!("playlist.track{last}.mute");
        assert!(at(&rig) == mute && rig.rect("playlist.grid").y_range().contains(rig.rect(&mute).center().y), "{}", at(&rig));
        // The next Tab stop is the grid; Shift+Tab comes back to the header that was left.
        press(&mut rig, none, Key::Tab);
        assert_eq!(at(&rig), "playlist.grid");
        press(&mut rig, Modifiers::SHIFT, Key::Tab);
        assert_eq!(at(&rig), mute);
        // Enter on a track's name renames it, as a double-click does.
        for _ in 0..3 {
            press(&mut rig, none, Key::ArrowLeft);
        }
        press(&mut rig, none, Key::Enter);
        assert!(rig.app().prompt.is_some());
    }

    #[test]
    fn ui_widgets_gives_agents_the_values_a_screen_reader_is_told() {
        // Nothing is noted until an agent asks. (The harness always listens as a screen reader
        // does; without one, `access` tells a node of its own, which is noted the same way.)
        let mut rig = rig();
        rig.run("view.performanceMonitor", json!({}));
        rig.run("mixer.set", json!({"insert": 1, "volume": 0.5}));
        assert!(rig.app().focus.values.is_empty());
        let listed = rig.send("ui.widgets", json!({}));
        let value = |id: &str| listed.as_array().unwrap().iter().find(|w| w["id"] == id).and_then(|w| w["value"].as_str()).map(str::to_string);
        assert_eq!(value("transport.position").as_deref(), Some("Position: 1:01:00"));
        assert_eq!(value("performance.voices").as_deref(), Some("Voices: 0"));
        assert_eq!(value("mixer.1.volume").as_deref(), Some("-6.0 dB"));
        assert_eq!(value("transport.play"), None, "a button has no value");
        // Noted for the one answer only.
        rig.frames(2);
        assert!(rig.app().focus.values.is_empty());
    }

    #[test]
    fn ctrl_f6_lands_on_the_tab_that_is_shown() {
        let mut rig = rig();
        rig.run("view.pianoRoll", json!({"open": true}));
        for _ in 0..8 {
            if at(&rig).starts_with("panel.p") {
                break;
            }
            press(&mut rig, Modifiers::COMMAND, Key::F6);
        }
        assert_eq!(at(&rig), "panel.pianoRoll.tab");
    }

    #[test]
    fn a_key_that_opens_a_list_or_a_window_is_spent_on_it() {
        let mut rig = rig();
        rig.run("mixer.select", json!({"insert": 1}));
        rig.h.query_all_by_role_and_label(Role::Button, "Empty slot").next().unwrap().focus();
        rig.frames(3);
        press(&mut rig, Modifiers::NONE, Key::Enter);
        assert!(rig.has("mixer.slot0.menu.search"), "{}", at(&rig));
        rig.h.event(Event::Text("reverb".into()));
        rig.frames(3);
        press(&mut rig, Modifiers::NONE, Key::Enter);
        // The effect's window has the keyboard on its first control, and the Enter that chose the effect did not press it.
        let effects: Vec<_> = rig.app().session.project.mixer[1].effects.iter().map(|fx| fx.plugin.kind).collect();
        assert_eq!(effects, [loopcraft_project::PluginKind::Reverb], "the Enter that opened the list did not also take its first effect");
        assert!(rig.app().plugin_windows.len() == 1 && at(&rig) == "plugin.Effect(1, 0).presets", "{}", at(&rig));
        assert!(!rig.has("plugin.Effect(1, 0).presets.menu.save"), "the presets menu stays shut");
    }

    #[test]
    fn a_hint_gives_a_name_and_a_shortcut_and_a_nudge_stays_on_the_travel() {
        assert_eq!(name_of("Play (Space)"), ("Play", Some("Space")));
        assert_eq!(name_of("Tempo: drag up or down, right-click to tap it in"), ("Tempo", None));
        assert_eq!(name_of("Mixer track volume: -3.0 dB (drag, with Alt for fine steps)"), ("Mixer track volume", None));
        assert_eq!(name_of("Master volume"), ("Master volume", None));
        assert_eq!(name_of("Mute / solo (click to mute)"), ("Mute / solo", None));
        assert_eq!(
            (place(384 + 96, 48, 384), place(0, 768, 384), place(5, 7, 384)),
            ("bar 2 step 5, 2 steps".into(), "bar 1 step 1, 2 bars".into(), "bar 1 step 1, 7 ticks".into())
        );
        assert_eq!(
            [beat_place(0, 96, 384), beat_place(384 + 192, 96, 384), beat_place(96 + 24, 96, 384), beat_place(5, 96, 384), beat_place(7, 0, 0)],
            ["bar 1 beat 1", "bar 2 beat 3", "bar 1 beat 2 step 2", "bar 1 beat 1 and 5 ticks", "bar 8 beat 1"]
        );

        assert_eq!(Nudge::By(STEP).of(0.5, 0.0), 0.51);
        assert_eq!((Nudge::By(-400.0).of(0.5, 0.0), Nudge::Max.of(0.5, 0.0), Nudge::Default.of(0.5, 0.8)), (0.0, 1.0, 0.8));
        assert_eq!((Nudge::To(f32::NAN).of(0.5, 0.0), Nudge::To(7.0).of(0.5, 0.0)), (0.5, 1.0));
    }
}
