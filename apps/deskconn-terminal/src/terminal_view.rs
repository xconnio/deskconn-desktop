//! A tab's terminal: the session's output taken in by libghostty-vt and drawn from its
//! render state, and the user's keys sent to it.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use ghostty_vt::Terminal;
use ghostty_vt::mouse::{Action, Button};
use ghostty_vt::render::{
    CellIteration, CellIterator, Colors, CursorVisualStyle, Dirty, RenderState, RowId, RowIterator,
};
use ghostty_vt::screen::{CellWide, Screen};
use ghostty_vt::style::{StyleColor, Underline};
use ghostty_vt::terminal::{Event as TermEvent, Mode, Options, PointCoordinate, ScrollViewport};
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Entity, EventEmitter, FocusHandle, Focusable, Font, FontStyle,
    FontWeight, Hitbox, HitboxBehavior, Hsla, KeyDownEvent, Modifiers, ModifiersChangedEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, ScrollDelta, ScrollEvent, ShapedLine,
    SharedString, Size, StrikethroughStyle, Task, TextAlign, TextRun, UnderlineStyle, Window, actions, anchored,
    canvas, deferred, div, fill, hsla, outline, point, prelude::*, px, size,
};
use tokio::sync::mpsc;

use crate::daemon::Machine;
use crate::keys::KeyEncoder;
use crate::mouse::{self, MouseEncoder};
use crate::search::Find;
use crate::selection::{self, Autoscroll, GridPosition, Link, Selector, UNIT};
use crate::session::{self, Command, Event, StartIn};
use crate::settings::Settings;
use crate::settings_view::OpenSettings;
use crate::theme::{self, Theme};
use deskconn_ui::confirm::RunningCheck;
use deskconn_ui::widgets::{shortcut_label, tooltip};
use deskconn_ui::zoom::{self, rems_from_px, to_pixels};
use gpui::Rems;

actions!(terminal, [Copy, FindText, Paste, SelectAll, Clear, Reset]);

const LINE_HEIGHT: f32 = 1.3;
/// How long the terminal's size has to stay the same before the shell is told of it.
const RESIZE_DELAY: Duration = Duration::from_millis(100);
/// How long a blinking cursor stays shown, and then hidden.
const BLINK_INTERVAL: Duration = Duration::from_millis(530);
/// How long the cursor blinks after the last key, as GNOME has it, before it stays shown.
const BLINK_TIMEOUT: Duration = Duration::from_secs(10);
/// The room around the terminal's text, and above it.
const PADDING: Rems = rems_from_px(8.);
const PADDING_TOP: Rems = rems_from_px(4.);
/// The scrollbar's width, within the terminal's right padding, and its thumb's least height.
const SCROLLBAR_WIDTH: Rems = rems_from_px(6.);
const SCROLLBAR_MIN_THUMB: Rems = rems_from_px(48.);
/// The lines a notch of the mouse wheel scrolls, as GPUI has it.
const WHEEL_LINES: f32 = 3.;
/// How often a selection dragged past the top or bottom scrolls, about once a frame.
const AUTOSCROLL_INTERVAL: Duration = Duration::from_millis(16);
/// The rows a second such a selection scrolls: at least the first, and more as the mouse nears the
/// window's edge, by the second at the edge; as many again for each second it's held there; at
/// most the last. It's measured to the window's edge, as there's more room above the grid than
/// below it.
const AUTOSCROLL_MIN_SPEED: f32 = 10.;
const AUTOSCROLL_EDGE_SPEED: f32 = 100.;
const AUTOSCROLL_MAX_SPEED: f32 = 600.;

fn font_size(cx: &App) -> Pixels {
    // Zoomed with the rest of the app.
    px(Settings::get(cx).font_size * zoom::zoom(cx))
}

/// Sets every terminal's font size, to keep.
pub fn set_font_size(size: f32, cx: &mut App) {
    let (min, max) = Settings::FONT_SIZES;
    Settings::update(cx, |settings| settings.font_size = size.clamp(min, max));
}

/// Gives the terminal the theme's colors, for what has none of its own.
fn set_colors(term: &mut Terminal) -> ghostty_vt::error::Result<()> {
    let (fg, bg) = theme::terminal_colors();
    let palette = theme::palette(term.default_color_palette()?);
    term.set_default_fg_color(Some(fg))?
        .set_default_bg_color(Some(bg))?
        .set_default_color_palette(Some(palette))?;
    Ok(())
}

fn prepare_snapshot(term: &mut Terminal) {
    // Cancel an interrupted escape sequence, then clear the Kitty stacks on both screens.
    // The snapshot pushes the current flags and only enables modes that are set remotely.
    term.vt_write(b"\x18\x1b[?1049h\x1b[<16u\x1b[?1049l\x1b[<16u");
    term.vt_write(b"\x1b[>4;0m\x1b>\x1b[20l\x1b[?1;5;9;1000;1001;1002;1003;1004;1005;1006;1015;1016;2004l");
}

/// The session ended: the tab is to close.
pub struct Closed;

/// `desk open` was run in a terminal: a file or folder on its machine is to be opened.
#[derive(Clone)]
pub struct OpenPath {
    pub machine: Machine,
    pub path: String,
}

pub struct TerminalView {
    pub machine: Machine,
    dir: PathBuf,
    term: Terminal,
    render: RenderState,
    rows: RowIterator,
    cells: CellIterator,
    keys: KeyEncoder,
    mouse_encoder: MouseEncoder,
    /// The button pressed for the program that takes the mouse, until it's let go.
    reported: Option<MouseButton>,
    commands: mpsc::UnboundedSender<Command>,
    /// The session's task, until it's ended.
    session: Option<tokio::task::JoinHandle<()>>,
    /// The session's ID on the machine, once it's started.
    pub session_id: Option<String>,
    /// Whether the current attachment takes a direct path.
    pub connection: Option<bool>,
    restoring: bool,
    /// Whether a command may have been entered in the session.
    entered: bool,
    /// Where the shell starts.
    start: StartIn,
    focus: FocusHandle,
    find: Option<Find>,
    /// The title the shell set, if any.
    pub title: Option<String>,
    /// The size of a cell, once laid out.
    cell: Option<Size<Pixels>>,
    /// The font size the rows were shaped in.
    font_size: Pixels,
    /// The rows last laid out, to draw again while they're unchanged.
    shaped: HashMap<RowId, Rc<ShapedRow>>,
    /// Telling the shell of a new size, once it has settled.
    resize: Option<Task<()>>,
    /// Scrolling not yet a whole line.
    scroll: Pixels,
    /// Whether the cursor blinks, as programs can set, and whether it's shown just now.
    cursor_blinks: bool,
    blink_on: bool,
    blink: Task<()>,
    /// Where the scrollbar's thumb was grabbed, from its top, while it's being dragged.
    scrollbar_drag: Option<(Pixels, Scrollbar)>,
    selector: Selector,
    /// Whether the mouse is down, selecting text.
    selecting: bool,
    /// Where the mouse last was, for a selection dragged past the top or bottom to go on scrolling.
    mouse: Point<Pixels>,
    autoscrolling: bool,
    autoscroll: Task<()>,
    /// Where the grid was laid out.
    grid: Bounds<Pixels>,
    /// The link under the mouse, while the key to open it is held.
    link: Option<Link>,
    menu: Option<ContextMenu>,
    /// The error when the session couldn't be started, with Retry and Close.
    start_failed: Option<String>,
    /// Whether a retried session is starting: input is dropped until it's heard from, so that
    /// a repeated Enter isn't typed into the new shell.
    retrying: bool,
    /// The settings the terminal has taken in, to take in those that change.
    theme: Theme,
    scrollback_lines: usize,
}

/// The menu a right click opens: where, and whether there's a selection to copy.
#[derive(Clone, Copy)]
struct ContextMenu {
    position: Point<Pixels>,
    can_copy: bool,
}

impl EventEmitter<Closed> for TerminalView {}
impl EventEmitter<OpenPath> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.find.as_ref().map_or(&self.focus, |find| &find.focus).clone()
    }
}

impl TerminalView {
    /// Starts a new session on machine, through the daemon of dir, in the directory of
    /// prev_session's shell if that's set and can be found.
    pub fn new(
        machine: Machine,
        dir: PathBuf,
        prev_session: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ghostty_vt::error::Result<Self> {
        Self::starting(
            machine,
            dir,
            StartIn {
                prev_session,
                ..StartIn::default()
            },
            window,
            cx,
        )
    }

    /// Starts a new session on machine, through the daemon of dir, in start_dir there.
    pub fn in_dir(
        machine: Machine,
        dir: PathBuf,
        start_dir: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ghostty_vt::error::Result<Self> {
        Self::starting(
            machine,
            dir,
            StartIn {
                dir: start_dir,
                ..StartIn::default()
            },
            window,
            cx,
        )
    }

    fn starting(
        machine: Machine,
        dir: PathBuf,
        start: StartIn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ghostty_vt::error::Result<Self> {
        let (cols, rows) = (80, 24);
        let mut term = Terminal::new(Options {
            cols,
            rows,
            // The history is limited by lines instead, as they're what the setting is in.
            max_scrollback: usize::MAX,
        })?;
        let settings = Settings::get(cx).clone();
        term.set_scrollback_max_lines(Some(settings.scrollback_lines))?;
        set_colors(&mut term)?;
        term.set_size_reports(true);
        term.set_default_cursor_blink(Some(true))?;

        let focus = cx.focus_handle();
        cx.on_focus(&focus, window, Self::restart_blink).detach();
        cx.observe_global::<Settings>(Self::settings_changed).detach();

        let mut this = Self {
            machine,
            dir,
            term,
            render: RenderState::new()?,
            rows: RowIterator::new()?,
            cells: CellIterator::new()?,
            keys: KeyEncoder::new()?,
            mouse_encoder: MouseEncoder::new()?,
            reported: None,
            commands: mpsc::unbounded_channel::<Command>().0,
            session: None,
            session_id: None,
            connection: None,
            restoring: false,
            entered: false,
            start,
            focus,
            find: None,
            title: None,
            cell: None,
            font_size: px(0.),
            shaped: HashMap::new(),
            resize: None,
            scroll: px(0.),
            cursor_blinks: false,
            blink_on: true,
            blink: Task::ready(()),
            scrollbar_drag: None,
            selector: Selector::new()?,
            selecting: false,
            mouse: Point::default(),
            autoscrolling: false,
            autoscroll: Task::ready(()),
            grid: Bounds::default(),
            link: None,
            menu: None,
            start_failed: None,
            retrying: false,
            theme: settings.theme,
            scrollback_lines: settings.scrollback_lines,
        };
        this.spawn_session(cx);
        Ok(this)
    }

    /// Starts the session on the machine, and takes in its events as they come.
    fn spawn_session(&mut self, cx: &mut Context<Self>) {
        let cols = self.term.cols().unwrap_or(80);
        let rows = self.term.rows().unwrap_or(24);
        let (commands, rx) = mpsc::unbounded_channel();
        let (tx, mut events) = mpsc::unbounded_channel();
        self.commands = commands;
        self.entered = false;
        let dir = self.dir.clone();
        let realm = self.machine.realm.clone();
        let start = self.start.clone();
        self.session = Some(crate::runtime().spawn(session::run(dir, realm, start, cols, rows, rx, tx)));
        cx.spawn(async move |this, cx| {
            while let Some(event) = events.recv().await {
                // Take in what's arrived since in one go, and draw once.
                let mut batch = vec![event];
                while let Ok(event) = events.try_recv() {
                    batch.push(event);
                }
                if this.update(cx, |view, cx| view.handle(batch, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Tries to start the session again, after it couldn't be started.
    fn retry(&mut self, cx: &mut Context<Self>) {
        self.start_failed = None;
        self.retrying = true;
        self.term.reset();
        self.shaped.clear();
        self.spawn_session(cx);
        cx.notify();
    }

    /// Closes the right-click menu, if it's open.
    pub fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    /// Takes in the theme and the history's length, as they're changed in the settings.
    fn settings_changed(&mut self, cx: &mut Context<Self>) {
        let settings = Settings::get(cx);
        let (theme, lines) = (settings.theme, settings.scrollback_lines);
        if lines != self.scrollback_lines {
            match self.term.set_scrollback_max_lines(Some(lines)) {
                Ok(_) => self.scrollback_lines = lines,
                Err(err) => eprintln!("set the scrollback to {lines} lines: {err:?}"),
            }
        }
        if theme != self.theme {
            match set_colors(&mut self.term) {
                Ok(()) => {
                    self.theme = theme;
                    // The rows were shaped in the old colors.
                    self.shaped.clear();
                }
                Err(err) => eprintln!("set the {} theme's colors: {err:?}", theme.label()),
            }
        }
        cx.notify();
    }

    /// Shows the cursor, to blink for a while from now on, while the terminal has focus.
    fn restart_blink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.blink_on = true;
        cx.notify();
        let started = Instant::now();
        self.blink = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK_INTERVAL).await;
                let done = started.elapsed() >= BLINK_TIMEOUT;
                let blinking = this.update_in(cx, |view, window, cx| {
                    let blinking = !done && view.focus.is_focused(window);
                    view.blink_on = !view.blink_on || !blinking;
                    if view.cursor_blinks {
                        cx.notify();
                    }
                    blinking
                });
                if !matches!(blinking, Ok(true)) {
                    break;
                }
            }
        });
    }

    /// Asks the machine whether closing the terminal would end something running in it; None once
    /// the session's over. If it can't tell, something is taken to be once a command was entered.
    pub fn check_running(&self) -> Option<RunningCheck> {
        self.session.as_ref().filter(|session| !session.is_finished())?;
        let (dir, realm, id) = (self.dir.clone(), self.machine.realm.clone(), self.session_id.clone());
        let busy = crate::runtime().spawn(async move { session::busy(&dir, &realm, &id?).await });
        let entered = self.entered;
        Some(Box::pin(async move { busy.await.ok().flatten().unwrap_or(entered) }))
    }

    /// Ends the session, and the shell with it, returning its task to wait for.
    pub fn terminate(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let _ = self.commands.send(Command::Terminate);
        self.session.take()
    }

    /// Whether the terminal has the keys, or its search does.
    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window) || self.find.as_ref().is_some_and(|find| find.focus.is_focused(window))
    }

    fn handle(&mut self, events: Vec<Event>, cx: &mut Context<Self>) {
        self.retrying = false;
        for event in events {
            match event {
                Event::Started(id) => self.session_id = Some(id),
                Event::Output(data) => self.term.vt_write(&data),
                Event::Reconnecting => {
                    self.connection = None;
                    self.restoring = true;
                    self.notice("Connection lost; reconnecting…");
                }
                Event::Restoring { history_gap } => {
                    self.connection = None;
                    self.restoring = true;
                    self.reported = None;
                    prepare_snapshot(&mut self.term);
                    if history_gap {
                        self.notice("Some output while disconnected is no longer kept.");
                        // The snapshot clears the screen: what's on it goes to the scrollback first.
                        let rows = self.term.rows().unwrap_or(0);
                        self.term.vt_write("\r\n".repeat(rows.into()).as_bytes());
                    }
                }
                Event::Connected(direct) => {
                    self.restoring = false;
                    self.connection = direct;
                }
                Event::Open(path) => cx.emit(OpenPath {
                    machine: self.machine.clone(),
                    path,
                }),
                Event::Exited(_) => {
                    cx.emit(Closed);
                    return;
                }
                Event::Displaced => {
                    self.connection = None;
                    self.notice("This session was opened elsewhere.");
                }
                Event::StartFailed(message) => {
                    self.notice(&message);
                    self.notice("Press Enter to retry, or Esc to close.");
                    self.start_failed = Some(message);
                }
                Event::Failed(message) => {
                    self.connection = None;
                    self.notice(&message);
                }
            }
        }
        self.answer_requests(cx);
        cx.notify();
    }

    /// Shows a message from the app on a line of its own.
    fn notice(&mut self, message: &str) {
        let text = format!("\x1b[0m\r\n\x1b[2m[deskconn] {message}\x1b[0m\r\n");
        self.term.vt_write(text.as_bytes());
    }

    /// Answers what the terminal's programs asked of it, and takes in what they told it.
    fn answer_requests(&mut self, cx: &mut Context<Self>) {
        let events: Vec<_> = self.term.events().collect();
        for event in events {
            match event {
                TermEvent::PtyWrite(data) => self.send(data),
                TermEvent::TitleChanged(title) => self.title = Some(title).filter(|title| !title.is_empty()),
                TermEvent::ClipboardWrite(write) => {
                    let text = write
                        .contents
                        .into_iter()
                        .find(|content| content.mime.starts_with("text/plain"));
                    if let Some(text) = text {
                        cx.write_to_clipboard(ClipboardItem::new_string(String::from_utf8_lossy(&text.data).into()));
                    }
                }
                _ => {}
            }
        }
    }

    /// Sends keys, pastes and mouse reports once the terminal is ready to encode them.
    fn send(&self, data: Vec<u8>) {
        if self.retrying || self.restoring {
            return;
        }
        let _ = self.commands.send(Command::Input(data));
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
            if event.keystroke.key == "escape" {
                cx.stop_propagation();
                return;
            }
        }
        // Only Enter and Esc themselves answer the prompt: with a modifier, they're another key.
        let m = &event.keystroke.modifiers;
        let plain = !(m.shift || m.control || m.alt || m.platform);
        if self.start_failed.is_some() {
            match event.keystroke.key.as_str() {
                "enter" if plain => self.retry(cx),
                "escape" if plain => cx.emit(Closed),
                _ => {}
            }
            cx.stop_propagation();
            return;
        }
        if self.retrying {
            // Esc still closes the tab, as it did before the retry, which ends the session starting.
            if plain && event.keystroke.key == "escape" {
                cx.emit(Closed);
            }
            cx.stop_propagation();
            return;
        }
        let bytes = self.keys.encode(&event.keystroke, &self.term);
        if !bytes.is_empty() {
            self.restart_blink(window, cx);
            self.term.scroll_viewport(ScrollViewport::Bottom);
            self.entered |= event.keystroke.key == "enter";
            self.send(bytes);
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn copy(&mut self, _: &Copy, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = selection::text(&self.term) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn open_find(&mut self, _: &FindText, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(find) = &mut self.find {
            find.replace_query = !find.query.is_empty();
            find.focus.focus(window, cx);
            cx.notify();
            return;
        }
        let Ok(find) = Find::new(&self.term, cx.focus_handle()) else {
            return;
        };
        find.focus.focus(window, cx);
        self.find = Some(find);
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn find_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else {
            return;
        };
        let key = &event.keystroke;
        let modifiers = &key.modifiers;
        cx.stop_propagation();
        match key.key.as_str() {
            "escape" => return self.close_find(window, cx),
            "enter" => find.submit_or_navigate(&self.term, !modifiers.shift),
            "up" | "down" => find.navigate(&self.term, key.key == "up"),
            "a" if modifiers.secondary(cx) => find.replace_query = !find.query.is_empty(),
            "backspace" => {
                if find.replace_query {
                    find.query.clear();
                } else if modifiers.control || modifiers.alt {
                    let prefix = find.query.trim_end().trim_end_matches(|c: char| !c.is_whitespace());
                    find.query.truncate(prefix.len());
                } else {
                    find.query.pop();
                }
                find.query_changed(&self.term);
            }
            _ => {
                let text = if (key.key == "v" && modifiers.secondary(cx)) || (key.key == "insert" && modifiers.shift) {
                    cx.read_from_clipboard().and_then(|item| item.text())
                } else if !modifiers.control && !modifiers.platform {
                    key.key_char.clone()
                } else {
                    None
                };
                if let Some(text) = text {
                    let text: String = text.chars().filter(|c| !c.is_control()).collect();
                    if !text.is_empty() {
                        if find.replace_query {
                            find.query.clear();
                        }
                        find.query.push_str(&text);
                        find.query_changed(&self.term);
                    }
                }
            }
        }
        cx.notify();
    }

    fn render_find(&self, find: &Find, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let focus = find.focus.clone();
        let focused = focus.is_focused(window);
        let button = |id, label, description| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .flex_none()
                .size(rems_from_px(28.))
                .text_size(rems_from_px(20.))
                .rounded_md()
                .hover(|button| button.bg(theme::tab_hover()))
                .tooltip(tooltip(description))
                .child(label)
        };
        div()
            .id("terminal-find")
            .track_focus(&focus)
            .on_key_down(cx.listener(Self::find_key_down))
            .flex()
            .items_center()
            .gap_2()
            .flex_none()
            .px_2()
            .py_1()
            .bg(theme::titlebar())
            .border_b_1()
            .border_color(theme::border())
            .text_sm()
            .text_color(theme::foreground())
            .child(
                div()
                    .id("terminal-find-query")
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .border_1()
                    .border_color(if focused { theme::muted() } else { theme::border() })
                    .rounded_md()
                    .cursor(CursorStyle::IBeam)
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| focus.focus(window, cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .when(focused && find.query.is_empty(), |input| {
                                input.child(div().w(px(1.)).h(rems_from_px(14.)).mr_1().bg(theme::foreground()))
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .when(find.query.is_empty(), |input| {
                                        input.text_color(theme::muted()).child("Find in terminal…")
                                    })
                                    .when(!find.query.is_empty(), |input| {
                                        input
                                            .when(focused && find.replace_query, |input| input.bg(theme::selection()))
                                            .child(find.query.clone())
                                    }),
                            )
                            .when(focused && !find.query.is_empty() && !find.replace_query, |input| {
                                input.child(div().flex_none().w(px(1.)).h(rems_from_px(14.)).bg(theme::foreground()))
                            }),
                    ),
            )
            .child(div().flex_none().text_sm().child(find.status()))
            .child(
                button("find-older", "↑", "Older match")
                    .text_size(rems_from_px(16.))
                    .on_click(cx.listener(|view, _, _, cx| {
                        if let Some(find) = &mut view.find {
                            find.navigate(&view.term, true);
                            cx.notify();
                        }
                    })),
            )
            .child(
                button("find-newer", "↓", "Newer match")
                    .text_size(rems_from_px(16.))
                    .on_click(cx.listener(|view, _, _, cx| {
                        if let Some(find) = &mut view.find {
                            find.navigate(&view.term, false);
                            cx.notify();
                        }
                    })),
            )
            .child(
                button("find-close", "×", "Close search").on_click(cx.listener(|view, _, window, cx| {
                    view.close_find(window, cx);
                })),
            )
    }

    /// Selects all there is, the scrollback with the screen, to copy; on Linux it's offered for a
    /// middle click to paste, as any selection is.
    fn select_all(&mut self, _: &SelectAll, _window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(Some(all)) = self.term.select_all() {
            let _ = self.term.set_selection(Some(&all));
        }
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if let Some(text) = selection::text(&self.term) {
            cx.write_to_primary(ClipboardItem::new_string(text));
        }
        cx.notify();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.paste_text(text, window, cx);
        }
    }

    /// Forgets the scrollback, and brings the cursor's line, usually the prompt, to the top. A
    /// full-screen program keeps its screen.
    fn clear(&mut self, _: &Clear, _window: &mut Window, cx: &mut Context<Self>) {
        self.term.scroll_viewport(ScrollViewport::Bottom);
        let alternate = self
            .term
            .active_screen()
            .is_ok_and(|screen| screen == Screen::Alternate);
        let row = self.term.cursor_y().unwrap_or(0);
        if !alternate && row > 0 {
            // Scroll the lines above the cursor away, and follow them up.
            self.term.vt_write(format!("\x1b[{row}S\x1b[{row}A").as_bytes());
        }
        self.term.vt_write(b"\x1b[3J");
        cx.notify();
    }

    /// Resets the terminal as if it had just started, and has the program draw itself again on
    /// it, as Ctrl+L does.
    fn reset(&mut self, _: &Reset, _window: &mut Window, cx: &mut Context<Self>) {
        self.term.reset();
        self.shaped.clear();
        self.send(b"\x0c".to_vec());
        cx.notify();
    }

    fn open_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.menu = Some(ContextMenu {
            position,
            can_copy: self.term.selection().is_ok_and(|selection| selection.is_some()),
        });
        cx.notify();
    }

    fn render_menu(&self, menu: ContextMenu, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shortcut = |action: &dyn gpui::Action| -> Option<SharedString> {
            let binding = window.highest_precedence_binding_for_action_in(action, &self.focus)?;
            let keys: Vec<_> = binding.keystrokes().iter().map(shortcut_label).collect();
            Some(keys.join(" ").into())
        };
        let item = |id: &'static str, label: &'static str, shortcut: Option<SharedString>, enabled: bool| {
            div()
                .id(id)
                .flex()
                .justify_between()
                .gap_6()
                .px_3()
                .py_1p5()
                .rounded_md()
                .text_sm()
                .when(enabled, |item| {
                    item.text_color(theme::foreground())
                        .hover(|item| item.bg(theme::tab_hover()))
                })
                .when(!enabled, |item| item.text_color(theme::muted().opacity(0.6)))
                .child(label)
                .children(shortcut.map(|keys| div().text_color(theme::muted()).child(keys)))
        };
        let copy = item("copy", "Copy", shortcut(&Copy), menu.can_copy);
        let paste = item("paste", "Paste", shortcut(&Paste), true);
        let select_all = item("select-all", "Select All", shortcut(&SelectAll), true);
        let find = item("find", "Find…", shortcut(&FindText), true);
        let clear = item("clear", "Clear", shortcut(&Clear), true);
        let reset = item("reset", "Reset", shortcut(&Reset), true);
        let settings = item("settings", "Settings…", shortcut(&OpenSettings), true);
        deferred(
            anchored()
                .position(menu.position)
                .snap_to_window_with_margin(px(8.))
                .child(
                    div()
                        .id("terminal-menu")
                        .occlude()
                        .min_w(rems_from_px(200.))
                        .p_1()
                        .bg(theme::titlebar())
                        .border_1()
                        .border_color(theme::border())
                        .rounded_lg()
                        .shadow_lg()
                        .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                            view.menu = None;
                            cx.notify();
                        }))
                        .child(copy.when(menu.can_copy, |item| {
                            item.on_click(cx.listener(|view, _, window, cx| {
                                view.menu = None;
                                view.copy(&Copy, window, cx);
                            }))
                        }))
                        .child(paste.on_click(cx.listener(|view, _, window, cx| {
                            view.menu = None;
                            view.paste(&Paste, window, cx);
                        })))
                        .child(find.on_click(cx.listener(|view, _, window, cx| {
                            view.open_find(&FindText, window, cx);
                        })))
                        .child(select_all.on_click(cx.listener(|view, _, window, cx| {
                            view.menu = None;
                            view.select_all(&SelectAll, window, cx);
                        })))
                        .child(div().my_1().h(px(1.)).bg(theme::border()))
                        .child(clear.on_click(cx.listener(|view, _, window, cx| {
                            view.menu = None;
                            view.clear(&Clear, window, cx);
                        })))
                        .child(reset.on_click(cx.listener(|view, _, window, cx| {
                            view.menu = None;
                            view.reset(&Reset, window, cx);
                        })))
                        .child(div().my_1().h(px(1.)).bg(theme::border()))
                        .child(settings.on_click(cx.listener(|view, _, window, cx| {
                            view.menu = None;
                            window.dispatch_action(Box::new(OpenSettings), cx);
                        }))),
                ),
        )
    }

    /// Pastes what's selected, here or in another app, as a middle click does on Linux.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn paste_primary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_primary().and_then(|item| item.text()) {
            self.paste_text(text, window, cx);
        }
    }

    fn paste_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let bracketed = self.term.mode(Mode::BRACKETED_PASTE).unwrap_or(false);
        let mut data = text.into_bytes();
        // Room for the brackets around it.
        let mut encoded = vec![0; data.len() + 16];
        let Ok(n) = ghostty_vt::paste::encode(&mut data, bracketed, &mut encoded) else {
            return;
        };
        encoded.truncate(n);
        self.restart_blink(window, cx);
        self.term.scroll_viewport(ScrollViewport::Bottom);
        self.entered = true;
        self.send(encoded);
        cx.notify();
    }

    fn scroll_wheel(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(cell) = self.cell else { return };
        let reporting = self.reports_mouse(event.modifiers);
        self.scroll += match event.delta {
            // A notch of the wheel scrolls three lines here, but it's a single step to a program.
            ScrollDelta::Lines(lines) if reporting => cell.height * (lines.y / WHEEL_LINES),
            delta => delta.pixel_delta(cell.height).y,
        };
        let lines = (self.scroll / cell.height) as i32;
        if lines == 0 {
            return;
        }
        self.scroll -= cell.height * lines as f32;
        if reporting {
            let wheel = if lines > 0 { Button::Four } else { Button::Five };
            for _ in 0..lines.unsigned_abs() {
                self.report(Action::Press, Some(wheel), event.position, event.modifiers);
            }
            return;
        }
        let alternate = self
            .term
            .active_screen()
            .is_ok_and(|screen| screen == Screen::Alternate);
        let cursor_keys = self.term.mode(Mode::DECCKM).unwrap_or(false);
        // Full-screen programs scroll with the arrow keys. So do programs such as less, as git runs
        // it, on the normal screen, once the view has nowhere further to scroll: they ask for the
        // application cursor keys, as a shell at its prompt mostly doesn't.
        let arrows = if alternate {
            self.term.mode(Mode::ALT_SCROLL).unwrap_or(false)
        } else {
            cursor_keys && !self.can_scroll(lines)
        };
        if arrows {
            let prefix: &[u8] = if cursor_keys { b"\x1bO" } else { b"\x1b[" };
            let key = if lines > 0 { b'A' } else { b'B' };
            let data = (0..lines.unsigned_abs())
                .flat_map(|_| prefix.iter().copied().chain([key]))
                .collect();
            self.send(data);
        } else {
            self.term.scroll_viewport(ScrollViewport::Delta(-lines as isize));
            cx.notify();
        }
    }

    /// Whether the view can scroll back, for lines above 0, or forward, for lines below.
    fn can_scroll(&self, lines: i32) -> bool {
        let Ok(bar) = self.term.scrollbar() else {
            return false;
        };
        if lines > 0 {
            bar.offset > 0
        } else {
            bar.offset + bar.len < bar.total
        }
    }

    /// Where position, in the window, is on the grid; the cell is the nearest one when it's off
    /// the grid.
    fn grid_position(&self, position: Point<Pixels>) -> Option<GridPosition> {
        let cell = self.cell?;
        let (cols, rows) = (self.term.cols().ok()?, self.term.rows().ok()?);
        let x = (position.x - self.grid.left()) / cell.width;
        let y = (position.y - self.grid.top()) / cell.height;
        Some(GridPosition {
            x: f64::from(x) * UNIT,
            y: f64::from(y) * UNIT,
            cell: PointCoordinate {
                x: (x.max(0.) as u16).min(cols - 1),
                y: (y.max(0.) as u32).min(u32::from(rows) - 1),
            },
        })
    }

    /// Opens the link clicked with the key for it held, or starts selecting.
    /// Whether the mouse goes to the program, as it asked; Shift keeps it for selecting.
    fn reports_mouse(&self, modifiers: Modifiers) -> bool {
        !modifiers.shift && self.term.is_mouse_tracking().unwrap_or(false)
    }

    /// Sends the program a mouse event at position, in the window.
    fn report(&mut self, action: Action, button: Option<Button>, position: Point<Pixels>, modifiers: Modifiers) {
        let Some(cell) = self.cell else { return };
        let at = point(
            (position.x - self.grid.left()) / cell.width,
            (position.y - self.grid.top()) / cell.height,
        );
        let bytes = self
            .mouse_encoder
            .encode(&self.term, action, button, modifiers, at, cell);
        if !bytes.is_empty() {
            self.send(bytes);
        }
    }

    /// Gives the press to the program that takes the mouse; or, for the terminal, opens the link
    /// clicked with the key for it held, starts selecting, pastes what's selected on Linux, or
    /// opens the menu.
    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        // The program doesn't get the click that opens a link.
        let opens_link = event.button == MouseButton::Left && self.link.is_some();
        if !opens_link && self.reports_mouse(event.modifiers) {
            if let Some(button) = mouse::button(event.button) {
                self.reported = Some(event.button);
                self.report(Action::Press, Some(button), event.position, event.modifiers);
            }
            return;
        }
        match event.button {
            MouseButton::Left => {}
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            MouseButton::Middle => return self.paste_primary(window, cx),
            MouseButton::Right => return self.open_menu(event.position, window, cx),
            _ => return,
        }
        let Some(at) = self.grid_position(event.position) else {
            return;
        };
        if event.modifiers.secondary(cx)
            && let Some(link) = selection::link_at(&self.term, at.cell)
        {
            cx.open_url(&link.url);
            return;
        }
        self.selecting = true;
        self.mouse = event.position;
        let _ = self.selector.press(&self.term, at);
        cx.notify();
    }

    fn mouse_move(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(button) = self.reported {
            self.report(Action::Motion, mouse::button(button), position, modifiers);
            return;
        }
        if !self.selecting && self.reports_mouse(modifiers) && self.grid.contains(&position) {
            // For programs that follow the mouse even with no button pressed.
            self.report(Action::Motion, None, position, modifiers);
        }
        if !self.selecting {
            self.hover(position, modifiers, cx);
            return;
        }
        self.mouse = position;
        let Some(at) = self.grid_position(position) else {
            return;
        };
        let _ = self.selector.drag(&self.term, at);
        if !self.autoscrolling && self.selector.autoscroll(&self.term) != Autoscroll::None {
            self.autoscrolling = true;
            let since = Instant::now();
            self.autoscroll = cx.spawn_in(window, async move |this, cx| {
                // The part of a row it has yet to scroll.
                let mut owed = 0.;
                loop {
                    cx.background_executor().timer(AUTOSCROLL_INTERVAL).await;
                    let going = this.update_in(cx, |view, window, cx| view.autoscroll(since, &mut owed, window, cx));
                    if !matches!(going, Ok(true)) {
                        break;
                    }
                }
            });
        }
        cx.notify();
    }

    /// Scrolls the way the selection is dragged, while it's past the top or bottom, the faster the
    /// further past and the longer it's held there; returns whether it goes on.
    fn autoscroll(&mut self, since: Instant, owed: &mut f32, window: &Window, cx: &mut Context<Self>) -> bool {
        let direction = self.selector.autoscroll(&self.term);
        self.autoscrolling = self.selecting && direction != Autoscroll::None;
        let (true, Some(at), Some(cell), Ok(rows)) = (
            self.autoscrolling,
            self.grid_position(self.mouse),
            self.cell,
            self.term.rows(),
        ) else {
            return self.autoscrolling;
        };
        let top = self.grid.top();
        let bottom = top + cell.height * f32::from(rows);
        let (past, room) = match direction {
            Autoscroll::Up => (top - self.mouse.y, top),
            _ => (self.mouse.y - bottom, window.viewport_size().height - bottom),
        };
        let nearness = past.max(px(0.)) / room.max(cell.height);
        let speed = (AUTOSCROLL_MIN_SPEED + AUTOSCROLL_EDGE_SPEED * nearness) * (1. + since.elapsed().as_secs_f32());
        *owed += speed.min(AUTOSCROLL_MAX_SPEED) * AUTOSCROLL_INTERVAL.as_secs_f32();
        let rows = owed.floor();
        *owed -= rows;
        if rows > 0. {
            let _ = self.selector.tick(&self.term, at, rows as u32);
            cx.notify();
        }
        true
    }

    /// Ends selecting, and on Linux offers what's selected for a middle click to paste.
    fn mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if self.reported == Some(event.button) {
            self.reported = None;
            self.report(
                Action::Release,
                mouse::button(event.button),
                event.position,
                event.modifiers,
            );
            return;
        }
        let position = event.position;
        if event.button != MouseButton::Left || !std::mem::take(&mut self.selecting) {
            return;
        }
        if let Some(at) = self.grid_position(position) {
            let _ = self.selector.release(&self.term, at);
        }
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if let Some(text) = selection::text(&self.term) {
            cx.write_to_primary(ClipboardItem::new_string(text));
        }
        cx.notify();
    }

    /// Underlines the link under the mouse while the key to open it is held.
    fn hover(&mut self, position: Point<Pixels>, modifiers: Modifiers, cx: &mut Context<Self>) {
        let link = self
            .grid_position(position)
            .filter(|_| modifiers.secondary(cx) && self.grid.contains(&position))
            .and_then(|at| selection::link_at(&self.term, at.cell));
        if link != self.link {
            self.link = link;
            cx.notify();
        }
    }

    /// Starts dragging the scrollbar's thumb from y: where it's grabbed, or from its middle,
    /// moved there, when the track is clicked.
    fn grab_scrollbar(&mut self, bar: Scrollbar, y: Pixels, cx: &mut Context<Self>) {
        let grab = if bar.thumb.top() <= y && y <= bar.thumb.bottom() {
            y - bar.thumb.top()
        } else {
            bar.thumb.size.height / 2.
        };
        self.scrollbar_drag = Some((grab, bar));
        self.drag_scrollbar(y, cx);
    }

    /// Scrolls to where the thumb, dragged to y, is on the track.
    fn drag_scrollbar(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let Some((grab, bar)) = self.scrollbar_drag else {
            return;
        };
        let room = bar.track.size.height - bar.thumb.size.height;
        let fraction = if room > px(0.) {
            ((y - grab - bar.track.top()) / room).clamp(0., 1.)
        } else {
            1.
        };
        let row = (fraction * bar.rows as f32).round() as usize;
        self.term.scroll_viewport(ScrollViewport::Row(row));
        cx.notify();
    }

    /// Sizes the terminal to fit bounds, with cells of cell. The shell hears of a new size once it
    /// has settled, so that dragging the window's edge doesn't make it redraw at every step.
    fn fit(&mut self, bounds: Bounds<Pixels>, font_size: Pixels, cell: Size<Pixels>, cx: &mut Context<Self>) {
        self.grid = bounds;
        if (self.cell, self.font_size) != (Some(cell), font_size) {
            (self.cell, self.font_size) = (Some(cell), font_size);
            self.shaped.clear();
        }
        let cols = ((bounds.size.width / cell.width) as u16).max(2);
        let rows = ((bounds.size.height / cell.height) as u16).max(1);
        if (Ok(cols), Ok(rows)) == (self.term.cols(), self.term.rows()) {
            return;
        }
        let (width, height) = (f32::from(cell.width) as u32, f32::from(cell.height) as u32);
        if self.term.resize(cols, rows, width, height).is_ok() {
            self.resize = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(RESIZE_DELAY).await;
                let _ = this.update(cx, |view, _| view.commands.send(Command::Resize { cols, rows }));
            }));
        }
    }

    /// Lays out what's on screen, for paint. Rows that haven't changed keep their shaped text.
    fn layout(
        &mut self,
        bounds: Bounds<Pixels>,
        font_size: Pixels,
        cell: Size<Pixels>,
        focused: bool,
        window: &mut Window,
    ) -> ghostty_vt::error::Result<Layout> {
        let scrollbar = self.scrollbar(bounds, window);
        let link = self.link_underline(bounds, cell);
        let matches = self
            .find
            .as_mut()
            .and_then(|find| {
                let matches = find.highlights(&self.term).ok();
                if find.needs_frame() {
                    window.request_animation_frame();
                }
                matches
            })
            .unwrap_or_default();
        let snapshot = self.render.update(&self.term)?;
        if snapshot.dirty()? == Dirty::Full {
            self.shaped.clear();
        }
        let colors = snapshot.colors()?;
        let cursor = snapshot.cursor()?;
        self.cursor_blinks = cursor.blinking;
        let at = |row: u16, col: u16| bounds.origin + point(cell.width * f32::from(col), cell.height * f32::from(row));

        let mut layout = Layout {
            line_height: cell.height,
            rows: Vec::new(),
            cursor: None,
            selections: Vec::new(),
            matches: Vec::new(),
            link,
            scrollbar,
            scrollbar_hitbox: None,
            hitbox: None,
            pointing: self.link.is_some(),
            reporting: self.term.is_mouse_tracking().unwrap_or(false),
        };
        // A blinking cursor is hidden every other interval, while the terminal has focus.
        let shown = cursor.visible && (!cursor.blinking || !focused || self.blink_on);
        let mut shaped = HashMap::with_capacity(self.shaped.len());
        let mut rows = self.rows.update(&snapshot)?;
        let mut y = 0;
        while let Some(row) = rows.next() {
            let id = row.id()?;
            let line = match self.shaped.remove(&id).filter(|_| !row.dirty().unwrap_or(true)) {
                Some(line) => line,
                None => Rc::new(shape_row(
                    &mut self.cells.update(row)?,
                    &colors,
                    font_size,
                    cell,
                    window,
                )?),
            };
            layout.rows.push((at(y, 0), line.clone()));
            if let Some(selected) = row.selection()? {
                let cells = f32::from(selected.end_x.saturating_sub(selected.start_x) + 1);
                layout.selections.push(Bounds::new(
                    at(y, selected.start_x),
                    size(cell.width * cells, cell.height),
                ));
            }
            shaped.insert(id, line);

            if let Some(position) = cursor.viewport.filter(|position| shown && position.y == y) {
                let x = if position.at_wide_tail {
                    position.x.saturating_sub(1)
                } else {
                    position.x
                };
                let mut cells = self.cells.update(row)?;
                cells.select(x)?;
                let wide = cells.raw_cell()?.wide()? == CellWide::Wide;
                let origin = at(y, x);
                let width = if wide { cell.width * 2. } else { cell.width };
                let color = colors.cursor.unwrap_or(colors.foreground);
                layout.cursor = Some(match cursor.visual_style {
                    CursorVisualStyle::Block if focused => {
                        // The character under the cursor, in the background's color.
                        let style = cells.style()?;
                        let mut text = String::new();
                        cells.graphemes_utf8(&mut text)?;
                        let look = Look {
                            fg: theme::to_hsla(colors.background),
                            bold: style.bold,
                            italic: style.italic,
                            underline: Underline::None,
                            strike: false,
                        };
                        let glyph = Segment {
                            col: x,
                            cells: 1 + u16::from(wide),
                            wide,
                            look,
                            text,
                        }
                        .shape(font_size, cell, window);
                        Cursor {
                            quad: fill(Bounds::new(origin, size(width, cell.height)), theme::to_hsla(color)),
                            glyph: glyph.map(|glyph| (origin, glyph)),
                        }
                    }
                    CursorVisualStyle::Bar => Cursor {
                        quad: fill(Bounds::new(origin, size(px(2.), cell.height)), theme::to_hsla(color)),
                        glyph: None,
                    },
                    CursorVisualStyle::Underline => Cursor {
                        quad: fill(
                            Bounds::new(origin + point(px(0.), cell.height - px(2.)), size(width, px(2.))),
                            theme::to_hsla(color),
                        ),
                        glyph: None,
                    },
                    _ => Cursor {
                        quad: outline(
                            Bounds::new(origin, size(width, cell.height)),
                            theme::to_hsla(color),
                            gpui::BorderStyle::Solid,
                        ),
                        glyph: None,
                    },
                });
            }
            y += 1;
        }
        let cols = self.term.cols()?;
        for (start, end, active) in matches {
            for row in start.y..=end.y {
                let left = if row == start.y { start.x } else { 0 };
                let right = if row == end.y { end.x + 1 } else { cols };
                layout.matches.push((
                    Bounds::new(
                        at(row as u16, left),
                        size(cell.width * f32::from(right - left), cell.height),
                    ),
                    active,
                ));
            }
        }
        self.shaped = shaped;
        snapshot.clean()?;
        Ok(layout)
    }

    /// The underline of the link under the mouse, row by row.
    fn link_underline(&self, bounds: Bounds<Pixels>, cell: Size<Pixels>) -> Vec<Bounds<Pixels>> {
        let (Some(link), Ok(cols)) = (&self.link, self.term.cols()) else {
            return Vec::new();
        };
        (link.start.y..=link.end.y)
            .map(|y| {
                let first = if y == link.start.y { link.start.x } else { 0 };
                let last = if y == link.end.y { link.end.x } else { cols - 1 };
                let origin =
                    bounds.origin + point(cell.width * f32::from(first), cell.height * (y + 1) as f32 - px(2.));
                Bounds::new(origin, size(cell.width * f32::from(last - first + 1), px(1.)))
            })
            .collect()
    }

    /// The scrollbar, in the padding right of bounds, when there's scrollback to scroll through.
    fn scrollbar(&self, bounds: Bounds<Pixels>, window: &Window) -> Option<Scrollbar> {
        let width = to_pixels(SCROLLBAR_WIDTH, window);
        let bar = self.term.scrollbar().ok()?;
        let rows = bar.total.saturating_sub(bar.len);
        if rows == 0 {
            return None;
        }
        // Kept off the bottom edge, where the window's corner is rounded.
        let track = Bounds::new(
            point(bounds.right() + px(1.), bounds.top()),
            size(width, bounds.size.height - px(6.)),
        );
        let track_height = f32::from(track.size.height);
        let height = (track_height * bar.len as f32 / bar.total as f32)
            .max(f32::from(to_pixels(SCROLLBAR_MIN_THUMB, window)))
            .min(track_height);
        let top = track.top() + px((track_height - height) * bar.offset as f32 / rows as f32);
        Some(Scrollbar {
            // All of the padding beside the grid, from top to bottom, so that the thumb can be
            // grabbed at the very edge and corner of the screen when the window is maximized.
            target: Bounds::from_corners(
                point(bounds.right(), bounds.top() - to_pixels(PADDING_TOP, window)),
                point(bounds.right() + to_pixels(PADDING, window), bounds.bottom()),
            ),
            track,
            thumb: Bounds::new(point(track.left(), top), size(width, px(height))),
            rows,
        })
    }
}

/// Shapes a row's text, and lays out the backgrounds that differ from the terminal's.
fn shape_row(
    cells: &mut CellIteration<'_>,
    colors: &Colors,
    font_size: Pixels,
    cell: Size<Pixels>,
    window: &mut Window,
) -> ghostty_vt::error::Result<ShapedRow> {
    let default_fg = theme::to_hsla(colors.foreground);
    let default_bg = theme::to_hsla(colors.background);
    let at = |col: u16| point(cell.width * f32::from(col), px(0.));
    let mut row = ShapedRow {
        backgrounds: Vec::new(),
        lines: Vec::new(),
    };
    let mut segment: Option<Segment> = None;
    let mut text = String::new();
    let mut x = 0;
    while let Some(c) = cells.next() {
        let col = x;
        x += 1;
        let width = match c.raw_cell()?.wide()? {
            CellWide::SpacerTail | CellWide::SpacerHead => continue,
            CellWide::Wide => 2,
            _ => 1,
        };
        let style = c.style()?;
        // Bold text of a normal ANSI color is drawn in its bright variant.
        let fg = match style.fg_color {
            StyleColor::Palette(i) if style.bold && i.0 < 8 => Some(colors.palette[i.0 as usize + 8]),
            _ => c.fg_color()?,
        };
        let mut fg = fg.map_or(default_fg, theme::to_hsla);
        let mut bg = c.bg_color()?.map_or(default_bg, theme::to_hsla);
        if style.faint {
            fg = fg.opacity(0.66);
        }
        if style.inverse {
            std::mem::swap(&mut fg, &mut bg);
        }
        if style.invisible {
            fg = bg;
        }

        if bg != default_bg {
            let bounds = Bounds::new(at(col), size(cell.width * f32::from(width), cell.height));
            match row.backgrounds.last_mut() {
                Some((last, color)) if *color == bg && last.top_right() == bounds.origin => {
                    last.size.width += bounds.size.width;
                }
                _ => row.backgrounds.push((bounds, bg)),
            }
        }

        text.clear();
        c.graphemes_utf8(&mut text)?;
        if text.is_empty() {
            text.push(' ');
        }
        let look = Look {
            fg,
            bold: style.bold,
            italic: style.italic,
            underline: style.underline,
            strike: style.strikethrough,
        };
        let continues = segment
            .as_ref()
            .is_some_and(|s| s.col + s.cells == col && s.look == look && width == 1 && !s.wide);
        if !continues {
            if let Some(done) = segment.take() {
                row.lines
                    .extend(done.shape(font_size, cell, window).map(|line| (at(done.col), line)));
            }
            segment = Some(Segment {
                col,
                cells: 0,
                wide: width == 2,
                look,
                text: String::new(),
            });
        }
        let s = segment.as_mut().expect("a segment was just started");
        s.text.push_str(&text);
        s.cells += width;
    }
    if let Some(done) = segment {
        row.lines
            .extend(done.shape(font_size, cell, window).map(|line| (at(done.col), line)));
    }
    Ok(row)
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(find) = &mut self.find {
            find.advance(&self.term);
        }
        let view = cx.entity();
        let painted = view.clone();
        let focused = self.focus.is_focused(window);
        let grid = div()
            .id("terminal")
            .track_focus(&self.focus)
            .key_context("Terminal")
            .on_key_down(cx.listener(Self::key_down))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::clear))
            .on_action(cx.listener(Self::reset))
            .on_modifiers_changed(cx.listener(|view, event: &ModifiersChangedEvent, window, cx| {
                view.hover(window.mouse_position(), event.modifiers, cx)
            }))
            .on_scroll(cx.listener(Self::scroll_wheel))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| view.focus.focus(window, cx)),
            )
            .flex_1()
            .min_h_0()
            .w_full()
            .px(PADDING)
            .pt(PADDING_TOP)
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let font_size = font_size(cx);
                        let cell = cell_size(font_size, window);
                        let mut layout = view.update(cx, |view, cx| {
                            view.fit(bounds, font_size, cell, cx);
                            view.layout(bounds, font_size, cell, focused, window).ok()
                        })?;
                        layout.hitbox = Some(window.insert_hitbox(bounds, HitboxBehavior::Normal));
                        layout.scrollbar_hitbox = layout
                            .scrollbar
                            .map(|bar| window.insert_hitbox(bar.target, HitboxBehavior::BlockMouse));
                        Some(layout)
                    },
                    move |_bounds, layout, window, cx| {
                        if let Some(layout) = layout {
                            layout.paint(&painted, window, cx);
                        }
                    },
                )
                .size_full(),
            )
            .children(self.menu.map(|menu| self.render_menu(menu, window, cx)));
        div()
            .id("terminal-view")
            .key_context("TerminalView")
            .on_action(cx.listener(Self::open_find))
            .size_full()
            .flex()
            .flex_col()
            .children(self.find.as_ref().map(|find| self.render_find(find, window, cx)))
            .child(grid)
    }
}

/// The size of a cell in the terminal's font, at font_size.
fn cell_size(font_size: Pixels, window: &Window) -> Size<Pixels> {
    let text = window.text_system();
    let font_id = text.resolve_font(&terminal_font());
    let width = text
        .advance(font_id, font_size, 'm')
        .map_or(font_size * 0.6, |advance| advance.width);
    size(width, (font_size * LINE_HEIGHT).round())
}

/// JetBrains Mono, which the app brings along, so that it looks the same everywhere.
const FONT_FAMILY: &str = "JetBrains Mono";

/// The fonts of the terminal, to register with GPUI's text system.
pub fn fonts() -> Vec<Cow<'static, [u8]>> {
    vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/JetBrainsMono-Italic.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/JetBrainsMono-BoldItalic.ttf")),
    ]
}

fn terminal_font() -> Font {
    gpui::font(FONT_FAMILY)
}

/// What's on screen, ready to paint.
struct Layout {
    line_height: Pixels,
    rows: Vec<(Point<Pixels>, Rc<ShapedRow>)>,
    cursor: Option<Cursor>,
    /// What's selected, row by row.
    selections: Vec<Bounds<Pixels>>,
    matches: Vec<(Bounds<Pixels>, bool)>,
    link: Vec<Bounds<Pixels>>,
    scrollbar: Option<Scrollbar>,
    scrollbar_hitbox: Option<Hitbox>,
    /// The grid, for the mouse.
    hitbox: Option<Hitbox>,
    /// Whether the mouse is on a link to open.
    pointing: bool,
    /// Whether a program takes the mouse.
    reporting: bool,
}

/// The scrollbar's track and thumb, where it can be grabbed, and how many rows there are to scroll
/// through.
#[derive(Clone, Copy)]
struct Scrollbar {
    track: Bounds<Pixels>,
    target: Bounds<Pixels>,
    thumb: Bounds<Pixels>,
    rows: u64,
}

/// A row's backgrounds and text, placed from the row's origin.
struct ShapedRow {
    backgrounds: Vec<(Bounds<Pixels>, Hsla)>,
    lines: Vec<(Point<Pixels>, ShapedLine)>,
}

/// The cursor, and the character it covers when it's a block.
struct Cursor {
    quad: PaintQuad,
    glyph: Option<(Point<Pixels>, ShapedLine)>,
}

impl Layout {
    fn paint(self, view: &Entity<TerminalView>, window: &mut Window, cx: &mut App) {
        let line_height = self.line_height;
        for (origin, row) in &self.rows {
            for (bounds, color) in &row.backgrounds {
                window.paint_quad(fill(Bounds::new(*origin + bounds.origin, bounds.size), *color));
            }
        }
        for bounds in &self.selections {
            window.paint_quad(fill(*bounds, theme::selection()));
        }
        for (bounds, active) in self.matches {
            window.paint_quad(fill(bounds, hsla(0.12, 1., 0.5, if active { 0.65 } else { 0.30 })));
        }
        for (origin, row) in &self.rows {
            for (at, line) in &row.lines {
                let _ = line.paint(*origin + *at, line_height, TextAlign::Left, None, window, cx);
            }
        }
        if let Some(cursor) = self.cursor {
            window.paint_quad(cursor.quad);
            if let Some((origin, glyph)) = cursor.glyph {
                let _ = glyph.paint(origin, line_height, TextAlign::Left, None, window, cx);
            }
        }
        for bounds in self.link {
            window.paint_quad(fill(bounds, theme::foreground()));
        }
        if let Some(hitbox) = self.hitbox {
            let cursor = if self.pointing {
                CursorStyle::PointingHand
            } else if self.reporting {
                CursorStyle::Arrow
            } else {
                CursorStyle::IBeam
            };
            window.set_cursor_style(cursor, &hitbox);
            handle_mouse(hitbox, view, window);
        }
        if let (Some(bar), Some(hitbox)) = (self.scrollbar, self.scrollbar_hitbox) {
            paint_scrollbar(bar, hitbox, view, window, cx);
        }
    }
}

/// Lets the mouse select text and open links on the grid. Once it's down, dragging goes on wherever
/// the mouse goes, until it's let go.
fn handle_mouse(hitbox: Hitbox, view: &Entity<TerminalView>, window: &mut Window) {
    let pressed = view.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if !phase.bubble() || !hitbox.is_hovered(window) {
            return;
        }
        pressed.update(cx, |view, cx| view.mouse_down(event, window, cx));
        cx.stop_propagation();
    });
    let moved = view.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if phase.bubble() {
            moved.update(cx, |view, cx| {
                view.mouse_move(event.position, event.modifiers, window, cx)
            });
        }
    });
    let released = view.clone();
    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
        if phase.bubble() {
            released.update(cx, |view, cx| view.mouse_up(event, cx));
        }
    });
}

/// Paints the scrollbar, and lets its thumb be dragged, or the track clicked to scroll there.
fn paint_scrollbar(bar: Scrollbar, hitbox: Hitbox, view: &Entity<TerminalView>, window: &mut Window, cx: &mut App) {
    let dragging = view.read(cx).scrollbar_drag.is_some();
    let opacity = if dragging {
        0.5
    } else if hitbox.is_hovered(window) {
        0.35
    } else {
        0.2
    };
    window.paint_quad(fill(bar.thumb, hsla(0., 0., 1., opacity)).corner_radii(bar.thumb.size.width / 2.));

    let grabbed = view.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase.bubble() && event.button == MouseButton::Left && hitbox.is_hovered(window) {
            grabbed.update(cx, |view, cx| view.grab_scrollbar(bar, event.position.y, cx));
            cx.stop_propagation();
        }
    });
    if dragging {
        // The drag goes on wherever the mouse goes, until it's let go.
        let dragged = view.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            if phase.bubble() {
                dragged.update(cx, |view, cx| view.drag_scrollbar(event.position.y, cx));
            }
        });
        let released = view.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase.bubble() && event.button == MouseButton::Left {
                released.update(cx, |view, cx| {
                    view.scrollbar_drag = None;
                    cx.notify();
                });
            }
        });
    }
}

/// How a run of cells is drawn.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    fg: Hsla,
    bold: bool,
    italic: bool,
    underline: Underline,
    strike: bool,
}

/// Cells next to each other on a row, drawn alike.
struct Segment {
    col: u16,
    cells: u16,
    /// A wide character, which has a segment of its own.
    wide: bool,
    look: Look,
    text: String,
}

impl Segment {
    /// The segment shaped, unless there's nothing to draw.
    fn shape(&self, font_size: Pixels, cell: Size<Pixels>, window: &mut Window) -> Option<ShapedLine> {
        let look = self.look;
        let decorated = look.underline != Underline::None || look.strike;
        if self.text.trim().is_empty() && !decorated {
            return None;
        }
        let mut font = terminal_font();
        if look.bold {
            font.weight = FontWeight::BOLD;
        }
        if look.italic {
            font.style = FontStyle::Italic;
        }
        let run = TextRun {
            len: self.text.len(),
            font,
            color: look.fg,
            background_color: None,
            underline: (look.underline != Underline::None).then_some(UnderlineStyle {
                thickness: px(1.),
                color: Some(look.fg),
                wavy: look.underline == Underline::Curly,
            }),
            strikethrough: look.strike.then_some(StrikethroughStyle {
                thickness: px(1.),
                color: Some(look.fg),
            }),
        };
        // Glyphs from fallback fonts are kept to the grid, but for wide characters.
        let force_width = (!self.wide).then_some(cell.width);
        Some(
            window
                .text_system()
                .shape_line(self.text.clone().into(), font_size, &[run], force_width),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restoring_a_snapshot_replaces_keyboard_modes() {
        let mut term = Terminal::new(Options::default()).unwrap();
        let mut keys = KeyEncoder::new().unwrap();
        let ctrl_c = gpui::Keystroke::parse("ctrl-c").unwrap();

        // A full-screen program enabled Kitty on the alternate screen. Both screens can
        // have stale modes, and the connection can break in the middle of a sequence.
        term.vt_write(b"\x1b[>1u\x1b[?1049h\x1b[>1u\x1b[?2004h\x1b[");
        assert_ne!(keys.encode(&ctrl_c, &term), b"\x03");

        for _ in 0..2 {
            prepare_snapshot(&mut term);
            term.vt_write(b"\x1b[?1049l\x1b[?1049h\x1b[>1u");
            assert_ne!(keys.encode(&ctrl_c, &term), b"\x03");
            assert!(!term.mode(Mode::BRACKETED_PASTE).unwrap());
        }
        term.vt_write(b"\x1b[<u");
        assert_eq!(keys.encode(&ctrl_c, &term), b"\x03");
        term.vt_write(b"\x1b[?1049l");
        assert_eq!(keys.encode(&ctrl_c, &term), b"\x03");
    }
}
