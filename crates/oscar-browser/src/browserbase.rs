//! Browserbase sessions: create over the REST API, connect over CDP (wss),
//! release on close. The API key travels only in the `X-BB-API-Key` header
//! and is scrubbed from every message.

use crate::config::Browserbase;
use crate::detect::{NotUsable, redact_url};
use serde_json::{Value, json};
use std::time::Duration;

const API_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct BbSession {
    pub id: String,
    pub connect_url: String,
    cfg: Browserbase,
    released: bool,
}

fn client() -> Result<reqwest::Client, String> {
    oscar_net::builder()
        .user_agent(concat!("Oscar-Agent/", env!("CARGO_PKG_VERSION")))
        .timeout(API_TIMEOUT)
        .build()
        .map_err(|e| format!("HTTP client: {e}"))
}

/// Remove the key from text that might echo it (error bodies, transport
/// errors).
fn scrub(text: &str, key: &str) -> String {
    let mut out = if key.len() >= 4 {
        text.replace(key, "<redacted>")
    } else {
        text.to_string()
    };
    if out.chars().count() > 300 {
        out = out.chars().take(300).collect::<String>() + "…";
    }
    out
}

fn create_body(cfg: &Browserbase, keep_alive: bool, proxies: bool) -> Value {
    let mut body = json!({"projectId": cfg.project_id});
    if keep_alive {
        body["keepAlive"] = json!(true);
    }
    if proxies {
        body["proxies"] = json!(true);
    }
    if cfg.advanced_stealth {
        body["browserSettings"] = json!({"advancedStealth": true});
    }
    body
}

/// Create a session. On HTTP 402 (plan limits) drop keepAlive, then proxies,
/// and retry. Returns the session and notes for the model.
pub(crate) async fn create(cfg: &Browserbase) -> Result<(BbSession, Vec<String>), NotUsable> {
    let fail = |reason: String, hint: &str| NotUsable {
        reason,
        hint: hint.to_string(),
    };
    let client = client().map_err(|e| fail(e, "this is a local error; retry"))?;
    let url = format!("{}/v1/sessions", cfg.base_url);
    let mut keep_alive = cfg.keep_alive;
    let mut proxies = cfg.proxies;
    let mut notes = Vec::new();
    loop {
        let response = client
            .post(&url)
            .header("X-BB-API-Key", &cfg.api_key)
            .json(&create_body(cfg, keep_alive, proxies))
            .send()
            .await
            .map_err(|e| {
                fail(
                    format!(
                        "Browserbase API at {} is unreachable: {}",
                        redact_url(&cfg.base_url),
                        scrub(&e.to_string(), &cfg.api_key)
                    ),
                    "check the network and BROWSERBASE_BASE_URL",
                )
            })?;
        let status = response.status();
        if status.as_u16() == 402 {
            if keep_alive {
                keep_alive = false;
                notes.push(
                    "Browserbase: keepAlive is not available on this plan; continuing without it."
                        .to_string(),
                );
                continue;
            }
            if proxies {
                proxies = false;
                notes.push(
                    "Browserbase: proxies are not available on this plan; continuing without them."
                        .to_string(),
                );
                continue;
            }
        }
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            let hint = match status.as_u16() {
                401 | 403 => "check BROWSERBASE_API_KEY",
                404 => "check BROWSERBASE_PROJECT_ID and BROWSERBASE_BASE_URL",
                402 => {
                    "the Browserbase plan refused the session; check the plan, \
                     or set BROWSERBASE_ADVANCED_STEALTH=false"
                }
                429 => "Browserbase concurrency limit reached; close other sessions or wait",
                _ => "retry later or check the Browserbase status page",
            };
            return Err(fail(
                format!(
                    "Browserbase refused to create a session: HTTP {status}: {}",
                    scrub(text.trim(), &cfg.api_key)
                ),
                hint,
            ));
        }
        let value: Value = serde_json::from_str(&text).map_err(|_| {
            fail(
                "Browserbase returned a session response that is not JSON".to_string(),
                "check BROWSERBASE_BASE_URL",
            )
        })?;
        let id = value.get("id").and_then(Value::as_str);
        let connect = value.get("connectUrl").and_then(Value::as_str);
        let (Some(id), Some(connect)) = (id, connect) else {
            return Err(fail(
                "Browserbase session response has no id/connectUrl".to_string(),
                "check BROWSERBASE_BASE_URL",
            ));
        };
        return Ok((
            BbSession {
                id: id.to_string(),
                connect_url: connect.to_string(),
                cfg: cfg.clone(),
                released: false,
            },
            notes,
        ));
    }
}

async fn release_request(cfg: &Browserbase, id: &str) -> Result<(), String> {
    let response = client()?
        .post(format!("{}/v1/sessions/{id}", cfg.base_url))
        .header("X-BB-API-Key", &cfg.api_key)
        .json(&json!({"projectId": cfg.project_id, "status": "REQUEST_RELEASE"}))
        .send()
        .await
        .map_err(|e| scrub(&e.to_string(), &cfg.api_key))?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!("HTTP {}", response.status()))
    }
}

impl BbSession {
    pub(crate) async fn release(&mut self) -> Result<(), String> {
        if self.released {
            return Ok(());
        }
        self.released = true;
        release_request(&self.cfg, &self.id)
            .await
            .map_err(|e| format!("Browserbase release of session {} failed: {e}", self.id))
    }
}

impl Drop for BbSession {
    /// Best effort: a session dropped without `close` is released from a
    /// short-lived thread (5s cap), so it does not run until its timeout.
    fn drop(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let cfg = self.cfg.clone();
        let id = std::mem::take(&mut self.id);
        let worker = std::thread::spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(async {
                    let _ =
                        tokio::time::timeout(Duration::from_secs(5), release_request(&cfg, &id))
                            .await;
                });
            }
        });
        let _ = worker.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_options() {
        let mut cfg = Browserbase::new("key", "proj");
        assert_eq!(
            create_body(&cfg, false, true),
            json!({"projectId":"proj","proxies":true})
        );
        cfg.advanced_stealth = true;
        assert_eq!(
            create_body(&cfg, true, false),
            json!({"projectId":"proj","keepAlive":true,"browserSettings":{"advancedStealth":true}})
        );
    }

    #[test]
    fn scrubs_the_key() {
        assert_eq!(
            scrub("bad key bb_123456", "bb_123456"),
            "bad key <redacted>"
        );
    }
}
