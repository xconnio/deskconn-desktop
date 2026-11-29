//! The theme's colors, and the terminal's own in libghostty's terms.

use ghostty_vt::style::{Palette, RgbColor};
use gpui::{Hsla, Rgba};

pub use deskconn_ui::theme::*;

/// The terminal's default foreground and background.
pub fn terminal_colors() -> (RgbColor, RgbColor) {
    let colors = terminal();
    (to_rgb(colors.foreground), to_rgb(colors.background))
}

/// The terminal's palette: libghostty's, with the theme's ANSI colors.
pub fn palette(default: Palette) -> Palette {
    let mut palette = default;
    for (slot, color) in palette.0.iter_mut().zip(terminal().ansi) {
        *slot = to_rgb(color);
    }
    palette
}

pub fn to_hsla(c: RgbColor) -> Hsla {
    Rgba {
        r: f32::from(c.r) / 255.,
        g: f32::from(c.g) / 255.,
        b: f32::from(c.b) / 255.,
        a: 1.,
    }
    .into()
}

fn to_rgb(c: u32) -> RgbColor {
    let [_, r, g, b] = c.to_be_bytes();
    RgbColor { r, g, b }
}
