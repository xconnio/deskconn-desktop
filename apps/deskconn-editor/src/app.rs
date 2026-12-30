//! The editor app: a machine's folder as a tree, and the files that are open in tabs, in a pane or
//! two, for a window to show with its title bar.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use deskconn_daemon::{self as daemon, Machine};
use deskconn_files::source::{name_of, parent_of};
use deskconn_ui::confirm::confirm_close;
use deskconn_ui::theme;
use deskconn_ui::widgets::{button, shortcut_label, tooltip};
use deskconn_ui::zoom::{rems_from_px, to_pixels};
use gpui::{
    Action, AnyElement, App, Bounds, ClickEvent, Context, CursorStyle, DragMoveEvent, Entity, FocusHandle, Focusable,
    KeyContext, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, Rems, ScrollHandle, Window, actions,
    anchored, canvas, deferred, div, prelude::*, px, relative, svg,
};

use crate::document::{Document, DocumentEvent, Problem, flat};
use crate::parts::{DragLabel, Dragged, DraggedItem, amber, message, modified, text_button};
use crate::picker::{Picker, PickerEvent, Purpose};
use crate::source;
use crate::state::{self, State};
use crate::tree::{FileTree, TreeEvent};
use crate::view::EditorView;

actions!(
    editor,
    [
        /// Starts a new file.
        New,
        OpenFile,
        OpenFolder,
        Save,
        SaveAs,
        /// Reads the file again.
        Reload,
        CloseTab,
        NextTab,
        PreviousTab,
        Find,
        Replace,
        FindNext,
        FindPrevious,
        /// Shows the file in a pane beside this one too.
        SplitRight,
        /// Shows the file in a pane below this one too.
        SplitDown,
        /// Shows what's changed since the last commit, or the text again.
        ToggleReview
    ]
);

/// The tree's width at first, and what it's dragged between, in pixels at the usual zoom.
const TREE_WIDTH: f32 = 250.;
const TREE_WIDTHS: (f32, f32) = (160., 560.);
/// How little of the room a pane has, at least.
const LEAST_SHARE: f32 = 0.2;
/// How near an edge something's dropped to split there, of the whole.
const EDGE: f32 = 0.25;
/// A tab's width, while there's room for the tabs, and how narrow they get: past that they scroll.
const TAB_WIDTH: Rems = rems_from_px(240.);
const LEAST_TAB_WIDTH: Rems = rems_from_px(120.);
/// The room in a strip for the buttons after its tabs, and to drag the window by.
const AFTER_TABS: Rems = rems_from_px(108.);

struct Tab {
    id: usize,
    view: Entity<EditorView>,
    /// Whether it's there only until another file's looked at.
    preview: bool,
    /// What's picking a file or a folder in it, over its text.
    picker: Option<Entity<Picker>>,
}

#[derive(Default)]
struct Pane {
    tabs: Vec<Tab>,
    active: usize,
    tabs_scroll: ScrollHandle,
    /// How much room there was for its strip as it was last drawn.
    strip_width: Rc<Cell<Pixels>>,
    /// The tab last brought into view, of how many, in how much room.
    in_view: Option<(usize, usize, Pixels)>,
}

/// Where in the only pane something's dropped to have a pane of its own: by which edge.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    /// The edge that a place is by, if it's by one: over is how near that is, of the whole.
    fn near(at: Point<Pixels>, bounds: Bounds<Pixels>, over: f32) -> Option<Self> {
        let x = (at.x - bounds.left()) / bounds.size.width;
        let y = (at.y - bounds.top()) / bounds.size.height;
        let edges = [
            (x, Self::Left),
            (1. - x, Self::Right),
            (y, Self::Top),
            (1. - y, Self::Bottom),
        ];
        let nearest = edges.into_iter().min_by(|a, b| a.0.total_cmp(&b.0));
        nearest.filter(|(distance, _)| *distance < over).map(|(_, edge)| edge)
    }

    fn is_stacked(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }

    fn is_first(self) -> bool {
        matches!(self, Self::Left | Self::Top)
    }
}

/// What's dragged to make more room for something.
#[derive(Clone, Copy, PartialEq)]
enum Divider {
    Tree,
    Panes,
}

pub struct EditorApp {
    dir: PathBuf,
    machines: Vec<Machine>,
    /// The machine that the tab shown is on, by its place among them.
    machine: usize,
    /// The pane whose menu of machines to open a tab on is open.
    machine_menu: Option<usize>,
    machine_menu_open_at_press: bool,
    /// Why the machines couldn't be listed.
    error: Option<String>,
    /// The folder that's open on that machine, and those on each.
    tree: Option<Entity<FileTree>>,
    trees: Vec<Entity<FileTree>>,
    /// One, or two when it's split.
    panes: Vec<Pane>,
    focused: usize,
    /// How much of the room the first pane has.
    share: f32,
    divider: Option<Divider>,
    /// The pane something's dragged over, and the edge it would split by, if it would.
    drop: Option<(usize, Option<Edge>)>,
    /// The Files menu, and whether it was open as its button was pressed.
    files_menu: bool,
    files_menu_open_at_press: bool,
    /// Where the tree and the panes were drawn, to drag what's between them.
    body: Rc<Cell<Bounds<Pixels>>>,
    panes_bounds: Rc<Cell<Bounds<Pixels>>>,
    state: State,
    /// Files that were open on the last run, on machines that aren't there now, by the pane they were
    /// in: kept for when they are.
    missing: Vec<(usize, state::OpenFile)>,
    next_tab: usize,
    next_untitled: usize,
    focus: FocusHandle,
}

impl EditorApp {
    /// The app's name, as a list of apps shows it.
    pub const NAME: &str = "Editor";

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // It takes a moment, that the first file's opening would be held up by.
        cx.background_executor()
            .spawn(async { crate::highlight::load() })
            .detach();
        let mut app = Self {
            dir: PathBuf::new(),
            machines: Vec::new(),
            machine: 0,
            machine_menu: None,
            machine_menu_open_at_press: false,
            error: None,
            tree: None,
            trees: Vec::new(),
            panes: vec![Pane::default()],
            focused: 0,
            share: 0.5,
            divider: None,
            drop: None,
            files_menu: false,
            files_menu_open_at_press: false,
            body: Rc::default(),
            panes_bounds: Rc::default(),
            state: State::load(),
            missing: Vec::new(),
            next_tab: 0,
            next_untitled: 1,
            focus: cx.focus_handle(),
        };
        match daemon::config_dir() {
            Ok(dir) => {
                app.dir = dir;
                app.load_machines();
            }
            Err(err) => app.error = Some(format!("{err:#}")),
        }
        app.restore(cx);
        if app.panes[0].tabs.is_empty() {
            app.add_blank(0, app.machine, cx);
        }
        app.follow_tab(cx);
        app.focus(window, cx);
        app
    }

    /// Opens the folder and the files that were open on the last run.
    fn restore(&mut self, cx: &mut Context<Self>) {
        self.machine = state::find(&self.machines, &self.state.realm).unwrap_or(0);
        self.open_last_folder(cx);
        let mut panes = Vec::new();
        for (at, saved) in self.state.panes.iter().take(2).cloned().enumerate().collect::<Vec<_>>() {
            let mut pane = Pane::default();
            for (index, file) in saved.files.into_iter().enumerate() {
                let Some(machine) = state::find(&self.machines, &file.realm).map(|at| self.machines[at].clone()) else {
                    self.missing.push((at, file));
                    continue;
                };
                if index == saved.active {
                    pane.active = pane.tabs.len();
                }
                let document = self
                    .document(&panes, &machine, &file.path, cx)
                    .unwrap_or_else(|| self.open_document(machine, file.path, cx));
                pane.tabs.push(self.tab(document, false, cx));
            }
            pane.active = pane.active.min(pane.tabs.len().saturating_sub(1));
            if !pane.tabs.is_empty() {
                panes.push(pane);
            }
        }
        if !panes.is_empty() {
            self.panes = panes;
        }
    }

    /// Lists the machines again, as signing in or out changes them.
    pub fn reload_machines(&mut self, cx: &mut Context<Self>) {
        self.load_machines();
        self.follow_this_machine(cx);
        self.restore_missing(cx);
        cx.notify();
    }

    /// Has what's open on this machine go on by the realm it has now, which changes as it's attached
    /// and detached.
    fn follow_this_machine(&mut self, cx: &mut Context<Self>) {
        let Some(this) = self.machines.iter().find(|machine| machine.local).cloned() else {
            return;
        };
        let is_old = |machine: &Machine| machine.local && machine.realm != this.realm;
        for tab in self.panes.iter().flat_map(|pane| &pane.tabs) {
            let document = tab.view.read(cx).document.clone();
            if is_old(&document.read(cx).machine) {
                document.update(cx, |document, _| document.machine = this.clone());
            }
            if let Some(picker) = tab.picker.clone().filter(|picker| is_old(&picker.read(cx).machine)) {
                picker.update(cx, |picker, _| picker.machine = this.clone());
            }
        }
        for tree in &self.trees {
            if is_old(&tree.read(cx).machine) {
                tree.update(cx, |tree, _| tree.machine = this.clone());
            }
        }
    }

    /// Opens the files of machines that weren't there as the app started, and now are.
    fn restore_missing(&mut self, cx: &mut Context<Self>) {
        let (found, missing) = std::mem::take(&mut self.missing)
            .into_iter()
            .partition::<Vec<_>, _>(|(_, file)| self.machine_at(&file.realm).is_some());
        self.missing = missing;
        for (pane, file) in &found {
            let Some(at) = self.machine_at(&file.realm) else {
                continue;
            };
            let machine = self.machines[at].clone();
            let pane = (*pane).min(self.panes.len() - 1);
            let document = self.document(&[], &machine, &file.path, cx);
            let mut tabs = self.panes[pane].tabs.iter();
            // It may have been opened since.
            if document.is_some() && tabs.any(|tab| Some(&tab.view.read(cx).document) == document.as_ref()) {
                continue;
            }
            let document = document.unwrap_or_else(|| self.open_document(machine, file.path.clone(), cx));
            let tab = self.tab(document, false, cx);
            self.panes[pane].tabs.push(tab);
        }
        if !found.is_empty() {
            self.save_state(cx);
        }
    }

    fn load_machines(&mut self) {
        let current = self.current_machine().map(|machine| state::key(machine).to_owned());
        match daemon::machines(&self.dir) {
            Ok(machines) => {
                self.machines = machines;
                self.error = None;
            }
            Err(err) => self.error = Some(format!("{err:#}")),
        }
        let still = self
            .machines
            .iter()
            .position(|machine| Some(state::key(machine)) == current.as_deref());
        self.machine = still.unwrap_or(0);
        // The tree is of the machine picked.
        let machine = self.current_machine().map(state::key);
        if still.is_none() && machine != current.as_deref() {
            self.tree = None;
        }
    }

    fn current_machine(&self) -> Option<&Machine> {
        self.machines.get(self.machine)
    }

    /// Opens a tab on a machine, in the pane whose menu it's picked from.
    fn pick_machine(&mut self, index: usize, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.machine_menu = None;
        self.add_blank(pane, index, cx);
        self.focus(window, cx);
    }

    fn machine_at(&self, realm: &str) -> Option<usize> {
        state::find(&self.machines, realm)
    }

    /// Shows the folder of the machine that the tab shown is on.
    fn follow_tab(&mut self, cx: &mut Context<Self>) {
        let Some(document) = self.active_document(cx) else {
            return;
        };
        let realm = document.read(cx).machine.realm.clone();
        if self.current_machine().is_some_and(|machine| machine.realm == realm) {
            return;
        }
        if let Some(index) = self.machine_at(&realm) {
            self.machine = index;
            self.open_last_folder(cx);
        }
    }

    /// Opens the folder that was last open on the machine, if one was: as it was left, if it was on
    /// this run.
    fn open_last_folder(&mut self, cx: &mut Context<Self>) {
        self.tree = None;
        let Some(machine) = self.current_machine().cloned() else {
            return;
        };
        let Some(folder) = self.state.folders.get(state::key(&machine)).cloned() else {
            return;
        };
        self.tree = self
            .trees
            .iter()
            .find(|tree| tree.read(cx).machine.realm == machine.realm)
            .cloned();
        if self.tree.is_none() {
            self.open_tree(machine, folder, cx);
        }
        cx.notify();
    }

    /// Opens a folder on a machine, which is then the one picked.
    fn open_tree(&mut self, machine: Machine, folder: String, cx: &mut Context<Self>) {
        self.machine = self.machine_at(&machine.realm).unwrap_or(self.machine);
        self.state
            .folders
            .insert(state::key(&machine).to_owned(), folder.clone());
        let dir = self.dir.clone();
        let tree = cx.new(|cx| FileTree::new(dir, machine, folder, cx));
        cx.subscribe(&tree, |this, tree, event: &TreeEvent, cx| match event {
            TreeEvent::Open { path, keep } => {
                let machine = tree.read(cx).machine.clone();
                // The tree keeps the keys, to go on to another.
                this.open(machine, path.clone(), *keep, cx);
            }
            TreeEvent::Review => {
                // The keys go with it, which only the window can give.
                if let Some(window) = cx.active_window() {
                    let app = cx.weak_entity();
                    cx.defer(move |cx| {
                        let toggled = window.update(cx, |_, window, cx| {
                            app.update(cx, |this, cx| {
                                this.with_view(window, cx, |view, window, cx| view.toggle_review(window, cx));
                            })
                        });
                        toggled.ok();
                    });
                }
            }
        })
        .detach();
        let realm = tree.read(cx).machine.realm.clone();
        self.trees.retain(|tree| tree.read(cx).machine.realm != realm);
        self.trees.push(tree.clone());
        self.tree = Some(tree);
        cx.notify();
    }

    fn save_state(&mut self, cx: &mut Context<Self>) {
        self.follow_tab(cx);
        if let Some(machine) = self.current_machine() {
            self.state.realm = state::key(machine).to_owned();
        }
        let panes = self.panes.iter().map(|pane| {
            let mut saved = state::Pane::default();
            for (index, tab) in pane.tabs.iter().enumerate() {
                let document = tab.view.read(cx).document.read(cx);
                // A new file isn't anywhere to be read from.
                let Some(path) = document.path.clone() else { continue };
                if index <= pane.active {
                    saved.active = saved.files.len();
                }
                saved.files.push(state::OpenFile {
                    realm: state::key(&document.machine).to_owned(),
                    path,
                });
            }
            saved
        });
        self.state.panes = panes.collect();
        for (pane, file) in &self.missing {
            if self.state.panes.len() <= *pane {
                self.state.panes.resize_with(pane + 1, Default::default);
            }
            self.state.panes[*pane].files.push(file.clone());
        }
        self.state.save();
    }

    /// The document of a file, if it's open in any of panes.
    fn document(&self, panes: &[Pane], machine: &Machine, path: &str, cx: &App) -> Option<Entity<Document>> {
        let tabs = panes.iter().chain(&self.panes).flat_map(|pane| &pane.tabs);
        let mut documents = tabs.map(|tab| tab.view.read(cx).document.clone());
        documents.find(|document| {
            let document = document.read(cx);
            document.machine.realm == machine.realm && document.path.as_deref() == Some(path)
        })
    }

    fn open_document(&mut self, machine: Machine, path: String, cx: &mut Context<Self>) -> Entity<Document> {
        let dir = self.dir.clone();
        let document = cx.new(|cx| Document::open(dir, machine, path, cx));
        self.follow(&document, cx);
        document
    }

    /// Has the other tabs of the file a document was saved as show that document: it may have been
    /// saved over one that was open already, whose text is then what was there before.
    fn share(&mut self, saved: &Entity<Document>, cx: &mut Context<Self>) {
        let (realm, path) = {
            let saved = saved.read(cx);
            (saved.machine.realm.clone(), saved.path.clone())
        };
        let active = self.active_tab().map(|tab| tab.id);
        let tabs = self.panes.iter().flat_map(|pane| &pane.tabs);
        let others = tabs.filter(|tab| {
            let document = &tab.view.read(cx).document;
            document != saved && document.read(cx).machine.realm == realm && document.read(cx).path == path
        });
        for id in others.map(|tab| tab.id).collect::<Vec<_>>() {
            let Some((pane, at)) = self.place_of(id) else { continue };
            let document = self.panes[pane].tabs[at].view.read(cx).document.clone();
            if document.read(cx).is_dirty() {
                // What's changed there isn't to be lost, nor is this.
                document.update(cx, |document, cx| {
                    document.problem = Some(Problem::Changed);
                    cx.notify();
                });
            } else if active == Some(id) {
                // It has the keys, which another view would have to be given.
                document.update(cx, |document, cx| document.reload(cx));
            } else {
                let mut tabs = self.panes[pane].tabs.iter();
                let is_there = tabs.any(|tab| tab.view.read(cx).document == *saved);
                if is_there && self.panes[pane].tabs[at].picker.is_none() {
                    self.take(id);
                } else {
                    self.panes[pane].tabs[at].view = self.tab(saved.clone(), false, cx).view;
                }
            }
        }
    }

    /// Follows a document, for its tabs and the tree to show how it is.
    fn follow(&mut self, document: &Entity<Document>, cx: &mut Context<Self>) {
        cx.observe(document, |_, _, cx| cx.notify()).detach();
        cx.subscribe(document, |this, document, event, cx| match event {
            // One that's edited stays.
            DocumentEvent::Edited(..) => {
                let tabs = this.panes.iter_mut().flat_map(|pane| &mut pane.tabs);
                for tab in tabs.filter(|tab| tab.view.read(cx).document == document) {
                    tab.preview = false;
                }
            }
            DocumentEvent::Saved => {
                let (realm, path) = {
                    let document = document.read(cx);
                    (document.machine.realm.clone(), document.path.clone())
                };
                let tree = this.trees.iter().find(|tree| tree.read(cx).machine.realm == realm);
                if let (Some(tree), Some(path)) = (tree.cloned(), &path) {
                    tree.update(cx, |tree, cx| tree.saved(path, cx));
                }
                this.share(&document, cx);
                this.save_state(cx);
            }
            DocumentEvent::Loaded => {}
        })
        .detach();
    }

    fn tab(&mut self, document: Entity<Document>, preview: bool, cx: &mut Context<Self>) -> Tab {
        let view = cx.new(|cx| EditorView::new(document, cx));
        // The caret's place is drawn here.
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        let id = self.next_tab;
        self.next_tab += 1;
        Tab {
            id,
            view,
            preview,
            picker: None,
        }
    }

    /// Opens a file in the pane that has the keys: to stay, or in place of the last that was only
    /// looked at.
    fn open(&mut self, machine: Machine, path: String, keep: bool, cx: &mut Context<Self>) {
        let pane = &mut self.panes[self.focused];
        let open = pane.tabs.iter().position(|tab| {
            let document = tab.view.read(cx).document.read(cx);
            document.machine.realm == machine.realm && document.path.as_ref() == Some(&path)
        });
        if let Some(at) = open {
            pane.active = at;
            pane.tabs[at].preview &= !keep;
        } else {
            let document = self
                .document(&[], &machine, &path, cx)
                .unwrap_or_else(|| self.open_document(machine, path, cx));
            let tab = self.tab(document, !keep, cx);
            let pane = &mut self.panes[self.focused];
            let active = pane.tabs.get(pane.active).map(|tab| tab.id);
            let replaced = pane.tabs.iter().position(|tab| {
                let document = tab.view.read(cx).document.read(cx);
                let looked_at = tab.preview && !keep && !document.is_dirty();
                // Not one that something's being picked in.
                tab.picker.is_none() && (looked_at || (document.is_blank() && active == Some(tab.id)))
            });
            match replaced {
                Some(at) => {
                    pane.tabs[at] = tab;
                    pane.active = at;
                }
                None => {
                    let at = (pane.active + 1).min(pane.tabs.len());
                    pane.tabs.insert(at, tab);
                    pane.active = at;
                }
            }
        }
        self.save_state(cx);
        cx.notify();
    }

    /// Opens what's at a path on a machine: a folder in the tree, or a file in a tab, which says why
    /// if it can't be.
    pub fn open_path(&mut self, machine: Machine, path: String, window: &mut Window, cx: &mut Context<Self>) {
        // The machine may be new, or this one's realm.
        self.reload_machines(cx);
        let at = self.machine_at(state::key(&machine));
        let machine = at.map_or(machine, |at| self.machines[at].clone());
        let (dir, on, asked) = (self.dir.clone(), machine.clone(), path.clone());
        let found = daemon::runtime().spawn(async move { source::find(&dir, &on, &asked).await });
        let focused = window.focused(cx);
        cx.spawn_in(window, async move |this, cx| {
            let (path, is_folder) = flat(found.await).unwrap_or((path, false));
            this.update_in(cx, |this, window, cx| {
                // Unless something else was given the keys meanwhile.
                let refocus = window.focused(cx) == focused;
                if is_folder {
                    // The tree shown is of the machine that the tab shown is on.
                    let shown = this
                        .active_document(cx)
                        .map(|shown| shown.read(cx).machine.realm.clone());
                    if let Some(at) = this.machine_at(&machine.realm)
                        && shown.as_ref() != Some(&machine.realm)
                    {
                        this.add_blank(this.focused, at, cx);
                    }
                    this.open_tree(machine, path, cx);
                    this.save_state(cx);
                } else {
                    this.open(machine, path, true, cx);
                }
                if refocus {
                    this.focus(window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn active_tab(&self) -> Option<&Tab> {
        let pane = &self.panes[self.focused];
        pane.tabs.get(pane.active)
    }

    fn active_view(&self) -> Option<Entity<EditorView>> {
        self.active_tab().map(|tab| tab.view.clone())
    }

    fn active_document(&self, cx: &App) -> Option<Entity<Document>> {
        self.active_tab().map(|tab| tab.view.read(cx).document.clone())
    }

    /// Gives the keys to what's open.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = match self.active_tab() {
            Some(Tab {
                picker: Some(picker), ..
            }) => picker.read(cx).focus_handle(cx),
            Some(tab) => tab.view.read(cx).focus_handle(cx),
            None => self.focus.clone(),
        };
        focus.focus(window, cx);
    }

    /// Closes the menus, as something else takes the keys.
    pub fn close_popups(&mut self, cx: &mut Context<Self>) {
        self.machine_menu = None;
        self.files_menu = false;
        cx.notify();
    }

    /// How many files have changes that aren't saved.
    pub fn unsaved(&self, cx: &App) -> usize {
        let tabs = self.panes.iter().flat_map(|pane| &pane.tabs);
        let mut unsaved: Vec<_> = tabs
            .map(|tab| tab.view.read(cx).document.clone())
            .filter(|document| document.read(cx).is_dirty())
            .map(|document| document.entity_id())
            .collect();
        unsaved.sort();
        unsaved.dedup();
        unsaved.len()
    }

    fn activate(&mut self, pane: usize, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.focused = pane;
        self.panes[pane].active = at;
        self.save_state(cx);
        self.focus(window, cx);
        cx.notify();
    }

    /// Where a tab is, by its id: its pane, and its place there.
    fn place_of(&self, id: usize) -> Option<(usize, usize)> {
        let mut panes = self.panes.iter().enumerate();
        panes.find_map(|(pane, tabs)| Some((pane, tabs.tabs.iter().position(|tab| tab.id == id)?)))
    }

    /// Closes a tab, asking first if that would lose what's changed.
    fn close(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((pane, at)) = self.place_of(id) else { return };
        let document = self.panes[pane].tabs[at].view.read(cx).document.clone();
        let tabs = self.panes.iter().flat_map(|pane| &pane.tabs);
        let showing = tabs.filter(|tab| tab.view.read(cx).document == document).count();
        if !document.read(cx).is_dirty() || showing > 1 {
            return self.remove(id, window, cx);
        }
        let title = format!("Close {}?", document.read(cx).name());
        let this = cx.weak_entity();
        confirm_close(
            &title,
            "It has changes that aren't saved. Closing it loses them.",
            "Close Without Saving",
            window,
            cx,
            move |window, cx| {
                this.update(cx, |this, cx| this.remove(id, window, cx)).ok();
            },
        );
    }

    fn remove(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.take(id);
        self.save_state(cx);
        self.focus(window, cx);
        cx.notify();
    }

    /// Takes a tab out of its pane, and the pane too if it's the last there, but for the last pane.
    fn take(&mut self, id: usize) -> Option<Tab> {
        let (at_pane, at) = self.place_of(id)?;
        let pane = &mut self.panes[at_pane];
        let tab = pane.tabs.remove(at);
        if at < pane.active || pane.active == pane.tabs.len() {
            pane.active = pane.active.saturating_sub(1);
        }
        if pane.tabs.is_empty() && self.panes.len() > 1 {
            self.panes.remove(at_pane);
            self.focused = 0;
        }
        Some(tab)
    }

    /// Puts what's dropped on a pane there, or in a pane of its own by an edge of the only one.
    fn drop_on(&mut self, dragged: &Dragged, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        let edge = self.drop.take().and_then(|(_, edge)| edge);
        cx.notify();
        if let Some(edge) = edge.filter(|_| self.panes.len() == 1) {
            // Its only tab stays there too, or there'd be nothing to split from.
            let only = self.panes[0].tabs.len() == 1;
            let tab = match dragged.what {
                DraggedItem::Tab(id) if only => {
                    let tab = self.panes[0].tabs.iter().find(|tab| tab.id == id);
                    let document = tab.map(|tab| tab.view.read(cx).document.clone());
                    document.map(|document| self.tab(document, false, cx))
                }
                DraggedItem::Tab(id) => self.take(id),
                DraggedItem::File(..) => None,
            };
            let at = usize::from(!edge.is_first());
            self.state.stacked = edge.is_stacked();
            self.share = 0.5;
            self.panes.insert(at, Pane::default());
            self.panes[at].tabs.extend(tab);
            self.focused = at;
            if let DraggedItem::File(machine, path) = &dragged.what {
                self.open(machine.clone(), path.clone(), true, cx);
            }
            self.save_state(cx);
            return self.focus(window, cx);
        }
        match &dragged.what {
            DraggedItem::Tab(id) => self.move_tab(*id, pane, window, cx),
            DraggedItem::File(machine, path) => {
                self.focused = pane;
                self.open(machine.clone(), path.clone(), true, cx);
                self.focus(window, cx);
            }
        }
    }

    /// Moves a tab dragged to a pane, unless it shows that file already.
    fn move_tab(&mut self, id: usize, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((from, at)) = self.place_of(id).filter(|(from, _)| *from != pane) else {
            return;
        };
        let document = self.panes[from].tabs[at].view.read(cx).document.clone();
        let mut there = self.panes[pane].tabs.iter();
        let twin = there.position(|tab| tab.view.read(cx).document == document);
        let Some(tab) = self.take(id) else { return };
        // The pane it's from may have gone.
        let pane = pane.min(self.panes.len() - 1);
        let tabs = &mut self.panes[pane].tabs;
        let at = twin.unwrap_or_else(|| {
            tabs.push(tab);
            tabs.len() - 1
        });
        self.activate(pane, at, window, cx);
    }

    /// Shows the file in the other pane too, made if there's one.
    fn split(&mut self, stacked: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.active_document(cx) else {
            return;
        };
        self.state.stacked = stacked;
        if self.panes.len() == 1 {
            self.panes.push(Pane::default());
            self.share = 0.5;
        }
        let other = 1 - self.focused;
        let mut there = self.panes[other].tabs.iter();
        let at = match there.position(|tab| tab.view.read(cx).document == document) {
            Some(at) => at,
            None => {
                let tab = self.tab(document, false, cx);
                self.panes[other].tabs.push(tab);
                self.panes[other].tabs.len() - 1
            }
        };
        self.activate(other, at, window, cx);
    }

    fn new_file(&mut self, _: &New, window: &mut Window, cx: &mut Context<Self>) {
        self.add_blank(self.focused, self.machine, cx);
        self.focus(window, cx);
    }

    /// Adds a new file to a pane, on a machine.
    fn add_blank(&mut self, pane: usize, machine: usize, cx: &mut Context<Self>) {
        let Some(machine) = self.machines.get(machine).cloned() else {
            return;
        };
        let name = match self.next_untitled {
            1 => "Untitled".to_owned(),
            n => format!("Untitled {n}"),
        };
        self.next_untitled += 1;
        let dir = self.dir.clone();
        let document = cx.new(|_| Document::new(dir, machine, name.into()));
        self.follow(&document, cx);
        let tab = self.tab(document, false, cx);
        let tabs = &mut self.panes[pane].tabs;
        tabs.push(tab);
        self.panes[pane].active = tabs.len() - 1;
        self.focused = pane;
        self.save_state(cx);
        cx.notify();
    }

    /// Closes the folder; the files open stay.
    fn close_folder(&mut self, cx: &mut Context<Self>) {
        if let Some(tree) = self.tree.take() {
            self.state.folders.remove(state::key(&tree.read(cx).machine));
            self.trees.retain(|open| *open != tree);
            self.save_state(cx);
            cx.notify();
        }
    }

    /// Asks where to put a copy of the file shown on this machine, and puts it there.
    fn download(&mut self, cx: &mut Context<Self>) {
        let Some(document) = self
            .active_document(cx)
            .filter(|document| document.read(cx).is_loaded())
        else {
            return;
        };
        let downloads = dirs::download_dir().or_else(dirs::home_dir).unwrap_or_default();
        let picked = cx.prompt_for_new_path(&downloads, Some(&document.read(cx).name()));
        cx.spawn(async move |_, cx| {
            let Ok(picked) = picked.await else { return };
            document.update(cx, |document, cx| match picked {
                Ok(Some(to)) => document.download(to, cx),
                Ok(None) => {}
                Err(err) => {
                    document.problem = Some(Problem::Failed(format!("Couldn't pick where to: {err:#}")));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn open_picker(
        &mut self,
        purpose: Purpose,
        start: String,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // It's in a tab, for the others to be as usable as they were.
        if self.active_tab().is_none() {
            self.add_blank(self.focused, self.machine, cx);
        }
        let Some(id) = self.active_tab().map(|tab| tab.id) else {
            return;
        };
        let Some(document) = self.active_document(cx) else {
            return;
        };
        let machine = document.read(cx).machine.clone();
        let dir = self.dir.clone();
        let picker = cx.new(|cx| Picker::new(dir, machine, purpose, start, name, window, cx));
        cx.subscribe_in(&picker, window, move |this, picker, event: &PickerEvent, window, cx| {
            this.picked(id, picker.clone(), event, window, cx);
        })
        .detach();
        let pane = &mut self.panes[self.focused];
        let tab = &mut pane.tabs[pane.active];
        tab.picker = Some(picker);
        tab.preview = false;
        cx.notify();
    }

    /// Does what was asked for with what's picked in a tab.
    fn picked(
        &mut self,
        id: usize,
        picker: Entity<Picker>,
        event: &PickerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((pane, at)) = self.place_of(id) else { return };
        let tab = &mut self.panes[pane].tabs[at];
        // Not from one that another took the place of.
        if tab.picker.as_ref() != Some(&picker) {
            return;
        }
        tab.picker = None;
        let document = tab.view.read(cx).document.clone();
        if let PickerEvent::Picked(path, is_there) = event {
            self.activate(pane, at, window, cx);
            let (machine, purpose) = {
                let picker = picker.read(cx);
                (picker.machine.clone(), picker.purpose)
            };
            match purpose {
                Purpose::OpenFile => self.open(machine, path.clone(), true, cx),
                Purpose::OpenFolder => {
                    self.open_tree(machine, path.clone(), cx);
                    self.save_state(cx);
                }
                Purpose::SaveAs => save_as(document, machine, path.clone(), *is_there, window, cx),
            }
            // Not from the question that saving may have asked.
            if purpose == Purpose::SaveAs {
                return cx.notify();
            }
        }
        self.focus(window, cx);
        cx.notify();
    }

    /// The folder that's open, or the one the file shown is in, to pick from.
    fn here(&self, cx: &App) -> String {
        if let Some(tree) = &self.tree {
            return tree.read(cx).root.clone();
        }
        let realm = self.current_machine().map(|machine| machine.realm.as_str());
        let document = self.active_document(cx);
        let document = document.as_ref().map(|document| document.read(cx));
        let path = document.filter(|document| Some(document.machine.realm.as_str()) == realm);
        path.and_then(|document| parent_of(document.path.as_ref()?))
            .unwrap_or_default()
    }

    fn open_file(&mut self, _: &OpenFile, window: &mut Window, cx: &mut Context<Self>) {
        self.open_picker(Purpose::OpenFile, self.here(cx), "", window, cx);
    }

    fn open_folder(&mut self, _: &OpenFolder, window: &mut Window, cx: &mut Context<Self>) {
        self.open_picker(Purpose::OpenFolder, self.here(cx), "", window, cx);
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.active_document(cx) else {
            return;
        };
        // Not anew, if where to is being picked.
        if self.active_tab().is_some_and(|tab| tab.picker.is_some()) {
            return;
        }
        if document.read(cx).path.is_none() {
            return self.save_as(&SaveAs, window, cx);
        }
        if document.read(cx).is_dirty() {
            document.update(cx, |document, cx| document.save(false, cx));
        }
    }

    fn save_as(&mut self, _: &SaveAs, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.active_document(cx) else {
            return;
        };
        if !document.read(cx).is_loaded() {
            return;
        }
        let (start, name) = match &document.read(cx).path {
            Some(path) => (parent_of(path).unwrap_or_default(), name_of(path).to_owned()),
            None => (self.here(cx), String::new()),
        };
        self.open_picker(Purpose::SaveAs, start, &name, window, cx);
    }

    fn reload(&mut self, _: &Reload, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.active_document(cx) else {
            return;
        };
        if !document.read(cx).is_dirty() {
            return document.update(cx, |document, cx| document.reload(cx));
        }
        if document.read(cx).path.is_none() {
            return;
        }
        let title = format!("Reload {}?", document.read(cx).name());
        confirm_close(
            &title,
            "It has changes that aren't saved. Reloading it loses them.",
            "Reload",
            window,
            cx,
            move |_, cx| document.update(cx, |document, cx| document.reload(cx)),
        );
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.active_tab().map(|tab| tab.id) {
            self.close(id, window, cx);
        }
    }

    fn go_to_tab(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let pane = &self.panes[self.focused];
        let count = pane.tabs.len();
        if count > 0 {
            let to = (pane.active + if back { count - 1 } else { 1 }) % count;
            self.activate(self.focused, to, window, cx);
        }
    }

    /// Does something with the file shown.
    fn with_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut EditorView, &mut Window, &mut Context<EditorView>),
    ) {
        // One that's under a dialog doesn't take the keys from it.
        let tab = self.active_tab().filter(|tab| tab.picker.is_none());
        if let Some(view) = tab.map(|tab| tab.view.clone()) {
            view.update(cx, |view, cx| act(view, window, cx));
        }
    }

    /// What the app puts in the title bar: its menu, its tabs, and the buttons to open more, as the
    /// other apps have them, and what to do with the file shown. Its empty room is the title bar's,
    /// to move the window by.
    pub fn title_row(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let files = div()
            .id("editor-files")
            // Centered with the tabs, which stand on the title bar's bottom.
            .self_end()
            .mb(rems_from_px(4.))
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .h(rems_from_px(28.))
            .px_2()
            .rounded_md()
            .text_sm()
            .text_color(theme::foreground())
            .hover(|files| files.bg(theme::tab_hover()))
            .when(self.files_menu, |files| files.bg(theme::tab_hover()))
            .capture_any_mouse_down(cx.listener(|this, _, _, _| {
                this.files_menu_open_at_press = this.files_menu;
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                this.files_menu = !std::mem::take(&mut this.files_menu_open_at_press);
                cx.notify();
            }))
            .child(
                svg()
                    .path("icons/folder.svg")
                    .size(rems_from_px(14.))
                    .text_color(theme::foreground()),
            )
            .child("Files")
            .when(self.files_menu, |files| files.child(self.render_files_menu(window, cx)));
        let review_label = match keys_of(&ToggleReview, window) {
            Some(keys) => format!("Review Changes ({keys})"),
            None => "Review Changes".to_owned(),
        };
        // The panes side by side have their tabs side by side, as far across as they are; those of
        // one that's below are over it.
        let split = self.panes.len() > 1 && !self.state.stacked;
        let mut strips = vec![(0, if split { self.share } else { 1. })];
        if split {
            strips.push((1, 1. - self.share));
        }
        let strips = strips.into_iter().map(|(pane, share)| {
            div()
                .h_full()
                .min_w_0()
                .flex_basis(relative(share))
                .flex_shrink(1.)
                .when(pane > 0, |strip| strip.border_l_1().border_color(theme::border()))
                .child(self.render_strip(pane, window, cx))
        });
        let strips: Vec<_> = strips.collect();
        let is_file = self.active_tab().is_some();
        let reviewing = self.active_view().is_some_and(|view| view.read(cx).review.is_some());
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .gap_1()
            .px_2()
            .child(files)
            .child(div().flex().flex_1().min_w_0().h_full().children(strips))
            // The tree has it too, when a folder's open.
            .when(is_file && self.tree.is_none(), |row| {
                row.child(
                    button("editor-review", "icons/file-diff.svg")
                        .self_end()
                        .mb(rems_from_px(4.))
                        .tooltip(tooltip(review_label))
                        .when(reviewing, |review| review.bg(theme::tab_hover()))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.with_view(window, cx, |view, window, cx| view.toggle_review(window, cx))
                        })),
                )
            })
            .into_any_element()
    }

    fn render_files_menu(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let document = self.active_document(cx);
        let document = document.as_ref().map(|document| document.read(cx));
        let is_file = document.is_some();
        let has_path = document.is_some_and(|document| document.path.is_some());
        let unsaved = document.is_some_and(Document::is_dirty);
        let item = |icon: &'static str, label: &'static str, keys: Option<&dyn Action>, enabled: bool| {
            let keys = keys.and_then(|action| keys_of(action, window));
            div()
                .id(label)
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .h(rems_from_px(30.))
                .rounded_md()
                .text_sm()
                .text_color(theme::foreground())
                .when(!enabled, |item| item.opacity(0.4))
                .when(enabled, |item| item.hover(|item| item.bg(theme::tab_hover())))
                .child(
                    svg()
                        .path(icon)
                        .flex_none()
                        .size(rems_from_px(15.))
                        .text_color(theme::muted()),
                )
                .child(div().flex_1().child(label))
                .children(keys.map(|keys| div().pl_4().text_xs().text_color(theme::muted()).child(keys)))
        };
        let run = |enabled: bool, act: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                if enabled {
                    this.files_menu = false;
                    act(this, window, cx);
                    cx.notify();
                }
            })
        };
        let line = || div().h(px(1.)).my_1().bg(theme::border());
        let has_folder = self.tree.is_some();
        let new = item("icons/file-plus.svg", "New", Some(&New), true)
            .on_click(run(true, |this, window, cx| this.new_file(&New, window, cx)));
        let open_file = item("icons/file-open.svg", "Open File…", Some(&OpenFile), true)
            .on_click(run(true, |this, window, cx| this.open_file(&OpenFile, window, cx)));
        let open_folder = item("icons/folder-open.svg", "Open Folder…", Some(&OpenFolder), true)
            .on_click(run(true, |this, window, cx| this.open_folder(&OpenFolder, window, cx)));
        let save = item("icons/save.svg", "Save", Some(&Save), unsaved)
            .on_click(run(unsaved, |this, window, cx| this.save(&Save, window, cx)));
        let save_as = item("icons/save-as.svg", "Save As…", Some(&SaveAs), is_file)
            .on_click(run(is_file, |this, window, cx| this.save_as(&SaveAs, window, cx)));
        let loaded = document.is_some_and(Document::is_loaded);
        let download = item("icons/download.svg", "Download…", None, loaded)
            .on_click(run(loaded, |this, _, cx| this.download(cx)));
        let reload = item("icons/refresh.svg", "Reload", Some(&Reload), has_path)
            .on_click(run(has_path, |this, window, cx| this.reload(&Reload, window, cx)));
        let close = item("icons/folder-x.svg", "Close Project", None, has_folder)
            .on_click(run(has_folder, |this, _, cx| this.close_folder(cx)));
        deferred(
            anchored().child(
                div()
                    .id("editor-files-menu")
                    .occlude()
                    .mt(rems_from_px(30.))
                    .min_w(rems_from_px(230.))
                    .p_1()
                    .bg(theme::titlebar())
                    .border_1()
                    .border_color(theme::border())
                    .rounded_lg()
                    .shadow_lg()
                    .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.files_menu = false;
                        cx.notify();
                    }))
                    .child(new)
                    .child(open_file)
                    .child(open_folder)
                    .child(line())
                    .child(save)
                    .child(save_as)
                    .child(download)
                    .child(reload)
                    .child(line())
                    .child(close),
            ),
        )
    }

    fn render_machine_menu(&self, pane: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let items = self.machines.iter().enumerate().map(|(index, machine)| {
            div()
                .id(("editor-machine", index))
                .px_3()
                .py_1p5()
                .rounded_md()
                .text_sm()
                .text_color(theme::foreground())
                .hover(|item| item.bg(theme::tab_hover()))
                .child(machine.label().to_owned())
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.pick_machine(index, pane, window, cx);
                }))
        });
        deferred(
            anchored().child(
                div()
                    .id("editor-machine-menu")
                    .occlude()
                    .mt(rems_from_px(30.))
                    .min_w(rems_from_px(200.))
                    .p_1()
                    .bg(theme::titlebar())
                    .border_1()
                    .border_color(theme::border())
                    .rounded_lg()
                    .shadow_lg()
                    .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.machine_menu = None;
                        cx.notify();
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

    fn render_tab(&self, pane: usize, at: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tab = &self.panes[pane].tabs[at];
        let id = tab.id;
        let document = tab.view.read(cx).document.read(cx);
        let active = at == self.panes[pane].active;
        let (label, unsaved) = (document.name(), document.is_dirty());
        let place = match &document.path {
            Some(path) => format!("{} on {}", path, document.machine.label()),
            None => format!("A new file, for {}", document.machine.label()),
        };
        let dragged = Dragged {
            what: DraggedItem::Tab(id),
            label: label.clone(),
        };
        // Of two panes, the one that has the keys.
        let focused = pane == self.focused || self.panes.len() == 1;
        let order: Vec<usize> = self.panes[pane].tabs.iter().map(|tab| tab.id).collect();
        div()
            .id(("editor-tab", id))
            .group("editor-tab")
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .h(rems_from_px(36.))
            .w(TAB_WIDTH)
            .flex_shrink(1.)
            .min_w(LEAST_TAB_WIDTH)
            .pl_3()
            .pr_1()
            .rounded_t_md()
            .text_sm()
            .when(active, |tab| {
                tab.bg(theme::tab_active())
                    .text_color(if focused { theme::foreground() } else { theme::muted() })
            })
            // Other tabs stop short of the line under them.
            .when(!active, |tab| {
                tab.mb(px(1.))
                    .text_color(theme::muted())
                    .hover(|tab| tab.bg(theme::tab_hover()))
            })
            // The window isn't dragged by it.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if event.click_count() > 1 {
                    this.panes[pane].tabs[at].preview = false;
                }
                this.activate(pane, at, window, cx);
            }))
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| this.close(id, window, cx)),
            )
            .on_drag(dragged, |dragged, _, _, cx| {
                cx.new(|_| DragLabel(dragged.label.clone()))
            })
            // A line on the side the dragged tab would go.
            .drag_over::<Dragged>(move |style, dragged, _, _| {
                let from = match dragged.what {
                    DraggedItem::Tab(id) => order.iter().position(|tab| *tab == id),
                    DraggedItem::File(..) => None,
                };
                match from {
                    Some(from) if from > at => style.border_l_2().border_color(theme::foreground()),
                    Some(from) if from < at => style.border_r_2().border_color(theme::foreground()),
                    _ => style,
                }
            })
            .on_drop(cx.listener(move |this, dragged: &Dragged, window, cx| {
                this.drop = None;
                this.drop_on(dragged, pane, window, cx);
                if let DraggedItem::Tab(id) = dragged.what {
                    this.reorder(id, pane, at, window, cx);
                }
            }))
            .tooltip(tooltip(place))
            .children(unsaved.then(|| div().flex_none().size(rems_from_px(7.)).rounded_full().bg(amber())))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    // Dimmer too, as not every system's font has an italic.
                    .when(tab.preview, |label| label.italic().opacity(0.7))
                    .child(label),
            )
            .child(
                button(("editor-close-tab", id), "icons/close.svg")
                    .tooltip(tooltip("Close Tab"))
                    .invisible()
                    .group_hover("editor-tab", |button| button.visible())
                    .when(active, |button| button.visible())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // Not a click on the tab too.
                        cx.stop_propagation();
                        this.close(id, window, cx);
                    })),
            )
    }

    /// Moves a tab within its pane, to where another is.
    fn reorder(&mut self, id: usize, pane: usize, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, from)) = self.place_of(id).filter(|(at, _)| *at == pane) else {
            return;
        };
        let tabs = &mut self.panes[pane].tabs;
        let to = to.min(tabs.len() - 1);
        let tab = tabs.remove(from);
        tabs.insert(to, tab);
        self.activate(pane, to, window, cx);
    }

    /// A pane's tabs, and the buttons to open more there. Tabs shrink to make room, and past that
    /// they scroll, with a button at each end.
    fn render_strip(&mut self, pane: usize, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let tabs: Vec<_> = (0..self.panes[pane].tabs.len())
            .map(|at| self.render_tab(pane, at, cx).into_any_element())
            .collect();
        let count = tabs.len();
        let strip = &mut self.panes[pane];
        let width = strip.strip_width.get();
        // By the room there is without those buttons, or they'd come and go by turns.
        let room = width - to_pixels(AFTER_TABS, window);
        let scrolls = width > px(0.) && to_pixels(LEAST_TAB_WIDTH, window) * count as f32 > room;
        if let Some(tab) = strip.tabs.get(strip.active) {
            let shown = Some((tab.id, count, width));
            if strip.in_view != shown {
                strip.in_view = shown;
                strip.tabs_scroll.scroll_to_item(strip.active);
            }
        }
        let scroll = strip.tabs_scroll.clone();
        let strip_width = strip.strip_width.clone();
        let with_tabs = |button: gpui::Stateful<gpui::Div>| button.self_end().mb(rems_from_px(4.));
        let scroll_button = |id: &'static str, icon: &'static str, label: &'static str, by: f32| {
            let (offset, most) = (-scroll.offset().x, scroll.max_offset().x);
            let more = if by < 0. { offset > px(0.) } else { offset < most };
            let scroll = scroll.clone();
            let by = to_pixels(LEAST_TAB_WIDTH, window) * by;
            with_tabs(button((id, pane), icon))
                .flex_none()
                .tooltip(tooltip(label))
                .when(!more, |button| button.opacity(0.3))
                .on_click(cx.listener(move |_, _, _, cx| {
                    let to = (-scroll.offset().x + by).min(scroll.max_offset().x).max(px(0.));
                    scroll.set_offset(gpui::point(-to, px(0.)));
                    cx.notify();
                }))
        };
        let before = scrolls.then(|| scroll_button("editor-tabs-back", "icons/chevron-left.svg", "Tabs Before", -2.));
        let after = scrolls.then(|| scroll_button("editor-tabs-on", "icons/chevron-right.svg", "Tabs After", 2.));
        let menu = self.machine_menu == Some(pane);
        div()
            .id(("editor-strip", pane))
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .size_full()
            .min_w_0()
            .drag_over::<Dragged>(|strip, _, _, _| strip.bg(modified().opacity(0.18)))
            .on_drop(cx.listener(move |this, dragged: &Dragged, window, cx| {
                this.drop = None;
                this.drop_on(dragged, pane, window, cx);
            }))
            .child(
                canvas(
                    move |bounds, window, _| {
                        if strip_width.replace(bounds.size.width) != bounds.size.width {
                            window.request_animation_frame();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .children(before)
            .child(
                div()
                    .id(("editor-tabs", pane))
                    .flex()
                    .flex_row()
                    .flex_shrink(1.)
                    .h_full()
                    .items_end()
                    .min_w_0()
                    .overflow_x_scroll()
                    .track_scroll(&scroll)
                    .children(tabs),
            )
            .children(after)
            .child(
                with_tabs(button(("editor-new-tab", pane), "icons/plus.svg"))
                    .flex_none()
                    .ml_1()
                    .tooltip(tooltip("New Tab"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // On the machine that the pane's tab is.
                        let tabs = &this.panes[pane];
                        let realm = tabs.tabs.get(tabs.active).map(|tab| {
                            let document = tab.view.read(cx).document.read(cx);
                            document.machine.realm.clone()
                        });
                        let machine = realm.and_then(|realm| this.machine_at(&realm));
                        this.add_blank(pane, machine.unwrap_or(this.machine), cx);
                        this.focus(window, cx);
                    })),
            )
            .child(
                with_tabs(button(("editor-machines", pane), "icons/chevron-down.svg"))
                    .flex_none()
                    // The menu says as much, once it's open.
                    .when(!menu, |button| button.tooltip(tooltip("New Tab On…")))
                    .capture_any_mouse_down(cx.listener(move |this, _, _, _| {
                        this.machine_menu_open_at_press = this.machine_menu == Some(pane);
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let was_open = std::mem::take(&mut this.machine_menu_open_at_press);
                        this.machine_menu = (!was_open).then_some(pane);
                        if !was_open {
                            this.reload_machines(cx);
                        }
                        cx.notify();
                    }))
                    .when(menu, |button| button.child(self.render_machine_menu(pane, cx))),
            )
            .into_any_element()
    }

    fn render_pane(&mut self, index: usize, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let strip = (index > 0 && self.state.stacked).then(|| self.render_strip(index, window, cx));
        let pane = &self.panes[index];
        let picker = pane.tabs.get(pane.active).and_then(|tab| tab.picker.clone());
        let body = match pane.tabs.get(pane.active) {
            Some(tab) => tab.view.clone().into_any_element(),
            None => self.render_empty(cx),
        };
        let over = self.drop.filter(|(pane, _)| *pane == index && cx.has_active_drag());
        let highlight = over.map(|(_, edge)| {
            let half = relative(0.5);
            div()
                .absolute()
                .bg(modified().opacity(0.18))
                .border_2()
                .border_color(modified().opacity(0.6))
                .map(|shade| match edge {
                    None => shade.inset_0(),
                    Some(Edge::Left) => shade.left_0().top_0().h_full().w(half),
                    Some(Edge::Right) => shade.right_0().top_0().h_full().w(half),
                    Some(Edge::Top) => shade.top_0().left_0().w_full().h(half),
                    Some(Edge::Bottom) => shade.bottom_0().left_0().w_full().h(half),
                })
        });
        let strip = strip.map(|strip| {
            div()
                .relative()
                .flex_none()
                .h(rems_from_px(40.))
                .bg(theme::titlebar())
                // The line under it, that the active tab goes over, as in the title bar.
                .child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .w_full()
                        .h(px(1.))
                        .bg(theme::border()),
                )
                .child(strip)
        });
        div()
            .id(("editor-pane", index))
            .flex()
            .flex_col()
            .size_full()
            .capture_any_mouse_down(cx.listener(move |this, _, _, cx| {
                if this.focused != index && index < this.panes.len() {
                    this.focused = index;
                    this.save_state(cx);
                    cx.notify();
                }
            }))
            .children(strip)
            .child(
                div()
                    .id(("editor-pane-body", index))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .on_drag_move(cx.listener(move |this, event: &DragMoveEvent<Dragged>, _, cx| {
                        let at = event.event.position;
                        let over = event.bounds.contains(&at).then(|| {
                            let splits = this.panes.len() == 1;
                            (index, Edge::near(at, event.bounds, EDGE).filter(|_| splits))
                        });
                        let was_here = this.drop.is_some_and(|(pane, _)| pane == index);
                        if this.drop != over && (over.is_some() || was_here) {
                            this.drop = over;
                            cx.notify();
                        }
                    }))
                    .on_drop(cx.listener(move |this, dragged: &Dragged, window, cx| {
                        this.drop_on(dragged, index, window, cx);
                    }))
                    .child(body)
                    .children(picker)
                    .children(highlight),
            )
            .into_any_element()
    }

    /// What's shown without a file: how to open one, or why the machines can't be listed.
    fn render_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(error) = &self.error {
            return message(error.clone());
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .text_sm()
            .text_color(theme::muted())
            .children(
                self.current_machine()
                    .map(|machine| format!("Open a file or a folder on {}", machine.label())),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        text_button("empty-open-file", "Open File", true)
                            .on_click(cx.listener(|this, _, window, cx| this.open_file(&OpenFile, window, cx))),
                    )
                    .child(
                        text_button("empty-open-folder", "Open Folder", true)
                            .on_click(cx.listener(|this, _, window, cx| this.open_folder(&OpenFolder, window, cx))),
                    )
                    .child(
                        text_button("empty-new", "New File", false)
                            .on_click(cx.listener(|this, _, window, cx| this.new_file(&New, window, cx))),
                    ),
            )
            .into_any_element()
    }

    /// Where the file shown is, how its saving goes, and where the caret is in it.
    fn render_status(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let view = self.active_view()?;
        let view = view.read(cx);
        let document = view.document.read(cx);
        let state = if document.saving {
            "Saving…"
        } else if document.is_dirty() {
            "Not saved"
        } else {
            ""
        };
        let position = (document.is_loaded() && view.review.is_none()).then(|| {
            let (line, column) = view.position(cx);
            format!("Line {line}, column {column}")
        });
        let place = match &document.path {
            Some(path) => format!("{} · {path}", document.machine.label()),
            None => document.machine.label().to_owned(),
        };
        let row = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_4()
            .h(rems_from_px(26.))
            .px_3()
            .border_t_1()
            .border_color(theme::border())
            .text_xs()
            .text_color(theme::muted())
            .child(div().flex_1().min_w_0().truncate().child(place))
            .child(state)
            .children(position);
        Some(row)
    }

    /// A line that's dragged to make more room on one side of it.
    fn render_divider(&self, divider: Divider, stacked: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let dragged = self.divider == Some(divider);
        div()
            .id(if divider == Divider::Tree {
                "tree-divider"
            } else {
                "pane-divider"
            })
            .flex_none()
            .map(|edge| match stacked {
                true => edge.w_full().h(px(5.)).cursor(CursorStyle::ResizeUpDown),
                false => edge.h_full().w(px(5.)).cursor(CursorStyle::ResizeLeftRight),
            })
            .bg(if dragged {
                theme::accent()
            } else {
                theme::sidebar_edge()
            })
            .hover(|edge| edge.bg(theme::accent()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.divider = Some(divider);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
    }

    fn drag_divider(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(divider) = self.divider else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            return self.drop_divider(cx);
        }
        match divider {
            Divider::Tree => {
                let width = (event.position.x - self.body.get().left()) / to_pixels(rems_from_px(1.), window);
                self.state.tree_width = Some(width.clamp(TREE_WIDTHS.0, TREE_WIDTHS.1));
            }
            Divider::Panes => {
                let (bounds, at) = (self.panes_bounds.get(), event.position);
                let share = if self.state.stacked {
                    (at.y - bounds.top()) / bounds.size.height
                } else {
                    (at.x - bounds.left()) / bounds.size.width
                };
                self.share = share.clamp(LEAST_SHARE, 1. - LEAST_SHARE);
            }
        }
        cx.notify();
    }

    fn drop_divider(&mut self, cx: &mut Context<Self>) {
        if self.divider.take().is_some() {
            self.save_state(cx);
            cx.notify();
        }
    }

    fn render_panes(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let stacked = self.state.stacked;
        let panes: Vec<_> = (0..self.panes.len())
            .map(|index| self.render_pane(index, window, cx))
            .collect();
        let split = panes.len() > 1;
        let mut shown = Vec::new();
        for (index, pane) in panes.into_iter().enumerate() {
            if index > 0 {
                shown.push(self.render_divider(Divider::Panes, stacked, cx).into_any_element());
            }
            let share = match index {
                _ if !split => 1.,
                0 => self.share,
                _ => 1. - self.share,
            };
            let sized = div()
                .flex_shrink(1.)
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .map(|slot| match stacked {
                    true => slot.w_full().h(relative(share)),
                    false => slot.h_full().w(relative(share)),
                });
            shown.push(sized.child(pane).into_any_element());
        }
        div()
            .relative()
            .flex()
            .when(stacked, |panes| panes.flex_col())
            .flex_1()
            .min_w_0()
            .h_full()
            .child(measure(self.panes_bounds.clone()))
            .children(shown)
    }
}

/// Saves a document as the file at path, asking first if there's one there already.
fn save_as(
    document: Entity<Document>,
    machine: Machine,
    path: String,
    is_there: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let save = move |replace: bool, cx: &mut App| {
        document.update(cx, |document, cx| document.save_as(machine, path, replace, cx));
    };
    if !is_there {
        return save(false, cx);
    }
    confirm_close(
        "Replace the file?",
        "There's a file by that name in the folder already. Saving replaces what's in it.",
        "Replace",
        window,
        cx,
        move |_, cx| save(true, cx),
    );
}

/// The keys an action is bound to in the app, as a menu shows them.
fn keys_of(action: &dyn Action, window: &Window) -> Option<String> {
    let context = KeyContext::parse("EditorApp").expect("valid editor app context");
    let binding = window.highest_precedence_binding_for_action_in_context(action, context)?;
    let keys: Vec<_> = binding.keystrokes().iter().map(shortcut_label).collect();
    Some(keys.join(" "))
}

/// Says where the element it's in was drawn.
fn measure(bounds: Rc<Cell<Bounds<Pixels>>>) -> impl IntoElement {
    canvas(move |drawn, _, _| bounds.set(drawn), |_, _, _, _| {})
        .absolute()
        .size_full()
}

impl Render for EditorApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = self.state.tree_width.unwrap_or(TREE_WIDTH);
        let reviewing = self.active_view().and_then(|view| {
            let view = view.read(cx);
            view.document.read(cx).path.as_ref()?;
            Some(view.review.is_some())
        });
        if let Some(tree) = &self.tree {
            tree.update(cx, |tree, _| tree.reviewing = reviewing);
        }
        let tree = self
            .tree
            .clone()
            .map(|tree| div().flex_none().w(rems_from_px(width)).h_full().child(tree));
        let divider = tree.is_some().then(|| self.render_divider(Divider::Tree, false, cx));
        div()
            .id("editor-app")
            .key_context("EditorApp")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::new_file))
            .on_action(cx.listener(Self::open_file))
            .on_action(cx.listener(Self::open_folder))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_as))
            .on_action(cx.listener(Self::reload))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.go_to_tab(false, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| this.go_to_tab(true, window, cx)))
            .on_action(cx.listener(|this, _: &Find, window, cx| {
                this.with_view(window, cx, |view, window, cx| view.open_find(false, window, cx))
            }))
            .on_action(cx.listener(|this, _: &Replace, window, cx| {
                this.with_view(window, cx, |view, window, cx| view.open_find(true, window, cx))
            }))
            .on_action(cx.listener(|this, _: &FindNext, window, cx| {
                this.with_view(window, cx, |view, _, cx| view.find_next(false, cx))
            }))
            .on_action(cx.listener(|this, _: &FindPrevious, window, cx| {
                this.with_view(window, cx, |view, _, cx| view.find_next(true, cx))
            }))
            .on_action(cx.listener(|this, _: &SplitRight, window, cx| this.split(false, window, cx)))
            .on_action(cx.listener(|this, _: &SplitDown, window, cx| this.split(true, window, cx)))
            .on_action(cx.listener(|this, _: &ToggleReview, window, cx| {
                this.with_view(window, cx, |view, window, cx| view.toggle_review(window, cx))
            }))
            .on_mouse_move(cx.listener(Self::drag_divider))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.drop_divider(cx)))
            // No background of its own: the window's is rounded at its corners, and this would
            // square them.
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(measure(self.body.clone()))
                    .children(tree)
                    .children(divider)
                    .child(self.render_panes(window, cx)),
            )
            .children(self.render_status(cx))
    }
}

#[cfg(test)]
mod tests {
    use gpui::{point, size};

    use super::*;

    #[test]
    fn dropping_by_an_edge_splits_there() {
        let bounds = Bounds::new(point(px(100.), px(100.)), size(px(1000.), px(500.)));
        let near = |x: f32, y: f32| Edge::near(point(px(x), px(y)), bounds, EDGE);
        assert_eq!(near(110., 350.), Some(Edge::Left));
        assert_eq!(near(1050., 350.), Some(Edge::Right));
        assert_eq!(near(600., 110.), Some(Edge::Top));
        assert_eq!(near(600., 590.), Some(Edge::Bottom));
        assert_eq!(near(600., 350.), None);
    }
}
