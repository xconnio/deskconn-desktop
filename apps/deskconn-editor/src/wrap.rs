//! Long lines, wrapped into as many rows as it takes to show them.

use std::ops::Range;
use std::sync::Arc;

use deskconn_ui::zoom::to_pixels;
use gpui::{IndentAdjustment, LineFragment, Pixels, ShapedLine, TextSystem, Window, px};

use crate::buffer::{Buffer, Splice};
use crate::line::{Shown, TAB, columns};
use crate::view::{CODE_SIZE, advance, code_font};

/// How wide rows may be, and how wide the text is that's in them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wrap {
    width: Pixels,
    size: Pixels,
    advance: Pixels,
}

impl Wrap {
    pub fn new(width: Pixels, window: &Window) -> Self {
        let advance = advance(window);
        Self {
            // Room for a tab at least, however narrow the pane.
            width: width.max(advance * TAB as f32),
            size: to_pixels(CODE_SIZE, window),
            advance,
        }
    }

    /// Whether a line's sure to be in one row, which is quick to tell, as most are.
    fn fits(&self, line: &str) -> bool {
        // A character that isn't ASCII may take two columns.
        let widest = if line.is_ascii() { 1. } else { 2. };
        self.advance * (columns(line) as f32 * widest) <= self.width
    }

    /// Where a line's rows after the first start, in what's shown of it.
    pub fn breaks(&self, line: &str, shown: &Shown, text: &Arc<TextSystem>) -> Vec<usize> {
        if self.fits(line) {
            return Vec::new();
        }
        let mut wrapper = text.line_wrapper(code_font(), self.size);
        let fragments = [LineFragment::text(&shown.text)];
        let breaks = wrapper.wrap_line(&fragments, self.width, IndentAdjustment::NoIndent);
        breaks.map(|at| at.ix).collect()
    }

    fn count(&self, line: &str, text: &Arc<TextSystem>) -> u32 {
        if self.fits(line) {
            return 1;
        }
        self.breaks(line, &Shown::new(line), text).len() as u32 + 1
    }
}

/// How many rows each line of a text takes, and so where each is.
pub struct Rows {
    /// None until it's known how much room there is: each line is a row till then.
    wrap: Option<Wrap>,
    /// 0 for a line that's yet to be counted.
    counts: Vec<u32>,
    /// The first row of each line, and then how many there are.
    starts: Vec<usize>,
}

impl Rows {
    pub fn new(lines: usize) -> Self {
        let mut rows = Self {
            wrap: None,
            counts: vec![1; lines],
            starts: Vec::new(),
        };
        rows.add_up();
        rows
    }

    pub fn wrap(&self) -> Option<Wrap> {
        self.wrap
    }

    /// Wraps all of a text.
    pub fn lay_out(&mut self, wrap: Option<Wrap>, buffer: &Buffer, text: &Arc<TextSystem>) {
        self.wrap = wrap;
        self.counts = vec![0; buffer.line_count()];
        self.count(buffer, text);
    }

    /// Wraps the lines that were edited.
    pub fn edited(&mut self, splices: &[Splice], buffer: &Buffer, text: &Arc<TextSystem>) {
        for splice in splices {
            let end = (splice.line + splice.lines_removed).min(self.counts.len());
            let new = std::iter::repeat_n(0, splice.lines_inserted);
            self.counts.splice(splice.line.min(end)..end, new);
        }
        self.count(buffer, text);
    }

    fn count(&mut self, buffer: &Buffer, text: &Arc<TextSystem>) {
        // If not, there's another edit to hear of.
        if self.counts.len() == buffer.line_count() {
            for (line, count) in self.counts.iter_mut().enumerate().filter(|(_, count)| **count == 0) {
                *count = self.wrap.map_or(1, |wrap| wrap.count(buffer.line(line), text));
            }
        }
        self.add_up();
    }

    fn add_up(&mut self) {
        let mut row = 0;
        self.starts.clear();
        self.starts.push(0);
        self.starts.extend(self.counts.iter().map(|&count| {
            row += count.max(1) as usize;
            row
        }));
    }

    /// How many there are.
    pub fn len(&self) -> usize {
        self.starts.last().copied().unwrap_or(0)
    }

    /// The first row of a line.
    pub fn of_line(&self, line: usize) -> usize {
        self.starts.get(line).copied().unwrap_or(self.len())
    }

    /// The line that a row is of.
    pub fn line_at(&self, row: usize) -> usize {
        let line = self.starts.partition_point(|&start| start <= row).saturating_sub(1);
        line.min(self.counts.len().saturating_sub(1))
    }
}

/// A line laid out in its rows.
pub struct Laid {
    shown: Shown,
    /// Where each row starts in what's shown, and where the last ends.
    ends: Vec<usize>,
    pub rows: Vec<ShapedLine>,
}

impl Laid {
    pub fn new(shown: Shown, breaks: &[usize], shaped: ShapedLine) -> Self {
        let mut ends = vec![0];
        let mut rows = Vec::with_capacity(breaks.len() + 1);
        let mut rest = shaped;
        for &at in breaks {
            let (row, after) = rest.split_at(at - ends.last().copied().unwrap_or(0));
            rows.push(row);
            rest = after;
            ends.push(at);
        }
        rows.push(rest);
        ends.push(shown.text.len());
        Self { shown, ends, rows }
    }

    fn row_of(&self, shown: usize) -> usize {
        self.ends[1..self.rows.len()].partition_point(|&start| start <= shown)
    }

    /// The row that an offset in the line is in, and how far across. One where a row ends is where
    /// the next one starts.
    pub fn place(&self, offset: usize) -> (usize, Pixels) {
        let shown = self.shown.shown(offset);
        let row = self.row_of(shown);
        (row, self.rows[row].x_for_index(shown - self.ends[row]))
    }

    /// The offset in the line that's nearest to a place across a row.
    pub fn offset(&self, row: usize, x: Pixels) -> usize {
        let row = row.min(self.rows.len() - 1);
        let end = self.ends[row + 1];
        let mut at = self.ends[row] + self.rows[row].closest_index_for_x(x);
        if at >= end && row + 1 < self.rows.len() {
            // Its end is the next one's start: before the last character, then, to be in this one.
            let last = self.shown.text[self.ends[row]..end].char_indices().next_back();
            at = self.ends[row] + last.map_or(0, |(at, _)| at);
        }
        self.shown.text(at)
    }

    /// The offset in the line that a row starts at.
    pub fn row_start(&self, row: usize) -> usize {
        self.shown.text(self.ends[row])
    }

    /// Where a range of the line is: in which rows, and from where to where across each.
    pub fn spans(&self, range: Range<usize>) -> Vec<(usize, Pixels, Pixels)> {
        let (start, end) = (self.shown.shown(range.start), self.shown.shown(range.end));
        let (first, last) = (self.row_of(start), self.row_of(end));
        let spans = (first..=last).map(|row| {
            let from = start.max(self.ends[row]) - self.ends[row];
            let to = end.min(self.ends[row + 1]) - self.ends[row];
            let x = |at: usize| {
                if at == 0 {
                    px(0.)
                } else {
                    self.rows[row].x_for_index(at)
                }
            };
            (row, x(from), x(to))
        });
        // One that ends where a row starts isn't in it.
        spans.filter(|(row, from, to)| *row == first || from < to).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(counts: &[u32]) -> Rows {
        let mut rows = Rows::new(0);
        rows.counts = counts.to_vec();
        rows.add_up();
        rows
    }

    #[test]
    fn lines_are_as_many_rows_down_as_those_above_take() {
        let rows = rows(&[1, 3, 1]);
        assert_eq!(rows.len(), 5);
        assert_eq!([0, 1, 2, 3].map(|line| rows.of_line(line)), [0, 1, 4, 5]);
        assert_eq!([0, 1, 2, 3, 4, 9].map(|row| rows.line_at(row)), [0, 1, 1, 1, 2, 2]);
    }

    #[test]
    fn a_short_line_is_one_row() {
        let wrap = Wrap {
            width: px(80.),
            size: px(14.),
            advance: px(8.),
        };
        assert!(wrap.fits("0123456789"));
        assert!(!wrap.fits("0123456789a"));
        assert!(!wrap.fits("\t\t0123"));
        // Those that may take two columns.
        assert!(wrap.fits("ééééé") && !wrap.fits("éééééé"));
    }
}
