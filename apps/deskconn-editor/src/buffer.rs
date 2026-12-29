//! The text being edited: its lines, its edits, and undoing them.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

/// What's selected, from an anchor to the head, where the caret is: byte offsets at character
/// boundaries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn at(offset: usize) -> Self {
        Self {
            anchor: offset,
            head: offset,
        }
    }

    pub fn range(self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    /// Where it is after an edit made elsewhere, as in another pane.
    pub fn shifted(self, splice: &Splice) -> Self {
        Self {
            anchor: splice.shift(self.anchor),
            head: splice.shift(self.head),
        }
    }
}

/// What an edit changed: the bytes at start, and the lines from line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Splice {
    pub start: usize,
    pub removed: usize,
    pub inserted: usize,
    pub line: usize,
    pub lines_removed: usize,
    pub lines_inserted: usize,
}

impl Splice {
    fn shift(&self, offset: usize) -> usize {
        if offset >= self.start + self.removed {
            offset - self.removed + self.inserted
        } else {
            offset.min(self.start)
        }
    }
}

struct Change {
    at: usize,
    removed: String,
    inserted: String,
}

/// What's undone at once.
struct Step {
    changes: Vec<Change>,
    before: Selection,
    after: Selection,
    /// Whether what's typed next goes with it.
    open: bool,
}

pub struct Buffer {
    text: String,
    /// Where each line starts. There's always one.
    starts: Vec<usize>,
    undo: Vec<Step>,
    redo: Vec<Step>,
}

impl Buffer {
    pub fn new(text: String) -> Self {
        let mut starts = vec![0];
        starts.extend(line_starts(&text, 0));
        Self {
            text,
            starts,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    /// The bytes of a line, without its line ending.
    pub fn line_range(&self, line: usize) -> Range<usize> {
        let end = match self.starts.get(line + 1) {
            Some(next) => next - 1,
            None => self.text.len(),
        };
        self.starts[line]..end
    }

    pub fn line(&self, line: usize) -> &str {
        &self.text[self.line_range(line)]
    }

    pub fn line_of(&self, offset: usize) -> usize {
        self.starts.partition_point(|&start| start <= offset) - 1
    }

    /// Puts text in place of range. Typing goes with what was typed just before it, to be undone
    /// together.
    pub fn edit(
        &mut self,
        range: Range<usize>,
        text: &str,
        before: Selection,
        after: Selection,
        typing: bool,
    ) -> Splice {
        let change = Change {
            at: range.start,
            removed: self.text[range.clone()].to_owned(),
            inserted: text.to_owned(),
        };
        let splice = self.splice(range, text);
        self.redo.clear();
        match self.undo.last_mut() {
            Some(step) if typing && step.open && step.after == before => {
                step.changes.push(change);
                step.after = after;
            }
            _ => self.undo.push(Step {
                changes: vec![change],
                before,
                after,
                open: typing,
            }),
        }
        splice
    }

    /// Has what's typed next undone on its own, as after the caret is moved.
    pub fn end_typing(&mut self) {
        if let Some(step) = self.undo.last_mut() {
            step.open = false;
        }
    }

    /// Undoes the last step, for what it changed, and what was selected before it.
    pub fn undo(&mut self) -> Option<(Vec<Splice>, Selection)> {
        let step = self.undo.pop()?;
        let undone = step.changes.iter().rev();
        let splices = undone
            .map(|change| self.splice(change.at..change.at + change.inserted.len(), &change.removed))
            .collect();
        let selection = step.before;
        self.redo.push(step);
        Some((splices, selection))
    }

    pub fn redo(&mut self) -> Option<(Vec<Splice>, Selection)> {
        let mut step = self.redo.pop()?;
        let splices = step
            .changes
            .iter()
            .map(|change| self.splice(change.at..change.at + change.removed.len(), &change.inserted))
            .collect();
        let selection = step.after;
        step.open = false;
        self.undo.push(step);
        Some((splices, selection))
    }

    fn splice(&mut self, range: Range<usize>, text: &str) -> Splice {
        let line = self.line_of(range.start);
        let last = self.line_of(range.end);
        self.text.replace_range(range.clone(), text);
        for start in &mut self.starts[last + 1..] {
            *start = *start - range.len() + text.len();
        }
        let new: Vec<usize> = line_starts(text, range.start).collect();
        let lines_inserted = new.len() + 1;
        self.starts.splice(line + 1..last + 1, new);
        Splice {
            start: range.start,
            removed: range.len(),
            inserted: text.len(),
            line,
            lines_removed: last - line + 1,
            lines_inserted,
        }
    }

    /// The character before offset, as a reader sees it, or the line's end before it.
    pub fn before(&self, offset: usize) -> usize {
        let start = self.line_range(self.line_of(offset)).start;
        if offset == start {
            return offset.saturating_sub(1);
        }
        let mut characters = self.text[start..offset].grapheme_indices(true);
        characters.next_back().map_or(start, |(at, _)| start + at)
    }

    pub fn after(&self, offset: usize) -> usize {
        let end = self.line_range(self.line_of(offset)).end;
        if offset == end {
            return (offset + 1).min(self.text.len());
        }
        let first = self.text[offset..end].graphemes(true).next();
        offset + first.map_or(0, str::len)
    }

    /// Where the word before offset starts, past the spaces between.
    pub fn word_before(&self, offset: usize) -> usize {
        let start = self.line_range(self.line_of(offset)).start;
        if offset == start {
            return self.before(offset);
        }
        let before = &self.text[start..offset];
        let trimmed = before.trim_end();
        let Some(last) = trimmed.chars().next_back() else {
            return start;
        };
        start + trimmed.trim_end_matches(|c| class(c) == class(last)).len()
    }

    pub fn word_after(&self, offset: usize) -> usize {
        let end = self.line_range(self.line_of(offset)).end;
        if offset == end {
            return self.after(offset);
        }
        let after = &self.text[offset..end];
        let trimmed = after.trim_start();
        let Some(first) = trimmed.chars().next() else {
            return end;
        };
        end - trimmed.trim_start_matches(|c| class(c) == class(first)).len()
    }

    /// The word at offset, or the run of spaces or of punctuation, as a double click selects.
    pub fn word_at(&self, offset: usize) -> Range<usize> {
        let line = self.line_range(self.line_of(offset));
        let after = &self.text[offset..line.end];
        let before = &self.text[line.start..offset];
        let Some(at) = after.chars().next().or_else(|| before.chars().next_back()) else {
            return offset..offset;
        };
        let same = |c: char| class(c) == class(at);
        let start = line.start + before.trim_end_matches(same).len();
        start..line.end - after.trim_start_matches(same).len()
    }

    /// The nearest character boundary at offset, or before it.
    pub fn boundary(&self, offset: usize) -> usize {
        self.text.floor_char_boundary(offset)
    }

    pub fn offset_of_utf16(&self, offset: usize) -> usize {
        let mut units = 0;
        for (at, c) in self.text.char_indices() {
            if units >= offset {
                return at;
            }
            units += c.len_utf16();
        }
        self.text.len()
    }

    pub fn to_utf16(&self, offset: usize) -> usize {
        self.text[..offset].chars().map(char::len_utf16).sum()
    }
}

/// Where the lines after text's first start, text being at offset.
fn line_starts(text: &str, offset: usize) -> impl Iterator<Item = usize> {
    text.match_indices('\n').map(move |(at, _)| offset + at + 1)
}

#[derive(PartialEq)]
enum Class {
    Space,
    Word,
    Punctuation,
}

fn class(c: char) -> Class {
    if c.is_whitespace() {
        Class::Space
    } else if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Punctuation
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_in(buffer: &mut Buffer, at: usize, text: &str) -> Splice {
        buffer.edit(at..at, text, Selection::at(at), Selection::at(at + text.len()), true)
    }

    #[test]
    fn lines_follow_the_edits() {
        let mut buffer = Buffer::new("one\ntwo\nthree".to_owned());
        assert_eq!((buffer.line_count(), buffer.line(1)), (3, "two"));
        let splice = buffer.edit(2..5, "x\ny\nz", Selection::at(2), Selection::at(7), false);
        assert_eq!(buffer.text(), "onx\ny\nzwo\nthree");
        assert_eq!((splice.line, splice.lines_removed, splice.lines_inserted), (0, 2, 3));
        assert_eq!(buffer.starts, Buffer::new(buffer.text.clone()).starts);
        assert_eq!(buffer.line(3), "three");
        assert_eq!((buffer.line_of(3), buffer.line_of(4), buffer.line_of(15)), (0, 1, 3));
        buffer.edit(0..15, "", Selection::at(0), Selection::at(0), false);
        assert_eq!((buffer.line_count(), buffer.line(0)), (1, ""));
    }

    #[test]
    fn a_line_at_the_end_is_there_to_type_in() {
        let buffer = Buffer::new("a\n".to_owned());
        assert_eq!((buffer.line_count(), buffer.line(1)), (2, ""));
        assert_eq!(buffer.after(1), 2);
        assert_eq!(buffer.after(2), 2);
        assert_eq!(buffer.before(2), 1);
    }

    #[test]
    fn typing_is_undone_together_until_the_caret_moves() {
        let mut buffer = Buffer::new("ab".to_owned());
        type_in(&mut buffer, 1, "x");
        type_in(&mut buffer, 2, "y");
        buffer.end_typing();
        type_in(&mut buffer, 3, "z");
        assert_eq!(buffer.text(), "axyzb");
        assert_eq!(buffer.undo().unwrap().1, Selection::at(3));
        assert_eq!(buffer.text(), "axyb");
        assert_eq!(buffer.undo().unwrap().1, Selection::at(1));
        assert_eq!(buffer.text(), "ab");
        assert!(buffer.undo().is_none());
        assert_eq!(buffer.redo().unwrap().1, Selection::at(3));
        buffer.redo();
        assert_eq!(buffer.text(), "axyzb");
        buffer.undo();
        type_in(&mut buffer, 0, "new");
        assert!(buffer.redo().is_none());
    }

    #[test]
    fn a_selection_elsewhere_stays_on_its_text() {
        let mut buffer = Buffer::new("one two".to_owned());
        let splice = type_in(&mut buffer, 0, "a ");
        assert_eq!(
            Selection { anchor: 4, head: 7 }.shifted(&splice),
            Selection { anchor: 6, head: 9 }
        );
        let splice = buffer.edit(0..6, "", Selection::at(0), Selection::at(0), false);
        assert_eq!(
            Selection { anchor: 3, head: 9 }.shifted(&splice),
            Selection { anchor: 0, head: 3 }
        );
    }

    #[test]
    fn moves_by_characters_and_words() {
        let buffer = Buffer::new("let café = e\u{301}x;\n  next".to_owned());
        assert_eq!(buffer.word_after(0), 3);
        assert_eq!(buffer.word_after(3), "let café".len());
        assert_eq!(buffer.word_before("let café".len()), 4);
        // An accent is with its letter.
        let e = "let café = ".len();
        assert_eq!(buffer.after(e), e + 3);
        assert_eq!(buffer.before(e + 3), e);
        let next = buffer.line_range(1);
        assert_eq!(buffer.word_before(next.end), next.start + 2);
        assert_eq!(buffer.word_before(next.start + 2), next.start);
        assert_eq!(buffer.word_before(next.start), next.start - 1);
        assert_eq!(buffer.word_at(6), 4..9);
        assert_eq!(buffer.word_at(next.end), next.start + 2..next.end);
    }

    #[test]
    fn utf16_offsets_are_the_platforms() {
        let buffer = Buffer::new("a😀é".to_owned());
        assert_eq!((buffer.to_utf16(5), buffer.to_utf16(7)), (3, 4));
        assert_eq!((buffer.offset_of_utf16(3), buffer.offset_of_utf16(4)), (5, 7));
    }
}
