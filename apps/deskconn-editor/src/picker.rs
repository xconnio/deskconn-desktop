//! Picking a file or a folder on a machine, by going through its folders, or where to save one:
//! for this machine or another, where a system's own picker can't go. It's the web app's: a click
//! picks an entry out and a double click goes into it, and the path can be typed.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use deskconn_daemon::{self as daemon, Machine};
use deskconn_files::source::{Entry, check_name, join, name_of, parent_of};
use deskconn_ui::field::Field;
use deskconn_ui::scrollbar::{ScrollbarDrag, scrollbar};
use deskconn_ui::theme;
use deskconn_ui::widgets::{button, tooltip};
use deskconn_ui::zoom::rems_from_px;
use gpui::{
    AnyElement, App, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton,
    ScrollHandle, ScrollStrategy, Task, UniformListScrollHandle, Window, div, prelude::*, svg, uniform_list,
};

use crate::document::flat;
use crate::parts::{FieldScroll, message, text_button, text_field};
use crate::source::{self, Folder};

/// How much further in each folder's entries are.
const INDENT: f32 = 18.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    OpenFile,
    OpenFolder,
    SaveAs,
}

pub enum PickerEvent {
    /// A path, and whether there's a file there already.
    Picked(String, bool),
    Dismissed,
}

/// What a folder opened in its place has.
enum Children {
    Loading,
    Listed(Vec<Entry>),
    Failed,
}

/// A line of the list.
#[derive(Clone)]
enum Row {
    Entry { entry: Entry, depth: usize },
    Note { text: &'static str, depth: usize },
}

pub struct Picker {
    dir: PathBuf,
    pub machine: Machine,
    pub purpose: Purpose,
    /// The folder shown: the last that could be listed.
    folder: Option<Rc<Folder>>,
    loading: bool,
    /// Why what was last asked for couldn't be shown, or picked.
    error: Option<String>,
    /// The folders opened in their place, and what they have.
    opened: HashSet<String>,
    children: HashMap<String, Children>,
    rows: Rc<Vec<Row>>,
    selected: Option<Entry>,
    /// The path as it's typed, while it is, in place of the folders it goes by.
    path: Option<Field>,
    /// The name to save by.
    name: Field,
    focus: FocusHandle,
    path_focus: FocusHandle,
    name_focus: FocusHandle,
    path_scroll: FieldScroll,
    /// The folders the path goes by, scrolled to the last.
    crumbs_scroll: ScrollHandle,
    name_scroll: FieldScroll,
    scroll: UniformListScrollHandle,
    scroll_drag: ScrollbarDrag,
    /// Listing the latest folder asked for: another's is dropped with this.
    task: Option<Task<()>>,
}

impl EventEmitter<PickerEvent> for Picker {}

impl Picker {
    /// A picker on machine, from the folder start, or the home folder when it's empty or isn't
    /// there. name is what a file to be saved starts out as.
    pub fn new(
        dir: PathBuf,
        machine: Machine,
        purpose: Purpose,
        start: String,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field = Field::new(name);
        field.select_all();
        let mut picker = Self {
            dir,
            machine,
            purpose,
            folder: None,
            loading: false,
            error: None,
            opened: HashSet::new(),
            children: HashMap::new(),
            rows: Rc::default(),
            selected: None,
            path: None,
            name: field,
            focus: cx.focus_handle(),
            path_focus: cx.focus_handle(),
            name_focus: cx.focus_handle(),
            path_scroll: FieldScroll::default(),
            crumbs_scroll: ScrollHandle::new(),
            name_scroll: FieldScroll::default(),
            scroll: UniformListScrollHandle::new(),
            scroll_drag: ScrollbarDrag::default(),
            task: None,
        };
        picker.focus_handle(cx).focus(window, cx);
        // Leaving the field leaves the path as it was.
        cx.on_blur(&picker.path_focus, window, |this, _, cx| {
            this.path = None;
            cx.notify();
        })
        .detach();
        picker.go(start, true, cx);
        picker
    }

    /// Goes to a folder, or the home folder for an empty path.
    fn go(&mut self, path: String, home_if_missing: bool, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        self.selected = None;
        let (dir, machine, asked) = (self.dir.clone(), self.machine.clone(), path.clone());
        let listed = daemon::runtime().spawn(async move { source::list(&dir, &machine, &asked).await });
        self.task = Some(cx.spawn(async move |this, cx| {
            let listed = flat(listed.await);
            this.update(cx, |this, cx| {
                this.loading = false;
                match listed {
                    Ok(folder) => {
                        this.folder = Some(Rc::new(folder));
                        if let Some(folder) = &this.folder {
                            let last = crumbs(&folder.path, &folder.home).len() - 1;
                            this.crumbs_scroll.scroll_to_item(last);
                        }
                        this.opened.clear();
                        this.children.clear();
                        this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                        this.lay_out(cx);
                    }
                    Err(_) if home_if_missing && !path.is_empty() => this.go(String::new(), false, cx),
                    Err(err) => this.error = Some(err.to_string()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Goes to a path that was typed, which may be a file's.
    fn go_to_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(typed) = self.path.take() else { return };
        self.focus.focus(window, cx);
        let path = typed.text.trim().to_owned();
        if !path.is_empty() {
            self.follow(path, cx);
        }
        cx.notify();
    }

    /// Goes to a folder, or picks a file, by a path that may be either's.
    fn follow(&mut self, path: String, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        let (dir, machine) = (self.dir.clone(), self.machine.clone());
        let found = daemon::runtime().spawn(async move { source::find(&dir, &machine, &path).await });
        self.task = Some(cx.spawn(async move |this, cx| {
            let found = flat(found.await);
            this.update(cx, |this, cx| {
                this.loading = false;
                // By the path it's rooted at, however it was typed, for a file to be known as open.
                match found {
                    Ok((path, true)) => this.go(path, false, cx),
                    Ok((path, false)) => match this.purpose {
                        Purpose::OpenFile => cx.emit(PickerEvent::Picked(path, true)),
                        Purpose::OpenFolder => this.error = Some("That's a file, not a folder".to_owned()),
                        Purpose::SaveAs => {
                            this.name = Field::new(name_of(&path));
                            this.go(parent_of(&path).unwrap_or_default(), false, cx);
                        }
                    },
                    Err(err) => this.error = Some(err.to_string()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn up(&mut self, cx: &mut Context<Self>) {
        if let Some(parent) = self.folder.as_ref().and_then(|folder| folder.parent.clone()) {
            self.go(parent, false, cx);
        }
    }

    /// Has the path typed, from what it is.
    fn edit_path(&mut self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        self.path = Some(field);
        self.path_focus.focus(window, cx);
        cx.notify();
    }

    fn edit_this_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut field = Field::new(self.folder.as_ref().map_or("", |folder| &folder.path));
        field.select_all();
        self.edit_path(field, window, cx);
    }

    /// Whether an entry's there only to be seen: a file, when it's a folder that's to be picked.
    fn is_disabled(&self, entry: &Entry) -> bool {
        self.purpose == Purpose::OpenFolder && !entry.is_dir && !entry.is_symlink
    }

    /// Opens a folder in its place, or closes it.
    fn toggle(&mut self, path: String, cx: &mut Context<Self>) {
        if !self.opened.remove(&path) {
            self.opened.insert(path.clone());
            if !matches!(self.children.get(&path), Some(Children::Listed(_))) {
                self.children.insert(path.clone(), Children::Loading);
                let (dir, machine, asked) = (self.dir.clone(), self.machine.clone(), path.clone());
                let listed = daemon::runtime().spawn(async move { source::list(&dir, &machine, &asked).await });
                cx.spawn(async move |this, cx| {
                    let listed = flat(listed.await);
                    this.update(cx, |this, cx| {
                        let children = listed.map_or(Children::Failed, |folder| Children::Listed(folder.entries));
                        this.children.insert(path, children);
                        this.lay_out(cx);
                    })
                    .ok();
                })
                .detach();
            }
        }
        self.lay_out(cx);
    }

    fn lay_out(&mut self, cx: &mut Context<Self>) {
        let mut rows = Vec::new();
        if let Some(folder) = &self.folder {
            self.add_rows(&folder.entries, 0, &mut rows);
        }
        self.rows = Rc::new(rows);
        cx.notify();
    }

    fn add_rows(&self, entries: &[Entry], depth: usize, rows: &mut Vec<Row>) {
        // Hidden ones aren't shown: a path that's typed goes to them.
        for entry in entries.iter().filter(|entry| !entry.name.starts_with('.')) {
            rows.push(Row::Entry {
                entry: entry.clone(),
                depth,
            });
            if !self.opened.contains(&entry.path) {
                continue;
            }
            let depth = depth + 1;
            let shown = rows.len();
            match self.children.get(&entry.path) {
                Some(Children::Listed(entries)) => self.add_rows(entries, depth, rows),
                Some(Children::Failed) => rows.push(Row::Note {
                    text: "It can't be listed",
                    depth,
                }),
                Some(Children::Loading) | None => rows.push(Row::Note {
                    text: "Listing…",
                    depth,
                }),
            }
            if rows.len() == shown {
                rows.push(Row::Note {
                    text: "Empty folder",
                    depth,
                });
            }
        }
    }

    fn select(&mut self, entry: &Entry, cx: &mut Context<Self>) {
        if self.is_disabled(entry) {
            return;
        }
        if self.purpose == Purpose::SaveAs && !entry.is_dir {
            self.name = Field::new(&entry.name);
        }
        self.selected = Some(entry.clone());
        self.error = None;
        cx.notify();
    }

    /// Goes into a folder, or picks a file.
    fn enter(&mut self, entry: &Entry, cx: &mut Context<Self>) {
        if entry.is_dir {
            self.go(entry.path.clone(), false, cx);
        } else if entry.is_symlink {
            self.follow(entry.path.clone(), cx);
        } else if self.purpose == Purpose::OpenFile {
            cx.emit(PickerEvent::Picked(entry.path.clone(), true));
        }
    }

    /// Whether there's something to pick: not from a folder that's being left.
    fn is_ready(&self) -> bool {
        if self.loading {
            return false;
        }
        match self.purpose {
            Purpose::OpenFile => self.selected.as_ref().is_some_and(|entry| !entry.is_dir),
            Purpose::OpenFolder => self.folder.is_some(),
            Purpose::SaveAs => self.folder.is_some() && !self.name.text.trim().is_empty(),
        }
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone().filter(|_| self.is_ready()) else {
            return;
        };
        match (self.purpose, self.selected.clone()) {
            (Purpose::OpenFile, Some(entry)) => self.enter(&entry, cx),
            (Purpose::OpenFile, None) => {}
            // The folder that's picked out, or else the one shown.
            (Purpose::OpenFolder, Some(entry)) if entry.is_dir => {
                cx.emit(PickerEvent::Picked(entry.path, true));
            }
            (Purpose::OpenFolder, Some(entry)) => self.enter(&entry, cx),
            (Purpose::OpenFolder, None) => cx.emit(PickerEvent::Picked(folder.path.clone(), true)),
            (Purpose::SaveAs, _) => {
                let name = self.name.text.trim();
                if let Err(err) = check_name(&folder.path, name) {
                    self.error = Some(err.to_string());
                    return cx.notify();
                }
                match folder.entries.iter().find(|entry| entry.name == name) {
                    Some(entry) if entry.is_dir => self.go(entry.path.clone(), false, cx),
                    there => cx.emit(PickerEvent::Picked(join(&folder.path, name), there.is_some())),
                }
            }
        }
    }

    /// Picks out the next entry that fits, from the one after where it is; or the other way.
    fn select_next(&mut self, back: bool, fits: impl Fn(&Entry) -> bool, cx: &mut Context<Self>) {
        let rows = self.rows.clone();
        let is_selected = |row: &Row| matches!((row, &self.selected), (Row::Entry { entry, .. }, Some(selected)) if entry.path == selected.path);
        let at = rows.iter().position(is_selected);
        let fitting = |&at: &usize| match &rows[at] {
            Row::Entry { entry, .. } => !self.is_disabled(entry) && fits(entry),
            Row::Note { .. } => false,
        };
        let next = match at {
            Some(at) if back => (0..at).rev().find(fitting),
            Some(at) => (at + 1..rows.len()).find(fitting),
            None => (0..rows.len()).find(fitting),
        };
        if let Some((at, Row::Entry { entry, .. })) = next.map(|at| (at, &rows[at])) {
            self.select(entry, cx);
            self.scroll.scroll_to_item(at, ScrollStrategy::Nearest);
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = event.keystroke.modifiers;
        let command = if cfg!(target_os = "macos") {
            m.platform
        } else {
            m.control
        };
        let key = event.keystroke.key.as_str();
        let handled = match key {
            "escape" if self.path.is_some() => {
                self.path = None;
                self.focus.focus(window, cx);
                true
            }
            "escape" => {
                cx.emit(PickerEvent::Dismissed);
                true
            }
            "enter" if self.path.is_some() => {
                self.go_to_typed(window, cx);
                true
            }
            "enter" if command => {
                self.pick(cx);
                true
            }
            "l" if command => {
                self.edit_this_path(window, cx);
                true
            }
            _ => match &mut self.path {
                Some(path) => path.key_down(event, cx),
                None if self.name_focus.is_focused(window) => self.name_key_down(event, window, cx),
                None => self.list_key_down(event, window, cx),
            },
        };
        if handled {
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn name_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match event.keystroke.key.as_str() {
            "enter" => self.pick(cx),
            "tab" => self.focus.focus(window, cx),
            _ => {
                self.error = None;
                return self.name.key_down(event, cx);
            }
        }
        true
    }

    fn list_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let m = event.keystroke.modifiers;
        let selected = self.selected.clone();
        let expands = self.purpose != Purpose::SaveAs;
        match (event.keystroke.key.as_str(), selected) {
            ("up", _) if m.alt => self.up(cx),
            ("backspace", _) => self.up(cx),
            ("up", _) => self.select_next(true, |_| true, cx),
            ("down", _) => self.select_next(false, |_| true, cx),
            ("right", Some(entry)) if expands && entry.is_dir && !self.opened.contains(&entry.path) => {
                self.toggle(entry.path, cx);
            }
            ("left", Some(entry)) if self.opened.contains(&entry.path) => self.toggle(entry.path, cx),
            ("enter", Some(entry)) if entry.is_dir || self.purpose != Purpose::SaveAs => self.enter(&entry, cx),
            ("enter", _) => self.pick(cx),
            ("tab", _) if self.purpose == Purpose::SaveAs => self.name_focus.focus(window, cx),
            _ => {
                let typed = event.keystroke.key_char.as_deref();
                match typed.filter(|_| !m.control && !m.platform) {
                    // The start of a path.
                    Some(typed @ ("/" | "~")) => self.edit_path(Field::new(typed), window, cx),
                    // The start of a name.
                    Some(typed) if !typed.trim().is_empty() => {
                        let start = typed.to_lowercase();
                        let fits = |entry: &Entry| entry.name.to_lowercase().starts_with(&start);
                        let before = self.selected.as_ref().map(|entry| entry.path.clone());
                        self.select_next(false, fits, cx);
                        // Around from the first again.
                        if before.is_some() && self.selected.as_ref().map(|entry| entry.path.clone()) == before {
                            self.selected = None;
                            self.select_next(false, fits, cx);
                        }
                    }
                    _ => return false,
                }
            }
        }
        true
    }

    /// The folders the path goes by, each to go to; or the path, as it's typed.
    fn render_path(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(path) = &self.path {
            return text_field(
                "picker-path",
                (path, &self.path_focus, &self.path_scroll),
                "A path, such as ~/projects",
                |this: &mut Self| this.path.as_mut(),
                window,
                cx,
            )
            .flex_1()
            .min_w_0()
            .into_any_element();
        }
        let crumbs = self
            .folder
            .as_ref()
            .map(|folder| crumbs(&folder.path, &folder.home))
            .unwrap_or_default();
        let last = crumbs.len().saturating_sub(1);
        let mut parts = Vec::new();
        for (at, (label, path)) in crumbs.into_iter().enumerate() {
            let (is_home, is_root) = (at == 0 && label == HOME, path == "/");
            let crumb = div()
                .id(("picker-crumb", at))
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .px_2()
                .h(rems_from_px(24.))
                .rounded_md()
                .text_color(if at == last {
                    theme::foreground()
                } else {
                    theme::muted()
                })
                .when(at == last, |crumb| crumb.bg(theme::accent().opacity(0.25)))
                .when(at != last, |crumb| {
                    crumb
                        .cursor_pointer()
                        .hover(|crumb| crumb.bg(theme::foreground().opacity(0.08)))
                })
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    // The folder shown is the path to change.
                    if at == last || event.click_count() > 1 {
                        this.edit_this_path(window, cx);
                    } else {
                        this.go(path.clone(), false, cx);
                    }
                    cx.stop_propagation();
                }))
                .children(is_home.then(|| {
                    svg()
                        .path("icons/house-fill.svg")
                        .size(rems_from_px(12.))
                        .text_color(theme::foreground())
                }))
                .child(label);
            // The root is a slash itself.
            let slash =
                (at != last && !is_root).then(|| div().flex_none().text_color(theme::muted().opacity(0.5)).child("/"));
            parts.push(div().flex().flex_none().items_center().child(crumb).children(slash));
        }
        div()
            .id("picker-crumbs")
            .flex()
            .flex_1()
            .min_w_0()
            .h(rems_from_px(28.))
            .items_center()
            .gap_0p5()
            .overflow_x_scroll()
            .track_scroll(&self.crumbs_scroll)
            .whitespace_nowrap()
            .rounded_md()
            .border_1()
            .border_color(gpui::transparent_black())
            .hover(|crumbs| crumbs.border_color(theme::border()))
            .cursor_text()
            .tooltip(tooltip("Click to type a path"))
            .on_click(cx.listener(|this, _, window, cx| this.edit_this_path(window, cx)))
            .children(parts)
            .into_any_element()
    }

    fn render_row(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let line = |depth: usize| {
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .h(rems_from_px(30.))
                .pl(rems_from_px(8. + INDENT * depth as f32))
                .pr_2()
                .rounded_md()
                .text_sm()
        };
        let (entry, depth) = match &self.rows[at] {
            Row::Note { text, depth } => {
                return line(*depth)
                    .text_color(theme::muted())
                    .child(div().pl(rems_from_px(26.)).child(*text))
                    .into_any_element();
            }
            Row::Entry { entry, depth } => (entry.clone(), *depth),
        };
        let (disabled, is_dir) = (self.is_disabled(&entry), entry.is_dir);
        let selected = self.selected.as_ref().is_some_and(|other| other.path == entry.path);
        let icon = if is_dir {
            "icons/folder-fill.svg"
        } else {
            "icons/file.svg"
        };
        let chevron = if self.opened.contains(&entry.path) {
            "icons/chevron-down.svg"
        } else {
            "icons/chevron-right.svg"
        };
        let (name, path) = (entry.name.clone(), entry.path.clone());
        line(depth)
            .id(("picker-entry", at))
            .text_color(theme::foreground())
            .when(disabled, |row| row.opacity(0.35))
            .when(selected, |row| row.bg(theme::accent().opacity(0.25)))
            .when(!selected && !disabled, |row| {
                row.cursor_pointer()
                    .hover(|row| row.bg(theme::foreground().opacity(0.06)))
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if this.is_disabled(&entry) {
                    return;
                }
                this.focus.focus(window, cx);
                match event.click_count() {
                    1 => this.select(&entry, cx),
                    2 => this.enter(&entry, cx),
                    _ => {}
                }
            }))
            // Files are as far in as the folders around them. Saving is into the folder shown,
            // not one opened in it.
            .when(self.purpose != Purpose::SaveAs, |row| {
                let slot = div()
                    .id(("picker-chevron", at))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(rems_from_px(18.))
                    .rounded_sm();
                row.child(match is_dir {
                    false => slot,
                    true => slot
                        .hover(|chevron| chevron.bg(theme::foreground().opacity(0.12)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle(path.clone(), cx);
                        }))
                        .child(svg().path(chevron).size(rems_from_px(12.)).text_color(theme::muted())),
                })
            })
            .child(
                svg()
                    .path(icon)
                    .flex_none()
                    .size(rems_from_px(15.))
                    .text_color(theme::muted()),
            )
            .child(div().flex_1().min_w_0().truncate().child(name))
            .into_any_element()
    }
}

/// What the home folder is called.
const HOME: &str = "Home";

/// The folders a path goes by, from the home folder if it's in there, or else from the root.
fn crumbs(path: &str, home: &str) -> Vec<(String, String)> {
    let home = home.trim_end_matches('/');
    let inside = path.strip_prefix(home).filter(|_| !home.is_empty());
    let (first, mut at, rest) = match inside {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => (HOME, home.to_owned(), rest),
        _ => ("/", String::new(), path),
    };
    let root = if at.is_empty() { "/".to_owned() } else { at.clone() };
    let mut crumbs = vec![(first.to_owned(), root)];
    for part in rest.split('/').filter(|part| !part.is_empty()) {
        at = format!("{at}/{part}");
        crumbs.push((part.to_owned(), at.clone()));
    }
    crumbs
}

impl Focusable for Picker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        match self.purpose {
            Purpose::SaveAs => self.name_focus.clone(),
            _ => self.focus.clone(),
        }
    }
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let at_top = self.folder.as_ref().is_none_or(|folder| folder.parent.is_none());
        let (title, action) = match self.purpose {
            Purpose::OpenFile => ("Open File", "Open"),
            Purpose::OpenFolder => ("Open Folder", "Select Folder"),
            Purpose::SaveAs => ("Save As", "Save"),
        };
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .pl_4()
            .pr_2()
            .py_2()
            .border_b_1()
            .border_color(theme::border())
            .text_color(theme::foreground())
            .child(div().font_weight(gpui::FontWeight::BOLD).child(title))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(theme::muted())
                    .child(format!("on {}", self.machine.label())),
            )
            .child(
                button("picker-close", "icons/close.svg")
                    .tooltip(tooltip("Close"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PickerEvent::Dismissed))),
            );
        let path_bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(theme::border())
            .text_sm()
            .child(
                button("picker-up", "icons/arrow-up.svg")
                    .border_1()
                    .border_color(theme::border())
                    .tooltip(tooltip("Up a Folder"))
                    .when(at_top, |up| up.opacity(0.4))
                    .on_click(cx.listener(|this, _, _, cx| this.up(cx))),
            )
            .child(self.render_path(window, cx))
            .when(self.path.is_none(), |bar| {
                let keys = if cfg!(target_os = "macos") { "Cmd+L" } else { "Ctrl+L" };
                bar.child(
                    button("picker-edit-path", "icons/pencil.svg")
                        .tooltip(tooltip(format!("Type a Path ({keys})")))
                        .on_click(cx.listener(|this, _, window, cx| this.edit_this_path(window, cx))),
                )
            });
        let body = if self.loading {
            message("Listing…")
        } else if let Some(error) = &self.error {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .text_sm()
                .text_center()
                .text_color(theme::error())
                .child(error.clone())
                .into_any_element()
        } else if self.rows.is_empty() {
            message("Empty folder")
        } else {
            div()
                .relative()
                .size_full()
                .child(
                    uniform_list(
                        "picker-entries",
                        self.rows.len(),
                        cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                            range.map(|at| this.render_row(at, cx)).collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.scroll)
                    .size_full()
                    .p_1p5(),
                )
                .child(scrollbar(self.scroll.0.borrow().base_handle.clone(), &self.scroll_drag))
                .into_any_element()
        };
        let name = (self.purpose == Purpose::SaveAs).then(|| {
            let field = text_field(
                "picker-name",
                (&self.name, &self.name_focus, &self.name_scroll),
                "File name",
                |this: &mut Self| Some(&mut this.name),
                window,
                cx,
            );
            div()
                .flex_none()
                .px_4()
                .py_2()
                .border_t_1()
                .border_color(theme::border())
                .child(field)
        });
        let footer = div()
            .flex()
            .flex_none()
            .justify_end()
            .gap_2()
            .px_4()
            .py_2()
            .border_t_1()
            .border_color(theme::border())
            .child(
                text_button("picker-cancel", "Cancel", false)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PickerEvent::Dismissed))),
            )
            .child(
                text_button("picker-pick", action, true)
                    .when(!self.is_ready(), |pick| pick.opacity(0.4))
                    .on_click(cx.listener(|this, _, _, cx| this.pick(cx))),
            );
        // Over the app, on a shade that closes it when it's clicked.
        div()
            .id("picker")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .bg(gpui::hsla(0., 0., 0., 0.5))
            .occlude()
            .on_click(cx.listener(|_, _, _, cx| cx.emit(PickerEvent::Dismissed)))
            .child(
                div()
                    .id("picker-panel")
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(Self::key_down))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_col()
                    .w(rems_from_px(560.))
                    .max_w_full()
                    .h(rems_from_px(500.))
                    .max_h_full()
                    .bg(theme::titlebar())
                    .border_1()
                    .border_color(theme::border())
                    .rounded_xl()
                    .shadow_lg()
                    .overflow_hidden()
                    .child(header)
                    .child(path_bar)
                    .child(div().flex_1().min_h_0().child(body))
                    .children(name)
                    .child(footer),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_goes_by_its_folders_from_home() {
        let labels = |path, home| {
            let crumbs = crumbs(path, home);
            crumbs
                .into_iter()
                .map(|(label, path)| format!("{label}={path}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(labels("/home/a", "/home/a"), ["Home=/home/a"]);
        assert_eq!(
            labels("/home/a/b/c", "/home/a"),
            ["Home=/home/a", "b=/home/a/b", "c=/home/a/b/c"]
        );
        // Another's home isn't in this one.
        assert_eq!(labels("/home/ab", "/home/a"), ["/=/", "home=/home", "ab=/home/ab"]);
        assert_eq!(labels("/etc", ""), ["/=/", "etc=/etc"]);
        assert_eq!(labels("/", "/root"), ["/=/"]);
    }
}
