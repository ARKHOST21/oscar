//! The dashboard's operations pages, backed by Oscar's state: analytics,
//! scheduled jobs (edit, run now, history), skills (on/off, the hub, the
//! curator), MCP servers, chat platforms and pairing, the gateway service,
//! hooks and plugins. `dashboard_cmd` wires each into the HTTP backend.
//!
//! Everything returned is masked before it leaves (and the server redacts
//! again); secrets can be written but never read back; every change goes
//! through the same functions the command line uses, with the same checks.

use crate::config::Credentials;
use crate::connectors::Lookup;
use crate::dashboard_cmd::DashBackend;
use crate::ops::{is_secret_name, mask_text};
use oscar_dashboard::{ApiError, ApiResult};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::new(500, mask_text(&e.to_string()))
}

fn bad(e: impl std::fmt::Display) -> ApiError {
    ApiError::bad_request(mask_text(&e.to_string()))
}

/// A job's skills from the page: a list, or names separated by commas.
pub(crate) fn skill_list(spec: &Value) -> Option<Vec<String>> {
    match spec.get("skills")? {
        Value::Array(items) => Some(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
        ),
        Value::String(text) => Some(
            text.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
        ),
        _ => None,
    }
}

fn text_field(spec: &Value, key: &str) -> Option<String> {
    spec.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_string)
}

// ---- analytics -----------------------------------------------------------

/// `oscar insights --json` for the last `days` days.
pub(crate) fn analytics(b: &DashBackend, days: u32) -> ApiResult {
    let store = b.store()?;
    let report = crate::insights::compute(&b.cfg.home, &store, days).map_err(internal)?;
    Ok(report.json())
}

// ---- jobs ----------------------------------------------------------------

fn cron_ctx_run<T>(
    b: &DashBackend,
    f: impl FnOnce(&oscar_cron::ops::Ctx) -> Result<T, String>,
) -> Result<T, ApiError> {
    let (tz, limits) = crate::cron_cmd::settings(&Lookup::load(&b.cfg.home));
    let store = b.store()?;
    let ctx = oscar_cron::ops::Ctx {
        store: &store,
        now: chrono::Utc::now(),
        tz,
        limits,
    };
    f(&ctx).map_err(bad)
}

/// Change a job's name, schedule, prompt, delivery, skills or model.
pub(crate) fn update_job(b: &DashBackend, id: &str, spec: &Value) -> ApiResult {
    // `inbox`, chats, `all` or `none`, as everywhere a job is made; an
    // empty field stores results only.
    let deliver_list = match text_field(spec, "deliver") {
        None => None,
        Some(t) if t.is_empty() => Some(None),
        Some(raw) => {
            let targets =
                crate::targets::ChatTargets::new(&Lookup::load(&b.cfg.home), b.store.clone());
            Some(
                oscar_cron::tool::parse_delivery(&raw, None, &targets)
                    .map_err(bad)?
                    .stored(),
            )
        }
    };
    let changes = oscar_cron::ops::Changes {
        name: text_field(spec, "name").filter(|n| !n.is_empty()),
        prompt: text_field(spec, "prompt").filter(|p| !p.is_empty()),
        schedule: text_field(spec, "schedule").filter(|s| !s.is_empty()),
        deliver_list,
        skills: skill_list(spec),
        // An empty model goes back to the default one.
        model: text_field(spec, "model").map(|m| (!m.is_empty()).then_some(m)),
        ..Default::default()
    };
    let checks = crate::cron_cmd::CliChecks::new(&b.cfg);
    let job = cron_ctx_run(b, |ctx| {
        oscar_cron::ops::update_checked(ctx, id, changes, Some(&checks))
    })?;
    Ok(b.job_json(&job))
}

/// Make a job due now: the gateway's scheduler runs it at its next check.
pub(crate) fn run_job_now(b: &DashBackend, id: &str) -> ApiResult {
    let job = cron_ctx_run(b, |ctx| oscar_cron::ops::run_now(ctx, id))?;
    let mut value = b.job_json(&job);
    let running = !crate::ops::running_gateways(&b.cfg.home).is_empty();
    value["message"] = json!(if running {
        "due now: the gateway's scheduler starts it within a minute".to_string()
    } else {
        "due now, but no gateway is running here: it runs when `oscar gateway serve` starts"
            .to_string()
    });
    Ok(value)
}

/// A job's recent runs.
pub(crate) fn job_runs(b: &DashBackend, id: &str, limit: usize) -> ApiResult {
    let store = b.store()?;
    let job = oscar_cron::ops::resolve(&store, id).map_err(ApiError::not_found)?;
    let runs = store.job_runs(Some(&job.id), limit).map_err(internal)?;
    let when = |t: Option<i64>| {
        t.and_then(|s| chrono::DateTime::from_timestamp(s, 0))
            .map(|t| t.to_rfc3339())
    };
    Ok(json!({
        "job": job.id,
        "runs": runs.iter().map(|r| json!({
            "id": r.id,
            "status": r.status,
            "scheduled_for": when(r.scheduled_for),
            "started": when(Some(r.started_at)),
            "finished": when(r.finished_at),
            "seconds": r.finished_at.map(|f| f - r.started_at),
            "refused": r.refused,
            "session": r.session_id,
            "deliver_to": r.deliver_to,
            "delivery": mask_text(&r.delivery),
            "output": mask_text(&r.output.chars().take(2000).collect::<String>()),
        })).collect::<Vec<_>>(),
    }))
}

// ---- the inbox -------------------------------------------------------------

/// An inbox result for the page, masked; `full` with its whole answer.
fn inbox_json(item: &oscar_state::InboxItem, tz: oscar_cron::Tz, full: bool) -> Value {
    let mut value = crate::inbox_cmd::item_json(item, tz);
    value["title"] = json!(mask_text(&crate::inbox_cmd::title(item)));
    value["preview"] = json!(mask_text(&crate::inbox_cmd::preview(&item.run.output, 160)));
    if full {
        value["output"] = json!(mask_text(&item.run.output));
    } else if let Some(map) = value.as_object_mut() {
        map.remove("output");
    }
    value
}

/// The inbox, newest first.
pub(crate) fn inbox(b: &DashBackend, limit: usize, unread_only: bool) -> ApiResult {
    let store = b.store()?;
    let tz = crate::inbox_cmd::zone(&b.cfg);
    let items = store.inbox(limit, unread_only).map_err(internal)?;
    Ok(json!({
        "unread": store.inbox_unread().map_err(internal)?,
        "items": items.iter().map(|i| inbox_json(i, tz, false)).collect::<Vec<_>>(),
    }))
}

/// One inbox result in full, marked read.
pub(crate) fn inbox_item(b: &DashBackend, id: i64) -> ApiResult {
    let store = b.store()?;
    let tz = crate::inbox_cmd::zone(&b.cfg);
    let item = crate::inbox_cmd::open(&store, &id.to_string()).map_err(ApiError::not_found)?;
    let mut value = inbox_json(&item, tz, true);
    value["unread"] = json!(false);
    // Whether the chat page can continue its conversation.
    value["conversation"] = json!(
        item.run
            .session_id
            .as_deref()
            .is_some_and(|s| store.session_exists(s).unwrap_or(false))
    );
    value["inbox_unread"] = json!(store.inbox_unread().map_err(internal)?);
    Ok(value)
}

/// Mark an inbox result read or unread, remove it, or read them all.
pub(crate) fn inbox_action(b: &DashBackend, id: i64, action: &str) -> ApiResult {
    let store = b.store()?;
    let now = chrono::Utc::now().timestamp();
    let found = match action {
        "read-all" => {
            store.mark_inbox_all_read(now).map_err(internal)?;
            true
        }
        "read" => store.mark_inbox_read(id, true, now).map_err(internal)?,
        "unread" => store.mark_inbox_read(id, false, now).map_err(internal)?,
        "remove" => store.remove_from_inbox(id).map_err(internal)?,
        other => {
            return Err(ApiError::bad_request(format!(
                "unknown inbox action `{other}`"
            )));
        }
    };
    if !found {
        return Err(ApiError::not_found(format!(
            "the inbox has no result #{id}"
        )));
    }
    Ok(json!({"ok": true, "unread": store.inbox_unread().map_err(internal)?}))
}

// ---- skills --------------------------------------------------------------

/// Turn a skill on or off (`skills_disabled` in config.toml).
pub(crate) fn toggle_skill(b: &DashBackend, name: &str, enabled: bool) -> ApiResult {
    let home = &b.cfg.home;
    if !enabled && oscar_skills::bundled::ESSENTIAL.contains(&name) {
        return Err(ApiError::bad_request(format!(
            "{name} stays on: it is how Oscar knows itself"
        )));
    }
    let lib = crate::library(&b.cfg);
    let known = lib.list().map_err(internal)?.iter().any(|s| s.name == name);
    let mut disabled = crate::disabled_skills(home);
    if !known && !disabled.iter().any(|d| d == name) {
        return Err(ApiError::not_found(format!("no skill {name}")));
    }
    disabled.retain(|d| d != name);
    if !enabled {
        disabled.push(name.to_string());
    }
    disabled.sort();
    disabled.dedup();
    if disabled.is_empty() {
        let _ = crate::config_cmd::unset_key(home, "skills_disabled");
    } else {
        crate::config_cmd::set_key(home, "skills_disabled", &disabled.join(", ")).map_err(bad)?;
    }
    Ok(json!({
        "ok": true,
        "name": name,
        "enabled": enabled,
        "message": if enabled {
            format!("{name} is on again: new conversations see it")
        } else {
            format!("{name} is off: left out of the index and never loaded")
        },
    }))
}

/// Skills the hub's sources offer.
pub(crate) async fn hub_search(b: &DashBackend, query: &str) -> ApiResult {
    if query.is_empty() {
        return Ok(json!({"hits": [], "errors": []}));
    }
    let client = crate::skills_hub::client(&b.cfg.home).map_err(internal)?;
    let (hits, errors) = client.search(query, 30).await;
    Ok(json!({
        "hits": hits.iter().map(|h| json!({
            "identifier": h.identifier,
            "name": h.name,
            "description": mask_text(&h.description),
            "hub": h.hub,
            "installs": h.installs,
        })).collect::<Vec<_>>(),
        "errors": errors.iter().map(|e| mask_text(e)).collect::<Vec<_>>(),
    }))
}

async fn hub_prepare(
    b: &DashBackend,
    source: &str,
) -> Result<oscar_skills::hub::Prepared, ApiError> {
    let parsed = oscar_skills::hub::Source::parse(source).map_err(bad)?;
    let fetched = crate::skills_hub::client(&b.cfg.home)
        .map_err(internal)?
        .fetch(&parsed)
        .await
        .map_err(bad)?;
    oscar_skills::hub::prepare(fetched, None).map_err(bad)
}

fn prepared_json(p: &oscar_skills::hub::Prepared) -> Value {
    json!({
        "name": p.name,
        "version": p.skill.version,
        "description": mask_text(&p.skill.description),
        "source": p.fetched.source,
        "kind": p.fetched.kind,
        "revision": p.fetched.revision,
        "files": p.files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
        "bytes": p.total_bytes(),
        "scripts": p.report.scripts,
        "lint": p.lint.iter().map(|l| json!({
            "severity": format!("{:?}", l.severity).to_lowercase(),
            "field": l.field,
            "message": mask_text(&l.message),
        })).collect::<Vec<_>>(),
        "findings": p.report.findings.iter().take(50).map(|f| json!({
            "level": f.level.label(),
            "rule": f.rule,
            "file": f.file,
            "line": f.line,
            "message": f.message,
        })).collect::<Vec<_>>(),
        "dangerous": p.report.dangerous(),
        "failures": p.failures().len(),
        "hash": p.hash,
    })
}

/// Fetch and scan a skill; nothing is installed.
pub(crate) async fn hub_preview(b: &DashBackend, source: &str) -> ApiResult {
    let prepared = hub_prepare(b, source).await?;
    Ok(prepared_json(&prepared))
}

/// Install a skill the owner previewed: the same checks as `oscar skills
/// install`, and only the exact content they saw (its hash).
pub(crate) async fn hub_install(
    b: &DashBackend,
    source: &str,
    confirm: &str,
    force: bool,
) -> ApiResult {
    let prepared = hub_prepare(b, source).await?;
    if prepared.hash != confirm {
        return Err(ApiError::new(
            409,
            "the skill changed since the preview; preview it again and read it",
        ));
    }
    if !prepared.failures().is_empty() {
        return Err(bad(format!(
            "not installed: {} fails the lint; fix it at its source",
            prepared.name
        )));
    }
    if prepared.report.dangerous() && !force {
        return Err(bad(format!(
            "not installed: the scan found dangerous content in {}; read the findings, then \
             install anyway if you are sure",
            prepared.name
        )));
    }
    let lib = crate::skills_hub::library_at(&b.cfg.home);
    let dir = oscar_skills::hub::install(&lib, &prepared, false).map_err(bad)?;
    Ok(json!({
        "ok": true,
        "name": prepared.name,
        "message": format!("installed {} → {}", prepared.name, dir.display()),
    }))
}

/// The curator's state and the archived skills.
pub(crate) fn curator(b: &DashBackend) -> ApiResult {
    let lib = crate::library(&b.cfg);
    let state = oscar_skills::curator::State::load(&lib);
    let archived = lib.archived().unwrap_or_default();
    Ok(json!({
        "last_run": state.last_run_at.map(|t| t.to_rfc3339()),
        "runs": state.run_count,
        "last_summary": state.last_summary.as_deref().map(mask_text),
        "archived": archived,
    }))
}

// ---- MCP -------------------------------------------------------------------

/// A sign-in started from the page, finishing in the background.
#[derive(Default)]
pub(crate) struct Login {
    /// What the page shows: the address to open, or a device code.
    pub notice: Mutex<Option<Value>>,
    /// Pasted redirect addresses go here.
    pub paste: Mutex<Option<tokio::sync::mpsc::Sender<String>>>,
    /// `None` while waiting; then "signed in …" or "failed: …".
    pub outcome: Mutex<Option<String>>,
}

pub(crate) type Logins = Mutex<HashMap<String, Arc<Login>>>;

fn mcp_raw(home: &Path) -> Result<Value, ApiError> {
    crate::mcp_cmd::read_raw(home).map_err(bad)
}

fn server_json(home: &Path, name: &str, raw: &Value, enabled: bool, logins: &Logins) -> Value {
    let lookup = crate::mcp_cmd::lookup(home);
    let config: Option<oscar_mcp::config::ServerConfig> = serde_json::from_value(raw.clone()).ok();
    let (transport, auth, status, tools) = match &config {
        Some(c) => {
            let s = crate::mcp_cmd::status(home, name, c, &lookup);
            let tools: Vec<Value> = oscar_mcp::cache::read(home, name, c)
                .unwrap_or_default()
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": mask_text(&t.description.chars().take(200).collect::<String>()),
                    })
                })
                .collect();
            (
                crate::mcp_cmd::transport_text(c),
                c.auth().as_str().to_string(),
                if enabled {
                    s.text
                } else {
                    "disabled".to_string()
                },
                tools,
            )
        }
        None => (
            "?".into(),
            "?".into(),
            "invalid entry in mcp.json".into(),
            Vec::new(),
        ),
    };
    let login = logins
        .lock()
        .ok()
        .and_then(|l| l.get(name).cloned())
        .map(|l| {
            json!({
                "notice": l.notice.lock().ok().and_then(|n| n.clone()),
                "outcome": l.outcome.lock().ok().and_then(|o| o.clone()),
            })
        });
    json!({
        "name": name,
        "enabled": enabled,
        "transport": mask_text(&transport),
        "auth": auth,
        "status": mask_text(&status),
        "tools": tools,
        "login": login,
        "plugin": name.starts_with("plugin-"),
    })
}

/// Every server in mcp.json (turned off ones too), with their cached tools
/// and sign-in state.
pub(crate) fn mcp(b: &DashBackend) -> ApiResult {
    let home = &b.cfg.home;
    let raw = mcp_raw(home)?;
    let mut servers = Vec::new();
    if let Some(map) = raw.get("servers").and_then(Value::as_object) {
        for (name, entry) in map {
            let enabled = entry.get("enabled").and_then(Value::as_bool) != Some(false);
            servers.push(server_json(home, name, entry, enabled, &b.logins));
        }
    }
    let plugin_servers: Vec<Value> =
        crate::plugins::mcp_servers(home, &crate::mcp_cmd::lookup(home))
            .0
            .into_iter()
            .map(|(name, _)| json!({"name": name}))
            .collect();
    let catalog: Vec<Value> = oscar_mcp::catalog::entries()
        .iter()
        .map(|e| json!({"name": e.name, "description": e.description}))
        .collect();
    Ok(json!({
        "file": oscar_mcp::config::McpConfig::path(home).display().to_string(),
        "servers": servers,
        "plugin_servers": plugin_servers,
        "catalog": catalog,
    }))
}

/// Add a server: a catalog name alone, or a custom `command` (with `args`
/// and `env`) or `url` (with `headers` and `auth`).
pub(crate) fn mcp_add(b: &DashBackend, spec: &Value) -> ApiResult {
    use oscar_mcp::config::{AuthKind, ServerConfig};
    let home = &b.cfg.home;
    let name = text_field(spec, "name").unwrap_or_default();
    oscar_mcp::config::check_name(&name).map_err(bad)?;
    let mut raw = mcp_raw(home)?;
    if raw["servers"].get(&name).is_some() {
        return Err(bad(format!(
            "'{name}' is already configured; remove it first"
        )));
    }
    let strings = |key: &str| -> Vec<String> {
        spec.get(key)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let pairs = |key: &str| -> Result<std::collections::BTreeMap<String, String>, ApiError> {
        let mut out = std::collections::BTreeMap::new();
        if let Some(map) = spec.get(key).and_then(Value::as_object) {
            for (k, v) in map {
                let v = v
                    .as_str()
                    .ok_or_else(|| bad(format!("{key}.{k} must be text")))?;
                // Values that look like secrets belong in credentials.env,
                // referenced as ${NAME}.
                if oscar_core::secret::looks_like_secret(v).is_some() {
                    return Err(bad(format!(
                        "{key}.{k} looks like a secret: save it as a secret (credentials.env) \
                         and write ${{NAME}} here"
                    )));
                }
                out.insert(k.clone(), v.to_string());
            }
        }
        Ok(out)
    };
    let mut config = match (text_field(spec, "command"), text_field(spec, "url")) {
        (Some(command), None) if !command.is_empty() => {
            let mut c = ServerConfig::stdio(command, strings("args"));
            c.env = pairs("env")?;
            c
        }
        (None, Some(url)) if !url.is_empty() => {
            if !url.contains("${") && !(url.starts_with("https://") || url.starts_with("http://")) {
                return Err(bad("the url must start with https:// or http://"));
            }
            let mut c = ServerConfig::http(url);
            c.headers = pairs("headers")?;
            if text_field(spec, "auth").as_deref() == Some("oauth") {
                c.auth = Some(AuthKind::Oauth);
            }
            c
        }
        (None, None) => match oscar_mcp::catalog::get(&name) {
            Some(entry) => {
                let lookup = crate::mcp_cmd::lookup(home);
                let available = |var: &str| lookup(var).is_some();
                entry.server_config(&available)
            }
            None => {
                return Err(bad(format!(
                    "'{name}' is not in the catalog; give a command or a url"
                )));
            }
        },
        _ => return Err(bad("give a command or a url, not both")),
    };
    if let Some(t) = spec.get("timeout").and_then(Value::as_u64) {
        config.timeout = Some(t.clamp(1, 3600));
    }
    config.transport().map_err(bad)?;
    raw["servers"][&name] = serde_json::to_value(&config).map_err(internal)?;
    crate::mcp_cmd::write_raw(home, &raw).map_err(internal)?;
    let _ = oscar_mcp::cache::remove(home, &name);
    Ok(json!({
        "ok": true,
        "message": if config.is_oauth() {
            format!("added {name}; sign in to it next")
        } else {
            format!("added {name}; refresh it to check the connection")
        },
    }))
}

/// `remove`, `enable`, `disable` or `logout` a server. Turning one off
/// sets `"enabled": false` on its entry (it is not started and its tools
/// are not offered); turning it on removes that.
pub(crate) fn mcp_action(b: &DashBackend, name: &str, action: &str) -> ApiResult {
    let home = &b.cfg.home;
    let mut raw = mcp_raw(home)?;
    let message = match action {
        "remove" => {
            let removed = raw["servers"].as_object_mut().and_then(|m| m.remove(name));
            if removed.is_none() {
                return Err(ApiError::not_found(format!("'{name}' is not configured")));
            }
            crate::mcp_cmd::write_raw(home, &raw).map_err(internal)?;
            let _ = oscar_mcp::cache::remove(home, name);
            let _ = oscar_mcp::oauth::remove(home, name);
            format!("removed {name} (its tool cache and sign-in too)")
        }
        "disable" | "enable" => {
            let entry = raw["servers"]
                .get_mut(name)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| ApiError::not_found(format!("'{name}' is not configured")))?;
            if action == "disable" {
                entry.insert("enabled".into(), json!(false));
            } else {
                entry.remove("enabled");
            }
            crate::mcp_cmd::write_raw(home, &raw).map_err(internal)?;
            if action == "disable" {
                format!("{name} is off: new conversations do not start it")
            } else {
                format!("{name} is on: new conversations load it")
            }
        }
        "logout" => match oscar_mcp::oauth::remove(home, name) {
            Ok(true) => format!("signed out of {name}"),
            Ok(false) => format!("no saved sign-in for {name}"),
            Err(e) => return Err(internal(e)),
        },
        other => return Err(bad(format!("no MCP action {other}"))),
    };
    Ok(json!({"ok": true, "message": message}))
}

fn enabled_config(
    home: &Path,
    name: &str,
) -> Result<
    (
        oscar_mcp::config::McpConfig,
        oscar_mcp::config::ServerConfig,
    ),
    ApiError,
> {
    let config = oscar_mcp::config::McpConfig::load(&oscar_mcp::config::McpConfig::path(home))
        .map_err(bad)?;
    let server =
        config.servers.get(name).cloned().ok_or_else(|| {
            ApiError::not_found(format!("'{name}' is not configured (or is off)"))
        })?;
    Ok((config, server))
}

/// Connect to a server and cache its tools.
pub(crate) async fn mcp_refresh(b: &DashBackend, name: &str) -> ApiResult {
    let home = b.cfg.home.clone();
    let (config, _) = enabled_config(&home, name)?;
    let manager = oscar_mcp::McpManager::from_config(config)
        .with_home(&home)
        .with_lookup(crate::mcp_cmd::lookup(&home));
    match tokio::time::timeout(Duration::from_secs(30), manager.open(name)).await {
        Ok(Ok(client)) => Ok(json!({
            "ok": true,
            "message": format!("{name}: {} tools cached", client.tools().len()),
        })),
        Ok(Err(e)) => Err(bad(format!("{name}: {e}"))),
        Err(_) => Err(ApiError::new(
            504,
            format!("{name} did not answer within 30s"),
        )),
    }
}

/// Start an OAuth sign-in. The page gets the address to open (or a device
/// code) as soon as there is one; the sign-in completes in the background
/// when the browser comes back to Oscar's loopback address (on this
/// machine), or when the page sends the address the browser ended on.
pub(crate) async fn mcp_login(b: &DashBackend, name: &str) -> ApiResult {
    use oscar_mcp::oauth::{LoginOptions, Notice};
    let home = b.cfg.home.clone();
    let (config, server) = enabled_config(&home, name)?;
    if !server.is_oauth() {
        return Err(bad(format!("'{name}' does not sign in with OAuth")));
    }
    // One sign-in at a time per server: a waiting one is shown again.
    let existing = b.logins.lock().ok().and_then(|l| l.get(name).cloned());
    if let Some(login) = existing
        && login.outcome.lock().ok().is_some_and(|o| o.is_none())
        && let Some(notice) = login.notice.lock().ok().and_then(|n| n.clone())
    {
        return Ok(json!({"ok": true, "notice": notice, "waiting": true}));
    }
    let login = Arc::new(Login::default());
    if let Ok(mut logins) = b.logins.lock() {
        logins.insert(name.to_string(), login.clone());
    }
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    if let Ok(mut paste) = login.paste.lock() {
        *paste = Some(tx);
    }
    let seen = login.clone();
    let notify: Arc<dyn Fn(Notice) + Send + Sync> = Arc::new(move |notice| {
        let value = match notice {
            Notice::OpenUrl { url, redirect_uri } => {
                json!({"url": url, "redirect_uri": redirect_uri})
            }
            Notice::DeviceCode {
                uri,
                code,
                complete,
            } => json!({"device_uri": uri, "code": code, "complete": complete}),
            Notice::PasteIgnored(reason) => json!({"ignored": reason}),
        };
        if let Ok(mut slot) = seen.notice.lock() {
            *slot = Some(value);
        }
    });
    let mut options = LoginOptions::new(notify);
    options.headless = true;
    options.paste = Some(rx);
    let lookup = crate::mcp_cmd::lookup(&home);
    let task_login = login.clone();
    let server_name = name.to_string();
    tokio::spawn(async move {
        let result = oscar_mcp::oauth::login(&server_name, &server, &home, &lookup, options).await;
        let outcome = match result {
            Ok(_) => {
                // Fill the tool cache, as the command line does.
                let manager = oscar_mcp::McpManager::from_config(config)
                    .with_home(&home)
                    .with_lookup(lookup);
                let tools =
                    match tokio::time::timeout(Duration::from_secs(30), manager.open(&server_name))
                        .await
                    {
                        Ok(Ok(client)) => format!("; {} tools cached", client.tools().len()),
                        _ => "; refresh it to cache its tools".to_string(),
                    };
                format!("signed in{tools}")
            }
            Err(e) => format!("failed: {}", mask_text(&e)),
        };
        if let Ok(mut slot) = task_login.outcome.lock() {
            *slot = Some(outcome);
        }
        if let Ok(mut paste) = task_login.paste.lock() {
            *paste = None;
        }
    });
    // The address (or code) comes quickly; the page shows it.
    for _ in 0..150 {
        if let Some(notice) = login.notice.lock().ok().and_then(|n| n.clone()) {
            return Ok(json!({"ok": true, "notice": notice}));
        }
        if let Some(outcome) = login.outcome.lock().ok().and_then(|o| o.clone()) {
            return Err(bad(outcome));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(ApiError::new(
        504,
        format!("{name} did not offer a sign-in address in time"),
    ))
}

/// The address the browser ended on, for a waiting sign-in.
pub(crate) fn mcp_login_paste(b: &DashBackend, name: &str, url: &str) -> ApiResult {
    let login = b
        .logins
        .lock()
        .ok()
        .and_then(|l| l.get(name).cloned())
        .ok_or_else(|| ApiError::not_found(format!("no sign-in to {name} is waiting")))?;
    let sender = login
        .paste
        .lock()
        .ok()
        .and_then(|p| p.clone())
        .ok_or_else(|| ApiError::new(410, format!("the sign-in to {name} is over")))?;
    sender
        .try_send(url.trim().to_string())
        .map_err(|_| ApiError::new(409, "the sign-in is busy; try again"))?;
    Ok(json!({"ok": true, "message": "sent; the sign-in finishes in a moment"}))
}

// ---- channels --------------------------------------------------------------

/// Settings the Channels page edits, per platform (`<platform>_<key>`).
const CHANNEL_KEYS: [&str; 5] = [
    "allowed_users",
    "admins",
    "home_channel",
    "progress",
    "require_mention",
];

/// The secrets each platform needs, write-only.
fn channel_secrets(platform: &str) -> &'static [&'static str] {
    match platform {
        "matrix" => &[
            "MATRIX_HOMESERVER",
            "MATRIX_ACCESS_TOKEN",
            "MATRIX_RECOVERY_KEY",
        ],
        "telegram" => &["TELEGRAM_BOT_TOKEN"],
        "discord" => &["DISCORD_BOT_TOKEN"],
        "slack" => &["SLACK_BOT_TOKEN", "SLACK_APP_TOKEN"],
        _ => &[],
    }
}

/// Every platform's settings (secrets only as set or not), and pairing.
pub(crate) fn channels(b: &DashBackend) -> ApiResult {
    let home = &b.cfg.home;
    let lookup = Lookup::load(home);
    let file = crate::config_cmd::current(home).unwrap_or_default();
    let credentials = Credentials::load(home).ok();
    let platforms: Vec<Value> = crate::gateway_cmd::Which::ALL
        .into_iter()
        .map(|which| {
            let platform = which.name();
            let prefix = platform.to_ascii_uppercase();
            let settings: Vec<Value> = CHANNEL_KEYS
                .iter()
                .map(|key| {
                    let config_key = format!("{platform}_{key}");
                    let var = format!("{prefix}_{}", key.to_ascii_uppercase());
                    json!({
                        "key": key,
                        "value": file.get(&config_key).map(|v| mask_text(v)),
                        "effective": lookup.get(&var).map(|v| mask_text(&v)),
                        "variable": var,
                    })
                })
                .collect();
            let secrets: Vec<Value> = channel_secrets(platform)
                .iter()
                .map(|name| {
                    let in_file = credentials
                        .as_ref()
                        .and_then(|c| c.get(name))
                        .is_some_and(|v| !v.trim().is_empty());
                    json!({
                        "name": name,
                        "set": lookup.get(name).is_some(),
                        "in_credentials": in_file,
                    })
                })
                .collect();
            json!({
                "platform": platform,
                "configured": which.configured(&lookup),
                "pairing": crate::pairing::enabled(&lookup, platform),
                "settings": settings,
                "secrets": secrets,
            })
        })
        .collect();
    let pairing = crate::pairing::Pairing::open(home);
    let now = crate::pairing::now();
    let (pending, approved) = pairing.list(now);
    let when = |t: i64| chrono::DateTime::from_timestamp(t, 0).map(|t| t.to_rfc3339());
    Ok(json!({
        "platforms": platforms,
        "pending": pending.iter().map(|p| json!({
            "code": crate::pairing::shown(&p.code),
            "platform": p.platform,
            "user": mask_text(&p.user),
            "created": when(p.created),
            "expires": when(p.expires),
        })).collect::<Vec<_>>(),
        "approved": approved.iter().map(|a| json!({
            "platform": a.platform,
            "user": mask_text(&a.user),
            "at": when(a.at),
            "by": a.by,
        })).collect::<Vec<_>>(),
        "note": "the gateway reads these when it starts: restart it after a change",
    }))
}

/// Change one of a platform's settings (an empty value removes it).
pub(crate) fn set_channel(b: &DashBackend, platform: &str, key: &str, value: &str) -> ApiResult {
    if !CHANNEL_KEYS.contains(&key) {
        return Err(bad(format!(
            "settable here: {} (more in Config)",
            CHANNEL_KEYS.join(", ")
        )));
    }
    let value = value.trim();
    if value.chars().any(char::is_control) || value.chars().count() > 2000 {
        return Err(bad("the value is one line of at most 2000 characters"));
    }
    match key {
        "progress" if !value.is_empty() && oscar_gateway::ProgressMode::parse(value).is_none() => {
            return Err(bad("progress is off, new, all or verbose"));
        }
        "require_mention"
            if !value.is_empty()
                && !matches!(
                    value.to_ascii_lowercase().as_str(),
                    "on" | "off" | "true" | "false" | "yes" | "no" | "1" | "0"
                ) =>
        {
            return Err(bad("require_mention is on or off"));
        }
        _ => {}
    }
    let home = &b.cfg.home;
    let config_key = format!("{platform}_{key}");
    let message = if value.is_empty() {
        crate::config_cmd::unset_key(home, &config_key).map_err(bad)?
    } else {
        crate::config_cmd::set_key(home, &config_key, value).map_err(bad)?
    };
    Ok(json!({
        "ok": true,
        "message": format!("{}; restart the gateway for it to take effect", mask_text(&message)),
    }))
}

/// Save one of a platform's secrets to credentials.env. Write-only.
pub(crate) fn set_channel_secret(
    b: &DashBackend,
    platform: &str,
    name: &str,
    value: &str,
) -> ApiResult {
    if !channel_secrets(platform).contains(&name) {
        return Err(bad(format!(
            "{platform}'s secrets are {}",
            channel_secrets(platform).join(", ")
        )));
    }
    let value = value.trim();
    if value.is_empty() || value.chars().count() > 8192 || value.chars().any(char::is_control) {
        return Err(bad("the value is one line of text"));
    }
    let mut credentials = Credentials::load(&b.cfg.home).map_err(internal)?;
    credentials.set(name, value);
    credentials.save().map_err(internal)?;
    if is_secret_name(name) || name.ends_with("HOMESERVER") {
        oscar_core::register_secret(value);
    }
    Ok(json!({
        "ok": true,
        "message": format!(
            "{name} saved to credentials.env (mode 600); it is never shown here. Restart the \
             gateway for it to take effect."
        ),
    }))
}

/// Approve or refuse a pairing code.
pub(crate) fn pairing_action(
    b: &DashBackend,
    code: &str,
    approve: bool,
    platform: Option<&str>,
) -> ApiResult {
    let pairing = crate::pairing::Pairing::open(&b.cfg.home);
    let now = crate::pairing::now();
    let message = if approve {
        let a = pairing
            .approve(code, platform, "the dashboard", now)
            .map_err(bad)?;
        format!(
            "approved {} on {}: they may talk to Oscar now (a running gateway welcomes them)",
            mask_text(&a.user),
            a.platform
        )
    } else {
        let p = pairing.deny(code, platform, now).map_err(bad)?;
        format!(
            "refused the code of {} on {}",
            mask_text(&p.user),
            p.platform
        )
    };
    Ok(json!({"ok": true, "message": message}))
}

// ---- the gateway -------------------------------------------------------------

/// The gateway of this home: service, state, processes, platforms; and
/// every profile's, briefly.
pub(crate) fn gateway(b: &DashBackend) -> ApiResult {
    let home = &b.cfg.home;
    let rows = crate::gateway_cmd::gateway_rows(home);
    let row_json = |r: &crate::gateway_cmd::GatewayRow| {
        json!({
            "profile": r.profile,
            "home": r.home.display().to_string(),
            "current": r.current,
            "unit": r.unit,
            "service": r.service,
            "state": r.state(),
            "running": r.running.iter().map(|(pid, what)| json!({"pid": pid, "what": what})).collect::<Vec<_>>(),
            "platforms": r.platforms,
        })
    };
    let this = rows.iter().find(|r| r.current);
    Ok(json!({
        "summary": mask_text(&crate::ops::gateway_state(home)),
        "this": this.map(row_json),
        "installed": crate::service::installed(home).is_some(),
        "profiles": rows.iter().filter(|r| r.has_gateway()).map(row_json).collect::<Vec<_>>(),
        "boot_prompt": Lookup::load(home).get("OSCAR_BOOT_PROMPT"),
    }))
}

/// Start, stop or restart the gateway service (systemd, through the same
/// module as `oscar gateway start|stop|restart`).
pub(crate) fn gateway_control(b: &DashBackend, verb: &str) -> ApiResult {
    let (code, output) = crate::service::act(&b.cfg.home, verb).map_err(bad)?;
    let output = mask_text(output.trim());
    if code != 0 {
        return Err(bad(format!(
            "`systemctl {verb}` failed (exit status {code}){}",
            if output.is_empty() {
                String::new()
            } else {
                format!(": {output}")
            }
        )));
    }
    Ok(json!({
        "ok": true,
        "message": format!("gateway service: {verb} done"),
        "summary": mask_text(&crate::ops::gateway_state(&b.cfg.home)),
    }))
}

// ---- hooks -------------------------------------------------------------------

/// Every hook with its consent, and the event webhooks.
pub(crate) fn hooks(b: &DashBackend) -> ApiResult {
    let home = &b.cfg.home;
    let all = crate::hooks::configured_all(home);
    let (webhooks, problems) = crate::event_webhooks::load(home);
    Ok(json!({
        "events": crate::config::HOOK_EVENTS,
        "hooks": all.iter().enumerate().map(|(i, (h, consent))| json!({
            "number": i + 1,
            "event": h.event.name(),
            "command": mask_text(&h.command),
            "tools": h.tools,
            "timeout": h.timeout.as_secs(),
            "block_on_error": h.block_on_error,
            "source": h.plugin.as_ref().map(|p| format!("plugin {p}")).unwrap_or_else(|| "config.toml".into()),
            "consent": consent.label(),
            "runs": consent.runs(),
        })).collect::<Vec<_>>(),
        "consent_recorded": crate::hooks::Allowed::load(home).recorded(),
        "webhooks": webhooks.iter().map(|w| json!({
            "url": crate::event_webhooks::shown_url(&w.url),
            "events": w.events,
            "retries": w.retries,
        })).collect::<Vec<_>>(),
        "problems": problems.iter().map(|p| mask_text(p)).collect::<Vec<_>>(),
        "note": "consent is given on the command line (`oscar hooks allow`), where the commands can be read in full",
    }))
}

/// Run the hooks of one event with a made-up event, as `oscar hooks test`.
pub(crate) async fn test_hook(b: &DashBackend, event: &str, tool: &str) -> ApiResult {
    use crate::hooks::{Consent, Event, Run};
    let kind = Event::parse(event).ok_or_else(|| {
        bad(format!(
            "`{event}` is not an event; events are {}",
            crate::config::HOOK_EVENTS.join(", ")
        ))
    })?;
    let workspace = b.cfg.workspace.clone();
    let payload = crate::hooks_cmd::sample(kind, tool, &workspace);
    let list: Vec<(crate::hooks::Hook, Consent)> = crate::hooks::configured_all(&b.cfg.home)
        .into_iter()
        .filter(|(h, _)| h.event == kind)
        .filter(|(h, _)| !kind.about_a_tool() || h.applies_to(tool))
        .collect();
    let mut results = Vec::new();
    for (hook, consent) in &list {
        if *consent == Consent::NotAllowed {
            results.push(json!({
                "command": mask_text(&hook.command),
                "outcome": "not run: not allowed (new or changed since `oscar hooks allow`)",
                "broken": true,
            }));
            continue;
        }
        let started = std::time::Instant::now();
        let ran = crate::hooks::run(hook, &payload, &workspace).await;
        let (line, broken) = crate::hooks_cmd::outcome(hook, &ran, started.elapsed());
        let (stdout, stderr) = match &ran {
            Run::Exited { stdout, stderr, .. } => (
                mask_text(stdout.trim())
                    .chars()
                    .take(2000)
                    .collect::<String>(),
                mask_text(stderr.trim())
                    .chars()
                    .take(2000)
                    .collect::<String>(),
            ),
            Run::Failed(_) => (String::new(), String::new()),
        };
        results.push(json!({
            "command": mask_text(&hook.command),
            "outcome": mask_text(&line),
            "broken": broken,
            "stdout": stdout,
            "stderr": stderr,
        }));
    }
    Ok(json!({"event": kind.name(), "payload": payload, "results": results}))
}

// ---- plugins -----------------------------------------------------------------

/// Installed plugins and the pages of enabled ones.
pub(crate) fn plugins(b: &DashBackend) -> ApiResult {
    let home = &b.cfg.home;
    let plugins = oscar_plugins::Plugins::new(home);
    let lock = plugins.lock().unwrap_or_default();
    let found = plugins.discover(env!("CARGO_PKG_VERSION"));
    let pages = crate::plugins::pages(home);
    Ok(json!({
        "plugins": found.iter().map(|f| json!({
            "name": f.name,
            "version": f.manifest.as_ref().map(|m| m.version.clone()),
            "description": f.manifest.as_ref().map(|m| mask_text(&m.description)),
            "status": f.status.label(),
            "source": lock.plugins.get(&f.name).map(|i| mask_text(&i.source)),
            "permissions": f.manifest.as_ref().map(|m| m.permissions.lines()).unwrap_or_default(),
        })).collect::<Vec<_>>(),
        "pages": pages.iter().map(|(plugin, page)| json!({
            "plugin": plugin,
            "title": page.title,
            "file": page.file,
        })).collect::<Vec<_>>(),
    }))
}

/// A file of a plugin's dashboard folder.
pub(crate) fn plugin_file(
    b: &DashBackend,
    plugin: &str,
    path: &str,
) -> Result<(String, Vec<u8>), ApiError> {
    crate::plugins::page_file(&b.cfg.home, plugin, path)
        .map(|(mime, bytes)| (mime.to_string(), bytes))
        .map_err(ApiError::not_found)
}
