//! A file's changes as the review shows them: its changed lines, with a few around them, and
//! the unchanged lines between left out.

use gpui::SharedString;
use similar::{ChangeTag, TextDiff};

/// How many unchanged lines are shown around changes.
const CONTEXT: usize = 3;
/// How many spaces a tab is shown as.
const TAB: &str = "    ";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Unchanged,
    Added,
    Removed,
    /// Unchanged lines left out, as many as its `count`.
    Skipped,
}

#[derive(Clone, Debug)]
pub struct Line {
    pub kind: Kind,
    /// The line's numbers in the old file and the new one, from 1, where it's in them; for
    /// skipped lines, the count left out, in `old`.
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: SharedString,
}

#[derive(Clone, Debug, Default)]
pub struct Diff {
    pub lines: Vec<Line>,
    pub added: usize,
    pub removed: usize,
    /// The line with the most characters, which sets how wide the diff scrolls.
    pub longest: usize,
}

/// The changes from old to new, by lines.
pub fn diff(old: &str, new: &str) -> Diff {
    let text = TextDiff::from_lines(old, new);
    let mut diff = Diff::default();
    let mut longest = 0;
    // Where the last group ended in the old file, to count what's skipped before the next.
    let mut old_end = 0;
    let groups = text.grouped_ops(CONTEXT);
    let old_len = text.old_slices().len();
    for group in &groups {
        let Some(first) = group.first() else { continue };
        let start = first.old_range().start;
        if start > old_end {
            diff.lines.push(skipped(start - old_end));
        }
        for op in group {
            for change in text.iter_changes(op) {
                let kind = match change.tag() {
                    ChangeTag::Equal => Kind::Unchanged,
                    ChangeTag::Insert => {
                        diff.added += 1;
                        Kind::Added
                    }
                    ChangeTag::Delete => {
                        diff.removed += 1;
                        Kind::Removed
                    }
                };
                let line = shown(change.value());
                let chars = line.chars().count();
                if chars > longest {
                    longest = chars;
                    diff.longest = diff.lines.len();
                }
                diff.lines.push(Line {
                    kind,
                    old: change.old_index().map(number),
                    new: change.new_index().map(number),
                    text: line.into(),
                });
            }
        }
        old_end = group.last().map_or(old_end, |op| op.old_range().end);
    }
    if !groups.is_empty() && old_len > old_end {
        diff.lines.push(skipped(old_len - old_end));
    }
    diff
}

fn number(index: usize) -> u32 {
    u32::try_from(index + 1).unwrap_or(u32::MAX)
}

fn skipped(count: usize) -> Line {
    Line {
        kind: Kind::Skipped,
        old: Some(u32::try_from(count).unwrap_or(u32::MAX)),
        new: None,
        text: SharedString::default(),
    }
}

/// A line as it's shown: without its line ending, with tabs as spaces, and without other control
/// characters.
fn shown(line: &str) -> String {
    line.trim_end_matches(['\n', '\r'])
        .replace('\t', TAB)
        .chars()
        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(diff: &Diff) -> Vec<Kind> {
        diff.lines.iter().map(|line| line.kind).collect()
    }

    #[test]
    fn shows_changes_with_lines_around_them() {
        let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        let new = old.replace("line 10\n", "line ten\n");
        let diff = diff(&old, &new);
        assert_eq!((diff.added, diff.removed), (1, 1));
        use Kind::*;
        assert_eq!(
            kinds(&diff),
            [
                Skipped, Unchanged, Unchanged, Unchanged, Removed, Added, Unchanged, Unchanged, Unchanged, Skipped
            ]
        );
        // Lines 1 to 6 before, 14 to 20 after.
        assert_eq!(diff.lines[0].old, Some(6));
        assert_eq!(diff.lines[9].old, Some(7));
        assert_eq!((diff.lines[4].old, diff.lines[4].new), (Some(10), None));
        assert_eq!((diff.lines[5].old, diff.lines[5].new), (None, Some(10)));
        assert_eq!(diff.lines[5].text, "line ten");
    }

    #[test]
    fn a_new_file_is_all_added() {
        let diff = diff("", "a\nb\n");
        assert_eq!(kinds(&diff), [Kind::Added, Kind::Added]);
        assert_eq!(diff.lines[1].new, Some(2));
    }

    #[test]
    fn nothing_changed_is_nothing_shown() {
        assert!(diff("same\n", "same\n").lines.is_empty());
    }

    #[test]
    fn tabs_and_controls_are_shown_plainly() {
        let diff = diff("", "\tx\u{1b}y\r\n");
        assert_eq!(diff.lines[0].text, "    x\u{fffd}y");
    }
}
