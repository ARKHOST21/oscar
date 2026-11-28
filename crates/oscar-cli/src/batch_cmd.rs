//! `oscar batch <prompts.jsonl> --out <dir>`: many prompts, nobody watching.
//!
//! Each line of the input is a prompt: a JSON object (`{"id": "a1",
//! "prompt": "…"}`; `task`, `input` or `text` work as `prompt`) or a JSON
//! string. A line without an id gets its line number. Every prompt runs as
//! its own session, in its own empty temporary workspace (the real one only
//! with `--workspace`, given explicitly), with up to `--workers` at a time.
//!
//! Results go to `<dir>/results.jsonl`, one line per prompt as it finishes:
//! the id, the outcome (`done`, `refused`: a call needed an approval nobody
//! could give, `error`), the answer, the conversation, the tool calls, the
//! tokens and cost. Running the same command again skips the prompts that
//! already have a result (`--retry-failed` runs the errors again), so a
//! batch that was stopped carries on where it was. `<dir>/summary.json` says
//! how it went.
//!
//! Unattended, so: approvals are `never` (every call that needs approval is
//! refused) unless `--approve auto` is given (then what is not dangerous
//! runs, written to the audit log); dangerous commands are always refused,
//! as nobody is there. Tools that need a person (`clarify`) are not offered,
//! and memory is left out unless `--toolsets` names it, so a batch does not
//! write to what Oscar remembers about you.

use crate::{Agent, AgentEvent, ApproveMode, Approver, Cfg, Decision, SessionWriter, Store};
use crate::{ToolContext, toolsets};
use anyhow::{Result, anyhow, bail};
use futures_util::StreamExt;
use oscar_core::Message;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// The most prompts that run at the same time.
pub const MAX_WORKERS: usize = 16;

/// The model calls one prompt may make when nothing else is set.
const DEFAULT_MAX_TURNS: usize = 50;

#[derive(clap::Args, Debug)]
pub(crate) struct BatchArgs {
    /// The prompts: JSON lines, each `{"id": …, "prompt": …}` or a string.
    pub prompts: PathBuf,
    /// Where results go (`results.jsonl`, `summary.json`); created if
    /// missing. Running again with the same folder resumes.
    #[arg(long, value_name = "DIR")]
    pub out: PathBuf,
    /// How many prompts run at the same time (1-16).
    #[arg(long, default_value_t = 1, value_name = "N")]
    pub workers: usize,
    /// Run again the prompts whose earlier result was an error.
    #[arg(long)]
    pub retry_failed: bool,
    /// Keep each prompt's workspace in `<out>/workspaces/<id>` instead of
    /// removing it.
    #[arg(long)]
    pub keep_workspaces: bool,
    /// Offer only these tools or groups (comma-separated, e.g.
    /// `files,shell,web`).
    #[arg(
        long = "toolsets",
        short = 't',
        visible_alias = "tools",
        value_name = "LIST"
    )]
    pub tools: Option<String>,
    /// Do not offer these tools or groups (memory is left out unless
    /// --toolsets names what to offer).
    #[arg(long, value_name = "LIST")]
    pub no_tools: Option<String>,
}

/// One prompt of the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub id: String,
    pub prompt: String,
    /// The line it came from (1-based).
    pub line: usize,
}

/// Read the prompts: one per non-empty line; ids must be unique.
pub(crate) fn read_items(text: &str) -> Result<Vec<Item>, String> {
    let mut items = Vec::new();
    let mut seen = BTreeSet::new();
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let raw = raw.trim();
        if raw.is_empty() || raw.starts_with("//") {
            continue;
        }
        let value: Value = serde_json::from_str(raw)
            .map_err(|e| format!("line {line}: not JSON ({e}); write {{\"prompt\": \"…\"}}"))?;
        let (id, prompt) = match &value {
            Value::String(prompt) => (None, prompt.clone()),
            Value::Object(map) => {
                let prompt = ["prompt", "task", "input", "text"]
                    .iter()
                    .find_map(|k| map.get(*k).and_then(Value::as_str))
                    .ok_or_else(|| format!("line {line}: no \"prompt\""))?
                    .to_string();
                let id = match map.get("id") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(s.trim().to_string()),
                    Some(Value::Number(n)) => Some(n.to_string()),
                    Some(_) => return Err(format!("line {line}: \"id\" must be text or a number")),
                };
                (id, prompt)
            }
            _ => return Err(format!("line {line}: a prompt is an object or a string")),
        };
        if prompt.trim().is_empty() {
            return Err(format!("line {line}: the prompt is empty"));
        }
        let id = id
            .filter(|i| !i.is_empty())
            .unwrap_or_else(|| line.to_string());
        if id.len() > 128 || id.chars().any(|c| c.is_control()) {
            return Err(format!(
                "line {line}: the id is too long or has control characters"
            ));
        }
        if !seen.insert(id.clone()) {
            return Err(format!("line {line}: the id `{id}` is used twice"));
        }
        items.push(Item { id, prompt, line });
    }
    if items.is_empty() {
        return Err("no prompts in the file".into());
    }
    Ok(items)
}

/// The ids that already have a result to keep: everything recorded, except
/// errors when they are to run again.
pub(crate) fn finished_ids(results: &str, retry_failed: bool) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in results.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(id) = value["id"].as_str() else {
            continue;
        };
        if retry_failed && value["outcome"] == "error" {
            out.remove(id);
        } else {
            out.insert(id.to_string());
        }
    }
    out
}

/// A name safe for a folder: letters, digits, `-`, `_` and `.`.
fn folder_name(id: &str) -> String {
    let clean: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean = clean.trim_matches('.').to_string();
    if clean.is_empty() {
        "prompt".into()
    } else {
        clean
    }
}

/// The approval mode a batch runs with: `never`, unless `--approve auto` was
/// given on the command line (the configured `approve` does not count).
pub(crate) fn batch_mode(mode: ApproveMode, given: bool) -> Result<ApproveMode, String> {
    if !given {
        return Ok(ApproveMode::Never);
    }
    match mode {
        ApproveMode::Never | ApproveMode::Auto => Ok(mode),
        other => Err(format!(
            "a batch runs unattended: --approve never (the default) or auto, not {}",
            crate::live::mode_name(other)
        )),
    }
}

/// Approvals with nobody there: under `auto` what is not dangerous runs
/// (written to the audit log), everything else is refused at once.
struct Unattended {
    mode: ApproveMode,
    audit: PathBuf,
    session: String,
    refused: Mutex<Vec<String>>,
}

impl Unattended {
    fn refuse(&self, prompt: &oscar_core::ApprovalPrompt, why: &str) -> Decision {
        let first = prompt.detail.lines().next().unwrap_or("").trim();
        let what: String = first.chars().take(120).collect();
        if let Ok(mut list) = self.refused.lock() {
            list.push(format!("{}: {what} ({why})", prompt.tool));
        }
        Decision::Deny(format!(
            "{why}: nobody is attached to this run (a batch, or a prompt sent over MCP). Do not \
             retry it; find a way that needs no approval, or say in your answer what you would \
             have needed."
        ))
    }
}

#[async_trait::async_trait]
impl Approver for Unattended {
    async fn ask(&self, prompt: &oscar_core::ApprovalPrompt) -> Decision {
        if prompt.dangerous {
            return self.refuse(prompt, "dangerous command refused");
        }
        match self.mode {
            ApproveMode::Auto => match crate::audit_auto(&self.audit, &self.session, prompt) {
                Ok(()) => Decision::Allow,
                Err(e) => self.refuse(prompt, &format!("the audit log is unavailable ({e})")),
            },
            _ => self.refuse(prompt, "needs approval (approvals: never)"),
        }
    }
}

/// What one prompt came to, as its results line.
async fn run_one(
    cfg: &Cfg,
    mode: ApproveMode,
    item: &Item,
    session: &str,
    store: &Arc<Mutex<Store>>,
    stop: &oscar_core::TurnControl,
) -> Value {
    let mut base = json!({
        "id": item.id,
        "line": item.line,
        "prompt": oscar_core::redact(&item.prompt),
    });
    let title = format!("batch {}", item.id);
    let out = unattended_turn(cfg, mode, &item.prompt, session, store, stop, Some(&title)).await;
    if let (Value::Object(base), Value::Object(out)) = (&mut base, out) {
        base.extend(out);
    }
    base
}

/// One turn of `session` on `prompt` with nobody attached (a batch prompt,
/// a prompt sent over `oscar mcp serve`): approvals as `mode` says without
/// ever asking (see [`Unattended`]), no tools that need a person, the
/// session recorded as usual. What it came to, as JSON: the outcome
/// (`done`, `refused`, `error`, `interrupted`), the answer, the
/// conversation, the tool calls, tokens and cost, all text redacted.
pub(crate) async fn unattended_turn(
    cfg: &Cfg,
    mode: ApproveMode,
    prompt: &str,
    session: &str,
    store: &Arc<Mutex<Store>>,
    stop: &oscar_core::TurnControl,
    title: Option<&str>,
) -> Value {
    let started = chrono::Utc::now();
    let clock = std::time::Instant::now();
    let base = json!({
        "session": session,
        "workspace": cfg.workspace.display().to_string(),
        "started_at": started.to_rfc3339(),
    });
    let fail = |e: String| {
        let mut out = base.clone();
        out["outcome"] = json!("error");
        out["error"] = json!(oscar_core::redact(&e));
        out["duration_ms"] = json!(clock.elapsed().as_millis() as u64);
        out
    };
    let (provider, model) = match cfg.provider() {
        Ok(found) => found,
        Err(e) => return fail(format!("{e:#}")),
    };
    if let Err(e) = crate::ensure_session(store, session, &model, cfg) {
        return fail(format!("{e:#}"));
    }
    if let Some(title) = title
        && let Ok(s) = store.lock()
    {
        let _ = s.set_title_if_unset(session, title);
    }
    let jobs = Arc::new(Unattended {
        mode,
        audit: crate::approvals::audit_path(cfg),
        session: session.to_string(),
        refused: Mutex::default(),
    });
    let approver: Arc<dyn Approver> =
        crate::approvals::Guard::new(cfg, jobs.clone(), mode, session).arc();
    let (tools, _jail) = crate::toolbox(
        cfg,
        provider.clone(),
        approver.clone(),
        Vec::new(),
        Some((store, session)),
        toolsets::Surface::Cron,
    );
    let system = crate::system_prompt_in(
        cfg,
        &crate::skill_view(toolsets::Surface::Cron, Some(tools.as_ref())),
    );
    let agent = Agent::new(
        provider,
        tools,
        approver,
        model.clone(),
        system,
        ToolContext::new(cfg.workspace.clone())
            .with_reach(cfg.reach())
            .with_vision(crate::media::vision(cfg, &model)),
    )
    .with_recorder(Box::new(SessionWriter::new(
        store.clone(),
        session.to_string(),
    )))
    .with_conversation(session.to_string())
    .with_provider_label(crate::provider_label(cfg))
    .with_control(stop.clone())
    .with_max_turns(cfg.max_turns.unwrap_or(DEFAULT_MAX_TURNS));
    let mut agent = crate::tuning::apply_for(agent, cfg, &model, crate::tuning::Pace::Unattended);
    // Tool results, in order, as the calls finish.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<AgentEvent>();
    let results = tokio::spawn(async move {
        let mut ok = Vec::new();
        while let Some(event) = rx.recv().await {
            match event {
                AgentEvent::ToolResult { ok: done, .. } => ok.push(done),
                AgentEvent::ToolRejected { .. } => ok.push(false),
                _ => {}
            }
        }
        ok
    });
    // A session that already has a conversation continues it.
    if let Ok(Some(history)) = crate::load_history(store, session) {
        agent.set_history(history);
    }
    let outcome = agent.run_with(prompt, Vec::new(), Some(tx)).await;
    let oks = results.await.unwrap_or_default();
    let refused = jobs.refused.lock().map(|r| r.clone()).unwrap_or_default();
    let mut out = base;
    out["model"] = json!(model);
    out["provider"] = json!(crate::provider_label(cfg));
    out["refused_calls"] = json!(refused);
    match outcome {
        Ok(done) => {
            let cost = crate::record_turn(store, session, &model, done.usage);
            out["outcome"] = json!(if refused.is_empty() {
                "done"
            } else {
                "refused"
            });
            out["text"] = json!(oscar_core::redact(&done.text));
            out["conversation"] = conversation(&done.messages);
            out["tool_calls"] = tool_calls(&done.messages, &oks);
            out["usage"] = json!({
                "prompt_tokens": done.usage.prompt_tokens,
                "completion_tokens": done.usage.completion_tokens,
                "cached_tokens": done.usage.cached_tokens,
                "cache_write_tokens": done.usage.cache_write_tokens,
            });
            out["cost_usd"] = json!(cost);
            out["turns"] = json!(done.turns);
            out["stopped_at_limit"] = json!(done.stopped_at_limit);
        }
        Err(oscar_core::AgentError::Stopped) => {
            out["outcome"] = json!("interrupted");
        }
        Err(e) => {
            out["outcome"] = json!("error");
            out["error"] = json!(oscar_core::redact(&e.to_string()));
        }
    }
    out["finished_at"] = json!(chrono::Utc::now().to_rfc3339());
    out["duration_ms"] = json!(clock.elapsed().as_millis() as u64);
    out
}

/// The turn's messages as JSON, every text redacted.
fn conversation(messages: &[Message]) -> Value {
    Value::Array(
        messages
            .iter()
            .map(|m| {
                let mut entry = json!({
                    "role": m.role,
                    "content": oscar_core::redact(&m.content),
                });
                if !m.tool_calls.is_empty() {
                    entry["tool_calls"] = Value::Array(
                        m.tool_calls
                            .iter()
                            .map(|c| {
                                json!({
                                    "id": c.id,
                                    "name": c.name,
                                    "arguments": redact_value(&c.arguments),
                                })
                            })
                            .collect(),
                    );
                }
                if let Some(id) = &m.tool_call_id {
                    entry["tool_call_id"] = json!(id);
                }
                entry
            })
            .collect(),
    )
}

fn redact_value(value: &Value) -> Value {
    match serde_json::from_str(&oscar_core::redact(&value.to_string())) {
        Ok(v) => v,
        Err(_) => json!(oscar_core::redact(&value.to_string())),
    }
}

/// Every tool call of the turn: its name, arguments and whether it worked.
fn tool_calls(messages: &[Message], oks: &[bool]) -> Value {
    let calls: Vec<Value> = messages
        .iter()
        .flat_map(|m| m.tool_calls.iter())
        .enumerate()
        .map(|(i, c)| {
            json!({
                "name": c.name,
                "arguments": redact_value(&c.arguments),
                "ok": oks.get(i).copied(),
            })
        })
        .collect();
    Value::Array(calls)
}

/// The results file, appended to by every worker.
struct Results {
    file: Mutex<std::fs::File>,
}

impl Results {
    fn open(path: &Path) -> Result<Self> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| anyhow!("{}: {e}", path.display()))?;
        Ok(Self {
            file: Mutex::new(file),
        })
    }

    fn write(&self, line: &Value) {
        if let Ok(mut file) = self.file.lock() {
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
    }
}

/// `oscar batch`.
pub(crate) async fn run(cfg: &Cfg, args: BatchArgs) -> Result<()> {
    let given = matches!(cfg.approve_source, crate::config::Source::Flag(_));
    let mode = batch_mode(cfg.approve, given).map_err(|e| anyhow!(e))?;
    if args.workers == 0 || args.workers > MAX_WORKERS {
        bail!("--workers takes 1 to {MAX_WORKERS}");
    }
    let text = std::fs::read_to_string(&args.prompts)
        .map_err(|e| anyhow!("{}: {e}", args.prompts.display()))?;
    let items = read_items(&text).map_err(|e| anyhow!("{}: {e}", args.prompts.display()))?;
    std::fs::create_dir_all(&args.out).map_err(|e| anyhow!("{}: {e}", args.out.display()))?;
    let results_path = args.out.join("results.jsonl");
    let earlier = std::fs::read_to_string(&results_path).unwrap_or_default();
    let finished = finished_ids(&earlier, args.retry_failed);
    let todo: Vec<Item> = items
        .iter()
        .filter(|i| !finished.contains(&i.id))
        .cloned()
        .collect();
    // The real workspace only when `--workspace` named it.
    let explicit = std::env::args_os().any(|a| {
        let a = a.to_string_lossy();
        a == "--workspace" || a.starts_with("--workspace=")
    });
    let shared_workspace = explicit.then(|| cfg.workspace.clone());
    eprintln!(
        "[batch] {} prompt(s), {} already done, {} to run; approvals {}{}; workspace: {}",
        items.len(),
        items.len() - todo.len(),
        todo.len(),
        crate::live::mode_name(mode),
        if mode == ApproveMode::Never {
            " (--approve auto lets calls that are not dangerous run)"
        } else {
            ", dangerous commands refused"
        },
        match &shared_workspace {
            Some(w) => w.display().to_string(),
            None => "a fresh temporary folder per prompt".into(),
        }
    );
    // Memory stays out unless `--toolsets` names what to offer.
    let no_tools = match (&args.tools, &args.no_tools) {
        (Some(_), given) => given.clone(),
        (None, Some(given)) => Some(format!("memory,{given}")),
        (None, None) => Some("memory".to_string()),
    };
    let cfg = cfg.with_tool_flags(args.tools.as_deref(), no_tools.as_deref());
    let results = Arc::new(Results::open(&results_path)?);
    let store = Arc::new(Mutex::new(Store::open(&cfg.db)?));
    let run_id = chrono::Utc::now().format("%Y%m%d%H%M%S").to_string();
    let interrupted = Arc::new(AtomicBool::new(false));
    let controls: Arc<Mutex<Vec<oscar_core::TurnControl>>> = Arc::default();
    let _watcher = {
        let (interrupted, controls) = (interrupted.clone(), controls.clone());
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                interrupted.store(true, Ordering::Relaxed);
                eprintln!("\n[batch] stopping: running prompts end, no new ones start");
                if let Ok(list) = controls.lock() {
                    for control in list.iter() {
                        control.stop();
                    }
                }
                if tokio::signal::ctrl_c().await.is_ok() {
                    crate::exit(130);
                }
            }
        })
    };
    let scratch = std::env::temp_dir().join(format!("oscar-batch-{}-{run_id}", std::process::id()));
    let counts: Arc<Mutex<std::collections::BTreeMap<String, usize>>> = Arc::default();
    let totals: Arc<Mutex<(oscar_core::Usage, f64)>> = Arc::default();
    futures_util::stream::iter(todo)
        .for_each_concurrent(args.workers, |item| {
            let (cfg, store, results) = (cfg.clone(), store.clone(), results.clone());
            let (interrupted, controls) = (interrupted.clone(), controls.clone());
            let (counts, totals) = (counts.clone(), totals.clone());
            let shared_workspace = shared_workspace.clone();
            let scratch = scratch.clone();
            let run_id = run_id.clone();
            let out = args.out.clone();
            let keep = args.keep_workspaces;
            async move {
                if interrupted.load(Ordering::Relaxed) {
                    return;
                }
                let folder = folder_name(&item.id);
                let dir = match &shared_workspace {
                    Some(w) => w.clone(),
                    None if keep => out.join("workspaces").join(&folder),
                    None => scratch.join(&folder),
                };
                let line = match prepare(&cfg, &dir, shared_workspace.is_none()) {
                    Ok(cfg) => {
                        let session = format!("batch-{run_id}-{folder}");
                        let control = oscar_core::TurnControl::new();
                        if let Ok(mut list) = controls.lock() {
                            list.push(control.clone());
                        }
                        let line = run_one(&cfg, mode, &item, &session, &store, &control).await;
                        if shared_workspace.is_none() && !keep {
                            let _ = std::fs::remove_dir_all(&dir);
                        }
                        line
                    }
                    Err(e) => json!({
                        "id": item.id, "line": item.line, "outcome": "error",
                        "error": oscar_core::redact(&e),
                    }),
                };
                let outcome = line["outcome"].as_str().unwrap_or("error").to_string();
                // A prompt stopped half-way is run again next time.
                if outcome != "interrupted" {
                    results.write(&line);
                }
                if let Ok(mut t) = totals.lock() {
                    t.0.prompt_tokens += line["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
                    t.0.completion_tokens +=
                        line["usage"]["completion_tokens"].as_u64().unwrap_or(0);
                    t.1 += line["cost_usd"].as_f64().unwrap_or(0.0);
                }
                eprintln!("[batch] {}: {outcome}", crate::visible_inline(&item.id));
                if let Ok(mut c) = counts.lock() {
                    *c.entry(outcome).or_default() += 1;
                }
            }
        })
        .await;
    let _ = std::fs::remove_dir_all(&scratch);
    crate::backends::shutdown().await;
    let counts = counts.lock().map(|c| c.clone()).unwrap_or_default();
    let (usage, cost) = totals.lock().map(|t| *t).unwrap_or_default();
    let summary = json!({
        "prompts": items.len(),
        "skipped": items.len() - counts.values().sum::<usize>(),
        "outcomes": counts,
        "approvals": crate::live::mode_name(mode),
        "model": cfg.settings.spec_label(),
        "prompt_tokens": usage.prompt_tokens,
        "completion_tokens": usage.completion_tokens,
        "cost_usd": cost,
        "results": results_path.display().to_string(),
        "finished_at": chrono::Utc::now().to_rfc3339(),
        "interrupted": interrupted.load(Ordering::Relaxed),
    });
    let summary_path = args.out.join("summary.json");
    std::fs::write(
        &summary_path,
        format!("{}\n", serde_json::to_string_pretty(&summary)?),
    )
    .map_err(|e| anyhow!("{}: {e}", summary_path.display()))?;
    eprintln!(
        "[batch] results in {} ({})",
        results_path.display(),
        counts
            .iter()
            .map(|(k, v)| format!("{v} {k}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    if interrupted.load(Ordering::Relaxed) {
        eprintln!("[batch] interrupted: run the same command again to carry on");
        crate::exit(130);
    }
    Ok(())
}

/// The configuration for one prompt working in `dir` (made empty first when
/// it is a temporary one).
fn prepare(cfg: &Cfg, dir: &Path, fresh: bool) -> Result<Cfg, String> {
    if fresh {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    cfg.with_workspace(dir).map_err(|e| format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_are_read_from_json_lines() {
        let items = read_items(
            "{\"id\": \"a\", \"prompt\": \"one\"}\n\n\"two\"\n{\"task\": \"three\", \"id\": 7}\n// a note\n",
        )
        .unwrap();
        assert_eq!(
            items,
            vec![
                Item {
                    id: "a".into(),
                    prompt: "one".into(),
                    line: 1
                },
                Item {
                    id: "3".into(),
                    prompt: "two".into(),
                    line: 3
                },
                Item {
                    id: "7".into(),
                    prompt: "three".into(),
                    line: 4
                },
            ]
        );
        for (text, want) in [
            (
                "{\"id\": \"a\", \"prompt\": \"x\"}\n{\"id\": \"a\", \"prompt\": \"y\"}",
                "used twice",
            ),
            ("{\"id\": \"a\"}", "no \"prompt\""),
            ("not json", "not JSON"),
            ("[1, 2]", "an object or a string"),
            ("\"  \"", "empty"),
            ("", "no prompts"),
        ] {
            let err = read_items(text).unwrap_err();
            assert!(err.contains(want), "{text}: {err}");
        }
    }

    #[test]
    fn a_resumed_batch_skips_what_has_a_result() {
        let results = "{\"id\": \"a\", \"outcome\": \"done\"}\n{\"id\": \"b\", \"outcome\": \"error\"}\n{\"id\": \"c\", \"outcome\": \"refused\"}\ngarbage\n";
        let kept = finished_ids(results, false);
        assert_eq!(kept.len(), 3);
        let kept = finished_ids(results, true);
        assert!(kept.contains("a") && kept.contains("c") && !kept.contains("b"));
        // A later success of a retried prompt counts.
        let again = format!("{results}{{\"id\": \"b\", \"outcome\": \"done\"}}\n");
        assert!(finished_ids(&again, true).contains("b"));
    }

    #[test]
    fn batches_never_ask_and_refuse_by_default() {
        assert_eq!(
            batch_mode(ApproveMode::Auto, false).unwrap(),
            ApproveMode::Never,
            "the configured mode does not count"
        );
        assert_eq!(
            batch_mode(ApproveMode::Auto, true).unwrap(),
            ApproveMode::Auto
        );
        assert_eq!(
            batch_mode(ApproveMode::Never, true).unwrap(),
            ApproveMode::Never
        );
        assert!(batch_mode(ApproveMode::Ask, true).is_err());
        assert!(batch_mode(ApproveMode::Smart, true).is_err());
        assert_eq!(folder_name("a/b c"), "a_b_c");
        assert_eq!(folder_name(".."), "prompt");
    }

    fn prompt(dangerous: bool) -> oscar_core::ApprovalPrompt {
        oscar_core::ApprovalPrompt {
            tool: "bash".into(),
            phrase: "run a command".into(),
            detail: "rm -rf build".into(),
            depth: 0,
            dangerous,
            workspace: None,
        }
    }

    #[tokio::test]
    async fn dangerous_calls_are_refused_even_in_auto() {
        let dir = oscar_testkit::TempDir::new("batch-audit");
        let auto = Unattended {
            mode: ApproveMode::Auto,
            audit: dir.join("approvals.jsonl"),
            session: "s".into(),
            refused: Mutex::default(),
        };
        assert!(matches!(auto.ask(&prompt(false)).await, Decision::Allow));
        assert!(matches!(auto.ask(&prompt(true)).await, Decision::Deny(_)));
        let never = Unattended {
            mode: ApproveMode::Never,
            audit: dir.join("approvals.jsonl"),
            session: "s".into(),
            refused: Mutex::default(),
        };
        match never.ask(&prompt(false)).await {
            Decision::Deny(why) => assert!(why.contains("nobody is attached"), "{why}"),
            Decision::Allow => panic!("never mode allowed a call"),
        }
        assert_eq!(never.refused.lock().unwrap().len(), 1);
    }
}
