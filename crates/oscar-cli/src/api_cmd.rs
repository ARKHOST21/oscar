//! `oscar api serve`: the OpenAI-compatible HTTP API (crate `oscar-api`)
//! backed by Oscar's agent, its tools, sessions and approvals.
//!
//! On the OpenAI endpoints nobody is there to approve, so the unattended
//! policy decides alone: `auto` runs what is not dangerous and writes the
//! audit line; `ask` and `never` refuse anything that needs approval;
//! dangerous commands are always refused. A run (`/v1/runs`) on a server
//! with a key asks its caller instead, in the approve mode a person would
//! have: the key proves the caller is the owner, so the answer counts as a
//! person's (dangerous commands included), and it goes through the same
//! gate (rules, reviewer, audit). Without a key runs use the unattended
//! policy too. The workspace, sandbox, jail and redaction are the CLI's.

use crate::connectors::Lookup;
use crate::{
    ApproveMode, Cfg, attach_memory, audit_auto, ensure_session, hooks, load_history_noted, media,
    own_browser, provider_label, record_turn, toolbox, vault_cmd,
};
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use clap::Subcommand;
use oscar_core::{Agent, AgentEvent, Approver, Decision, Provider, ToolContext};
use oscar_state::{SessionWriter, Store};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

/// The variable (environment or credentials.env) holding the bearer key.
pub const KEY_VAR: &str = "OSCAR_API_SERVER_KEY";

#[derive(Subcommand)]
pub enum ApiCmd {
    /// Serve the OpenAI-compatible API (chat completions, responses,
    /// models). Whoever holds the key can make Oscar run tools here.
    Serve {
        /// Address to listen on. Anything but loopback needs
        /// OSCAR_API_SERVER_KEY and --public.
        #[arg(long, default_value = oscar_api::DEFAULT_LISTEN)]
        listen: String,
        /// Confirm listening on an address other machines can reach.
        #[arg(long)]
        public: bool,
        /// Serve on loopback without a key. Without it, a first start with
        /// no OSCAR_API_SERVER_KEY makes one (kept in credentials.env).
        /// Risky: any program on this machine can then make Oscar run
        /// tools.
        #[arg(long, conflicts_with = "public")]
        no_key: bool,
        /// Turns that may run at once; more get HTTP 429.
        #[arg(long, default_value_t = 4)]
        max_concurrent: usize,
        /// Seconds a run's approval or question waits for an answer over
        /// the API (then the approval is refused, the question left to the
        /// model).
        #[arg(long, default_value_t = 600, value_name = "SECS")]
        answer_timeout: u64,
    },
}

pub async fn run(cfg: &Cfg, cmd: ApiCmd) -> Result<()> {
    match cmd {
        ApiCmd::Serve {
            listen,
            public,
            no_key,
            max_concurrent,
            answer_timeout,
        } => {
            let access = Access { public, no_key };
            serve(cfg, &listen, access, max_concurrent, answer_timeout).await
        }
    }
}

/// `host:port`, with `localhost` meaning 127.0.0.1.
fn parse_listen(raw: &str) -> Result<SocketAddr> {
    let raw = raw.trim();
    let raw = raw
        .strip_prefix("localhost:")
        .map(|port| format!("127.0.0.1:{port}"))
        .unwrap_or_else(|| raw.to_string());
    raw.parse()
        .map_err(|_| anyhow!("--listen must be an address like 127.0.0.1:8642 (got `{raw}`)"))
}

/// `--public` and `--no-key`.
#[derive(Debug, Clone, Copy, Default)]
struct Access {
    public: bool,
    no_key: bool,
}

/// The server's key: the configured one; with none, on loopback, a new one
/// saved to credentials.env (mode 0600) and shown once — unless `--no-key`.
fn server_key(cfg: &Cfg, addr: &SocketAddr, no_key: bool) -> Result<Option<String>> {
    use std::io::IsTerminal;
    let configured = Lookup::load(&cfg.home).get(KEY_VAR);
    if no_key {
        if configured.is_some() {
            anyhow::bail!(
                "--no-key, but {KEY_VAR} is set (environment or credentials.env): remove it \
                 (`oscar config unset {KEY_VAR}`) to serve without a key"
            );
        }
        return Ok(None);
    }
    if configured.is_some() || !addr.ip().is_loopback() {
        return Ok(configured);
    }
    let key = format!("osk-{}", oscar_dashboard::new_token());
    crate::config_cmd::set_credential(&cfg.home, KEY_VAR, &key)?;
    let path = crate::config::Credentials::path(&cfg.home);
    if std::io::stderr().is_terminal() {
        eprintln!(
            "Made a key for the API (shown this once): {key}\nClients send it as their API key \
             (Authorization: Bearer <key>). It is kept as {KEY_VAR} in {}; `oscar api serve \
             --no-key` serves without one (any program on this machine could then use it).",
            path.display()
        );
    } else {
        eprintln!(
            "Made a key for the API: {KEY_VAR} in {} (mode 600; not printed here, where it \
             could end up in a log). Clients send it as their API key (Authorization: Bearer \
             <key>).",
            path.display()
        );
    }
    Ok(Some(key))
}

/// Claude Code runs on one person's own subscription; the API server can
/// serve other programs and people.
const CLAUDE_CODE_REFUSED: &str = "claude-code is for your own chats: Claude Code runs on your own \
     Claude subscription, and the API server can serve other programs and people. Serve another \
     model here (oscar api serve --provider … --model …).";

async fn serve(
    cfg: &Cfg,
    listen: &str,
    access: Access,
    max_concurrent: usize,
    answer_timeout: u64,
) -> Result<()> {
    let public = access.public;
    if !(1..=64).contains(&max_concurrent) {
        anyhow::bail!("--max-concurrent must be 1 to 64");
    }
    if !(1..=86_400).contains(&answer_timeout) {
        anyhow::bail!("--answer-timeout must be 1 to 86400 seconds");
    }
    let addr = parse_listen(listen)?;
    let configured = Lookup::load(&cfg.home).get(KEY_VAR);
    if let Some(key) = &configured {
        oscar_core::register_secret(key);
    }
    // The address is checked before a key is made for it.
    oscar_api::check_listen(&addr, configured.as_deref(), public).map_err(|e| anyhow!(e))?;
    let key = server_key(cfg, &addr, access.no_key)?;
    if let Some(key) = &key {
        oscar_core::register_secret(key);
    }
    // Nothing here runs on Claude Code: not the served model, not a model
    // a client names, and no fallback, side task (summaries, titles, the
    // judge, vision) or helper either.
    crate::config::refuse_claude_code(CLAUDE_CODE_REFUSED);
    let (provider, model) = cfg.provider()?;
    if provider.name() == oscar_providers::claude_code::ID {
        anyhow::bail!("{CLAUDE_CODE_REFUSED}");
    }
    let store = Arc::new(Mutex::new(Store::open(&cfg.db)?));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| anyhow!("cannot listen on {addr}: {e}"))?;
    let bound = listener.local_addr()?;
    eprintln!(
        "Oscar API on http://{bound}/v1 — model {model}, approve {}, sandbox {}, {}",
        format!("{:?}", cfg.approve).to_lowercase(),
        format!("{:?}", cfg.sandbox).to_lowercase(),
        if key.is_some() {
            "bearer key required"
        } else {
            "no key (--no-key; loopback only: any local program can use it)"
        }
    );
    eprintln!(
        "A key holder can make Oscar run tools on this machine as you. X-Oscar-Session \
         continues a session. {}",
        if key.is_some() {
            "Runs (/v1/runs) ask the key holder for approvals."
        } else {
            "Without a key, runs (/v1/runs) use unattended_approve like every request."
        }
    );
    let backend = Arc::new(OscarBackend {
        cfg: cfg.clone(),
        provider,
        model,
        store,
        allows: Mutex::default(),
    });
    oscar_api::serve(
        listener,
        backend,
        oscar_api::Options {
            key,
            max_concurrent,
            answer_timeout: std::time::Duration::from_secs(answer_timeout),
            ..oscar_api::Options::default()
        },
        std::future::pending(),
    )
    .await?;
    Ok(())
}

/// One `oscar doctor` line.
pub fn report(lookup: &Lookup) -> (String, String) {
    (
        "api".into(),
        match lookup.get(KEY_VAR) {
            Some(_) => format!(
                "{KEY_VAR} set: `oscar api serve` requires it (a key holder can run tools here)"
            ),
            None => format!(
                "{KEY_VAR} not set: `oscar api serve` makes one on its first start (loopback; \
                 --no-key serves without one)"
            ),
        },
    )
}

/// Approvals with nobody to ask: the approve mode decides. Under `yolo`
/// the guard in front has let run the dangerous calls that mode covers:
/// one that comes here is a person's in every mode, and the rest is as
/// under `auto`.
struct ApiApprover {
    mode: ApproveMode,
    audit: std::path::PathBuf,
    session: String,
}

#[async_trait]
impl Approver for ApiApprover {
    async fn ask(&self, prompt: &oscar_core::ApprovalPrompt) -> Decision {
        if prompt.dangerous {
            return Decision::Deny(
                "dangerous command: it always needs a human, and the API server has no one to \
                 ask"
                .into(),
            );
        }
        match self.mode {
            ApproveMode::Auto | ApproveMode::Yolo => {
                match audit_auto(&self.audit, &self.session, prompt) {
                    Ok(()) => Decision::Allow,
                    Err(e) => Decision::Deny(format!("audit log unavailable: {e}")),
                }
            }
            ApproveMode::Ask => Decision::Deny(
                "this needs approval and the API server has no one to ask (approve = ask); \
                 approve = \"auto\" would run it with an audit line"
                    .into(),
            ),
            // The reviewer left it to a person, and there is none here.
            ApproveMode::Smart => Decision::Deny(
                "the approval reviewer left this to a person, and the API server has no one to \
                 ask; find a way that needs no approval"
                    .into(),
            ),
            ApproveMode::Never => Decision::Deny(
                "this needs approval and the API server has no one to ask (unattended_approve = \
                 never); unattended_approve = \"auto\" or \"smart\" lets it decide without a \
                 person"
                    .into(),
            ),
        }
    }
}

/// Approvals in a run whose caller can answer them (a keyed server): the
/// approve mode first, then the API caller, like an editor's person.
/// Dangerous commands always go to the caller: on a keyed server the
/// caller proved to be the owner, so the answer is a person's. (Under
/// `yolo` the guard in front lets them run; what comes here then is a
/// person's in every mode.)
struct RunApprover {
    mode: ApproveMode,
    audit: std::path::PathBuf,
    session: String,
    link: oscar_api::RunLink,
    allows: Arc<oscar_approval::SessionAllows>,
}

#[async_trait]
impl Approver for RunApprover {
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
            ApproveMode::Never => return Decision::Deny("approval mode is 'never'".into()),
            ApproveMode::Auto | ApproveMode::Yolo if !prompt.dangerous => {
                return match audit_auto(&self.audit, &self.session, prompt) {
                    Ok(()) => Decision::Allow,
                    Err(e) => Decision::Deny(format!("audit log unavailable: {e}")),
                };
            }
            _ => {}
        }
        let session = self.allows.offer(prompt);
        match self.link.approval(prompt, session.as_ref()).await {
            Some(oscar_api::ApprovalAnswer::Allow) => Decision::Allow,
            Some(oscar_api::ApprovalAnswer::AllowSession) => {
                self.allows.remember(prompt);
                Decision::Allow
            }
            Some(oscar_api::ApprovalAnswer::Deny(why)) => Decision::Deny(why),
            None => Decision::Deny("this needs approval and nobody can be asked".into()),
        }
    }
}

struct OscarBackend {
    cfg: Cfg,
    provider: Arc<dyn Provider>,
    model: String,
    store: Arc<Mutex<Store>>,
    /// "Allow for this session" grants given over the API, per session.
    allows: Mutex<std::collections::HashMap<String, Arc<oscar_approval::SessionAllows>>>,
}

impl OscarBackend {
    fn allows(&self, session: &str) -> Arc<oscar_approval::SessionAllows> {
        self.allows
            .lock()
            .map(|mut m| m.entry(session.to_string()).or_default().clone())
            .unwrap_or_default()
    }

    /// The provider and model for a turn, and the settings they come from:
    /// the served ones, or those of the model the client named.
    fn provider_for(
        &self,
        asked: Option<&str>,
    ) -> std::result::Result<(Arc<dyn Provider>, String, crate::config::Settings), String> {
        match asked {
            None => Ok((
                self.provider.clone(),
                self.model.clone(),
                self.cfg.settings.clone(),
            )),
            Some(spec) => {
                let settings = crate::model_switch::room_settings(&self.cfg, spec)?;
                let (provider, model) = settings.build()?;
                if provider.name() == oscar_providers::claude_code::ID {
                    return Err(CLAUDE_CODE_REFUSED.to_string());
                }
                Ok((Arc::from(provider), model, settings))
            }
        }
    }

    fn summary(info: oscar_state::SessionInfo) -> oscar_api::SessionSummary {
        oscar_api::SessionSummary {
            origin: info.origin().to_string(),
            id: info.id,
            title: info.title,
            created_at: info.created_at,
            updated_at: info.updated_at,
            model: info.model,
            messages: info.messages,
            archived: info.archived_at.is_some(),
            pinned: info.pinned,
            first_prompt: info.first_prompt,
        }
    }

    /// One turn; `link` when it belongs to a run (approvals and questions
    /// may then be asked of the API caller).
    async fn run(
        &self,
        turn: oscar_api::Turn,
        events: Option<tokio::sync::mpsc::UnboundedSender<AgentEvent>>,
        link: Option<oscar_api::RunLink>,
    ) -> std::result::Result<oscar_api::Reply, String> {
        let session = turn.session.clone();
        let (provider, model, settings) = self.provider_for(turn.model.as_deref())?;
        // The whole turn is built from the settings of the model it runs on
        // (a client may name one of another provider): its limits, what it
        // can see, its helpers, the provider it is told it runs on. Side
        // tasks' and helpers' models named without a provider stay on the
        // served model's.
        let turn_cfg = self.cfg.on_model(settings);
        let cfg = &turn_cfg;
        if !turn.resume {
            ensure_session(&self.store, &session, &model, cfg).map_err(|e| e.to_string())?;
            // The client's earlier messages, stored, so continuing the
            // session later picks them up.
            {
                let store = self
                    .store
                    .lock()
                    .map_err(|_| "session store poisoned".to_string())?;
                for message in &turn.history {
                    store.append(&session, message).map_err(|e| e.to_string())?;
                }
            }
            // The agent sees history and would not call this a start.
            if !turn.history.is_empty() {
                hooks::session_start(cfg, &session).await;
            }
        }

        let audit = cfg.home.join("audit").join("approvals.jsonl");
        let approver: Arc<dyn Approver> = match &link {
            // A run on a keyed server: the caller answers, in the approve
            // mode a person would have.
            Some(link) if link.approvals_answerable() => {
                let allows = self.allows(&session);
                crate::approvals::Guard::new(
                    cfg,
                    Arc::new(RunApprover {
                        mode: cfg.approve,
                        audit,
                        session: session.clone(),
                        link: link.clone(),
                        allows: allows.clone(),
                    }),
                    cfg.approve,
                    &session,
                )
                .with_allows(allows)
                .arc()
            }
            // Nobody to ask: the unattended policy decides
            // (`unattended_approve`), after the rules and, in smart mode,
            // the reviewer.
            _ => {
                let (mode, _) = crate::approvals::unattended_mode(cfg);
                crate::approvals::Guard::new(
                    cfg,
                    Arc::new(ApiApprover {
                        mode,
                        audit,
                        session: session.clone(),
                    }),
                    mode,
                    &session,
                )
                .with_nobody(true)
                .arc()
            }
        };
        // Nobody to type a secret: `browser_vault` cannot save a login
        // here. `clarify` asks a run's caller; elsewhere it says nobody can
        // be asked.
        let mut extras: Vec<Box<dyn oscar_core::Tool>> = Vec::new();
        if let Some(browser) = own_browser(cfg) {
            extras.extend(vault_cmd::tool(
                &cfg.home,
                browser.clone(),
                Arc::new(oscar_core::NoSecretPrompt),
            ));
            extras.push(Box::new(browser));
        }
        let clarifier: Arc<dyn oscar_core::Clarifier> = match &link {
            Some(link) => Arc::new(link.clone()),
            None => Arc::new(oscar_core::NoOne),
        };
        extras.push(Box::new(oscar_core::ClarifyTool::new(clarifier)));
        let (tools, _jail) = toolbox(
            cfg,
            provider.clone(),
            approver.clone(),
            extras,
            Some((&self.store, &session)),
            crate::toolsets::Surface::Api,
        );
        let mut system =
            crate::system_prompt_in(cfg, &crate::skill_view(crate::toolsets::Surface::Api, None));
        if let Some(instructions) = turn.instructions.as_deref().map(str::trim)
            && !instructions.is_empty()
        {
            system.push_str("\n\n## Instructions from the API client\n");
            system.push_str(instructions);
        }
        let agent = Agent::new(
            provider.clone(),
            tools,
            approver,
            model.clone(),
            system,
            ToolContext::new(cfg.workspace.clone())
                .with_reach(cfg.reach())
                .with_vision(media::vision(cfg, &model)),
        )
        .with_recorder(Box::new(SessionWriter::new(
            self.store.clone(),
            session.clone(),
        )))
        .with_conversation(session.clone())
        .with_provider_label(provider_label(cfg));
        // Nobody watches: the finite default budget, the strict repeat
        // guard; recovery and the watchdog as configured. The output cap,
        // reasoning and compression as a chat on this model has them.
        let agent = crate::tuning::guard(agent, cfg, &model, crate::tuning::Pace::Unattended);
        let mut agent = attach_memory(agent, cfg);
        let (history, note) =
            load_history_noted(&self.store, &session).map_err(|e| e.to_string())?;
        if let Some(note) = note {
            tracing::info!("{note}");
        }
        if let Some(history) = history {
            agent.set_history(history);
        }
        let outcome = agent
            .run_with(&turn.input, turn.images, events)
            .await
            .map_err(|e| e.to_string())?;
        record_turn(&self.store, &session, &model, outcome.usage);
        Ok(oscar_api::Reply {
            text: outcome.text,
            usage: outcome.usage,
            attachments: outcome.attachments,
        })
    }

    fn with_store<T>(
        &self,
        f: impl FnOnce(&Store) -> std::result::Result<T, oscar_state::StateError>,
    ) -> std::result::Result<T, String> {
        let store = self
            .store
            .lock()
            .map_err(|_| "session store poisoned".to_string())?;
        f(&store).map_err(|e| e.to_string())
    }
}

#[async_trait]
impl oscar_api::Backend for OscarBackend {
    fn model(&self) -> String {
        self.model.clone()
    }

    fn session_exists(&self, session: &str) -> bool {
        self.store
            .lock()
            .ok()
            .and_then(|s| s.session_exists(session).ok())
            .unwrap_or(false)
    }

    async fn turn(
        &self,
        turn: oscar_api::Turn,
        events: Option<tokio::sync::mpsc::UnboundedSender<AgentEvent>>,
    ) -> std::result::Result<oscar_api::Reply, String> {
        self.run(turn, events, None).await
    }

    async fn run_turn(
        &self,
        turn: oscar_api::Turn,
        events: tokio::sync::mpsc::UnboundedSender<AgentEvent>,
        link: oscar_api::RunLink,
    ) -> std::result::Result<oscar_api::Reply, String> {
        self.run(turn, Some(events), Some(link)).await
    }

    /// A model of the configured provider, `provider:model`, a custom
    /// provider's `<name>:<model>` or an alias, when it builds (like
    /// `/model`). Its key comes from the configuration, never the request.
    fn resolve_model(&self, asked: &str) -> Option<std::result::Result<String, String>> {
        Some(self.provider_for(Some(asked)).map(|(_, model, _)| model))
    }

    fn models(&self) -> Vec<String> {
        crate::config::FileConfig::load(&self.cfg.home)
            .ok()
            .flatten()
            .map(|f| f.model_aliases.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn remember_response(&self, id: &str, session: &str) {
        if let Err(e) = self.with_store(|s| s.remember_api_response(id, session)) {
            tracing::warn!("could not keep response id {id}: {e}");
        }
    }

    fn response_session(&self, id: &str) -> Option<String> {
        self.with_store(|s| s.api_response_session(id))
            .ok()
            .flatten()
    }

    fn list_sessions(
        &self,
        query: &oscar_api::SessionsQuery,
    ) -> Option<std::result::Result<Vec<oscar_api::SessionSummary>, String>> {
        Some(self.with_store(|s| {
            let found = s.find_sessions(&oscar_state::SessionQuery {
                archived: if query.archived == Some(true) {
                    None
                } else {
                    Some(false)
                },
                search: query.search.as_deref(),
                origin: query.origin.as_deref(),
                limit: query.limit,
                ..Default::default()
            })?;
            Ok(found.into_iter().map(Self::summary).collect())
        }))
    }

    fn session_summary(
        &self,
        id: &str,
    ) -> Option<std::result::Result<Option<oscar_api::SessionSummary>, String>> {
        Some(self.with_store(|s| Ok(s.session_info(id)?.map(Self::summary))))
    }

    fn session_messages(
        &self,
        id: &str,
    ) -> Option<std::result::Result<Option<Vec<oscar_core::Message>>, String>> {
        Some(self.with_store(|s| {
            if !s.session_exists(id)? {
                return Ok(None);
            }
            Ok(Some(s.messages(id)?))
        }))
    }

    /// Only when nothing refers to the session (pinned, a scheduled job's,
    /// a kanban card's): those are deleted with `oscar sessions delete`.
    fn delete_session(&self, id: &str) -> Option<std::result::Result<bool, String>> {
        let refs = match self.with_store(|s| s.session_references(id)) {
            Ok(refs) => refs,
            Err(e) => return Some(Err(e)),
        };
        if !refs.is_empty() {
            return Some(Err(format!(
                "session {id} is kept: {}; delete it with `oscar sessions delete`",
                refs.join(", ")
            )));
        }
        let deleted = self.with_store(|s| s.delete_session(id));
        if let Ok(mut allows) = self.allows.lock() {
            allows.remove(id);
        }
        Some(deleted)
    }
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

    #[tokio::test]
    async fn approvals_follow_the_mode_and_never_wait() {
        let dir = oscar_testkit::TempPath::new("api-approver", "dir");
        let audit = dir.join("approvals.jsonl");
        let approver = |mode| ApiApprover {
            mode,
            audit: audit.clone(),
            session: "api-1".into(),
        };
        assert_eq!(
            approver(ApproveMode::Auto).ask(&prompt(false)).await,
            Decision::Allow
        );
        let line = std::fs::read_to_string(&audit).unwrap();
        assert!(
            line.contains("auto_approved") && line.contains("api-1"),
            "{line}"
        );
        assert!(matches!(
            approver(ApproveMode::Auto).ask(&prompt(true)).await,
            Decision::Deny(why) if why.contains("dangerous")
        ));
        assert!(matches!(
            approver(ApproveMode::Ask).ask(&prompt(false)).await,
            Decision::Deny(why) if why.contains("no one to ask")
        ));
        assert!(matches!(
            approver(ApproveMode::Never).ask(&prompt(false)).await,
            Decision::Deny(_)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every tier in every mode in front of the approver of a run nobody
    /// can answer: only an unattended policy of yolo lets a dangerous
    /// command run, on record.
    #[tokio::test]
    async fn every_tier_in_every_mode_with_nobody_to_ask() {
        crate::approvals::table::check_unattended("api", &|mode, home| {
            Arc::new(ApiApprover {
                mode,
                audit: home.join("audit").join("approvals.jsonl"),
                session: "api-1".into(),
            })
        })
        .await;
    }

    #[test]
    fn listen_addresses() {
        assert_eq!(
            parse_listen("localhost:9000").unwrap(),
            "127.0.0.1:9000".parse().unwrap()
        );
        assert!(parse_listen("0.0.0.0:8642").is_ok());
        assert!(parse_listen("example.com:80").is_err());
    }
}
