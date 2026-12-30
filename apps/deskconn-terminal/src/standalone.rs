//! The terminal app alone, in a window of its own: its tabs in the title bar, with the window's
//! buttons, and the settings over it.

use std::time::{Duration, Instant};

use deskconn_ui::Quit;
use deskconn_ui::confirm::{check_on_close, close_window};
use deskconn_ui::window::{self, Corners, Side, TITLE_BAR_HEIGHT, WindowDrag, window_controls};
use deskconn_ui::zoom::{self, rems_from_px, to_pixels};
use gpui::{Context, Entity, Focusable, Window, div, prelude::*, px};

use crate::app::{Emptied, TerminalApp};
use crate::open::OpenPath;
use crate::settings_view::{self, OpenSettings, SettingsView};
use crate::theme;

/// How long the desktop has to take a link, which it wouldn't be given once the app has quit.
const LINK_TIME: Duration = Duration::from_secs(1);

pub struct Standalone {
    app: Entity<TerminalApp>,
    /// The settings screen, while it's open.
    settings: Option<Entity<SettingsView>>,
    drag: WindowDrag,
    /// When a link was last opened.
    link_opened: Option<Instant>,
}

impl Standalone {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let app = cx.new(|cx| TerminalApp::new(window, cx));
        // The tabs are drawn here, in the title bar.
        cx.observe(&app, |_, _, cx| cx.notify()).detach();
        // The last tab closing ends the app, as in other terminals.
        cx.subscribe_in(&app, window, |this, _, _: &Emptied, window, cx| {
            let opened = this.link_opened.map(|at| LINK_TIME.saturating_sub(at.elapsed()));
            let Some(wait) = opened.filter(|wait| !wait.is_zero()) else {
                return window.remove_window();
            };
            cx.spawn_in(window, async move |_, cx| {
                cx.background_executor().timer(wait).await;
                cx.update(|window, _| window.remove_window()).ok();
            })
            .detach();
        })
        .detach();
        // DeskConn Desktop has the editor.
        cx.subscribe(&app, |this, _, open: &OpenPath, cx| {
            this.link_opened = Some(Instant::now());
            cx.open_url(&open.link());
        })
        .detach();
        // The desktop's buttons are drawn as it has them, even when they change.
        cx.observe_button_layout_changed(window, |_, _, cx| cx.notify())
            .detach();
        let terminal = app.downgrade();
        let running = move |cx: &gpui::App| {
            terminal
                .read_with(cx, |app, cx| app.check_running(cx))
                .unwrap_or_default()
        };
        check_on_close(window, cx, running, |_| 0);
        Self {
            app,
            settings: None,
            drag: WindowDrag::default(),
            link_opened: None,
        }
    }

    /// Opens the settings screen, or brings it back to the keys if it's open.
    fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        let settings = match &self.settings {
            Some(settings) => settings.clone(),
            None => {
                let settings = cx.new(|cx| SettingsView::new(window, cx));
                cx.subscribe_in(
                    &settings,
                    window,
                    |this, _, dismissed: &settings_view::Dismissed, window, cx| {
                        this.settings = None;
                        if dismissed.refocus {
                            this.app.update(cx, |app, cx| app.focus(window, cx));
                        }
                        cx.notify();
                    },
                )
                .detach();
                self.settings = Some(settings.clone());
                settings
            }
        };
        self.app.update(cx, |app, cx| app.close_popups(cx));
        settings.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Closes the window, ending its sessions, and so quits the app.
    fn quit(&mut self, _: &Quit, window: &mut Window, cx: &mut Context<Self>) {
        close_window(window, cx);
    }
}

impl Render for Standalone {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // First, as what's drawn is sized by it.
        zoom::apply(window, cx);
        let tiling = window::tiling(window);
        let buttons = window::button_layout(cx);
        let has_tabs = self.app.read(cx).has_tabs();
        let row = self.app.update(cx, |app, cx| app.title_row(window, cx));
        let title_bar = window::title_bar("titlebar", &self.drag, tiling, Corners::TOP)
            // Room for the traffic lights.
            .when(cfg!(target_os = "macos"), |bar| bar.pl(px(80.)))
            .when_some(buttons, |bar, buttons| {
                bar.child(window_controls(&buttons.left, Side::Left, tiling, window))
            })
            .when(!has_tabs, |bar| {
                bar.child(
                    div()
                        .flex_none()
                        .px_3()
                        .text_sm()
                        .text_color(theme::muted())
                        .child("DeskConn Terminal"),
                )
            })
            .child(row)
            .when_some(buttons, |bar, buttons| {
                bar.child(window_controls(&buttons.right, Side::Right, tiling, window))
            });
        let content = div()
            .id("standalone")
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::quit))
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::background())
            .font_family(".SystemUIFont")
            .relative()
            .child(title_bar)
            .child(div().flex_1().min_h_0().child(self.app.clone()))
            .when_some(self.settings.clone(), |content, settings| {
                content.child(
                    div()
                        .absolute()
                        .top(to_pixels(TITLE_BAR_HEIGHT, window) + to_pixels(rems_from_px(48.), window))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .px_4()
                        .child(settings),
                )
            });
        window::frame(content, window)
    }
}
