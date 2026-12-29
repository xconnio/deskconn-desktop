//! The apps' colors, and the terminal's palette, in the theme picked in the settings.

use std::sync::atomic::{AtomicU8, Ordering};

use gpui::{Hsla, rgb};
use serde::{Deserialize, Serialize};

/// A theme, by the name it has in `settings.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Default,
    /// The dark Ubuntu palette of Ubuntu 26.04's terminal, Ptyxis: white on aubergine.
    Ubuntu,
}

impl Theme {
    pub const ALL: [Theme; 2] = [Theme::Default, Theme::Ubuntu];

    /// The theme's name, as the settings show it.
    pub fn label(self) -> &'static str {
        match self {
            Theme::Default => "Default",
            Theme::Ubuntu => "Ubuntu",
        }
    }
}

struct Colors {
    background: u32,
    foreground: u32,
    /// The 16 ANSI colors: normal, then bright. The rest of the 256 are libghostty's.
    ansi: [u32; 16],
    titlebar: u32,
    tab_active: u32,
    tab_hover: u32,
    border: u32,
    /// A list of files beside a text, the edge between them, and a bar over the text.
    sidebar: u32,
    sidebar_edge: u32,
    text_bar: u32,
    muted: u32,
    error: u32,
    /// What's picked out.
    accent: u32,
    /// What's selected in the terminal is drawn over with this.
    selection: Hsla,
    close_hover: u32,
}

const DEFAULT: Colors = Colors {
    background: 0x1e1e1e,
    foreground: 0xd4d4d4,
    ansi: [
        0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, 0x666666, 0xf14c4c, 0x23d18b,
        0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
    ],
    titlebar: 0x141416,
    tab_active: 0x1e1e1e,
    tab_hover: 0x26262a,
    border: 0x2c2c30,
    sidebar: 0x21211d,
    sidebar_edge: 0x3e3d32,
    text_bar: 0x272822,
    muted: 0x94a3b8,
    error: 0xf87171,
    accent: 0x60a5fa,
    selection: Hsla {
        h: 0.58,
        s: 0.6,
        l: 0.6,
        a: 0.3,
    },
    close_hover: 0xc42b1c,
};

/// Ptyxis's "Ubuntu" palette, dark, as Ubuntu 26.04 ships it; the app around it in aubergines.
const UBUNTU: Colors = Colors {
    background: 0x300a24,
    foreground: 0xffffff,
    ansi: [
        0x1b1b1b, 0xcc1a12, 0x4e9a06, 0xc4a000, 0x3667a6, 0x7f5985, 0x06989a, 0xd5d5d5, 0x838383, 0xf93632, 0x8ae234,
        0xfce94f, 0x729fcf, 0xad7fa8, 0x34e2e2, 0xeeeeec,
    ],
    titlebar: 0x220619,
    tab_active: 0x300a24,
    tab_hover: 0x3c1430,
    border: 0x4a1f3d,
    sidebar: 0x2a0920,
    sidebar_edge: 0x4a1f3d,
    text_bar: 0x3c1430,
    muted: 0xb8a2b2,
    error: 0xf93632,
    accent: 0xe95420,
    // White, as Ptyxis draws it.
    selection: Hsla {
        h: 0.,
        s: 0.,
        l: 1.,
        a: 0.25,
    },
    close_hover: 0xc42b1c,
};

static CURRENT: AtomicU8 = AtomicU8::new(Theme::Default as u8);

/// Picks the theme the app is drawn in from now on.
pub fn set(theme: Theme) {
    CURRENT.store(theme as u8, Ordering::Relaxed);
}

fn colors() -> &'static Colors {
    if CURRENT.load(Ordering::Relaxed) == Theme::Ubuntu as u8 {
        &UBUNTU
    } else {
        &DEFAULT
    }
}

pub fn background() -> Hsla {
    rgb(colors().background).into()
}

pub fn foreground() -> Hsla {
    rgb(colors().foreground).into()
}

pub fn titlebar() -> Hsla {
    rgb(colors().titlebar).into()
}

/// A panel beside the content, as a list to pick from: nearer the title bar's shade than the
/// background's, set apart from the content.
pub fn panel() -> Hsla {
    let (dark, light) = (colors().titlebar, colors().background);
    let mix = |shift: u32| ((((dark >> shift) & 0xff) * 3 + ((light >> shift) & 0xff)) / 4) << shift;
    rgb(mix(16) | mix(8) | mix(0)).into()
}

pub fn tab_active() -> Hsla {
    rgb(colors().tab_active).into()
}

pub fn tab_hover() -> Hsla {
    rgb(colors().tab_hover).into()
}

pub fn border() -> Hsla {
    rgb(colors().border).into()
}

/// A list of files beside a text.
pub fn sidebar() -> Hsla {
    rgb(colors().sidebar).into()
}

/// The edge between such a list and the text, or between two texts.
pub fn sidebar_edge() -> Hsla {
    rgb(colors().sidebar_edge).into()
}

/// A bar over a text, as to find something in it.
pub fn text_bar() -> Hsla {
    rgb(colors().text_bar).into()
}

pub fn muted() -> Hsla {
    rgb(colors().muted).into()
}

pub fn error() -> Hsla {
    rgb(colors().error).into()
}

pub fn accent() -> Hsla {
    rgb(colors().accent).into()
}

/// What's selected in the terminal is drawn over with this.
pub fn selection() -> Hsla {
    colors().selection
}

pub fn close_hover() -> Hsla {
    rgb(colors().close_hover).into()
}

/// A terminal's colors in the theme, as 0xRRGGBB: its default foreground and background, and
/// the 16 ANSI colors, normal then bright.
pub struct TerminalColors {
    pub foreground: u32,
    pub background: u32,
    pub ansi: [u32; 16],
}

pub fn terminal() -> TerminalColors {
    let colors = colors();
    TerminalColors {
        foreground: colors.foreground,
        background: colors.background,
        ansi: colors.ansi,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themes_are_named_in_lowercase() {
        assert_eq!(serde_json::from_str::<Theme>("\"ubuntu\"").unwrap(), Theme::Ubuntu);
        assert_eq!(serde_json::to_string(&Theme::Default).unwrap(), "\"default\"");
    }
}
