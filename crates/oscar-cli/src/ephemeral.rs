//! For scripting and evaluations: an ephemeral system prompt and prefilled
//! messages, sent with every request of `oscar run` and never saved to the
//! session.
//!
//! - `--system-ephemeral <text|@file>` adds text to the end of the system
//!   prompt (`@path` reads it from a file; `@@…` is a literal `@`). The
//!   configured `ephemeral_system_prompt` does the same on every surface;
//!   both apply when both are set.
//! - `--prefill-file <path>` puts messages before the conversation: a JSON
//!   array of `{"role": "user"|"assistant", "content": "…"}`, an object
//!   with such a `messages` array, or JSON Lines with one message per line.
//!   Content may also be a list of `{"type": "text", "text": "…"}` parts.
//!
//! Neither is recorded: the stored session, exports and `/resume` see only
//! the real conversation, and compression never touches them.

use anyhow::{Result, anyhow, bail};
use oscar_core::Message;
use serde_json::Value;
use std::path::Path;

/// Most prefilled messages.
pub const MAX_MESSAGES: usize = 500;
/// Largest prefill file, and largest ephemeral prompt file.
pub const MAX_BYTES: u64 = 2 * 1024 * 1024;

/// A file's text, refusing what is too large to send.
fn read(path: &Path, what: &str) -> Result<String> {
    let size = std::fs::metadata(path)
        .map_err(|e| anyhow!("{what} {}: {e}", path.display()))?
        .len();
    if size > MAX_BYTES {
        bail!(
            "{what} {}: {size} bytes, more than the {MAX_BYTES} allowed",
            path.display()
        );
    }
    std::fs::read_to_string(path).map_err(|e| anyhow!("{what} {}: {e}", path.display()))
}

/// `--system-ephemeral`: the text, or a file's text for `@path`.
pub fn system_text(arg: &str) -> Result<String> {
    if let Some(literal) = arg.strip_prefix("@@") {
        return Ok(format!("@{literal}"));
    }
    let text = match arg.strip_prefix('@') {
        Some(path) => read(Path::new(path.trim()), "--system-ephemeral")?,
        None => arg.to_string(),
    };
    if text.trim().is_empty() {
        bail!("--system-ephemeral is empty");
    }
    Ok(text.trim().to_string())
}

/// One message's text: a string, or a list of text parts.
fn content_of(value: &Value, at: usize) -> Result<String> {
    match value {
        Value::String(text) => Ok(text.clone()),
        Value::Array(parts) => {
            let mut out = Vec::new();
            for part in parts {
                match (
                    part.get("type").and_then(Value::as_str),
                    part.get("text").and_then(Value::as_str),
                ) {
                    (Some("text") | None, Some(text)) => out.push(text.to_string()),
                    _ => bail!("message {at}: only text parts are supported in a prefill"),
                }
            }
            Ok(out.join("\n"))
        }
        _ => bail!("message {at}: `content` must be text or a list of text parts"),
    }
}

/// The messages of a prefill file's text.
pub fn parse_prefill(text: &str) -> Result<Vec<Message>> {
    let trimmed = text.trim_start();
    let items: Vec<Value> = if trimmed.starts_with('[') || trimmed.starts_with('{') {
        match serde_json::from_str::<Value>(trimmed) {
            Ok(Value::Array(items)) => items,
            Ok(Value::Object(map)) if map.contains_key("messages") => match &map["messages"] {
                Value::Array(items) => items.clone(),
                _ => bail!("`messages` must be a list"),
            },
            // One object that is a message: the first line of JSON Lines.
            Ok(Value::Object(map)) => vec![Value::Object(map)],
            Ok(_) => bail!("expected a list of messages"),
            // Not one JSON value: JSON Lines.
            Err(_) => lines(text)?,
        }
    } else {
        lines(text)?
    };
    if items.len() > MAX_MESSAGES {
        bail!(
            "{} messages, more than the {MAX_MESSAGES} allowed",
            items.len()
        );
    }
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let at = i + 1;
        let role = item
            .get("role")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("message {at}: no `role`"))?;
        let content = content_of(item.get("content").unwrap_or(&Value::Null), at)?;
        out.push(match role {
            "user" => Message::user(content),
            "assistant" => Message::assistant(content, Vec::new()),
            "system" => {
                bail!("message {at}: a system message cannot be prefilled; use --system-ephemeral")
            }
            other => bail!("message {at}: role `{other}` cannot be prefilled (user or assistant)"),
        });
    }
    Ok(out)
}

/// JSON Lines: one message per non-empty line.
fn lines(text: &str) -> Result<Vec<Value>> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(n, l)| {
            serde_json::from_str::<Value>(l.trim())
                .map_err(|e| anyhow!("line {}: not JSON ({e})", n + 1))
        })
        .collect()
}

/// `--prefill-file`: its messages.
pub fn prefill_file(path: &Path) -> Result<Vec<Message>> {
    let text = read(path, "--prefill-file")?;
    parse_prefill(&text).map_err(|e| anyhow!("--prefill-file {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oscar_core::Role;

    #[test]
    fn prefills_are_read_as_json_or_json_lines() {
        let array = r#"[{"role": "user", "content": "Q1"}, {"role": "assistant", "content": [{"type": "text", "text": "A1"}]}]"#;
        let messages = parse_prefill(array).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].role, Role::Assistant);
        assert_eq!(messages[1].content, "A1");
        let object = r#"{"messages": [{"role": "user", "content": "Q"}]}"#;
        assert_eq!(parse_prefill(object).unwrap()[0].content, "Q");
        let jsonl = "{\"role\": \"user\", \"content\": \"one\"}\n\n{\"role\": \"assistant\", \"content\": \"two\"}\n";
        let messages = parse_prefill(jsonl).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].content, "one");
    }

    #[test]
    fn what_cannot_be_prefilled_is_refused() {
        for bad in [
            r#"[{"role": "system", "content": "x"}]"#,
            r#"[{"role": "tool", "content": "x"}]"#,
            r#"[{"content": "x"}]"#,
            r#"[{"role": "user", "content": {"a": 1}}]"#,
            r#"[{"role": "user", "content": [{"type": "image_url"}]}]"#,
            "not json at all",
            "42",
        ] {
            assert!(parse_prefill(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_ephemeral_prompt_takes_text_or_a_file() {
        assert_eq!(
            system_text(" Answer in French. ").unwrap(),
            "Answer in French."
        );
        assert_eq!(system_text("@@literal").unwrap(), "@literal");
        assert!(system_text("   ").is_err());
        let dir = oscar_testkit::TempDir::new("ephemeral");
        let file = dir.join("p.txt");
        std::fs::write(&file, "From a file.\n").unwrap();
        assert_eq!(
            system_text(&format!("@{}", file.display())).unwrap(),
            "From a file."
        );
        assert!(system_text("@/nonexistent/oscar-ephemeral").is_err());
    }
}
