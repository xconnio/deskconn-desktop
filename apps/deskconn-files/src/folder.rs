//! A tab: a folder on a machine, to go through its folders from, and manage what's in them.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use deskconn_daemon::{self as daemon, Machine};
use deskconn_ui::confirm::confirm_close;
use deskconn_ui::scrollbar::{ScrollbarDrag, scrollbar};
use deskconn_ui::theme;
use deskconn_ui::widgets::{button, is_secondary, shortcut_label, tooltip};
use deskconn_ui::zoom::rems_from_px;
use gpui::{
    Action, AnyElement, App, ClickEvent, Context, Entity, EventEmitter, ExternalDragPayload, ExternalPaths,
    FileDragPaths, FocusHandle, Focusable, Image, ImageFormat, KeyDownEvent, MouseButton, MouseDownEvent, ObjectFit,
    PathPromptOptions, Pixels, Point, RenderImage, ScrollStrategy, SharedString, Size, StyleRefinement,
    UniformListScrollHandle, Window, actions, anchored, container_query, deferred, div, img, prelude::*, px, svg,
    uniform_list,
};

use crate::dialog::{DialogEvent, NameDialog};
use crate::kind;
use crate::offer::{self, Copying, Offering};
use crate::play;
use crate::preview::{Preview, PreviewEvent};
use crate::source::{self, Entry, Listing};

actions!(
    files,
    [
        Open,
        OpenInTab,
        Back,
        Forward,
        Up,
        GoTo,
        Refresh,
        NewFolder,
        Upload,
        Download,
        Copy,
        Cut,
        Paste,
        Rename,
        Delete,
        SelectNext,
        SelectPrevious,
        SelectBelow,
        SelectAbove,
        ToggleHidden
    ]
);

/// How near the end of the entries listed the last one shown is, for more to be listed.
const LIST_AHEAD: usize = 100;

/// About the least width of an entry: as many are in a row as fit.
const TILE_WIDTH: f32 = 108.;
const ROW_HEIGHT: f32 = 118.;

/// How many thumbnails are asked for at a time: few, for them to show as they're made.
const THUMBNAILS: usize = 8;
/// How many of the folders above the one shown its path has, before it's cut short.
const CRUMBS: usize = 4;

/// What was copied or cut, to be pasted in any tab of its machine.
#[derive(Clone)]
pub struct Clip {
    realm: String,
    entry: Entry,
    cut: bool,
}

pub type Clipboard = Rc<RefCell<Option<Clip>>>;

/// What a tab asks of the app.
pub enum FolderEvent {
    /// Opens the folder at a path in another tab.
    OpenTab(String),
    /// What's in these folders of the machine changed.
    Changed(Vec<String>),
    /// Uploads files to the folder at a path.
    Upload(Vec<PathBuf>, String),
    /// Copies an entry of another machine to the folder at a path.
    CopyFrom(Dragged, String),
    /// Fetches an entry dragged out of the window to where it's offered.
    FetchOffer(Entry, PathBuf),
    /// Shows how the copy goes that another app makes of an entry, once it's dropped there.
    FollowOffer(Entry, Arc<Copying>),
    Download(Entry),
}

/// An entry of a machine's, as it's dragged.
#[derive(Clone)]
pub struct Dragged {
    pub machine: Machine,
    pub entry: Entry,
}

/// What's dropped on a folder.
enum Dropped {
    Files(Vec<PathBuf>),
    /// An entry, to move if it's of the same machine.
    Entry(Box<Dragged>),
}

/// What's drawn under the pointer as an entry is dragged.
struct DragLabel {
    entry: Entry,
    /// Where in the entry it was taken by, which is where the pointer is in this.
    offset: Point<Pixels>,
}

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let look = kind::look(&self.entry);
        div().pl(self.offset.x + px(12.)).pt(self.offset.y + px(12.)).child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .max_w(rems_from_px(240.))
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(theme::border())
                .bg(theme::titlebar())
                .text_xs()
                .text_color(theme::foreground())
                .child(
                    svg()
                        .path(look.icon)
                        .flex_none()
                        .size(rems_from_px(16.))
                        .text_color(look.color),
                )
                .child(div().min_w_0().truncate().child(self.entry.name.clone())),
        )
    }
}

/// Where a folder's listing goes in the tab's history.
#[derive(Clone, Copy)]
enum Step {
    /// After the folder shown, in place of those it was gone back from.
    New,
    /// At a place it has already.
    To(usize),
    /// Nowhere: it's the folder shown, listed again.
    Again,
}

/// What the name asked for is for.
enum Asking {
    NewFolder,
    Rename(Entry),
    GoTo,
}

pub struct FolderView {
    dir: PathBuf,
    pub machine: Machine,
    /// The folder shown, rooted; empty until the first is listed.
    pub path: String,
    entries: Vec<Entry>,
    /// The entries shown, by index: but for hidden ones, unless they're to be shown.
    shown: Vec<usize>,
    show_hidden: bool,
    /// The folder above the one shown; empty at the top.
    parent: String,
    /// Where the listing goes on from; empty once it's whole.
    next: String,
    listing_more: bool,
    /// The folder being listed, to be shown once it is: the one shown stays until then, and if
    /// it can't be.
    opening: Option<String>,
    /// The folder asked for last, for another try.
    asked: String,
    /// What went wrong last.
    error: Option<SharedString>,
    /// How many changes are under way.
    working: usize,
    history: Vec<String>,
    at: usize,
    /// The path of the entry picked out.
    selected: Option<String>,
    /// The thumbnails asked for, by path: nothing for those still to come, or that there are none of.
    thumbnails: HashMap<String, Option<Arc<RenderImage>>>,
    making_thumbnails: bool,
    clipboard: Clipboard,
    /// Where the menu was opened, while it's open: it's for the entry picked out, or the folder.
    menu: Option<Point<Pixels>>,
    dialog: Option<(Entity<NameDialog>, Asking)>,
    /// The image shown, in place of the folder.
    preview: Option<Entity<Preview>>,
    focus: FocusHandle,
    /// How many entries are in a row, as last drawn.
    columns: usize,
    scroll: UniformListScrollHandle,
    scroll_drag: ScrollbarDrag,
    /// Which listing is the latest: what comes of earlier ones is dropped.
    generation: u64,
}

impl EventEmitter<FolderEvent> for FolderView {}

impl Focusable for FolderView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.preview {
            Some(preview) => preview.focus_handle(cx),
            None => self.focus.clone(),
        }
    }
}

impl FolderView {
    /// A tab on machine, at path, or the home folder when it's empty.
    pub fn new(dir: PathBuf, machine: Machine, path: String, clipboard: Clipboard, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            dir,
            machine,
            path: String::new(),
            entries: Vec::new(),
            shown: Vec::new(),
            show_hidden: false,
            parent: String::new(),
            next: String::new(),
            listing_more: false,
            opening: None,
            asked: String::new(),
            error: None,
            working: 0,
            history: Vec::new(),
            at: 0,
            selected: None,
            thumbnails: HashMap::new(),
            making_thumbnails: false,
            clipboard,
            menu: None,
            dialog: None,
            preview: None,
            focus: cx.focus_handle(),
            columns: 1,
            scroll: UniformListScrollHandle::new(),
            scroll_drag: ScrollbarDrag::default(),
            generation: 0,
        };
        cx.on_release(Self::clear_thumbnails).detach();
        view.go(path, Step::New, cx);
        view
    }

    /// What the tab says: its machine, and its folder.
    pub fn label(&self) -> SharedString {
        if self.path.is_empty() {
            return self.machine.label().to_owned().into();
        }
        format!("{} · {}", self.machine.label(), source::name_of(&self.path)).into()
    }

    pub fn close_popups(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        self.dialog = None;
        cx.notify();
    }

    fn go(&mut self, path: String, step: Step, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.listing_more = false;
        // Listed again after a change, what went wrong with it is still to be seen.
        if !matches!(step, Step::Again) {
            self.error = None;
        }
        self.asked = path.clone();
        self.opening = Some(path.clone());
        // Listed again, as much is listed as was.
        let at_least = if matches!(step, Step::Again) {
            self.entries.len()
        } else {
            0
        };
        let (dir, machine) = (self.dir.clone(), self.machine.clone());
        let listed = daemon::runtime().spawn(async move { source::list(&dir, &machine, &path, at_least).await });
        cx.spawn(async move |this, cx| {
            let result = flatten(listed.await);
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.opening = None;
                match result {
                    Ok(listing) => this.show(listing, step, cx),
                    Err(err) => this.error = Some(err.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn show(&mut self, listing: Listing, step: Step, cx: &mut Context<Self>) {
        match step {
            Step::New => {
                self.history.truncate(self.at + 1);
                self.history.push(listing.path.clone());
                self.at = self.history.len() - 1;
            }
            Step::To(at) => self.at = at,
            Step::Again => {}
        }
        if !matches!(step, Step::Again) {
            // Going up, the folder come from is picked out.
            let from = std::mem::take(&mut self.path);
            self.selected = (source::parent_of(&from).as_ref() == Some(&listing.path)).then_some(from);
        }
        self.path = listing.path;
        self.parent = listing.parent;
        self.entries = listing.entries;
        self.next = listing.next;
        self.filter();
        if !matches!(step, Step::Again) {
            self.scroll.0.borrow().base_handle.set_offset(Point::default());
            self.clear_thumbnails(cx);
            self.reveal(self.selected_at().unwrap_or(0));
        }
    }

    /// Lists more of the folder, if there's more and it's not under way.
    fn list_more(&mut self, cx: &mut Context<Self>) {
        if self.next.is_empty() || self.listing_more || self.opening.is_some() {
            return;
        }
        self.listing_more = true;
        let generation = self.generation;
        let (dir, machine) = (self.dir.clone(), self.machine.clone());
        let (path, next) = (self.path.clone(), self.next.clone());
        let listed = daemon::runtime().spawn(async move { source::list_more(&dir, &machine, &path, &next).await });
        cx.spawn(async move |this, cx| {
            let result = flatten(listed.await);
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.listing_more = false;
                match result {
                    Ok(listing) => {
                        let shown = this.shown.len();
                        this.entries.extend(listing.entries);
                        this.next = listing.next;
                        this.filter();
                        // All hidden: nothing new is drawn, to ask for more.
                        if this.shown.len() == shown {
                            this.list_more(cx);
                        }
                    }
                    Err(err) => {
                        // Until it's refreshed, not to go on failing.
                        this.next.clear();
                        this.error = Some(err.to_string().into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn clear_thumbnails(&mut self, cx: &mut App) {
        for (_, image) in self.thumbnails.drain() {
            if let Some(image) = image {
                cx.drop_image(image, None);
            }
        }
    }

    /// Asks for the thumbnails there are to show at some of the entries, a few at a time.
    fn make_thumbnails(&mut self, shown: Range<usize>, cx: &mut Context<Self>) {
        if self.making_thumbnails {
            return;
        }
        let entries = shown.map(|at| &self.entries[self.shown[at]]);
        let paths: Vec<_> = entries
            .filter(|entry| kind::has_thumbnail(entry) && !self.thumbnails.contains_key(&entry.path))
            .map(|entry| entry.path.clone())
            .take(THUMBNAILS)
            .collect();
        if paths.is_empty() {
            return;
        }
        self.making_thumbnails = true;
        self.thumbnails.extend(paths.iter().map(|path| (path.clone(), None)));
        let (dir, machine, folder) = (self.dir.clone(), self.machine.clone(), self.path.clone());
        let renderer = cx.svg_renderer();
        let made = daemon::runtime().spawn(async move {
            let made = source::thumbnails(&dir, &machine, &paths).await?;
            let images = made.into_iter().filter_map(|(path, jpeg)| {
                let image = Image::from_bytes(ImageFormat::Jpeg, jpeg).to_image_data(renderer.clone());
                Some((path, Some(image.ok()?)))
            });
            Ok(images.collect::<Vec<_>>())
        });
        cx.spawn(async move |this, cx| {
            // Without them, there are the icons.
            let made = flatten(made.await).unwrap_or_default();
            this.update(cx, |this, cx| {
                this.making_thumbnails = false;
                if this.path == folder {
                    this.thumbnails.extend(made);
                }
                // Drawn again, it asks for those still missing.
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn filter(&mut self) {
        let shown = |entry: &Entry| self.show_hidden || !entry.hidden;
        self.shown = (0..self.entries.len())
            .filter(|&index| shown(&self.entries[index]))
            .collect();
        if self.selected_at().is_none() {
            self.selected = None;
        }
    }

    /// Where the entry picked out is, among those shown.
    fn selected_at(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.shown
            .iter()
            .position(|&index| self.entries[index].path == *selected)
    }

    fn selected_entry(&self) -> Option<Entry> {
        Some(self.entries[self.shown[self.selected_at()?]].clone())
    }

    /// Makes a change on the machine, to what's in folders.
    fn work(
        &mut self,
        change: impl Future<Output = Result<()>> + Send + 'static,
        folders: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        self.working += 1;
        let changed = daemon::runtime().spawn(change);
        cx.spawn(async move |this, cx| {
            let result = flatten(changed.await);
            this.update(cx, |this, cx| {
                this.working -= 1;
                // Even if it failed: some of a folder may have been copied, say.
                cx.emit(FolderEvent::Changed(folders));
                if let Err(err) = result {
                    this.error = Some(err.to_string().into());
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Lists the folder shown again, as something changed in it: even if it's being listed again
    /// already, which may have been before the change.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.opening.as_ref().is_none_or(|path| *path == self.path) {
            self.go(self.path.clone(), Step::Again, cx);
        }
    }

    fn open(&mut self, _: &Open, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry() else { return };
        // Where a link leads isn't known until it's listed, but it's mostly to a folder.
        if entry.is_dir || entry.is_symlink {
            self.go(entry.path, Step::New, cx);
        } else if is_image(&entry) {
            self.preview(&entry.path, window, cx);
        } else if kind::media_type(&entry.name).is_some() {
            self.play(entry, cx);
        } else {
            cx.emit(FolderEvent::Download(entry));
        }
    }

    /// Shows the image at path, and the folder's others from there.
    fn preview(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.shown.iter().map(|&index| &self.entries[index]);
        let images: Vec<_> = entries.filter(|entry| is_image(entry)).cloned().collect();
        let Some(at) = images.iter().position(|entry| entry.path == path) else {
            return;
        };
        let (dir, machine) = (self.dir.clone(), self.machine.clone());
        let preview = cx.new(|cx| Preview::new(dir, machine, images, at, window, cx));
        cx.subscribe_in(
            &preview,
            window,
            |this, _, event: &PreviewEvent, window, cx| match event {
                PreviewEvent::Download(entry) => cx.emit(FolderEvent::Download(entry.clone())),
                PreviewEvent::Closed(path) => {
                    this.preview = None;
                    this.focus.focus(window, cx);
                    this.selected = Some(path.clone());
                    match this.selected_at() {
                        Some(at) => this.reveal(at),
                        // Gone since.
                        None => this.selected = None,
                    }
                    cx.notify();
                }
            },
        )
        .detach();
        self.preview = Some(preview);
        cx.notify();
    }

    /// Plays a video, or audio, in the system's player, or in the browser without one.
    fn play(&mut self, entry: Entry, cx: &mut Context<Self>) {
        self.error = None;
        self.working += 1;
        let is_video = kind::is_video(&entry.name);
        let (dir, machine) = (self.dir.clone(), self.machine.clone());
        let opened = daemon::runtime().spawn(async move {
            let address = play::serve(&dir, &machine, entry).await?;
            Ok(tokio::task::spawn_blocking(move || {
                let opened = play::open_in_player(&address, is_video);
                (!opened).then_some(address)
            })
            .await?)
        });
        cx.spawn(async move |this, cx| {
            let result = flatten(opened.await);
            this.update(cx, |this, cx| {
                this.working -= 1;
                match result {
                    Ok(None) => {}
                    Ok(Some(address)) => cx.open_url(&address),
                    Err(err) => this.error = Some(err.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn open_in_tab(&mut self, _: &OpenInTab, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.selected_entry().filter(|entry| entry.is_dir || entry.is_symlink) {
            cx.emit(FolderEvent::OpenTab(entry.path));
        }
    }

    fn back(&mut self, _: &Back, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.at.checked_sub(1) {
            self.go(self.history[at].clone(), Step::To(at), cx);
        }
    }

    fn forward(&mut self, _: &Forward, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.history.get(self.at + 1) {
            self.go(path.clone(), Step::To(self.at + 1), cx);
        }
    }

    fn up(&mut self, _: &Up, _: &mut Window, cx: &mut Context<Self>) {
        if !self.parent.is_empty() {
            self.go(self.parent.clone(), Step::New, cx);
        }
    }

    fn refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        self.clear_thumbnails(cx);
        if self.path.is_empty() {
            self.go(self.asked.clone(), Step::New, cx);
        } else {
            self.go(self.path.clone(), Step::Again, cx);
        }
    }

    fn toggle_hidden(&mut self, _: &ToggleHidden, _: &mut Window, cx: &mut Context<Self>) {
        self.show_hidden = !self.show_hidden;
        self.filter();
        cx.notify();
    }

    /// Picks out the entry that to gives from the one that is and how many are in a row, or the first.
    fn select(&mut self, to: impl FnOnce(usize, usize) -> usize, cx: &mut Context<Self>) {
        let Some(last) = self.shown.len().checked_sub(1) else {
            return;
        };
        let at = self.selected_at().map_or(0, |at| to(at, self.columns).min(last));
        self.selected = Some(self.entries[self.shown[at]].path.clone());
        self.reveal(at);
        cx.notify();
    }

    fn reveal(&self, at: usize) {
        self.scroll.scroll_to_item(at / self.columns, ScrollStrategy::Nearest);
    }

    fn ask(
        &mut self,
        title: &str,
        text: &str,
        selected: usize,
        asking: Asking,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = cx.new(|cx| NameDialog::new(title.to_owned(), text, selected, window, cx));
        cx.subscribe_in(&dialog, window, |this, _, event: &DialogEvent, window, cx| {
            let Some((_, asking)) = this.dialog.take() else { return };
            this.focus.focus(window, cx);
            if let DialogEvent::Entered(text) = event {
                this.answered(asking, text.clone(), cx);
            }
            cx.notify();
        })
        .detach();
        self.menu = None;
        self.dialog = Some((dialog, asking));
        cx.notify();
    }

    fn answered(&mut self, asking: Asking, text: String, cx: &mut Context<Self>) {
        let (dir, machine, folder) = (self.dir.clone(), self.machine.clone(), self.path.clone());
        let folders = vec![folder.clone()];
        match asking {
            Asking::GoTo => self.go(text, Step::New, cx),
            Asking::NewFolder => self.work(
                async move { source::create_folder(&dir, &machine, &folder, &text).await },
                folders,
                cx,
            ),
            Asking::Rename(entry) if entry.name != text => self.work(
                async move { source::rename(&dir, &machine, &entry.path, &text).await },
                folders,
                cx,
            ),
            Asking::Rename(_) => {}
        }
    }

    fn go_to(&mut self, _: &GoTo, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.path.clone();
        self.ask("Go to the folder", &path, path.len(), Asking::GoTo, window, cx);
    }

    fn new_folder(&mut self, _: &NewFolder, window: &mut Window, cx: &mut Context<Self>) {
        if !self.path.is_empty() {
            let name = "New Folder";
            self.ask("Name the new folder", name, name.len(), Asking::NewFolder, window, cx);
        }
    }

    fn rename(&mut self, _: &Rename, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.selected_entry() {
            let name = entry.name.clone();
            let stem = source::stem_length(&name, entry.is_dir);
            self.ask(
                &format!("Rename {name}"),
                &name,
                stem,
                Asking::Rename(entry),
                window,
                cx,
            );
        }
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry() else { return };
        let machine = self.machine.label();
        let detail = if entry.is_dir {
            format!("The folder and everything in it is deleted from {machine}, for good.")
        } else {
            format!("It's deleted from {machine}, for good.")
        };
        let this = cx.weak_entity();
        confirm_close(
            &format!("Delete {}?", entry.name),
            &detail,
            "Delete",
            window,
            cx,
            move |_, cx| {
                this.update(cx, |this, cx| {
                    let (dir, machine) = (this.dir.clone(), this.machine.clone());
                    let folder = source::parent_of(&entry.path).unwrap_or_default();
                    let path = entry.path;
                    this.work(
                        async move { source::delete(&dir, &machine, &path).await },
                        vec![folder],
                        cx,
                    );
                })
                .ok();
            },
        );
    }

    fn clip(&mut self, cut: bool, cx: &mut Context<Self>) {
        if let Some(entry) = self.selected_entry() {
            let realm = self.machine.realm.clone();
            *self.clipboard.borrow_mut() = Some(Clip { realm, entry, cut });
            cx.notify();
        }
    }

    /// What there is to paste here: a machine only copies its own files.
    fn pasteable(&self) -> Option<Clip> {
        let clip = self.clipboard.borrow().clone();
        clip.filter(|clip| clip.realm == self.machine.realm && !self.path.is_empty())
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        let Some(Clip { entry, cut, .. }) = self.pasteable() else {
            return;
        };
        let mut folders = vec![self.path.clone()];
        if cut {
            // It's no longer where it was cut from.
            self.clipboard.borrow_mut().take();
            folders.extend(source::parent_of(&entry.path));
        }
        let (dir, machine, folder) = (self.dir.clone(), self.machine.clone(), self.path.clone());
        self.work(
            async move { source::put(&dir, &machine, &entry, &folder, cut).await },
            folders,
            cx,
        );
    }

    /// Has element take what's dropped on it, for the folder at path on this view's machine, and
    /// show that it would. is_link is whether that's a link, which may lead to a file.
    pub fn drop_target<E: InteractiveElement>(
        &self,
        element: E,
        path: String,
        is_link: bool,
        view: &Entity<Self>,
    ) -> E {
        fn over(style: StyleRefinement) -> StyleRefinement {
            style
                .bg(theme::accent().opacity(0.16))
                .border_color(theme::accent().opacity(0.7))
        }
        let (realm, folder) = (self.machine.realm.clone(), path.clone());
        let (files_view, files_path, view) = (view.clone(), path.clone(), view.clone());
        element
            .can_drop(move |dropped, _, _| {
                !folder.is_empty()
                    && dropped.downcast_ref::<Dragged>().is_none_or(|dragged| {
                        dragged.machine.realm != realm || source::can_move(&dragged.entry, &folder)
                    })
            })
            .drag_over::<ExternalPaths>(|style, _, _, _| over(style))
            .drag_over::<Dragged>(|style, _, _, _| over(style))
            .on_drop(move |files: &ExternalPaths, _, cx| {
                let dropped = Dropped::Files(files.paths().to_vec());
                files_view.update(cx, |this, cx| this.dropped(dropped, files_path.clone(), is_link, cx));
            })
            .on_drop(move |dragged: &Dragged, _, cx| {
                offer::withdraw(&dragged.machine, &dragged.entry);
                let dropped = Dropped::Entry(Box::new(dragged.clone()));
                view.update(cx, |this, cx| this.dropped(dropped, path.clone(), is_link, cx));
            })
    }

    /// Uploads, moves or copies what was dropped to the folder at path, or the one a link there
    /// leads to.
    fn dropped(&mut self, dropped: Dropped, path: String, is_link: bool, cx: &mut Context<Self>) {
        if is_link {
            self.error = None;
            self.working += 1;
            let (dir, machine) = (self.dir.clone(), self.machine.clone());
            let listed = daemon::runtime().spawn(async move { source::list(&dir, &machine, &path, 0).await });
            cx.spawn(async move |this, cx| {
                let result = flatten(listed.await);
                this.update(cx, |this, cx| {
                    this.working -= 1;
                    match result {
                        Ok(listing) => this.dropped(dropped, listing.path, false, cx),
                        Err(err) => this.error = Some(err.to_string().into()),
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
            cx.notify();
            return;
        }
        match dropped {
            Dropped::Files(mut files) => {
                // Those of another DeskConn window are copied from their machines, never moved, as
                // files from any other app are.
                files.retain(|file| match offer::take(&self.dir, file) {
                    Some((machine, entry)) => {
                        self.receive(Dragged { machine, entry }, path.clone(), false, cx);
                        false
                    }
                    None => true,
                });
                if !files.is_empty() {
                    cx.emit(FolderEvent::Upload(files, path));
                }
            }
            Dropped::Entry(dragged) => self.receive(*dragged, path, true, cx),
        }
    }

    /// Copies what was dragged to the folder at path, or moves it there if it's of this machine and
    /// to be moved.
    fn receive(&mut self, dragged: Dragged, path: String, moved: bool, cx: &mut Context<Self>) {
        if dragged.machine.realm != self.machine.realm {
            cx.emit(FolderEvent::CopyFrom(dragged, path));
            return;
        }
        let mut folders = vec![path.clone()];
        folders.extend(source::parent_of(&dragged.entry.path));
        let (dir, machine) = (self.dir.clone(), self.machine.clone());
        self.work(
            async move { source::put(&dir, &machine, &dragged.entry, &path, moved).await },
            folders,
            cx,
        );
    }

    /// The file to give other apps, and other DeskConn windows, for entry as it's dragged out of the
    /// window.
    fn drag_out(&mut self, entry: &Entry, cx: &mut Context<Self>) -> Option<ExternalDragPayload> {
        let file = if self.machine.local {
            (PathBuf::from(&entry.path), entry.is_dir)
        } else {
            match offer::offer(&self.dir, &self.machine, entry) {
                Ok((path, offering)) => {
                    match offering {
                        Offering::Served(copying) => cx.emit(FolderEvent::FollowOffer(entry.clone(), copying)),
                        Offering::ToFetch => cx.emit(FolderEvent::FetchOffer(entry.clone(), path.clone())),
                        Offering::Fetched => {}
                    }
                    (path, entry.is_dir)
                }
                Err(err) => {
                    self.error = Some(format!("Couldn't drag {} out: {err:#}", entry.name).into());
                    cx.notify();
                    return None;
                }
            }
        };
        Some(ExternalDragPayload::Files(FileDragPaths::new([file])))
    }

    fn upload(&mut self, _: &Upload, _: &mut Window, cx: &mut Context<Self>) {
        if self.path.is_empty() {
            return;
        }
        let folder = self.path.clone();
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Upload".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(picked) = picked.await else { return };
            this.update(cx, |this, cx| match picked {
                Ok(Some(paths)) => cx.emit(FolderEvent::Upload(paths, folder)),
                Ok(None) => {}
                Err(err) => {
                    this.error = Some(format!("Couldn't pick files: {err:#}").into());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn download(&mut self, _: &Download, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.selected_entry() {
            cx.emit(FolderEvent::Download(entry));
        }
    }

    /// Opens the menu for the entry picked out, or for the folder.
    fn open_menu(
        &mut self,
        position: Point<Pixels>,
        selected: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected = selected;
        self.menu = Some(position);
        self.focus.focus(window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let faded = |button: gpui::Stateful<gpui::Div>, off: bool| button.when(off, |button| button.opacity(0.4));
        let unlisted = self.path.is_empty();
        let status = if self.working > 0 {
            "Working…".to_owned()
        } else if self.opening.is_some() {
            "Opening…".to_owned()
        } else {
            let more = if self.next.is_empty() { "" } else { "+" };
            match self.shown.len() {
                _ if unlisted => String::new(),
                1 if more.is_empty() => "1 item".to_owned(),
                count => format!("{count}{more} items"),
            }
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .p_2()
            .border_b_1()
            .border_color(theme::border())
            .child(
                faded(button("files-back", "icons/arrow-left.svg"), self.at == 0)
                    .tooltip(tooltip("Back"))
                    .on_click(cx.listener(|this, _, window, cx| this.back(&Back, window, cx))),
            )
            .child(
                faded(
                    button("files-forward", "icons/arrow-right.svg"),
                    self.at + 1 >= self.history.len(),
                )
                .tooltip(tooltip("Forward"))
                .on_click(cx.listener(|this, _, window, cx| this.forward(&Forward, window, cx))),
            )
            .child(
                faded(button("files-up", "icons/arrow-up.svg"), self.parent.is_empty())
                    .tooltip(tooltip("Up a Folder"))
                    .on_click(cx.listener(|this, _, window, cx| this.up(&Up, window, cx))),
            )
            .child(
                button("files-home", "icons/house.svg")
                    .tooltip(tooltip("Home Folder"))
                    .on_click(cx.listener(|this, _, _, cx| this.go(String::new(), Step::New, cx))),
            )
            .child(self.render_path(cx))
            .child(
                div()
                    .flex_none()
                    .px_1()
                    .text_xs()
                    .text_color(theme::muted())
                    .child(status),
            )
            .child(
                faded(button("files-new-folder", "icons/folder-plus.svg"), unlisted)
                    .tooltip(tooltip("New Folder"))
                    .on_click(cx.listener(|this, _, window, cx| this.new_folder(&NewFolder, window, cx))),
            )
            .child(
                faded(button("files-upload", "icons/upload.svg"), unlisted)
                    .tooltip(tooltip("Upload Files"))
                    .on_click(cx.listener(|this, _, window, cx| this.upload(&Upload, window, cx))),
            )
            .child(
                button("files-refresh", "icons/refresh.svg")
                    .tooltip(tooltip("Refresh"))
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(&Refresh, window, cx))),
            )
    }

    /// The path of the folder shown, each of the folders in it a press away; off them, it's to be
    /// typed.
    fn render_path(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut folders = Vec::new();
        let mut next = Some(self.path.clone()).filter(|path| !path.is_empty());
        while let Some(path) = next.take_if(|_| folders.len() <= CRUMBS) {
            next = source::parent_of(&path);
            folders.push(path);
        }
        let more = next.is_some();
        let last = folders.len().saturating_sub(1);
        let crumbs = folders.into_iter().enumerate().map(|(up, path)| {
            let at = last - up;
            let name: SharedString = if at == 0 && more {
                "…".into()
            } else {
                source::name_of(&path).to_owned().into()
            };
            let current = at == last;
            let crumb = div()
                .id(("files-crumb", at))
                .border_1()
                .border_color(gpui::transparent_black());
            let crumb = self.drop_target(crumb, path.clone(), false, &cx.entity());
            div()
                .flex()
                .items_center()
                .flex_none()
                .when(at > 0, |crumb| {
                    let separator = svg().path("icons/chevron-right.svg").size(rems_from_px(12.));
                    crumb.child(separator.flex_none().text_color(theme::muted().opacity(0.6)))
                })
                .child(
                    crumb
                        .max_w(rems_from_px(200.))
                        .truncate()
                        .px_1p5()
                        .py_0p5()
                        .rounded_md()
                        .when(current, |crumb| {
                            crumb
                                .text_color(theme::foreground())
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                        })
                        .when(!current, |crumb| {
                            crumb
                                .cursor_pointer()
                                .hover(|crumb| {
                                    crumb
                                        .bg(theme::foreground().opacity(0.08))
                                        .text_color(theme::foreground())
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.go(path.clone(), Step::New, cx);
                                }))
                        })
                        .child(name),
                )
        });
        div()
            .id("files-path")
            .flex_1()
            .min_w_0()
            .mx_1()
            .px_1()
            .h(rems_from_px(32.))
            // From the right, for the folders furthest up to be what's cut off if they don't fit.
            .flex()
            .flex_row_reverse()
            .items_center()
            .overflow_hidden()
            .rounded_lg()
            .border_1()
            .border_color(theme::border())
            .bg(theme::titlebar())
            .hover(|path| path.border_color(theme::muted().opacity(0.4)))
            .text_sm()
            .text_color(theme::muted())
            .cursor_text()
            .child(div().flex_1())
            .children(crumbs)
            .on_click(cx.listener(|this, _, window, cx| this.go_to(&GoTo, window, cx)))
    }

    fn render_tile(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.shown.get(at).and_then(|&index| self.entries.get(index)) else {
            return div().into_any_element();
        };
        let selected = self.selected.as_ref() == Some(&entry.path);
        let is_cut = self
            .clipboard
            .borrow()
            .as_ref()
            .is_some_and(|clip| clip.cut && clip.realm == self.machine.realm && clip.entry.path == entry.path);
        let look = kind::look(entry);
        let thumbnail = self.thumbnails.get(&entry.path).cloned().flatten();
        let about = [entry.name.clone(), entry_size(entry), time_label(&entry.mod_time)];
        let about: Vec<_> = about.into_iter().filter(|part| !part.is_empty()).collect();
        let path = entry.path.clone();
        let dragged = Dragged {
            machine: self.machine.clone(),
            entry: entry.clone(),
        };
        let view = cx.entity();
        div()
            .id(("files-tile", at))
            .flex_1()
            .min_w_0()
            .h(rems_from_px(ROW_HEIGHT - 4.))
            .flex()
            .flex_col()
            .items_center()
            .gap_1p5()
            .px_1p5()
            .pt_2p5()
            .rounded_xl()
            .border_1()
            .border_color(gpui::transparent_black())
            .text_xs()
            .line_height(rems_from_px(16.))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(theme::foreground())
            .when(selected, |tile| {
                tile.bg(theme::accent().opacity(0.16))
                    .border_color(theme::accent().opacity(0.45))
            })
            .when(!selected, |tile| {
                tile.hover(|tile| {
                    tile.bg(theme::foreground().opacity(0.05))
                        .border_color(theme::foreground().opacity(0.07))
                })
            })
            .when(is_cut || entry.hidden, |tile| tile.opacity(0.6))
            .on_drag(dragged, |dragged, offset, _, cx| {
                let entry = dragged.entry.clone();
                cx.new(|_| DragLabel { entry, offset })
            })
            .external_drag_payload(move |dragged: &Dragged, _, cx| {
                view.update(cx, |this, cx| this.drag_out(&dragged.entry, cx))
            })
            // What's dropped on a folder is for it, and not for the one shown, behind it.
            .when(entry.is_dir || entry.is_symlink, |tile| {
                let tile = tile.block_mouse_except_scroll();
                self.drop_target(tile, entry.path.clone(), entry.is_symlink, &cx.entity())
            })
            .on_any_mouse_down(cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                if is_secondary(event) {
                    this.open_menu(event.position, Some(path.clone()), window, cx);
                } else {
                    // Not the folder's own press, which is on nothing.
                    cx.stop_propagation();
                    this.focus.focus(window, cx);
                    this.selected = Some(path.clone());
                    if event.button == MouseButton::Middle {
                        this.open_in_tab(&OpenInTab, window, cx);
                    }
                    cx.notify();
                }
            }))
            .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                if event.click_count() == 2 {
                    this.open(&Open, window, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(rems_from_px(52.))
                    .rounded_xl()
                    .map(|tile| match thumbnail {
                        Some(image) => tile.child(img(image).size_full().rounded_xl().object_fit(ObjectFit::Cover)),
                        None => tile
                            .bg(look.tile)
                            .child(svg().path(look.icon).size(rems_from_px(26.)).text_color(look.color)),
                    }),
            )
            .child(
                div()
                    .w_full()
                    .text_center()
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(entry.name.clone()),
            )
            // Not over the menu.
            .when(self.menu.is_none(), |tile| tile.tooltip(tooltip(about.join(" · "))))
            .into_any_element()
    }

    fn render_entries(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.path.is_empty() {
            return match &self.error {
                None => message(None, "Opening…".into()),
                Some(error) => div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_4()
                    .p_4()
                    .text_sm()
                    .child(div().text_center().text_color(theme::error()).child(error.clone()))
                    .child(
                        div()
                            .id("files-retry")
                            .px_3()
                            .py_1p5()
                            .rounded_md()
                            .border_1()
                            .border_color(theme::border())
                            .text_color(theme::foreground())
                            .hover(|button| button.bg(theme::tab_hover()))
                            .child("Try Again")
                            .on_click(cx.listener(|this, _, window, cx| this.refresh(&Refresh, window, cx))),
                    )
                    .into_any_element(),
            };
        }
        if self.shown.is_empty() {
            let text = if self.entries.is_empty() {
                "This folder is empty"
            } else {
                "This folder only has hidden files"
            };
            return message(Some("icons/folder-open.svg"), text.into());
        }
        let this = cx.entity();
        container_query(move |size, window, cx| this.update(cx, |this, cx| this.render_grid(size, window, cx)))
            .into_any_element()
    }

    /// The entries in rows, of which only those in view are drawn: there may be many.
    fn render_grid(&mut self, size: Size<Pixels>, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tile = rems_from_px(TILE_WIDTH).to_pixels(window.rem_size());
        self.columns = ((size.width / tile) as usize).max(1);
        let picked = self.selected_entry().map(|entry| {
            let size = Some(entry_size(&entry)).filter(|size| !size.is_empty());
            [Some(entry.name), size]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" — ")
        });
        div()
            .relative()
            .size_full()
            .child(
                uniform_list(
                    "files-entries",
                    self.shown.len().div_ceil(self.columns),
                    cx.processor(|this, rows, _, cx| this.render_rows(rows, cx)),
                )
                .track_scroll(&self.scroll)
                .size_full()
                .p_3(),
            )
            .children(picked.map(|picked| {
                div()
                    .absolute()
                    .bottom_2()
                    .right_3()
                    .max_w(gpui::relative(0.8))
                    .truncate()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::titlebar())
                    .text_xs()
                    .text_color(theme::muted())
                    .child(picked)
            }))
            .child(scrollbar(self.scroll.0.borrow().base_handle.clone(), &self.scroll_drag))
    }

    fn render_rows(&mut self, rows: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (columns, len) = (self.columns, self.shown.len());
        let in_view = rows.start * columns..(rows.end * columns).min(len);
        if in_view.end + LIST_AHEAD >= len {
            self.list_more(cx);
        }
        self.make_thumbnails(in_view, cx);
        rows.map(|row| {
            let start = row * columns;
            div()
                .w_full()
                .h(rems_from_px(ROW_HEIGHT))
                .flex()
                .gap_1()
                .children((start..start + columns).map(|at| {
                    if at < len {
                        self.render_tile(at, cx)
                    } else {
                        // To keep those before it as wide as the rest.
                        div().flex_1().px_1p5().border_1().into_any_element()
                    }
                }))
                .into_any_element()
        })
        .collect()
    }

    fn render_menu(
        &self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut actions: Vec<(&'static str, &'static str, Box<dyn Action>)> = Vec::new();
        if let Some(entry) = self.selected_entry() {
            if entry.is_dir || entry.is_symlink {
                actions.push(("icons/folder-open.svg", "Open", Box::new(Open)));
                actions.push(("icons/new-tab.svg", "Open in New Tab", Box::new(OpenInTab)));
            } else if is_image(&entry) || kind::media_type(&entry.name).is_some() {
                actions.push(("icons/eye.svg", "Open", Box::new(Open)));
            }
            actions.push(("icons/download.svg", "Download…", Box::new(Download)));
            actions.push(("icons/clipboard.svg", "Copy", Box::new(Copy)));
            actions.push(("icons/scissors.svg", "Cut", Box::new(Cut)));
            actions.push(("icons/pencil.svg", "Rename…", Box::new(Rename)));
            actions.push(("icons/trash.svg", "Delete…", Box::new(Delete)));
        } else {
            actions.push(("icons/folder-plus.svg", "New Folder…", Box::new(NewFolder)));
            actions.push(("icons/upload.svg", "Upload Files…", Box::new(Upload)));
            if self.pasteable().is_some() {
                actions.push(("icons/paste.svg", "Paste", Box::new(Paste)));
            }
            let hidden = if self.show_hidden {
                "Hide Hidden Files"
            } else {
                "Show Hidden Files"
            };
            actions.push(("icons/eye.svg", hidden, Box::new(ToggleHidden)));
        }
        let items = actions.into_iter().map(|(icon, label, action)| {
            let danger = action.partial_eq(&Delete);
            let color = if danger { theme::error() } else { theme::foreground() };
            let keys = window.highest_precedence_binding_for_action_in(&*action, &self.focus);
            let keys = keys.map(|binding| {
                let keys: Vec<_> = binding.keystrokes().iter().map(shortcut_label).collect();
                keys.join(" ")
            });
            let item = div()
                .id(label)
                .flex()
                .items_center()
                .gap_2p5()
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .text_sm()
                .text_color(color)
                .hover(|item| {
                    item.bg(if danger {
                        color.opacity(0.12)
                    } else {
                        theme::tab_hover()
                    })
                })
                .child(
                    svg()
                        .path(icon)
                        .flex_none()
                        .size(rems_from_px(15.))
                        .text_color(if danger { color } else { theme::muted() }),
                )
                .child(div().flex_1().child(label))
                .children(keys.map(|keys| div().pl_4().text_xs().text_color(theme::muted()).child(keys)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.menu = None;
                    this.focus.focus(window, cx);
                    window.dispatch_action(action.boxed_clone(), cx);
                    cx.notify();
                }));
            // Apart from the rest, not to be pressed for one of them.
            let line = div().h(px(1.)).mx_2().my_1().bg(theme::border());
            div().children(danger.then_some(line)).child(item)
        });
        deferred(
            anchored().position(position).snap_to_window_with_margin(px(8.)).child(
                div()
                    .id("files-menu")
                    .occlude()
                    .min_w(rems_from_px(220.))
                    .p_1()
                    .bg(theme::titlebar())
                    .border_1()
                    .border_color(theme::border())
                    .rounded_lg()
                    .shadow_lg()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.menu = None;
                        cx.notify();
                    }))
                    .children(items),
            ),
        )
    }
}

impl Render for FolderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(preview) = &self.preview {
            return preview.clone().into_any_element();
        }
        // With nothing listed, the error is all there is, in the middle.
        let error = self.error.clone().filter(|_| !self.path.is_empty()).map(|error| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .border_b_1()
                .border_color(theme::border())
                .text_sm()
                .text_color(theme::error())
                .child(div().flex_1().min_w_0().child(error))
                .child(
                    button("files-error-close", "icons/close.svg").on_click(cx.listener(|this, _, _, cx| {
                        this.error = None;
                        cx.notify();
                    })),
                )
        });
        let body = div().id("files-body");
        let body = self.drop_target(body, self.path.clone(), false, &cx.entity());
        // The dialog is beside the folder's keys, not in them, so that what's typed in it is its
        // own.
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .id("files-folder")
                    .key_context("FilesFolder")
                    .track_focus(&self.focus)
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" && this.menu.take().is_some() {
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }))
                    .on_action(cx.listener(Self::open))
                    .on_action(cx.listener(Self::open_in_tab))
                    .on_action(cx.listener(Self::back))
                    .on_action(cx.listener(Self::forward))
                    .on_action(cx.listener(Self::up))
                    .on_action(cx.listener(Self::go_to))
                    .on_action(cx.listener(Self::refresh))
                    .on_action(cx.listener(Self::new_folder))
                    .on_action(cx.listener(Self::upload))
                    .on_action(cx.listener(Self::download))
                    .on_action(cx.listener(|this, _: &Copy, _, cx| this.clip(false, cx)))
                    .on_action(cx.listener(|this, _: &Cut, _, cx| this.clip(true, cx)))
                    .on_action(cx.listener(Self::paste))
                    .on_action(cx.listener(Self::rename))
                    .on_action(cx.listener(Self::delete))
                    .on_action(cx.listener(Self::toggle_hidden))
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.select(|at, _| at + 1, cx)))
                    .on_action(
                        cx.listener(|this, _: &SelectPrevious, _, cx| this.select(|at, _| at.saturating_sub(1), cx)),
                    )
                    .on_action(cx.listener(|this, _: &SelectBelow, _, cx| this.select(|at, columns| at + columns, cx)))
                    .on_action(cx.listener(|this, _: &SelectAbove, _, cx| {
                        this.select(|at, columns| at.checked_sub(columns).unwrap_or(at), cx)
                    }))
                    .flex()
                    .flex_col()
                    .size_full()
                    .child(self.render_toolbar(cx))
                    .children(error)
                    .child(
                        body.flex_1()
                            .min_h_0()
                            // Off the entries, which take the presses on them.
                            .on_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                if is_secondary(event) {
                                    this.open_menu(event.position, None, window, cx);
                                } else {
                                    this.selected = None;
                                    cx.notify();
                                }
                            }))
                            .child(self.render_entries(cx)),
                    ),
            )
            .children(self.menu.map(|position| self.render_menu(position, window, cx)))
            .children(self.dialog.as_ref().map(|(dialog, _)| {
                div()
                    .absolute()
                    .top(rems_from_px(56.))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .px_4()
                    .child(dialog.clone())
            }))
            .into_any_element()
    }
}

/// Whether a file is an image that can be shown.
fn is_image(entry: &Entry) -> bool {
    !entry.is_dir && !entry.is_symlink && entry.size <= source::MAX_IMAGE && kind::image_format(&entry.name).is_some()
}

/// What a task came to, its own failing being one of its errors.
pub fn flatten<T>(result: Result<Result<T>, tokio::task::JoinError>) -> Result<T> {
    result.map_err(anyhow::Error::from).and_then(|result| result)
}

fn message(icon: Option<&'static str>, text: SharedString) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .flex_col()
        .gap_3()
        .p_4()
        .text_sm()
        .text_color(theme::muted())
        .children(icon.map(|icon| {
            svg()
                .path(icon)
                .size(rems_from_px(48.))
                .text_color(theme::muted().opacity(0.6))
        }))
        .child(text)
        .into_any_element()
}

/// How large an entry is, as far as it's known: a folder, by what's in it.
fn entry_size(entry: &Entry) -> String {
    match entry.item_count {
        _ if entry.is_symlink => "Link".to_owned(),
        Some(1) => "1 item".to_owned(),
        Some(count) => format!("{count} items"),
        None if entry.is_dir => String::new(),
        None => size_label(entry.size),
    }
}

pub fn size_label(bytes: u64) -> String {
    let mut size = bytes as f64;
    let mut unit = "B";
    for larger in ["KB", "MB", "GB", "TB"] {
        if size < 1024. {
            break;
        }
        size /= 1024.;
        unit = larger;
    }
    if unit == "B" {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {unit}")
    }
}

/// "2026-12-22T14:05:09.1+05:00" as "2026-12-22 14:05": the machine's time.
fn time_label(time: &str) -> String {
    time.get(..16).unwrap_or_default().replace('T', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_times_are_short() {
        assert_eq!(size_label(0), "0 B");
        assert_eq!(size_label(1023), "1023 B");
        assert_eq!(size_label(1536), "1.5 KB");
        assert_eq!(size_label(5 << 40), "5.0 TB");
        assert_eq!(size_label(5000 << 40), "5000.0 TB");
        assert_eq!(time_label("2026-12-22T14:05:09.1+05:00"), "2026-12-22 14:05");
        assert_eq!(time_label(""), "");
    }
}
