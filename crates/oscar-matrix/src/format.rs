//! Markdown replies as Matrix HTML (`formatted_body`).
//!
//! Model text is untrusted, so the HTML is built from Markdown structure only:
//! raw HTML in the text is shown as text, links keep only http(s)/mailto
//! targets, and images become plain links (no tracking pixels). Clients
//! sanitize `formatted_body` too; this is the first line, not the only one.

use pulldown_cmark::{CowStr, Event, LinkType, Options, Parser, Tag, TagEnd, html};

/// The `formatted_body` for `text`, or `None` when it has no formatting
/// worth sending (plain prose stays a plain `body`).
pub fn markdown_html(text: &str) -> Option<String> {
    let options =
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    // A backslash escape (`a\_b`, as the activity message writes a path) is
    // formatting too: as a plain body the backslash would show.
    let mut formatted = text
        .as_bytes()
        .windows(2)
        .any(|w| w[0] == b'\\' && w[1].is_ascii_punctuation());
    let events: Vec<Event> = Parser::new_ext(text, options)
        .map(|event| match event {
            // Raw HTML from the model is displayed, never interpreted.
            Event::Html(raw) | Event::InlineHtml(raw) => {
                formatted = true;
                Event::Text(raw)
            }
            // Chat replies use single newlines as line breaks.
            Event::SoftBreak => Event::HardBreak,
            Event::Start(Tag::Image {
                dest_url,
                title,
                id,
                ..
            }) => {
                formatted = true;
                Event::Start(Tag::Link {
                    link_type: LinkType::Inline,
                    dest_url: safe_url(dest_url),
                    title,
                    id,
                })
            }
            Event::End(TagEnd::Image) => Event::End(TagEnd::Link),
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                formatted = true;
                Event::Start(Tag::Link {
                    link_type,
                    dest_url: safe_url(dest_url),
                    title,
                    id,
                })
            }
            Event::Start(Tag::Paragraph) | Event::End(TagEnd::Paragraph) => event,
            Event::Text(_) | Event::HardBreak => event,
            other => {
                formatted = true;
                other
            }
        })
        .collect();
    if !formatted {
        return None;
    }
    let mut out = String::new();
    html::push_html(&mut out, events.into_iter());
    Some(out.trim_end().to_string())
}

fn safe_url(url: CowStr<'_>) -> CowStr<'_> {
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
    {
        url
    } else {
        CowStr::Borrowed("")
    }
}

/// `text` as a fenced code block whose fence no run of backticks inside it
/// can close, so a command shown for approval is displayed exactly.
pub fn code_block(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}\n{text}\n{fence}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_prose_stays_plain() {
        assert_eq!(markdown_html("Hello there. How are you?"), None);
        assert_eq!(markdown_html("two\nlines"), None);
    }

    #[test]
    fn markdown_becomes_html_with_line_breaks_kept() {
        let html = markdown_html("**Done.** Created `a.txt`:\n- one\n- two").unwrap();
        assert!(html.contains("<strong>Done.</strong>"), "{html}");
        assert!(html.contains("<code>a.txt</code>"));
        assert!(html.contains("<li>one</li>"));
        let html = markdown_html("```rust\nfn main() {}\n```").unwrap();
        assert!(
            html.contains("<pre><code class=\"language-rust\">fn main() {}"),
            "{html}"
        );
        let html = markdown_html("# Title\nline one\nline two").unwrap();
        assert!(html.contains("line one<br />"), "{html}");
    }

    #[test]
    fn escaped_markers_show_as_written() {
        let html = markdown_html("📖 read_file: \"a/\\_\\_init\\_\\_.py\" ✓ 0.1s").unwrap();
        assert!(html.contains("a/__init__.py"), "{html}");
        assert!(!html.contains("<strong>") && !html.contains('\\'), "{html}");
        // A lone backslash before a letter is no escape.
        assert_eq!(markdown_html("C:\\Users\\yuri"), None);
    }

    #[test]
    fn approval_options_render_one_per_line() {
        let text = "Approval needed for bash:\n```\nls\n```\n✅ allow once\n🔁 allow for this session\n❌ deny\nOr type !approve, !approve session or !deny. (ref 1)";
        let html = markdown_html(text).unwrap();
        assert!(
            html.contains("✅ allow once<br />\n🔁 allow for this session<br />\n❌ deny<br />"),
            "{html}"
        );
    }

    #[test]
    fn untrusted_html_links_and_images_are_neutralised() {
        let html = markdown_html("hi <script>alert(1)</script> <b onclick=x>b</b>").unwrap();
        assert!(
            !html.contains("<script>") && html.contains("&lt;script&gt;"),
            "{html}"
        );
        assert!(!html.contains("<b onclick"), "{html}");
        let html = markdown_html("[click](javascript:alert(1)) [ok](https://example.org)").unwrap();
        assert!(!html.contains("javascript:"), "{html}");
        assert!(html.contains("href=\"https://example.org\""));
        let html = markdown_html("![pixel](https://tracker.example/p.gif)").unwrap();
        assert!(!html.contains("<img"), "{html}");
        assert!(html.contains("href=\"https://tracker.example/p.gif\""));
    }

    #[test]
    fn code_blocks_cannot_be_closed_from_inside() {
        let cmd = "echo ```\n**not bold** `x`";
        let block = code_block(cmd);
        assert!(
            block.starts_with("````\n") && block.ends_with("\n````"),
            "{block}"
        );
        let html = markdown_html(&block).unwrap();
        assert!(!html.contains("<strong>"), "{html}");
        assert!(html.contains("**not bold**"));
    }
}
