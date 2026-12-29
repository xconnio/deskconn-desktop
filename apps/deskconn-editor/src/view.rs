//! A file as a tab shows it: its text, to edit, with its line numbers and what's changed in it.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use deskconn_ui::scrollbar::{ScrollbarDrag, scrollbar};
use deskconn_ui::theme;
use deskconn_ui::widgets::{button, tooltip};
use deskconn_ui::zoom::{rems_from_px, to_pixels};
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, ElementInputHandler, Entity, EntityInputHandler, FocusHandle,
    Focusable, Font, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    Rems, ScrollHandle, TextAlign, UTF16Selection, Window, canvas, div, fill, font, point, prelude::*, px, rgba, size,
};

use crate::buffer::Selection;
use crate::diff::Mark;
use crate::document::{Document, DocumentEvent, Load, Problem};
use crate::find::Find;
use crate::line::{Shown, TAB};
use crate::parts::{CODE_FONT, FieldScroll, added, message, modified, number, removed, text_button, text_field};
use crate::review::{EditAgain, ReviewView};
use crate::wrap::{Laid, Rows, Wrap};

/// A line's height, and its text's size.
pub const LINE_HEIGHT: Rems = rems_from_px(22.);
pub const CODE_SIZE: Rems = rems_from_px(14.);
/// The room before the text, and after its last line.
const PADDING: Rems = rems_from_px(8.);
/// The room above the first line.
const ABOVE: Rems = rems_from_px(12.);
const AFTER: Rems = rems_from_px(120.);
/// How many lines are kept in view around the caret, where there's room.
const MARGIN_LINES: f32 = 2.;

/// How much a drag selects at a time: characters, or the words or the lines from the first.
#[derive(Clone)]
enum Grain {
    Character,
    Word(Range<usize>),
    Line(Range<usize>),
}

pub struct EditorView {
    pub document: Entity<Document>,
    focus: FocusHandle,
    selection: Selection,
    /// How far across the caret is to be as it goes up and down, past shorter lines.
    goal: Option<Pixels>,
    /// What's being composed, as by an input method.
    marked: Option<Range<usize>>,
    dragging: Option<Grain>,
    scroll: ScrollHandle,
    scroll_drag: ScrollbarDrag,
    /// Where each line is, wrapped to fit.
    rows: Rows,
    /// Where the text was drawn, scrolled as it is.
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Whether the caret is to be brought into view.
    reveal: bool,
    find: Option<Find>,
    /// The keys of what to find, and of what to replace it with.
    query_focus: FocusHandle,
    replacement_focus: FocusHandle,
    query_scroll: FieldScroll,
    replacement_scroll: FieldScroll,
    pub review: Option<Entity<ReviewView>>,
}

impl EditorView {
    pub fn new(document: Entity<Document>, cx: &mut Context<Self>) -> Self {
        cx.observe(&document, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&document, |this, document, event, cx| {
            let buffer = &document.read(cx).buffer;
            match event {
                DocumentEvent::Edited(splices, _) => this.rows.edited(splices, buffer, cx.text_system()),
                DocumentEvent::Loaded => this.rows.lay_out(this.rows.wrap(), buffer, cx.text_system()),
                DocumentEvent::Saved => {}
            }
            match event {
                DocumentEvent::Edited(splices, view) if *view != cx.entity_id() => {
                    for splice in splices {
                        this.selection = this.selection.shifted(splice);
                    }
                    this.marked = None;
                }
                DocumentEvent::Edited(..) => {}
                DocumentEvent::Loaded => {
                    // Where it was, as near as there is.
                    let buffer = &document.read(cx).buffer;
                    let near = |offset: usize| buffer.boundary(offset.min(buffer.len()));
                    this.selection = Selection {
                        anchor: near(this.selection.anchor),
                        head: near(this.selection.head),
                    };
                    this.marked = None;
                }
                DocumentEvent::Saved => return,
            }
            this.search(cx);
        })
        .detach();
        let rows = Rows::new(document.read(cx).buffer.line_count());
        Self {
            document,
            focus: cx.focus_handle(),
            selection: Selection::default(),
            goal: None,
            marked: None,
            dragging: None,
            scroll: ScrollHandle::new(),
            scroll_drag: Default::default(),
            rows,
            bounds: Rc::default(),
            reveal: false,
            find: None,
            query_focus: cx.focus_handle(),
            replacement_focus: cx.focus_handle(),
            query_scroll: FieldScroll::default(),
            replacement_scroll: FieldScroll::default(),
            review: None,
        }
    }

    /// Whether the text can be edited here now.
    fn is_editable(&self, cx: &App) -> bool {
        self.review.is_none() && self.document.read(cx).is_loaded()
    }

    /// The caret's line and column, from 1.
    pub fn position(&self, cx: &App) -> (usize, usize) {
        let buffer = &self.document.read(cx).buffer;
        let line = buffer.line_of(self.selection.head);
        let before = &buffer.text()[buffer.line_range(line).start..self.selection.head];
        (line + 1, before.chars().count() + 1)
    }

    /// Puts text in place of range, and the caret after it, or selects what's given.
    fn edit(
        &mut self,
        range: Range<usize>,
        text: &str,
        after: Option<Selection>,
        typing: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.is_editable(cx) {
            return;
        }
        let after = after.unwrap_or(Selection::at(range.start + text.len()));
        let (before, view) = (self.selection, cx.entity_id());
        self.document.update(cx, |document, cx| {
            document.edit(range, text, (before, after), typing, view, cx)
        });
        self.selection = after;
        self.marked = None;
        self.goal = None;
        self.reveal = true;
        self.search(cx);
        cx.notify();
    }

    pub fn undo(&mut self, redo: bool, cx: &mut Context<Self>) {
        if !self.is_editable(cx) {
            return;
        }
        let view = cx.entity_id();
        if let Some(selection) = self.document.update(cx, |document, cx| document.undo(redo, view, cx)) {
            self.selection = selection;
            self.marked = None;
            self.goal = None;
            self.reveal = true;
            self.search(cx);
        }
        cx.notify();
    }

    fn select(&mut self, selection: Selection, cx: &mut Context<Self>) {
        self.selection = selection;
        self.goal = None;
        self.marked = None;
        self.reveal = true;
        self.document.update(cx, |document, _| document.buffer.end_typing());
        cx.notify();
    }

    /// Moves the caret, selecting from where it was if select.
    fn move_to(&mut self, head: usize, select: bool, cx: &mut Context<Self>) {
        let anchor = if select { self.selection.anchor } else { head };
        self.select(Selection { anchor, head }, cx);
    }

    /// Moves the caret by rows, as far across as it was.
    fn move_rows(&mut self, by: isize, select: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (row, x) = self.place(self.selection.head, window, cx);
        let goal = self.goal.unwrap_or(x);
        let to = row.saturating_add_signed(by).min(self.rows.len() - 1);
        let head = if to == row && by < 0 {
            0
        } else if to == row {
            self.document.read(cx).buffer.len()
        } else {
            self.offset_at(to, goal, window, cx)
        };
        self.move_to(head, select, cx);
        self.goal = Some(goal);
    }

    /// The offsets that the caret's row is from and to, of a line that takes more than one.
    fn row_around_caret(&self, window: &Window, cx: &App) -> (Option<usize>, Option<usize>) {
        let buffer = &self.document.read(cx).buffer;
        let line = buffer.line_of(self.selection.head);
        let start = buffer.line_range(line).start;
        let laid = self.lay_out(line, window, cx);
        let (row, _) = laid.place(self.selection.head - start);
        let from = (row > 0).then(|| start + laid.row_start(row));
        // Its very end is the start of the next.
        let to = (row + 1 < laid.rows.len()).then(|| buffer.before(start + laid.row_start(row + 1)));
        (from, to)
    }

    /// How many rows are in view.
    fn page(&self, window: &Window) -> isize {
        let rows = self.scroll.bounds().size.height / to_pixels(LINE_HEIGHT, window);
        (rows as isize - 1).max(1)
    }

    /// Wraps the lines anew if there's more room for them, or less, with those in view still so.
    fn wrap(&mut self, window: &Window, cx: &App) {
        let width = self.bounds.get().size.width;
        if width <= px(0.) {
            return;
        }
        let wrap = Some(Wrap::new(width - to_pixels(PADDING, window) * 3., window));
        if self.rows.wrap() == wrap {
            return;
        }
        let height = to_pixels(LINE_HEIGHT, window);
        let mut offset = self.scroll.offset();
        let row = ((-offset.y - to_pixels(ABOVE, window)) / height).max(0.) as usize;
        let line = self.rows.line_at(row);
        let was = self.rows.of_line(line);
        self.rows
            .lay_out(wrap, &self.document.read(cx).buffer, cx.text_system());
        let down = self.rows.of_line(line) as f32 - was as f32;
        if down != 0. {
            offset.y = (offset.y - height * down).min(px(0.));
            self.scroll.set_offset(offset);
        }
    }

    /// A line, laid out as it's shown.
    fn lay_out(&self, line: usize, window: &Window, cx: &App) -> Laid {
        let document = self.document.read(cx);
        let range = document.buffer.line_range(line);
        let text = document.buffer.line(line);
        let shown = Shown::new(text);
        let marked = self.marked.as_ref().and_then(|marked| {
            let (start, end) = (marked.start.max(range.start), marked.end.min(range.end));
            (start < end).then(|| start - range.start..end - range.start)
        });
        let shaped = shown.shape(document.spans(line), marked, style(&code_font(), window), window);
        let wrap = self.rows.wrap();
        let breaks = wrap.map_or_else(Vec::new, |wrap| wrap.breaks(text, &shown, cx.text_system()));
        Laid::new(shown, &breaks, shaped)
    }

    /// The row that an offset is in, and how far across.
    fn place(&self, offset: usize, window: &Window, cx: &App) -> (usize, Pixels) {
        let buffer = &self.document.read(cx).buffer;
        let line = buffer.line_of(offset);
        let laid = self.lay_out(line, window, cx);
        let (row, x) = laid.place(offset - buffer.line_range(line).start);
        (self.rows.of_line(line) + row, x)
    }

    /// The offset in a row that's nearest to x.
    fn offset_at(&self, row: usize, x: Pixels, window: &Window, cx: &App) -> usize {
        let buffer = &self.document.read(cx).buffer;
        let line = self.rows.line_at(row).min(buffer.line_count() - 1);
        let laid = self.lay_out(line, window, cx);
        let at = laid.offset(row.saturating_sub(self.rows.of_line(line)), x);
        buffer.boundary(buffer.line_range(line).start + at)
    }

    /// The offset nearest to a place in the window.
    fn offset_near(&self, position: Point<Pixels>, window: &Window, cx: &App) -> usize {
        let from = position - self.bounds.get().origin;
        let row = (from.y / to_pixels(LINE_HEIGHT, window)).max(0.) as usize;
        if row >= self.rows.len() {
            return self.document.read(cx).buffer.len();
        }
        self.offset_at(row, from.x - to_pixels(PADDING, window), window, cx)
    }

    /// Scrolls no further than it takes for the caret to be in view.
    fn scroll_to_caret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.scroll.bounds().size;
        if view.height <= px(0.) {
            // It hasn't been drawn yet: once it has.
            cx.on_next_frame(window, |_, _, cx| cx.notify());
            return;
        }
        self.reveal = false;
        let height = to_pixels(LINE_HEIGHT, window);
        let (row, _) = self.place(self.selection.head, window, cx);
        let top = to_pixels(ABOVE, window) + height * row as f32;
        let margin = (height * MARGIN_LINES).min((view.height - height) / 2.).max(px(0.));
        let y = -self.scroll.offset().y;
        let y = y.min(top - margin).max(top + height + margin - view.height);
        self.scroll.set_offset(point(px(0.), -y.max(px(0.))));
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        if !self.is_editable(cx) {
            return;
        }
        let at = self.offset_near(event.position, window, cx);
        let grain = match event.click_count {
            2 => Grain::Word(self.document.read(cx).buffer.word_at(at)),
            count if count > 2 => Grain::Line(self.whole_lines(at..at, cx)),
            _ => Grain::Character,
        };
        let selection = match &grain {
            Grain::Character if event.modifiers.shift => Selection {
                anchor: self.selection.anchor,
                head: at,
            },
            Grain::Character => Selection::at(at),
            Grain::Word(range) | Grain::Line(range) => Selection {
                anchor: range.start,
                head: range.end,
            },
        };
        self.select(selection, cx);
        // What's clicked is in view already.
        self.reveal = false;
        self.dragging = Some(grain);
        cx.stop_propagation();
    }

    fn drag(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(grain) = self.dragging.clone() else { return };
        let at = self.offset_near(position, window, cx);
        let selection = match grain {
            Grain::Character => Selection {
                anchor: self.selection.anchor,
                head: at,
            },
            Grain::Word(first) => around(first, self.document.read(cx).buffer.word_at(at)),
            Grain::Line(first) => around(first, self.whole_lines(at..at, cx)),
        };
        if selection != self.selection {
            self.select(selection, cx);
        }
    }

    /// The lines that range is in, whole, with the last one's ending.
    fn whole_lines(&self, range: Range<usize>, cx: &App) -> Range<usize> {
        let buffer = &self.document.read(cx).buffer;
        let start = buffer.line_range(buffer.line_of(range.start)).start;
        let end = buffer.line_range(buffer.line_of(range.end)).end;
        start..(end + 1).min(buffer.len())
    }

    fn copy(&mut self, cut: bool, cx: &mut Context<Self>) {
        let range = self.selection.range();
        if range.is_empty() {
            return;
        }
        let text = self.document.read(cx).buffer.text()[range.clone()].to_owned();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        if cut {
            self.edit(range, "", None, false, cx);
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let text = text.replace("\r\n", "\n");
            self.edit(self.selection.range(), &text, None, false, cx);
        }
    }

    /// Starts a line, as far in as the one it's from.
    fn new_line(&mut self, cx: &mut Context<Self>) {
        let range = self.selection.range();
        let buffer = &self.document.read(cx).buffer;
        let start = buffer.line_range(buffer.line_of(range.start)).start;
        let before = &buffer.text()[start..range.start];
        let indent = &before[..before.len() - before.trim_start_matches([' ', '\t']).len()];
        let text = format!("\n{indent}");
        self.edit(range, &text, None, true, cx);
    }

    /// Tab: what an indent is, or each selected line further in; or back out.
    fn indent(&mut self, out: bool, cx: &mut Context<Self>) {
        let buffer = &self.document.read(cx).buffer;
        let unit = indent_unit(buffer.text());
        let range = self.selection.range();
        let (first, last) = (buffer.line_of(range.start), buffer.line_of(range.end));
        if !out && first == last {
            return self.edit(range, &unit, None, true, cx);
        }
        // One that's selected only up to its start isn't selected.
        let last = if last > first && buffer.line_range(last).start == range.end {
            last - 1
        } else {
            last
        };
        let lines = buffer.line_range(first).start..buffer.line_range(last).end;
        let indented = |line: &str| {
            if !out {
                return if line.is_empty() {
                    String::new()
                } else {
                    format!("{unit}{line}")
                };
            }
            let spaces = line.len() - line.trim_start_matches(' ').len();
            let cut = if line.starts_with('\t') {
                1
            } else {
                spaces.min(unit.len().max(2))
            };
            line[cut..].to_owned()
        };
        let new: Vec<String> = (first..=last).map(|at| indented(buffer.line(at))).collect();
        // The caret stays by the text it's by.
        let moved = |offset: usize| {
            let line = buffer.line_of(offset);
            let mut shift = 0;
            for at in first..=line.min(last) {
                shift += new[at - first].len() as isize - buffer.line(at).len() as isize;
            }
            let start = buffer.line_range(line).start as isize;
            let above = match line.checked_sub(first) {
                Some(index) if line <= last => shift - (new[index].len() as isize - buffer.line(line).len() as isize),
                _ => shift,
            };
            (offset as isize + shift).max(start + above) as usize
        };
        let after = Selection {
            anchor: moved(self.selection.anchor),
            head: moved(self.selection.head),
        };
        let new = new.join("\n");
        if new != buffer.text()[lines.clone()] {
            self.edit(lines, &new, Some(after), false, cx);
        }
    }

    fn delete(&mut self, to: impl FnOnce(&crate::buffer::Buffer, usize) -> usize, cx: &mut Context<Self>) {
        let mut range = self.selection.range();
        if range.is_empty() {
            let to = to(&self.document.read(cx).buffer, range.start);
            range = range.start.min(to)..range.start.max(to);
        }
        if !range.is_empty() {
            self.edit(range, "", None, true, cx);
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_editable(cx) && self.marked.is_none() && self.key(event, window, cx) {
            cx.stop_propagation();
        }
    }

    /// Does what a key does, and says whether it does anything here: what's typed comes as text.
    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let m = event.keystroke.modifiers;
        let mac = cfg!(target_os = "macos");
        // A word at a time: Alt on macOS, Ctrl elsewhere.
        let word = if mac { m.alt } else { m.control };
        let command = if mac { m.platform } else { m.control };
        let head = self.selection.head;
        let selected = self.selection.range();
        let buffer = &self.document.read(cx).buffer;
        let line = buffer.line_range(buffer.line_of(head));
        // First to where its text starts, and then to where it does.
        let home = {
            let text = &buffer.text()[line.clone()];
            let start = line.start + text.len() - text.trim_start_matches([' ', '\t']).len();
            if head == start { line.start } else { start }
        };
        match event.keystroke.key.as_str() {
            "left" if mac && m.platform => self.move_to(home, m.shift, cx),
            "right" if mac && m.platform => self.move_to(line.end, m.shift, cx),
            "up" if mac && m.platform => self.move_to(0, m.shift, cx),
            "down" if mac && m.platform => self.move_to(buffer.len(), m.shift, cx),
            "left" if !m.shift && !word && !selected.is_empty() => self.move_to(selected.start, false, cx),
            "right" if !m.shift && !word && !selected.is_empty() => self.move_to(selected.end, false, cx),
            "left" if word => self.move_to(buffer.word_before(head), m.shift, cx),
            "right" if word => self.move_to(buffer.word_after(head), m.shift, cx),
            "left" => self.move_to(buffer.before(head), m.shift, cx),
            "right" => self.move_to(buffer.after(head), m.shift, cx),
            "up" => self.move_rows(-1, m.shift, window, cx),
            "down" => self.move_rows(1, m.shift, window, cx),
            "pageup" if !m.control => self.move_rows(-self.page(window), m.shift, window, cx),
            "pagedown" if !m.control => self.move_rows(self.page(window), m.shift, window, cx),
            "home" if m.control => self.move_to(0, m.shift, cx),
            "end" if m.control => self.move_to(buffer.len(), m.shift, cx),
            // Of the row, and then of the line.
            "home" => {
                let start = self.row_around_caret(window, cx).0.filter(|&start| start != head);
                self.move_to(start.unwrap_or(home), m.shift, cx);
            }
            "end" => {
                let end = self.row_around_caret(window, cx).1.filter(|&end| end != head);
                self.move_to(end.unwrap_or(line.end), m.shift, cx);
            }
            "backspace" if mac && m.platform => self.delete(|_, _| line.start, cx),
            "backspace" if word => self.delete(|buffer, at| buffer.word_before(at), cx),
            "backspace" => self.delete(|buffer, at| buffer.before(at), cx),
            "delete" if m.shift && !mac => self.copy(true, cx),
            "delete" if word => self.delete(|buffer, at| buffer.word_after(at), cx),
            "delete" => self.delete(|buffer, at| buffer.after(at), cx),
            "enter" if !command => self.new_line(cx),
            "tab" if !command && !m.alt => self.indent(m.shift, cx),
            "escape" if self.find.is_some() => self.close_find(window, cx),
            "escape" => self.move_to(head, false, cx),
            "insert" if m.shift => self.paste(cx),
            "insert" if m.control => self.copy(false, cx),
            "a" if command => {
                self.select(
                    Selection {
                        anchor: 0,
                        head: buffer.len(),
                    },
                    cx,
                );
                self.reveal = false;
            }
            "c" if command => self.copy(false, cx),
            "x" if command => self.copy(true, cx),
            "v" if command => self.paste(cx),
            "z" if command => self.undo(m.shift, cx),
            "y" if command && !mac => self.undo(true, cx),
            _ => return false,
        }
        true
    }

    /// Finds again, as the text or what's looked for has changed.
    fn search(&mut self, cx: &mut Context<Self>) {
        if let Some(find) = &mut self.find {
            find.search(self.document.read(cx).buffer.text());
        }
        cx.notify();
    }

    /// Opens the bar to find what's selected, or what was looked for last.
    pub fn open_find(&mut self, replaces: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_editable(cx) {
            return;
        }
        let selected = &self.document.read(cx).buffer.text()[self.selection.range()];
        let selected = (!selected.is_empty() && !selected.contains('\n')).then(|| selected.to_owned());
        let find = self.find.get_or_insert_with(Find::default);
        if let Some(selected) = selected {
            find.query = deskconn_ui::field::Field::new(&selected);
        }
        find.query.select_all();
        find.replaces = replaces;
        self.query_focus.focus(window, cx);
        self.search(cx);
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Selects the next match, or the one before.
    pub fn find_next(&mut self, back: bool, cx: &mut Context<Self>) {
        let next = self
            .find
            .as_ref()
            .and_then(|find| find.next(&self.selection.range(), back));
        if let Some(found) = next {
            let selection = Selection {
                anchor: found.start,
                head: found.end,
            };
            self.select(selection, cx);
        }
    }

    /// Replaces the match that's selected, if one is, and goes to the next.
    fn replace(&mut self, cx: &mut Context<Self>) {
        let range = self.selection.range();
        let found = self.find.as_ref().filter(|find| find.current(&range).is_some());
        if let Some(replacement) = found.map(|find| find.replacement.text.clone()) {
            self.edit(range, &replacement, None, false, cx);
        }
        self.find_next(false, cx);
    }

    fn replace_all(&mut self, cx: &mut Context<Self>) {
        let text = self.document.read(cx).buffer.text();
        if let Some((range, text)) = self.find.as_ref().and_then(|find| find.replace_all(text)) {
            self.edit(range, &text, None, false, cx);
        }
    }

    fn find_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else { return };
        let in_query = self.query_focus.is_focused(window);
        match event.keystroke.key.as_str() {
            "escape" => self.close_find(window, cx),
            "enter" if in_query => self.find_next(event.keystroke.modifiers.shift, cx),
            "enter" => self.replace(cx),
            "tab" if find.replaces && in_query => self.replacement_focus.focus(window, cx),
            "tab" => self.query_focus.focus(window, cx),
            _ if in_query => {
                let before = find.query.text.clone();
                if !find.query.key_down(event, cx) {
                    return;
                }
                if find.query.text != before {
                    self.search(cx);
                    // To the first from where the last was found, as it's typed.
                    self.selection = Selection::at(self.selection.range().start);
                    self.find_next(false, cx);
                }
            }
            _ if find.replacement.key_down(event, cx) => {}
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn render_find(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let find = self.find.as_ref()?;
        let count = find.matches.len();
        let status = match find.current(&self.selection.range()) {
            _ if find.query.text.is_empty() => String::new(),
            Some(at) => format!("{} of {count}", at + 1),
            None if count == 0 => "No results".to_owned(),
            None => format!("{count} found"),
        };
        let query = text_field(
            "find-query",
            (&find.query, &self.query_focus, &self.query_scroll),
            "Find",
            |this: &mut Self| this.find.as_mut().map(|find| &mut find.query),
            window,
            cx,
        );
        let replacement = find.replaces.then(|| {
            text_field(
                "find-replacement",
                (&find.replacement, &self.replacement_focus, &self.replacement_scroll),
                "Replace",
                |this: &mut Self| this.find.as_mut().map(|find| &mut find.replacement),
                window,
                cx,
            )
        });
        let row = || div().flex().items_center().gap_1();
        let first = row()
            .child(
                button(
                    "find-replaces",
                    if find.replaces {
                        "icons/chevron-down.svg"
                    } else {
                        "icons/chevron-right.svg"
                    },
                )
                .tooltip(tooltip(if find.replaces { "Hide Replace" } else { "Replace" }))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(find) = &mut this.find {
                        find.replaces = !find.replaces;
                    }
                    cx.notify();
                })),
            )
            .child(query.w(rems_from_px(230.)))
            .child(
                text_button("find-case", "Aa", find.match_case)
                    .tooltip(tooltip("Match Case"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(find) = &mut this.find {
                            find.match_case = !find.match_case;
                        }
                        this.search(cx);
                    })),
            )
            .child(
                div()
                    .w(rems_from_px(80.))
                    .text_xs()
                    .text_center()
                    .text_color(theme::muted())
                    .child(status),
            )
            .child(
                button("find-previous", "icons/arrow-up.svg")
                    .tooltip(tooltip("Previous Match (Shift+Enter)"))
                    .on_click(cx.listener(|this, _, _, cx| this.find_next(true, cx))),
            )
            .child(
                button("find-next", "icons/arrow-down.svg")
                    .tooltip(tooltip("Next Match (Enter)"))
                    .on_click(cx.listener(|this, _, _, cx| this.find_next(false, cx))),
            )
            .child(
                button("find-close", "icons/close.svg")
                    .tooltip(tooltip("Close (Escape)"))
                    .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
            );
        let second = replacement.map(|replacement| {
            row()
                .pl(rems_from_px(32.))
                .child(replacement.w(rems_from_px(230.)))
                .child(
                    text_button("find-replace", "Replace", false)
                        .on_click(cx.listener(|this, _, _, cx| this.replace(cx))),
                )
                .child(
                    text_button("find-replace-all", "All", false)
                        .on_click(cx.listener(|this, _, _, cx| this.replace_all(cx))),
                )
        });
        Some(
            div()
                .id("find")
                .on_key_down(cx.listener(Self::find_key_down))
                // Over the text, which stays where it is.
                .absolute()
                .top_2()
                .right(rems_from_px(20.))
                .occlude()
                .flex()
                .flex_none()
                .flex_col()
                .gap_1()
                .p_1()
                .rounded_md()
                .shadow_lg()
                .border_1()
                .border_color(theme::border())
                .bg(theme::text_bar())
                .child(first)
                .children(second)
                .into_any_element(),
        )
    }

    /// Why it wasn't saved, and what can be done about it.
    fn render_problem(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let document = self.document.read(cx);
        let (why, over): (_, Option<&'static str>) = match document.problem.as_ref()? {
            Problem::Failed(why) => (why.clone(), None),
            Problem::Changed => (
                format!(
                    "{} has changed on {} since it was opened",
                    document.name(),
                    document.machine.label()
                ),
                Some("Overwrite"),
            ),
            Problem::Gone => (
                format!("{} is no longer on {}", document.name(), document.machine.label()),
                Some("Save Anyway"),
            ),
        };
        let reloads = matches!(document.problem, Some(Problem::Changed));
        let row = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(theme::border())
            .text_sm()
            .child(div().flex_1().min_w_0().text_color(theme::error()).child(why))
            .children(over.map(|label| {
                text_button("problem-over", label, false).on_click(cx.listener(|this, _, _, cx| {
                    this.document.update(cx, |document, cx| document.save(true, cx));
                }))
            }))
            .when(reloads, |row| {
                row.child(
                    text_button("problem-reload", "Reload, Losing My Changes", false).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.document.update(cx, |document, cx| document.reload(cx));
                        },
                    )),
                )
            })
            .child(
                button("problem-close", "icons/close.svg")
                    .tooltip(tooltip("Dismiss"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.document.update(cx, |document, cx| {
                            document.problem = None;
                            cx.notify();
                        });
                    })),
            );
        Some(row.into_any_element())
    }

    fn render_text(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let document = self.document.read(cx);
        let count = document.buffer.line_count();
        let height = to_pixels(LINE_HEIGHT, window);
        let advance = advance(window);
        let digits = count.to_string().len().max(3) as f32;
        let gutter = advance * digits + to_pixels(PADDING, window) * 3.;
        let (entity, scroll) = (cx.entity(), self.scroll.clone());
        let numbers = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                    let offset = scroll.offset().y + to_pixels(ABOVE, window);
                    paint_gutter(&entity, bounds, offset, window, cx);
                });
            },
        )
        .w(gutter)
        .h_full();
        let numbers = div()
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(theme::border())
            .child(numbers);
        let (entity, place) = (cx.entity(), self.bounds.clone());
        let text = canvas(
            move |bounds, window, _| {
                // There's more room now, or less: it's wrapped to that as it's next drawn.
                if place.replace(bounds).size.width != bounds.size.width {
                    window.request_animation_frame();
                }
            },
            move |bounds, _, window, cx| paint_text(&entity, bounds, window, cx),
        )
        .w_full()
        .h(height * self.rows.len() as f32 + to_pixels(AFTER, window))
        .min_h_full()
        .flex_none();
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(numbers)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(
                        div()
                            .id("editor-text")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .cursor_text()
                            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
                            .child(div().pt(ABOVE).w_full().flex_none().child(text)),
                    )
                    .child(scrollbar(self.scroll.clone(), &self.scroll_drag)),
            )
            .into_any_element()
    }
}

/// Paints the numbers of the lines in view, scrolled by offset, and marks those that aren't as they
/// were last committed.
fn paint_gutter(
    entity: &Entity<EditorView>,
    bounds: Bounds<Pixels>,
    offset: Pixels,
    window: &mut Window,
    cx: &mut App,
) {
    let this = entity.read(cx);
    let height = to_pixels(LINE_HEIGHT, window);
    let padding = to_pixels(PADDING, window);
    let document = this.document.read(cx);
    let lines = in_view(-offset, bounds.size.height, height, &this.rows);
    let top = |line: usize| bounds.top() + offset + height * this.rows.of_line(line) as f32;
    let current = document.buffer.line_of(this.selection.head);
    let from = document.marks.partition_point(|(range, _)| range.end < lines.start);
    let marks = document.marks[from..].iter();
    for (range, mark) in marks.take_while(|(range, _)| range.start <= lines.end) {
        let bar = size(padding / 2., top(range.end) - top(range.start));
        let (color, size) = match mark {
            Mark::Added => (added(), bar),
            Mark::Modified => (modified(), bar),
            // Between the lines around it.
            Mark::Removed => (removed(), size(padding, px(3.))),
        };
        let place = point(bounds.right() - padding * 1.25, top(range.start));
        window.paint_quad(fill(Bounds::new(place, size), color));
    }
    let lines: Vec<_> = lines.map(|line| (line, top(line))).collect();
    let font = code_font();
    let (_, size, color) = style(&font, window);
    for (line, top) in lines {
        let color = if line == current { color } else { number() };
        let text = Shown::new(&(line + 1).to_string());
        let shaped = text.shape(&[], None, (&font, size, color), window);
        let place = point(bounds.right() - padding * 2. - shaped.width(), top);
        shaped.paint(place, height, TextAlign::Left, None, window, cx).ok();
    }
}

/// Selects from the first range to the other, whichever is first.
fn around(first: Range<usize>, other: Range<usize>) -> Selection {
    if other.start < first.start {
        Selection {
            anchor: first.end,
            head: other.start,
        }
    } else {
        Selection {
            anchor: first.start,
            head: other.end.max(first.end),
        }
    }
}

/// What a file indents by: a tab, or as many spaces as its first indented line has.
fn indent_unit(text: &str) -> String {
    let indents = text.lines().take(1000).filter(|line| !line.trim().is_empty());
    let mut indents = indents.filter_map(|line| {
        let spaces = line.len() - line.trim_start_matches(' ').len();
        match spaces {
            0 if line.starts_with('\t') => Some("\t".to_owned()),
            2..=8 => Some(" ".repeat(spaces)),
            _ => None,
        }
    });
    indents.next().unwrap_or_else(|| " ".repeat(TAB))
}

pub fn code_font() -> Font {
    // As it's written: no arrow for a `->`.
    Font {
        features: gpui::FontFeatures::disable_ligatures(),
        ..font(CODE_FONT)
    }
}

/// How text is laid out: its font, its size and its color where it has none of its own.
pub fn style<'a>(font: &'a Font, window: &Window) -> (&'a Font, Pixels, Hsla) {
    (font, to_pixels(CODE_SIZE, window), theme::foreground())
}

/// A character's width.
pub fn advance(window: &Window) -> Pixels {
    let shown = Shown::new("0");
    shown.shape(&[], None, style(&code_font(), window), window).width()
}

/// The lines that are in view, scrolled by offset.
fn in_view(offset: Pixels, view: Pixels, height: Pixels, rows: &Rows) -> Range<usize> {
    let first = (offset / height).max(0.) as usize;
    let last = ((offset + view) / height).max(0.).ceil() as usize;
    if last == 0 || first >= rows.len() {
        return 0..0;
    }
    rows.line_at(first)..rows.line_at(last - 1) + 1
}

fn paint_text(entity: &Entity<EditorView>, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let this = entity.read(cx);
    let focus = this.focus.clone();
    let height = to_pixels(LINE_HEIGHT, window);
    let left = bounds.left() + to_pixels(PADDING, window);
    let view = window.content_mask().bounds;
    let buffer = &this.document.read(cx).buffer;
    let lines = in_view(view.top() - bounds.top(), view.size.height, height, &this.rows);
    let selected = this.selection.range();
    let caret = this.selection.head;
    let current = buffer.line_of(caret);
    let focused = focus.is_focused(window);
    let matches = this.find.as_ref().map_or(&[][..], |find| &find.matches);
    let mut quads = Vec::new();
    let mut shaped_rows = Vec::with_capacity(lines.len());
    let mut caret_quad = None;
    for line in lines {
        let range = buffer.line_range(line);
        let top = bounds.top() + height * this.rows.of_line(line) as f32;
        let laid = this.lay_out(line, window, cx);
        // A quad for each row that what's from start to end is in.
        let mut mark = |from: usize, to: usize, after: Pixels, color: Hsla| {
            let from = from.max(range.start) - range.start;
            let spans = laid.spans(from..to.min(range.end) - range.start);
            let last = spans.len() - 1;
            for (at, (row, start, end)) in spans.into_iter().enumerate() {
                let end = if at == last { end + after } else { end };
                let place = point(left + start, top + height * row as f32);
                quads.push(fill(Bounds::new(place, size(end - start, height)), color));
            }
        };
        let from = matches.partition_point(|found| found.end <= range.start);
        for found in matches[from..].iter().take_while(|found| found.start < range.end) {
            let color = if *found == selected { 0xfd971f80 } else { 0xe6db7440 };
            mark(found.start, found.end, px(0.), rgba(color).into());
        }
        let is_match = matches.binary_search_by_key(&selected.start, |found| found.start);
        let is_match = is_match.is_ok_and(|at| matches[at] == selected);
        if selected.start <= range.end && selected.end > range.start && !is_match {
            // The line's ending too.
            let after = if selected.end > range.end { height / 3. } else { px(0.) };
            mark(selected.start, selected.end, after, theme::selection());
        }
        if line == current && focused {
            if selected.is_empty() {
                let row = size(view.size.width, height * laid.rows.len() as f32);
                let row = Bounds::new(point(view.left(), top), row);
                quads.push(fill(row, theme::foreground().opacity(0.04)));
            }
            let (row, x) = laid.place(caret - range.start);
            let place = point(left + x, top + height * row as f32 + px(2.));
            caret_quad = Some(fill(
                Bounds::new(place, size(px(2.), height - px(4.))),
                theme::foreground(),
            ));
        }
        for (row, shaped) in laid.rows.into_iter().enumerate() {
            shaped_rows.push((point(left, top + height * row as f32), shaped));
        }
    }
    let (editable, dragging) = (this.is_editable(cx), this.dragging.is_some());
    if editable {
        window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
    }
    for quad in quads {
        window.paint_quad(quad);
    }
    for (origin, shaped) in shaped_rows {
        shaped.paint(origin, height, TextAlign::Left, None, window, cx).ok();
    }
    if let Some(caret) = caret_quad {
        window.paint_quad(caret);
    }
    if dragging {
        // It goes on wherever the mouse goes, until it's let go.
        let view = entity.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if !phase.bubble() {
                return;
            }
            view.update(cx, |this, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.drag(event.position, window, cx);
                } else {
                    this.dragging = None;
                }
            });
        });
        let view = entity.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase.bubble() && event.button == MouseButton::Left {
                view.update(cx, |this, _| this.dragging = None);
            }
        });
    }
}

impl EntityInputHandler for EditorView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let buffer = &self.document.read(cx).buffer;
        let range = buffer.offset_of_utf16(range.start)..buffer.offset_of_utf16(range.end);
        actual.replace(buffer.to_utf16(range.start)..buffer.to_utf16(range.end));
        Some(buffer.text()[range].to_owned())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, cx: &mut Context<Self>) -> Option<UTF16Selection> {
        let buffer = &self.document.read(cx).buffer;
        let range = self.selection.range();
        Some(UTF16Selection {
            range: buffer.to_utf16(range.start)..buffer.to_utf16(range.end),
            reversed: self.selection.head < self.selection.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, cx: &mut Context<Self>) -> Option<Range<usize>> {
        let buffer = &self.document.read(cx).buffer;
        let marked = self.marked.as_ref()?;
        Some(buffer.to_utf16(marked.start)..buffer.to_utf16(marked.end))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.replaced(range, cx);
        if !text.is_empty() || !range.is_empty() {
            self.edit(range, text, None, true, cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.replaced(range, cx);
        let start = range.start;
        // What's selected is of the text composed.
        let after = selected.map(|selected| {
            let composed = crate::buffer::Buffer::new(text.to_owned());
            Selection {
                anchor: start + composed.offset_of_utf16(selected.start),
                head: start + composed.offset_of_utf16(selected.end),
            }
        });
        self.edit(range, text, after, true, cx);
        self.marked = (!text.is_empty() && self.is_editable(cx)).then(|| start..start + text.len());
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let buffer = &self.document.read(cx).buffer;
        let (start, end) = (buffer.offset_of_utf16(range.start), buffer.offset_of_utf16(range.end));
        let height = to_pixels(LINE_HEIGHT, window);
        let left = bounds.left() + to_pixels(PADDING, window);
        let (row, from) = self.place(start, window, cx);
        // What's of it in the row it starts in.
        let (last, to) = self.place(end.max(start), window, cx);
        let to = if last == row { to } else { from };
        Some(Bounds::new(
            point(left + from, bounds.top() + height * row as f32),
            size(to - from, height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        let at = self.offset_near(point, window, cx);
        Some(self.document.read(cx).buffer.to_utf16(at))
    }

    fn accepts_text_input(&self, _: &mut Window, cx: &mut Context<Self>) -> bool {
        self.is_editable(cx)
    }
}

impl EditorView {
    /// What text that comes is in place of: the range given, or what's being composed, or selected.
    fn replaced(&self, range: Option<Range<usize>>, cx: &App) -> Range<usize> {
        let buffer = &self.document.read(cx).buffer;
        range
            .map(|range| buffer.offset_of_utf16(range.start)..buffer.offset_of_utf16(range.end))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.range())
    }

    /// Shows what's changed since the last commit in place of the text, or the text again.
    pub fn toggle_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.document.read(cx).is_loaded() {
            return;
        }
        self.review = match self.review.take() {
            Some(_) => None,
            None => {
                self.find = None;
                let review = cx.new(|cx| ReviewView::new(self.document.clone(), cx));
                cx.subscribe_in(&review, window, |this, _, _: &EditAgain, window, cx| {
                    this.toggle_review(window, cx);
                })
                .detach();
                Some(review)
            }
        };
        self.focus.focus(window, cx);
        cx.notify();
    }
}

impl Focusable for EditorView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.wrap(window, cx);
        if self.reveal && self.is_editable(cx) {
            self.scroll_to_caret(window, cx);
        }
        let body = match &self.document.read(cx).load {
            Load::Loading => message("Opening…"),
            Load::Failed(why) => message(why.clone()),
            Load::Loaded => match &self.review {
                Some(review) => review.clone().into_any_element(),
                None => self.render_text(window, cx),
            },
        };
        let find = self.render_find(window, cx);
        div()
            .id("editor-view")
            .flex()
            .flex_col()
            .size_full()
            .children(self.render_problem(cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .key_context("EditorText")
                            .relative()
                            .track_focus(&self.focus)
                            .on_key_down(cx.listener(Self::key_down))
                            .flex()
                            .flex_col()
                            .size_full()
                            .child(body),
                    )
                    .children(find),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indents_as_the_file_does() {
        assert_eq!(indent_unit("a\n\tb\n  c"), "\t");
        assert_eq!(indent_unit("a\n\n  b\n    c"), "  ");
        assert_eq!(indent_unit("a\n * b"), "    ");
    }

    #[test]
    fn dragging_words_selects_from_the_first() {
        assert_eq!(around(4..7, 10..12), Selection { anchor: 4, head: 12 });
        assert_eq!(around(4..7, 0..3), Selection { anchor: 7, head: 0 });
        assert_eq!(around(4..7, 4..7), Selection { anchor: 4, head: 7 });
    }
}
