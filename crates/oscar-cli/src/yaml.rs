//! A small YAML reader for configuration files, into `serde_json::Value`.
//!
//! It covers what configuration files use: nested block mappings and
//! sequences (including `- key: value` items), plain, single- and
//! double-quoted scalars, block scalars (`|`, `>`), flow sequences and
//! mappings (`[a, b]`, `{k: v}`, also spread over lines), comments, and a
//! leading `---`. Plain scalars become booleans (`true`/`false`, and the
//! old `yes`/`no`/`on`/`off`), null (`null`, `~`, empty), numbers, or
//! strings. Anchors, aliases and tags are read as plain text. It never
//! panics on odd input: what it cannot read is an error with a line number.

use serde_json::{Map, Value};

#[derive(Debug, Clone)]
struct Line {
    number: usize,
    indent: usize,
    text: String,
}

/// Parse a YAML document.
pub fn parse(text: &str) -> Result<Value, String> {
    let mut lines = Vec::new();
    let raw: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < raw.len() {
        let line = raw[i].trim_end_matches('\r');
        i += 1;
        let content = strip_comment(line);
        if content.trim().is_empty() || content.trim() == "---" || content.trim() == "..." {
            continue;
        }
        let indent = content.len() - content.trim_start_matches([' ', '\t']).len();
        let mut text = content.trim().to_string();
        // A flow collection or quoted scalar spread over several lines.
        while unbalanced(&text) && i < raw.len() {
            text.push(' ');
            text.push_str(strip_comment(raw[i]).trim());
            i += 1;
        }
        lines.push(Line {
            number: i,
            indent,
            text,
        });
        // Block scalars keep their lines verbatim.
        if let Some(header) =
            block_scalar_header(&lines.last().map(|l| l.text.clone()).unwrap_or_default())
        {
            let mut body = Vec::new();
            let mut body_indent = None;
            while i < raw.len() {
                let next = raw[i].trim_end_matches('\r');
                let next_indent = next.len() - next.trim_start().len();
                if !next.trim().is_empty() && next_indent <= indent {
                    break;
                }
                if !next.trim().is_empty() && body_indent.is_none() {
                    body_indent = Some(next_indent);
                }
                body.push(next.to_string());
                i += 1;
            }
            let cut = body_indent.unwrap_or(indent + 2);
            let kept: Vec<String> = body
                .iter()
                .map(|l| l.get(cut..).unwrap_or("").to_string())
                .collect();
            let joined = if header.starts_with('|') {
                kept.join("\n")
            } else {
                kept.iter().map(|l| l.trim()).collect::<Vec<_>>().join(" ")
            };
            let mut value = joined.trim_end().to_string();
            if !header.ends_with('-') {
                value.push('\n');
            }
            let last = lines.last_mut().expect("pushed above");
            let at = last.text.rfind(&header).unwrap_or(last.text.len());
            last.text = format!("{}{}", &last.text[..at], quote(&value));
        }
    }
    if lines.is_empty() {
        return Ok(Value::Null);
    }
    let mut at = 0;
    let indent = lines[0].indent;
    let value = block(&mut lines, &mut at, indent)?;
    if at < lines.len() {
        return Err(format!("line {}: unexpected indentation", lines[at].number));
    }
    Ok(value)
}

fn quote(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

/// `|`, `|-`, `>`, `>+` … at the end of a `key:` or `-` line.
fn block_scalar_header(text: &str) -> Option<String> {
    let last = text.rsplit([' ', ':']).next()?;
    let first = text.split_whitespace().last()?;
    let candidate = if last.is_empty() { first } else { last };
    let is_header = matches!(candidate.chars().next(), Some('|' | '>'))
        && candidate.len() <= 3
        && candidate[1..]
            .chars()
            .all(|c| matches!(c, '+' | '-' | '1'..='9'));
    let preceded = text.ends_with(&format!(": {candidate}"))
        || text.ends_with(&format!("- {candidate}"))
        || text == candidate;
    (is_header && preceded).then(|| candidate.to_string())
}

/// The line without a trailing `# comment` (a `#` outside quotes, at the
/// start or after whitespace).
fn strip_comment(line: &str) -> &str {
    let mut single = false;
    let mut double = false;
    let mut previous = ' ';
    for (i, c) in line.char_indices() {
        match c {
            '\'' if !double => single = !single,
            '"' if !single && previous != '\\' => double = !double,
            '#' if !single && !double && previous.is_whitespace() => return &line[..i],
            _ => {}
        }
        previous = c;
    }
    line
}

/// Open brackets or quotes left at the end of the text.
fn unbalanced(text: &str) -> bool {
    let value = match text.split_once(": ") {
        Some((_, v)) => v,
        None => text.strip_prefix("- ").unwrap_or(text),
    };
    let value = value.trim();
    if !(value.starts_with('[') || value.starts_with('{') || value.starts_with('"')) {
        return false;
    }
    let mut depth = 0i32;
    let mut single = false;
    let mut double = false;
    let mut previous = ' ';
    for c in value.chars() {
        match c {
            '\'' if !double => single = !single,
            '"' if !single && previous != '\\' => double = !double,
            '[' | '{' if !single && !double => depth += 1,
            ']' | '}' if !single && !double => depth -= 1,
            _ => {}
        }
        previous = c;
    }
    depth > 0 || double
}

fn block(lines: &mut Vec<Line>, at: &mut usize, indent: usize) -> Result<Value, String> {
    if lines[*at].text.starts_with("- ") || lines[*at].text == "-" {
        sequence(lines, at, indent)
    } else if split_key(&lines[*at].text).is_some() {
        mapping(lines, at, indent)
    } else {
        let line = &lines[*at];
        *at += 1;
        scalar(&line.text).map_err(|e| format!("line {}: {e}", line.number))
    }
}

fn sequence(lines: &mut Vec<Line>, at: &mut usize, indent: usize) -> Result<Value, String> {
    let mut items = Vec::new();
    while *at < lines.len() && lines[*at].indent == indent {
        let line = lines[*at].clone();
        let Some(rest) = line.text.strip_prefix('-') else {
            break;
        };
        if !(rest.is_empty() || rest.starts_with(' ')) {
            break;
        }
        let rest = rest.trim_start();
        if rest.is_empty() {
            *at += 1;
            if *at < lines.len() && lines[*at].indent > indent {
                let child = lines[*at].indent;
                items.push(block(lines, at, child)?);
            } else {
                items.push(Value::Null);
            }
        } else if split_key(rest).is_some() && !rest.starts_with('{') && !rest.starts_with('[') {
            // `- key: value` starts a mapping at the item's column.
            let column = indent + (line.text.len() - rest.len());
            lines[*at] = Line {
                number: line.number,
                indent: column,
                text: rest.to_string(),
            };
            items.push(mapping(lines, at, column)?);
        } else {
            *at += 1;
            items.push(scalar(rest).map_err(|e| format!("line {}: {e}", line.number))?);
        }
    }
    Ok(Value::Array(items))
}

fn mapping(lines: &mut Vec<Line>, at: &mut usize, indent: usize) -> Result<Value, String> {
    let mut map = Map::new();
    while *at < lines.len() && lines[*at].indent == indent {
        let line = lines[*at].clone();
        if line.text.starts_with("- ") {
            break;
        }
        let (key, rest) = split_key(&line.text)
            .ok_or_else(|| format!("line {}: expected `key: value`", line.number))?;
        *at += 1;
        let value = if rest.is_empty() {
            match lines.get(*at) {
                Some(next) if next.indent > indent => {
                    let child = next.indent;
                    block(lines, at, child)?
                }
                // A sequence may sit at the key's own indentation.
                Some(next)
                    if next.indent == indent
                        && (next.text.starts_with("- ") || next.text == "-") =>
                {
                    sequence(lines, at, indent)?
                }
                _ => Value::Null,
            }
        } else {
            scalar(rest).map_err(|e| format!("line {}: {e}", line.number))?
        };
        map.insert(key, value);
    }
    Ok(Value::Object(map))
}

/// `key: rest` → (key, rest). Keys may be quoted.
fn split_key(text: &str) -> Option<(String, &str)> {
    let text = text.trim();
    if let Some(quote) = text.chars().next().filter(|c| *c == '"' || *c == '\'') {
        let end = text[1..].find(quote)? + 1;
        let key = text[1..end].to_string();
        let rest = text[end + 1..].trim_start();
        let rest = rest.strip_prefix(':')?;
        return Some((key, rest.trim()));
    }
    if text.starts_with('[') || text.starts_with('{') {
        return None;
    }
    let mut from = 0;
    while let Some(pos) = text[from..].find(':') {
        let at = from + pos;
        let after = &text[at + 1..];
        if after.is_empty() || after.starts_with(' ') || after.starts_with('\t') {
            let key = text[..at].trim();
            if key.is_empty() {
                return None;
            }
            return Some((key.to_string(), after.trim()));
        }
        from = at + 1;
    }
    None
}

fn scalar(text: &str) -> Result<Value, String> {
    let text = text.trim();
    if text.starts_with('[') || text.starts_with('{') {
        let chars: Vec<char> = text.chars().collect();
        let mut at = 0;
        let value = flow(&chars, &mut at)?;
        skip_space(&chars, &mut at);
        if at < chars.len() {
            return Err(format!("unexpected text after a flow collection: `{text}`"));
        }
        return Ok(value);
    }
    if text.starts_with('"') || text.starts_with('\'') {
        let chars: Vec<char> = text.chars().collect();
        let mut at = 0;
        let value = quoted(&chars, &mut at)?;
        return Ok(Value::String(value));
    }
    Ok(plain(text))
}

fn plain(text: &str) -> Value {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => Value::Null,
        "true" | "True" | "TRUE" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => Value::Bool(true),
        "false" | "False" | "FALSE" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => {
            Value::Bool(false)
        }
        _ => {
            if let Ok(n) = text.parse::<i64>() {
                return Value::from(n);
            }
            if text.chars().any(|c| c.is_ascii_digit())
                && let Ok(f) = text.parse::<f64>()
                && f.is_finite()
            {
                return Value::from(f);
            }
            Value::String(text.to_string())
        }
    }
}

fn skip_space(chars: &[char], at: &mut usize) {
    while *at < chars.len() && chars[*at].is_whitespace() {
        *at += 1;
    }
}

fn quoted(chars: &[char], at: &mut usize) -> Result<String, String> {
    let quote = chars[*at];
    *at += 1;
    let mut out = String::new();
    while *at < chars.len() {
        let c = chars[*at];
        *at += 1;
        if quote == '\'' {
            if c == '\'' {
                if chars.get(*at) == Some(&'\'') {
                    out.push('\'');
                    *at += 1;
                    continue;
                }
                return Ok(out);
            }
            out.push(c);
        } else if c == '\\' {
            let escaped = chars.get(*at).copied().unwrap_or('\\');
            *at += 1;
            match escaped {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '0' => out.push('\0'),
                'u' => {
                    let hex: String = chars.iter().skip(*at).take(4).collect();
                    *at += 4;
                    let code = u32::from_str_radix(&hex, 16).map_err(|_| "bad \\u escape")?;
                    out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                }
                other => out.push(other),
            }
        } else if c == '"' {
            return Ok(out);
        } else {
            out.push(c);
        }
    }
    Err("unterminated quoted string".into())
}

fn flow(chars: &[char], at: &mut usize) -> Result<Value, String> {
    skip_space(chars, at);
    match chars.get(*at) {
        Some('[') => {
            *at += 1;
            let mut items = Vec::new();
            loop {
                skip_space(chars, at);
                match chars.get(*at) {
                    Some(']') => {
                        *at += 1;
                        return Ok(Value::Array(items));
                    }
                    Some(',') => *at += 1,
                    Some(_) => items.push(flow(chars, at)?),
                    None => return Err("unterminated [ ]".into()),
                }
            }
        }
        Some('{') => {
            *at += 1;
            let mut map = Map::new();
            loop {
                skip_space(chars, at);
                match chars.get(*at) {
                    Some('}') => {
                        *at += 1;
                        return Ok(Value::Object(map));
                    }
                    Some(',') => *at += 1,
                    Some(_) => {
                        let key = match flow(chars, at)? {
                            Value::String(s) => s,
                            other => other.to_string(),
                        };
                        skip_space(chars, at);
                        let value = if chars.get(*at) == Some(&':') {
                            *at += 1;
                            flow(chars, at)?
                        } else {
                            Value::Null
                        };
                        map.insert(key, value);
                    }
                    None => return Err("unterminated { }".into()),
                }
            }
        }
        Some('"') | Some('\'') => quoted(chars, at).map(Value::String),
        Some(_) => {
            let start = *at;
            while *at < chars.len() {
                let c = chars[*at];
                if matches!(c, ',' | ']' | '}') {
                    break;
                }
                // `key: value` inside a flow mapping.
                if c == ':' && chars.get(*at + 1).is_none_or(|n| n.is_whitespace()) {
                    break;
                }
                *at += 1;
            }
            let text: String = chars[start..*at].iter().collect();
            Ok(plain(text.trim()))
        }
        None => Ok(Value::Null),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_typical_config_reads_as_json() {
        let text = r#"
# comment
---
model:
  default: "anthropic/claude-opus-4.6"   # trailing comment
  provider: openrouter
  base_url: https://openrouter.ai/api/v1
approvals:
  mode: off
  timeout: 300
fallback_providers:
  - provider: openrouter
    model: deepseek/deepseek-chat
  - provider: zai
    model: glm-5.3
mcp_servers:
  time:
    command: uvx
    args: ["mcp-server-time", '--tz=UTC']
  notion:
    url: https://mcp.notion.com/mcp
    headers: {Authorization: "Bearer ${NOTION_TOKEN}"}
    enabled: false
  github:
    command: npx
    args:
    - -y
    - "@modelcontextprotocol/server-github"
    env:
      GITHUB_PERSONAL_ACCESS_TOKEN: "ghp_x#y"
toolsets: [hermes-cli]
note: |
  line one
  line two
folded: >-
  a
  b
empty:
"#;
        let value = parse(text).unwrap();
        assert_eq!(value["model"]["default"], "anthropic/claude-opus-4.6");
        assert_eq!(value["model"]["base_url"], "https://openrouter.ai/api/v1");
        assert_eq!(value["approvals"]["mode"], false, "YAML 1.1 off");
        assert_eq!(value["approvals"]["timeout"], 300);
        assert_eq!(
            value["fallback_providers"][1],
            json!({"provider": "zai", "model": "glm-5.3"})
        );
        assert_eq!(
            value["mcp_servers"]["time"]["args"],
            json!(["mcp-server-time", "--tz=UTC"])
        );
        assert_eq!(
            value["mcp_servers"]["notion"]["headers"]["Authorization"],
            "Bearer ${NOTION_TOKEN}"
        );
        assert_eq!(value["mcp_servers"]["notion"]["enabled"], false);
        assert_eq!(
            value["mcp_servers"]["github"]["args"],
            json!(["-y", "@modelcontextprotocol/server-github"])
        );
        assert_eq!(
            value["mcp_servers"]["github"]["env"]["GITHUB_PERSONAL_ACCESS_TOKEN"],
            "ghp_x#y"
        );
        assert_eq!(value["note"], "line one\nline two\n");
        assert_eq!(value["folded"], "a b");
        assert_eq!(value["empty"], Value::Null);
    }

    #[test]
    fn multi_line_flow_and_scalars() {
        let value = parse("args: [\n  a,\n  b\n]\nn: 1.5\ns: 'it''s'\nmodel: gpt-5\n").unwrap();
        assert_eq!(value["args"], json!(["a", "b"]));
        assert_eq!(value["n"], 1.5);
        assert_eq!(value["s"], "it's");
        assert_eq!(value["model"], "gpt-5");
        assert_eq!(parse("just a string").unwrap(), "just a string");
        assert_eq!(parse("").unwrap(), Value::Null);
    }

    #[test]
    fn bad_input_is_an_error_not_a_panic() {
        assert!(parse("a: [1, 2").is_err());
        assert!(parse("a: \"open").is_err());
        let _ = parse("  - x\n- y\n  z: 1");
        let _ = parse(":\n::\n- - -\n{]");
    }
}
