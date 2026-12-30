//! DeskConn Desktop: the DeskConn apps in one window, picked from a sidebar.

mod account;
mod desktop;
mod management;
mod open;
mod state;

use gpui::{
    App, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowDecorations, WindowOptions, point, prelude::*, px,
    size,
};

use crate::desktop::Desktop;

/// The window's app ID, by which a desktop knows the app, and finds its icon.
const APP_ID: &str = "io.xconn.deskconn.desktop";

/// What a Linux desktop is told of the app.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
const DESKTOP_ENTRY: deskconn_ui::desktop::Entry = deskconn_ui::desktop::Entry {
    app_id: APP_ID,
    // It's the DeskConn apps' home, so it goes by DeskConn alone.
    name: "DeskConn",
    generic_name: "",
    comment: "Your DeskConn machines, in one window",
    keywords: "deskconn;remote;terminal;ssh;review;git;diff;editor;files;",
    icon: include_bytes!("../assets/icon.png"),
    categories: "Network;RemoteAccess;",
};

fn main() {
    let path = match open::from_args() {
        Ok(open::Args::App(path)) => path,
        Ok(open::Args::Sent) => return,
        Err(err) => {
            eprintln!("deskconn-desktop: {err:#}");
            std::process::exit(1);
        }
    };
    // Before the window's open, for a path sent meanwhile to wait for it.
    let (mut socket, mut sent) = open::listen();
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    if let Err(err) = deskconn_ui::desktop::register(&DESKTOP_ENTRY) {
        eprintln!("register with the desktop: {err:#}");
    }
    gpui_platform::application()
        .with_assets(deskconn_ui::Assets)
        .run(move |cx: &mut App| {
            deskconn_ui::zoom::init(cx);
            deskconn_terminal::init(cx);
            // Not Ctrl+B, which tmux and the shell have.
            cx.bind_keys([KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-shift-b"
                } else {
                    "ctrl-shift-b"
                },
                desktop::ToggleSidebar,
                None,
            )]);
            // For when nothing in the window has the keys, and so the window doesn't see them.
            cx.on_action(|action: &desktop::ToggleSidebar, cx| {
                if let Some(window) = cx.active_window().and_then(|window| window.downcast::<Desktop>()) {
                    window
                        .update(cx, |desktop, window, cx| desktop.toggle_sidebar(action, window, cx))
                        .ok();
                }
            });
            deskconn_review::init(cx);
            deskconn_editor::init(cx);
            deskconn_files::init(cx);
            cx.on_app_quit(move |_| {
                drop(socket.take());
                async {}
            })
            .detach();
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
                    title: Some("DeskConn".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(12.), px(14.))),
                }),
                window_decorations: Some(WindowDecorations::Client),
                app_id: Some(APP_ID.into()),
                window_min_size: Some(size(px(560.), px(240.))),
                ..Default::default()
            };
            let opening = cx.open_window(options, move |window, cx| {
                cx.new(|cx| {
                    let mut desktop = Desktop::new(window, cx);
                    if let Some((machine, path)) = path {
                        desktop.open_path(machine, path, window, cx);
                    }
                    desktop
                })
            });
            cx.spawn(async move |cx| {
                let window = opening.await.unwrap_or_else(|err| {
                    eprintln!("open the window: {err:#}");
                    std::process::exit(1);
                });
                cx.update(|cx| cx.activate(true));
                while let Some((machine, path)) = sent.recv().await {
                    let opened = window.update(cx, |desktop, window, cx| {
                        desktop.open_path(machine, path, window, cx);
                        window.activate_window();
                    });
                    opened.ok();
                }
            })
            .detach();
        });
}
