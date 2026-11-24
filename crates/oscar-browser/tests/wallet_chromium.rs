//! Payment cards, addresses and asked-for sign-in codes through
//! `browser_vault`, against a real headless Chromium and a local checkout
//! page. Skips (with a note) when no browser is installed.
//!
//! Calls go through `oscar_core::gate::run_gated`, as in a real session, so
//! the redactor is exercised; the page itself reports what it received to
//! the test server, so the card reaches the page while nothing the model
//! sees holds it.

mod common;

use async_trait::async_trait;
use common::{TempDir, read_request, write_typed};
use oscar_browser::{BrowserConfig, BrowserTool, BrowserVault, Mode, find_chromium};
use oscar_core::gate::{Gated, run_gated};
use oscar_core::tool::Registry;
use oscar_core::{
    AlwaysAllow, ChatHistoryRefusal, Secret, SecretPrompt, SecretReply, SecretRequest, ToolCall,
    ToolContext,
};
use oscar_vault::{
    AddressFields, Binding, NewAddress, NewCard, NewLogin, Origin, Vault, VaultConfig,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

const NUMBER: &str = "4111111111111111";
const CVC: &str = "987";
const CODE: &str = "246810";

const CHECKOUT: &str = r#"<!doctype html>
<html><head><title>Checkout</title></head><body>
<form id="pay" action="/order" method="post">
  <h2>Shipping</h2>
  <label for="fullname">Full name</label><input id="fullname" autocomplete="shipping name">
  <label for="street">Street address</label><input id="street" autocomplete="shipping address-line1">
  <label for="city">City</label><input id="city" autocomplete="shipping address-level2">
  <label for="zip">ZIP</label><input id="zip" autocomplete="shipping postal-code">
  <label for="country">Country</label>
  <select id="country" autocomplete="shipping country">
    <option value="">Choose</option><option value="GB">United Kingdom</option><option value="DE">Germany</option>
  </select>
  <label for="mail">Email</label><input id="mail" type="email" autocomplete="email">
  <h2>Payment</h2>
  <label for="cc">Card number</label><input id="cc" autocomplete="cc-number" inputmode="numeric">
  <label for="holder">Name on card</label><input id="holder" autocomplete="cc-name">
  <label for="mm">Expiry month</label>
  <select id="mm" autocomplete="cc-exp-month"><option value="">MM</option>
    <option value="01">01</option><option value="04">04</option><option value="12">12</option></select>
  <label for="yy">Expiry year</label>
  <select id="yy" autocomplete="cc-exp-year"><option value="">YYYY</option>
    <option value="2029">2029</option><option value="2030">2030</option></select>
  <label for="cvc">Security code</label><input id="cvc" autocomplete="cc-csc" maxlength="4">
  <button type="submit">Place order</button>
</form>
<p id="echo"></p>
<script>
  // The page reports what it received (the test's way to check the fill).
  document.getElementById('pay').addEventListener('change', e => {
    fetch('/record?field=' + e.target.id + '&value=' + encodeURIComponent(e.target.value));
  });
  // A careless page that echoes the card number.
  document.getElementById('cc').addEventListener('input', e => {
    document.getElementById('echo').textContent = 'Card: ' + e.target.value;
  });
</script>
</body></html>"#;

const VERIFY: &str = r#"<!doctype html><html><head><title>Verify</title></head><body>
<form action="/verify" method="post">
  <label for="otp">Code we sent by SMS</label>
  <input id="otp" name="otp" inputmode="numeric" autocomplete="one-time-code" maxlength="6">
</form></body></html>"#;

type Records = Arc<Mutex<Vec<String>>>;

async fn serve_shop() -> (String, String, Records) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let records: Records = Arc::default();
    let seen = records.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                let (line, _, _) = read_request(&mut stream).await;
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                if path.starts_with("/record") {
                    seen.lock().unwrap().push(path.clone());
                }
                let body = match path.split('?').next().unwrap_or("/") {
                    "/checkout" => CHECKOUT,
                    "/verify" => VERIFY,
                    _ => "<!doctype html><title>ok</title>",
                };
                let _ = write_typed(&mut stream, 200, "text/html; charset=utf-8", body).await;
            });
        }
    });
    (
        format!("http://127.0.0.1:{}", addr.port()),
        format!("http://localhost:{}", addr.port()),
        records,
    )
}

/// Answers a code prompt like a person reading an SMS.
struct Reader(Mutex<Vec<SecretRequest>>);

#[async_trait]
impl SecretPrompt for Reader {
    async fn ask_secret(&self, request: &SecretRequest) -> SecretReply {
        self.0.lock().unwrap().push(request.clone());
        SecretReply::Submitted(vec![Secret::new(CODE)])
    }
}

struct Harness {
    registry: Registry,
    ctx: ToolContext,
}

impl Harness {
    async fn call(&self, name: &str, args: Value) -> (String, bool) {
        let call = ToolCall {
            id: "c".into(),
            name: name.into(),
            arguments: args.clone(),
        };
        match run_gated(&self.registry, &AlwaysAllow, &call, &self.ctx, || {}).await {
            Gated::Ran { content, ok, .. } => {
                assert!(
                    !content.contains(NUMBER) && !content.contains("4111 1111"),
                    "{name} {args} leaked the card number: {content}"
                );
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

    async fn js(&self, expression: &str) -> String {
        self.ok("browser", json!({"action": "js", "expression": expression}))
            .await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cards_addresses_and_asked_codes_fill_without_reaching_the_model() {
    let Some(exe) = find_chromium() else {
        eprintln!("SKIPPED: no Chromium-family browser found; the wallet test did not run");
        return;
    };
    let (site, other, records) = serve_shop().await;
    let ws = TempDir::new("wallet-real");
    let browser = Arc::new(BrowserTool::new(BrowserConfig {
        mode: Mode::Local,
        executable: Some(exe),
        allow_private: true,
        idle_timeout: None,
        ..Default::default()
    }));
    let vault = Arc::new(Vault::new(VaultConfig::local(
        ws.path().join("home").join("vault"),
        None,
    )));
    let shop = || vec![Binding::exact(Origin::parse(&site).unwrap())];
    vault
        .save_card(NewCard {
            bindings: shop(),
            label: Some("personal".into()),
            holder: "Ada Lovelace".into(),
            number: Secret::new(NUMBER),
            exp_month: 4,
            exp_year: 2030,
            cvc: Some(Secret::new(CVC)),
            handle: Some("visa".into()),
        })
        .await
        .unwrap();
    vault
        .save_address(NewAddress {
            bindings: shop(),
            label: Some("home".into()),
            fields: AddressFields {
                name: "Ada Lovelace".into(),
                street1: "12 St James's Square".into(),
                city: "London".into(),
                postal_code: "SW1Y 4LB".into(),
                country: "GB".into(),
                email: "ada@example.com".into(),
                ..Default::default()
            },
            handle: Some("home".into()),
        })
        .await
        .unwrap();
    vault
        .save(NewLogin {
            binding: Binding::exact(Origin::parse(&site).unwrap()),
            username: "ada".into(),
            password: Secret::new("pw-not-used-here-123"),
            totp: None,
            notes: None,
            linked: None,
            handle: Some("shop".into()),
        })
        .await
        .unwrap();
    let reader = Arc::new(Reader(Mutex::default()));
    let h = Harness {
        registry: Registry::new()
            .with(browser.clone())
            .with(BrowserVault::new(
                browser.clone(),
                vault.clone(),
                reader.clone(),
            )),
        ctx: ToolContext::new(ws.path()),
    };

    h.ok(
        "browser",
        json!({"action": "open", "url": format!("{site}/checkout")}),
    )
    .await;
    // list: cards and addresses by handle, brand and country; no number.
    let listed: Value = serde_json::from_str(
        &h.ok(
            "browser_vault",
            json!({"action": "list", "current_page": true}),
        )
        .await,
    )
    .unwrap();
    assert_eq!(listed["cards"][0]["handle"], "visa");
    assert_eq!(listed["cards"][0]["brand"], "Visa");
    assert_eq!(listed["addresses"][0]["handle"], "home");
    assert!(!listed.to_string().contains("1111"), "{listed}");

    // fill_address, then fill_card.
    let filled: Value = serde_json::from_str(
        &h.ok(
            "browser_vault",
            json!({"action": "fill_address", "handle": "home"}),
        )
        .await,
    )
    .unwrap();
    let fields: Vec<&str> = filled["fields"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for want in ["name", "street", "city", "postal_code", "country", "email"] {
        assert!(fields.contains(&want), "{want} not filled: {filled}");
    }
    assert_eq!(
        h.js("document.querySelector('#city').value").await,
        "\"London\""
    );
    assert_eq!(
        h.js("document.querySelector('#country').value").await,
        "\"GB\""
    );

    let filled: Value = serde_json::from_str(
        &h.ok(
            "browser_vault",
            json!({"action": "fill_card", "handle": "visa"}),
        )
        .await,
    )
    .unwrap();
    let fields: Vec<&str> = filled["fields"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(fields, ["number", "name", "expiry", "cvc"], "{filled}");
    assert_eq!(filled["origin"], site);
    // The page got the card (it reported each field's change).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let seen = records.lock().unwrap().clone();
        if seen.iter().any(|r| r.contains("field=cvc")) {
            assert!(
                seen.iter()
                    .any(|r| r.contains(&format!("field=cc&value={NUMBER}")))
            );
            assert!(seen.iter().any(|r| r.contains("field=mm&value=04")));
            assert!(seen.iter().any(|r| r.contains("field=yy&value=2030")));
            assert!(
                seen.iter()
                    .any(|r| r.contains(&format!("field=cvc&value={CVC}")))
            );
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{seen:?}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    // Nothing read back from the page carries them.
    let read = h.js("document.querySelector('#cc').value").await;
    assert!(!read.contains(NUMBER), "{read}");
    let cvc = h.js("document.querySelector('#cvc').value").await;
    assert!(cvc.contains("[hidden]") && !cvc.contains(CVC), "{cvc}");
    let text = h.ok("browser", json!({"action": "text"})).await;
    assert!(text.contains("Card: "), "{text}");
    let snapshot = h.ok("browser", json!({"action": "snapshot"})).await;
    assert!(snapshot.contains("<hidden>"), "{snapshot}");
    assert!(!snapshot.contains(CVC), "{snapshot}");
    // No screenshots in this session any more (the field shows digits).
    let (out, ok) = h.call("browser", json!({"action": "screenshot"})).await;
    assert!(!ok && out.contains("screenshot refused"), "{out}");
    // Never submitted.
    assert_eq!(h.js("location.pathname").await, "\"/checkout\"");

    // Another origin: refused before anything is written.
    h.ok(
        "browser",
        json!({"action": "open", "url": format!("{other}/checkout")}),
    )
    .await;
    let (out, ok) = h
        .call(
            "browser_vault",
            json!({"action": "fill_card", "handle": "visa"}),
        )
        .await;
    assert!(!ok && out.contains("refused"), "{out}");

    // A sign-in code the login has no key for: asked of the human, typed
    // into the page, never shown.
    h.ok(
        "browser",
        json!({"action": "open", "url": format!("{site}/verify")}),
    )
    .await;
    let out = h
        .ok(
            "browser_vault",
            json!({"action": "enter_code", "handle": "shop"}),
        )
        .await;
    assert!(out.contains("\"filled_fields\":1"), "{out}");
    assert!(!out.contains(CODE));
    let asked = reader.0.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].fields[0].masked);
    assert!(asked[0].title.contains(&site), "{}", asked[0].title);
    let typed = h.js("document.querySelector('#otp').value").await;
    assert!(!typed.contains(CODE), "the code is redacted: {typed}");

    // In a chat room nobody is asked: the model is told what to do instead.
    let chat = BrowserVault::new(browser.clone(), vault.clone(), Arc::new(ChatHistoryRefusal));
    let out = oscar_core::Tool::run(
        &chat,
        json!({"action": "enter_code", "handle": "shop"}),
        &ToolContext::new(ws.path()),
    )
    .await
    .unwrap();
    assert!(
        out.is_error && out.content.contains("cannot be asked"),
        "{}",
        out.content
    );
    browser.close_session().await;
}
