//! The desk behind the windows, and the windows over it that are not panels: the workspace's own
//! settings (file settings, the plugin manager, the background options), the Settings page, the
//! remote control and touch controller, and the performance pads.
//!
//! Which window is open is the engine's to say (`view.workspace`, `view.settings`,
//! `view.remote_control`, `view.touch_controller`, `perform.on` in `engine.inspect`), and what they
//! show are preferences (see `loopcraft_engine::workspace`); nothing here keeps state of its own.

use std::borrow::Cow;

use craft::theme::{ColorTokens, Srgba};
use craft::ui::choice::{RadioGroup, Swatch};
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::form::{Field, FieldGroup};
use craft::ui::layout_components::Row;
use craft::ui::primitives::FacePaint;
use craft::ui::runtime::env::Env;
use egui::{Align2, Color32, Rect, Ui, pos2, vec2};
use loopcraft_engine::workspace::{self as engine, Backdrop, Tone, Window};
use loopcraft_project::PluginKind;
use serde_json::json;

use crate::{LoopcraftApp, controllers, file_settings, perform, plugin_manage, settings, widgets};

/// The desk's grid.
const CELL: f32 = 32.0;
/// The grid of a style swatch: the desk's, at the swatch's scale.
const SWATCH_CELL: f32 = 8.0;
/// Where the remote control opens, from the workspace's top left corner.
const REMOTE_AT: egui::Vec2 = vec2(60.0, 60.0);
/// Where the touch controller opens: this far left of the workspace's middle, this far above its foot.
const TOUCH_LEFT: f32 = 320.0;
const TOUCH_UP: f32 = 300.0;
/// Where the performance pads open, from the workspace's top left corner.
const PERFORM_AT: egui::Vec2 = vec2(90.0, 70.0);

/// A tone's colour in the theme in force, from its semantic tokens: the desk is the window
/// background, a panel the panel surface, a well the sunken surface, deep the canvas around a
/// document, accent the selected-state tint and mint the good status's tint.
fn tone_color(colors: &ColorTokens, tone: Tone) -> Color32 {
    let rgba = match tone {
        Tone::Desk => colors.surface.background,
        Tone::Panel => colors.surface.panel,
        Tone::Well => colors.surface.sunken,
        Tone::Deep => colors.surface.canvas,
        Tone::Accent => colors.state.selected,
        Tone::Mint => colors.status.good.bg,
    };
    Color32::from(Srgba::from(rgba))
}

/// Fills `rect` with `base` in a style; the grid's lines are `cell` apart, in the theme's divider colour.
fn paint(p: &egui::Painter, colors: &ColorTokens, rect: Rect, style: Backdrop, base: Color32, cell: f32) {
    if style == Backdrop::Shade {
        // From the tone at the top to the sunken surface at the foot.
        let foot = Color32::from(Srgba::from(colors.surface.sunken));
        let mut mesh = egui::Mesh::default();
        for (at, color) in [(rect.left_top(), base), (rect.right_top(), base), (rect.right_bottom(), foot), (rect.left_bottom(), foot)] {
            mesh.colored_vertex(at, color);
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        p.add(egui::Shape::mesh(mesh));
        return;
    }
    p.rect_filled(rect, 0.0, base);
    if style == Backdrop::Grid {
        let (p, ink) = (p.with_clip_rect(rect), egui::Stroke::new(1.0, Color32::from(Srgba::from(colors.line.divider))));
        for n in 1..=(rect.width() / cell) as usize {
            p.vline(rect.left() + n as f32 * cell, rect.y_range(), ink);
        }
        for n in 1..=(rect.height() / cell) as usize {
            p.hline(rect.x_range(), rect.top() + n as f32 * cell, ink);
        }
    }
}

/// The desk behind the docked and floating windows, as View ▸ Background has it.
pub fn desk(ui: &Ui, rect: Rect) {
    let (style, tone) = engine::backdrop();
    let env = Env::of(ui);
    let colors = &env.tokens.color;
    paint(ui.painter(), colors, rect, style, tone_color(colors, tone), CELL);
}

/// A plugin's name as the pickers, the browser and the menus show it: a favourite carries a star.
pub fn kind_label(kind: PluginKind) -> Cow<'static, str> {
    if engine::is_favorite(kind) { format!("★ {}", kind.label()).into() } else { kind.label().into() }
}

/// The windows over the workspace `ui` has (its `max_rect`) that the view has open: the
/// workspace's own settings window, Settings, the remote control, the touch controller and the
/// performance pads. Each opens at production's first place (the middle of the workspace unless
/// said) and closing one writes its open state back.
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui) {
    let room = ui.max_rect();
    if let Some(window) = app.session.view.workspace {
        let (key, title) = match window {
            Window::Files => ("workspace.files", "File settings"),
            Window::Plugins => ("workspace.plugins", "Manage plugins"),
            Window::Background => ("workspace.background", "Background"),
        };
        let mut open = true;
        let shown = widgets::tool_window(key, title, &mut open).show(ui, |ui, _| match window {
            Window::Files => file_settings::body(app, ui),
            Window::Plugins => plugin_manage::body(app, ui),
            Window::Background => background(app, ui),
        });
        open &= !app.escaped(ui.ctx(), shown.output.response.id);
        // A body that switched to another window leaves the switch standing.
        if !open && app.session.view.workspace == Some(window) {
            app.session.view.workspace = None;
        }
    }

    if app.session.view.settings.is_some() {
        let mut open = true;
        let shown = widgets::tool_window("settings", "Settings", &mut open).show(ui, |ui, _| settings::body(app, ui));
        open &= !app.escaped(ui.ctx(), shown.output.response.id);
        if !open {
            app.session.view.settings = None;
        }
    }

    if app.session.view.remote_control {
        let mut open = true;
        let window = widgets::tool_window("remote", "Remote control", &mut open).first_place(room.min + REMOTE_AT, Align2::LEFT_TOP);
        let shown = window.show(ui, |ui, _| controllers::body_remote(app, ui));
        open &= !app.escaped(ui.ctx(), shown.output.response.id);
        if !open {
            app.session.view.remote_control = false;
        }
    }

    if app.session.view.touch_controller {
        let mut open = true;
        let at = pos2(room.center().x - TOUCH_LEFT, room.bottom() - TOUCH_UP);
        let window = widgets::tool_window("touch", "Touch controller", &mut open).first_place(at, Align2::LEFT_TOP);
        let shown = window.show(ui, |ui, _| controllers::body_touch(app, ui));
        open &= !app.escaped(ui.ctx(), shown.output.response.id);
        if !open {
            app.session.view.touch_controller = false;
        }
    }

    if app.session.perform.on {
        let mut open = true;
        let window = widgets::tool_window("perform", "Performance", &mut open).first_place(room.min + PERFORM_AT, Align2::LEFT_TOP);
        let shown = window.show(ui, |ui, _| perform::body(app, ui));
        open &= !app.escaped(ui.ctx(), shown.output.response.id);
        // Performance mode is the session's: closing its window turns it off, as the menu does.
        if !open {
            app.exec("perform.toggle", json!({"on": false}));
        }
    }
}

/// `color` as the framework's colour values have it.
fn srgba(color: Color32) -> Srgba {
    let [r, g, b, _] = color.to_array();
    Srgba::rgb(f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0)
}

/// View ▸ Background: how the desk is painted, and in which of the theme's tones. Each choice is
/// a swatch of a radio group, so the one in use wears the group's selection; a pick runs
/// `view.background`.
fn background(app: &mut LoopcraftApp, ui: &mut Ui) {
    let (style, tone) = engine::backdrop();
    let colors = Env::of(ui).tokens.color;
    let base = tone_color(&colors, tone);
    let mut picked_style = None;
    let mut picked_tone = None;
    let _ = FieldGroup::new("Background").show(ui, |ui, _| {
        let _ = Field::new("Style").show(ui, |ui, _| {
            let group = RadioGroup::new("Style", Bind::given(style)).show(ui, |ui, _| {
                let _ = Row::new().show(ui, |ui, _| {
                    for option in Backdrop::ALL {
                        // What the face paints is the style over the tone's colour: the key names both.
                        let key = (option as u64) << 32 | u64::from(u32::from_be_bytes(base.to_array()));
                        let face = FacePaint::new(key, move |cx, rect| paint(&cx.painter, &colors, rect, option, base, SWATCH_CELL));
                        let _ = Swatch::new(option.id(), srgba(base))
                            .face(face)
                            .caption(option.id().to_uppercase())
                            .tooltip("How the desk behind the windows is painted")
                            .automation_key(format!("background.style.{}", option.id()))
                            .member(option)
                            .show(ui);
                    }
                });
            });
            picked_style = group.output.events.committed().copied();
        });
        let _ = Field::new("Tone").show(ui, |ui, _| {
            let group = RadioGroup::new("Tone", Bind::given(tone)).show(ui, |ui, _| {
                let _ = Row::new().show(ui, |ui, _| {
                    for option in Tone::ALL {
                        let id = option.id();
                        let _ = Swatch::new(id, srgba(tone_color(&colors, option)))
                            .tooltip(format!("The desk's colour: {id}, as the theme has it"))
                            .automation_key(format!("background.tone.{id}"))
                            .member(option)
                            .show(ui);
                    }
                });
            });
            picked_tone = group.output.events.committed().copied();
        });
    });
    if let Some(option) = picked_style.filter(|option| *option != style) {
        app.exec("view.background", json!({"style": option.id()}));
    }
    if let Some(option) = picked_tone.filter(|option| *option != tone) {
        app.exec("view.background", json!({"tone": option.id()}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rig::Rig;
    use loopcraft_engine::Session;

    /// Only looks: the preferences are one per process, and the settings tests change them.
    #[test]
    fn the_windows_show_their_controls_and_grouped_clips_follow_one_another() {
        let mut session = Session::default();
        session.view.browser = false;
        for start in [0, 384, 768] {
            session.execute("playlist.addClip", &json!({"start": start})).unwrap();
        }
        session.execute("playlist.group", &json!({"clips": [0, 2]})).unwrap();
        let mut rig = Rig::with(session, 0.25);
        rig.run("view.background", json!({"open": true}));
        for id in ["background.style.grid", "background.tone.mint", "background.tone.desk"] {
            assert!(rig.has(id), "{id} in {:?}", rig.keys("background."));
        }

        // A click on one clip of a group selects the group.
        rig.run("view.background", json!({"open": false}));
        rig.h.state_mut().session.view.arrange.tool = crate::playlist::Tool::Select;
        rig.frames(2);
        rig.click("playlist.clip.0");
        assert_eq!(rig.app().playlist.selected, [0, 2]);
    }
}
