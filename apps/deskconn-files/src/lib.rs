//! DeskConn Files: the files on your DeskConn machines, to browse, transfer and manage.
//!
//! `FilesApp` is the app, for a window to show once `init` has been called. DeskConn Desktop
//! shows it; it doesn't run alone yet.

mod app;
mod dialog;
mod folder;
mod kind;
#[cfg(target_os = "linux")]
mod mount;
mod offer;
mod play;
mod preview;
pub mod source;

use gpui::{App, KeyBinding};

pub use crate::app::FilesApp;

use crate::app::{CloseTab, NewTab, NextTab, PreviousTab};
use crate::folder::{
    Back, Copy, Cut, Delete, Forward, GoTo, NewFolder, Open, OpenInTab, Paste, Refresh, Rename, SelectAbove,
    SelectBelow, SelectNext, SelectPrevious, ToggleHidden, Up, Upload,
};

/// Readies the app to be shown: its keys. Its assets need `deskconn_ui::Assets`.
pub fn init(cx: &mut App) {
    let app = Some("FilesApp");
    let folder = Some("FilesFolder");
    cx.bind_keys([
        KeyBinding::new("ctrl-tab", NextTab, app),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, app),
        KeyBinding::new("right", SelectNext, folder),
        KeyBinding::new("left", SelectPrevious, folder),
        KeyBinding::new("down", SelectBelow, folder),
        KeyBinding::new("up", SelectAbove, folder),
        KeyBinding::new("backspace", Up, folder),
        KeyBinding::new("f5", Refresh, folder),
    ]);
    // As the system's own file manager has them. The later bindings of an action are the ones
    // menus show.
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            KeyBinding::new("cmd-t", NewTab, app),
            KeyBinding::new("cmd-w", CloseTab, app),
            KeyBinding::new("cmd-down", Open, folder),
            KeyBinding::new("cmd-enter", OpenInTab, folder),
            KeyBinding::new("cmd-[", Back, folder),
            KeyBinding::new("cmd-]", Forward, folder),
            KeyBinding::new("cmd-up", Up, folder),
            KeyBinding::new("cmd-shift-g", GoTo, folder),
            KeyBinding::new("cmd-r", Refresh, folder),
            KeyBinding::new("cmd-shift-n", NewFolder, folder),
            KeyBinding::new("cmd-u", Upload, folder),
            KeyBinding::new("cmd-c", Copy, folder),
            KeyBinding::new("cmd-x", Cut, folder),
            KeyBinding::new("cmd-v", Paste, folder),
            KeyBinding::new("enter", Rename, folder),
            KeyBinding::new("cmd-backspace", Delete, folder),
            KeyBinding::new("cmd->", ToggleHidden, folder),
        ]);
    } else {
        cx.bind_keys([
            KeyBinding::new("ctrl-t", NewTab, app),
            KeyBinding::new("ctrl-w", CloseTab, app),
            KeyBinding::new("enter", Open, folder),
            KeyBinding::new("ctrl-enter", OpenInTab, folder),
            KeyBinding::new("alt-left", Back, folder),
            KeyBinding::new("alt-right", Forward, folder),
            KeyBinding::new("alt-up", Up, folder),
            KeyBinding::new("ctrl-l", GoTo, folder),
            KeyBinding::new("ctrl-r", Refresh, folder),
            KeyBinding::new("ctrl-shift-n", NewFolder, folder),
            KeyBinding::new("ctrl-u", Upload, folder),
            KeyBinding::new("ctrl-c", Copy, folder),
            KeyBinding::new("ctrl-x", Cut, folder),
            KeyBinding::new("ctrl-v", Paste, folder),
            KeyBinding::new("f2", Rename, folder),
            KeyBinding::new("delete", Delete, folder),
            KeyBinding::new("ctrl-h", ToggleHidden, folder),
        ]);
    }
}
