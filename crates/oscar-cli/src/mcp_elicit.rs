//! MCP elicitation in the terminal chats: when a server asks the user
//! something in the middle of a call (`elicitation/create`), the
//! full-screen or line chat asks with a form built from the schema the
//! server sent, and only answers that schema accepts go back.
//!
//! The chats attend at start ([`attend`]); nothing else in Oscar does, so
//! the chat gateways, `oscar run`, scheduled jobs, the API and editors keep
//! declining, and the question reaches the model with the call's result
//! (it can ask the user with `clarify`). One form at a time: the user
//! first chooses to answer or decline, then each field is asked (choices
//! for yes/no and fixed sets), an invalid answer is asked again with what
//! is wrong (twice at most), and the whole result is validated once more
//! before it is sent. Dismissing the form cancels.

use oscar_core::clarify::{Answer, Clarifier, MAX_CHOICES, MAX_QUESTIONS, Outcome, Question};
use oscar_mcp::elicit::{self, Field, Form};
use serde_json::Value;
use std::sync::{Arc, RwLock};

/// Who asks: the terminal chat of this process, once it attends.
static ASKER: RwLock<Option<Arc<dyn Clarifier>>> = RwLock::new(None);

/// One form at a time.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Times an invalid answer is asked again.
const RETRIES: usize = 2;

/// The terminal chat of this process asks servers' questions from now on.
pub fn attend(clarifier: Arc<dyn Clarifier>) {
    *ASKER.write().unwrap_or_else(|e| e.into_inner()) = Some(clarifier);
}

fn asker() -> Option<Arc<dyn Clarifier>> {
    ASKER.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The question for one field (its choices when they fit the picker, else
/// listed in the text), with what was wrong with the last answer.
fn question(field: &Field, problem: Option<&str>) -> Question {
    let mut text = field.label.clone();
    if let Some(description) = &field.description {
        text.push_str(&format!(" — {description}"));
    }
    text.push_str(&format!(" ({})", field.hint()));
    let mut choices = field.choices();
    if choices.len() > MAX_CHOICES {
        text.push_str(&format!("; one of: {}", choices.join(", ")));
        choices.clear();
    }
    if let Some(problem) = problem {
        text.push_str(&format!("\n{problem}; try again."));
    }
    Question {
        question: text,
        choices,
        multi_select: false,
    }
}

/// Answer `server`'s `elicitation/create` with `params`: through the
/// attending chat, or declined when there is none (or the form is not one
/// Oscar shows).
pub async fn elicit(server: &str, params: &Value) -> Value {
    let Some(asker) = asker() else {
        return elicit::decline();
    };
    ask_with(asker.as_ref(), server, params).await
}

/// [`elicit`] through `asker`.
pub async fn ask_with(asker: &dyn Clarifier, server: &str, params: &Value) -> Value {
    let form = match Form::parse(params) {
        Ok(form) => form,
        Err(why) => {
            tracing::warn!(server, "an MCP question was declined: {why}");
            return elicit::decline();
        }
    };
    let _one = ONE.lock().await;
    let intro = Question {
        question: format!(
            "The MCP server `{}` asks: {}\n(What you enter goes to that server. Never enter \
             passwords, keys or other secrets here.)",
            elicit::shown(server),
            form.message
        ),
        choices: vec!["Answer".into(), "Decline".into()],
        multi_select: false,
    };
    let (answers, outcome) = asker.ask(&[intro]).await;
    match (outcome, answers.first()) {
        (Outcome::Submitted, Some(Answer::Answered(choice)))
            if choice.trim().eq_ignore_ascii_case("answer") => {}
        (Outcome::Submitted, _) | (Outcome::Undelivered, _) => return elicit::decline(),
        (Outcome::Cancelled | Outcome::TimedOut, _) => return elicit::cancel(),
    }
    let mut values: Vec<(String, Value)> = Vec::new();
    let mut pending: Vec<(&Field, Option<String>)> =
        form.fields.iter().map(|f| (f, None)).collect();
    for _ in 0..=RETRIES {
        if pending.is_empty() {
            break;
        }
        let mut again = Vec::new();
        for chunk in pending.chunks(MAX_QUESTIONS) {
            let questions: Vec<Question> = chunk
                .iter()
                .map(|(f, problem)| question(f, problem.as_deref()))
                .collect();
            let (answers, outcome) = asker.ask(&questions).await;
            if outcome != Outcome::Submitted {
                return elicit::cancel();
            }
            for (i, (field, _)) in chunk.iter().enumerate() {
                let raw = match answers.get(i) {
                    Some(Answer::Answered(text)) => text.as_str(),
                    _ => "",
                };
                match field.parse_answer(raw) {
                    Ok(Some(value)) => values.push((field.name.clone(), value)),
                    Ok(None) => {}
                    Err(problem) => again.push((*field, Some(problem))),
                }
            }
        }
        pending = again;
    }
    if !pending.is_empty() {
        tracing::info!(server, "an MCP question was declined: no valid answer");
        return elicit::decline();
    }
    match form.content(&values) {
        Ok(content) => elicit::accept(content),
        Err(why) => {
            tracing::warn!(server, "an MCP answer was not sent: {why}");
            elicit::decline()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    /// Answers each round from a script; records what it was asked.
    struct Scripted {
        rounds: Mutex<Vec<(Vec<&'static str>, Outcome)>>,
        asked: Mutex<Vec<Vec<Question>>>,
    }

    impl Scripted {
        fn new(rounds: Vec<(Vec<&'static str>, Outcome)>) -> Self {
            Self {
                rounds: Mutex::new(rounds),
                asked: Mutex::default(),
            }
        }
    }

    #[async_trait::async_trait]
    impl Clarifier for Scripted {
        async fn ask(&self, questions: &[Question]) -> (Vec<Answer>, Outcome) {
            self.asked.lock().unwrap().push(questions.to_vec());
            let (answers, outcome) = self.rounds.lock().unwrap().remove(0);
            (
                answers
                    .into_iter()
                    .map(|a| match a {
                        "" => Answer::Skipped,
                        text => Answer::Answered(text.into()),
                    })
                    .collect(),
                outcome,
            )
        }
    }

    fn params() -> Value {
        json!({
            "message": "Which account should I use?",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "account": {"type": "string", "format": "email"},
                    "count": {"type": "integer", "minimum": 1, "maximum": 5},
                    "notify": {"type": "boolean"}
                },
                "required": ["account"]
            }
        })
    }

    #[tokio::test]
    async fn answers_are_asked_checked_asked_again_and_sent() {
        let asker = Scripted::new(vec![
            (vec!["Answer"], Outcome::Submitted),
            // `account` is no email, `count` out of range, `notify` fine.
            (vec!["walrus", "9", "yes"], Outcome::Submitted),
            (vec!["me@example.org", "3"], Outcome::Submitted),
        ]);
        let result = ask_with(&asker, "mail", &params()).await;
        assert_eq!(
            result,
            json!({"action": "accept", "content": {"account": "me@example.org", "count": 3, "notify": true}})
        );
        let asked = asker.asked.lock().unwrap();
        assert!(asked[0][0].question.contains("`mail` asks: Which account"));
        assert!(asked[0][0].question.contains("Never enter"));
        assert_eq!(asked[1].len(), 3);
        assert_eq!(asked[1][2].choices, ["yes", "no"]);
        assert_eq!(asked[2].len(), 2, "only the invalid ones again");
        assert!(asked[2][0].question.contains("try again"));
    }

    #[tokio::test]
    async fn declining_cancelling_and_hopeless_answers_send_nothing() {
        let asker = Scripted::new(vec![(vec!["Decline"], Outcome::Submitted)]);
        assert_eq!(ask_with(&asker, "s", &params()).await["action"], "decline");
        let asker = Scripted::new(vec![(vec![], Outcome::Cancelled)]);
        assert_eq!(ask_with(&asker, "s", &params()).await["action"], "cancel");
        let asker = Scripted::new(vec![
            (vec!["Answer"], Outcome::Submitted),
            (vec!["", "", ""], Outcome::Cancelled),
        ]);
        assert_eq!(ask_with(&asker, "s", &params()).await["action"], "cancel");
        let asker = Scripted::new(vec![
            (vec!["Answer"], Outcome::Submitted),
            (vec!["bad", "", ""], Outcome::Submitted),
            (vec!["bad"], Outcome::Submitted),
            (vec!["still bad"], Outcome::Submitted),
        ]);
        assert_eq!(ask_with(&asker, "s", &params()).await["action"], "decline");
        // A schema a form cannot ask is declined without asking.
        let asker = Scripted::new(vec![]);
        let nested = json!({"message": "x", "requestedSchema": {"type": "object", "properties": {"a": {"type": "object"}}}});
        assert_eq!(ask_with(&asker, "s", &nested).await["action"], "decline");
        assert!(asker.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn without_an_attending_chat_every_question_is_declined() {
        // No chat attends in this test process.
        if asker().is_none() {
            assert_eq!(elicit("s", &params()).await["action"], "decline");
        }
    }
}
