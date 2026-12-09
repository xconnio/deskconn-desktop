//! The window: the apps in a sidebar, and the one picked beside it, with its row in the title
//! bar.

use crate::state::State;
use deskconn_terminal::{Dismissed, OpenSettings, SettingsView, TerminalApp};
use deskconn_ui::Quit;
use deskconn_ui::theme;
use deskconn_ui::widgets::tooltip;
use deskconn_ui::window::{self, Corners, Side, TITLE_BAR_HEIGHT, WindowDrag, window_controls};
use gpui::{
    AnyElement, Context, Entity, Focusable, FontWeight, MouseButton, SharedString, Stateful, Window, div, prelude::*,
    px, svg,
};

/// The sidebar's width, and its width collapsed, showing only the apps' icons.
const SIDEBAR_WIDTH: gpui::Pixels = px(240.);
const SIDEBAR_COLLAPSED_WIDTH: gpui::Pixels = px(68.);
/// The size of the sidebar's icons, and how far they are from its left edge: the same collapsed
/// or not, so that collapsing it only hides their labels.
const SIDEBAR_ICON: gpui::Pixels = px(20.);
const SIDEBAR_ICON_LEFT: gpui::Pixels = px(24.);
/// The room around an entry's icon, to its edges.
const ITEM_PADDING: gpui::Pixels = px(12.);
/// The room around the toggle's icon, to its edges.
const TOGGLE_PADDING: gpui::Pixels = px(6.);
/// The rounding of the entries' and the toggle's corners.
const ITEM_ROUNDING: gpui::Pixels = px(10.);
/// The app's logo: the D of its icon, drawn as the other icons are.
const LOGO: &str = "icons/deskconn.svg";
/// The room macOS keeps at the window's top left for its traffic lights.
const TRAFFIC_LIGHTS_WIDTH: gpui::Pixels = px(80.);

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
    /// Whether the sidebar shows only the apps' icons, as it was left on the last run.
    collapsed: bool,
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
            collapsed: State::load().sidebar_collapsed,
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

    /// Whether the desktop puts the window's buttons on the left.
    fn has_left_buttons(cx: &Context<Self>) -> bool {
        window::button_layout(cx).is_some_and(|buttons| buttons.left.iter().any(Option::is_some))
    }

    /// The button that collapses the sidebar, or expands it.
    /// Its icon is the size of the entries', to look one with them.
    /// With logo, it's the app's logo until the mouse is over it, as at the top of the collapsed
    /// sidebar.
    fn sidebar_toggle(&self, logo: bool, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        let label = if self.collapsed {
            "Expand Sidebar"
        } else {
            "Collapse Sidebar"
        };
        div()
            .id("sidebar-toggle")
            .group("sidebar-toggle")
            .flex()
            .items_center()
            .justify_center()
            .flex_none()
            .size(SIDEBAR_ICON + TOGGLE_PADDING * 2.)
            .rounded(ITEM_ROUNDING)
            .hover(|toggle| toggle.bg(theme::tab_hover()))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            // An icon's color is its own, not the button's.
            .child(
                div()
                    .relative()
                    .size(SIDEBAR_ICON)
                    .child(
                        svg()
                            .path("icons/sidebar.svg")
                            .size(SIDEBAR_ICON)
                            .text_color(theme::muted())
                            .when(logo, |icon| icon.opacity(0.))
                            .group_hover("sidebar-toggle", |icon| {
                                icon.text_color(theme::foreground()).opacity(1.)
                            }),
                    )
                    .when(logo, |icon| {
                        icon.child(
                            svg()
                                .path(LOGO)
                                .absolute()
                                .top_0()
                                .left_0()
                                .size(SIDEBAR_ICON)
                                .text_color(theme::foreground())
                                .group_hover("sidebar-toggle", |logo| logo.opacity(0.)),
                        )
                    }),
            )
            .tooltip(tooltip(label))
            .on_click(cx.listener(|this, _, _, cx| {
                this.collapsed = !this.collapsed;
                State {
                    sidebar_collapsed: this.collapsed,
                }
                .save();
                cx.notify();
            }))
    }

    fn render_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tiling = window::tiling(window);
        let buttons = window::button_layout(cx);
        let collapsed = self.collapsed;
        let toggle = self.sidebar_toggle(collapsed, cx);
        // Its top is the title bar's, all along the window: it moves the window, and a double
        // click there maximizes it. It has the window's buttons when the desktop has them on the
        // left, and the traffic lights on macOS, but for when it's collapsed, too narrow for
        // them: the title bar beside it has them then.
        let top = window::draggable(
            div()
                .id("sidebar-top")
                .flex()
                .flex_row()
                .items_center()
                .flex_none()
                .h(TITLE_BAR_HEIGHT)
                .when(!collapsed && cfg!(target_os = "macos"), |top| {
                    top.pl(TRAFFIC_LIGHTS_WIDTH)
                }),
            &self.drag,
        );
        let left_buttons = buttons.filter(|_| Self::has_left_buttons(cx));
        let top = if collapsed {
            // On macOS, the traffic lights are over it: the toggle is in the title bar then.
            // Its icon is in line with the entries'.
            top.pl(SIDEBAR_ICON_LEFT - TOGGLE_PADDING)
                .when(!cfg!(target_os = "macos"), |top| top.child(toggle))
        } else {
            let top = match left_buttons {
                Some(buttons) => top.child(window_controls(&buttons.left, Side::Left, tiling, window)),
                None if cfg!(target_os = "macos") => top,
                // The app's logo and name, the logo in line with the entries' icons.
                None => top.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_3()
                        .pl(SIDEBAR_ICON_LEFT)
                        .text_base()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::foreground())
                        .child(
                            svg()
                                .path(LOGO)
                                .size(SIDEBAR_ICON)
                                .flex_none()
                                .text_color(theme::foreground()),
                        )
                        .child("DeskConn"),
                ),
            };
            top.child(div().flex_1())
                .child(div().pr(SIDEBAR_ICON_LEFT - TOGGLE_PADDING).child(toggle))
        };
        let apps = AppKind::ALL.map(|kind| {
            item(kind.name(), kind.icon(), kind.name(), kind == self.selected, collapsed)
                .on_click(cx.listener(move |this, _, window, cx| this.show(kind, window, cx)))
        });
        // The entry opens the settings, or closes them if they're open. Its press is seen before
        // the screen's, which closes it.
        let settings = item(
            "settings",
            "icons/settings.svg",
            "Settings",
            self.settings.is_some(),
            collapsed,
        )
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
            .w(if collapsed {
                SIDEBAR_COLLAPSED_WIDTH
            } else {
                SIDEBAR_WIDTH
            })
            .h_full()
            .bg(theme::titlebar())
            .border_r_1()
            .border_color(theme::border())
            .child(top)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pt_2()
                    .px(SIDEBAR_ICON_LEFT - ITEM_PADDING)
                    .children(apps),
            )
            // The room below the apps moves the window too, though a double click there, off the
            // title bar, doesn't maximize it.
            .child(window::movable(div().id("sidebar-room").flex_1(), &self.drag))
            .child(div().px(SIDEBAR_ICON_LEFT - ITEM_PADDING).pb_3().child(settings));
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

/// An entry in the sidebar: an app, or the settings. Collapsed, it's only its icon, where it is
/// expanded, with its label in a tooltip.
fn item(
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    selected: bool,
    collapsed: bool,
) -> Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .group(id)
        .flex()
        .items_center()
        .rounded(ITEM_ROUNDING)
        .flex_row()
        .text_sm()
        // Labels are clear, whether picked or not: the background tells which is.
        .text_color(theme::foreground())
        .gap_3()
        .h(px(44.))
        .px(ITEM_PADDING)
        .when(collapsed, |item| {
            item.w(SIDEBAR_ICON + ITEM_PADDING * 2.).tooltip(tooltip(label))
        })
        .when(selected, |item| {
            item.bg(theme::tab_active()).font_weight(FontWeight::MEDIUM)
        })
        .when(!selected, |item| item.hover(|item| item.bg(theme::tab_hover())))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        // An icon's color is its own, not the item's.
        .child(
            svg()
                .path(icon)
                .size(SIDEBAR_ICON)
                .flex_none()
                .text_color(if selected { theme::foreground() } else { theme::muted() })
                .group_hover(id, |icon| icon.text_color(theme::foreground())),
        )
        .when(!collapsed, |item| item.child(label))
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
        // With the sidebar collapsed, too narrow for them, the window's buttons on the left are
        // here, and on macOS, room for the traffic lights, which go past it.
        let left_buttons = buttons.filter(|_| self.collapsed && Self::has_left_buttons(cx));
        let title_bar = window::title_bar("titlebar", &self.drag, tiling, corners)
            .when(self.collapsed && cfg!(target_os = "macos"), |bar| {
                bar.pl(TRAFFIC_LIGHTS_WIDTH - SIDEBAR_COLLAPSED_WIDTH)
                    .child(self.sidebar_toggle(false, cx))
            })
            .when_some(left_buttons, |bar, buttons| {
                bar.child(window_controls(&buttons.left, Side::Left, None, window))
            })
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
