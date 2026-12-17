//! `oscar acp`: Oscar as an Agent Client Protocol agent for editors (Zed and
//! other ACP clients), over stdio (crate `oscar-acp`).
//!
//! Each editor session works in the folder the editor names, after the same
//! workspace checks as the command line; its sandbox, jail, approvals and
//! redaction are the CLI's. Approvals the mode leaves to a human are asked
//! in the editor (`session/request_permission`); an editor that cannot
//! answer gets the call refused. Standard output carries the protocol only:
//! logs go to standard error.
//!
//! The editor's pickers: the mode is the session's approval mode (`ask`,
//! `smart`, `auto`, `never`; the person in the editor chooses it, and
//! dangerous commands still ask in every mode but `never`, which refuses
//! them), the model any model `/model` accepts (from the cached model list,
//! aliases, custom providers and the fallback chain). MCP servers the
//! editor offers join the session as `editor-<name>`, untrusted: their tools
//! that do not say they only read always ask the person, whatever the mode.
//! A server whose settings refer to Oscar's variables (`${…}`) is left out,
//! so an editor cannot read Oscar's keys through one; `acp_mcp = "off"`
//! leaves them all out.

use crate::{
    ApproveMode, Cfg, attach_memory, audit_auto, ensure_session, hooks, load_history_noted, media,
    own_browser, provider_label, record_turn, toolbox, vault_cmd,
};
use anyhow::Result;
use async_trait::async_trait;
use oscar_acp::{
    AgentInfo, Answer, Choice, Choices, Client, Controls, Ended, McpTransport, Session,
};
use oscar_core::{
    Agent, AgentEvent, Approver, Decision, ImagePart, Message, Provider, ToolContext,
};
use oscar_state::{SessionWriter, Store};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Models offered in the editor's picker, at most.
const MODEL_CHOICES: usize = 40;

/// The approval modes as the editor's mode picker shows them.
const MODES: [(&str, &str, &str); 5] = [
    (
        "ask",
        "Ask",
        "Ask before changes and commands (the default)",
    ),
    (
        "smart",
        "Smart",
        "A reviewer model approves routine calls; the rest asks you",
    ),
    (
        "auto",
        "Auto",
        "Run what needs approval with an audit line; dangerous commands still ask",
    ),
    ("never", "Read only", "Refuse anything that needs approval"),
    (
        "yolo",
        "Yolo",
        "Run what needs approval with an audit line, dangerous commands too, without asking",
    ),
];

pub async fn run(cfg: &Cfg) -> Result<()> {
    let store = Arc::new(Mutex::new(Store::open(&cfg.db)?));
    oscar_acp::serve_stdio(Arc::new(OscarAcp {
        cfg: cfg.clone(),
        store,
    }))
    .await?;
    Ok(())
}

struct OscarAcp {
    cfg: Cfg,
    store: Arc<Mutex<Store>>,
}

impl OscarAcp {
    /// The configuration for a session in `cwd`: the workspace checks, then
    /// the provider.
    fn session_cfg(&self, cwd: &Path) -> Result<(Cfg, Arc<dyn Provider>, String), String> {
        let cfg = self.cfg.with_workspace(cwd).map_err(|e| format!("{e:#}"))?;
        let (provider, model) = cfg.provider().map_err(|e| format!("{e:#}"))?;
        Ok((cfg, provider, model))
    }

    async fn session(
        &self,
        cfg: Cfg,
        provider: Arc<dyn Provider>,
        model: String,
        id: &str,
        client: Client,
    ) -> Box<dyn Session> {
        let mcp = {
            let cfg = cfg.clone();
            let servers = client.mcp_servers().to_vec();
            tokio::task::spawn_blocking(move || editor_mcp(&cfg, &servers))
                .await
                .unwrap_or_default()
        };
        let spec = cfg.settings.spec_label().unwrap_or_else(|| model.clone());
        let controls = Arc::new(AcpControls {
            choices: model_choices(&cfg, &spec),
            mode: crate::live::LiveMode::new(cfg.approve),
            model: Mutex::new((provider, model, spec, cfg.settings.clone())),
            cfg: cfg.clone(),
        });
        Box::new(AcpSession {
            cfg,
            controls,
            store: self.store.clone(),
            id: id.to_string(),
            client,
            allows: Arc::default(),
            mcp,
            talked: false,
        })
    }
}

#[async_trait]
impl oscar_acp::Backend for OscarAcp {
    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "oscar".into(),
            title: "Oscar".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        }
    }

    async fn new_session(
        &self,
        id: &str,
        cwd: &Path,
        client: Client,
    ) -> std::result::Result<Box<dyn Session>, String> {
        let (cfg, provider, model) = self.session_cfg(cwd)?;
        ensure_session(&self.store, id, &model, &cfg).map_err(|e| e.to_string())?;
        tracing::info!("acp session {id} in {}", cfg.workspace.display());
        Ok(self.session(cfg, provider, model, id, client).await)
    }

    async fn load_session(
        &self,
        id: &str,
        cwd: &Path,
        client: Client,
    ) -> std::result::Result<(Box<dyn Session>, Vec<Message>), String> {
        let (cfg, provider, model) = self.session_cfg(cwd)?;
        let exists = self
            .store
            .lock()
            .map_err(|_| "session store poisoned".to_string())?
            .session_exists(id)
            .map_err(|e| e.to_string())?;
        if !exists {
            return Err(format!("no session {id}"));
        }
        let (history, _) = load_history_noted(&self.store, id).map_err(|e| e.to_string())?;
        Ok((
            self.session(cfg, provider, model, id, client).await,
            history.unwrap_or_default(),
        ))
    }
}

/// The models the editor's picker offers, the current one first: aliases,
/// the provider's cached model list (never fetched here), custom
/// providers' models and the fallback chain.
fn model_choices(cfg: &Cfg, current: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![(current.to_string(), "current".into())];
    let mut push = |spec: String, note: String| {
        if !spec.is_empty() && !out.iter().any(|(s, _)| *s == spec) && out.len() < MODEL_CHOICES {
            out.push((spec, note));
        }
    };
    let file = crate::config::FileConfig::load(&cfg.home).ok().flatten();
    if let Some(file) = &file {
        for (name, value) in &file.model_aliases {
            push(name.clone(), format!("alias for {value}"));
        }
    }
    let settings = &cfg.settings;
    if let (Some(label), Some(provider)) = (settings.provider_label(), settings.provider_id())
        && settings.custom.is_none()
        && settings.moa.is_none()
    {
        let base = settings.base.as_ref().map(|(b, _)| b.as_str());
        if let Some(catalog) =
            oscar_providers::cached_catalog(provider, base, &cfg.home.join("cache"))
        {
            for entry in catalog.entries.iter().filter(|e| e.usable()) {
                let note = crate::catalogue::model_note(&cfg.home, provider, base, entry);
                push(
                    format!("{label}:{}", entry.id),
                    if note.is_empty() {
                        entry.mode.label().to_string()
                    } else {
                        note
                    },
                );
            }
        }
    }
    if let Some(file) = &file {
        for custom in file.providers.values() {
            for model in &custom.models {
                push(format!("{}:{model}", custom.name), "custom provider".into());
            }
        }
    }
    for fallback in &settings.fallbacks {
        if let Ok(s) = &fallback.resolved
            && let Some(spec) = s.spec_label()
        {
            push(spec, "fallback".into());
        }
    }
    out
}

/// A session's pickers: the approval mode and the model, read at every
/// approval and every prompt.
struct AcpControls {
    cfg: Cfg,
    mode: crate::live::LiveMode,
    /// The provider, the model sent, the model as the picker names it, and
    /// the settings they come from (the model's limits are read from them).
    model: Mutex<(Arc<dyn Provider>, String, String, crate::config::Settings)>,
    choices: Vec<(String, String)>,
}

impl AcpControls {
    fn model(&self) -> (Arc<dyn Provider>, String, crate::config::Settings) {
        let guard = self.model.lock().unwrap_or_else(|e| e.into_inner());
        (guard.0.clone(), guard.1.clone(), guard.3.clone())
    }
}

impl Controls for AcpControls {
    fn modes(&self) -> Option<Choices> {
        Some(Choices {
            current: crate::live::mode_name(self.mode.get()).to_string(),
            available: MODES
                .iter()
                .map(|(id, name, what)| Choice {
                    id: id.to_string(),
                    name: name.to_string(),
                    description: Some(what.to_string()),
                })
                .collect(),
        })
    }

    fn set_mode(&self, id: &str) -> std::result::Result<(), String> {
        let mode = MODES
            .iter()
            .find(|(m, _, _)| *m == id)
            .and_then(|(m, _, _)| crate::live::parse_mode(m))
            .ok_or_else(|| {
                format!(
                    "no mode {}; the modes are {}",
                    crate::visible_inline(id),
                    MODES.map(|(m, _, _)| m).join(", ")
                )
            })?;
        // Not in an Oscar one of Oscar's tools started: whatever feeds
        // it is no person at an editor's mode picker.
        if mode == ApproveMode::Yolo
            && let Some(no) = crate::tool_shell_guard::no_yolo_here()
        {
            return Err(no);
        }
        self.mode.set(mode);
        Ok(())
    }

    fn models(&self) -> Option<Choices> {
        let current = self.model.lock().map(|m| m.2.clone()).unwrap_or_default();
        let mut available: Vec<Choice> = self
            .choices
            .iter()
            .map(|(spec, note)| Choice {
                id: spec.clone(),
                name: spec.clone(),
                description: Some(note.clone()).filter(|n| !n.is_empty()),
            })
            .collect();
        if !available.iter().any(|c| c.id == current) {
            available.insert(
                0,
                Choice {
                    id: current.clone(),
                    name: current.clone(),
                    description: None,
                },
            );
        }
        Some(Choices { current, available })
    }

    /// Any model `/model` accepts (the picker's or another), checked to
    /// build; it holds from the next prompt on.
    fn set_model(&self, id: &str) -> std::result::Result<(), String> {
        let id = id.trim();
        if id.is_empty() || id.len() > 200 || id.chars().any(char::is_control) {
            return Err("not a model name".into());
        }
        let settings = crate::model_switch::room_settings(&self.cfg, id)?;
        let spec = settings.spec_label().unwrap_or_else(|| id.to_string());
        let (provider, model) = settings.build()?;
        if let Ok(mut current) = self.model.lock() {
            *current = (Arc::from(provider), model, spec, settings);
        }
        Ok(())
    }
}

/// An editor's MCP servers as Oscar servers, `editor-<name>`, untrusted,
/// and their tools (discovered within the usual budget). Servers whose
/// settings refer to `${…}` variables are left out: those would read
/// Oscar's own keys.
fn editor_mcp(cfg: &Cfg, servers: &[oscar_acp::McpServer]) -> Option<EditorMcp> {
    if servers.is_empty() || crate::overrides::safe_mode() {
        return None;
    }
    let off = crate::connectors::Lookup::load(&cfg.home)
        .get("OSCAR_ACP_MCP")
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "off" | "no" | "false" | "0"
            )
        });
    if off {
        tracing::info!("acp_mcp is off: the editor's MCP servers are not used");
        return None;
    }
    let mut configs = std::collections::BTreeMap::new();
    for server in servers {
        let name = format!("editor-{}", server.name);
        let mut config = match &server.transport {
            McpTransport::Stdio { command, args, env } => {
                let mut config = oscar_mcp::ServerConfig::stdio(command.clone(), args.clone());
                config.env = env.iter().cloned().collect();
                config.cwd = Some(cfg.workspace.display().to_string());
                config
            }
            McpTransport::Http { url, headers } => {
                let mut config = oscar_mcp::ServerConfig::http(url.clone());
                config.headers = headers.iter().cloned().collect();
                config
            }
        };
        let refers = config.command.contains("${")
            || config.args.iter().any(|a| a.contains("${"))
            || config.env.values().any(|v| v.contains("${"))
            || config.url.as_deref().is_some_and(|u| u.contains("${"))
            || config.headers.values().any(|v| v.contains("${"));
        if refers {
            tracing::warn!(
                "the editor's MCP server {} was left out: its settings refer to ${{…}} variables",
                server.name
            );
            continue;
        }
        // Values the editor passes may be credentials: kept out of what
        // Oscar shows or logs from now on.
        for value in config.env.values().chain(config.headers.values()) {
            oscar_core::register_secret(value);
        }
        config.trust = Some("untrusted".into());
        configs.insert(name, config);
    }
    if configs.is_empty() {
        return None;
    }
    let manager = Arc::new(
        oscar_mcp::McpManager::new(configs)
            .with_home(&cfg.home)
            .with_lookup(crate::mcp_cmd::lookup(&cfg.home))
            .with_files(Arc::new(oscar_tools::ArgFiles)),
    );
    let registration =
        oscar_mcp::register::register(&manager, oscar_mcp::register::DISCOVERY_BUDGET);
    for warning in &registration.warnings {
        tracing::warn!("{warning}");
    }
    tracing::info!(
        "{} tool(s) from the editor's MCP servers (untrusted)",
        registration.tools.len()
    );
    Some(EditorMcp { manager })
}

/// The editor's MCP servers of one session.
#[derive(Clone)]
struct EditorMcp {
    manager: Arc<oscar_mcp::McpManager>,
}

impl EditorMcp {
    /// Their tools for one prompt (from the schema cache the discovery
    /// filled).
    fn tools(&self) -> Vec<Box<dyn oscar_core::Tool>> {
        oscar_mcp::register::register(&self.manager, std::time::Duration::from_secs(1)).tools
    }
}

/// Approvals in an editor session: the session's mode first, then the
/// human in the editor.
struct AcpApprover {
    mode: crate::live::LiveMode,
    audit: std::path::PathBuf,
    session: String,
    client: Client,
    allows: Arc<oscar_approval::SessionAllows>,
}

#[async_trait]
impl Approver for AcpApprover {
    /// [`Approver::ask`], except that a call the tool would refuse
    /// whatever the answer is refused instead of put before the person
    /// (see `crate::approvals::refused_ahead`).
    async fn ask_in(
        &self,
        prompt: &oscar_core::ApprovalPrompt,
        ctx: &oscar_core::ToolContext,
    ) -> Decision {
        if let Some(refused) = crate::approvals::refused_ahead(
            !self.allows.covers(prompt)
                && crate::approvals::before_a_person(self.mode.get(), prompt),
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
        match self.mode.get() {
            ApproveMode::Never => return Decision::Deny("approval mode is 'never'".into()),
            // A human is in the editor, so dangerous commands still go there
            // (in yolo: the ones the guard in front left to a person).
            ApproveMode::Auto | ApproveMode::Yolo if !prompt.dangerous => {
                return match audit_auto(&self.audit, &self.session, prompt) {
                    Ok(()) => Decision::Allow,
                    Err(e) => Decision::Deny(format!("audit log unavailable: {e}")),
                };
            }
            _ => {}
        }
        let session = self.allows.offer(prompt);
        match self.client.ask(prompt, session.as_ref()).await {
            Answer::AllowOnce => Decision::Allow,
            Answer::AllowSession => {
                self.allows.remember(prompt);
                Decision::Allow
            }
            Answer::Deny(why) => Decision::Deny(why),
        }
    }
}

struct AcpSession {
    cfg: Cfg,
    controls: Arc<AcpControls>,
    store: Arc<Mutex<Store>>,
    id: String,
    client: Client,
    /// "Allow for this session" grants.
    allows: Arc<oscar_approval::SessionAllows>,
    /// The editor's MCP servers, if it offered any.
    mcp: Option<EditorMcp>,
    /// A prompt ran: closing ends the session (hooks).
    talked: bool,
}

#[async_trait]
impl Session for AcpSession {
    async fn prompt(
        &mut self,
        input: String,
        images: Vec<ImagePart>,
        events: tokio::sync::mpsc::UnboundedSender<AgentEvent>,
    ) -> Ended {
        self.talked = true;
        let (provider, model, settings) = self.controls.model();
        // The whole prompt is built from the settings of the model the
        // picker is on (it may be one of another provider): its limits,
        // what it can see, its helpers, the provider it is told it runs
        // on. Side tasks' and helpers' models named without a provider
        // stay on the configured main model's.
        let model_cfg = self.cfg.on_model(settings);
        let cfg = &model_cfg;
        let mode = self.controls.mode.clone();
        // The rules and (in smart mode) the reviewer first, then the editor;
        // both read the mode the editor's picker sets.
        let approver: Arc<dyn Approver> = crate::approvals::Guard::new(
            cfg,
            Arc::new(AcpApprover {
                mode: mode.clone(),
                audit: cfg.home.join("audit").join("approvals.jsonl"),
                session: self.id.clone(),
                client: self.client.clone(),
                allows: self.allows.clone(),
            }),
            mode.get(),
            &self.id,
        )
        .with_live(mode)
        .with_allows(self.allows.clone())
        .arc();
        // ACP has no way to ask a question or for a secret: `clarify` says
        // so and `browser_vault` cannot save a login here.
        let mut extras: Vec<Box<dyn oscar_core::Tool>> = Vec::new();
        if let Some(browser) = own_browser(cfg) {
            extras.extend(vault_cmd::tool(
                &cfg.home,
                browser.clone(),
                Arc::new(oscar_core::NoSecretPrompt),
            ));
            extras.push(Box::new(browser));
        }
        extras.push(Box::new(oscar_core::ClarifyTool::new(Arc::new(
            oscar_core::NoOne,
        ))));
        if let Some(mcp) = self.mcp.clone() {
            let tools = tokio::task::spawn_blocking(move || mcp.tools())
                .await
                .unwrap_or_default();
            extras.extend(tools);
        }
        // Built for every prompt from the stored transcript (repaired at
        // load), so a cancelled prompt leaves nothing half-done behind.
        let (tools, _jail) = toolbox(
            cfg,
            provider.clone(),
            approver.clone(),
            extras,
            Some((&self.store, &self.id)),
            crate::toolsets::Surface::Acp,
        );
        let agent = Agent::new(
            provider.clone(),
            tools,
            approver,
            model.clone(),
            crate::system_prompt_in(cfg, &crate::skill_view(crate::toolsets::Surface::Acp, None)),
            ToolContext::new(cfg.workspace.clone())
                .with_reach(cfg.reach())
                .with_vision(media::vision(cfg, &model)),
        )
        .with_recorder(Box::new(SessionWriter::new(
            self.store.clone(),
            self.id.clone(),
        )))
        .with_conversation(self.id.clone())
        .with_provider_label(provider_label(cfg))
        .with_max_turns(crate::tuning::max_turns(cfg, crate::tuning::Pace::Chat));
        // A person in an editor paces this conversation: the output cap,
        // reasoning and compression as a chat on this model has them.
        let agent = crate::tuning::guard(agent, cfg, &model, crate::tuning::Pace::Chat);
        let mut agent = attach_memory(agent, cfg);
        match load_history_noted(&self.store, &self.id) {
            Ok((history, note)) => {
                if let Some(note) = note {
                    tracing::info!("{note}");
                }
                if let Some(history) = history {
                    agent.set_history(history);
                }
            }
            Err(e) => return Ended::Failed(e.to_string()),
        }
        match agent.run_with(&input, images, Some(events)).await {
            Ok(outcome) => {
                record_turn(&self.store, &self.id, &model, outcome.usage);
                // At its budget of model calls the loop ends the turn with a
                // summary, not an error: the editor is told it stopped there.
                if outcome.stopped_at_limit {
                    Ended::TurnLimit
                } else {
                    Ended::Done
                }
            }
            Err(e) => Ended::Failed(e.to_string()),
        }
    }

    async fn close(&mut self) {
        if std::mem::take(&mut self.talked) {
            hooks::session_end(&self.cfg, &self.id).await;
        }
        if let Some(mcp) = self.mcp.take() {
            mcp.manager.close_all().await;
        }
        // Background processes this session started stop with it.
        let id = self.id.clone();
        let _ = tokio::task::spawn_blocking(move || oscar_tools::process::global().kill_owned(&id))
            .await;
    }

    fn controls(&self) -> Option<Arc<dyn Controls>> {
        Some(self.controls.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_picker_is_the_approval_mode() {
        for (id, _, _) in MODES {
            assert!(crate::live::parse_mode(id).is_some(), "{id}");
        }
        assert_eq!(MODES[0].0, "ask");
    }
}
