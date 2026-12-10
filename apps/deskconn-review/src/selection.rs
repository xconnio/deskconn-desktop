//! Text selected in a diff: from where a press started to where it's dragged, across lines, and
//! what copying it gives: only what's selected, and, when it's whole lines, as a diff, each with
//! its +, - or space.

use crate::diff::{Kind, Line};

/// A place in the diff: a line, and a byte offset in its text, at a character boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

/// What's selected: from the anchor, where it started, to the head, where it's been dragged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Pos,
    pub head: Pos,
}

impl Selection {
    /// Nothing selected yet, at pos: as a press starts.
    pub fn at(pos: Pos) -> Self {
        Self { anchor: pos, head: pos }
    }

    /// Its start and end, in order.
    pub fn range(&self) -> (Pos, Pos) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// What's selected of line, whose text is len long: its start and end, if any of it is. A
    /// line the selection goes past is selected to its end.
    pub fn on_line(&self, line: usize, len: usize) -> Option<(usize, usize)> {
        if self.is_empty() {
            return None;
        }
        let (start, end) = self.range();
        if line < start.line || line > end.line {
            return None;
        }
        let from = if line == start.line { start.col.min(len) } else { 0 };
        let to = if line == end.line { end.col.min(len) } else { len };
        // A line the selection only goes through the end of, onto the next, is still selected:
        // its line break is.
        (from < to || line < end.line).then_some((from, to))
    }

    /// Whether line's sign, its +, - or space, is selected with it: when the selection is of more
    /// than one line and has all of this one from its start. Part of a line is only its text.
    pub fn has_sign(&self, line: usize) -> bool {
        let (start, end) = self.range();
        start.line < end.line && (start.line..=end.line).contains(&line) && (line > start.line || start.col == 0)
    }

    /// The word around pos in lines, as a double click selects it.
    pub fn word(lines: &[Line], pos: Pos) -> Self {
        let text = lines.get(pos.line).map_or("", |line| line.text.as_ref());
        let col = pos.col.min(text.len());
        let start = text[..col]
            .char_indices()
            .rev()
            .take_while(|(_, c)| is_word(*c))
            .last()
            .map_or(col, |(at, _)| at);
        let end = text[col..].find(|c| !is_word(c)).map_or(text.len(), |at| col + at);
        Self {
            anchor: Pos {
                line: pos.line,
                col: start,
            },
            head: Pos {
                line: pos.line,
                col: end,
            },
        }
    }

    /// The whole of line in lines, as a triple click selects it.
    pub fn line(lines: &[Line], line: usize) -> Self {
        let len = lines.get(line).map_or(0, |line| line.text.len());
        Self {
            anchor: Pos { line, col: 0 },
            head: Pos { line, col: len },
        }
    }

    /// All of lines.
    pub fn all(lines: &[Line]) -> Self {
        let last = lines.len().saturating_sub(1);
        Self {
            anchor: Pos::default(),
            head: Pos {
                line: last,
                col: lines.last().map_or(0, |line| line.text.len()),
            },
        }
    }

    /// What's selected of lines: across lines, as a diff, each line from its start with its +, -
    /// or space first, and the lines left out said as such, for it to read as a diff wherever
    /// it's pasted.
    pub fn copied(&self, lines: &[Line]) -> String {
        let mut copied = String::new();
        let (start, end) = self.range();
        for (at, line) in lines.iter().enumerate().take(end.line + 1).skip(start.line) {
            let Some((from, to)) = self.on_line(at, line.text.len()) else {
                continue;
            };
            let sign = match line.kind {
                Kind::Added => "+",
                Kind::Removed => "-",
                Kind::Skipped => {
                    let count = line.old.unwrap_or_default();
                    let lines = if count == 1 { "line" } else { "lines" };
                    copied.push_str(&format!("@@ {count} unchanged {lines} @@\n"));
                    continue;
                }
                _ => " ",
            };
            if self.has_sign(at) {
                copied.push_str(sign);
            }
            copied.push_str(&line.text[from..to]);
            copied.push('\n');
        }
        // The last line's break only if it was selected, as in any text.
        let past_the_end =
            end.line + 1 >= lines.len() && end.col >= lines.get(end.line).map_or(0, |line| line.text.len());
        if !past_the_end && copied.ends_with('\n') {
            copied.pop();
        }
        copied
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(kind: Kind, text: &str) -> Line {
        Line {
            kind,
            old: Some(1),
            new: Some(1),
            text: text.to_owned().into(),
        }
    }

    fn lines() -> Vec<Line> {
        vec![
            line(Kind::Unchanged, "fn main() {"),
            line(Kind::Removed, "    old();"),
            line(Kind::Added, "    new_call();"),
            line(Kind::Unchanged, "}"),
        ]
    }

    #[test]
    fn copying_lines_keeps_their_signs() {
        let lines = lines();
        let selection = Selection {
            anchor: Pos { line: 1, col: 0 },
            head: Pos { line: 2, col: 15 },
        };
        assert_eq!(selection.copied(&lines), "-    old();\n+    new_call();");
    }

    #[test]
    fn part_of_a_line_is_only_its_text() {
        let lines = lines();
        let selection = Selection {
            anchor: Pos { line: 2, col: 4 },
            head: Pos { line: 2, col: 8 },
        };
        assert_eq!(selection.copied(&lines), "new_");
        assert!(!selection.has_sign(2));
        // A whole line alone, too.
        assert_eq!(Selection::line(&lines, 1).copied(&lines), "    old();");
    }

    #[test]
    fn selecting_all_copies_the_whole_diff() {
        let lines = lines();
        assert_eq!(
            Selection::all(&lines).copied(&lines),
            " fn main() {\n-    old();\n+    new_call();\n }\n"
        );
    }

    #[test]
    fn dragging_backwards_selects_the_same() {
        let lines = lines();
        let selection = Selection {
            anchor: Pos { line: 2, col: 8 },
            head: Pos { line: 1, col: 4 },
        };
        // The first line, from partway, without its sign.
        assert_eq!(selection.copied(&lines), "old();\n+    new_");
        assert!(!selection.has_sign(1));
        assert!(selection.has_sign(2));
        assert_eq!(selection.on_line(1, 10), Some((4, 10)));
        assert_eq!(selection.on_line(2, 15), Some((0, 8)));
        assert_eq!(selection.on_line(3, 1), None);
    }

    #[test]
    fn a_double_click_selects_a_word() {
        let lines = lines();
        let word = Selection::word(&lines, Pos { line: 2, col: 6 });
        assert_eq!(word.copied(&lines), "new_call");
    }

    #[test]
    fn a_press_alone_selects_nothing() {
        let lines = lines();
        let selection = Selection::at(Pos { line: 1, col: 3 });
        assert_eq!(selection.copied(&lines), "");
        assert_eq!(selection.on_line(1, 10), None);
    }
}
