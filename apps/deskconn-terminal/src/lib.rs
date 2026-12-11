//! DeskConn Terminal: terminals on your DeskConn machines, through the local deskconn daemon.
//!
//! `TerminalApp` is the app, for a window to show: `run` shows it alone, in a window of its own,
//! and other apps can show it among theirs, once they've called `init`.

pub mod account;
mod app;
mod daemon;
mod keys;
mod links;
mod mouse;
mod palette;
mod protocol;
mod search;
mod selection;
mod session;
mod settings;
mod settings_view;
mod standalone;
mod terminal_view;
mod theme;

use std::sync::LazyLock;

use gpui::{
    App, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowDecorations, WindowOptions, point, prelude::*, px,
    size,
};

pub use crate::app::{Emptied, TerminalApp};
pub use crate::settings_view::{Dismissed, OpenSettings, SettingsView};

use crate::app::{
    ActivateTab, CloseTab, GroupTabsByMachine, MoveTabLeft, MoveTabRight, NewTab, NewTabOn, NextTab, PreviousTab,
};
use crate::standalone::Standalone;
use crate::terminal_view::{
    Clear, Copy, DecreaseFontSize, FindText, IncreaseFontSize, Paste, Reset, ResetFontSize, SelectAll,
};
use deskconn_ui::Quit;

/// The window's app ID, by which a desktop knows the app, and finds its icon.
const APP_ID: &str = "io.xconn.deskconn.terminal";

/// What a Linux desktop is told of the app.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
const DESKTOP_ENTRY: deskconn_ui::desktop::Entry = deskconn_ui::desktop::Entry {
    app_id: APP_ID,
    // Not Terminal alone: that's the system's own terminal's name, on Ubuntu as on GNOME.
    name: "DeskConn Terminal",
    generic_name: "Terminal",
    comment: "Terminals on your machines",
    keywords: "deskconn;shell;ssh;remote;prompt;command;",
    icon: include_bytes!("../assets/icon.png"),
    categories: "System;TerminalEmulator;",
};

/// The runtime the sessions' connections run on.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("start the async runtime")
    });
    &RUNTIME
}

/// Runs the app alone, in a window of its own, until it's quit.
pub fn run() {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    if let Err(err) = deskconn_ui::desktop::register(&DESKTOP_ENTRY) {
        eprintln!("register with the desktop: {err:#}");
    }
    gpui_platform::application()
        .with_assets(deskconn_ui::Assets)
        .run(|cx: &mut App| {
            init(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let bounds = Bounds::centered(None, size(px(1100.), px(700.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("DeskConn Terminal".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(12.), px(14.))),
                }),
                window_decorations: Some(WindowDecorations::Client),
                app_id: Some(APP_ID.into()),
                window_min_size: Some(size(px(360.), px(200.))),
                ..Default::default()
            };
            let opening = cx.open_window(options, |window, cx| cx.new(|cx| Standalone::new(window, cx)));
            cx.spawn(async move |cx| {
                if let Err(err) = opening.await {
                    eprintln!("open the window: {err:#}");
                    std::process::exit(1);
                }
                cx.update(|cx| cx.activate(true));
            })
            .detach();
        });
}

/// Readies the app to be shown: its font, its settings and its keys. The app's assets need
/// `deskconn_ui::Assets`.
pub fn init(cx: &mut App) {
    cx.text_system()
        .add_fonts(terminal_view::fonts())
        .expect("load the terminal's font");
    let settings = settings::Settings::load();
    theme::set(settings.theme);
    cx.set_global(settings);
    bind_keys(cx);
}

/// The app's keys work while it has them: in a terminal, its machines or its palette. Settings
/// and quitting are the window's, whatever has the keys in it.
fn bind_keys(cx: &mut App) {
    let app = Some("TerminalApp");
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            KeyBinding::new("cmd-t", NewTab, app),
            KeyBinding::new("cmd-shift-k", NewTabOn, app),
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-,", OpenSettings, None),
            KeyBinding::new("cmd-w", CloseTab, app),
            KeyBinding::new("cmd-}", NextTab, app),
            KeyBinding::new("cmd-{", PreviousTab, app),
            KeyBinding::new("ctrl-tab", NextTab, app),
            KeyBinding::new("ctrl-shift-tab", PreviousTab, app),
            KeyBinding::new("cmd-shift-left", MoveTabLeft, app),
            KeyBinding::new("cmd-shift-right", MoveTabRight, app),
            KeyBinding::new("cmd-shift-g", GroupTabsByMachine, app),
            KeyBinding::new("cmd-f", FindText, Some("TerminalView")),
            KeyBinding::new("cmd-c", Copy, Some("Terminal")),
            KeyBinding::new("cmd-k", Clear, Some("Terminal")),
            KeyBinding::new("cmd-alt-k", Reset, Some("Terminal")),
            KeyBinding::new("cmd-v", Paste, Some("Terminal")),
            KeyBinding::new("cmd-a", SelectAll, Some("Terminal")),
            KeyBinding::new("cmd-=", IncreaseFontSize, Some("Terminal")),
            KeyBinding::new("cmd-+", IncreaseFontSize, Some("Terminal")),
            KeyBinding::new("cmd--", DecreaseFontSize, Some("Terminal")),
            KeyBinding::new("cmd-0", ResetFontSize, Some("Terminal")),
        ]);
    } else {
        cx.bind_keys([
            KeyBinding::new("ctrl-shift-t", NewTab, app),
            KeyBinding::new("ctrl-shift-k", NewTabOn, app),
            // Only once the last tab is closed, as programs in a terminal may take Ctrl+Q.
            KeyBinding::new("ctrl-q", Quit, Some("Home")),
            KeyBinding::new("ctrl-shift-w", CloseTab, app),
            KeyBinding::new("ctrl-,", OpenSettings, None),
            KeyBinding::new("ctrl-pagedown", NextTab, app),
            KeyBinding::new("ctrl-pageup", PreviousTab, app),
            KeyBinding::new("ctrl-tab", NextTab, app),
            KeyBinding::new("ctrl-shift-tab", PreviousTab, app),
            KeyBinding::new("ctrl-shift-left", MoveTabLeft, app),
            KeyBinding::new("ctrl-shift-right", MoveTabRight, app),
            KeyBinding::new("ctrl-shift-g", GroupTabsByMachine, app),
            KeyBinding::new("ctrl-shift-pageup", MoveTabLeft, app),
            KeyBinding::new("ctrl-shift-pagedown", MoveTabRight, app),
            // The later bindings of an action are the ones menus show.
            KeyBinding::new("ctrl-shift-f", FindText, Some("TerminalView")),
            KeyBinding::new("ctrl-insert", Copy, Some("Terminal")),
            KeyBinding::new("shift-insert", Paste, Some("Terminal")),
            KeyBinding::new("ctrl-shift-c", Copy, Some("Terminal")),
            KeyBinding::new("ctrl-shift-v", Paste, Some("Terminal")),
            KeyBinding::new("ctrl-shift-a", SelectAll, Some("Terminal")),
            KeyBinding::new("ctrl-shift-l", Clear, Some("Terminal")),
            KeyBinding::new("ctrl-shift-alt-l", Reset, Some("Terminal")),
            KeyBinding::new("ctrl-=", IncreaseFontSize, Some("Terminal")),
            KeyBinding::new("ctrl-+", IncreaseFontSize, Some("Terminal")),
            KeyBinding::new("ctrl--", DecreaseFontSize, Some("Terminal")),
            KeyBinding::new("ctrl-0", ResetFontSize, Some("Terminal")),
        ]);
    }

    // The first tabs by number: Alt+1 to Alt+9, and Alt+0 for the tenth; on macOS, Cmd+1 to
    // Cmd+9, as Cmd+0 resets the font size there.
    let tab_keys: &[&str] = if cfg!(target_os = "macos") {
        &[
            "cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-8", "cmd-9",
        ]
    } else {
        &[
            "alt-1", "alt-2", "alt-3", "alt-4", "alt-5", "alt-6", "alt-7", "alt-8", "alt-9", "alt-0",
        ]
    };
    cx.bind_keys(
        tab_keys
            .iter()
            .enumerate()
            .map(|(index, &key)| KeyBinding::new(key, ActivateTab(index), app)),
    );
}
