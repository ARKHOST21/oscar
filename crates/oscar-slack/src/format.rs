//! Markdown as the model writes it, turned into Slack's `mrkdwn`, and
//! Slack's markup in incoming text turned back into plain text.
//!
//! Outgoing: `**bold**` and `__bold__` become `*bold*`, `*italic*`
//! becomes `_italic_`, `~~struck~~` becomes `~struck~`, `[text](url)`
//! becomes `<url|text>`, headings become bold lines and `*`/`-` bullets
//! become `•`. Code (fenced or inline) is kept as written, fences lose
//! their language (Slack would show it as text). `&`, `<` and `>` are
//! escaped everywhere, as Slack requires, except a `>` that starts a quote.

/// `text` (Markdown) as Slack mrkdwn.
pub fn to_mrkdwn(text: &str) -> String {
    let mut out = Vec::new();
    let mut fence: Option<String> = None;
    for line in text.split('\n') {
        let trimmed = line.trim_start();
        if let Some(open) = &fence {
            if trimmed.starts_with(open.as_str())
                && trimmed
                    .trim_end()
                    .chars()
                    .all(|c| c == open.chars().next().unwrap_or('`'))
            {
                out.push("```".to_string());
                fence = None;
            } else {
                out.push(escape(line));
            }
            continue;
        }
        if let Some(mark) = fence_mark(trimmed) {
            fence = Some(mark);
            out.push("```".to_string());
            continue;
        }
        out.push(block_line(line));
    }
    // An unclosed fence is closed, so the rest of the message is not code.
    if fence.is_some() {
        out.push("```".to_string());
    }
    out.join("\n")
}

/// The fence a line opens (three or more backticks or tildes).
fn fence_mark(trimmed: &str) -> Option<String> {
    for c in ['`', '~'] {
        let n = trimmed.chars().take_while(|&x| x == c).count();
        if n >= 3 {
            return Some(std::iter::repeat_n(c, n).collect());
        }
    }
    None
}

/// One line outside code: headings, quotes and bullets, then inline marks.
fn block_line(line: &str) -> String {
    let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
    let rest = &line[indent.len()..];
    // A heading: a bold line.
    let hashes = rest.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) && rest[hashes..].starts_with(' ') {
        let title = rest[hashes..].trim().trim_end_matches('#').trim();
        if title.is_empty() {
            return String::new();
        }
        return format!("{indent}*{}*", strip_bold(&inline(title)));
    }
    // A quote keeps its `>`.
    if let Some(quoted) = rest.strip_prefix('>') {
        return format!("{indent}>{}", block_line(quoted));
    }
    // A bullet.
    for bullet in ["* ", "- ", "+ "] {
        if let Some(item) = rest.strip_prefix(bullet) {
            return format!("{indent}• {}", inline(item));
        }
    }
    // A rule.
    let compact: String = rest.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() >= 3
        && (compact.chars().all(|c| c == '-')
            || compact.chars().all(|c| c == '*')
            || compact.chars().all(|c| c == '_'))
    {
        return format!("{indent}──────────");
    }
    format!("{indent}{}", inline(rest))
}

/// A heading's text is bold already: inner bold marks would close it.
fn strip_bold(text: &str) -> String {
    text.replace('*', "")
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The index of `pattern` in `chars` at or after `from`.
fn find(chars: &[char], from: usize, pattern: &[char]) -> Option<usize> {
    if pattern.is_empty() || chars.len() < pattern.len() {
        return None;
    }
    (from..=chars.len() - pattern.len()).find(|&i| chars[i..i + pattern.len()] == *pattern)
}

/// A URL Slack can link: `http(s)://` or `mailto:`, without the characters
/// that would end Slack's own `<url|text>` markup.
fn linkable(url: &str) -> bool {
    (url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:"))
        && !url.contains(['<', '>', '|', ' '])
}

/// Inline marks of one line (no code fences here).
fn inline(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // Inline code: kept as written (escaped).
        if c == '`' {
            let ticks = chars[i..].iter().take_while(|&&x| x == '`').count();
            let marker = vec!['`'; ticks];
            if let Some(end) = find(&chars, i + ticks, &marker) {
                let code: String = chars[i + ticks..end].iter().collect();
                out.push('`');
                out.push_str(&escape(code.trim()));
                out.push('`');
                i = end + ticks;
                continue;
            }
            out.push_str(&"`".repeat(ticks));
            i += ticks;
            continue;
        }
        // A link or an image: [text](url), ![alt](url).
        let image = c == '!' && chars.get(i + 1) == Some(&'[');
        if c == '[' || image {
            let open = if image { i + 1 } else { i };
            if let Some(close) = find(&chars, open + 1, &[']', '('])
                && let Some(end) = find(&chars, close + 2, &[')'])
            {
                let label: String = chars[open + 1..close].iter().collect();
                let url: String = chars[close + 2..end].iter().collect();
                let url = url.trim();
                if linkable(url) {
                    let label = if label.trim().is_empty() {
                        url.to_string()
                    } else {
                        label
                    };
                    out.push_str(&format!("<{url}|{}>", escape(&plain_marks(&label))));
                    i = end + 1;
                    continue;
                }
            }
        }
        // Bold: **x** or __x__.
        if (c == '*' || c == '_') && chars.get(i + 1) == Some(&c) {
            let marker = [c, c];
            if let Some(end) = find(&chars, i + 2, &marker)
                && end > i + 2
            {
                let inner: String = chars[i + 2..end].iter().collect();
                out.push('*');
                out.push_str(&inline(&inner).replace('*', ""));
                out.push('*');
                i = end + 2;
                continue;
            }
        }
        // Struck: ~~x~~.
        if c == '~'
            && chars.get(i + 1) == Some(&'~')
            && let Some(end) = find(&chars, i + 2, &['~', '~'])
            && end > i + 2
        {
            let inner: String = chars[i + 2..end].iter().collect();
            out.push('~');
            out.push_str(&inline(&inner));
            out.push('~');
            i = end + 2;
            continue;
        }
        // Italic: *x* (not a lone star, not `2 * 3`).
        if c == '*'
            && chars.get(i + 1).is_some_and(|n| !n.is_whitespace())
            && let Some(end) = find(&chars, i + 1, &['*'])
            && end > i + 1
            && !chars[end - 1].is_whitespace()
        {
            let inner: String = chars[i + 1..end].iter().collect();
            out.push('_');
            out.push_str(&inline(&inner));
            out.push('_');
            i = end + 1;
            continue;
        }
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
        i += 1;
    }
    out
}

/// A link's label without Markdown marks (Slack shows them literally
/// inside a link).
fn plain_marks(label: &str) -> String {
    label.replace("**", "").replace("__", "").replace('`', "")
}

/// Slack's markup in a received message as plain text: `<url|text>` as
/// `text (url)`, `<url>` as the URL, `<#C1|name>` as `#name`, `<!here>` as
/// `@here`, user mentions kept as `<@U1>`, and the escapes undone.
pub fn from_slack(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&unescape(&rest[..start]));
        let after = &rest[start + 1..];
        let Some(end) = after.find('>') else {
            out.push_str(&unescape(&rest[start..]));
            rest = "";
            break;
        };
        let inner = &after[..end];
        let (target, label) = match inner.split_once('|') {
            Some((t, l)) => (t, Some(l)),
            None => (inner, None),
        };
        let shown = if target.starts_with('@') {
            format!("<{target}>")
        } else if let Some(channel) = target.strip_prefix('#') {
            format!("#{}", label.unwrap_or(channel))
        } else if let Some(special) = target.strip_prefix('!') {
            let word = special.split('^').next().unwrap_or(special);
            match label {
                Some(l) => l.to_string(),
                None => format!("@{word}"),
            }
        } else {
            let target = unescape(target);
            let target = target
                .strip_prefix("mailto:")
                .unwrap_or(&target)
                .to_string();
            match label {
                Some(l) if unescape(l) != target => format!("{} ({target})", unescape(l)),
                _ => target,
            }
        };
        out.push_str(&shown);
        rest = &after[end + 1..];
    }
    out.push_str(&unescape(rest));
    out
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_marks_become_mrkdwn() {
        assert_eq!(
            to_mrkdwn("**bold** and *it* and ~~gone~~"),
            "*bold* and _it_ and ~gone~"
        );
        assert_eq!(to_mrkdwn("__also bold__ _stays_"), "*also bold* _stays_");
        assert_eq!(to_mrkdwn("## Plan\n- one\n* two"), "*Plan*\n• one\n• two");
        assert_eq!(
            to_mrkdwn("see [the docs](https://example.com/a?b=1&c=2)"),
            "see <https://example.com/a?b=1&c=2|the docs>"
        );
        assert_eq!(to_mrkdwn("2 * 3 = 6"), "2 * 3 = 6");
        assert_eq!(to_mrkdwn("a < b && c > d"), "a &lt; b &amp;&amp; c &gt; d");
        assert_eq!(to_mrkdwn("> quoted <x>"), "> quoted &lt;x&gt;");
        assert_eq!(to_mrkdwn("---"), "──────────");
    }

    #[test]
    fn code_is_kept_as_written() {
        let text = "run `rm -rf **x**`:\n```bash\necho \"<hi>\" && **no**\n```\nafter";
        assert_eq!(
            to_mrkdwn(text),
            "run `rm -rf **x**`:\n```\necho \"&lt;hi&gt;\" &amp;&amp; **no**\n```\nafter"
        );
        // An unclosed fence still ends.
        assert_eq!(to_mrkdwn("```\ncode"), "```\ncode\n```");
    }

    #[test]
    fn links_that_could_break_the_markup_stay_text() {
        assert_eq!(
            to_mrkdwn("[x](javascript:alert(1))"),
            "[x](javascript:alert(1))"
        );
        assert_eq!(
            to_mrkdwn("[a|b](https://x.example)"),
            "<https://x.example|a|b>"
        );
    }

    #[test]
    fn slack_markup_reads_as_plain_text() {
        assert_eq!(
            from_slack("see <https://x.example|the site> &amp; <https://y.example>"),
            "see the site (https://x.example) & https://y.example"
        );
        assert_eq!(
            from_slack("<#C123|general> <!here> <@U9>"),
            "#general @here <@U9>"
        );
        assert_eq!(from_slack("a &lt; b"), "a < b");
        assert_eq!(
            from_slack("<mailto:a@b.example|a@b.example>"),
            "a@b.example"
        );
        assert_eq!(from_slack("broken <tag"), "broken <tag");
    }
}
