//! The apps' zoom: one scale for all of the UI, text and the room around it, as a browser zooms a
//! page. Ctrl+=, Ctrl+- and Ctrl+0 (Cmd on macOS) change it, and it's kept for the next run.
//!
//! As in Zed, it's the windows' rem size: sizes are given in rems, as GPUI's `text_sm`, `px_2`
//! and the like are, and as `rems_from_px` gives them, and so scale with it.

use std::path::PathBuf;

use gpui::{App, Global, KeyBinding, Pixels, Rems, Window, actions, rems};
use serde::{Deserialize, Serialize};

actions!(
    zoom,
    [
        /// Makes everything larger.
        ZoomIn,
        /// Makes everything smaller.
        ZoomOut,
        /// Back to the usual size.
        ResetZoom
    ]
);

/// The zooms to step through, as browsers have them.
const LEVELS: [f32; 11] = [0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5];
/// An em at the usual size, as GPUI has it.
const REM: f32 = 16.;

struct Zoom(f32);

impl Global for Zoom {}

/// A size given in pixels at the usual zoom, in rems, so that it scales with the zoom.
pub const fn rems_from_px(px: f32) -> Rems {
    rems(px / REM)
}

/// The zoom: 1 for the usual size.
pub fn zoom(cx: &App) -> f32 {
    cx.try_global::<Zoom>().map_or(1., |zoom| zoom.0)
}

/// What rems are in pixels in window.
pub fn to_pixels(size: Rems, window: &Window) -> Pixels {
    size.to_pixels(window.rem_size())
}

/// Sets the window's rem size to the zoom: called as the window is drawn, before what's in it.
pub fn apply(window: &mut Window, cx: &App) {
    let rem = gpui::px(REM * zoom(cx));
    if window.rem_size() != rem {
        window.set_rem_size(rem);
    }
}

/// The next zoom from zoom, larger or smaller.
fn step(zoom: f32, larger: bool) -> f32 {
    if larger {
        LEVELS.into_iter().find(|&level| level > zoom + 0.001)
    } else {
        LEVELS.into_iter().rev().find(|&level| level < zoom - 0.001)
    }
    .unwrap_or(zoom)
}

/// Loads the zoom kept from the last run, and binds the keys that change it.
pub fn init(cx: &mut App) {
    let saved = load().map_or(1., |saved| saved.zoom);
    cx.set_global(Zoom(clamp(saved)));
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            KeyBinding::new("cmd-=", ZoomIn, None),
            KeyBinding::new("cmd-+", ZoomIn, None),
            KeyBinding::new("cmd--", ZoomOut, None),
            KeyBinding::new("cmd-0", ResetZoom, None),
        ]);
    } else {
        cx.bind_keys([
            KeyBinding::new("ctrl-=", ZoomIn, None),
            KeyBinding::new("ctrl-+", ZoomIn, None),
            KeyBinding::new("ctrl--", ZoomOut, None),
            KeyBinding::new("ctrl-0", ResetZoom, None),
        ]);
    }
    cx.on_action(|_: &ZoomIn, cx| change(step(zoom(cx), true), cx));
    cx.on_action(|_: &ZoomOut, cx| change(step(zoom(cx), false), cx));
    cx.on_action(|_: &ResetZoom, cx| change(1., cx));
}

/// A zoom, as one of the levels allows.
fn clamp(level: f32) -> f32 {
    if level.is_finite() {
        level.clamp(LEVELS[0], LEVELS[LEVELS.len() - 1])
    } else {
        1.
    }
}

fn change(level: f32, cx: &mut App) {
    let level = clamp(level);
    if level == zoom(cx) {
        return;
    }
    cx.set_global(Zoom(level));
    if let Err(err) = save(&Saved { zoom: level }) {
        eprintln!("Couldn't keep the zoom: {err:#}");
    }
    cx.refresh_windows();
}

#[derive(Serialize, Deserialize)]
struct Saved {
    zoom: f32,
}

fn file() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("deskconn").join("zoom.json"))
}

fn load() -> Option<Saved> {
    let text = std::fs::read_to_string(file()?).ok()?;
    match serde_json::from_str(&text) {
        Ok(saved) => Some(saved),
        Err(err) => {
            eprintln!("Couldn't read the zoom kept: {err}");
            None
        }
    }
}

fn save(saved: &Saved) -> anyhow::Result<()> {
    let file = file().ok_or_else(|| anyhow::anyhow!("no configuration folder"))?;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Written aside and moved into place, so that a crash doesn't leave half a file.
    let temporary = file.with_extension(format!("json.{}", std::process::id()));
    std::fs::write(&temporary, serde_json::to_vec(saved)?)?;
    std::fs::rename(&temporary, &file).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_through_the_levels_and_stops_at_the_ends() {
        assert_eq!(step(1., true), 1.1);
        assert_eq!(step(1., false), 0.9);
        assert_eq!(step(2.5, true), 2.5);
        assert_eq!(step(0.67, false), 0.67);
        // From between two levels, to the nearer one that way.
        assert_eq!(step(1.05, true), 1.1);
        assert_eq!(step(1.05, false), 1.);
    }

    #[test]
    fn keeps_a_saved_zoom_in_range() {
        assert_eq!(clamp(9.), 2.5);
        assert_eq!(clamp(0.1), 0.67);
        assert_eq!(clamp(f32::NAN), 1.);
    }

    #[test]
    fn rems_are_pixels_at_the_usual_zoom() {
        assert_eq!(rems_from_px(24.).to_pixels(gpui::px(REM)), gpui::px(24.));
        assert_eq!(rems_from_px(24.).to_pixels(gpui::px(REM * 1.5)), gpui::px(36.));
    }
}
