//! The terminal app: tabs, each a terminal on a machine, for a window to show with its title bar.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use deskconn_ui::confirm::{RunningCheck, confirm_close};
use deskconn_ui::widgets::{button, live_tooltip, shortcut_label, tooltip};
use deskconn_ui::zoom::rems_from_px;
use gpui::Rems;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, EntityId, EventEmitter, FocusHandle, Focusable, KeyContext, KeyDownEvent,
    MouseButton, MouseDownEvent, Pixels, Point, SharedString, Window, actions, anchored, canvas, deferred, div,
    prelude::*, px,
};

use crate::daemon::{self, Machine};
use crate::open::OpenPath;
use crate::palette::{MachinePalette, Picked};
use crate::terminal_view::{Closed, TerminalView};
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
        GroupTabsByMachine
    ]
);

/// Switches to the tab at an index, counted from 0.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = workspace, no_json)]
pub struct ActivateTab(pub usize);

/// A tab's width, while there's room for the tabs.
const TAB_WIDTH: Rems = rems_from_px(240.);
/// How long closing the window waits for the sessions to end.
const QUIT_TIMEOUT: Duration = Duration::from_secs(3);

/// The last tab closed: the app shows the machines to open one on, unless its window goes.
pub struct Emptied;

pub struct TerminalApp {
    dir: PathBuf,
    machines: Vec<Machine>,
    tabs: Vec<Entity<TerminalView>>,
    active: usize,
    /// Whether the menu of machines to open a tab on is open.
    menu: bool,
    tab_menu: Option<(Point<Pixels>, EntityId)>,
    /// Where the button that opens the menu was drawn: a left click on it toggles the menu,
    /// rather than closing it as presses elsewhere do.
    menu_button: Rc<Cell<Bounds<Pixels>>>,
    /// The palette to pick a machine for a new tab by name, while it's open.
    palette: Option<Entity<MachinePalette>>,
    /// Why the machines couldn't be listed.
    error: Option<String>,
    focus: FocusHandle,
    /// The tab whose close button the mouse is on: its own tooltip is hidden meanwhile.
    hovered_close: Rc<Cell<Option<EntityId>>>,
    /// The sessions of the tabs closed, as they end.
    ending: Vec<tokio::task::JoinHandle<()>>,
}

impl EventEmitter<Emptied> for TerminalApp {}
impl EventEmitter<OpenPath> for TerminalApp {}

impl TerminalApp {
    /// The app's name, as a list of apps shows it.
    pub const NAME: &str = "Terminal";

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut workspace = Self {
            dir: PathBuf::new(),
            machines: Vec::new(),
            tabs: Vec::new(),
            active: 0,
            menu: false,
            tab_menu: None,
            menu_button: Rc::default(),
            palette: None,
            error: None,
            focus: cx.focus_handle(),
            hovered_close: Rc::default(),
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
        workspace
    }

    /// Lists the machines again, as signing in or out changes them.
    pub fn reload_machines(&mut self, cx: &mut Context<Self>) {
        self.load_machines();
        cx.notify();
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

    /// Opens a tab on machine after the one you're on, in its shell's directory if it's on
    /// the same machine.
    fn open(&mut self, machine: Machine, window: &mut Window, cx: &mut Context<Self>) {
        self.open_after(self.active, machine, window, cx);
    }

    fn open_after(&mut self, source: usize, machine: Machine, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = None;
        let dir = self.dir.clone();
        let prev_session = self
            .tabs
            .get(source)
            .filter(|tab| tab.read(cx).machine.realm == machine.realm)
            .and_then(|tab| tab.read(cx).session_id.clone())
            .unwrap_or_default();
        let view = cx.new(|cx| {
            TerminalView::new(machine, dir, prev_session, window, cx).expect("libghostty-vt is out of memory")
        });
        cx.subscribe_in(&view, window, |this, view, _: &Closed, window, cx| {
            // A tab can close itself while a retried session is still starting: it's closed as
            // any tab is, which ends that session.
            if let Some(index) = this.tabs.iter().position(|tab| tab == view) {
                // What has the keys instead keeps them, as the editor does after `desk open PATH; exit`.
                let elsewhere = window.focused(cx).filter(|_| !view.read(cx).is_focused(window));
                this.close(index, window, cx);
                if let Some(focus) = elsewhere {
                    focus.focus(window, cx);
                }
            }
        })
        .detach();
        cx.subscribe(&view, |_, _, open: &OpenPath, cx| cx.emit(open.clone()))
            .detach();
        // The tab shows the shell's title and the connection path.
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        let index = (source + 1).min(self.tabs.len());
        self.tabs.insert(index, view);
        self.activate(index, window, cx);
    }

    /// Gives the keys to the tab open, or to the machines to open one on.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(self.active, window, cx);
    }

    /// Whether there are tabs open.
    pub fn has_tabs(&self) -> bool {
        !self.tabs.is_empty()
    }

    /// Closes the menus and the palette, as something else takes the keys.
    pub fn close_popups(&mut self, cx: &mut Context<Self>) {
        self.menu = false;
        self.tab_menu = None;
        self.palette = None;
        if let Some(view) = self.tabs.get(self.active) {
            view.update(cx, |view, cx| view.close_menu(cx));
        }
        cx.notify();
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_menu = None;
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

    /// Checks on the tabs that may have something running, which closing them would end.
    pub fn check_running(&self, cx: &App) -> Vec<RunningCheck> {
        self.tabs
            .iter()
            .filter_map(|tab| tab.read(cx).check_running())
            .collect()
    }

    /// Closes a tab as the user asks to, once they've confirmed it if something's running.
    fn ask_to_close(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.tabs.get(index) else {
            return;
        };
        let Some(check) = view.read(cx).check_running() else {
            return self.close(index, window, cx);
        };
        let view = view.downgrade();
        self.close_popups(cx);
        self.focus(window, cx);
        // The tabs may change until it's closed.
        let close = move |app: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            if let Some(index) = app.tabs.iter().position(|tab| tab.downgrade() == view) {
                app.close(index, window, cx);
            }
        };
        cx.spawn_in(window, async move |app, cx| {
            let running = check.await;
            app.update_in(cx, |app, window, cx| {
                if !running {
                    return close(app, window, cx);
                }
                let app = cx.weak_entity();
                confirm_close(
                    "Close the tab?",
                    "A command may still be running in it. Closing the tab ends it.",
                    "Close Tab",
                    window,
                    cx,
                    move |window, cx| {
                        app.update(cx, |app, cx| close(app, window, cx)).ok();
                    },
                );
            })
            .ok();
        })
        .detach();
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
        // The last tab closing ends the app alone, as in other terminals; in another app, the
        // machines show.
        if self.tabs.is_empty() {
            self.activate(0, window, cx);
            cx.emit(Emptied);
            return;
        }
        if index == self.active {
            self.activate(index.min(self.tabs.len() - 1), window, cx);
        } else {
            if index < self.active {
                self.active -= 1;
            }
            self.tab_menu = None;
            cx.notify();
        }
    }

    /// The machine of the tab you're on, for a new tab to open on.
    fn current_machine(&self, cx: &App) -> Option<Machine> {
        match self.tabs.get(self.active) {
            Some(view) => Some(view.read(cx).machine.clone()),
            None => self.machines.first().cloned(),
        }
    }

    fn new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, tab_id)) = self.tab_menu {
            self.new_tab_here(tab_id, window, cx);
            return;
        }
        if let Some(machine) = self.current_machine(cx) {
            self.open(machine, window, cx);
        }
    }

    fn new_tab_here(&mut self, tab_id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tabs.iter().position(|tab| tab.entity_id() == tab_id) {
            let machine = self.tabs[index].read(cx).machine.clone();
            self.open_after(index, machine, window, cx);
        }
    }

    /// Opens the palette to pick the machine for a new tab, with the machines as they are now.
    fn new_tab_on(&mut self, _: &NewTabOn, window: &mut Window, cx: &mut Context<Self>) {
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
        self.tab_menu = None;
        self.palette = Some(palette);
        cx.notify();
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, tab_id)) = self.tab_menu {
            self.close_tab_by_id(tab_id, window, cx);
            return;
        }
        self.ask_to_close(self.active, window, cx);
    }

    fn close_tab_by_id(&mut self, tab_id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tabs.iter().position(|tab| tab.entity_id() == tab_id) {
            self.ask_to_close(index, window, cx);
        }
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

    fn group_tabs_by_machine(&mut self, _: &GroupTabsByMachine, _window: &mut Window, cx: &mut Context<Self>) {
        self.tab_menu = None;
        if let Some(active) = self.tabs.get(self.active).map(Entity::entity_id) {
            let mut ranks = HashMap::new();
            for tab in &self.tabs {
                let next = ranks.len();
                ranks.entry(tab.read(cx).machine.realm.as_str()).or_insert(next);
            }
            // Stable sorting keeps the current ordering within each machine's group.
            self.tabs.sort_by_key(|tab| ranks[tab.read(cx).machine.realm.as_str()]);
            self.active = self
                .tabs
                .iter()
                .position(|tab| tab.entity_id() == active)
                .expect("grouping preserves the active tab");
        }
        cx.notify();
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

    /// What the app puts in the title bar: its tabs, and the buttons to open more. It takes the
    /// room it's given, and its empty room is the title bar's, to move the window by.
    pub fn title_row(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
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
                button.self_end().mb(rems_from_px(4.))
            }
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .min_w_0()
            .h_full()
            // Tabs shrink to make room, and are cut off past that, rather than run under the buttons.
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_shrink(1.)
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
            .child(div().flex_1().min_w(rems_from_px(48.)).h_full().on_drop(cx.listener(
                |this, dragged: &DraggedTab, window, cx| {
                    let last = this.tabs.len().saturating_sub(1);
                    this.move_tab(dragged.index, last, window, cx)
                },
            )))
            .into_any_element()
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
            .h(rems_from_px(36.))
            // All the same width, whatever their titles, shrinking together when they don't fit,
            // so that a tab doesn't grow as its shell sets its title.
            .w(TAB_WIDTH)
            .flex_shrink(1.)
            .min_w(rems_from_px(72.))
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
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    let palette_open = this.palette.is_some();
                    this.close_popups(cx);
                    if palette_open {
                        this.activate(this.active, window, cx);
                    }
                    this.tab_menu = Some((event.position, id));
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.activate(index, window, cx)))
            // The whole of the label, which the tab may cut off, unless the close button has its own.
            .tooltip({
                let hovered_close = self.hovered_close.clone();
                let app = cx.entity().downgrade();
                let view = view.downgrade();
                // Read the current path and title while the tooltip is visible.
                live_tooltip(move |cx| {
                    let hidden = hovered_close.get() == Some(id)
                        || app.read_with(cx, |app, _| app.tab_menu.is_some()).unwrap_or(true);
                    view.read_with(cx, |view, _| {
                        let label = tab_label(view);
                        match view.connection {
                            Some(true) if view.machine.local => format!("{label} (Local)").into(),
                            Some(true) => format!("{label} (Direct)").into(),
                            Some(false) => format!("{label} (Routed)").into(),
                            None => label,
                        }
                    })
                    .ok()
                    .filter(|_| !hidden)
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
                cx.listener(move |this, _, window, cx| this.ask_to_close(index, window, cx)),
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
                    .on_click(cx.listener(move |this, _, window, cx| this.ask_to_close(index, window, cx))),
            )
    }

    fn render_tab_menu(
        &self,
        position: Point<Pixels>,
        tab_id: EntityId,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let context = KeyContext::parse("TerminalApp").expect("valid terminal app context");
        let shortcut = |action: &dyn gpui::Action| {
            window
                .highest_precedence_binding_for_action_in_context(action, context.clone())
                .map(|binding| {
                    binding
                        .keystrokes()
                        .iter()
                        .map(shortcut_label)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
        };
        let item = |id, label, shortcut: Option<String>| {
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
        deferred(
            anchored().position(position).snap_to_window_with_margin(px(8.)).child(
                div()
                    .id("terminal-tab-menu")
                    .occlude()
                    .w(rems_from_px(320.))
                    .p_1()
                    .bg(theme::titlebar())
                    .border_1()
                    .border_color(theme::border())
                    .rounded_lg()
                    .shadow_lg()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, _, cx| {
                            this.tab_menu = None;
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        this.tab_menu = None;
                        // Consume the right-click that dismisses the menu before it reaches a tab.
                        if event.button == MouseButton::Right {
                            cx.stop_propagation();
                        }
                        cx.notify();
                    }))
                    .child(
                        item("new-tab-here", "New Tab Here", shortcut(&NewTab))
                            .on_click(cx.listener(move |this, _, window, cx| this.new_tab_here(tab_id, window, cx))),
                    )
                    .child(
                        item(
                            "group-tabs-by-machine",
                            "Group Tabs by Machine",
                            shortcut(&GroupTabsByMachine),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.group_tabs_by_machine(&GroupTabsByMachine, window, cx);
                        })),
                    )
                    .child(
                        item("close-tab", "Close Tab", shortcut(&CloseTab))
                            .on_click(cx.listener(move |this, _, window, cx| this.close_tab_by_id(tab_id, window, cx))),
                    ),
            ),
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
                    .mt(rems_from_px(30.))
                    .min_w(rems_from_px(200.))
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
                                .max_w(rems_from_px(320.))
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

    /// What the window shows without tabs: the machines to open one on, or why they can't be listed.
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
        page.child(div().text_xl().mb_2().child("Your machines"))
            .children(self.machines.iter().enumerate().map(|(index, machine)| {
                let machine = machine.clone();
                div()
                    .id(("open", index))
                    .w(rems_from_px(320.))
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

impl Render for TerminalApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.tabs.get(self.active) {
            Some(view) => div().flex_1().min_h_0().child(view.clone()).into_any_element(),
            None => self.render_machines(cx),
        };
        div()
            .id("terminal-app")
            .key_context("TerminalApp")
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(Self::new_tab_on))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::previous_tab))
            .on_action(cx.listener(Self::activate_tab))
            .on_action(cx.listener(Self::move_tab_left))
            .on_action(cx.listener(Self::move_tab_right))
            .on_action(cx.listener(Self::group_tabs_by_machine))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && this.tab_menu.take().is_some() {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            // No background of its own: the window's is rounded at its corners, and this would
            // square them.
            .flex()
            .flex_col()
            .size_full()
            .relative()
            .child(body)
            .children(
                self.tab_menu
                    .map(|(position, tab)| self.render_tab_menu(position, tab, window, cx)),
            )
            .when_some(self.palette.clone(), |content, palette| {
                content.child(
                    div()
                        .absolute()
                        .top(rems_from_px(12.))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .px_4()
                        .child(palette),
                )
            })
    }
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
            .h(rems_from_px(36.))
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

/// What a tab says: its machine, and the title its shell gave it, if any.
fn tab_label(view: &TerminalView) -> SharedString {
    match &view.title {
        Some(title) if !title.is_empty() => format!("{} · {title}", view.machine.label()).into(),
        _ => view.machine.label().to_owned().into(),
    }
}
