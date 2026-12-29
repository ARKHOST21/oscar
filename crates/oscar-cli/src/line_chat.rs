//! The line chat (`oscar chat --line`, or any chat without a terminal for
//! the full screen).
//!
//! Standard input has one reader ([`crate::line_input`]), so a line typed
//! on a terminal while a turn runs is read at once and handled as
//! `busy_input_mode` says (piped input still runs one line per turn):
//! it redirects the turn, waits in the queue, or joins the turn after its
//! next tool result. `/stop` ends the turn. Questions (approvals, `clarify`,
//! secrets) take the next line first, so an answer is never a message.

use super::*;
use crate::live;
use oscar_core::{BusyMode, Taken};

/// What a line typed during a turn became.
enum Typed {
    /// Handled (a redirect, a steer, a queued message, a side question).
    Done,
    /// `/stop`.
    Stop,
}

/// The chat's state between turns.
struct Line<'a> {
    cfg: &'a Cfg,
    style: style::Style,
    store: Arc<Mutex<Store>>,
    session: String,
    provider: Arc<dyn Provider>,
    model: String,
    approve: live::LiveMode,
    busy: BusyMode,
    queue: live::Queue,
    bg: live::BgJobs,
    goal: Option<live::Goal>,
    skills: Vec<(String, String)>,
    session_skills: String,
    control: oscar_core::TurnControl,
    /// The settings the chat runs on after a `/model` switch to another
    /// provider (its limits and defaults follow it); `None`: `cfg`'s.
    switched: Option<Box<Cfg>>,
    /// `/fast` for this chat (kept when the agent is rebuilt).
    fast: Option<bool>,
    /// The choices the last bare `/model` listed, for `/model <n>`.
    listed: Vec<String>,
    /// The chat's browser tool, kept across agent rebuilds (`/browser`).
    browser: Option<Arc<oscar_browser::BrowserTool>>,
    /// The footer and notifications (config.toml).
    prefs: crate::chat_prefs::ChatPrefs,
    /// The session's `/loop` and `/heartbeat`.
    repeats: crate::repeat::Repeats,
    /// The next turn is a run of the loop or the heartbeat.
    repeat_turn: Option<crate::repeat::Kind>,
    /// Keeps the goal and the repeats in the database (`standing.rs`).
    standing: crate::standing::Tracker,
    /// How much tool activity is printed (`/verbose`).
    tool_detail: oscar_tui::ToolDetail,
    /// A `/model --once` or `/moa` turn: what the chat goes back to after it.
    model_back: Option<LineBack>,
}

/// What the line chat ran on before a `/model --once` or `/moa` turn.
struct LineBack {
    provider: Arc<dyn Provider>,
    model: String,
    switched: Option<Box<Cfg>>,
}

/// `/model --once <model>` (the next turn only) or `/moa <preset> <prompt>`
/// (that prompt through the mixture): (the model to switch to, the prompt to
/// run at once). `None`: not one of them.
fn once_command(line: &str) -> Option<Result<(String, Option<String>), String>> {
    let (word, rest) = line
        .split_once(char::is_whitespace)
        .map(|(a, b)| (a, b.trim()))
        .unwrap_or((line, ""));
    match word {
        "/model" if rest.starts_with("--once") => {
            Some(crate::term_cmds::parse_once(rest).map(|model| (model, None)))
        }
        "/moa" => Some(crate::term_cmds::parse_moa(rest).map(|(spec, p)| (spec, Some(p)))),
        _ => None,
    }
}

/// Switch the chat to what `args` asks (`/model`, `/model --once`,
/// `/moa`): the agent is built again on it, with the conversation so far
/// and the chat's reasoning effort. The switch, or why not.
async fn switch_line_model(
    chat: &mut Line<'_>,
    agent: &mut ChatAgent,
    effort: &mut Option<Option<oscar_core::ReasoningEffort>>,
    store: &Arc<Mutex<Store>>,
    args: &crate::model_switch::ModelArgs,
) -> Result<crate::model_switch::Switch, String> {
    let current = chat.now().settings.clone();
    let switch = crate::model_switch::resolve(chat.cfg, &current, args, &chat.listed).await?;
    let (next_provider, next_model) = switch.settings.build()?;
    let history = load_history(store, &chat.session)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    // `--global` makes it the main model; otherwise the main one stays
    // what side tasks and helpers are named relative to.
    let next_cfg = if switch.global {
        chat.now().with_main(switch.settings.clone())
    } else {
        chat.now().on_model(switch.settings.clone())
    };
    chat.switched = Some(Box::new(next_cfg));
    chat.provider = Arc::from(next_provider);
    chat.model = next_model;
    if let Some(e) = switch.reasoning {
        *effort = Some(Some(e));
    }
    *agent = chat.agent();
    agent.set_history(history);
    if let Some(e) = *effort {
        agent.set_reasoning(e);
    }
    Ok(switch)
}

impl Line<'_> {
    /// The settings the chat runs on now.
    fn now(&self) -> &Cfg {
        self.switched.as_deref().unwrap_or(self.cfg)
    }

    fn agent(&self) -> ChatAgent {
        let mut agent = chat_agent(
            self.now(),
            Arc::from(line_approver(&self.approve, self.cfg, &self.session)),
            self.provider.clone(),
            &self.model,
            &self.store,
            &self.session,
            Ask::line(self.cfg).with_browser(self.browser.clone()),
        )
        .with_control(self.control.clone())
        .with_extra_system(&self.session_skills);
        if let Some(on) = self.fast {
            agent.set_fast(on);
        }
        agent
    }

    /// The provider as people name it (a custom provider's name).
    fn provider_label(&self) -> String {
        self.now()
            .settings
            .provider_label()
            .unwrap_or_else(|| "?".into())
    }

    fn note(&self, text: &str) {
        eprintln!("{}", self.style.dim(&visible(text)));
    }

    /// A line typed while a turn runs.
    fn typed(&mut self, line: &str) -> Typed {
        // A pasted image path starts with `/` too: it is a message, kept
        // as it was written.
        let picture = media::starts_with_image(line);
        let normalized = if picture {
            line.trim().to_string()
        } else {
            oscar_tui::normalize(line.trim())
        };
        let text = normalized.as_str();
        if text.is_empty() {
            return Typed::Done;
        }
        let (word, rest) = text
            .split_once(char::is_whitespace)
            .map(|(w, r)| (w, r.trim()))
            .unwrap_or((text, ""));
        let mode = match word {
            _ if picture => self.busy,
            "/stop" => return Typed::Stop,
            "/queue" => match crate::slash_cmds::parse_queue(rest) {
                Err(why) => {
                    self.note(&why);
                    return Typed::Done;
                }
                Ok(crate::slash_cmds::QueueCommand::Add(_)) if !rest.starts_with("add ") => {
                    BusyMode::Queue
                }
                Ok(crate::slash_cmds::QueueCommand::Add(text)) => {
                    let n = self.queue.push_spaced(&text);
                    self.note(&format!(
                        "queued for after this turn ({n} waiting; /queue lists them)"
                    ));
                    return Typed::Done;
                }
                Ok(crate::slash_cmds::QueueCommand::Run) => {
                    self.note("the queue runs after this turn");
                    return Typed::Done;
                }
                Ok(command) => {
                    let text = crate::slash_cmds::edit_queue(&mut self.queue, &command);
                    self.note(&text);
                    return Typed::Done;
                }
            },
            "/steer" if !rest.is_empty() => BusyMode::Steer,
            "/btw" if !rest.is_empty() => {
                self.side_question(rest);
                return Typed::Done;
            }
            "/bg" | "/approvals" | "/yolo" | "/goal" | "/busy" | "/agents" | "/loop"
            | "/heartbeat" | "/subgoal" => {
                self.command_anytime(word, rest);
                return Typed::Done;
            }
            // A shell-mode command runs once the turn is over.
            w if w.starts_with('!') => {
                let n = self.queue.push(text);
                self.note(&format!(
                    "your command runs after this turn ({n} waiting; /queue lists them)"
                ));
                return Typed::Done;
            }
            w if w.starts_with('/') => {
                // Other commands (and skill commands) wait for the turn.
                let n = self.queue.push(text);
                self.note(&format!(
                    "{w} runs after this turn ({n} waiting; /queue lists them)"
                ));
                return Typed::Done;
            }
            _ => self.busy,
        };
        let text = if matches!(word, "/queue" | "/steer") {
            rest
        } else {
            text
        };
        let pictures = !media::pasted_images(text, self.cfg).is_empty();
        let taken = match mode {
            _ if pictures => Taken::No,
            BusyMode::Interrupt => self.control.redirect(text),
            BusyMode::Steer => self.control.steer(text),
            BusyMode::Queue => Taken::No,
        };
        match (taken, mode) {
            (Taken::Yes, BusyMode::Steer) => {
                self.note("↪ this joins the running turn after its next tool result")
            }
            (Taken::Yes, _) => {
                self.note("↪ redirecting: Oscar stops what it is doing and reads this")
            }
            (Taken::No, _) => {
                let n = self.queue.push(text);
                self.note(&format!(
                    "queued for after this turn ({n} waiting; /queue lists them)"
                ));
            }
        }
        Typed::Done
    }

    /// `/btw`: answered beside the conversation; the turn keeps running.
    fn side_question(&self, question: &str) {
        let history = self
            .store
            .lock()
            .ok()
            .and_then(|s| s.messages(&self.session).ok())
            .unwrap_or_default();
        let (provider, model, store, session) = (
            self.provider.clone(),
            self.model.clone(),
            self.store.clone(),
            self.session.clone(),
        );
        let (question, style) = (question.to_string(), self.style);
        tokio::spawn(async move {
            let text = match oscar_core::side::side_question(
                provider.as_ref(),
                &model,
                &history,
                &question,
                2_048,
            )
            .await
            {
                Ok((answer, usage)) => {
                    record_turn(&store, &session, &model, usage);
                    answer
                }
                Err(e) => format!("(the side question failed: {e})"),
            };
            eprintln!("\n{} {}", style.ask("btw ›"), visible(&text));
        });
    }

    /// Commands that work whether or not a turn runs. True when `word` was
    /// one of them.
    fn command_anytime(&mut self, word: &str, rest: &str) -> bool {
        match word {
            // Yolo is switched on by a person: read from a pipe or a
            // file, with nobody at a terminal, the switch is refused (such
            // a run starts with `--yolo`). Every other mode, and the way
            // out of yolo, is as it was.
            "/approvals" | "/yolo"
                if !crate::session_is_interactive()
                    && live::asks_for_yolo(&match word {
                        "/yolo" => live::yolo_args(rest),
                        _ => rest.to_string(),
                    }) =>
            {
                self.note(live::YOLO_NEEDS_A_TERMINAL)
            }
            "/approvals" => self.note(&live::approvals_command(self.cfg, &self.approve, rest)),
            "/yolo" => self.note(&live::yolo_command(self.cfg, &self.approve, rest)),
            // Helpers and background processes: printed in full weight, the
            // list is what was asked for.
            "/agents" => println!("{}", crate::work::command(&self.session, rest, "/")),
            "/loop" | "/heartbeat" => {
                let kind = if word == "/loop" {
                    crate::repeat::Kind::Loop
                } else {
                    crate::repeat::Kind::Heartbeat
                };
                let text = self
                    .repeats
                    .command(kind, rest, "/", std::time::Instant::now());
                self.note(&text);
            }
            "/subgoal" => {
                let text = crate::slash_cmds::subgoal_command(self.goal.as_mut(), rest, "/");
                self.note(&text);
            }
            "/busy" if rest.is_empty() => self.note(&format!(
                "busy input: {} (/busy interrupt|queue|steer changes it for this chat)",
                self.busy.id()
            )),
            "/busy" => match BusyMode::parse(rest) {
                Some(mode) => {
                    self.busy = mode;
                    self.note(&format!(
                        "while Oscar works, a typed line now does: {}",
                        mode.verb()
                    ));
                }
                None => self.note("busy input is interrupt, queue or steer"),
            },
            "/bg" => match live::parse_bg(rest) {
                live::BgCommand::List => {
                    let text = self.bg.listing("/");
                    self.note(&text)
                }
                live::BgCommand::Stop(id) => {
                    let text = self.bg.stop(&id);
                    self.note(&text)
                }
                live::BgCommand::Run(prompt) => self.start_bg(prompt),
            },
            "/goal" => {
                match live::parse_goal(rest) {
                    live::GoalCommand::Status => self.note(&match &self.goal {
                        Some(goal) => goal.describe(),
                        None => "no goal is set; /goal <text> sets one".into(),
                    }),
                    live::GoalCommand::Pause => {
                        if let Some(goal) = self.goal.as_mut() {
                            goal.paused = true;
                        }
                        self.note("goal paused; /goal resume carries on");
                    }
                    live::GoalCommand::Resume => match self.goal.as_mut() {
                        Some(goal) => {
                            goal.renew();
                            self.note("goal resumed with a fresh budget; it carries on after the next turn");
                        }
                        None => self.note("no goal is set"),
                    },
                    live::GoalCommand::Clear => {
                        self.goal = None;
                        self.note("goal cleared");
                    }
                    live::GoalCommand::Set(text) => {
                        let goal = live::Goal::new(&text, live::goal_limits(self.cfg));
                        self.note(&format!(
                        "goal set (at most {} turns, {} minutes on my own); after each turn I check it",
                        goal.max_turns,
                        goal.max_time.as_secs() / 60
                    ));
                        self.goal = Some(goal);
                    }
                }
            }
            _ => return false,
        }
        true
    }

    /// `/bg <prompt>`: its own session, the same tools and approval mode;
    /// the result is printed when it is done.
    fn start_bg(&mut self, prompt: String) {
        let id = self.bg.next_id();
        let session = format!("{}-bg{id}", self.session);
        if let Err(e) = ensure_session(&self.store, &session, &self.model, self.cfg) {
            self.note(&format!("background prompt not started: {e}"));
            return;
        }
        let control = oscar_core::TurnControl::new();
        let mut agent = chat_agent(
            self.cfg,
            Arc::from(line_approver(&self.approve, self.cfg, &session)),
            self.provider.clone(),
            &self.model,
            &self.store,
            &session,
            Ask {
                clarifier: Arc::new(clarify_ui::LineClarifier {
                    style: self.style,
                    timeout: crate::tuning::clarify_timeout(self.cfg),
                }),
                secrets: Arc::new(oscar_core::NoSecretPrompt),
                surface: toolsets::Surface::Cli,
                browser: None,
            },
        )
        .with_control(control.clone())
        .with_extra_system(&self.session_skills);
        let (store, model, style) = (self.store.clone(), self.model.clone(), self.style);
        let (job_prompt, job_session) = (prompt.clone(), session.clone());
        let task = tokio::spawn(async move {
            let result = match agent.run(&job_prompt, None).await {
                Ok(out) => {
                    record_turn(&store, &job_session, &model, out.usage);
                    Ok(out.text)
                }
                Err(e) => Err(e.to_string()),
            };
            eprintln!(
                "\n{} {}",
                style.ask(&format!("bg #{id} ›")),
                visible(&live::bg_report(id, &job_prompt, &result))
            );
        });
        self.bg.add(live::BgJob {
            id,
            prompt,
            session: session.clone(),
            started: std::time::Instant::now(),
            control,
            task,
        });
        self.note(&format!(
            "background prompt #{id} started (session {session}); its result is printed when it is done"
        ));
    }
}

pub async fn run(cfg: &Cfg, approve: ApproveMode, start: crate::ChatStart) -> Result<()> {
    let crate::ChatStart {
        session,
        skills,
        first,
        images,
    } = start;
    let skills = skills.as_slice();
    // `--image`: attached to the first message.
    let mut pending_images = images;
    let (provider, model) = cfg.provider()?;
    let store = Arc::new(Mutex::new(Store::open(&cfg.db)?));
    // A new session (not `-c`/`-r`): told about one a dropped terminal cut off.
    let fresh = session.is_none();
    let session = session.unwrap_or_else(|| fresh_session(&store));
    ensure_session(&store, &session, &model, cfg)?;
    // A session a chat holds comes back here (see `handoff`).
    let (back, approve) = crate::handoff::resumed(cfg, &store, &session, approve);
    let style = style::Style::detect().with_theme(theme_name(cfg));
    let mut chat = Line {
        cfg,
        style,
        store: store.clone(),
        session,
        provider,
        model,
        approve: live::LiveMode::new(approve),
        busy: live::busy_mode(cfg),
        queue: Default::default(),
        bg: Default::default(),
        goal: None,
        skills: live::skill_commands(cfg, Some(toolsets::Surface::Cli)),
        session_skills: live::session_skills(cfg, skills)?,
        control: oscar_core::TurnControl::new(),
        switched: None,
        fast: None,
        listed: Vec::new(),
        browser: connectors::browser(&connectors::Lookup::load(&cfg.home)).map(Arc::new),
        prefs: crate::chat_prefs::ChatPrefs::load(&cfg.home),
        repeats: Default::default(),
        repeat_turn: None,
        standing: Default::default(),
        tool_detail: oscar_tui::ToolDetail::Normal,
        model_back: None,
    };
    let mut agent = chat.agent();
    if let Some(history) = load_history(&store, &chat.session)? {
        agent.set_history(history);
        crate::idle_compact::arm(&mut agent, cfg, &store, &chat.session);
    }
    // `cache_keep_warm`: pings while the chat is idle (see `keep_warm`).
    let keep_warm = crate::keep_warm::KeepWarm::default();
    // MCP servers' questions are asked here, as forms (see `mcp_elicit`).
    crate::mcp_elicit::attend(Ask::line(cfg).clarifier);
    // This conversation takes background helpers while the chat is open.
    let board = oscar_core::background::global();
    board.open(&chat.session);
    let provider_id = chat.provider_label();
    let provider_id = provider_id.as_str();
    // `/reasoning` for this chat: kept when the agent is rebuilt.
    let mut effort: Option<Option<oscar_core::ReasoningEffort>> = None;
    let mut show_reasoning = tuning::Tuning::load(cfg, &chat.model).show_reasoning;

    if std::io::IsTerminal::is_terminal(&std::io::stderr()) {
        let approve_label = format!("{approve:?}").to_lowercase();
        let welcome = style::Welcome {
            version: env!("CARGO_PKG_VERSION"),
            provider: provider_id,
            model: &chat.model,
            workspace: &cfg.workspace.display().to_string(),
            approve: &approve_label,
            sandbox: match cfg.sandbox {
                SandboxMode::Host => "host",
                SandboxMode::Workspace => "workspace",
                SandboxMode::Docker => "docker",
                SandboxMode::Ssh => "ssh",
            },
            session: &chat.session,
            // Some terminals say 0 for "not known".
            columns: oscar_tui::ratatui::crossterm::terminal::size()
                .ok()
                .map(|(columns, _)| columns as usize)
                .filter(|&columns| columns > 0)
                .unwrap_or(80),
        };
        eprint!("{}", welcome.render(style));
    } else {
        eprintln!("oscar chat — session {}. Ctrl-D to leave.", chat.session);
    }
    if let Some(note) = crate::model_switch::auto_note(&cfg.settings) {
        chat.note(&note);
    }
    // Claude Code signing in with a key from the environment, not the
    // subscription: said once, so nobody is billed by surprise.
    if let Some(note) = crate::claude_code_notes::attended_note(&cfg.settings) {
        chat.note(&note);
    }
    if let Some(note) = crate::hangup::notice(cfg, &chat.session, fresh) {
        chat.note(&note);
    }
    if let Some(note) = back {
        chat.note(&note);
    }
    if !skills.is_empty() {
        chat.note(&format!(
            "skills loaded for this session: {}",
            skills.join(", ")
        ));
    }
    // A resumed session: where it left off.
    if let Some(text) = recap(agent.history(), style) {
        eprintln!("{text}");
    }
    // Background-process reports show as they happen; the model gets them
    // with its next tool call or the next message.
    let _reports = process_notify::print_reports(style);
    // On a terminal, messages are typed in a line editor (history shared
    // with the full-screen chat, Tab, multi-line input, Ctrl+R); piped
    // input is read line by line as before.
    let on_terminal = {
        use std::io::IsTerminal;
        std::io::stdin().is_terminal()
            && std::io::stdout().is_terminal()
            && std::env::var("TERM").map(|t| t != "dumb").unwrap_or(true)
    };
    let edit = on_terminal.then(|| crate::line_input::EditSetup {
        history: crate::input_history::History::of(&cfg.home),
        completer: oscar_tui::Completer {
            models: vec![chat.model.clone()],
            paths: Some(Arc::new(file_refs::Paths::new(cfg))),
            skills: chat.skills.clone(),
            quick: crate::quick_cmds::listing(cfg),
            tools: agent.tool_names(),
            proposals: Some(Arc::new(crate::learning::WaitingProposals(
                cfg.home.join("skills").join(".proposals"),
            ))),
            ..Default::default()
        },
        vi: connectors::Lookup::load(&cfg.home)
            .get("OSCAR_EDITOR_MODE")
            .is_some_and(|v| oscar_tui::EditorMode::parse(&v) == oscar_tui::EditorMode::Vim),
        tmp: cfg.home.join("tmp"),
    });
    let input = crate::line_input::start(edit);
    // What `!!command`s shared, for the next message.
    let mut shared: Vec<String> = Vec::new();
    // Lines typed during a turn are read only from a terminal: piped input
    // (a script) runs one line per turn, in order, as it always did.
    let interactive = std::io::IsTerminal::is_terminal(&std::io::stdin());
    // A turn ran in this session: leaving or `/new` ends it (hooks).
    let mut talked = false;
    // The ids `/sessions` last listed, for `/resume <n>`.
    let mut last_list: Vec<String> = Vec::new();
    // The next turn to run without reading a line (a leftover, the queue,
    // the goal): text, and whether it is Oscar's own continuation.
    // `oscar chat -q`: the first message, sent as typed (never read as a
    // command).
    let mut literal = first.is_some();
    let mut next: Option<String> = first;
    // A status-aware terminal (Herdr) is told what Oscar is doing: idle
    // now, working during a turn, blocked while a question waits for you,
    // done or error after it, cleared on leaving (see `term_status`).
    let _status = crate::term_status::start(cfg, crate::term_status::Place::Line, None);
    // A terminal that hangs up (SSH dropped): note the session for the next
    // chat here (see `hangup`). Piped input has no terminal to lose.
    if interactive {
        crate::hangup::watch(cfg);
    }
    loop {
        // The goal and the repeats kept in the database; those of a
        // session just opened come back.
        if let Some(note) = chat.standing.sync(
            &store,
            &chat.session,
            &mut chat.goal,
            &mut chat.repeats,
            "/",
        ) {
            chat.note(&note);
        }
        let literal_now = std::mem::take(&mut literal);
        // A typed line starting with a blank is a message even when a `!`
        // follows (shell mode needs the `!` first).
        let mut blank_first = false;
        let mut line = match next.take() {
            Some(text) => text,
            None => {
                use std::io::Write;
                // The line editor draws the prompt itself.
                let editing = crate::line_input::editing();
                if editing {
                    eprintln!();
                } else {
                    eprint!("\n{} ", style.you());
                    let _ = std::io::stderr().flush();
                }
                let prompt = ("you › ".to_string(), format!("{} ", style.you()));
                let typed = async {
                    if editing {
                        input.next_message(prompt).await
                    } else {
                        input.next().await
                    }
                };
                // A `/loop` or `/heartbeat` comes due while the chat waits.
                let due_at = chat.repeats.next_due();
                let mut repeat_fired = false;
                // A background helper that finishes while the chat waits
                // gets a short turn of its own for its report.
                let line = tokio::select! {
                    typed = typed => match typed {
                        Some(line) => {
                            blank_first = line.starts_with(char::is_whitespace);
                            line.trim().to_string()
                        }
                        None => break,
                    },
                    text = process_notify::helper_wake(&chat.session) => {
                        chat.note("background helper report: Oscar is looking at it");
                        talked = true;
                        text
                    }
                    _ = async {
                        match due_at {
                            Some(at) => tokio::time::sleep_until(at.into()).await,
                            None => std::future::pending::<()>().await,
                        }
                    } => {
                        repeat_fired = true;
                        String::new()
                    }
                };
                if repeat_fired {
                    if let Some((kind, prompt, note)) = chat.repeats.due(std::time::Instant::now())
                    {
                        if let Some(note) = note {
                            chat.note(&note);
                        }
                        chat.repeat_turn = Some(kind);
                        eprintln!("\n{} {}", style.you(), visible(&format!("↻ {prompt}")));
                        talked = true;
                        // A message as written (a skill command still loads
                        // its skill; built-in commands are never repeated).
                        literal = !prompt.starts_with('/');
                        next = Some(prompt);
                    }
                    continue;
                }
                line
            }
        };
        if line.is_empty() {
            continue;
        }
        // A pasted image path starts with `/` too: it is a message with
        // that picture, never read as a command.
        let literal_now = literal_now || media::starts_with_image(&line);
        // Any case; aliases stand for their command (`/q` is `/queue`).
        if !literal_now && line.starts_with('/') {
            line = oscar_tui::normalize(&line);
            // The `pre_command` hooks hear it (in the background).
            hooks::pre_command(&cfg.home, &cfg.workspace, Some(&chat.session), "cli", &line);
        }
        if !literal_now && line == "/exit" {
            break;
        }
        // `/clear`: a new session on a clean screen (the old one is kept).
        if !literal_now && line == "/clear" {
            if std::io::IsTerminal::is_terminal(&std::io::stderr()) {
                eprint!("\u{1b}[2J\u{1b}[H");
            }
            chat.note(&format!(
                "the last session is kept: /resume {} goes back",
                chat.session
            ));
            line = "/new".to_string();
        }
        // `!command`: the user's own shell command, never a turn; `!!`
        // also hands it and its output to Oscar with the next message.
        if !literal_now
            && !blank_first
            && let Some((share, command)) = shell_mode::parse(&line)
        {
            if command.is_empty() {
                chat.note(shell_mode::USAGE);
                continue;
            }
            if let Some(meant) = shell_mode::meant_command(command) {
                chat.note(&shell_mode::meant_note(&meant));
                continue;
            }
            let Some(outcome) = run_shell(&mut chat, input, interactive, command).await else {
                chat.note("stopped");
                continue;
            };
            println!("{}", visible(&outcome.shown()));
            if outcome.ok() {
                eprintln!("{}", style.dim(&outcome.summary()));
            } else {
                eprintln!("{}", style.bad(&outcome.summary()));
            }
            if share {
                shared.push(outcome.context());
                chat.note("shared: the command and its output go to Oscar with your next message");
            }
            if next.is_none() {
                next = chat.queue.pop();
            }
            continue;
        }
        // A plugin's exec command runs its declared program, through the
        // same approver as the model's calls.
        if !literal_now
            && chat_command(&line).is_none()
            && let Some(exec) = plugins::exec_for(&cfg.home, &line)
        {
            let approver = line_approver(&chat.approve, cfg, &chat.session);
            println!(
                "{}",
                visible(&plugins::run_exec(&cfg.workspace, approver.as_ref(), exec).await)
            );
            continue;
        }
        // A plugin's alias becomes the message it stands for.
        if !literal_now
            && chat_command(&line).is_none()
            && let Some(message) = plugins::expand_command(&cfg.home, &line)
        {
            line = message;
        }
        // `/personality` and `/worktree` (see `session_cmds`).
        if !literal_now
            && let Some(change) =
                crate::session_cmds::command(&line, chat.now(), &store, &chat.session, false)
        {
            if let Some(next) = change.cfg {
                chat.switched = Some(Box::new(next));
            }
            if change.rebuild {
                agent = chat.agent();
                agent.set_history(load_history(&store, &chat.session)?.unwrap_or_default());
                if let Some(e) = effort {
                    agent.set_reasoning(e);
                }
            }
            println!("{}", visible(&change.text));
            continue;
        }
        // `/handoff <platform> [chat]`: the session moves to a chat and this
        // chat ends (see `handoff`); alone, where it can go.
        if !literal_now && (line == "/handoff" || line.starts_with("/handoff ")) {
            let args = line.trim_start_matches("/handoff").trim();
            if args.is_empty() {
                chat.note(&crate::handoff::status(cfg, &store));
                continue;
            }
            let mode = chat.approve.get();
            match crate::handoff::hand_off(cfg, &store, &chat.session, mode, "line", args).await {
                Ok(done) => {
                    println!("{}", visible(&done.message(&chat.session)));
                    break;
                }
                Err(why) => {
                    chat.note(&format!("not handed over: {why}"));
                    continue;
                }
            }
        }
        // `/browser`: the chat's browser tool (attach to a running Chrome).
        if !literal_now && (line == "/browser" || line.starts_with("/browser ")) {
            let command = browser_cmd::parse(line.trim_start_matches("/browser"));
            if matches!(command, browser_cmd::BrowserCommand::Connect(_)) && chat.browser.is_none()
            {
                // A tool of the chat's own, kept only once it is attached.
                let tool = Arc::new(oscar_browser::BrowserTool::new(connectors::browser_config(
                    &connectors::Lookup::load(&cfg.home),
                )));
                let text = browser_cmd::run(Some(tool.clone()), command).await;
                if tool.attached().is_some() {
                    chat.browser = Some(tool);
                    // The agent offers the browser from now on.
                    agent = chat.agent();
                    agent.set_history(load_history(&store, &chat.session)?.unwrap_or_default());
                    if let Some(e) = effort {
                        agent.set_reasoning(e);
                    }
                }
                chat.note(&text);
                continue;
            }
            let text = browser_cmd::run(chat.browser.clone(), command).await;
            chat.note(&text);
            continue;
        }
        // `/model --once <model>` and `/moa <preset> <prompt>`: one turn on
        // another model (the prompt, when given, runs at once), then back.
        if !literal_now && let Some(once) = once_command(&line) {
            let switched = match once {
                Err(why) => Err(why),
                Ok((spec, prompt)) => {
                    let back = LineBack {
                        provider: chat.provider.clone(),
                        model: chat.model.clone(),
                        switched: chat.switched.clone(),
                    };
                    let args = crate::model_switch::ModelArgs {
                        target: Some(spec),
                        ..Default::default()
                    };
                    let before = chat.now().settings.clone();
                    switch_line_model(&mut chat, &mut agent, &mut effort, &store, &args)
                        .await
                        .map(|switch| {
                            // Two in a row: back to where the first started.
                            let back = chat.model_back.take().unwrap_or(back);
                            chat.note(&format!(
                                "{} for one turn only: then back on {}",
                                switch.label, back.model
                            ));
                            // Onto Claude Code: how it signs in, as a chat
                            // that starts on it says.
                            if let Some(note) =
                                crate::claude_code_notes::switch_note(&before, &switch.settings)
                            {
                                chat.note(&note);
                            }
                            chat.model_back = Some(back);
                            if let Some(prompt) = prompt {
                                literal = true;
                                next = Some(prompt);
                            }
                        })
                }
            };
            if let Err(why) = switched {
                eprintln!(
                    "{} {}",
                    style.bad("model not switched:"),
                    visible_inline(&why)
                );
            }
            continue;
        }
        // The chat's tools: `/status`, `/context`, `/queue`, `/rollback`,
        // `/plan`, quick commands… (shared with the full-screen chat).
        // Settings, versions and the skill hub (see `term_cmds`).
        // Skills turned off or on: this chat's skill commands follow.
        if !literal_now
            && let Some(args) = line.strip_prefix("/skills ")
            && let Some(text) = crate::term_cmds::skills_switch(cfg, args)
        {
            chat.skills = live::skill_commands(cfg, Some(toolsets::Surface::Cli));
            println!("{text}");
            continue;
        }
        if !literal_now
            && line.starts_with('/')
            && let Some(text) = term_line(cfg, &store, &chat.session, &line).await
        {
            println!("{text}");
            continue;
        }
        if !literal_now && line.starts_with('/') {
            match tool_command(&mut chat, &mut agent, effort, show_reasoning, &line).await? {
                LineNext::NotMine => {}
                LineNext::Done => continue,
                LineNext::Turn(text) => {
                    literal = true;
                    next = Some(text);
                    continue;
                }
            }
        }
        let command = if literal_now {
            None
        } else {
            chat_command(&line)
        };
        match command {
            Some(ChatCommand::Undo) | Some(ChatCommand::Retry) => {
                let retry = chat_command(&line) == Some(ChatCommand::Retry);
                let removed = store
                    .lock()
                    .map_err(|_| anyhow!("session store poisoned"))?
                    .undo_last_turn(&chat.session)?;
                let Some(text) = removed else {
                    eprintln!("{}", style.dim("nothing to undo in this session"));
                    continue;
                };
                agent.set_history(load_history(&store, &chat.session)?.unwrap_or_default());
                if retry {
                    eprintln!("{}", style.dim(&format!("retrying: {}", preview(&text))));
                    line = text;
                } else {
                    eprintln!(
                        "{}",
                        style.dim(&format!(
                            "removed your last message and its reply: {}",
                            preview(&text)
                        ))
                    );
                    continue;
                }
            }
            Some(ChatCommand::New) => {
                if std::mem::take(&mut talked) {
                    hooks::session_end(cfg, &chat.session).await;
                }
                // The conversation's helpers stop with it.
                board.close_now(&chat.session);
                chat.session = fresh_session(&store);
                board.open(&chat.session);
                ensure_session(&store, &chat.session, &chat.model, cfg)?;
                agent = chat.agent();
                if let Some(e) = effort {
                    agent.set_reasoning(e);
                }
                eprintln!("{}", style.dim(&format!("new session {}", chat.session)));
                continue;
            }
            Some(ChatCommand::Sessions) | Some(ChatCommand::Resume(None)) => {
                let found = sessions_cmd::terminal_list(
                    &*store
                        .lock()
                        .map_err(|_| anyhow!("session store poisoned"))?,
                    20,
                )?;
                last_list = found.iter().map(|s| s.id.clone()).collect();
                if found.is_empty() {
                    eprintln!("{}", style.dim("no sessions yet"));
                } else {
                    println!("{}", sessions_cmd::numbered(&found, Some(&chat.session)));
                    eprintln!(
                        "{}",
                        style.dim("/resume <n> continues one (an id or a title works too)")
                    );
                }
                continue;
            }
            // `/inbox 412` with a conversation to open goes on below, as
            // `/resume` does; everything else is said here.
            Some(ChatCommand::Inbox(arg))
                if !arg.as_deref().is_some_and(|a| {
                    store
                        .lock()
                        .ok()
                        .and_then(|s| crate::inbox_cmd::conversation(&s, a))
                        .is_some()
                }) =>
            {
                let store = store
                    .lock()
                    .map_err(|_| anyhow!("session store poisoned"))?;
                let tz = crate::inbox_cmd::zone(cfg);
                let arg = arg.as_deref().unwrap_or("");
                // A single number with no conversation kept: the result itself.
                let said = match crate::inbox_cmd::open(&store, arg) {
                    Ok(item) if crate::inbox_cmd::parse_id(arg).is_ok() => {
                        Ok(crate::inbox_cmd::show_text(&item, tz))
                    }
                    _ => crate::inbox_cmd::chat_command(&store, tz, arg),
                };
                match said {
                    Ok(text) => println!("{text}"),
                    Err(why) => eprintln!("{}", style.bad(&visible(&why))),
                }
                continue;
            }
            Some(ChatCommand::Resume(Some(_)))
            | Some(ChatCommand::Branch(_))
            | Some(ChatCommand::Inbox(_)) => {
                let target = {
                    let store = store
                        .lock()
                        .map_err(|_| anyhow!("session store poisoned"))?;
                    // `/resume 2` before any `/sessions`: the list it would show.
                    if last_list.is_empty() {
                        last_list = sessions_cmd::terminal_list(&store, 20)?
                            .into_iter()
                            .map(|s| s.id)
                            .collect();
                    }
                    match chat_command(&line) {
                        // The guard above saw a conversation to open.
                        Some(ChatCommand::Inbox(Some(n))) => crate::inbox_cmd::open(&store, &n)
                            .and_then(|item| {
                                item.run
                                    .session_id
                                    .ok_or_else(|| "that result kept no conversation".to_string())
                            })
                            .map(|id| (id, None)),
                        Some(ChatCommand::Resume(Some(name))) => sessions_cmd::pick(
                            &store,
                            &name,
                            &oscar_state::SessionQuery::default(),
                            &last_list,
                        )
                        .map(|id| (id, None)),
                        Some(ChatCommand::Branch(title)) => {
                            let id = sessions_cmd::fresh_id(&store, "s-");
                            let title = title
                                .as_deref()
                                .and_then(sessions_cmd::clean_title)
                                .or_else(|| {
                                    store
                                        .session_title(&chat.session)
                                        .ok()
                                        .flatten()
                                        .map(|t| format!("{t} (branch)"))
                                });
                            match store.branch_session(&chat.session, &id, title.as_deref())? {
                                Some(copied) => Ok((id, Some(copied))),
                                None => Err("this session is not stored yet".to_string()),
                            }
                        }
                        _ => unreachable!("matched above"),
                    }
                };
                let (id, branched) = match target {
                    Ok(found) => found,
                    Err(why) => {
                        eprintln!("{}", style.bad(&visible(&why)));
                        continue;
                    }
                };
                if id == chat.session {
                    eprintln!("{}", style.dim("already in that session"));
                    continue;
                }
                if std::mem::take(&mut talked) {
                    hooks::session_end(cfg, &chat.session).await;
                }
                board.close_now(&chat.session);
                board.open(&id);
                let from = std::mem::replace(&mut chat.session, id);
                agent = chat.agent();
                agent.set_history(load_history(&store, &chat.session)?.unwrap_or_default());
                crate::idle_compact::arm(&mut agent, cfg, &store, &chat.session);
                if let Some(e) = effort {
                    agent.set_reasoning(e);
                }
                let label = store
                    .lock()
                    .ok()
                    .and_then(|s| s.session_info(&chat.session).ok().flatten())
                    .map(|s| s.label(60))
                    .unwrap_or_default();
                let note = match branched {
                    Some(copied) => format!(
                        "branched {from} into {} ({copied} messages copied); you are in the branch now",
                        chat.session
                    ),
                    None => format!("resumed {}: {}", chat.session, visible_inline(&label)),
                };
                eprintln!("{}", style.dim(&note));
                if branched.is_none()
                    && let Some(text) = recap(agent.history(), style)
                {
                    eprintln!("{text}");
                }
                continue;
            }
            Some(ChatCommand::Rewind(arg)) => {
                let n = match sessions_cmd::rewind_count(arg.as_deref()) {
                    Ok(n) => n,
                    Err(why) => {
                        eprintln!("{}", style.bad(&why));
                        continue;
                    }
                };
                let removed = store
                    .lock()
                    .map_err(|_| anyhow!("session store poisoned"))?
                    .rewind(&chat.session, n)?;
                agent.set_history(load_history(&store, &chat.session)?.unwrap_or_default());
                eprintln!("{}", style.dim(&sessions_cmd::rewind_note(&removed)));
                continue;
            }
            Some(ChatCommand::Refine) => {
                eprintln!(
                    "{}",
                    style.dim("reviewing this conversation for memories and skills…")
                );
                let history = load_history(&store, &chat.session)?.unwrap_or_default();
                let busy = crate::term_status::busy();
                let text = reviewer(cfg, chat.provider.clone(), &chat.model)
                    .refine(&chat.session, &history, "/")
                    .await;
                drop(busy);
                println!("{}", visible(&text));
                continue;
            }
            Some(ChatCommand::Compress(focus)) => {
                eprintln!("{}", style.dim("compressing the conversation…"));
                let busy = crate::term_status::busy();
                let report = agent.compress_now(focus.as_deref(), None).await;
                drop(busy);
                if report.usage != oscar_core::Usage::default() {
                    record_turn(&store, &chat.session, &chat.model, report.usage);
                }
                eprintln!("{}", style.dim(&tuning::compress_note(&report)));
                continue;
            }
            Some(ChatCommand::Reasoning(arg)) => {
                let text = match tuning::parse_reasoning(arg.as_deref()) {
                    Err(why) => why,
                    Ok(tuning::ReasoningCommand::Status) => {
                        tuning::reasoning_status(agent.call_settings().reasoning, show_reasoning)
                    }
                    Ok(tuning::ReasoningCommand::Show(show)) => {
                        show_reasoning = show;
                        format!(
                            "reasoning {} from the next reply",
                            if show { "shown" } else { "hidden" }
                        )
                    }
                    Ok(tuning::ReasoningCommand::Default) => {
                        let configured = tuning::Tuning::load(cfg, &chat.model).reasoning;
                        effort = None;
                        agent.set_reasoning(configured);
                        tuning::reasoning_status(configured, show_reasoning)
                    }
                    Ok(tuning::ReasoningCommand::Effort(e)) => {
                        effort = Some(e);
                        agent.set_reasoning(e);
                        tuning::reasoning_status(e, show_reasoning)
                    }
                    Ok(tuning::ReasoningCommand::Save(e)) => {
                        effort = Some(Some(e));
                        agent.set_reasoning(Some(e));
                        tuning::saved_note(e, show_reasoning, tuning::save_reasoning(&cfg.home, e))
                    }
                };
                eprintln!("{}", style.dim(&visible(&text)));
                continue;
            }
            Some(ChatCommand::Fast(arg)) => {
                let target = chat.now().settings.target().ok();
                let (on, text) = tuning::fast_command(
                    arg.as_deref(),
                    agent.call_settings().fast,
                    target.as_ref(),
                );
                chat.fast = Some(on);
                agent.set_fast(on);
                eprintln!("{}", style.dim(&visible(&text)));
                continue;
            }
            Some(ChatCommand::Model(arg)) => {
                let args = match crate::model_switch::parse_args(arg.as_deref().unwrap_or("")) {
                    Ok(args) => args,
                    Err(why) => {
                        eprintln!(
                            "{} {}",
                            style.bad("model not switched:"),
                            visible_inline(&why)
                        );
                        continue;
                    }
                };
                if args.is_bare() {
                    // A numbered list; `/model <n>` picks from it.
                    let current = chat.now().settings.clone();
                    let choices = crate::model_switch::choices(cfg, &current, 60).await;
                    chat.listed = choices.iter().map(|(s, _)| s.clone()).collect();
                    if let Some(e) = args.reasoning {
                        effort = Some(Some(e));
                        agent.set_reasoning(Some(e));
                    }
                    eprintln!(
                        "{} {}\n{}",
                        style.dim("model"),
                        visible_inline(&format!("{} · {}", chat.provider_label(), chat.model)),
                        visible(&crate::model_switch::numbered(&choices, "/"))
                    );
                    continue;
                }
                let before = chat.now().settings.clone();
                match switch_line_model(&mut chat, &mut agent, &mut effort, &store, &args).await {
                    Ok(switch) => {
                        // A switch that did not take is not saved either.
                        let saved = switch
                            .global
                            .then(|| crate::model_switch::save_global(&cfg.home, &switch));
                        // `/model` again ends a `/model --once` early: this
                        // is the chat's model now.
                        chat.model_back = None;
                        eprintln!(
                            "{}",
                            style.dim(&visible_inline(&crate::model_switch::switched_note(
                                &switch,
                                saved.as_ref(),
                                "for this chat"
                            )))
                        );
                        // Onto Claude Code: how it signs in (a key, not the
                        // subscription), as a chat that starts on it says.
                        if let Some(note) =
                            crate::claude_code_notes::switch_note(&before, &switch.settings)
                        {
                            chat.note(&note);
                        }
                    }
                    Err(why) => eprintln!(
                        "{} {}",
                        style.bad("model not switched:"),
                        visible_inline(&why)
                    ),
                }
                continue;
            }
            None => {}
        }
        if !literal_now && let Some(arg) = rollback_arg(&line) {
            // Restoring is a write: it asks through the same approver as
            // the model's calls.
            let approver = line_approver(&chat.approve, cfg, &chat.session);
            println!(
                "{}",
                visible(&rollback::command(cfg, approver.as_ref(), arg, "/").await)
            );
            continue;
        }
        // Commands that work any time; with no turn running, the ones that
        // add to a turn start one.
        let (word, rest) = if literal_now {
            (String::new(), String::new())
        } else {
            line.split_once(char::is_whitespace)
                .map(|(w, r)| (w.to_string(), r.trim().to_string()))
                .unwrap_or((line.clone(), String::new()))
        };
        match word.as_str() {
            "" => {}
            "/stop" => {
                chat.note("nothing is running");
                continue;
            }
            "/usage" | "/cost" => {
                let text = crate::usage_cmd::chat_report(
                    &cfg.home,
                    &chat.now().settings,
                    &store,
                    &chat.session,
                    Some(agent.context_estimate()),
                )
                .await;
                println!("{}", visible(&text));
                continue;
            }
            "/queue" if rest.is_empty() || rest == "clear" || rest == "run" => {
                match rest.as_str() {
                    "clear" => {
                        let n = chat.queue.clear();
                        chat.note(&format!("dropped {n} queued message(s)"));
                    }
                    "run" => next = chat.queue.pop(),
                    _ => chat.note(&chat.queue.listing()),
                }
                continue;
            }
            "/queue" | "/steer" if !rest.is_empty() => line = rest.clone(),
            "/btw" if !rest.is_empty() => {
                chat.side_question(&rest);
                continue;
            }
            // The clipboard's image goes with the next message.
            "/paste" => {
                match clipboard::attach(cfg).await {
                    Ok((image, label)) => {
                        pending_images.push(image);
                        chat.note(&format!("attached {label}; it goes with your next message"));
                    }
                    Err(e) => chat.note(&format!("nothing attached: {e}")),
                }
                continue;
            }
            // The next message, written in $EDITOR; it comes back to the
            // prompt to read over and send.
            "/prompt" => {
                if !crate::line_input::editing() {
                    chat.note("/prompt needs a terminal");
                    continue;
                }
                let paused = input.pause();
                let (draft, dir) = (rest.clone(), cfg.home.join("tmp"));
                let edited = tokio::task::spawn_blocking(move || {
                    ext_editor::edit(&draft, &dir, &ext_editor::from_env())
                })
                .await;
                drop(paused);
                match edited {
                    Ok(Ok(text)) => input.prefill(text),
                    Ok(Err(e)) => chat.note(&e),
                    Err(e) => chat.note(&format!("the editor did not finish: {e}")),
                }
                continue;
            }
            // A source becomes a skill proposal.
            "/learn" => {
                chat.note("learning from it… (this takes a few model calls)");
                let busy = crate::term_status::busy();
                let outcome = crate::learn_cmd::learn(
                    cfg,
                    chat.provider.clone(),
                    &chat.model,
                    &rest,
                    crate::learn_cmd::Place::Terminal,
                    "/",
                    false,
                )
                .await;
                drop(busy);
                record_turn(&store, &chat.session, &chat.model, outcome.usage);
                println!("{}", visible(&outcome.text));
                continue;
            }
            // An independent reviewer of the recent work, in the background.
            "/review" => {
                let history = load_history(&store, &chat.session)?.unwrap_or_default();
                let created = store
                    .lock()
                    .ok()
                    .and_then(|s| s.session_info(&chat.session).ok().flatten())
                    .map(|i| i.created_at);
                let focus = (!rest.is_empty()).then_some(rest.as_str());
                chat.note(&crate::review_cmd::start(
                    cfg,
                    chat.provider.clone(),
                    &chat.model,
                    &chat.session,
                    &history,
                    created.as_deref(),
                    focus,
                    toolsets::Surface::Cli,
                    "/",
                ));
                continue;
            }
            "/goal" => {
                let start = matches!(live::parse_goal(&rest), live::GoalCommand::Set(_));
                chat.command_anytime(&word, &rest);
                if start {
                    next = Some(live::goal_start_prompt(&rest));
                }
                continue;
            }
            w if chat.command_anytime(w, &rest) => continue,
            _ => {}
        }
        // A bundle stands for its skills typed as commands.
        match crate::skill_bundles::expand(&cfg.home, &crate::library(cfg), &line, '/') {
            Some(Ok((expanded, notes))) => {
                for note in notes {
                    chat.note(&note);
                }
                line = expanded;
            }
            Some(Err(text)) => {
                println!("{}", visible(&text));
                continue;
            }
            None => {}
        }
        // A skill as a command: its text goes with the prompt.
        let mut skill_context = None;
        if !literal_now && line.starts_with('/') {
            let builtin = |n: &str| oscar_tui::complete::is_command(&format!("/{n}"));
            if let Some((names, rest)) = live::split_skills(&line, '/', &chat.skills, builtin) {
                match live::skill_context(cfg, &names, toolsets::Surface::Cli).await {
                    Ok(text) => {
                        crate::skill_setup::record_env(&chat.session, &crate::library(cfg), &names);
                        chat.note(&format!("skill loaded for this turn: {}", names.join(", ")));
                        skill_context = Some(text);
                        line = live::skill_prompt(&names, &rest);
                    }
                    Err(e) => {
                        eprintln!("{} {}", style.bad("skill not loaded:"), visible_inline(&e));
                        continue;
                    }
                }
            } else {
                match slash_command(&line, cfg, &store, &chat.session) {
                    Ok(Some(output)) => println!("{output}"),
                    Ok(None) => eprintln!(
                        "{}",
                        crate::tui_chat::unknown_command(
                            &line,
                            &chat.skills,
                            &crate::quick_cmds::listing(cfg)
                        )
                    ),
                    Err(e) => eprintln!("command failed: {e}"),
                }
                continue;
            }
        }
        let line = line.as_str();
        // `@path` references: their text goes to the model with the message;
        // the transcript keeps the message as typed.
        let refs = file_refs::expand(cfg, line).await;
        for note in &refs.notes {
            eprintln!("{}", style.dim(&visible_inline(note)));
        }
        // Skills, `@path` files and background-process reports not yet
        // handed over go with the message.
        let shared_now = (!shared.is_empty()).then(|| std::mem::take(&mut shared).join("\n\n"));
        let context: Vec<String> = [
            shared_now,
            skill_context,
            refs.context,
            process_notify::pending_context(&chat.session),
        ]
        .into_iter()
        .flatten()
        .collect();
        let context = (!context.is_empty()).then(|| context.join("\n\n"));
        talked = true;
        crate::term_status::set(crate::term_status::State::Working);
        let (tx, printer) = spawn_printer(style, show_reasoning, chat.tool_detail);
        // The turn runs while lines are still read: they redirect, queue
        // or steer it as configured; `/stop` ends it.
        let mut stopped = false;
        let outcome = {
            let mut images = std::mem::take(&mut pending_images);
            images.extend(media::pasted(line, cfg));
            keep_warm.disarm();
            let turn = agent.run_with_context(line, context.as_deref(), images, Some(tx));
            tokio::pin!(turn);
            let mut reading = interactive;
            loop {
                tokio::select! {
                    result = &mut turn => break result,
                    typed = input.next(), if reading => match typed {
                        None => {
                            // Input closed mid-turn: finish this turn, then leave.
                            reading = false;
                        }
                        Some(typed) => {
                            if let Typed::Stop = chat.typed(&typed) {
                                stopped = chat.control.stop();
                                chat.note("stopping…");
                            }
                        }
                    },
                }
            }
        };
        let mut finished = false;
        let repeat_turn = chat.repeat_turn.take();
        // What the terminal is told once nothing more runs by itself: done,
        // error, or idle after a stop.
        let after = match &outcome {
            _ if stopped => crate::term_status::State::Idle,
            Ok(_) => crate::term_status::State::Done,
            Err(oscar_core::AgentError::Stopped) => crate::term_status::State::Idle,
            Err(_) => crate::term_status::State::Error,
        };
        match outcome {
            Ok(out) => {
                finished = true;
                // A loop's run: `--until` and self-pacing read its reply.
                if let Some(kind) = repeat_turn
                    && let Some(note) =
                        chat.repeats
                            .after_run(kind, &out.text, std::time::Instant::now())
                {
                    chat.note(&note);
                }
                let tokens = out.usage.prompt_tokens + out.usage.completion_tokens;
                let cost = record_turn(&store, &chat.session, &chat.model, out.usage);
                if let Ok((mut view, stats)) = printer.await {
                    // The footer: time, files, commands (`footer = off`:
                    // the tokens only).
                    let footer = if chat.prefs.footer && out.turns > 0 {
                        stats.footer(tokens, cost)
                    } else {
                        match cost {
                            Some(c) if c > 0.0 => {
                                format!("[{tokens} tokens, {}]", oscar_core::format_usd(c))
                            }
                            _ => format!("[{tokens} tokens]"),
                        }
                    };
                    view.finish(&footer);
                    if out.turns > 0 && stats.unverified_edit(&out.text) {
                        eprintln!("{}", style.dim(crate::turn_footer::NO_CHANGE_NOTE));
                    }
                    let event = crate::chat_prefs::Event::TurnDone(stats.elapsed());
                    if crate::chat_prefs::should_notify(&chat.prefs, event, None) {
                        eprint!(
                            "{}",
                            crate::chat_prefs::notification(chat.prefs.notify, "Oscar finished")
                        );
                    }
                }
                let notify: learning::Notify = Arc::new(move |note: learning::Note| {
                    eprintln!("{}", style.dim(&note.with_typed_choice("/")));
                });
                reviewer(cfg, chat.provider.clone(), &chat.model).after_turn(
                    &chat.session,
                    out.messages,
                    toolsets::offers(cfg, toolsets::Surface::Cli, learning::SKILL_TOOL),
                    Some(notify),
                );
                if let Some(minutes) = crate::keep_warm::minutes(chat.now())
                    && let Some(request) = agent.warm_request()
                {
                    keep_warm.arm(
                        minutes,
                        chat.provider.clone(),
                        request,
                        chat.model.clone(),
                        store.clone(),
                        chat.session.clone(),
                        Arc::new(move |text: String| eprintln!("{}", style.dim(&text))),
                    );
                }
                titles::after_turn(
                    cfg,
                    chat.provider.clone(),
                    &chat.model,
                    &store,
                    &chat.session,
                    None,
                );
            }
            Err(oscar_core::AgentError::Stopped) => {
                if let Ok((mut view, _)) = printer.await {
                    view.finish("");
                }
                eprintln!("{}", style.dim("stopped"));
            }
            Err(e) => {
                if let Ok((mut view, _)) = printer.await {
                    view.finish("");
                }
                eprintln!("{} {e}", style.bad("error:"));
            }
        }
        // A `/model --once` or `/moa` turn ended (or stopped): back on the
        // model the chat ran on.
        if let Some(back) = chat.model_back.take() {
            chat.provider = back.provider;
            chat.model = back.model;
            chat.switched = back.switched;
            agent = chat.agent();
            agent.set_history(load_history(&store, &chat.session)?.unwrap_or_default());
            if let Some(e) = effort {
                agent.set_reasoning(e);
            }
            chat.note(&format!(
                "back on {} · {}",
                chat.provider_label(),
                chat.model
            ));
        }
        // What comes next: what the turn did not take, then the queue, then
        // the goal. After a stop nothing runs by itself.
        let leftover = chat.control.take_leftover();
        if stopped {
            if let Some(text) = leftover {
                chat.queue.push(&text);
            }
            if let Some(goal) = chat.goal.as_mut() {
                goal.paused = true;
            }
            if !chat.queue.is_empty() {
                chat.note(&format!(
                    "{} queued message(s) wait: /queue run sends the next, /queue clear drops them",
                    chat.queue.len()
                ));
            }
        } else if leftover.is_some() {
            next = leftover;
        } else if let Some(queued) = chat.queue.pop() {
            eprintln!("\n{} {}", style.you(), visible(&queued));
            next = Some(queued);
        } else if finished && chat.goal.as_ref().is_some_and(|g| !g.paused) {
            next = goal_step(&mut chat, &agent).await;
        }
        // A turn that runs next keeps the terminal at `working`.
        if next.is_none() {
            crate::term_status::set(after);
        }
    }
    // Leaving: the terminal shows a plain program again, before the
    // reviews and the title are waited for.
    crate::term_status::clear();
    // The goal and the repeats stay with the session for next time.
    chat.standing.sync(
        &store,
        &chat.session,
        &mut chat.goal,
        &mut chat.repeats,
        "/",
    );
    chat.standing
        .flush(&store, chat.goal.as_ref(), &chat.repeats);
    if talked {
        hooks::session_end(cfg, &chat.session).await;
    }
    chat.bg.stop_all();
    // Background helpers stop with the chat.
    board.close(&chat.session).await;
    // Let a running review, the title and the memory provider finish
    // before exiting.
    titles::settle(std::time::Duration::from_secs(15)).await;
    learning::settle(std::time::Duration::from_secs(60)).await;
    agent
        .settle_memory(std::time::Duration::from_secs(10))
        .await;
    backends::shutdown().await;
    Ok(())
}

/// A shell-mode command, while lines are still read: `/stop` stops it
/// (`None`), anything else waits in the queue for after it.
async fn run_shell(
    chat: &mut Line<'_>,
    input: &crate::line_input::Hub,
    interactive: bool,
    command: &str,
) -> Option<shell_mode::Outcome> {
    let run = shell_mode::run(chat.cfg, command);
    tokio::pin!(run);
    let mut reading = interactive;
    loop {
        tokio::select! {
            outcome = &mut run => return Some(outcome),
            typed = input.next(), if reading => match typed {
                None => reading = false,
                Some(typed) if typed.trim() == "/stop" => return None,
                Some(typed) if typed.trim().is_empty() => {}
                Some(typed) => {
                    let n = chat.queue.push(typed.trim());
                    chat.note(&format!("this waits for your command to finish ({n} waiting)"));
                }
            },
        }
    }
}

/// The printer of a turn, and what the turn did (for the footer), once its
/// events are over.
type Printed = tokio::task::JoinHandle<(
    style::ChatPrinter<std::io::Stdout, std::io::Stderr>,
    crate::turn_footer::TurnStats,
)>;

/// Print a turn's events as they come (as `/verbose` says), counting what
/// it did for the footer; the printer and the count come back when the
/// sender is dropped.
fn spawn_printer(
    style: style::Style,
    show_reasoning: bool,
    detail: oscar_tui::ToolDetail,
) -> (tokio::sync::mpsc::UnboundedSender<AgentEvent>, Printed) {
    use oscar_tui::ToolDetail;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<AgentEvent>();
    let printer = tokio::spawn(async move {
        let mut view = style::ChatPrinter::new(style, std::io::stdout(), std::io::stderr());
        let mut stats = crate::turn_footer::TurnStats::start();
        while let Some(ev) = rx.recv().await {
            stats.observe(&ev);
            match ev {
                AgentEvent::Delta { text } => view.delta(&text),
                AgentEvent::Reasoning { text } if show_reasoning => view.reasoning(&text),
                AgentEvent::ToolCall { .. } | AgentEvent::ToolRejected { .. }
                    if detail == ToolDetail::Off => {}
                AgentEvent::ToolCall { name, summary, .. } => view.tool_call(&name, &summary),
                AgentEvent::ToolRejected { name, code } => view.tool_rejected(&name, &code),
                // `/verbose full`: the start of each call's output too.
                AgentEvent::ToolOutput { output, .. } if detail == ToolDetail::Full => {
                    let lines: Vec<&str> = output.lines().take(20).collect();
                    if !lines.is_empty() {
                        view.notice(&format!("│ {}", lines.join("\n│ ")));
                    }
                }
                AgentEvent::ProviderNotice { message } => view.notice(&message),
                AgentEvent::Redirected { cut, .. } => view.notice(if cut {
                    "↪ redirected: the reply was cut off for your message"
                } else {
                    "↪ redirected: reading your message"
                }),
                AgentEvent::Steered { .. } => view.notice("↪ your message joined the turn"),
                other => {
                    if let Some(note) = tuning::event_note(&other) {
                        view.notice(&note);
                    }
                }
            }
        }
        (view, stats)
    });
    (tx, printer)
}

/// What a tool command left to do.
enum LineNext {
    /// Not one of them.
    NotMine,
    /// Handled.
    Done,
    /// Send this as the next message.
    Turn(String),
}

/// The chat's tool commands in the line chat (`/status`, `/context`,
/// `/tools`, `/copy`, `/diff`, `/init`, `/plan`, `/reload`, `/verbose`,
/// `/queue` editing, `/compress here|--preview`, `/rollback diff|N file…|
/// --all`, quick commands), sharing their logic with the full-screen chat.
async fn tool_command(
    chat: &mut Line<'_>,
    agent: &mut ChatAgent,
    effort: Option<Option<oscar_core::ReasoningEffort>>,
    show_reasoning: bool,
    line: &str,
) -> Result<LineNext> {
    use crate::slash_cmds as sc;
    let (name, rest) = line
        .split_once(char::is_whitespace)
        .map(|(n, r)| (n, r.trim()))
        .unwrap_or((line, ""));
    let cfg = chat.cfg;
    let style = chat.style;
    // A rebuilt agent keeps the conversation and the effort.
    let rebuild = |chat: &Line<'_>, agent: &mut ChatAgent| -> Result<()> {
        *agent = chat.agent();
        agent.set_history(load_history(&chat.store, &chat.session)?.unwrap_or_default());
        if let Some(e) = effort {
            agent.set_reasoning(e);
        }
        Ok(())
    };
    match name {
        "/queue" => match sc::parse_queue(rest) {
            Err(why) => chat.note(&why),
            Ok(sc::QueueCommand::List) => chat.note(&chat.queue.listing()),
            Ok(sc::QueueCommand::Run) => {
                return Ok(match chat.queue.pop() {
                    Some(text) => LineNext::Turn(text),
                    None => {
                        chat.note("Nothing is queued.");
                        LineNext::Done
                    }
                });
            }
            Ok(sc::QueueCommand::Add(text)) => return Ok(LineNext::Turn(text)),
            Ok(edit) => {
                let text = sc::edit_queue(&mut chat.queue, &edit);
                chat.note(&text);
            }
        },
        "/compress" => match sc::parse_compress(rest) {
            Err(why) => chat.note(&why),
            Ok(args) if args.preview => {
                let preview = agent.compress_preview(args.keep);
                chat.note(&sc::preview_text(preview.as_ref(), args.keep));
            }
            Ok(args) => {
                chat.note("compressing the conversation…");
                let busy = crate::term_status::busy();
                let report = agent
                    .compress_keeping(args.focus.as_deref(), args.keep, None)
                    .await;
                drop(busy);
                if report.usage != oscar_core::Usage::default() {
                    record_turn(&chat.store, &chat.session, &chat.model, report.usage);
                }
                chat.note(&tuning::compress_note(&report));
            }
        },
        "/rollback" => match sc::parse_rollback(rest) {
            Err(why) => chat.note(&why),
            Ok(sc::RollbackCommand::List) => {
                println!("{}", visible(&crate::rollback::list_text(cfg, "/")))
            }
            Ok(sc::RollbackCommand::Diff(which)) => {
                println!("{}", visible(&sc::rollback_diff(cfg, &which)))
            }
            Ok(command) => line_rollback(chat, agent, effort, command).await?,
        },
        "/status" => {
            let (p, c, cached, cost) = chat
                .store
                .lock()
                .ok()
                .and_then(|s| s.usage_totals(&chat.session).ok())
                .map(|(p, c, cached, cost, _)| (p, c, cached, cost))
                .unwrap_or_default();
            let (store, session) = (chat.store.clone(), chat.session.clone());
            let lock = store.lock().ok();
            let messages = lock
                .as_ref()
                .and_then(|s| s.message_count(&session).ok())
                .unwrap_or(0) as usize;
            let title = lock
                .as_ref()
                .and_then(|s| s.session_title(&session).ok().flatten());
            drop(lock);
            let (estimate, window) = agent.context_estimate();
            println!(
                "{}",
                visible(&sc::status_text(&sc::StatusFacts {
                    provider: chat.provider_label(),
                    model: chat.model.clone(),
                    session: chat.session.clone(),
                    title,
                    approvals: live::mode_name(chat.approve.get()).to_string(),
                    sandbox: format!("{:?}", cfg.sandbox).to_lowercase(),
                    busy_mode: chat.busy.id().to_string(),
                    context: tuning::context_label(estimate, window),
                    tokens: (p, c, cached),
                    cost,
                    workspace: cfg.workspace.display().to_string(),
                    branch: sc::git_branch(&cfg.workspace),
                    messages,
                    goal: chat.goal.as_ref().map(|g| g.status()),
                    repeats: chat.repeats.badge(),
                    reasoning: agent.call_settings().reasoning.map(|e| e.to_string()),
                }))
            );
        }
        "/context" => {
            let parts = agent.context_parts();
            println!(
                "{}",
                visible(&sc::context_text(cfg, &chat.model, &parts, agent.history()))
            );
        }
        "/tools" => {
            let (text, changed) = sc::tools_command(&chat.session, rest, &agent.tool_names(), "/");
            println!("{}", visible(&text));
            if changed {
                rebuild(chat, agent)?;
            }
        }
        "/copy" => {
            let replies = sc::replies(agent.history());
            let n = rest.parse::<usize>().ok().filter(|n| *n > 0).unwrap_or(1);
            match replies.iter().rev().nth(n - 1) {
                None => chat.note("No reply to copy yet."),
                Some(text) => match sc::copy_text(text) {
                    Ok(sc::Copied::Tool(tool)) => {
                        chat.note(&format!("copied the reply to the clipboard ({tool})"))
                    }
                    Ok(sc::Copied::Osc52(sequence)) => {
                        eprint!("{sequence}");
                        chat.note("sent the reply to the terminal's clipboard (OSC 52)");
                    }
                    Err(e) => chat.note(&format!("not copied: {e}")),
                },
            }
        }
        "/diff" => {
            let since = chat
                .store
                .lock()
                .ok()
                .and_then(|s| s.session_info(&chat.session).ok().flatten())
                .map(|i| i.created_at);
            println!(
                "{}",
                visible(&sc::diff_text(cfg, since.as_deref(), rest).await)
            );
        }
        "/init" => {
            chat.note("Oscar reads the repository, then writes AGENTS.md (the write asks like any write).");
            return Ok(LineNext::Turn(sc::init_prompt(cfg, rest)));
        }
        "/plan" if rest.is_empty() => {
            chat.note("usage: /plan <task>: a plan only, with read-only tools; then it asks whether to carry it out.")
        }
        "/plan" => {
            chat.note("planning with read-only tools: nothing is changed or run");
            crate::term_status::set(crate::term_status::State::Working);
            let (tx, printer) = spawn_printer(style, show_reasoning, chat.tool_detail);
            let result = sc::run_plan(
                cfg,
                chat.provider.clone(),
                &chat.model,
                &chat.store,
                &chat.session,
                agent.history().to_vec(),
                rest,
                toolsets::Surface::Cli,
                Some(tx),
                Some(chat.control.clone()),
            )
            .await;
            let printed = printer.await.ok();
            agent.set_history(load_history(&chat.store, &chat.session)?.unwrap_or_default());
            match result {
                Ok((_, usage)) => {
                    let tokens = usage.prompt_tokens + usage.completion_tokens;
                    let cost = record_turn(&chat.store, &chat.session, &chat.model, usage);
                    if let Some((mut view, stats)) = printed {
                        view.finish(&stats.footer(tokens, cost));
                    }
                    // The plan is done; Oscar asks whether to carry it out.
                    crate::term_status::set(crate::term_status::State::Done);
                    let waiting = crate::term_status::blocked(crate::term_status::Kind::Question);
                    eprint!("{} ", style.ask("Carry out this plan now? [y/N]"));
                    let answer = tokio::task::spawn_blocking(crate::line_input::read_answer)
                        .await
                        .ok()
                        .flatten()
                        .unwrap_or_default();
                    drop(waiting);
                    if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                        return Ok(LineNext::Turn(sc::PLAN_GO.to_string()));
                    }
                    chat.note("not carried out; the plan stays in the conversation");
                }
                Err(e) => {
                    if let Some((mut view, _)) = printed {
                        view.finish("");
                    }
                    crate::term_status::set(match e {
                        oscar_core::AgentError::Stopped => crate::term_status::State::Idle,
                        _ => crate::term_status::State::Error,
                    });
                    eprintln!("{} {e}", style.bad("plan failed:"));
                }
            }
        }
        "/reload" => {
            chat.prefs = crate::chat_prefs::ChatPrefs::load(&cfg.home);
            chat.skills = live::skill_commands(cfg, Some(toolsets::Surface::Cli));
            chat.busy = live::busy_mode(cfg);
            let (_, problems) = crate::chat_prefs::load_skins(&cfg.home);
            rebuild(chat, agent)?;
            chat.note(&format!(
                "reloaded config.toml, skills ({}), quick commands and the context files; the \
                 provider, model, workspace and sandbox stay as they were",
                chat.skills.len()
            ));
            for problem in problems {
                chat.note(&problem);
            }
        }
        "/verbose" => {
            let level = if rest.is_empty() {
                Some(chat.tool_detail.next())
            } else {
                oscar_tui::ToolDetail::parse(rest)
            };
            match level {
                Some(level) => {
                    chat.tool_detail = level;
                    chat.note(&format!("tool activity: {}", level.id()));
                }
                None => chat.note("usage: /verbose [off|brief|normal|full]"),
            }
        }
        "/timestamps" => chat.note("timestamps are for the full-screen chat (`timestamps` in config.toml)"),
        "/pet" => chat.note("the pet lives in the full-screen chat (`pet` in config.toml)"),
        "/todo" => chat.note("the task list shows in the full-screen chat's dock; ask Oscar to show it here"),
        "/commands" => {
            let completer = oscar_tui::Completer {
                skills: chat.skills.clone(),
                quick: crate::quick_cmds::listing(cfg),
                ..Default::default()
            };
            for s in completer.palette() {
                println!("{:<34} {}", s.label, visible_inline(&s.help));
            }
        }
        _ => match crate::quick_cmds::find(cfg, name) {
            Some(quick) if rest.is_empty() => {
                eprintln!("{} {}", style.dim("$"), visible_inline(&quick.command));
                let approver = line_approver(&chat.approve, cfg, &chat.session);
                let (output, ok) = crate::quick_cmds::run(cfg, approver.as_ref(), &quick).await;
                if ok {
                    println!("{}", visible(&output));
                } else {
                    eprintln!("{}", style.bad(&visible(&output)));
                }
            }
            Some(quick) => chat.note(&format!("/{} takes nothing after its name", quick.name)),
            None => return Ok(LineNext::NotMine),
        },
    }
    Ok(LineNext::Done)
}

/// `/rollback N [file…]` or `--all` in the line chat: asked first, then
/// the restore through the approval gate, and the conversation rewound to
/// before that turn when you say so.
async fn line_rollback(
    chat: &mut Line<'_>,
    agent: &mut ChatAgent,
    effort: Option<Option<oscar_core::ReasoningEffort>>,
    command: crate::slash_cmds::RollbackCommand,
) -> Result<()> {
    use crate::slash_cmds as sc;
    let cfg = chat.cfg;
    let (args, rewind, question) = match command {
        sc::RollbackCommand::Restore { which, files } => match sc::checkpoint_time(cfg, &which) {
            Err(why) => {
                chat.note(&format!("Nothing restored: {why}."));
                return Ok(());
            }
            Ok((id, at)) => {
                let rewind = sc::exchanges_since(&chat.store, &chat.session, &at);
                let mut args = serde_json::json!({"action": "restore", "id": id});
                if !files.is_empty() {
                    args["files"] = serde_json::json!(files);
                }
                (
                    args,
                    rewind,
                    sc::rollback_question(&files, &which, rewind, false),
                )
            }
        },
        _ => {
            let since = chat
                .store
                .lock()
                .ok()
                .and_then(|s| s.session_info(&chat.session).ok().flatten())
                .map(|i| i.created_at)
                .unwrap_or_default();
            let found = sc::checkpoints_since(cfg, &since);
            let Some(oldest) = found.last() else {
                chat.note("No automatic checkpoint was made since this session started: nothing to put back.");
                return Ok(());
            };
            let rewind = sc::exchanges_since(&chat.store, &chat.session, &oldest.created_at);
            let ids: Vec<String> = found.iter().map(|c| c.id.clone()).collect();
            (
                serde_json::json!({"action": "restore", "ids": ids}),
                rewind,
                sc::rollback_question(&[], "", rewind, true),
            )
        }
    };
    let choices = if rewind > 0 {
        "[r] files and conversation · [f] files only · [n] neither"
    } else {
        "[y] yes · [n] no"
    };
    eprint!(
        "{} {} ",
        chat.style.ask(&visible_inline(&question)),
        chat.style.dim(choices)
    );
    let answer = tokio::task::spawn_blocking(crate::line_input::read_answer)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let take_back = match answer.as_str() {
        "r" if rewind > 0 => rewind,
        "f" | "y" | "yes" => 0,
        _ => {
            chat.note("nothing was put back");
            return Ok(());
        }
    };
    let approver = line_approver(&chat.approve, cfg, &chat.session);
    match crate::rollback::restore_with(cfg, approver.as_ref(), args).await {
        Err(text) => println!("{}", visible(&text)),
        Ok(text) => {
            println!("{}", visible(&text));
            if take_back > 0 {
                let removed = chat
                    .store
                    .lock()
                    .map_err(|_| anyhow!("session store poisoned"))?
                    .rewind(&chat.session, take_back)?;
                *agent = chat.agent();
                agent.set_history(load_history(&chat.store, &chat.session)?.unwrap_or_default());
                if let Some(e) = effort {
                    agent.set_reasoning(e);
                }
                chat.note(&sessions_cmd::rewind_note(&removed));
            }
        }
    }
    Ok(())
}

/// The last few exchanges of a resumed session, a line each (what you
/// asked, what Oscar answered), so you know where you left off. `None` for
/// a new session.
fn recap(messages: &[oscar_core::Message], style: style::Style) -> Option<String> {
    use oscar_core::Role;
    let mut exchanges: Vec<(String, Option<String>)> = Vec::new();
    for message in messages {
        match message.role {
            Role::User => exchanges.push((message.content.clone(), None)),
            Role::Assistant if !message.content.trim().is_empty() => {
                if let Some(last) = exchanges.last_mut() {
                    last.1 = Some(message.content.clone());
                }
            }
            _ => {}
        }
    }
    if exchanges.is_empty() {
        return None;
    }
    let skip = exchanges.len().saturating_sub(RECAP_EXCHANGES);
    let mut out = vec![style.dim(&format!(
        "where you left off ({} exchange{} in this session):",
        exchanges.len(),
        if exchanges.len() == 1 { "" } else { "s" }
    ))];
    for (asked, answered) in exchanges.into_iter().skip(skip) {
        out.push(format!(
            "  {} {}",
            style.you(),
            visible_inline(&live::preview(&asked, RECAP_CHARS))
        ));
        if let Some(answer) = answered {
            out.push(format!(
                "  {} {}",
                style.oscar(),
                visible_inline(&live::preview(&answer, RECAP_CHARS))
            ));
        }
    }
    Some(out.join("\n"))
}

/// Exchanges a resume recap shows, and characters per line.
const RECAP_EXCHANGES: usize = 3;
const RECAP_CHARS: usize = 160;

/// `/history`, `/version`, `/debug`, `/plugins`, `/toolsets`, `/config`,
/// `/skills`, `/update` (see `term_cmds`); what the full-screen chat alone
/// does is said so. `None`: not one of them.
async fn term_line(
    cfg: &Cfg,
    store: &Arc<Mutex<Store>>,
    session: &str,
    line: &str,
) -> Option<String> {
    use crate::term_cmds;
    let (word, rest) = line
        .split_once(char::is_whitespace)
        .map(|(a, b)| (a, b.trim()))
        .unwrap_or((line, ""));
    match word {
        "/focus" | "/statusbar" => Some(format!(
            "{word} is for the full-screen chat (`status_fields` in config.toml picks the status \
             line's fields there)."
        )),
        "/config" if term_cmds::wants_secret(rest).is_some() => Some(format!(
            "Secrets are not shown. `oscar config set {} -` in a terminal asks for it with the \
             input hidden; `/config NAME <value>` here saves it to credentials.env (kept out of \
             the input history).",
            visible_inline(rest)
        )),
        _ if term_cmds::is_async(line) => {
            term_cmds::command_async(line, cfg, crate::toolsets::Surface::Cli).await
        }
        _ => term_cmds::command(line, cfg, store, session, crate::toolsets::Surface::Cli),
    }
}

/// After a turn with a goal standing: ask the judge; the next turn toward
/// the goal, or `None` when it is reached, unclear, blocked or out of
/// budget.
async fn goal_step(chat: &mut Line<'_>, agent: &ChatAgent) -> Option<String> {
    let text = chat.goal.as_ref()?.judged_text();
    chat.note("checking the goal…");
    let verdict =
        oscar_core::side::judge_goal(chat.provider.as_ref(), &chat.model, &text, agent.history())
            .await;
    let verdict = match verdict {
        Ok((verdict, usage)) => {
            record_turn(&chat.store, &chat.session, &chat.model, usage);
            verdict
        }
        Err(e) => {
            if let Some(goal) = chat.goal.as_mut() {
                goal.paused = true;
            }
            chat.note(&format!(
                "the goal check failed ({e}); goal paused, /goal resume carries on"
            ));
            return None;
        }
    };
    let reason = if verdict.reason.is_empty() {
        String::new()
    } else {
        format!(": {}", verdict.reason)
    };
    let goal = chat.goal.as_mut()?;
    if verdict.done {
        chat.goal = None;
        chat.note(&format!("✓ goal reached{reason}"));
        return None;
    }
    if verdict.unclear {
        goal.paused = true;
        chat.note("the goal check could not tell; goal paused, /goal resume carries on");
        return None;
    }
    if verdict.blocked {
        goal.paused = true;
        chat.note(&format!(
            "⏸ goal paused, it cannot go on without you{reason}; answer, then /goal resume carries on"
        ));
        return None;
    }
    if let Some(why) = goal.over_budget() {
        goal.paused = true;
        chat.note(&format!(
            "goal not reached yet{reason}, and {why}; paused, /goal resume gives it a fresh budget"
        ));
        return None;
    }
    goal.turns += 1;
    let (turns, max) = (goal.turns, goal.max_turns);
    let prompt = oscar_core::side::goal_prompt(&text, &verdict);
    chat.note(&format!(
        "↻ goal not reached yet{reason}; carrying on ({turns}/{max})"
    ));
    Some(prompt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oscar_core::Message;

    #[test]
    fn a_resumed_session_recaps_its_last_exchanges() {
        assert!(recap(&[], style::Style::new(false)).is_none());
        let mut history = Vec::new();
        for i in 1..=5 {
            history.push(Message::user(format!("question {i}\nmore detail")));
            // A reply that called a tool first, then answered.
            history.push(Message::assistant("", Vec::new()));
            history.push(Message::tool_result("c1", "tool output"));
            history.push(Message::assistant(format!("answer {i}"), Vec::new()));
        }
        history.push(Message::user("x".repeat(400)));
        let text = recap(&history, style::Style::new(false)).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "where you left off (6 exchanges in this session):"
        );
        assert_eq!(lines[1], "  you › question 4…");
        assert_eq!(lines[2], "  oscar › answer 4");
        assert_eq!(lines[3], "  you › question 5…");
        assert_eq!(lines[4], "  oscar › answer 5");
        assert!(lines[5].starts_with("  you › xxx"));
        assert!(lines[5].chars().count() < 180, "shortened");
        assert_eq!(lines.len(), 6, "the last one has no answer yet");
        assert!(!text.contains("tool output"));
    }
}
