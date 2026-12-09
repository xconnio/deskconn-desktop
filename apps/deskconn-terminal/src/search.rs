//! Incremental search of a terminal's active screen and scrollback.

use ghostty_vt::Terminal;
use ghostty_vt::error::Result;
use ghostty_vt::screen::CellWide;
use ghostty_vt::search::{Search, Status};
use ghostty_vt::selection::Selection;
use ghostty_vt::terminal::{Point, PointCoordinate, PointSpace};
use gpui::FocusHandle;

pub struct Find {
    pub focus: FocusHandle,
    pub query: String,
    pub replace_query: bool,
    search: Search,
    submitted: bool,
    select_first: bool,
    failed: bool,
    last_result: Option<(Status, usize, Option<usize>)>,
}

impl Find {
    pub fn new(term: &Terminal, focus: FocusHandle) -> Result<Self> {
        Ok(Self {
            focus,
            query: String::new(),
            replace_query: false,
            search: Search::new(term)?,
            submitted: false,
            select_first: false,
            failed: false,
            last_result: None,
        })
    }

    pub fn query_changed(&mut self, term: &Terminal) {
        self.replace_query = false;
        if self.submitted {
            let _ = self.search.set_needle(term, None);
            self.submitted = false;
        }
    }

    /// Work through scrollback in bounded steps so typing and drawing stay responsive.
    pub fn advance(&mut self, term: &Terminal) {
        if !self.submitted || self.failed {
            return;
        }
        let result: Result<()> = (|| {
            self.search.feed(term)?;
            if self.search.status()? == Status::Running {
                self.search.tick()?;
            }
            let count = self.search.total_matches()?;
            if self.select_first && count > 0 && self.search.select_next(term)? {
                self.select_first = false;
            }
            self.last_result = Some(self.progress()?);
            Ok(())
        })();
        if result.is_err() {
            self.failed = true;
        }
    }

    fn progress(&self) -> Result<(Status, usize, Option<usize>)> {
        Ok((
            self.search.status()?,
            self.search.total_matches()?,
            self.search.selected_index()?,
        ))
    }

    /// Request another frame while scanning, or if layout refreshed the results after the bar rendered.
    pub fn needs_frame(&self) -> bool {
        self.submitted
            && !self.failed
            && self
                .progress()
                .is_ok_and(|progress| progress.0 != Status::Complete || Some(progress) != self.last_result)
    }

    pub fn submit_or_navigate(&mut self, term: &Terminal, older: bool) {
        if self.query.is_empty() {
            return;
        }
        if !self.submitted {
            self.submitted = true;
            self.select_first = true;
            self.last_result = None;
            self.failed = self.search.set_needle(term, Some(&self.query)).is_err();
        } else {
            self.navigate(term, older);
        }
    }

    pub fn navigate(&mut self, term: &Terminal, older: bool) {
        if !self.submitted || self.failed {
            return;
        }
        let result = self.search.feed(term).and_then(|()| {
            if older {
                self.search.select_next(term)
            } else {
                self.search.select_prev(term)
            }
        });
        match result {
            Ok(true) => self.select_first = false,
            Ok(false) => {}
            Err(_) => self.failed = true,
        }
    }

    pub fn status(&self) -> String {
        if self.query.is_empty() {
            return String::new();
        }
        if !self.submitted {
            return "Press Enter".into();
        }
        if self.failed {
            return "Search unavailable".into();
        }
        let count = self.search.total_matches().unwrap_or(0);
        if self.search.status().is_ok_and(|status| status != Status::Complete) {
            return "Searching…".into();
        }
        if count == 0 {
            return "No matches".into();
        }
        match self.search.selected_index().ok().flatten() {
            Some(index) => format!("{} of {count}", index + 1),
            None => format!("{count} matches"),
        }
    }

    /// Visible portions of the matches, including matches crossing viewport edges.
    pub fn highlights(&mut self, term: &Terminal) -> Result<Vec<(PointCoordinate, PointCoordinate, bool)>> {
        if !self.submitted || self.failed {
            return Ok(Vec::new());
        }
        self.search.feed(term)?;
        visible_matches(&self.search, term)
    }
}

fn visible_matches(search: &Search, term: &Terminal) -> Result<Vec<(PointCoordinate, PointCoordinate, bool)>> {
    let viewport = term.grid_ref(Point::Viewport(PointCoordinate { x: 0, y: 0 }))?;
    let Some(top) = term.point_from_grid_ref(&viewport, PointSpace::Screen)? else {
        return Ok(Vec::new());
    };
    let bottom = top.y + u32::from(term.rows()?) - 1;
    let last_col = term.cols()? - 1;
    let endpoints = |matched: &Selection<'_>| {
        let end_cell = matched.end();
        let mut end = term.point_from_grid_ref(&end_cell, PointSpace::Screen).ok()??;
        // Ghostty gives the leading cell when the match ends on a wide glyph.
        if end.x < last_col && end_cell.cell().and_then(|cell| cell.wide()) == Ok(CellWide::Wide) {
            end.x += 1;
        }
        Some((
            term.point_from_grid_ref(&matched.start(), PointSpace::Screen).ok()??,
            end,
        ))
    };
    let selected = search.selected_match(term)?.as_ref().and_then(endpoints);
    Ok(search
        .viewport_matches(term)?
        .iter()
        .filter_map(endpoints)
        .filter_map(|(mut start, mut end)| {
            if start.y > bottom || end.y < top.y {
                return None;
            }
            let active = Some((start, end)) == selected;
            if start.y < top.y {
                start = PointCoordinate { x: 0, y: top.y };
            }
            if end.y > bottom {
                end = PointCoordinate { x: last_col, y: bottom };
            }
            start.y -= top.y;
            end.y -= top.y;
            Some((start, end, active))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ghostty_vt::terminal::Options;

    #[test]
    fn scrolls_to_older_matches_and_highlights_the_selection() {
        let mut term = Terminal::new(Options {
            cols: 12,
            rows: 3,
            ..Default::default()
        })
        .unwrap();
        term.vt_write(b"Old Needle\r\nfirst\r\nsecond\r\nthird\r\nNew needle");
        let mut search = Search::new(&term).unwrap();
        search.set_needle(&term, Some("needle")).unwrap();
        search.run(&term).unwrap();
        assert_eq!(search.total_matches().unwrap(), 2);
        for _ in 0..2 {
            assert!(search.select_next(&term).unwrap());
            search.feed(&term).unwrap();
            let highlights = visible_matches(&search, &term).unwrap();
            let [(start, end, true)] = highlights.as_slice() else {
                panic!("expected one selected match in the viewport, found {highlights:?}");
            };
            assert_eq!(start.x, 4);
            assert_eq!(end.x, 9);
        }
        assert_eq!(search.selected_index().unwrap(), Some(1));
        assert!(term.scrollbar().unwrap().offset < 2);
    }

    #[test]
    fn highlights_both_columns_of_a_wide_character() {
        let mut term = Terminal::new(Options::default()).unwrap();
        term.vt_write("a界b".as_bytes());
        let mut search = Search::new(&term).unwrap();
        search.set_needle(&term, Some("界")).unwrap();
        search.run(&term).unwrap();
        let matches = visible_matches(&search, &term).unwrap();
        let [(start, end, false)] = matches.as_slice() else {
            panic!("expected a wide match, found {matches:?}");
        };
        assert_eq!((start.x, end.x), (1, 2));
    }
}
