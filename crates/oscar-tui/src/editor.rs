//! The input box's text: characters, a cursor (in chars), the last kill
//! (for yank), undo and redo, and the editing commands the keys map to.
//!
//! The text may hold several lines. "Line" below means one of those lines
//! (between newlines), not a row on screen.

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Editor {
    text: Vec<char>,
    cursor: usize,
    /// What the last kill removed (Ctrl+K, Ctrl+U, Ctrl+W, Alt+D,
    /// Alt+Backspace, vim's `dd`), put back by [`Editor::yank`].
    kill: String,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The last change, so a run of typing (or of deleting) undoes as one
    /// step.
    last: Last,
    /// The column ↑/↓ aim for, kept while moving across shorter lines.
    goal: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    text: Vec<char>,
    cursor: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Last {
    #[default]
    Other,
    Typing,
    Deleting,
}

/// Undo steps kept per draft.
const UNDO_STEPS: usize = 200;

/// Word characters for Alt+B/F/D and Alt+Backspace.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Vim's three kinds of characters: blanks, word characters, the rest.
fn class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if is_word(c) {
        1
    } else {
        2
    }
}

impl Editor {
    pub fn text(&self) -> String {
        self.text.iter().collect()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// The number of characters.
    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// Replace the text (cursor at the end); undoable.
    pub fn set(&mut self, text: &str) {
        let next: Vec<char> = text.chars().collect();
        if next != self.text {
            self.save(Last::Other);
        }
        self.text = next;
        self.cursor = self.text.len();
        self.goal = None;
    }

    /// The text, leaving the editor empty with nothing to undo (a sent
    /// draft starts a new one).
    pub fn take(&mut self) -> String {
        let out = self.text();
        self.text.clear();
        self.cursor = 0;
        self.undo.clear();
        self.redo.clear();
        self.last = Last::Other;
        self.goal = None;
        out
    }

    /// Empty the text; undoable (Ctrl+C on a draft, then Ctrl+_ brings it
    /// back).
    pub fn clear(&mut self) {
        if !self.text.is_empty() {
            self.save(Last::Other);
        }
        self.text.clear();
        self.cursor = 0;
        self.goal = None;
    }

    /// Put the cursor at `pos` (clamped).
    pub fn set_cursor(&mut self, pos: usize) {
        self.cursor = pos.min(self.text.len());
        self.moved();
        self.goal = None;
    }

    // ---- undo ----

    /// Remember the text before a change of `kind`. A run of typing (cut at
    /// blanks) or of deleting is one step.
    fn save(&mut self, kind: Last) {
        let continues = kind != Last::Other && kind == self.last;
        self.last = kind;
        self.goal = None;
        if continues {
            return;
        }
        self.undo.push(Snapshot {
            text: self.text.clone(),
            cursor: self.cursor,
        });
        if self.undo.len() > UNDO_STEPS {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// A movement: the next change starts a new undo step.
    fn moved(&mut self) {
        self.last = Last::Other;
    }

    /// Take back the last change; false when there is none.
    pub fn undo(&mut self) -> bool {
        let Some(snap) = self.undo.pop() else {
            return false;
        };
        self.redo.push(Snapshot {
            text: std::mem::replace(&mut self.text, snap.text),
            cursor: self.cursor,
        });
        self.cursor = snap.cursor.min(self.text.len());
        self.last = Last::Other;
        self.goal = None;
        true
    }

    /// Make the last undone change again; false when there is none.
    pub fn redo(&mut self) -> bool {
        let Some(snap) = self.redo.pop() else {
            return false;
        };
        self.undo.push(Snapshot {
            text: std::mem::replace(&mut self.text, snap.text),
            cursor: self.cursor,
        });
        self.cursor = snap.cursor.min(self.text.len());
        self.last = Last::Other;
        self.goal = None;
        true
    }

    // ---- typing ----

    pub fn insert(&mut self, c: char) {
        // A blank ends a run of typing: undo takes back a word at a time.
        if c.is_whitespace() {
            self.save(Last::Other);
            self.last = Last::Typing;
        } else {
            self.save(Last::Typing);
        }
        self.text.insert(self.cursor, c);
        self.cursor += 1;
    }

    pub fn insert_str(&mut self, s: &str) {
        self.save(Last::Other);
        for c in s.chars() {
            // Pasted CR/LF become newlines; other control characters are
            // dropped so they never reach the terminal or the model raw.
            match c {
                '\r' => {}
                '\n' | '\t' => self.put(c),
                c if c.is_control() => {}
                c => self.put(c),
            }
        }
        self.last = Last::Other;
    }

    fn put(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor += 1;
    }

    /// Replace chars `start..end` with `with` (cursor after it); undoable.
    pub fn replace(&mut self, start: usize, end: usize, with: &str) {
        let end = end.min(self.text.len());
        let start = start.min(end);
        self.save(Last::Other);
        self.text.splice(start..end, with.chars());
        self.cursor = start + with.chars().count();
        self.last = Last::Other;
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.save(Last::Deleting);
            self.cursor -= 1;
            self.text.remove(self.cursor);
        }
    }

    /// Delete the character under the cursor (Delete, Ctrl+D, vim's `x`).
    pub fn delete(&mut self) {
        if self.cursor < self.text.len() {
            self.save(Last::Deleting);
            self.text.remove(self.cursor);
        }
    }

    // ---- moving ----

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
        self.moved();
        self.goal = None;
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.text.len());
        self.moved();
        self.goal = None;
    }

    /// Where the line holding `pos` starts.
    pub fn line_start(&self, pos: usize) -> usize {
        let mut i = pos.min(self.text.len());
        while i > 0 && self.text[i - 1] != '\n' {
            i -= 1;
        }
        i
    }

    /// Where the line holding `pos` ends (at its newline, or the end).
    pub fn line_end(&self, pos: usize) -> usize {
        let mut i = pos.min(self.text.len());
        while i < self.text.len() && self.text[i] != '\n' {
            i += 1;
        }
        i
    }

    /// The cursor is on the first line of the text.
    pub fn on_first_line(&self) -> bool {
        !self.text[..self.cursor].contains(&'\n')
    }

    /// The cursor is on the last line of the text.
    pub fn on_last_line(&self) -> bool {
        !self.text[self.cursor..].contains(&'\n')
    }

    /// Home / Ctrl+A: the start of the line; already there, the start of
    /// the text.
    pub fn home(&mut self) {
        let start = self.line_start(self.cursor);
        self.cursor = if self.cursor == start { 0 } else { start };
        self.moved();
        self.goal = None;
    }

    /// End / Ctrl+E: the end of the line; already there, the end of the
    /// text.
    pub fn end(&mut self) {
        let end = self.line_end(self.cursor);
        self.cursor = if self.cursor == end {
            self.text.len()
        } else {
            end
        };
        self.moved();
        self.goal = None;
    }

    /// The start of the current line (vim's `0`), without the second step.
    pub fn line_home(&mut self) {
        self.cursor = self.line_start(self.cursor);
        self.moved();
        self.goal = None;
    }

    /// The end of the current line (vim's `$`).
    pub fn line_end_move(&mut self) {
        self.cursor = self.line_end(self.cursor);
        self.moved();
        self.goal = None;
    }

    /// The first non-blank of the current line (vim's `I`).
    pub fn line_first_text(&mut self) {
        let mut i = self.line_start(self.cursor);
        let end = self.line_end(self.cursor);
        while i < end && self.text[i].is_whitespace() {
            i += 1;
        }
        self.cursor = i;
        self.moved();
        self.goal = None;
    }

    /// ↑ inside the text: the same column one line up. False on the first
    /// line (the caller goes back in history).
    pub fn up(&mut self) -> bool {
        if self.on_first_line() {
            return false;
        }
        let start = self.line_start(self.cursor);
        let col = self.goal.unwrap_or(self.cursor - start);
        let prev_end = start - 1;
        let prev_start = self.line_start(prev_end);
        self.cursor = prev_start + col.min(prev_end - prev_start);
        self.moved();
        self.goal = Some(col);
        true
    }

    /// ↓ inside the text: the same column one line down. False on the last
    /// line (the caller goes forward in history).
    pub fn down(&mut self) -> bool {
        if self.on_last_line() {
            return false;
        }
        let start = self.line_start(self.cursor);
        let col = self.goal.unwrap_or(self.cursor - start);
        let next_start = self.line_end(self.cursor) + 1;
        let next_end = self.line_end(next_start);
        self.cursor = next_start + col.min(next_end - next_start);
        self.moved();
        self.goal = Some(col);
        true
    }

    /// Alt+F / Ctrl+→: past the end of the next word.
    pub fn word_right(&mut self) {
        self.cursor = self.next_word_end();
        self.moved();
        self.goal = None;
    }

    /// Alt+B / Ctrl+←: to the start of this or the previous word.
    pub fn word_left(&mut self) {
        self.cursor = self.prev_word_start();
        self.moved();
        self.goal = None;
    }

    fn next_word_end(&self) -> usize {
        let mut i = self.cursor;
        while i < self.text.len() && !is_word(self.text[i]) {
            i += 1;
        }
        while i < self.text.len() && is_word(self.text[i]) {
            i += 1;
        }
        i
    }

    fn prev_word_start(&self) -> usize {
        let mut i = self.cursor;
        while i > 0 && !is_word(self.text[i - 1]) {
            i -= 1;
        }
        while i > 0 && is_word(self.text[i - 1]) {
            i -= 1;
        }
        i
    }

    /// vim's `w`: the start of the next word (or run of punctuation).
    pub fn vim_word_next(&mut self) {
        let n = self.text.len();
        let mut i = self.cursor;
        if i < n {
            let k = class(self.text[i]);
            if k != 0 {
                while i < n && class(self.text[i]) == k {
                    i += 1;
                }
            }
            while i < n && class(self.text[i]) == 0 {
                i += 1;
            }
        }
        self.cursor = i;
        self.moved();
        self.goal = None;
    }

    /// vim's `b`: the start of this or the previous word.
    pub fn vim_word_back(&mut self) {
        let mut i = self.cursor;
        while i > 0 && class(self.text[i - 1]) == 0 {
            i -= 1;
        }
        if i > 0 {
            let k = class(self.text[i - 1]);
            while i > 0 && class(self.text[i - 1]) == k {
                i -= 1;
            }
        }
        self.cursor = i;
        self.moved();
        self.goal = None;
    }

    /// vim's `e`: the last character of this or the next word.
    pub fn vim_word_end(&mut self) {
        let n = self.text.len();
        if n == 0 {
            return;
        }
        let mut i = (self.cursor + 1).min(n);
        while i < n && class(self.text[i]) == 0 {
            i += 1;
        }
        if i < n {
            let k = class(self.text[i]);
            while i + 1 < n && class(self.text[i + 1]) == k {
                i += 1;
            }
        }
        self.cursor = i.min(n.saturating_sub(1));
        self.moved();
        self.goal = None;
    }

    // ---- killing and yanking ----

    /// Remove chars `start..end` into the kill buffer (one undo step).
    fn kill_range(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        self.save(Last::Other);
        self.kill = self.text.drain(start..end).collect();
        self.cursor = start;
    }

    /// Ctrl+U: delete from the start of the line to the cursor (at the
    /// start of a line, join it to the one above).
    pub fn kill_to_start(&mut self) {
        let mut start = self.line_start(self.cursor);
        if start == self.cursor && self.cursor > 0 {
            start -= 1;
        }
        self.kill_range(start, self.cursor);
    }

    /// Ctrl+K: delete from the cursor to the end of the line (at the end of
    /// a line, join the next one to it).
    pub fn kill_to_end(&mut self) {
        let mut end = self.line_end(self.cursor);
        if end == self.cursor && end < self.text.len() {
            end += 1;
        }
        self.kill_range(self.cursor, end);
    }

    /// Ctrl-W: delete the blank-separated word before the cursor.
    pub fn kill_word(&mut self) {
        let mut start = self.cursor;
        while start > 0 && self.text[start - 1].is_whitespace() {
            start -= 1;
        }
        while start > 0 && !self.text[start - 1].is_whitespace() {
            start -= 1;
        }
        self.kill_range(start, self.cursor);
    }

    /// Alt+Backspace: delete the word (letters, digits, `_`) before the
    /// cursor.
    pub fn kill_word_back(&mut self) {
        let start = self.prev_word_start();
        self.kill_range(start, self.cursor);
    }

    /// Alt+D: delete to the end of the next word.
    pub fn kill_word_forward(&mut self) {
        let end = self.next_word_end();
        self.kill_range(self.cursor, end);
    }

    /// vim's `dd`: delete the whole current line.
    pub fn kill_line(&mut self) {
        if self.text.is_empty() {
            return;
        }
        let start = self.line_start(self.cursor);
        let end = self.line_end(self.cursor);
        let (start, end) = if end < self.text.len() {
            (start, end + 1)
        } else if start > 0 {
            (start - 1, end)
        } else {
            (start, end)
        };
        self.kill_range(start, end);
        self.cursor = self.line_start(self.cursor.min(self.text.len()));
    }

    /// Ctrl+Y: put back what the last kill removed.
    pub fn yank(&mut self) {
        if self.kill.is_empty() {
            return;
        }
        let kill = self.kill.clone();
        self.save(Last::Other);
        for c in kill.chars() {
            self.put(c);
        }
        self.last = Last::Other;
    }

    /// What the last kill removed.
    pub fn killed(&self) -> &str {
        &self.kill
    }

    /// vim's `o`: a new line under the current one, cursor on it.
    pub fn open_below(&mut self) {
        self.cursor = self.line_end(self.cursor);
        self.save(Last::Other);
        self.put('\n');
        self.last = Last::Other;
    }

    /// The character just before the cursor.
    pub fn before_cursor(&self) -> Option<char> {
        self.cursor.checked_sub(1).map(|i| self.text[i])
    }

    /// The cursor is at the end of its line.
    pub fn at_line_end(&self) -> bool {
        self.cursor == self.line_end(self.cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_keys_move_and_delete_by_char_and_word() {
        let mut e = Editor::default();
        e.insert_str("hello wörld");
        assert_eq!(e.cursor(), 11);
        e.left();
        e.left();
        e.backspace();
        assert_eq!(e.text(), "hello wöld");
        e.end();
        e.kill_word();
        assert_eq!(e.text(), "hello ");
        e.insert_str("there");
        e.home();
        e.delete();
        assert_eq!(e.text(), "ello there");
        e.end();
        e.left();
        e.kill_to_start();
        assert_eq!(e.text(), "e");
        assert_eq!(e.take(), "e");
        assert!(e.is_empty());
    }

    #[test]
    fn pasted_control_characters_are_dropped() {
        let mut e = Editor::default();
        e.insert_str("a\r\nb\u{1b}[2Jc\u{7}");
        assert_eq!(e.text(), "a\nb[2Jc");
    }

    fn typed(text: &str) -> Editor {
        let mut e = Editor::default();
        for c in text.chars() {
            e.insert(c);
        }
        e
    }

    #[test]
    fn home_and_end_go_to_the_line_then_to_the_whole_text() {
        let mut e = typed("first line\nsecond line\nthird");
        e.set_cursor(15); // in "second"
        e.home();
        assert_eq!(e.cursor(), 11, "start of the line");
        e.home();
        assert_eq!(e.cursor(), 0, "pressed again: start of the text");
        e.set_cursor(15);
        e.end();
        assert_eq!(e.cursor(), 22, "end of the line");
        e.end();
        assert_eq!(e.cursor(), e.len(), "pressed again: end of the text");
    }

    #[test]
    fn up_and_down_move_between_lines_and_keep_the_column() {
        let mut e = typed("abcdef\nxy\nlonger line");
        assert!(e.on_last_line());
        e.set_cursor(5); // "abcde|f"
        assert!(e.on_first_line());
        assert!(!e.up(), "no line above");
        assert!(e.down());
        assert_eq!(e.cursor(), 9, "clamped to the short line's end");
        assert!(e.down());
        assert_eq!(e.cursor(), 10 + 5, "the column comes back");
        assert!(!e.down(), "no line below");
        assert!(e.up());
        assert!(e.up());
        assert_eq!(e.cursor(), 5);
    }

    #[test]
    fn words_move_and_kill_both_ways_and_yank_puts_them_back() {
        let mut e = typed("cargo test --all please");
        e.home();
        e.word_right();
        assert_eq!(e.cursor(), 5);
        e.word_right();
        assert_eq!(e.cursor(), 10);
        e.word_left();
        assert_eq!(e.cursor(), 6);
        e.kill_word_forward();
        assert_eq!(e.text(), "cargo  --all please");
        assert_eq!(e.killed(), "test");
        e.end();
        e.kill_word_back();
        assert_eq!(e.text(), "cargo  --all ");
        e.yank();
        assert_eq!(e.text(), "cargo  --all please");
        e.home();
        e.kill_to_end();
        assert_eq!(e.text(), "");
        e.yank();
        assert_eq!(e.text(), "cargo  --all please");
    }

    #[test]
    fn kills_join_lines_at_their_edges() {
        let mut e = typed("one\ntwo");
        e.set_cursor(3);
        e.kill_to_end();
        assert_eq!(e.text(), "onetwo", "Ctrl+K at a line's end joins");
        let mut e = typed("one\ntwo");
        e.set_cursor(4);
        e.kill_to_start();
        assert_eq!(e.text(), "onetwo", "Ctrl+U at a line's start joins");
        let mut e = typed("one\ntwo\nthree");
        e.set_cursor(5);
        e.kill_line();
        assert_eq!(e.text(), "one\nthree");
        e.set_cursor(e.len());
        e.kill_line();
        assert_eq!(e.text(), "one");
    }

    #[test]
    fn undo_takes_back_a_word_at_a_time_and_redo_makes_it_again() {
        let mut e = typed("hello big world");
        assert!(e.undo());
        assert_eq!(e.text(), "hello big");
        assert!(e.undo());
        assert_eq!(e.text(), "hello");
        assert!(e.redo());
        assert_eq!(e.text(), "hello big");
        e.kill_word();
        assert_eq!(e.text(), "hello ");
        assert!(!e.redo(), "a change after undo drops the redo steps");
        assert!(e.undo());
        assert_eq!(e.text(), "hello big");
        // A cleared draft comes back; a sent one does not.
        e.clear();
        assert!(e.undo());
        assert_eq!(e.text(), "hello big");
        e.take();
        assert!(!e.undo());
        assert!(!Editor::default().undo());
    }

    #[test]
    fn vim_motions_follow_words_and_punctuation() {
        let mut e = typed("let x = foo.bar(1);");
        e.set_cursor(0);
        e.vim_word_next();
        assert_eq!(e.cursor(), 4, "x");
        e.vim_word_next();
        e.vim_word_next();
        assert_eq!(e.cursor(), 8, "foo");
        e.vim_word_end();
        assert_eq!(e.cursor(), 10, "end of foo");
        e.vim_word_next();
        assert_eq!(e.cursor(), 11, ".");
        e.vim_word_back();
        assert_eq!(e.cursor(), 8);
        e.vim_word_back();
        assert_eq!(e.cursor(), 6, "=");
        let mut e = typed("  indented\nnext");
        e.set_cursor(8);
        e.line_first_text();
        assert_eq!(e.cursor(), 2);
        e.open_below();
        assert_eq!(e.text(), "  indented\n\nnext");
        assert_eq!(e.cursor(), 11);
    }
}
