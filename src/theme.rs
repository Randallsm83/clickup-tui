//! Spaceduck theme colors for the TUI
//!
//! Based on https://github.com/pineapplegiant/spaceduck

use ratatui::style::Color;

// Spaceduck palette. Names describe the actual RGB, not the ANSI slot the
// colour happens to occupy — `PURPLE` for gold was actively misleading.
pub const FG: Color = Color::Rgb(236, 240, 193); // #ecf0c1
pub const GOLD: Color = Color::Rgb(242, 206, 0); // #f2ce00 (ANSI magenta slot)
pub const PINK: Color = Color::Rgb(206, 111, 143); // #ce6f8f
pub const GREEN: Color = Color::Rgb(92, 204, 150); // #5ccc96
pub const ORANGE: Color = Color::Rgb(227, 52, 0); // #e33400 (ANSI red slot)
pub const BLUE: Color = Color::Rgb(0, 163, 204); // #00a3cc
pub const VIOLET: Color = Color::Rgb(122, 92, 204); // #7a5ccc
pub const LAVENDER: Color = Color::Rgb(179, 161, 230); // #b3a1e6

/// The terminal background this theme assumes. `ensure_legible` is calibrated
/// against it: ClickUp ships near-black status chips that would otherwise be
/// invisible here.
#[allow(dead_code)] // Documents the background ensure_legible is calibrated against.
pub const BG: Color = Color::Rgb(15, 17, 27); // #0f111b

// Semantic colors
pub const SELECTED_BG: Color = Color::Rgb(30, 34, 54); // Slightly lighter bg
pub const MUTED: Color = Color::Rgb(100, 100, 120);

// Tab colors
pub const TAB_ACTIVE: Color = BLUE;
pub const TAB_INACTIVE: Color = MUTED;

/// Parse a `#rrggbb` colour from the ClickUp API. Returns `None` for anything
/// malformed so the caller can fall back to normal text colour.
pub fn color_from_hex(hex: &str) -> Option<Color> {
    let s = hex.strip_prefix('#')?;
    if s.len() != 6 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some(Color::Rgb(r, g, b))
}

/// Relative luminance, 0.0..=1.0 (ITU-R BT.709 coefficients).
fn luminance(r: u8, g: u8, b: u8) -> f32 {
    (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32) / 255.0
}

/// Lighten a colour that would be unreadable against [`BG`].
///
/// ClickUp workspaces really do use `#000000` for statuses like "canceled";
/// rendered as-is on a `#0f111b` background that label is invisible.
pub fn ensure_legible(color: Color) -> Color {
    const MIN_LUMINANCE: f32 = 0.35;
    let Color::Rgb(r, g, b) = color else {
        return color;
    };
    if luminance(r, g, b) >= MIN_LUMINANCE {
        return color;
    }
    // Mix 60% white, which lifts pure black clear of the threshold while
    // preserving the hue of merely-dark colours.
    let mix = |c: u8| ((c as f32) * 0.4 + 255.0 * 0.6) as u8;
    Color::Rgb(mix(r), mix(g), mix(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_from_hex_rejects_malformed() {
        assert_eq!(color_from_hex(""), None);
        assert_eq!(color_from_hex("#12345"), None);
        assert_eq!(color_from_hex("rgb(1,2,3)"), None);
        assert_eq!(color_from_hex("#12345g"), None);
        assert_eq!(color_from_hex("1090e0"), None);
        assert_eq!(color_from_hex("#1090e0"), Some(Color::Rgb(16, 144, 224)));
    }

    #[test]
    fn ensure_legible_lifts_black_clear_of_the_background() {
        let Color::Rgb(r, g, b) = ensure_legible(Color::Rgb(0, 0, 0)) else {
            panic!("expected an rgb colour");
        };
        assert!(
            luminance(r, g, b) >= 0.35,
            "black must be lifted above the legibility floor, got {}",
            luminance(r, g, b)
        );
    }

    #[test]
    fn ensure_legible_leaves_bright_colors_alone() {
        let bright = Color::Rgb(92, 204, 150);
        assert_eq!(ensure_legible(bright), bright);
    }
}
