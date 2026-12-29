//! A file's syntax, in color, a line at a time: only what an edit changes is gone through again.

use std::sync::LazyLock;
use std::time::Instant;

use syntect::highlighting::{Color, HighlightIterator, HighlightState, Highlighter, StyleModifier, Theme, ThemeItem};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};
use two_face::theme::EmbeddedThemeName;

use crate::buffer::{Buffer, Splice};

/// The largest file that's colored: each of its lines keeps what the next goes on from.
const MAX_SIZE: usize = 2 * 1024 * 1024;
/// The longest line that is, as in a minified file.
const MAX_LINE: usize = 5000;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);
static THEME: LazyLock<Theme> = LazyLock::new(|| {
    let mut theme = two_face::theme::extra().get(EmbeddedThemeName::MonokaiExtended).clone();
    // `fn`, `let` and `const` as the other keywords are, as the web editor has them.
    let keywords = "storage.modifier, storage.type.function, storage.type.class, storage.type.struct, \
                        storage.type.enum, storage.type.trait, storage.type.impl, storage.type.module, \
                        storage.type.namespace, storage.type.type, storage.type.js, storage.type.ts, storage.type.tsx, \
                        keyword.declaration, storage.type.rust, support.type.rust";
    let color = Color {
        r: 0xf9,
        g: 0x26,
        b: 0x72,
        a: 0xff,
    };
    let style = StyleModifier {
        foreground: Some(color),
        ..StyleModifier::default()
    };
    let scope = keywords.parse().expect("the scopes are written right");
    theme.scopes.push(ThemeItem { scope, style });
    theme
});
static COLORS: LazyLock<Highlighter<'static>> = LazyLock::new(|| Highlighter::new(&THEME));

/// Where a color ends in a line, in bytes, and the color, as 0xRRGGBB.
pub type Span = (usize, u32);

/// Where the next line goes on from.
#[derive(Clone, PartialEq)]
struct State {
    parse: ParseState,
    colors: HighlightState,
}

struct Line {
    spans: Vec<Span>,
    /// After it.
    state: State,
}

pub struct Highlights {
    first: State,
    lines: Vec<Option<Line>>,
    /// How many lines, from the first, are colored as they are now.
    valid: usize,
    /// From where to where the lines go on from each other, though those before them have changed:
    /// once a line leaves off as it did before, these are right as they are.
    kept: std::ops::Range<usize>,
}

impl Highlights {
    /// The colors of a file, by its name or its first line; none if its language isn't known.
    pub fn new(name: &str, buffer: &Buffer) -> Option<Self> {
        if buffer.len() > MAX_SIZE {
            return None;
        }
        let parse = ParseState::new(syntax(name, buffer.line(0))?);
        let colors = HighlightState::new(&COLORS, ScopeStack::new());
        Some(Self {
            first: State { parse, colors },
            lines: (0..buffer.line_count()).map(|_| None).collect(),
            valid: 0,
            kept: 0..0,
        })
    }

    /// The colors of a line, or those it had before it was edited.
    pub fn spans(&self, line: usize) -> &[Span] {
        let line = self.lines.get(line).and_then(Option::as_ref);
        line.map_or(&[], |line| &line.spans)
    }

    pub fn edited(&mut self, splice: &Splice) {
        let (start, end) = (splice.line, splice.line + splice.lines_removed);
        // Lines are kept from after the edit, up to as far as they were.
        let reached = self.valid.max(self.kept.end);
        let stale = if self.valid < self.kept.start {
            self.kept.start
        } else if self.valid < self.kept.end {
            // The line it's at went on from what's been replaced since.
            self.valid + 1
        } else {
            0
        };
        // The last line changed keeps how it left off, for the lines after it to be kept if the
        // new one leaves off the same.
        let last = self.lines[end - 1].take();
        let mut new: Vec<Option<Line>> = (0..splice.lines_inserted).map(|_| None).collect();
        new[splice.lines_inserted - 1] = last;
        self.lines.splice(start..end, new);
        let moved = |line: usize| line - splice.lines_removed + splice.lines_inserted;
        self.kept = if reached >= end {
            moved(end.max(stale))..moved(reached)
        } else {
            0..0
        };
        self.valid = self.valid.min(start);
    }

    pub fn is_done(&self) -> bool {
        self.valid >= self.lines.len()
    }

    /// Colors lines from where it left off, until it's done or it's time to stop.
    pub fn advance(&mut self, buffer: &Buffer, until: Instant) {
        let mut text = String::new();
        while !self.is_done() {
            let at = self.valid;
            let before = match at.checked_sub(1) {
                Some(last) => self.lines[last].as_ref().map(|line| &line.state),
                None => Some(&self.first),
            };
            let Some(mut state) = before.cloned() else { return };
            text.clear();
            text.push_str(buffer.line(at));
            text.push('\n');
            let spans = state.color(&text);
            let same = self.lines[at].as_ref().is_some_and(|old| old.state == state);
            self.lines[at] = Some(Line { spans, state });
            self.valid += 1;
            if same && self.kept.start <= self.valid && self.valid < self.kept.end {
                self.valid = self.kept.end;
            }
            if Instant::now() >= until {
                return;
            }
        }
    }
}

impl State {
    /// The colors of a line, with its line ending, leaving off after it.
    fn color(&mut self, line: &str) -> Vec<Span> {
        if line.len() > MAX_LINE {
            return Vec::new();
        }
        let Ok(scopes) = self.parse.parse_line(line, &SYNTAXES) else {
            return Vec::new();
        };
        let mut end = 0;
        let mut spans: Vec<Span> = Vec::new();
        for (style, text) in HighlightIterator::new(&mut self.colors, &scopes, line, &COLORS) {
            end += text.len();
            let color = style.foreground;
            let color = u32::from_be_bytes([0, color.r, color.g, color.b]);
            match spans.last_mut() {
                Some(last) if last.1 == color => last.0 = end,
                _ => spans.push((end, color)),
            }
        }
        spans
    }
}

/// Readies the languages and the colors, which takes a moment.
pub fn load() {
    LazyLock::force(&SYNTAXES);
    LazyLock::force(&COLORS);
}

fn syntax(name: &str, first_line: &str) -> Option<&'static SyntaxReference> {
    let lower = name.to_lowercase();
    let extension = lower.rsplit_once('.').map(|(_, extension)| extension);
    // Those that go by another's.
    let extension = match extension {
        Some("mdx") => Some("md"),
        Some("jsonc" | "json5") => Some("json"),
        Some("mts" | "cts") => Some("ts"),
        Some("cfg" | "conf") => Some("ini"),
        extension => extension,
    };
    let known = |token: &str| SYNTAXES.find_syntax_by_extension(token);
    let whole = if lower.starts_with("dockerfile.") || lower == "containerfile" {
        known("Dockerfile")
    } else if lower.starts_with(".env") {
        known("sh")
    } else {
        known(name).or_else(|| known(&lower))
    };
    whole
        .or_else(|| extension.and_then(known))
        .or_else(|| SYNTAXES.find_syntax_by_first_line(first_line))
        .filter(|syntax| syntax.name != "Plain Text")
}

/// Every line's colors, for text that isn't edited.
pub fn highlight(name: &str, text: &str) -> Vec<Vec<Span>> {
    let buffer = Buffer::new(text.to_owned());
    let Some(mut highlights) = Highlights::new(name, &buffer) else {
        return Vec::new();
    };
    while !highlights.is_done() {
        highlights.advance(&buffer, Instant::now() + std::time::Duration::from_secs(1));
    }
    let lines = highlights.lines.into_iter().flatten();
    lines.map(|line| line.spans).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Selection;
    use std::time::Duration;

    fn finish(highlights: &mut Highlights, buffer: &Buffer) {
        while !highlights.is_done() {
            highlights.advance(buffer, Instant::now() + Duration::from_secs(1));
        }
    }

    #[test]
    fn languages_are_known_by_name() {
        let known = |name: &str| syntax(name, "").map(|syntax| syntax.name.as_str());
        for name in [
            "main.rs",
            "a.go",
            "a.ts",
            "a.tsx",
            "a.vue",
            "a.toml",
            "a.yml",
            "a.py",
            "a.dart",
            "a.kt",
            "a.MD",
            "Makefile",
            "Dockerfile",
            "Dockerfile.dev",
            "CMakeLists.txt",
            ".bashrc",
            ".env.local",
            "a.json",
            "a.css",
            "a.ini",
        ] {
            assert!(known(name).is_some(), "{name}");
        }
        assert_eq!(known("notes.txt"), None);
        assert_eq!(known("notes"), None);
        assert!(syntax("run", "#!/bin/bash").is_some());
    }

    #[test]
    fn an_edit_colors_as_if_from_the_start() {
        let mut text = "fn main() {\n    let a = \"b\"; // c\n}\n".repeat(20);
        text.push_str("/* open\n still */\nfn last() {}\n");
        let mut buffer = Buffer::new(text);
        let mut highlights = Highlights::new("a.rs", &buffer).unwrap();
        finish(&mut highlights, &buffer);
        let edits: [(usize, usize, &str); 7] = [
            (40, 40, "/*"),
            (300, 310, "x\ny\n\"z"),
            (300, 306, ""),
            (40, 42, ""),
            (0, 0, "\n\n"),
            (100, 400, "*/ \""),
            (5, 5, "/* a */"),
        ];
        for (index, (start, end, text)) in edits.into_iter().enumerate() {
            let at = Selection::at(start);
            highlights.edited(&buffer.edit(start..end, text, at, at, false));
            // Some are edited again before they're done.
            if index % 3 == 1 {
                highlights.advance(&buffer, Instant::now());
                continue;
            }
            finish(&mut highlights, &buffer);
            let fresh = highlight("a.rs", buffer.text());
            assert_eq!(highlights.lines.len(), buffer.line_count());
            for (line, spans) in fresh.iter().enumerate() {
                assert_eq!(highlights.spans(line), spans, "line {line} after edit {index}");
            }
        }
    }

    #[test]
    fn edits_under_way_color_as_if_from_the_start() {
        let mut buffer = Buffer::new("let a = \"b\"; /* c */ // d\n".repeat(30));
        let mut highlights = Highlights::new("a.rs", &buffer).unwrap();
        let mut seed = 11u64;
        let mut random = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        for round in 0..300 {
            for _ in 0..random(4) {
                let start = random(buffer.len() + 1);
                let end = (start + random(40)).min(buffer.len());
                let text = ["/*", "*/", "\"", "\n", "a\nb\n", "", "x"][random(7)];
                let at = Selection::at(start);
                highlights.edited(&buffer.edit(start..end, text, at, at, false));
                for _ in 0..random(12) {
                    highlights.advance(&buffer, Instant::now());
                }
            }
            if buffer.len() < 200 {
                let at = Selection::at(0);
                highlights.edited(&buffer.edit(0..0, &"fn a() {} // b\n".repeat(30), at, at, false));
            }
            finish(&mut highlights, &buffer);
            for (line, spans) in highlight("a.rs", buffer.text()).iter().enumerate() {
                assert_eq!(highlights.spans(line), spans, "line {line} in round {round}");
            }
        }
    }

    #[test]
    fn only_what_changed_is_gone_through_again() {
        let mut buffer = Buffer::new("let a = 1;\n".repeat(1000));
        let mut highlights = Highlights::new("a.rs", &buffer).unwrap();
        finish(&mut highlights, &buffer);
        let at = Selection::at(4);
        highlights.edited(&buffer.edit(4..5, "bc\nd", at, at, false));
        // It's past its time after each line.
        for _ in 0..2 {
            assert!(!highlights.is_done());
            highlights.advance(&buffer, Instant::now());
        }
        assert!(highlights.is_done());
    }
}
