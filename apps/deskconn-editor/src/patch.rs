//! What changed in a file, as `com.deskconn.file.edit` takes it: in diff-match-patch's text
//! format, with offsets in bytes, as the daemon's Go has them.

use std::fmt::Write;
use std::ops::Range;
use std::time::Duration;

use similar::{Algorithm, DiffOp, TextDiff};

/// How much of the text around a change goes with it, for it to be found by.
const CONTEXT: usize = 24;
/// How long to look for the smallest patch: after that, it's only a larger one.
const TIMEOUT: Duration = Duration::from_secs(1);

/// The patch that makes old new; empty if they're the same.
pub fn patch(old: &str, new: &str) -> String {
    let changes = changes(old, new);
    let mut patch = String::new();
    for (index, (from, to)) in changes.iter().enumerate() {
        let after_last = index.checked_sub(1).map_or(0, |last| changes[last].0.end);
        let before_next = changes.get(index + 1).map_or(old.len(), |next| next.0.start);
        let start = old
            .floor_char_boundary(from.start.saturating_sub(CONTEXT))
            .max(after_last);
        let end = old.ceil_char_boundary(from.end + CONTEXT).min(before_next);
        let (before, after) = (from.start - start, end - from.end);
        let _ = writeln!(
            patch,
            "@@ -{} +{} @@",
            coordinates(start, before + from.len() + after),
            coordinates(to.start - before, before + to.len() + after),
        );
        let parts = [
            (' ', &old[start..from.start]),
            ('-', &old[from.clone()]),
            ('+', &new[to.clone()]),
            (' ', &old[from.end..end]),
        ];
        for (sign, text) in parts {
            if !text.is_empty() {
                patch.push(sign);
                escape(text, &mut patch);
                patch.push('\n');
            }
        }
    }
    patch
}

/// The ranges that differ, of old and of new.
fn changes(old: &str, new: &str) -> Vec<(Range<usize>, Range<usize>)> {
    let diff = TextDiff::configure()
        .algorithm(Algorithm::Myers)
        .timeout(TIMEOUT)
        .diff_lines(old, new);
    let ends = |lines: &[&str]| {
        let mut ends = vec![0];
        for line in lines {
            ends.push(ends[ends.len() - 1] + line.len());
        }
        ends
    };
    let (old_ends, new_ends) = (ends(diff.old_slices()), ends(diff.new_slices()));
    // What's between the lines that are the same.
    let mut changes: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    let (mut old_at, mut new_at) = (0, 0);
    let end = (diff.old_slices().len(), diff.new_slices().len(), 0);
    let same = diff.ops().iter().filter_map(|op| match *op {
        DiffOp::Equal {
            old_index,
            new_index,
            len,
        } => Some((old_index, new_index, len)),
        _ => None,
    });
    for (old_line, new_line, length) in same.chain([end]) {
        if old_at < old_line || new_at < new_line {
            changes.push((
                old_ends[old_at]..old_ends[old_line],
                new_ends[new_at]..new_ends[new_line],
            ));
        }
        (old_at, new_at) = (old_line + length, new_line + length);
    }
    for (from, to) in &mut changes {
        let (a, b) = (&old[from.clone()], &new[to.clone()]);
        let same = |(a, b): &(char, char)| a == b;
        let length = |pair: (char, char)| pair.0.len_utf8();
        let start: usize = a.chars().zip(b.chars()).take_while(same).map(length).sum();
        let (a, b) = (&a[start..], &b[start..]);
        let end: usize = a.chars().rev().zip(b.chars().rev()).take_while(same).map(length).sum();
        *from = from.start + start..from.end - end;
        *to = to.start + start..to.end - end;
    }
    changes
}

/// A range as a patch has it: from 1, but where it's empty.
fn coordinates(start: usize, length: usize) -> String {
    format!("{},{length}", if length == 0 { start } else { start + 1 })
}

fn escape(text: &str, out: &mut String) {
    for byte in text.bytes() {
        match byte {
            b'%' | b'+' | b'"' | b'\\' => {}
            b' '..=b'~' => {
                out.push(byte as char);
                continue;
            }
            _ => {}
        }
        let _ = write!(out, "%{byte:02X}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_changed_is_nothing_to_send() {
        assert_eq!(patch("a\nb\n", "a\nb\n"), "");
    }

    #[test]
    fn a_change_goes_with_whats_around_it() {
        assert_eq!(
            patch("one\ntwo\nthree\n", "one\ntoo\nthree\n"),
            "@@ -1,14 +1,14 @@\n one%0At\n-w\n+o\n o%0Athree%0A\n"
        );
        assert_eq!(patch("", "a+b\n"), "@@ -0,0 +1,4 @@\n+a%2Bb%0A\n");
        assert_eq!(patch("a", ""), "@@ -1,1 +0,0 @@\n-a\n");
    }

    #[test]
    fn offsets_are_in_bytes_at_characters() {
        let old = "é".repeat(40) + "x\n";
        let new = "é".repeat(40) + "ý\n";
        // 24 bytes before the change are 12 characters.
        let expected = format!("@@ -57,26 +57,27 @@\n {}\n-x\n+%C3%BD\n %0A\n", "%C3%A9".repeat(12));
        assert_eq!(patch(&old, &new), expected);
    }

    /// Writes texts and their patches for the daemon's own code to check, with
    /// `DESKCONN_PATCHES=<file>`.
    #[test]
    #[ignore = "writes a file for the daemon's code to check"]
    fn writes_patches_to_check() {
        let Ok(path) = std::env::var("DESKCONN_PATCHES") else {
            return;
        };
        let mut seed = 7u64;
        let mut random = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let words = [
            "a",
            "é",
            "😀",
            " ",
            "\n",
            "\n",
            "+",
            "%41",
            "\t",
            "\"",
            "\\",
            "same line\n",
            "}\n",
            "\r\n",
            "long word ",
            "@@ -1 +1 @@\n",
        ];
        let mut cases = Vec::new();
        for _ in 0..1500 {
            let mut old = String::new();
            for _ in 0..random(300) {
                old.push_str(words[random(words.len())]);
            }
            let mut new = old.clone();
            for _ in 0..random(8) {
                let start = new.floor_char_boundary(random(new.len() + 1));
                let end = new.ceil_char_boundary((start + random(150)).min(new.len()));
                let text: String = (0..random(40)).map(|_| words[random(words.len())]).collect();
                new.replace_range(start..end, &text);
            }
            cases.push(serde_json::json!({ "old": old, "new": new, "patch": patch(&old, &new) }));
        }
        std::fs::write(path, serde_json::to_vec(&cases).unwrap()).unwrap();
    }
}
