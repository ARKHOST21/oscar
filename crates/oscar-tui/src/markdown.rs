//! Markdown in the transcript: headings, emphasis, lists, block quotes,
//! code blocks (with a background and their language), inline code, links
//! and simple tables, wrapped to the width of the screen.
//!
//! The text arrives sanitized (no control characters); nothing here can
//! put one on the screen. Partial Markdown (a reply still streaming, a code
//! block not closed yet) renders as far as it goes.

use crate::select::{RowInfo, Rows, Sink};
use crate::theme::Theme;
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// `text` as lines at most `width` columns wide.
pub fn render(text: &str, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    render_rows(text, theme, width).lines
}

/// [`render`], with what each row is (for copying a selection: where the
/// wrap broke a line, a code block's padding).
pub(crate) fn render_rows(text: &str, theme: &Theme, width: usize) -> Rows {
    let width = width.max(12);
    let mut r = Renderer {
        theme,
        width,
        out: Rows::default(),
        spans: Vec::new(),
        styles: vec![Style::default()],
        quote: 0,
        lists: Vec::new(),
        item: None,
        code: None,
        table: None,
        links: Vec::new(),
        gap: false,
    };
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for event in Parser::new_ext(text, options) {
        r.event(event);
    }
    r.flush();
    if let Some((lang, code)) = r.code.take() {
        r.code_block(&lang, &code);
    }
    if r.out.is_empty() {
        r.out.push(Line::default());
    }
    r.out
}

struct Table {
    rows: Vec<Vec<String>>,
    row: Vec<String>,
    cell: String,
    head_rows: usize,
}

struct Renderer<'t> {
    theme: &'t Theme,
    width: usize,
    out: Rows,
    /// The paragraph (or heading, or item text) being collected.
    spans: Vec<Span<'static>>,
    styles: Vec<Style>,
    quote: usize,
    /// Open lists: the next number of an ordered one, `None` for bullets.
    lists: Vec<Option<u64>>,
    /// The marker the current item's first line still needs.
    item: Option<String>,
    /// A code block being collected: language and text.
    code: Option<(String, String)>,
    table: Option<Table>,
    /// Open links: where they go, and the text shown so far.
    links: Vec<(String, String)>,
    /// A blank line is due before the next block.
    gap: bool,
}

impl Renderer<'_> {
    fn style(&self) -> Style {
        *self.styles.last().unwrap_or(&Style::default())
    }

    fn push_style(&mut self, add: Style) {
        let next = self.style().patch(add);
        self.styles.push(next);
    }

    fn pop_style(&mut self) {
        if self.styles.len() > 1 {
            self.styles.pop();
        }
    }

    /// The prefix of every line at the current depth: quote bars, then the
    /// list indentation.
    fn prefixes(&self) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
        let mut first: Vec<Span<'static>> = Vec::new();
        for _ in 0..self.quote {
            first.push(Span::styled("│ ", self.theme.muted()));
        }
        let mut rest = first.clone();
        let depth = self.lists.len();
        if depth > 0 {
            let indent = "  ".repeat(depth - 1);
            match &self.item {
                Some(marker) => {
                    first.push(Span::raw(indent.clone()));
                    first.push(Span::styled(marker.clone(), self.theme.tagline()));
                    rest.push(Span::raw(format!("{indent}{}", " ".repeat(marker.width()))));
                }
                None => {
                    let pad = format!("{indent}  ");
                    first.push(Span::raw(pad.clone()));
                    rest.push(Span::raw(pad));
                }
            }
        }
        (first, rest)
    }

    fn blank(&mut self) {
        if self.gap && !self.out.is_empty() {
            let (_, rest) = self.prefixes();
            let bars: Vec<Span<'static>> = rest
                .into_iter()
                .filter(|s| s.content.contains('│'))
                .collect();
            self.out.push(Line::from(bars));
        }
        self.gap = false;
    }

    /// The collected spans as wrapped lines.
    fn flush(&mut self) {
        if self.spans.is_empty() {
            return;
        }
        self.blank();
        let spans = std::mem::take(&mut self.spans);
        let (first, rest) = self.prefixes();
        self.item = None;
        // A hard break splits the paragraph into lines of its own.
        let mut line: Vec<Span<'static>> = Vec::new();
        let mut lines: Vec<Vec<Span<'static>>> = Vec::new();
        for span in spans {
            if span.content == "\n" {
                lines.push(std::mem::take(&mut line));
            } else {
                line.push(span);
            }
        }
        lines.push(line);
        for (i, spans) in lines.into_iter().enumerate() {
            let lead = if i == 0 { first.clone() } else { rest.clone() };
            wrap(&mut self.out, spans, self.width, lead, rest.clone());
        }
    }

    fn text(&mut self, text: &str) {
        if let Some((_, code)) = self.code.as_mut() {
            code.push_str(text);
            return;
        }
        if let Some(table) = self.table.as_mut() {
            table.cell.push_str(text);
            return;
        }
        if let Some((_, shown)) = self.links.last_mut() {
            shown.push_str(text);
        }
        let style = self.style();
        self.spans.push(Span::styled(text.to_string(), style));
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => self.text(&t),
            Event::Code(t) => {
                if let Some(table) = self.table.as_mut() {
                    table.cell.push_str(&t);
                } else {
                    if let Some((_, shown)) = self.links.last_mut() {
                        shown.push_str(&t);
                    }
                    let style = self.style().patch(self.theme.code_inline());
                    self.spans.push(Span::styled(t.to_string(), style));
                }
            }
            Event::SoftBreak => self.text(" "),
            Event::HardBreak => {
                if self.table.is_none() && self.code.is_none() {
                    self.spans.push(Span::raw("\n"));
                }
            }
            Event::Rule => {
                self.flush();
                self.blank();
                let (first, _) = self.prefixes();
                let used: usize = first.iter().map(|s| s.content.width()).sum();
                let mut spans = first;
                spans.push(Span::styled(
                    "─".repeat(self.width.saturating_sub(used).min(60)),
                    self.theme.muted(),
                ));
                self.out.push(Line::from(spans));
                self.gap = true;
            }
            Event::TaskListMarker(done) => {
                self.text(if done { "[x] " } else { "[ ] " });
            }
            Event::Html(t) | Event::InlineHtml(t) => self.text(&t),
            Event::InlineMath(t) | Event::DisplayMath(t) => self.text(&t),
            Event::FootnoteReference(t) => self.text(&format!("[{t}]")),
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => {}
            Tag::Heading { level, .. } => {
                self.flush();
                self.gap = !self.out.is_empty();
                let mut style = self.theme.heading();
                if level == HeadingLevel::H1 {
                    style = style.add_modifier(Modifier::UNDERLINED);
                }
                self.push_style(style);
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.gap = !self.out.is_empty();
                self.quote += 1;
                self.push_style(self.theme.quote());
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split(|c: char| c.is_whitespace() || c == ',')
                        .next()
                        .unwrap_or("")
                        .to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((lang, String::new()));
            }
            Tag::List(start) => {
                self.flush();
                if self.lists.is_empty() {
                    self.gap = !self.out.is_empty();
                }
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let m = format!("{n}. ");
                        *n += 1;
                        m
                    }
                    _ => "• ".to_string(),
                };
                self.item = Some(marker);
            }
            Tag::Emphasis => self.push_style(Style::default().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(Style::default().add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => {
                self.push_style(Style::default().add_modifier(Modifier::CROSSED_OUT))
            }
            Tag::Link { dest_url, .. } => {
                self.links.push((dest_url.to_string(), String::new()));
                self.push_style(self.theme.link());
            }
            Tag::Image { dest_url, .. } => {
                self.links.push((dest_url.to_string(), String::new()));
                self.text("[image: ");
                self.push_style(self.theme.link());
            }
            Tag::Table(_) => {
                self.flush();
                self.gap = !self.out.is_empty();
                self.table = Some(Table {
                    rows: Vec::new(),
                    row: Vec::new(),
                    cell: String::new(),
                    head_rows: 0,
                });
            }
            Tag::TableHead | Tag::TableRow | Tag::TableCell => {}
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush();
                self.gap = true;
            }
            TagEnd::Heading(_) => {
                self.flush();
                self.pop_style();
                self.gap = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote = self.quote.saturating_sub(1);
                self.pop_style();
                self.gap = true;
            }
            TagEnd::CodeBlock => {
                if let Some((lang, code)) = self.code.take() {
                    self.code_block(&lang, &code);
                }
                self.gap = true;
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                self.item = None;
                self.gap = self.lists.is_empty();
            }
            TagEnd::Item => {
                self.flush();
                self.item = None;
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => self.pop_style(),
            TagEnd::Link => {
                self.pop_style();
                if let Some((url, shown)) = self.links.pop()
                    && !url.is_empty()
                    && url != shown
                    && !url.starts_with('#')
                {
                    let url = url.strip_prefix("mailto:").unwrap_or(&url).to_string();
                    if url != shown {
                        self.spans
                            .push(Span::styled(format!(" ({url})"), self.theme.muted()));
                    }
                }
            }
            TagEnd::Image => {
                self.pop_style();
                self.links.pop();
                self.text("]");
            }
            TagEnd::TableCell => {
                if let Some(t) = self.table.as_mut() {
                    let cell = std::mem::take(&mut t.cell);
                    t.row.push(cell.trim().to_string());
                }
            }
            TagEnd::TableHead => {
                if let Some(t) = self.table.as_mut() {
                    let row = std::mem::take(&mut t.row);
                    t.rows.push(row);
                    t.head_rows = t.rows.len();
                }
            }
            TagEnd::TableRow => {
                if let Some(t) = self.table.as_mut() {
                    let row = std::mem::take(&mut t.row);
                    t.rows.push(row);
                }
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.render_table(t);
                }
                self.gap = true;
            }
            _ => {}
        }
    }

    /// A code block: its language above, then each line on the code
    /// background, cut (not wrapped at spaces) at the width.
    fn code_block(&mut self, lang: &str, code: &str) {
        self.blank();
        let (first, rest) = self.prefixes();
        self.item = None;
        let used: usize = rest.iter().map(|s| s.content.width()).sum();
        let inner = self.width.saturating_sub(used + 2).max(4);
        let mut label = first;
        label.push(Span::styled(
            format!(" {} ", if lang.is_empty() { "code" } else { lang }),
            self.theme.code_label(),
        ));
        self.out.push(Line::from(label));
        let style = self.theme.code_block();
        let body = code.strip_suffix('\n').unwrap_or(code);
        // Copied without the padding, a line cut to fit joined back.
        let gutter = u16::try_from(used + 1).unwrap_or(u16::MAX);
        for line in body.split('\n') {
            for (i, piece) in cut(line, inner).into_iter().enumerate() {
                let pad = inner.saturating_sub(piece.width());
                let end = gutter.saturating_add(u16::try_from(piece.width()).unwrap_or(u16::MAX));
                let mut spans = rest.clone();
                spans.push(Span::styled(format!(" {piece}{} ", " ".repeat(pad)), style));
                self.out.row(
                    Line::from(spans),
                    RowInfo {
                        gutter,
                        end: Some(end),
                        wraps: (i > 0).then_some(false),
                        chrome: false,
                    },
                );
            }
        }
    }

    /// A table: columns as wide as their widest cell, narrowed to fit; the
    /// header bold with a rule under it.
    fn render_table(&mut self, table: Table) {
        self.blank();
        let (_, rest) = self.prefixes();
        let used: usize = rest.iter().map(|s| s.content.width()).sum();
        let columns = table.rows.iter().map(Vec::len).max().unwrap_or(0);
        if columns == 0 {
            return;
        }
        let mut widths = vec![1usize; columns];
        for row in &table.rows {
            for (i, cell) in row.iter().enumerate() {
                widths[i] = widths[i].max(cell.width());
            }
        }
        let budget = self
            .width
            .saturating_sub(used + 3 * (columns - 1))
            .max(columns);
        while widths.iter().sum::<usize>() > budget {
            let (widest, w) = widths
                .iter()
                .enumerate()
                .max_by_key(|(_, w)| **w)
                .map(|(i, w)| (i, *w))
                .unwrap_or((0, 1));
            if w <= 3 {
                break;
            }
            widths[widest] = w - 1;
        }
        let separator = Span::styled(" │ ", self.theme.muted());
        for (r, row) in table.rows.iter().enumerate() {
            let mut spans = rest.clone();
            for (i, width) in widths.iter().enumerate() {
                if i > 0 {
                    spans.push(separator.clone());
                }
                let cell = row.get(i).map(String::as_str).unwrap_or("");
                let shown = fit(cell, *width);
                let pad = width.saturating_sub(shown.width());
                let style = if r < table.head_rows {
                    Style::default().add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                spans.push(Span::styled(format!("{shown}{}", " ".repeat(pad)), style));
            }
            self.out.push(Line::from(spans));
            if r + 1 == table.head_rows {
                let mut rule = rest.clone();
                let line: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
                rule.push(Span::styled(line.join("─┼─"), self.theme.muted()));
                self.out.push(Line::from(rule));
            }
        }
    }
}

/// `text` cut into pieces of at most `width` columns.
fn cut(text: &str, width: usize) -> Vec<String> {
    let mut pieces = vec![String::new()];
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > width && used > 0 {
            pieces.push(String::new());
            used = 0;
        }
        pieces.last_mut().expect("never empty").push(c);
        used += w;
    }
    pieces
}

/// `text` within `width` columns, ending in `…` when cut.
fn fit(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// Wrap styled spans at `width` columns, breaking at spaces where possible:
/// the first line starts with `first`, the others with `rest` (copied
/// without it, joined back to the line before).
pub(crate) fn wrap(
    out: &mut impl Sink,
    spans: Vec<Span<'static>>,
    width: usize,
    first: Vec<Span<'static>>,
    rest: Vec<Span<'static>>,
) {
    let lead_width =
        |lead: &[Span<'static>]| -> usize { lead.iter().map(|s| s.content.width()).sum() };
    let mut chars: Vec<(char, Style)> = Vec::new();
    for span in &spans {
        for c in span.content.chars() {
            chars.push((c, span.style));
        }
    }
    let mut start = 0;
    let mut is_first = true;
    // How the row being made goes on from the one before.
    let mut wraps = None;
    loop {
        let lead = if is_first { &first } else { &rest };
        let budget = width.saturating_sub(lead_width(lead)).max(4);
        let mut used = 0;
        let mut end = start;
        let mut last_space = None;
        while end < chars.len() {
            let w = chars[end].0.width().unwrap_or(0);
            if used + w > budget {
                break;
            }
            if chars[end].0 == ' ' {
                last_space = Some(end);
            }
            used += w;
            end += 1;
        }
        if end < chars.len()
            && let Some(space) = last_space
            && space > start
        {
            end = space + 1;
        }
        let mut line: Vec<Span<'static>> = lead.clone();
        let mut run = String::new();
        let mut run_style = chars.get(start).map(|c| c.1).unwrap_or_default();
        for &(c, style) in &chars[start..end] {
            if style != run_style && !run.is_empty() {
                line.push(Span::styled(std::mem::take(&mut run), run_style));
            }
            run_style = style;
            run.push(c);
        }
        let trimmed = if end < chars.len() {
            run.trim_end().to_string()
        } else {
            run
        };
        if !trimmed.is_empty() {
            line.push(Span::styled(trimmed, run_style));
        }
        let gutter = if wraps.is_some() {
            u16::try_from(lead_width(lead)).unwrap_or(u16::MAX)
        } else {
            0
        };
        out.row(
            Line::from(line),
            RowInfo {
                gutter,
                wraps,
                ..Default::default()
            },
        );
        is_first = false;
        if end >= chars.len() || end == start {
            break;
        }
        // Broken at a blank (the next row skips it), or inside a word.
        wraps = Some(chars[end - 1].0 == ' ' || chars[end].0 == ' ');
        start = end;
        while start < chars.len() && chars[start].0 == ' ' {
            start += 1;
        }
        if start >= chars.len() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Depth;

    fn plain(text: &str, width: usize) -> Vec<String> {
        render(text, &Theme::new(Depth::None), width)
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn plain_text_stays_plain() {
        assert_eq!(plain("It says hello.", 40), vec!["It says hello."]);
        assert_eq!(
            plain("one two three four five six", 12),
            vec!["one two", "three four", "five six"]
        );
    }

    #[test]
    fn markup_is_drawn_not_shown() {
        let lines = plain(
            "# Title\n\nSome **bold** and `code` and [a link](https://x.io).",
            80,
        );
        assert_eq!(lines[0], "Title");
        assert_eq!(lines[1], "");
        assert_eq!(lines[2], "Some bold and code and a link (https://x.io).");
        let lines = plain("- one\n- two\n  - nested\n\n1. first\n2. second", 40);
        assert_eq!(lines[0], "• one");
        assert_eq!(lines[1], "• two");
        assert_eq!(lines[2], "  • nested");
        assert!(lines.contains(&"1. first".to_string()), "{lines:?}");
        assert!(lines.contains(&"2. second".to_string()));
        let lines = plain("> quoted words here", 40);
        assert_eq!(lines[0], "│ quoted words here");
    }

    #[test]
    fn code_blocks_keep_their_lines_and_show_the_language() {
        let lines = plain("```rust\nfn main() {\n    println!(\"hi\");\n}\n```", 30);
        assert_eq!(lines[0].trim(), "rust");
        assert!(lines[1].starts_with(" fn main() {"));
        assert!(lines[2].starts_with("     println!(\"hi\");"));
        assert_eq!(lines.len(), 4, "{lines:?}");
        // A block still streaming (no closing fence) shows what there is.
        let partial = plain("```\nhalf a block", 30);
        assert!(partial.iter().any(|l| l.contains("half a block")));
    }

    #[test]
    fn tables_line_up_and_fit() {
        let lines = plain("| a | bb |\n|---|---|\n| ccc | d |", 40);
        assert_eq!(lines[0], "a   │ bb");
        assert!(lines[1].starts_with("────┼─"));
        assert_eq!(lines[2], "ccc │ d ");
        let narrow = plain(
            "| name | description |\n|---|---|\n| x | a very long description indeed |",
            20,
        );
        assert!(narrow.iter().all(|l| l.width() <= 20), "{narrow:?}");
        assert!(narrow[2].ends_with('…'));
    }

    #[test]
    fn long_words_and_wide_characters_wrap_inside_the_width() {
        for line in plain(&format!("{} 漢字漢字漢字漢字漢字漢字", "x".repeat(50)), 16) {
            assert!(line.width() <= 16, "{line:?}");
        }
    }
}
