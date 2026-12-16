//! Color palette and typography for Focus Widget.

pub const BAR_BG: u32 = 0x192331;
pub const ELEVATED_BG: u32 = 0x1E2A3A;
pub const INPUT_BG: u32 = 0x121A25;
pub const BORDER: u32 = 0x2C3A4E;
pub const BORDER_FAINT: u32 = 0x243144;
pub const TEXT: u32 = 0xE8EEF5;
pub const TEXT_MUTED: u32 = 0x93A4B8;
pub const TEXT_DIM: u32 = 0x6B7D93;
pub const ACCENT: u32 = 0x76E4C4;
pub const ACCENT_HOVER: u32 = 0x8AEED2;
pub const ON_ACCENT: u32 = 0x0E1B1A;
pub const WARN: u32 = 0xF5C780;
pub const DANGER: u32 = 0xF08A8A;
pub const SURFACE: u32 = 0x263445;
pub const SURFACE_HOVER: u32 = 0x32445B;
pub const SELECTED_ROW: u32 = 0x21423D;
pub const HOVER_ROW: u32 = 0x26364A;
pub const TOOLTIP_BG: u32 = 0x101821;
pub const OK_DIM: u32 = 0x5FA895;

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
