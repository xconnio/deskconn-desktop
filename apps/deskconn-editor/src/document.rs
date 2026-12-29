//! A file that's open: its text, whatever shows it, and what there is to know of it.

use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::Result;
use deskconn_daemon::{self as daemon, Machine};
use deskconn_files::source::name_of;
use gpui::{Context, EntityId, EventEmitter, SharedString, Task};

use crate::buffer::{Buffer, Selection, Splice};
use crate::diff::{self, Mark};
use crate::highlight::Highlights;
use crate::source::{self, Original, Saved, Text};

/// How long coloring keeps the window from anything else, at a time.
const HIGHLIGHT_FOR: Duration = Duration::from_millis(4);
/// How long after an edit it's compared with the last commit, for typing not to do so each time.
const MARK_AFTER: Duration = Duration::from_millis(80);

pub enum DocumentEvent {
    /// It was edited, by the view given.
    Edited(Vec<Splice>, EntityId),
    /// It was read, again or at first.
    Loaded,
    Saved,
}

/// Why it isn't saved.
pub enum Problem {
    Failed(String),
    /// It's changed on the machine since it was read, or it's gone.
    Changed,
    Gone,
}

pub enum Load {
    Loading,
    Loaded,
    Failed(String),
}

pub struct Document {
    dir: PathBuf,
    pub machine: Machine,
    /// Its rooted path; none until it's first saved.
    pub path: Option<String>,
    untitled: SharedString,
    pub buffer: Buffer,
    crlf: bool,
    /// The text as it was read, or last saved.
    saved: String,
    dirty: bool,
    pub load: Load,
    pub saving: bool,
    pub problem: Option<Problem>,
    pub original: Original,
    pub marks: Rc<Vec<(Range<usize>, Mark)>>,
    highlights: Option<Highlights>,
    /// Which edit is the latest.
    pub version: u64,
    loading: Option<Task<()>>,
    highlighting: Option<Task<()>>,
    marking: Option<Task<()>>,
    asking: Option<Task<()>>,
}

impl EventEmitter<DocumentEvent> for Document {}

impl Document {
    /// A new file, which goes by untitled until it's saved.
    pub fn new(dir: PathBuf, machine: Machine, untitled: SharedString) -> Self {
        Self {
            dir,
            machine,
            path: None,
            untitled,
            buffer: Buffer::new(String::new()),
            crlf: false,
            saved: String::new(),
            dirty: false,
            load: Load::Loaded,
            saving: false,
            problem: None,
            original: Original::Unknown,
            marks: Rc::default(),
            highlights: None,
            version: 0,
            loading: None,
            highlighting: None,
            marking: None,
            asking: None,
        }
    }

    pub fn open(dir: PathBuf, machine: Machine, path: String, cx: &mut Context<Self>) -> Self {
        let mut document = Self::new(dir, machine, SharedString::default());
        document.path = Some(path);
        document.original = Original::Asking;
        document.reload(cx);
        document
    }

    pub fn name(&self) -> SharedString {
        match &self.path {
            Some(path) => name_of(path).to_owned().into(),
            None => self.untitled.clone(),
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn is_loaded(&self) -> bool {
        matches!(self.load, Load::Loaded)
    }

    /// Whether it's a new file that nothing's been typed in.
    pub fn is_blank(&self) -> bool {
        self.path.is_none() && !self.dirty && !self.saving
    }

    /// The colors of a line.
    pub fn spans(&self, line: usize) -> &[crate::highlight::Span] {
        self.highlights
            .as_ref()
            .map_or(&[], |highlights| highlights.spans(line))
    }

    /// Reads the file, dropping what's been changed.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone().filter(|_| !self.saving) else {
            return;
        };
        if !self.is_loaded() {
            self.load = Load::Loading;
        }
        self.problem = None;
        let (dir, machine) = (self.dir.clone(), self.machine.clone());
        let version = self.version;
        let read = daemon::runtime().spawn(async move { source::load(&dir, &machine, &path).await });
        self.loading = Some(cx.spawn(async move |this, cx| {
            let read = flat(read.await);
            this.update(cx, |this, cx| {
                match read {
                    // Edited meanwhile: that isn't to be lost.
                    Ok(_) if this.version != version => {}
                    Ok((path, text)) => {
                        this.path = Some(path);
                        this.load = Load::Loaded;
                        this.set_text(text, cx);
                    }
                    // What's open stays, if anything is.
                    Err(err) if this.is_loaded() => this.problem = Some(Problem::Failed(err.to_string())),
                    Err(err) => this.load = Load::Failed(err.to_string()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn set_text(&mut self, text: Text, cx: &mut Context<Self>) {
        self.crlf = text.crlf;
        self.saved = text.text.clone();
        self.buffer = Buffer::new(text.text);
        self.dirty = false;
        self.version += 1;
        self.named(cx);
        cx.emit(DocumentEvent::Loaded);
    }

    /// Colors it, and asks git for it, by its name.
    fn named(&mut self, cx: &mut Context<Self>) {
        self.highlights = Highlights::new(&self.name(), &self.buffer);
        self.highlight(cx);
        self.ask_git(cx);
    }

    /// Edits it for the view given: see Buffer::edit.
    pub fn edit(
        &mut self,
        range: Range<usize>,
        text: &str,
        (before, after): (Selection, Selection),
        typing: bool,
        view: EntityId,
        cx: &mut Context<Self>,
    ) {
        let splice = self.buffer.edit(range, text, before, after, typing);
        self.edited(vec![splice], view, cx);
    }

    /// Undoes the last edit, or redoes it, for what's then selected.
    pub fn undo(&mut self, redo: bool, view: EntityId, cx: &mut Context<Self>) -> Option<Selection> {
        let (splices, selection) = if redo { self.buffer.redo() } else { self.buffer.undo() }?;
        self.edited(splices, view, cx);
        Some(selection)
    }

    fn edited(&mut self, splices: Vec<Splice>, view: EntityId, cx: &mut Context<Self>) {
        self.version += 1;
        self.dirty = self.buffer.text() != self.saved;
        for splice in &splices {
            if let Some(highlights) = &mut self.highlights {
                highlights.edited(splice);
            }
        }
        self.highlight(cx);
        self.mark(cx);
        cx.emit(DocumentEvent::Edited(splices, view));
        cx.notify();
    }

    /// Colors some of it now, and the rest a bit at a time.
    fn highlight(&mut self, cx: &mut Context<Self>) {
        let Some(highlights) = &mut self.highlights else {
            return;
        };
        highlights.advance(&self.buffer, Instant::now() + HIGHLIGHT_FOR);
        if highlights.is_done() || self.highlighting.is_some() {
            return;
        }
        self.highlighting = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(1)).await;
                let done = this.update(cx, |this, cx| {
                    let Some(highlights) = &mut this.highlights else {
                        this.highlighting = None;
                        return true;
                    };
                    highlights.advance(&this.buffer, Instant::now() + HIGHLIGHT_FOR);
                    cx.notify();
                    let done = highlights.is_done();
                    if done {
                        this.highlighting = None;
                    }
                    done
                });
                if done.unwrap_or(true) {
                    return;
                }
            }
        }));
    }

    /// Asks how the file was last committed, as a commit may have changed since.
    pub fn ask_git(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else { return };
        let (dir, machine) = (self.dir.clone(), self.machine.clone());
        let text = Text::in_file(self.buffer.text(), self.crlf);
        let asked = daemon::runtime().spawn(async move { source::original(&dir, &machine, &path, &text).await });
        self.asking = Some(cx.spawn(async move |this, cx| {
            let original = flat(asked.await).unwrap_or(Original::Failed);
            this.update(cx, |this, cx| {
                this.original = original;
                this.mark(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Marks what's changed since it was last committed, a little after the last edit.
    fn mark(&mut self, cx: &mut Context<Self>) {
        let Original::Committed(original) = &self.original else {
            // All of a new file is new: that's said by its color in the tree.
            self.marks = Rc::default();
            self.marking = None;
            return;
        };
        let original = original.clone();
        self.marking = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MARK_AFTER).await;
            let Ok(text) = this.read_with(cx, |this, _| this.buffer.text().to_owned()) else {
                return;
            };
            let marks = cx
                .background_executor()
                .spawn(async move { diff::marks(&original, &text) });
            let marks = marks.await;
            this.update(cx, |this, cx| {
                this.marks = Rc::new(marks);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Saves it, unless it's changed on the machine since it was read, or over that.
    pub fn save(&mut self, over: bool, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone().filter(|_| self.is_loaded() && !self.saving) else {
            return;
        };
        let text = self.buffer.text().to_owned();
        let (original, new) = (Text::in_file(&self.saved, self.crlf), Text::in_file(&text, self.crlf));
        let (dir, machine) = (self.dir.clone(), self.machine.clone());
        let saving = async move { source::save(&dir, &machine, &path, &original, &new, over).await };
        self.finish_saving(text, saving, None, cx);
    }

    /// Writes a copy of it, as it is here, to a file on this machine.
    pub fn download(&mut self, to: PathBuf, cx: &mut Context<Self>) {
        let text = Text::in_file(self.buffer.text(), self.crlf);
        let written = daemon::runtime().spawn(async move { Ok(tokio::fs::write(&to, text).await?) });
        cx.spawn(async move |this, cx| {
            if let Err(err) = flat(written.await) {
                this.update(cx, |this, cx| {
                    this.problem = Some(Problem::Failed(format!("Couldn't download it: {err:#}")));
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Saves it as another file, on machine, which it's then.
    pub fn save_as(&mut self, machine: Machine, path: String, replace: bool, cx: &mut Context<Self>) {
        if !self.is_loaded() || self.saving {
            return;
        }
        let text = self.buffer.text().to_owned();
        let new = Text::in_file(&text, self.crlf);
        let (dir, to) = (self.dir.clone(), (machine.clone(), path.clone()));
        let saving = async move {
            let saved = source::save_new(&dir, &machine, &path, &new, replace).await;
            saved.map(|()| Saved::Done)
        };
        self.finish_saving(text, saving, Some(to), cx);
    }

    fn finish_saving(
        &mut self,
        text: String,
        saving: impl Future<Output = Result<Saved>> + Send + 'static,
        to: Option<(Machine, String)>,
        cx: &mut Context<Self>,
    ) {
        self.saving = true;
        self.problem = None;
        // What's being read is from before this, and may be of the file it was.
        self.loading = None;
        // Not one that a view's closing ends: it goes on, to be there whole.
        let saving = daemon::runtime().spawn(saving);
        cx.spawn(async move |this, cx| {
            let saved = flat(saving.await);
            this.update(cx, |this, cx| {
                this.saving = false;
                this.problem = match saved {
                    Ok(Saved::Done) => None,
                    Ok(Saved::Changed) => Some(Problem::Changed),
                    Ok(Saved::Gone) => Some(Problem::Gone),
                    Err(err) => Some(Problem::Failed(err.to_string())),
                };
                if this.problem.is_none() {
                    // It may have been edited meanwhile.
                    this.saved = text;
                    this.dirty = this.buffer.text() != this.saved;
                    match to {
                        Some((machine, path)) => {
                            (this.machine, this.path) = (machine, Some(path));
                            this.original = Original::Asking;
                            this.named(cx);
                        }
                        // It may have failed for being too large to send, which closes the connection:
                        // not to be done at each save.
                        None if this.original == Original::Failed => {}
                        None => this.ask_git(cx),
                    }
                    cx.emit(DocumentEvent::Saved);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
}

/// What came of work on the daemon's runtime.
pub fn flat<T>(result: std::result::Result<Result<T>, tokio::task::JoinError>) -> Result<T> {
    result.map_err(anyhow::Error::from).and_then(|result| result)
}
