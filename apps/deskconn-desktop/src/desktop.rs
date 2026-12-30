//! The window: the apps in a sidebar, and the one picked beside it, with its row in the title
//! bar.

use crate::account::{AccountEvent, AccountView};
use crate::management::{ManagementApp, ManagementEvent};
use crate::state::State;
use deskconn_daemon::Machine;
use deskconn_editor::EditorApp;
use deskconn_files::FilesApp;
use deskconn_review::ReviewApp;
use deskconn_terminal::{Dismissed, OpenPath, OpenSettings, SettingsView, TerminalApp};
use deskconn_ui::Quit;
use deskconn_ui::confirm::{check_on_close, close_window};
use deskconn_ui::theme;
use deskconn_ui::widgets::{action_label, is_secondary, tooltip};
use deskconn_ui::window::{self, Corners, Side, TITLE_BAR_HEIGHT, WindowDrag, window_controls};
use deskconn_ui::zoom::{self, rems_from_px, to_pixels};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent, MouseButton,
    MouseDownEvent, Pixels, Point, SharedString, Stateful, Window, actions, anchored, deferred, div, prelude::*, px,
    svg,
};

actions!(
    desktop,
    [
        /// Hides the sidebar, for the app shown to have the window, or shows it again.
        ToggleSidebar
    ]
);

/// Sizes, in pixels at the usual zoom.
///
/// The sidebar's width, and its width collapsed, showing only the apps' icons.
const SIDEBAR_WIDTH: f32 = 240.;
const SIDEBAR_COLLAPSED_WIDTH: f32 = 68.;
/// The size of the sidebar's icons, and how far they are from its left edge: the same collapsed
/// or not, so that collapsing it only hides their labels.
const SIDEBAR_ICON: f32 = 20.;
const SIDEBAR_ICON_LEFT: f32 = 24.;
/// The room around an entry's icon, to its edges.
const ITEM_PADDING: f32 = 12.;
/// The room around the toggle's icon, to its edges.
const TOGGLE_PADDING: f32 = 6.;
/// The rounding of the entries' and the toggle's corners.
const ITEM_ROUNDING: f32 = 10.;
/// The app's logo: the D of its icon, drawn as the other icons are.
const LOGO: &str = "icons/deskconn.svg";
/// The room macOS keeps at the window's top left for its traffic lights.
const TRAFFIC_LIGHTS_WIDTH: gpui::Pixels = px(80.);

/// The apps there are, in the sidebar's order.
#[derive(Clone, Copy, PartialEq)]
enum AppKind {
    Terminal,
    Review,
    Editor,
    Files,
    Management,
}

impl AppKind {
    const ALL: [Self; 5] = [
        Self::Terminal,
        Self::Review,
        Self::Editor,
        Self::Files,
        Self::Management,
    ];

    /// How it's saved, to be shown again on the next run.
    fn id(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Review => "review",
            Self::Editor => "editor",
            Self::Files => "files",
            Self::Management => "management",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Terminal => TerminalApp::NAME,
            Self::Review => ReviewApp::NAME,
            Self::Editor => EditorApp::NAME,
            Self::Files => FilesApp::NAME,
            Self::Management => ManagementApp::NAME,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Terminal => "icons/terminal.svg",
            Self::Review => "icons/review.svg",
            Self::Editor => "icons/file-code.svg",
            Self::Files => "icons/folder.svg",
            Self::Management => "icons/machines.svg",
        }
    }
}

pub struct Desktop {
    /// The app shown.
    selected: AppKind,
    /// Each app, once it's first shown: one of each, kept as the others are picked, so that
    /// what's open in it stays.
    terminal: Option<Entity<TerminalApp>>,
    review: Option<Entity<ReviewApp>>,
    editor: Option<Entity<EditorApp>>,
    files: Option<Entity<FilesApp>>,
    management: Option<Entity<ManagementApp>>,
    /// The settings screen, while it's open.
    settings: Option<Entity<SettingsView>>,
    /// Whether the settings screen was open as the Settings entry was pressed: the press closes
    /// it, being outside it, and the click is then to leave it closed.
    settings_open_at_press: bool,
    /// The account screen, kept while it's closed for a login to go on meanwhile, whether it's
    /// open, and whether it was as its entry was pressed, as for the settings.
    account: Entity<AccountView>,
    account_open: bool,
    account_open_at_press: bool,
    /// Whether the sidebar shows only the apps' icons, and whether it's hidden, as they were
    /// left on the last run.
    collapsed: bool,
    hidden: bool,
    /// Where the sidebar's menu was opened, while it's open, and its keys, for Escape to close it.
    sidebar_menu: Option<Point<Pixels>>,
    menu_focus: FocusHandle,
    /// When the sidebar was last shown from hidden, for the second click of a double click on
    /// the logo, which lands on the sidebar's top, not to maximize the window.
    shown_at: Option<Instant>,
    drag: WindowDrag,
}

impl Desktop {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // The desktop's buttons are drawn as it has them, even when they change.
        cx.observe_button_layout_changed(window, |_, _, cx| cx.notify())
            .detach();
        let this = cx.weak_entity();
        let editor = this.clone();
        let running = move |cx: &gpui::App| {
            this.read_with(cx, |this, cx| {
                let terminal = this.terminal.iter().flat_map(|app| app.read(cx).check_running(cx));
                let review = this.review.iter().flat_map(|app| app.read(cx).check_running(cx));
                let files = this.files.iter().flat_map(|app| app.read(cx).check_running());
                terminal.chain(review).chain(files).collect()
            })
            .unwrap_or_default()
        };
        check_on_close(window, cx, running, move |cx| {
            let unsaved = editor.read_with(cx, |this, cx| this.editor.as_ref().map(|app| app.read(cx).unsaved(cx)));
            unsaved.ok().flatten().unwrap_or(0)
        });
        let state = State::load();
        let account = cx.new(|cx| AccountView::new(window, cx));
        // Its entry says who's signed in.
        cx.observe(&account, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(
            &account,
            window,
            |this, _, event: &AccountEvent, window, cx| match event {
                AccountEvent::Dismissed { refocus } => {
                    this.account_open = false;
                    if *refocus {
                        this.show(this.selected, window, cx);
                    }
                    cx.notify();
                }
                AccountEvent::Changed => {
                    this.reload_machines(cx);
                    if let Some(app) = &this.management {
                        app.update(cx, |app, cx| app.refresh(cx));
                    }
                }
            },
        )
        .detach();
        let mut desktop = Self {
            selected: AppKind::Terminal,
            terminal: None,
            review: None,
            editor: None,
            files: None,
            management: None,
            settings: None,
            settings_open_at_press: false,
            account,
            account_open: false,
            account_open_at_press: false,
            collapsed: state.sidebar_collapsed,
            hidden: state.sidebar_hidden,
            sidebar_menu: None,
            menu_focus: cx.focus_handle(),
            shown_at: None,
            drag: WindowDrag::default(),
        };
        // The app shown last time, or the first.
        let app = AppKind::from_id(&state.app).unwrap_or(AppKind::Terminal);
        desktop.show(app, window, cx);
        desktop
    }

    /// Has the apps list the machines again, as others are saved now.
    fn reload_machines(&self, cx: &mut Context<Self>) {
        if let Some(app) = &self.terminal {
            app.update(cx, |app, cx| app.reload_machines(cx));
        }
        if let Some(app) = &self.editor {
            app.update(cx, |app, cx| app.reload_machines(cx));
        }
        if let Some(app) = &self.files {
            app.update(cx, |app, cx| app.reload_machines(cx));
        }
    }

    /// Shows an app, made the first time, and gives it the keys.
    fn show(&mut self, kind: AppKind, window: &mut Window, cx: &mut Context<Self>) {
        let picked = self.selected != kind;
        if picked {
            self.selected = kind;
            self.save_state();
        }
        match kind {
            AppKind::Terminal => {
                let app = self.terminal.get_or_insert_with(|| {
                    let app = cx.new(|cx| TerminalApp::new(window, cx));
                    // Its tabs are drawn here, in the title bar. Its last tab closing leaves its
                    // machines to open another on, and the window open.
                    cx.observe(&app, |_, _, cx| cx.notify()).detach();
                    cx.subscribe_in(&app, window, Self::open_from_terminal).detach();
                    app
                });
                app.update(cx, |app, cx| app.focus(window, cx));
            }
            AppKind::Review => {
                let app = self.review.get_or_insert_with(|| {
                    let app = cx.new(|cx| ReviewApp::new(window, cx));
                    // Its machine and path are drawn here, in the title bar.
                    cx.observe(&app, |_, _, cx| cx.notify()).detach();
                    cx.subscribe_in(&app, window, Self::open_from_terminal).detach();
                    app
                });
                app.update(cx, |app, cx| app.focus(window, cx));
            }
            AppKind::Editor => {
                let app = self.editor.get_or_insert_with(|| {
                    let app = cx.new(|cx| EditorApp::new(window, cx));
                    // Its machine and buttons are drawn here, in the title bar.
                    cx.observe(&app, |_, _, cx| cx.notify()).detach();
                    app
                });
                app.update(cx, |app, cx| app.focus(window, cx));
            }
            AppKind::Files => {
                let app = self.files.get_or_insert_with(|| {
                    let app = cx.new(|cx| FilesApp::new(window, cx));
                    // Its tabs are drawn here, in the title bar.
                    cx.observe(&app, |_, _, cx| cx.notify()).detach();
                    app
                });
                app.update(cx, |app, cx| app.focus(window, cx));
            }
            AppKind::Management => match &self.management {
                Some(app) => app.update(cx, |app, cx| {
                    // Machines come and go meanwhile.
                    if picked {
                        app.refresh(cx);
                    }
                    app.focus(window, cx);
                }),
                None => {
                    let app = cx.new(ManagementApp::new);
                    // Its buttons are drawn here, in the title bar.
                    cx.observe(&app, |_, _, cx| cx.notify()).detach();
                    cx.subscribe(&app, |this, _, event: &ManagementEvent, cx| match event {
                        ManagementEvent::MachinesChanged => this.reload_machines(cx),
                    })
                    .detach();
                    app.update(cx, |app, cx| app.focus(window, cx));
                    self.management = Some(app);
                }
            },
        }
        cx.notify();
    }

    /// Opens in the editor what `desk open`, run in a terminal, names on its machine.
    fn open_from_terminal<T>(&mut self, _: &Entity<T>, open: &OpenPath, window: &mut Window, cx: &mut Context<Self>) {
        self.open_path(open.machine.clone(), open.path.clone(), window, cx);
        window.activate_window();
    }

    /// Opens a file or folder on a machine in the editor, and shows it.
    pub fn open_path(&mut self, machine: Machine, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = None;
        self.account_open = false;
        self.sidebar_menu = None;
        self.close_popups(cx);
        self.show(AppKind::Editor, window, cx);
        if let Some(editor) = &self.editor {
            editor.update(cx, |editor, cx| editor.open_path(machine, path, window, cx));
        }
    }

    /// Closes the apps' menus, as something else takes the keys.
    fn close_popups(&self, cx: &mut Context<Self>) {
        if let Some(app) = &self.terminal {
            app.update(cx, |app, cx| app.close_popups(cx));
        }
        if let Some(app) = &self.review {
            app.update(cx, |app, cx| app.close_popups(cx));
        }
        if let Some(app) = &self.editor {
            app.update(cx, |app, cx| app.close_popups(cx));
        }
        if let Some(app) = &self.files {
            app.update(cx, |app, cx| app.close_popups(cx));
        }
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
        self.account_open = false;
        self.close_popups(cx);
        settings.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Opens the account screen, asking the daemon again who's signed in.
    fn open_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = None;
        self.close_popups(cx);
        self.account_open = true;
        self.account.update(cx, |account, cx| account.refresh(cx));
        self.account.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Closes the window, ending its apps' sessions, and so quits the app.
    fn quit(&mut self, _: &Quit, window: &mut Window, cx: &mut Context<Self>) {
        close_window(window, cx);
    }

    /// Saves how the window is: the sidebar, and the app shown.
    fn save_state(&self) {
        State {
            sidebar_collapsed: self.collapsed,
            sidebar_hidden: self.hidden,
            app: self.selected.id().to_owned(),
        }
        .save();
    }

    pub fn toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.hidden = !self.hidden;
        self.shown_at = (!self.hidden).then(Instant::now);
        self.sidebar_menu = None;
        self.save_state();
        cx.notify();
    }

    fn toggle_collapsed(&mut self, cx: &mut Context<Self>) {
        self.collapsed = !self.collapsed;
        self.sidebar_menu = None;
        self.save_state();
        cx.notify();
    }

    /// Opens the sidebar's menu at position, closing what else is open over the app, as a press
    /// outside them would, and gives it the keys.
    fn open_sidebar_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = None;
        self.account_open = false;
        self.close_popups(cx);
        self.sidebar_menu = Some(position);
        self.menu_focus.focus(window, cx);
        cx.notify();
    }

    /// Closes the sidebar's menu, giving the keys back to the app.
    fn close_sidebar_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_menu = None;
        self.show(self.selected, window, cx);
    }

    /// Whether the desktop puts the window's buttons on the left.
    fn has_left_buttons(cx: &Context<Self>) -> bool {
        window::button_layout(cx).is_some_and(|buttons| buttons.left.iter().any(Option::is_some))
    }

    /// The button that collapses the sidebar or expands it, or, with it hidden, shows it.
    /// Its icon is the size of the entries', to look one with them.
    /// With logo, it's the app's logo until the mouse is over it, as at the top of the collapsed
    /// sidebar, and of the title bar with the sidebar hidden.
    fn sidebar_toggle(&self, logo: bool, window: &Window, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        let label = if self.hidden {
            match action_label(&ToggleSidebar, window) {
                Some(keys) => format!("Show Sidebar ({keys})"),
                None => "Show Sidebar".to_owned(),
            }
        } else if self.collapsed {
            "Expand Sidebar".to_owned()
        } else {
            "Collapse Sidebar".to_owned()
        };
        div()
            .id("sidebar-toggle")
            .group("sidebar-toggle")
            .flex()
            .items_center()
            .justify_center()
            .flex_none()
            .size(rems_from_px(SIDEBAR_ICON + TOGGLE_PADDING * 2.))
            .rounded(rems_from_px(ITEM_ROUNDING))
            .hover(|toggle| toggle.bg(theme::tab_hover()))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            // An icon's color is its own, not the button's.
            .child(
                div()
                    .relative()
                    .size(rems_from_px(SIDEBAR_ICON))
                    .child(
                        svg()
                            .path("icons/sidebar.svg")
                            .size(rems_from_px(SIDEBAR_ICON))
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
                                .size(rems_from_px(SIDEBAR_ICON))
                                .text_color(theme::foreground())
                                .group_hover("sidebar-toggle", |logo| logo.opacity(0.)),
                        )
                    }),
            )
            .tooltip(tooltip(label))
            .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                // Only the first click of a double click: the sidebar's shown or changed by then.
                if event.click_count() > 1 {
                    return;
                }
                if this.hidden {
                    this.toggle_sidebar(&ToggleSidebar, window, cx);
                } else {
                    this.toggle_collapsed(cx);
                }
            }))
    }

    /// The sidebar's menu, at where it was opened: to collapse or expand it, or hide it.
    fn render_sidebar_menu(
        &self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let item = |id: &'static str, label: &'static str, shortcut: Option<String>| {
            div()
                .id(id)
                .flex()
                .justify_between()
                .gap_6()
                .px_3()
                .py_1p5()
                .rounded_md()
                .text_sm()
                .text_color(theme::foreground())
                .hover(|item| item.bg(theme::tab_hover()))
                .child(label)
                .children(shortcut.map(|keys| div().text_color(theme::muted()).child(keys)))
        };
        let collapse = if self.collapsed {
            "Expand Sidebar"
        } else {
            "Collapse Sidebar"
        };
        deferred(
            anchored().position(position).snap_to_window_with_margin(px(8.)).child(
                div()
                    .id("sidebar-menu")
                    .track_focus(&self.menu_focus)
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            this.close_sidebar_menu(window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .occlude()
                    .min_w(rems_from_px(220.))
                    .p_1()
                    .bg(theme::titlebar())
                    .border_1()
                    .border_color(theme::border())
                    .rounded_lg()
                    .shadow_lg()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, _, cx| {
                            this.sidebar_menu = None;
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        this.sidebar_menu = None;
                        // Consume the right-click that dismisses the menu, so it doesn't open again.
                        if event.button == MouseButton::Right {
                            cx.stop_propagation();
                        }
                        cx.notify();
                    }))
                    .child(
                        item("sidebar-collapse", collapse, None).on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_collapsed(cx);
                            this.close_sidebar_menu(window, cx);
                        })),
                    )
                    .child(
                        item("sidebar-hide", "Hide Sidebar", action_label(&ToggleSidebar, window)).on_click(
                            cx.listener(|this, _, window, cx| {
                                this.toggle_sidebar(&ToggleSidebar, window, cx);
                                this.close_sidebar_menu(window, cx);
                            }),
                        ),
                    ),
            ),
        )
    }

    fn render_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tiling = window::tiling(window);
        let buttons = window::button_layout(cx);
        let collapsed = self.collapsed;
        let toggle = self.sidebar_toggle(collapsed, window, cx);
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
                })
                // The second click of a double click on the logo that showed the sidebar lands
                // here: it's not one to maximize the window with.
                .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    let just_shown = this
                        .shown_at
                        .is_some_and(|at| at.elapsed() < Duration::from_millis(600));
                    if event.click_count > 1 && just_shown {
                        cx.stop_propagation();
                    }
                })),
            &self.drag,
        );
        let left_buttons = buttons.filter(|_| Self::has_left_buttons(cx));
        let top = if collapsed {
            // On macOS, the traffic lights are over it: the toggle is in the title bar then.
            // Its icon is in line with the entries'.
            top.pl(rems_from_px(SIDEBAR_ICON_LEFT - TOGGLE_PADDING))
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
                        .pl(rems_from_px(SIDEBAR_ICON_LEFT))
                        .text_base()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::foreground())
                        .child(
                            svg()
                                .path(LOGO)
                                .size(rems_from_px(SIDEBAR_ICON))
                                .flex_none()
                                .text_color(theme::foreground()),
                        )
                        .child("DeskConn"),
                ),
            };
            top.child(div().flex_1())
                .child(div().pr(rems_from_px(SIDEBAR_ICON_LEFT - TOGGLE_PADDING)).child(toggle))
        };
        let apps = AppKind::ALL.map(|kind| {
            item(kind.name(), kind.icon(), kind.name(), kind == self.selected, collapsed)
                .on_click(cx.listener(move |this, _, window, cx| this.show(kind, window, cx)))
        });
        // The entry opens the settings, or closes them if they're open. Its press is seen before
        // the screen's, which closes it.
        let account = item(
            "account",
            "icons/user.svg",
            self.account.read(cx).label(),
            self.account_open,
            collapsed,
        )
        .capture_any_mouse_down(cx.listener(|this, _, _, _| {
            this.account_open_at_press = this.account_open;
        }))
        .on_click(cx.listener(|this, _, window, cx| {
            if !std::mem::take(&mut this.account_open_at_press) {
                this.open_account(window, cx);
            }
        }));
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
            .w(rems_from_px(if collapsed {
                SIDEBAR_COLLAPSED_WIDTH
            } else {
                SIDEBAR_WIDTH
            }))
            .h_full()
            .bg(theme::titlebar())
            .border_r_1()
            .border_color(theme::border())
            .child(top)
            // Below the top, which is the title bar's, the sidebar is the app's: it doesn't move
            // the window, and a right click there opens its menu, or closes it if it's open.
            .child(
                div()
                    .id("sidebar-body")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        if !is_secondary(event) {
                            return;
                        }
                        match this.sidebar_menu {
                            Some(_) => this.close_sidebar_menu(window, cx),
                            None => this.open_sidebar_menu(event.position, window, cx),
                        }
                        cx.stop_propagation();
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .pt_2()
                            .px(rems_from_px(SIDEBAR_ICON_LEFT - ITEM_PADDING))
                            .children(apps),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .px(rems_from_px(SIDEBAR_ICON_LEFT - ITEM_PADDING))
                            .pb_3()
                            .child(account)
                            .child(settings),
                    ),
            )
            .children(
                self.sidebar_menu
                    .map(|position| self.render_sidebar_menu(position, window, cx)),
            );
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
            AppKind::Review => {
                let app = self.review.as_ref()?;
                Some(app.update(cx, |app, cx| app.title_row(window, cx)))
            }
            AppKind::Editor => {
                let app = self.editor.as_ref()?;
                Some(app.update(cx, |app, cx| app.title_row(window, cx)))
            }
            AppKind::Files => {
                let app = self.files.as_ref()?;
                Some(app.update(cx, |app, cx| app.title_row(window, cx)))
            }
            AppKind::Management => {
                let app = self.management.as_ref()?;
                Some(app.update(cx, |app, cx| app.title_row(cx)))
            }
        }
    }

    /// The picked app's body.
    fn body(&self) -> Option<AnyElement> {
        match self.selected {
            AppKind::Terminal => self.terminal.clone().map(IntoElement::into_any_element),
            AppKind::Review => self.review.clone().map(IntoElement::into_any_element),
            AppKind::Editor => self.editor.clone().map(IntoElement::into_any_element),
            AppKind::Files => self.files.clone().map(IntoElement::into_any_element),
            AppKind::Management => self.management.clone().map(IntoElement::into_any_element),
        }
    }
}

/// An entry in the sidebar: an app, the account or the settings. Collapsed, it's only its icon,
/// where it is expanded, with its label in a tooltip.
fn item(
    id: &'static str,
    icon: &'static str,
    label: impl Into<SharedString>,
    selected: bool,
    collapsed: bool,
) -> Stateful<gpui::Div> {
    let label = label.into();
    div()
        .id(SharedString::from(id))
        .group(id)
        .flex()
        .items_center()
        .rounded(rems_from_px(ITEM_ROUNDING))
        .flex_row()
        .text_sm()
        // Labels are clear, whether picked or not: the background tells which is.
        .text_color(theme::foreground())
        .gap_3()
        .h(rems_from_px(44.))
        .px(rems_from_px(ITEM_PADDING))
        .when(collapsed, |item| {
            item.w(rems_from_px(SIDEBAR_ICON + ITEM_PADDING * 2.))
                .tooltip(tooltip(label.clone()))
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
                .size(rems_from_px(SIDEBAR_ICON))
                .flex_none()
                .text_color(if selected { theme::foreground() } else { theme::muted() })
                .group_hover(id, |icon| icon.text_color(theme::foreground())),
        )
        .when(!collapsed, |item| item.child(div().truncate().child(label)))
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // First, as what's drawn is sized by it.
        zoom::apply(window, cx);
        let tiling = window::tiling(window);
        let buttons = window::button_layout(cx);
        let hidden = self.hidden;
        let sidebar = (!hidden).then(|| self.render_sidebar(window, cx));
        // With the sidebar hidden, the title bar and the app are the whole window, its left
        // corners theirs too.
        let corners = Corners {
            top_left: hidden,
            top_right: true,
            bottom_left: false,
            bottom_right: false,
        };
        // With the sidebar collapsed, too narrow for them, or hidden, the window's buttons on the
        // left are here, and on macOS, room for the traffic lights, which go past it.
        let left_buttons = buttons.filter(|_| (self.collapsed || hidden) && Self::has_left_buttons(cx));
        let logo_first = !cfg!(target_os = "macos") && left_buttons.is_none();
        let title_bar = window::title_bar("titlebar", &self.drag, tiling, corners)
            .when(!hidden && self.collapsed && cfg!(target_os = "macos"), |bar| {
                bar.pl((TRAFFIC_LIGHTS_WIDTH - to_pixels(rems_from_px(SIDEBAR_COLLAPSED_WIDTH), window)).max(px(0.)))
                    .child(self.sidebar_toggle(false, window, cx))
            })
            .when(hidden && cfg!(target_os = "macos"), |bar| bar.pl(TRAFFIC_LIGHTS_WIDTH))
            .when_some(left_buttons, |bar, buttons| {
                bar.child(window_controls(
                    &buttons.left,
                    Side::Left,
                    tiling.filter(|_| hidden),
                    window,
                ))
            })
            // The logo that brings the sidebar back, where it is at the top of the collapsed
            // sidebar, when there's nothing before it.
            .when(hidden, |bar| {
                bar.child(
                    div()
                        .flex_none()
                        .when(logo_first, |logo| {
                            logo.pl(rems_from_px(SIDEBAR_ICON_LEFT - TOGGLE_PADDING))
                        })
                        .pr_2()
                        .child(self.sidebar_toggle(true, window, cx)),
                )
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
                main.child(over_app(settings, window))
            })
            .when(self.account_open, |main| {
                main.child(over_app(self.account.clone(), window))
            });
        let content = div()
            .id("desktop")
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::quit))
            .on_action(cx.listener(Self::toggle_sidebar))
            .flex()
            .flex_row()
            .size_full()
            .bg(theme::background())
            .font_family(".SystemUIFont")
            .children(sidebar)
            .child(main);
        window::frame(content, window)
    }
}

/// A screen over the app, as the settings are, at its top.
fn over_app(screen: impl IntoElement, window: &Window) -> impl IntoElement {
    div()
        .absolute()
        .top(to_pixels(TITLE_BAR_HEIGHT, window) + to_pixels(rems_from_px(48.), window))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .px_4()
        .child(screen)
}
