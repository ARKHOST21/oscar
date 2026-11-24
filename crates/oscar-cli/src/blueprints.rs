//! Automation blueprints: a small built-in catalogue of scheduled jobs
//! (a daily digest, inbox triage, a price watch, a news monitor, a
//! repository check, your own prompt on a schedule), filled in by answering
//! a few questions and turned into a scheduled job, which is shown and
//! created only when you confirm.
//!
//! - `/blueprint` (terminal chats) and `!blueprint` (chat gateways) list
//!   them; `… <name>` shows its questions; `… <name> key=value …` (or
//!   `key: value`, separated by `;` or new lines) fills them in and shows
//!   the job it would make; `… confirm` creates it, `… cancel` drops it. A
//!   job waits for its confirmation for [`PENDING_FOR`].
//! - The job goes through the same checks and limits as any other
//!   (`cron_max_jobs`, `cron_min_interval`, the prompt check) and runs
//!   unattended like every scheduled job: what needs approval follows
//!   `unattended_approve`.
//! - `/suggestions` proposes blueprints from your recent sessions, when
//!   `automation_suggestions = on` (off by default). It reads the sessions
//!   in this machine's store only, with plain rules: no model is asked and
//!   nothing is sent anywhere, and nothing is created.

use crate::Cfg;
use crate::connectors::Lookup;
use chrono::Utc;
use oscar_cron::Target;
use oscar_cron::ops::{self, Ctx, Spec};
use oscar_state::{JobSettings, Store};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long a shown job waits for its confirmation.
pub const PENDING_FOR: Duration = Duration::from_secs(15 * 60);
/// The longest answer taken.
const MAX_ANSWER: usize = 300;

/// One question of a blueprint.
pub struct Question {
    pub key: &'static str,
    pub ask: &'static str,
    /// `None`: it must be answered.
    pub default: Option<&'static str>,
    pub example: &'static str,
}

/// A blueprint: questions, and the job they fill in (`{key}` in the
/// templates is the answer).
pub struct Blueprint {
    pub id: &'static str,
    pub title: &'static str,
    pub about: &'static str,
    pub questions: &'static [Question],
    pub name: &'static str,
    pub schedule: &'static str,
    pub prompt: &'static str,
    /// The job's tool groups (`None`: the usual ones for jobs).
    pub toolsets: Option<&'static str>,
}

const WHEN_DAYS: Question = Question {
    key: "days",
    ask: "Which days?",
    default: Some("every day"),
    example: "weekdays",
};

/// The catalogue.
pub const CATALOGUE: &[Blueprint] = &[
    Blueprint {
        id: "daily-digest",
        title: "Daily digest",
        about: "A short morning digest of the news on topics you choose, with sources.",
        questions: &[
            Question {
                key: "topics",
                ask: "Which topics?",
                default: None,
                example: "AI research, Rust releases",
            },
            Question {
                key: "time",
                ask: "At what time?",
                default: Some("08:00"),
                example: "07:30",
            },
            WHEN_DAYS,
        ],
        name: "Daily digest: {topics}",
        schedule: "{days} at {time}",
        prompt: "Search the web for the most important news of the last 24 hours about: \
                 {topics}. Write a short digest: five to eight bullet points, one sentence \
                 each, every one with its source link. Leave out what you cannot verify, \
                 and say so when there is nothing new.",
        toolsets: Some("web"),
    },
    Blueprint {
        id: "inbox-triage",
        title: "Inbox triage",
        about: "Sorts your unread mail into what needs a reply today, what can wait, and \
                the rest; never replies, archives or deletes. Needs a mail connection \
                (for example an MCP server).",
        questions: &[
            Question {
                key: "source",
                ask: "Where is the mail (the tool or MCP server Oscar reads it with)?",
                default: None,
                example: "the gmail MCP server",
            },
            Question {
                key: "time",
                ask: "At what time?",
                default: Some("09:00"),
                example: "08:30",
            },
            Question {
                key: "days",
                ask: "Which days?",
                default: Some("weekdays"),
                example: "every day",
            },
        ],
        name: "Inbox triage",
        schedule: "{days} at {time}",
        prompt: "Go through the unread messages in {source}. Sort them into: needs a reply \
                 today, can wait, newsletters and notifications. List the first group with \
                 one line each (sender, subject, what they want), then the number of \
                 messages in the others. Do not reply to, archive, label or delete anything.",
        toolsets: Some("mcp,web"),
    },
    Blueprint {
        id: "price-watch",
        title: "Price watch",
        about: "Checks a product page and tells you when the price reaches your target; \
                quiet otherwise.",
        questions: &[
            Question {
                key: "url",
                ask: "The product page (an http(s) URL)?",
                default: None,
                example: "https://shop.example.com/item/123",
            },
            Question {
                key: "target",
                ask: "When should it tell you?",
                default: Some("the price drops"),
                example: "below 200 EUR",
            },
            Question {
                key: "every",
                ask: "How often to look?",
                default: Some("6h"),
                example: "12h",
            },
        ],
        name: "Price watch",
        schedule: "every {every}",
        prompt: "Fetch {url} with web_fetch and find the product's current price. If {target}, \
                 start your answer with \"PRICE ALERT:\" and give the price and the link. \
                 Otherwise answer exactly [SILENT].",
        toolsets: Some("web"),
    },
    Blueprint {
        id: "news-monitor",
        title: "News monitor",
        about: "Watches the web for something new about a subject; quiet when there is \
                nothing new.",
        questions: &[
            Question {
                key: "query",
                ask: "What should it watch for?",
                default: None,
                example: "\"oscar agent\" release",
            },
            Question {
                key: "every",
                ask: "How often to look?",
                default: Some("3h"),
                example: "1h",
            },
        ],
        name: "News: {query}",
        schedule: "every {every}",
        prompt: "Search the web for news about {query} published since the last check (the \
                 last {every}). Report only items that are new and relevant, one line each \
                 with its link. If there is nothing new, answer exactly [SILENT].",
        toolsets: Some("web"),
    },
    Blueprint {
        id: "repo-check",
        title: "Repository check",
        about: "Looks over a repository: uncommitted changes, a failing build or tests, new \
                TODOs; reports problems only. Commands follow unattended_approve.",
        questions: &[
            Question {
                key: "path",
                ask: "Which folder (inside the workspace)?",
                default: Some("."),
                example: "services/api",
            },
            Question {
                key: "check",
                ask: "The command that builds or tests it?",
                default: Some("make test"),
                example: "cargo test",
            },
            Question {
                key: "time",
                ask: "At what time?",
                default: Some("08:30"),
                example: "18:00",
            },
            Question {
                key: "days",
                ask: "Which days?",
                default: Some("weekdays"),
                example: "every day",
            },
        ],
        name: "Repository check: {path}",
        schedule: "{days} at {time}",
        prompt: "In the folder {path}: run `{check}` and report a failure with its first \
                 error; show `git status --short` when something is uncommitted; list TODO \
                 or FIXME lines added in the last day. Change nothing. If all is well, \
                 answer exactly [SILENT].",
        toolsets: Some("files,shell"),
    },
    Blueprint {
        id: "custom",
        title: "Your prompt on a schedule",
        about: "Runs a prompt of yours on a schedule.",
        questions: &[
            Question {
                key: "prompt",
                ask: "What should Oscar do?",
                default: None,
                example: "summarise yesterday's commits in this repository",
            },
            Question {
                key: "schedule",
                ask: "When?",
                default: Some("every day at 09:00"),
                example: "weekdays at 17:30",
            },
        ],
        name: "{prompt}",
        schedule: "{schedule}",
        prompt: "{prompt}",
        toolsets: None,
    },
];

pub fn find(id: &str) -> Option<&'static Blueprint> {
    let id = id.trim().to_ascii_lowercase();
    CATALOGUE.iter().find(|b| b.id == id)
}

/// Answers typed after the name: `key=value` or `key: value`, separated by
/// `;`, new lines, or spaces between `key=value` pairs (quotes keep spaces
/// in a value).
pub fn parse_answers(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    let text = text.trim();
    if text.is_empty() {
        return Ok(out);
    }
    let pieces: Vec<String> = if text.contains(';') || text.contains('\n') {
        text.split([';', '\n']).map(str::to_string).collect()
    } else {
        split_pairs(text)
    };
    for piece in pieces {
        let piece = piece.trim();
        if piece.is_empty() {
            continue;
        }
        let (key, value) = piece
            .split_once('=')
            .or_else(|| piece.split_once(':'))
            .ok_or_else(|| {
                format!(
                    "`{}` is not an answer: write key=value",
                    crate::visible_inline(piece)
                )
            })?;
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim().trim_matches('"').trim().to_string();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!(
                "`{}` is not a question's name",
                crate::visible_inline(&key)
            ));
        }
        if value.chars().count() > MAX_ANSWER || value.chars().any(char::is_control) {
            return Err(format!(
                "the answer to {key} is too long or has control characters"
            ));
        }
        out.insert(key, value);
    }
    Ok(out)
}

/// `a=1 b="x y" c=z` into pieces (a space starts a new piece only before
/// another `key=`).
fn split_pairs(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut quoted = false;
    let mut current = String::new();
    for word in text.split(' ') {
        let starts_pair = !quoted
            && word.split_once('=').is_some_and(|(k, _)| {
                !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            });
        if starts_pair && !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
        quoted ^= word.matches('"').count() % 2 == 1;
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn fill(template: &str, answers: &BTreeMap<String, String>) -> String {
    let mut out = template.to_string();
    for (key, value) in answers {
        out = out.replace(&format!("{{{key}}}"), value);
    }
    out
}

/// A filled-in blueprint: the job's name, schedule and prompt.
#[derive(Debug, Clone, PartialEq)]
pub struct Filled {
    pub blueprint: &'static str,
    pub name: String,
    pub schedule: String,
    pub prompt: String,
    pub toolsets: Option<String>,
}

/// The answers with defaults, checked; `Err` lists what is missing.
pub fn complete(blueprint: &Blueprint, given: &BTreeMap<String, String>) -> Result<Filled, String> {
    if let Some(unknown) = given
        .keys()
        .find(|k| *k != "deliver" && !blueprint.questions.iter().any(|q| q.key == k.as_str()))
    {
        return Err(format!(
            "{} has no question `{unknown}` (it asks: {})",
            blueprint.id,
            blueprint
                .questions
                .iter()
                .map(|q| q.key)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let mut answers = BTreeMap::new();
    let mut missing = Vec::new();
    for q in blueprint.questions {
        match (given.get(q.key).filter(|v| !v.is_empty()), q.default) {
            (Some(v), _) => {
                answers.insert(q.key.to_string(), v.clone());
            }
            (None, Some(d)) => {
                answers.insert(q.key.to_string(), d.to_string());
            }
            (None, None) => missing.push(q.key),
        }
    }
    if !missing.is_empty() {
        return Err(format!("still to answer: {}", missing.join(", ")));
    }
    if let Some(url) = answers.get("url")
        && !(url.starts_with("http://") || url.starts_with("https://"))
    {
        return Err("url must be an http(s) address".into());
    }
    let name: String = fill(blueprint.name, &answers).chars().take(80).collect();
    Ok(Filled {
        blueprint: blueprint.id,
        name,
        schedule: fill(blueprint.schedule, &answers),
        prompt: fill(blueprint.prompt, &answers),
        toolsets: blueprint.toolsets.map(str::to_string),
    })
}

/// Where a confirmed job is created from and delivers to.
pub struct Place {
    /// `cli`, `tui`, or `platform:room`.
    pub origin: String,
    /// The chat it answers in (a gateway chat), `None` in a terminal.
    pub here: Option<Target>,
    pub session: Option<String>,
    /// The prefix commands are typed with (`/` or `!`).
    pub prefix: char,
}

struct Pending {
    filled: Filled,
    deliver: Option<String>,
    at: Instant,
}

fn pending() -> &'static Mutex<HashMap<String, Pending>> {
    static PENDING: OnceLock<Mutex<HashMap<String, Pending>>> = OnceLock::new();
    PENDING.get_or_init(Default::default)
}

/// The catalogue, for `/blueprint` alone.
pub fn listing(prefix: char) -> String {
    let mut out = String::from("Automation blueprints (scheduled jobs you fill in):\n");
    for b in CATALOGUE {
        out.push_str(&format!("• {} — {}\n", b.id, b.about));
    }
    out.push_str(&format!(
        "{prefix}blueprint <name> shows its questions; nothing is scheduled until you confirm."
    ));
    out
}

/// A blueprint's questions.
pub fn questions(blueprint: &Blueprint, prefix: char, note: Option<&str>) -> String {
    let mut out = format!("{} — {}\n", blueprint.title, blueprint.about);
    if let Some(note) = note {
        out.push_str(note);
        out.push('\n');
    }
    for q in blueprint.questions {
        let default = q
            .default
            .map(|d| format!(" [default: {d}]"))
            .unwrap_or_else(|| " (required)".into());
        out.push_str(&format!(
            "• {}: {}{default} e.g. {}\n",
            q.key, q.ask, q.example
        ));
    }
    out.push_str("• deliver: where results go [default: ");
    out.push_str(if prefix == '!' {
        "this chat"
    } else {
        "stored only"
    });
    out.push_str("] e.g. telegram, here, none\n");
    let example: Vec<String> = blueprint
        .questions
        .iter()
        .filter(|q| q.default.is_none())
        .map(|q| format!("{}=\"{}\"", q.key, q.example))
        .collect();
    out.push_str(&format!(
        "Answer with: {prefix}blueprint {} {}",
        blueprint.id,
        example.join(" ")
    ));
    out
}

/// The job a filled-in blueprint would make, checked against the
/// schedule rules, as shown before it is created.
fn preview(
    cfg: &Cfg,
    store: &Store,
    filled: &Filled,
    deliver: &str,
    prefix: char,
) -> Result<String, String> {
    let (tz, limits) = crate::cron_cmd::settings(&Lookup::load(&cfg.home));
    let now = Utc::now();
    let schedule = oscar_cron::schedule::Schedule::parse(&filled.schedule, now, tz)?;
    if let Some(gap) = schedule.shortest_gap(now, tz)
        && gap < limits.min_interval
    {
        return Err(format!(
            "`{}` would run every {}; the shortest allowed is {} (cron_min_interval)",
            filled.schedule,
            oscar_cron::schedule::human_duration(gap),
            oscar_cron::schedule::human_duration(limits.min_interval)
        ));
    }
    let next = schedule
        .first(now, tz)
        .map(|t| oscar_cron::schedule::local_time(t, tz))
        .unwrap_or_else(|| "never".into());
    ops::check_prompt(&filled.prompt)?;
    let jobs = store.job_count().map_err(|e| e.to_string())?;
    if jobs >= limits.max_jobs {
        return Err(format!(
            "there are already {jobs} jobs, the most allowed (cron_max_jobs); remove one first"
        ));
    }
    Ok(format!(
        "The job this makes (nothing is scheduled until you confirm):\n\
         • name: {}\n• when: {} (next run {next})\n• results: {deliver}\n• tools: {}\n• prompt: {}\n\
         Create it with {prefix}blueprint confirm, or {prefix}blueprint cancel.",
        filled.name,
        schedule.describe(tz),
        filled
            .toolsets
            .as_deref()
            .unwrap_or("the usual tools for jobs"),
        filled.prompt
    ))
}

/// `/blueprint …` or `!blueprint …` for the person `key` names (a terminal
/// session, or a chat and sender); the text to show.
pub fn command(
    cfg: &Cfg,
    store: &Arc<Mutex<Store>>,
    key: &str,
    place: &Place,
    args: &str,
) -> String {
    let p = place.prefix;
    let args = args.trim();
    let (word, rest) = args
        .split_once(char::is_whitespace)
        .map(|(w, r)| (w, r.trim()))
        .unwrap_or((args, ""));
    let now = Instant::now();
    if let Ok(mut map) = pending().lock() {
        map.retain(|_, pending| now.duration_since(pending.at) < PENDING_FOR);
    }
    match word.to_ascii_lowercase().as_str() {
        "" | "list" => listing(p),
        "cancel" => match pending().lock().ok().and_then(|mut m| m.remove(key)) {
            Some(job) => format!(
                "Dropped the {} job; nothing was scheduled.",
                job.filled.blueprint
            ),
            None => "No blueprint job is waiting for confirmation.".into(),
        },
        "confirm" | "yes" | "create" => {
            let Some(job) = pending().lock().ok().and_then(|mut m| m.remove(key)) else {
                return format!(
                    "No blueprint job is waiting for confirmation (they wait {} minutes); fill \
                     one in with {p}blueprint <name> ….",
                    PENDING_FOR.as_secs() / 60
                );
            };
            create(cfg, store, place, job).unwrap_or_else(|e| format!("Not created: {e}"))
        }
        id => {
            let Some(blueprint) = find(id) else {
                return format!(
                    "There is no blueprint `{}`.\n{}",
                    crate::visible_inline(id),
                    listing(p)
                );
            };
            if rest.is_empty() {
                return questions(blueprint, p, None);
            }
            let given = match parse_answers(rest) {
                Ok(g) => g,
                Err(e) => return questions(blueprint, p, Some(&e)),
            };
            let filled = match complete(blueprint, &given) {
                Ok(f) => f,
                Err(e) => return questions(blueprint, p, Some(&e)),
            };
            let deliver = given.get("deliver").cloned();
            let shown_deliver = match (&deliver, &place.here) {
                (Some(d), _) => d.clone(),
                (None, Some(t)) => format!("this chat ({}:{})", t.platform, t.room),
                (None, None) => "stored only (`oscar cron runs` shows them)".into(),
            };
            let Ok(guard) = store.lock() else {
                return "The job store is unavailable.".into();
            };
            match preview(cfg, &guard, &filled, &shown_deliver, p) {
                Ok(text) => {
                    if let Ok(mut map) = pending().lock() {
                        map.insert(
                            key.to_string(),
                            Pending {
                                filled,
                                deliver,
                                at: Instant::now(),
                            },
                        );
                    }
                    text
                }
                Err(e) => questions(blueprint, p, Some(&format!("That job would not work: {e}"))),
            }
        }
    }
}

/// Create a confirmed job.
fn create(
    cfg: &Cfg,
    store: &Arc<Mutex<Store>>,
    place: &Place,
    job: Pending,
) -> Result<String, String> {
    let lookup = Lookup::load(&cfg.home);
    let delivery = match job.deliver.as_deref().map(str::trim) {
        None | Some("") => oscar_cron::tool::Delivery {
            chats: place.here.clone().into_iter().collect(),
            ..Default::default()
        },
        Some(raw) => {
            let targets = crate::targets::ChatTargets::new(&lookup, store.clone());
            oscar_cron::tool::parse_delivery(raw, place.here.as_ref(), &targets)?
        }
    };
    let (tz, limits) = crate::cron_cmd::settings(&lookup);
    let guard = store
        .lock()
        .map_err(|_| "the job store is unavailable".to_string())?;
    let now = Utc::now();
    let ctx = Ctx {
        store: &guard,
        now,
        tz,
        limits,
    };
    let mut chats = delivery.chats.into_iter();
    let spec = Spec {
        name: Some(job.filled.name.clone()),
        prompt: job.filled.prompt.clone(),
        schedule: job.filled.schedule.clone(),
        deliver: chats.next(),
        deliver_more: chats.collect(),
        deliver_all: delivery.all,
        origin: Some(place.origin.clone()),
        repeat: None,
        catch_up: None,
        paused: false,
        created_session: place.session.clone(),
        settings: JobSettings {
            toolsets: job.filled.toolsets.clone(),
            ..JobSettings::default()
        },
    };
    let checks = crate::cron_cmd::CliChecks::new(cfg);
    let created = ops::create_checked(&ctx, spec, Some(&checks))?;
    Ok(format!(
        "Scheduled {} ({}). {}cron lists it; {}cron remove {} stops it.",
        created.id,
        ops::line(&created, now, tz),
        place.prefix,
        place.prefix,
        created.id
    ))
}

// ---- /suggestions ---------------------------------------------------------

/// Sessions looked at, and how far back.
const SUGGEST_SESSIONS: usize = 60;
const SUGGEST_DAYS: i64 = 30;

/// One proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub why: String,
    /// The command that fills the blueprint in.
    pub command: String,
}

/// `automation_suggestions` is on.
pub fn suggestions_on(cfg: &Cfg) -> bool {
    Lookup::load(&cfg.home)
        .get("OSCAR_AUTOMATION_SUGGESTIONS")
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "on" | "yes" | "true" | "1"
            )
        })
}

/// The words after one of `after` in `text` (lowercase), up to `max`
/// words, stopping at punctuation.
fn words_after(text: &str, after: &[&str], max: usize) -> Option<String> {
    for marker in after {
        if let Some(at) = text.find(marker) {
            let rest = &text[at + marker.len()..];
            let words: Vec<&str> = rest
                .split(['.', ',', '?', '!', ';', '\n'])
                .next()
                .unwrap_or("")
                .split_whitespace()
                .take(max)
                .collect();
            if !words.is_empty() {
                return Some(words.join(" "));
            }
        }
    }
    None
}

/// Proposals from user messages `(day, text)`, most telling first: things
/// asked for again and again (on several days), and requests that sound
/// like a routine.
pub fn suggest(prompts: &[(String, String)]) -> Vec<Suggestion> {
    let mut out: Vec<Suggestion> = Vec::new();
    let push = |out: &mut Vec<Suggestion>, s: Suggestion| {
        if !out.iter().any(|o| o.command == s.command) {
            out.push(s);
        }
    };
    // The same request on several days.
    let mut seen: BTreeMap<String, (std::collections::BTreeSet<String>, String)> = BTreeMap::new();
    for (day, text) in prompts {
        let norm: String = text
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || c.is_whitespace())
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if norm.len() < 12 || norm.len() > 300 {
            continue;
        }
        let entry = seen
            .entry(norm)
            .or_insert_with(|| (Default::default(), text.clone()));
        entry.0.insert(day.clone());
    }
    let mut repeated: Vec<(usize, String)> = seen
        .into_values()
        .filter(|(days, _)| days.len() >= 3)
        .map(|(days, text)| (days.len(), text))
        .collect();
    repeated.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (days, text) in repeated.into_iter().take(3) {
        let prompt = oscar_core::redact(text.trim()).replace('"', "'");
        let prompt: String = prompt.chars().take(200).collect();
        push(
            &mut out,
            Suggestion {
                why: format!("you asked this on {days} different days"),
                command: format!("blueprint custom prompt=\"{prompt}\""),
            },
        );
    }
    // Requests that sound like routines.
    for (_, text) in prompts.iter().rev() {
        let lower = text.to_lowercase();
        let routine = [
            "every day",
            "every morning",
            "daily",
            "each morning",
            "every week",
            "regularly",
            "keep an eye",
        ]
        .iter()
        .any(|w| lower.contains(w));
        if lower.contains("news")
            && let Some(topic) = words_after(&lower, &["news about ", "news on ", "news for "], 6)
        {
            let id = if routine {
                "daily-digest"
            } else {
                "news-monitor"
            };
            let key = if routine { "topics" } else { "query" };
            push(
                &mut out,
                Suggestion {
                    why: format!("you looked for news about {topic}"),
                    command: format!("blueprint {id} {key}=\"{}\"", oscar_core::redact(&topic)),
                },
            );
        }
        if (lower.contains("price") || lower.contains("cheaper"))
            && let Some(url) = text
                .split_whitespace()
                .find(|w| w.starts_with("http://") || w.starts_with("https://"))
        {
            let url = url.trim_end_matches(['.', ',', ')', '"']);
            push(
                &mut out,
                Suggestion {
                    why: "you checked a price".into(),
                    command: format!("blueprint price-watch url=\"{}\"", oscar_core::redact(url)),
                },
            );
        }
        if (lower.contains("inbox") || lower.contains("unread") || lower.contains("my email"))
            && (routine || lower.contains("triage") || lower.contains("go through"))
        {
            push(
                &mut out,
                Suggestion {
                    why: "you had your mail sorted".into(),
                    command: "blueprint inbox-triage".into(),
                },
            );
        }
        if routine
            && (lower.contains("test") || lower.contains("build") || lower.contains("git status"))
        {
            push(
                &mut out,
                Suggestion {
                    why: "you check a repository regularly".into(),
                    command: "blueprint repo-check".into(),
                },
            );
        }
        if out.len() >= 6 {
            break;
        }
    }
    out.truncate(6);
    out
}

/// `/suggestions`.
pub fn suggestions_command(cfg: &Cfg, store: &Arc<Mutex<Store>>, prefix: char) -> String {
    if !suggestions_on(cfg) {
        return "Suggestions are off. When on, Oscar reads your recent sessions on this machine \
                (plain rules: no model is asked, nothing is sent) and proposes scheduled jobs \
                from the blueprint catalogue; nothing is created without you. Turn them on \
                with `oscar config set automation_suggestions on`."
            .into();
    }
    let Ok(store) = store.lock() else {
        return "The session store is unavailable.".into();
    };
    let since = (Utc::now() - chrono::Duration::days(SUGGEST_DAYS)).to_rfc3339();
    let sessions = store
        .find_sessions(&oscar_state::SessionQuery {
            archived: None,
            limit: SUGGEST_SESSIONS,
            ..Default::default()
        })
        .unwrap_or_default();
    let mut prompts: Vec<(String, String)> = Vec::new();
    for session in sessions.iter().filter(|s| s.updated_at >= since) {
        // Scheduled jobs' own runs say nothing about what the person does.
        if matches!(session.origin(), "cron" | "kanban") {
            continue;
        }
        for p in store.prompt_index(&session.id).unwrap_or_default() {
            if p.at >= since {
                prompts.push((p.at.chars().take(10).collect(), p.text));
            }
        }
    }
    prompts.sort();
    let found = suggest(&prompts);
    if found.is_empty() {
        return format!(
            "Nothing to suggest from your last {SUGGEST_DAYS} days of sessions. \
             {prefix}blueprint lists what can be scheduled."
        );
    }
    let mut out = format!(
        "Automations you might want (from your last {SUGGEST_DAYS} days of sessions, read on this \
         machine; nothing is created):\n"
    );
    for (i, s) in found.iter().enumerate() {
        out.push_str(&format!("{}. {} — {prefix}{}\n", i + 1, s.why, s.command));
    }
    out.push_str("Each shows the job and asks before anything is scheduled.");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_blueprint_fills_in_with_its_defaults() {
        for b in CATALOGUE {
            let mut given = BTreeMap::new();
            for q in b.questions.iter().filter(|q| q.default.is_none()) {
                given.insert(q.key.to_string(), q.example.to_string());
            }
            let filled = complete(b, &given).unwrap_or_else(|e| panic!("{}: {e}", b.id));
            assert!(!filled.prompt.contains('{'), "{}: {}", b.id, filled.prompt);
            assert!(!filled.schedule.contains('{'), "{}", b.id);
            let now = Utc::now();
            oscar_cron::schedule::Schedule::parse(&filled.schedule, now, oscar_cron::Tz::UTC)
                .unwrap_or_else(|e| panic!("{}: {}: {e}", b.id, filled.schedule));
            ops::check_prompt(&filled.prompt).unwrap_or_else(|e| panic!("{}: {e}", b.id));
        }
    }

    #[test]
    fn answers_parse_in_the_ways_people_type_them() {
        let a = parse_answers("topics=\"AI, Rust\" time=07:30").unwrap();
        assert_eq!(a["topics"], "AI, Rust");
        assert_eq!(a["time"], "07:30");
        let a = parse_answers("topics: AI news; days: weekdays").unwrap();
        assert_eq!(a["topics"], "AI news");
        assert_eq!(a["days"], "weekdays");
        let a = parse_answers("url=https://x.example/a?b=c").unwrap();
        assert_eq!(a["url"], "https://x.example/a?b=c");
        assert!(parse_answers("just words").is_err());
        assert!(parse_answers(&format!("topics={}", "x".repeat(400))).is_err());
        let b = find("daily-digest").unwrap();
        assert!(
            complete(b, &BTreeMap::new())
                .unwrap_err()
                .contains("topics")
        );
        let mut wrong = BTreeMap::new();
        wrong.insert("color".to_string(), "x".to_string());
        assert!(complete(b, &wrong).unwrap_err().contains("no question"));
        let price = find("price-watch").unwrap();
        let mut bad = BTreeMap::new();
        bad.insert("url".to_string(), "file:///etc/passwd".to_string());
        assert!(complete(price, &bad).is_err());
    }

    #[test]
    fn suggestions_come_from_repeats_and_routines() {
        let mut prompts = Vec::new();
        for day in ["2026-11-01", "2026-11-02", "2026-11-05"] {
            prompts.push((
                day.to_string(),
                "Summarise the open pull requests please".into(),
            ));
        }
        prompts.push((
            "2026-11-06".into(),
            "What is the latest news about Rust releases?".into(),
        ));
        prompts.push((
            "2026-11-07".into(),
            "Is https://shop.example.com/x cheaper today?".into(),
        ));
        prompts.push(("2026-11-08".into(), "hi".into()));
        let found = suggest(&prompts);
        let commands: Vec<&str> = found.iter().map(|s| s.command.as_str()).collect();
        assert!(
            commands[0].starts_with("blueprint custom prompt="),
            "{commands:?}"
        );
        assert!(
            commands
                .iter()
                .any(|c| c.contains("news-monitor") && c.contains("rust releases")),
            "{commands:?}"
        );
        assert!(
            commands
                .iter()
                .any(|c| c.contains("price-watch") && c.contains("shop.example.com/x")),
            "{commands:?}"
        );
        assert!(suggest(&[]).is_empty());
    }
}
