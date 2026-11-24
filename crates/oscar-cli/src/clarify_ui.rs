//! Where the `clarify` tool's questions are shown: the line chat (numbered
//! options on the terminal), the full-screen chat (a modal; see
//! `tui_chat`), and chats (`chat_gateway::ChatClarifier`: buttons on
//! Telegram and Discord, numbered reaction pills on Matrix; a reply answers
//! too). Without a terminal there is nobody to ask, and the tool says so.

use oscar_core::clarify::{Answer, Clarifier, Outcome, Question, parse_reply};

/// Keycap pills for choices 1-4 where choices are reactions (Matrix).
pub const KEYCAPS: [&str; 4] = ["1️⃣", "2️⃣", "3️⃣", "4️⃣"];

/// The choice number a keycap reaction stands for.
pub fn keycap_number(key: &str) -> Option<usize> {
    let bare: String = key
        .chars()
        .filter(|c| !matches!(c, '\u{fe0f}' | '\u{fe0e}' | '\u{20e3}'))
        .collect();
    let n: usize = bare.trim().parse().ok()?;
    (1..=KEYCAPS.len()).contains(&n).then_some(n)
}

/// The line chat (and `oscar run` on a terminal).
pub struct LineClarifier {
    pub style: crate::style::Style,
    /// How long a question waits (`clarify_timeout`); then the model
    /// decides. The line chat's reader gives up cleanly; a plain terminal
    /// read takes the next line typed.
    pub timeout: Option<std::time::Duration>,
}

#[async_trait::async_trait]
impl Clarifier for LineClarifier {
    async fn ask(&self, questions: &[Question]) -> (Vec<Answer>, Outcome) {
        use std::io::IsTerminal;
        if !std::io::stdin().is_terminal() || crate::overrides::bare() {
            return oscar_core::NoOne.ask(questions).await;
        }
        // The terminal shows Oscar blocked on a question until answered.
        let _waiting = crate::term_status::blocked(crate::term_status::Kind::Question);
        let mut answers = Vec::new();
        for (i, q) in questions.iter().enumerate() {
            let mut text = String::new();
            let counter = if questions.len() > 1 {
                format!(" ({}/{})", i + 1, questions.len())
            } else {
                String::new()
            };
            text.push_str(&format!(
                "\n{} {}\n",
                self.style.ask(&format!("? question{counter}")),
                crate::visible_inline(&q.question)
            ));
            for (n, choice) in q.choices.iter().enumerate() {
                let rec = if n == 0 && q.choices.len() > 1 {
                    self.style.dim("  (recommended)")
                } else {
                    String::new()
                };
                text.push_str(&format!(
                    "  {} {}{rec}\n",
                    self.style.ask(&format!("{}.", n + 1)),
                    crate::visible_inline(choice)
                ));
            }
            let how = match (q.choices.is_empty(), q.multi_select) {
                (true, _) => "type your answer",
                (false, true) => "numbers (e.g. 1,3) or your own answer",
                (false, false) => "a number or your own answer",
            };
            text.push_str(
                &self
                    .style
                    .dim(&format!("  {how} · Enter skips · q dismisses › ")),
            );
            let timeout = self.timeout;
            let reply = tokio::task::spawn_blocking(move || {
                use std::io::Write;
                eprint!("{text}");
                let _ = std::io::stderr().flush();
                // Through the line chat's reader when it runs one, which
                // gives up cleanly when nobody answers in time.
                match (crate::line_input::hub(), timeout) {
                    (Some(hub), Some(limit)) => hub.ask_within(limit),
                    _ => Ok(crate::line_input::read_answer()),
                }
            })
            .await
            .unwrap_or(Ok(None));
            let reply = match reply {
                Ok(reply) => reply,
                Err(()) => {
                    eprintln!(
                        "\n{} no answer in time; Oscar decides",
                        self.style.dim("[clarify]")
                    );
                    answers.resize(questions.len(), Answer::Unanswered);
                    return (answers, Outcome::TimedOut);
                }
            };
            match reply {
                None => {
                    answers.resize(questions.len(), Answer::Unanswered);
                    return (answers, Outcome::Cancelled);
                }
                Some(line) if line.trim().eq_ignore_ascii_case("q") => {
                    answers.resize(questions.len(), Answer::Unanswered);
                    return (answers, Outcome::Cancelled);
                }
                Some(line) => answers.push(parse_reply(q, &line)),
            }
        }
        (answers, Outcome::Submitted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keycaps_map_to_choice_numbers() {
        for (i, k) in KEYCAPS.iter().enumerate() {
            assert_eq!(keycap_number(k), Some(i + 1));
        }
        assert_eq!(keycap_number("1\u{20e3}"), Some(1));
        assert_eq!(keycap_number("✅"), None);
        assert_eq!(keycap_number("9️⃣"), None);
    }
}
