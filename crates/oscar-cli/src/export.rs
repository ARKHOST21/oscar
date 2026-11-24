//! A session as a file: Markdown to read, JSON with everything, HTML that
//! opens anywhere on its own.
//!
//! Text goes through the same redaction as everything Oscar shows, so a key
//! pasted into a chat never reaches an export. Tool outputs are included as
//! stored, which means already redacted. The provider's opaque replay items
//! (encrypted reasoning) are left out of every format: they are not readable
//! and belong to the provider.

use anyhow::{Result, anyhow};
use clap::ValueEnum;
use oscar_core::{Message, Role};
use oscar_state::{SessionInfo, Store};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Format {
    /// Markdown: the conversation to read (long tool outputs shortened).
    Md,
    /// JSON: every message, tool call and result, with metadata.
    Json,
    /// One self-contained HTML page (no scripts, nothing fetched).
    Html,
}

impl Format {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "md" | "markdown" => Some(Self::Md),
            "json" => Some(Self::Json),
            "html" | "htm" => Some(Self::Html),
            _ => None,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Md => "md",
            Self::Json => "json",
            Self::Html => "html",
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Self::Md => "text/markdown",
            Self::Json => "application/json",
            Self::Html => "text/html",
        }
    }
}

/// Tool output longer than this is shortened in Markdown and HTML.
const READABLE_TOOL_CHARS: usize = 2000;

/// One session, loaded for export.
pub struct Export {
    pub info: SessionInfo,
    /// `(seq, written at, message)`.
    pub messages: Vec<(i64, String, Message)>,
    /// (prompt, completion, cached, recorded cost, unpriced turns).
    pub usage: (u64, u64, u64, f64, u64),
}

impl Export {
    pub fn load(store: &Store, session: &str) -> Result<Self> {
        let info = store
            .session_info(session)?
            .ok_or_else(|| anyhow!("no session {session}"))?;
        Ok(Self {
            messages: store.transcript(session)?,
            usage: store.usage_totals(session)?,
            info,
        })
    }

    pub fn render(&self, format: Format) -> String {
        match format {
            Format::Md => self.markdown(),
            Format::Json => self.json(),
            Format::Html => self.html(),
        }
    }

    /// A file name for this export: the title (or id) as a slug, and the id.
    pub fn file_name(&self, format: Format) -> String {
        let base = self.info.title.as_deref().unwrap_or("session");
        let slug: String = base
            .chars()
            .map(|c| {
                if c.is_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect::<String>()
            .split('-')
            .filter(|p| !p.is_empty())
            .take(8)
            .collect::<Vec<_>>()
            .join("-");
        let id: String = self
            .info
            .id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let slug = if slug.is_empty() {
            "session".into()
        } else {
            slug
        };
        format!("oscar-{slug}-{id}.{}", format.extension())
    }

    fn title(&self) -> String {
        self.info
            .title
            .clone()
            .unwrap_or_else(|| format!("Session {}", self.info.id))
    }

    fn markdown(&self) -> String {
        use std::fmt::Write;
        let info = &self.info;
        let mut out = String::new();
        let _ = writeln!(out, "# {}\n", one_line(&clean(&self.title())));
        let _ = writeln!(out, "- Session: `{}`", info.id);
        let _ = writeln!(
            out,
            "- Started: {} · last active: {}",
            when(&info.created_at),
            when(&info.updated_at)
        );
        let _ = writeln!(out, "- Model: `{}`", one_line(&info.model));
        let _ = writeln!(out, "- Workspace: `{}`", one_line(&info.workspace));
        if let Some(parent) = &info.parent {
            let _ = writeln!(out, "- Branched from: `{parent}`");
        }
        let (prompt, completion, _, cost, _) = self.usage;
        let _ = writeln!(
            out,
            "- Messages: {} · tokens: {} · cost: {}",
            info.messages,
            prompt + completion,
            oscar_core::format_usd(cost)
        );
        out.push_str("\n---\n");
        for (_, at, message) in &self.messages {
            match message.role {
                Role::System => continue,
                Role::User => {
                    let _ = writeln!(out, "\n## You · {}\n", when(at));
                    out.push_str(clean(&message.content).trim());
                    out.push('\n');
                    for image in &message.images {
                        let _ = writeln!(
                            out,
                            "\n*[image: {} ({})]*",
                            one_line(image.source.as_deref().unwrap_or("attached")),
                            image.mime
                        );
                    }
                }
                Role::Assistant => {
                    let text = clean(&message.content);
                    if !text.trim().is_empty() || !message.tool_calls.is_empty() {
                        let _ = writeln!(out, "\n## Oscar · {}\n", when(at));
                    }
                    if !text.trim().is_empty() {
                        out.push_str(text.trim());
                        out.push('\n');
                    }
                    for call in &message.tool_calls {
                        let args = arguments(&call.arguments);
                        let fence = fence_for(&args);
                        let _ = writeln!(
                            out,
                            "\n**Tool call** `{}`\n\n{fence}json\n{args}\n{fence}",
                            one_line(&call.name)
                        );
                    }
                }
                Role::Tool => {
                    let (text, cut) = shortened(&clean(&message.content));
                    let fence = fence_for(&text);
                    let _ = writeln!(
                        out,
                        "\n<details><summary>Tool result</summary>\n\n{fence}\n{text}\n{fence}{}\n\n</details>",
                        if cut > 0 {
                            format!("\n\n*({cut} more characters; the JSON export has all of it)*")
                        } else {
                            String::new()
                        }
                    );
                }
            }
        }
        out
    }

    fn json(&self) -> String {
        let info = &self.info;
        let (prompt, completion, cached, cost, unpriced) = self.usage;
        let messages: Vec<serde_json::Value> = self
            .messages
            .iter()
            .map(|(seq, at, m)| {
                let mut value = serde_json::json!({
                    "seq": seq,
                    "created_at": at,
                    "role": role_name(m.role),
                    "content": clean(&m.content),
                });
                if !m.tool_calls.is_empty() {
                    value["tool_calls"] = m
                        .tool_calls
                        .iter()
                        .map(|c| {
                            serde_json::json!({
                                "id": c.id,
                                "name": c.name,
                                "arguments": redact_json(&c.arguments),
                            })
                        })
                        .collect();
                }
                if let Some(id) = &m.tool_call_id {
                    value["tool_call_id"] = id.clone().into();
                }
                if !m.images.is_empty() {
                    value["images"] = m
                        .images
                        .iter()
                        .map(|i| {
                            serde_json::json!({
                                "mime": i.mime,
                                "source": i.source.as_deref().map(clean),
                                "data": i.data,
                            })
                        })
                        .collect();
                }
                value
            })
            .collect();
        let value = serde_json::json!({
            "format": "oscar-session",
            "version": 1,
            "exported_at": chrono::Utc::now().to_rfc3339(),
            "session": {
                "id": info.id,
                "title": info.title.as_deref().map(clean),
                "created_at": info.created_at,
                "updated_at": info.updated_at,
                "model": info.model,
                "workspace": info.workspace,
                "origin": info.origin(),
                "parent": info.parent,
                "archived_at": info.archived_at,
                "pinned": info.pinned,
            },
            "usage": {
                "prompt_tokens": prompt,
                "completion_tokens": completion,
                "cached_tokens": cached,
                "recorded_cost_usd": cost,
                "unpriced_turns": unpriced,
            },
            "messages": messages,
        });
        serde_json::to_string_pretty(&value).unwrap_or_default()
    }

    fn html(&self) -> String {
        use std::fmt::Write;
        let info = &self.info;
        let title = escape(&one_line(&clean(&self.title())));
        let (prompt, completion, _, cost, _) = self.usage;
        let mut out = String::new();
        let _ = write!(
            out,
            "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
             <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; \
             img-src data:; style-src 'unsafe-inline'\">\n\
             <title>{title}</title>\n<style>{STYLE}</style>\n</head>\n<body>\n<main>\n\
             <h1>{title}</h1>\n<dl class=\"meta\">"
        );
        let mut meta = vec![
            ("Session", escape(&info.id)),
            (
                "Started",
                format!(
                    "{} · last active {}",
                    escape(&when(&info.created_at)),
                    escape(&when(&info.updated_at))
                ),
            ),
            ("Model", escape(&info.model)),
            ("Workspace", escape(&info.workspace)),
            (
                "Usage",
                format!(
                    "{} messages · {} tokens · {}",
                    info.messages,
                    prompt + completion,
                    escape(&oscar_core::format_usd(cost))
                ),
            ),
        ];
        if let Some(parent) = &info.parent {
            meta.push(("Branched from", escape(parent)));
        }
        for (name, value) in meta {
            let _ = write!(out, "<dt>{name}</dt><dd>{value}</dd>");
        }
        out.push_str("</dl>\n");
        for (_, at, message) in &self.messages {
            match message.role {
                Role::System => continue,
                Role::User => {
                    let _ = write!(
                        out,
                        "<section class=\"user\"><header>You <time>{}</time></header>\
                         <div class=\"text\">{}</div>",
                        escape(&when(at)),
                        escape(clean(&message.content).trim())
                    );
                    for image in &message.images {
                        out.push_str(&image_tag(image));
                    }
                    out.push_str("</section>\n");
                }
                Role::Assistant => {
                    let text = clean(&message.content);
                    if text.trim().is_empty() && message.tool_calls.is_empty() {
                        continue;
                    }
                    let _ = write!(
                        out,
                        "<section class=\"oscar\"><header>Oscar <time>{}</time></header>",
                        escape(&when(at))
                    );
                    if !text.trim().is_empty() {
                        let _ = write!(out, "<div class=\"text\">{}</div>", escape(text.trim()));
                    }
                    for call in &message.tool_calls {
                        let _ = write!(
                            out,
                            "<details class=\"call\"><summary>Tool call: {}</summary>\
                             <pre>{}</pre></details>",
                            escape(&call.name),
                            escape(&arguments(&call.arguments))
                        );
                    }
                    out.push_str("</section>\n");
                }
                Role::Tool => {
                    let (text, cut) = shortened(&clean(&message.content));
                    let _ = writeln!(
                        out,
                        "<details class=\"result\"><summary>Tool result</summary><pre>{}</pre>{}</details>",
                        escape(&text),
                        if cut > 0 {
                            format!(
                                "<p class=\"cut\">{cut} more characters; the JSON export has all of it.</p>"
                            )
                        } else {
                            String::new()
                        }
                    );
                }
            }
        }
        let _ = write!(
            out,
            "<footer>Exported by Oscar {} on {}</footer>\n</main>\n</body>\n</html>\n",
            escape(env!("CARGO_PKG_VERSION")),
            escape(&when(&chrono::Utc::now().to_rfc3339()))
        );
        out
    }
}

const STYLE: &str = "\
body{margin:0;background:#f6f6f4;color:#1d1d1f;font:15px/1.55 system-ui,-apple-system,'Segoe UI',sans-serif}\
main{max-width:52rem;margin:0 auto;padding:2rem 1.25rem}\
h1{font-size:1.5rem;margin:0 0 1rem}\
dl.meta{display:grid;grid-template-columns:max-content 1fr;gap:.2rem 1rem;color:#555;font-size:.9rem;margin:0 0 2rem}\
dl.meta dt{font-weight:600}dl.meta dd{margin:0;overflow-wrap:anywhere}\
section{background:#fff;border:1px solid #e3e3e0;border-radius:10px;padding:.8rem 1rem;margin:.8rem 0}\
section.user{border-left:4px solid #3b6fd8}section.oscar{border-left:4px solid #2e9d6b}\
header{font-weight:600;font-size:.85rem;color:#444;margin-bottom:.35rem}\
time{font-weight:400;color:#888;margin-left:.4rem}\
.text{white-space:pre-wrap;overflow-wrap:anywhere}\
details{margin:.5rem 0;font-size:.85rem}details.result{margin-left:1rem}\
summary{cursor:pointer;color:#555}\
pre{white-space:pre-wrap;overflow-wrap:anywhere;background:#f1f1ee;padding:.6rem;border-radius:6px;margin:.4rem 0}\
img{max-width:100%;border-radius:6px;margin-top:.5rem}\
.cut{color:#888;font-style:italic}\
footer{color:#999;font-size:.8rem;margin-top:2rem}\
@media (prefers-color-scheme:dark){body{background:#151517;color:#e6e6e6}section{background:#1e1e21;border-color:#333}\
dl.meta,header,summary{color:#aaa}pre{background:#26262a}}";

/// Redacted, with control characters other than newlines and tabs shown
/// as escapes (an export may be printed to a terminal).
fn clean(text: &str) -> String {
    let redacted = oscar_core::redact(text);
    let mut out = String::with_capacity(redacted.len());
    for c in redacted.chars() {
        match c {
            '\n' | '\t' => out.push(c),
            c if c.is_control() || crate::is_format_control(c) => {
                out.push_str(&format!("\\u{{{:04x}}}", c as u32))
            }
            c => out.push(c),
        }
    }
    out
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Every string in a JSON value redacted.
fn redact_json(value: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::String(s) => Value::String(clean(s)),
        Value::Array(items) => Value::Array(items.iter().map(redact_json).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), redact_json(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn arguments(value: &serde_json::Value) -> String {
    serde_json::to_string_pretty(&redact_json(value)).unwrap_or_default()
}

/// `text` cut for reading, and how many characters were left out.
fn shortened(text: &str) -> (String, usize) {
    let total = text.chars().count();
    if total <= READABLE_TOOL_CHARS {
        return (text.trim_end().to_string(), 0);
    }
    let kept: String = text.chars().take(READABLE_TOOL_CHARS).collect();
    (format!("{}…", kept.trim_end()), total - READABLE_TOOL_CHARS)
}

/// A code fence longer than any run of backticks in `text`.
fn fence_for(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

/// An RFC 3339 time as `2026-11-23 10:04 UTC`; anything else as it is.
fn when(at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(at)
        .map(|t| {
            t.with_timezone(&chrono::Utc)
                .format("%Y-%m-%d %H:%M UTC")
                .to_string()
        })
        .unwrap_or_else(|_| at.to_string())
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

/// HTML text: `& < > " '` escaped.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// An inline picture, only for the image types Oscar accepts and data
/// that is plain base64; anything else is named, not embedded.
fn image_tag(image: &oscar_core::ImagePart) -> String {
    let allowed = matches!(
        image.mime.as_str(),
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    );
    let base64 = image
        .data
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
    let label = escape(&clean(image.source.as_deref().unwrap_or("image")));
    if allowed && base64 && !image.data.is_empty() {
        format!(
            "<img alt=\"{label}\" src=\"data:{};base64,{}\">",
            image.mime, image.data
        )
    } else {
        format!("<p class=\"cut\">[image: {label}]</p>")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oscar_core::ToolCall;

    fn sample() -> (Store, String) {
        let store = Store::in_memory().unwrap();
        let id = "s-20261123-100000".to_string();
        store.create_session_with_id(&id, "model-x", "/ws").unwrap();
        store
            .set_session_title(&id, Some("Deploy <script> & \"friends\""))
            .unwrap();
        store
            .append(
                &id,
                &Message::user("use key sk-abcdefghijklmnopqrstuvwxyz0123 and <b>bold</b>"),
            )
            .unwrap();
        store
            .append(
                &id,
                &Message::assistant(
                    "Running ```it``` now",
                    vec![ToolCall {
                        id: "c1".into(),
                        name: "bash".into(),
                        arguments: serde_json::json!({"command": "echo sk-abcdefghijklmnopqrstuvwxyz0123"}),
                    }],
                ),
            )
            .unwrap();
        store
            .append(
                &id,
                &Message::tool_result("c1", format!("token <redacted:sk>\n{}", "x".repeat(3000))),
            )
            .unwrap();
        store
            .append(&id, &Message::assistant("Done </section>", vec![]))
            .unwrap();
        (store, id)
    }

    #[test]
    fn markdown_reads_well_and_never_holds_a_secret() {
        let (store, id) = sample();
        let export = Export::load(&store, &id).unwrap();
        let md = export.render(Format::Md);
        assert!(md.starts_with("# Deploy <script> & \"friends\"\n"), "{md}");
        assert!(md.contains("## You ·"));
        assert!(md.contains("## Oscar ·"));
        assert!(md.contains("**Tool call** `bash`"));
        assert!(md.contains("<redacted:sk>"), "tool output as stored");
        assert!(md.contains("more characters; the JSON export has all of it"));
        assert!(!md.contains("abcdefghijklmnopqrstuvwxyz0123"), "{md}");
        assert_eq!(
            export.file_name(Format::Md),
            "oscar-deploy-script-friends-s-20261123-100000.md"
        );
    }

    #[test]
    fn json_is_complete_and_redacted() {
        let (store, id) = sample();
        let json = Export::load(&store, &id).unwrap().render(Format::Json);
        assert!(!json.contains("abcdefghijklmnopqrstuvwxyz0123"));
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["format"], "oscar-session");
        assert_eq!(value["session"]["id"], id.as_str());
        assert_eq!(value["session"]["origin"], "terminal");
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[1]["tool_calls"][0]["name"], "bash");
        assert_eq!(messages[2]["tool_call_id"], "c1");
        assert!(
            messages[2]["content"].as_str().unwrap().len() > 3000,
            "nothing shortened"
        );
    }

    #[test]
    fn html_is_self_contained_and_escaped() {
        let (store, id) = sample();
        let html = Export::load(&store, &id).unwrap().render(Format::Html);
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("Deploy &lt;script&gt; &amp; &quot;friends&quot;"));
        assert!(html.contains("&lt;b&gt;bold&lt;/b&gt;"));
        assert!(html.contains("Done &lt;/section&gt;"));
        assert!(!html.contains("<script"), "nothing executable");
        assert!(
            !html.contains("http://") && !html.contains("https://"),
            "nothing fetched"
        );
        assert!(!html.contains("abcdefghijklmnopqrstuvwxyz0123"));
        assert!(html.contains("default-src 'none'"));
    }

    #[test]
    fn fences_outgrow_the_backticks_inside() {
        assert_eq!(fence_for("plain"), "```");
        assert_eq!(fence_for("has ``` inside"), "````");
        assert_eq!(Format::parse("Markdown"), Some(Format::Md));
        assert_eq!(Format::parse("pdf"), None);
        let image = oscar_core::ImagePart {
            mime: "image/svg+xml".into(),
            data: "PHN2Zz4=".into(),
            source: Some("x.svg".into()),
        };
        assert!(!image_tag(&image).contains("<img"));
    }
}
