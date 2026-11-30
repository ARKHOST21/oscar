//! Clickable web addresses in the transcript (OSC 8 terminal hyperlinks).
//!
//! After the transcript is drawn, every `http://` or `https://` address in
//! the rows on screen becomes a link: each of its cells carries the
//! character wrapped in an OSC 8 sequence and underlined, so a terminal that knows them
//! (kitty, Ghostty, WezTerm, foot, iTerm2, Windows Terminal, Alacritty …)
//! opens the whole address on a click (often Ctrl- or Shift-click while
//! the chat has the mouse), and one that does not shows the plain text.
//! An address the layout wrapped over several rows stays one link: the
//! rows are joined back as [`RowInfo`] says before addresses are looked
//! for, and every piece shares an `id` so terminals underline it as one.
//!
//! Only printable ASCII goes into a sequence (an address ends at anything
//! else), so text from a model or a tool cannot smuggle control codes
//! through it.

use crate::select::RowInfo;
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::Line;
use std::num::NonZeroU16;
use unicode_width::UnicodeWidthChar;

/// Longest address made clickable (longer ones stay plain text).
const MAX_URL: usize = 2048;

/// One character of a joined logical line: where it is drawn.
#[derive(Debug, Clone, Copy)]
struct Placed {
    c: char,
    /// Index into the transcript's rows, and the column in that row.
    row: usize,
    col: u16,
}

/// Turn the addresses in rows `start..end` of `lines` (drawn from the top
/// of `area`) into links. `note` is a row that was replaced by a notice
/// (never marked).
pub fn mark(
    buf: &mut Buffer,
    area: Rect,
    lines: &[Line],
    info: &[RowInfo],
    start: usize,
    end: usize,
    note: Option<usize>,
) {
    if start >= end || lines.is_empty() {
        return;
    }
    let wraps = |row: usize| info.get(row).and_then(|i| i.wraps).is_some();
    // Widen to whole logical lines, so a link cut by the screen's edge
    // still points at the whole address.
    let mut first = start;
    while first > 0 && wraps(first) {
        first -= 1;
    }
    let mut last = end.min(lines.len());
    while last < lines.len() && wraps(last) {
        last += 1;
    }
    let mut row = first;
    while row < last {
        // One logical line: this row and the ones wrapped from it.
        let mut placed: Vec<Placed> = Vec::new();
        let mut r = row;
        loop {
            let continued = r != row;
            if continued && info.get(r).and_then(|i| i.wraps) == Some(true) {
                // Broken at a blank: an address never spans it.
                placed.push(Placed {
                    c: ' ',
                    row: r,
                    col: u16::MAX,
                });
            }
            let gutter = if continued {
                info.get(r).map(|i| i.gutter).unwrap_or(0)
            } else {
                0
            };
            let mut col: u16 = 0;
            for span in &lines[r].spans {
                for c in span.content.chars() {
                    let w = c.width().unwrap_or(0) as u16;
                    if col >= gutter {
                        placed.push(Placed { c, row: r, col });
                    }
                    col = col.saturating_add(w);
                }
            }
            r += 1;
            if r >= lines.len() || !wraps(r) {
                break;
            }
        }
        for (from, to) in find_urls(&placed) {
            let url: String = placed[from..to].iter().map(|p| p.c).collect();
            let id = link_id(&url);
            for p in &placed[from..to] {
                if p.row < start || p.row >= end || Some(p.row) == note || p.col == u16::MAX {
                    continue;
                }
                let y = (p.row - start) as u16;
                if p.col >= area.width || y >= area.height {
                    continue;
                }
                let cell = &mut buf[(area.x + p.col, area.y + y)];
                let symbol = format!("\x1b]8;id={id};{url}\x1b\\{}\x1b]8;;\x1b\\", p.c);
                cell.set_symbol(&symbol);
                cell.set_diff_option(CellDiffOption::ForcedWidth(NonZeroU16::MIN));
                // Underlined whatever the terminal does with OSC 8 (foot, for
                // one, shows them only in its URL mode).
                cell.modifier.insert(Modifier::UNDERLINED);
            }
        }
        row = r;
    }
}

/// The addresses in a joined line, as index ranges into it.
fn find_urls(placed: &[Placed]) -> Vec<(usize, usize)> {
    let text: Vec<char> = placed.iter().map(|p| p.c).collect();
    let mut found = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let scheme = if starts_with(rest, "https://") {
            8
        } else if starts_with(rest, "http://") {
            7
        } else {
            i += 1;
            continue;
        };
        // A scheme glued to a word before it (`xhttps://`) is not an
        // address start.
        if i > 0 && (text[i - 1].is_ascii_alphanumeric()) {
            i += 1;
            continue;
        }
        let mut j = i + scheme;
        while j < text.len() && url_char(text[j]) {
            j += 1;
        }
        // Trailing punctuation belongs to the sentence; a closing bracket
        // stays when the address opened one.
        while j > i + scheme {
            let c = text[j - 1];
            let opened = |open: char, close: char| {
                let span = &text[i..j];
                span.iter().filter(|&&x| x == open).count()
                    >= span.iter().filter(|&&x| x == close).count()
            };
            let keep = match c {
                ')' => opened('(', ')'),
                ']' => opened('[', ']'),
                '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '*' | '_' | '}' | '>' | '`' => {
                    false
                }
                _ => true,
            };
            if keep {
                break;
            }
            j -= 1;
        }
        if j > i + scheme && j - i <= MAX_URL {
            found.push((i, j));
        }
        i = j.max(i + 1);
    }
    found
}

fn starts_with(text: &[char], prefix: &str) -> bool {
    prefix.chars().count() <= text.len() && prefix.chars().zip(text).all(|(a, b)| a == *b)
}

/// Characters an address goes on with: printable ASCII, minus blanks and
/// the ones that quote it in prose or Markdown.
fn url_char(c: char) -> bool {
    c.is_ascii_graphic() && !matches!(c, '<' | '>' | '"' | '`' | '\\' | '^' | '{' | '|')
}

/// A short, stable id for one address (FNV-1a), so its wrapped pieces
/// hover and underline together.
fn link_id(url: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in url.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("o{h:08x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::text::Span;

    fn placed(text: &str) -> Vec<Placed> {
        text.chars()
            .enumerate()
            .map(|(i, c)| Placed {
                c,
                row: 0,
                col: i as u16,
            })
            .collect()
    }

    fn urls(text: &str) -> Vec<String> {
        let p = placed(text);
        find_urls(&p)
            .into_iter()
            .map(|(a, b)| p[a..b].iter().map(|x| x.c).collect())
            .collect()
    }

    #[test]
    fn addresses_are_found_without_trailing_punctuation() {
        assert_eq!(
            urls("see https://git.example.org/team/mobile-app. Then"),
            vec!["https://git.example.org/team/mobile-app"]
        );
        assert_eq!(
            urls("(at https://en.wikipedia.org/wiki/Rust_(programming_language))"),
            vec!["https://en.wikipedia.org/wiki/Rust_(programming_language)"]
        );
        assert_eq!(
            urls("`http://127.0.0.1:3060/`"),
            vec!["http://127.0.0.1:3060/"]
        );
        assert!(urls("no address here, nor xhttps://this").is_empty());
        assert!(urls("https:// alone").is_empty());
    }

    #[test]
    fn a_wrapped_address_is_one_link_on_every_row() {
        let lines = vec![
            Line::from(Span::raw("go to https://example.com/a/very")),
            Line::from(Span::raw("  /long/path now")),
        ];
        let info = vec![
            RowInfo::default(),
            RowInfo {
                gutter: 2,
                wraps: Some(false),
                ..Default::default()
            },
        ];
        let area = Rect::new(0, 0, 40, 2);
        let mut buf = Buffer::empty(area);
        for (y, line) in lines.iter().enumerate() {
            buf.set_line(0, y as u16, line, 40);
        }
        mark(&mut buf, area, &lines, &info, 0, 2, None);
        let url = "https://example.com/a/very/long/path";
        let first = buf[(6, 0)].symbol();
        assert!(first.contains(&format!(";{url}\x1b\\h")), "{first:?}");
        let second = buf[(2, 1)].symbol();
        assert!(second.contains(&format!(";{url}\x1b\\/")), "{second:?}");
        assert!(buf[(6, 0)].modifier.contains(Modifier::UNDERLINED));
        assert!(buf[(2, 1)].modifier.contains(Modifier::UNDERLINED));
        assert!(
            !buf[(0, 0)].modifier.contains(Modifier::UNDERLINED),
            "prose stays plain"
        );
        // The gutter and the words after it stay plain.
        assert_eq!(buf[(0, 1)].symbol(), " ");
        assert_eq!(buf[(13, 1)].symbol(), "n");
        // Only the second row on screen: still the whole address.
        let mut buf = Buffer::empty(area);
        buf.set_line(0, 0, &lines[1], 40);
        mark(&mut buf, area, &lines, &info, 1, 2, None);
        assert!(buf[(2, 0)].symbol().contains(url));
    }

    #[test]
    fn a_blank_wrap_ends_the_address() {
        let lines = vec![
            Line::from(Span::raw("https://a.example/x")),
            Line::from(Span::raw("y")),
        ];
        let info = vec![
            RowInfo::default(),
            RowInfo {
                wraps: Some(true),
                ..Default::default()
            },
        ];
        let area = Rect::new(0, 0, 30, 2);
        let mut buf = Buffer::empty(area);
        for (y, line) in lines.iter().enumerate() {
            buf.set_line(0, y as u16, line, 30);
        }
        mark(&mut buf, area, &lines, &info, 0, 2, None);
        assert!(buf[(0, 0)].symbol().contains(";https://a.example/x\x1b\\"));
        assert_eq!(buf[(0, 1)].symbol(), "y");
    }
}
