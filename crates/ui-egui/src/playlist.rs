//! The playlist: the pattern picker, the song's tracks with their headers and clip lanes, the bar
//! ruler, the marker and tempo lanes and the overview, on one time axis. The tool strip in the
//! panel's header ([`tools`]) picks what the pointer does in the lanes; the panel's own keys (the
//! clipboard, duplicate, crossfade, split, the cell cursor's moves) work while the focus is in it.
//!
//! Ctrl+drag on the ruler sets the loop region and Shift+drag selects time (a click with either
//! clears it); a right-click on the selected time opens its menu, anywhere else on the ruler it
//! adds a marker. An audio clip stretches with Shift on its end and slides what it plays under it
//! with Ctrl+Alt in its body.

use std::cell::Cell;
use std::sync::Arc;

use craft::behavior::ScrollPos;
use craft::behavior::geometry::SnapSuspend;
use craft::keymap::Mods;
use craft::time::{Tick, TimeRange};
use craft::timeline::ui::cell_cursor::{self, CellMove};
use craft::timeline::ui::stack::{LANE, Tracks};
use craft::timeline::ui::{
    AltWheel, ClipLane, ClipMenu, DivisionLook, DropHover, DropPreview, HeaderColumns, HeaderLayout, Overlay, RangeGrab, RulerSpan, TimeKeys,
    TimelineDropLayer, TimelineRow, TimelineRuler, TimelineRulerResponse, TimelineTool, TimelineView, TimelineWords, TopStrip, TrackRow, TrackStack,
};
use craft::timeline::{ClipId, FollowMode, SnapTargets, TimeDivisions, TimeView, TrackId, TrackInfo, TrackKind, ValueLineInfo, snap_floor};
use craft::ui::contract::overlay::Anchor;
use craft::ui::contract::{
    Bind, CollectionEvent, CollectionResponse, CommandSet, Commands as _, Entry, Props as _, Show as _, ShowCollection as _, ShowContainer as _, Sizing,
};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::menu::{Menu, MenuRow, menu_rows};
use craft::ui::runtime::commands::{CommandScope, CommandState, EditCommands};
use craft::ui::runtime::env::{Env, with_env};
use egui::{Pos2, Rect, Response, Ui, Vec2};
use loopcraft_engine::Held;
use loopcraft_project::{ClipSource, MAX_TICK, Project};
use serde_json::{Value, json};

use crate::grid::{self, MusicGrid};
use crate::widgets::built_apart;
use crate::{DragPayload, LoopcraftApp, markerlane, overview, tempolane};

pub(crate) use loopcraft_engine::views::Tool;

mod clips;
mod strip;
mod tracks;

/// The playlist panel's command scope: its own chords and the standard edit keys go to it while
/// the focus is inside it.
pub(crate) const SCOPE: CommandScope = CommandScope::new("playlist");

/// The points a tick of song is drawn across in a new playlist.
const ZOOM_AT_START: f64 = 0.165;

/// The ruler's sweeps: Ctrl (the platform's command key) drags the loop region, Shift the time
/// selection.
const SWEEPS: [(Mods, RulerSpan); 2] = [(Mods::CMD, RulerSpan::WorkArea), (Mods::SHIFT, RulerSpan::InOut)];

/// The selected time's menu: its rows' labels and the commands they run through
/// [`LoopcraftApp::time_command`]; an empty label is a separator.
const TIME_MENU: [(&str, &str); 11] = [
    ("Cut", "playlist.cutTime"),
    ("Copy", "playlist.copyTime"),
    ("Paste", "playlist.pasteTime"),
    ("Delete", "playlist.deleteTime"),
    ("", ""),
    ("Insert silence", "playlist.insertSilence"),
    ("Loop", "playlist.loopSelection"),
    ("Select clips", "playlist.selectClipsInTime"),
    ("Zoom", "playlist.zoomSelection"),
    ("", ""),
    ("Deselect", "playlist.selectTime"),
];

/// The playlist's own chords, taken in [`SCOPE`]. Ctrl is the platform's command key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, CommandSet)]
#[command(prefix = "playlist", scope = "playlist")]
enum PlaylistCommand {
    #[command(label = "Duplicate selected clips", default = "Cmd+D", default = "Cmd+B")]
    DuplicateSelected,
    #[command(label = "Crossfade selected clips", default = "Cmd+F")]
    CrossfadeSelected,
    #[command(label = "Split selected clips at the playhead", default = "Cmd+E")]
    SplitSelected,
    #[command(label = "Paste time at the playhead", default = "Cmd+Shift+V")]
    PasteTimeHere,
    #[command(label = "Move clips a cell earlier", default = "Alt+ArrowLeft")]
    NudgeEarlier,
    #[command(label = "Move clips a cell later", default = "Alt+ArrowRight")]
    NudgeLater,
    #[command(label = "Move clips a bar earlier", default = "Cmd+Alt+ArrowLeft")]
    NudgeBarEarlier,
    #[command(label = "Move clips a bar later", default = "Cmd+Alt+ArrowRight")]
    NudgeBarLater,
    #[command(label = "Move clips a track up", default = "Alt+ArrowUp")]
    NudgeUp,
    #[command(label = "Move clips a track down", default = "Alt+ArrowDown")]
    NudgeDown,
    #[command(label = "Lengthen clips by a cell", default = "Equal", default = "Shift+Equal")]
    Lengthen,
    #[command(label = "Shorten clips by a cell", default = "Minus")]
    Shorten,
}

impl PlaylistCommand {
    const ALL: [PlaylistCommand; 12] = [
        PlaylistCommand::DuplicateSelected,
        PlaylistCommand::CrossfadeSelected,
        PlaylistCommand::SplitSelected,
        PlaylistCommand::PasteTimeHere,
        PlaylistCommand::NudgeEarlier,
        PlaylistCommand::NudgeLater,
        PlaylistCommand::NudgeBarEarlier,
        PlaylistCommand::NudgeBarLater,
        PlaylistCommand::NudgeUp,
        PlaylistCommand::NudgeDown,
        PlaylistCommand::Lengthen,
        PlaylistCommand::Shorten,
    ];
}

/// The standard edit commands the panel takes for its clips.
const EDITS: [EditCommands; 5] = [EditCommands::Cut, EditCommands::Copy, EditCommands::Paste, EditCommands::SelectAll, EditCommands::Delete];

/// A command the panel's scope took this pass.
#[derive(Clone)]
enum Fired {
    Edit(EditCommands),
    Own(PlaylistCommand),
    /// An edit command the panel does not handle (Undo, Redo): the app's, as fired.
    App(craft::ui::runtime::commands::Fired),
}

/// The track menu while it is open: the track, where it hangs, and whether it opened from the
/// colour strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TrackMenu {
    /// The track's index.
    pub track: usize,
    /// Where the menu hangs.
    pub at: Rect,
    /// It opened from the colour strip.
    pub colour: bool,
}

/// The clip menu while it is open: the clip, the song position it was opened at and where it hangs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ClipMenuAt {
    /// The clip's index.
    pub clip: usize,
    /// The song position the menu was opened at.
    pub at: Tick,
    /// Where the menu hangs.
    pub rect: Rect,
}

/// What the playlist keeps between passes.
pub(crate) struct View {
    /// The time axis, bound to the timeline and its overview.
    pub view: TimeView,
    /// The keyboard's cell cursor: a time and a track (`TrackId` is the track's index).
    pub cursor: (Tick, TrackId),
    /// How far the tracks are scrolled down (`TrackStack::scroll`).
    pub track_scroll: ScrollPos,
    /// The automation clip a click on the grid places, instead of the selected pattern.
    pub source: Option<usize>,
    /// Selected clip indexes, valid for the clips of the project `held` keeps.
    pub selected: Vec<usize>,
    /// The key of the clip move or trim in progress, and how far it has been applied (ticks, tracks).
    pub dragged: Option<(String, i64, i64)>,
    /// The key of the Alt+wheel turn over a track header in progress, and the pointed track's height when it began.
    pub turn: Option<(String, f32)>,
    /// The project whose clips the selection names: kept by the commands that leave the clips in
    /// their places ([`LoopcraftApp::clip_command`]), so that anything else that changes the
    /// clips (a delete, an undo, a command from elsewhere) lets the selection go.
    held: Held,
    /// Where a selection made with Shift and the cell cursor began (a tick and a track).
    anchor: Option<(u32, usize)>,
    /// The open track menu.
    pub track_menu: Option<TrackMenu>,
    /// The open clip menu.
    pub clip_menu: Option<ClipMenuAt>,
    /// Where the selected time's menu hangs while it is open.
    time_menu: Option<Pos2>,
}

impl Default for View {
    fn default() -> Self {
        View {
            view: TimeView::new(Tick::ZERO, ZOOM_AT_START / grid::tick(1.0).seconds()),
            cursor: (Tick::ZERO, TrackId(0)),
            track_scroll: ScrollPos::default(),
            source: None,
            selected: Vec::new(),
            dragged: None,
            turn: None,
            held: Held::default(),
            anchor: None,
            track_menu: None,
            clip_menu: None,
            time_menu: None,
        }
    }
}

impl View {
    /// The first tick the grid shows.
    pub fn scroll(&self) -> f32 {
        grid::app_tick(self.view.start)
    }

    /// Points a tick.
    pub fn px_per_tick(&self) -> f32 {
        (self.view.points_per_second * grid::tick(1.0).seconds()) as f32
    }
}

impl LoopcraftApp {
    /// Runs a command that leaves the clips in place or adds some, keeping the selection: on the
    /// clips the command reports having made, else where it was.
    pub(crate) fn clip_command(&mut self, command: &str, params: Value) -> Option<Value> {
        let result = self.exec(command, params)?;
        // New clips go to the end of the list, so the selected indexes still hold.
        self.playlist.held.keep(&self.session.project);
        if let Some(made) = result["clips"].as_array() {
            self.playlist.selected = made.iter().filter_map(Value::as_u64).map(|i| i as usize).collect();
        }
        Some(result)
    }

    /// Places the picker's choice (the selected pattern, or an automation clip) on a track.
    pub(crate) fn place_clip(&mut self, track: usize, start: u32, drag: Option<&str>) -> Option<usize> {
        let mut params = json!({"track": track, "start": start});
        if let Some(automation) = self.playlist.source {
            params["automation"] = json!(automation);
        }
        if let Some(key) = drag {
            params["drag"] = json!(key);
        }
        self.clip_command("playlist.addClip", params)?["clip"].as_u64().map(|i| i as usize)
    }

    /// Runs a command on the selected time. One that takes time out of the song renumbers the
    /// clips, so the clip selection goes; the others keep it, or hand over the clips they name.
    pub(crate) fn time_command(&mut self, command: &str) {
        if matches!(command, "playlist.cutTime" | "playlist.deleteTime") {
            self.playlist.selected.clear();
        }
        self.clip_command(command, json!({}));
    }
}

/// What `playlist.crossfade` is asked to cross over: one clip with its neighbours, or several with each other.
pub(super) fn crossing(clips: &[usize]) -> Value {
    if let [one] = clips { json!({"clip": one}) } else { json!({"clips": clips}) }
}

pub(crate) fn clip_name(project: &Project, source: &ClipSource) -> (String, [u8; 3]) {
    match source {
        ClipSource::Pattern { index } => project.patterns.get(*index).map_or(("?".into(), [90, 90, 90]), |p| (p.name.clone(), p.color)),
        ClipSource::Audio { channel } => project.channels.iter().find(|c| c.id == *channel).map_or(("?".into(), [90, 90, 90]), |c| (c.name.clone(), c.color)),
        ClipSource::Automation { index } => project.automation.get(*index).map_or(("?".into(), [90, 90, 90]), |a| (a.name.clone(), a.color)),
    }
}

/// Framework time of song position `t`.
fn at(t: u32) -> Tick {
    grid::tick(t as f32)
}

/// The song position of framework time `t`, held to the ticks a clip can have.
fn ticks(t: Tick) -> u32 {
    grid::app_tick(t).round().clamp(0.0, MAX_TICK as f32) as u32
}

/// Slip's chord, Ctrl+Alt (Ctrl is the platform's command key): held over a clip's body, it slides
/// what the clip plays under it.
const SLIP: Mods = Mods { cmd: true, alt: true, ..Mods::NONE };

/// The lane for the strip's `tool`: the slicer cuts, the others select and move. Stretch (Shift on
/// an end) and Slip ([`SLIP`] in the body) are modifiers of the pointer tools, and tools of the
/// lane, which takes them at its own press; Slip's chord is the more specific, so it goes first.
fn with_tool<'a>(lane: ClipLane<'a>, tool: Tool) -> ClipLane<'a> {
    match tool {
        Tool::Slice => lane.tool(TimelineTool::Razor),
        Tool::Draw | Tool::Select => {
            lane.tool(TimelineTool::Selection).modifier_tool(SLIP, TimelineTool::Slip).modifier_tool(Mods::SHIFT, TimelineTool::RateStretch)
        }
        _ => lane.tool(TimelineTool::Selection),
    }
}

/// The clips on `track` at `tick` (frozen originals left out), with the groups they are in.
fn clips_at(project: &Project, track: usize, tick: u32) -> Vec<usize> {
    let under = project.clips.iter().enumerate().filter(|(_, c)| !c.frozen_original() && c.track == track && (c.start..c.end()).contains(&tick));
    loopcraft_engine::workspace::grouped(project, under.map(|(i, _)| i).collect())
}

/// The playlist panel's header controls: the tool strip and the pattern picker's switches.
pub(crate) fn tools(app: &mut LoopcraftApp, ui: &mut Ui) {
    strip::tools(app, ui);
}

/// The playlist panel's body: the picker beside the overview, the ruler, the marker and tempo
/// lanes and the tracks, in the panel's command scope.
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui) {
    let project = app.session.project.clone();
    // The selection names clips by index: it holds only while no clip left or changed place.
    if app.playlist.held.stale(&project, |then, now| then.clips == now.clips) {
        app.playlist.selected.clear();
        app.playlist.clip_menu = None;
    }
    // Patterns ▸ Select in playlist: the engine names the clips, the selection is kept here.
    if let Some(clips) = app.session.view.composer.select.take() {
        app.playlist.selected = clips;
    }
    app.playlist.source = app.playlist.source.filter(|i| *i < project.automation.len());

    let bar = project.bar_ticks();
    let divisions: Arc<dyn TimeDivisions> = Arc::new(MusicGrid::song(&project, app.session.view.snap));
    let platform = craft::keymap::egui::platform(ui.ctx());
    let mods = craft::ui::runtime::pointer::mods(ui.ctx());
    let mut targets = SnapTargets::new();
    targets.grid(Arc::clone(&divisions));
    // Alt takes edits off the grid.
    targets.suspend(SnapSuspend::Alt.is_held(mods, platform));
    let tool = app.session.view.arrange.tool;

    // In pattern mode the playlist shows no playhead.
    let song_mode = app.session.song_mode;
    let song_tick = app.transport.tick as u32;
    let playhead = song_mode.then(|| at(song_tick));
    let follow = if song_mode && app.session.record.auto_scroll { FollowMode::Page } else { FollowMode::None };
    let playing = app.transport.playing;
    let end = at(project.song_len().saturating_add(bar.saturating_mul(8)));
    let show_range = app.session.view.arrange.show.take().map(|(from, to)| TimeRange::from_bounds(at(from), at(to.max(from.saturating_add(1)))));
    let lane_on = app.session.view.arrange.tempo_lane;
    let marks = markerlane::shown(&project, lane_on);
    let time = app.session.view.arrange.time;
    let in_out = time.map_or((None, None), |(from, to)| (Some(at(from)), Some(at(to) - at(1))));
    let loop_range = app.session.loop_range.map(|(from, to)| TimeRange::from_bounds(at(from), at(to)));
    let selection: Vec<ClipId> = app.playlist.selected.iter().map(|i| ClipId(*i as u64)).collect();
    let track_rows = tracks::rows(&project, app.session.view.arrange.armed);
    let infos: Vec<TrackInfo<'_>> = track_rows.infos();
    let rows: Vec<TrackId> = infos.iter().map(|track| track.id).collect();
    let cursor_before = app.playlist.cursor;

    // Where a drop would land: the grid line under the pointer over a lane, else (over a header)
    // the playhead in song mode or the song's start.
    let landing: Cell<Option<(usize, u32)>> = Cell::new(None);
    let rule = |hover: &DropHover<'_, DragPayload>| -> Option<DropPreview> {
        let track = hover.track?;
        let start = if hover.in_lane {
            ticks(hover.at)
        } else if song_mode {
            song_tick
        } else {
            0
        };
        hover.payload.on_playlist(track.0 as usize, start)?;
        landing.set(Some((track.0 as usize, start)));
        Some(DropPreview::outline(track, TimeRange::from_bounds(at(start), at(start.saturating_add(bar)))))
    };

    let mut fired: Vec<Fired> = Vec::new();
    let mut stack_out: Option<CollectionResponse<TrackId, craft::timeline::ui::stack::TrackEvent>> = None;
    let mut ruler_out: Option<TimelineRulerResponse> = None;
    let mut dropped: Option<craft::timeline::ui::TimelineDrop<DragPayload>> = None;
    let mut view = app.playlist.view;
    let mut cursor = app.playlist.cursor;
    let mut scroll = app.playlist.track_scroll;
    let overlay = Overlay::default();

    with_env(
        ui,
        |overrides| {
            overrides.values.set(HeaderLayout::NameAbove);
        },
        |ui| {
            let words = Env::of(ui).words::<TimelineWords>();
            let header = HeaderColumns::measure(ui, &infos, None, 0.0);
            built_apart(|| Stack::new().sizing(Sizing::Fill).command_scope(SCOPE)).show(ui, |ui, cx| {
                built_apart(|| Row::new().sizing(Sizing::Fill)).show(ui, |ui, _| {
                    strip::picker(app, ui, &project);
                    built_apart(|| Stack::new().sizing(Sizing::Fill)).show(ui, |ui, _| {
                        #[cfg(test)]
                        crate::tests_stack::diag_probe("playlist timeline stack body");
                        overview::show(app, ui, &project, (ui.available_width() - header.extent()).max(0.0));
                        // The overview may have moved the view: the timeline starts from where it left it.
                        (view, cursor, scroll) = (app.playlist.view, app.playlist.cursor, app.playlist.track_scroll);
                        let timeline = built_apart(|| {
                            let timeline = TimelineView::new("Playlist", Bind::bound(&mut view), grid::format(), end)
                                .lanes()
                                .header_extent(header.extent())
                                .divisions(Arc::clone(&divisions))
                                .division_look(DivisionLook::Phrases)
                                .alt_wheel(AltWheel::Pane)
                                .time_keys(TimeKeys::Cells)
                                .follow(follow, playing, playhead)
                                .overlay(&overlay)
                                .track_key("playlist.grid");
                            match show_range {
                                Some(range) => timeline.show_range(range),
                                None => timeline,
                            }
                        });
                        timeline.show(ui, |ui, _| {
                            #[cfg(test)]
                            crate::tests_stack::diag_probe("playlist timeline body");
                            TopStrip::new(header.extent()).show(ui, |ui, _| {
                                Stack::new().show(ui, |_, _| {});
                                Stack::new().fill_width().show(ui, |ui, _| {
                                    let mut ruler = TimelineRuler::new("Song position", Bind::given(playhead.unwrap_or(Tick::ZERO)))
                                        .hide_playhead(playhead.is_none())
                                        .automation_key("playlist.ruler")
                                        .sweeps(&SWEEPS)
                                        .snap(&targets)
                                        .in_out(in_out);
                                    if let Some(range) = loop_range {
                                        ruler = ruler.work_area(range);
                                    }
                                    ruler_out = Some(ruler.show(ui));
                                    if !marks.is_empty() {
                                        markerlane::show(app, ui, &project, &marks);
                                    }
                                    if lane_on {
                                        tempolane::show(app, ui, &project);
                                    }
                                });
                            });
                            let datas: Vec<clips::ClipLaneData> = (0..infos.len()).map(|track| clips::lane_data(app, &project, track)).collect();
                            let lanes: Vec<_> = datas.iter().map(|data| (data.clips(), data.content())).collect();
                            // Closures of a concrete type (no drop code), so the rows can borrow them for the data's own borrow.
                            let lines: Vec<_> = datas.iter().map(|data| move |id| data.line_of(id)).collect();
                            let source = Tracks::new(&infos);
                            let columns = header.for_tracks(&infos);
                            let stack = built_apart(|| {
                                TrackStack::new("Tracks", &columns, &words)
                                    .tracks(&infos)
                                    .scroll(Bind::bound(&mut scroll))
                                    .cursor(Bind::bound(&mut cursor))
                                    .automation_key("playlist.tracks")
                            });
                            let out = stack.show_items(ui, &source, &mut |key, icx| {
                                let row = infos.iter().position(|track| track.id == *key).unwrap_or(0);
                                let (clips, content) = &lanes[row];
                                let lane = with_tool(ClipLane::new(clips), tool)
                                    .track(*key)
                                    .snap(Some(&targets))
                                    .selection(&selection)
                                    .panel_key(Some("playlist"))
                                    .clip_menu(ClipMenu::NameBand)
                                    .content(content.clone())
                                    .lines(&lines[row], None);
                                TrackRow::new(&infos[row], icx.cells().to_vec(), lane, false, false).automation_key(format!("playlist.track{row}"))
                            });
                            // The rows as they were laid out, for the drop layer and the view's overlay.
                            let area = out.response.rect;
                            let shown: Vec<TimelineRow> = out
                                .shown
                                .iter()
                                .filter_map(|row| {
                                    let lane = row.cells.iter().find(|(column, _)| *column == LANE)?.1;
                                    let kind = infos.iter().find(|track| track.id == row.key).map_or(TrackKind::Audio, |track| track.kind);
                                    Some(TimelineRow::new(row.key, kind, row.rect, row.rect.intersect(area), lane.left()))
                                })
                                .collect();
                            overlay.panes(area, shown.first().map_or(area.left() + header.extent(), |row| row.lane_left));
                            let layer = TimelineDropLayer::new(&rule, area, &shown, &targets, &overlay).show(ui);
                            #[cfg(test)]
                            {
                                let test = "a_browser_item_dropped_on_a_track_header_lands_on_that_track_at_the_playhead";
                                let ours = std::thread::current().name().is_some_and(|name| name.ends_with(test));
                                let carried = ours && craft::ui::runtime::drag::active::<DragPayload>(ui.ctx()).is_some();
                                if ours && (carried || layer.drop.is_some() || landing.get().is_some()) {
                                    eprintln!(
                                        "DIAG {test}: carried {carried}, drop {}, landing {:?}, area {area:?}, rows {}, pointer {:?}",
                                        layer.drop.is_some(),
                                        landing.get(),
                                        shown.len(),
                                        ui.ctx().pointer_latest_pos()
                                    );
                                }
                            }
                            // A release goes to one run of the body.
                            if layer.drop.is_some() {
                                dropped = layer.drop;
                            }
                            stack_out = Some(out);
                        });
                        app.playlist.view = view;
                    });
                });
                // Taken once whichever run of the body takes it, after the tracks showed, so a paste
                // reads the row under the pointer of this pass.
                for command in PlaylistCommand::ALL {
                    cx.publish(command, CommandState::new().enabled(true));
                }
                for command in EDITS {
                    cx.publish(command, CommandState::new().enabled(true));
                }
                while let Some((command, _)) = cx.take_command::<PlaylistCommand>() {
                    fired.push(Fired::Own(command));
                }
                while let Some((command, taken)) = cx.take_command::<EditCommands>() {
                    fired.push(if EDITS.contains(&command) { Fired::Edit(command) } else { Fired::App(taken) });
                }
            });
        },
    );
    (app.playlist.view, app.playlist.cursor, app.playlist.track_scroll) = (view, cursor, scroll);

    let hovered = stack_out.as_ref().and_then(|out| out.hovered).map(|track| track.0 as usize);
    let stack_response = stack_out.as_ref().map(|out| out.response.clone());
    if let Some(out) = stack_out {
        lane_events(app, &project, out, mods.shift);
    }
    if cursor_before != app.playlist.cursor {
        cursor_moved(app, &project, cursor_before, &*divisions, mods);
    }
    let ruler_response = ruler_out.as_ref().map(|ruler| ruler.playhead.response.clone());
    if let Some(ruler) = ruler_out {
        ruler_events(app, ui, ruler, &targets);
    }
    for command in fired {
        run(app, &project, command, hovered, (&*divisions, &rows));
    }
    if let (Some(drop), Some((track, start))) = (dropped, landing.get())
        && let Some((command, params)) = drop.payload.on_playlist(track, start)
    {
        app.exec(command, params);
    }
    menus(app, ui, &project, stack_response.as_ref(), ruler_response.as_ref());
}

/// Hands each track's event to the header and lane hosts, and takes the cell cursor's Enter and
/// Insert and the stack's menu requests.
fn lane_events(app: &mut LoopcraftApp, project: &Project, out: CollectionResponse<TrackId, craft::timeline::ui::stack::TrackEvent>, shift: bool) {
    for event in out.events {
        match event {
            CollectionEvent::Item(track, event) => {
                let row = track.0 as usize;
                tracks::events(app, project, &event, row);
                clips::events(app, project, &event, row, shift);
                // Enter and Insert on the cell cursor select the clips under it, else place the
                // picker's choice there.
                if let Some(t) = event.activate_at {
                    let under = clips_at(project, row, ticks(t));
                    if under.is_empty() {
                        app.playlist.selected.clear();
                        app.place_clip(row, ticks(t), None);
                    } else {
                        app.playlist.selected = under;
                    }
                }
            }
            CollectionEvent::Toggle(edit) => tracks::toggled(app, project, &edit),
            CollectionEvent::ContextMenu(request) => {
                let at = request.pointer.unwrap_or(request.at);
                app.playlist.track_menu = Some(TrackMenu { track: request.key.0 as usize, at: Rect::from_min_size(at, Vec2::ZERO), colour: false });
            }
            _ => {}
        }
    }
}

/// The cell cursor moved from `before` by a key: with Shift it selects the clips between where the
/// selection began and where it stands; without, a selection made that way lets go.
fn cursor_moved(app: &mut LoopcraftApp, project: &Project, before: (Tick, TrackId), divisions: &dyn TimeDivisions, mods: Mods) {
    let (tick, track) = (ticks(app.playlist.cursor.0), app.playlist.cursor.1.0 as usize);
    if mods.shift {
        let from = *app.playlist.anchor.get_or_insert((ticks(before.0), before.1.0 as usize));
        let cell = ticks(divisions.cell_at(app.playlist.cursor.0).duration).max(1);
        let (first, last, rows) = (from.0.min(tick), from.0.max(tick).saturating_add(cell), from.1.min(track)..=from.1.max(track));
        let inside = project.clips.iter().enumerate().filter(|(_, c)| !c.frozen_original() && rows.contains(&c.track) && c.start < last && c.end() > first);
        app.playlist.selected = loopcraft_engine::workspace::grouped(project, inside.map(|(i, _)| i).collect());
    } else if app.playlist.anchor.take().is_some() {
        app.playlist.selected.clear();
    }
}

/// The ruler's sweeps, clicks, scrub and right-click.
fn ruler_events(app: &mut LoopcraftApp, ui: &Ui, ruler: TimelineRulerResponse, targets: &SnapTargets) {
    // A plain press scrubs, to the grid line at or before the pointer.
    if let Some(t) = ruler.playhead.events.value() {
        app.exec("transport.seek", json!({"tick": ticks(snap_floor(targets, *t))}));
    }
    if let Some(range) = ruler.work_area.as_ref().and_then(|event| event.value()) {
        let (from, to) = (ticks(range.start), ticks(range.end()));
        // A sweep that has not left its start sets nothing.
        if from != to {
            app.exec("transport.loop", json!({"start": from.min(to), "end": from.max(to)}));
        }
    }
    let swept = ruler.in_out.as_ref().and_then(|event| event.value()).filter(|band| band.grab == RangeGrab::Sweep).map(|band| band.range);
    if let Some(range) = swept {
        let (from, to) = (ticks(range.start), ticks(range.end()));
        if from != to {
            app.exec("playlist.selectTime", json!({"start": from.min(to), "end": from.max(to)}));
        }
    }
    match ruler.sweep_click {
        Some((RulerSpan::WorkArea, _)) => drop(app.exec("transport.clearLoop", json!({}))),
        Some((RulerSpan::InOut, _)) => drop(app.exec("playlist.selectTime", json!({}))),
        _ => {}
    }
    // A right-click on the selected time opens its menu; anywhere else it drops a marker.
    if let Some(t) = ruler.context {
        let tick = ticks(t);
        let on_time = app.session.view.arrange.time.is_some_and(|(from, to)| tick >= from && tick < to);
        if on_time {
            let rect = ruler.playhead.response.rect;
            app.playlist.time_menu = Some(craft::ui::runtime::pointer::hover_point_in(ui.ctx(), rect).unwrap_or(rect.center()));
        } else {
            app.exec("marker.add", json!({"tick": ticks(snap_floor(targets, t))}));
        }
    }
}

/// Runs a command the panel's scope took. `hovered` is the row under the pointer; `rows` are the
/// tracks in the cursor's order.
fn run(app: &mut LoopcraftApp, project: &Project, command: Fired, hovered: Option<usize>, (divisions, rows): (&dyn TimeDivisions, &[TrackId])) {
    let group = app.playlist.selected.clone();
    let has_time = app.session.view.arrange.time.is_some();
    let (cursor_tick, cursor_track) = (ticks(app.playlist.cursor.0), app.playlist.cursor.1.0 as usize);
    // What the keys that move and lengthen clips take: the selection, else the clips under the cursor.
    let taken = if group.is_empty() { clips_at(project, cursor_track, cursor_tick) } else { group.clone() };
    let playhead = app.transport.tick as u32;
    match command {
        Fired::Edit(EditCommands::SelectAll) => app.playlist.selected = (0..project.clips.len()).collect(),
        Fired::Edit(EditCommands::Delete) => {
            app.playlist.selected.clear();
            if !group.is_empty() {
                app.exec("playlist.removeClips", json!({"clips": group}));
            } else if has_time {
                app.time_command("playlist.deleteTime");
            } else if !taken.is_empty() {
                app.exec("playlist.removeClips", json!({"clips": taken}));
            }
        }
        Fired::Edit(edit @ (EditCommands::Cut | EditCommands::Copy)) => {
            let (clips, of_time) = if edit == EditCommands::Cut { ("cut", "cut") } else { ("copy", "copy") };
            if !group.is_empty() {
                app.exec(&format!("playlist.{clips}Clips"), json!({"clips": group}));
            } else if has_time {
                app.time_command(&format!("playlist.{of_time}Time"));
            }
        }
        // The clips land at the playhead, on the first selected clip's track, else the one under
        // the pointer, else the cursor's.
        Fired::Edit(EditCommands::Paste) => {
            let first = group.first().and_then(|first| project.clips.get(*first)).map(|c| c.track);
            let track = first.or(hovered).unwrap_or(cursor_track);
            app.clip_command("playlist.pasteClips", json!({"at": app.transport.tick, "track": track}));
        }
        Fired::Edit(_) => {}
        Fired::App(taken) => app.run_fired(&taken),
        // The copies follow the span the selection covers, and take the selection.
        Fired::Own(PlaylistCommand::DuplicateSelected) if !group.is_empty() => drop(app.clip_command("playlist.duplicateClips", json!({"clips": group}))),
        Fired::Own(PlaylistCommand::CrossfadeSelected) if !group.is_empty() => drop(app.clip_command("playlist.crossfade", crossing(&group))),
        Fired::Own(PlaylistCommand::SplitSelected) if !group.is_empty() => {
            drop(app.clip_command("playlist.split", json!({"clips": group, "tick": playhead})));
        }
        Fired::Own(PlaylistCommand::PasteTimeHere) => app.time_command("playlist.pasteTime"),
        Fired::Own(own @ (PlaylistCommand::Lengthen | PlaylistCommand::Shorten)) => {
            // A grid of single ticks lengthens by a beat.
            let cell = match ticks(divisions.cell_at(app.playlist.cursor.0).duration) {
                0 | 1 => project.beat_ticks(),
                cell => cell,
            };
            let by = if own == PlaylistCommand::Shorten { -i64::from(cell) } else { i64::from(cell) };
            // One command for every clip: one press is one undo step.
            if !taken.is_empty() {
                app.clip_command("playlist.setClip", json!({"clips": taken, "dlen": by, "least": cell}));
            }
        }
        Fired::Own(own) => {
            let step = match own {
                PlaylistCommand::NudgeEarlier => CellMove::Prev,
                PlaylistCommand::NudgeLater => CellMove::Next,
                PlaylistCommand::NudgeBarEarlier => CellMove::PrevMajor,
                PlaylistCommand::NudgeBarLater => CellMove::NextMajor,
                PlaylistCommand::NudgeUp => CellMove::Up,
                PlaylistCommand::NudgeDown => CellMove::Down,
                _ => return,
            };
            let (to, row) = cell_cursor::step(app.playlist.cursor.0, app.playlist.cursor.1, step, divisions, rows);
            let (dstart, dtrack) = (i64::from(ticks(to)) - i64::from(cursor_tick), row.0 as i64 - cursor_track as i64);
            // Clips that cannot go there stay, and the cursor with them.
            if !taken.is_empty() && app.clip_command("playlist.moveClips", json!({"clips": taken, "dstart": dstart, "dtrack": dtrack})).is_none() {
                return;
            }
            app.playlist.selected = taken;
            app.playlist.cursor = (to, row);
        }
    }
}

/// The open track, clip and time menus, each hung from what it opened over and let go of when it
/// closes.
fn menus(app: &mut LoopcraftApp, ui: &mut Ui, project: &Project, stack: Option<&Response>, ruler: Option<&Response>) {
    if let (Some(menu), Some(opener)) = (app.playlist.track_menu, stack) {
        let mut open = true;
        let shown = Menu::context("Track", opener)
            .automation_key(format!("playlist.track{}.menu", menu.track))
            .anchor(Anchor::Rect(menu.at))
            .open(Bind::bound(&mut open))
            .show(ui, |ui, _| tracks::menu(app, ui, project, menu.track));
        if !open || shown.output.closed.is_some() {
            app.playlist.track_menu = None;
        }
    }
    if let (Some(menu), Some(opener)) = (app.playlist.clip_menu, stack) {
        let mut open = true;
        let shown = Menu::context("Clip", opener)
            .automation_key("playlist.menu")
            .anchor(Anchor::Rect(menu.rect))
            .open(Bind::bound(&mut open))
            .show(ui, |ui, _| clips::menu(app, ui, project, menu.clip, menu.at));
        if !open || shown.output.closed.is_some() {
            app.playlist.clip_menu = None;
        }
    }
    if let (Some(point), Some(opener)) = (app.playlist.time_menu, ruler) {
        let rows: Vec<MenuRow<&'static str>> = TIME_MENU
            .iter()
            .map(|(label, command)| match *label {
                "" => MenuRow::Entry(Entry::separator()),
                label => MenuRow::Entry(Entry::new(*command, label).key(crate::widgets::menu_id(label))),
            })
            .collect();
        let mut open = true;
        let shown = Menu::context("Selected time", opener)
            .automation_key("playlist.ruler.menu")
            .anchor(Anchor::Point(point))
            .open(Bind::bound(&mut open))
            .show(ui, |ui, _| menu_rows(ui, &rows));
        if !open || shown.output.closed.is_some() {
            app.playlist.time_menu = None;
        }
        if let Some(command) = shown.inner.flatten() {
            app.playlist.time_menu = None;
            app.time_command(command);
        }
    }
}

#[cfg(test)]
mod tests {
    use egui::{Pos2, vec2};
    use loopcraft_engine::Session;
    use loopcraft_project::FadeCurve;

    use super::*;
    use crate::rig::Rig;

    /// The automation key of clip `i`: the lane keys a clip `<panel>.clip.<id>` under its
    /// `panel_key`, and the clip's id is its index.
    fn clip_key(i: usize) -> String {
        format!("playlist.clip.{i}")
    }

    /// A key pressed with `modifiers` held (`"shift"`, `"ctrl"`, `"alt"`).
    fn press(rig: &mut Rig, key: &str, modifiers: &[&str]) {
        let mut params = json!({"key": key});
        for held in modifiers {
            params[*held] = json!(true);
        }
        rig.send("ui.key", params);
    }

    /// A drag from `from` by `by` with `modifiers` held.
    fn drag_with(rig: &mut Rig, from: Pos2, by: Vec2, modifiers: &[&str]) {
        let mut params = json!({"from": [from.x, from.y], "to": [from.x + by.x, from.y + by.y]});
        for held in modifiers {
            params[*held] = json!(true);
        }
        rig.send("ui.drag", params);
    }

    /// Types `value` into the hosted dialog's number field `field`.
    fn type_into(rig: &mut Rig, field: &str, value: f64) {
        let key = format!("piano.dialog.{field}");
        assert!(rig.has(&key), "no '{key}' in the dialog: {:?}", rig.keys("piano.dialog"));
        rig.click(&key);
        press(rig, "A", &["ctrl"]);
        rig.text(&value.to_string());
        rig.key("Enter");
    }

    /// The control `key`, which must be on screen.
    fn on_screen(rig: &Rig, key: &str) -> Rect {
        assert!(rig.has(key), "no '{key}' on screen: {:?}", rig.keys("playlist."));
        rig.rect(key)
    }

    fn clips(rig: &Rig) -> Vec<(usize, u32, u32, u32)> {
        rig.app().session.project.clips.iter().map(|c| (c.track, c.start, c.len, c.offset)).collect()
    }

    /// The clipboard keys inside the playlist's scope, and the selection that rides out a drag of
    /// its own clip and an edit of something else but lets go when the clips change behind it.
    #[test]
    fn edges_resize_the_ruler_selects_time_and_the_clipboard_keys_work_on_clips() {
        let mut session = Session::default();
        session.view.browser = false;
        session.execute("playlist.addClip", &json!({"start": 384})).unwrap();
        let mut rig = Rig::with(session, 1.0 / 60.0);
        let beat = rig.app().playlist.px_per_tick() * 96.0;

        // Copy and paste are the playlist's: the copy lands at the playhead and is selected.
        assert!(rig.has("playlist.tool.select"));
        rig.click("playlist.tool.select");
        on_screen(&rig, &clip_key(0));
        rig.click(&clip_key(0));
        press(&mut rig, "C", &["ctrl"]);
        press(&mut rig, "V", &["ctrl"]);
        assert_eq!((clips(&rig), rig.app().playlist.selected.clone()), (vec![(0, 384, 384, 0), (0, 0, 384, 0)], vec![1]));
        press(&mut rig, "B", &["ctrl"]);
        let after = clips(&rig);
        assert_eq!((after.len(), after[2], rig.app().playlist.selected.clone()), (3, (0, 384, 384, 0), vec![2]), "Ctrl+B duplicates to the right");
        press(&mut rig, "X", &["ctrl"]);
        assert_eq!(clips(&rig).len(), 2, "Ctrl+X takes the selected clip away");

        // The selection names clips by their place: it rides out a drag of its own clip and an
        // edit of something else.
        rig.click(&clip_key(0));
        let selected = rig.app().playlist.selected.clone();
        let middle = on_screen(&rig, &clip_key(0)).center();
        rig.drag(middle, middle + vec2(beat, 0.0));
        let (dragged, moved) = (rig.app().playlist.selected.clone(), clips(&rig)[0].1);
        rig.run("mixer.set", json!({"insert": 1, "volume": 0.5}));
        assert_eq!((selected, dragged, rig.app().playlist.selected.clone(), moved), (vec![0], vec![0], vec![0], 480));
        // When the clips change behind the playlist (one goes and another comes, which leaves as
        // many as before) it lets go of them.
        rig.run("playlist.removeClip", json!({"clip": 0}));
        rig.run("playlist.addClip", json!({"start": 1536}));
        assert!(rig.app().session.project.clips.len() == 2 && rig.app().playlist.selected.is_empty());
    }

    /// What the host decides for an audio clip: stretch and slip from the modifiers, the handles'
    /// commands, crossfade, split, and the dialog its menu opens.
    #[test]
    fn an_audio_clip_is_stretched_slipped_faded_and_crossed_over_by_hand() {
        let mut session = Session::default();
        session.view.browser = false;
        // Ten seconds of a tone: 2080 ticks at 130 BPM.
        let tone = (0..80_000).map(|i| (i as f32 * 0.05).sin() * 0.4).collect();
        session.add_sample("take.wav", loopcraft_dsp::AudioBuffer { sample_rate: 8000, channels: vec![tone] });
        let channel = session.execute("channel.add", &json!({"kind": "sampler", "sample": "take.wav"})).unwrap()["channel"].clone();
        session.execute("playlist.addClip", &json!({"audio": channel, "start": 384, "len": 768})).unwrap();
        let mut rig = Rig::with(session, 1.0 / 60.0);
        let beat = rig.app().playlist.px_per_tick() * 96.0;
        let audio = |rig: &Rig, i: usize| rig.app().session.project.clips[i].clone();
        let clip = on_screen(&rig, &clip_key(0));
        // Below the handles, which sit in the upper half of the clip.
        let (end, middle) = (clip.right_bottom() - vec2(2.0, 8.0), clip.center() + vec2(30.0, 8.0));

        // Shift on the end stretches: longer, from where it began, playing what it played, slower;
        // undo takes it back.
        let before = audio(&rig, 0);
        drag_with(&mut rig, end, vec2(2.0 * beat, 0.0), &["shift"]);
        let stretched = audio(&rig, 0);
        assert!(
            stretched.start == before.start && stretched.len > before.len && stretched.offset == before.offset && stretched.audio.stretch > 1.0,
            "{stretched:?}"
        );
        rig.run("edit.undo", json!({}));
        assert_eq!((audio(&rig, 0).len, audio(&rig, 0).audio.stretch), (before.len, before.audio.stretch));

        // Ctrl+Alt slides the sample under the clip: left to hear what comes later, and no further than there is.
        drag_with(&mut rig, middle, vec2(-2.0 * beat, 0.0), &["ctrl", "alt"]);
        let slipped = audio(&rig, 0);
        assert!((slipped.start, slipped.len) == (384, 768) && slipped.offset.abs_diff(192) <= 1, "{slipped:?}");
        drag_with(&mut rig, middle, vec2(-400.0, 0.0), &["ctrl", "alt"]);
        assert_eq!(audio(&rig, 0).offset, 2080 - 768, "the sample ends where the clip does");
        drag_with(&mut rig, middle, vec2(400.0, 0.0), &["ctrl", "alt"]);
        assert_eq!((audio(&rig, 0).start, audio(&rig, 0).offset), (384, 0));

        // The gain handle: down is quieter, a double click is back at 0 dB.
        let gain = format!("{}.gain", clip_key(0));
        let handle = on_screen(&rig, &gain).center();
        rig.drag(handle, handle + vec2(0.0, 20.0));
        assert!(audio(&rig, 0).audio.gain < 0.0, "{}", audio(&rig, 0).audio.gain);
        on_screen(&rig, &gain);
        rig.double_click(&gain);
        assert_eq!(audio(&rig, 0).audio.gain, 0.0);

        // A fade handle sets the fade's length; with Alt it bends the fade and keeps the length.
        let fade = format!("{}.fadeIn", clip_key(0));
        let handle = on_screen(&rig, &fade).center();
        rig.drag(handle, handle + vec2(2.0 * beat, 0.0));
        let length = audio(&rig, 0).audio.fade_in;
        assert!(length > 0, "the fade in is longer");
        let handle = on_screen(&rig, &fade).center();
        drag_with(&mut rig, handle, vec2(0.0, -12.0), &["alt"]);
        let bent = audio(&rig, 0).audio;
        assert!(bent.curve_in != FadeCurve::Linear && bent.fade_in == length, "{bent:?}");

        // Ctrl+F crosses the selected clip over into the one that overlaps it; Ctrl+E cuts it at the playhead.
        rig.run("playlist.duplicateClip", json!({"clip": 0}));
        rig.run("playlist.setClip", json!({"clip": 1, "start": 960}));
        rig.click(&clip_key(0));
        press(&mut rig, "F", &["ctrl"]);
        let (a, b) = (audio(&rig, 0).audio, audio(&rig, 1).audio);
        assert_eq!((a.fade_out, a.curve_out, b.fade_in, b.curve_in), (192, FadeCurve::EqualPower, 192, FadeCurve::EqualPower));
        let playhead = 600;
        rig.run("transport.seek", json!({"tick": playhead}));
        press(&mut rig, "E", &["ctrl"]);
        // The clip ends at the playhead, and the cut-off part begins there, playing on from where
        // the first part stops.
        let cut = clips(&rig);
        assert!(cut.len() == 3 && cut[0].1 + cut[0].2 == playhead && cut[2].1 == playhead && cut[2].3 == cut[0].3 + cut[0].2, "{cut:?}");

        // The menu's Pitch opens the dialog on what the clip has; Apply runs it.
        let menu = format!("{}.menu", clip_key(1));
        on_screen(&rig, &menu);
        rig.click(&menu);
        on_screen(&rig, "playlist.menu.pitch");
        rig.click("playlist.menu.pitch");
        assert!(rig.app().session.view.piano.dialog.is_some(), "the pitch and stretch dialog");
        let unpitched = audio(&rig, 1);
        type_into(&mut rig, "transpose", 1.0);
        type_into(&mut rig, "stretch", 1.05);
        assert!(rig.has("piano.dialog.go"), "no 'piano.dialog.go' in the dialog: {:?}", rig.keys("piano.dialog"));
        rig.click("piano.dialog.go");
        // A stretch above 1 plays the clip slower, so it lasts longer.
        let pitched = audio(&rig, 1);
        assert!(
            rig.app().session.view.piano.dialog.is_none()
                && pitched.audio.transpose == 1.0
                && (pitched.audio.stretch - 1.05).abs() < 1e-6
                && pitched.len > unpitched.len,
            "{pitched:?}"
        );
    }
}
