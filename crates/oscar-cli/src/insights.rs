//! `oscar insights`: how Oscar has been used over the last days — sessions,
//! messages, tokens and their cost at today's prices, the models and tools
//! used, how approvals went, and the busiest days.
//!
//! Everything comes from the session store, except the approvals Oscar
//! granted on its own, which are read from the audit log
//! (`audit/approvals.jsonl`). Refusals are counted from the transcripts
//! (a refused call's result says so); decisions the audit log records are
//! counted too.

use anyhow::Result;
use oscar_state::{Insights, Store};
use std::path::Path;

/// The window and everything in it, priced.
#[derive(Debug, Clone)]
pub struct Report {
    pub days: u32,
    pub data: Insights,
    /// Per model: (model, turns, prompt, completion, cached, cost now or
    /// `None` when the model has no known price).
    pub models: Vec<(String, u64, u64, u64, u64, Option<f64>)>,
    /// Total at today's prices, for the models that have one.
    pub cost_now: f64,
    /// Turns of models without a price.
    pub unpriced_turns: u64,
    /// Cost recorded when the tokens were spent.
    pub cost_recorded: f64,
    pub approvals: Approvals,
}

/// How approvals went in the window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Approvals {
    /// Granted by approval mode `auto` or `yolo`, without asking (audit log).
    pub auto: u64,
    /// Decisions a person made when asked, when the audit log records them
    /// (`None`: it records none, so the number is not known).
    pub asked: Option<u64>,
    /// Refused by an approver: a person, or approval mode `never`.
    pub refused: u64,
    /// Refused by policy before anyone was asked.
    pub refused_by_policy: u64,
}

pub fn compute(home: &Path, store: &Store, days: u32) -> Result<Report> {
    let since = (chrono::Utc::now() - chrono::Duration::days(i64::from(days.max(1)))).to_rfc3339();
    let data = store.insights(&since)?;
    let mut models = Vec::new();
    let (mut cost_now, mut unpriced_turns, mut cost_recorded) = (0.0, 0, 0.0);
    for m in &data.by_model {
        // Cache writes are not stored per turn: they are priced as input.
        let usage = oscar_core::Usage {
            prompt_tokens: m.prompt_tokens,
            completion_tokens: m.completion_tokens,
            cached_tokens: m.cached_tokens,
            cache_write_tokens: 0,
            cache_write_1h_tokens: 0,
        };
        let now = oscar_core::cost_usd(&m.model, usage);
        match now {
            Some(c) => cost_now += c,
            None => unpriced_turns += m.turns,
        }
        cost_recorded += m.recorded_cost;
        models.push((
            m.model.clone(),
            m.turns,
            m.prompt_tokens,
            m.completion_tokens,
            m.cached_tokens,
            now,
        ));
    }
    let logged = audit(home, &since);
    let approvals = Approvals {
        auto: logged.auto,
        asked: logged.asked,
        refused: data.refused_by_approver.max(logged.refused),
        refused_by_policy: data.refused_by_policy,
    };
    Ok(Report {
        days,
        data,
        models,
        cost_now,
        unpriced_turns,
        cost_recorded,
        approvals,
    })
}

/// Approval decisions in `audit/approvals.jsonl` at or after `since`:
/// `auto_approved` lines (and `yolo_approved` ones: granted by the mode,
/// nobody was asked), and decision lines (an `event` naming an approval
/// or denial, or a `decision` field) where the log has them.
fn audit(home: &Path, since: &str) -> Approvals {
    let mut out = Approvals::default();
    let Ok(text) = std::fs::read_to_string(home.join("audit").join("approvals.jsonl")) else {
        return out;
    };
    let mut asked = None;
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let ts = value["ts"].as_str().unwrap_or("");
        if ts < since {
            continue;
        }
        let event = value["event"].as_str().unwrap_or("").to_ascii_lowercase();
        let decision = value["decision"]
            .as_str()
            .unwrap_or("")
            .to_ascii_lowercase();
        let said = |words: &[&str]| words.iter().any(|w| event.contains(w) || decision == *w);
        if event == "auto_approved" || event == "yolo_approved" || decision == "auto" {
            out.auto += 1;
        } else if said(&["denied", "deny", "refused", "rejected"]) {
            *asked.get_or_insert(0) += 1;
            out.refused += 1;
        } else if said(&["approved", "allow", "allowed", "asked", "approval"]) {
            *asked.get_or_insert(0) += 1;
        }
    }
    out.asked = asked;
    out
}

fn tokens(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{:.1}k", n as f64 / 1000.0),
        _ => format!("{:.2}M", n as f64 / 1_000_000.0),
    }
}

/// How many of these turns ended as `outcome`.
fn ended(turns: &oscar_state::TurnsEnded, outcome: &str) -> u64 {
    turns
        .outcomes
        .iter()
        .find(|(o, _)| o == outcome)
        .map_or(0, |(_, n)| *n)
}

/// "96% answered (3 stopped, 1 provider_error)": the share that got an
/// answer, and how the others ended.
fn outcomes(turns: &oscar_state::TurnsEnded) -> String {
    let answered = ended(turns, oscar_core::TurnRecord::ANSWERED);
    let others: Vec<String> = turns
        .outcomes
        .iter()
        .filter(|(o, _)| o != oscar_core::TurnRecord::ANSWERED)
        .map(|(o, n)| format!("{n} {}", crate::visible_inline(o)))
        .collect();
    let share = answered as f64 * 100.0 / turns.turns.max(1) as f64;
    if others.is_empty() {
        format!("{share:.0}% answered")
    } else {
        format!("{share:.0}% answered ({})", others.join(", "))
    }
}

/// A time a turn took, as a person reads it: "8 s", "3.5 min".
fn seconds(s: f64) -> String {
    if s < 90.0 {
        format!("{s:.0} s")
    } else {
        format!("{:.1} min", s / 60.0)
    }
}

impl Report {
    fn total_tokens(&self) -> (u64, u64) {
        self.models
            .iter()
            .fold((0, 0), |(p, c), m| (p + m.2, c + m.3))
    }

    fn cost_line(&self) -> String {
        let mut line = oscar_core::format_usd(self.cost_now);
        if self.unpriced_turns > 0 {
            line.push_str(&format!(
                " (+{} turn(s) of models without a price)",
                self.unpriced_turns
            ));
        }
        line
    }

    /// The busiest days, most user messages first.
    fn busiest(&self, n: usize) -> Vec<(String, u64, u64)> {
        let mut days = self.data.days.clone();
        days.sort_by(|a, b| b.1.cmp(&a.1).then(b.0.cmp(&a.0)));
        days.truncate(n);
        days
    }

    /// The full report for a terminal.
    pub fn render(&self) -> String {
        use std::fmt::Write;
        let d = &self.data;
        let mut out = String::new();
        let _ = writeln!(out, "Oscar over the last {} day(s)", self.days);
        let _ = writeln!(
            out,
            "\nsessions     {} active, {} new{}",
            d.sessions,
            d.new_sessions,
            if d.by_origin.is_empty() {
                String::new()
            } else {
                format!(
                    " ({})",
                    d.by_origin
                        .iter()
                        .map(|(o, n)| format!("{o} {n}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        );
        let _ = writeln!(
            out,
            "messages     {} from you, {} replies, {} tool results",
            d.user_messages, d.assistant_messages, d.tool_messages
        );
        let (prompt, completion) = self.total_tokens();
        let _ = writeln!(
            out,
            "tokens       {} in, {} out",
            tokens(prompt),
            tokens(completion)
        );
        let _ = writeln!(
            out,
            "cost         {} at today's prices (recorded at the time: {})",
            self.cost_line(),
            oscar_core::format_usd(self.cost_recorded)
        );
        if !self.models.is_empty() {
            let _ = writeln!(out, "\nmodels");
            for (model, turns, p, c, cached, cost) in &self.models {
                let _ = writeln!(
                    out,
                    "  {:<34} {turns:>5} turns  {:>8} in  {:>8} out  {:>8} cached  {}",
                    crate::visible_inline(model),
                    tokens(*p),
                    tokens(*c),
                    tokens(*cached),
                    cost.map(oscar_core::format_usd)
                        .unwrap_or_else(|| "no price".into())
                );
            }
        }
        if !d.turns.is_empty() {
            let _ = writeln!(out, "\nhow turns ended (by model and Oscar version)");
            for t in &d.turns {
                let _ = writeln!(
                    out,
                    "  {:<34} {:<8} {:>5} turns  {}  half within {}, nine in ten within {}",
                    crate::visible_inline(&t.model),
                    crate::visible_inline(&t.version),
                    t.turns,
                    outcomes(t),
                    seconds(t.median_seconds),
                    seconds(t.p90_seconds),
                );
            }
        }
        if !d.tools.is_empty() {
            let _ = writeln!(out, "\ntop tools");
            for (name, n) in d.tools.iter().take(10) {
                let _ = writeln!(out, "  {:<28} {n:>6}", crate::visible_inline(name));
            }
        }
        let a = &self.approvals;
        let _ = writeln!(
            out,
            "\napprovals    {}{} granted automatically, {} refused, {} refused by policy",
            a.asked.map(|n| format!("{n} asked, ")).unwrap_or_default(),
            a.auto,
            a.refused,
            a.refused_by_policy
        );
        let busiest = self.busiest(5);
        if !busiest.is_empty() {
            let _ = writeln!(out, "\nbusiest days (UTC)");
            for (day, messages, sessions) in busiest {
                let _ = writeln!(
                    out,
                    "  {day}  {messages:>5} message(s) from you in {sessions} session(s)"
                );
            }
        }
        out.pop();
        out
    }

    /// A few lines for a chat.
    pub fn short(&self) -> String {
        let d = &self.data;
        let (prompt, completion) = self.total_tokens();
        let mut lines = vec![
            format!("Last {} day(s):", self.days),
            format!(
                "{} sessions, {} messages from you, {} tokens, {}",
                d.sessions,
                d.user_messages,
                tokens(prompt + completion),
                self.cost_line()
            ),
        ];
        if let Some((model, turns, ..)) = self.models.first() {
            lines.push(format!("Most used model: {model} ({turns} turns)"));
        }
        if !d.tools.is_empty() {
            lines.push(format!(
                "Top tools: {}",
                d.tools
                    .iter()
                    .take(5)
                    .map(|(name, n)| format!("{name} {n}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let (turns, answered) = d.turns.iter().fold((0, 0), |(turns, answered), t| {
            (
                turns + t.turns,
                answered + ended(t, oscar_core::TurnRecord::ANSWERED),
            )
        });
        if turns > 0 {
            lines.push(format!(
                "Turns: {turns}, {answered} answered, {} ended another way",
                turns - answered
            ));
        }
        let a = &self.approvals;
        lines.push(format!(
            "Approvals: {}{} automatic, {} refused",
            a.asked.map(|n| format!("{n} asked, ")).unwrap_or_default(),
            a.auto,
            a.refused + a.refused_by_policy
        ));
        if let Some((day, messages, _)) = self.busiest(1).first() {
            lines.push(format!("Busiest day: {day} ({messages} messages)"));
        }
        lines.join("\n")
    }

    pub fn json(&self) -> serde_json::Value {
        let d = &self.data;
        let (prompt, completion) = self.total_tokens();
        serde_json::json!({
            "days": self.days,
            "since": d.since,
            "sessions": {
                "active": d.sessions,
                "new": d.new_sessions,
                "by_origin": d.by_origin.iter().map(|(o, n)| serde_json::json!({"origin": o, "sessions": n})).collect::<Vec<_>>(),
            },
            "messages": {
                "user": d.user_messages,
                "assistant": d.assistant_messages,
                "tool": d.tool_messages,
            },
            "tokens": {"prompt": prompt, "completion": completion},
            "cost": {
                "usd_at_current_prices": self.cost_now,
                "unpriced_turns": self.unpriced_turns,
                "usd_recorded": self.cost_recorded,
            },
            "models": self.models.iter().map(|(model, turns, p, c, cached, cost)| serde_json::json!({
                "model": model,
                "turns": turns,
                "prompt_tokens": p,
                "completion_tokens": c,
                "cached_tokens": cached,
                "usd_at_current_prices": cost,
            })).collect::<Vec<_>>(),
            "turns": d.turns.iter().map(|t| serde_json::json!({
                "model": t.model,
                "version": t.version,
                "turns": t.turns,
                "outcomes": t.outcomes.iter().map(|(o, n)| (o.clone(), serde_json::json!(n))).collect::<serde_json::Map<_, _>>(),
                "median_seconds": t.median_seconds,
                "p90_seconds": t.p90_seconds,
                "model_calls": t.model_calls,
                "redirected": t.redirected,
                "compactions": t.compactions,
            })).collect::<Vec<_>>(),
            "tools": d.tools.iter().map(|(name, n)| serde_json::json!({"tool": name, "calls": n})).collect::<Vec<_>>(),
            "approvals": {
                "asked": self.approvals.asked,
                "auto": self.approvals.auto,
                "refused": self.approvals.refused,
                "refused_by_policy": self.approvals.refused_by_policy,
            },
            "days_active": d.days.iter().map(|(day, messages, sessions)| serde_json::json!({
                "day": day, "user_messages": messages, "sessions": sessions,
            })).collect::<Vec<_>>(),
        })
    }
}

/// `oscar insights [--days N] [--json]`.
pub fn command(home: &Path, db: &Path, days: u32, json: bool) -> Result<()> {
    let store = Store::open(db)?;
    let report = compute(home, &store, days)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report.json())?);
    } else {
        println!("{}", report.render());
    }
    Ok(())
}

/// The chats' `/insights` and `!insights`: the last 30 days, short.
/// The short report (what a chat's `insights [days]` shows) over the last
/// `days` (1–365).
pub fn short_days(home: &Path, store: &Store, days: u32) -> String {
    match compute(home, store, days.clamp(1, 365)) {
        Ok(report) => report.short(),
        Err(e) => format!("insights unavailable: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oscar_core::{Message, ToolCall, Usage};

    /// What yolo let run was granted by the mode: nobody was asked.
    #[test]
    fn what_yolo_let_run_counts_as_granted_automatically() {
        let dir = oscar_testkit::TempDir::new("insights-yolo");
        std::fs::create_dir_all(dir.join("audit")).unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        std::fs::write(
            dir.join("audit").join("approvals.jsonl"),
            format!(
                "{{\"ts\":\"{now}\",\"event\":\"yolo_approved\",\"tool\":\"bash\"}}\n\
                 {{\"ts\":\"{now}\",\"event\":\"auto_approved\",\"tool\":\"bash\"}}\n"
            ),
        )
        .unwrap();
        let counted = audit(&dir, "2000-01-01");
        assert_eq!(counted.auto, 2);
        assert_eq!(counted.asked, None, "nobody was asked");
        assert_eq!(counted.refused, 0);
    }

    #[test]
    fn the_report_prices_tokens_now_and_counts_approvals() {
        let dir = oscar_testkit::TempDir::new("insights");
        std::fs::create_dir_all(dir.join("audit")).unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        std::fs::write(
            dir.join("audit").join("approvals.jsonl"),
            format!(
                "{{\"ts\":\"{now}\",\"event\":\"auto_approved\",\"tool\":\"bash\"}}\n\
                 {{\"ts\":\"{now}\",\"event\":\"auto_approved\",\"tool\":\"bash\"}}\n\
                 {{\"ts\":\"2001-01-01T00:00:00+00:00\",\"event\":\"auto_approved\"}}\n\
                 {{\"ts\":\"{now}\",\"event\":\"approval\",\"decision\":\"deny\"}}\n\
                 not json\n"
            ),
        )
        .unwrap();
        let store = Store::in_memory().unwrap();
        store
            .create_session_with_id("s-1", "gpt-4.1", "/w")
            .unwrap();
        store.append("s-1", &Message::user("hi")).unwrap();
        store
            .append(
                "s-1",
                &Message::assistant(
                    "",
                    vec![ToolCall {
                        id: "c".into(),
                        name: "read_file".into(),
                        arguments: serde_json::json!({}),
                    }],
                ),
            )
            .unwrap();
        store
            .append("s-1", &Message::tool_result("c", "denied: not approved"))
            .unwrap();
        let usage = Usage {
            prompt_tokens: 1_000_000,
            completion_tokens: 0,
            cached_tokens: 0,
            cache_write_tokens: 0,
            cache_write_1h_tokens: 0,
        };
        store
            .record_model_usage("s-1", Some("gpt-4.1"), usage, Some(9.0))
            .unwrap();
        store
            .record_model_usage("s-1", Some("local-thing"), usage, None)
            .unwrap();

        // How three turns ended: two answered, one stopped by the repeat guard.
        let turn = |end: &'static str, seconds: f64| oscar_core::TurnRecord {
            end,
            error: (end != oscar_core::TurnRecord::ANSWERED).then(|| "the same call".to_string()),
            model: "gpt-4.1".into(),
            seconds,
            model_calls: 2,
            tool_calls: 1,
            compactions: 0,
            redirects: 0,
            usage: Usage::default(),
        };
        for (end, seconds) in [("answered", 4.0), ("answered", 8.0), ("loop_guard", 200.0)] {
            store
                .record_turn_end("s-1", &turn(end, seconds), "9.9.9")
                .unwrap();
        }

        let report = compute(&dir, &store, 7).unwrap();
        assert!(
            (report.cost_now - 2.0).abs() < 1e-9,
            "today's price, not the recorded 9"
        );
        assert!((report.cost_recorded - 9.0).abs() < 1e-9);
        assert_eq!(report.unpriced_turns, 1);
        assert_eq!(
            report.approvals,
            Approvals {
                auto: 2,
                asked: Some(1),
                refused: 1,
                refused_by_policy: 0
            }
        );
        let text = report.render();
        assert!(text.contains("2 granted automatically"), "{text}");
        assert!(text.contains("read_file"));
        assert!(text.contains("local-thing"));
        assert!(
            text.contains("9.9.9") && text.contains("3 turns  67% answered (1 loop_guard)"),
            "{text}"
        );
        assert!(
            text.contains("half within 8 s, nine in ten within 3.3 min"),
            "{text}"
        );
        let short = report.short();
        assert!(short.contains("1 sessions"), "{short}");
        assert!(
            short.contains("Turns: 3, 2 answered, 1 ended another way"),
            "{short}"
        );
        assert!(short.lines().count() <= 8);
        let json = report.json();
        assert_eq!(json["turns"][0]["outcomes"]["loop_guard"], 1);
        assert_eq!(json["turns"][0]["version"], "9.9.9");
        assert_eq!(json["approvals"]["auto"], 2);
        assert_eq!(json["tools"][0]["tool"], "read_file");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
