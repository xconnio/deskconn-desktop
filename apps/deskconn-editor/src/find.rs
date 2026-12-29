//! Finding text in a file, and putting other text in its place.

use std::ops::Range;

use deskconn_ui::field::Field;
use regex::{Regex, RegexBuilder};

#[derive(Default)]
pub struct Find {
    pub query: Field,
    pub replacement: Field,
    /// Whether there's a field for what to replace it with.
    pub replaces: bool,
    pub match_case: bool,
    /// Where it's found, in order.
    pub matches: Vec<Range<usize>>,
}

impl Find {
    fn regex(&self) -> Option<Regex> {
        let query = &self.query.text;
        let regex = RegexBuilder::new(&regex::escape(query))
            .case_insensitive(!self.match_case)
            .build();
        regex.ok().filter(|_| !query.is_empty())
    }

    pub fn search(&mut self, text: &str) {
        self.matches = match self.regex() {
            Some(regex) => regex.find_iter(text).map(|found| found.range()).collect(),
            None => Vec::new(),
        };
    }

    /// The match that's selected, if one is.
    pub fn current(&self, selected: &Range<usize>) -> Option<usize> {
        let at = self
            .matches
            .binary_search_by_key(&selected.start, |found| found.start)
            .ok()?;
        (self.matches[at] == *selected).then_some(at)
    }

    /// The match after what's selected, or the first after the last; or the one before it.
    pub fn next(&self, selected: &Range<usize>, back: bool) -> Option<Range<usize>> {
        let last = self.matches.len().checked_sub(1)?;
        let at = if back {
            let before = self.matches.partition_point(|found| found.end <= selected.start);
            before.checked_sub(1).unwrap_or(last)
        } else {
            let after = self.matches.partition_point(|found| found.start < selected.end);
            if after > last { 0 } else { after }
        };
        Some(self.matches[at].clone())
    }

    /// Every match replaced: the text from the first to the last, and what's to be there instead.
    pub fn replace_all(&self, text: &str) -> Option<(Range<usize>, String)> {
        let range = self.matches.first()?.start..self.matches.last()?.end;
        let mut replaced = String::with_capacity(range.len());
        let mut at = range.start;
        for found in &self.matches {
            replaced.push_str(&text[at..found.start]);
            replaced.push_str(&self.replacement.text);
            at = found.end;
        }
        Some((range, replaced))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_around_the_ends_and_replaces() {
        let mut find = Find {
            query: Field::new("a.b"),
            replacement: Field::new("$1"),
            ..Find::default()
        };
        let text = "a.b axb A.B é a.b!";
        find.search(text);
        assert_eq!(find.matches, [0..3, 8..11, 15..18]);
        assert_eq!(find.next(&(0..0), false), Some(0..3));
        assert_eq!(find.next(&(0..3), false), Some(8..11));
        assert_eq!(find.next(&(15..18), false), Some(0..3));
        assert_eq!(find.next(&(0..3), true), Some(15..18));
        assert_eq!((find.current(&(8..11)), find.current(&(8..10))), (Some(1), None));
        assert_eq!(find.replace_all(text), Some((0..18, "$1 axb $1 é $1".to_owned())));
        find.match_case = true;
        find.search(text);
        assert_eq!(find.matches.len(), 2);
        find.query = Field::new("");
        find.search(text);
        assert!(find.matches.is_empty() && find.next(&(0..0), false).is_none());
    }
}
