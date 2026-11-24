//! `oscar hooks list | test <event> | doctor | allow | revoke`: the hooks
//! in config.toml (`[[hooks]]`) and those of enabled plugins, tried with
//! made-up events so a script can be checked before a real turn depends on
//! it, and the consent record that keeps a changed hook from running until
//! it is allowed again. A test run is exactly a real run (same shell,
//! cleared environment, timeout); only the event is invented.

use crate::config::{FileConfig, HOOK_EVENTS};
use crate::hooks::{self, Allowed, Consent, Event, Hook, Run, Verdict};
use crate::{Cfg, visible_inline};
use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use serde_json::{Value, json};
use std::path::Path;

#[derive(Subcommand, Debug)]
pub(crate) enum HooksCmd {
    /// Every hook: its event, command, tools, timeout, where it comes from
    /// and whether it is allowed (the default).
    #[command(visible_alias = "ls")]
    List,
    /// Run the hooks of one event with a made-up event and show what each
    /// did (and, for before_tool and pre_llm_call, what it decided; for
    /// transform_tool_result, what it would hand back).
    Test {
        /// An event: session_start, turn_end, before_tool, pre_llm_call,
        /// transform_tool_result, message_received, job_end, … (`oscar hooks
        /// list` with none configured lists them all).
        event: String,
        /// The tool named in a tool event.
        #[arg(long, default_value = "bash")]
        tool: String,
    },
    /// Check every hook: config.toml readable, the program found, a test
    /// run within its timeout, a valid decision, consent. Exits 1 when one
    /// is broken.
    Doctor,
    /// Record your consent for the hooks in config.toml (all of them, or
    /// the numbers from `oscar hooks list`). From the first time on, a hook
    /// that is new or whose command changed does not run until allowed.
    Allow {
        /// Numbers from `oscar hooks list`; none = every hook in config.toml.
        numbers: Vec<usize>,
    },
    /// Take back consent for hooks (the numbers from `oscar hooks list`, or
    /// --all): they stop running until allowed again.
    Revoke {
        numbers: Vec<usize>,
        /// Every hook in config.toml.
        #[arg(long)]
        all: bool,
    },
}

/// A made-up event of kind `event`, as the hook would get it.
pub(crate) fn sample(event: Event, tool: &str, workspace: &Path) -> Value {
    let mut payload = json!({
        "event": event.name(),
        "session": "s-hooks-test",
        "workspace": workspace.display().to_string(),
        "time": chrono::Utc::now().to_rfc3339(),
        "test": true,
    });
    let usage = json!({"prompt_tokens": 10, "completion_tokens": 5, "cached_tokens": 0});
    let fields = match event {
        Event::SessionStart | Event::SessionEnd => json!({}),
        Event::TurnStart => json!({"input": "This is a test event from `oscar hooks test`."}),
        Event::TurnEnd => json!({
            "ok": true,
            "reply": "This is a test reply.",
            "error": null,
            "model_calls": 1,
            "usage": usage,
        }),
        Event::BeforeTool => json!({
            "tool": tool,
            "arguments": {"command": "echo hello from oscar hooks test"},
            "depth": 0,
        }),
        Event::AfterTool | Event::TransformToolResult => json!({
            "tool": tool,
            "arguments": {"command": "echo hello from oscar hooks test"},
            "depth": 0,
            "ok": true,
            "output": "hello from oscar hooks test",
        }),
        Event::PreLlmCall => json!({
            "model": "test-model",
            "messages": 3,
            "chars": 1200,
            "system_chars": 900,
            "images": 0,
            "tools": 2,
            "tool_names": ["bash", "read_file"],
            "max_tokens": 4096,
            "no_tools": false,
            "reasoning": null,
            "last_user": "This is a test request from `oscar hooks test`.",
        }),
        Event::PostLlmCall => json!({
            "model": "test-model",
            "ok": true,
            "stop": "endturn",
            "reply": "This is a test reply.",
            "tool_calls": [],
            "usage": usage,
        }),
        Event::ApprovalRequested => json!({
            "tool": tool,
            "reason": "shell command requires approval",
            "detail": "echo hello from oscar hooks test",
            "dangerous": false,
        }),
        Event::ApprovalDecided => json!({
            "tool": tool,
            "reason": "shell command requires approval",
            "detail": "echo hello from oscar hooks test",
            "dangerous": false,
            "decision": "allow",
            "why": null,
        }),
        Event::MessageReceived => json!({
            "platform": "matrix",
            "room": "!test:example.org",
            "user": "@you:example.org",
            "text": "This is a test message from `oscar hooks test`.",
        }),
        Event::MessageSent => json!({
            "platform": "matrix",
            "room": "!test:example.org",
            "text": "This is a test reply.",
        }),
        Event::GatewayStart => json!({"platforms": ["matrix", "telegram"]}),
        Event::GatewayStop => json!({"platforms": ["matrix", "telegram"], "reason": "stopped"}),
        Event::JobStart => json!({
            "job": "j-test",
            "name": "test job",
            "schedule": "every 1h",
        }),
        Event::TransformLlmOutput => json!({
            "model": "test-model",
            "reply": "hello from oscar hooks test",
        }),
        Event::SubagentStart => json!({"goals": ["list the files"], "depth": 0}),
        Event::SubagentStop => json!({
            "goals": ["list the files"],
            "depth": 0,
            "ok": true,
            "summary": "three files",
            "duration_ms": 1200,
        }),
        Event::PostCompaction => json!({
            "summarized": true,
            "messages_replaced": 12,
            "tokens_before": 90000,
            "tokens_after": 20000,
        }),
        Event::PreCommand => json!({"command": "/status", "args": "", "surface": "tui"}),
        Event::Clarify => json!({
            "arguments": {"question": "Which branch?", "choices": ["main", "dev"]},
        }),
        Event::JobEnd => json!({
            "job": "j-test",
            "name": "test job",
            "schedule": "every 1h",
            "ok": true,
            "status": "ok",
            "error": null,
        }),
    };
    if let (Some(map), Value::Object(extra)) = (payload.as_object_mut(), fields) {
        map.extend(extra);
    }
    payload
}

fn source(hook: &Hook) -> String {
    match &hook.plugin {
        Some(p) => format!("plugin {p}"),
        None => "config.toml".into(),
    }
}

/// The program a hook's command starts, when it can be told: the first
/// word, unless the command is shell syntax.
fn program(command: &str) -> Option<String> {
    let first = command.split_whitespace().next()?;
    if first.contains(['=', '$', '(', '`', '|', ';', '&', '<', '>']) {
        return None;
    }
    Some(first.trim_matches(['"', '\'']).to_string())
}

/// Whether `program` can be started: an executable file, or a name found
/// on PATH (or a shell builtin we know).
fn found(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let runnable = |p: &std::path::Path| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if matches!(
        program,
        "echo" | "true" | "false" | "exit" | "cat" | "printf" | "test" | "[" | "cd" | "read" | ":"
    ) {
        return true;
    }
    if program.contains('/') {
        return runnable(std::path::Path::new(program));
    }
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|dir| runnable(&dir.join(program))))
        .unwrap_or(false)
}

/// What a run came to, in one line, and whether the hook is broken.
pub(crate) fn outcome(hook: &Hook, run: &Run, elapsed: std::time::Duration) -> (String, bool) {
    let took = format!(
        "{:.2}s of {}s",
        elapsed.as_secs_f64(),
        hook.timeout.as_secs()
    );
    let what = if hook.event == Event::PreLlmCall {
        "request"
    } else {
        "call"
    };
    if hook.event.blocking() {
        return match hooks::decide(run) {
            Verdict::Continue => (format!("lets the {what} continue ({took})"), false),
            Verdict::Block(reason) => (
                format!("blocks the {what}: {} ({took})", visible_inline(&reason)),
                false,
            ),
            Verdict::Broken(why) => (
                format!(
                    "BROKEN: {}{} ({took})",
                    visible_inline(&why),
                    if hook.block_on_error {
                        format!("; it would block the {what}")
                    } else {
                        format!("; the {what} would go on")
                    }
                ),
                true,
            ),
        };
    }
    if matches!(
        hook.event,
        Event::TransformToolResult | Event::TransformLlmOutput
    ) {
        return match hooks::transformed(run, "hello from oscar hooks test") {
            Ok(None) => (format!("leaves the result as it is ({took})"), false),
            Ok(Some(new)) => (
                format!(
                    "would hand back {} characters: {} ({took})",
                    new.chars().count(),
                    visible_inline(&new.chars().take(120).collect::<String>())
                ),
                false,
            ),
            Err(why) => (format!("BROKEN: {} ({took})", visible_inline(&why)), true),
        };
    }
    match run {
        Run::Exited { code: 0, .. } => (format!("ok ({took})"), false),
        Run::Exited { code, stderr, .. } => (
            format!(
                "BROKEN: exited with {code}: {} ({took})",
                hooks::one_line(stderr)
            ),
            true,
        ),
        Run::Failed(why) => (format!("BROKEN: {} ({took})", visible_inline(why)), true),
    }
}

/// The hooks of config.toml chosen by number (1-based, as `list` shows
/// every hook), or all of them.
fn chosen<'a>(all: &'a [(Hook, Consent)], numbers: &[usize]) -> Result<Vec<&'a Hook>> {
    if numbers.is_empty() {
        return Ok(all
            .iter()
            .filter(|(h, _)| h.plugin.is_none())
            .map(|(h, _)| h)
            .collect());
    }
    let mut out = Vec::new();
    for &n in numbers {
        let (hook, _) = all
            .get(n.wrapping_sub(1))
            .ok_or_else(|| anyhow!("there is no hook {n} (`oscar hooks list` numbers them)"))?;
        if hook.plugin.is_some() {
            bail!(
                "hook {n} comes from a plugin; enabling the plugin accepted it (`oscar plugins \
                 disable` stops it)"
            );
        }
        out.push(hook);
    }
    Ok(out)
}

pub(crate) async fn run(cfg: &Cfg, cmd: Option<HooksCmd>) -> Result<()> {
    match cmd.unwrap_or(HooksCmd::List) {
        HooksCmd::List => {
            let list = hooks::configured_all(&cfg.home);
            if list.is_empty() {
                println!(
                    "no hooks{} — [[hooks]] in config.toml runs your commands on events ({})",
                    if crate::overrides::safe_mode() {
                        " (--safe-mode leaves them out)"
                    } else {
                        ""
                    },
                    HOOK_EVENTS.join(", ")
                );
                return Ok(());
            }
            for (i, (hook, consent)) in list.iter().enumerate() {
                println!(
                    "{:>2}. {} [{}; {}]",
                    i + 1,
                    visible_inline(&hook.describe()),
                    source(hook),
                    consent.label()
                );
            }
            if list.iter().any(|(_, c)| *c == Consent::Unchecked) {
                println!(
                    "consent is not recorded yet: `oscar hooks allow` records these hooks, and \
                     from then on a new or changed hook waits until you allow it"
                );
            }
            Ok(())
        }
        HooksCmd::Allow { numbers } => {
            if crate::overrides::safe_mode() {
                bail!("--safe-mode leaves hooks out; run this without it");
            }
            FileConfig::load(&cfg.home).map_err(|e| anyhow!(e))?;
            let all = hooks::configured_all(&cfg.home);
            let picked = chosen(&all, &numbers)?;
            if picked.is_empty() {
                println!("no hooks in config.toml to allow");
                return Ok(());
            }
            let mut allowed = Allowed::load(&cfg.home);
            allowed.allow(&picked);
            allowed.save(&cfg.home).map_err(|e| anyhow!(e))?;
            for hook in &picked {
                println!(
                    "allowed: {}",
                    visible_inline(&format!("{} `{}`", hook.event.name(), hook.command))
                );
            }
            println!(
                "consent recorded in {} (hashes only); a hook that changes waits for `oscar hooks \
                 allow` again",
                Allowed::path(&cfg.home).display()
            );
            Ok(())
        }
        HooksCmd::Revoke { numbers, all } => {
            if numbers.is_empty() && !all {
                bail!("say which hooks (numbers from `oscar hooks list`) or --all");
            }
            let list = hooks::configured_all(&cfg.home);
            let picked = chosen(&list, if all { &[] } else { &numbers })?;
            let mut allowed = Allowed::load(&cfg.home);
            let n = allowed.revoke(&picked);
            if !allowed.recorded() {
                // Nothing was recorded: start recording, with nothing allowed,
                // so the revoked hooks really stop.
                allowed.allow(&[]);
            }
            allowed.save(&cfg.home).map_err(|e| anyhow!(e))?;
            println!(
                "took back consent for {n} hook(s); {} hook(s) no longer run until allowed",
                picked.len()
            );
            Ok(())
        }
        HooksCmd::Test { event, tool } => {
            let Some(kind) = Event::parse(event.trim()) else {
                bail!(
                    "`{}` is not an event; events are {}",
                    visible_inline(&event),
                    HOOK_EVENTS.join(", ")
                );
            };
            let payload = sample(kind, &tool, &cfg.workspace);
            let list: Vec<(Hook, Consent)> = hooks::configured_all(&cfg.home)
                .into_iter()
                .filter(|(h, _)| h.event == kind)
                .filter(|(h, _)| !kind.about_a_tool() || h.applies_to(&tool))
                .collect();
            if list.is_empty() {
                println!(
                    "no {} hooks{}",
                    kind.name(),
                    if kind.about_a_tool() {
                        format!(" for {tool}")
                    } else {
                        String::new()
                    }
                );
                return Ok(());
            }
            println!("event sent to each hook on stdin:\n{payload:#}");
            let mut broken = 0;
            for (hook, consent) in &list {
                let started = std::time::Instant::now();
                let ran = hooks::run(hook, &payload, &cfg.workspace).await;
                let (line, bad) = outcome(hook, &ran, started.elapsed());
                broken += usize::from(bad);
                let note = if *consent == Consent::NotAllowed {
                    " (not allowed: a real event would not run it)"
                } else {
                    ""
                };
                println!(
                    "\n`{}` [{}]{note}: {line}",
                    visible_inline(&hook.command),
                    source(hook)
                );
                if let Run::Exited { stdout, stderr, .. } = &ran {
                    for (label, text) in [("stdout", stdout), ("stderr", stderr)] {
                        let text = crate::ops::mask_text(text.trim());
                        if !text.is_empty() {
                            println!("  {label}: {}", visible_inline(&text));
                        }
                    }
                }
            }
            if broken > 0 {
                bail!("{broken} hook(s) broken");
            }
            Ok(())
        }
        HooksCmd::Doctor => {
            let mut broken = 0usize;
            if let Err(e) = FileConfig::load(&cfg.home) {
                broken += 1;
                println!(
                    "config.toml: {} — its hooks are not loaded",
                    visible_inline(&e)
                );
            }
            let list = hooks::configured_all(&cfg.home);
            if list.is_empty() {
                println!("no hooks configured");
            }
            for (hook, consent) in &list {
                let name = format!("{} `{}`", hook.event.name(), visible_inline(&hook.command));
                if *consent == Consent::NotAllowed {
                    broken += 1;
                    println!(
                        "{name} [{}]: NOT ALLOWED: new or changed since `oscar hooks allow`; it \
                         does not run until you allow it",
                        source(hook)
                    );
                    continue;
                }
                if let Some(program) = program(&hook.command)
                    && !found(&program)
                {
                    broken += 1;
                    println!(
                        "{name} [{}]: BROKEN: `{}` is not an executable or on PATH",
                        source(hook),
                        visible_inline(&program)
                    );
                    continue;
                }
                let tool = hook
                    .tools
                    .first()
                    .map(|t| t.trim_end_matches('*').to_string())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| "bash".into());
                let payload = sample(hook.event, &tool, &cfg.workspace);
                let started = std::time::Instant::now();
                let ran = hooks::run(hook, &payload, &cfg.workspace).await;
                let elapsed = started.elapsed();
                let (mut line, bad) = outcome(hook, &ran, elapsed);
                if !bad && elapsed * 2 > hook.timeout {
                    line.push_str(" — note: close to its timeout");
                }
                broken += usize::from(bad);
                println!("{name} [{}]: {line}", source(hook));
            }
            let (_, problems) = crate::event_webhooks::load(&cfg.home);
            for problem in problems {
                broken += 1;
                println!("{}", visible_inline(&problem));
            }
            if broken > 0 {
                bail!("{broken} problem(s) with hooks");
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_of_a_command_is_its_first_plain_word() {
        assert_eq!(
            program("/usr/bin/logger -t oscar").as_deref(),
            Some("/usr/bin/logger")
        );
        assert_eq!(program("jq .tool").as_deref(), Some("jq"));
        assert_eq!(program("FOO=1 run.sh"), None);
        assert_eq!(program("$HOME/bin/x"), None);
        assert!(found("sh"));
        assert!(found("echo"));
        assert!(!found("/nonexistent/oscar-hook"));
        assert!(!found("oscar-no-such-program-anywhere"));
    }

    #[test]
    fn every_event_has_a_sample() {
        for event in Event::ALL {
            let s = sample(event, "bash", Path::new("/w"));
            assert_eq!(s["event"], event.name());
            assert_eq!(s["test"], true);
        }
    }
}
