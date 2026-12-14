//! The workspace panels and floating groups, through the framework dock.
//!
//! The saved view stays the engine's (`view.layout`, the open flags, `view.floating`, `view.frames`):
//! the desk builds the framework workspace from it, brings the workspace in line with it each
//! pass (a command that opened, closed, floated or docked a window shows), and writes back what
//! the user changed through the dock. The plugin editors are floating groups, one per entry of
//! `LoopcraftApp::plugin_windows`. The tool, settings and workspace windows are not dock groups:
//! they are hosted by `pickers.rs` and `workspace.rs`.

use std::sync::Arc;

use craft::behavior::Axis;
use craft::behavior::dock::{Action, Column, DockEdge, DockPlacement, DockSide, Group, Layout as DockLayout, Node, Permissions, SplitSize, Target, Workspace};
use craft::ui::contract::{Bind, BodyCx, PlainData, SizeLimits, Tracked};
use craft::ui::docking::{DividerKind, DockConfig, DockPanels, HeaderPlace, PanelSpec, PanelSpecs, SourceKind};
use craft::ui::patterns::dock::DockArea;
use craft::ui::runtime::egui::areas::{FloatingWindow, floating_front_to_back};
use craft::ui::runtime::env::Env;
use craft::ui::style::StyleCx;
use egui::{Rect, Ui, vec2};
use loopcraft_engine::views::{Arrange, Floating, Frame, Frames, Layout};

use crate::widgets::shown_apart;
use crate::{LoopcraftApp, Panel, browser, mixer, piano, playlist, plugin, rack, workspace};

/// The share of the split beside the browser's dock, which the dock does not read (it is laid out
/// from its columns' widths): the value the framework's own new docks carry.
const DOCK_SHARE: f32 = 0.25;
/// The rack-and-mixer column's width until it is dragged: the rack's steps and its edges.
const SIDE_WIDTH: f32 = 532.0;
/// The least the rack-and-mixer column narrows to.
const SIDE_LEAST: f32 = 260.0;
/// The least the playlist and piano roll keep beside the rack-and-mixer column.
const LEFT_RESERVE: f32 = 320.0;
/// The share of the right column the rack takes over the mixer: production's cap on the rack.
const RACK_SHARE: f32 = 0.55;
/// The most of a crowded header the panel's own tools take; the tabs keep the rest.
const TOOLS_SHARE: f32 = 0.7;
/// The workspace production placed the windows' first places in: a 1920 by 1080 app window's.
const HOME_ROOM: egui::Vec2 = vec2(1711.0, 997.0);
/// How far each next plugin editor opens down and right of the one before (the first at its `first_rect`).
const EDITOR_STEP: f32 = 24.0;

/// Where the panels sit: the framework workspace over the app's panels, the spec model the dock
/// reads, and what this pass learned of the floating windows.
#[derive(Default)]
pub(crate) struct Desk {
    workspace: Arc<Workspace<Panel>>,
    specs: Tracked<Specs>,
    /// The layout the arrangement was built for: another one rebuilds it.
    layout: Layout,
    /// The workspace room of this pass's `show`, which `settle` writes the frames back from; `None`
    /// before the first `show`.
    room: Option<Rect>,
    /// The floating window in front as this pass's report gave it; `None` before `settle`.
    front_window: Option<FloatingWindow>,
    /// The panel of the floating window in front; `None` before `settle`, or with no group in front.
    front: Option<Panel>,
    /// The windows asked for since the last pass (`show_window`, a window key), resolved in the next `show`.
    asked: Vec<Panel>,
    /// The floating windows asked for as this pass began, which `settle` brings forward or hides.
    toggled: Vec<Panel>,
    /// The covered window a request brings to the front. Only the report taken after the dock has
    /// shown tells covered from in front, so the area raises it in the pass after, which the pass
    /// that found it requests at once (`DockArea::raise`).
    raise: Option<Panel>,
}

impl Desk {
    /// The desk of a saved view: every open panel docked in the view's layout. The floating
    /// windows float in the first pass, where the workspace rect their first places come from is known.
    pub(crate) fn from_view(view: &loopcraft_engine::View) -> Desk {
        let layout = view.layout;
        let mut view = view.clone();
        let mut open = |panel: Panel| open_field(panel).is_some_and(|field| *field(&mut view));
        let body = match layout {
            Layout::Tiled => tiled(&mut open),
            Layout::Windows => {
                let shown: Vec<Panel> = [Panel::Playlist, Panel::Mixer, Panel::PianoRoll, Panel::Rack].into_iter().filter(|panel| open(*panel)).collect();
                (!shown.is_empty()).then(|| Node::tabs(shown, 0))
            }
        };
        // The browser's column takes the theme's dock column width until it is dragged.
        let root = if open(Panel::Browser) {
            let column = Column::new(vec![Group::new(vec![Panel::Browser], 0)]);
            let dock = Node::dock(DockEdge::Start, vec![column]);
            Some(match body {
                Some(body) => Node::split(Axis::X, SplitSize::Ratio(DOCK_SHARE), dock, body),
                None => dock,
            })
        } else {
            body
        };
        Desk { workspace: Arc::new(Workspace::new(DockLayout::new(root, Vec::new()))), layout, ..Desk::default() }
    }

    /// Shows the dock in `ui`'s room, over the desk's backdrop: the panels, the floating windows
    /// (read from and written back to the view), the closed and docked windows asked for, and the
    /// editors' alignment. What needs the pass's report of the floating windows waits for `settle`.
    pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui) {
        let room = ui.max_rect();
        workspace::desk(ui, room);
        if app.session.view.layout != app.desk.layout {
            let fresh = Desk::from_view(&app.session.view);
            Arc::make_mut(&mut app.desk.workspace).replace(Arc::unwrap_or_clone(fresh.workspace));
            app.desk.layout = fresh.layout;
        }
        app.desk.room = Some(room);
        app.desk.front = None;
        app.desk.front_window = None;
        // A window asked for that was closed as the pass began opens in this pass, and an open docked one
        // shows its tab; an open floating one is brought forward or hidden in `settle`, once this pass's
        // report says whether it is in front.
        let (toggled, opened): (Vec<Panel>, Vec<Panel>) = std::mem::take(&mut app.desk.asked).into_iter().partition(|panel| app.desk.is_open(*panel));
        let (floating, docked): (Vec<Panel>, Vec<Panel>) = toggled.into_iter().partition(|panel| app.desk.is_floating(*panel));
        // In the windows layout a docked window asked for also waits for the report: a floating
        // window in front of it hides (`settle`).
        let covered = if app.desk.layout == Layout::Windows { docked.clone() } else { Vec::new() };
        app.desk.toggled = floating.into_iter().chain(covered).collect();
        follow_view(app, room);
        let titles = titles(app);
        if app.desk.specs.titles != titles {
            app.desk.specs.edit(|specs| specs.titles = titles);
        }
        let before = states(&app.desk.workspace);
        let opened_before: Vec<Panel> = app.desk.workspace.layout().panels().into_iter().copied().collect();
        for panel in &opened {
            app.desk.open(*panel, room);
        }
        // Each opened window shows its tab, in front of the floating windows as a window opened in the pass
        // does; an open docked one shows its tab and needs no raise.
        app.desk.apply(opened.iter().chain(&docked).map(|panel| Action::activate(*panel)));

        // The bodies read the desk as the pass began; the area writes its copy, which comes back after it. The spec
        // model moves out for the call and back after it, so its revision stays (a clone is a new revision).
        let mut shown = Arc::clone(&app.desk.workspace);
        let specs = std::mem::take(&mut app.desk.specs);
        let raise = app.desk.raise.take();
        let output = {
            let mut bodies = Bodies { app: &mut *app };
            // Every window has its panel menu (undock or dock, close), as every production window had its float and
            // close buttons.
            let config = DockConfig::default().panel_menu_always(true);
            let mut area = DockArea::new("Workspace", Bind::bound(&mut shown), &specs, &mut bodies, config);
            if let Some(panel) = raise {
                area = area.raise(panel);
            }
            #[cfg(test)]
            crate::tests_stack::diag_probe("dock area show");
            area.show(ui)
        };
        app.desk.workspace = shown;
        app.desk.specs = specs;
        app.desk.apply(output.requested);
        if app.session.view.tools.arrange == Some(Arrange::AlignEditors) {
            app.session.view.tools.arrange = None;
            let env = Env::of(ui);
            let gap = StyleCx::of_env(ui.ctx(), &env).tokens.space.gap.section;
            align_editors(app, room, gap);
        }
        write_back(app, &before, &opened_before, room);
    }

    /// Resolves what needs this pass's report of the floating windows, front first (sh.F19): the hub
    /// calls it once every floating window of the pass (dock groups, tool windows, dialogs) has shown.
    /// An asked floating window in front hides and a covered one comes forward; Escape that nothing
    /// took closes the window in front; View ▸ Close all unfocused windows keeps only the one in front.
    pub(crate) fn settle(app: &mut LoopcraftApp, ui: &mut Ui) {
        // Before the dock first showed there is no floating window to settle.
        let Some(room) = app.desk.room else { return };
        let report = floating_front_to_back(ui.ctx());
        let before = states(&app.desk.workspace);
        let opened_before: Vec<Panel> = app.desk.workspace.layout().panels().into_iter().copied().collect();
        let front = app.desk.front_of(&report);
        for panel in std::mem::take(&mut app.desk.toggled) {
            if !app.desk.is_open(panel) {
                continue;
            }
            // A docked window that a floating one covers: the floating window in front hides, and
            // the docked one, its tab shown in `show`, is what the user sees.
            if !app.desk.is_floating(panel) {
                if let Some(cover) = front.filter(|cover| *cover != panel) {
                    app.desk.apply([Action::close(cover)]);
                }
                continue;
            }
            if front == Some(panel) {
                app.desk.apply([Action::close(panel)]);
            } else {
                app.desk.apply([Action::activate(panel)]);
                if app.desk.is_floating(panel) {
                    app.desk.raise = Some(panel);
                    ui.ctx().request_repaint();
                }
            }
        }
        app.desk.front_window = report.first().copied();
        app.desk.front = app.desk.front_of(&report);
        // The window's Escape that no component took (the key stage keeps Escape out of the leftover events: it
        // is the window's Cancel intent, which a focused button lends too). egui gives a frame's input to its
        // first pass only, so a second pass of the frame finds no Escape and closes nothing more. Only a
        // plugin editor closes so: the four workspace windows and the browser are editors, not dialogs, and
        // Escape leaves them open, floating or docked, as production's did. An open menu or list has the
        // better claim to the key.
        let editor_in_front = app.desk.front.filter(|front| matches!(front, Panel::Plugin(_)));
        let escape = editor_in_front.is_some()
            && craft::ui::runtime::overlay::open_popups(ui.ctx()).is_empty()
            && craft::ui::runtime::keys::with_window_intents(ui.ctx(), false, |window| window.take(craft::ui::runtime::keys::Intent::Cancel));
        if escape && let Some(front) = editor_in_front {
            app.desk.apply([Action::close_window(front)]);
        }
        if app.session.view.tools.arrange == Some(Arrange::CloseUnfocused) {
            app.session.view.tools.arrange = None;
            let front = app.desk.front_window;
            close_unfocused(app, front);
        }
        write_back(app, &before, &opened_before, room);
    }

    /// The control channel's dock methods (`ui.dock.apply`): the framework's method over the desk's
    /// workspace and specs, then what it changed written back to the view as a drag's change is
    /// (`write_back`), so `session.view` stays the one carrier of what floats and is open. `None`
    /// for a method that is not a dock method.
    pub(crate) fn dock_method(app: &mut LoopcraftApp, method: &str, params: &serde_json::Value) -> Option<Result<serde_json::Value, String>> {
        let before = states(&app.desk.workspace);
        let opened_before: Vec<Panel> = app.desk.workspace.layout().panels().into_iter().copied().collect();
        let result = craft::automation::dock::dock_method(Arc::make_mut(&mut app.desk.workspace), &*app.desk.specs, false, method, params)?;
        // Before the dock first shows there is no room to write frames back from; its first pass does.
        if let Some(room) = app.desk.room {
            write_back(app, &before, &opened_before, room);
        }
        Some(result)
    }

    /// Whether `panel` is open, docked or floating.
    pub(crate) fn is_open(&self, panel: Panel) -> bool {
        self.workspace.layout().contains(&panel)
    }

    /// Whether `panel` floats in a window of its own.
    pub(crate) fn is_floating(&self, panel: Panel) -> bool {
        floats(self.workspace.layout(), panel)
    }

    /// The panel of the floating window in front, from this pass's report of the floating windows
    /// front to back; `None` before `settle` in the pass, or with no dock group in front.
    pub(crate) fn front(&self) -> Option<Panel> {
        self.front
    }

    /// The floating window in front (a dock group, a tool window or a dialog), the first of this
    /// pass's report; `None` before `settle` in the pass, or with no floating window.
    pub(crate) fn front_window(&self) -> Option<FloatingWindow> {
        self.front_window
    }

    /// Asks for `panel`'s window, as a window key does; the next pass resolves it. A closed panel
    /// opens where it was (or in its place in the layout) with its tab picked, in front; a docked
    /// one shows its tab; a floating one comes forward when it is covered and hides when it is
    /// the window in front, by that pass's report (`settle`).
    pub(crate) fn show_window(&mut self, panel: Panel) {
        if !self.asked.contains(&panel) {
            self.asked.push(panel);
        }
    }

    /// Applies `actions` one by one: an action the workspace refuses leaves the others to apply.
    fn apply(&mut self, actions: impl IntoIterator<Item = Action<Panel>>) {
        let workspace = Arc::make_mut(&mut self.workspace);
        for action in actions {
            let _ = workspace.apply(action, false, permissions);
        }
    }

    /// Opens `panel` where it was closed, else in its place in the layout; a plugin editor floats
    /// at its first place in `room`. An open panel stays where it is.
    fn open(&mut self, panel: Panel, room: Rect) {
        if self.is_open(panel) {
            return;
        }
        let recorded = self.workspace.hidden().iter().any(|(hidden, _)| *hidden == panel);
        let action = match (recorded, self.place(panel)) {
            (false, Some((anchor, placement))) => Action::open_at(panel, anchor, placement),
            _ => Action::open(panel, None),
        };
        self.apply([action]);
        if let Panel::Plugin(_) = panel
            && !self.is_floating(panel)
            && let Some(first) = first_rect(panel)
        {
            let n = self.workspace.layout().floating.len() as f32;
            let at = room.min + first.min.to_vec2() + vec2(EDITOR_STEP, EDITOR_STEP) * n;
            self.apply([Action::move_panel(panel, Target::float(Rect::from_min_size(at, first.size())))]);
        }
    }

    /// Where `panel` docks in the layout as it stands: beside the first docked panel of its
    /// place in the view's layout. `None` when none of them is docked.
    fn place(&self, panel: Panel) -> Option<(Panel, DockPlacement<Panel>)> {
        use DockSide::{Bottom, End, Start, Top};
        let layout = self.workspace.layout();
        let docked = |other: &Panel| *other != panel && layout.contains(other) && !floats(layout, *other);
        let tab = || DockPlacement::tab(None);
        let candidates: Vec<(Panel, DockPlacement<Panel>)> = match (self.layout, panel) {
            (_, Panel::Plugin(_)) => Vec::new(),
            (_, Panel::Browser) => Panel::ALL.into_iter().map(|other| (other, DockPlacement::Edge(Start))).collect(),
            (Layout::Windows, _) => [Panel::Playlist, Panel::Mixer, Panel::PianoRoll, Panel::Rack].into_iter().map(|other| (other, tab())).collect(),
            (Layout::Tiled, Panel::Playlist) => {
                vec![(Panel::PianoRoll, tab()), (Panel::Rack, DockPlacement::Split(Start)), (Panel::Mixer, DockPlacement::Split(Start))]
            }
            (Layout::Tiled, Panel::PianoRoll) => {
                vec![(Panel::Playlist, tab()), (Panel::Rack, DockPlacement::Split(Start)), (Panel::Mixer, DockPlacement::Split(Start))]
            }
            (Layout::Tiled, Panel::Rack) => {
                vec![(Panel::Mixer, DockPlacement::Split(Top)), (Panel::Playlist, DockPlacement::Split(End)), (Panel::PianoRoll, DockPlacement::Split(End))]
            }
            (Layout::Tiled, Panel::Mixer) => {
                vec![(Panel::Rack, DockPlacement::Split(Bottom)), (Panel::Playlist, DockPlacement::Split(End)), (Panel::PianoRoll, DockPlacement::Split(End))]
            }
        };
        candidates.into_iter().find(|(anchor, _)| docked(anchor))
    }

    /// The panel of the floating window in front among `report`'s, past the groups closed since
    /// it was taken; `None` when a dialog is in front.
    fn front_of(&self, report: &[FloatingWindow]) -> Option<Panel> {
        report
            .iter()
            .find_map(|window| match window {
                FloatingWindow::Group(_) => self.floating_panel(*window).map(Some),
                _ => Some(None),
            })
            .flatten()
    }

    /// The panel whose floating window the report names `window`: the shown panel of its top group.
    fn floating_panel(&self, window: FloatingWindow) -> Option<Panel> {
        self.workspace
            .layout()
            .floating
            .iter()
            .filter_map(|floating| floating.groups().first().and_then(|group| group.active_panel()).copied())
            .find(|panel| DockArea::<Panel>::floating_window(panel) == window)
    }
}

/// The tiled arrangement of the open panels: the playlist and piano roll as tabs on the left, the
/// channel rack over the mixer in a column on the right.
fn tiled(open: &mut impl FnMut(Panel) -> bool) -> Option<Node<Panel>> {
    let main: Vec<Panel> = [Panel::Playlist, Panel::PianoRoll].into_iter().filter(|panel| open(*panel)).collect();
    let mut side = [Panel::Rack, Panel::Mixer].into_iter().filter(|panel| open(*panel)).map(|panel| Node::tabs(vec![panel], 0));
    let side = match (side.next(), side.next()) {
        (Some(rack), Some(mixer)) => Some(Node::split(Axis::Y, SplitSize::Ratio(RACK_SHARE), rack, mixer)),
        (one, _) => one,
    };
    // A window opened with the view comes to the front of its tab group, the piano roll over the playlist.
    let front = main.iter().position(|panel| *panel == Panel::PianoRoll).unwrap_or(0);
    let main = (!main.is_empty()).then(|| Node::tabs(main, front));
    match (main, side) {
        (Some(main), Some(side)) => Some(Node::split(Axis::X, SplitSize::FixedSecond(SIDE_WIDTH), main, side)),
        (main, side) => main.or(side),
    }
}

/// What may happen to `panel`: the browser takes no other panel as a tab, and a plugin editor
/// takes none either.
fn permissions(panel: &Panel) -> Permissions {
    match panel {
        Panel::Browser | Panel::Plugin(_) => Permissions::ALL.accepts_tabs(false),
        _ => Permissions::ALL,
    }
}

/// Whether `panel` is in a floating window of `layout`.
fn floats(layout: &DockLayout<Panel>, panel: Panel) -> bool {
    layout.floating.iter().any(|window| window.contains(&panel))
}

/// The view's open flag of `panel`; a plugin editor's is its entry in `plugin_windows`.
fn open_field(panel: Panel) -> Option<fn(&mut loopcraft_engine::View) -> &mut bool> {
    match panel {
        Panel::Playlist => Some(|view| &mut view.playlist),
        Panel::PianoRoll => Some(|view| &mut view.piano_roll),
        Panel::Rack => Some(|view| &mut view.channel_rack),
        Panel::Mixer => Some(|view| &mut view.mixer),
        Panel::Browser => Some(|view| &mut view.browser),
        Panel::Plugin(_) => None,
    }
}

/// The view's floating flag of one of the four workspace windows.
fn floating_field(panel: Panel) -> Option<fn(&mut Floating) -> &mut bool> {
    match panel {
        Panel::Playlist => Some(|floating| &mut floating.playlist),
        Panel::PianoRoll => Some(|floating| &mut floating.piano_roll),
        Panel::Rack => Some(|floating| &mut floating.channel_rack),
        Panel::Mixer => Some(|floating| &mut floating.mixer),
        Panel::Browser | Panel::Plugin(_) => None,
    }
}

/// The saved frame of one of the four workspace windows: where it floats and whether it is folded.
fn frame_field(panel: Panel) -> Option<fn(&mut Frames) -> &mut Frame> {
    match panel {
        Panel::Playlist => Some(|frames| &mut frames.playlist),
        Panel::PianoRoll => Some(|frames| &mut frames.piano_roll),
        Panel::Rack => Some(|frames| &mut frames.channel_rack),
        Panel::Mixer => Some(|frames| &mut frames.mixer),
        Panel::Browser | Panel::Plugin(_) => None,
    }
}

/// Where `panel` floats until it is moved, from the workspace's top left corner, in the workspace
/// of a 1920 by 1080 app window (`HOME_ROOM`): production's first places, the rack's at the size it
/// asked for (the dock's limits keep it usable). The browser has none: it docks in its column, and
/// only a drag floats it, where the dock places it.
fn first_rect(panel: Panel) -> Option<Rect> {
    match panel {
        Panel::Playlist => Some(Rect::from_min_size(egui::pos2(484.0, 18.0), vec2(1126.0, 378.0))),
        Panel::Mixer => Some(Rect::from_min_size(egui::pos2(22.0, 482.0), vec2(1552.0, 435.0))),
        Panel::PianoRoll => Some(Rect::from_min_size(egui::pos2(271.0, 57.0), vec2(1000.0, 640.0))),
        Panel::Rack => Some(Rect::from_min_size(egui::pos2(108.0, 112.0), vec2(580.0, 290.0))),
        Panel::Browser => None,
        // The first editor; each next one opens `EDITOR_STEP` down and right of it.
        Panel::Plugin(_) => Some(Rect::from_min_size(egui::pos2(40.0, 40.0), vec2(400.0, 320.0))),
    }
}

/// The panels whose open and floating state the view carries, the browser first so the others
/// dock beside its column.
const VIEWED: [Panel; 5] = [Panel::Browser, Panel::Playlist, Panel::PianoRoll, Panel::Rack, Panel::Mixer];

/// Where `panel` floats in `room` when it floats: where it was left (`view.frames`), else its
/// first place, production's scaled to a workspace smaller than a 1920 by 1080 window's. `None` for
/// a panel with neither.
fn float_rect(view: &mut loopcraft_engine::View, panel: Panel, room: Rect) -> Option<Rect> {
    let kept = frame_field(panel).and_then(|field| field(&mut view.frames).rect);
    if let Some([x, y, w, h]) = kept {
        return Some(Rect::from_min_size(room.min + vec2(x, y), vec2(w, h)));
    }
    let k = (room.size() / HOME_ROOM).min(egui::Vec2::splat(1.0));
    first_rect(panel).map(|first| Rect::from_min_size(room.min + first.min.to_vec2() * k, first.size() * k))
}

/// Brings the workspace in line with the view, the one carrier of what is open and what floats:
/// a panel a command opened opens, one it closed closes, one it floated floats and one it docked
/// docks; each plugin editor in `plugin_windows` floats, and a group whose entry went, or whose
/// plugin went, closes.
fn follow_view(app: &mut LoopcraftApp, room: Rect) {
    for panel in VIEWED {
        let open = open_field(panel).is_some_and(|field| *field(&mut app.session.view));
        if open && !app.desk.is_open(panel) {
            app.desk.open(panel, room);
        } else if !open && app.desk.is_open(panel) {
            app.desk.apply([Action::close(panel)]);
        }
        let Some(field) = floating_field(panel) else { continue };
        if !open {
            continue;
        }
        let float = *field(&mut app.session.view.floating);
        if float && !app.desk.is_floating(panel) {
            if let Some(rect) = float_rect(&mut app.session.view, panel, room) {
                app.desk.apply([Action::move_panel(panel, Target::float(rect))]);
            }
        } else if !float && app.desk.is_floating(panel) {
            let recorded = app.desk.workspace.floated().iter().find(|(floated, _)| *floated == panel).map(|(_, location)| location.clone());
            let action = match (recorded, app.desk.place(panel)) {
                (Some(location), _) => Some(Action::restore(panel, location)),
                (None, Some((anchor, placement))) => Some(Action::move_panel(panel, Target::at(anchor, placement))),
                (None, None) => None,
            };
            app.desk.apply(action);
        }
    }
    let targets = app.plugin_windows.clone();
    for target in targets {
        if plugin::title(app, target).is_none() {
            app.plugin_windows.retain(|open| *open != target);
        } else {
            app.desk.open(Panel::Plugin(target), room);
        }
    }
    let gone: Vec<Panel> = app
        .desk
        .workspace
        .layout()
        .panels()
        .into_iter()
        .filter(|panel| matches!(panel, Panel::Plugin(target) if !app.plugin_windows.contains(target)))
        .copied()
        .collect();
    app.desk.apply(gone.into_iter().map(Action::close));
}

/// Each viewed panel's state in `workspace`: open, floating, and the floating window's rect and
/// folded state.
fn states(workspace: &Workspace<Panel>) -> Vec<(Panel, bool, Option<(Rect, bool)>)> {
    let layout = workspace.layout();
    VIEWED
        .into_iter()
        .map(|panel| {
            let window = layout.floating.iter().find(|window| window.contains(&panel));
            let floating = window.map(|window| (window.rect, window.groups().iter().any(|group| group.minimized && group.panels.contains(&panel))));
            (panel, layout.contains(&panel), floating)
        })
        .collect()
}

/// Writes back what the dock changed in this pass, and only that: a command that ran inside the
/// pass changed the view after `before` was taken, and keeps its change. The open and floating
/// flags, the frames of floating windows (from `room`'s corner), and the plugin editors whose
/// group closed (from `opened_before`, the panels open as the pass began).
fn write_back(app: &mut LoopcraftApp, before: &[(Panel, bool, Option<(Rect, bool)>)], opened_before: &[Panel], room: Rect) {
    let after = states(&app.desk.workspace);
    for (now, then) in after.iter().zip(before) {
        if now == then {
            continue;
        }
        let (panel, open, floating) = *now;
        if let Some(field) = open_field(panel) {
            *field(&mut app.session.view) = open;
        }
        if !open {
            continue;
        }
        if let Some(field) = floating_field(panel) {
            *field(&mut app.session.view.floating) = floating.is_some();
        }
        if let (Some(field), Some((rect, folded))) = (frame_field(panel), floating) {
            let frame = field(&mut app.session.view.frames);
            let at = rect.min - room.min;
            frame.rect = Some([at.x, at.y, rect.width(), rect.height()]);
            frame.minimised = folded;
        }
    }
    let layout = app.desk.workspace.layout();
    let closed: Vec<Panel> = opened_before.iter().filter(|panel| !layout.contains(panel)).copied().collect();
    app.plugin_windows.retain(|target| !closed.contains(&Panel::Plugin(*target)));
}

/// View ▸ Close all unfocused windows: every floating window goes but the one in front (`front`,
/// the first entry of this pass's report); docked panels are part of the desk and stay.
fn close_unfocused(app: &mut LoopcraftApp, front: Option<FloatingWindow>) {
    let kept = front.and_then(|window| app.desk.floating_panel(window));
    let others: Vec<Panel> = app
        .desk
        .workspace
        .layout()
        .floating
        .iter()
        .filter(|window| kept.is_none_or(|kept| !window.contains(&kept)))
        .filter_map(|window| window.panels().next().copied())
        .collect();
    app.desk.apply(others.into_iter().map(Action::close_window));
    if kept.is_some() {
        let view = &mut app.session.view;
        let tools = &mut view.tools;
        for open in [&mut tools.generators, &mut tools.effects, &mut tools.performance, &mut tools.toolbars, &mut tools.log, &mut tools.script_output] {
            *open = false;
        }
        view.settings = None;
        view.workspace = None;
    }
}

/// View ▸ Align all channel editors: the open plugin editors side by side from the workspace's
/// top left corner, in rows, each in a cell the size of the largest, `gap` apart and from the corner.
fn align_editors(app: &mut LoopcraftApp, room: Rect, gap: f32) {
    let layout = app.desk.workspace.layout();
    let editors: Vec<(Panel, egui::Vec2)> = app
        .plugin_windows
        .iter()
        .filter_map(|target| {
            let panel = Panel::Plugin(*target);
            layout.floating.iter().find(|window| window.contains(&panel)).map(|window| (panel, window.rect.size()))
        })
        .collect();
    let cell = editors.iter().fold(egui::Vec2::ZERO, |cell, (_, size)| cell.max(*size)) + vec2(gap, gap);
    let columns = (((room.width() - gap) / cell.x.max(1.0)) as usize).max(1);
    let moves = editors.into_iter().enumerate().map(|(n, (panel, size))| {
        let at = room.min + vec2(gap, gap) + vec2((n % columns) as f32 * cell.x, (n / columns) as f32 * cell.y);
        Action::move_floating(panel, Rect::from_min_size(at, size))
    });
    let moves: Vec<Action<Panel>> = moves.collect();
    app.desk.apply(moves);
}

/// The script name part of `panel`: its window's id, `panel.<id>` and the like.
fn key_id(panel: Panel) -> String {
    match panel {
        Panel::Plugin(target) => format!("{}.{target:?}", panel.id()),
        _ => panel.id().to_string(),
    }
}

/// The tab title of each open panel; an editor whose target went has none.
fn titles(app: &LoopcraftApp) -> Vec<(Panel, String)> {
    let panels = VIEWED.into_iter().chain(app.plugin_windows.iter().map(|target| Panel::Plugin(*target)));
    panels.filter_map(|panel| title(app, panel).map(|title| (panel, title))).collect()
}

/// A panel's title: its name, then where in the project it is, each part after a chevron (the
/// arrangement the playlist shows and the pattern it places, the channel the piano roll edits);
/// a plugin editor's is `plugin::title`.
fn title(app: &LoopcraftApp, panel: Panel) -> Option<String> {
    let project = &app.session.project;
    match panel {
        Panel::Plugin(target) => plugin::title(app, target),
        Panel::Playlist => {
            let arrangement = project.arrangements.get(project.arrangement).map_or("", |a| a.name.as_str());
            let pattern = project.patterns.get(app.session.pattern).map_or("", |p| p.name.as_str());
            Some(format!("{} \u{2013} {arrangement} \u{203a} {pattern}", panel.title()))
        }
        Panel::PianoRoll => {
            let channel = project.channels.get(app.session.channel).map_or("", |c| c.name.as_str());
            Some(format!("{} \u{2013} {channel}", panel.title()))
        }
        Panel::Rack | Panel::Mixer | Panel::Browser => Some(panel.title().to_string()),
    }
}

/// What the dock reads of the panels: their titles, kept here so the spec revision moves only
/// when one changes.
#[derive(Clone, Debug, Default, PartialEq, PlainData)]
struct Specs {
    /// The tab title of each panel.
    titles: Vec<(Panel, String)>,
}

impl PanelSpecs<Panel> for Specs {
    fn spec(&self, panel: &Panel) -> PanelSpec {
        let title = self.titles.iter().find(|(titled, _)| titled == panel).map_or_else(String::new, |(_, title)| title.clone());
        match panel {
            Panel::Browser => browser::spec(),
            Panel::Playlist | Panel::PianoRoll => PanelSpec::new(title).limits(SizeLimits::at_least(vec2(LEFT_RESERVE, 0.0))),
            Panel::Rack | Panel::Mixer => PanelSpec::new(title).limits(SizeLimits::at_least(vec2(SIDE_LEAST, 0.0))),
            Panel::Plugin(_) => PanelSpec::new(title),
        }
    }

    fn permissions(&self, panel: &Panel) -> Permissions {
        permissions(panel)
    }
}

/// What one pass of the dock holds: the app, because a panel body needs it.
struct Bodies<'a> {
    app: &'a mut LoopcraftApp,
}

impl DockPanels<Panel> for Bodies<'_> {
    fn body(&mut self, panel: &Panel, ui: &mut Ui, _: &mut BodyCx<'_>) {
        let app = &mut *self.app;
        #[cfg(test)]
        crate::tests_stack::diag_probe(match panel {
            Panel::Playlist => "dock body playlist",
            Panel::PianoRoll => "dock body piano roll",
            Panel::Rack => "dock body rack",
            Panel::Mixer => "dock body mixer",
            Panel::Browser => "dock body browser",
            Panel::Plugin(_) => "dock body plugin",
        });
        match *panel {
            Panel::Playlist => shown_apart(ui, &mut |ui| playlist::show(app, ui)),
            Panel::PianoRoll => {
                shown_apart(ui, &mut |ui| piano::show(app, ui));
                // What the roll did to the notes itself, it has brought its selection in line with.
                app.piano.held.keep(&app.session.project);
            }
            Panel::Rack => shown_apart(ui, &mut |ui| rack::show(app, ui)),
            Panel::Mixer => shown_apart(ui, &mut |ui| mixer::show(app, ui)),
            Panel::Browser => shown_apart(ui, &mut |ui| browser::show(app, ui)),
            Panel::Plugin(target) => shown_apart(ui, &mut |ui| plugin::editor_body(app, ui, target)),
        }
    }

    fn group_header(&mut self, panels: &[Panel], active: usize, ui: &mut Ui, _: &mut BodyCx<'_>) {
        #[cfg(test)]
        crate::tests_stack::diag_probe("dock group header");
        let app = &mut *self.app;
        match panels.get(active) {
            Some(Panel::Playlist) => shown_apart(ui, &mut |ui| playlist::tools(app, ui)),
            Some(Panel::PianoRoll) => shown_apart(ui, &mut |ui| piano::tools(app, ui)),
            Some(Panel::Rack) => shown_apart(ui, &mut |ui| rack::tools(app, ui)),
            _ => {}
        }
    }

    fn header_place(&self, _: &[Panel], _: usize) -> HeaderPlace {
        HeaderPlace::end(TOOLS_SHARE)
    }

    fn source_key(&self, source: &SourceKind<Panel>) -> Option<Arc<str>> {
        match source {
            SourceKind::Tab(panel) => Some(format!("panel.{}.tab", key_id(*panel)).into()),
            SourceKind::WindowGrip(panel) => Some(format!("panel.{}.titlebar", key_id(*panel)).into()),
            SourceKind::Divider(DividerKind::ColumnEdge(Panel::Browser)) => Some(browser::DIVIDER_KEY.into()),
            _ => None,
        }
    }

    fn menu_key(&self, panel: &Panel) -> Option<Arc<str>> {
        Some(format!("panel.{}.menu", key_id(*panel)).into())
    }

    fn menu_rows_key(&self, panel: &Panel) -> Option<Arc<str>> {
        self.panel_key(panel)
    }

    fn panel_key(&self, panel: &Panel) -> Option<Arc<str>> {
        Some(format!("panel.{}", key_id(*panel)).into())
    }
}
