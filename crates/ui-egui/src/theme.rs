//! The app's look as framework data: the two library themes (`themes/*.json`) the preferences pick
//! between, the root env the preferences ask for, and the UI font stack. One style (flat faces with
//! tight corners, one accent for what is lit, on, chosen or playing) in three palettes that differ
//! only in colour: Charcoal, the default, cool slate greys with a violet accent (the app icon's
//! colour); Dark, the same deeper towards blue-black; Light, cool light greys with dark lettering
//! and a deeper violet. Nothing is sampled from any other application's screens (AGENTS.md §2).

use std::sync::{Arc, OnceLock};

use craft::audio::ui::meter::MeterLook;
use craft::behavior::MotionMode;
use craft::theme::{ContrastChoice, ModeChoice, ThemeDef, ThemeId};
use craft::timeline::ui::TransportLook;
use craft::ui::fonts::{EmbeddedFace, Emoji, FontRef, LanguageScripts, UiFonts, emoji_icon_font, noto_emoji};
use craft::ui::runtime::drag::DragBadgeLook;
use craft::ui::runtime::env::{RootEnv, Scale};
use loopcraft_engine::Theme;
use loopcraft_engine::prefs::Prefs;

/// Roboto Condensed (SIL OFL 1.1, see ATTRIBUTION.md), a variable font: one file gives both faces.
const UI_FONT: &[u8] = include_bytes!("../../../assets/fonts/RobotoCondensed-Variable.ttf");

/// The shared craft-fonts faces for other scripts; empty unless built with `CRAFT_FONTS_DIR` (build.rs).
static CRAFT_FONTS: &[EmbeddedFace] = include!(concat!(env!("OUT_DIR"), "/craft_fonts.rs"));

/// Charcoal: dark only, with its high-contrast values.
const CHARCOAL_FILE: &[u8] = include_bytes!("../themes/loopcraft-charcoal.json");
/// Dark and Light: one theme in its two modes.
const DESK_FILE: &[u8] = include_bytes!("../themes/loopcraft-desk.json");

/// The font stack with the app face and the craft faces, for `embed::install`. Dense panels need
/// narrow letters, so Roboto Condensed leads the interface family; the medium weight of headers
/// and displays comes from the framework's text roles on the same variable face.
// `Emoji` is `#[non_exhaustive]`: outside its crate it is built by assigning fields.
#[allow(clippy::field_reassign_with_default)]
pub fn fonts<'a>(scripts: &'a dyn LanguageScripts) -> UiFonts<'a> {
    // The star that marks a favourite, which the app's face lacks: egui's monochrome emoji faces.
    let mut emoji = Emoji::default();
    emoji.monochrome = noto_emoji();
    let mut fonts = UiFonts::new(scripts).app_face("Roboto Condensed", egui::FontData::from_static(UI_FONT), &[FontRef::proportional()]);
    if let Some(icons) = emoji_icon_font() {
        fonts = fonts.app_face("emoji-icon-font", icons, &[FontRef::proportional()]);
    }
    fonts.emoji(emoji).craft_faces(CRAFT_FONTS)
}

/// The root env the preferences ask for: the library theme and its mode, contrast, motion, scale,
/// no tooltips, and the app-wide looks (the drag badge's landing edge, the desk meter, the
/// sequencer transport).
pub fn root_env(prefs: &Prefs, base: RootEnv) -> RootEnv {
    let (theme, dark) = library(prefs.theme);
    let mut env = base
        .mode(if dark { ModeChoice::Dark } else { ModeChoice::Light })
        .contrast(if prefs.high_contrast { ContrastChoice::High } else { ContrastChoice::Standard })
        .motion(if prefs.reduce_motion { MotionMode::Reduced } else { MotionMode::Full })
        .scale(Scale::new(prefs.ui_scale as f32))
        .tooltips(false);
    if let Some(theme) = theme {
        env = env.library_theme(Arc::clone(theme));
    }
    // Escape in a field gives the keyboard back to the window (the typing keyboard, the shortcuts), as it always did.
    env.escape_leaves_fields = true;
    env.values.set(DragBadgeLook::Status).set(MeterLook::Desk).set(TransportLook::Sequencer);
    env
}

/// The parsed def and dark flag of a theme, for the theme chips.
// PLAN: `Option` because a theme file that fails to parse has no def; settings-performance-w5 shows the framework's default look for `None`.
pub(crate) fn def(theme: Theme) -> Option<(&'static ThemeDef, bool)> {
    let (def, dark) = library(theme);
    def.map(|def| (def.as_ref(), dark))
}

/// The one map from the preference to a library theme and whether it shows in dark mode. A theme
/// whose file fails to parse has none: the root env then keeps the framework's own default theme.
fn library(theme: Theme) -> (Option<&'static Arc<ThemeDef>>, bool) {
    static CHARCOAL: OnceLock<Option<Arc<ThemeDef>>> = OnceLock::new();
    static DESK: OnceLock<Option<Arc<ThemeDef>>> = OnceLock::new();
    match theme {
        Theme::Charcoal => (CHARCOAL.get_or_init(|| parsed(CHARCOAL_FILE)).as_ref(), true),
        Theme::Dark => (DESK.get_or_init(|| parsed(DESK_FILE)).as_ref(), true),
        Theme::Light => (DESK.get_or_init(|| parsed(DESK_FILE)).as_ref(), false),
    }
}

/// The theme in `bytes`; a file that fails to parse (which the tests below rule out) gives the
/// suite's default theme, so the app still opens in a complete look.
fn parsed(bytes: &[u8]) -> Option<Arc<ThemeDef>> {
    let own = craft::theme::format::parse(bytes).map(|file| file.theme).ok();
    let theme = own.or_else(|| craft::theme::builtins().iter().find(|t| t.id == ThemeId::suite_default()).cloned());
    theme.map(Arc::new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft::ui::fonts::{I18nScripts, SystemFonts};

    #[test]
    fn every_symbol_the_interface_letters_with_has_a_glyph() {
        let ctx = egui::Context::default();
        // The app's own faces only: what the installed fonts of the machine running the test have says nothing.
        fonts(&I18nScripts).system_fonts(SystemFonts::Off).install(&ctx);
        // Fonts set in a pass are there from the next one.
        for _ in 0..2 {
            ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        }
        // Every character outside ASCII in the interface's lettering.
        let symbols = "\u{b0}\u{b1}\u{b7}\u{d7}\u{e9}\u{2013}\u{2014}\u{2022}\u{2026}\u{2212}\u{2605}";
        let face = egui::FontId::new(12.0, FontRef::proportional().family());
        let missing: String = symbols.chars().filter(|c| !ctx.fonts_mut(|fonts| fonts.has_glyph(&face, *c))).collect();
        assert!(missing.is_empty(), "no glyph for {:?} in {face:?}", missing.escape_unicode().to_string());
    }

    #[test]
    fn lettering_and_marks_stand_out_from_what_they_are_on_in_every_theme() {
        for (name, bytes) in [("loopcraft-charcoal.json", CHARCOAL_FILE), ("loopcraft-desk.json", DESK_FILE)] {
            let file = match craft::theme::format::parse(bytes) {
                Ok(file) => file,
                Err(errors) => panic!("{name} does not parse:\n{errors}"),
            };
            // Every mode the theme has, in standard and high contrast, compact and comfortable.
            let report = craft::theme::report::contrast_report(&file.theme);
            assert!(!report.appearances.is_empty(), "{name}: the sweep resolved no appearance");
            for appearance in &report {
                assert!(appearance.warnings.is_empty(), "{name}, {}: {:?}", appearance.label(), appearance.warnings);
            }
        }
    }
}
