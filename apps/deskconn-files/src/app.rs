//! The files app: tabs, each a folder on a machine, and the transfers to and from them, for a
//! window to show with its title bar.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;
use deskconn_daemon::{self as daemon, Machine};
use deskconn_ui::confirm::RunningCheck;
use deskconn_ui::theme;
use deskconn_ui::widgets::{button, tooltip};
use deskconn_ui::zoom::rems_from_px;
use gpui::{
    AnyElement, App, Bounds, Context, DragMoveEvent, Entity, ExternalPaths, FocusHandle, Focusable, MouseButton,
    MouseDownEvent, Pixels, Rems, SharedString, Window, actions, anchored, canvas, deferred, div, prelude::*, px,
    relative,
};
use tokio::sync::{Semaphore, oneshot};

use crate::folder::{Clipboard, Dragged, FolderEvent, FolderView, size_label};
use crate::offer::{self, Copying};
use crate::source::{self, Entry, Progress};

actions!(files_app, [NewTab, CloseTab, NextTab, PreviousTab]);

/// A tab's width, while there's room for the tabs.
const TAB_WIDTH: Rems = rems_from_px(240.);
/// How many transfers go on at once; the others wait for them.
const TRANSFERS_AT_ONCE: usize = 3;
/// How often the transfers' progress is drawn.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
/// How long closing the window waits for the transfers to clean up after themselves.
const QUIT_TIMEOUT: Duration = Duration::from_secs(3);

enum State {
    Running,
    Done,
    Cancelled,
    Failed(String),
}

/// A file on its way to a machine or from it, or that was.
struct Transfer {
    id: usize,
    label: SharedString,
    progress: Arc<Progress>,
    state: State,
    /// Cancels it as it's dropped.
    cancel: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
    /// Where it's fetched to, to be dropped in another app from there.
    offer: Option<PathBuf>,
}

pub struct FilesApp {
    dir: PathBuf,
    machines: Vec<Machine>,
    tabs: Vec<Entity<FolderView>>,
    active: usize,
    /// Whether the menu of machines to open a tab on is open.
    menu: bool,
    /// Where the button that opens the menu was drawn: a left click on it toggles the menu,
    /// rather than closing it as presses elsewhere do.
    menu_button: Rc<Cell<Bounds<Pixels>>>,
    /// Why the machines couldn't be listed.
    error: Option<String>,
    focus: FocusHandle,
    clipboard: Clipboard,
    transfers: Vec<Transfer>,
    next_transfer: usize,
    permits: Arc<Semaphore>,
}

impl FilesApp {
    /// The app's name, as a list of apps shows it.
    pub const NAME: &str = "Files";

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut app = Self {
            dir: PathBuf::new(),
            machines: Vec::new(),
            tabs: Vec::new(),
            active: 0,
            menu: false,
            menu_button: Rc::default(),
            error: None,
            focus: cx.focus_handle(),
            clipboard: Clipboard::default(),
            transfers: Vec::new(),
            next_transfer: 0,
            permits: Arc::new(Semaphore::new(TRANSFERS_AT_ONCE)),
        };
        match daemon::config_dir() {
            Ok(dir) => {
                app.dir = dir;
                app.load_machines();
            }
            Err(err) => app.error = Some(format!("{err:#}")),
        }
        // This machine's home folder.
        match app.machines.first().cloned() {
            Some(machine) => app.open(machine, String::new(), window, cx),
            None => app.focus.focus(window, cx),
        }
        cx.on_release(Self::stop_transfers).detach();
        app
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

    /// Opens a tab on machine after the one you're on, at path, or the home folder if it's empty.
    fn open(&mut self, machine: Machine, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let (dir, clipboard) = (self.dir.clone(), self.clipboard.clone());
        let view = cx.new(|cx| FolderView::new(dir, machine, path, clipboard, cx));
        cx.subscribe_in(&view, window, |this, view, event: &FolderEvent, window, cx| {
            let machine = view.read(cx).machine.clone();
            match event {
                FolderEvent::OpenTab(path) => this.open(machine, path.clone(), window, cx),
                FolderEvent::Changed(folders) => this.changed(&machine.realm, folders, cx),
                FolderEvent::Upload(files, folder) => {
                    for file in files {
                        this.upload(&machine, file, folder, cx);
                    }
                }
                FolderEvent::CopyFrom(dragged, folder) => {
                    this.copy_across(dragged.clone(), machine, folder.clone(), cx)
                }
                FolderEvent::FetchOffer(entry, path) => this.fetch_offer(machine, entry.clone(), path.clone(), cx),
                FolderEvent::FollowOffer(entry, copying) => {
                    this.follow_offer(machine, entry.clone(), copying.clone(), cx)
                }
                FolderEvent::Download(entry) => this.ask_to_download(machine, entry.clone(), cx),
            }
        })
        .detach();
        // The tab shows the folder's name.
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        let index = (self.active + 1).min(self.tabs.len());
        self.tabs.insert(index, view);
        self.activate(index, window, cx);
    }

    /// Lists the folders again in the tabs that show them, or that show how many items they have.
    fn changed(&mut self, realm: &str, folders: &[String], cx: &mut Context<Self>) {
        let shows = |path: &String| {
            let mut folders = folders.iter();
            folders.any(|folder| folder == path || source::parent_of(folder).as_ref() == Some(path))
        };
        for tab in &self.tabs {
            tab.update(cx, |tab, cx| {
                if tab.machine.realm == realm && shows(&tab.path) {
                    tab.reload(cx);
                }
            });
        }
    }

    /// Gives the keys to the tab open, or to the machines to open one on.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(self.active, window, cx);
    }

    /// Closes the menus, as something else takes the keys.
    pub fn close_popups(&mut self, cx: &mut Context<Self>) {
        self.menu = false;
        if let Some(tab) = self.tabs.get(self.active) {
            tab.update(cx, |tab, cx| tab.close_popups(cx));
        }
        cx.notify();
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = index;
        match self.tabs.get(index) {
            Some(tab) => tab.read(cx).focus_handle(cx).focus(window, cx),
            None => self.focus.focus(window, cx),
        }
        cx.notify();
    }

    fn close(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if index < self.active || self.active == self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.activate(self.active, window, cx);
    }

    /// Opens a tab on the folder shown, or on this machine.
    fn new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.tabs.get(self.active).map(|tab| tab.read(cx));
        let here = here.map(|tab| (tab.machine.clone(), tab.path.clone()));
        let first = || Some((self.machines.first()?.clone(), String::new()));
        if let Some((machine, path)) = here.or_else(first) {
            self.open(machine, path, window, cx);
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

    fn previous_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            self.activate((self.active + self.tabs.len() - 1) % self.tabs.len(), window, cx);
        }
    }

    fn upload(&mut self, machine: &Machine, file: &Path, folder: &str, cx: &mut Context<Self>) {
        let name = file.file_name().unwrap_or(file.as_os_str()).to_string_lossy();
        let label = format!("{name} to {}", machine.label());
        let total = match std::fs::metadata(file) {
            // What's in a folder is only known once it's gone through.
            Ok(metadata) if metadata.is_dir() => Ok(0),
            Ok(metadata) => Ok(metadata.len()),
            Err(err) => Err(format!("Couldn't read it: {err}")),
        };
        let (dir, realm, changed) = (self.dir.clone(), machine.realm.clone(), folder.to_owned());
        let (machine, file, folder) = (machine.clone(), file.to_owned(), folder.to_owned());
        self.transfer(
            label,
            total,
            Some((realm, changed)),
            |progress, cancelled| async move { source::upload(&dir, &machine, &file, &folder, &progress, cancelled).await },
            cx,
        );
    }

    /// Copies a file or folder dragged from another machine to folder on machine to.
    fn copy_across(&mut self, dragged: Dragged, to: Machine, folder: String, cx: &mut Context<Self>) {
        let Dragged { machine: from, entry } = dragged;
        let label = format!("{} from {} to {}", entry.name, from.label(), to.label());
        let total = Ok(listed_size(&entry));
        let (dir, changed) = (self.dir.clone(), (to.realm.clone(), folder.clone()));
        self.transfer(
            label,
            total,
            Some(changed),
            |progress, cancelled| async move {
                source::copy_across(&dir, &from, &entry, &to, &folder, &progress, cancelled).await
            },
            cx,
        );
    }

    /// Fetches a file dragged out of the window to local, for the app it's dropped on.
    fn fetch_offer(&mut self, machine: Machine, entry: Entry, local: PathBuf, cx: &mut Context<Self>) {
        let mut transfers = self.transfers.iter();
        if transfers.any(|other| other.offer.as_ref() == Some(&local) && matches!(other.state, State::Running)) {
            return;
        }
        let label = format!("{} from {}, to drag out", entry.name, machine.label());
        let total = Ok(listed_size(&entry));
        let (dir, offer) = (self.dir.clone(), local.clone());
        self.transfer(
            label,
            total,
            None,
            |progress, cancelled| async move {
                offer::fetch(&dir, &machine, &entry, &local, &progress, cancelled).await
            },
            cx,
        );
        if let Some(transfer) = self.transfers.last_mut() {
            transfer.offer = Some(offer);
        }
    }

    /// Shows the copy that another app makes of entry, from when it's dropped there.
    fn follow_offer(&mut self, machine: Machine, entry: Entry, copying: Arc<Copying>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            copying.started().await;
            this.update(cx, |this, cx| {
                let label = format!("{} from {}", entry.name, machine.label());
                let progress = copying.progress.clone();
                let total = Ok(progress.total.load(Ordering::Relaxed));
                // It goes on already, whatever else does.
                this.show(
                    label,
                    total,
                    None,
                    progress,
                    |cancelled| async move { copying.follow(cancelled).await },
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    /// Asks where to download entry to, and does.
    fn ask_to_download(&mut self, machine: Machine, entry: Entry, cx: &mut Context<Self>) {
        let downloads = dirs::download_dir().or_else(dirs::home_dir).unwrap_or_default();
        let picked = cx.prompt_for_new_path(&downloads, Some(&entry.name));
        cx.spawn(async move |this, cx| {
            let Ok(picked) = picked.await else { return };
            this.update(cx, |this, cx| {
                let label = format!("{} from {}", entry.name, machine.label());
                let (total, local) = match picked {
                    Ok(Some(local)) => (Ok(listed_size(&entry)), local),
                    Ok(None) => return,
                    Err(err) => (Err(format!("Couldn't pick where to: {err:#}")), PathBuf::new()),
                };
                let dir = this.dir.clone();
                this.transfer(
                    label,
                    total,
                    None,
                    |progress, cancelled| async move {
                        source::download(&dir, &machine, &entry, &local, &progress, cancelled).await
                    },
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    /// Runs a transfer of total bytes once there aren't too many others, as show does.
    fn transfer<F: Future<Output = Result<()>> + Send + 'static>(
        &mut self,
        label: String,
        total: Result<u64, String>,
        changed: Option<(String, String)>,
        run: impl FnOnce(Arc<Progress>, oneshot::Receiver<()>) -> F + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let (progress, permits) = (Arc::new(Progress::default()), self.permits.clone());
        let told = progress.clone();
        let run = |cancelled| async move {
            let _permit = permits.acquire().await;
            run(told, cancelled).await
        };
        self.show(label, total, changed, progress, run, cx);
    }

    /// Shows how run goes, a transfer of total bytes, or why it can't be. changed is the machine's
    /// realm and the folder it changes, if it does.
    fn show<F: Future<Output = Result<()>> + Send + 'static>(
        &mut self,
        label: String,
        total: Result<u64, String>,
        changed: Option<(String, String)>,
        progress: Arc<Progress>,
        run: impl FnOnce(oneshot::Receiver<()>) -> F,
        cx: &mut Context<Self>,
    ) {
        // Those that are over have been seen by now.
        self.transfers
            .retain(|transfer| matches!(transfer.state, State::Running | State::Failed(_)));
        let id = self.next_transfer;
        self.next_transfer += 1;
        let mut transfer = Transfer {
            id,
            label: label.into(),
            progress: progress.clone(),
            state: State::Running,
            cancel: None,
            task: None,
            offer: None,
        };
        match total {
            Err(why) => transfer.state = State::Failed(why),
            Ok(total) => {
                let (cancel, cancelled) = oneshot::channel();
                let (finish, finished) = oneshot::channel();
                progress.total.store(total, Ordering::Relaxed);
                let running = run(cancelled);
                transfer.cancel = Some(cancel);
                transfer.task = Some(daemon::runtime().spawn(async move {
                    let _ = finish.send(running.await);
                }));
                cx.spawn(async move |this, cx| {
                    let result = finished
                        .await
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("The transfer stopped")));
                    this.update(cx, |this, cx| {
                        this.finished(id, result);
                        if let Some((realm, folder)) = changed {
                            this.changed(&realm, &[folder], cx);
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
                if !self.is_transferring() {
                    self.draw_progress(cx);
                }
            }
        }
        self.transfers.push(transfer);
        cx.notify();
    }

    fn finished(&mut self, id: usize, result: Result<()>) {
        let Some(transfer) = self.transfers.iter_mut().find(|transfer| transfer.id == id) else {
            return;
        };
        // One that got through as it was cancelled is there all the same.
        transfer.state = match result {
            Ok(()) => State::Done,
            Err(err) if transfer.cancel.is_none() || err.is::<offer::Stopped>() => State::Cancelled,
            Err(err) => State::Failed(err.to_string()),
        };
        // Another DeskConn window took it, and copies it itself.
        let is_gone = transfer.offer.as_ref().is_some_and(|offer| !offer.exists());
        if is_gone && matches!(transfer.state, State::Done) {
            self.transfers.retain(|transfer| transfer.id != id);
        }
    }

    fn is_transferring(&self) -> bool {
        self.transfers
            .iter()
            .any(|transfer| matches!(transfer.state, State::Running))
    }

    /// Draws the transfers as they go, until they're over.
    fn draw_progress(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PROGRESS_EVERY).await;
                let transferring = this.update(cx, |this, cx| {
                    cx.notify();
                    this.is_transferring()
                });
                if !transferring.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Checks for the transfers under way, which closing the window would cancel.
    pub fn check_running(&self) -> Vec<RunningCheck> {
        self.transfers
            .iter()
            .filter(|transfer| matches!(transfer.state, State::Running))
            .map(|_| Box::pin(std::future::ready(true)) as RunningCheck)
            .collect()
    }

    /// Cancels the transfers as the window goes, and waits for what they leave to be deleted.
    fn stop_transfers(&mut self, _: &mut App) {
        // Dropping the rest of each cancels it.
        let tasks: Vec<_> = self.transfers.drain(..).filter_map(|transfer| transfer.task).collect();
        // The app may be about to exit, so wait here.
        daemon::runtime().block_on(async {
            // It waits for the apps that read what was offered to let go, which cancelling tells them to.
            let stopped = tokio::task::spawn_blocking(offer::stop);
            let all = futures::future::join(futures::future::join_all(tasks), stopped);
            let _ = tokio::time::timeout(QUIT_TIMEOUT, all).await;
        });
    }

    /// What the app puts in the title bar: its tabs, and the buttons to open more. It takes the
    /// room it's given, and its empty room is the title bar's, to move the window by.
    pub fn title_row(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tabs: Vec<_> = (0..self.tabs.len()).map(|index| self.render_tab(index, cx)).collect();
        // With tabs, the buttons after them are centered with them, as the terminal's are.
        let any_tabs = !tabs.is_empty();
        let with_tabs =
            move |button: gpui::Stateful<gpui::Div>| button.when(any_tabs, |b| b.self_end().mb(rems_from_px(4.)));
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
                with_tabs(button("files-new-tab", "icons/plus.svg"))
                    .ml_1()
                    .tooltip(tooltip("New Tab"))
                    .on_click(cx.listener(|this, _, window, cx| this.new_tab(&NewTab, window, cx))),
            )
            .child(
                with_tabs(button("files-machines", "icons/chevron-down.svg"))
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
                    .when(self.menu, |button| button.child(self.render_menu(cx))),
            )
            // Room to drag the window by, however many tabs there are.
            .child(div().flex_1().min_w(rems_from_px(48.)).h_full())
            .into_any_element()
    }

    fn dragged_over<T>(&mut self, index: usize, event: &DragMoveEvent<T>, window: &mut Window, cx: &mut Context<Self>) {
        if index != self.active && event.bounds.contains(&event.event.position) {
            self.activate(index, window, cx);
        }
    }

    fn render_tab(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tab = &self.tabs[index];
        let (id, label) = (tab.entity_id(), tab.read(cx).label());
        let active = index == self.active;
        let folder = tab.read(cx);
        let target = div().id(("files-tab", id));
        folder
            .drop_target(target, folder.path.clone(), false, tab)
            // What's dragged over a tab opens it, to be dropped on a folder there.
            .on_drag_move(cx.listener(move |this, event: &DragMoveEvent<Dragged>, window, cx| {
                this.dragged_over(index, event, window, cx)
            }))
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<ExternalPaths>, window, cx| {
                    this.dragged_over(index, event, window, cx)
                }),
            )
            .group("files-tab")
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .h(rems_from_px(36.))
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
            .on_click(cx.listener(move |this, _, window, cx| this.activate(index, window, cx)))
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| this.close(index, window, cx)),
            )
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(
                button(("files-close-tab", id), "icons/close.svg")
                    .tooltip(tooltip("Close Tab"))
                    .invisible()
                    .group_hover("files-tab", |button| button.visible())
                    .when(active, |button| button.visible())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // Not a click on the tab too.
                        cx.stop_propagation();
                        this.close(index, window, cx);
                    })),
            )
    }

    fn render_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let items = self.machines.iter().enumerate().map(|(index, machine)| {
            let machine = machine.clone();
            div()
                .id(("files-machine", index))
                .px_3()
                .py_1p5()
                .rounded_md()
                .text_sm()
                .text_color(theme::foreground())
                .hover(|item| item.bg(theme::tab_hover()))
                .child(machine.label().to_owned())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.menu = false;
                    cx.stop_propagation();
                    this.open(machine.clone(), String::new(), window, cx);
                }))
        });
        deferred(
            anchored().child(
                div()
                    .id("files-machine-menu")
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
                    .child(
                        div()
                            .px_3()
                            .pt_1p5()
                            .pb_1()
                            .text_xs()
                            .text_color(theme::muted())
                            .child("New Tab On"),
                    )
                    .children(items)
                    .children(self.error.clone().map(|error| {
                        div()
                            .max_w(rems_from_px(320.))
                            .px_3()
                            .py_1p5()
                            .text_sm()
                            .text_color(theme::error())
                            .child(error)
                    })),
            ),
        )
    }

    /// What the window shows without tabs: the machines to open one on, or why they can't be listed.
    fn render_machines(&self, cx: &mut Context<Self>) -> AnyElement {
        let page = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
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
                    .id(("files-open", index))
                    .w(rems_from_px(320.))
                    .px_4()
                    .py_2()
                    .rounded_lg()
                    .bg(theme::tab_hover())
                    .hover(|item| item.bg(theme::border()))
                    .child(machine.label().to_owned())
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open(machine.clone(), String::new(), window, cx)),
                    )
            }))
            .into_any_element()
    }

    fn render_transfer(&self, transfer: &Transfer, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = transfer.id;
        let done = transfer.progress.done.load(Ordering::Relaxed);
        let total = transfer.progress.total.load(Ordering::Relaxed);
        let left_out = transfer.progress.left_out.load(Ordering::Relaxed);
        let running = matches!(transfer.state, State::Running);
        let (status, color): (SharedString, _) = match &transfer.state {
            State::Running if transfer.cancel.is_none() => ("Cancelling…".into(), theme::muted()),
            State::Running if total == 0 => (size_label(done).into(), theme::muted()),
            State::Running => (
                format!("{} of {}", size_label(done), size_label(total)).into(),
                theme::muted(),
            ),
            State::Done if transfer.offer.is_some() && left_out == 0 => ("Ready to drag out".into(), theme::accent()),
            State::Done if left_out > 0 => (
                format!("Done, but for {left_out} links or special files, which aren't copied").into(),
                theme::error(),
            ),
            State::Done => ("Done".into(), theme::muted()),
            State::Cancelled => ("Cancelled".into(), theme::muted()),
            State::Failed(why) => (why.clone().into(), theme::error()),
        };
        // The file may have changed size since it was listed.
        let fraction = (done as f32 / total.max(1) as f32).min(1.);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px_3()
            .py_1()
            .text_sm()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme::foreground())
                    .child(transfer.label.clone()),
            )
            .when(running && total > 0, |row| {
                row.child(
                    div()
                        .flex_none()
                        .w(rems_from_px(160.))
                        .h(rems_from_px(4.))
                        .rounded_full()
                        .bg(theme::border())
                        .child(
                            div()
                                .h_full()
                                .w(relative(fraction))
                                .rounded_full()
                                .bg(theme::foreground()),
                        ),
                )
            })
            .child(div().flex_shrink(1.).min_w_0().text_color(color).child(status))
            .child(
                button(("files-transfer", id), "icons/close.svg")
                    .tooltip(tooltip(if running { "Cancel" } else { "Dismiss" }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if running {
                            if let Some(transfer) = this.transfers.iter_mut().find(|transfer| transfer.id == id) {
                                transfer.cancel = None;
                            }
                        } else {
                            this.transfers.retain(|transfer| transfer.id != id);
                        }
                        cx.notify();
                    })),
            )
    }
}

/// How large an entry was as it was listed; 0 for what that doesn't say.
fn listed_size(entry: &Entry) -> u64 {
    if entry.is_dir || entry.is_symlink {
        0
    } else {
        entry.size
    }
}

impl Render for FilesApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.tabs.get(self.active) {
            Some(tab) => tab.clone().into_any_element(),
            None => self.render_machines(cx),
        };
        let transfers: Vec<_> = self
            .transfers
            .iter()
            .map(|transfer| self.render_transfer(transfer, cx))
            .collect();
        div()
            .id("files-app")
            .key_context("FilesApp")
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::previous_tab))
            // No background of its own: the window's is rounded at its corners, and this would
            // square them.
            .flex()
            .flex_col()
            .size_full()
            .child(div().flex_1().min_h_0().child(body))
            .when(!transfers.is_empty(), |app| {
                app.child(
                    div()
                        .id("files-transfers")
                        .flex()
                        .flex_col()
                        .flex_none()
                        .max_h(rems_from_px(180.))
                        .overflow_y_scroll()
                        .py_1()
                        .border_t_1()
                        .border_color(theme::border())
                        .children(transfers),
                )
            })
    }
}
