//! What's changed in a file since it was last committed, saved or not, to read.

use std::cell::Cell;
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use deskconn_ui::scrollbar::{ScrollbarDrag, scrollbar};
use deskconn_ui::theme;
use deskconn_ui::widgets::{button, tooltip};
use deskconn_ui::zoom::{rems_from_px, to_pixels};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, HighlightStyle, Pixels, Rems, ScrollStrategy, SharedString,
    StyledText, Task, UniformListScrollHandle, Window, canvas, div, prelude::*, px, rgb, svg, uniform_list,
};

use crate::buffer::Buffer;
use crate::diff::{self, Kind, Line, Row};
use crate::document::Document;
use crate::highlight::{Span, highlight};
use crate::line::Shown;
use crate::parts::{self, added, message, modified, removed, text_button};
use crate::source::Original;
use crate::view::{CODE_SIZE, LINE_HEIGHT, code_font};
use crate::wrap::Wrap;

/// The room for a line's number, for its sign, for all that's before its text, and after it.
const NUMBER: Rems = rems_from_px(48.);
const SIGN: Rems = rems_from_px(28.);
const BEFORE: Rems = rems_from_px(124.);
const AFTER: Rems = rems_from_px(16.);
/// How long after an edit, as in another pane, it's compared again.
const COMPARE_AFTER: Duration = Duration::from_millis(150);

/// One of the texts compared, with its colors.
struct Side {
    buffer: Buffer,
    spans: Vec<Vec<Span>>,
}

struct Compared {
    old: Side,
    new: Side,
    lines: Vec<Line>,
}

/// The text's to be edited again.
pub struct EditAgain;

impl EventEmitter<EditAgain> for ReviewView {}

pub struct ReviewView {
    document: Entity<Document>,
    /// Which edit of the document was compared, and with which last commit.
    seen: Option<(u64, Original)>,
    compared: Option<Rc<Compared>>,
    too_large: bool,
    /// Whether all of the file is shown, rather than what's around the changes.
    whole: bool,
    opened: HashSet<usize>,
    rows: Vec<Row>,
    /// Those as they're shown: which of them, and what's in it of a line that's wrapped.
    wrapped: Vec<(usize, Range<usize>)>,
    wrap: Option<Wrap>,
    /// How much room there was as it was last drawn.
    width: Rc<Cell<Pixels>>,
    scroll: UniformListScrollHandle,
    scroll_drag: ScrollbarDrag,
    task: Option<Task<()>>,
}

impl ReviewView {
    pub fn new(document: Entity<Document>, cx: &mut Context<Self>) -> Self {
        cx.observe(&document, |this, _, cx| this.compare(COMPARE_AFTER, cx))
            .detach();
        let mut review = Self {
            document,
            seen: None,
            compared: None,
            too_large: false,
            whole: true,
            opened: HashSet::new(),
            rows: Vec::new(),
            wrapped: Vec::new(),
            wrap: None,
            width: Rc::default(),
            scroll: UniformListScrollHandle::new(),
            scroll_drag: Default::default(),
            task: None,
        };
        review.compare(Duration::ZERO, cx);
        // It may have been committed since it was opened.
        review.document.update(cx, |document, cx| document.ask_git(cx));
        review
    }

    fn compare(&mut self, after: Duration, cx: &mut Context<Self>) {
        let document = self.document.read(cx);
        let seen = (document.version, document.original.clone());
        if self.seen.as_ref() == Some(&seen) {
            return;
        }
        self.seen = Some(seen);
        self.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            let texts = this.read_with(cx, |this, cx| {
                let document = this.document.read(cx);
                let new = document.buffer.text().to_owned();
                let old = match &document.original {
                    // With nothing to compare it with, it's shown as it is.
                    Original::Asking | Original::Unknown | Original::TooLarge | Original::Failed => new.clone(),
                    Original::New => String::new(),
                    Original::Committed(old) => old.clone(),
                };
                (document.name(), old, new)
            });
            let Ok((name, old, new)) = texts else { return };
            let compared = cx.background_executor().spawn(async move {
                let lines = diff::lines(&old, &new)?;
                let side = |text: String| Side {
                    spans: highlight(&name, &text),
                    buffer: Buffer::new(text),
                };
                Some(Compared {
                    lines,
                    old: side(old),
                    new: side(new),
                })
            });
            let compared = compared.await;
            this.update(cx, |this, cx| {
                this.too_large = compared.is_none();
                this.compared = compared.map(Rc::new);
                this.opened.clear();
                this.lay_out(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Works out which lines are shown.
    fn lay_out(&mut self, cx: &App) {
        let Some(compared) = &self.compared else {
            self.rows.clear();
            self.wrapped.clear();
            return;
        };
        self.rows = diff::rows(&compared.lines, self.whole, &self.opened);
        self.wrapped.clear();
        for (at, row) in self.rows.iter().enumerate() {
            let mut start = 0;
            if let (Row::Line(line), Some(wrap)) = (row, self.wrap) {
                let (text, _) = compared.text(compared.lines[*line]);
                for end in wrap.breaks(text, &Shown::new(text), cx.text_system()) {
                    self.wrapped.push((at, start..end));
                    start = end;
                }
            }
            self.wrapped.push((at, start..usize::MAX));
        }
    }

    /// Wraps the lines anew if there's more room for them, or less.
    fn wrap(&mut self, window: &Window, cx: &App) {
        let width = self.width.get();
        if width <= px(0.) {
            return;
        }
        let wrap = Some(Wrap::new(width - to_pixels(BEFORE + AFTER, window), window));
        if self.wrap != wrap {
            self.wrap = wrap;
            let top = self.wrapped.get(self.top_row(window)).map(|(row, _)| *row);
            self.lay_out(cx);
            // What was at the top still is.
            if let Some(top) = top.filter(|top| *top > 0) {
                let to = self.wrapped.partition_point(|(row, _)| *row < top);
                self.scroll.scroll_to_item_strict(to, ScrollStrategy::Top);
            }
        }
    }

    /// Which of the rows, as they're shown, is at the top.
    fn top_row(&self, window: &Window) -> usize {
        (-self.scroll.0.borrow().base_handle.offset().y / to_pixels(LINE_HEIGHT, window)).round() as usize
    }

    /// Goes to the next change below the top of what's in view, or the one above it.
    fn jump(&mut self, back: bool, window: &Window, cx: &mut Context<Self>) {
        let Some(compared) = &self.compared else { return };
        let is_change = |row: &Row| matches!(row, Row::Line(at) if compared.lines[*at].kind != Kind::Unchanged);
        let mut starts =
            (0..self.rows.len()).filter(|&at| is_change(&self.rows[at]) && (at == 0 || !is_change(&self.rows[at - 1])));
        // What's jumped to is a few lines from the top.
        let top = |row: usize| {
            let row = row.saturating_sub(diff::CONTEXT);
            self.wrapped.partition_point(|(at, _)| *at < row)
        };
        let at = self.top_row(window);
        let to = if back {
            starts.rfind(|&row| top(row) < at)
        } else {
            starts.find(|&row| top(row) > at)
        };
        if let Some(row) = to {
            self.scroll.scroll_to_item_strict(top(row), ScrollStrategy::Top);
            cx.notify();
        }
    }

    fn show_whole(&mut self, whole: bool, cx: &mut Context<Self>) {
        self.whole = whole;
        self.opened.clear();
        self.lay_out(cx);
        cx.notify();
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let lines = self.compared.as_ref().map_or(&[][..], |compared| &compared.lines);
        let count = |kind: Kind| lines.iter().filter(|line| line.kind == kind).count();
        let (new, old) = (count(Kind::Added), count(Kind::Removed));
        let title = match self.document.read(cx).original {
            _ if self.compared.is_none() => "Changes since last commit",
            Original::Asking => "Asking git…",
            Original::Unknown => "Not tracked by git",
            Original::TooLarge => "Too large to compare with the last commit",
            Original::Failed => "The last commit couldn't be read",
            Original::New => "Not committed yet",
            _ if new + old == 0 => "No changes since last commit",
            Original::Committed(_) => "Changes since last commit",
        };
        let half = |id, label: &'static str, whole: bool, cx: &mut Context<Self>| {
            let on = self.whole == whole;
            div()
                .id(id)
                .h_full()
                .flex()
                .items_center()
                .px_2()
                .text_xs()
                .text_color(if on { theme::foreground() } else { theme::muted() })
                .when(on, |half| half.bg(theme::foreground().opacity(0.12)))
                .hover(|half| half.text_color(theme::foreground()))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| this.show_whole(whole, cx)))
        };
        let toggle = div()
            .flex()
            .flex_none()
            .h(rems_from_px(24.))
            .rounded_md()
            .border_1()
            .border_color(theme::border())
            .overflow_hidden()
            .child(half("review-whole", "Whole file", true, cx))
            .child(half("review-changes", "Changes only", false, cx));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(rems_from_px(36.))
            .pl_3()
            .pr_2()
            .border_b_1()
            .border_color(theme::border())
            .bg(theme::text_bar())
            .text_sm()
            .text_color(theme::foreground())
            .child(
                svg()
                    .path("icons/file-diff.svg")
                    .flex_none()
                    .size(rems_from_px(14.))
                    .text_color(theme::foreground()),
            )
            .child(div().flex_1().min_w_0().truncate().child(title))
            .when(new + old > 0, |bar| {
                bar.child(toggle)
                    .child(div().text_color(added()).child(format!("+{new}")))
                    .child(div().text_color(removed()).child(format!("−{old}")))
                    .child(
                        button("review-previous", "icons/chevron-up.svg")
                            .tooltip(tooltip("Previous Change"))
                            .on_click(cx.listener(|this, _, window, cx| this.jump(true, window, cx))),
                    )
                    .child(
                        button("review-next", "icons/chevron-down.svg")
                            .tooltip(tooltip("Next Change"))
                            .on_click(cx.listener(|this, _, window, cx| this.jump(false, window, cx))),
                    )
            })
            .child(
                text_button("review-edit", "Edit", false)
                    .gap_1()
                    .tooltip(tooltip("Back to Editing"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(EditAgain))),
            )
    }

    fn render_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(compared) = &self.compared else {
            return Vec::new();
        };
        let rows = self.wrapped[range].iter();
        rows.map(|(row, part)| match self.rows[*row] {
            Row::Line(line) => compared.render(compared.lines[line], part.clone()),
            Row::Fold(from, count) => div()
                .id(("review-fold", from))
                .h(LINE_HEIGHT)
                .w_full()
                .flex()
                .items_center()
                .px_3()
                .pl(BEFORE)
                .bg(modified().opacity(0.08))
                .text_xs()
                .text_color(modified())
                .hover(|fold| fold.bg(modified().opacity(0.16)))
                .child(format!("{count} unchanged lines"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.opened.insert(from);
                    this.lay_out(cx);
                    cx.notify();
                }))
                .into_any_element(),
        })
        .collect()
    }
}

impl Compared {
    /// A line's text, and its colors: as it is, but for those removed.
    fn text(&self, line: Line) -> (&str, &[Span]) {
        let (side, at) = match (line.new, line.old) {
            (Some(at), _) => (&self.new, at),
            (None, at) => (&self.old, at.unwrap_or(0)),
        };
        (side.buffer.line(at), side.spans.get(at).map_or(&[], Vec::as_slice))
    }

    /// A row of a line: what's from where to where of it.
    fn render(&self, line: Line, part: Range<usize>) -> AnyElement {
        let (text, spans) = self.text(line);
        let shown = Shown::new(text);
        let is_first = part.start == 0;
        let part = part.start..part.end.min(shown.text.len());
        let mut start = part.start;
        let mut colors = Vec::new();
        for &(end, color) in spans {
            let end = shown.shown(end).min(part.end);
            if start < end {
                colors.push((
                    start - part.start..end - part.start,
                    HighlightStyle::color(rgb(color).into()),
                ));
                start = end;
            }
        }
        let (sign, color) = match line.kind {
            Kind::Unchanged => (" ", None),
            Kind::Added => ("+", Some(added())),
            Kind::Removed => ("−", Some(removed())),
        };
        let number = |at: Option<usize>| {
            div()
                .flex_none()
                .w(NUMBER)
                .text_right()
                .text_color(parts::number())
                .children(at.filter(|_| is_first).map(|at| (at + 1).to_string()))
        };
        div()
            .flex()
            .items_center()
            .min_w_full()
            .h(LINE_HEIGHT)
            .whitespace_nowrap()
            .when_some(color, |row, color| row.bg(color.opacity(0.13)))
            .child(number(line.old))
            .child(number(line.new))
            .child(
                div()
                    .flex_none()
                    .w(SIGN)
                    .text_center()
                    .text_color(color.unwrap_or(theme::muted()))
                    .when(is_first, |cell| cell.child(sign)),
            )
            .child(
                div()
                    .flex_none()
                    .child(StyledText::new(SharedString::from(shown.text[part].to_owned())).with_highlights(colors)),
            )
            .into_any_element()
    }
}

impl Render for ReviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.wrap(window, cx);
        let body = if self.too_large {
            message("It's too large to compare")
        } else if self.compared.is_none() {
            message("Comparing…")
        } else if self.rows.is_empty() {
            message("An empty file")
        } else {
            let handle = self.scroll.0.borrow().base_handle.clone();
            let list = uniform_list(
                "review-lines",
                self.wrapped.len(),
                cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .font(code_font())
            .text_size(CODE_SIZE)
            .text_color(theme::foreground());
            div()
                .relative()
                .size_full()
                .child(list)
                .child(scrollbar(handle, &self.scroll_drag))
                .into_any_element()
        };
        let width = self.width.clone();
        let measure = canvas(
            move |bounds, window, _| {
                // It's wrapped to that as it's next drawn.
                if width.replace(bounds.size.width) != bounds.size.width {
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(self.render_bar(cx))
            .child(div().relative().flex_1().min_h_0().child(measure).child(body))
    }
}
