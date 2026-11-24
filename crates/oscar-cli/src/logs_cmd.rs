//! Log files under `$OSCAR_HOME/logs`, and `oscar logs`.
//!
//! Writing:
//! - a gateway (`oscar gateway serve`, `oscar matrix|telegram|discord
//!   serve`) copies everything it writes to stderr into `gateway.log`,
//!   beside stderr (which the terminal or journald still gets unchanged);
//!   lines that report a failure also go to `errors.log`;
//! - the agent's own runs (`oscar`, `oscar chat`, `oscar run`, `oscar
//!   serve`) write their log events to `agent.log`, and warnings and errors
//!   to `errors.log`.
//!
//! Each file is capped (10 MB by default, `OSCAR_LOG_MAX_BYTES`) and rotated
//! into `.1`, `.2`, `.3`; files are mode 0600, and lines are masked before
//! they are written.
//!
//! Reading: `oscar logs [gateway|agent|errors|audit|tui]` with `-n`,
//! `--since`, `--grep` and `-f`. The gateway's log comes from journald when
//! its service is installed (`journalctl -u oscar-gateway…`), from the file
//! otherwise; `audit` pretty-prints the approval and command audit logs.
//! Everything printed is masked again on the way out.

use crate::ops::{mask_text, register_home_secrets};
use anyhow::{Context, Result, anyhow, bail};
use std::io::{BufRead, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const GATEWAY_LOG: &str = "gateway.log";
pub const AGENT_LOG: &str = "agent.log";
pub const ERRORS_LOG: &str = "errors.log";
pub const TUI_LOG: &str = "tui.log";

/// Rotated generations kept besides the current file.
const KEEP: usize = 3;
const DEFAULT_MAX_BYTES: u64 = 10 * 1024 * 1024;

fn max_bytes() -> u64 {
    std::env::var("OSCAR_LOG_MAX_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|n| n.max(1024))
        .unwrap_or(DEFAULT_MAX_BYTES)
}

// ---- writing ----

/// An append-only log file capped at `max` bytes, rotated into `.1`..`.KEEP`.
pub(crate) struct Rotating {
    path: PathBuf,
    max: u64,
    file: Option<std::fs::File>,
    /// Device and inode of the open file, to notice another process's
    /// rotation.
    id: Option<(u64, u64)>,
}

impl Rotating {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            max: max_bytes(),
            file: None,
            id: None,
        }
    }

    fn open(&mut self) -> Option<()> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).ok()?;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)
            .ok()?;
        let meta = file.metadata().ok()?;
        self.id = Some((meta.dev(), meta.ino()));
        self.file = Some(file);
        Some(())
    }

    /// The open file still is the one at `path` (another process may have
    /// rotated it).
    fn current(&self) -> bool {
        use std::os::unix::fs::MetadataExt;
        match (self.id, std::fs::metadata(&self.path)) {
            (Some(id), Ok(meta)) => id == (meta.dev(), meta.ino()),
            _ => false,
        }
    }

    fn rotate(&mut self) {
        self.file = None;
        let generation = |n: usize| PathBuf::from(format!("{}.{n}", self.path.display()));
        let _ = std::fs::remove_file(generation(KEEP));
        for n in (1..KEEP).rev() {
            let _ = std::fs::rename(generation(n), generation(n + 1));
        }
        let _ = std::fs::rename(&self.path, generation(1));
    }

    /// Append one line (masked; a newline added). Failures are dropped: a
    /// full disk must not take the gateway down.
    pub fn line(&mut self, text: &str) {
        let mut line = mask_text(text);
        line.push('\n');
        if self.file.is_none() || !self.current() {
            self.file = None;
            if self.open().is_none() {
                return;
            }
        }
        let size = self
            .file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map(|m| m.len())
            .unwrap_or(0);
        if size > 0 && size + line.len() as u64 > self.max {
            self.rotate();
            if self.open().is_none() {
                return;
            }
        }
        if let Some(file) = self.file.as_mut() {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

/// Where log events go besides stderr.
struct Sinks {
    agent: Option<Mutex<Rotating>>,
    errors: Mutex<Rotating>,
}

static SINKS: OnceLock<Sinks> = OnceLock::new();

/// `2026-11-23T10:00:00.123Z` for a line that does not start with a time.
fn stamped(line: &str) -> String {
    let starts_with_time = line.len() >= 20
        && line.as_bytes()[..4].iter().all(u8::is_ascii_digit)
        && line.as_bytes()[4] == b'-'
        && line.as_bytes()[10] == b'T';
    if starts_with_time {
        line.to_string()
    } else {
        format!(
            "{} {line}",
            chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ")
        )
    }
}

fn strip_ansi(text: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re =
        RE.get_or_init(|| regex::Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").expect("a valid pattern"));
    re.replace_all(text, "").into_owned()
}

/// The agent's runs log to `agent.log` (and warnings to `errors.log`).
pub(crate) fn enable_agent_log(home: &Path) {
    let dir = home.join("logs");
    let _ = SINKS.set(Sinks {
        agent: Some(Mutex::new(Rotating::new(dir.join(AGENT_LOG)))),
        errors: Mutex::new(Rotating::new(dir.join(ERRORS_LOG))),
    });
}

/// Whether a gateway's stderr line reports a failure.
fn is_error_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    [
        " error",
        "error:",
        " warn ",
        "failed",
        "crashed",
        "panicked",
        "not running",
        "stopped:",
        "unavailable",
    ]
    .iter()
    .any(|w| lower.contains(w))
}

/// While alive, stderr goes through the copier into `gateway.log`. Dropped
/// at the end of `main`, it puts the real stderr back (so the error `main`
/// returns is printed straight to it) and lets the copier finish.
pub(crate) struct GatewayLog {
    fallback: std::os::fd::OwnedFd,
    copier: std::thread::JoinHandle<()>,
}

impl Drop for GatewayLog {
    fn drop(&mut self) {
        let _ = std::io::stderr().flush();
        let _ = rustix::stdio::dup2_stderr(&self.fallback);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while !self.copier.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

/// For the gateway commands: copy everything this process writes to stderr
/// into `gateway.log` (and failures into `errors.log`), still passing it to
/// the real stderr unchanged. `None` (and stderr as it was) for other
/// commands, or when the pipe cannot be set up.
pub(crate) fn gateway_log(home: &Path, command: Option<&crate::Command>) -> Option<GatewayLog> {
    if !crate::ops::is_gateway_serve(command) {
        return None;
    }
    let dir = home.join("logs");
    SINKS
        .set(Sinks {
            agent: None,
            errors: Mutex::new(Rotating::new(dir.join(ERRORS_LOG))),
        })
        .ok()?;
    // Copies of the real stderr: for the copying thread, for the panic
    // report, and to put back at the end.
    let original = rustix::io::dup(std::io::stderr()).ok()?;
    let fallback = rustix::io::dup(std::io::stderr()).ok()?;
    let for_panics = rustix::io::dup(std::io::stderr()).ok()?;
    let (reader, writer) = rustix::pipe::pipe().ok()?;
    rustix::stdio::dup2_stderr(&writer).ok()?;
    drop(writer);
    // A panic report goes straight to the real stderr and the logs: with
    // panic=abort the copier would not live to pass it on.
    let panic_out = std::sync::Mutex::new(std::fs::File::from(for_panics));
    let panic_log = dir.join(GATEWAY_LOG);
    std::panic::set_hook(Box::new(move |info| {
        let text = format!("oscar: {info}");
        if let Ok(mut out) = panic_out.lock() {
            let _ = writeln!(out, "{text}");
        }
        let line = stamped(&text.replace('\n', " "));
        Rotating::new(panic_log.clone()).line(&line);
        if let Some(sinks) = SINKS.get()
            && let Ok(mut errors) = sinks.errors.lock()
        {
            errors.line(&line);
        }
    }));
    let copier = spawn_copier(
        std::fs::File::from(reader),
        std::fs::File::from(original),
        Rotating::new(dir.join(GATEWAY_LOG)),
    );
    match copier {
        Some(copier) => Some(GatewayLog { fallback, copier }),
        None => {
            // Nobody would read the pipe: put stderr back.
            let _ = rustix::stdio::dup2_stderr(&fallback);
            let _ = std::panic::take_hook();
            None
        }
    }
}

/// Note the error a gateway command ended with in its logs (its stderr
/// line comes after the copier has stopped).
pub(crate) fn record_failure(result: &Result<()>) {
    if let Err(e) = result
        && SINKS.get().is_some_and(|s| s.agent.is_none())
        && let Some(sinks) = SINKS.get()
        && let Ok(mut errors) = sinks.errors.lock()
    {
        errors.line(&stamped(&format!("oscar: exited with an error: {e:#}")));
    }
}

/// The thread that reads the pipe: real stderr first, then the logs.
fn spawn_copier(
    mut reader: std::fs::File,
    mut original: std::fs::File,
    mut gateway: Rotating,
) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("oscar-log".into())
        .spawn(move || {
            let mut buf = [0u8; 8192];
            let mut pending: Vec<u8> = Vec::new();
            let emit = |raw: &[u8], gateway: &mut Rotating| {
                let text = strip_ansi(&String::from_utf8_lossy(raw));
                let text = text.trim_end_matches('\r');
                if text.trim().is_empty() {
                    return;
                }
                let line = stamped(text);
                gateway.line(&line);
                if is_error_line(text)
                    && let Some(sinks) = SINKS.get()
                    && let Ok(mut errors) = sinks.errors.lock()
                {
                    errors.line(&line);
                }
            };
            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                // The terminal or journald first, byte for byte.
                let _ = original.write_all(&buf[..n]);
                pending.extend_from_slice(&buf[..n]);
                while let Some(at) = pending.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = pending.drain(..=at).collect();
                    emit(&line[..line.len() - 1], &mut gateway);
                }
                if pending.len() > 64 * 1024 {
                    let line = std::mem::take(&mut pending);
                    emit(&line, &mut gateway);
                }
            }
            if !pending.is_empty() {
                emit(&pending, &mut gateway);
            }
        })
        .ok()
}

/// The writer the log subscriber uses: stderr (or the chat screen's log
/// file, see [`crate::tui_chat::log_writer`]), plus `agent.log` and, for
/// warnings and errors, `errors.log` when those are on.
pub(crate) struct LogWriter;

pub(crate) struct Tee {
    inner: Box<dyn Write>,
    errors: bool,
    buf: Vec<u8>,
}

impl Write for Tee {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(data)?;
        self.buf.extend_from_slice(&data[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl Drop for Tee {
    fn drop(&mut self) {
        let Some(sinks) = SINKS.get() else { return };
        if self.buf.is_empty() {
            return;
        }
        let text = strip_ansi(&String::from_utf8_lossy(&self.buf));
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let line = stamped(line);
            if let Some(agent) = &sinks.agent
                && let Ok(mut agent) = agent.lock()
            {
                agent.line(&line);
            }
            // A gateway's stderr already reaches errors.log through the pipe.
            if self.errors
                && sinks.agent.is_some()
                && let Ok(mut errors) = sinks.errors.lock()
            {
                errors.line(&line);
            }
        }
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogWriter {
    type Writer = Tee;

    fn make_writer(&'a self) -> Tee {
        Tee {
            inner: crate::tui_chat::log_writer(),
            errors: false,
            buf: Vec::new(),
        }
    }

    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> Tee {
        let mut tee = self.make_writer();
        tee.errors = *meta.level() <= tracing::Level::WARN;
        // Above `-q` / `-z`'s level: still logged to the files, not shown.
        if !shown_on_stderr(*meta.level()) {
            tee.inner = Box::new(std::io::sink());
        }
        tee
    }
}

/// The most detailed level shown on stderr: 0 nothing (`oscar run -z`),
/// 1 errors (`-q`), 2 warnings, 3 info (default), 4 debug (`-v`), 5 trace.
static STDERR_LEVEL: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(5);

fn level_rank(level: tracing::Level) -> u8 {
    match level {
        tracing::Level::ERROR => 1,
        tracing::Level::WARN => 2,
        tracing::Level::INFO => 3,
        tracing::Level::DEBUG => 4,
        tracing::Level::TRACE => 5,
    }
}

/// Where log lines on stderr stop (`None`: none at all).
pub(crate) fn set_stderr_level(level: Option<tracing::Level>) {
    STDERR_LEVEL.store(
        level.map(level_rank).unwrap_or(0),
        std::sync::atomic::Ordering::Relaxed,
    );
}

fn shown_on_stderr(level: tracing::Level) -> bool {
    level_rank(level) <= STDERR_LEVEL.load(std::sync::atomic::Ordering::Relaxed)
}

// ---- reading ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum LogSource {
    /// The chat gateway (journald when its service is installed).
    Gateway,
    /// The agent's own runs (`oscar`, `oscar run`, `oscar serve`).
    Agent,
    /// Warnings and errors from both.
    Errors,
    /// Auto-approvals and host commands (the audit logs), one per line.
    Audit,
    /// The full-screen chat's log.
    Tui,
}

#[derive(clap::Args, Debug)]
pub(crate) struct LogsArgs {
    /// Which log.
    #[arg(value_enum, default_value_t = LogSource::Gateway)]
    source: LogSource,
    /// Keep printing new lines as they arrive (Ctrl-C stops).
    #[arg(short, long)]
    follow: bool,
    /// Only lines from this long ago until now: 30s, 10m, 2h, 1d, 1h30m.
    #[arg(long, value_name = "DURATION")]
    since: Option<String>,
    /// Only lines matching this pattern (a regular expression, any case).
    #[arg(long, value_name = "PATTERN")]
    grep: Option<String>,
    /// How many lines to show (the last ones).
    #[arg(short = 'n', long = "lines", default_value_t = 50)]
    lines: usize,
    /// Read the gateway's log file even when journald has its service.
    #[arg(long)]
    file: bool,
}

/// `30s`, `10m`, `2h`, `1d`, `1w` and sums like `1h30m`.
pub(crate) fn parse_duration(text: &str) -> Result<chrono::Duration> {
    let text = text.trim();
    let mut total: i64 = 0;
    let mut number = String::new();
    let mut any = false;
    for c in text.chars() {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        let n: i64 = number
            .parse()
            .map_err(|_| anyhow!("`{text}` is not a duration (use 30s, 10m, 2h, 1d)"))?;
        number.clear();
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            'w' => 604_800,
            _ => bail!("`{text}` is not a duration (use 30s, 10m, 2h, 1d)"),
        };
        total = total.saturating_add(n.saturating_mul(unit));
        any = true;
    }
    if !number.is_empty() || !any {
        bail!("`{text}` is not a duration (use 30s, 10m, 2h, 1d)");
    }
    Ok(chrono::Duration::seconds(total))
}

/// The time at the start of a log line, if it has one.
fn line_time(line: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let first = line.split_whitespace().next()?;
    chrono::DateTime::parse_from_rfc3339(first)
        .ok()
        .map(|t| t.with_timezone(&chrono::Utc))
}

/// What to keep.
struct Filter {
    since: Option<chrono::DateTime<chrono::Utc>>,
    grep: Option<regex::Regex>,
}

impl Filter {
    fn new(args: &LogsArgs) -> Result<Self> {
        let since = args
            .since
            .as_deref()
            .map(parse_duration)
            .transpose()?
            .map(|d| chrono::Utc::now() - d);
        let grep = args
            .grep
            .as_deref()
            .map(|p| {
                regex::RegexBuilder::new(p)
                    .case_insensitive(true)
                    .build()
                    .or_else(|_| {
                        regex::RegexBuilder::new(&regex::escape(p))
                            .case_insensitive(true)
                            .build()
                    })
            })
            .transpose()
            .map_err(|e| anyhow!("--grep: {e}"))?;
        Ok(Self { since, grep })
    }

    /// Lines to print: masked, filtered. A line without a time of its own
    /// (a continuation) goes with the line before it.
    fn apply(&self, lines: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut out = Vec::new();
        let mut last_time: Option<chrono::DateTime<chrono::Utc>> = None;
        for line in lines {
            if let Some(t) = line_time(&line) {
                last_time = Some(t);
            }
            if let Some(since) = self.since
                && last_time.is_some_and(|t| t < since)
            {
                continue;
            }
            let masked = mask_text(&line);
            if let Some(re) = &self.grep
                && !re.is_match(&masked)
            {
                continue;
            }
            out.push(masked);
        }
        out
    }
}

/// A log file's lines, oldest generation first.
fn read_generations(path: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for n in (1..=KEEP).rev() {
        let gen_path = PathBuf::from(format!("{}.{n}", path.display()));
        if let Ok(text) = std::fs::read_to_string(&gen_path) {
            out.extend(text.lines().map(str::to_string));
        }
    }
    if let Ok(text) = std::fs::read_to_string(path) {
        out.extend(text.lines().map(str::to_string));
    }
    out
}

fn last(mut lines: Vec<String>, n: usize) -> Vec<String> {
    let cut = lines.len().saturating_sub(n);
    lines.drain(..cut);
    lines
}

/// One audit record as a line: time, what happened, the details.
pub(crate) fn audit_line(raw: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return raw.to_string();
    };
    let field = |k: &str| match value.get(k) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    let ts = field("ts");
    let event = field("event");
    let body = match event.as_str() {
        "host_command" => format!(
            "command   exit {} in {} ms  [{}]  {}",
            field("status"),
            field("ms"),
            field("cwd"),
            field("command")
        ),
        // `!command` in a chat: what the user ran themselves.
        "user_command" => format!(
            "you ran   exit {} in {} ms  [{}]  {}",
            field("status"),
            field("ms"),
            field("cwd"),
            field("command")
        ),
        "auto_approved" => format!(
            "approved  {} (session {}, depth {}): {}",
            field("tool"),
            field("session"),
            field("depth"),
            field("detail")
        ),
        "dashboard_approved" | "dashboard_denied" => format!(
            "{}  {} in the dashboard{} (session {}, depth {}): {}",
            if event == "dashboard_approved" {
                "approved"
            } else {
                "denied  "
            },
            field("tool"),
            match field("scope").as_str() {
                "" => String::new(),
                scope => format!(", for the session ({scope})"),
            },
            field("session"),
            field("depth"),
            field("detail")
        ),
        _ => {
            let mut parts = vec![format!("{event:<9}")];
            if let Some(map) = value.as_object() {
                for (k, v) in map {
                    if k == "ts" || k == "event" {
                        continue;
                    }
                    let v = match v {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    parts.push(format!("{k}={v}"));
                }
            }
            parts.join(" ")
        }
    };
    format!("{ts} {}", body.replace(['\n', '\r'], " "))
}

fn audit_files(home: &Path) -> [PathBuf; 2] {
    let dir = home.join("audit");
    [dir.join("approvals.jsonl"), dir.join("commands.jsonl")]
}

/// Both audit logs, merged by time.
fn audit_lines(home: &Path) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for file in audit_files(home) {
        if let Ok(text) = std::fs::read_to_string(&file) {
            lines.extend(
                text.lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(audit_line),
            );
        }
    }
    lines.sort_by_key(|l| line_time(l));
    lines
}

/// New complete lines appended to `path` since `offset` (which moves on);
/// a file that shrank or was replaced is read from the start.
fn read_new(path: &Path, offset: &mut u64, id: &mut Option<(u64, u64)>) -> Vec<String> {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = std::fs::metadata(path) else {
        return Vec::new();
    };
    let now = (meta.dev(), meta.ino());
    if *id != Some(now) || meta.len() < *offset {
        *offset = if id.is_none() { meta.len() } else { 0 };
        *id = Some(now);
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    if file.seek(std::io::SeekFrom::Start(*offset)).is_err() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut reader = std::io::BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(n) if line.ends_with('\n') => {
                *offset += n as u64;
                out.push(line.trim_end_matches(['\n', '\r']).to_string());
            }
            // A line still being written: next time.
            Ok(_) => break,
            Err(_) => break,
        }
    }
    out
}

fn print_lines(lines: &[String]) -> Result<()> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in lines {
        if writeln!(out, "{line}").is_err() {
            // The reader went away (`| head`): stop quietly.
            crate::exit(0);
        }
    }
    out.flush().ok();
    Ok(())
}

/// Follow `files` (and turn audit records into lines) until interrupted.
fn follow(files: &[PathBuf], audit: bool, filter: &Filter) -> Result<()> {
    let mut state: Vec<(u64, Option<(u64, u64)>)> = vec![(0, None); files.len()];
    // Start at the current end of each file.
    for (i, file) in files.iter().enumerate() {
        let (offset, id) = &mut state[i];
        let _ = read_new(file, offset, id);
    }
    loop {
        for (i, file) in files.iter().enumerate() {
            let (offset, id) = &mut state[i];
            let mut fresh = read_new(file, offset, id);
            if audit {
                fresh = fresh.iter().map(|l| audit_line(l)).collect();
            }
            if !fresh.is_empty() {
                print_lines(&filter.apply(fresh))?;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

/// `journalctl` for the gateway's unit, its lines masked and filtered.
fn journal(
    home: &Path,
    scope: crate::service::Scope,
    args: &LogsArgs,
    filter: &Filter,
) -> Result<()> {
    let program = std::env::var("OSCAR_JOURNALCTL")
        .ok()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "journalctl".to_string());
    let unit = crate::service::unit(home);
    let mut command = std::process::Command::new(&program);
    if scope == crate::service::Scope::User {
        command.arg("--user");
    }
    command
        .args(["-u", &unit, "--no-pager", "-o", "short-iso"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped());
    if let Some(since) = filter.since {
        command.arg(format!("--since=@{}", since.timestamp()));
    }
    // Without a pattern journalctl picks the last lines itself.
    if args.grep.is_none() {
        command.arg(format!("--lines={}", args.lines));
    }
    if args.follow {
        command.arg("--follow");
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("could not run {program}; try `oscar logs gateway --file`"))?;
    let stdout = child.stdout.take().ok_or_else(|| anyhow!("no output"))?;
    let reader = std::io::BufReader::new(stdout);
    // journalctl's times are not RFC 3339 throughout; it did the --since.
    let grep_only = Filter {
        since: None,
        grep: filter.grep.clone(),
    };
    if args.follow {
        let mut shown_initial = Vec::new();
        for line in reader.lines() {
            let Ok(line) = line else { break };
            shown_initial.clear();
            shown_initial.push(line);
            print_lines(&grep_only.apply(shown_initial.drain(..)))?;
        }
    } else {
        let lines: Vec<String> = reader.lines().map_while(Result::ok).collect();
        print_lines(&last(grep_only.apply(lines), args.lines))?;
    }
    let _ = child.wait();
    Ok(())
}

/// The last `n` lines of one log file (`gateway`, `agent`, `errors`, `tui`,
/// or `audit` for both audit logs as lines), masked. Files only: the
/// gateway's journald copy is for `oscar logs`.
pub(crate) fn tail(home: &Path, source: &str, n: usize) -> Result<Vec<String>> {
    let dir = home.join("logs");
    let lines = match source {
        "gateway" => read_generations(&dir.join(GATEWAY_LOG)),
        "agent" => read_generations(&dir.join(AGENT_LOG)),
        "errors" => read_generations(&dir.join(ERRORS_LOG)),
        "tui" => read_generations(&dir.join(TUI_LOG)),
        "audit" => audit_lines(home),
        other => bail!("no log `{other}` (gateway, agent, errors, audit or tui)"),
    };
    Ok(last(lines, n).iter().map(|l| mask_text(l)).collect())
}

pub(crate) fn run(home: &Path, args: LogsArgs) -> Result<()> {
    register_home_secrets(home);
    let filter = Filter::new(&args)?;
    let dir = home.join("logs");
    let (files, audit): (Vec<PathBuf>, bool) = match args.source {
        LogSource::Gateway => {
            if !args.file
                && let Some((_, scope)) = crate::service::installed(home)
            {
                return journal(home, scope, &args, &filter);
            }
            (vec![dir.join(GATEWAY_LOG)], false)
        }
        LogSource::Agent => (vec![dir.join(AGENT_LOG)], false),
        LogSource::Errors => (vec![dir.join(ERRORS_LOG)], false),
        LogSource::Tui => (vec![dir.join(TUI_LOG)], false),
        LogSource::Audit => (audit_files(home).to_vec(), true),
    };
    let lines = if audit {
        audit_lines(home)
    } else {
        read_generations(&files[0])
    };
    if lines.is_empty() && !args.follow {
        let shown: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
        eprintln!("nothing logged yet ({})", shown.join(", "));
        return Ok(());
    }
    print_lines(&last(filter.apply(lines), args.lines))?;
    if args.follow {
        follow(&files, audit, &filter)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> oscar_testkit::TempDir {
        oscar_testkit::TempDir::new(&format!("logs-{tag}"))
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("30s").unwrap().num_seconds(), 30);
        assert_eq!(parse_duration("10m").unwrap().num_seconds(), 600);
        assert_eq!(parse_duration("1h30m").unwrap().num_seconds(), 5400);
        assert_eq!(parse_duration("2d").unwrap().num_seconds(), 172_800);
        for bad in ["", "10", "m", "1x", "1h30"] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn files_rotate_at_the_cap_and_keep_three_generations() {
        let dir = temp("rotate");
        let path = dir.join("x.log");
        let mut log = Rotating::new(path.clone());
        log.max = 100;
        for i in 0..40 {
            log.line(&format!("line {i:02} ........"));
        }
        assert!(std::fs::metadata(&path).unwrap().len() <= 100);
        for n in 1..=KEEP {
            assert!(dir.join(format!("x.log.{n}")).exists(), "generation {n}");
        }
        assert!(!dir.join(format!("x.log.{}", KEEP + 1)).exists());
        let all = read_generations(&path);
        assert_eq!(all.last().unwrap(), "line 39 ........");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // Written lines are masked.
        log.line("token sk-abcdefghijklmnopqrstuvwx in a line");
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("abcdefghijklmnop")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn filters_by_time_and_pattern() {
        let now = chrono::Utc::now();
        let old = (now - chrono::Duration::hours(3)).to_rfc3339();
        let new = (now - chrono::Duration::minutes(5)).to_rfc3339();
        let lines = vec![
            format!("{old} matrix: started"),
            "  continued old".to_string(),
            format!("{new} telegram: stopped: network"),
            "  continued new".to_string(),
            format!("{new} matrix: ok"),
        ];
        let filter = Filter {
            since: Some(now - chrono::Duration::hours(1)),
            grep: None,
        };
        let kept = filter.apply(lines.clone());
        assert_eq!(kept.len(), 3, "{kept:?}");
        assert!(kept[1].contains("continued new"));
        let filter = Filter {
            since: None,
            grep: Some(
                regex::RegexBuilder::new("MATRIX")
                    .case_insensitive(true)
                    .build()
                    .unwrap(),
            ),
        };
        assert_eq!(filter.apply(lines).len(), 2);
    }

    #[test]
    fn audit_records_become_lines() {
        let line = audit_line(
            r#"{"ts":"2026-01-01T00:00:00Z","event":"host_command","cwd":"/w","command":"ls -la","status":0,"ms":12}"#,
        );
        assert_eq!(
            line,
            "2026-01-01T00:00:00Z command   exit 0 in 12 ms  [/w]  ls -la"
        );
        let line = audit_line(
            r#"{"ts":"2026-01-01T00:00:01Z","event":"auto_approved","session":"s-1","tool":"bash","detail":"rm x","depth":0}"#,
        );
        assert!(
            line.contains("approved  bash (session s-1, depth 0): rm x"),
            "{line}"
        );
        assert_eq!(audit_line("not json"), "not json");
    }

    #[test]
    fn error_lines_are_recognised() {
        assert!(is_error_line("telegram: stopped: network down"));
        assert!(is_error_line("matrix: not running: no allowed users"));
        assert!(is_error_line("2026 WARN oscar: fallback left out"));
        assert!(!is_error_line("oscar gateway: serving matrix"));
        assert!(stamped("hello").ends_with("Z hello"));
        let t = "2026-01-01T00:00:00.000Z already";
        assert_eq!(stamped(t), t);
    }
}
