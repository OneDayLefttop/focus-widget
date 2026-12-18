//! Color palette and typography for Focus Widget.
//!
//! The palette is resolved at runtime so Light/Dark/System can switch without
//! changing any layout code. All UI code reads these functions instead of
//! compile-time color constants.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::storage::config::ThemeMode;

static LIGHT_MODE: AtomicBool = AtomicBool::new(false);

fn pick(light: u32, dark: u32) -> u32 {
    if LIGHT_MODE.load(Ordering::Relaxed) {
        light
    } else {
        dark
    }
}

/// True when the resolved palette is the light one.
pub fn is_light() -> bool {
    LIGHT_MODE.load(Ordering::Relaxed)
}

pub fn set_light(light: bool) {
    LIGHT_MODE.store(light, Ordering::Relaxed);
}

/// Resolve `ThemeMode` (using the Windows system theme for `System`) and store
/// the result. Returns true when the resolved palette is light.
pub fn apply_mode(mode: ThemeMode) -> bool {
    let light = match mode {
        ThemeMode::System => crate::platform::system_uses_light_theme(),
        ThemeMode::Light => true,
        ThemeMode::Dark => false,
    };
    set_light(light);
    light
}

pub fn bar_bg() -> u32 {
    pick(0xFAFBFC, 0x192331)
}
pub fn elevated_bg() -> u32 {
    pick(0xFFFFFF, 0x1E2A3A)
}
pub fn input_bg() -> u32 {
    pick(0xF0F3F7, 0x121A25)
}
pub fn border() -> u32 {
    pick(0xCDD5DF, 0x2C3A4E)
}
pub fn border_faint() -> u32 {
    pick(0xE2E8EF, 0x243144)
}
pub fn text() -> u32 {
    pick(0x192331, 0xE8EEF5)
}
pub fn text_muted() -> u32 {
    pick(0x526174, 0x93A4B8)
}
pub fn text_dim() -> u32 {
    pick(0x7A8898, 0x6B7D93)
}
pub fn accent() -> u32 {
    pick(0x007565, 0x76E4C4)
}
pub fn accent_hover() -> u32 {
    pick(0x006A5C, 0x8AEED2)
}
pub fn on_accent() -> u32 {
    pick(0xFFFFFF, 0x0E1B1A)
}
pub fn warn() -> u32 {
    pick(0x995600, 0xF5C780)
}
pub fn warn_surface() -> u32 {
    pick(0xFBEED8, 0x263445)
}
pub fn danger() -> u32 {
    pick(0xB42318, 0xF08A8A)
}
pub fn surface() -> u32 {
    pick(0xE8EDF2, 0x263445)
}
pub fn surface_hover() -> u32 {
    pick(0xDCE3EB, 0x32445B)
}
pub fn selected_row() -> u32 {
    pick(0xDDF0EB, 0x21423D)
}
pub fn hover_row() -> u32 {
    pick(0xE8EDF2, 0x26364A)
}
pub fn tooltip_bg() -> u32 {
    pick(0xFFFFFF, 0x101821)
}
pub fn ok_dim() -> u32 {
    pick(0x2F7A6B, 0x5FA895)
}

pub const FONT_UI: &str = "Segoe UI Variable Text";
pub const FONT_DISPLAY: &str = "Segoe UI Variable Display";
pub const FONT_MONO: &str = "Consolas";

/// Parse "#RRGGBB" or "RRGGBB" project colors into 0xRRGGBB.
pub fn parse_hex_color(value: &str) -> Option<u32> {
    let hex = value.trim().trim_start_matches('#');
    if hex.len() == 6 || hex.len() == 8 {
        u32::from_str_radix(&hex[..6], 16).ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_switches_between_dark_and_light() {
        set_light(false);
        assert_eq!(bar_bg(), 0x192331);
        assert_eq!(text(), 0xE8EEF5);
        assert_eq!(accent(), 0x76E4C4);
        assert_eq!(warn(), 0xF5C780);
        assert_eq!(on_accent(), 0x0E1B1A);
        assert_eq!(surface(), 0x263445);
        assert_eq!(border(), 0x2C3A4E);

        set_light(true);
        assert_eq!(bar_bg(), 0xFAFBFC);
        assert_eq!(text(), 0x192331);
        assert_eq!(text_muted(), 0x526174);
        assert_eq!(accent(), 0x007565);
        assert_eq!(warn(), 0x995600);
        assert_eq!(on_accent(), 0xFFFFFF);
        assert_eq!(surface(), 0xE8EDF2);
        assert_eq!(border(), 0xCDD5DF);

        set_light(false);
    }
}
