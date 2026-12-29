//! A line as it's shown: with its tabs as spaces, up to their stops, and a sign for each other
//! control character. Offsets in it aren't those in the text, then.

use std::ops::Range;

use gpui::{Font, Hsla, Pixels, ShapedLine, SharedString, TextRun, UnderlineStyle, Window, px, rgb};

use crate::highlight::Span;

pub const TAB: usize = 4;
/// How much of a line is shown: past it, as in a minified file, it'd take too long to lay out.
// ponytail: laying out only the part in view would show the rest.
const MAX_SHOWN: usize = 10_000;

/// How many columns a line takes, but for those of characters that take two.
pub fn columns(line: &str) -> usize {
    let mut columns = 0;
    for c in line.chars() {
        columns += if c == '\t' { TAB - columns % TAB } else { 1 };
    }
    columns
}

pub struct Shown {
    pub text: String,
    /// What isn't shown as it is: where it is in the text, and as it's shown.
    shifts: Vec<(Range<usize>, Range<usize>)>,
    length: usize,
}

impl Shown {
    pub fn new(line: &str) -> Self {
        let mut length = line.floor_char_boundary(MAX_SHOWN);
        let mut text = String::with_capacity(length);
        let mut shifts = Vec::new();
        let mut column = 0;
        for (at, c) in line[..length].char_indices() {
            if c == '\t' {
                let (width, start) = (TAB - column % TAB, text.len());
                text.extend(std::iter::repeat_n(' ', width));
                column += width;
                shifts.push((at..at + 1, start..text.len()));
                continue;
            }
            column += 1;
            if c.is_control() {
                let start = text.len();
                text.push('\u{fffd}');
                shifts.push((at..at + c.len_utf8(), start..text.len()));
            } else {
                text.push(c);
            }
        }
        if length < line.len() {
            text.push('…');
        } else {
            length = line.len();
        }
        Self { text, shifts, length }
    }

    /// Where an offset in the text is in what's shown.
    pub fn shown(&self, offset: usize) -> usize {
        let offset = offset.min(self.length);
        let before = self.shifts.partition_point(|(text, _)| text.end <= offset);
        match before.checked_sub(1).map(|last| &self.shifts[last]) {
            Some((text, shown)) => shown.end + offset - text.end,
            None => offset,
        }
    }

    /// Where an offset in what's shown is in the text.
    pub fn text(&self, offset: usize) -> usize {
        let before = self.shifts.partition_point(|(_, shown)| shown.start <= offset);
        let at = match before.checked_sub(1).map(|last| &self.shifts[last]) {
            // In a tab, the nearer side of it.
            Some((text, shown)) if offset < shown.end => {
                if offset - shown.start < shown.end - offset {
                    text.start
                } else {
                    text.end
                }
            }
            Some((text, shown)) => text.end + offset - shown.end,
            None => offset,
        };
        at.min(self.length)
    }

    /// Lays the line out, in the colors of spans, whose offsets are the text's, with what's marked
    /// underlined, as what's being composed is.
    pub fn shape(
        &self,
        spans: &[Span],
        marked: Option<Range<usize>>,
        (font, size, color): (&Font, Pixels, Hsla),
        window: &Window,
    ) -> ShapedLine {
        let mut ends: Vec<(usize, Hsla)> = Vec::with_capacity(spans.len() + 1);
        for &(end, span) in spans {
            // Those of a line since edited may end anywhere.
            let end = self.text.floor_char_boundary(self.shown(end));
            if ends.last().map_or(0, |last| last.0) < end {
                ends.push((end, rgb(span).into()));
            }
        }
        if ends.last().map_or(0, |last| last.0) < self.text.len() {
            ends.push((self.text.len(), color));
        }
        let marked = marked.map(|marked| self.shown(marked.start)..self.shown(marked.end));
        let mut runs = Vec::with_capacity(ends.len());
        let mut start = 0;
        for (end, color) in ends {
            let cuts = marked.iter().flat_map(|marked| [marked.start, marked.end]);
            let cuts: Vec<_> = cuts.filter(|&cut| start < cut && cut < end).chain([end]).collect();
            for cut in cuts {
                let underlined = marked.as_ref().is_some_and(|marked| marked.contains(&start));
                runs.push(TextRun {
                    len: cut - start,
                    font: font.clone(),
                    color,
                    background_color: None,
                    underline: underlined.then_some(UnderlineStyle {
                        color: Some(color),
                        thickness: px(1.),
                        wavy: false,
                    }),
                    strikethrough: None,
                });
                start = cut;
            }
        }
        let text = SharedString::from(self.text.clone());
        window.text_system().shape_line(text, size, &runs, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_go_to_their_stops() {
        assert_eq!(columns("a\tb\t"), 8);
        let shown = Shown::new("a\tb\tc");
        assert_eq!(shown.text, "a   b   c");
        assert_eq!([0, 1, 2, 3, 4, 5].map(|at| shown.shown(at)), [0, 1, 4, 5, 8, 9]);
        assert_eq!([0, 1, 4, 5, 8, 9].map(|at| shown.text(at)), [0, 1, 2, 3, 4, 5]);
        // Inside a tab, the nearer side of it.
        assert_eq!((shown.text(2), shown.text(3)), (1, 2));
    }

    #[test]
    fn control_characters_are_seen() {
        let shown = Shown::new("a\rb");
        assert_eq!(shown.text, "a\u{fffd}b");
        assert_eq!([0, 1, 2, 3].map(|at| shown.shown(at)), [0, 1, 4, 5]);
        assert_eq!([0, 1, 4, 5].map(|at| shown.text(at)), [0, 1, 2, 3]);
    }

    #[test]
    fn a_long_line_is_cut_short() {
        let shown = Shown::new(&"é".repeat(MAX_SHOWN));
        assert_eq!(shown.text.len(), MAX_SHOWN + '…'.len_utf8());
        assert_eq!(shown.shown(MAX_SHOWN * 2), MAX_SHOWN);
        assert_eq!(shown.text(shown.text.len()), MAX_SHOWN);
    }
}
