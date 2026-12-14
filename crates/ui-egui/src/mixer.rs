//! The mixer: a strip per insert (number and name, mute, pan, peak readout, fader, meter, and at
//! its foot the send it receives from the selected insert) and the selected insert's effect rack
//! on the right. The master's strip stays put at the left while the others scroll; cables along
//! the foot of the strips show where the selected insert goes.

use std::borrow::Cow;
use std::cell::RefCell;

use craft::audio::ui::controls::Fader;
use craft::audio::ui::meter::{ChannelLevel, MeterBridge, MeterLook, MeterZones};
use craft::audio::ui::mixer::{ChannelStrip, NameTurn, RouteKind, StripLayout, StripRoute, StripRow, StripWidth, fader_meter};
use craft::behavior::{ColumnKey, ColumnWidth, DisplayOrder, DropOperation, EditEvent, IconId, ItemSource};
use craft::theme::Variant;
use craft::theme::variant::{Emphasis, Tone};
use craft::ui::buttons::{Button, IconButton};
use craft::ui::choice::{Switch, SwitchLook};
use craft::ui::contract::{
    ActivateOn, Bind, CollectionEvent, ColumnSpec, Gap, LeastWidth, Props as _, ReorderRule, SelectMode, Show as _, ShowCollection as _, ShowContainer as _,
    Sizing, ToggleColumn, clicked,
};
use craft::ui::display::{Divider, Lamp, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::{List, ListRow, ToggleCell, ToggleFace, ToggleState};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::drag::{self, DropMark, DropTarget, DropZone};
use craft::ui::runtime::env::{Label, with_env};
use craft::ui::runtime::measure;
use craft::ui::text::TextField;
use craft::ui::value_drag::{AngleDial, DialDrag, DialFill, DialSize, SliderScale};
use egui::{Pos2, Rect, Response, Ui};
use loopcraft_engine::{MixerLayout, Session, presets, userpresets};
use loopcraft_project::{EffectSlot, Project};
use serde_json::{Value, json};

use crate::dialogs::Then;
use crate::{DragPayload, FileDialog, LoopcraftApp, PluginTarget, gesture, widgets};

const SLOTS: usize = 10;
/// The fader's floor: below it the readout says "-∞" and the command sets silence.
const FLOOR_DB: f64 = -96.0;
/// The labelled marks of a strip's fader, in dB: every 6 dB near unity, wider apart below.
const MARKS: [f64; 7] = [0.0, -6.0, -12.0, -18.0, -24.0, -36.0, -48.0];
/// The meter's warning zone starts where production's amber started (70% of -48..+6 dB); the bad
/// zone at full scale.
const WARN_DB: f32 = -10.2;
const ENABLED: ColumnKey = ColumnKey::new("enabled");
const NAME: ColumnKey = ColumnKey::new("name");

/// What the mixer keeps from frame to frame; none of it is the project's.
#[derive(Default)]
pub struct State {
    /// The highest level each meter has shown since its readout was last clicked (linear gain).
    held: Vec<f32>,
    /// What is typed into the effect list of an empty slot.
    search: String,
    /// The insert the strip row scrolls into view when it is next shown: the mixer asks once, where it changes the
    /// selected insert, so the strips otherwise stay where the user scrolls them.
    reveal: Option<usize>,
}

impl State {
    /// Takes this frame's meter levels into the peaks held.
    pub(crate) fn hold(&mut self, meters: &[[f32; 2]]) {
        self.held.resize(meters.len(), 0.0);
        for (held, [l, r]) in self.held.iter_mut().zip(meters) {
            *held = held.max(*l).max(*r);
        }
    }
}

/// Fader travel ↔ gain: 80% of the travel is unity, the top is about +4 dB.
pub(crate) fn fader_to_gain(pos: f32) -> f32 {
    (pos.clamp(0.0, 1.0) / 0.8).powi(2)
}

pub(crate) fn gain_to_fader(gain: f32) -> f32 {
    (gain.max(0.0).sqrt() * 0.8).clamp(0.0, 1.0)
}

/// A linear gain in decibels, as the readouts show it.
fn db(gain: f32) -> String {
    if gain < 1e-4 { "-inf".to_string() } else { format!("{:+.1}", 20.0 * gain.log10()) }
}

/// A pan position (-1 to 1) as a screen reader says it: `30% left`.
pub(crate) fn pan_reading(pan: f32) -> String {
    match (pan * 100.0).round() as i32 {
        0 => "Centre".to_string(),
        left if left < 0 => format!("{}% left", -left),
        right => format!("{right}% right"),
    }
}

/// A linear gain as a screen reader says it: `-6.0 dB`.
pub(crate) fn db_reading(gain: f32) -> String {
    format!("{} dB", db(gain))
}

pub fn insert_name(session: &Session, i: usize) -> String {
    name_of(&session.project, i)
}

/// The name of insert `i` of `project`: its own, else "Master" or "Insert <i>".
fn name_of(project: &Project, i: usize) -> String {
    match project.mixer.get(i) {
        Some(ins) if !ins.name.is_empty() => ins.name.clone(),
        _ if i == 0 => "Master".into(),
        _ => format!("Insert {i}"),
    }
}

/// What every control of a parameter offers on a right-click: an automation clip of `target`,
/// and a hardware controller for it.
pub(crate) fn target_items(target: Value) -> [(&'static str, &'static str, Value); 2] {
    [
        ("Create automation clip", "automation.add", json!({"target": target, "place": true})),
        ("Link to controller…", "controller.learn", json!({"target": target})),
    ]
}

/// A context-menu body attached to a control's response (the body of its `Menu::context`): the
/// command picked, when one is. Agents click an item as `<key>.menu.<label>`, the label spelled
/// as [`widgets::menu_id`] has it.
pub(crate) fn target_menu(ui: &mut Ui, key: &str, target: Value) -> Option<(&'static str, Value)> {
    menu_items(ui, &format!("{key}.menu"), target_items(target).map(|(label, command, params)| (label, command, params, true)))
}

/// One menu row per item (label, command, parameters, enabled), keyed `<menu>.<label as menu_id>`:
/// the command of the row that ran, if any.
fn menu_items<const N: usize>(ui: &mut Ui, menu: &str, items: [(&'static str, &'static str, Value, bool); N]) -> Option<(&'static str, Value)> {
    let mut picked = None;
    for (label, command, params, enabled) in items {
        if item(ui, menu, &widgets::menu_id(label), label, enabled) {
            picked = Some((command, params));
        }
    }
    picked
}

/// A menu row keyed `<menu>.<id>`: whether it ran this pass.
fn item(ui: &mut Ui, menu: &str, id: &str, label: impl Into<Label>, enabled: bool) -> bool {
    MenuItem::new(label).enabled(enabled).automation_key(format!("{menu}.{id}")).show(ui).ran
}

/// Mixer tracks were renumbered, or one took another's effects: the peaks held were other tracks'.
/// (The open effect editors see to themselves: `plugin::follow_windows`.)
pub(crate) fn renumbered(app: &mut LoopcraftApp) {
    app.mixer.held.clear();
}

/// The kinds on offer for an effect slot, the favourites first.
pub(crate) fn effect_kinds() -> impl Iterator<Item = loopcraft_project::PluginKind> {
    loopcraft_engine::workspace::visible_kinds().into_iter().filter(|kind| !kind.is_generator())
}

/// What a control of the mixer asked for this pass. The strips' and the rack's regions only read
/// the project, so they borrow nothing of the app; what they ask for is applied once the panel
/// has been shown. A region runs again in a layout's measuring run, which takes no input, so an
/// input's request is made once.
enum Act {
    Exec(&'static str, Value),
    /// A click on a peak readout: the peak held starts over.
    ClearHeld(usize),
    /// A double click on a strip's head.
    Rename(usize),
    /// The tracks are about to be renumbered.
    Renumber,
    /// A state file to pick for a command that reads or writes one.
    Pick(FileDialog, &'static str, Value),
    /// A click on a slot with an effect: its editor.
    Open(usize, usize),
    /// The slot menu's "Save preset…".
    SavePreset(Value),
}

/// What the strips read of the app this pass.
struct Desk<'a> {
    project: &'a Project,
    selected: usize,
    channel: usize,
    held: &'a [f32],
    meters: &'a [[f32; 2]],
    width: StripWidth,
    acts: &'a RefCell<Vec<Act>>,
}

impl Desk<'_> {
    fn act(&self, act: Act) {
        self.acts.borrow_mut().push(act);
    }

    fn exec(&self, command: &'static str, params: Value) {
        self.act(Act::Exec(command, params));
    }
}

/// The strip width of a mixer layout; the master is always [`StripWidth::Large`].
fn strip_width(layout: MixerLayout) -> StripWidth {
    match layout {
        MixerLayout::Compact => StripWidth::Narrow,
        MixerLayout::Wide => StripWidth::Wide,
        MixerLayout::Large => StripWidth::Large,
    }
}

/// The mixer panel's body, as the dock shows it.
pub fn show(app: &mut LoopcraftApp, ui: &mut Ui) {
    let project = app.session.project.clone();
    let selected = app.session.insert;
    let reveal = app.mixer.reveal.take();
    let mut search = std::mem::take(&mut app.mixer.search);
    let acts = RefCell::new(Vec::new());
    let layout = app.session.view.mixer_layout;
    let desk =
        Desk { project: &project, selected, channel: app.session.channel, held: &app.mixer.held, meters: &app.meters, width: strip_width(layout), acts: &acts };
    widgets::built_apart(|| Row::new().sizing(Sizing::Fill).gap(Gap::None)).show(ui, |ui, _| {
        #[cfg(test)]
        crate::tests_stack::diag_probe("mixer row body");
        strips(ui, &desk, reveal);
        effects(ui, &desk, layout, &mut search);
    });
    app.mixer.search = search;
    apply(app, acts.into_inner());
}

/// Runs what the mixer's controls asked for. A track they select (a click on its head, a track
/// added or moved) is asked into view in the next pass.
fn apply(app: &mut LoopcraftApp, acts: Vec<Act>) {
    let selected = app.session.insert;
    for act in acts {
        match act {
            Act::Exec(command, params) => {
                app.exec(command, params);
            }
            Act::ClearHeld(i) => {
                if let Some(held) = app.mixer.held.get_mut(i) {
                    *held = 0.0;
                }
            }
            Act::Rename(i) => {
                let name = insert_name(&app.session, i);
                app.ask("Rename mixer track", &name, "mixer.set", json!({"insert": i}));
            }
            Act::Renumber => renumbered(app),
            Act::Pick(dialog, command, params) => app.pick(dialog, Then::Run(command, params, false)),
            Act::Open(insert, slot) => app.open_plugin(PluginTarget::Effect(insert, slot)),
            Act::SavePreset(here) => app.ask("Save preset", "", "preset.save", here),
        }
    }
    if app.session.insert != selected {
        app.mixer.reveal = Some(app.session.insert);
    }
}

/// The strip id of insert `i`: stable within a session, and never 0.
fn strip_id(i: usize) -> u64 {
    i as u64 + 1
}

/// The cables of the selected insert: a send or sidechain to every track it feeds (a send at
/// level 0 is none), and the master when it goes there.
fn routes_of(project: &Project, from: usize) -> Vec<StripRoute> {
    let Some(src) = project.mixer.get(from).filter(|_| from != 0) else { return Vec::new() };
    let sends = src.sends.iter().filter(|send| send.level > 0.0).map(|send| StripRoute {
        from: strip_id(from),
        to: strip_id(send.to),
        kind: if send.sidechain { RouteKind::Sidechain } else { RouteKind::Send },
        level: send.level,
    });
    let master = src.to_master.then(|| StripRoute { from: strip_id(from), to: strip_id(0), kind: RouteKind::Send, level: 1.0 });
    sends.chain(master).collect()
}

fn strips(ui: &mut Ui, desk: &Desk<'_>, reveal: Option<usize>) {
    let ids: Vec<u64> = (0..desk.project.mixer.len()).map(strip_id).collect();
    let mut row = StripRow::new("Mixer").automation_key("mixer").fixed(1).routes(routes_of(desk.project, desk.selected));
    if let Some(selected) = reveal {
        row = row.reveal(strip_id(selected));
    }
    row.show(ui, &ids, |ui, i| strip(ui, desk, i));
}

/// A drop of the browser's payload on a strip: an effect joins the track's chain. The target
/// covers the whole strip, so a drop on its fader lands as one on its head.
struct StripDrop {
    insert: usize,
    rect: Rect,
}

impl DropTarget<DragPayload> for StripDrop {
    type Drop = (&'static str, Value);

    fn accept(&self, payload: &DragPayload, _at: Pos2, _op: DropOperation) -> Option<Self::Drop> {
        payload.on_mixer(self.insert)
    }

    fn mark(&self, _drop: &Self::Drop) -> DropMark {
        DropMark::Into(self.rect)
    }
}

fn strip(ui: &mut Ui, desk: &Desk<'_>, i: usize) {
    #[cfg(test)]
    crate::tests_stack::diag_probe("mixer strip");
    let Some(ins) = desk.project.mixer.get(i) else { return };
    let id = |what: &str| format!("mixer.{i}.{what}");
    let name = name_of(desk.project, i);
    let number = if i == 0 { "M".to_string() } else { i.to_string() };
    let width = if i == 0 { StripWidth::Large } else { desk.width };
    let turn = if width == StripWidth::Large { NameTurn::Level } else { NameTurn::Upward };
    let audible = desk.project.insert_audible(i);
    let held = desk.held.get(i).copied().unwrap_or(0.0);
    let (muted, pan, volume) = (ins.muted, ins.pan, ins.volume);

    let head_number = number.clone();
    let switches = |ui: &mut Ui, _: &mut craft::ui::contract::BodyCx<'_>| {
        let out = Switch::new(Bind::given(audible))
            .look(SwitchLook::Lamp)
            .label(format!("{name}, audible"))
            .tooltip("Mute: click to mute, Ctrl+click to solo this track alone, right-click for the track menu and Solo")
            .automation_key(id("mute"))
            .show(ui);
        if out.events.landed().is_some() {
            if i > 0 && out.activation_mods.cmd {
                desk.exec("mixer.soloOnly", json!({"insert": i}));
            } else {
                desk.exec("mixer.set", json!({"insert": i, "muted": !muted}));
            }
        }
        strip_menu(ui, desk, i, &out.response, &id("mute.menu"));
    };
    let pan_region = |ui: &mut Ui, _: &mut craft::ui::contract::BodyCx<'_>| {
        #[cfg(test)]
        crate::tests_stack::diag_probe("mixer strip pan region");
        let out = with_env(
            ui,
            |overrides| {
                overrides.values.set(DialSize::Small);
            },
            |ui| {
                AngleDial::new(Bind::given(f64::from(pan)).reset(0.0))
                    .range(-1.0..=1.0)
                    .step(0.01)
                    .drag(DialDrag::Relative)
                    .sweep(270.0)
                    .fill(DialFill::FromCentre)
                    .label(format!("{name}, panning"))
                    .value_text(pan_reading(pan))
                    .tooltip("Mixer track panning")
                    .automation_key(id("pan"))
                    .show(ui)
            },
        );
        for (value, drag) in gesture::steps(&out.events, &id("pan")) {
            desk.exec("mixer.set", with_drag(json!({"insert": i, "pan": value as f32}), drag));
        }
        let target = json!({"type": "insert-pan", "insert": i});
        let menu = Menu::context("Panning", &out.response).automation_key(format!("{}.menu", id("pan")));
        if let Some((command, params)) = menu.show(ui, |ui, _| target_menu(ui, &id("pan"), target.clone())).inner.flatten() {
            desk.exec(command, params);
        }
    };
    let value = |ui: &mut Ui, _: &mut craft::ui::contract::BodyCx<'_>| {
        let clipped = held > 1.0;
        let hint = if clipped { "Peak: this track went over 0 dB and clips; click to reset" } else { "Peak level since the last reset, in dB: click to reset" };
        let mut button = Button::new(db(held)).automation_key(id("peak")).tooltip(hint).description(format!("{name}, peak {}", db(held)));
        if clipped {
            button = button.variant(Variant::look(Emphasis::Solid, Tone::Bad));
        }
        if button.show(ui).clicked() {
            desk.act(Act::ClearHeld(i));
        }
    };
    let fader = |ui: &mut Ui| {
        #[cfg(test)]
        crate::tests_stack::diag_probe("mixer strip fader");
        let out = Fader::new(format!("{name}, volume"), Bind::given(gain_db(volume)), FLOOR_DB..=top_db())
            .automation_key(id("volume"))
            .scale(SliderScale::custom(db_position, db_at))
            .marks(MARKS.to_vec())
            .floor_text(Label::from("-∞"))
            .reset(0.0)
            .show(ui);
        #[cfg(test)]
        {
            let test = "a_double_click_does_what_the_hints_promise";
            let ours = std::thread::current().name().is_some_and(|name| name.ends_with(test));
            let pressed = ui.ctx().input(|input| input.pointer.any_pressed() || input.pointer.any_released());
            if ours && i == 1 && (pressed || !out.events.is_empty()) {
                eprintln!(
                    "DIAG {test}: fader 1 steps {:?}, pointer {:?}, thumb at {} dB, rect {:?}",
                    gesture::steps(&out.events, &id("volume")),
                    ui.ctx().pointer_latest_pos(),
                    gain_db(volume),
                    out.response.rect
                );
            }
        }
        for (value, drag) in gesture::steps(&out.events, &id("volume")) {
            desk.exec("mixer.set", with_drag(json!({"insert": i, "volume": db_gain(value)}), drag));
        }
        let [automate, link] = target_items(json!({"type": "insert-volume", "insert": i}));
        let items =
            [(automate.0, automate.1, automate.2, true), (link.0, link.1, link.2, true), ("Reset this track", "mixer.reset", json!({"insert": i}), true)];
        let menu = Menu::context("Volume", &out.response).automation_key(format!("{}.menu", id("volume")));
        if let Some((command, params)) = menu.show(ui, |ui, _| menu_items(ui, &format!("{}.menu", id("volume")), items.clone())).inner.flatten() {
            desk.exec(command, params);
        }
    };
    let [left, right] = desk.meters.get(i).copied().unwrap_or_default();
    let peak = Some(level_db(held));
    let levels = [ChannelLevel { level: level_db(left), peak }, ChannelLevel { level: level_db(right), peak }];
    let bridge = |ui: &mut Ui| {
        with_env(
            ui,
            |overrides| {
                overrides.values.set(MeterLook::Desk);
            },
            |ui| {
                MeterBridge::new(format!("{name}, level"), &levels).range(-48.0..=6.0).zones(MeterZones::new(WARN_DB, 0.0)).show(ui);
            },
        );
    };
    let routing = |ui: &mut Ui, _: &mut craft::ui::contract::BodyCx<'_>| send(ui, desk, i);

    let channel_strip = widgets::built_apart(|| {
        ChannelStrip::new(format!("Mixer track {number}"), name.clone())
            .automation_key(format!("mixer.{i}"))
            .layout(StripLayout::Desk)
            .width(width)
            .name_turn(turn)
            .selected(desk.selected == i)
            .head(move |ui, _| {
                Text::new(head_number.clone()).show(ui);
            })
            .switches(switches)
            .pan(pan_region)
            .value(value)
            .fader_meter(fader_meter(fader, bridge))
            .routing(routing)
    });
    let out = channel_strip.show(ui);
    match out.head_clicks {
        1 => desk.exec("mixer.select", json!({"insert": i})),
        2 => desk.act(Act::Rename(i)),
        _ => {}
    }
    if let Some(head) = &out.head {
        strip_menu(ui, desk, i, head, &id("menu"));
    }
    let zone = DropZone::new(ui.layer_id(), out.response.rect);
    if let Some((command, params)) = drag::zone_target(ui, out.response.id.with("drop"), zone, &StripDrop { insert: i, rect: out.response.rect }) {
        desk.exec(command, params);
    }
}

/// `params` with the gesture's merge key, when the step has one.
fn with_drag(mut params: Value, drag: Option<String>) -> Value {
    if let Some(key) = drag {
        params["drag"] = json!(key);
    }
    params
}

/// The fader's top, in dB: the gain at the end of its travel.
fn top_db() -> f64 {
    20.0 * f64::from(fader_to_gain(1.0)).log10()
}

/// A gain in dB for the fader, at its floor for silence.
fn gain_db(gain: f32) -> f64 {
    if gain <= 0.0 { FLOOR_DB } else { (20.0 * f64::from(gain).log10()).max(FLOOR_DB) }
}

/// The gain of a fader value in dB: silence at the floor.
fn db_gain(value: f64) -> f32 {
    if value <= FLOOR_DB { 0.0 } else { 10f64.powf(value / 20.0) as f32 }
}

/// Where a dB value stands along the fader: the travel of [`gain_to_fader`], 0 at the floor.
fn db_position(value: f64, min: f64, max: f64) -> f64 {
    if value <= min { 0.0 } else { f64::from(gain_to_fader(db_gain(value.min(max)))) }
}

/// The dB value at a place along the fader, the inverse of [`db_position`].
fn db_at(position: f64, min: f64, max: f64) -> f64 {
    let gain = fader_to_gain(position as f32);
    if gain <= 0.0 { min } else { (20.0 * f64::from(gain).log10()).clamp(min, max) }
}

/// A meter level (linear gain) in dBFS, with silence far below the meter's range.
fn level_db(gain: f32) -> f32 {
    20.0 * gain.max(1e-6).log10()
}

/// The right-click menu of strip `i`, hung from `opener` (its head, where a double click renames
/// too, and its mute light, whose right-click is this menu's Solo) and keyed `menu`: what is done to
/// a mixer track as a whole.
fn strip_menu(ui: &mut Ui, desk: &Desk<'_>, i: usize, opener: &Response, menu: &str) {
    let Some(ins) = desk.project.mixer.get(i) else { return };
    let last = desk.project.mixer.len().saturating_sub(1);
    let routed = desk.project.channels.get(desk.channel);
    let shown = Menu::context("Mixer track", opener).automation_key(menu.to_string()).show(ui, |ui, _| {
        let mut picked = None;
        if item(ui, menu, "rename", "Rename…", true) {
            desk.act(Act::Rename(i));
        }
        if let Some(color) = widgets::color_menu(ui, menu, ins.color) {
            picked = Some(("mixer.set", json!({"insert": i, "color": color})));
        }
        if item(ui, menu, "solo", if ins.solo { "Unsolo" } else { "Solo" }, i > 0) {
            picked = Some(("mixer.set", json!({"insert": i, "solo": !ins.solo})));
        }
        Divider::horizontal().show(ui);
        let route = routed.map_or_else(|| "Route selected channel here".to_string(), |ch| format!("Route {} here", ch.name));
        if item(ui, menu, "routeChannel", route, routed.is_some_and(|ch| ch.insert != i)) {
            picked = Some(("channel.set", json!({"channel": desk.channel, "insert": i})));
        }
        Menu::submenu_row_keyed(ui, "Copy state to", format!("{menu}.copyTo"), last > 0, None, |ui, _| {
            for to in (0..=last).filter(|to| *to != i) {
                if item(ui, menu, &format!("copyTo{to}"), name_of(desk.project, to), true) {
                    picked = Some(("mixer.duplicate", json!({"insert": i, "to": to})));
                }
            }
        });
        Divider::horizontal().show(ui);
        let items = [
            ("Move left", "mixer.moveInsert", json!({"insert": i, "to": i.saturating_sub(1)}), i > 1),
            ("Move right", "mixer.moveInsert", json!({"insert": i, "to": i + 1}), i > 0 && i < last),
            ("Add track after", "mixer.addInsert", json!({"after": i}), true),
            ("Save state…", "mixer.saveState", json!({"insert": i}), true),
            ("Load state…", "mixer.loadState", json!({"insert": i}), true),
            ("Reset", "mixer.reset", json!({"insert": i}), true),
            ("Delete track", "mixer.removeInsert", json!({"insert": i}), i > 0),
        ];
        menu_items(ui, menu, items).or(picked)
    });
    let Some((command, params)) = shown.inner.flatten() else { return };
    // The state files are picked in the host's dialog; a programmatic call names its path. Loading a
    // state into one insert renumbers nothing, so the held peaks stay.
    if let Some(dialog) = FileDialog::of_state(command) {
        desk.act(Act::Pick(dialog, command, params));
        return;
    }
    if !matches!(command, "channel.set" | "mixer.set") {
        desk.act(Act::Renumber);
    }
    desk.exec(command, params);
}

/// The routing control at the foot of strip `i`: how much of the selected insert it receives (its
/// light in the accent tone when that feeds the sidechain bus), or on the master whether the
/// selected insert feeds it. Right-click for the routing menu. The selected strip and the master's
/// own selection show none.
fn send(ui: &mut Ui, desk: &Desk<'_>, i: usize) {
    let from = desk.selected;
    let Some(src) = desk.project.mixer.get(from).filter(|_| from != 0 && from != i) else { return };
    let id = format!("mixer.{i}.send");
    let menu = format!("{id}.menu");
    let name = name_of(desk.project, from);
    let only = ("Route to this track only", "mixer.routeTo", json!({"insert": from, "to": i}), true);
    if i == 0 {
        let out = Switch::new(Bind::given(src.to_master))
            .look(SwitchLook::Lamp)
            .label(format!("{name} to master"))
            .tooltip(format!("{name} to master: click to switch the route on or off, right-click for routing"))
            .automation_key(id.clone())
            .show(ui);
        if let Some(on) = out.events.landed() {
            desk.exec("mixer.route", json!({"insert": from, "to_master": *on}));
        }
        let shown = Menu::context("Routing", &out.response).automation_key(menu.clone()).show(ui, |ui, _| menu_items(ui, &menu, [only.clone()]));
        if let Some((command, params)) = shown.inner.flatten() {
            desk.exec(command, params);
        }
        return;
    }
    let (level, keyed) = src.sends.iter().find(|s| s.to == i).map_or((0.0, false), |s| (s.level, s.sidechain));
    let kind = if keyed { "Sidechain" } else { "Send" };
    widgets::built_apart(|| Row::new().gap(Gap::Tight)).show(ui, |ui, _| {
        #[cfg(test)]
        crate::tests_stack::diag_probe("mixer strip send row body");
        let out = with_env(
            ui,
            |overrides| {
                overrides.values.set(DialSize::Icon);
            },
            |ui| {
                AngleDial::new(Bind::given(f64::from(level)))
                    .range(0.0..=1.0)
                    .step(0.01)
                    .drag(DialDrag::Relative)
                    .sweep(270.0)
                    .fill(DialFill::FromStart)
                    .label(format!("{kind} from {name}"))
                    .tooltip(format!("{kind} from {name}: click to connect, drag for the level, down to zero to disconnect, right-click for routing"))
                    .automation_key(id.clone())
                    .show(ui)
            },
        );
        Lamp::new(format!("{kind} from {name} on"), if level > 0.0 { 1.0 } else { 0.0 }).tone(if keyed { Tone::Accent } else { Tone::Good }).show(ui);
        // A plain send is the sidechain switched off: either way the send is made when it is missing.
        let sidechain = |on: bool| json!({"insert": from, "to": i, "on": on});
        let items = [
            only.clone(),
            ("Sidechain to this track", "mixer.sidechain", sidechain(true), true),
            ("Send to this track", "mixer.sidechain", sidechain(false), true),
        ];
        let shown = Menu::context("Routing", &out.response).automation_key(menu.clone()).show(ui, |ui, _| menu_items(ui, &menu, items.clone()));
        if let Some((command, params)) = shown.inner.flatten() {
            desk.exec(command, params);
        } else if level == 0.0 && out.events.is_empty() && clicked(&out.response) {
            desk.exec("mixer.send", json!({"insert": from, "to": i, "level": 1.0}));
        } else {
            for (value, drag) in gesture::steps(&out.events, &id) {
                desk.exec("mixer.send", with_drag(json!({"insert": from, "to": i, "level": value as f32}), drag));
            }
        }
    });
}

/// The ten slots of an insert's effect rack, keyed by slot index.
struct Slots<'a>(&'a [EffectSlot]);

impl DisplayOrder<usize> for Slots<'_> {
    fn len(&self) -> usize {
        SLOTS
    }

    fn key(&self, at: usize) -> usize {
        at
    }

    fn index_of(&self, key: &usize) -> Option<usize> {
        (*key < SLOTS).then_some(*key)
    }

    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        Some(self.0.get(at).map_or_else(|| Cow::Owned(format!("Slot {}", at + 1)), |fx| Cow::Borrowed(fx.plugin.kind.label())))
    }
}

impl ItemSource<usize> for Slots<'_> {
    fn toggled(&self, at: usize, _column: &ColumnKey) -> bool {
        self.0.get(at).is_some_and(|fx| fx.enabled)
    }

    fn toggle_enabled(&self, at: usize, _column: &ColumnKey) -> bool {
        at < self.0.len()
    }

    /// A click on an empty slot lists the effects; one on an effect opens its editor.
    fn menu_on_click(&self, at: usize) -> bool {
        at >= self.0.len()
    }
}

/// The effect rack of the selected insert: a header (its name, a new track, the strip width) over
/// the ten slots. A click on an effect opens it, a drag moves it up or down the rack, the lamp
/// switches it on or off and the knob is its mix; the menu of an empty slot lists the effects.
fn effects(ui: &mut Ui, desk: &Desk<'_>, layout: MixerLayout, search: &mut String) {
    let insert = desk.selected;
    let Some(ins) = desk.project.mixer.get(insert) else { return };
    let count = ins.effects.len();
    widgets::built_apart(|| Stack::new().sizing(Sizing::RoleWidth(LeastWidth::DockColumn)).gap(Gap::Tight)).show(ui, |ui, _| {
        #[cfg(test)]
        crate::tests_stack::diag_probe("mixer effects body");
        widgets::built_apart(|| Row::new().fill_width().gap(Gap::Tight)).show(ui, |ui, _| {
            Text::new(format!("Mixer – {}", name_of(desk.project, insert))).show(ui);
            let add = IconButton::new(IconSpec::svg(IconId::new("plus")))
                .label("Add a mixer track after this one")
                .tooltip("Add a mixer track after this one")
                .automation_key("mixer.addInsert")
                .show(ui);
            if add.clicked() {
                desk.act(Act::Renumber);
                desk.exec("mixer.addInsert", json!({"after": insert}));
            }
            // The caption names the width a click goes to.
            let next = match layout {
                MixerLayout::Compact => "Wide",
                MixerLayout::Wide => "Large",
                MixerLayout::Large => "Compact",
            };
            let width = Button::new(next).tooltip("Strip width: compact, wide, or large with taller meters").automation_key("mixer.layout").show(ui);
            if width.clicked() {
                desk.exec("mixer.layout", json!({}));
            }
        });
        let mixes = RefCell::new(Vec::new());
        let ctx = ui.ctx().clone();
        let columns = vec![ColumnSpec::toggle(ENABLED, Label::Empty, ToggleColumn::default()), ColumnSpec::new(NAME, Label::Empty, ColumnWidth::fill(1.0))];
        let source = Slots(&ins.effects);
        let shown = with_env(
            ui,
            |overrides| {
                overrides.values.set(DialSize::Icon);
            },
            |ui| {
                let list = widgets::built_apart(|| {
                    List::<usize>::new("Effects")
                        .select(SelectMode::None)
                        .header(false)
                        .natural_height(true)
                        .columns(columns.clone())
                        .activate(ActivateOn::Click)
                        .menu_on_click(true)
                        .reorder(ReorderRule::new())
                        .automation_key("mixer.effects")
                });
                list.show_items(ui, &source, &mut |&s, icx| {
                    let key = format!("mixer.slot{s}");
                    let Some(fx) = ins.effects.get(s) else {
                        return ListRow::new(format!("Slot {}", s + 1)).automation_key(key).cells(icx.cells()).state(icx.row.clone());
                    };
                    let mix = format!("{key}.mix");
                    let dial = AngleDial::new(Bind::given(f64::from(fx.mix)))
                        .range(0.0..=1.0)
                        .step(0.01)
                        .drag(DialDrag::Relative)
                        .sweep(270.0)
                        .fill(DialFill::FromStart)
                        .label("Effect mix")
                        .tooltip(format!("Effect mix: {:.0}% of the signal goes through the effect", fx.mix * 100.0))
                        .automation_key(mix.clone());
                    let (mixes, ctx) = (&mixes, &ctx);
                    ListRow::new(fx.plugin.kind.label())
                        .automation_key(key.clone())
                        .cells(icx.cells())
                        .state(icx.row.clone())
                        .toggle(ToggleCell::new(ENABLED, ToggleFace::Lamp, ToggleState::of(fx.enabled), "Switch {row} on or off").key(format!("{key}.enabled")))
                        .trailing_field(dial, move |out| {
                            // The list's measuring run shows the row too; the dial it shows there is not the one on screen.
                            if measure::effect(ctx, "mixer::mix") {
                                mixes.borrow_mut().push((s, mix, out));
                            }
                        })
                })
            },
        );
        for event in &shown.events {
            match event {
                CollectionEvent::Activate(s) if *s < count => desk.act(Act::Open(insert, *s)),
                // The effect list of an empty slot starts with nothing typed.
                CollectionEvent::ContextMenu(request) if request.key >= count => search.clear(),
                CollectionEvent::Toggle(edit) => {
                    if let Some(cell) = edit.landed().filter(|cell| cell.key < count) {
                        desk.exec("mixer.effect", json!({"insert": insert, "slot": cell.key, "enabled": cell.on}));
                    }
                }
                // `to` is the moved slot's place once it is taken out, which is the slot it ends in:
                // what `mixer.moveEffect` takes. A drop where the drag began moves nothing.
                CollectionEvent::Reorder(edit @ (EditEvent::Commit { .. } | EditEvent::Set { .. })) => {
                    if let Some(moved) = edit.landed().filter(|moved| moved.key < count) {
                        let to = moved.to.min(count.saturating_sub(1));
                        if to != moved.key {
                            desk.exec("mixer.moveEffect", json!({"insert": insert, "slot": moved.key, "to": to}));
                        }
                    }
                }
                _ => {}
            }
        }
        for (s, mix, out) in mixes.into_inner() {
            for (value, drag) in gesture::steps(&out.events, &mix) {
                desk.exec("mixer.effect", with_drag(json!({"insert": insert, "slot": s, "mix": value as f32}), drag));
            }
            let target = json!({"type": "effect-mix", "insert": insert, "slot": s});
            let menu = Menu::context("Effect mix", &out.response).automation_key(format!("{mix}.menu"));
            if let Some((command, params)) = menu.show(ui, |ui, _| target_menu(ui, &mix, target.clone())).inner.flatten() {
                desk.exec(command, params);
            }
        }
        if let Some(s) = shown.menu.as_ref().map(|request| request.key) {
            slot_menu(ui, desk, &shown.response, s, &ins.effects, &mut *search);
        }
    });
}

/// The menu of slot `s`, hung from the effect list `list` while the list reports the slot's
/// request: for an effect, what is done to it; for an empty slot, the copied effect to paste and
/// the effects to add, narrowed by what is typed (Enter takes the first).
fn slot_menu(ui: &mut Ui, desk: &Desk<'_>, list: &Response, s: usize, effects: &[EffectSlot], search: &mut String) {
    let insert = desk.selected;
    let menu = format!("mixer.slot{s}.menu");
    let here = json!({"insert": insert, "slot": s});
    let with = |key: &str, value: Value| {
        let mut params = here.clone();
        params[key] = value;
        params
    };
    let shown = Menu::context("Effect slot", list).automation_key(menu.clone()).show(ui, |ui, _| {
        let mut picked = None;
        let Some(fx) = effects.get(s) else {
            if item(ui, &menu, "paste", "Paste", true) {
                picked = Some(Act::Exec("mixer.pasteEffect", json!({"insert": insert})));
            }
            Divider::horizontal().show(ui);
            let field = TextField::search("Search effects", Bind::bound(&mut *search))
                .placeholder("Search effects…")
                .submits()
                .automation_key(format!("{menu}.search"))
                // The list opens ready to type into.
                .default_stop()
                .show(ui);
            let query = search.trim().to_lowercase();
            let found: Vec<_> = effect_kinds().filter(|kind| kind.label().to_lowercase().contains(&query)).collect();
            if let Some(first) = found.first().filter(|_| field.submitted) {
                picked = Some(Act::Exec("mixer.addEffect", json!({"insert": insert, "kind": first.id()})));
            }
            for kind in &found {
                if item(ui, &menu, kind.id(), crate::workspace::kind_label(*kind).into_owned(), true) {
                    picked = Some(Act::Exec("mixer.addEffect", json!({"insert": insert, "kind": kind.id()})));
                }
            }
            if found.is_empty() {
                Text::new("No effect has that in its name.").show(ui);
            }
            return picked;
        };
        Menu::submenu_row_keyed(ui, "Replace with", format!("{menu}.replace"), true, None, |ui, _| {
            for kind in effect_kinds() {
                if item(ui, &menu, &format!("replace.{}", kind.id()), crate::workspace::kind_label(kind).into_owned(), kind != fx.plugin.kind) {
                    picked = Some(Act::Exec("mixer.replaceEffect", with("kind", json!(kind.id()))));
                }
            }
        });
        Menu::submenu_row_keyed(ui, "Presets", format!("{menu}.presets"), true, None, |ui, _| {
            for preset in presets::of(fx.plugin.kind) {
                if item(ui, &menu, &format!("preset.{}", widgets::menu_id(preset.name)), preset.name, true) {
                    picked = Some(Act::Exec("preset.apply", with("name", json!(preset.name))));
                }
            }
            // The user's own, under the factory ones (renamed and deleted in the effect's window).
            let own = userpresets::of(fx.plugin.kind);
            if !own.is_empty() {
                Divider::horizontal().show(ui);
            }
            for (n, name) in own.iter().enumerate() {
                if item(ui, &menu, &format!("preset.own{n}"), name.clone(), true) {
                    picked = Some(Act::Exec("preset.apply", with("name", json!(name))));
                }
            }
            Divider::horizontal().show(ui);
            if item(ui, &menu, "preset.save", "Save preset…", true) {
                picked = Some(Act::SavePreset(here.clone()));
            }
        });
        Divider::horizontal().show(ui);
        let count = effects.len();
        for (id, label, command, params, enabled) in [
            ("moveUp", "Move up", "mixer.moveEffect", with("to", json!(s.saturating_sub(1))), s > 0),
            ("moveDown", "Move down", "mixer.moveEffect", with("to", json!(s + 1)), s + 1 < count),
            ("bypass", if fx.enabled { "Bypass" } else { "Switch on" }, "mixer.effect", with("enabled", json!(!fx.enabled)), true),
            (
                "smartDisable",
                if fx.smart_disable { "Smart disable: on" } else { "Smart disable: off" },
                "mixer.effect",
                with("smart_disable", json!(!fx.smart_disable)),
                true,
            ),
            ("copy", "Copy", "mixer.copyEffect", here.clone(), true),
            ("paste", "Paste over", "mixer.pasteEffect", here.clone(), true),
            ("delete", "Delete", "mixer.removeEffect", here.clone(), true),
        ] {
            if item(ui, &menu, id, label, enabled) {
                picked = Some(Act::Exec(command, params));
            }
        }
        picked
    });
    if let Some(act) = shown.inner.flatten() {
        desk.act(act);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rig::Rig;

    fn rig() -> Rig {
        // Without the browser: what a command asks of it waits process-wide for the first browser
        // to draw, and the browser's own test must be the one to take it.
        let mut session = Session::default();
        session.view.browser = false;
        Rig::with(session, 1.0 / 60.0)
    }

    #[test]
    fn strips_hold_peaks_solo_alone_scroll_beside_the_master_and_change_width() {
        let mut rig = rig();
        // A peak is held until its readout is clicked, however the meter falls. (There is a meter
        // for every track once the first block has been rendered.)
        rig.h.state_mut().session.with_renderer(|r| r.render(&mut [0.0; 64]));
        rig.frames(1);
        rig.h.state_mut().mixer.hold(&[[0.0, 0.0], [0.2, 1.5], [0.5, 0.1]]);
        rig.h.state_mut().mixer.hold(&[[0.0, 0.0], [0.0, 0.0], [0.0, 0.0]]);
        rig.frames(3);
        assert_eq!(rig.app().mixer.held[..3], [0.0, 1.5, 0.5]);
        rig.click("mixer.1.peak");
        assert_eq!(rig.app().mixer.held[..3], [0.0, 0.0, 0.5]);

        // A click on a strip's head selects the track.
        eprintln!(
            "DIAG strips_hold_peaks_solo_alone_scroll_beside_the_master_and_change_width: keys {:?} has {} found {}",
            rig.keys("mixer").iter().filter(|key| key.matches('.').count() <= 2 && !key.contains("slot")).collect::<Vec<_>>(),
            rig.has("mixer.2.select"),
            rig.tree().find_key("mixer.2.select").len()
        );
        eprintln!(
            "DIAG strips_hold_peaks_solo_alone_scroll_beside_the_master_and_change_width: scroll {:?} peak1 {:?} mixer {:?} insert {}",
            rig.keys("mixer.scroll").first().map(|key| rig.rect(key)),
            rig.keys("mixer.1.peak").first().map(|key| rig.rect(key)),
            rig.keys("mixer.0.select").first().map(|key| rig.rect(key)),
            rig.app().session.insert
        );
        rig.click("mixer.2.select");
        assert_eq!(rig.app().session.insert, 2);

        // Ctrl+click solos a track alone, and again lets everything play; a plain click mutes.
        rig.run("mixer.set", json!({"insert": 3, "solo": true}));
        let solos = |rig: &Rig| rig.app().session.project.mixer.iter().enumerate().filter(|(_, ins)| ins.solo).map(|(i, _)| i).collect::<Vec<_>>();
        rig.send("ui.click", json!({"id": "mixer.2.mute", "ctrl": true}));
        assert_eq!(solos(&rig), [2]);
        rig.send("ui.click", json!({"id": "mixer.2.mute", "ctrl": true}));
        assert!(solos(&rig).is_empty() && !rig.app().session.project.mixer[2].muted);
        rig.click("mixer.2.mute");
        assert!(rig.app().session.project.mixer[2].muted);
        // A right-click on the mute light opens the track's menu, whose Solo solos the track.
        rig.pick(rig.rect("mixer.2.mute").center(), "mixer.2.mute.menu", "solo");
        assert_eq!(solos(&rig), [2]);

        // With more tracks than fit, a track the mixer selects (here each one its button adds after
        // the selected one) scrolls into view; the master stays put.
        let master = rig.rect("mixer.0.select");
        for _ in 0..40 {
            rig.click("mixer.addInsert");
        }
        let selected = rig.app().session.insert;
        assert_eq!(selected, 2 + 40, "each added track is selected");
        assert!(rig.has(&format!("mixer.{selected}.volume")) && !rig.has("mixer.1.select"));
        assert_eq!(rig.rect("mixer.0.select"), master);
        assert!(rig.rect(&format!("mixer.{selected}.select")).left() > master.right());
    }

    #[test]
    fn slots_take_effects_from_the_list_reorder_by_a_drag_and_carry_a_mix_knob() {
        let mut rig = rig();
        let kinds = |rig: &Rig| rig.app().session.project.mixer[2].effects.iter().map(|fx| fx.plugin.kind.id()).collect::<Vec<_>>();
        rig.run("mixer.select", json!({"insert": 2}));
        // A click on an empty slot lists the effects; typing narrows the list and Enter takes the first.
        rig.click("mixer.slot0");
        assert!(rig.has("mixer.slot0.menu.search") && rig.has("mixer.slot0.menu.reverb"));
        rig.text("chor");
        assert!(rig.has("mixer.slot0.menu.chorus") && !rig.has("mixer.slot0.menu.reverb"));
        rig.key("Enter");
        assert_eq!(kinds(&rig), ["chorus"]);
        assert!(!rig.has("mixer.slot0.menu.search"), "the list closes on a pick");
        // The next empty slot's list starts over, and a click takes from it.
        rig.click("mixer.slot1");
        assert_eq!(rig.app().mixer.search, "");
        rig.click("mixer.slot1.menu.delay");
        rig.run("mixer.addEffect", json!({"insert": 2, "kind": "filter"}));
        assert_eq!(kinds(&rig), ["chorus", "delay", "filter"]);
        // An effect added by hand opens its editor; one added by a command does not.
        assert_eq!(rig.app().plugin_windows, [PluginTarget::Effect(2, 0), PluginTarget::Effect(2, 1)]);
        rig.h.state_mut().plugin_windows.clear();
        rig.frames(3);

        // Dragging the first slot onto the third puts it there, as one undo step.
        let (from, to) = (rig.rect("mixer.slot0").center(), rig.rect("mixer.slot2").center());
        rig.drag(from, to);
        assert_eq!(kinds(&rig), ["delay", "filter", "chorus"]);
        rig.run("edit.undo", json!({}));
        assert_eq!(kinds(&rig), ["chorus", "delay", "filter"]);
        // A drag that ends where it began moves nothing, and opens nothing.
        rig.drag(from, from + egui::vec2(30.0, 3.0));
        assert_eq!(kinds(&rig), ["chorus", "delay", "filter"]);

        // The knob on a slot is its mix: a drag down turns it down, and one undo restores it.
        let before = rig.app().session.project.mixer[2].effects[1].mix;
        let knob = rig.rect("mixer.slot1.mix").center();
        rig.drag(knob, knob + egui::vec2(0.0, 70.0));
        let mix = rig.app().session.project.mixer[2].effects[1].mix;
        assert!(mix < before, "{before} → {mix}");
        rig.run("edit.undo", json!({}));
        assert_eq!(rig.app().session.project.mixer[2].effects[1].mix, before);
        // A click on its name opens the editor, and not the slot's menu.
        rig.h.state_mut().plugin_windows.clear();
        rig.click("mixer.slot1");
        assert_eq!(rig.app().plugin_windows, [PluginTarget::Effect(2, 1)]);
        assert!(!rig.has("mixer.slot1.menu.replace"), "a click on an effect opens no menu");

        // The editor's presets are a menu like the others: every entry goes by its id.
        rig.click("plugin.Effect(2, 1).presets");
        rig.click("plugin.Effect(2, 1).presets.menu.pingPong");
        let delay = &rig.app().session.project.mixer[2].effects[1].plugin;
        assert_eq!(delay.kind.param_index("ping_pong").map(|bounce| delay.get(bounce)), Some(1.0));
        // The editor stays on its effect as the rack changes under it, by whatever path (here as
        // the control channel runs a command), and closes with it.
        rig.run("mixer.moveEffect", json!({"insert": 2, "slot": 1, "to": 0}));
        assert_eq!(rig.app().plugin_windows, [PluginTarget::Effect(2, 0)]);
        rig.run("edit.undo", json!({}));
        assert_eq!(rig.app().plugin_windows, [PluginTarget::Effect(2, 1)]);
        rig.run("mixer.removeEffect", json!({"insert": 2, "slot": 1}));
        assert!(rig.app().plugin_windows.is_empty());
    }
}
