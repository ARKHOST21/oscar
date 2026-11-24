//! The learning loop after interactive turns (chat, the full-screen chat and
//! the Matrix gateway), on the reference agent's cadence:
//!
//! - **memory review** every 10 user turns: a short helper run that has only
//!   the `memory` tool reads the recent conversation and saves what is worth
//!   keeping to `MEMORY.md` / `USER.md` (or nothing);
//! - **skill review** after 10 tool-calling steps since the last one: the
//!   reviewer may write a skill proposal, which the user accepts or rejects
//!   (`oscar proposals`, `/accept`, `!accept`).
//!
//! Both run in the background after the reply and never delay it.
//! `OSCAR_REVIEW=0` turns both off. Where each session stands is kept in
//! `$OSCAR_HOME/learn/cadence.json`. The cadence (`review_memory_every`,
//! `review_skill_after`), how much of the conversation a review reads
//! (`review_max_tokens`), the model (`review_model`, `provider:model`
//! allowed; default the provider's cheaper model) and what the chat is told
//! (`review_notice`: off, brief, verbose) are settings ([`ReviewSettings`]).
//!
//! `/refine` (`!refine` in chat gateways) runs both now for the current
//! conversation, whatever the cadence, and reports what they did; the
//! cadence then counts from there.
//!
//! `/learn <url|path|text>` (`!learn`, `oscar learn`) turns a source into
//! a skill proposal (see [`learn`]); with `skill_review_apply = direct` the
//! skill is written at once through `skill_manage`.

use oscar_core::{Message, Provider, Role};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// User turns between memory reviews.
pub const MEMORY_EVERY: usize = 10;
/// Tool-calling steps between skill reviews.
pub const SKILLS_EVERY: usize = 10;
/// Tokens of conversation one review reads unless configured otherwise.
pub const REVIEW_TOKENS: usize = 3_000;

/// What a chat is told when a background review changed something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    Off,
    Brief,
    Verbose,
}

/// How the background reviews run (`review_*` in config.toml).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewSettings {
    /// User turns between memory reviews; 0: never.
    pub memory_every: usize,
    /// Tool-calling steps before a skill review; 0: never.
    pub skill_after: usize,
    /// Tokens of conversation one review reads at most.
    pub max_tokens: usize,
    pub notice: Notice,
}

impl Default for ReviewSettings {
    fn default() -> Self {
        Self {
            memory_every: MEMORY_EVERY,
            skill_after: SKILLS_EVERY,
            max_tokens: REVIEW_TOKENS,
            notice: Notice::Brief,
        }
    }
}

impl ReviewSettings {
    pub fn load(home: &Path) -> Self {
        let lookup = crate::connectors::Lookup::load(home);
        Self::from_lookup(&|var| lookup.get(var))
    }

    /// From settings by variable; a value that is not usable keeps the
    /// default.
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Self {
        let d = Self::default();
        let number = |var: &str, default: usize, max: usize| {
            get(var)
                .and_then(|v| v.trim().parse::<usize>().ok())
                .filter(|n| *n <= max)
                .unwrap_or(default)
        };
        Self {
            memory_every: number("OSCAR_REVIEW_MEMORY_EVERY", d.memory_every, 10_000),
            skill_after: number("OSCAR_REVIEW_SKILL_AFTER", d.skill_after, 10_000),
            max_tokens: number("OSCAR_REVIEW_MAX_TOKENS", d.max_tokens, 1_000_000).max(250),
            notice: match get("OSCAR_REVIEW_NOTICE")
                .map(|v| v.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("off" | "none" | "quiet") => Notice::Off,
                Some("verbose" | "full") => Notice::Verbose,
                _ => Notice::Brief,
            },
        }
    }

    /// Characters of transcript a review reads (about four per token).
    pub fn transcript_chars(&self) -> usize {
        self.max_tokens.saturating_mul(4)
    }
}

/// The model reviews run on, and where it came from: `review_model`
/// (`model` or `provider:model`), else `OSCAR_AUX_MODEL`, else the
/// provider's cheaper model, else the chat's own.
pub fn review_route(
    cfg: &crate::Cfg,
    provider: Arc<dyn Provider>,
    model: &str,
) -> (Arc<dyn Provider>, String) {
    if let Some(raw) = crate::connectors::Lookup::load(&cfg.home).get("OSCAR_REVIEW_MODEL") {
        match crate::helpers::build_model(cfg, &raw) {
            Ok((built, model, _label)) => return (built, model),
            Err(e) => {
                static WARNED: std::sync::Once = std::sync::Once::new();
                WARNED.call_once(|| {
                    tracing::warn!(
                        "review_model `{raw}` is not usable ({e}); reviews use the chat model"
                    )
                });
                return (provider, model.to_string());
            }
        }
    }
    // `aux_model` (config.toml or the environment), on any provider.
    match crate::side_models::build(cfg, crate::side_models::Task::Review, true) {
        Some(Ok((built, model, _))) => return (built, model),
        Some(Err(e)) => tracing::debug!("aux_model unusable for reviews: {e}"),
        None => {}
    }
    if let Some(id) = cfg.settings.provider_id() {
        let aux = id.spec().aux_model;
        if !aux.is_empty() {
            return (provider, oscar_providers::normalize_model(id, aux));
        }
    }
    (provider, model.to_string())
}

const MEMORY_REVIEW: &str = "\
You look back over a conversation between the user and Oscar and decide whether anything in it \
belongs in Oscar's long-term memory. There are two stores; each fact goes to exactly one:\n\
- scope \"user\" (USER.md): who the user is: preferences, role, how they like to work and be \
answered, personal details they chose to share.\n\
- scope \"memory\" (MEMORY.md): facts about the environment: hosts, paths, project conventions, \
tool quirks, decisions that will matter again.\n\
Save only what is durable and useful in a future session, short and in your own words. Never \
save secrets, one-off task state, or anything already in memory (it is listed below). If a file \
is full, consolidate: replace related entries with one. If nothing is worth saving, reply \
\"Nothing to save.\" and stop.";

/// Steps counted for the cadence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    pub user_turns: usize,
    pub tool_steps: usize,
}

pub fn counts(messages: &[Message]) -> Counts {
    Counts {
        user_turns: messages.iter().filter(|m| m.role == Role::User).count(),
        tool_steps: messages
            .iter()
            .filter(|m| m.role == Role::Assistant && !m.tool_calls.is_empty())
            .count(),
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Mark {
    memory_at: usize,
    skills_at: usize,
}

fn cadence_path(home: &Path) -> PathBuf {
    home.join("learn").join("cadence.json")
}

/// `{"<session>": [memory_at, skills_at], ...}`
fn load(home: &Path) -> BTreeMap<String, Mark> {
    let Some(value) = std::fs::read_to_string(cadence_path(home))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
    else {
        return BTreeMap::new();
    };
    value
        .as_object()
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| {
                    let n = |i: usize| {
                        v.get(i)
                            .and_then(serde_json::Value::as_u64)
                            .map(|n| n as usize)
                    };
                    Some((
                        k.clone(),
                        Mark {
                            memory_at: n(0)?,
                            skills_at: n(1)?,
                        },
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn save(home: &Path, marks: &BTreeMap<String, Mark>) {
    let path = cadence_path(home);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("tmp");
    let value: serde_json::Map<String, serde_json::Value> = marks
        .iter()
        .map(|(k, m)| (k.clone(), serde_json::json!([m.memory_at, m.skills_at])))
        .collect();
    if let Ok(text) = serde_json::to_string(&value)
        && std::fs::write(&tmp, text).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Which reviews are due for `session` at `now`; marks them as started.
/// A session seen for the first time with a long history (resumed, or from
/// before this cadence existed) starts counting from where it is.
#[cfg(test)]
pub fn take_due(home: &Path, session: &str, now: Counts) -> (bool, bool) {
    take_due_every(home, session, now, MEMORY_EVERY, SKILLS_EVERY)
}

/// [`take_due`] with the cadence configured: a memory review every
/// `memory_every` user turns, a skill review after `skill_after` tool
/// steps (0: never).
pub fn take_due_every(
    home: &Path,
    session: &str,
    now: Counts,
    memory_every: usize,
    skill_after: usize,
) -> (bool, bool) {
    let mut marks = load(home);
    // A new session counts from its start; one seen first mid-way (resumed,
    // or older than this cadence) counts from now.
    let fresh = now.user_turns <= 1;
    let mark = marks.entry(session.to_string()).or_insert(Mark {
        memory_at: if fresh { 0 } else { now.user_turns },
        skills_at: if fresh { 0 } else { now.tool_steps },
    });
    let memory = memory_every > 0 && now.user_turns >= mark.memory_at + memory_every;
    let skills = skill_after > 0 && now.tool_steps >= mark.skills_at + skill_after;
    if memory {
        mark.memory_at = now.user_turns;
    }
    if skills {
        mark.skills_at = now.tool_steps;
    }
    save(home, &marks);
    (memory, skills)
}

/// Mark both reviews as just run for `session` (after `/refine`), so the
/// cadence counts from here.
pub fn mark_done(home: &Path, session: &str, now: Counts) {
    let mut marks = load(home);
    marks.insert(
        session.to_string(),
        Mark {
            memory_at: now.user_turns,
            skills_at: now.tool_steps,
        },
    );
    save(home, &marks);
}

/// What the memory review changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryOutcome {
    /// (scope, entry) added.
    pub added: Vec<(&'static str, String)>,
    pub removed: Vec<(&'static str, String)>,
    /// Why it did not run to the end.
    pub error: Option<String>,
}

/// What the skill review came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillOutcome {
    Proposed {
        id: String,
        name: String,
        update: bool,
        description: String,
    },
    /// Nothing worth a skill, and why (the reviewer's own words).
    Nothing {
        rationale: String,
    },
    Failed(String),
    /// `skill_review_apply = direct`: the change was made at once.
    Applied {
        name: String,
        update: bool,
        description: String,
    },
}

/// Whether background skill reviews apply their changes directly
/// (`skill_review_apply = direct`) instead of proposing them.
pub fn applies_directly(home: &Path) -> bool {
    crate::connectors::Lookup::load(home)
        .get("OSCAR_SKILL_REVIEW_APPLY")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("direct"))
}

/// Apply a review's proposal through `skill_manage` (the same lint, scan
/// and origin rules as the model's own changes; never a bundled, plugin,
/// project or extra skill), with an audit line. A new skill is marked
/// agent-managed; an update keeps the skill's frontmatter as written.
pub async fn apply_directly(
    home: &Path,
    library: &oscar_skills::Library,
    proposal: &oscar_learn::Proposal,
) -> Result<String, String> {
    apply_directly_as(home, library, proposal, "review").await
}

/// [`apply_directly`], the ledger naming `actor` (`review`, `learn`); the
/// proposal's reference files are written too.
pub async fn apply_directly_as(
    home: &Path,
    library: &oscar_skills::Library,
    proposal: &oscar_learn::Proposal,
    actor: &str,
) -> Result<String, String> {
    use oscar_core::Tool;
    if let Some(bad) = proposal
        .files
        .iter()
        .find(|f| !oscar_learn::proposal::valid_file_path(&f.path))
    {
        return Err(format!("{} is outside references/", bad.path));
    }
    let args = match &proposal.kind {
        oscar_learn::Kind::Create => {
            let skill = oscar_skills::Skill {
                name: proposal.name.clone(),
                description: proposal.description.clone(),
                version: "0.1.0".into(),
                author: oscar_skills::AUTHOR.into(),
                platforms: Vec::new(),
                origin: oscar_skills::Origin::Agent,
                agent_managed: true,
                pinned: false,
                body: proposal.body.clone(),
                path: library.skill_dir(&proposal.name).join("SKILL.md"),
            };
            serde_json::json!({
                "action": "create",
                "name": proposal.name,
                "content": oscar_skills::render(&skill),
            })
        }
        oscar_learn::Kind::Patch { .. } => {
            let existing = library.get(&proposal.name).map_err(|e| e.to_string())?;
            let text = std::fs::read_to_string(&existing.path).map_err(|e| e.to_string())?;
            let (front, _) = oscar_skills::split_frontmatter(&text).map_err(|e| e.to_string())?;
            serde_json::json!({
                "action": "edit",
                "name": proposal.name,
                "content": format!("---{front}\n---\n\n{}\n", proposal.body.trim_end()),
            })
        }
    };
    let tool = oscar_tools::skill_manage::SkillManage::new(std::sync::Arc::new(
        crate::skills_hub::library_at(home),
    ))
    .with_actor(actor);
    let ctx = oscar_core::ToolContext::new(home.to_path_buf());
    let out = tool
        .run(args.clone(), &ctx)
        .await
        .map_err(|e| e.to_string())?;
    if out.is_error {
        return Err(out.content);
    }
    for file in &proposal.files {
        let wrote = tool
            .run(
                serde_json::json!({
                    "action": "write_file",
                    "name": proposal.name,
                    "file": file.path,
                    "content": file.content,
                }),
                &ctx,
            )
            .await
            .map_err(|e| e.to_string())?;
        if wrote.is_error {
            return Err(format!("{}: {}", file.path, wrote.content));
        }
    }
    if let oscar_approval::Gate::Ask(prompt) = oscar_approval::gate_with(
        "skill_manage",
        &args,
        true,
        &oscar_core::PathGuard::default(),
    ) {
        let _ = crate::approvals::record(
            &home.join("audit").join("approvals.jsonl"),
            "skill-review",
            &prompt,
            "review_applied",
            serde_json::json!({"by": "skill_review_apply = direct", "actor": actor}),
        );
    }
    Ok(out.content)
}

/// Remove recalled-memory blocks: the reviewer must judge the conversation,
/// not re-save what a memory provider injected.
pub fn strip_memory_context(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("<memory-context>") {
        out.push_str(&rest[..start]);
        match rest[start..].find("</memory-context>") {
            Some(end) => rest = &rest[start + end + "</memory-context>".len()..],
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out.trim_end().to_string()
}

/// The recent part of a conversation, clean, for a reviewer.
fn recent(messages: &[Message], user_turns: usize) -> Vec<Message> {
    let starts: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == Role::User)
        .map(|(i, _)| i)
        .collect();
    let from = starts
        .len()
        .checked_sub(user_turns)
        .and_then(|i| starts.get(i).copied())
        .unwrap_or(0);
    messages[from..]
        .iter()
        .filter(|m| m.role != Role::System)
        .map(|m| {
            let mut m = m.clone();
            if m.role == Role::User {
                m.content = strip_memory_context(&m.content);
            }
            m
        })
        .collect()
}

/// What a background review did, for the surface to show (or not).
pub type Notify = Arc<dyn Fn(String) + Send + Sync>;

/// Reviews still running, so a process about to exit can let them finish.
fn pending() -> &'static std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>> {
    static PENDING: std::sync::OnceLock<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>> =
        std::sync::OnceLock::new();
    PENDING.get_or_init(Default::default)
}

/// Wait (at most `limit`) for background reviews; the chat calls this on
/// exit. The gateway runs on and never needs to.
pub async fn settle(limit: std::time::Duration) {
    let handles = pending()
        .lock()
        .map(|mut p| std::mem::take(&mut *p))
        .unwrap_or_default();
    let _ = tokio::time::timeout(limit, async {
        for handle in handles {
            let _ = handle.await;
        }
    })
    .await;
}

pub struct Reviewer {
    pub home: PathBuf,
    pub provider: Arc<dyn Provider>,
    /// The model for reviews (see [`review_route`]).
    pub model: String,
    pub library: oscar_skills::Library,
    pub proposals: oscar_learn::ProposalStore,
    pub settings: ReviewSettings,
}

impl Reviewer {
    /// After a turn: start the reviews that are due, in the background.
    pub fn after_turn(
        self: Arc<Self>,
        session: &str,
        messages: Vec<Message>,
        notify: Option<Notify>,
    ) {
        if std::env::var("OSCAR_REVIEW").is_ok_and(|v| v == "0") {
            return;
        }
        let (memory, skills) = take_due_every(
            &self.home,
            session,
            counts(&messages),
            self.settings.memory_every,
            self.settings.skill_after,
        );
        if !memory && !skills {
            return;
        }
        // `review_notice = off`: the reviews run, the chat is not told.
        let notify = notify.filter(|_| self.settings.notice != Notice::Off);
        let handle = tokio::spawn(async move {
            if memory {
                let note = self.memory_review(&messages).await;
                if let (Some(n), Some(text)) = (&notify, note) {
                    n(text);
                }
            }
            if skills {
                let note = self.skill_review(&messages).await;
                if let (Some(n), Some(text)) = (&notify, note) {
                    n(text);
                }
            }
        });
        if let Ok(mut p) = pending().lock() {
            p.retain(|h| !h.is_finished());
            p.push(handle);
        }
    }

    /// Run the memory review now; returns a note when something was saved.
    pub async fn memory_review(&self, messages: &[Message]) -> Option<String> {
        let waiting = crate::memory_cmd::store(&self.home).pending().len();
        let outcome = self.memory_review_outcome(messages).await?;
        if !outcome.added.is_empty() || !outcome.removed.is_empty() {
            if self.settings.notice == Notice::Verbose {
                let mut lines = vec!["🧠 memory updated from this conversation:".to_string()];
                for (scope, entry) in &outcome.added {
                    lines.push(format!("+ {}: {}", file_of(scope), clip_line(entry, 160)));
                }
                for (scope, entry) in &outcome.removed {
                    lines.push(format!("- {}: {}", file_of(scope), clip_line(entry, 160)));
                }
                return Some(lines.join("\n"));
            }
            return Some("🧠 memory updated from this conversation".to_string());
        }
        // With write approval on, what the review would save waits.
        (crate::memory_cmd::store(&self.home).pending().len() > waiting).then(|| {
            "🧠 a memory change from this conversation waits for your approval \
             (memory pending)"
                .to_string()
        })
    }

    /// Run the memory review now and say what changed; `None` when there
    /// was no conversation to review.
    pub async fn memory_review_outcome(&self, messages: &[Message]) -> Option<MemoryOutcome> {
        let transcript = oscar_learn::review::render_transcript_within(
            &recent(
                messages,
                if self.settings.memory_every == 0 {
                    MEMORY_EVERY
                } else {
                    self.settings.memory_every
                },
            ),
            self.settings.transcript_chars(),
        );
        if transcript.trim().is_empty() {
            return None;
        }
        // The memory tool as configured (budgets, switches, approval); none
        // when both files are off.
        let tool = crate::memory_cmd::tool(&self.home)?;
        let store = crate::memory_cmd::store(&self.home);
        let entries = |store: &oscar_tools::MemoryStore| -> Vec<(&'static str, String)> {
            [
                ("memory", oscar_tools::memory::Scope::Memory),
                ("user", oscar_tools::memory::Scope::User),
            ]
            .into_iter()
            .flat_map(|(label, scope)| {
                store
                    .load(scope)
                    .unwrap_or_default()
                    .into_iter()
                    .map(move |entry| (label, entry))
            })
            .collect()
        };
        let before_entries = entries(&store);
        let before = store.render_for_prompt(usize::MAX);
        let toolbox = oscar_core::tool::Registry::new().with(tool);
        let system = format!(
            "{MEMORY_REVIEW}\n\n# Current memory\n{}",
            if before.trim().is_empty() {
                "(empty)"
            } else {
                before.as_str()
            }
        );
        let mut agent = oscar_core::Agent::new(
            self.provider.clone(),
            toolbox,
            // The memory tool never asks; anything else would be refused.
            DenyAll,
            self.model.clone(),
            system,
            oscar_core::ToolContext::new(self.home.clone()),
        )
        .with_max_turns(6);
        let task = format!("The conversation to review:\n\n{transcript}");
        let error = agent.run(&task, None).await.err().map(|e| e.to_string());
        let after_entries = entries(&store);
        Some(MemoryOutcome {
            added: after_entries
                .iter()
                .filter(|e| !before_entries.contains(e))
                .cloned()
                .collect(),
            removed: before_entries
                .iter()
                .filter(|e| !after_entries.contains(e))
                .cloned()
                .collect(),
            error,
        })
    }

    /// Run the skill review now; returns a note when a proposal was written.
    pub async fn skill_review(&self, messages: &[Message]) -> Option<String> {
        let verbose = self.settings.notice == Notice::Verbose;
        let about = |description: &str| {
            if verbose && !description.trim().is_empty() {
                format!(": {}", clip_line(description, 160))
            } else {
                String::new()
            }
        };
        match self.skill_review_outcome(messages).await? {
            SkillOutcome::Proposed {
                id,
                name,
                update,
                description,
            } => Some(format!(
                "📚 {} proposed: {name} ({id}){} — review with !proposals or /proposals",
                if update { "skill update" } else { "new skill" },
                about(&description)
            )),
            SkillOutcome::Applied {
                name,
                update,
                description,
            } => Some(format!(
                "📚 {} {name} from this conversation{} (skill_review_apply = direct; `oscar \
                 skills rollback {name}` undoes it)",
                if update {
                    "updated the skill"
                } else {
                    "created the skill"
                },
                about(&description)
            )),
            SkillOutcome::Nothing { rationale } if verbose && !rationale.trim().is_empty() => {
                Some(format!(
                    "📚 no skill from this conversation: {}",
                    clip_line(&rationale, 160)
                ))
            }
            _ => None,
        }
    }

    /// Run the skill review now and say what it came to; `None` when there
    /// was no conversation to review.
    pub async fn skill_review_outcome(&self, messages: &[Message]) -> Option<SkillOutcome> {
        let transcript = oscar_learn::review::render_transcript_within(
            &recent(messages, MEMORY_EVERY),
            self.settings.transcript_chars(),
        );
        if transcript.trim().is_empty() {
            return None;
        }
        let index = self.library.index().unwrap_or_default();
        let review = match oscar_learn::review::run_with(
            self.provider.as_ref(),
            &self.model,
            &transcript,
            &index,
            1_500,
        )
        .await
        {
            Ok(review) => review,
            Err(e) => return Some(SkillOutcome::Failed(e.to_string())),
        };
        // A locked skill is not the review's to change.
        let proposal = oscar_learn::to_proposal(&review, &self.library)
            .filter(|p| !self.library.is_locked(&p.name));
        // `skill_review_apply = direct`: the change goes through
        // skill_manage at once (linted and scanned like the model's own,
        // with an audit line); refused, it is proposed as usual.
        if let Some(proposal) = &proposal
            && applies_directly(&self.home)
            && apply_directly(&self.home, &self.library, proposal)
                .await
                .is_ok()
        {
            return Some(SkillOutcome::Applied {
                name: proposal.name.clone(),
                update: matches!(proposal.kind, oscar_learn::Kind::Patch { .. }),
                description: proposal.description.clone(),
            });
        }
        Some(match proposal {
            Some(proposal) => match self.proposals.save(&proposal) {
                Ok(_) => SkillOutcome::Proposed {
                    update: matches!(proposal.kind, oscar_learn::Kind::Patch { .. }),
                    id: proposal.id,
                    name: proposal.name,
                    description: proposal.description,
                },
                Err(e) => SkillOutcome::Failed(format!("the proposal could not be saved: {e}")),
            },
            None => {
                let _ = self
                    .proposals
                    .log_rejection(review.scores, &review.rationale);
                SkillOutcome::Nothing {
                    rationale: review.rationale,
                }
            }
        })
    }

    /// `/refine`: both reviews now, for this conversation, and what they
    /// did, for the surface to show. `prefix` is how commands are typed
    /// there (`/` or `!`).
    pub async fn refine(&self, session: &str, messages: &[Message], prefix: &str) -> String {
        let memory = self.memory_review_outcome(messages).await;
        let skills = self.skill_review_outcome(messages).await;
        mark_done(&self.home, session, counts(messages));
        refine_report(memory, skills, prefix)
    }
}

/// The text `/refine` shows.
pub fn refine_report(
    memory: Option<MemoryOutcome>,
    skills: Option<SkillOutcome>,
    prefix: &str,
) -> String {
    let clip = |text: &str| -> String {
        let one = text.replace('\n', " ");
        let short: String = one.chars().take(160).collect();
        if short.len() < one.len() {
            format!("{short}…")
        } else {
            short
        }
    };
    let (Some(memory), Some(skills)) = (memory, skills) else {
        return "Nothing to refine yet: this conversation has no turns to review.".into();
    };
    let mut out = String::from("Refined this conversation.\n");
    if memory.added.is_empty() && memory.removed.is_empty() {
        out.push_str("Memory: nothing new worth keeping");
        match &memory.error {
            Some(e) => out.push_str(&format!(" (the review stopped: {})", clip(e))),
            None => out.push('.'),
        }
        out.push('\n');
    } else {
        out.push_str("Memory:\n");
        for (scope, entry) in &memory.added {
            let file = if *scope == "user" {
                "USER.md"
            } else {
                "MEMORY.md"
            };
            out.push_str(&format!("+ {file}: {}\n", clip(entry)));
        }
        for (scope, entry) in &memory.removed {
            let file = if *scope == "user" {
                "USER.md"
            } else {
                "MEMORY.md"
            };
            out.push_str(&format!("- {file}: {}\n", clip(entry)));
        }
    }
    match skills {
        SkillOutcome::Proposed {
            id,
            name,
            update,
            description,
        } => out.push_str(&format!(
            "Skills: proposed {} `{name}` ({}) as {id}. {prefix}accept {id} or {prefix}reject {id}.",
            if update {
                "an update to"
            } else {
                "a new skill"
            },
            clip(&description)
        )),
        SkillOutcome::Nothing { rationale } => out.push_str(&format!(
            "Skills: no proposal{}",
            if rationale.trim().is_empty() {
                ".".to_string()
            } else {
                format!(" — {}", clip(&rationale))
            }
        )),
        SkillOutcome::Failed(e) => out.push_str(&format!("Skills: the review failed: {}", clip(&e))),
        SkillOutcome::Applied {
            name,
            update,
            description,
        } => out.push_str(&format!(
            "Skills: {} `{name}` ({}) directly (skill_review_apply = direct).",
            if update { "updated" } else { "created" },
            clip(&description)
        )),
    }
    out
}

fn file_of(scope: &str) -> &'static str {
    if scope == "user" {
        "USER.md"
    } else {
        "MEMORY.md"
    }
}

fn clip_line(text: &str, limit: usize) -> String {
    let one = text.replace('\n', " ");
    let short: String = one.chars().take(limit).collect();
    if short.len() < one.len() {
        format!("{short}…")
    } else {
        short
    }
}

struct DenyAll;

#[async_trait::async_trait]
impl oscar_core::Approver for DenyAll {
    async fn ask(&self, _prompt: &oscar_core::ApprovalPrompt) -> oscar_core::Decision {
        oscar_core::Decision::Deny("the memory review may only use the memory tool".into())
    }
}

/// The text answer to a proposals command (shared by chat, TUI and Matrix).
pub fn proposals_command(
    proposals: &oscar_learn::ProposalStore,
    library: &oscar_skills::Library,
    action: ProposalAction<'_>,
) -> String {
    match action {
        ProposalAction::List => match proposals.list() {
            Ok(list) if list.is_empty() => "No skill proposals waiting.".to_string(),
            Ok(list) => {
                let mut out = format!("{} skill proposal(s) waiting:\n", list.len());
                for p in list {
                    let kind = match p.kind {
                        oscar_learn::Kind::Create => "new",
                        oscar_learn::Kind::Patch { .. } => "update",
                    };
                    out.push_str(&format!(
                        "- `{}` {kind} **{}**: {}\n",
                        p.id,
                        p.name,
                        p.description.chars().take(160).collect::<String>()
                    ));
                }
                out.push_str("Accept with `accept <id>`, reject with `reject <id>`.");
                out
            }
            Err(e) => format!("could not list proposals: {e}"),
        },
        ProposalAction::Accept(id) => match proposals.accept(id, library) {
            Ok(path) => format!(
                "Accepted `{id}`: {} is in your skills now.",
                path.parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string())
            ),
            Err(e) => format!("could not accept `{id}`: {e}"),
        },
        ProposalAction::Reject(id) => match proposals.reject(id) {
            Ok(()) => format!("Rejected `{id}`."),
            Err(e) => format!("could not reject `{id}`: {e}"),
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProposalAction<'a> {
    List,
    Accept(&'a str),
    Reject(&'a str),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_context_is_stripped() {
        let text = "what server?\n\n<memory-context>\n[note]\n- web-1\n</memory-context>";
        assert_eq!(strip_memory_context(text), "what server?");
        assert_eq!(strip_memory_context("plain"), "plain");
        assert_eq!(strip_memory_context("a <memory-context> b"), "a");
    }

    #[test]
    fn refine_reports_what_each_review_did() {
        let memory = MemoryOutcome {
            added: vec![("user", "Prefers short answers.".into())],
            removed: vec![("memory", "old host web-0".into())],
            error: None,
        };
        let text = refine_report(
            Some(memory),
            Some(SkillOutcome::Proposed {
                id: "p-1".into(),
                name: "deploy-web".into(),
                update: false,
                description: "Deploy the web tier.".into(),
            }),
            "!",
        );
        assert!(text.contains("+ USER.md: Prefers short answers."), "{text}");
        assert!(text.contains("- MEMORY.md: old host web-0"), "{text}");
        assert!(text.contains("proposed a new skill `deploy-web`"), "{text}");
        assert!(text.contains("!accept p-1"), "{text}");
        let text = refine_report(
            Some(MemoryOutcome::default()),
            Some(SkillOutcome::Nothing {
                rationale: "one-off question".into(),
            }),
            "/",
        );
        assert!(
            text.contains("Memory: nothing new worth keeping."),
            "{text}"
        );
        assert!(
            text.contains("Skills: no proposal — one-off question"),
            "{text}"
        );
        assert!(refine_report(None, None, "/").starts_with("Nothing to refine yet"));
    }

    #[test]
    fn refine_restarts_the_cadence() {
        let home = oscar_testkit::TempPath::new("refine", "dir");
        let at = |u, t| Counts {
            user_turns: u,
            tool_steps: t,
        };
        assert_eq!(take_due(&home, "s", at(1, 0)), (false, false));
        mark_done(&home, "s", at(8, 9));
        assert_eq!(take_due(&home, "s", at(10, 10)), (false, false));
        assert_eq!(take_due(&home, "s", at(18, 19)), (true, true));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn cadence_counts_user_turns_and_tool_steps() {
        let home = oscar_testkit::TempPath::new("cadence", "dir");
        let at = |u, t| Counts {
            user_turns: u,
            tool_steps: t,
        };
        assert_eq!(take_due(&home, "s", at(1, 0)), (false, false));
        assert_eq!(take_due(&home, "s", at(9, 9)), (false, false));
        assert_eq!(
            take_due(&home, "s", at(10, 9)),
            (true, false),
            "the 10th turn"
        );
        assert_eq!(
            take_due(&home, "s", at(11, 10)),
            (false, true),
            "10 tool steps"
        );
        assert_eq!(take_due(&home, "s", at(12, 12)), (false, false));
        assert_eq!(take_due(&home, "s", at(20, 19)), (true, false));
        // A long resumed session does not trigger at once.
        assert_eq!(take_due(&home, "old", at(50, 80)), (false, false));
        assert_eq!(take_due(&home, "old", at(51, 81)), (false, false));
        let _ = std::fs::remove_dir_all(&home);
    }
}
