//! The files of the folder that's open, as a tree: a folder is listed as it's opened.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use deskconn_daemon::{self as daemon, Machine};
use deskconn_files::source::{Entry, name_of, parent_of};
use deskconn_ui::scrollbar::{ScrollbarDrag, scrollbar};
use deskconn_ui::theme;
use deskconn_ui::widgets::{button, tooltip};
use deskconn_ui::zoom::rems_from_px;
use gpui::{
    AnyElement, App, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton,
    ScrollStrategy, Task, UniformListScrollHandle, Window, div, img, prelude::*, svg, uniform_list,
};

use crate::document::flat;
use crate::parts::{DragLabel, Dragged, DraggedItem, amber, folder, heading, message, modified};
use crate::source::{self, Folder, Status};

/// How much further in each folder's files are.
const INDENT: f32 = 14.;

pub enum TreeEvent {
    /// A file's to be opened: to stay, or only until the next is.
    Open { path: String, keep: bool },
    /// What's changed in the file that's shown is to be, or the file again.
    Review,
}

enum Listing {
    Loading,
    Listed(Folder),
    Failed(String),
}

/// A line of the tree.
#[derive(Clone)]
enum Row {
    Entry {
        entry: Entry,
        depth: usize,
    },
    /// Something said of the folder above it.
    Note {
        text: String,
        depth: usize,
    },
}

/// Adds the lines of a folder, and of those open in it. above is the folders it's in, by the paths
/// they're listed by and those they're at: a link may lead back to one, which would go on forever.
fn add_rows<'a>(
    folders: &'a HashMap<String, Listing>,
    is_open: &impl Fn(&Entry) -> bool,
    folder: &'a str,
    above: &mut Vec<[&'a str; 2]>,
    rows: &mut Vec<Row>,
) {
    let depth = above.len();
    let note = |text: &str| Row::Note {
        text: text.to_owned(),
        depth,
    };
    match folders.get(folder) {
        None => {}
        Some(Listing::Loading) => rows.push(note("Listing…")),
        Some(Listing::Failed(why)) => rows.push(note(why)),
        Some(Listing::Listed(listed)) => {
            let paths = [folder, &listed.path];
            if above.iter().flatten().any(|path| paths.contains(path)) {
                return rows.push(note("It leads back to a folder it's in"));
            }
            if listed.entries.is_empty() {
                rows.push(note("Empty"));
            }
            above.push(paths);
            for entry in &listed.entries {
                rows.push(Row::Entry {
                    entry: entry.clone(),
                    depth,
                });
                if is_open(entry) {
                    add_rows(folders, is_open, &entry.path, above, rows);
                }
            }
            above.pop();
            if listed.more {
                rows.push(note("There are more, that aren't listed"));
            }
        }
    }
}

pub struct FileTree {
    dir: PathBuf,
    pub machine: Machine,
    pub root: String,
    /// The folders that have been listed, by path.
    folders: HashMap<String, Listing>,
    open: HashSet<String>,
    /// Links that lead to folders, as they're found out.
    folder_links: HashSet<String>,
    status: HashMap<String, Status>,
    rows: Rc<Vec<Row>>,
    selected: Option<String>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    scroll_drag: ScrollbarDrag,
    asking: Option<Task<()>>,
    /// Whether what's changed in the file that's open is shown, if there's one it can be of.
    pub reviewing: Option<bool>,
    /// Whether it had the keys as it was last drawn.
    focused: bool,
}

impl EventEmitter<TreeEvent> for FileTree {}

impl FileTree {
    pub fn new(dir: PathBuf, machine: Machine, root: String, cx: &mut Context<Self>) -> Self {
        let mut tree = Self {
            dir,
            machine,
            root: root.clone(),
            folders: HashMap::new(),
            open: HashSet::from([root.clone()]),
            folder_links: HashSet::new(),
            status: HashMap::new(),
            rows: Rc::default(),
            selected: None,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            scroll_drag: ScrollbarDrag::default(),
            asking: None,
            reviewing: None,
            focused: false,
        };
        tree.list(root, cx);
        tree.ask_git(cx);
        tree
    }

    /// Lists the folders that are open again, and what's changed in them.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        // The root's shown even when it's closed, as it can be where a link leads back above it.
        self.folders
            .retain(|path, _| *path == self.root || self.open.contains(path));
        for path in self.folders.keys().cloned().collect::<Vec<_>>() {
            self.list(path, cx);
        }
        self.ask_git(cx);
    }

    /// Has a file that's been saved shown, and how it's changed.
    pub fn saved(&mut self, path: &str, cx: &mut Context<Self>) {
        let folder = parent_of(path).unwrap_or_default();
        if let Some(Listing::Listed(listed)) = self.folders.get(&folder)
            && !listed.entries.iter().any(|entry| entry.path == path)
        {
            self.list(folder, cx);
        }
        self.ask_git(cx);
    }

    fn list(&mut self, path: String, cx: &mut Context<Self>) {
        // What was listed stays until it's listed again.
        self.folders.entry(path.clone()).or_insert(Listing::Loading);
        let (dir, machine, asked) = (self.dir.clone(), self.machine.clone(), path.clone());
        let listed = daemon::runtime().spawn(async move { source::list(&dir, &machine, &asked).await });
        cx.spawn(async move |this, cx| {
            let listing = match flat(listed.await) {
                Ok(folder) => Listing::Listed(folder),
                Err(err) => Listing::Failed(err.to_string()),
            };
            this.update(cx, |this, cx| {
                this.folders.insert(path, listing);
                this.lay_out(cx);
            })
            .ok();
        })
        .detach();
        self.lay_out(cx);
    }

    fn ask_git(&mut self, cx: &mut Context<Self>) {
        let (dir, machine, root) = (self.dir.clone(), self.machine.clone(), self.root.clone());
        let asked = daemon::runtime().spawn(async move { source::status(&dir, &machine, &root).await });
        self.asking = Some(cx.spawn(async move |this, cx| {
            // Without git there, or its app, there's nothing to show.
            let status = flat(asked.await).unwrap_or_default();
            this.update(cx, |this, cx| {
                this.status = status;
                cx.notify();
            })
            .ok();
        }));
    }

    /// How git has an entry: a folder that's all new, or ignored, stands for what's in it.
    fn status_of(&self, path: &str) -> Option<Status> {
        if let Some(status) = self.status.get(path) {
            return Some(*status);
        }
        let mut at = parent_of(path);
        while let Some(folder) = at.filter(|folder| folder.len() >= self.root.len()) {
            if let Some(status @ (Status::New | Status::Ignored)) = self.status.get(&folder) {
                return Some(*status);
            }
            at = parent_of(&folder);
        }
        None
    }

    fn is_folder(&self, entry: &Entry) -> bool {
        entry.is_dir || self.folder_links.contains(&entry.path)
    }

    /// Works out the lines, from the folders that are open.
    fn lay_out(&mut self, cx: &mut Context<Self>) {
        let mut rows = Vec::new();
        let is_open = |entry: &Entry| self.is_folder(entry) && self.open.contains(&entry.path);
        add_rows(&self.folders, &is_open, &self.root, &mut Vec::new(), &mut rows);
        self.rows = Rc::new(rows);
        cx.notify();
    }

    /// Opens a folder, or closes it; or opens a file.
    fn activate(&mut self, entry: &Entry, keep: bool, cx: &mut Context<Self>) {
        self.selected = Some(entry.path.clone());
        let path = entry.path.clone();
        if self.is_folder(entry) {
            self.toggle(path, cx);
        } else if entry.is_symlink {
            self.follow(path, keep, cx);
        } else {
            cx.emit(TreeEvent::Open { path, keep });
        }
        cx.notify();
    }

    fn toggle(&mut self, path: String, cx: &mut Context<Self>) {
        if self.open.remove(&path) {
            self.lay_out(cx);
        } else {
            self.open.insert(path.clone());
            self.list(path, cx);
        }
    }

    /// Opens what a link leads to, which its listing doesn't say.
    fn follow(&mut self, path: String, keep: bool, cx: &mut Context<Self>) {
        let (dir, machine, asked) = (self.dir.clone(), self.machine.clone(), path.clone());
        let asked = daemon::runtime().spawn(async move { source::find(&dir, &machine, &asked).await });
        cx.spawn(async move |this, cx| {
            let is_folder = flat(asked.await).is_ok_and(|(_, is_folder)| is_folder);
            this.update(cx, |this, cx| {
                if !is_folder {
                    // Opening it says why, if it can't be.
                    cx.emit(TreeEvent::Open { path, keep });
                } else if this.folder_links.insert(path.clone()) {
                    this.toggle(path, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn selected_row(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        let is_selected = |row: &Row| matches!(row, Row::Entry { entry, .. } if entry.path == *selected);
        self.rows.iter().position(is_selected)
    }

    /// Selects the next entry that way, if there's one.
    fn select(&mut self, back: bool, cx: &mut Context<Self>) {
        let at = self.selected_row();
        let path = |at: usize| match &self.rows[at] {
            Row::Entry { entry, .. } => Some((at, entry.path.clone())),
            Row::Note { .. } => None,
        };
        let next = match at {
            Some(at) if back => (0..at).rev().find_map(path),
            Some(at) => (at + 1..self.rows.len()).find_map(path),
            None => (0..self.rows.len()).find_map(path),
        };
        if let Some((at, path)) = next {
            self.selected = Some(path);
            self.scroll.scroll_to_item(at, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let m = event.keystroke.modifiers;
        if m.control || m.platform || m.alt {
            return;
        }
        let selected = self.selected_row().and_then(|at| match &self.rows[at] {
            Row::Entry { entry, .. } => Some(entry.clone()),
            Row::Note { .. } => None,
        });
        match (event.keystroke.key.as_str(), selected) {
            ("up", _) => self.select(true, cx),
            ("down", _) => self.select(false, cx),
            ("right", Some(entry)) if self.is_folder(&entry) => {
                if self.open.contains(&entry.path) {
                    self.select(false, cx);
                } else {
                    self.toggle(entry.path, cx);
                }
            }
            ("left", Some(entry)) if self.is_folder(&entry) && self.open.contains(&entry.path) => {
                self.toggle(entry.path, cx);
            }
            ("left", Some(entry)) => {
                if let Some(parent) = parent_of(&entry.path).filter(|parent| *parent != self.root) {
                    self.selected = Some(parent);
                    cx.notify();
                }
            }
            ("space", Some(entry)) => self.activate(&entry, false, cx),
            ("enter", Some(entry)) => self.activate(&entry, true, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_row(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let line = |depth: usize| {
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_1p5()
                .h(rems_from_px(26.))
                .pl(rems_from_px(8. + INDENT * depth as f32))
                .pr_2()
                .text_sm()
                .whitespace_nowrap()
        };
        let (entry, depth) = match &self.rows[at] {
            Row::Note { text, depth } => {
                return line(*depth)
                    .id(("tree-note", at))
                    .text_color(theme::muted())
                    .child(div().pl(rems_from_px(18.)).truncate().child(text.clone()))
                    .tooltip(tooltip(text.clone()))
                    .into_any_element();
            }
            Row::Entry { entry, depth } => (entry.clone(), *depth),
        };
        let is_folder = self.is_folder(&entry);
        let status = self.status_of(&entry.path);
        let color = git_color(status);
        let chevron = if self.open.contains(&entry.path) {
            "icons/chevron-down.svg"
        } else {
            "icons/chevron-right.svg"
        };
        let name = entry.name.clone();
        let entry_name = name.clone();
        let dragged = (!is_folder).then(|| Dragged {
            what: DraggedItem::File(self.machine.clone(), entry.path.clone()),
            label: entry.name.clone().into(),
        });
        line(depth)
            .id(("tree-entry", at))
            .when_some(dragged, |row, dragged| {
                row.on_drag(dragged, |dragged, _, _, cx| {
                    cx.new(|_| DragLabel(dragged.label.clone()))
                })
            })
            .map(|row| match self.selected.as_ref() == Some(&entry.path) {
                // Brighter as the tree has the keys, for it to be clear that they act there.
                true if self.focused => row.bg(folder().opacity(0.22)).border_l_1().border_color(folder()),
                true => row.bg(theme::foreground().opacity(0.1)),
                false => row.hover(|row| row.bg(theme::foreground().opacity(0.06))),
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                match event.click_count() {
                    1 => this.activate(&entry, false, cx),
                    // The first click opened it: this has it stay.
                    2 if !this.is_folder(&entry) => this.activate(&entry, true, cx),
                    _ => {}
                }
            }))
            .child(
                div().flex_none().size(rems_from_px(12.)).children(
                    is_folder.then(|| svg().path(chevron).size(rems_from_px(12.)).text_color(theme::muted())),
                ),
            )
            .child(if is_folder {
                svg()
                    .path("icons/folder-fill.svg")
                    .flex_none()
                    .size(rems_from_px(15.))
                    .text_color(if status.is_some() { color } else { folder() })
                    .into_any_element()
            } else {
                img(crate::icons::icon(&entry_name))
                    .flex_none()
                    .size(rems_from_px(16.))
                    .into_any_element()
            })
            .child(div().flex_1().min_w_0().truncate().text_color(color).child(name))
            .into_any_element()
    }
}

/// The color of a name, by how git has it.
fn git_color(status: Option<Status>) -> gpui::Hsla {
    match status {
        Some(Status::New) => theme::error(),
        Some(Status::Modified) => modified(),
        Some(Status::Ignored) => amber(),
        None => theme::foreground(),
    }
}

impl Focusable for FileTree {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for FileTree {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.focused = self.focus.is_focused(window);
        let color = git_color(self.status_of(&self.root));
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .h(rems_from_px(36.))
            .pl_3()
            .pr_1()
            .child(
                svg()
                    .path("icons/folder-open.svg")
                    .flex_none()
                    .size(rems_from_px(14.))
                    .text_color(folder()),
            )
            .child(
                div()
                    .id("tree-root")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(if color == theme::foreground() { heading() } else { color })
                    .child(name_of(&self.root).to_uppercase())
                    .tooltip(tooltip(self.root.clone())),
            )
            .child(
                button("tree-review", "icons/file-diff.svg")
                    .tooltip(tooltip(match self.reviewing {
                        Some(true) => "Back to Editing",
                        _ => "Review Changes",
                    }))
                    .when(self.reviewing == Some(true), |review| review.bg(theme::tab_hover()))
                    .when(self.reviewing.is_none(), |review| review.opacity(0.4))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.reviewing.is_some() {
                            cx.emit(TreeEvent::Review);
                        }
                    })),
            )
            .child(
                button("tree-refresh", "icons/refresh.svg")
                    .tooltip(tooltip("Refresh"))
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            );
        let list = if self.rows.is_empty() {
            message("Nothing here")
        } else {
            uniform_list(
                "tree-rows",
                self.rows.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    range.map(|at| this.render_row(at, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element()
        };
        let focus = self.focus.clone();
        div()
            .id("file-tree")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| focus.focus(window, cx))
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::sidebar())
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(list)
                    .child(scrollbar(self.scroll.0.borrow().base_handle.clone(), &self.scroll_drag)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_back_to_a_folder_above_arent_followed() {
        let entry = |path: &str| Entry {
            name: name_of(path).to_owned(),
            path: path.to_owned(),
            is_dir: false,
            is_symlink: true,
            hidden: false,
            size: 0,
            mod_time: String::new(),
            item_count: None,
            mode: String::new(),
            kind: "symlink".to_owned(),
        };
        let listed = |path: &str, entries: &[&str]| {
            Listing::Listed(Folder {
                path: path.to_owned(),
                parent: None,
                home: String::new(),
                entries: entries.iter().map(|path| entry(path)).collect(),
                more: false,
            })
        };
        // self and again both lead to /r, and up, in /r/sub, does too.
        let top = ["/r/again", "/r/self", "/r/sub"];
        let folders = HashMap::from([
            ("/r".to_owned(), listed("/r", &top)),
            ("/r/self".to_owned(), listed("/r", &top)),
            ("/r/again".to_owned(), listed("/r", &top)),
            ("/r/sub".to_owned(), listed("/r/sub", &["/r/sub/up", "/r/sub/other"])),
            ("/r/sub/up".to_owned(), listed("/r", &top)),
            ("/r/sub/other".to_owned(), listed("/elsewhere", &[])),
        ]);
        let mut rows = Vec::new();
        add_rows(&folders, &|_| true, "/r", &mut Vec::new(), &mut rows);
        let shown = rows.iter().map(|row| match row {
            Row::Entry { entry, depth } => (*depth, entry.path.as_str()),
            Row::Note { text, depth } => (*depth, text.as_str()),
        });
        let back = "It leads back to a folder it's in";
        let expected = [
            (0, "/r/again"),
            (1, back),
            (0, "/r/self"),
            (1, back),
            (0, "/r/sub"),
            (1, "/r/sub/up"),
            (2, back),
            (1, "/r/sub/other"),
            (2, "Empty"),
        ];
        assert_eq!(shown.collect::<Vec<_>>(), expected);
    }
}
