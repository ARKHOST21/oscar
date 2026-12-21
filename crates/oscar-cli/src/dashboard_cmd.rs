//! `oscar dashboard`: the local web dashboard (crate `oscar-dashboard`)
//! backed by Oscar's own state: status, chat with the agent, sessions,
//! scheduled jobs and the board, skills and proposals, memory, settings,
//! logs, and the operations pages (analytics, MCP, channels, the gateway,
//! hooks, plugins, profiles; see `dashboard_pages`). `oscar dashboard user`
//! manages the users who may sign in with a name and password.
//!
//! Another profile can be shown: read-only, unless the owner confirms
//! writing to it by typing its name. Chat stays with the profile the
//! dashboard was started in.
//!
//! The dashboard acts as the owner. Its chat follows the approve mode like
//! the terminal: `ask` asks in the page, `auto` runs what is not dangerous
//! with an audit line and asks in the page for dangerous commands, `never`
//! refuses. An answer given in the page is a real approval and is written
//! to the audit log (`dashboard_approved` / `dashboard_denied`). Everything
//! sent to the browser is masked; secrets can be written into
//! credentials.env but never read back.

use crate::config::Credentials;
use crate::connectors::Lookup;
use crate::ops::{is_secret_name, mask_text, register_home_secrets};
use crate::{
    ApproveMode, Ask, Cfg, audit_auto, chat_agent, config_cmd, ensure_session, library,
    load_history_noted, proposals_store, record_turn, reviewer, slash_command,
};
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use oscar_core::{AgentEvent, Approver, Decision, Provider};
use oscar_dashboard::{
    ApiError, ApiResult, ApprovalChoice, ApprovalRequest, Asker, ChatEvent, ChatReply, ChatTurn,
    ClarifyQuestion, Download, ToolState,
};
use oscar_state::Store;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A key chosen by the owner (environment or credentials.env): the access
/// token instead of a random one; required with `--public`.
pub const KEY_VAR: &str = "OSCAR_DASHBOARD_KEY";
/// Where a generated token is written (mode 0600), inside Oscar's home.
pub const TOKEN_FILE: &str = "dashboard.token";

#[derive(clap::Args, Debug)]
#[command(args_conflicts_with_subcommands = true)]
pub struct DashboardArgs {
    #[command(subcommand)]
    pub cmd: Option<DashboardCmd>,
    /// Address to listen on. Anything but loopback needs --public and
    /// OSCAR_DASHBOARD_KEY (or a dashboard user).
    #[arg(long, default_value = oscar_dashboard::DEFAULT_LISTEN)]
    listen: String,
    /// Confirm listening on an address other machines can reach (put TLS in
    /// front of it: the dashboard itself speaks plain HTTP).
    #[arg(long)]
    public: bool,
}

#[derive(clap::Subcommand, Debug)]
pub enum DashboardCmd {
    /// Users who may sign in with a name and password (Argon2id hashes in
    /// dashboard-users.json, mode 600) instead of the access key.
    User {
        #[command(subcommand)]
        cmd: UserCmd,
    },
}

#[derive(clap::Subcommand, Debug)]
pub enum UserCmd {
    /// Add a user. The password is typed twice (echo off), or read as one
    /// line from standard input with --password-stdin.
    Add {
        name: String,
        #[arg(long)]
        password_stdin: bool,
    },
    /// Change a user's password.
    Passwd {
        name: String,
        #[arg(long)]
        password_stdin: bool,
    },
    /// Remove a user (sign-ins already made last until they expire or the
    /// dashboard restarts).
    Remove { name: String },
    /// The users (names only).
    #[command(visible_alias = "ls")]
    List,
}

/// The password for `oscar dashboard user add|passwd`.
fn read_password(password_stdin: bool) -> Result<String> {
    use std::io::BufRead;
    if password_stdin {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        let password = line.trim_end_matches(['\n', '\r']).to_string();
        oscar_dashboard::users::check_password(&password).map_err(|e| anyhow!(e))?;
        return Ok(password);
    }
    if !crate::setup::terminal() {
        anyhow::bail!("type the password on a terminal, or pass --password-stdin");
    }
    let first = crate::setup::read_hidden("Password (at least 12 characters): ")?;
    oscar_dashboard::users::check_password(&first).map_err(|e| anyhow!(e))?;
    let again = crate::setup::read_hidden("Again: ")?;
    if first != again {
        anyhow::bail!("the two passwords differ; nothing changed");
    }
    Ok(first)
}

/// `oscar dashboard user …`: needs only Oscar's home.
pub fn manage(home: &Path, cmd: DashboardCmd) -> Result<()> {
    use oscar_dashboard::users::Users;
    let DashboardCmd::User { cmd } = cmd;
    let mut users = Users::load(home).map_err(|e| anyhow!(e))?;
    match cmd {
        UserCmd::Add {
            name,
            password_stdin,
        } => {
            if users.get(&name).is_some() {
                anyhow::bail!(
                    "user `{name}` exists; `oscar dashboard user passwd {name}` changes the password"
                );
            }
            let password = read_password(password_stdin)?;
            users.set(&name, &password, false).map_err(|e| anyhow!(e))?;
            users.save(home).map_err(|e| anyhow!(e))?;
            println!(
                "added dashboard user {name} ({}, mode 600; the password is stored only as an \
                 Argon2id hash). A running dashboard picks it up when it starts again.",
                Users::path(home).display()
            );
        }
        UserCmd::Passwd {
            name,
            password_stdin,
        } => {
            if users.get(&name).is_none() {
                anyhow::bail!("no dashboard user `{name}` (`oscar dashboard user list`)");
            }
            let password = read_password(password_stdin)?;
            users.set(&name, &password, true).map_err(|e| anyhow!(e))?;
            users.save(home).map_err(|e| anyhow!(e))?;
            println!("changed the password of {name}");
        }
        UserCmd::Remove { name } => {
            if !users.remove(&name) {
                anyhow::bail!("no dashboard user `{name}`");
            }
            users.save(home).map_err(|e| anyhow!(e))?;
            println!("removed dashboard user {name}");
        }
        UserCmd::List => {
            if users.users.is_empty() {
                println!("no dashboard users (`oscar dashboard user add <name>`)");
            }
            for user in &users.users {
                println!("{}", user.name);
            }
        }
    }
    Ok(())
}

/// `host:port`, with `localhost` meaning 127.0.0.1.
fn parse_listen(raw: &str) -> Result<SocketAddr> {
    let raw = raw.trim();
    let raw = raw
        .strip_prefix("localhost:")
        .map(|port| format!("127.0.0.1:{port}"))
        .unwrap_or_else(|| raw.to_string());
    raw.parse()
        .map_err(|_| anyhow!("--listen must be an address like 127.0.0.1:8650 (got `{raw}`)"))
}

/// Write the generated token to `$OSCAR_HOME/dashboard.token`, mode 0600
/// from the first byte.
fn write_token(home: &Path, token: &str) -> Result<PathBuf> {
    let path = home.join(TOKEN_FILE);
    crate::config::write_atomic(&path, &format!("{token}\n"), 0o600).map_err(|e| anyhow!(e))?;
    Ok(path)
}

pub async fn run(cfg: &Cfg, args: DashboardArgs) -> Result<()> {
    if let Some(cmd) = args.cmd {
        return manage(&cfg.home, cmd);
    }
    let addr = parse_listen(&args.listen)?;
    register_home_secrets(&cfg.home);
    let key = Lookup::load(&cfg.home).get(KEY_VAR);
    let users = oscar_dashboard::users::Users::load(&cfg.home).map_err(|e| anyhow!(e))?;
    oscar_dashboard::check_listen_with(&addr, key.as_deref(), users.users.len(), args.public)
        .map_err(|e| anyhow!(e))?;
    let token = key.clone().unwrap_or_else(oscar_dashboard::new_token);
    // Masked wherever Oscar masks secrets (logs, tool output, the page).
    oscar_core::register_secret(&token);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| anyhow!("cannot listen on {addr}: {e}"))?;
    let bound = listener.local_addr()?;
    let token_file = match &key {
        Some(_) => None,
        None => Some(write_token(&cfg.home, &token)?),
    };
    let provider = cfg.provider().map_err(|e| e.to_string());
    eprintln!(
        "Oscar dashboard on http://{bound}/ — approve {}, sandbox {}{}",
        format!("{:?}", cfg.approve).to_lowercase(),
        format!("{:?}", cfg.sandbox).to_lowercase(),
        match &provider {
            Ok((_, model)) => format!(", model {model}"),
            Err(_) => ", no model configured (chat is off; `oscar setup`)".into(),
        }
    );
    match &token_file {
        // Shown once, to the owner, by design; never logged.
        Some(file) => {
            eprintln!("Open http://{bound}/login#token={token}");
            eprintln!(
                "(the token is also in {}, mode 600; a new one is made at every start)",
                file.display()
            );
        }
        None => eprintln!("Sign in with {KEY_VAR}."),
    }
    if !users.users.is_empty() {
        eprintln!(
            "{} dashboard user(s) may also sign in with a name and password.",
            users.users.len()
        );
    }
    if args.public && !addr.ip().is_loopback() {
        eprintln!(
            "Listening beyond this machine: put TLS in front (a reverse proxy); the dashboard \
             speaks plain HTTP and sign-ins would cross the network readable."
        );
    }
    eprintln!(
        "The dashboard acts as you: approvals given there are real approvals. Ctrl-C stops it."
    );
    let base = Arc::new(DashBackend {
        cfg: cfg.clone(),
        provider,
        store: Arc::new(Mutex::new(Store::open(&cfg.db)?)),
        allows: Mutex::default(),
        logins: Mutex::default(),
    });
    let backend = Arc::new(Dash::new(base));
    let mut options = oscar_dashboard::Options::new(token);
    options.public = args.public && !addr.ip().is_loopback();
    options.users = users;
    oscar_dashboard::serve(listener, backend, options, std::future::pending()).await?;
    Ok(())
}

/// The dashboard's backend for one profile's home.
pub(crate) struct DashBackend {
    pub(crate) cfg: Cfg,
    provider: std::result::Result<(Arc<dyn Provider>, String), String>,
    pub(crate) store: Arc<Mutex<Store>>,
    /// "Allow for this session" grants, per chat session.
    allows: Mutex<HashMap<String, Arc<oscar_approval::SessionAllows>>>,
    /// MCP sign-ins started from the page.
    pub(crate) logins: crate::dashboard_pages::Logins,
}

impl DashBackend {
    /// The same dashboard over another profile's home (its settings and
    /// state; the model stays the started profile's, and chat is off).
    fn for_home(&self, home: &Path) -> Result<Self> {
        let mut cfg = self.cfg.clone();
        cfg.home = home.to_path_buf();
        cfg.db = home.join("oscar.db");
        register_home_secrets(home);
        Ok(Self {
            store: Arc::new(Mutex::new(Store::open(&cfg.db)?)),
            cfg,
            provider: Err("chat runs in the profile the dashboard was started in".into()),
            allows: Mutex::default(),
            logins: Mutex::default(),
        })
    }
}

/// What the dashboard shows: the profile it was started in, or another one
/// (read-only unless the owner confirmed writing to it).
struct View {
    backend: Arc<DashBackend>,
    profile: String,
    write: bool,
}

/// The backend the server talks to: every request goes to the profile
/// shown.
struct Dash {
    base: Arc<DashBackend>,
    base_profile: String,
    view: Mutex<Option<View>>,
}

impl Dash {
    fn new(base: Arc<DashBackend>) -> Self {
        // A home that is no profile is called `started` (what the page
        // sends to come back to it).
        let base_profile =
            crate::profile_cmd::profile_of(&base.cfg.home).unwrap_or_else(|| "started".into());
        Self {
            base,
            base_profile,
            view: Mutex::new(None),
        }
    }

    /// The profile shown now.
    fn current(&self) -> Arc<DashBackend> {
        self.view
            .lock()
            .ok()
            .and_then(|v| v.as_ref().map(|v| v.backend.clone()))
            .unwrap_or_else(|| self.base.clone())
    }

    fn shown(&self) -> (String, bool, bool) {
        match self.view.lock().ok().as_deref() {
            Some(Some(v)) => (v.profile.clone(), true, v.write),
            _ => (self.base_profile.clone(), false, true),
        }
    }
}

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::new(500, mask_text(&e.to_string()))
}

fn bad(e: impl std::fmt::Display) -> ApiError {
    ApiError::bad_request(mask_text(&e.to_string()))
}

/// A short, one-line summary of a tool call's arguments.
fn call_summary(args: &Value) -> String {
    let text = [
        "command", "path", "url", "query", "pattern", "name", "action",
    ]
    .iter()
    .find_map(|k| args.get(*k).and_then(Value::as_str).map(str::to_string))
    .unwrap_or_else(|| args.to_string());
    let short: String = text.chars().take(120).collect();
    mask_text(&if short.len() < text.len() {
        format!("{short}…")
    } else {
        short
    })
}

fn role(role: &oscar_core::Role) -> &'static str {
    match role {
        oscar_core::Role::User => "user",
        oscar_core::Role::Assistant => "assistant",
        oscar_core::Role::Tool => "tool",
        oscar_core::Role::System => "system",
    }
}

fn scope_json(entries: &[String], scope: oscar_tools::memory::Scope) -> Value {
    json!({
        "file": scope.file_name(),
        "entries": entries.iter().map(|e| mask_text(e)).collect::<Vec<_>>(),
        "used": oscar_tools::memory::used_chars(entries),
        "limit": scope.limit(),
    })
}

impl DashBackend {
    /// This page's approvals for `session`: the rules and (in smart mode)
    /// the reviewer, then the person at the page, who is audited.
    fn page_approver(&self, session: &str, asker: &Asker) -> Arc<dyn Approver> {
        let cfg = &self.cfg;
        let allows = self.session_allows(session);
        let notices = asker.clone();
        crate::approvals::Guard::new(
            cfg,
            Arc::new(DashApprover {
                asker: asker.clone(),
                allows: allows.clone(),
                mode: cfg.approve,
                audit: cfg.home.join("audit").join("approvals.jsonl"),
                session: session.to_string(),
            }),
            cfg.approve,
            session,
        )
        .with_allows(allows)
        .with_notice(Arc::new(move |text: &str| {
            notices.send(ChatEvent::Notice {
                text: mask_text(text),
            });
        }))
        .records_people(false)
        .arc()
    }

    pub(crate) fn store(&self) -> Result<std::sync::MutexGuard<'_, Store>, ApiError> {
        self.store
            .lock()
            .map_err(|_| ApiError::new(500, "the session store is unavailable"))
    }

    fn cron(&self) -> (oscar_cron::Tz, oscar_cron::Limits) {
        crate::cron_cmd::settings(&Lookup::load(&self.cfg.home))
    }

    pub(crate) fn job_json(&self, job: &oscar_state::Job) -> Value {
        let (tz, _) = self.cron();
        let mut value = oscar_cron::ops::to_json(job, chrono::Utc::now(), tz);
        if let Some(prompt) = value.get("prompt").and_then(Value::as_str) {
            value["prompt"] = json!(mask_text(prompt));
        }
        value
    }

    fn session_allows(&self, session: &str) -> Arc<oscar_approval::SessionAllows> {
        self.allows
            .lock()
            .map(|mut map| map.entry(session.to_string()).or_default().clone())
            .unwrap_or_default()
    }

    fn messages(&self, id: &str) -> Result<Vec<Value>, ApiError> {
        let store = self.store()?;
        if !store.session_exists(id).map_err(internal)? {
            return Err(ApiError::not_found(format!("no session {id}")));
        }
        let messages = store.messages(id).map_err(internal)?;
        Ok(messages
            .iter()
            .map(|m| {
                json!({
                    "role": role(&m.role),
                    "content": mask_text(&m.content),
                    "tools": m.tool_calls.iter().map(|c| json!({
                        "name": c.name,
                        "summary": call_summary(&c.arguments),
                    })).collect::<Vec<_>>(),
                    "images": m.images.len(),
                })
            })
            .collect())
    }
}

/// Append one record to an audit log (0600), before the decision counts.
fn audit_record(path: &Path, record: &Value) -> std::result::Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    // One write for the whole line, so writers never splice lines.
    file.write_all(format!("{record}\n").as_bytes())
        .and_then(|_| file.flush())
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Approvals in the page, following the approve mode.
struct DashApprover {
    asker: Asker,
    allows: Arc<oscar_approval::SessionAllows>,
    mode: ApproveMode,
    audit: PathBuf,
    session: String,
}

#[async_trait]
impl Approver for DashApprover {
    /// [`Approver::ask`], except that a call the tool would refuse
    /// whatever the answer is refused instead of put before the person
    /// (see `crate::approvals::refused_ahead`).
    async fn ask_in(
        &self,
        prompt: &oscar_core::ApprovalPrompt,
        ctx: &oscar_core::ToolContext,
    ) -> Decision {
        if let Some(refused) = crate::approvals::refused_ahead(
            !self.allows.covers(prompt) && crate::approvals::before_a_person(self.mode, prompt),
            ctx,
        ) {
            return refused;
        }
        self.ask(prompt).await
    }

    async fn ask(&self, prompt: &oscar_core::ApprovalPrompt) -> Decision {
        if self.allows.covers(prompt) {
            return Decision::Allow;
        }
        match self.mode {
            ApproveMode::Never => {
                self.asker.send(ChatEvent::Notice {
                    text: format!("[approve:never] refused {}", prompt.tool),
                });
                return Decision::Deny("approval mode is 'never'".into());
            }
            // The page is a human, so dangerous commands still go there
            // (in yolo: the ones the guard in front left to a person).
            ApproveMode::Auto | ApproveMode::Yolo if !prompt.dangerous => {
                return match audit_auto(&self.audit, &self.session, prompt) {
                    Ok(()) => {
                        self.asker.send(ChatEvent::Notice {
                            text: format!(
                                "[approve:{}] {}: {}",
                                crate::live::mode_name(self.mode),
                                prompt.tool,
                                crate::clip_inline(
                                    &mask_text(&prompt.detail),
                                    crate::AUTO_NOTE_CHARS
                                )
                            ),
                        });
                        Decision::Allow
                    }
                    Err(e) => Decision::Deny(format!("audit log unavailable: {e}")),
                };
            }
            _ => {}
        }
        // The page's button reads "Allow for this session (…)".
        let scope = self.allows.offer(prompt).map(|offer| match offer.minutes {
            Some(minutes) => format!("{}, {minutes} min", offer.covers),
            None => offer.to_string(),
        });
        let choice = self
            .asker
            .approve(ApprovalRequest {
                tool: prompt.tool.clone(),
                reason: prompt.phrase.clone(),
                detail: mask_text(&prompt.detail),
                dangerous: prompt.dangerous,
                scope: scope.clone(),
            })
            .await;
        let (event, granted) = match choice {
            ApprovalChoice::Deny => ("dashboard_denied", None),
            ApprovalChoice::Once => ("dashboard_approved", None),
            ApprovalChoice::Session => ("dashboard_approved", scope.clone()),
        };
        let record = json!({
            "ts": chrono::Utc::now().to_rfc3339(),
            "event": event,
            "session": self.session,
            "tool": prompt.tool,
            "detail": prompt.detail,
            "depth": prompt.depth,
            "scope": granted,
        });
        let written = audit_record(&self.audit, &record);
        match (choice, written) {
            (ApprovalChoice::Deny, _) => Decision::Deny("not approved in the dashboard".into()),
            (_, Err(e)) => Decision::Deny(format!("audit log unavailable: {e}")),
            (ApprovalChoice::Session, Ok(())) => {
                self.allows.remember(prompt);
                Decision::Allow
            }
            (ApprovalChoice::Once, Ok(())) => Decision::Allow,
        }
    }
}

/// `clarify` in the page.
struct DashClarifier {
    asker: Asker,
}

#[async_trait]
impl oscar_core::Clarifier for DashClarifier {
    async fn ask(
        &self,
        questions: &[oscar_core::Question],
    ) -> (Vec<oscar_core::Answer>, oscar_core::ClarifyOutcome) {
        use oscar_core::{Answer, ClarifyOutcome};
        let view = questions
            .iter()
            .map(|q| ClarifyQuestion {
                question: q.question.clone(),
                choices: q.choices.clone(),
                multi_select: q.multi_select,
            })
            .collect();
        match self.asker.clarify(view).await {
            Some(answers) => {
                let mut out: Vec<Answer> = answers
                    .into_iter()
                    .zip(questions)
                    .map(|(a, q)| match a {
                        Some(text) if !text.trim().is_empty() => {
                            oscar_core::clarify::parse_reply(q, &text)
                        }
                        _ => Answer::Skipped,
                    })
                    .collect();
                out.resize(questions.len(), Answer::Unanswered);
                (out, ClarifyOutcome::Submitted)
            }
            None => (
                vec![Answer::Unanswered; questions.len()],
                ClarifyOutcome::Cancelled,
            ),
        }
    }
}

/// An agent event as a page event, masked.
fn page_event(event: AgentEvent) -> Option<ChatEvent> {
    Some(match event {
        AgentEvent::Delta { text } => ChatEvent::Delta {
            text: mask_text(&text),
        },
        AgentEvent::Reasoning { text } => ChatEvent::Reasoning {
            text: mask_text(&text),
        },
        AgentEvent::ToolCall { name, summary, .. } => ChatEvent::Tool {
            name,
            summary: mask_text(&summary),
            state: ToolState::Running,
        },
        AgentEvent::ToolResult { name, ok } => ChatEvent::Tool {
            name,
            summary: String::new(),
            state: if ok {
                ToolState::Done
            } else {
                ToolState::Failed
            },
        },
        // "refused" only for what policy or an approval turned down; a call
        // written wrong never ran either, and its line says what was wrong.
        AgentEvent::ToolRejected { name, code } => match oscar_core::not_run(&code) {
            "refused" => ChatEvent::Tool {
                name,
                summary: String::new(),
                state: ToolState::Refused,
            },
            why => ChatEvent::Tool {
                name,
                summary: why.to_string(),
                state: ToolState::Failed,
            },
        },
        AgentEvent::ProviderNotice { message } => ChatEvent::Notice {
            text: mask_text(&message),
        },
        AgentEvent::Attachment { path, mime, .. } => ChatEvent::Notice {
            text: format!("{mime} saved to {}", path.display()),
        },
        other => ChatEvent::Notice {
            text: mask_text(&crate::tuning::event_note(&other)?),
        },
    })
}

/// A session for the pages: its title (or first message), where it came
/// from, when, and whether it is archived or pinned.
fn session_json(s: &oscar_state::SessionInfo) -> Value {
    json!({
        "id": s.id,
        "title": s.title.as_deref().map(mask_text),
        "label": mask_text(&s.label(80)),
        "origin": s.origin(),
        "model": s.model,
        "created": s.created_at,
        "updated": s.updated_at,
        "messages": s.messages,
        "archived": s.archived_at.is_some(),
        "pinned": s.pinned,
        "parent": s.parent,
    })
}

fn new_session_id() -> String {
    format!(
        "dash-{}-{}",
        chrono::Utc::now().format("%Y%m%d-%H%M%S"),
        oscar_dashboard::random_hex(3)
    )
}

#[async_trait]
impl oscar_dashboard::Backend for Dash {
    fn status(&self) -> ApiResult {
        let mut value = self.current().status()?;
        let (profile, other, write) = self.shown();
        value["viewing"] = json!({"profile": profile, "other": other, "write": write});
        Ok(value)
    }
    fn sessions(&self, limit: usize, archived: bool) -> ApiResult {
        self.current().sessions(limit, archived)
    }
    fn session_action(&self, id: &str, action: &str) -> ApiResult {
        self.current().session_action(id, action)
    }
    fn search_sessions(&self, query: &str, limit: usize) -> ApiResult {
        self.current().search_sessions(query, limit)
    }
    fn transcript(&self, id: &str) -> ApiResult {
        self.current().transcript(id)
    }
    fn export(&self, id: &str, format: &str) -> Result<Download, ApiError> {
        self.current().export(id, format)
    }
    fn jobs(&self) -> ApiResult {
        self.current().jobs()
    }
    fn create_job(&self, spec: &Value) -> ApiResult {
        self.current().create_job(spec)
    }
    fn job_action(&self, id: &str, action: &str) -> ApiResult {
        self.current().job_action(id, action)
    }
    fn board(&self, board: Option<&str>) -> ApiResult {
        self.current().board(board)
    }
    fn move_card(&self, id: i64, column: &str) -> ApiResult {
        self.current().move_card(id, column)
    }
    fn skills(&self) -> ApiResult {
        self.current().skills()
    }
    fn skill(&self, name: &str) -> ApiResult {
        self.current().skill(name)
    }
    fn proposals(&self) -> ApiResult {
        self.current().proposals()
    }
    fn proposal(&self, id: &str) -> ApiResult {
        self.current().proposal(id)
    }
    fn decide_proposal(&self, id: &str, accept: bool) -> ApiResult {
        self.current().decide_proposal(id, accept)
    }
    fn memory(&self) -> ApiResult {
        self.current().memory()
    }
    fn edit_memory(&self, scope: &str, edit: &Value) -> ApiResult {
        self.current().edit_memory(scope, edit)
    }
    fn config(&self) -> ApiResult {
        self.current().config()
    }
    fn set_config(&self, key: &str, value: &str) -> ApiResult {
        self.current().set_config(key, value)
    }
    fn unset_config(&self, key: &str) -> ApiResult {
        self.current().unset_config(key)
    }
    fn set_secret(&self, name: &str, value: &str) -> ApiResult {
        self.current().set_secret(name, value)
    }
    fn logs(&self, source: &str, lines: usize) -> ApiResult {
        self.current().logs(source, lines)
    }
    async fn chat(&self, turn: ChatTurn, asker: Asker) -> std::result::Result<ChatReply, String> {
        let (profile, other, _) = self.shown();
        if other {
            return Err(format!(
                "chat runs in the profile the dashboard was started in ({}); this page shows {profile}",
                self.base_profile
            ));
        }
        self.base.chat(turn, asker).await
    }
    fn analytics(&self, days: u32) -> ApiResult {
        crate::dashboard_pages::analytics(&self.current(), days)
    }
    fn update_job(&self, id: &str, spec: &Value) -> ApiResult {
        crate::dashboard_pages::update_job(&self.current(), id, spec)
    }
    fn job_runs(&self, id: &str, limit: usize) -> ApiResult {
        crate::dashboard_pages::job_runs(&self.current(), id, limit)
    }
    fn inbox(&self, limit: usize, unread_only: bool) -> ApiResult {
        crate::dashboard_pages::inbox(&self.current(), limit, unread_only)
    }
    fn inbox_item(&self, id: i64) -> ApiResult {
        crate::dashboard_pages::inbox_item(&self.current(), id)
    }
    fn inbox_action(&self, id: i64, action: &str) -> ApiResult {
        crate::dashboard_pages::inbox_action(&self.current(), id, action)
    }
    fn toggle_skill(&self, name: &str, enabled: bool) -> ApiResult {
        crate::dashboard_pages::toggle_skill(&self.current(), name, enabled)
    }
    async fn hub_search(&self, query: &str) -> ApiResult {
        crate::dashboard_pages::hub_search(&self.current(), query).await
    }
    async fn hub_preview(&self, source: &str) -> ApiResult {
        crate::dashboard_pages::hub_preview(&self.current(), source).await
    }
    async fn hub_install(&self, source: &str, confirm: &str, force: bool) -> ApiResult {
        crate::dashboard_pages::hub_install(&self.current(), source, confirm, force).await
    }
    fn curator(&self) -> ApiResult {
        crate::dashboard_pages::curator(&self.current())
    }
    fn mcp(&self) -> ApiResult {
        crate::dashboard_pages::mcp(&self.current())
    }
    fn mcp_add(&self, spec: &Value) -> ApiResult {
        crate::dashboard_pages::mcp_add(&self.current(), spec)
    }
    fn mcp_action(&self, name: &str, action: &str) -> ApiResult {
        crate::dashboard_pages::mcp_action(&self.current(), name, action)
    }
    async fn mcp_refresh(&self, name: &str) -> ApiResult {
        crate::dashboard_pages::mcp_refresh(&self.current(), name).await
    }
    async fn mcp_login(&self, name: &str) -> ApiResult {
        crate::dashboard_pages::mcp_login(&self.current(), name).await
    }
    fn mcp_login_paste(&self, name: &str, url: &str) -> ApiResult {
        crate::dashboard_pages::mcp_login_paste(&self.current(), name, url)
    }
    fn channels(&self) -> ApiResult {
        crate::dashboard_pages::channels(&self.current())
    }
    fn set_channel(&self, platform: &str, key: &str, value: &str) -> ApiResult {
        crate::dashboard_pages::set_channel(&self.current(), platform, key, value)
    }
    fn set_channel_secret(&self, platform: &str, name: &str, value: &str) -> ApiResult {
        crate::dashboard_pages::set_channel_secret(&self.current(), platform, name, value)
    }
    fn pairing_action(&self, code: &str, approve: bool, platform: Option<&str>) -> ApiResult {
        crate::dashboard_pages::pairing_action(&self.current(), code, approve, platform)
    }
    fn gateway(&self) -> ApiResult {
        crate::dashboard_pages::gateway(&self.current())
    }
    fn gateway_control(&self, verb: &str) -> ApiResult {
        crate::dashboard_pages::gateway_control(&self.current(), verb)
    }
    fn hooks(&self) -> ApiResult {
        crate::dashboard_pages::hooks(&self.current())
    }
    async fn test_hook(&self, event: &str, tool: &str) -> ApiResult {
        crate::dashboard_pages::test_hook(&self.current(), event, tool).await
    }
    fn plugins(&self) -> ApiResult {
        crate::dashboard_pages::plugins(&self.current())
    }
    fn plugin_file(&self, plugin: &str, path: &str) -> Result<(String, Vec<u8>), ApiError> {
        crate::dashboard_pages::plugin_file(&self.current(), plugin, path)
    }
    fn profiles(&self) -> ApiResult {
        let (shown, other, write) = self.shown();
        let user = crate::profile_cmd::user_home();
        let all = user
            .as_deref()
            .map(crate::profile_cmd::all)
            .unwrap_or_default();
        Ok(json!({
            "started": self.base_profile,
            "shown": shown,
            "other": other,
            "write": write,
            "profiles": all.iter().filter(|(_, home)| home.is_dir()).map(|(name, home)| json!({
                "name": name,
                "home": home.display().to_string(),
                "gateway": mask_text(&crate::ops::gateway_state(home)),
            })).collect::<Vec<_>>(),
        }))
    }
    fn switch_profile(&self, name: &str, write: bool) -> ApiResult {
        if name == self.base_profile {
            if let Ok(mut view) = self.view.lock() {
                *view = None;
            }
            return Ok(json!({
                "ok": true,
                "message": format!("back to {name}, the profile the dashboard was started in"),
            }));
        }
        let user = crate::profile_cmd::user_home()
            .ok_or_else(|| ApiError::bad_request("HOME is not set: no profiles"))?;
        let home = crate::profile_cmd::home_for(&user, name).map_err(bad)?;
        if !home.is_dir() {
            return Err(ApiError::not_found(format!(
                "profile {name} does not exist"
            )));
        }
        let backend = Arc::new(self.base.for_home(&home).map_err(internal)?);
        if let Ok(mut view) = self.view.lock() {
            *view = Some(View {
                backend,
                profile: name.to_string(),
                write,
            });
        }
        Ok(json!({
            "ok": true,
            "message": if write {
                format!("showing profile {name}; changes made here go to it")
            } else {
                format!("showing profile {name}, read-only")
            },
        }))
    }
    fn read_only(&self) -> Option<String> {
        match self.view.lock().ok().as_deref() {
            Some(Some(v)) if !v.write => Some(format!(
                "profile {} is shown read-only; switch back to {} or confirm writing to it",
                v.profile, self.base_profile
            )),
            _ => None,
        }
    }
}

#[async_trait]
impl oscar_dashboard::Backend for DashBackend {
    fn status(&self) -> ApiResult {
        let cfg = &self.cfg;
        let home = &cfg.home;
        let lookup = Lookup::load(home);
        let platforms: Vec<&str> = crate::gateway_cmd::Which::ALL
            .into_iter()
            .filter(|w| w.configured(&lookup))
            .map(|w| w.name())
            .collect();
        let model = match (cfg.settings.provider_id(), cfg.settings.model_id()) {
            (Some(p), Some(m)) => Some(format!("{p} / {m}")),
            (Some(p), None) => Some(format!("{p} (no model)")),
            _ => None,
        };
        let (sessions, jobs, paused, cards) = {
            let store = self.store()?;
            let sessions = store
                .recent_sessions(10_000, None)
                .map(|s| s.len())
                .unwrap_or(0);
            let jobs = store.jobs().unwrap_or_default();
            let paused = jobs.iter().filter(|j| j.state() == "paused").count();
            let cards = store
                .kanban_cards(&oscar_state::CardFilter {
                    limit: 10_000,
                    ..Default::default()
                })
                .map(|c| c.len())
                .unwrap_or(0);
            (sessions, jobs.len(), paused, cards)
        };
        let plugins: Vec<Value> = crate::plugins::summary(home)
            .into_iter()
            .map(|(name, version, status)| json!({"name": name, "version": version, "status": status}))
            .collect();
        Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "profile": crate::profile_cmd::profile_of(home).unwrap_or_else(|| "(custom home)".into()),
            "home": home.display().to_string(),
            "workspace": cfg.workspace.display().to_string(),
            "model": model,
            "approve": format!("{:?}", cfg.approve).to_lowercase(),
            "sandbox": format!("{:?}", cfg.sandbox).to_lowercase(),
            "gateway": mask_text(&crate::ops::gateway_state(home)),
            "platforms": platforms,
            "counts": {
                "sessions": sessions,
                "jobs": jobs,
                "jobs_paused": paused,
                "board_cards": cards,
            },
            "plugins": plugins,
            "errors": crate::ops::last_errors(home, 8),
        }))
    }

    fn sessions(&self, limit: usize, archived: bool) -> ApiResult {
        let store = self.store()?;
        let found = store
            .find_sessions(&oscar_state::SessionQuery {
                archived: Some(archived),
                limit,
                ..Default::default()
            })
            .map_err(internal)?;
        let sessions: Vec<Value> = found.iter().map(session_json).collect();
        Ok(json!({ "sessions": sessions, "archived": archived }))
    }

    fn session_action(&self, id: &str, action: &str) -> ApiResult {
        let store = self.store()?;
        let done = match action {
            "archive" => store.set_session_archived(id, true),
            "unarchive" => store.set_session_archived(id, false),
            "pin" => store.set_session_pinned(id, true),
            "unpin" => store.set_session_pinned(id, false),
            other => return Err(bad(format!("unknown session action {other}"))),
        }
        .map_err(internal)?;
        if !done {
            return Err(ApiError::not_found(format!("no session {id}")));
        }
        let info = store.session_info(id).map_err(internal)?;
        Ok(json!({ "session": info.as_ref().map(session_json) }))
    }

    fn search_sessions(&self, query: &str, limit: usize) -> ApiResult {
        let store = self.store()?;
        let hits = store
            .search(
                query,
                &oscar_state::SearchScope {
                    limit,
                    ..Default::default()
                },
            )
            .map_err(bad)?;
        Ok(json!({
            "hits": hits.into_iter().map(|h| json!({
                "session": h.session_id,
                "role": h.role,
                "snippet": mask_text(&h.snippet),
                "when": h.created_at,
            })).collect::<Vec<_>>()
        }))
    }

    fn transcript(&self, id: &str) -> ApiResult {
        let messages = self.messages(id)?;
        let store = self.store()?;
        let info = store.session_info(id).map_err(internal)?;
        let mut out = info
            .as_ref()
            .map(session_json)
            .unwrap_or_else(|| json!({ "id": id }));
        out["messages"] = Value::Array(messages);
        Ok(out)
    }

    /// The same exports as `oscar sessions export`: Markdown, JSON or HTML,
    /// redacted, tool outputs as stored.
    fn export(&self, id: &str, format: &str) -> Result<Download, ApiError> {
        let format = crate::export::Format::parse(format)
            .ok_or_else(|| bad(format!("export format is md, json or html, not {format}")))?;
        let store = self.store()?;
        if !store.session_exists(id).map_err(internal)? {
            return Err(ApiError::not_found(format!("no session {id}")));
        }
        let export = crate::export::Export::load(&store, id).map_err(internal)?;
        let mime = match format {
            crate::export::Format::Json => format.mime().to_string(),
            _ => format!("{}; charset=utf-8", format.mime()),
        };
        Ok(Download {
            filename: export.file_name(format),
            mime,
            body: export.render(format),
        })
    }

    fn jobs(&self) -> ApiResult {
        let (tz, _) = self.cron();
        let jobs = self.store()?.jobs().map_err(internal)?;
        Ok(json!({
            "timezone": tz.name(),
            "jobs": jobs.iter().map(|j| self.job_json(j)).collect::<Vec<_>>(),
        }))
    }

    fn create_job(&self, spec: &Value) -> ApiResult {
        let text = |k: &str| {
            spec.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let lookup = Lookup::load(&self.cfg.home);
        // Nothing said: the inbox (the dashboard shows it); else `inbox`,
        // chats, `all` or `none`, as everywhere a job is made.
        let delivery = match text("deliver").as_deref() {
            None => oscar_cron::tool::Delivery::default_for(None),
            Some(raw) => oscar_cron::tool::parse_delivery(
                raw,
                None,
                &crate::targets::ChatTargets::new(&lookup, self.store.clone()),
            )
            .map_err(bad)?,
        };
        let mut chats = delivery.chats.into_iter();
        let (tz, limits) = self.cron();
        let store = self.store()?;
        let ctx = oscar_cron::ops::Ctx {
            store: &store,
            now: chrono::Utc::now(),
            tz,
            limits,
        };
        let settings = oscar_state::JobSettings {
            skills: crate::dashboard_pages::skill_list(spec).unwrap_or_default(),
            model: text("model"),
            ..Default::default()
        };
        let checks = crate::cron_cmd::CliChecks::new(&self.cfg);
        let job = oscar_cron::ops::create_checked(
            &ctx,
            oscar_cron::ops::Spec {
                name: text("name"),
                prompt: text("prompt").unwrap_or_default(),
                schedule: text("schedule").unwrap_or_default(),
                deliver: chats.next(),
                deliver_more: chats.collect(),
                deliver_all: delivery.all,
                deliver_inbox: delivery.inbox,
                origin: Some("dashboard".into()),
                settings,
                ..Default::default()
            },
            Some(&checks),
        )
        .map_err(bad)?;
        drop(store);
        Ok(self.job_json(&job))
    }

    fn job_action(&self, id: &str, action: &str) -> ApiResult {
        let (tz, limits) = self.cron();
        let store = self.store()?;
        let ctx = oscar_cron::ops::Ctx {
            store: &store,
            now: chrono::Utc::now(),
            tz,
            limits,
        };
        let job = match action {
            "pause" => oscar_cron::ops::pause(&ctx, id),
            "resume" => oscar_cron::ops::resume(&ctx, id),
            "remove" => oscar_cron::ops::remove(&ctx, id),
            "run" => {
                drop(store);
                return crate::dashboard_pages::run_job_now(self, id);
            }
            other => return Err(bad(format!("no job action {other}"))),
        }
        .map_err(bad)?;
        drop(store);
        Ok(self.job_json(&job))
    }

    fn board(&self, board: Option<&str>) -> ApiResult {
        let store = self.store()?;
        let board = store.kanban_board_or_default(board).map_err(bad)?;
        let cards = store
            .kanban_cards(&oscar_state::CardFilter {
                board: Some(board.slug.clone()),
                limit: 500,
                ..Default::default()
            })
            .map_err(internal)?;
        let boards: Vec<String> = store
            .kanban_boards()
            .unwrap_or_default()
            .into_iter()
            .map(|b| b.slug)
            .collect();
        Ok(json!({
            "board": {"slug": board.slug, "name": board.name, "columns": board.columns},
            "boards": boards,
            "cards": cards.iter().map(|c| json!({
                "id": c.id,
                "title": mask_text(&c.title),
                "status": c.status,
                "assignee": c.assignee,
                "priority": c.priority,
                "description": mask_text(&c.description),
            })).collect::<Vec<_>>(),
        }))
    }

    fn move_card(&self, id: i64, column: &str) -> ApiResult {
        let store = self.store()?;
        let card = store.move_kanban_card(id, column, "user").map_err(bad)?;
        Ok(json!({"id": card.id, "status": card.status, "title": mask_text(&card.title)}))
    }

    fn skills(&self) -> ApiResult {
        let lib = library(&self.cfg);
        let installed = oscar_skills::hub::Lock::load(lib.root())
            .map(|lock| lock.skills)
            .unwrap_or_default();
        let plugins_root = self.cfg.home.join("plugins");
        let skills = lib.list().map_err(internal)?;
        Ok(json!({
            "skills": skills.iter().map(|s| {
                let plugin = s.path.strip_prefix(&plugins_root).ok()
                    .and_then(|rest| rest.components().next())
                    .map(|c| c.as_os_str().to_string_lossy().to_string());
                let origin = match (s.origin, &plugin) {
                    (_, Some(p)) => format!("plugin {p}"),
                    (oscar_skills::Origin::Bundled, None) => "bundled".into(),
                    (oscar_skills::Origin::User, None) => "user".into(),
                    (oscar_skills::Origin::Agent, None) => "agent".into(),
                    (oscar_skills::Origin::Project, None) => "project".into(),
                    (oscar_skills::Origin::Extra, None) => "extra".into(),
                };
                json!({
                    "name": s.name,
                    "description": mask_text(&s.description),
                    "version": s.version,
                    "origin": origin,
                    "source": installed.get(&s.name).filter(|_| plugin.is_none()).map(|e| e.source.clone()),
                    "enabled": !lib.is_disabled(&s.name),
                })
            }).collect::<Vec<_>>()
        }))
    }

    fn skill(&self, name: &str) -> ApiResult {
        let lib = library(&self.cfg);
        let skill = lib
            .get(name)
            .map_err(|e| ApiError::not_found(e.to_string()))?;
        // Only a skill that takes notes loads them (not one that took the
        // name of a bundled skill with notes).
        let notes = lib
            .notes(&skill.name)
            .filter(|_| oscar_skills::notes::takes_notes(&skill));
        Ok(json!({
            "name": skill.name,
            "description": mask_text(&skill.description),
            "origin": format!("{:?}", skill.origin).to_lowercase(),
            "path": skill.path.display().to_string(),
            "body": mask_text(&skill.body),
            // The local notes kept beside a read-only skill, and whether the
            // skill changed since they were checked.
            "notes": notes.as_ref().map(|n| mask_text(&n.text)),
            "notes_stale": lib.notes_stale(&skill),
        }))
    }

    fn proposals(&self) -> ApiResult {
        // Proposals kept side by side for one skill are joined first.
        let store = proposals_store(&self.cfg);
        let list = store.tidy().and_then(|_| store.list()).map_err(internal)?;
        Ok(json!({
            "proposals": list.iter().map(|p| json!({
                "id": p.id,
                "kind": match p.kind { oscar_learn::Kind::Create => "create", oscar_learn::Kind::Patch { .. } => "patch", oscar_learn::Kind::Notes { .. } => "notes" },
                // Notes an update overtook: accepting drops what it covers.
                "trims": matches!(p.kind, oscar_learn::Kind::Notes { replaces: Some(_), .. }),
                "name": p.name,
                "description": mask_text(&p.description),
                "scores": scores_text(&p.scores),
            })).collect::<Vec<_>>()
        }))
    }

    fn proposal(&self, id: &str) -> ApiResult {
        let p = proposals_store(&self.cfg)
            .load(id)
            .map_err(ApiError::not_found)?;
        Ok(json!({
            "id": p.id,
            "kind": match p.kind { oscar_learn::Kind::Create => "create", oscar_learn::Kind::Patch { .. } => "patch", oscar_learn::Kind::Notes { .. } => "notes" },
            "trims": matches!(p.kind, oscar_learn::Kind::Notes { replaces: Some(_), .. }),
            "name": p.name,
            "description": mask_text(&p.description),
            "scores": scores_text(&p.scores),
            "rationale": mask_text(&p.rationale),
            "diff": mask_text(&p.diff),
            // All a new skill would write, so it is never accepted unseen.
            "body": mask_text(&p.body),
            "files": p.files.iter().map(|f| json!({
                "path": f.path,
                "content": mask_text(&f.content),
            })).collect::<Vec<_>>(),
            "overlaps": p.overlaps,
            // Several proposals for one skill joined into this one.
            "lessons": oscar_learn::proposal::lessons_line(&p),
        }))
    }

    fn decide_proposal(&self, id: &str, accept: bool) -> ApiResult {
        let store = proposals_store(&self.cfg);
        if accept {
            // A description only off in form is fitted, as in the chats.
            let fitted = crate::learning::fit_for_accept(&store, id);
            let before = store.load(id).ok();
            let lib = library(&self.cfg);
            let path = store.accept(id, &lib).map_err(bad)?;
            let notes = before.and_then(|p| crate::learning::notes_accepted(&p, "oscar ", &lib));
            let message = match (notes, fitted) {
                (Some(done), _) => format!("accepted: {done}"),
                (None, Some(text)) => format!(
                    "applied {} (description fitted to the skill index: \"{text}\")",
                    path.display()
                ),
                (None, None) => format!("applied {}", path.display()),
            };
            Ok(json!({"ok": true, "message": message}))
        } else {
            // A trim rejected: the notes stay, checked by the user.
            let p = store.load(id).ok();
            store.reject(id).map_err(bad)?;
            let message = match p
                .and_then(|p| oscar_learn::notes_check::kept_after_reject(&p, &library(&self.cfg)))
            {
                Some(kept) => format!("rejected {id}: {kept}"),
                None => format!("rejected {id}"),
            };
            Ok(json!({"ok": true, "message": message}))
        }
    }

    fn memory(&self) -> ApiResult {
        use oscar_tools::memory::Scope;
        let store = oscar_tools::MemoryStore::new(self.cfg.home.clone());
        let memory = store.load(Scope::Memory).map_err(internal)?;
        let user = store.load(Scope::User).map_err(internal)?;
        Ok(json!({
            "memory": scope_json(&memory, Scope::Memory),
            "user": scope_json(&user, Scope::User),
        }))
    }

    fn edit_memory(&self, scope: &str, edit: &Value) -> ApiResult {
        use oscar_tools::memory::Scope;
        let scope = Scope::parse(scope).ok_or_else(|| bad("scope is memory or user"))?;
        let store = oscar_tools::MemoryStore::new(self.cfg.home.clone());
        let text = edit.get("text").and_then(Value::as_str).unwrap_or("");
        let index = edit
            .get("index")
            .and_then(Value::as_u64)
            .map(|i| i as usize);
        match (edit.get("action").and_then(Value::as_str), index) {
            (Some("add"), _) => store.add(scope, text).map(|_| ()),
            (Some("replace"), Some(i)) => store.replace(scope, i, text),
            (Some("remove"), Some(i)) => store.remove(scope, i).map(|_| ()),
            _ => {
                return Err(bad(
                    "action is add (text), replace (index, text) or remove (index)",
                ));
            }
        }
        .map_err(bad)?;
        let entries = store.load(scope).map_err(internal)?;
        Ok(scope_json(&entries, scope))
    }

    fn config(&self) -> ApiResult {
        let home = &self.cfg.home;
        let current = config_cmd::current(home).map_err(internal)?;
        let keys: Vec<Value> = config_cmd::known_keys()
            .map(|key| {
                let secret = is_secret_name(key);
                let variable = config_cmd::variable(key);
                let env = variable
                    .and_then(|v| std::env::var(v).ok())
                    .filter(|v| !v.trim().is_empty())
                    .map(|v| if secret { "********".to_string() } else { mask_text(&v) });
                json!({
                    "key": key,
                    "value": current.get(key).map(|v| if secret { "********".to_string() } else { mask_text(v) }),
                    "secret": secret,
                    "variable": variable,
                    "env": env,
                })
            })
            .collect();
        let credentials: Vec<Value> = std::fs::read_to_string(Credentials::path(home))
            .map(|text| {
                crate::ops::env_pairs(&text)
                    .into_iter()
                    .map(|(name, value)| json!({"name": name, "set": !value.trim().is_empty()}))
                    .collect()
            })
            .unwrap_or_default();
        let mut others: Vec<String> = std::fs::read_dir(home)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|e| e.file_name().to_str().map(str::to_string))
                    .filter(|n| n.ends_with(".env") && n != crate::config::CREDENTIALS_FILE)
                    .collect()
            })
            .unwrap_or_default();
        others.sort();
        Ok(json!({
            "file": crate::config::FileConfig::path(home).display().to_string(),
            "keys": keys,
            "credentials": credentials,
            "credentials_file": Credentials::path(home).display().to_string(),
            "other_env_files": others,
            "note": "approve, sandbox, provider and model take effect when Oscar (and this dashboard) starts again",
        }))
    }

    fn set_config(&self, key: &str, value: &str) -> ApiResult {
        let message = config_cmd::set_key(&self.cfg.home, key, value).map_err(bad)?;
        Ok(json!({"ok": true, "message": message}))
    }

    fn unset_config(&self, key: &str) -> ApiResult {
        let message = config_cmd::unset_key(&self.cfg.home, key).map_err(bad)?;
        Ok(json!({"ok": true, "message": message}))
    }

    fn set_secret(&self, name: &str, value: &str) -> ApiResult {
        let name = name.trim();
        let well_formed = (2..=64).contains(&name.len())
            && name.starts_with(|c: char| c.is_ascii_uppercase())
            && name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
        if !well_formed {
            return Err(bad("a secret's name is like OPENAI_API_KEY (A-Z, 0-9, _)"));
        }
        if config_cmd::canonical(name).is_some() || !is_secret_name(name) {
            return Err(bad(format!(
                "{name} is not a secret's name (a key, token, secret or password); settings go \
                 in the settings table"
            )));
        }
        let value = value.trim();
        if value.is_empty() || value.chars().count() > 8192 || value.chars().any(char::is_control) {
            return Err(bad("the value is one line of text"));
        }
        let mut credentials = Credentials::load(&self.cfg.home).map_err(internal)?;
        credentials.set(name, value);
        credentials.save().map_err(internal)?;
        oscar_core::register_secret(value);
        Ok(json!({
            "ok": true,
            "message": format!("{name} saved to credentials.env (mode 600); it is never shown here"),
        }))
    }

    fn logs(&self, source: &str, lines: usize) -> ApiResult {
        let lines = crate::logs_cmd::tail(&self.cfg.home, source, lines).map_err(bad)?;
        Ok(json!({"source": source, "lines": lines}))
    }

    async fn chat(&self, turn: ChatTurn, asker: Asker) -> std::result::Result<ChatReply, String> {
        let cfg = &self.cfg;
        let (provider, model) = self.provider.clone()?;
        let session = match turn.session {
            Some(id) => {
                let exists = self
                    .store
                    .lock()
                    .map_err(|_| "the session store is unavailable".to_string())?
                    .session_exists(&id)
                    .map_err(|e| e.to_string())?;
                if !exists {
                    return Err(format!("no session {id}"));
                }
                id
            }
            None => {
                let id = new_session_id();
                ensure_session(&self.store, &id, &model, cfg).map_err(|e| e.to_string())?;
                id
            }
        };
        asker.send(ChatEvent::Session {
            id: session.clone(),
        });
        let mut text = turn.text;
        if text.starts_with('/') {
            // A plugin's exec command: its declared program, through the
            // gate with this page's approvals.
            if let Some(exec) = crate::plugins::exec_for(&cfg.home, &text) {
                let approver = self.page_approver(&session, &asker);
                let output =
                    crate::plugins::run_exec(&cfg.workspace, approver.as_ref(), exec).await;
                asker.send(ChatEvent::Notice {
                    text: mask_text(&output),
                });
                return Ok(ChatReply {
                    session,
                    text: String::new(),
                    usage: json!({}),
                });
            }
            match crate::plugins::expand_command(&cfg.home, &text) {
                Some(message) => text = message,
                None => {
                    let output = slash_command(&text, cfg, &self.store, &session)
                        .map_err(|e| e.to_string())?
                        .ok_or("unknown command; /help lists them")?;
                    asker.send(ChatEvent::Notice {
                        text: mask_text(&output),
                    });
                    return Ok(ChatReply {
                        session,
                        text: String::new(),
                        usage: json!({}),
                    });
                }
            }
        }
        // The rules and (in smart mode) the reviewer first, as on every
        // surface; the page records its own answers (dashboard_approved).
        let approver = self.page_approver(&session, &asker);
        let ask = Ask {
            clarifier: Arc::new(DashClarifier {
                asker: asker.clone(),
            }),
            secrets: Arc::new(oscar_core::NoSecretPrompt),
            // The owner chatting interactively, like the full-screen chat:
            // the same tool set (`tools_tui`).
            surface: crate::toolsets::Surface::Tui,
            browser: None,
        };
        let mut agent = chat_agent(
            cfg,
            approver,
            provider.clone(),
            &model,
            &self.store,
            &session,
            ask,
        );
        let (history, note) =
            load_history_noted(&self.store, &session).map_err(|e| e.to_string())?;
        if let Some(note) = note {
            asker.send(ChatEvent::Notice { text: note });
        }
        if let Some(history) = history {
            agent.set_history(history);
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<AgentEvent>();
        let forward = tokio::spawn({
            let asker = asker.clone();
            async move {
                while let Some(event) = rx.recv().await {
                    if let Some(event) = page_event(event) {
                        asker.send(event);
                    }
                }
            }
        });
        let outcome = agent.run(&text, Some(tx)).await;
        let _ = forward.await;
        let out = outcome.map_err(|e| mask_text(&e.to_string()))?;
        let cost = record_turn(&self.store, &session, &model, out.usage);
        // The first exchange gets a title, in the background.
        crate::titles::after_turn(cfg, provider.clone(), &model, &self.store, &session, None);
        reviewer(cfg, provider, &model).after_turn(
            &session,
            out.messages,
            crate::toolsets::offers(
                cfg,
                crate::toolsets::Surface::Tui,
                crate::learning::SKILL_TOOL,
            ),
            None,
        );
        Ok(ChatReply {
            session,
            text: mask_text(&out.text),
            usage: json!({
                "prompt_tokens": out.usage.prompt_tokens,
                "completion_tokens": out.usage.completion_tokens,
                "cost_usd": cost,
            }),
        })
    }
}

/// A proposal's scores in words (`reusability 4 · generality 4 · …`);
/// empty for one made by hand, which carries none.
fn scores_text(s: &oscar_learn::Scores) -> String {
    if *s == oscar_learn::Scores::default() {
        return String::new();
    }
    format!(
        "reusability {} · generality {} · verifiability {} · novelty {} (of 5)",
        s.reusability, s.generality, s.verifiability, s.novelty
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(dangerous: bool) -> oscar_core::ApprovalPrompt {
        oscar_core::ApprovalPrompt {
            tool: "bash".into(),
            phrase: "shell command requires approval".into(),
            detail: "mkdir build".into(),
            depth: 0,
            dangerous,
            workspace: None,
        }
    }

    fn approver(
        mode: ApproveMode,
        audit: &Path,
    ) -> (
        DashApprover,
        Arc<oscar_dashboard::Pending>,
        tokio::sync::mpsc::UnboundedReceiver<ChatEvent>,
    ) {
        let (asker, rx, pending) = Asker::detached();
        (
            DashApprover {
                asker,
                allows: Arc::default(),
                mode,
                audit: audit.to_path_buf(),
                session: "dash-1".into(),
            },
            pending,
            rx,
        )
    }

    #[tokio::test]
    async fn page_approvals_follow_the_mode_and_are_audited() {
        let dir = oscar_testkit::TempPath::new("dash-approver", "dir");
        let audit = dir.join("approvals.jsonl");

        // never: refused without asking.
        let (a, pending, _rx) = approver(ApproveMode::Never, &audit);
        assert!(matches!(a.ask(&prompt(false)).await, Decision::Deny(_)));
        assert!(pending.is_empty());

        // auto: not dangerous runs with an audit line; dangerous asks.
        let (a, pending, mut rx) = approver(ApproveMode::Auto, &audit);
        assert_eq!(a.ask(&prompt(false)).await, Decision::Allow);
        assert!(
            std::fs::read_to_string(&audit)
                .unwrap()
                .contains("auto_approved")
        );
        let asking = tokio::spawn(async move { a.ask(&prompt(true)).await });
        let id = loop {
            match rx.recv().await.unwrap() {
                ChatEvent::Approval { id, request } => {
                    assert!(request.dangerous);
                    break id;
                }
                _ => continue,
            }
        };
        pending
            .answer(&id, oscar_dashboard::Answer::Approval(ApprovalChoice::Deny))
            .unwrap();
        assert!(matches!(asking.await.unwrap(), Decision::Deny(_)));
        let log = std::fs::read_to_string(&audit).unwrap();
        assert!(log.contains("dashboard_denied"), "{log}");

        // yolo: to the page's own approver it is auto (the guard in front
        // decides the dangerous calls it covers), and the notice names it.
        let (a, pending, mut rx) = approver(ApproveMode::Yolo, &audit);
        assert_eq!(a.ask(&prompt(false)).await, Decision::Allow);
        assert!(pending.is_empty());
        match rx.recv().await.unwrap() {
            ChatEvent::Notice { text } => assert!(text.starts_with("[approve:yolo] "), "{text}"),
            _ => panic!("no notice"),
        }
        let asking = tokio::spawn(async move { a.ask(&prompt(true)).await });
        let id = loop {
            if let ChatEvent::Approval { id, .. } = rx.recv().await.unwrap() {
                break id;
            }
        };
        pending
            .answer(&id, oscar_dashboard::Answer::Approval(ApprovalChoice::Deny))
            .unwrap();
        assert!(matches!(asking.await.unwrap(), Decision::Deny(_)));

        // ask: "allow for this session" is remembered and audited.
        let (a, pending, mut rx) = approver(ApproveMode::Ask, &audit);
        let a = Arc::new(a);
        let asking = tokio::spawn({
            let a = a.clone();
            async move { a.ask(&prompt(false)).await }
        });
        let id = loop {
            if let ChatEvent::Approval { id, .. } = rx.recv().await.unwrap() {
                break id;
            }
        };
        pending
            .answer(
                &id,
                oscar_dashboard::Answer::Approval(ApprovalChoice::Session),
            )
            .unwrap();
        assert_eq!(asking.await.unwrap(), Decision::Allow);
        assert_eq!(a.ask(&prompt(false)).await, Decision::Allow, "covered now");
        let log = std::fs::read_to_string(&audit).unwrap();
        assert!(
            log.contains("dashboard_approved") && log.contains("\"scope\""),
            "{log}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn listen_addresses_and_summaries() {
        assert_eq!(
            parse_listen("localhost:9000").unwrap(),
            "127.0.0.1:9000".parse().unwrap()
        );
        assert!(parse_listen("example.com:80").is_err());
        assert_eq!(call_summary(&json!({"command": "ls -la"})), "ls -la");
        assert!(
            !call_summary(&json!({"command": "curl -H 'Authorization: Bearer abcdefgh12345678'"}))
                .contains("abcdefgh12345678")
        );
    }

    #[test]
    fn a_call_that_did_not_run_is_refused_only_when_it_was_refused() {
        let line = |code: &str| {
            page_event(AgentEvent::ToolRejected {
                name: "bash".into(),
                code: code.into(),
            })
        };
        assert_eq!(
            line("denied"),
            Some(ChatEvent::Tool {
                name: "bash".into(),
                summary: String::new(),
                state: ToolState::Refused,
            })
        );
        assert_eq!(
            line("invalid_args"),
            Some(ChatEvent::Tool {
                name: "bash".into(),
                summary: "invalid arguments".into(),
                state: ToolState::Failed,
            })
        );
    }
}
