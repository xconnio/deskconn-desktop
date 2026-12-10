//! The review app: a repository's uncommitted changes on a machine, file by file, for a window
//! to show with its title bar.
//!
//! The changes are listed at once, with a new folder as one row to open; each file's changes are
//! read in the background, a few at a time, and first the one shown.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use deskconn_daemon::{self as daemon, Machine};
use deskconn_ui::scrollbar::{ScrollbarDrag, horizontal_scrollbar, scrollbar};
use deskconn_ui::theme;
use deskconn_ui::widgets::{button, tooltip};
use deskconn_ui::zoom::{rems_from_px, to_pixels};
use futures::{StreamExt, stream};
use gpui::Rems;
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, Entity, FocusHandle, Focusable, Hsla, KeyDownEvent,
    ListHorizontalSizingBehavior, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, ScrollStrategy, SharedString,
    Subscription, Task, TextStyle, UniformListScrollHandle, Window, actions, anchored, canvas, deferred, div,
    prelude::*, px, svg, uniform_list,
};

use crate::diff::Kind;
use crate::field::Field;
use crate::noise::Noise;
use crate::picker::{FolderPicker, PickerEvent};
use crate::selection::{Pos, Selection};
use crate::source::{Content, Entry, Repository, Status};
use crate::state::{Repo, State};

actions!(
    review,
    [
        Refresh,
        NextFile,
        PreviousFile,
        EditPath,
        OpenRepository,
        CopySelection,
        SelectAll,
        ClearSelection
    ]
);

/// The font diffs are shown in: the terminal's, which DeskConn loads.
const CODE_FONT: &str = "JetBrains Mono";
/// A diff line's height, and its text's size.
const LINE_HEIGHT: Rems = rems_from_px(22.);
const CODE_SIZE: Rems = rems_from_px(14.);
/// The list of files' width.
const FILES_WIDTH: Rems = rems_from_px(300.);
/// A row's height.
const ROW_HEIGHT: Rems = rems_from_px(30.);
/// How far each folder's files are indented beyond it.
const INDENT: f32 = 14.;
/// How many files' changes are read at once, and the most read ahead of being shown, for the
/// counts of the lines they change.
const READS_AT_ONCE: usize = 8;
const READ_AHEAD: usize = 400;

/// A new folder's files and folders, as they're listed.
enum Listing {
    Loading,
    Listed(Vec<Entry>),
    Failed(String),
}

/// A repository being reviewed.
struct Opened {
    /// The repository as it was asked for, and as it was opened.
    repo: Repo,
    repository: Arc<Repository>,
    /// What's changed, as `git status` lists it.
    entries: Vec<Entry>,
    /// The new folders opened, and what's in those listed.
    expanded: HashSet<String>,
    listings: HashMap<String, Listing>,
    /// Each file's changes, once they're read, by path; and those being read.
    contents: HashMap<String, Rc<Content>>,
    reading: HashSet<String>,
}

/// Loading the changes, or what came of it.
enum Loaded {
    Nothing,
    Loading,
    Failed(String),
    Opened(Box<Opened>),
}

/// A row of the list of files: a file or a new folder, under the folders it's listed in.
#[derive(Clone)]
struct Row {
    entry: Entry,
    depth: usize,
    /// Why a folder's files couldn't be listed, or that they're being listed, on a row of its own.
    note: Option<SharedString>,
}

pub struct ReviewApp {
    dir: PathBuf,
    machines: Vec<Machine>,
    /// The machine reviewed, by index in `machines`.
    machine: usize,
    /// The repository's path, as typed.
    path: String,
    /// The path while it's edited.
    editing: Option<Field>,
    loaded: Loaded,
    /// Which loading is the latest: what comes of earlier ones is dropped.
    generation: u64,
    /// The rows listed, as the filters leave them, and how many top-level ones they hide.
    rows: Rc<Vec<Row>>,
    hidden_count: usize,
    /// The file shown.
    selected: Option<Entry>,
    /// What's selected of the shown file's diff, and of which file.
    diff_selection: Option<(String, Selection)>,
    /// Whether a press in the diff is being dragged, selecting; where the mouse last was, for a
    /// drag past the top or bottom to go on scrolling; and whether it's scrolling.
    diff_dragging: bool,
    diff_mouse: gpui::Point<Pixels>,
    diff_autoscrolling: bool,
    diff_autoscroll: Task<()>,
    hidden: HashSet<Noise>,
    state: State,
    machine_menu: bool,
    /// The folder picker, while it's open.
    picker: Option<(Entity<FolderPicker>, Subscription)>,
    focus: FocusHandle,
    path_focus: FocusHandle,
    /// Where the path's text starts, and how it's drawn, as last laid out: for a click on it to
    /// find the character it's at.
    path_layout: Rc<RefCell<Option<(Pixels, TextStyle)>>>,
    /// Whether a press in the path is being dragged, selecting.
    path_dragging: bool,
    scroll: UniformListScrollHandle,
    files_scroll: UniformListScrollHandle,
    /// The scrollbars' drags, of the diff (down and sideways) and of the files.
    scroll_drag: ScrollbarDrag,
    scroll_x_drag: ScrollbarDrag,
    files_scroll_drag: ScrollbarDrag,
    /// The reads ahead, stopped when the changes are loaded again.
    reads: Vec<tokio::task::JoinHandle<()>>,
}

impl ReviewApp {
    /// The app's name, as a list of apps shows it.
    pub const NAME: &str = "Review";

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = State::load();
        let focus = cx.focus_handle();
        let mut app = Self {
            dir: PathBuf::new(),
            machines: Vec::new(),
            machine: 0,
            path: String::new(),
            editing: None,
            loaded: Loaded::Nothing,
            generation: 0,
            rows: Rc::default(),
            hidden_count: 0,
            selected: None,
            diff_selection: None,
            diff_dragging: false,
            diff_mouse: gpui::Point::default(),
            diff_autoscrolling: false,
            diff_autoscroll: Task::ready(()),
            hidden: state.hidden.iter().copied().collect(),
            state,
            machine_menu: false,
            picker: None,
            focus,
            path_focus: cx.focus_handle(),
            path_layout: Rc::default(),
            path_dragging: false,
            scroll: UniformListScrollHandle::new(),
            files_scroll: UniformListScrollHandle::new(),
            scroll_drag: ScrollbarDrag::default(),
            scroll_x_drag: ScrollbarDrag::default(),
            files_scroll_drag: ScrollbarDrag::default(),
            reads: Vec::new(),
        };
        match daemon::config_dir().and_then(|dir| Ok((daemon::machines(&dir)?, dir))) {
            Ok((machines, dir)) => {
                app.machines = machines;
                app.dir = dir;
            }
            Err(err) => app.loaded = Loaded::Failed(format!("{err:#}")),
        }
        // The repository reviewed last, again, if its machine is still there.
        let last = app.state.recent.first().cloned();
        match last {
            Some(repo) if app.machines.iter().any(|m| m.realm == repo.realm) => app.open(repo, window, cx),
            // At first, a repository to pick, if there's a machine to pick one on.
            _ if !app.machines.is_empty() && !matches!(app.loaded, Loaded::Failed(_)) => {
                app.open_picker(&OpenRepository, window, cx)
            }
            _ => app.edit_path(&EditPath, window, cx),
        }
        cx.on_release(|this, _| this.stop_reads()).detach();
        app
    }

    /// Gives the app the keys: the path while there's nothing to review, else the files.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((picker, _)) = &self.picker {
            picker.focus_handle(cx).focus(window, cx);
        } else if self.editing.is_some() && !matches!(self.loaded, Loaded::Opened(_)) {
            self.path_focus.focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    /// Closes the menu, as something else takes the keys.
    pub fn close_popups(&mut self, cx: &mut Context<Self>) {
        self.machine_menu = false;
        cx.notify();
    }

    /// Opens the folder picker, on the machine reviewed, from the path, or from home.
    fn open_picker(&mut self, _: &OpenRepository, window: &mut Window, cx: &mut Context<Self>) {
        let Some(machine) = self.current_machine().cloned() else {
            return;
        };
        let start = match &self.editing {
            Some(field) => field.text.clone(),
            None => self.path.clone(),
        };
        self.editing = None;
        self.machine_menu = false;
        let dir = self.dir.clone();
        let picker = cx.new(|cx| FolderPicker::new(dir, machine, &start, window, cx));
        let subscription = cx.subscribe_in(&picker, window, |this, picker, event, window, cx| {
            let realm = picker.read(cx).machine().realm.clone();
            this.picker = None;
            match event {
                PickerEvent::Picked(path) => this.open(
                    Repo {
                        realm,
                        path: path.clone(),
                    },
                    window,
                    cx,
                ),
                PickerEvent::Dismissed => this.focus(window, cx),
            }
            cx.notify();
        });
        self.picker = Some((picker, subscription));
        cx.notify();
    }

    fn current_machine(&self) -> Option<&Machine> {
        self.machines.get(self.machine)
    }

    fn opened(&self) -> Option<&Opened> {
        match &self.loaded {
            Loaded::Opened(opened) => Some(opened),
            _ => None,
        }
    }

    fn opened_mut(&mut self) -> Option<&mut Opened> {
        match &mut self.loaded {
            Loaded::Opened(opened) => Some(opened),
            _ => None,
        }
    }

    /// Reviews a repository on its machine.
    fn open(&mut self, repo: Repo, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.machines.iter().position(|m| m.realm == repo.realm) {
            self.machine = index;
        }
        self.path = repo.path;
        self.editing = None;
        self.selected = None;
        self.load(false, window, cx);
    }

    /// Loads the changes again.
    fn refresh(&mut self, _: &Refresh, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_none() && !self.path.is_empty() {
            self.load(true, window, cx);
        }
    }

    fn stop_reads(&mut self) {
        for read in self.reads.drain(..) {
            read.abort();
        }
    }

    /// Loads the changes: from scratch, or, in place, with what's shown kept until they're in,
    /// for the same repository read again.
    fn load(&mut self, in_place: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(machine) = self.current_machine().cloned() else {
            return;
        };
        self.stop_reads();
        self.generation += 1;
        let generation = self.generation;
        self.machine_menu = false;
        // Its offsets would be into the text as it was.
        self.diff_selection = None;
        let repo = Repo {
            realm: machine.realm.clone(),
            path: self.path.clone(),
        };
        let in_place = in_place && self.opened().is_some_and(|opened| opened.repo == repo);
        // What was open stays open, if it's still there.
        let expanded = self.opened().map(|opened| opened.expanded.clone()).unwrap_or_default();
        if !in_place {
            self.loaded = Loaded::Loading;
            self.rebuild();
        }
        self.focus.focus(window, cx);
        let (dir, path) = (self.dir.clone(), self.path.clone());
        let task = daemon::runtime().spawn(async move { Repository::open(&dir, &machine, &path).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match result {
                    Ok(Ok((repository, entries))) => {
                        this.state.reviewed(repo.clone());
                        this.state.save();
                        this.loaded = Loaded::Opened(Box::new(Opened {
                            repo,
                            repository: Arc::new(repository),
                            entries,
                            expanded: HashSet::new(),
                            listings: HashMap::new(),
                            contents: HashMap::new(),
                            reading: HashSet::new(),
                        }));
                        let files: Vec<Entry> = match &this.loaded {
                            Loaded::Opened(opened) => opened.entries.iter().filter(|e| !e.folder).cloned().collect(),
                            _ => Vec::new(),
                        };
                        for folder in expanded {
                            this.expand(folder, cx);
                        }
                        this.rebuild();
                        // The file shown stays, if it's still changed.
                        let shown = this.selected.take();
                        let selected = shown
                            .and_then(|shown| this.rows.iter().find(|row| row.entry == shown))
                            .or_else(|| this.rows.iter().find(|row| !row.entry.folder))
                            .map(|row| row.entry.clone());
                        if let Some(entry) = selected {
                            this.select(entry, cx);
                        }
                        this.read_ahead(files, cx);
                    }
                    Ok(Err(err)) => this.loaded = Loaded::Failed(format!("{err:#}")),
                    Err(err) => this.loaded = Loaded::Failed(err.to_string()),
                }
                this.rebuild();
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Reads files' changes in the background, a few at a time, for the counts of the lines
    /// they change.
    fn read_ahead(&mut self, files: Vec<Entry>, cx: &mut Context<Self>) {
        let generation = self.generation;
        let Some(opened) = self.opened_mut() else { return };
        let files: Vec<Entry> = files
            .into_iter()
            .filter(|file| !opened.contents.contains_key(&file.path) && !opened.reading.contains(&file.path))
            .take(READ_AHEAD)
            .collect();
        if files.is_empty() {
            return;
        }
        opened.reading.extend(files.iter().map(|file| file.path.clone()));
        let repository = opened.repository.clone();
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        // Those done with go, the others are kept to be stopped.
        self.reads.retain(|read| !read.is_finished());
        self.reads.push(daemon::runtime().spawn(async move {
            stream::iter(files)
                .map(|file| {
                    let repository = repository.clone();
                    async move {
                        let content = repository.read(&file).await;
                        (file.path, content)
                    }
                })
                .buffer_unordered(READS_AT_ONCE)
                .for_each(|read| {
                    let _ = sender.send(read);
                    async {}
                })
                .await;
        }));
        cx.spawn(async move |this, cx| {
            while let Some(first) = receiver.recv().await {
                // What's come in since, at once, rather than a redraw for each.
                let mut reads = vec![first];
                while let Ok(read) = receiver.try_recv() {
                    reads.push(read);
                }
                let applied = this.update(cx, |this, cx| {
                    if this.generation == generation {
                        this.apply(reads);
                        cx.notify();
                    }
                });
                if applied.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply(&mut self, reads: Vec<(String, Content)>) {
        if let Some(opened) = self.opened_mut() {
            for (path, content) in reads {
                opened.reading.remove(&path);
                opened.contents.insert(path, Rc::new(content));
            }
        }
    }

    /// Reads a file's changes now, if they aren't read or being read.
    fn read_now(&mut self, entry: &Entry, cx: &mut Context<Self>) {
        let generation = self.generation;
        let Some(opened) = self.opened_mut() else { return };
        if entry.folder || opened.contents.contains_key(&entry.path) || !opened.reading.insert(entry.path.clone()) {
            return;
        }
        let repository = opened.repository.clone();
        let entry = entry.clone();
        let read = entry.clone();
        let task = daemon::runtime().spawn(async move {
            let content = repository.read(&read).await;
            (read.path, content)
        });
        let path = entry.path.clone();
        cx.spawn(async move |this, cx| {
            // A read that went wrong is said to have, rather than left being read.
            let read = task
                .await
                .unwrap_or_else(|err| (path, Content::Unreadable(err.to_string())));
            this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.apply(vec![read]);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Opens a new folder, listing what's in it the first time.
    fn expand(&mut self, folder: String, cx: &mut Context<Self>) {
        let generation = self.generation;
        let Some(opened) = self.opened_mut() else { return };
        opened.expanded.insert(folder.clone());
        if opened.listings.contains_key(&folder) {
            return;
        }
        opened.listings.insert(folder.clone(), Listing::Loading);
        let repository = opened.repository.clone();
        let task = {
            let folder = folder.clone();
            daemon::runtime().spawn(async move { repository.folder(&folder).await })
        };
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                let listing = match result {
                    Ok(Ok(entries)) => Listing::Listed(entries),
                    Ok(Err(err)) => Listing::Failed(format!("{err:#}")),
                    Err(err) => Listing::Failed(err.to_string()),
                };
                let files = match &listing {
                    Listing::Listed(entries) => entries.iter().filter(|e| !e.folder).cloned().collect(),
                    _ => Vec::new(),
                };
                if let Some(opened) = this.opened_mut() {
                    opened.listings.insert(folder, listing);
                }
                this.rebuild();
                this.read_ahead(files, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn toggle_folder(&mut self, folder: String, cx: &mut Context<Self>) {
        let Some(opened) = self.opened_mut() else { return };
        if !opened.expanded.remove(&folder) {
            self.expand(folder, cx);
        }
        self.rebuild();
        cx.notify();
    }

    /// Lists the rows again: what's changed, and in the folders opened, as the filters leave it.
    fn rebuild(&mut self) {
        let mut rows = Vec::new();
        let mut hidden_count = 0;
        if let Some(opened) = self.opened() {
            for entry in &opened.entries {
                if self.is_hidden(entry) {
                    hidden_count += 1;
                } else {
                    self.push_rows(opened, entry, 0, &mut rows);
                }
            }
        }
        self.rows = Rc::new(rows);
        self.hidden_count = hidden_count;
    }

    fn push_rows(&self, opened: &Opened, entry: &Entry, depth: usize, rows: &mut Vec<Row>) {
        rows.push(Row {
            entry: entry.clone(),
            depth,
            note: None,
        });
        if !entry.folder || !opened.expanded.contains(&entry.path) {
            return;
        }
        let note = |text: SharedString| Row {
            entry: entry.clone(),
            depth: depth + 1,
            note: Some(text),
        };
        match opened.listings.get(&entry.path) {
            Some(Listing::Listed(entries)) if entries.is_empty() => rows.push(note("Empty".into())),
            Some(Listing::Listed(entries)) => {
                for entry in entries.iter().filter(|entry| !self.is_hidden(entry)) {
                    self.push_rows(opened, entry, depth + 1, rows);
                }
            }
            Some(Listing::Failed(err)) => rows.push(note(err.clone().into())),
            Some(Listing::Loading) | None => rows.push(note("Listing…".into())),
        }
    }

    fn is_hidden(&self, entry: &Entry) -> bool {
        entry.noise.is_some_and(|noise| self.hidden.contains(&noise))
    }

    fn select(&mut self, entry: Entry, cx: &mut Context<Self>) {
        if entry.folder {
            return;
        }
        self.read_now(&entry, cx);
        if self.selected.as_ref() != Some(&entry) {
            self.selected = Some(entry);
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    /// Shows the next or the previous file in the list.
    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let files: Vec<(usize, &Row)> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| !row.entry.folder && row.note.is_none())
            .collect();
        let at = files
            .iter()
            .position(|(_, row)| Some(&row.entry) == self.selected.as_ref());
        let next = match at {
            Some(at) if forward => files.get(at + 1),
            Some(at) => at.checked_sub(1).and_then(|at| files.get(at)),
            None => files.first(),
        };
        if let Some(&(index, row)) = next {
            let entry = row.entry.clone();
            self.files_scroll.scroll_to_item(index, ScrollStrategy::Nearest);
            self.select(entry, cx);
        }
    }

    fn next_file(&mut self, _: &NextFile, _: &mut Window, cx: &mut Context<Self>) {
        self.step(true, cx);
    }

    fn previous_file(&mut self, _: &PreviousFile, _: &mut Window, cx: &mut Context<Self>) {
        self.step(false, cx);
    }

    /// Hides a kind of noise, or shows it again.
    fn toggle(&mut self, noise: Noise, cx: &mut Context<Self>) {
        if !self.hidden.remove(&noise) {
            self.hidden.insert(noise);
        }
        self.state.hidden = Noise::ALL.into_iter().filter(|n| self.hidden.contains(n)).collect();
        self.state.save();
        self.rebuild();
        // The file shown goes, if it's hidden now.
        let shown = self
            .selected
            .as_ref()
            .is_some_and(|selected| self.rows.iter().any(|row| &row.entry == selected));
        if !shown {
            self.selected = None;
            if let Some(first) = self
                .rows
                .iter()
                .find(|row| !row.entry.folder)
                .map(|row| row.entry.clone())
            {
                self.select(first, cx);
            }
        }
        cx.notify();
    }

    fn edit_path(&mut self, _: &EditPath, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = Some(Field::new(&self.path));
        self.machine_menu = false;
        self.path_focus.focus(window, cx);
        cx.notify();
    }

    /// The character in the path nearest x, by where its text was last laid out.
    fn path_index(&self, x: Pixels, window: &Window) -> Option<usize> {
        let field = self.editing.as_ref()?;
        let (left, style) = self.path_layout.borrow().clone()?;
        let size = style.font_size.to_pixels(window.rem_size());
        let run = style.to_run(field.text.len());
        let line = window
            .text_system()
            .shape_line(field.text.clone().into(), size, &[run], None);
        Some(line.closest_index_for_x(x - left))
    }

    /// A press in the path: it starts editing it, and places the cursor where it is, or, as in
    /// any text field, selects from the cursor with Shift, a name with a double click and the
    /// whole path with a triple click. Dragging from there selects.
    fn path_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.editing.is_none() {
            self.edit_path(&EditPath, window, cx);
        }
        let at = self.path_index(event.position.x, window);
        let Some(field) = self.editing.as_mut() else { return };
        let at = at.unwrap_or(field.text.len());
        self.path_dragging = false;
        match event.click_count {
            1 if event.modifiers.shift => {
                field.move_to(at, true);
                self.path_dragging = true;
            }
            1 => {
                field.place(at);
                self.path_dragging = true;
            }
            2 => field.select_word(at),
            _ => field.select_all(),
        }
        cx.notify();
    }

    /// The diff shown, if it's text.
    fn shown_diff(&self) -> Option<(String, Rc<Content>)> {
        let entry = self.selected.as_ref()?;
        let content = self.opened()?.contents.get(&entry.path)?.clone();
        matches!(content.as_ref(), Content::Text(_)).then(|| (entry.path.clone(), content))
    }

    /// The place in the shown diff nearest position: its line by the rows' height and how far
    /// it's scrolled, and its character by where the code's text is.
    fn diff_position(&self, position: gpui::Point<Pixels>, window: &Window) -> Option<Pos> {
        let (_, content) = self.shown_diff()?;
        let Content::Text(diff) = content.as_ref() else {
            return None;
        };
        let handle = self.scroll.0.borrow().base_handle.clone();
        let (bounds, offset) = (handle.bounds(), handle.offset());
        let row = to_pixels(LINE_HEIGHT, window);
        let y = position.y - bounds.top() - offset.y;
        let line = ((y / row).floor().max(0.) as usize).min(diff.lines.len().checked_sub(1)?);
        // Past the line numbers and the sign.
        let x = position.x - bounds.left() - offset.x - to_pixels(rems_from_px(112.), window);
        let text = &diff.lines[line].text;
        let col = if x <= px(0.) || diff.lines[line].kind == Kind::Skipped {
            0
        } else {
            let run = gpui::TextRun {
                len: text.len(),
                font: gpui::font(CODE_FONT),
                color: theme::foreground(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let size = to_pixels(CODE_SIZE, window);
            window
                .text_system()
                .shape_line(text.clone(), size, &[run], None)
                .closest_index_for_x(x)
        };
        Some(Pos { line, col })
    }

    /// A press in the diff: it places where a drag from it selects, or, as in any text, extends
    /// the selection with Shift, selects a word with a double click and a line with a triple.
    fn diff_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let (Some((path, content)), Some(pos)) = (self.shown_diff(), self.diff_position(event.position, window)) else {
            return;
        };
        let Content::Text(diff) = content.as_ref() else { return };
        let current = self
            .diff_selection
            .as_ref()
            .filter(|(selected, _)| *selected == path)
            .map(|(_, selection)| *selection);
        self.diff_dragging = event.click_count == 1;
        let selection = match event.click_count {
            1 => match current {
                Some(current) if event.modifiers.shift => Selection {
                    anchor: current.anchor,
                    head: pos,
                },
                _ => Selection::at(pos),
            },
            2 => Selection::word(&diff.lines, pos),
            _ => Selection::line(&diff.lines, pos.line),
        };
        self.diff_selection = Some((path, selection));
        cx.notify();
    }

    /// The mouse moved while a press in the diff is dragged, anywhere in the window: the selection
    /// goes to it, and past the top or bottom, the diff scrolls on, for as long as it's there.
    fn drag_diff(&mut self, position: gpui::Point<Pixels>, pressed: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !pressed {
            self.diff_dragging = false;
            cx.notify();
            return;
        }
        self.diff_mouse = position;
        self.select_to_mouse(window, cx);
        if self.diff_autoscrolling || self.scroll_past().is_none() {
            return;
        }
        self.diff_autoscrolling = true;
        self.diff_autoscroll = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
                let going = this.update_in(cx, |this, window, cx| this.autoscroll_diff(window, cx));
                if !matches!(going, Ok(true)) {
                    break;
                }
            }
        });
    }

    /// How far the mouse is past the diff's top, as less than zero, or its bottom.
    fn scroll_past(&self) -> Option<Pixels> {
        let bounds = self.scroll.0.borrow().base_handle.bounds();
        let y = self.diff_mouse.y;
        if y < bounds.top() {
            Some(y - bounds.top())
        } else if y > bounds.bottom() {
            Some(y - bounds.bottom())
        } else {
            None
        }
    }

    /// Scrolls the diff a step toward the mouse while it's dragged past the top or bottom, the
    /// further past the faster; whether to go on.
    fn autoscroll_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let past = self.scroll_past().filter(|_| self.diff_dragging);
        let Some(past) = past else {
            self.diff_autoscrolling = false;
            return false;
        };
        let handle = self.scroll.0.borrow().base_handle.clone();
        let (offset, most) = (handle.offset(), handle.max_offset().y);
        let step = (past / 3.).clamp(px(-60.), px(60.));
        let step = if step.abs() < px(2.) {
            px(2.) * step.signum()
        } else {
            step
        };
        let y = (offset.y - step).clamp(-most, px(0.));
        if y != offset.y {
            handle.set_offset(gpui::point(offset.x, y));
        }
        self.select_to_mouse(window, cx);
        true
    }

    /// The selection's end to where the mouse is.
    fn select_to_mouse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pos = self.diff_position(self.diff_mouse, window);
        if let (Some(pos), Some((_, selection))) = (pos, self.diff_selection.as_mut()) {
            selection.head = pos;
            cx.notify();
        }
    }

    /// Copies what's selected of the diff, as a diff, for pasting where it's to be read.
    fn copy_selection(&mut self, _: &CopySelection, _: &mut Window, cx: &mut Context<Self>) {
        let Some((path, content)) = self.shown_diff() else {
            return;
        };
        let Content::Text(diff) = content.as_ref() else { return };
        let Some((_, selection)) = self.diff_selection.as_ref().filter(|(selected, _)| *selected == path) else {
            return;
        };
        if !selection.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(selection.copied(&diff.lines)));
        }
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        let Some((path, content)) = self.shown_diff() else {
            return;
        };
        let Content::Text(diff) = content.as_ref() else { return };
        self.diff_selection = Some((path, Selection::all(&diff.lines)));
        cx.notify();
    }

    fn clear_selection(&mut self, _: &ClearSelection, _: &mut Window, cx: &mut Context<Self>) {
        if self.diff_selection.take().is_some() {
            cx.notify();
        }
    }

    /// Ends editing the path, loading it if it's to be.
    fn finish_editing(&mut self, load: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.editing.take() else { return };
        if load {
            self.path = field.text.trim().to_owned();
            self.selected = None;
            self.load(false, window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn path_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let m = keystroke.modifiers;
        let mac = cfg!(target_os = "macos");
        // A word at a time: Alt on macOS, Ctrl elsewhere.
        let word = if mac { m.alt } else { m.control };
        // The shortcuts' modifier: Cmd on macOS, Ctrl elsewhere.
        let command = if mac { m.platform } else { m.control };
        let key = keystroke.key.as_str();
        match key {
            "escape" => return self.finish_editing(false, window, cx),
            "enter" => return self.finish_editing(true, window, cx),
            _ => {}
        }
        let Some(field) = self.editing.as_mut() else { return };
        match key {
            "left" if mac && m.platform => field.home(m.shift),
            "right" if mac && m.platform => field.end(m.shift),
            "left" => field.left(word, m.shift),
            "right" => field.right(word, m.shift),
            "home" | "up" => field.home(m.shift),
            "end" | "down" => field.end(m.shift),
            "backspace" => field.delete_back(word || mac && m.platform && field.selection().is_none()),
            "delete" => field.delete_forward(word),
            "a" if command => field.select_all(),
            "c" | "x" if command => {
                if let Some(selected) = field.selected_text() {
                    cx.write_to_clipboard(ClipboardItem::new_string(selected.to_owned()));
                    if key == "x" {
                        field.delete_back(false);
                    }
                }
            }
            "v" if command => paste(field, cx),
            "insert" if m.shift => paste(field, cx),
            _ => {
                let typed = keystroke.key_char.as_deref().filter(|_| !m.control && !m.platform);
                match typed.filter(|typed| !typed.chars().any(char::is_control)) {
                    Some(typed) => field.insert(typed),
                    // Not for the path: let the window's shortcuts have it.
                    None => return,
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The app's row in the title bar: the machine, and the repository's path on it.
    pub fn title_row(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let machine_label: SharedString = self
            .current_machine()
            .map_or("No machines".into(), |m| m.label().to_owned().into());
        let picker = div()
            .id("review-machine")
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .h(rems_from_px(28.))
            .px_2()
            .rounded_md()
            .text_sm()
            .text_color(theme::foreground())
            .hover(|picker| picker.bg(theme::tab_hover()))
            .when(self.machine_menu, |picker| picker.bg(theme::tab_hover()))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                this.machine_menu = !this.machine_menu;
                cx.notify();
            }))
            .child(machine_label)
            .child(
                svg()
                    .path("icons/chevron-down.svg")
                    .size(rems_from_px(14.))
                    .text_color(theme::muted()),
            )
            .when(self.machine_menu, |picker| picker.child(self.render_machine_menu(cx)));

        let editing = self.editing.is_some();
        let field = div()
            .id("review-path")
            .track_focus(&self.path_focus)
            .on_key_down(cx.listener(Self::path_key_down))
            .flex()
            .flex_1()
            .min_w_0()
            .max_w(rems_from_px(560.))
            .items_center()
            .h(rems_from_px(28.))
            .px_2()
            .overflow_hidden()
            .whitespace_nowrap()
            .rounded_md()
            .border_1()
            .border_color(if editing { theme::muted() } else { theme::border() })
            .bg(theme::background())
            .text_sm()
            .cursor_text()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::path_mouse_down))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                if !this.path_dragging || event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                let at = this.path_index(event.position.x, window);
                if let (Some(at), Some(field)) = (at, this.editing.as_mut()) {
                    field.move_to(at, true);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.path_dragging = false),
            )
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                if this.editing.take().is_some() {
                    cx.notify();
                }
            }))
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .children(self.render_path())
                    .child({
                        let layout = self.path_layout.clone();
                        canvas(
                            move |bounds: Bounds<Pixels>, window, _| {
                                *layout.borrow_mut() = Some((bounds.left(), window.text_style()));
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                    }),
            );

        let browse = button("review-browse", "icons/folder.svg")
            .tooltip(tooltip(if cfg!(target_os = "macos") {
                "Open a Repository (⌘O)"
            } else {
                "Open a Repository (Ctrl+O)"
            }))
            .on_click(cx.listener(|this, _, window, cx| this.open_picker(&OpenRepository, window, cx)));
        let refresh = button("review-refresh", "icons/refresh.svg")
            .tooltip(tooltip("Refresh"))
            .on_click(cx.listener(|this, _, window, cx| this.refresh(&Refresh, window, cx)));

        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2()
            .px_2()
            .child(picker)
            .child(field)
            .child(browse)
            .child(refresh)
            .into_any_element()
    }

    /// The path in its field: with the cursor, and what's selected, while it's edited.
    fn render_path(&self) -> Vec<AnyElement> {
        let caret = || {
            div()
                .flex_none()
                .w(px(1.))
                .h(rems_from_px(16.))
                .bg(theme::foreground())
                .into_any_element()
        };
        let text = |text: &str| {
            div()
                .flex_none()
                .text_color(theme::foreground())
                .child(text.to_owned())
                .into_any_element()
        };
        let Some(field) = &self.editing else {
            if self.path.is_empty() {
                return vec![hint()];
            }
            return vec![
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_color(theme::foreground())
                    .child(self.path.clone())
                    .into_any_element(),
            ];
        };
        if field.text.is_empty() {
            return vec![caret(), hint()];
        }
        let mut parts = Vec::new();
        match field.selection() {
            Some((start, end)) => {
                parts.push(text(&field.text[..start]));
                if field.cursor == start {
                    parts.push(caret());
                }
                parts.push(
                    div()
                        .flex_none()
                        .bg(theme::selection())
                        .text_color(theme::foreground())
                        .child(field.text[start..end].to_owned())
                        .into_any_element(),
                );
                if field.cursor == end {
                    parts.push(caret());
                }
                parts.push(text(&field.text[end..]));
            }
            None => {
                parts.push(text(&field.text[..field.cursor]));
                parts.push(caret());
                parts.push(text(&field.text[field.cursor..]));
            }
        }
        parts
    }

    fn render_machine_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let items = self.machines.iter().enumerate().map(|(index, machine)| {
            let selected = index == self.machine;
            div()
                .id(("review-machine-item", index))
                .px_3()
                .py_1p5()
                .rounded_md()
                .text_sm()
                .text_color(theme::foreground())
                .when(selected, |item| item.bg(picked()))
                .when(!selected, |item| item.hover(|item| item.bg(hovered())))
                .child(machine.label().to_owned())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.machine_menu = false;
                    if this.machine != index {
                        // The same path on the other machine, as a repository is often in the
                        // same place on each.
                        this.machine = index;
                        this.editing = None;
                        this.picker = None;
                        if this.path.is_empty() {
                            this.loaded = Loaded::Nothing;
                            this.rebuild();
                            this.edit_path(&EditPath, window, cx);
                        } else {
                            this.load(false, window, cx);
                        }
                    }
                    cx.stop_propagation();
                    cx.notify();
                }))
        });
        deferred(
            anchored().child(
                div()
                    .id("review-machine-menu")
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
                        this.machine_menu = false;
                        cx.notify();
                    }))
                    .children(items),
            ),
        )
    }

    /// What's shown while there are no changes to show: why, and the repositories reviewed.
    fn render_empty(&self, message: Option<(SharedString, Hsla)>, cx: &mut Context<Self>) -> AnyElement {
        let recent: Vec<_> = self
            .state
            .recent
            .iter()
            .enumerate()
            .filter_map(|(index, repo)| {
                let machine = self.machines.iter().find(|m| m.realm == repo.realm)?;
                let label = format!("{}  ·  {}", repo.path, machine.label());
                let repo = repo.clone();
                Some(
                    div()
                        .id(("review-recent", index))
                        .px_3()
                        .py_1p5()
                        .rounded_md()
                        .text_sm()
                        .text_color(theme::foreground())
                        .hover(|item| item.bg(hovered()))
                        .child(label)
                        .on_click(cx.listener(move |this, _, window, cx| this.open(repo.clone(), window, cx))),
                )
            })
            .collect();
        let any_recent = !recent.is_empty();
        let can_pick = !self.machines.is_empty() && !matches!(self.loaded, Loaded::Loading);
        let pick = div()
            .id("review-open")
            .flex()
            .items_center()
            .gap_2()
            .h(rems_from_px(32.))
            .px_3()
            .rounded_md()
            .border_1()
            .border_color(theme::border())
            .bg(picked())
            .hover(|button| button.bg(theme::foreground().opacity(0.16)))
            .text_sm()
            .text_color(theme::foreground())
            .on_click(cx.listener(|this, _, window, cx| this.open_picker(&OpenRepository, window, cx)))
            .child(
                svg()
                    .path("icons/folder.svg")
                    .size(rems_from_px(16.))
                    .text_color(theme::muted()),
            )
            .child("Open a Repository…");
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_4()
            .p_8()
            .children(message.map(|(text, color)| {
                div()
                    .max_w(rems_from_px(560.))
                    .text_sm()
                    .text_center()
                    .text_color(color)
                    .child(text)
            }))
            .when(can_pick, |empty| empty.child(pick))
            .when(any_recent, |empty| {
                empty.child(
                    div()
                        .flex()
                        .flex_col()
                        .w(rems_from_px(420.))
                        .max_w_full()
                        .child(
                            div()
                                .px_3()
                                .pb_1()
                                .text_xs()
                                .text_color(theme::muted())
                                .child("Recent repositories"),
                        )
                        .children(recent),
                )
            })
            .into_any_element()
    }

    fn render_files(&self, opened: &Opened, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        // The lines changed in the files listed, as far as they're read.
        let mut totals = (0, 0);
        let mut unread = false;
        for row in self.rows.iter().filter(|row| !row.entry.folder && row.note.is_none()) {
            match opened.contents.get(&row.entry.path).map(|content| content.counts()) {
                Some(Some((added, removed))) => {
                    totals.0 += added;
                    totals.1 += removed;
                }
                Some(None) => {}
                None => unread = true,
            }
        }
        let count = |noise: Noise| opened.entries.iter().filter(|e| e.noise == Some(noise)).count();
        let chips = Noise::ALL.map(|noise| {
            let hidden = self.hidden.contains(&noise);
            let count = count(noise);
            div()
                .id(SharedString::from(format!("review-noise-{}", noise.label())))
                .flex()
                .items_center()
                .gap_1()
                .h(rems_from_px(24.))
                .px_2()
                .rounded_md()
                .border_1()
                .border_color(theme::border())
                .text_xs()
                .when(!hidden, |chip| chip.bg(picked()).text_color(theme::foreground()))
                .when(hidden, |chip| chip.text_color(theme::muted()).line_through())
                .hover(|chip| chip.bg(hovered()))
                .tooltip(tooltip(if hidden {
                    format!("Show {}", noise.label().to_lowercase())
                } else {
                    format!("Hide {}", noise.label().to_lowercase())
                }))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle(noise, cx)))
                .child(format!("{} {count}", noise.label()))
        });
        let shown = opened.entries.len() - self.hidden_count;
        let folders = opened.entries.iter().filter(|e| e.folder && !self.is_hidden(e)).count();
        let summary = match folders {
            0 => files_label(shown),
            1 => format!("{} · 1 new folder", files_label(shown - 1)),
            n => format!("{} · {n} new folders", files_label(shown - n)),
        };
        let rows = self.rows.clone();
        let list = uniform_list(
            "review-files",
            rows.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|index| this.render_row(index, &rows[index], cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.files_scroll)
        .flex_1()
        .min_h_0()
        .p_1();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(FILES_WIDTH)
            .h_full()
            .border_r_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .text_sm()
                            .text_color(theme::foreground())
                            .child(div().min_w_0().overflow_hidden().text_ellipsis().child(summary))
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .gap_1()
                                    .child(counts(totals.0, totals.1))
                                    .when(unread, |totals| {
                                        totals.child(div().text_xs().text_color(theme::muted()).child("…"))
                                    }),
                            ),
                    )
                    .child(div().flex().flex_wrap().gap_1().children(chips)),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(list)
                    .child(scrollbar(
                        self.files_scroll.0.borrow().base_handle.clone(),
                        &self.files_scroll_drag,
                    )),
            )
            .when(self.hidden_count > 0, |files| {
                files.child(
                    div()
                        .px_3()
                        .py_2()
                        .border_t_1()
                        .border_color(theme::border())
                        .text_xs()
                        .text_color(theme::muted())
                        .child(format!("{} hidden", files_label(self.hidden_count))),
                )
            })
    }

    /// A row of the list: a file, with the lines it changes once they're read, or a new folder,
    /// to open; under the folders it's in.
    fn render_row(&self, index: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let indent = 8. + INDENT * row.depth as f32;
        if let Some(note) = &row.note {
            return div()
                .id(("review-note", index))
                .w_full()
                .flex()
                .items_center()
                .h(ROW_HEIGHT)
                .pl(rems_from_px(indent + 22.))
                .pr_2()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_xs()
                .text_color(theme::muted())
                .child(note.clone())
                .into_any_element();
        }
        let entry = &row.entry;
        let selected = self.selected.as_ref() == Some(entry);
        let expanded = entry.folder
            && self
                .opened()
                .is_some_and(|opened| opened.expanded.contains(&entry.path));
        // A top-level row says which folders it's in; a row in an opened folder is under them.
        let parent = (row.depth == 0).then(|| entry.parent()).flatten();
        let content = self.opened().and_then(|opened| opened.contents.get(&entry.path));
        let trailing = if entry.folder {
            None
        } else {
            Some(match content.map(|content| (content.counts(), content.as_ref())) {
                Some((Some((added, removed)), _)) => counts(added, removed).into_any_element(),
                Some((None, content)) => {
                    let label = match content {
                        Content::Binary => "binary",
                        Content::TooLarge => "large",
                        _ => "unreadable",
                    };
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(label)
                        .into_any_element()
                }
                None => div().into_any_element(),
            })
        };
        let icon = entry.folder.then(|| {
            svg()
                .path(if expanded {
                    "icons/chevron-down.svg"
                } else {
                    "icons/chevron-right.svg"
                })
                .flex_none()
                .size(rems_from_px(14.))
                .text_color(theme::muted())
        });
        let clicked = entry.clone();
        div()
            .id(("review-row", index))
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .h(ROW_HEIGHT)
            .pl(rems_from_px(indent))
            .pr_2()
            .rounded_md()
            .text_sm()
            .when(selected, |row| row.bg(picked()))
            .when(!selected, |row| row.hover(|row| row.bg(hovered())))
            .on_click(cx.listener(move |this, _, _, cx| {
                if clicked.folder {
                    this.toggle_folder(clicked.path.clone(), cx);
                } else {
                    this.select(clicked.clone(), cx);
                }
            }))
            .tooltip(tooltip(format!(
                "{}{} · {}",
                entry.path,
                if entry.folder { "/" } else { "" },
                match &entry.old_path {
                    _ if entry.folder => "New folder".to_owned(),
                    Some(old) => format!("Renamed from {old}"),
                    None => entry.status.label().to_owned(),
                }
            )))
            .child(
                div()
                    .flex_none()
                    .w(rems_from_px(14.))
                    .flex()
                    .justify_center()
                    .text_xs()
                    .font_family(CODE_FONT)
                    .text_color(status_color(entry.status))
                    .map(|slot| match icon {
                        Some(icon) => slot.child(icon),
                        None => slot.child(entry.status.letter()),
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1p5()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme::foreground())
                            .child(if entry.folder {
                                format!("{}/", entry.name())
                            } else {
                                entry.name().to_owned()
                            }),
                    )
                    .children(parent.map(|parent| {
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_color(theme::muted())
                            .child(parent.to_owned())
                    })),
            )
            .children(trailing)
            .into_any_element()
    }

    fn render_change(&self, opened: &Opened, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = &self.selected else {
            let message: SharedString = if !opened.entries.is_empty() {
                "Pick a file to see its changes".into()
            } else {
                format!("No uncommitted changes in {}", opened.repository.root).into()
            };
            return self.render_empty(Some((message, theme::muted())), cx);
        };
        let content = opened.contents.get(&entry.path).cloned();
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .h(rems_from_px(40.))
            .px_4()
            .border_b_1()
            .border_color(theme::border())
            .text_sm()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(CODE_FONT)
                    .text_color(theme::foreground())
                    .child(entry.path.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(status_color(entry.status))
                    .child(entry.status.label()),
            )
            .children(
                content
                    .as_ref()
                    .and_then(|content| content.counts())
                    .map(|(added, removed)| counts(added, removed)),
            );
        let body = match content {
            None => message("Reading the changes…"),
            Some(content) => match content.as_ref() {
                Content::Text(diff) if diff.lines.is_empty() => message("No changes to the text"),
                Content::Text(diff) => {
                    let count = diff.lines.len();
                    let longest = diff.longest;
                    let content = content.clone();
                    let selection = self
                        .diff_selection
                        .as_ref()
                        .filter(|(path, _)| *path == entry.path)
                        .map(|(_, selection)| *selection);
                    uniform_list("review-diff", count, move |range, _, _| {
                        let Content::Text(diff) = content.as_ref() else {
                            return Vec::new();
                        };
                        let start = range.start;
                        diff.lines[range]
                            .iter()
                            .enumerate()
                            .map(|(at, line)| {
                                let at = start + at;
                                let selected = selection.and_then(|selection| {
                                    let (from, to) = selection.on_line(at, line.text.len())?;
                                    // Selected on to the next line, its line break too.
                                    Some((from, to, at < selection.range().1.line, selection.has_sign(at)))
                                });
                                render_line(line, selected)
                            })
                            .collect()
                    })
                    .track_scroll(&self.scroll)
                    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                    .with_width_from_item(Some(longest))
                    .flex_1()
                    .size_full()
                    .font_family(CODE_FONT)
                    .text_size(CODE_SIZE)
                    .into_any_element()
                }
                Content::Binary => message("A binary file: its changes aren't shown"),
                Content::TooLarge => message("Too large to show"),
                Content::Unreadable(err) => message(&format!("Couldn't read it: {err}")),
            },
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .cursor_text()
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::diff_mouse_down))
                    // A drag goes on wherever the mouse goes in the window, past the diff too.
                    .when(self.diff_dragging, |diff| {
                        let view = cx.entity();
                        diff.child(
                            canvas(
                                |_, _, _| {},
                                move |_, _, window, _| {
                                    let moved = view.clone();
                                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                                        if phase == gpui::DispatchPhase::Bubble {
                                            let pressed = event.pressed_button == Some(MouseButton::Left);
                                            moved.update(cx, |this, cx| {
                                                this.drag_diff(event.position, pressed, window, cx)
                                            });
                                        }
                                    });
                                    let released = view.clone();
                                    window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, _, cx| {
                                        if phase == gpui::DispatchPhase::Bubble && event.button == MouseButton::Left {
                                            released.update(cx, |this, cx| {
                                                this.diff_dragging = false;
                                                cx.notify();
                                            });
                                        }
                                    });
                                },
                            )
                            .absolute()
                            .size_0(),
                        )
                    })
                    .child(body)
                    .child(scrollbar(self.scroll.0.borrow().base_handle.clone(), &self.scroll_drag))
                    .child(horizontal_scrollbar(
                        self.scroll.0.borrow().base_handle.clone(),
                        &self.scroll_x_drag,
                    )),
            )
            .into_any_element()
    }
}

/// Pastes the clipboard's first line at the cursor.
fn paste(field: &mut Field, cx: &mut Context<ReviewApp>) {
    if let Some(pasted) = cx.read_from_clipboard().and_then(|item| item.text()) {
        field.insert(pasted.lines().next().unwrap_or_default().trim());
    }
}

/// What the empty path field says it's for.
fn hint() -> AnyElement {
    div()
        .text_color(theme::muted())
        .child("Path to a git repository, as ~/src/project")
        .into_any_element()
}

/// What's picked in a list, and what the mouse is on: the text's color, faintly, so that it
/// shows on any background.
fn picked() -> Hsla {
    theme::foreground().opacity(0.1)
}

fn hovered() -> Hsla {
    theme::foreground().opacity(0.05)
}

/// "1 file", "3 files".
fn files_label(count: usize) -> String {
    if count == 1 {
        "1 file".to_owned()
    } else {
        format!("{count} files")
    }
}

/// Lines added and removed, in green and red.
fn counts(added: usize, removed: usize) -> impl IntoElement {
    let ansi = theme::terminal().ansi;
    div()
        .flex()
        .flex_none()
        .gap_1p5()
        .text_xs()
        .font_family(CODE_FONT)
        .child(div().text_color(color(ansi[10])).child(format!("+{added}")))
        .child(div().text_color(color(ansi[9])).child(format!("−{removed}")))
}

fn status_color(status: Status) -> Hsla {
    let ansi = theme::terminal().ansi;
    match status {
        Status::Added | Status::Untracked => color(ansi[10]),
        Status::Modified | Status::Renamed => color(ansi[11]),
        Status::Deleted => color(ansi[9]),
    }
}

/// Added and removed lines' green and red.
const ADDED: u32 = 0x3fb950;
const REMOVED: u32 = 0xf85149;

fn color(rgb: u32) -> Hsla {
    gpui::rgb(rgb).into()
}

fn message(text: &str) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_sm()
        .text_color(theme::muted())
        .child(text.to_owned())
        .into_any_element()
}

/// A line of a diff: its numbers in the old file and the new, and its text, on green where it's
/// added and red where it's removed; with what's selected of it: from and to in its text,
/// whether its line break is, and whether its sign is.
fn render_line(line: &crate::diff::Line, selected: Option<(usize, usize, bool, bool)>) -> AnyElement {
    // A changed line's colors: its sign's, its gutter's and its own, for added lines green and
    // removed ones red, clear against the dark background as GitHub's are.
    let changed = match line.kind {
        Kind::Added => Some((color(ADDED), color(ADDED).opacity(0.38), color(ADDED).opacity(0.2))),
        Kind::Removed => Some((
            color(REMOVED),
            color(REMOVED).opacity(0.38),
            color(REMOVED).opacity(0.2),
        )),
        _ => None,
    };
    let number_color = if changed.is_some() {
        theme::foreground().opacity(0.75)
    } else {
        theme::muted()
    };
    let number = |n: Option<u32>| {
        div()
            .flex_none()
            .h_full()
            .flex()
            .items_center()
            .justify_end()
            .w(rems_from_px(48.))
            .pr_2()
            .text_color(number_color)
            .children(n.map(|n| n.to_string()))
    };
    if line.kind == Kind::Skipped {
        let count = line.old.unwrap_or_default();
        let label = if count == 1 {
            "⋯ 1 unchanged line".to_owned()
        } else {
            format!("⋯ {count} unchanged lines")
        };
        return div()
            .flex()
            .items_center()
            .w_full()
            .h(LINE_HEIGHT)
            .pl(rems_from_px(112.))
            .bg(if selected.is_some() {
                theme::selection()
            } else {
                theme::titlebar()
            })
            .text_color(theme::muted())
            .child(label)
            .into_any_element();
    }
    let marker = match line.kind {
        Kind::Added => "+",
        Kind::Removed => "−",
        _ => " ",
    };
    div()
        .flex()
        .items_center()
        .w_full()
        .h(LINE_HEIGHT)
        .whitespace_nowrap()
        .when_some(changed, |row, (_, _, background)| row.bg(background))
        .child(
            div()
                .flex()
                .flex_none()
                .h_full()
                .when_some(changed, |gutter, (_, gutter_bg, _)| gutter.bg(gutter_bg))
                .child(number(line.old))
                .child(number(line.new)),
        )
        .child(
            div()
                .flex_none()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .w(rems_from_px(16.))
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(changed.map_or(theme::muted(), |(sign, _, _)| sign))
                // Copied with the line, when it's selected whole, so selected with it.
                .when(selected.is_some_and(|(_, _, _, sign)| sign), |sign| {
                    sign.bg(theme::selection())
                })
                .child(marker),
        )
        .child(div().pr_4().text_color(theme::foreground()).map(|text| match selected {
            None => text.child(line.text.clone()),
            Some((from, to, line_break, _)) => {
                // The line break, as a space's width at the end.
                let (shown, to) = if line_break && to == line.text.len() {
                    (SharedString::from(format!("{} ", line.text)), to + 1)
                } else {
                    (line.text.clone(), to)
                };
                let highlight = gpui::HighlightStyle {
                    background_color: Some(theme::selection()),
                    ..Default::default()
                };
                text.child(gpui::StyledText::new(shown).with_highlights([(from..to, highlight)]))
            }
        }))
        .into_any_element()
}

impl Focusable for ReviewApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ReviewApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.loaded {
            Loaded::Nothing => self.render_empty(
                Some((
                    "Pick a git repository to review its uncommitted changes, or type its path above.".into(),
                    theme::muted(),
                )),
                cx,
            ),
            Loaded::Loading => self.render_empty(Some(("Loading the changes…".into(), theme::muted())), cx),
            Loaded::Failed(err) => self.render_empty(Some((err.clone().into(), theme::error())), cx),
            Loaded::Opened(opened) => div()
                .flex()
                .size_full()
                .child(self.render_files(opened, cx))
                .child(self.render_change(opened, cx))
                .into_any_element(),
        };
        // The picker is beside the app's keys, not in them, so that what's typed in it is its own.
        div()
            .relative()
            .size_full()
            .bg(theme::background())
            .font_family(".SystemUIFont")
            .child(
                div()
                    .id("review")
                    .key_context("ReviewApp")
                    .track_focus(&self.focus)
                    .on_action(cx.listener(Self::refresh))
                    .on_action(cx.listener(Self::next_file))
                    .on_action(cx.listener(Self::previous_file))
                    .on_action(cx.listener(Self::edit_path))
                    .on_action(cx.listener(Self::open_picker))
                    .on_action(cx.listener(Self::copy_selection))
                    .on_action(cx.listener(Self::select_all))
                    .on_action(cx.listener(Self::clear_selection))
                    .size_full()
                    .child(body),
            )
            .children(self.picker.as_ref().map(|(picker, _)| picker.clone()))
    }
}
