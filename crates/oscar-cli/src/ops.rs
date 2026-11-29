//! Operations commands that need only Oscar's home (no workspace, no
//! provider): `update`, `backup`, `restore`, `profile`, `config`, `logs`,
//! `completion`, `status` and `dump`, dispatched before the rest of the
//! configuration is loaded so they work even when it is broken. Also the
//! masking every one of them applies to what it prints.

use crate::{Cli, Command};
use anyhow::{Context, Result, anyhow, bail};
use std::path::{Path, PathBuf};

/// Run `command` here when it is an operations command (taking it out of
/// the option); `None` leaves it for the main dispatch.
pub(crate) async fn early(
    cli: &Cli,
    home: &Path,
    command: &mut Option<Command>,
) -> Option<Result<()>> {
    // A named profile must exist, except for the commands that make one.
    if let Some(name) = crate::profile_cmd::profile_of(home)
        && name != crate::profile_cmd::DEFAULT
        && !home.exists()
        && !matches!(
            command,
            Some(Command::Profile { .. } | Command::Restore(_) | Command::Completion { .. })
        )
    {
        return Some(Err(anyhow!(
            "profile `{name}` does not exist; create it with `oscar profile create {name}` \
             (`oscar profile list` shows the others)"
        )));
    }
    let taken = command.take();
    let result = match taken {
        Some(Command::Update(args)) => crate::update_cmd::run(home, args).await,
        Some(Command::Backup(args)) => crate::backup_cmd::backup_command(home, args),
        Some(Command::Restore(args)) => crate::backup_cmd::restore_command(home, args),
        Some(Command::Profile { cmd }) => {
            let active = crate::profile_cmd::profile_of(home);
            crate::profile_cmd::run(home, active.as_deref(), cmd).await
        }
        Some(Command::Config { cmd }) => crate::config_cmd::run(home, cmd),
        Some(Command::Logs(args)) => crate::logs_cmd::run(home, args),
        Some(Command::Completion { shell }) => {
            completion(shell);
            Ok(())
        }
        Some(Command::Status { all: false }) => status(cli, home),
        Some(Command::Status { all: true }) => status_all(home),
        Some(Command::Dump(args)) => dump(home, args),
        Some(Command::Pause { resume }) => crate::pause::run(home, resume),
        Some(Command::Uninstall(args)) => crate::uninstall_cmd::run(home, args),
        other => {
            *command = other;
            return None;
        }
    };
    Some(result)
}

/// The commands that run a chat gateway.
pub(crate) fn is_gateway_serve(command: Option<&Command>) -> bool {
    use crate::MatrixCmd;
    use crate::chat_cmd::{DiscordCmd, SlackCmd, TelegramCmd};
    use crate::gateway_cmd::GatewayCmd;
    matches!(
        command,
        Some(Command::Gateway {
            cmd: GatewayCmd::Serve
        }) | Some(Command::Matrix {
            cmd: MatrixCmd::Serve { .. }
        }) | Some(Command::Telegram {
            cmd: TelegramCmd::Serve { .. }
        }) | Some(Command::Discord {
            cmd: DiscordCmd::Serve { .. }
        }) | Some(Command::Slack {
            cmd: SlackCmd::Serve { .. }
        })
    )
}

// ---- masking ----

/// Whether a variable or key name holds a secret (`OPENAI_API_KEY`,
/// `MATRIX_ACCESS_TOKEN`, `OSCAR_VAULT_PASSPHRASE`, `api_key`, ...).
pub(crate) fn is_secret_name(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .any(|word| {
            matches!(
                word,
                "KEY"
                    | "KEYS"
                    | "APIKEY"
                    | "TOKEN"
                    | "TOKENS"
                    | "SECRET"
                    | "SECRETS"
                    | "PASSWORD"
                    | "PASSWD"
                    | "PASSPHRASE"
                    | "CREDENTIAL"
                    | "CREDENTIALS"
                    | "PAT"
                    | "COOKIE"
            ) || (word.ends_with("KEY") && word.len() > 3 && word != "MONKEY")
                || word.ends_with("TOKEN")
                || word.ends_with("SECRET")
                || word.ends_with("PASSWORD")
        })
}

fn patterns() -> &'static [(regex::Regex, &'static str)] {
    static PATTERNS: std::sync::OnceLock<Vec<(regex::Regex, &'static str)>> =
        std::sync::OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            // https://user:password@host
            (r"(://[^/\s:@]+):[^@/\s]+@", "${1}:***@"),
            // ?access_token=..., &key=...
            (
                r"(?i)([?&](?:access_token|token|key|api_key|apikey|password|secret|sig|signature)=)[^&\s]+",
                "${1}***",
            ),
            // Authorization: token abc / Bearer abc / Basic abc
            (r"(?i)(authorization:\s*(?:token|bearer|basic)\s+)\S+", "${1}***"),
            // "api_key": "value"
            (
                r#"(?i)("[a-z0-9_\-]*(?:key|token|secret|password|passphrase)[a-z0-9_\-]*"\s*:\s*")[^"]*(")"#,
                "${1}***${2}",
            ),
        ]
        .into_iter()
        .filter_map(|(re, to)| regex::Regex::new(re).ok().map(|r| (r, to)))
        .collect()
    })
}

fn assignment() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r#"\b([A-Za-z][A-Za-z0-9_]*)(\s*[=:]\s*)("[^"]*"|'[^']*'|\S+)"#)
            .expect("a valid pattern")
    })
}

/// `text` with every secret Oscar can recognise masked: registered values
/// (see [`register_home_secrets`]), key shapes, passwords in URLs, tokens
/// in query strings and headers, and `NAME=value` for secret names.
pub(crate) fn mask_text(text: &str) -> String {
    let mut out = oscar_core::redact(text);
    for (re, to) in patterns() {
        if re.is_match(&out) {
            out = re.replace_all(&out, *to).into_owned();
        }
    }
    mask_assignments(&out, 0)
}

/// `NAME=value` / `NAME: value` with a secret name, masked. The value of a
/// harmless name is looked at again: in `failed: TOKEN=abc` the match for
/// `failed` swallows `TOKEN=abc`, which must still be masked.
fn mask_assignments(text: &str, depth: usize) -> String {
    if depth > 8 || !assignment().is_match(text) {
        return text.to_string();
    }
    assignment()
        .replace_all(text, |c: &regex::Captures| {
            // Already masked (by a pattern above): left as it is, so a query
            // string keeps its other parameters.
            if is_secret_name(&c[1]) && !c[3].starts_with("<redacted") && !c[3].starts_with("***") {
                format!("{}{}***", &c[1], &c[2])
            } else if c[3].len() < c[0].len() {
                format!("{}{}{}", &c[1], &c[2], mask_assignments(&c[3], depth + 1))
            } else {
                c[0].to_string()
            }
        })
        .into_owned()
}

/// `NAME=value` pairs of an env file (comments, `export` and quotes handled).
pub(crate) fn env_pairs(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let (name, value) = line.split_once('=')?;
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(value);
            Some((name.trim().to_string(), value.to_string()))
        })
        .collect()
}

/// Teach the masker every secret value Oscar knows of: the secret entries
/// of credentials.env and the other `*.env` files in the home, and secret
/// variables in the environment. Values are only held in memory.
pub(crate) fn register_home_secrets(home: &Path) {
    let mut files: Vec<PathBuf> = std::fs::read_dir(home)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "env") && p.is_file())
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    for file in files {
        if let Ok(text) = std::fs::read_to_string(&file) {
            for (name, value) in env_pairs(&text) {
                if is_secret_name(&name) || oscar_core::secret::looks_like_secret(&value).is_some()
                {
                    oscar_core::register_secret(&value);
                }
            }
        }
    }
    for (name, value) in std::env::vars() {
        if is_secret_name(&name) {
            oscar_core::register_secret(&value);
        }
    }
}

// ---- completion ----

fn completion(shell: clap_complete::Shell) {
    use clap::CommandFactory;
    let mut command = Cli::command();
    clap_complete::generate(shell, &mut command, "oscar", &mut std::io::stdout());
}

// ---- status ----

/// A gateway process serving `home`: (pid, what it runs).
pub(crate) fn running_gateways(home: &Path) -> Vec<(u32, String)> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return found;
    };
    let own = std::process::id();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == own {
            continue;
        }
        let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let args: Vec<String> = raw
            .split(|b| *b == 0)
            .filter(|a| !a.is_empty())
            .map(|a| String::from_utf8_lossy(a).to_string())
            .collect();
        let Some(program) = args.first() else {
            continue;
        };
        let base = Path::new(program)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if !(base == "oscar" || base.starts_with("oscar-")) {
            continue;
        }
        let serving = args.windows(2).find_map(|w| {
            (matches!(
                w[0].as_str(),
                "gateway" | "matrix" | "telegram" | "discord" | "slack"
            ) && w[1] == "serve")
                .then(|| format!("{} serve", w[0]))
        });
        let Some(serving) = serving else { continue };
        // Its home: --home, then --profile / -p, then OSCAR_HOME,
        // OSCAR_PROFILE and HOME from its environment (only those three
        // names are looked at).
        let flag = |names: &[&str]| {
            args.windows(2)
                .find(|w| names.contains(&w[0].as_str()))
                .map(|w| w[1].clone())
                .or_else(|| {
                    args.iter().find_map(|a| {
                        names
                            .iter()
                            .find_map(|n| a.strip_prefix(&format!("{n}=")).map(str::to_string))
                    })
                })
        };
        let environ = std::fs::read(entry.path().join("environ")).unwrap_or_default();
        let var = |name: &str| {
            environ
                .split(|b| *b == 0)
                .find_map(|kv| {
                    let kv = String::from_utf8_lossy(kv);
                    kv.strip_prefix(&format!("{name}=")).map(str::to_string)
                })
                .filter(|v| !v.is_empty())
        };
        let their_home = crate::profile_cmd::select_home(
            flag(&["--home"]).as_deref().map(Path::new),
            flag(&["--profile", "-p"]).as_deref(),
            &|name| var(name),
            var("HOME").as_deref().map(Path::new),
        )
        .map(|(h, _)| h)
        .ok();
        if their_home.as_deref() == Some(home) {
            found.push((pid, serving));
        }
    }
    found
}

/// The last few lines of the error log, masked.
pub(crate) fn last_errors(home: &Path, n: usize) -> Vec<String> {
    let path = home.join("logs").join(crate::logs_cmd::ERRORS_LOG);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|l| mask_text(l))
        .collect()
}

/// Row counts from the session database, read-only: sessions, scheduled
/// jobs and open board cards.
pub(crate) fn database_counts(home: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let db = home.join("oscar.db");
    if !db.exists() {
        return out;
    }
    let Ok(conn) =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return out;
    };
    let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
    if let Ok(n) = conn.query_row("SELECT count(*) FROM sessions", [], |r| r.get::<_, i64>(0)) {
        out.push(("sessions".to_string(), format!("{n}")));
    }
    // Scheduled jobs and the board (schema v6; absent on older databases).
    if let Ok((total, paused)) = conn.query_row(
        "SELECT count(*), coalesce(sum(enabled = 0), 0) FROM jobs",
        [],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    ) {
        let detail = if paused > 0 {
            format!("{total} ({paused} paused)")
        } else {
            format!("{total}")
        };
        out.push(("jobs".to_string(), detail));
    }
    if let Ok(open) = conn.query_row(
        "SELECT count(*) FROM kanban_cards WHERE archived = 0",
        [],
        |r| r.get::<_, i64>(0),
    ) && open > 0
    {
        out.push(("board".to_string(), format!("{open} card(s)")));
    }
    out
}

/// Gateway state: the service unit and its state, or a running process.
pub(crate) fn gateway_state(home: &Path) -> String {
    let unit = crate::service::unit(home);
    let running = running_gateways(home);
    let procs = if running.is_empty() {
        String::new()
    } else {
        format!(
            "; running: {}",
            running
                .iter()
                .map(|(pid, what)| format!("pid {pid} ({what})"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    match crate::service::installed(home) {
        Some((_, scope)) => {
            let state = crate::service::state(home, scope).unwrap_or_else(|| "unknown".into());
            format!(
                "service {unit}{}: {state}{procs}",
                if scope == crate::service::Scope::User {
                    " (user)"
                } else {
                    ""
                }
            )
        }
        None if running.is_empty() => {
            format!("not running (service {unit} not installed)")
        }
        None => format!("no service installed{procs}"),
    }
}

fn status(cli: &Cli, home: &Path) -> Result<()> {
    register_home_secrets(home);
    let line = |label: &str, value: String| println!("{label:<10} {}", mask_text(&value));
    line(
        "oscar",
        format!(
            "{} ({}-{})",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::ARCH,
            std::env::consts::OS
        ),
    );
    let profile = crate::profile_cmd::profile_of(home).unwrap_or_else(|| "(custom home)".into());
    line("profile", format!("{profile} — {}", home.display()));
    match crate::load_settings(cli, home) {
        Ok((_, settings)) => match (settings.provider_id(), settings.model_id()) {
            (Some(p), Some(m)) => line("model", format!("{p} / {m}")),
            (Some(p), None) => line("model", format!("{p}, no model — `oscar model set <id>`")),
            _ => line("model", "not configured — `oscar setup`".into()),
        },
        Err(e) => line("model", format!("configuration error: {e}")),
    }
    line("gateway", gateway_state(home));
    if let Some(paused) = crate::pause::status_line(home) {
        line("paused", paused);
    }
    let lookup = crate::connectors::Lookup::load(home);
    let platforms: Vec<&str> = crate::gateway_cmd::Which::ALL
        .into_iter()
        .filter(|w| w.configured(&lookup))
        .map(|w| w.name())
        .collect();
    line(
        "platforms",
        if platforms.is_empty() {
            "none configured — `oscar setup gateways`".into()
        } else {
            platforms.join(", ")
        },
    );
    for (label, value) in database_counts(home) {
        line(&label, value);
    }
    let errors = last_errors(home, 3);
    if errors.is_empty() {
        line("errors", "none logged".into());
    } else {
        line("errors", "last ones (`oscar logs errors` for more):".into());
        for e in errors {
            println!("           {e}");
        }
    }
    Ok(())
}

/// `oscar status --all`: every profile, a few lines each (read-only: no
/// settings are resolved, nothing is started).
fn status_all(current: &Path) -> Result<()> {
    let rows = crate::gateway_cmd::gateway_rows(current);
    for (i, row) in rows.iter().enumerate() {
        if i > 0 {
            println!();
        }
        register_home_secrets(&row.home);
        let line = |label: &str, value: String| println!("  {label:<10} {}", mask_text(&value));
        println!(
            "{}{} — {}",
            if row.current { "* " } else { "" },
            row.profile,
            row.home.display()
        );
        if !row.home.is_dir() {
            line("state", "does not exist".into());
            continue;
        }
        let model = match crate::config::FileConfig::load(&row.home) {
            Ok(Some(f)) => match (f.provider, f.model) {
                (Some(p), Some(m)) => format!("{p} / {m}"),
                (Some(p), None) => format!("{p}, no model"),
                _ => "not configured".into(),
            },
            Ok(None) => "not configured".into(),
            Err(e) => format!("configuration error: {e}"),
        };
        line("model", model);
        line("gateway", gateway_state(&row.home));
        line(
            "platforms",
            if row.platforms.is_empty() {
                "none configured".into()
            } else {
                row.platforms.join(", ")
            },
        );
        for (label, value) in database_counts(&row.home) {
            line(&label, value);
        }
        let errors = last_errors(&row.home, 1);
        line(
            "errors",
            errors
                .first()
                .cloned()
                .map(|e| format!("last: {e}"))
                .unwrap_or_else(|| "none logged".into()),
        );
    }
    Ok(())
}

// ---- dump ----

#[derive(clap::Args, Debug)]
pub(crate) struct DumpArgs {
    /// Write the report to FILE (mode 0600) instead of standard output.
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// How many recent log lines to include from each log.
    #[arg(long, default_value_t = 40)]
    lines: usize,
}

/// Run this binary with `args` against `home` and capture what it prints,
/// stopping it after `limit`.
fn capture(home: &Path, args: &[&str], limit: std::time::Duration) -> String {
    let Ok(exe) = std::env::current_exe() else {
        return "(cannot find this binary)".into();
    };
    let child = std::process::Command::new(exe)
        .arg("--home")
        .arg(home)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return format!("(could not run: {e})"),
    };
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                return format!("(stopped after {}s)", limit.as_secs());
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(e) => return format!("(failed: {e})"),
        }
    }
    match child.wait_with_output() {
        Ok(out) => {
            let mut text = String::from_utf8_lossy(&out.stdout).to_string();
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.trim().is_empty() {
                text.push_str(&err);
            }
            text
        }
        Err(e) => format!("(failed: {e})"),
    }
}

fn tail_lines(path: &Path, n: usize) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|l| l.to_string())
        .collect()
}

/// The diagnostics report: versions, the masked configuration, `doctor`,
/// the gateway's state and recent log lines. Every line goes through
/// [`mask_text`] with the home's secrets registered first.
pub(crate) fn dump_text(home: &Path, lines: usize) -> String {
    register_home_secrets(home);
    let mut out = String::new();
    let mut section = |title: &str, body: &str| {
        out.push_str(&format!("\n## {title}\n\n"));
        for line in body.lines() {
            out.push_str(&mask_text(line));
            out.push('\n');
        }
    };
    let os_release = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|t| {
            t.lines().find_map(|l| {
                l.strip_prefix("PRETTY_NAME=")
                    .map(|v| v.trim_matches('"').to_string())
            })
        })
        .unwrap_or_else(|| "unknown".into());
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|k| k.trim().to_string())
        .unwrap_or_else(|_| "unknown".into());
    section(
        "version",
        &format!(
            "oscar {}\ntarget {}-{}\nsystem {os_release}, kernel {kernel}\ncreated {}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::ARCH,
            std::env::consts::OS,
            chrono::Utc::now().to_rfc3339()
        ),
    );
    section(
        "profile",
        &format!(
            "{} — {}",
            crate::profile_cmd::profile_of(home).unwrap_or_else(|| "(custom home)".into()),
            home.display()
        ),
    );
    let limit = std::time::Duration::from_secs(60);
    section("config", &capture(home, &["config", "show"], limit));
    section("config check", &capture(home, &["config", "check"], limit));
    section("doctor", &capture(home, &["doctor"], limit));
    section("gateway", &gateway_state(home));
    let logs = home.join("logs");
    for name in [crate::logs_cmd::ERRORS_LOG, crate::logs_cmd::GATEWAY_LOG] {
        let recent = tail_lines(&logs.join(name), lines);
        let body = if recent.is_empty() {
            "(empty)".to_string()
        } else {
            recent.join("\n")
        };
        section(&format!("logs/{name} (last {lines} lines)"), &body);
    }
    format!(
        "# Oscar diagnostics\n\nFor bug reports. Keys, tokens and passwords are masked, but read it \
         before you share it.\n{out}"
    )
}

fn dump(home: &Path, args: DumpArgs) -> Result<()> {
    let text = dump_text(home, args.lines);
    match args.out {
        None => {
            print!("{text}");
            Ok(())
        }
        Some(path) => {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            if path.exists() {
                bail!("{} exists; choose another file", path.display());
            }
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .with_context(|| format!("create {}", path.display()))?;
            file.write_all(text.as_bytes())?;
            eprintln!("wrote {} (mode 600)", path.display());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_names() {
        for name in [
            "OPENAI_API_KEY",
            "OPENAI_API_KEY_2",
            "MATRIX_ACCESS_TOKEN",
            "TELEGRAM_BOT_TOKEN",
            "OSCAR_VAULT_PASSPHRASE",
            "AWS_SECRET_ACCESS_KEY",
            "api_key",
            "OSCAR_UPDATE_TOKEN",
            "GITHUB_PAT",
            "HONCHO_APIKEY",
        ] {
            assert!(is_secret_name(name), "{name}");
        }
        for name in [
            "MATRIX_HOMESERVER",
            "OSCAR_WEB_KEYLESS",
            "web_keyless",
            "checkpoint_keep",
            "OSCAR_MODEL",
            "theme",
            "TELEGRAM_ALLOWED_USERS",
        ] {
            assert!(!is_secret_name(name), "{name}");
        }
    }

    #[test]
    fn masking_hides_secrets_and_keeps_the_rest() {
        let line = "2026-01-01 GET https://bot:hunter22@example.org/x?access_token=abcdef&room=1 \
                    TELEGRAM_BOT_TOKEN=123:secretvalue Authorization: token 0123456789abcdef \
                    {\"api_key\": \"verysecret\"} model=glm";
        let out = mask_text(line);
        for secret in [
            "hunter22",
            "abcdef&",
            "123:secretvalue",
            "0123456789abcdef",
            "verysecret",
        ] {
            assert!(!out.contains(secret), "{secret} in {out}");
        }
        assert!(out.contains("room=1"), "{out}");
        assert!(out.contains("model=glm"), "{out}");
        assert!(out.contains("https://bot:***@example.org"), "{out}");
        assert!(!mask_text("sk-abcdefghijklmnopqrstuv").contains("abcdefghijklmnop"));
    }

    #[test]
    fn a_secret_after_a_harmless_label_is_still_masked() {
        let out = mask_text("gateway failed: TELEGRAM_BOT_TOKEN=123:abcsecretvalue rejected");
        assert!(!out.contains("abcsecretvalue"), "{out}");
        assert!(
            out.contains("gateway failed: TELEGRAM_BOT_TOKEN=***"),
            "{out}"
        );
        let out = mask_text("note: config: GITHUB_TOKEN=ghx1234567890 end");
        assert!(!out.contains("ghx1234567890"), "{out}");
    }

    #[test]
    fn env_files_are_read_like_the_credentials_loader() {
        let pairs = env_pairs("# c\nexport A=\"1\"\nB='2'\nC=3\n\nbad line\n");
        assert_eq!(
            pairs,
            vec![
                ("A".to_string(), "1".to_string()),
                ("B".to_string(), "2".to_string()),
                ("C".to_string(), "3".to_string())
            ]
        );
    }
}
