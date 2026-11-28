//! The window: tabs in the title bar, each a terminal on a machine.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, App, Bounds, BoxShadow, Context, CursorStyle, Decorations, Entity, EntityId, FocusHandle, Focusable,
    HitboxBehavior, MouseButton, MouseDownEvent, Pixels, ResizeEdge, SharedString, TextRun, Tiling, Window,
    WindowButton, WindowButtonLayout, WindowControlArea, actions, anchored, canvas, deferred, div, font, hsla, point,
    prelude::*, px, svg,
};

use crate::daemon::{self, Machine};
use crate::palette::{MachinePalette, Picked};
use crate::settings_view::{self, OpenSettings, SettingsView};
use crate::terminal_view::{Closed, TerminalView, shortcut_label};
use crate::theme;

actions!(
    workspace,
    [
        NewTab,
        NewTabOn,
        CloseTab,
        NextTab,
        PreviousTab,
        MoveTabLeft,
        MoveTabRight,
        Quit
    ]
);

/// Switches to the tab at an index, counted from 0.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = workspace, no_json)]
pub struct ActivateTab(pub usize);

const TITLEBAR_HEIGHT: Pixels = px(42.);
/// A tab's width, while there's room for the tabs.
const TAB_WIDTH: Pixels = px(240.);
/// The room around a window that draws its own decorations, for its shadow and its resize
/// handles.
const SHADOW: Pixels = px(10.);
/// How far past its border such a window can be grabbed to resize it, and how much further at
/// its corners.
const RESIZE_INSIDE: Pixels = px(3.);
const RESIZE_CORNER: Pixels = px(8.);
/// The rounding of such a window's corners.
const ROUNDING: Pixels = px(10.);
/// How long closing the window waits for the sessions to end.
const QUIT_TIMEOUT: Duration = Duration::from_secs(3);

pub struct Workspace {
    dir: PathBuf,
    machines: Vec<Machine>,
    tabs: Vec<Entity<TerminalView>>,
    active: usize,
    /// Whether the menu of machines to open a tab on is open.
    menu: bool,
    /// Where the button that opens the menu was drawn: a left click on it toggles the menu,
    /// rather than closing it as presses elsewhere do.
    menu_button: Rc<Cell<Bounds<Pixels>>>,
    /// The palette to pick a machine for a new tab by name, while it's open.
    palette: Option<Entity<MachinePalette>>,
    /// The settings screen, while it's open.
    settings: Option<Entity<SettingsView>>,
    /// Why the machines couldn't be listed.
    error: Option<String>,
    focus: FocusHandle,
    /// The tab whose close button the mouse is on: its own tooltip is hidden meanwhile.
    hovered_close: Rc<Cell<Option<EntityId>>>,
    /// Whether the mouse was pressed on the titlebar, to move the window if it's dragged.
    dragging: bool,
    /// The sessions of the tabs closed, as they end.
    ending: Vec<tokio::task::JoinHandle<()>>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut workspace = Self {
            dir: PathBuf::new(),
            machines: Vec::new(),
            tabs: Vec::new(),
            active: 0,
            menu: false,
            menu_button: Rc::default(),
            palette: None,
            settings: None,
            error: None,
            focus: cx.focus_handle(),
            hovered_close: Rc::default(),
            dragging: false,
            ending: Vec::new(),
        };
        match daemon::config_dir() {
            Ok(dir) => {
                workspace.dir = dir;
                workspace.load_machines();
            }
            Err(err) => workspace.error = Some(format!("{err:#}")),
        }
        // This machine, as the CLI's `desk shell` would open.
        match workspace.machines.first().cloned() {
            Some(machine) => workspace.open(machine, window, cx),
            None => workspace.focus.focus(window, cx),
        }
        cx.on_release(Self::end_sessions).detach();
        // The desktop's buttons are drawn as it has them, even when they change.
        cx.observe_button_layout_changed(window, |_, _, cx| cx.notify())
            .detach();
        workspace
    }

    /// Lists the machines again, as `desk ls` may have since.
    fn load_machines(&mut self) {
        match daemon::machines(&self.dir) {
            Ok(machines) => {
                self.machines = machines;
                self.error = None;
            }
            Err(err) => self.error = Some(format!("{err:#}")),
        }
    }

    fn open(&mut self, machine: Machine, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.dir.clone();
        let view = cx.new(|cx| TerminalView::new(machine, dir, window, cx).expect("libghostty-vt is out of memory"));
        cx.subscribe_in(&view, window, |this, view, _: &Closed, window, cx| {
            this.remove(view, window, cx)
        })
        .detach();
        // The tab shows the title the shell sets.
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        self.tabs.insert((self.active + 1).min(self.tabs.len()), view);
        self.activate((self.active + 1).min(self.tabs.len() - 1), window, cx);
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        // The keys go to the tab, so the settings screen over it is done with.
        self.close_settings(cx);
        self.active = index;
        match self.tabs.get(index) {
            Some(view) => view.read(cx).focus_handle(cx).focus(window, cx),
            None => self.focus.focus(window, cx),
        }
        cx.notify();
    }

    /// Moves the tab at from to to, and switches to it.
    fn move_tab(&mut self, from: usize, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        if from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.activate(to, window, cx);
    }

    /// Closes a tab, ending its session.
    fn close(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.tabs.get(index).cloned() {
            self.ending.retain(|session| !session.is_finished());
            self.ending.extend(view.update(cx, |view, _| view.terminate()));
            self.remove(&view, window, cx);
        }
    }

    /// Takes view's tab away, its session having ended.
    fn remove(&mut self, view: &Entity<TerminalView>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|tab| tab == view) else {
            return;
        };
        self.tabs.remove(index);
        // The last tab closing ends the app, as in other terminals.
        if self.tabs.is_empty() {
            window.remove_window();
            return;
        }
        let active = if index < self.active || self.active == self.tabs.len() {
            self.active - 1
        } else {
            self.active
        };
        self.activate(active, window, cx);
    }

    /// The machine of the tab you're on, for a new tab to open on.
    fn current_machine(&self, cx: &App) -> Option<Machine> {
        match self.tabs.get(self.active) {
            Some(view) => Some(view.read(cx).machine.clone()),
            None => self.machines.first().cloned(),
        }
    }

    fn new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(machine) = self.current_machine(cx) {
            self.open(machine, window, cx);
        }
    }

    /// Opens the palette to pick the machine for a new tab, with the machines as they are now.
    fn new_tab_on(&mut self, _: &NewTabOn, window: &mut Window, cx: &mut Context<Self>) {
        self.close_settings(cx);
        self.load_machines();
        let palette = cx.new(|cx| MachinePalette::new(self.machines.clone(), cx));
        cx.subscribe_in(&palette, window, |this, _, picked: &Picked, window, cx| {
            this.palette = None;
            match picked {
                Picked::Machine(machine) => this.open(machine.clone(), window, cx),
                Picked::Dismissed => this.activate(this.active, window, cx),
            }
        })
        .detach();
        palette.read(cx).focus_handle(cx).focus(window, cx);
        self.menu = false;
        self.palette = Some(palette);
        cx.notify();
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
                    |this, _, _: &settings_view::Dismissed, window, cx| {
                        this.settings = None;
                        this.activate(this.active, window, cx);
                    },
                )
                .detach();
                self.settings = Some(settings.clone());
                settings
            }
        };
        settings.read(cx).focus_handle(cx).focus(window, cx);
        if let Some(view) = self.tabs.get(self.active) {
            view.update(cx, |view, cx| view.close_menu(cx));
        }
        self.menu = false;
        self.palette = None;
        cx.notify();
    }

    /// Closes the settings screen, keeping the number being typed in it.
    fn close_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(settings) = self.settings.take() {
            settings.update(cx, |settings, cx| settings.commit(cx));
        }
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close(self.active, window, cx);
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            self.activate((self.active + 1) % self.tabs.len(), window, cx);
        }
    }

    fn activate_tab(&mut self, tab: &ActivateTab, window: &mut Window, cx: &mut Context<Self>) {
        if tab.0 < self.tabs.len() {
            self.activate(tab.0, window, cx);
        }
    }

    fn previous_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            self.activate((self.active + self.tabs.len() - 1) % self.tabs.len(), window, cx);
        }
    }

    fn move_tab_left(&mut self, _: &MoveTabLeft, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(to) = self.active.checked_sub(1) {
            self.move_tab(self.active, to, window, cx);
        }
    }

    fn move_tab_right(&mut self, _: &MoveTabRight, window: &mut Window, cx: &mut Context<Self>) {
        self.move_tab(self.active, self.active + 1, window, cx);
    }

    /// Ends the sessions of every tab as the window goes, as closing them would, and waits for
    /// those of the tabs closed.
    fn end_sessions(&mut self, cx: &mut App) {
        let mut ended = std::mem::take(&mut self.ending);
        ended.extend(
            self.tabs
                .iter()
                .filter_map(|view| view.update(cx, |view, _| view.terminate())),
        );
        // The app may be about to exit, so wait here for the daemon to hear of it.
        crate::runtime().block_on(async {
            let _ = tokio::time::timeout(QUIT_TIMEOUT, futures::future::join_all(ended)).await;
        });
    }

    fn render_titlebar(
        &mut self,
        tiling: Option<Tiling>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mac = cfg!(target_os = "macos");
        let tabs = self.tabs.iter().enumerate().map(|(index, view)| {
            let label = tab_label(view.read(cx));
            self.render_tab(index, view, label, cx)
        });
        let tabs: Vec<_> = tabs.collect();
        // With tabs, the buttons after them are centered with them: the tabs stand on the
        // titlebar's bottom, and 36px tabs have their middle 18px up, as 28px buttons 4px up do.
        // Without, they're centered in the titlebar, with its name.
        let any_tabs = !tabs.is_empty();
        let with_tabs = move |button: gpui::Stateful<gpui::Div>| {
            if !any_tabs {
                button
            } else {
                button.self_end().mb(px(4.))
            }
        };
        let buttons = (!mac).then(|| cx.button_layout().unwrap_or(DEFAULT_BUTTONS));

        div()
            .id("titlebar")
            .flex()
            .flex_row()
            .items_center()
            .flex_none()
            .h(TITLEBAR_HEIGHT)
            .w_full()
            .relative()
            .bg(theme::titlebar())
            .when_some(tiling, |bar, tiling| rounded(bar, tiling, true, false))
            // The line between the titlebar and the terminal, drawn first so that the active tab
            // goes over it, into the terminal.
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .w_full()
                    .h(px(1.))
                    .bg(theme::border()),
            )
            .when(mac, |bar| bar.pl(px(80.)))
            .window_control_area(WindowControlArea::Drag)
            // The window moves once the mouse drags it, so that a double click reaches the app.
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, _| this.dragging = true))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.dragging = false))
            .on_mouse_down_out(cx.listener(|this, _, _, _| this.dragging = false))
            .on_mouse_move(cx.listener(|this, _, window, _| {
                if std::mem::take(&mut this.dragging) {
                    window.start_window_move();
                }
            }))
            .on_click(|event, window, _| {
                if event.click_count() == 2 {
                    if cfg!(target_os = "macos") {
                        window.titlebar_double_click();
                    } else if cfg!(target_os = "linux") || cfg!(target_os = "freebsd") {
                        window.zoom_window();
                    }
                }
            })
            // Tabs and buttons keep their clicks, so only the bar's empty room opens the window menu.
            .on_mouse_down(MouseButton::Right, |event, window, _| {
                window.show_window_menu(event.position)
            })
            .when_some(buttons, |bar, buttons| {
                bar.child(window_controls(&buttons.left, Side::Left, tiling, window))
            })
            .when(self.tabs.is_empty(), |bar| {
                bar.child(
                    div()
                        .flex_none()
                        .px_3()
                        .text_sm()
                        .text_color(theme::muted())
                        .child("DeskConn Terminal"),
                )
            })
            // Tabs shrink to make room, and are cut off past that, rather than run under the buttons.
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_shrink()
                    .h_full()
                    .items_end()
                    .min_w_0()
                    .overflow_hidden()
                    .children(tabs),
            )
            .child(
                with_tabs(button("new-tab", "icons/plus.svg"))
                    .ml_1()
                    .tooltip(tooltip("New Tab"))
                    .on_click(cx.listener(|this, _, window, cx| this.new_tab(&NewTab, window, cx))),
            )
            .child(
                with_tabs(button("machines", "icons/chevron-down.svg"))
                    // The menu says as much, once it's open.
                    .when(!self.menu, |button| button.tooltip(tooltip("New Tab On…")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.menu {
                            this.load_machines();
                        }
                        this.menu = !this.menu;
                        cx.notify();
                    }))
                    .child({
                        let bounds = self.menu_button.clone();
                        canvas(move |drawn, _, _| bounds.set(drawn), |_, _, _, _| {})
                            .absolute()
                            .size_full()
                    })
                    .when(self.menu, |button| button.child(self.render_menu(window, cx))),
            )
            // Room to drag the window by, however many tabs there are; a tab dropped here goes last.
            .child(div().flex_1().min_w(px(48.)).h_full().on_drop(cx.listener(
                |this, dragged: &DraggedTab, window, cx| {
                    let last = this.tabs.len().saturating_sub(1);
                    this.move_tab(dragged.index, last, window, cx)
                },
            )))
            .when_some(buttons, |bar, buttons| {
                bar.child(window_controls(&buttons.right, Side::Right, tiling, window))
            })
    }

    /// A tab, known by its terminal rather than its place, so that what the mouse is on stays
    /// with the tab as tabs move.
    fn render_tab(
        &self,
        index: usize,
        view: &Entity<TerminalView>,
        label: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = view.entity_id();
        let active = index == self.active;
        div()
            .id(("tab", id))
            .group("tab")
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .h(px(36.))
            // All the same width, whatever their titles, shrinking together when they don't fit,
            // so that a tab doesn't grow as its shell sets its title.
            .w(TAB_WIDTH)
            .flex_shrink()
            .min_w(px(72.))
            .pl_3()
            .pr_1()
            .rounded_t_md()
            .text_sm()
            .when(active, |tab| {
                tab.bg(theme::tab_active()).text_color(theme::foreground())
            })
            // Other tabs stop short of the line under them.
            .when(!active, |tab| {
                tab.mb(px(1.))
                    .text_color(theme::muted())
                    .hover(|tab| tab.bg(theme::tab_hover()))
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| this.activate(index, window, cx)))
            // The whole of the label, which the tab may cut off, unless the close button has its own.
            .tooltip({
                let hovered_close = self.hovered_close.clone();
                let view = view.downgrade();
                // The label as it is, as the title can change while the tooltip shows.
                live_tooltip(move |cx| {
                    let hidden = hovered_close.get() == Some(id);
                    view.read_with(cx, |view, _| tab_label(view)).ok().filter(|_| !hidden)
                })
            })
            .on_drag(
                DraggedTab {
                    index,
                    label: label.clone(),
                },
                |tab, _, _, cx| cx.new(|_| tab.clone()),
            )
            // A line on the side the dragged tab would go.
            .drag_over::<DraggedTab>(move |style, dragged, _, _| {
                if dragged.index > index {
                    style.border_l_2().border_color(theme::foreground())
                } else if dragged.index < index {
                    style.border_r_2().border_color(theme::foreground())
                } else {
                    style
                }
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                this.move_tab(dragged.index, index, window, cx)
            }))
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| this.close(index, window, cx)),
            )
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(
                button(("close-tab", id), "icons/close.svg")
                    .tooltip(tooltip("Close Tab"))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.hovered_close.set(Some(id));
                        } else if this.hovered_close.get() == Some(id) {
                            this.hovered_close.set(None);
                        }
                        cx.notify();
                    }))
                    .invisible()
                    .group_hover("tab", |button| button.visible())
                    .when(active, |button| button.visible())
                    .on_click(cx.listener(move |this, _, window, cx| this.close(index, window, cx))),
            )
    }

    fn render_menu(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shortcut = window.highest_precedence_binding_for_action(&NewTabOn).map(|binding| {
            let keys: Vec<_> = binding.keystrokes().iter().map(shortcut_label).collect();
            keys.join(" ")
        });
        // What the menu is for, and the keys that open the same choice by name.
        let heading = div()
            .flex()
            .justify_between()
            .gap_6()
            .px_3()
            .pt_1p5()
            .pb_1()
            .text_xs()
            .text_color(theme::muted())
            .child("New Tab On")
            .children(shortcut);
        // Why there are no machines to show, when listing them failed.
        let empty = self.machines.is_empty().then(|| match &self.error {
            Some(error) => (theme::error(), SharedString::from(error.clone())),
            None => (theme::muted(), "No machines".into()),
        });
        let items = self.machines.iter().enumerate().map(|(index, machine)| {
            let machine = machine.clone();
            div()
                .id(("machine", index))
                .px_3()
                .py_1p5()
                .rounded_md()
                .text_sm()
                .text_color(theme::foreground())
                .hover(|item| item.bg(theme::tab_hover()))
                .child(machine.label().to_owned())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.menu = false;
                    this.open(machine.clone(), window, cx);
                }))
        });
        deferred(
            anchored().child(
                div()
                    .id("machine-menu")
                    .occlude()
                    .mt(px(30.))
                    .min_w(px(200.))
                    .p_1()
                    .bg(theme::titlebar())
                    .border_1()
                    .border_color(theme::border())
                    .rounded_lg()
                    .shadow_lg()
                    .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        // The button toggles the menu on a left click, so it closes it then.
                        let toggles =
                            event.button == MouseButton::Left && this.menu_button.get().contains(&event.position);
                        if !toggles {
                            this.menu = false;
                            cx.notify();
                        }
                    }))
                    .child(heading)
                    .children(items)
                    .when_some(empty, |menu, (color, message)| {
                        menu.child(
                            div()
                                .max_w(px(320.))
                                .px_3()
                                .py_1p5()
                                .text_sm()
                                .text_color(color)
                                .child(message),
                        )
                    }),
            ),
        )
    }

    /// Closes the window, ending its sessions, and so quits the app.
    fn quit(&mut self, _: &Quit, window: &mut Window, _cx: &mut Context<Self>) {
        window.remove_window();
    }

    /// What the window shows without tabs: the machines to open one on, or why there are none.
    fn render_machines(&self, cx: &mut Context<Self>) -> AnyElement {
        let page = div()
            .track_focus(&self.focus)
            .key_context("Home")
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .text_color(theme::foreground());
        if let Some(error) = &self.error {
            return page
                .child(div().text_color(theme::error()).child(error.clone()))
                .into_any_element();
        }
        if self.machines.is_empty() {
            return page
                .child(
                    div()
                        .text_color(theme::muted())
                        .child("No machines yet. Sign in with `desk auth login`."),
                )
                .into_any_element();
        }
        page.child(div().text_xl().mb_2().child("Your machines"))
            .children(self.machines.iter().enumerate().map(|(index, machine)| {
                let machine = machine.clone();
                div()
                    .id(("open", index))
                    .w(px(320.))
                    .px_4()
                    .py_2()
                    .rounded_lg()
                    .bg(theme::tab_hover())
                    .hover(|item| item.bg(theme::border()))
                    .child(machine.label().to_owned())
                    .on_click(cx.listener(move |this, _, window, cx| this.open(machine.clone(), window, cx)))
            }))
            .into_any_element()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tiling = match window.window_decorations() {
            Decorations::Client { tiling } => Some(tiling),
            Decorations::Server => None,
        };
        window.set_client_inset(if tiling.is_some() { SHADOW } else { px(0.) });

        let body = match self.tabs.get(self.active) {
            Some(view) => div().flex_1().min_h_0().child(view.clone()).into_any_element(),
            None => self.render_machines(cx),
        };
        let content = div()
            .id("workspace")
            .key_context("Workspace")
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(Self::new_tab_on))
            .on_action(cx.listener(Self::quit))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::previous_tab))
            .on_action(cx.listener(Self::activate_tab))
            .on_action(cx.listener(Self::move_tab_left))
            .on_action(cx.listener(Self::move_tab_right))
            .on_action(cx.listener(Self::open_settings))
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::background())
            .font_family(".SystemUIFont")
            .relative()
            .child(self.render_titlebar(tiling, window, cx))
            .child(body)
            .when_some(self.palette.clone(), |content, palette| {
                content.child(
                    div()
                        .absolute()
                        .top(TITLEBAR_HEIGHT + px(12.))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .px_4()
                        .child(palette),
                )
            })
            .when_some(self.settings.clone(), |content, settings| {
                content.child(
                    div()
                        .absolute()
                        .top(TITLEBAR_HEIGHT + px(48.))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .px_4()
                        .child(settings),
                )
            });
        let Some(tiling) = tiling else {
            return content.into_any_element();
        };

        // A window that draws its own decorations: rounded, with a border, and a shadow in the
        // room around it, but for the sides against a screen edge or another window.
        let content = rounded(content, tiling, true, true)
            .border_color(theme::border())
            .when(!tiling.top, |div| div.border_t_1())
            .when(!tiling.bottom, |div| div.border_b_1())
            .when(!tiling.left, |div| div.border_l_1())
            .when(!tiling.right, |div| div.border_r_1())
            .when(!tiling.is_tiled(), |div| {
                div.shadow(vec![BoxShadow {
                    color: hsla(0., 0., 0., 0.4),
                    offset: point(px(0.), px(0.)),
                    blur_radius: SHADOW / 2.,
                    spread_radius: px(0.),
                }])
            });
        div()
            .id("window")
            .relative()
            .size_full()
            .when(!tiling.top, |div| div.pt(SHADOW))
            .when(!tiling.bottom, |div| div.pb(SHADOW))
            .when(!tiling.left, |div| div.pl(SHADOW))
            .when(!tiling.right, |div| div.pr(SHADOW))
            .child(content)
            .child(resize_handles(tiling))
            .into_any_element()
    }
}

/// Rounds element's top or bottom corners, but for those against a screen edge or another
/// window.
fn rounded<E: Styled + FluentBuilder>(element: E, tiling: Tiling, top: bool, bottom: bool) -> E {
    element
        .when(top && !tiling.top && !tiling.left, |e| e.rounded_tl(ROUNDING))
        .when(top && !tiling.top && !tiling.right, |e| e.rounded_tr(ROUNDING))
        .when(bottom && !tiling.bottom && !tiling.left, |e| e.rounded_bl(ROUNDING))
        .when(bottom && !tiling.bottom && !tiling.right, |e| e.rounded_br(ROUNDING))
}

/// A tab being dragged to another place among the tabs, drawn as it goes.
#[derive(Clone)]
struct DraggedTab {
    index: usize,
    label: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .h(px(36.))
            .w(TAB_WIDTH)
            .px_3()
            .rounded_md()
            .bg(theme::tab_active())
            .border_1()
            .border_color(theme::border())
            .shadow_lg()
            .font_family(".SystemUIFont")
            .text_sm()
            .text_color(theme::foreground())
            .child(div().truncate().child(self.label.clone()))
    }
}

/// The most of a tab's label its tooltip shows. Programs can set titles of any length.
const TOOLTIP_CHARS: usize = 200;

/// A tooltip's widest, and the room around its text.
const TOOLTIP_WIDTH: Pixels = px(480.);
const TOOLTIP_PADDING: Pixels = px(8.);
const TOOLTIP_TEXT: Pixels = px(14.);
/// How far below the pointer's tip a tooltip goes, to be clear of the pointer.
const TOOLTIP_BELOW: Pixels = px(20.);

/// What a tooltip says, read as it's drawn: nothing while it's hidden, as when another
/// tooltip takes its place, or once what it was for is gone.
type TooltipText = Rc<dyn Fn(&App) -> Option<SharedString>>;

/// What something is, shown as the mouse rests on it: a tab's label in full, unless it's past a
/// few lines, or what a button does. It's centered below the pointer, or as near as fits.
struct Tooltip {
    text: TooltipText,
    /// Where the pointer was across the window when it showed: GPUI puts the tooltip there.
    pointer: Pixels,
}

/// Builds a tooltip that says text, for an element's `tooltip`.
pub fn tooltip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let text = text.into();
    live_tooltip(move |_| Some(text.clone()))
}

/// Builds a tooltip that says what text gives as it's drawn, for an element's `tooltip`.
fn live_tooltip(
    text: impl Fn(&App) -> Option<SharedString> + 'static,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let text: TooltipText = Rc::new(text);
    move |window, cx| {
        let tooltip = Tooltip {
            text: text.clone(),
            pointer: window.mouse_position().x,
        };
        cx.new(|_| tooltip).into()
    }
}

/// What a tab says: its machine, and the title its shell gave it, if any.
fn tab_label(view: &TerminalView) -> SharedString {
    match &view.title {
        Some(title) if !title.is_empty() => format!("{} · {title}", view.machine.label()).into(),
        _ => view.machine.label().to_owned().into(),
    }
}

/// How far left of GPUI's place for a tooltip it goes to be centered on the pointer, keeping
/// inside the window. GPUI puts it just right of the pointer, or left of it if it doesn't fit.
fn tooltip_shift(pointer: Pixels, width: Pixels, window: Pixels) -> Pixels {
    let mut placed = pointer + px(1.);
    if placed + width > window {
        placed = if pointer - width - px(1.) >= px(0.) {
            pointer - width - px(1.)
        } else {
            px(0.)
        };
    }
    let centered = (pointer - width / 2.).min(window - width).max(px(0.));
    placed - centered
}

/// The label on one line, without control characters, cut short with an ellipsis if it's past
/// what a tooltip shows.
fn shortened(label: &str) -> SharedString {
    let label = label
        .split(char::is_control)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    match label.char_indices().nth(TOOLTIP_CHARS) {
        Some((end, _)) => format!("{}…", &label[..end]).into(),
        None => label.into(),
    }
}

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(label) = (self.text)(cx) else {
            return div();
        };
        let label = shortened(&label);
        let run = TextRun {
            len: label.len(),
            font: font(".SystemUIFont"),
            color: theme::foreground(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let text = window
            .text_system()
            .shape_line(label.clone(), TOOLTIP_TEXT, &[run], None);
        // Its width is set to what's measured, rounded up so that the text isn't wrapped for a
        // fraction of a pixel, so as to know how far to move it to be centered.
        let width = (text.width.ceil() + (TOOLTIP_PADDING + px(1.)) * 2.).min(TOOLTIP_WIDTH);
        let shift = tooltip_shift(self.pointer, width, window.viewport_size().width);
        div().pt(TOOLTIP_BELOW).child(
            div()
                .relative()
                .left(-shift)
                .w(width)
                .px(TOOLTIP_PADDING)
                .py_1()
                .bg(theme::titlebar())
                .border_1()
                .border_color(theme::border())
                .rounded_md()
                .shadow_md()
                .font_family(".SystemUIFont")
                .text_size(TOOLTIP_TEXT)
                .text_color(theme::foreground())
                .line_clamp(3)
                .text_ellipsis()
                .child(label),
        )
    }
}

/// A small titlebar button, with one of the app's icons.
pub fn button(id: impl Into<gpui::ElementId>, icon: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .group("button")
        .flex()
        .items_center()
        .justify_center()
        .flex_none()
        .size(px(28.))
        .rounded_md()
        .hover(|button| button.bg(theme::tab_hover()))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        // An icon's color is its own, not the button's.
        .child(
            svg()
                .path(icon)
                .size(px(16.))
                .text_color(theme::muted())
                .group_hover("button", |icon| icon.text_color(theme::foreground())),
        )
}

/// The buttons where the desktop doesn't say: minimize, maximize and close, on the right.
const DEFAULT_BUTTONS: WindowButtonLayout = WindowButtonLayout {
    left: [None; 3],
    right: [
        Some(WindowButton::Minimize),
        Some(WindowButton::Maximize),
        Some(WindowButton::Close),
    ],
};

/// Which end of the titlebar buttons are at.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Left,
    Right,
}

/// The buttons to minimize, maximize and close the window, for platforms that leave drawing them
/// to the app: those of one side of the desktop's layout, in its order, leaving out what the
/// window can't do. The button in the corner is rounded with the window.
fn window_controls(
    buttons: &[Option<WindowButton>],
    side: Side,
    tiling: Option<Tiling>,
    window: &Window,
) -> impl IntoElement {
    let can = window.window_controls();
    let buttons: Vec<_> = buttons
        .iter()
        .flatten()
        .copied()
        .filter(|button| match button {
            WindowButton::Minimize => can.minimize,
            WindowButton::Maximize => can.maximize,
            WindowButton::Close => true,
        })
        .collect();
    let corner = tiling.is_some_and(|tiling| {
        !tiling.top
            && match side {
                Side::Left => !tiling.left,
                Side::Right => !tiling.right,
            }
    });
    let last = buttons.len().saturating_sub(1);
    div()
        .flex()
        .flex_row()
        .flex_none()
        .h_full()
        .children(buttons.into_iter().enumerate().map(|(index, button)| {
            let (label, name, area) = match button {
                WindowButton::Minimize => ("—", "Minimize", WindowControlArea::Min),
                WindowButton::Maximize if window.is_maximized() => ("❐", "Restore Down", WindowControlArea::Max),
                WindowButton::Maximize => ("□", "Maximize", WindowControlArea::Max),
                WindowButton::Close => ("✕", "Close", WindowControlArea::Close),
            };
            let control = div()
                .id(button.id())
                .flex()
                .items_center()
                .justify_center()
                .w(px(46.))
                .h_full()
                .text_color(theme::muted())
                .window_control_area(area)
                .tooltip(tooltip(name))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .when(corner && side == Side::Left && index == 0, |c| c.rounded_tl(ROUNDING))
                .when(corner && side == Side::Right && index == last, |c| {
                    c.rounded_tr(ROUNDING)
                })
                .child(label);
            match button {
                WindowButton::Minimize => control
                    .hover(|c| c.bg(theme::tab_hover()))
                    .on_click(|_, window, _| window.minimize_window()),
                WindowButton::Maximize => control
                    .hover(|c| c.bg(theme::tab_hover()))
                    .on_click(|_, window, _| window.zoom_window()),
                WindowButton::Close => control
                    .hover(|c| c.bg(theme::close_hover()).text_color(theme::foreground()))
                    .on_click(|_, window, _| window.remove_window()),
            }
        }))
}

/// Lets a window that draws its own decorations be resized from its edges: from the room around
/// it, or just inside its border. Each edge and corner has a hitbox of its own, so that the
/// pointer takes the right shape wherever it goes. Corners reach further, to be easier to grab,
/// and sides against a screen edge or another window don't resize.
fn resize_handles(tiling: Tiling) -> impl IntoElement {
    canvas(
        move |_, window, _| {
            let size = window.viewport_size();
            let side = SHADOW + RESIZE_INSIDE;
            let corner = side + RESIZE_CORNER;
            let (w, h) = (size.width, size.height);
            let area = |x, y, width, height| Bounds::new(point(x, y), gpui::size(width, height));
            let mut areas = Vec::new();
            if !tiling.top {
                areas.push((ResizeEdge::Top, area(px(0.), px(0.), w, side)));
            }
            if !tiling.bottom {
                areas.push((ResizeEdge::Bottom, area(px(0.), h - side, w, side)));
            }
            if !tiling.left {
                areas.push((ResizeEdge::Left, area(px(0.), px(0.), side, h)));
            }
            if !tiling.right {
                areas.push((ResizeEdge::Right, area(w - side, px(0.), side, h)));
            }
            // Last, so that they're over the sides.
            if !tiling.top && !tiling.left {
                areas.push((ResizeEdge::TopLeft, area(px(0.), px(0.), corner, corner)));
            }
            if !tiling.top && !tiling.right {
                areas.push((ResizeEdge::TopRight, area(w - corner, px(0.), corner, corner)));
            }
            if !tiling.bottom && !tiling.left {
                areas.push((ResizeEdge::BottomLeft, area(px(0.), h - corner, corner, corner)));
            }
            if !tiling.bottom && !tiling.right {
                areas.push((ResizeEdge::BottomRight, area(w - corner, h - corner, corner, corner)));
            }
            areas
                .into_iter()
                .map(|(edge, bounds)| (edge, window.insert_hitbox(bounds, HitboxBehavior::BlockMouse)))
                .collect::<Vec<_>>()
        },
        |_, handles, window, _| {
            for (edge, hitbox) in &handles {
                window.set_cursor_style(resize_cursor(*edge), hitbox);
            }
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if !phase.bubble() || event.button != MouseButton::Left {
                    return;
                }
                if let Some((edge, _)) = handles.iter().rev().find(|(_, hitbox)| hitbox.is_hovered(window)) {
                    window.start_window_resize(*edge);
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .size_full()
}

fn resize_cursor(edge: ResizeEdge) -> CursorStyle {
    match edge {
        ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeUpDown,
        ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeLeftRight,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltips_cut_long_labels_short() {
        let short = SharedString::from("office · vim notes.txt");
        assert_eq!(shortened(&short), short);
        assert_eq!(shortened("two\r\nlines\tand a tab"), "two lines and a tab");
        let long = SharedString::from("é".repeat(TOOLTIP_CHARS + 50));
        assert_eq!(shortened(&long), format!("{}…", "é".repeat(TOOLTIP_CHARS)));
    }

    #[test]
    fn tooltips_are_centered_on_the_pointer_within_the_window() {
        // GPUI puts it right of the pointer: it goes back half its width.
        assert_eq!(tooltip_shift(px(500.), px(100.), px(1000.)), px(51.));
        // Near the left edge, as far left as the window goes.
        assert_eq!(tooltip_shift(px(20.), px(100.), px(1000.)), px(21.));
        // Near the right edge, GPUI puts it left of the pointer, and it ends at the window's edge.
        assert_eq!(tooltip_shift(px(980.), px(100.), px(1000.)), px(-21.));
    }
}
