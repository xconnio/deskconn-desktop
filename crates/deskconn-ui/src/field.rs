//! A line of text being edited, as a text field has it: a cursor, and a selection from an anchor
//! to the cursor, moved and edited as a desktop's text fields are.

use gpui::{App, ClipboardItem, KeyDownEvent};

/// Where the cursor and the anchor are, as byte offsets at character boundaries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Field {
    pub text: String,
    pub cursor: usize,
    /// Where the selection starts, while there is one: it runs from here to the cursor.
    pub anchor: Option<usize>,
}

impl Field {
    /// The text, with the cursor after it.
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            cursor: text.len(),
            anchor: None,
        }
    }

    /// The selection's start and end, if anything's selected.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        (anchor != self.cursor).then(|| (anchor.min(self.cursor), anchor.max(self.cursor)))
    }

    pub fn selected_text(&self) -> Option<&str> {
        self.selection().map(|(start, end)| &self.text[start..end])
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.text.len();
    }

    /// Puts what's typed or pasted at the cursor, in place of what's selected.
    pub fn insert(&mut self, text: &str) {
        self.delete_selection();
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    /// Deletes what's selected, if anything is, and says whether it did.
    fn delete_selection(&mut self) -> bool {
        let selection = self.selection();
        self.anchor = None;
        match selection {
            Some((start, end)) => {
                self.text.replace_range(start..end, "");
                self.cursor = start;
                true
            }
            None => false,
        }
    }

    /// Backspace: what's selected, or else the character before the cursor, or the word.
    pub fn delete_back(&mut self, word: bool) {
        if self.delete_selection() {
            return;
        }
        let start = if word {
            self.word_before(self.cursor)
        } else {
            self.char_before(self.cursor)
        };
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    /// Delete: what's selected, or else the character after the cursor, or the word.
    pub fn delete_forward(&mut self, word: bool) {
        if self.delete_selection() {
            return;
        }
        let end = if word {
            self.word_after(self.cursor)
        } else {
            self.char_after(self.cursor)
        };
        self.text.replace_range(self.cursor..end, "");
    }

    /// Puts the cursor at offset, as a click does, with nothing selected: a drag from there
    /// selects from it (see move_to).
    pub fn place(&mut self, offset: usize) {
        self.cursor = offset;
        self.anchor = Some(offset);
    }

    /// Selects the word at offset, as a double click does: a path's words are the names between
    /// its slashes.
    pub fn select_word(&mut self, offset: usize) {
        let start = self.text[..offset].rfind(is_separator).map_or(0, |at| at + 1);
        let end = self.text[offset..]
            .find(is_separator)
            .map_or(self.text.len(), |at| offset + at);
        self.anchor = Some(start);
        self.cursor = end;
    }

    /// Moves the cursor to offset, selecting from where it was if select, or else dropping the
    /// selection.
    pub fn move_to(&mut self, offset: usize, select: bool) {
        if select {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = offset;
    }

    /// Left: a character or a word back; or, without select, to the selection's start.
    pub fn left(&mut self, word: bool, select: bool) {
        let to = match self.selection() {
            Some((start, _)) if !select => start,
            _ if word => self.word_before(self.cursor),
            _ => self.char_before(self.cursor),
        };
        self.move_to(to, select);
    }

    /// Right: a character or a word on; or, without select, to the selection's end.
    pub fn right(&mut self, word: bool, select: bool) {
        let to = match self.selection() {
            Some((_, end)) if !select => end,
            _ if word => self.word_after(self.cursor),
            _ => self.char_after(self.cursor),
        };
        self.move_to(to, select);
    }

    pub fn home(&mut self, select: bool) {
        self.move_to(0, select);
    }

    pub fn end(&mut self, select: bool) {
        self.move_to(self.text.len(), select);
    }

    /// Edits as a key pressed does, and says whether it's one of a text field's.
    pub fn key_down(&mut self, event: &KeyDownEvent, cx: &mut App) -> bool {
        let keystroke = &event.keystroke;
        let m = keystroke.modifiers;
        let mac = cfg!(target_os = "macos");
        // A word at a time: Alt on macOS, Ctrl elsewhere.
        let word = if mac { m.alt } else { m.control };
        // The shortcuts' modifier: Cmd on macOS, Ctrl elsewhere.
        let command = if mac { m.platform } else { m.control };
        match keystroke.key.as_str() {
            "left" if mac && m.platform => self.home(m.shift),
            "right" if mac && m.platform => self.end(m.shift),
            "left" => self.left(word, m.shift),
            "right" => self.right(word, m.shift),
            "home" | "up" => self.home(m.shift),
            "end" | "down" => self.end(m.shift),
            "backspace" => self.delete_back(word || mac && m.platform && self.selection().is_none()),
            "delete" => self.delete_forward(word),
            "a" if command => self.select_all(),
            key @ ("c" | "x") if command => {
                if let Some(selected) = self.selected_text() {
                    cx.write_to_clipboard(ClipboardItem::new_string(selected.to_owned()));
                    if key == "x" {
                        self.delete_back(false);
                    }
                }
            }
            "v" if command => self.paste(cx),
            "insert" if m.shift => self.paste(cx),
            _ => {
                let typed = keystroke.key_char.as_deref().filter(|_| !m.control && !m.platform);
                match typed.filter(|typed| !typed.chars().any(char::is_control)) {
                    Some(typed) => self.insert(typed),
                    None => return false,
                }
            }
        }
        true
    }

    /// Pastes the clipboard's first line at the cursor.
    fn paste(&mut self, cx: &mut App) {
        if let Some(pasted) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.insert(pasted.lines().next().unwrap_or_default().trim());
        }
    }

    fn char_before(&self, offset: usize) -> usize {
        self.text[..offset].char_indices().next_back().map_or(0, |(at, _)| at)
    }

    fn char_after(&self, offset: usize) -> usize {
        self.text[offset..]
            .chars()
            .next()
            .map_or(offset, |c| offset + c.len_utf8())
    }

    /// Where the word before offset starts: a path's words are the names between its slashes,
    /// so that a word back is a folder up.
    fn word_before(&self, offset: usize) -> usize {
        let before = &self.text[..offset];
        let trimmed = before.trim_end_matches(is_separator);
        trimmed.rfind(is_separator).map_or(0, |at| at + 1)
    }

    /// Where the word after offset ends.
    fn word_after(&self, offset: usize) -> usize {
        let after = &self.text[offset..];
        let skipped = after.len() - after.trim_start_matches(is_separator).len();
        let rest = &after[skipped..];
        offset + skipped + rest.find(is_separator).unwrap_or(rest.len())
    }
}

fn is_separator(c: char) -> bool {
    c == '/' || c == '\\' || c.is_whitespace()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backspace_deletes_a_character_at_a_time() {
        let mut field = Field::new("~/src/app");
        field.delete_back(false);
        field.delete_back(false);
        assert_eq!(field.text, "~/src/a");
        assert_eq!(field.cursor, 7);
    }

    #[test]
    fn a_word_is_a_folder() {
        let mut field = Field::new("~/src/app/");
        field.delete_back(true);
        assert_eq!(field.text, "~/src/");
        field.delete_back(true);
        assert_eq!(field.text, "~/");
        field.left(true, false);
        assert_eq!(field.cursor, 0);
        field.right(true, false);
        assert_eq!(field.cursor, 1);
    }

    #[test]
    fn typing_goes_at_the_cursor() {
        let mut field = Field::new("~/src/app");
        field.left(true, false);
        field.insert("my-");
        assert_eq!(field.text, "~/src/my-app");
        field.home(false);
        field.delete_forward(false);
        assert_eq!(field.text, "/src/my-app");
    }

    #[test]
    fn typing_replaces_the_selection() {
        let mut field = Field::new("~/src/app");
        field.left(false, true);
        field.left(false, true);
        field.left(false, true);
        assert_eq!(field.selected_text(), Some("app"));
        field.insert("web");
        assert_eq!(field.text, "~/src/web");
        field.select_all();
        field.delete_back(false);
        assert_eq!(field.text, "");
    }

    #[test]
    fn moving_without_shift_drops_the_selection_at_its_end() {
        let mut field = Field::new("abc");
        field.select_all();
        field.left(false, false);
        assert_eq!((field.cursor, field.selection()), (0, None));
        field.end(true);
        field.right(false, false);
        assert_eq!((field.cursor, field.selection()), (3, None));
    }

    #[test]
    fn clicking_places_and_dragging_selects() {
        let mut field = Field::new("~/src/app");
        field.place(2);
        assert_eq!((field.cursor, field.selection()), (2, None));
        field.move_to(5, true);
        assert_eq!(field.selected_text(), Some("src"));
        field.delete_back(false);
        assert_eq!(field.text, "~//app");
    }

    #[test]
    fn a_double_click_selects_a_name() {
        let mut field = Field::new("~/src/app");
        field.select_word(3);
        assert_eq!(field.selected_text(), Some("src"));
        field.select_word(9);
        assert_eq!(field.selected_text(), Some("app"));
    }

    #[test]
    fn characters_are_whole() {
        let mut field = Field::new("~/café");
        field.delete_back(false);
        assert_eq!(field.text, "~/caf");
        field.insert("é/");
        field.left(false, false);
        field.left(false, false);
        assert_eq!(field.cursor, "~/caf".len());
    }
}
