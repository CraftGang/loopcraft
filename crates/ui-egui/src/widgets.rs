//! The app's glue over the framework's components: the automation ids of menu entries, the colours
//! a channel or a track can be given and the menu that offers them, and the one way a tool window
//! is configured.

use craft::color_ui::ui::SwatchPalette;
use craft::theme::{Rgba, Srgba};
use craft::ui::contract::{Bind, Props as _};
use craft::ui::dialog::Dialog;
use craft::ui::menu::Menu;
use craft::ui::runtime::env::Label;
use egui::Ui;
use loopcraft_project::Rgb;

/// A menu label as the item part of its automation id: `Rotate left` → `rotateLeft`.
pub fn menu_id(label: &str) -> String {
    let mut id = String::with_capacity(label.len());
    for word in label.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()) {
        let mut chars = word.chars();
        match chars.next() {
            Some(first) if id.is_empty() => id.extend(first.to_lowercase()),
            Some(first) => id.extend(first.to_uppercase()),
            None => {}
        }
        id.extend(chars.flat_map(char::to_lowercase));
    }
    id
}

/// Colours offered for a channel or a mixer track: one muted tone around the wheel, so every name
/// stays readable.
pub const SWATCHES: [Rgb; 12] = [
    [178, 84, 88],
    [190, 128, 78],
    [184, 164, 80],
    [130, 162, 84],
    [88, 150, 118],
    [78, 154, 160],
    [84, 132, 178],
    [100, 108, 184],
    [142, 108, 170],
    [176, 98, 150],
    [128, 136, 150],
    [150, 124, 104],
];

/// What a screen reader and a swatch's tooltip call each of the [`SWATCHES`], in their order.
const SWATCH_NAMES: [&str; 12] = ["Red", "Orange", "Ochre", "Olive", "Green", "Teal", "Blue", "Indigo", "Violet", "Plum", "Slate", "Brown"];

/// How many swatches stand in a row of the colour menu: the twelve make two rows of six.
const SWATCHES_PER_ROW: usize = 6;

/// A colour of the project as the framework's colour.
pub(crate) fn srgba_of(rgb: Rgb) -> Srgba {
    Srgba::from(Rgba::rgb(rgb[0], rgb[1], rgb[2]))
}

/// The "Color…" entry of the right-click menu `menu` (keyed `<menu>.color`): a submenu holding the
/// [`SWATCHES`] in rows of six, the `current` one selected. Returns the one picked, as the
/// `#rrggbb` the commands take; a pick of the colour already set returns it too, as a click on it
/// did, and the command finds nothing to change.
pub fn color_menu(ui: &mut Ui, menu: &str, current: Rgb) -> Option<String> {
    let swatches: Vec<(Label, Srgba)> = SWATCH_NAMES.iter().zip(SWATCHES).map(|(name, rgb)| (Label::from(*name), srgba_of(rgb))).collect();
    // The swatch is chosen by its place, so two swatches of one colour could never both show selected.
    let selected = SWATCHES.iter().position(|rgb| *rgb == current);
    let mut color = srgba_of(current);
    let mut picked = None;
    let _row = Menu::submenu_row_keyed(ui, "Color…", format!("{menu}.color"), true, None, |ui, _| {
        let shown = SwatchPalette::new("Color", Bind::bound(&mut color), &swatches).per_row(SWATCHES_PER_ROW).selected_swatch(selected).show(ui);
        if let Some(rgb) = shown.picked_swatch.and_then(|at| SWATCHES.get(at)) {
            picked = Some(srgba_of(*rgb).to_hex());
            Menu::close_after_pick(ui);
        }
    });
    picked
}

/// `build`'s value, built in a frame of its own. Each call of a builder chain returns a new copy of
/// the component, and a container's copy is some 1.6 KB; built in the statement that shows it, every
/// copy stays in the caller's frame until the statement ends, so while the container's body and
/// everything nested in it run. Built here, the caller holds the finished value alone. A container
/// whose body nests further containers is built this way.
#[inline(never)]
pub(crate) fn built_apart<T>(build: impl FnOnce() -> T) -> T {
    build()
}

/// Runs `show` in a frame of its own. A function called from one place only is folded into its
/// caller, so a dispatch (a match over panels, a run of dialogs) would hold the frames of every
/// part at once, for as long as any one of them runs and whatever it nests. Called through here,
/// each part's frame is on the stack only while that part runs.
#[inline(never)]
pub(crate) fn shown_apart(ui: &mut Ui, show: &mut dyn FnMut(&mut Ui)) {
    show(ui)
}

/// A tool window as all of them are: modeless (the workspace behind it stays live), titled `title`,
/// keyed `key` for agents, open while `open` is, with a close action in its title row, and not
/// resizable. Its body scrolls when it is taller than the room the window has, so on a large
/// interface scale or a small app window every control stays in reach. It sets no first place, so
/// it opens in the middle of the window; a caller whose window opens elsewhere passes
/// `Dialog::first_place`. The caller adds a footer or buttons and shows it.
pub fn tool_window<'a>(key: &str, title: &str, open: &'a mut bool) -> Dialog<'a> {
    Dialog::new(title.to_owned()).modeless().resizable(false).opened(Bind::bound(open)).automation_key(key.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_name_the_bound_shortcut_and_menu_labels_become_ids() {
        for (label, id) in [("Rename…", "rename"), ("Fill each 2 steps", "fillEach2Steps"), ("Route to this track only", "routeToThisTrackOnly"), ("", "")] {
            assert_eq!(menu_id(label), id);
        }
    }
}
