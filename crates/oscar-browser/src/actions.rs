//! The `browser` tool's actions.

use crate::policy::check_url;
use crate::scripts;
use crate::session::{Session, Settled, exception_text, remote_value};
use base64::Engine;
use oscar_core::{ToolContext, ToolError, ToolOutput};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::Instant;

pub(crate) const TOOL: &str = "browser";
const DEFAULT_TEXT_CHARS: usize = 12_000;
const MAX_TEXT_CHARS: usize = 200_000;
const JSON_CHARS: usize = 12_000;
const SNAPSHOT_ITEMS: usize = 150;
const SNAPSHOT_TEXT: usize = 1_200;
const MAX_SCREENSHOT_HEIGHT: f64 = 16_384.0;
pub(crate) const DEFAULT_TIMEOUT_S: u64 = 30;
pub(crate) const MAX_TIMEOUT_S: u64 = 120;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Elem {
    Ref(u64),
    Selector(String),
}

impl Elem {
    fn script_args(&self, extra: Option<(&str, Value)>) -> Value {
        let mut args = match self {
            Elem::Ref(n) => json!({"ref": n, "selector": null}),
            Elem::Selector(s) => json!({"ref": null, "selector": s}),
        };
        if let Some((k, v)) = extra {
            args[k] = v;
        }
        args
    }

    fn label(&self) -> String {
        match self {
            Elem::Ref(n) => format!("[{n}]"),
            Elem::Selector(s) => format!("'{s}'"),
        }
    }

    fn not_found(&self) -> String {
        match self {
            Elem::Ref(n) => format!(
                "no element with ref {n} on this page; refs change on every snapshot \
                 and navigation, so take a new snapshot"
            ),
            Elem::Selector(s) => format!("no element matches selector '{s}'"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Action {
    Open {
        url: String,
    },
    Snapshot,
    Text {
        selector: Option<String>,
        max_chars: usize,
    },
    Click {
        elem: Option<Elem>,
        point: Option<(f64, f64)>,
    },
    Fill {
        elem: Elem,
        text: String,
        submit: bool,
    },
    Press {
        key: String,
    },
    Scroll {
        down: bool,
        amount: i64,
    },
    Back,
    Forward,
    Js {
        expression: String,
    },
    Screenshot {
        path: Option<String>,
        full_page: bool,
    },
    Cdp {
        method: String,
        params: Value,
    },
    /// Answer the JavaScript dialog the page has open.
    Dialog {
        accept: bool,
        text: Option<String>,
    },
    Close,
}

impl Action {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Action::Open { .. } => "open",
            Action::Snapshot => "snapshot",
            Action::Text { .. } => "text",
            Action::Click { .. } => "click",
            Action::Fill { .. } => "fill",
            Action::Press { .. } => "press",
            Action::Scroll { .. } => "scroll",
            Action::Back => "back",
            Action::Forward => "forward",
            Action::Js { .. } => "js",
            Action::Screenshot { .. } => "screenshot",
            Action::Cdp { .. } => "cdp",
            Action::Dialog { .. } => "dialog",
            Action::Close => "close",
        }
    }
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs {
        tool: TOOL.to_string(),
        message: message.into(),
    }
}

/// A field, with explicit `null` treated as absent.
fn field<'a>(args: &'a Value, key: &str) -> Option<&'a Value> {
    args.get(key).filter(|v| !v.is_null())
}

fn str_field(args: &Value, key: &str) -> Result<Option<String>, ToolError> {
    match field(args, key) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(invalid(format!("'{key}' must be a string"))),
    }
}

fn need_str(args: &Value, key: &str, action: &str) -> Result<String, ToolError> {
    str_field(args, key)?
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid(format!("action '{action}' needs '{key}'")))
}

fn bool_field(args: &Value, key: &str) -> Result<bool, ToolError> {
    match field(args, key) {
        None => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(invalid(format!("'{key}' must be true or false"))),
    }
}

fn int_field(args: &Value, key: &str) -> Result<Option<i64>, ToolError> {
    match field(args, key) {
        None => Ok(None),
        Some(v) => v
            .as_i64()
            .or_else(|| v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))
            .map(Some)
            .ok_or_else(|| invalid(format!("'{key}' must be an integer"))),
    }
}

fn num_field(args: &Value, key: &str) -> Result<Option<f64>, ToolError> {
    match field(args, key) {
        None => Ok(None),
        Some(v) => v
            .as_f64()
            .map(Some)
            .ok_or_else(|| invalid(format!("'{key}' must be a number"))),
    }
}

/// `ref` (preferred) or `selector`. Accepts `3`, `"3"` and `"[3]"` for ref.
fn elem(args: &Value) -> Result<Option<Elem>, ToolError> {
    if let Some(v) = field(args, "ref") {
        let n = match v {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => s
                .trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse()
                .ok(),
            _ => None,
        };
        return match n {
            Some(n) if n >= 1 => Ok(Some(Elem::Ref(n))),
            _ => Err(invalid(
                "'ref' must be a positive integer from the last snapshot",
            )),
        };
    }
    Ok(str_field(args, "selector")?
        .filter(|s| !s.trim().is_empty())
        .map(Elem::Selector))
}

/// Parse and validate the arguments. Also returns the per-call timeout.
pub(crate) fn parse(args: &Value) -> Result<(Action, Duration), ToolError> {
    if !args.is_object() {
        return Err(invalid("arguments must be an object"));
    }
    let action = need_str(args, "action", "any")?;
    let timeout = match int_field(args, "timeout_s")? {
        None => DEFAULT_TIMEOUT_S,
        Some(n) => n.clamp(1, MAX_TIMEOUT_S as i64) as u64,
    };
    let action = match action.trim().to_ascii_lowercase().as_str() {
        "open" | "navigate" | "goto" => Action::Open {
            url: need_str(args, "url", "open")?,
        },
        "snapshot" => Action::Snapshot,
        "text" => Action::Text {
            selector: str_field(args, "selector")?.filter(|s| !s.trim().is_empty()),
            max_chars: int_field(args, "max_chars")?
                .map(|n| n.clamp(100, MAX_TEXT_CHARS as i64) as usize)
                .unwrap_or(DEFAULT_TEXT_CHARS),
        },
        "click" => {
            let elem = elem(args)?;
            let point = match (num_field(args, "x")?, num_field(args, "y")?) {
                (Some(x), Some(y)) => Some((x, y)),
                (None, None) => None,
                _ => return Err(invalid("click by position needs both 'x' and 'y'")),
            };
            if elem.is_none() && point.is_none() {
                return Err(invalid("click needs 'ref', 'selector', or 'x' and 'y'"));
            }
            Action::Click { elem, point }
        }
        "fill" | "type" => {
            let elem = elem(args)?.ok_or_else(|| invalid("fill needs 'ref' or 'selector'"))?;
            let text =
                str_field(args, "text")?.ok_or_else(|| invalid("action 'fill' needs 'text'"))?;
            Action::Fill {
                elem,
                text,
                submit: bool_field(args, "submit")?,
            }
        }
        "press" => Action::Press {
            key: need_str(args, "key", "press")?,
        },
        "scroll" => {
            let down = match str_field(args, "direction")?.as_deref().map(str::trim) {
                None | Some("down") => true,
                Some("up") => false,
                Some(other) => {
                    return Err(invalid(format!(
                        "direction must be 'up' or 'down', not '{other}'"
                    )));
                }
            };
            let amount = int_field(args, "amount")?.unwrap_or(800);
            if !(1..=100_000).contains(&amount) {
                return Err(invalid("'amount' must be between 1 and 100000 pixels"));
            }
            Action::Scroll { down, amount }
        }
        "back" => Action::Back,
        "forward" => Action::Forward,
        "js" | "eval" | "evaluate" => Action::Js {
            expression: need_str(args, "expression", "js")?,
        },
        "screenshot" => Action::Screenshot {
            path: str_field(args, "path")?.filter(|s| !s.trim().is_empty()),
            full_page: bool_field(args, "full_page")?,
        },
        "cdp" => {
            let method = need_str(args, "method", "cdp")?;
            let params = match field(args, "params") {
                None => json!({}),
                Some(v @ Value::Object(_)) => v.clone(),
                Some(_) => return Err(invalid("'params' must be an object")),
            };
            Action::Cdp { method, params }
        }
        "dialog" => Action::Dialog {
            accept: match field(args, "accept") {
                None => true,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(invalid("'accept' must be true or false")),
            },
            text: str_field(args, "text")?,
        },
        "close" => Action::Close,
        other => {
            return Err(invalid(format!(
                "unknown action '{other}'; use open, snapshot, text, click, fill, press, \
                 scroll, back, forward, js, screenshot, cdp, dialog or close"
            )));
        }
    };
    Ok((action, Duration::from_secs(timeout)))
}

/// Cut to `max` characters, with a note. Returns the text and whether it was
/// cut.
pub(crate) fn truncate(text: &str, max: usize, hint: &str) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{cut}\n… [truncated: showing {max} of {count} chars; {hint}]")
}

fn json_text(value: &Value) -> String {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "null".to_string());
    truncate(&text, JSON_CHARS, "narrow the expression")
}

fn page_line(url: &str, title: &str) -> String {
    if title.is_empty() {
        url.to_string()
    } else {
        format!("{url} — \"{title}\"")
    }
}

/// Run one action on a live session.
pub(crate) async fn run(
    session: &mut Session,
    action: Action,
    ctx: &ToolContext,
    allow_private: bool,
    deadline: Instant,
) -> Result<ToolOutput, ToolError> {
    match action {
        Action::Open { url } => open(session, &url, deadline).await,
        Action::Snapshot => snapshot(session).await,
        Action::Text {
            selector,
            max_chars,
        } => text(session, selector.as_deref(), max_chars).await,
        Action::Click { elem, point } => click(session, elem, point, deadline).await,
        Action::Fill { elem, text, submit } => fill(session, &elem, &text, submit, deadline).await,
        Action::Press { key } => press(session, &key, deadline).await,
        Action::Scroll { down, amount } => scroll(session, down, amount).await,
        Action::Back => history(session, -1, deadline).await,
        Action::Forward => history(session, 1, deadline).await,
        Action::Js { expression } => js(session, &expression).await,
        Action::Screenshot { .. } if session.card_filled => Ok(ToolOutput::error(
            "screenshot refused: a payment card was filled in this browser session, and a \
             screenshot would show its number. Close the session ({\"action\": \"close\"}) \
             once the payment is done to take screenshots again.",
        )),
        Action::Screenshot { path, full_page } => {
            screenshot(session, path.as_deref(), full_page, ctx).await
        }
        Action::Cdp { method, params } => cdp(session, &method, params, allow_private).await,
        Action::Dialog { accept, text } => dialog(session, accept, text.as_deref(), deadline).await,
        // Handled by the tool, which owns the session.
        Action::Close => Ok(ToolOutput::ok("Browser session closed.")),
    }
}

fn failed(e: impl std::fmt::Display) -> ToolError {
    ToolError::Failed(format!("browser: {e}"))
}

async fn open(
    session: &mut Session,
    url: &str,
    deadline: Instant,
) -> Result<ToolOutput, ToolError> {
    let mut events = session.conn.subscribe();
    let nav = session
        .page_call("Page.navigate", json!({"url": url}))
        .await
        .map_err(failed)?;
    if let Some(err) = nav.get("errorText").and_then(Value::as_str)
        && !err.is_empty()
    {
        return Ok(ToolOutput::error(format!(
            "navigation to {url} failed: {err}"
        )));
    }
    let mut note = "";
    // No loaderId: a same-document navigation (fragment); nothing to load.
    if nav.get("loaderId").is_some() {
        let load_deadline = deadline
            .checked_sub(Duration::from_millis(500))
            .unwrap_or(deadline);
        if !session
            .wait_for_load(&mut events, load_deadline, false)
            .await
        {
            note = "\n(the page had not finished loading; it may still be loading)";
        }
    }
    let st = session.state().await;
    Ok(ToolOutput::ok(format!(
        "Opened {}{note}",
        page_line(&st.url, &st.title)
    )))
}

async fn snapshot(session: &mut Session) -> Result<ToolOutput, ToolError> {
    let v = match session
        .eval(&scripts::snapshot(SNAPSHOT_ITEMS, SNAPSHOT_TEXT))
        .await
    {
        Ok(v) => v,
        Err(e) => return Ok(ToolOutput::error(format!("snapshot failed: {e}"))),
    };
    Ok(ToolOutput::ok(format_snapshot(&v)))
}

pub(crate) fn format_snapshot(v: &Value) -> String {
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default();
    let mut out = format!("URL: {}\nTitle: {}\n", s("url"), s("title"));
    let text = s("text");
    if !text.is_empty() {
        out.push_str(&format!("Text: {text}\n"));
    }
    if let Some(scroll) = v.get("scroll") {
        let n = |k: &str| scroll.get(k).and_then(Value::as_i64).unwrap_or(0);
        if n("height") > n("viewport") {
            out.push_str(&format!(
                "Scroll: y={} of {} (viewport {})\n",
                n("y"),
                n("height"),
                n("viewport")
            ));
        }
    }
    let items = v
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let total = v
        .get("total")
        .and_then(Value::as_u64)
        .unwrap_or(items.len() as u64);
    if items.is_empty() {
        out.push_str("No visible interactive elements.");
        return out;
    }
    out.push_str(&format!(
        "Interactive elements ({} of {total}; use ref with click/fill):\n",
        items.len()
    ));
    for it in &items {
        let f = |k: &str| it.get(k).and_then(Value::as_str).unwrap_or_default();
        let mut line = format!(
            "[{}] {}",
            it.get("ref").and_then(Value::as_u64).unwrap_or(0),
            f("role")
        );
        if !f("name").is_empty() {
            line.push_str(&format!(" \"{}\"", f("name")));
        } else if f("role") == "clickable" {
            line.push_str(&format!(" <{}>", f("tag")));
        }
        if let Some(checked) = it.get("checked").and_then(Value::as_bool) {
            line.push_str(if checked {
                " (checked)"
            } else {
                " (unchecked)"
            });
        }
        if !f("value").is_empty() {
            line.push_str(&format!(" value=\"{}\"", f("value")));
        }
        if !f("placeholder").is_empty() {
            line.push_str(&format!(" placeholder=\"{}\"", f("placeholder")));
        }
        if it.get("disabled").and_then(Value::as_bool) == Some(true) {
            line.push_str(" (disabled)");
        }
        if !f("href").is_empty() {
            line.push_str(&format!(" -> {}", f("href")));
        }
        if it.get("offscreen").and_then(Value::as_bool) == Some(true) {
            line.push_str(" (offscreen)");
        }
        out.push_str(&line);
        out.push('\n');
    }
    if total > items.len() as u64 {
        out.push_str(&format!(
            "… {} more not listed; scroll and snapshot again, or use a selector\n",
            total - items.len() as u64
        ));
    }
    out.trim_end().to_string()
}

async fn text(
    session: &mut Session,
    selector: Option<&str>,
    max: usize,
) -> Result<ToolOutput, ToolError> {
    let v = match session.eval(&scripts::text(selector, max)).await {
        Ok(v) => v,
        Err(e) => return Ok(ToolOutput::error(format!("reading text failed: {e}"))),
    };
    if let Some(e) = v.get("error").and_then(Value::as_str) {
        return Ok(ToolOutput::error(e.to_string()));
    }
    if v.get("found").and_then(Value::as_bool) != Some(true) {
        return Ok(ToolOutput::error(format!(
            "no element matches selector '{}'",
            selector.unwrap_or("body")
        )));
    }
    let raw = v.get("text").and_then(Value::as_str).unwrap_or_default();
    let total = v.get("length").and_then(Value::as_u64).unwrap_or(0) as usize;
    let mut body = collapse_blank_lines(raw);
    if body.chars().count() > max || total > max {
        body = body.chars().take(max).collect();
        body.push_str(&format!(
            "\n… [truncated: showing {max} of {total} chars; pass a selector or a larger max_chars]"
        ));
    }
    if body.trim().is_empty() {
        body = "(no text)".to_string();
    }
    Ok(ToolOutput::ok(body))
}

fn collapse_blank_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim().to_string()
}

async fn mouse_click(session: &Session, x: f64, y: f64) -> Result<(), ToolError> {
    for (kind, buttons) in [("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 0)] {
        let mut params = json!({"type": kind, "x": x, "y": y, "buttons": buttons});
        if kind != "mouseMoved" {
            params["button"] = json!("left");
            params["clickCount"] = json!(1);
        }
        session
            .page_call("Input.dispatchMouseEvent", params)
            .await
            .map_err(failed)?;
    }
    Ok(())
}

fn after_action(
    session_url_before: &str,
    settled: &Settled,
    st_url: &str,
    st_title: &str,
) -> String {
    let mut out = String::new();
    if settled.new_tab {
        out.push_str(&format!(
            "\nOpened in a new tab; now on {}",
            page_line(st_url, st_title)
        ));
    } else if settled.navigated || st_url != session_url_before {
        out.push_str(&format!("\nNow on {}", page_line(st_url, st_title)));
    }
    if settled.load_timed_out {
        out.push_str("\n(the page had not finished loading; it may still be loading)");
    }
    out
}

async fn locate(session: &Session, elem: &Elem) -> Result<Result<Value, String>, ToolError> {
    let v = match session
        .eval(&scripts::locate(&elem.script_args(None)))
        .await
    {
        Ok(v) => v,
        Err(e) => return Ok(Err(format!("could not find {}: {e}", elem.label()))),
    };
    if let Some(e) = v.get("error").and_then(Value::as_str) {
        return Ok(Err(e.to_string()));
    }
    if v.get("found").and_then(Value::as_bool) != Some(true) {
        return Ok(Err(elem.not_found()));
    }
    Ok(Ok(v))
}

async fn click(
    session: &mut Session,
    elem: Option<Elem>,
    point: Option<(f64, f64)>,
    deadline: Instant,
) -> Result<ToolOutput, ToolError> {
    let before = session.state().await.url;
    let (x, y, what, mut extra) = match (&elem, point) {
        (Some(elem), _) => {
            let v = match locate(session, elem).await? {
                Ok(v) => v,
                Err(msg) => return Ok(ToolOutput::error(msg)),
            };
            let num = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
            let desc = v.get("desc").and_then(Value::as_str).unwrap_or("element");
            if num("w") < 1.0 || num("h") < 1.0 {
                return Ok(ToolOutput::error(format!(
                    "{} {desc} is not visible (zero size); it cannot be clicked",
                    elem.label()
                )));
            }
            let mut extra = String::new();
            if v.get("disabled").and_then(Value::as_bool) == Some(true) {
                extra.push_str(" (note: the element is disabled)");
            }
            if let Some(cover) = v.get("covered_by").and_then(Value::as_str) {
                extra.push_str(&format!(
                    " (note: {cover} covers that point and may have received the click)"
                ));
            }
            (
                num("x"),
                num("y"),
                format!("{} {desc}", elem.label()),
                extra,
            )
        }
        (None, Some((x, y))) => {
            let v = session
                .eval(&scripts::point(x, y))
                .await
                .unwrap_or_default();
            let desc = v
                .get("desc")
                .and_then(Value::as_str)
                .map(|d| format!(" on {d}"))
                .unwrap_or_default();
            (x, y, format!("at ({x:.0}, {y:.0}){desc}"), String::new())
        }
        (None, None) => return Err(invalid("click needs 'ref', 'selector', or 'x' and 'y'")),
    };
    let mut events = session.conn.subscribe();
    mouse_click(session, x, y).await?;
    let settled = session.settle(&mut events, deadline).await;
    let st = session.state().await;
    extra.push_str(&after_action(&before, &settled, &st.url, &st.title));
    Ok(ToolOutput::ok(format!("Clicked {what}{extra}")))
}

async fn fill(
    session: &mut Session,
    elem: &Elem,
    text: &str,
    submit: bool,
    deadline: Instant,
) -> Result<ToolOutput, ToolError> {
    let before = session.state().await.url;
    let args = elem.script_args(Some(("text", json!(text))));
    let v = match session.eval(&scripts::fill_prepare(&args)).await {
        Ok(v) => v,
        Err(e) => return Ok(ToolOutput::error(format!("fill failed: {e}"))),
    };
    if let Some(e) = v.get("error").and_then(Value::as_str) {
        return Ok(ToolOutput::error(e.to_string()));
    }
    if v.get("found").and_then(Value::as_bool) != Some(true) {
        return Ok(ToolOutput::error(elem.not_found()));
    }
    let desc = v.get("desc").and_then(Value::as_str).unwrap_or("field");
    let what = format!("{} {desc}", elem.label());
    let mut out = match v.get("kind").and_then(Value::as_str).unwrap_or_default() {
        "disabled" => return Ok(ToolOutput::error(format!("{what} is disabled"))),
        "unfillable" => {
            let ty = v.get("type").and_then(Value::as_str).unwrap_or("element");
            return Ok(ToolOutput::error(format!(
                "{what} ({ty}) does not take text; use click for checkboxes, radios and buttons"
            )));
        }
        "select" => {
            if v.get("ok").and_then(Value::as_bool) != Some(true) {
                let options = v
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|o| {
                        o.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" | ")
                    })
                    .unwrap_or_default();
                return Ok(ToolOutput::error(format!(
                    "{what} has no option matching '{text}'. Options: {options}"
                )));
            }
            format!(
                "Selected \"{}\" in {what}",
                v.get("value").and_then(Value::as_str).unwrap_or(text)
            )
        }
        _ => {
            if !text.is_empty() {
                session
                    .page_call("Input.insertText", json!({"text": text}))
                    .await
                    .map_err(failed)?;
            }
            let done = session
                .eval(&scripts::fill_finish(&elem.script_args(None)))
                .await
                .unwrap_or_default();
            let mut msg = format!("Filled {what} with {} chars", text.chars().count());
            if let Some(value) = done.get("value").and_then(Value::as_str)
                && value != text
            {
                msg.push_str(&format!(
                    " (the field now contains \"{}\")",
                    truncate(value, 200, "long value")
                ));
            }
            msg
        }
    };
    if submit {
        let mut events = session.conn.subscribe();
        send_key(session, key_def("Enter").expect("Enter is a known key")).await?;
        out.push_str(" and pressed Enter");
        let settled = session.settle(&mut events, deadline).await;
        let st = session.state().await;
        out.push_str(&after_action(&before, &settled, &st.url, &st.title));
    }
    Ok(ToolOutput::ok(out))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct KeyDef {
    pub key: &'static str,
    pub code: &'static str,
    pub key_code: i64,
    pub text: Option<&'static str>,
}

pub(crate) fn key_def(name: &str) -> Option<KeyDef> {
    let k = |key, code, key_code, text| {
        Some(KeyDef {
            key,
            code,
            key_code,
            text,
        })
    };
    if name == " " {
        return k(" ", "Space", 32, Some(" "));
    }
    match name.trim().to_ascii_lowercase().as_str() {
        "enter" | "return" => k("Enter", "Enter", 13, Some("\r")),
        "tab" => k("Tab", "Tab", 9, None),
        "escape" | "esc" => k("Escape", "Escape", 27, None),
        "backspace" => k("Backspace", "Backspace", 8, None),
        "delete" | "del" => k("Delete", "Delete", 46, None),
        "arrowup" | "up" => k("ArrowUp", "ArrowUp", 38, None),
        "arrowdown" | "down" => k("ArrowDown", "ArrowDown", 40, None),
        "arrowleft" | "left" => k("ArrowLeft", "ArrowLeft", 37, None),
        "arrowright" | "right" => k("ArrowRight", "ArrowRight", 39, None),
        "pageup" => k("PageUp", "PageUp", 33, None),
        "pagedown" => k("PageDown", "PageDown", 34, None),
        "home" => k("Home", "Home", 36, None),
        "end" => k("End", "End", 35, None),
        "space" | "spacebar" => k(" ", "Space", 32, Some(" ")),
        _ => None,
    }
}

async fn send_key(session: &Session, def: KeyDef) -> Result<(), ToolError> {
    let mut down = json!({
        "type": if def.text.is_some() { "keyDown" } else { "rawKeyDown" },
        "key": def.key,
        "code": def.code,
        "windowsVirtualKeyCode": def.key_code,
        "nativeVirtualKeyCode": def.key_code,
    });
    if let Some(text) = def.text {
        down["text"] = json!(text);
        down["unmodifiedText"] = json!(text);
    }
    session
        .page_call("Input.dispatchKeyEvent", down)
        .await
        .map_err(failed)?;
    session
        .page_call(
            "Input.dispatchKeyEvent",
            json!({
                "type": "keyUp",
                "key": def.key,
                "code": def.code,
                "windowsVirtualKeyCode": def.key_code,
                "nativeVirtualKeyCode": def.key_code,
            }),
        )
        .await
        .map_err(failed)?;
    Ok(())
}

async fn press(
    session: &mut Session,
    key: &str,
    deadline: Instant,
) -> Result<ToolOutput, ToolError> {
    let Some(def) = key_def(key) else {
        return Err(invalid(format!(
            "unknown key '{key}'; use Enter, Tab, Escape, Backspace, Delete, ArrowUp, ArrowDown, \
             ArrowLeft, ArrowRight, PageUp, PageDown, Home, End or Space (type text with fill)"
        )));
    };
    let before = session.state().await.url;
    let mut events = session.conn.subscribe();
    send_key(session, def).await?;
    let settled = session.settle(&mut events, deadline).await;
    let st = session.state().await;
    let name = if def.key == " " { "Space" } else { def.key };
    Ok(ToolOutput::ok(format!(
        "Pressed {name}{}",
        after_action(&before, &settled, &st.url, &st.title)
    )))
}

async fn scroll(session: &mut Session, down: bool, amount: i64) -> Result<ToolOutput, ToolError> {
    let delta = if down { amount } else { -amount };
    let v = match session.eval(&scripts::scroll(delta)).await {
        Ok(v) => v,
        Err(e) => return Ok(ToolOutput::error(format!("scroll failed: {e}"))),
    };
    let n = |k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0);
    let dir = if down { "down" } else { "up" };
    let position = format!(
        "y={} of {} (viewport {})",
        n("y"),
        n("height"),
        n("viewport")
    );
    let text = if n("moved") == 0 {
        format!(
            "Did not scroll {dir}: already at the {} ({position})",
            if down { "bottom" } else { "top" }
        )
    } else if let Some(inner) = v.get("inner").and_then(Value::as_str) {
        format!("Scrolled {inner} {dir} by {}px", n("moved").abs())
    } else {
        format!("Scrolled {dir} {}px; now at {position}", n("moved").abs())
    };
    Ok(ToolOutput::ok(text))
}

async fn history(
    session: &mut Session,
    step: i64,
    deadline: Instant,
) -> Result<ToolOutput, ToolError> {
    let h = session
        .page_call("Page.getNavigationHistory", json!({}))
        .await
        .map_err(failed)?;
    let index = h.get("currentIndex").and_then(Value::as_i64).unwrap_or(0);
    let entries = h
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let target = index + step;
    let word = if step < 0 { "back" } else { "forward" };
    let Some(entry) = usize::try_from(target).ok().and_then(|i| entries.get(i)) else {
        return Ok(ToolOutput::error(format!(
            "cannot go {word}: no {} page in this tab's history",
            if step < 0 { "previous" } else { "next" }
        )));
    };
    let entry_id = entry.get("id").cloned().unwrap_or(json!(0));
    let want = entry
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut events = session.conn.subscribe();
    session
        .page_call("Page.navigateToHistoryEntry", json!({"entryId": entry_id}))
        .await
        .map_err(failed)?;
    // Back/forward may be served from the back-forward cache, which fires no
    // load event; so also accept "URL is the entry's and the page is ready".
    let cap = deadline
        .checked_sub(Duration::from_millis(500))
        .unwrap_or(deadline)
        .min(Instant::now() + Duration::from_secs(15));
    let mut timed_out = true;
    let poll = async {
        loop {
            let st = session.state().await;
            if st.url == want && st.ready == "complete" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    tokio::select! {
        loaded = session.wait_for_load(&mut events, cap, false) => { timed_out = !loaded; }
        _ = poll => { timed_out = false; }
        _ = tokio::time::sleep_until(cap) => {}
    }
    let st = session.state().await;
    let mut out = format!("Went {word} to {}", page_line(&st.url, &st.title));
    if timed_out {
        out.push_str("\n(the page had not finished loading; it may still be loading)");
    }
    Ok(ToolOutput::ok(out))
}

/// Answer the open dialog: accept (OK, leave the page, or submit a prompt
/// with `text`) or dismiss (Cancel, stay).
async fn dialog(
    session: &mut Session,
    accept: bool,
    text: Option<&str>,
    deadline: Instant,
) -> Result<ToolOutput, ToolError> {
    let Some(open) = session.dialogs.open() else {
        return Ok(ToolOutput::ok(
            "No dialog is open (it may have been answered or dismissed already).",
        ));
    };
    let mut params = json!({ "accept": accept });
    let mut extra = String::new();
    if open.kind == "prompt" && accept {
        let answer = text.unwrap_or(&open.default_prompt);
        params["promptText"] = json!(answer);
        extra = format!(" with \"{answer}\"");
    } else if text.is_some() {
        extra = " (text is only used to accept a prompt; it was ignored)".to_string();
    }
    let mut events = session.conn.subscribe();
    session
        .conn
        .call(
            "Page.handleJavaScriptDialog",
            params,
            Some(&open.session_id),
        )
        .await
        .map_err(failed)?;
    session.dialogs.answered(open.id);
    // Accepting a beforeunload (or a confirm in a form) may navigate.
    let settled = session.settle(&mut events, deadline).await;
    let st = session.state().await;
    let verb = if accept { "Accepted" } else { "Dismissed" };
    let message = if open.message.is_empty() {
        String::new()
    } else {
        format!(" \"{}\"", open.message.replace(['\r', '\n'], " "))
    };
    Ok(ToolOutput::ok(format!(
        "{verb} the {} dialog{message}{extra}{}",
        open.kind,
        after_action(&open.url, &settled, &st.url, &st.title)
    )))
}

async fn js(session: &mut Session, expression: &str) -> Result<ToolOutput, ToolError> {
    let result = session
        .page_call(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true,
                "userGesture": true,
            }),
        )
        .await;
    let result = match result {
        Ok(r) => r,
        Err(e) => return Ok(ToolOutput::error(format!("evaluation failed: {e}"))),
    };
    if let Some(details) = result.get("exceptionDetails") {
        return Ok(ToolOutput::error(format!(
            "JavaScript exception: {}",
            truncate(&exception_text(details), 2_000, "long message")
        )));
    }
    Ok(ToolOutput::ok(json_text(&remote_value(
        result.get("result").unwrap_or(&Value::Null),
    ))))
}

/// Create the missing parent directories of `requested`, each checked with
/// `resolve_for` before it is created (so no directory appears outside the
/// tool's reach). `..` is folded lexically first, so `a/../../x` creates
/// nothing on its way out; the final path is checked by the caller.
fn ensure_parents(ctx: &ToolContext, requested: &str) -> Result<(), ToolError> {
    let candidate = if Path::new(requested).is_absolute() {
        PathBuf::from(requested)
    } else {
        ctx.workspace.join(requested)
    };
    let mut normal = PathBuf::new();
    for comp in candidate.components() {
        match comp {
            Component::ParentDir => {
                normal.pop();
            }
            Component::CurDir => {}
            other => normal.push(other),
        }
    }
    let Some(parent) = normal.parent() else {
        return Ok(());
    };
    // Missing ancestors, outermost first.
    let missing: Vec<PathBuf> = parent
        .ancestors()
        .take_while(|p| !p.as_os_str().is_empty() && !p.exists())
        .map(Path::to_path_buf)
        .collect();
    for dir in missing.into_iter().rev() {
        let shown = dir.to_string_lossy().to_string();
        let resolved = oscar_tools::resolve_for(ctx, &shown)?;
        if oscar_tools::has_git_component(&resolved) {
            return Err(ToolError::Failed(
                "refusing to write inside .git: git configuration is executed by the host".into(),
            ));
        }
        if !resolved.exists() {
            std::fs::create_dir(&resolved).map_err(|e| {
                ToolError::Failed(format!("cannot create {}: {e}", resolved.display()))
            })?;
        }
    }
    Ok(())
}

async fn screenshot(
    session: &mut Session,
    path: Option<&str>,
    full_page: bool,
    ctx: &ToolContext,
) -> Result<ToolOutput, ToolError> {
    let requested = match path {
        Some(p) => p.to_string(),
        None => {
            let ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            format!("screenshots/{ms}.png")
        }
    };
    let lower = requested.to_ascii_lowercase();
    let format = if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "jpeg"
    } else if lower.ends_with(".webp") {
        "webp"
    } else {
        "png"
    };
    // Validate the destination before doing any work.
    ensure_parents(ctx, &requested)?;
    let resolved = oscar_tools::resolve_for(ctx, &requested)?;
    if oscar_tools::has_git_component(&resolved) {
        return Err(ToolError::Failed(
            "refusing to write inside .git: git configuration is executed by the host".into(),
        ));
    }

    let mut params = json!({"format": format});
    let mut note = String::new();
    if full_page {
        let metrics = session
            .page_call("Page.getLayoutMetrics", json!({}))
            .await
            .map_err(failed)?;
        let size = metrics
            .get("cssContentSize")
            .or_else(|| metrics.get("contentSize"))
            .cloned()
            .unwrap_or(Value::Null);
        let width = size.get("width").and_then(Value::as_f64).unwrap_or(1280.0);
        let mut height = size.get("height").and_then(Value::as_f64).unwrap_or(900.0);
        if height > MAX_SCREENSHOT_HEIGHT {
            note = format!(
                " (page is {height:.0}px tall; captured the first {MAX_SCREENSHOT_HEIGHT:.0}px)"
            );
            height = MAX_SCREENSHOT_HEIGHT;
        }
        params["captureBeyondViewport"] = json!(true);
        params["clip"] =
            json!({"x": 0, "y": 0, "width": width.ceil(), "height": height.ceil(), "scale": 1});
    }
    let shot = session
        .page_call("Page.captureScreenshot", params)
        .await
        .map_err(failed)?;
    let data = shot
        .get("data")
        .and_then(Value::as_str)
        .ok_or_else(|| failed("captureScreenshot returned no data"))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| failed(format!("screenshot data is not base64: {e}")))?;
    tokio::fs::write(&resolved, &bytes)
        .await
        .map_err(|e| ToolError::Failed(format!("write {}: {e}", resolved.display())))?;
    let saved = format!(
        "Saved {} screenshot to {} ({} bytes){note}",
        if full_page { "full-page" } else { "viewport" },
        resolved.display(),
        bytes.len()
    );
    // The model sees the screenshot too, unless it is known to be blind.
    if !ctx.vision.sends_images() {
        return Ok(ToolOutput::ok(saved));
    }
    Ok(
        match oscar_tools::image_prep::prepare(&bytes, Some(&resolved.display().to_string())) {
            Ok(prepared) => ToolOutput::ok(format!(
                "{saved}. The screenshot is attached ({}).",
                prepared.describe()
            ))
            .with_image(prepared.image),
            Err(why) => ToolOutput::ok(format!("{saved}. (Not attached: {why}.)")),
        },
    )
}

async fn cdp(
    session: &mut Session,
    method: &str,
    params: Value,
    allow_private: bool,
) -> Result<ToolOutput, ToolError> {
    // Apply the URL policy to the two obvious navigation commands. This is
    // a courtesy, not a boundary: `js` and other CDP methods can navigate too.
    if matches!(method, "Page.navigate" | "Target.createTarget")
        && let Some(url) = params.get("url").and_then(Value::as_str)
        && let Err(e) = check_url(url, allow_private).await
    {
        return Ok(ToolOutput::error(e));
    }
    match session.page_call(method, params).await {
        Ok(result) => Ok(ToolOutput::ok(json_text(&result))),
        Err(e) => Ok(ToolOutput::error(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_actions() {
        let (a, t) = parse(&json!({"action": "open", "url": "https://example.com"})).unwrap();
        assert_eq!(
            a,
            Action::Open {
                url: "https://example.com".into()
            }
        );
        assert_eq!(t, Duration::from_secs(30));
        let (_, t) = parse(&json!({"action": "snapshot", "timeout_s": 500})).unwrap();
        assert_eq!(t, Duration::from_secs(120));
        let (a, _) = parse(&json!({"action": "click", "ref": "[4]"})).unwrap();
        assert_eq!(
            a,
            Action::Click {
                elem: Some(Elem::Ref(4)),
                point: None
            }
        );
        let (a, _) = parse(&json!({"action": "click", "x": 10, "y": 20.5})).unwrap();
        assert_eq!(
            a,
            Action::Click {
                elem: None,
                point: Some((10.0, 20.5))
            }
        );
        let (a, _) = parse(
            &json!({"action": "fill", "selector": "#q", "text": "hi", "submit": true, "ref": null}),
        )
        .unwrap();
        assert_eq!(
            a,
            Action::Fill {
                elem: Elem::Selector("#q".into()),
                text: "hi".into(),
                submit: true
            }
        );
        let (a, _) = parse(&json!({"action": "scroll", "direction": "up"})).unwrap();
        assert_eq!(
            a,
            Action::Scroll {
                down: false,
                amount: 800
            }
        );
        let (a, _) = parse(&json!({"action": "text"})).unwrap();
        assert_eq!(
            a,
            Action::Text {
                selector: None,
                max_chars: 12_000
            }
        );
    }

    #[test]
    fn rejects_bad_arguments() {
        for bad in [
            json!({"action": "open"}),
            json!({"action": "click"}),
            json!({"action": "click", "x": 3}),
            json!({"action": "click", "ref": 0}),
            json!({"action": "fill", "ref": 1}),
            json!({"action": "scroll", "direction": "left"}),
            json!({"action": "js"}),
            json!({"action": "cdp", "method": "Page.reload", "params": [1]}),
            json!({"action": "dance"}),
            json!({}),
        ] {
            assert!(
                matches!(parse(&bad), Err(ToolError::InvalidArgs { .. })),
                "{bad}"
            );
        }
    }

    #[test]
    fn keys() {
        assert_eq!(key_def("enter").unwrap().key_code, 13);
        assert_eq!(key_def("Enter").unwrap().text, Some("\r"));
        assert_eq!(key_def("ArrowDown").unwrap().code, "ArrowDown");
        assert_eq!(key_def("Space").unwrap().key, " ");
        assert_eq!(key_def("PageDown").unwrap().key_code, 34);
        assert!(key_def("F13").is_none());
    }

    #[test]
    fn snapshot_format() {
        let v = json!({
            "url": "https://example.com/", "title": "Example", "text": "Hello",
            "total": 4,
            "items": [
                {"ref": 1, "role": "textbox", "name": "Email", "tag": "input", "value": "a@b.c"},
                {"ref": 2, "role": "checkbox", "name": "Remember", "tag": "input", "checked": true},
                {"ref": 3, "role": "link", "name": "Docs", "tag": "a", "href": "https://example.com/docs"}
            ],
            "scroll": {"y": 0, "height": 2000, "viewport": 900}
        });
        let out = format_snapshot(&v);
        assert!(out.contains("URL: https://example.com/"));
        assert!(
            out.contains("[1] textbox \"Email\" value=\"a@b.c\""),
            "{out}"
        );
        assert!(out.contains("[2] checkbox \"Remember\" (checked)"), "{out}");
        assert!(
            out.contains("[3] link \"Docs\" -> https://example.com/docs"),
            "{out}"
        );
        assert!(out.contains("1 more not listed"), "{out}");
        assert!(out.contains("Scroll: y=0 of 2000"), "{out}");
    }

    #[test]
    fn truncation_note() {
        assert_eq!(truncate("abc", 5, "x"), "abc");
        let t = truncate("abcdef", 3, "narrow it");
        assert!(t.starts_with("abc\n"));
        assert!(t.contains("showing 3 of 6 chars; narrow it"));
    }
}
