//! The editor alone, in a window of its own, with its row in the title bar.

use deskconn_ui::Quit;
use deskconn_ui::confirm::{check_on_close, close_window};
use deskconn_ui::theme;
use deskconn_ui::window::{self, Corners, Side, WindowDrag, window_controls};
use deskconn_ui::zoom;
use gpui::{Context, Entity, Window, div, prelude::*, px};

use crate::app::EditorApp;

pub struct Standalone {
    app: Entity<EditorApp>,
    drag: WindowDrag,
}

impl Standalone {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let app = cx.new(|cx| EditorApp::new(window, cx));
        // Its row is drawn here, in the title bar.
        cx.observe(&app, |_, _, cx| cx.notify()).detach();
        // The desktop's buttons are drawn as it has them, even when they change.
        cx.observe_button_layout_changed(window, |_, _, cx| cx.notify())
            .detach();
        let editor = app.downgrade();
        check_on_close(
            window,
            cx,
            |_| Vec::new(),
            move |cx| editor.read_with(cx, |app, cx| app.unsaved(cx)).unwrap_or(0),
        );
        Self {
            app,
            drag: WindowDrag::default(),
        }
    }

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
        let row = self.app.update(cx, |app, cx| app.title_row(window, cx));
        let title_bar = window::title_bar("titlebar", &self.drag, tiling, Corners::TOP)
            // Room for the traffic lights.
            .when(cfg!(target_os = "macos"), |bar| bar.pl(px(80.)))
            .when_some(buttons, |bar, buttons| {
                bar.child(window_controls(&buttons.left, Side::Left, tiling, window))
            })
            .child(row)
            .when_some(buttons, |bar, buttons| {
                bar.child(window_controls(&buttons.right, Side::Right, tiling, window))
            });
        let content = div()
            .id("standalone")
            .on_action(cx.listener(Self::quit))
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::background())
            .font_family(".SystemUIFont")
            .child(title_bar)
            .child(div().flex_1().min_h_0().child(self.app.clone()));
        window::frame(content, window)
    }
}
