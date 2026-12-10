//! DeskConn Review: a git repository's uncommitted changes on your DeskConn machines, file by
//! file, to review what was written, by AI or not, before it's committed.
//!
//! `ReviewApp` is the app, for a window to show once `init` has been called. DeskConn Desktop
//! shows it; it doesn't run alone yet. Its diffs are in the terminal's font, which DeskConn
//! loads.

mod app;
mod diff;
mod field;
mod noise;
mod picker;
mod selection;
mod source;
mod state;

use gpui::{App, KeyBinding};

pub use crate::app::ReviewApp;

use crate::app::{
    ClearSelection, CopySelection, EditPath, NextCommit, NextFile, OpenRepository, PreviousCommit, PreviousFile,
    Refresh, SelectAll, ToggleTerminal,
};

/// Readies the app to be shown: its keys. Its assets need `deskconn_ui::Assets`.
pub fn init(cx: &mut App) {
    let app = Some("ReviewApp");
    let (refresh, edit_path, open, copy, select_all) = if cfg!(target_os = "macos") {
        ("cmd-r", "cmd-l", "cmd-o", "cmd-c", "cmd-a")
    } else {
        ("ctrl-r", "ctrl-l", "ctrl-o", "ctrl-c", "ctrl-a")
    };
    cx.bind_keys([
        KeyBinding::new("f5", Refresh, app),
        KeyBinding::new(refresh, Refresh, app),
        KeyBinding::new(edit_path, EditPath, app),
        KeyBinding::new(open, OpenRepository, app),
        KeyBinding::new(copy, CopySelection, app),
        KeyBinding::new(select_all, SelectAll, app),
        KeyBinding::new("escape", ClearSelection, app),
        KeyBinding::new("down", NextFile, app),
        KeyBinding::new("j", NextFile, app),
        KeyBinding::new("up", PreviousFile, app),
        KeyBinding::new("k", PreviousFile, app),
        // Older and newer commits, as the list has them, the latest first.
        KeyBinding::new("]", NextCommit, app),
        KeyBinding::new("alt-down", NextCommit, app),
        KeyBinding::new("[", PreviousCommit, app),
        KeyBinding::new("alt-up", PreviousCommit, app),
        // The terminal's, in it as out of it, as VS Code's.
        KeyBinding::new("ctrl-`", ToggleTerminal, Some("Review")),
    ]);
}
