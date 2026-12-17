//! `browser_vault` against a real headless Chromium and a local site. Skips
//! (with a note) when no browser is installed.
//!
//! Calls go through `oscar_core::gate::run_gated`, the boundary every tool
//! result passes before the model sees it, so the redactor is exercised the
//! way it is in a real session.

mod common;

use async_trait::async_trait;
use common::{TempDir, read_request, write_typed};
use oscar_browser::{BrowserConfig, BrowserTool, BrowserVault, Mode, find_chromium};
use oscar_core::gate::{Gated, run_gated};
use oscar_core::tool::Registry;
use oscar_core::{
    AlwaysAllow, ChatHistoryRefusal, NoSecretPrompt, Secret, SecretPrompt, SecretReply,
    SecretRequest, Tool, ToolCall, ToolContext,
};
use oscar_vault::{Binding, NewLogin, Origin, Totp, Vault, VaultConfig};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

const PASSWORD: &str = "S3cret-Pa55-xyzzy-42";
const NEW_PASSWORD: &str = "N3w-Pa55-saved-quux";
const USERNAME: &str = "ada@example.com";
/// RFC 6238's SHA-1 seed as a base32 setup key.
const TOTP_KEY: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

const LOGIN: &str = r#"<!doctype html>
<html><head><title>Sign in</title></head><body>
<header><form role="search" action="/search"><input name="q" placeholder="Search"></form></header>
<h1>Sign in to the test site</h1>
<form action="/session" method="post" id="login">
  <label for="email">Email</label>
  <input id="email" name="email" type="email" autocomplete="username">
  <label for="password">Password</label>
  <input id="password" name="password" type="password" autocomplete="current-password">
  <button type="submit">Sign in</button>
</form>
<p id="echo"></p>
<script>
  // A careless page that shows what was typed: the redactor must hide it.
  document.getElementById('password').addEventListener('input', e => {
    document.getElementById('echo').textContent = 'You typed: ' + e.target.value;
  });
</script>
</body></html>"#;

const OTP: &str = r#"<!doctype html><html><head><title>Verify</title></head><body>
<form action="/verify" method="post">
  <label for="otp">Authentication code</label>
  <input id="otp" name="otp" inputmode="numeric" autocomplete="one-time-code" maxlength="6">
  <button type="submit">Verify</button>
</form></body></html>"#;

const OTP_SPLIT: &str = r#"<!doctype html><html><head><title>Verify</title></head><body>
<form action="/verify" method="post"><div class="digits">
  <input class="d" maxlength="1" inputmode="numeric"><input class="d" maxlength="1" inputmode="numeric">
  <input class="d" maxlength="1" inputmode="numeric"><input class="d" maxlength="1" inputmode="numeric">
  <input class="d" maxlength="1" inputmode="numeric"><input class="d" maxlength="1" inputmode="numeric">
</div><button type="submit">Verify</button></form></body></html>"#;

/// A form that throws away whatever is put in the password field.
const REVERTING: &str = r#"<!doctype html><html><head><title>Sign in</title></head><body>
<form action="/session" method="post">
  <input id="user" name="user" autocomplete="username">
  <input id="pw" name="pw" type="password" autocomplete="current-password">
</form>
<script>
  document.getElementById('pw').addEventListener('input', e => setTimeout(() => { e.target.value = ''; }, 30));
</script></body></html>"#;

/// The username on one step, the password on the next.
const IDENTIFIER_FIRST: &str = r#"<!doctype html><html><head><title>Sign in</title></head><body>
<form action="/next" method="get">
  <label for="login">Email or phone</label>
  <input id="login" name="login" type="text" autocomplete="username">
  <button type="submit">Next</button>
</form></body></html>"#;

type Hits = Arc<Mutex<Vec<String>>>;

/// The test site on 127.0.0.1. Reached as `localhost` it is a different
/// origin, which is how the refusal is tested.
async fn serve_site() -> (String, String, Hits) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits: Hits = Arc::default();
    let seen = hits.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                let (line, _, _) = read_request(&mut stream).await;
                seen.lock().unwrap().push(line.clone());
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                if path == "/sandboxed" {
                    // Same URL origin, but the document's own origin is
                    // opaque: only the in-page check can tell.
                    let body = LOGIN;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Security-Policy: \
                         sandbox allow-scripts allow-forms\r\nContent-Length: {}\r\nConnection: \
                         close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    return;
                }
                let body = match path.as_str() {
                    "/login" => LOGIN,
                    "/otp" => OTP,
                    "/otp-split" => OTP_SPLIT,
                    "/reverting" => REVERTING,
                    "/identifier" => IDENTIFIER_FIRST,
                    _ => "<!doctype html><title>Other</title><p>other page</p>",
                };
                let _ = write_typed(&mut stream, 200, "text/html; charset=utf-8", body).await;
            });
        }
    });
    (
        format!("http://127.0.0.1:{}", addr.port()),
        format!("http://localhost:{}", addr.port()),
        hits,
    )
}

/// Answers the save prompt like a person typing.
struct Typist(Mutex<Option<(String, String)>>, Mutex<Vec<SecretRequest>>);

#[async_trait]
impl SecretPrompt for Typist {
    async fn ask_secret(&self, request: &SecretRequest) -> SecretReply {
        self.1.lock().unwrap().push(request.clone());
        match self.0.lock().unwrap().take() {
            Some((user, pw)) => SecretReply::Submitted(vec![Secret::new(user), Secret::new(pw)]),
            None => SecretReply::Cancelled,
        }
    }
}

struct Harness {
    registry: Registry,
    ctx: ToolContext,
}

impl Harness {
    /// One call through the gate: validated, run, and redacted.
    async fn call(&self, name: &str, args: Value) -> (String, bool) {
        let call = ToolCall {
            id: "c".into(),
            name: name.into(),
            arguments: args.clone(),
        };
        match run_gated(&self.registry, &AlwaysAllow, &call, &self.ctx, || {}).await {
            Gated::Ran { content, ok, .. } => {
                for secret in [PASSWORD, NEW_PASSWORD] {
                    assert!(
                        !content.contains(secret),
                        "{name} {args} leaked a password: {content}"
                    );
                }
                (content, ok)
            }
            Gated::Rejected(r) => panic!("{name} {args} rejected: {}", r.message),
        }
    }

    async fn ok(&self, name: &str, args: Value) -> String {
        let (content, ok) = self.call(name, args.clone()).await;
        assert!(ok, "{name} {args} failed: {content}");
        content
    }

    async fn json(&self, name: &str, args: Value) -> Value {
        let text = self.ok(name, args).await;
        serde_json::from_str(&text).unwrap_or_else(|_| panic!("not JSON: {text}"))
    }

    async fn open(&self, url: &str) {
        self.ok("browser", json!({"action": "open", "url": url}))
            .await;
    }

    async fn js(&self, expression: &str) -> String {
        self.ok("browser", json!({"action": "js", "expression": expression}))
            .await
    }
}

fn browser() -> Option<std::path::PathBuf> {
    let found = find_chromium();
    if found.is_none() {
        eprintln!("SKIPPED: no Chromium-family browser found; the vault browser test did not run");
    }
    found
}

fn codes_around_now() -> Vec<String> {
    let totp = Totp::parse(TOTP_KEY).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    [now - 30, now, now + 30]
        .iter()
        .map(|t| totp.code_at(*t).expose().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vault_fills_logins_and_codes_in_real_chromium() {
    let Some(exe) = browser() else {
        return;
    };
    let (site, other, hits) = serve_site().await;
    let ws = TempDir::new("vault-real");
    let browser = Arc::new(BrowserTool::new(BrowserConfig {
        mode: Mode::Local,
        executable: Some(exe),
        allow_private: true,
        ..Default::default()
    }));
    let vault = Arc::new(Vault::new(VaultConfig::local(
        ws.path().join("home").join("vault"),
        None,
    )));
    vault
        .save(NewLogin {
            binding: Binding::exact(Origin::parse(&site).unwrap()),
            username: USERNAME.into(),
            password: Secret::new(PASSWORD),
            totp: Some(Totp::parse(TOTP_KEY).unwrap()),
            notes: None,
            linked: None,
            handle: Some("testsite".into()),
        })
        .await
        .unwrap();
    let typist = Arc::new(Typist(
        Mutex::new(Some(("grace@example.com".into(), NEW_PASSWORD.into()))),
        Mutex::default(),
    ));
    let h = Harness {
        registry: Registry::new()
            .with(browser.clone())
            .with(BrowserVault::new(
                browser.clone(),
                vault.clone(),
                typist.clone(),
            )),
        ctx: ToolContext::new(ws.path()),
    };

    // Nothing open yet: fill says so and starts nothing.
    let (out, ok) = h
        .call(
            "browser_vault",
            json!({"action": "fill", "handle": "testsite"}),
        )
        .await;
    assert!(!ok && out.contains("no web page is open"), "{out}");
    assert!(browser.browser_pid().await.is_none());

    // list: handles and metadata, never the password.
    h.open(&format!("{site}/login")).await;
    let listed = h
        .json(
            "browser_vault",
            json!({"action": "list", "current_page": true}),
        )
        .await;
    assert_eq!(listed["page_origin"], site);
    assert_eq!(listed["logins"][0]["handle"], "testsite");
    assert_eq!(listed["logins"][0]["origin"], site);
    assert_eq!(listed["logins"][0]["username"], USERNAME);
    assert_eq!(listed["logins"][0]["two_factor"], "saved");

    // fill on the matching origin.
    let filled = h
        .json(
            "browser_vault",
            json!({"action": "fill", "handle": "testsite"}),
        )
        .await;
    assert_eq!(
        filled,
        json!({"filled_fields": 2, "identifier_filled": true, "origin": site})
    );
    assert_eq!(
        h.js("document.querySelector('#email').value").await,
        format!("\"{USERNAME}\"")
    );
    assert_eq!(
        h.js("document.querySelector('#password').value.length")
            .await,
        PASSWORD.len().to_string()
    );
    assert_eq!(
        h.js("document.querySelector('[name=q]').value").await,
        "\"\""
    );
    // A later read cannot echo it back: page text, a js read, a snapshot.
    let read = h.js("document.querySelector('#password').value").await;
    assert!(read.contains("<redacted:secret>"), "{read}");
    let text = h.ok("browser", json!({"action": "text"})).await;
    assert!(text.contains("You typed: <redacted:secret>"), "{text}");
    h.ok("browser", json!({"action": "snapshot"})).await;
    h.ok(
        "browser",
        json!({"action": "cdp", "method": "Runtime.evaluate",
               "params": {"expression": "document.querySelector('#password').value", "returnByValue": true}}),
    )
    .await;
    // Never submitted, no stamps left behind.
    assert_eq!(h.js("location.pathname").await, "\"/login\"");
    assert!(!hits.lock().unwrap().iter().any(|l| l.contains("/session")));
    assert_eq!(
        h.js("document.querySelectorAll('[data-oscar-vault]').length")
            .await,
        "0"
    );

    // An expected origin that is not the page's: refused.
    let (out, ok) = h
        .call(
            "browser_vault",
            json!({"action": "fill", "handle": "testsite", "origin": other}),
        )
        .await;
    assert!(!ok && out.contains("refused"), "{out}");

    // The same site under another origin (localhost): refused, nothing written.
    h.open(&format!("{other}/login")).await;
    let (out, ok) = h
        .call(
            "browser_vault",
            json!({"action": "fill", "handle": "testsite"}),
        )
        .await;
    assert!(
        !ok && out.contains("refused") && out.contains(&site),
        "{out}"
    );
    assert_eq!(
        h.js("document.querySelector('#password').value").await,
        "\"\""
    );
    assert_eq!(h.js("document.querySelector('#email').value").await, "\"\"");
    let listed = h
        .json(
            "browser_vault",
            json!({"action": "list", "current_page": true}),
        )
        .await;
    assert_eq!(listed["logins"], json!([]));

    // Same URL origin but an opaque document origin (CSP sandbox): only the
    // check inside the page catches it.
    h.open(&format!("{site}/sandboxed")).await;
    let (out, ok) = h
        .call(
            "browser_vault",
            json!({"action": "fill", "handle": "testsite"}),
        )
        .await;
    assert!(!ok && out.contains("checked inside the page"), "{out}");
    assert_eq!(
        h.js("document.querySelector('#password').value.length")
            .await,
        "0"
    );

    // A page that throws the value away: the read-back catches it.
    h.open(&format!("{site}/reverting")).await;
    let (out, ok) = h
        .call(
            "browser_vault",
            json!({"action": "fill", "handle": "testsite"}),
        )
        .await;
    assert!(!ok && out.contains("did not keep the password"), "{out}");

    // Identifier-first: the username alone.
    h.open(&format!("{site}/identifier")).await;
    let filled = h
        .json(
            "browser_vault",
            json!({"action": "fill", "handle": "testsite"}),
        )
        .await;
    assert_eq!(filled["filled_fields"], 1);
    assert_eq!(filled["identifier_filled"], true);
    assert_eq!(
        h.js("document.querySelector('#login').value").await,
        format!("\"{USERNAME}\"")
    );

    // enter_code: the current TOTP into the one-time-code field.
    let codes = codes_around_now();
    h.open(&format!("{site}/otp")).await;
    let entered = h
        .json(
            "browser_vault",
            json!({"action": "enter_code", "handle": "testsite"}),
        )
        .await;
    assert_eq!(entered, json!({"filled_fields": 1, "origin": site}));
    let check = format!(
        "{}.includes(document.querySelector('#otp').value)",
        serde_json::to_string(&codes).unwrap()
    );
    assert_eq!(h.js(&check).await, "true");
    let read = h.js("document.querySelector('#otp').value").await;
    assert!(!codes.iter().any(|c| read.contains(c.as_str())), "{read}");

    // Six single-digit boxes.
    h.open(&format!("{site}/otp-split")).await;
    let entered = h
        .json(
            "browser_vault",
            json!({"action": "enter_code", "handle": "testsite"}),
        )
        .await;
    assert_eq!(entered["filled_fields"], 6);
    let check = format!(
        "{}.includes(Array.from(document.querySelectorAll('.d')).map(e => e.value).join(''))",
        serde_json::to_string(&codes).unwrap()
    );
    assert_eq!(h.js(&check).await, "true");

    // A code is bound to the origin too.
    h.open(&format!("{other}/otp")).await;
    let (out, ok) = h
        .call(
            "browser_vault",
            json!({"action": "enter_code", "handle": "testsite"}),
        )
        .await;
    assert!(!ok && out.contains("refused"), "{out}");
    assert_eq!(h.js("document.querySelector('#otp').value").await, "\"\"");

    // save_login where nothing is saved: the person types it (hidden),
    // Oscar saves and fills it.
    h.open(&format!("{other}/login")).await;
    let saved = h
        .json("browser_vault", json!({"action": "save_login"}))
        .await;
    assert_eq!(saved["saved"], true, "{saved}");
    assert_eq!(saved["origin"], other);
    assert_eq!(saved["username"], "grace@example.com");
    assert_eq!(saved["filled_fields"], 2, "{saved}");
    let asked = typist.1.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].title.contains(&other));
    assert!(asked[0].fields[1].masked && !asked[0].fields[0].masked);
    let handle = saved["handle"].as_str().unwrap().to_string();
    assert_eq!(
        vault.password(&handle).await.unwrap().expose(),
        NEW_PASSWORD
    );
    let read = h.js("document.querySelector('#password').value").await;
    assert!(read.contains("<redacted:secret>"), "{read}");
    // Declined: the model is told not to ask again.
    let (out, ok) = h
        .call("browser_vault", json!({"action": "save_login"}))
        .await;
    assert!(!ok && out.contains("chose not to save"), "{out}");

    // Where a typed password would land in a chat history: refused.
    let chat = BrowserVault::new(browser.clone(), vault.clone(), Arc::new(ChatHistoryRefusal));
    assert!(chat.spec().description.contains("oscar vault add"));
    // Refused before anyone is asked to approve it: nobody could type
    // the password here.
    let before = chat
        .refuses(&json!({"action": "save_login"}), &h.ctx)
        .unwrap();
    assert!(
        before.starts_with(
            "cannot ask for a login here: a password typed here would be kept in the chat history"
        ),
        "{before}"
    );
    assert!(before.contains("oscar vault add"), "{before}");
    assert_eq!(chat.refuses(&json!({"action": "list"}), &h.ctx), None);
    let out = chat
        .run(json!({"action": "save_login"}), &h.ctx)
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(out.content.contains("chat history"), "{}", out.content);
    assert!(
        out.content.contains(&format!("oscar vault add {other}")),
        "{}",
        out.content
    );
    let headless = BrowserVault::new(browser.clone(), vault.clone(), Arc::new(NoSecretPrompt));
    assert!(
        headless
            .refuses(&json!({"action": "save_login"}), &h.ctx)
            .is_some()
    );
    let out = headless
        .run(json!({"action": "save_login"}), &h.ctx)
        .await
        .unwrap();
    assert!(
        out.is_error && out.content.contains("oscar vault add"),
        "{}",
        out.content
    );

    assert!(browser.close_session().await);
}
