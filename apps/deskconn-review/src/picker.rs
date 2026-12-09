//! Picking a repository's folder on a machine, by going through its folders, as a file manager
//! does: for this machine or another, where a system's own picker can't go.

use std::path::PathBuf;
use std::rc::Rc;

use deskconn_daemon::{self as daemon, Machine};
use deskconn_ui::scrollbar::{ScrollbarDrag, scrollbar};
use deskconn_ui::theme;
use deskconn_ui::widgets::{button, tooltip};
use deskconn_ui::zoom::rems_from_px;
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton, ScrollStrategy, SharedString, Task,
    UniformListScrollHandle, Window, div, prelude::*, svg, uniform_list,
};

use crate::source::{self, Folder};

/// What comes of picking: a folder, or none.
pub enum PickerEvent {
    Picked(String),
    Dismissed,
}

enum Listing {
    Loading,
    Listed(Rc<Folder>),
    Failed(String),
}

pub struct FolderPicker {
    dir: PathBuf,
    machine: Machine,
    /// The folder shown, as it was asked for until it's listed, and then as the machine has it.
    path: String,
    listing: Listing,
    /// What's typed to narrow the folders shown, and the ones it leaves, by index.
    filter: String,
    shown: Rc<Vec<usize>>,
    /// The folder picked out among those shown, with the arrow keys.
    selected: Option<usize>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    scroll_drag: ScrollbarDrag,
    /// Which listing is the latest: what comes of earlier ones is dropped.
    generation: u64,
    task: Option<Task<()>>,
}

impl EventEmitter<PickerEvent> for FolderPicker {}

impl FolderPicker {
    /// A picker on machine, from start: a folder, or a path in one, or the home folder when it's
    /// empty or not there.
    pub fn new(dir: PathBuf, machine: Machine, start: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut picker = Self {
            dir,
            machine,
            path: String::new(),
            listing: Listing::Loading,
            filter: String::new(),
            shown: Rc::default(),
            selected: None,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            scroll_drag: ScrollbarDrag::default(),
            generation: 0,
            task: None,
        };
        picker.focus.focus(window, cx);
        let start = start.trim();
        picker.go(if start.is_empty() { "~" } else { start }.to_owned(), true, cx);
        picker
    }

    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    /// Lists the folder at path; from home instead, if it's where the picker starts and isn't
    /// there.
    fn go(&mut self, path: String, home_if_missing: bool, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.path = path.clone();
        self.listing = Listing::Loading;
        self.filter.clear();
        self.refilter();
        let (dir, machine) = (self.dir.clone(), self.machine.clone());
        let listed = daemon::runtime().spawn(async move { source::browse(&dir, &machine, &path).await });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = listed.await.map_err(anyhow::Error::from).and_then(|result| result);
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match result {
                    Ok(folder) => {
                        this.path = folder.path.clone();
                        this.listing = Listing::Listed(Rc::new(folder));
                    }
                    Err(_) if home_if_missing && this.path != "~" => return this.go("~".to_owned(), false, cx),
                    Err(err) => this.listing = Listing::Failed(format!("{err:#}")),
                }
                this.refilter();
                this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn folder(&self) -> Option<&Rc<Folder>> {
        match &self.listing {
            Listing::Listed(folder) => Some(folder),
            _ => None,
        }
    }

    /// The folders the filter leaves: those with it in their names, those starting with it
    /// first.
    fn refilter(&mut self) {
        let filter = self.filter.to_lowercase();
        let mut shown: Vec<(bool, usize)> = self
            .folder()
            .map(|folder| {
                folder
                    .folders
                    .iter()
                    .enumerate()
                    .filter_map(|(index, sub)| {
                        let name = sub.name.to_lowercase();
                        name.contains(&filter).then(|| (!name.starts_with(&filter), index))
                    })
                    .collect()
            })
            .unwrap_or_default();
        shown.sort();
        self.shown = Rc::new(shown.into_iter().map(|(_, index)| index).collect());
        self.selected = (!self.filter.is_empty() && !self.shown.is_empty()).then_some(0);
    }

    fn up(&mut self, cx: &mut Context<Self>) {
        if let Some(parent) = source::parent_of(&self.path) {
            self.go(parent, false, cx);
        }
    }

    fn enter(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(path) = self
            .folder()
            .and_then(|folder| folder.folders.get(index))
            .map(|sub| sub.path.clone())
        else {
            return;
        };
        self.go(path, false, cx);
    }

    fn pick(&mut self, cx: &mut Context<Self>) {
        if self.folder().is_some() {
            cx.emit(PickerEvent::Picked(self.path.clone()));
        }
    }

    fn select(&mut self, by: isize) {
        if self.shown.is_empty() {
            return;
        }
        let last = self.shown.len() - 1;
        let next = match self.selected {
            None if by > 0 => 0,
            None => last,
            Some(at) => at.saturating_add_signed(by).min(last),
        };
        self.selected = Some(next);
        self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let m = keystroke.modifiers;
        let command = if cfg!(target_os = "macos") {
            m.platform
        } else {
            m.control
        };
        match keystroke.key.as_str() {
            "escape" if !self.filter.is_empty() => {
                self.filter.clear();
                self.refilter();
            }
            "escape" => cx.emit(PickerEvent::Dismissed),
            "enter" if command => self.pick(cx),
            "enter" => match self.selected.and_then(|at| self.shown.get(at)).copied() {
                Some(index) => self.enter(index, cx),
                None => self.pick(cx),
            },
            "up" if m.alt || command => self.up(cx),
            "up" => self.select(-1),
            "down" => self.select(1),
            "backspace" if self.filter.is_empty() => self.up(cx),
            "backspace" => {
                self.filter.pop();
                self.refilter();
            }
            _ => {
                let typed = keystroke.key_char.as_deref().filter(|_| !m.control && !m.platform);
                match typed.filter(|typed| !typed.chars().any(char::is_control)) {
                    Some(typed) => {
                        self.filter.push_str(typed);
                        self.refilter();
                        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    }
                    // Not for the picker: let the window's shortcuts have it.
                    None => return,
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn render_row(&self, at: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(sub) = self
            .shown
            .get(at)
            .and_then(|&index| self.folder().and_then(|folder| folder.folders.get(index)))
        else {
            return div().into_any_element();
        };
        let index = self.shown[at];
        let selected = self.selected == Some(at);
        div()
            .id(("picker-folder", at))
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .h(rems_from_px(32.))
            .px_2()
            .rounded_md()
            .text_sm()
            .text_color(theme::foreground())
            .when(selected, |row| row.bg(theme::foreground().opacity(0.1)))
            .when(!selected, |row| {
                row.hover(|row| row.bg(theme::foreground().opacity(0.05)))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.enter(index, cx)))
            .child(
                svg()
                    .path("icons/folder.svg")
                    .flex_none()
                    .size(rems_from_px(16.))
                    .text_color(theme::muted()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(sub.name.clone()),
            )
            .when(sub.is_repo == Some(true), |row| row.child(repo_badge()))
            .into_any_element()
    }
}

/// Says a folder is a git repository's.
fn repo_badge() -> impl IntoElement {
    let green: gpui::Hsla = gpui::rgb(theme::terminal().ansi[10]).into();
    div()
        .flex_none()
        .px_1p5()
        .rounded_sm()
        .border_1()
        .border_color(green.opacity(0.5))
        .text_xs()
        .text_color(green)
        .child("git")
}

impl Focusable for FolderPicker {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for FolderPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let at_top = source::parent_of(&self.path).is_none();
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .p_2()
            .border_b_1()
            .border_color(theme::border())
            .child(
                button("picker-up", "icons/arrow-up.svg")
                    .tooltip(tooltip("Up a folder"))
                    .when(at_top, |up| up.opacity(0.4))
                    .on_click(cx.listener(|this, _, _, cx| this.up(cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_sm()
                    .text_color(theme::foreground())
                    .child(self.path.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(theme::muted())
                    .child(self.machine.label().to_owned()),
            );

        let filter = (!self.filter.is_empty()).then(|| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(theme::border())
                .text_sm()
                .child(div().text_color(theme::muted()).child("Filter:"))
                .child(div().text_color(theme::foreground()).child(self.filter.clone()))
                .child(div().w(gpui::px(1.)).h(rems_from_px(16.)).bg(theme::foreground()))
        });

        let body = match &self.listing {
            Listing::Loading => message("Listing…"),
            Listing::Failed(err) => message(err),
            Listing::Listed(_) if self.shown.is_empty() && !self.filter.is_empty() => message("No folders match"),
            Listing::Listed(_) if self.shown.is_empty() => message("No folders in here"),
            Listing::Listed(_) => div()
                .relative()
                .flex()
                .flex_col()
                .size_full()
                .child(
                    uniform_list(
                        "picker-folders",
                        self.shown.len(),
                        cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                            range.map(|at| this.render_row(at, cx)).collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.scroll)
                    .flex_1()
                    .p_1(),
                )
                .child(scrollbar(self.scroll.0.borrow().base_handle.clone(), &self.scroll_drag))
                .into_any_element(),
        };

        let is_repo = self.folder().map(|folder| folder.is_repo);
        let green: gpui::Hsla = gpui::rgb(theme::terminal().ansi[10]).into();
        let status: Option<(SharedString, gpui::Hsla)> = match is_repo {
            Some(true) => Some(("A git repository".into(), green)),
            Some(false) => Some(("Not a git repository's top folder".into(), theme::muted())),
            None => None,
        };
        let listed = is_repo.is_some();
        let footer = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .p_2()
            .pl_3()
            .border_t_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_xs()
                    .children(status.map(|(text, color)| div().text_color(color).child(text))),
            )
            .child(
                text_button("picker-cancel", "Cancel", false).on_click(cx.listener(|_, _, _, cx| {
                    cx.emit(PickerEvent::Dismissed);
                })),
            )
            .child(
                text_button("picker-open", "Open", true)
                    .when(!listed, |open| open.opacity(0.4))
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
            .bg(gpui::hsla(0., 0., 0., 0.45))
            // What's behind it isn't scrolled, hovered or clicked while it's open.
            .occlude()
            .on_click(cx.listener(|_, _, _, cx| cx.emit(PickerEvent::Dismissed)))
            .child(
                div()
                    .id("picker-panel")
                    .track_focus(&self.focus)
                    .key_context("FolderPicker")
                    .on_key_down(cx.listener(Self::key_down))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_col()
                    .w(rems_from_px(600.))
                    .max_w_full()
                    .h(rems_from_px(480.))
                    .max_h_full()
                    .bg(theme::titlebar())
                    .border_1()
                    .border_color(theme::border())
                    .rounded_lg()
                    .shadow_lg()
                    .overflow_hidden()
                    .child(header)
                    .children(filter)
                    .child(div().flex_1().min_h_0().child(body))
                    .child(footer),
            )
    }
}

/// A button with a label, in the accent of what it does when it's the main one.
fn text_button(id: &'static str, label: &'static str, main: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .px_3()
        .h(rems_from_px(28.))
        .flex()
        .items_center()
        .rounded_md()
        .text_sm()
        .border_1()
        .border_color(theme::border())
        .text_color(theme::foreground())
        .when(main, |button| button.bg(theme::foreground().opacity(0.12)))
        .hover(|button| button.bg(theme::foreground().opacity(0.18)))
        .child(label)
}

fn message(text: &str) -> gpui::AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_4()
        .text_sm()
        .text_center()
        .text_color(theme::muted())
        .child(text.to_owned())
        .into_any_element()
}
