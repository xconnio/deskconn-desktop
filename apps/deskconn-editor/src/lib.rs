//! DeskConn Editor: the text files on your DeskConn machines, to edit.
//!
//! `EditorApp` is the app, for a window to show once `init` has been called: `run` shows it alone,
//! in a window of its own, and DeskConn Desktop shows it among its apps. Its text is in the
//! terminal's font, which `deskconn_terminal::init` loads.

mod app;
mod buffer;
mod diff;
mod document;
mod find;
mod highlight;
mod icons;
mod line;
mod parts;
mod patch;
mod picker;
mod review;
mod source;
mod standalone;
mod state;
mod tree;
mod view;
mod wrap;

use gpui::{
    App, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowDecorations, WindowOptions, point, prelude::*, px,
    size,
};

pub use crate::app::EditorApp;

use crate::app::{
    CloseTab, Find, FindNext, FindPrevious, New, NextTab, OpenFile, OpenFolder, PreviousTab, Reload, Replace, Save,
    SaveAs, SplitDown, SplitRight, ToggleReview,
};
use crate::standalone::Standalone;

/// The window's app ID, by which a desktop knows the app.
const APP_ID: &str = "io.xconn.deskconn.editor";

/// Runs the app alone, in a window of its own, until it's quit.
pub fn run() {
    gpui_platform::application()
        .with_assets(deskconn_ui::Assets)
        .run(|cx: &mut App| {
            deskconn_ui::zoom::init(cx);
            deskconn_terminal::init(cx);
            init(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let bounds = Bounds::centered(None, size(px(1200.), px(760.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("DeskConn Editor".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(12.), px(14.))),
                }),
                window_decorations: Some(WindowDecorations::Client),
                app_id: Some(APP_ID.into()),
                window_min_size: Some(size(px(560.), px(240.))),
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

/// Readies the app to be shown: its keys. Its assets need `deskconn_ui::Assets`.
pub fn init(cx: &mut App) {
    let app = Some("EditorApp");
    // The later bindings of an action are the ones menus show.
    cx.bind_keys([
        KeyBinding::new("ctrl-tab", NextTab, app),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, app),
        KeyBinding::new("f3", FindNext, app),
        KeyBinding::new("shift-f3", FindPrevious, app),
    ]);
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            KeyBinding::new("cmd-n", New, app),
            KeyBinding::new("cmd-o", OpenFile, app),
            KeyBinding::new("cmd-shift-o", OpenFolder, app),
            KeyBinding::new("cmd-s", Save, app),
            KeyBinding::new("cmd-shift-s", SaveAs, app),
            KeyBinding::new("cmd-r", Reload, app),
            KeyBinding::new("cmd-w", CloseTab, app),
            KeyBinding::new("cmd-f", Find, app),
            KeyBinding::new("cmd-alt-f", Replace, app),
            KeyBinding::new("cmd-g", FindNext, app),
            KeyBinding::new("cmd-shift-g", FindPrevious, app),
            KeyBinding::new("cmd-\\", SplitRight, app),
            KeyBinding::new("cmd-alt-\\", SplitDown, app),
            KeyBinding::new("cmd-shift-d", ToggleReview, app),
        ]);
    } else {
        cx.bind_keys([
            KeyBinding::new("ctrl-pagedown", NextTab, app),
            KeyBinding::new("ctrl-pageup", PreviousTab, app),
            KeyBinding::new("ctrl-n", New, app),
            KeyBinding::new("ctrl-o", OpenFile, app),
            KeyBinding::new("ctrl-shift-o", OpenFolder, app),
            KeyBinding::new("ctrl-s", Save, app),
            KeyBinding::new("ctrl-shift-s", SaveAs, app),
            KeyBinding::new("ctrl-r", Reload, app),
            KeyBinding::new("ctrl-w", CloseTab, app),
            KeyBinding::new("ctrl-f", Find, app),
            KeyBinding::new("ctrl-h", Replace, app),
            KeyBinding::new("ctrl-\\", SplitRight, app),
            KeyBinding::new("ctrl-alt-\\", SplitDown, app),
            KeyBinding::new("ctrl-shift-d", ToggleReview, app),
        ]);
    }
}
