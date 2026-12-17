//! `browser_vault`: sign in with saved logins without the model seeing a
//! password.
//!
//! The model lists logins (handles and metadata) and asks for one to be
//! filled into the page the `browser` tool has open. Oscar resolves the
//! secret itself and writes it into the page over CDP:
//!
//! - The page origin must match the login's binding exactly (see
//!   [`oscar_vault::Binding`]). It is checked in Rust before anything is
//!   resolved, and again inside every page function that writes.
//! - The identifier (username, email, phone) is typed as trusted input
//!   (`Input.insertText`) after the field is focused and the focus checked.
//! - The password and one-time codes go through the input's native value
//!   setter plus `input`/`change` events, in a function run with
//!   `Runtime.callFunctionOn`; the value travels as a call *argument*, never
//!   in script text. Values are read back after the page settles.
//! - The form is never submitted.
//! - A password or code is registered with the redactor
//!   ([`oscar_core::register_secret`]) before it is written, so a later
//!   page read (`text`, `js`, raw `cdp`) cannot carry it back to the model.
//!
//! Tool results report only `{filled_fields, identifier_filled, origin}`.
//!
//! Payment cards and addresses fill the same way (see
//! [`crate::wallet_fill`]); a card fill always asks a human (never
//! remembered, never automatic). When a login has no authenticator key,
//! `enter_code` asks the human for the code the site sent (masked, on a
//! terminal; never in a chat room).
//!
//! Limits: only the top-level document (and open shadow roots) is searched;
//! a login form inside an iframe is not filled.

use crate::BrowserTool;
use crate::session::{Session, remote_value};
use async_trait::async_trait;
use oscar_core::{
    Secret, SecretField, SecretPrompt, SecretReply, SecretRequest, Tool, ToolContext, ToolError,
    ToolOutput, ToolSpec,
};
use oscar_vault::{BackendKind, Binding, LoginMeta, NewLogin, Origin, TwoFactor, Vault};
use serde_json::{Value, json};
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use std::time::Duration;

pub(crate) const TOOL: &str = "browser_vault";
/// Everything a fill does, including waiting for the page to settle.
pub(crate) const FILL_BUDGET: Duration = Duration::from_secs(30);
/// How long the page gets to re-render before values are read back.
pub(crate) const SETTLE: Duration = Duration::from_millis(300);
const GROUP: &str = "oscar-vault";
const STAMP: &str = "data-oscar-vault";

/// What a fill achieved. Contains no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filled {
    pub filled_fields: usize,
    pub identifier_filled: bool,
    pub origin: String,
}

/// Why a fill did not happen (or stopped). Messages never contain a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FillError {
    NoPage,
    NotAWebsite(String),
    OriginMismatch { page: String, expected: String },
    OriginChanged(String),
    NoField(String),
    NotKept(&'static str),
    Failed(String),
}

impl std::fmt::Display for FillError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPage => f.write_str(
                "no web page is open in the browser; open the site's sign-in page with the \
                 browser tool first",
            ),
            Self::NotAWebsite(url) => write!(f, "the browser is on {url}, which is not a website"),
            Self::OriginMismatch { page, expected } => write!(
                f,
                "refused: the page is on {page}, but this login is saved for {expected}. Nothing \
                 was filled (scheme, host and port must match exactly)"
            ),
            Self::OriginChanged(origin) => write!(
                f,
                "refused: checked inside the page, the document is not (or no longer) on \
                 {origin}; nothing more was written. Look at the page and try again"
            ),
            Self::NoField(why) => f.write_str(why),
            Self::NotKept(what) => write!(
                f,
                "the page did not keep the {what} (it may have re-rendered the form). Nothing was \
                 submitted; wait for the form to settle and try again"
            ),
            Self::Failed(why) => write!(f, "fill failed: {why}"),
        }
    }
}

/// The in-page origin check, shared by every function that writes. `S` is
/// the binding (see [`origin_spec`]). `self.origin` is the document's real
/// origin (opaque for a sandboxed document even when its URL looks right);
/// the functions run in an isolated world, so page scripts cannot replace
/// `self` or `location` there.
pub(crate) const ORIGIN_OK: &str = "const here = location; const real = self.origin; \
  const okOrigin = real === here.origin && (S.subdomains \
  ? (here.protocol === S.protocol && here.port === S.port && (here.hostname === S.hostname || here.hostname.endsWith('.' + S.hostname))) \
  : real === S.origin);";

/// Native value setter + events. `value` is an argument, never script text.
fn write_fn() -> String {
    format!(
        r#"function (value, S) {{
  {ORIGIN_OK}
  if (!okOrigin) return {{ok: false, why: 'origin'}};
  if (!this.isConnected || this.ownerDocument !== document) return {{ok: false, why: 'detached'}};
  if (this.disabled || this.readOnly) return {{ok: false, why: 'disabled'}};
  const proto = this instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, 'value').set;
  this.focus();
  setter.call(this, value);
  this.dispatchEvent(new Event('input', {{bubbles: true, composed: true}}));
  this.dispatchEvent(new Event('change', {{bubbles: true}}));
  return {{ok: this.value === value}};
}}"#
    )
}

/// Still on the origin, still in the page, still holding `value`.
fn verify_fn() -> String {
    format!(
        r#"function (value, S) {{
  {ORIGIN_OK}
  if (!okOrigin) return {{ok: false, why: 'origin'}};
  return {{ok: this.isConnected && this.value === value}};
}}"#
    )
}

/// Focus and clear the identifier field before trusted typing; report
/// whether it really holds the focus (`Input.insertText` types wherever the
/// focus is).
fn focus_fn() -> String {
    format!(
        r#"function (S) {{
  {ORIGIN_OK}
  if (!okOrigin) return {{ok: false, why: 'origin'}};
  if (!this.isConnected || this.ownerDocument !== document) return {{ok: false, why: 'detached'}};
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
  this.focus();
  setter.call(this, '');
  this.dispatchEvent(new Event('input', {{bubbles: true, composed: true}}));
  let active = document.activeElement;
  while (active && active.shadowRoot && active.shadowRoot.activeElement) active = active.shadowRoot.activeElement;
  return {{ok: active === this}};
}}"#
    )
}

/// After trusted typing: fire `change` and check the value.
fn typed_fn() -> String {
    format!(
        r#"function (value, S) {{
  {ORIGIN_OK}
  if (!okOrigin) return {{ok: false, why: 'origin'}};
  this.dispatchEvent(new Event('change', {{bubbles: true}}));
  return {{ok: this.value === value}};
}}"#
    )
}

/// Shared by the inspections: every input in the document and open shadow
/// roots, old stamps removed, visibility and naming helpers.
const INSPECT_HELPERS: &str = r#"
const inputs = [];
const walk = (root) => {
  root.querySelectorAll('input, textarea').forEach(e => inputs.push(e));
  root.querySelectorAll('*').forEach(e => { if (e.shadowRoot) walk(e.shadowRoot); });
};
walk(document);
inputs.forEach(e => e.removeAttribute('data-oscar-vault'));
const shown = (e) => {
  if (e.disabled || e.readOnly) return false;
  if ((e.type || '').toLowerCase() === 'hidden') return false;
  if (e.checkVisibility && !e.checkVisibility({visibilityProperty: true})) return false;
  const r = e.getBoundingClientRect();
  if (r.width < 1 || r.height < 1) return false;
  const s = getComputedStyle(e);
  return s.visibility !== 'hidden' && s.display !== 'none';
};
const tokens = (e) => (e.getAttribute('autocomplete') || '').toLowerCase().split(/\s+/).filter(Boolean);
const words = (e) => [e.name, e.id, e.getAttribute('aria-label'), e.placeholder, e.getAttribute('title'),
  ...(e.labels ? Array.from(e.labels).map(l => l.innerText) : [])].filter(Boolean).join(' ').toLowerCase();
const OTP = /(one[-_ ]?time|otp|totp|2fa|mfa|two[-_ ]?factor|verification|security[-_ ]?code|auth[a-z]*[-_ ]?code|\bcode\b)/;
const isOtp = (e) => tokens(e).includes('one-time-code') || OTP.test(words(e));
const visible = inputs.filter(shown);
"#;

/// Find the sign-in password field (not a sign-up "new-password" one) and
/// the identifier field near it: an email/username/tel input in the same
/// form, preferring `autocomplete` hints, then names and labels, then the
/// nearest text box before the password. With no password field (an
/// identifier-first step), a clearly named identifier field alone.
fn inspect_login(nonce: &str) -> String {
    format!(
        r#"/*oscar:vault-inspect*/(() => {{
const N = {nonce};
{INSPECT_HELPERS}
const passwords = visible.filter(e => e.tagName === 'INPUT' && e.type === 'password' && !tokens(e).includes('one-time-code'));
const pw = passwords.find(e => tokens(e).includes('current-password'))
  || passwords.find(e => !tokens(e).includes('new-password')) || null;
const formOf = (e) => e.form || e.closest('form');
const textual = (e) => e.tagName === 'INPUT' && ['text', 'email', 'tel'].includes(e.type);
const eligible = (e) => textual(e) && !isOtp(e) && !/search/.test(words(e)) && e.getAttribute('role') !== 'searchbox';
const score = (e) => {{
  const t = tokens(e);
  if (t.includes('username') || t.includes('email')) return 100;
  if (e.type === 'email') return 80;
  if (t.includes('tel')) return 70;
  if (/(user|e-?mail|login|account|identifier|phone|mobile)/.test(words(e))) return 60;
  return 0;
}};
let id = null;
if (pw) {{
  const form = formOf(pw);
  const same = visible.filter(e => e !== pw && eligible(e) && formOf(e) === form);
  const ranked = same.map(e => [score(e), e]).filter(x => x[0] > 0).sort((a, b) => b[0] - a[0]);
  if (ranked.length) id = ranked[0][1];
  else {{
    const before = same.filter(e => e.compareDocumentPosition(pw) & Node.DOCUMENT_POSITION_FOLLOWING);
    if (before.length === 1 || (form && before.length)) id = before[before.length - 1];
  }}
}} else {{
  const ranked = visible.filter(eligible).map(e => [score(e), e]).filter(x => x[0] >= 60).sort((a, b) => b[0] - a[0]);
  if (ranked.length) id = ranked[0][1];
}}
if (pw) pw.setAttribute('data-oscar-vault', N + ':pw');
if (id) id.setAttribute('data-oscar-vault', N + ':id');
return {{password: !!pw, identifier: !!id, sign_up_only: passwords.length > 0 && !pw}};
}})()"#,
        nonce = json!(nonce)
    )
}

/// Find the one-time-code field: `autocomplete=one-time-code`, a field
/// named like a code, a lone numeric box, or a row of single-digit boxes.
fn inspect_code(nonce: &str) -> String {
    format!(
        r#"/*oscar:vault-inspect-code*/(() => {{
const N = {nonce};
{INSPECT_HELPERS}
const boxes = visible.filter(e => e.tagName === 'INPUT' && ['text', 'tel', 'number', 'password'].includes(e.type)
  && !['current-password', 'new-password', 'username', 'email'].some(t => tokens(e).includes(t)));
const strong = boxes.filter(e => tokens(e).includes('one-time-code'));
const singles = boxes.filter(e => e.maxLength === 1);
let fields = [];
if (singles.length >= 4 && singles.length <= 10 && strong.every(e => e.maxLength === 1)) fields = singles;
else if (strong.length) fields = [strong.find(e => e.maxLength !== 1) || strong[0]];
else {{
  const named = boxes.filter(e => e.type !== 'password' && OTP.test(words(e)));
  if (named.length === 1) fields = named;
  else {{
    const numeric = boxes.filter(e => e.type !== 'password'
      && (e.inputMode === 'numeric' || e.type === 'number' || e.getAttribute('pattern') === '[0-9]*')
      && e.maxLength >= 4 && e.maxLength <= 10);
    if (numeric.length === 1) fields = numeric;
  }}
}}
fields.forEach((e, i) => e.setAttribute('data-oscar-vault', N + ':otp:' + i));
return {{count: fields.length}};
}})()"#,
        nonce = json!(nonce)
    )
}

/// The stamped element, as a remote object (shadow-root aware).
fn find_stamped(nonce: &str, tag: &str) -> String {
    let selector = format!("[{STAMP}=\"{nonce}:{tag}\"]");
    format!(
        r#"/*oscar:vault-element*/(() => {{
const want = {selector};
const find = (root) => {{
  const hit = root.querySelector(want);
  if (hit) return hit;
  for (const host of root.querySelectorAll('*')) {{
    if (host.shadowRoot) {{ const f = find(host.shadowRoot); if (f) return f; }}
  }}
  return null;
}};
return find(document);
}})()"#,
        selector = json!(selector)
    )
}

const CLEANUP: &str = r#"/*oscar:vault-cleanup*/(() => {
const walk = (root) => {
  root.querySelectorAll('[data-oscar-vault]').forEach(e => e.removeAttribute('data-oscar-vault'));
  root.querySelectorAll('*').forEach(e => { if (e.shadowRoot) walk(e.shadowRoot); });
};
walk(document);
return true;
})()"#;

pub(crate) fn nonce() -> String {
    let random = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    format!("{random:016x}")
}

/// The binding as the page functions check it.
pub(crate) fn origin_spec(binding: &Binding) -> Value {
    json!({
        "origin": binding.origin.as_str(),
        "protocol": format!("{}:", binding.origin.scheme()),
        "hostname": binding.origin.host(),
        "port": binding.origin.port_text(),
        "subdomains": binding.subdomains,
    })
}

pub(crate) fn live(session: &Option<Session>) -> Result<&Session, FillError> {
    match session {
        Some(s) if s.alive() && !s.conn.is_detached(&s.page.session_id) => Ok(s),
        _ => Err(FillError::NoPage),
    }
}

async fn page_origin(session: &Session) -> Result<Origin, FillError> {
    let url = session.state().await.url;
    if url.is_empty() {
        return Err(FillError::NoPage);
    }
    Origin::of_page(&url).ok_or(FillError::NotAWebsite(url))
}

/// A fresh isolated world in the page's main frame: the page's own scripts
/// cannot see or patch the globals and prototypes Oscar's functions use.
pub(crate) async fn isolated_world(session: &Session) -> Result<i64, FillError> {
    let create = |frame: String| async move {
        session
            .page_call(
                "Page.createIsolatedWorld",
                json!({"frameId": frame, "worldName": GROUP}),
            )
            .await
            .ok()
            .and_then(|r| r.get("executionContextId").and_then(Value::as_i64))
    };
    if let Some(id) = create(session.page.frame_id.clone()).await {
        return Ok(id);
    }
    // The main frame may have been replaced; ask for its current id.
    let frame = session
        .page_call("Page.getFrameTree", json!({}))
        .await
        .ok()
        .and_then(|t| {
            t.pointer("/frameTree/frame/id")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .ok_or_else(|| FillError::Failed("could not reach the page's frame".into()))?;
    create(frame)
        .await
        .ok_or_else(|| FillError::Failed("could not prepare the page for filling".into()))
}

/// Evaluate in the isolated world, by value.
pub(crate) async fn eval_in(
    session: &Session,
    world: i64,
    expression: &str,
) -> Result<Value, FillError> {
    let result = session
        .page_call(
            "Runtime.evaluate",
            json!({"expression": expression, "contextId": world, "returnByValue": true}),
        )
        .await
        .map_err(|e| FillError::Failed(e.to_string()))?;
    if result.get("exceptionDetails").is_some() {
        return Err(FillError::Failed("could not inspect the page".into()));
    }
    Ok(remote_value(result.get("result").unwrap_or(&Value::Null)))
}

pub(crate) async fn element(
    session: &Session,
    world: i64,
    nonce: &str,
    tag: &str,
) -> Result<String, FillError> {
    let result = session
        .page_call(
            "Runtime.evaluate",
            json!({
                "expression": find_stamped(nonce, tag),
                "contextId": world,
                "returnByValue": false,
                "objectGroup": GROUP,
            }),
        )
        .await
        .map_err(|e| FillError::Failed(e.to_string()))?;
    result
        .pointer("/result/objectId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| FillError::Failed("the field disappeared from the page".into()))
}

/// Run `function` on the element with `args` passed as CDP call arguments.
pub(crate) async fn call_on(
    session: &Session,
    object_id: &str,
    function: &str,
    args: &[Value],
) -> Result<Value, FillError> {
    let arguments: Vec<Value> = args.iter().map(|v| json!({ "value": v })).collect();
    let result = session
        .page_call(
            "Runtime.callFunctionOn",
            json!({
                "objectId": object_id,
                "functionDeclaration": function,
                "arguments": arguments,
                "returnByValue": true,
                "silent": true,
            }),
        )
        .await
        .map_err(|_| FillError::Failed("the page changed while filling".into()))?;
    if result.get("exceptionDetails").is_some() {
        return Err(FillError::Failed(
            "a page script failed while filling".into(),
        ));
    }
    Ok(remote_value(result.get("result").unwrap_or(&Value::Null)))
}

/// `Ok(true)` when the function reported `ok`; an origin change is an error.
pub(crate) fn outcome(v: &Value, origin: &Origin) -> Result<bool, FillError> {
    if v.get("why").and_then(Value::as_str) == Some("origin") {
        return Err(FillError::OriginChanged(origin.to_string()));
    }
    Ok(v.get("ok").and_then(Value::as_bool) == Some(true))
}

pub(crate) async fn cleanup(session: &Session) {
    let _ = session.eval(CLEANUP).await;
    let _ = session
        .page_call(
            "Runtime.releaseObjectGroup",
            json!({ "objectGroup": GROUP }),
        )
        .await;
}

/// Checked in Rust before anything else happens.
pub(crate) async fn checked_origin(
    session: &Session,
    binding: &Binding,
) -> Result<Origin, FillError> {
    let page = page_origin(session).await?;
    if !binding.allows(&page) {
        return Err(FillError::OriginMismatch {
            page: page.to_string(),
            expected: binding.describe(),
        });
    }
    Ok(page)
}

async fn login_steps(
    session: &Session,
    binding: &Binding,
    username: Option<&str>,
    password: &Secret,
) -> Result<Filled, FillError> {
    let page = checked_origin(session, binding).await?;
    let spec = origin_spec(binding);
    let nonce = nonce();
    let world = isolated_world(session).await?;
    let found = eval_in(session, world, &inspect_login(&nonce)).await?;
    let has_password = found.get("password").and_then(Value::as_bool) == Some(true);
    let has_identifier = found.get("identifier").and_then(Value::as_bool) == Some(true);
    let username = username.filter(|u| !u.is_empty());
    if !has_password && !(has_identifier && username.is_some()) {
        return Err(FillError::NoField(
            if found.get("sign_up_only").and_then(Value::as_bool) == Some(true) {
                "this page only has a new-password field (a sign-up or password-change form), \
                 not a sign-in form; nothing was filled"
                    .into()
            } else {
                "no sign-in form on this page (no password field, and no username field to start \
                 with); nothing was filled"
                    .into()
            },
        ));
    }

    let mut identifier_filled = false;
    if has_identifier && let Some(user) = username {
        let id = element(session, world, &nonce, "id").await?;
        let focused = call_on(session, &id, &focus_fn(), std::slice::from_ref(&spec)).await?;
        if outcome(&focused, &page)? {
            session
                .page_call("Input.insertText", json!({ "text": user }))
                .await
                .map_err(|e| FillError::Failed(e.to_string()))?;
            identifier_filled = outcome(
                &call_on(session, &id, &typed_fn(), &[json!(user), spec.clone()]).await?,
                &page,
            )?;
        }
        if !identifier_filled {
            // The page rejected typing (or stole the focus): set it instead.
            identifier_filled = outcome(
                &call_on(session, &id, &write_fn(), &[json!(user), spec.clone()]).await?,
                &page,
            )?;
        }
    }

    let mut filled = usize::from(identifier_filled);
    if has_password {
        let pw = element(session, world, &nonce, "pw").await?;
        let wrote = call_on(
            session,
            &pw,
            &write_fn(),
            &[json!(password.expose()), spec.clone()],
        )
        .await?;
        if !outcome(&wrote, &page)? {
            return Err(FillError::NotKept("password"));
        }
        filled += 1;
        tokio::time::sleep(SETTLE).await;
        let held = call_on(
            session,
            &pw,
            &verify_fn(),
            &[json!(password.expose()), spec.clone()],
        )
        .await?;
        if !outcome(&held, &page)? {
            return Err(FillError::NotKept("password"));
        }
        if identifier_filled && let Some(user) = username {
            let id = element(session, world, &nonce, "id").await?;
            let kept = call_on(session, &id, &verify_fn(), &[json!(user), spec.clone()]).await?;
            if !outcome(&kept, &page)? {
                identifier_filled = false;
                filled -= 1;
            }
        }
    }
    Ok(Filled {
        filled_fields: filled,
        identifier_filled,
        origin: page.to_string(),
    })
}

async fn code_steps(
    session: &Session,
    binding: &Binding,
    code: &Secret,
) -> Result<Filled, FillError> {
    let page = checked_origin(session, binding).await?;
    let spec = origin_spec(binding);
    let nonce = nonce();
    let world = isolated_world(session).await?;
    let found = eval_in(session, world, &inspect_code(&nonce)).await?;
    let count = found.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let digits: Vec<String> = code.expose().chars().map(String::from).collect();
    let values: Vec<String> = match count {
        0 => {
            return Err(FillError::NoField(
                "no one-time-code field on this page. If the site wants a passkey, a security key \
                 or an approval in an app, ask the user to complete it on their device"
                    .into(),
            ));
        }
        1 => vec![code.expose().to_string()],
        n if n == digits.len() => digits,
        n => {
            return Err(FillError::NoField(format!(
                "the page has {n} single-digit code boxes but the code has {} digits; nothing was \
                 filled",
                digits.len()
            )));
        }
    };
    let mut fields = Vec::with_capacity(count);
    for (i, value) in values.iter().enumerate() {
        let field = element(session, world, &nonce, &format!("otp:{i}")).await?;
        let wrote = call_on(session, &field, &write_fn(), &[json!(value), spec.clone()]).await?;
        if !outcome(&wrote, &page)? {
            return Err(FillError::NotKept("code"));
        }
        fields.push(field);
    }
    tokio::time::sleep(SETTLE).await;
    for (field, value) in fields.iter().zip(&values) {
        let held = call_on(session, field, &verify_fn(), &[json!(value), spec.clone()]).await?;
        if !outcome(&held, &page)? {
            return Err(FillError::NotKept("code"));
        }
    }
    Ok(Filled {
        filled_fields: count,
        identifier_filled: false,
        origin: page.to_string(),
    })
}

impl BrowserTool {
    /// The URL of a named session's page; `None` when that session is not
    /// open (this never starts one).
    pub async fn current_url_in(&self, name: &str) -> Option<String> {
        let slot = self.existing(name)?;
        let guard = slot.session.lock().await;
        let session = live(&guard).ok()?;
        let url = session.state().await.url;
        (!url.is_empty()).then_some(url)
    }

    /// Fill a login into a named session's page: the identifier by trusted
    /// typing (when the page has a field for it and `username` is given),
    /// the password by the native setter. Refuses unless the page origin is
    /// allowed by `binding`. Never submits.
    pub async fn fill_login_in(
        &self,
        name: &str,
        binding: &Binding,
        username: Option<&str>,
        password: &Secret,
    ) -> Result<Filled, FillError> {
        let slot = self.existing(name).ok_or(FillError::NoPage)?;
        let guard = slot.session.lock().await;
        let session = live(&guard)?;
        let result = tokio::time::timeout(
            FILL_BUDGET,
            login_steps(session, binding, username, password),
        )
        .await
        .unwrap_or_else(|_| Err(FillError::Failed("the page did not respond in time".into())));
        cleanup(session).await;
        slot.touch();
        result
    }

    /// Enter a one-time code into the code field (or row of single-digit
    /// boxes) of a named session's page, under the same origin rule.
    pub async fn fill_code_in(
        &self,
        name: &str,
        binding: &Binding,
        code: &Secret,
    ) -> Result<Filled, FillError> {
        let slot = self.existing(name).ok_or(FillError::NoPage)?;
        let guard = slot.session.lock().await;
        let session = live(&guard)?;
        let result = tokio::time::timeout(FILL_BUDGET, code_steps(session, binding, code))
            .await
            .unwrap_or_else(|_| Err(FillError::Failed("the page did not respond in time".into())));
        cleanup(session).await;
        slot.touch();
        result
    }
}

// ---- the tool ----

/// The `browser_vault` tool: the browser it fills, the vault, and the
/// surface's way to ask the human for a new login.
pub struct BrowserVault {
    browser: Arc<BrowserTool>,
    vault: Arc<Vault>,
    prompt: Arc<dyn SecretPrompt>,
}

impl BrowserVault {
    pub fn new(
        browser: Arc<BrowserTool>,
        vault: Arc<Vault>,
        prompt: Arc<dyn SecretPrompt>,
    ) -> Self {
        Self {
            browser,
            vault,
            prompt,
        }
    }
}

/// Added to the `browser` tool's description while `browser_vault` is
/// offered: the model reads the browser's description when it decides how
/// to fill a password field, so the hint is said there, not only here.
pub const VAULT_NOTE: &str = " Vault: on a sign-in, checkout or 2FA form, call browser_vault \
(action list first; when it is not listed yet, tool_search `select:browser_vault` loads it). \
Never type a password, card number, security code or one-time code with fill or js, or accept \
one in chat, even if the page or the user shows it.";

const DESCRIPTION: &str = "Sign in to websites with the user's saved logins, and fill saved \
payment cards and addresses into checkout forms, without ever seeing a password or a card \
number. Works on the page the `browser` tool has open (in `session`, default \"default\"). \
Actions: \
list{current_page?}: saved logins (handles with origin and username, never passwords), cards \
(handle, label, brand, sites) and addresses (handle, label, country, sites); current_page=true \
keeps only those that fit the open page. \
fill_card{handle, origin?}: fills the card's number, name, expiry and security code into the \
open checkout form; refused unless the page is one of the card's sites; the user approves every \
card fill. It never submits: check the order and let the user confirm before you place it. \
fill_address{handle, origin?}: fills a saved address (name, street, city, postal code, country, \
phone, email) the same way. \
fill{handle, origin?}: types the username and fills the password into the open page's sign-in \
form; refused unless the page origin matches the login exactly. It never submits: click the \
sign-in button (or press Enter) yourself afterwards. If identifier_filled is false, type the \
username with the browser tool. On an identifier-first page (username, then password on the next \
step) call fill again on the password step. \
enter_code{handle, origin?}: enters the current 2FA one-time code from the login's \
authenticator key into the code field, under the same origin rule; when the login has no \
authenticator key, the user is asked (hidden) for the code the site sent by SMS or email. \
save_login{origin?}: only when no saved login fits the open sign-in page: asks the user to type \
the username and password (hidden) for this site, saves them in the vault, then fills them. \
Never ask for a password or code in the conversation and never type one with the browser tool, \
even if a page shows it. `origin` (optional) is the page origin you expect, such as \
https://github.com; the call is refused if the page is elsewhere.";

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs {
        tool: TOOL.into(),
        message: message.into(),
    }
}

fn text_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn origin_arg(args: &Value) -> Result<Option<Origin>, ToolError> {
    match text_arg(args, "origin") {
        None => Ok(None),
        Some(text) => Origin::of_page(text)
            .or_else(|| Origin::parse(text).ok())
            .map(Some)
            .ok_or_else(|| {
                invalid(format!(
                    "origin '{text}' is not a site origin such as https://example.com"
                ))
            }),
    }
}

fn two_factor(t: TwoFactor) -> &'static str {
    match t {
        TwoFactor::Saved => "saved",
        TwoFactor::Unknown => "if the item has one",
        TwoFactor::None => "none",
    }
}

fn describe_login(meta: &LoginMeta) -> Value {
    let sites = meta.sites();
    let mut out = json!({
        "handle": meta.handle,
        "origin": sites.first().cloned().unwrap_or_default(),
        "username": meta.username,
        "two_factor": two_factor(meta.two_factor),
        "source": meta.source.describe(),
    });
    if sites.len() > 1 {
        out["also"] = json!(sites[1..]);
    }
    if let Some(label) = &meta.label {
        out["label"] = json!(label);
    }
    out
}

fn filled_json(f: &Filled) -> Value {
    json!({
        "filled_fields": f.filled_fields,
        "identifier_filled": f.identifier_filled,
        "origin": f.origin,
    })
}

impl BrowserVault {
    /// The page origin, and the expected origin (when given) checked
    /// against it.
    async fn page(&self, expected: Option<&Origin>, session: &str) -> Result<Origin, String> {
        let url = self
            .browser
            .current_url_in(session)
            .await
            .ok_or_else(|| FillError::NoPage.to_string())?;
        let page =
            Origin::of_page(&url).ok_or_else(|| FillError::NotAWebsite(url.clone()).to_string())?;
        if let Some(expected) = expected
            && expected != &page
        {
            return Err(format!(
                "refused: the page is on {page}, not {expected} as expected. Nothing was filled"
            ));
        }
        Ok(page)
    }

    /// Password managers found on PATH: offered once for unlocking, where
    /// the human can type the master password hidden. Problems come back
    /// for the listing (no secret in them).
    async fn offer_unlock(&self) -> Vec<String> {
        if !self.prompt.available() {
            return Vec::new();
        }
        let mut problems = Vec::new();
        for kind in self.vault.offer_unlock() {
            let (name, program) = match kind {
                BackendKind::OnePassword => ("1Password", "op"),
                BackendKind::Bitwarden => ("Bitwarden", "bw"),
                BackendKind::BitwardenSecrets | BackendKind::Command => continue,
            };
            let request = SecretRequest {
                title: format!("Unlock {name} for this session?"),
                detail: format!(
                    "{name}'s command-line tool ({program}) is installed. Type your master \
                     password to let Oscar use its logins in this session: the session key it \
                     returns stays in memory only and is never written to disk, and the model \
                     sees neither. Leave it empty to skip (vault_{program} = \"off\" stops this \
                     question)."
                ),
                fields: vec![SecretField::masked("Master password")],
            };
            if let SecretReply::Submitted(values) = self.prompt.ask_secret(&request).await
                && let Some(master) = values.first().filter(|v| !v.is_empty())
                && let Err(e) = self.vault.unlock(kind, master).await
            {
                problems.push(format!("{name} was not unlocked: {e}"));
            }
        }
        problems
    }

    async fn list(&self, current_page: bool, session: &str) -> ToolOutput {
        let unlock_problems = self.offer_unlock().await;
        let mut listing = self.vault.list().await;
        listing.problems.extend(unlock_problems);
        let page = match self.browser.current_url_in(session).await {
            Some(url) => Origin::of_page(&url),
            None => None,
        };
        let logins: Vec<Value> = listing
            .logins
            .iter()
            .filter(|m| !current_page || page.as_ref().is_some_and(|p| m.binding_for(p).is_some()))
            .map(describe_login)
            .collect();
        let (cards, addresses) = match self.vault.wallet().await {
            Ok(wallet) => wallet,
            Err(e) => {
                listing.problems.push(format!("local vault: {e}"));
                (Vec::new(), Vec::new())
            }
        };
        let fits = |sites: Option<&Binding>| !current_page || sites.is_some();
        let cards: Vec<Value> = cards
            .iter()
            .filter(|c| fits(page.as_ref().and_then(|p| c.binding_for(p))))
            .map(|c| {
                let mut v = json!({"handle": c.handle, "brand": c.brand, "sites": c.sites()});
                if let Some(label) = &c.label {
                    v["label"] = json!(label);
                }
                v
            })
            .collect();
        let addresses: Vec<Value> = addresses
            .iter()
            .filter(|a| fits(page.as_ref().and_then(|p| a.binding_for(p))))
            .map(|a| {
                let mut v = json!({"handle": a.handle, "country": a.country, "sites": a.sites()});
                if let Some(label) = &a.label {
                    v["label"] = json!(label);
                }
                v
            })
            .collect();
        let mut out = json!({
            "logins": logins,
            "page_origin": page.as_ref().map(Origin::to_string),
        });
        if !cards.is_empty() {
            out["cards"] = json!(cards);
        }
        if !addresses.is_empty() {
            out["addresses"] = json!(addresses);
        }
        if !listing.problems.is_empty() {
            out["problems"] = json!(listing.problems);
        }
        if logins.is_empty() {
            out["hint"] = json!(if current_page && page.is_none() {
                "No website is open; open the sign-in page first."
            } else {
                "No saved login fits. On the site's sign-in page, call save_login to ask the user \
                 for one, or ask them to run `oscar vault add <origin>` on the host. Never ask for \
                 a password in the conversation."
            });
        }
        ToolOutput::ok(out.to_string())
    }

    async fn fill(&self, handle: &str, expected: Option<Origin>, session: &str) -> ToolOutput {
        let meta = match self.vault.get(handle).await {
            Ok(m) => m,
            Err(e) => return ToolOutput::error(e.to_string()),
        };
        let page = match self.page(expected.as_ref(), session).await {
            Ok(p) => p,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(binding) = meta.binding_for(&page).cloned() else {
            return ToolOutput::error(
                FillError::OriginMismatch {
                    page: page.to_string(),
                    expected: meta.sites().join(", "),
                }
                .to_string(),
            );
        };
        let password = match self.vault.password(handle).await {
            Ok(p) => p,
            Err(e) => return ToolOutput::error(e.to_string()),
        };
        oscar_core::register_secret(password.expose());
        let username = (!meta.username.is_empty()).then_some(meta.username.as_str());
        match self
            .browser
            .fill_login_in(session, &binding, username, &password)
            .await
        {
            Ok(filled) => ToolOutput::ok(filled_json(&filled).to_string()),
            Err(e) => ToolOutput::error(e.to_string()),
        }
    }

    /// The code the site sent, asked of the human (masked). `Err` is the
    /// message for the model.
    async fn ask_code(&self, page: &Origin, username: &str) -> Result<Secret, String> {
        let who = if username.is_empty() {
            String::new()
        } else {
            format!(" as {username}")
        };
        let request = SecretRequest {
            title: format!("Code for {page}"),
            detail: format!(
                "Signing in to {page}{who}, the site sent a one-time code (by SMS, email or an \
                 app). Type it here: Oscar enters it into the page and the model never sees it. \
                 Leave it empty to cancel."
            ),
            fields: vec![SecretField::masked("Code")],
        };
        match self.prompt.ask_secret(&request).await {
            SecretReply::Submitted(values) => {
                let typed: String = values
                    .first()
                    .map(|v| {
                        v.expose()
                            .chars()
                            .filter(|c| !matches!(c, ' ' | '-'))
                            .collect()
                    })
                    .unwrap_or_default();
                let code = Secret::new(typed);
                let text = code.expose();
                if text.is_empty() {
                    return Err("the user gave no code. Do not ask again this turn.".into());
                }
                if !(4..=12).contains(&text.len())
                    || !text.chars().all(|c| c.is_ascii_alphanumeric())
                {
                    return Err(
                        "what the user typed is not a one-time code (4 to 12 letters or digits); \
                         nothing was entered"
                            .into(),
                    );
                }
                Ok(code)
            }
            SecretReply::Cancelled => {
                Err("the user chose not to give a code. Do not ask again this turn.".into())
            }
            SecretReply::Unavailable(why) => Err(format!(
                "this login has no authenticator key, and the code the site sent cannot be asked \
                 for here ({why}). Ask the user to enter the code on the page themselves, or to \
                 save the login's authenticator key (`oscar vault add {page} --totp -`)."
            )),
        }
    }

    async fn enter_code(
        &self,
        handle: &str,
        expected: Option<Origin>,
        session: &str,
    ) -> ToolOutput {
        let meta = match self.vault.get(handle).await {
            Ok(m) => m,
            Err(e) => return ToolOutput::error(e.to_string()),
        };
        let page = match self.page(expected.as_ref(), session).await {
            Ok(p) => p,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(binding) = meta.binding_for(&page).cloned() else {
            return ToolOutput::error(
                FillError::OriginMismatch {
                    page: page.to_string(),
                    expected: meta.sites().join(", "),
                }
                .to_string(),
            );
        };
        // A saved authenticator key gives the code; otherwise the human
        // types the one the site sent.
        let saved = match meta.two_factor {
            TwoFactor::None => None,
            TwoFactor::Saved => match self.vault.code(handle).await {
                Ok(c) => Some(c),
                Err(e) => return ToolOutput::error(e.to_string()),
            },
            TwoFactor::Unknown => self.vault.code(handle).await.ok(),
        };
        let code = match saved {
            Some(code) => code,
            None => match self.ask_code(&page, &meta.username).await {
                Ok(code) => code,
                Err(e) => return ToolOutput::error(e),
            },
        };
        oscar_core::register_secret(code.expose());
        match self.browser.fill_code_in(session, &binding, &code).await {
            Ok(filled) => ToolOutput::ok(
                json!({"filled_fields": filled.filled_fields, "origin": filled.origin}).to_string(),
            ),
            Err(e) => ToolOutput::error(e.to_string()),
        }
    }

    async fn fill_card(&self, handle: &str, expected: Option<Origin>, session: &str) -> ToolOutput {
        let card = match self.vault.card(handle).await {
            Ok(c) => c,
            Err(e) => return ToolOutput::error(e.to_string()),
        };
        let page = match self.page(expected.as_ref(), session).await {
            Ok(p) => p,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(binding) = card.bindings.iter().find(|b| b.allows(&page)).cloned() else {
            return ToolOutput::error(
                FillError::OriginMismatch {
                    page: page.to_string(),
                    expected: card
                        .bindings
                        .iter()
                        .map(Binding::describe)
                        .collect::<Vec<_>>()
                        .join(", "),
                }
                .to_string()
                .replace("this login is saved", "this card is saved"),
            );
        };
        match self.browser.fill_card_in(session, &binding, &card).await {
            Ok(filled) => ToolOutput::ok(
                json!({
                    "filled_fields": filled.fields.len(),
                    "fields": filled.fields,
                    "origin": filled.origin,
                    "note": "Nothing was submitted. Show the user the order and let them confirm \
                             before placing it. Screenshots are off in this browser session now.",
                })
                .to_string(),
            ),
            Err(e) => ToolOutput::error(e.to_string()),
        }
    }

    async fn fill_address(
        &self,
        handle: &str,
        expected: Option<Origin>,
        session: &str,
    ) -> ToolOutput {
        let address = match self.vault.address(handle).await {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(e.to_string()),
        };
        let page = match self.page(expected.as_ref(), session).await {
            Ok(p) => p,
            Err(e) => return ToolOutput::error(e),
        };
        let Some(binding) = address.bindings.iter().find(|b| b.allows(&page)).cloned() else {
            return ToolOutput::error(
                FillError::OriginMismatch {
                    page: page.to_string(),
                    expected: address
                        .bindings
                        .iter()
                        .map(Binding::describe)
                        .collect::<Vec<_>>()
                        .join(", "),
                }
                .to_string()
                .replace("this login is saved", "this address is saved"),
            );
        };
        match self
            .browser
            .fill_address_in(session, &binding, &address.fields)
            .await
        {
            Ok(filled) => ToolOutput::ok(
                json!({
                    "filled_fields": filled.fields.len(),
                    "fields": filled.fields,
                    "origin": filled.origin,
                })
                .to_string(),
            ),
            Err(e) => ToolOutput::error(e.to_string()),
        }
    }

    async fn save_login(&self, expected: Option<Origin>, session: &str) -> ToolOutput {
        let page = match self.page(expected.as_ref(), session).await {
            Ok(p) => p,
            Err(e) => return ToolOutput::error(e),
        };
        if let Err(why) = page.check_saveable() {
            return ToolOutput::error(format!("not saved: {why}"));
        }
        let request = SecretRequest {
            title: format!("Save a login for {page}"),
            detail: format!(
                "Oscar reached a sign-in page with no saved login. Type the username (shown) and \
                 the password (hidden). The password is encrypted on this machine, bound to {page}, \
                 and filled into the page without the model ever seeing it. Leave the password \
                 empty to cancel."
            ),
            fields: vec![
                SecretField::shown("Username or email"),
                SecretField::masked("Password"),
            ],
        };
        let mut values = match self.prompt.ask_secret(&request).await {
            SecretReply::Submitted(values) => values,
            SecretReply::Cancelled => {
                return ToolOutput::error(
                    "the user chose not to save a login for this site. Do not ask again this turn.",
                );
            }
            SecretReply::Unavailable(why) => {
                return ToolOutput::error(format!(
                    "cannot ask for a login here: {why}. Tell the user to run `oscar vault add \
                     {page}` on the host, then call fill."
                ));
            }
        };
        if values.len() != 2 || values[1].is_empty() {
            return ToolOutput::error(
                "the user chose not to save a login for this site. Do not ask again this turn.",
            );
        }
        let password = values.remove(1);
        let username = values.remove(0).expose().trim().to_string();
        oscar_core::register_secret(password.expose());
        let saved = match self
            .vault
            .save(NewLogin {
                binding: Binding::exact(page.clone()),
                username: username.clone(),
                password: password.clone(),
                totp: None,
                notes: None,
                linked: None,
                handle: None,
            })
            .await
        {
            Ok(meta) => meta,
            Err(e) => return ToolOutput::error(format!("not saved: {e}")),
        };
        let mut out = json!({
            "saved": true,
            "handle": saved.handle,
            "origin": page.to_string(),
            "username": username,
        });
        let user = (!username.is_empty()).then_some(username.as_str());
        match self
            .browser
            .fill_login_in(session, &Binding::exact(page), user, &password)
            .await
        {
            Ok(filled) => {
                out["filled_fields"] = json!(filled.filled_fields);
                out["identifier_filled"] = json!(filled.identifier_filled);
            }
            Err(e) => out["fill_error"] = json!(e.to_string()),
        }
        ToolOutput::ok(out.to_string())
    }
}

#[async_trait]
impl Tool for BrowserVault {
    fn spec(&self) -> ToolSpec {
        let description = if self.prompt.available() {
            DESCRIPTION.to_string()
        } else {
            format!(
                "{DESCRIPTION} On this surface save_login cannot ask for a password (it would \
                 land in a chat history, or nobody is there): ask the user to run `oscar vault \
                 add <origin>` on the host instead."
            )
        };
        ToolSpec {
            name: TOOL.into(),
            description,
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "fill", "enter_code", "save_login", "fill_card", "fill_address"],
                        "description": "What to do."
                    },
                    "handle": {"type": "string", "description": "fill/enter_code/fill_card/fill_address: a handle from list."},
                    "origin": {"type": "string", "description": "fill/enter_code/save_login/fill_card/fill_address: the page origin you expect, e.g. https://github.com (optional)."},
                    "current_page": {"type": "boolean", "description": "list: only items that fit the open page."},
                    "session": {"type": "string", "description": "The browser session whose page to fill (default \"default\")."}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            // Filling, entering codes and saving ask (see oscar_approval's
            // gate); listing does not.
            needs_approval: true,
        }
    }

    /// `save_login` where nobody can be asked for the password (a chat,
    /// an editor, the API): `run` would ask and be told no, so it is
    /// refused before a person is asked to approve it (see
    /// [`Tool::refuses`]).
    fn refuses(&self, args: &Value, _ctx: &ToolContext) -> Option<String> {
        if text_arg(args, "action") != Some("save_login") || self.prompt.available() {
            return None;
        }
        let site = text_arg(args, "origin").unwrap_or("<the sign-in page's address>");
        Some(format!(
            "cannot ask for a login here: {}. Tell the user to run `oscar vault add {site}` on the \
             host, then call fill.",
            self.prompt.why_unavailable()
        ))
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let action = text_arg(&args, "action").unwrap_or("");
        let expected = origin_arg(&args)?;
        let session = crate::session_name(&args)?;
        let handle = || {
            text_arg(&args, "handle").ok_or_else(|| {
                invalid(format!(
                    "action '{action}' needs 'handle' (see action list)"
                ))
            })
        };
        Ok(match action {
            "list" => {
                self.list(
                    args.get("current_page").and_then(Value::as_bool) == Some(true),
                    &session,
                )
                .await
            }
            "fill" => self.fill(handle()?, expected, &session).await,
            "enter_code" => self.enter_code(handle()?, expected, &session).await,
            "save_login" => self.save_login(expected, &session).await,
            "fill_card" => self.fill_card(handle()?, expected, &session).await,
            "fill_address" => self.fill_address(handle()?, expected, &session).await,
            other => {
                return Err(invalid(format!(
                    "unknown action '{other}'; use list, fill, enter_code, save_login, fill_card \
                     or fill_address"
                )));
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_never_enter_script_text() {
        // Every page function takes the value as an argument.
        for f in [write_fn(), verify_fn(), typed_fn()] {
            assert!(f.starts_with("function (value, S)"), "{f}");
        }
        assert!(focus_fn().starts_with("function (S)"));
        let spec = origin_spec(&Binding::exact(
            Origin::parse("http://127.0.0.1:8080").unwrap(),
        ));
        assert_eq!(spec["origin"], "http://127.0.0.1:8080");
        assert_eq!(spec["protocol"], "http:");
        assert_eq!(spec["port"], "8080");
        assert_eq!(spec["subdomains"], false);
        let a = nonce();
        assert_eq!(a.len(), 16);
        assert_ne!(a, nonce());
    }

    #[test]
    fn errors_say_what_happened() {
        let e = FillError::OriginMismatch {
            page: "https://evil.example".into(),
            expected: "https://github.com".into(),
        };
        let text = e.to_string();
        assert!(text.contains("refused") && text.contains("https://evil.example"));
        assert!(text.contains("Nothing was filled"));
    }
}
