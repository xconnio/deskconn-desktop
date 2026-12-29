//! What changed in a file since it was last committed: marks beside its lines, and all of it, line
//! by line, to review.

use std::collections::HashSet;
use std::ops::Range;
use std::time::Duration;

use similar::{Algorithm, DiffOp, TextDiff};

/// The largest text that's compared.
const MAX_SIZE: usize = 2 * 1024 * 1024;
/// How long to look for the smallest difference: after that, it's only a larger one.
const TIMEOUT: Duration = Duration::from_secs(2);
/// How many unchanged lines are shown around changes, when the rest are left out.
pub const CONTEXT: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Added,
    Modified,
    /// Lines were removed after the line before its range, which is empty.
    Removed,
}

fn compare(old: &str, new: &str) -> Option<Vec<DiffOp>> {
    if old.len() > MAX_SIZE || new.len() > MAX_SIZE {
        return None;
    }
    // By the lines a Buffer has: the diff's own would end at a lone `\r` too.
    let (old, new): (Vec<_>, Vec<_>) = (old.split_inclusive('\n').collect(), new.split_inclusive('\n').collect());
    let mut diff = TextDiff::configure();
    let diff = diff.algorithm(Algorithm::Myers).timeout(TIMEOUT);
    Some(diff.diff_slices(&old, &new).ops().to_vec())
}

/// The lines of new that aren't as old has them, by number from 0.
pub fn marks(old: &str, new: &str) -> Vec<(Range<usize>, Mark)> {
    let Some(ops) = compare(old, new) else {
        return Vec::new();
    };
    let mut marks: Vec<(Range<usize>, Mark)> = Vec::new();
    for op in ops {
        let lines = op.new_range();
        let mark = match op {
            DiffOp::Equal { .. } => continue,
            DiffOp::Insert { .. } => Mark::Added,
            DiffOp::Delete { .. } => Mark::Removed,
            DiffOp::Replace { .. } => Mark::Modified,
        };
        match marks.last_mut() {
            // Lines removed right before others are added are changed into them.
            Some(last) if last.0.end == lines.start && last.1 != mark && !lines.is_empty() => {
                *last = (last.0.start..lines.end, Mark::Modified);
            }
            Some(last) if last.0.end == lines.start && mark == Mark::Removed => last.1 = Mark::Modified,
            _ => marks.push((lines, mark)),
        }
    }
    marks
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Unchanged,
    Added,
    Removed,
}

/// A line of either side, by its number in each, from 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: Kind,
    pub old: Option<usize>,
    pub new: Option<usize>,
}

/// Every line of both, those removed before those added in their place; None if either is too
/// large.
pub fn lines(old: &str, new: &str) -> Option<Vec<Line>> {
    let line = |kind, old, new| Line { kind, old, new };
    let mut lines = Vec::new();
    for op in compare(old, new)? {
        let (old, new) = (op.old_range(), op.new_range());
        if let DiffOp::Equal { .. } = op {
            lines.extend(
                old.zip(new)
                    .map(|(old, new)| line(Kind::Unchanged, Some(old), Some(new))),
            );
        } else {
            lines.extend(old.map(|old| line(Kind::Removed, Some(old), None)));
            lines.extend(new.map(|new| line(Kind::Added, None, Some(new))));
        }
    }
    Some(lines)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Line(usize),
    /// Unchanged lines left out: from which, and how many.
    Fold(usize, usize),
}

/// The lines to show: all of them, or those that changed, with a few around them, and those from
/// where it's been opened.
pub fn rows(lines: &[Line], whole: bool, opened: &HashSet<usize>) -> Vec<Row> {
    if whole {
        return (0..lines.len()).map(Row::Line).collect();
    }
    let mut shown = vec![false; lines.len()];
    for (at, line) in lines.iter().enumerate() {
        if line.kind != Kind::Unchanged {
            shown[at.saturating_sub(CONTEXT)..(at + CONTEXT + 1).min(lines.len())].fill(true);
        }
    }
    let mut rows = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let same = shown[at..].iter().take_while(|&&is| is == shown[at]).count();
        // A line alone takes as much room as saying it's left out.
        if shown[at] || same == 1 || opened.contains(&at) {
            rows.extend((at..at + same).map(Row::Line));
        } else {
            rows.push(Row::Fold(at, same));
        }
        at += same;
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_what_was_added_changed_and_removed() {
        assert_eq!(marks("a\nb\n", "a\nb\n"), []);
        assert_eq!(marks("a\nb\n", "a\nx\nb\n"), [(1..2, Mark::Added)]);
        assert_eq!(marks("a\nb\nc\n", "a\nx\nc\n"), [(1..2, Mark::Modified)]);
        assert_eq!(marks("a\nb\nc\n", "a\nc\n"), [(1..1, Mark::Removed)]);
        assert_eq!(marks("", "a\n"), [(0..1, Mark::Added)]);
    }

    #[test]
    fn a_lone_carriage_return_ends_no_line() {
        let (old, new) = ("a\rb\rc\nd\n", "a\rb\rc\ne\r\n");
        assert_eq!(marks(old, new), [(1..2, Mark::Modified)]);
        let (before, after) = (
            crate::buffer::Buffer::new(old.into()),
            crate::buffer::Buffer::new(new.into()),
        );
        for line in lines(old, new).unwrap() {
            line.old.map(|at| before.line(at));
            line.new.map(|at| after.line(at));
        }
        assert_eq!(lines(old, new).unwrap().len(), 3);
    }

    #[test]
    fn unchanged_lines_are_left_out_until_opened() {
        let old: String = (0..20).map(|n| format!("{n}\n")).collect();
        let lines = lines(&old, &old.replace("10\n", "ten\n")).unwrap();
        assert_eq!(lines.len(), 21);
        assert_eq!((lines[10].kind, lines[11].kind), (Kind::Removed, Kind::Added));
        assert_eq!((lines[12].old, lines[12].new), (Some(11), Some(11)));
        let folded = rows(&lines, false, &HashSet::new());
        assert_eq!(folded.first(), Some(&Row::Fold(0, 7)));
        assert_eq!(folded.last(), Some(&Row::Fold(15, 6)));
        assert_eq!(folded.len(), 10);
        assert_eq!(rows(&lines, false, &HashSet::from([0])).len(), 16);
        assert_eq!(rows(&lines, true, &HashSet::new()).len(), 21);
    }
}
