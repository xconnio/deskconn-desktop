//! The window: the apps in a sidebar, and the one picked beside it, with its row in the title
//! bar.

use deskconn_terminal::{Dismissed, OpenSettings, SettingsView, TerminalApp};
use deskconn_ui::Quit;
use deskconn_ui::theme;
use deskconn_ui::window::{self, Corners, Side, TITLE_BAR_HEIGHT, WindowDrag, window_controls};
use gpui::{
    AnyElement, Context, Entity, Focusable, MouseButton, SharedString, Stateful, Window, div, prelude::*, px, svg,
};

/// The sidebar's width.
const SIDEBAR_WIDTH: gpui::Pixels = px(208.);

/// The apps there are, in the sidebar's order.
#[derive(Clone, Copy, PartialEq)]
enum AppKind {
    Terminal,
}

impl AppKind {
    const ALL: [Self; 1] = [Self::Terminal];

    fn name(self) -> &'static str {
        match self {
            Self::Terminal => TerminalApp::NAME,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Terminal => "icons/terminal.svg",
        }
    }
}

pub struct Desktop {
    /// The app shown.
    selected: AppKind,
    /// Each app, once it's first shown: one of each, kept as the others are picked, so that
    /// what's open in it stays.
    terminal: Option<Entity<TerminalApp>>,
    /// The settings screen, while it's open.
    settings: Option<Entity<SettingsView>>,
    /// Whether the settings screen was open as the Settings entry was pressed: the press closes
    /// it, being outside it, and the click is then to leave it closed.
    settings_open_at_press: bool,
    drag: WindowDrag,
}

impl Desktop {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // The desktop's buttons are drawn as it has them, even when they change.
        cx.observe_button_layout_changed(window, |_, _, cx| cx.notify())
            .detach();
        let mut desktop = Self {
            selected: AppKind::Terminal,
            terminal: None,
            settings: None,
            settings_open_at_press: false,
            drag: WindowDrag::default(),
        };
        desktop.show(AppKind::Terminal, window, cx);
        desktop
    }

    /// Shows an app, made the first time, and gives it the keys.
    fn show(&mut self, kind: AppKind, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = kind;
        match kind {
            AppKind::Terminal => {
                let app = self.terminal.get_or_insert_with(|| {
                    let app = cx.new(|cx| TerminalApp::new(window, cx));
                    // Its tabs are drawn here, in the title bar. Its last tab closing leaves its
                    // machines to open another on, and the window open.
                    cx.observe(&app, |_, _, cx| cx.notify()).detach();
                    app
                });
                app.update(cx, |app, cx| app.focus(window, cx));
            }
        }
        cx.notify();
    }

    /// Opens the settings screen, or brings it back to the keys if it's open.
    fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        let settings = match &self.settings {
            Some(settings) => settings.clone(),
            None => {
                let settings = cx.new(|cx| SettingsView::new(window, cx));
                cx.subscribe_in(&settings, window, |this, _, dismissed: &Dismissed, window, cx| {
                    this.settings = None;
                    if dismissed.refocus {
                        this.show(this.selected, window, cx);
                    }
                    cx.notify();
                })
                .detach();
                self.settings = Some(settings.clone());
                settings
            }
        };
        if let Some(app) = &self.terminal {
            app.update(cx, |app, cx| app.close_popups(cx));
        }
        settings.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Closes the window, ending its apps' sessions, and so quits the app.
    fn quit(&mut self, _: &Quit, window: &mut Window, _cx: &mut Context<Self>) {
        window.remove_window();
    }

    fn render_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tiling = window::tiling(window);
        let buttons = window::button_layout(cx);
        // Its top is the title bar's, all along the window: it moves the window, and a double
        // click there maximizes it. It has the window's buttons when the desktop has them on the
        // left, and the traffic lights on macOS.
        let top = window::draggable(
            div()
                .id("sidebar-top")
                .flex()
                .flex_row()
                .items_center()
                .flex_none()
                .h(TITLE_BAR_HEIGHT)
                .when(cfg!(target_os = "macos"), |top| top.pl(px(80.))),
            &self.drag,
        );
        let left_buttons = buttons.filter(|buttons| buttons.left.iter().any(Option::is_some));
        let top = match left_buttons {
            Some(buttons) => top.child(window_controls(&buttons.left, Side::Left, tiling, window)),
            None if cfg!(target_os = "macos") => top,
            None => top.child(div().px_4().text_sm().text_color(theme::muted()).child("DeskConn")),
        };
        let apps = AppKind::ALL.map(|kind| {
            item(kind.name(), kind.icon(), kind.name(), kind == self.selected)
                .on_click(cx.listener(move |this, _, window, cx| this.show(kind, window, cx)))
        });
        // The entry opens the settings, or closes them if they're open. Its press is seen before
        // the screen's, which closes it.
        let settings = item("settings", "icons/settings.svg", "Settings", self.settings.is_some())
            .capture_any_mouse_down(cx.listener(|this, _, _, _| {
                this.settings_open_at_press = this.settings.is_some();
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                if !std::mem::take(&mut this.settings_open_at_press) {
                    this.open_settings(&OpenSettings, window, cx);
                }
            }));
        let sidebar = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(SIDEBAR_WIDTH)
            .h_full()
            .bg(theme::titlebar())
            .border_r_1()
            .border_color(theme::border())
            .child(top)
            .child(div().flex().flex_col().gap_0p5().px_2().children(apps))
            // The room below the apps moves the window too, though a double click there, off the
            // title bar, doesn't maximize it.
            .child(window::movable(div().id("sidebar-room").flex_1(), &self.drag))
            .child(div().px_2().pb_2().child(settings));
        let corners = Corners {
            top_left: true,
            top_right: false,
            bottom_left: true,
            bottom_right: false,
        };
        match tiling {
            Some(tiling) => window::rounded(sidebar, tiling, corners),
            None => sidebar,
        }
    }

    /// The picked app's row, for the title bar.
    fn title_row(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.selected {
            AppKind::Terminal => {
                let app = self.terminal.as_ref()?;
                Some(app.update(cx, |app, cx| app.title_row(window, cx)))
            }
        }
    }

    /// The picked app's body.
    fn body(&self) -> Option<AnyElement> {
        match self.selected {
            AppKind::Terminal => self.terminal.clone().map(IntoElement::into_any_element),
        }
    }
}

/// An entry in the sidebar: an app, or the settings.
fn item(id: &'static str, icon: &'static str, label: &'static str, selected: bool) -> Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .group(id)
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .h(px(32.))
        .px_2()
        .rounded_md()
        .text_sm()
        .when(selected, |item| {
            item.bg(theme::tab_active()).text_color(theme::foreground())
        })
        .when(!selected, |item| {
            item.text_color(theme::muted())
                .hover(|item| item.bg(theme::tab_hover()).text_color(theme::foreground()))
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        // An icon's color is its own, not the item's.
        .child(
            svg()
                .path(icon)
                .size(px(16.))
                .flex_none()
                .text_color(if selected { theme::foreground() } else { theme::muted() })
                .group_hover(id, |icon| icon.text_color(theme::foreground())),
        )
        .child(label)
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tiling = window::tiling(window);
        let buttons = window::button_layout(cx);
        let sidebar = self.render_sidebar(window, cx);
        let corners = Corners {
            top_left: false,
            top_right: true,
            bottom_left: false,
            bottom_right: false,
        };
        let title_bar = window::title_bar("titlebar", &self.drag, tiling, corners)
            .children(self.title_row(window, cx))
            .when_some(buttons, |bar, buttons| {
                bar.child(window_controls(&buttons.right, Side::Right, tiling, window))
            });
        let main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .child(title_bar)
            .child(div().flex_1().min_h_0().children(self.body()))
            .when_some(self.settings.clone(), |main, settings| {
                main.child(
                    div()
                        .absolute()
                        .top(TITLE_BAR_HEIGHT + px(48.))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .px_4()
                        .child(settings),
                )
            });
        let content = div()
            .id("desktop")
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::quit))
            .flex()
            .flex_row()
            .size_full()
            .bg(theme::background())
            .font_family(".SystemUIFont")
            .child(sidebar)
            .child(main);
        window::frame(content, window)
    }
}
