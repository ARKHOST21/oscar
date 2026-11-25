//! Selecting the transcript with the mouse: press, drag, let go, and the
//! text in between is copied (the CLI puts it on the clipboard).
//!
//! A selection runs like a terminal's: from the cell pressed to the cell
//! let go, across rows. Its ends are points in the laid-out transcript (a
//! line counted from the transcript's top, and a column), so it stays on its
//! text when the transcript scrolls under it.
//!
//! What it copies is the text as drawn, with what the layout added taken
//! out again ([`RowInfo`]): blanks at the end of a row, the indent under a
//! label, a tool card's margin and its `│` border, a code block's padding,
//! and the line breaks the wrap made — a paragraph wrapped over several
//! rows comes back as one line, joined with a space where the wrap broke at
//! one. Wide characters (CJK, emoji) count once however many cells they
//! take.

use ratatui::buffer::{Buffer, CellWidth};
use ratatui::text::Line;

/// A cell of the laid-out transcript: its line (from the top of the whole
/// transcript, not of the screen) and its column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    pub line: usize,
    pub col: u16,
}

/// The text marked with the mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    /// Where the button went down (or where the word or line a double or
    /// triple click picked starts).
    pub anchor: Point,
    /// Where the pointer is now, or was let go.
    pub head: Point,
    /// The button is still down.
    pub dragging: bool,
    /// More than a click: the pointer moved to another cell, or a double or
    /// triple click picked a word or a line. Only such a selection is copied.
    pub moved: bool,
    /// How many lines the transcript had, and how wide it was, when the
    /// selection was last touched: new output (or another width) moves the
    /// text it marked, and a finished selection goes.
    pub lines: usize,
    pub width: u16,
}

impl Selection {
    /// Its ends, the earlier one first.
    pub fn span(&self) -> (Point, Point) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    /// The columns of `line` it covers (both ends included), on a row
    /// `width` cells wide.
    pub fn columns(&self, line: usize, width: u16) -> Option<(u16, u16)> {
        let (a, b) = self.span();
        if width == 0 || line < a.line || line > b.line {
            return None;
        }
        let from = if line == a.line { a.col } else { 0 };
        let to = if line == b.line { b.col } else { width - 1 };
        let to = to.min(width - 1);
        (from <= to).then_some((from, to))
    }
}

/// What a laid-out transcript row is, for copying it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RowInfo {
    /// Leading columns that are layout only (the indent under a label, a
    /// card's margin and its `│`, a code block's padding): left out when the
    /// row is copied from its start.
    pub gutter: u16,
    /// The row goes on with the row above it: the wrap broke one longer
    /// line there. `Some(true)` at a blank (joined back with a space),
    /// `Some(false)` inside a word or a code line (joined with nothing).
    pub wraps: Option<bool>,
    /// Where the row's text ends, when the layout knows (a code block's
    /// line, padded after it): blanks before it are part of the text.
    pub end: Option<u16>,
    /// Not text (the "more lines below" note): never copied.
    pub chrome: bool,
}

/// Laid-out transcript rows, and what each one is.
#[derive(Debug, Default)]
pub(crate) struct Rows {
    pub lines: Vec<Line<'static>>,
    pub info: Vec<RowInfo>,
}

impl Rows {
    /// A row of plain text.
    pub fn push(&mut self, line: Line<'static>) {
        self.row(line, RowInfo::default());
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn extend(&mut self, lines: impl IntoIterator<Item = Line<'static>>) {
        for line in lines {
            self.push(line);
        }
    }
}

/// Where laid-out rows go: a plain list of lines (what each row is does
/// not matter there), or [`Rows`], which keeps it.
pub(crate) trait Sink {
    fn row(&mut self, line: Line<'static>, info: RowInfo);
}

impl Sink for Vec<Line<'static>> {
    fn row(&mut self, line: Line<'static>, _: RowInfo) {
        self.push(line);
    }
}

impl Sink for Rows {
    fn row(&mut self, line: Line<'static>, info: RowInfo) {
        self.lines.push(line);
        self.info.push(info);
    }
}

/// The characters a double click takes as one word with its neighbours:
/// letters and digits, and what paths, addresses and options are made of.
fn word_symbol(symbol: &str) -> bool {
    !symbol.trim().is_empty()
        && symbol
            .chars()
            .all(|c| c.is_alphanumeric() || "_-./~:@%+#?&=".contains(c))
}

/// The symbols of row `y` (from the buffer's top) with their columns and
/// widths; the cells a wide character covers count once.
fn row_cells(buf: &Buffer, y: u16) -> Vec<(u16, u16, &str)> {
    let area = buf.area;
    let mut out = Vec::new();
    if y >= area.height {
        return out;
    }
    let mut x = 0;
    while x < area.width {
        let symbol = buf[(area.x + x, area.y + y)].symbol();
        let width = if symbol.is_empty() {
            1
        } else {
            symbol.cell_width().max(1)
        };
        out.push((x, width, symbol));
        x = x.saturating_add(width);
    }
    out
}

/// The text of cells `start..stop` of row `y`: a wide character partly
/// inside counts whole.
fn cells_text(buf: &Buffer, y: u16, start: u16, stop: u16) -> String {
    let mut text = String::new();
    for (x, width, symbol) in row_cells(buf, y) {
        if x + width > start && x < stop {
            text.push_str(if symbol.is_empty() { " " } else { symbol });
        }
    }
    text
}

/// The word (see [`word_symbol`]) at column `col` of row `y`, as the first
/// and last column it covers; a blank or a sign alone is its own word.
pub fn word_at(buf: &Buffer, y: u16, col: u16) -> (u16, u16) {
    let cells = row_cells(buf, y);
    let Some(at) = cells.iter().position(|(x, w, _)| col >= *x && col < x + w) else {
        return (col, col);
    };
    let (x, w, symbol) = cells[at];
    if !word_symbol(symbol) {
        return (x, x + w - 1);
    }
    let mut first = at;
    while first > 0 && word_symbol(cells[first - 1].2) {
        first -= 1;
    }
    let mut last = at;
    while last + 1 < cells.len() && word_symbol(cells[last + 1].2) {
        last += 1;
    }
    (cells[first].0, cells[last].0 + cells[last].1 - 1)
}

/// One row's share of a selection: its text from `start` to `stop`
/// (exclusive), the gutter and what lies past the row's end left out;
/// `None` for a row that is not text.
pub fn row_piece(buf: &Buffer, y: u16, info: &RowInfo, start: u16, stop: u16) -> Option<String> {
    if info.chrome {
        return None;
    }
    let start = start.max(info.gutter);
    let stop = info.end.map_or(stop, |end| stop.min(end));
    Some(if start < stop {
        cells_text(buf, y, start, stop)
    } else {
        String::new()
    })
}

/// Rows' pieces (each with its row's info, in order; `None` for a row that
/// is not text) as one text: trailing blanks trimmed, a row the wrap
/// continued joined back onto the one before it, the others on lines of
/// their own.
pub fn join(pieces: Vec<(Option<String>, RowInfo)>) -> String {
    let mut out = String::new();
    let mut started = false;
    for i in 0..pieces.len() {
        let (Some(text), info) = &pieces[i] else {
            continue;
        };
        // A code line cut to fit goes on in the next row: its blanks are
        // text, not padding.
        let next_cut =
            matches!(pieces.get(i + 1), Some((Some(_), next)) if next.wraps == Some(false));
        let text = if next_cut && info.end.is_some() {
            text.as_str()
        } else {
            text.trim_end()
        };
        // Joined to the row above only when that row was copied too.
        let above = i > 0 && pieces[i - 1].0.is_some();
        if started {
            match info.wraps {
                Some(true) if above => out.push(' '),
                Some(false) if above => {}
                _ => out.push('\n'),
            }
        }
        out.push_str(text);
        started = started || !out.is_empty();
    }
    out.trim_end_matches('\n').to_string()
}

/// The text a selection from `from` to `to` (columns and rows of `buf`,
/// both ends included, in either order) covers; `rows` says what each of
/// the buffer's rows is (a row without one is plain text).
pub fn buffer_text(buf: &Buffer, rows: &[RowInfo], from: (u16, u16), to: (u16, u16)) -> String {
    let area = buf.area;
    if area.width == 0 || area.height == 0 {
        return String::new();
    }
    let ((c0, r0), (c1, r1)) = if (from.1, from.0) <= (to.1, to.0) {
        (from, to)
    } else {
        (to, from)
    };
    let r1 = r1.min(area.height - 1);
    let mut pieces = Vec::new();
    for y in r0..=r1 {
        let info = rows.get(y as usize).copied().unwrap_or_default();
        let start = if y == r0 { c0 } else { 0 };
        let stop = if y == r1 {
            c1.saturating_add(1).min(area.width)
        } else {
            area.width
        };
        pieces.push((row_piece(buf, y, &info, start, stop), info));
    }
    join(pieces)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    fn buffer(rows: &[&str]) -> Buffer {
        let width = 20;
        let mut buf = Buffer::empty(Rect::new(0, 0, width, rows.len() as u16));
        for (y, row) in rows.iter().enumerate() {
            buf.set_string(0, y as u16, row, ratatui::style::Style::default());
        }
        buf
    }

    #[test]
    fn rows_are_copied_from_cell_to_cell_with_trailing_blanks_trimmed() {
        let buf = buffer(&["first row   ", "second row", "third row here"]);
        let plain = [RowInfo::default(); 3];
        // From the middle of the first row to the middle of the last.
        assert_eq!(
            buffer_text(&buf, &plain, (6, 0), (4, 2)),
            "row\nsecond row\nthird"
        );
        // Either direction.
        assert_eq!(
            buffer_text(&buf, &plain, (4, 2), (6, 0)),
            "row\nsecond row\nthird"
        );
        // One row, part of it.
        assert_eq!(buffer_text(&buf, &plain, (7, 1), (9, 1)), "row");
        // Past the text: blanks only, nothing at the end.
        assert_eq!(buffer_text(&buf, &plain, (0, 1), (19, 1)), "second row");
    }

    #[test]
    fn wrapped_rows_join_back_and_gutters_and_borders_are_left_out() {
        let buf = buffer(&[
            "oscar › a long",
            "        paragraph",
            "        wrapped",
            "      │ tool output",
            "        supercalifra",
            "        gilistic",
        ]);
        let rows = [
            RowInfo::default(),
            RowInfo {
                gutter: 8,
                wraps: Some(true),
                ..Default::default()
            },
            RowInfo {
                gutter: 8,
                wraps: Some(true),
                ..Default::default()
            },
            RowInfo {
                gutter: 8,
                ..Default::default()
            },
            RowInfo {
                gutter: 8,
                ..Default::default()
            },
            RowInfo {
                gutter: 8,
                wraps: Some(false),
                ..Default::default()
            },
        ];
        assert_eq!(
            buffer_text(&buf, &rows, (0, 0), (19, 5)),
            "oscar › a long paragraph wrapped\ntool output\nsupercalifragilistic"
        );
        // Starting inside the text keeps where it starts.
        assert_eq!(buffer_text(&buf, &rows, (10, 1), (19, 1)), "ragraph");
        // A continuation whose row above is not selected starts a line.
        assert_eq!(buffer_text(&buf, &rows, (0, 2), (19, 2)), "wrapped");
    }

    #[test]
    fn a_code_line_cut_to_fit_keeps_its_blanks() {
        // `echo one two three` in a block 9 columns wide: cut after the
        // blank; then a short line, padded.
        let buf = buffer(&[" echo one  ", " two three ", " ls -l     "]);
        let code = |wraps| RowInfo {
            gutter: 1,
            end: Some(10),
            wraps,
            ..Default::default()
        };
        let rows = [
            code(None),
            code(Some(false)),
            RowInfo {
                end: Some(6),
                ..code(None)
            },
        ];
        assert_eq!(
            buffer_text(&buf, &rows, (0, 0), (19, 2)),
            "echo one two three\nls -l"
        );
    }

    #[test]
    fn wide_characters_count_once_and_whole() {
        let buf = buffer(&["日本語 text", "🙂 ok"]);
        let plain = [RowInfo::default(); 2];
        assert_eq!(buffer_text(&buf, &plain, (0, 0), (19, 0)), "日本語 text");
        // Starting on the second half of 本 takes it whole.
        assert_eq!(buffer_text(&buf, &plain, (3, 0), (5, 0)), "本語");
        assert_eq!(buffer_text(&buf, &plain, (0, 1), (19, 1)), "🙂 ok");
        assert_eq!(buffer_text(&buf, &plain, (2, 0), (3, 1)), "本語 text\n🙂 o");
    }

    #[test]
    fn chrome_rows_are_never_copied() {
        let buf = buffer(&["kept", "↓ 3 more lines below", "also kept"]);
        let rows = [
            RowInfo::default(),
            RowInfo {
                chrome: true,
                ..Default::default()
            },
            RowInfo {
                wraps: Some(true),
                ..Default::default()
            },
        ];
        assert_eq!(buffer_text(&buf, &rows, (0, 0), (19, 2)), "kept\nalso kept");
    }

    #[test]
    fn a_double_click_takes_a_word_or_path() {
        let buf = buffer(&["see /tmp/a-b.txt now", "日本 x"]);
        assert_eq!(word_at(&buf, 0, 6), (4, 15));
        assert_eq!(word_at(&buf, 0, 0), (0, 2));
        // A blank is its own word.
        assert_eq!(word_at(&buf, 0, 3), (3, 3));
        // Wide letters make a word too, whole.
        assert_eq!(word_at(&buf, 1, 1), (0, 3));
    }

    #[test]
    fn a_selection_covers_whole_middle_lines() {
        let sel = Selection {
            anchor: Point { line: 7, col: 5 },
            head: Point { line: 5, col: 3 },
            dragging: false,
            moved: true,
            lines: 10,
            width: 20,
        };
        assert_eq!(sel.columns(4, 20), None);
        assert_eq!(sel.columns(5, 20), Some((3, 19)));
        assert_eq!(sel.columns(6, 20), Some((0, 19)));
        assert_eq!(sel.columns(7, 20), Some((0, 5)));
        assert_eq!(sel.columns(8, 20), None);
    }
}
