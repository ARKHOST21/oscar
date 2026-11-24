//! Markdown replies as Telegram HTML (`parse_mode: HTML`).
//!
//! Telegram accepts a small tag set: `b`, `i`, `s`, `u`, `a`, `code`, `pre`,
//! `blockquote`. Everything is built from Markdown structure; all text,
//! including raw HTML the model wrote, is escaped. Headings become bold
//! lines, lists get bullets or numbers, tables become ` | `-separated rows,
//! and links keep only http(s), mailto and tg targets.

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// Escape text for Telegram HTML.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

fn escape_attr(text: &str) -> String {
    escape(text).replace('"', "&quot;")
}

fn safe_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    ["https://", "http://", "mailto:", "tg://"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
}

struct Writer {
    out: String,
    /// One entry per open list: the next number, or `None` for bullets.
    lists: Vec<Option<u64>>,
    /// Whether each open link became an `<a>` (unsafe targets do not).
    links: Vec<bool>,
    /// Just wrote an item's bullet: the item's first block starts here.
    item_start: bool,
    /// Cells written in the current table row.
    cells: usize,
    /// How the open code block closes.
    code_close: &'static str,
}

impl Writer {
    /// Separate a new block from what came before.
    fn block(&mut self) {
        if self.item_start || self.out.is_empty() {
            return;
        }
        if self.lists.is_empty() {
            while !self.out.ends_with("\n\n") {
                self.out.push('\n');
            }
        } else if !self.out.ends_with('\n') {
            self.out.push('\n');
        }
    }

    fn push(&mut self, text: &str) {
        self.item_start = false;
        self.out.push_str(text);
    }

    fn trim_newlines(&mut self) {
        while self.out.ends_with('\n') {
            self.out.pop();
        }
    }
}

/// `text` (Markdown) as Telegram HTML.
pub fn html(text: &str) -> String {
    let options =
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    let mut w = Writer {
        out: String::new(),
        lists: Vec::new(),
        links: Vec::new(),
        item_start: false,
        cells: 0,
        code_close: "</pre>",
    };
    for event in Parser::new_ext(text, options) {
        match event {
            Event::Start(Tag::Paragraph) => w.block(),
            Event::Start(Tag::Heading { .. }) => {
                w.block();
                w.push("<b>");
            }
            Event::End(TagEnd::Heading(_)) => w.push("</b>"),
            Event::Start(Tag::BlockQuote(_)) => {
                w.block();
                w.push("<blockquote>");
                // The quote's first block starts right after the tag.
                w.item_start = true;
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                w.trim_newlines();
                w.push("</blockquote>");
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                w.block();
                let lang = match &kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .filter(|l| {
                            l.chars()
                                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+'))
                        })
                        .map(str::to_string),
                    CodeBlockKind::Indented => None,
                };
                match lang {
                    Some(lang) => {
                        w.push(&format!("<pre><code class=\"language-{lang}\">"));
                        w.code_close = "</code></pre>";
                    }
                    None => {
                        w.push("<pre>");
                        w.code_close = "</pre>";
                    }
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if w.out.ends_with('\n') {
                    w.out.pop();
                }
                let close = w.code_close;
                w.push(close);
            }
            Event::Start(Tag::List(start)) => {
                if w.lists.is_empty() {
                    w.block();
                } else if !w.out.ends_with('\n') {
                    w.out.push('\n');
                }
                w.lists.push(start);
            }
            Event::End(TagEnd::List(_)) => {
                w.lists.pop();
            }
            Event::Start(Tag::Item) => {
                if !w.out.is_empty() && !w.out.ends_with('\n') {
                    w.out.push('\n');
                }
                let depth = w.lists.len().saturating_sub(1);
                let marker = match w.lists.last_mut() {
                    Some(Some(n)) => {
                        let m = format!("{n}. ");
                        *n += 1;
                        m
                    }
                    _ => "• ".to_string(),
                };
                w.push(&format!("{}{marker}", "  ".repeat(depth)));
                w.item_start = true;
            }
            Event::End(TagEnd::Item) => w.item_start = false,
            Event::Start(Tag::Emphasis) => w.push("<i>"),
            Event::End(TagEnd::Emphasis) => w.push("</i>"),
            Event::Start(Tag::Strong) => w.push("<b>"),
            Event::End(TagEnd::Strong) => w.push("</b>"),
            Event::Start(Tag::Strikethrough) => w.push("<s>"),
            Event::End(TagEnd::Strikethrough) => w.push("</s>"),
            Event::Start(Tag::Link { dest_url, .. })
            | Event::Start(Tag::Image { dest_url, .. }) => {
                let ok = safe_url(&dest_url);
                if ok {
                    w.push(&format!("<a href=\"{}\">", escape_attr(dest_url.trim())));
                }
                w.links.push(ok);
            }
            Event::End(TagEnd::Link) | Event::End(TagEnd::Image) => {
                if w.links.pop().unwrap_or(false) {
                    w.push("</a>");
                }
            }
            Event::Start(Tag::Table(_)) => w.block(),
            Event::End(TagEnd::TableHead) | Event::End(TagEnd::TableRow) => {
                w.out.push('\n');
                w.cells = 0;
            }
            Event::Start(Tag::TableCell) => {
                if w.cells > 0 {
                    w.push(" | ");
                }
                w.cells += 1;
            }
            Event::End(TagEnd::Table) => w.trim_newlines(),
            Event::Text(t) => w.push(&escape(&t)),
            Event::Code(t) => w.push(&format!("<code>{}</code>", escape(&t))),
            Event::Html(t) | Event::InlineHtml(t) => w.push(&escape(&t)),
            Event::SoftBreak | Event::HardBreak => w.push("\n"),
            Event::Rule => {
                w.block();
                w.push("———");
            }
            Event::TaskListMarker(done) => w.push(if done { "☑ " } else { "☐ " }),
            Event::FootnoteReference(t) => w.push(&format!("[{}]", escape(&t))),
            Event::InlineMath(t) | Event::DisplayMath(t) => w.push(&escape(&t)),
            _ => {}
        }
    }
    w.out.trim_end().to_string()
}

/// The visible text of Telegram HTML (tags removed, entities decoded), for
/// length checks and the plain-text fallback.
pub fn visible(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prose_is_escaped_and_kept() {
        assert_eq!(html("Hello there."), "Hello there.");
        assert_eq!(html("a < b & c > d"), "a &lt; b &amp; c &gt; d");
        assert_eq!(html("two\nlines"), "two\nlines");
        assert_eq!(html("one\n\ntwo"), "one\n\ntwo");
    }

    #[test]
    fn markdown_becomes_the_telegram_subset() {
        let out = html("**Done.** Created `a.txt` and *ok* ~~no~~");
        assert_eq!(
            out,
            "<b>Done.</b> Created <code>a.txt</code> and <i>ok</i> <s>no</s>"
        );
        let out = html("# Title\nbody");
        assert_eq!(out, "<b>Title</b>\n\nbody");
        let out = html("```rust\nfn main() {}\n```");
        assert_eq!(
            out,
            "<pre><code class=\"language-rust\">fn main() {}</code></pre>"
        );
        let out = html("```\nls -la\n```");
        assert_eq!(out, "<pre>ls -la</pre>");
        let out = html("> quoted\n> text");
        assert_eq!(out, "<blockquote>quoted\ntext</blockquote>");
    }

    #[test]
    fn lists_get_bullets_and_numbers() {
        assert_eq!(html("- one\n- two"), "• one\n• two");
        assert_eq!(html("1. one\n2. two"), "1. one\n2. two");
        assert_eq!(
            html("Intro:\n\n- a\n  - b\n- c"),
            "Intro:\n\n• a\n  • b\n• c"
        );
        assert_eq!(html("- [x] done\n- [ ] todo"), "• ☑ done\n• ☐ todo");
    }

    #[test]
    fn untrusted_html_and_links_are_neutralised() {
        let out = html("hi <script>alert(1)</script> <b onclick=x>b</b>");
        assert!(
            !out.contains("<script>") && out.contains("&lt;script&gt;"),
            "{out}"
        );
        assert!(!out.contains("<b onclick"), "{out}");
        let out = html("[click](javascript:alert(1)) [ok](https://example.org/?a=1&b=\"2\")");
        assert!(!out.contains("javascript"), "{out}");
        assert!(
            out.contains("<a href=\"https://example.org/?a=1&amp;b=&quot;2&quot;\">ok</a>"),
            "{out}"
        );
        assert_eq!(html("[x](javascript:alert(1))"), "x");
        let out = html("![pixel](https://tracker.example/p.gif)");
        assert!(!out.contains("<img"), "{out}");
        assert!(out.contains("<a href=\"https://tracker.example/p.gif\">pixel</a>"));
    }

    #[test]
    fn tables_become_rows() {
        let out = html("| a | b |\n|---|---|\n| 1 | 2 |");
        assert_eq!(out, "a | b\n1 | 2");
    }

    #[test]
    fn code_cannot_escape_its_block() {
        let out = html("````\nrm </pre><b>x</b>\n````");
        assert_eq!(out, "<pre>rm &lt;/pre&gt;&lt;b&gt;x&lt;/b&gt;</pre>");
    }

    #[test]
    fn the_activity_message_keeps_its_code_blocks_and_literal_paths() {
        // As the gateway writes it: commands in blocks under one header,
        // a path with Markdown's markers escaped.
        let out = html(
            "💻 bash\n```\nnginx -t\n```\n✓ 0.3s\n```\ncat a.conf\n```\n…\n📖 read_file: \"a/\\_\\_init\\_\\_.py\" ✓ 0.1s",
        );
        assert_eq!(
            out,
            "💻 bash\n\n<pre>nginx -t</pre>\n\n✓ 0.3s\n\n<pre>cat a.conf</pre>\n\n…\n📖 read_file: \"a/__init__.py\" ✓ 0.1s"
        );
    }

    #[test]
    fn visible_text_drops_tags() {
        assert_eq!(visible("<b>a</b> &lt;b&gt; &amp;"), "a <b> &");
    }
}
