//! One-off requests beside a conversation, never part of it: a side
//! question (`/btw`) answered from a snapshot of the conversation, and the
//! judge that decides whether a standing goal (`/goal`) is reached.
//!
//! Both send the conversation as a plain transcript with no tools offered,
//! so they work with every provider (some refuse tool calls in a history
//! when no tools are defined) and can never act.

use crate::message::{Message, Usage};
use crate::provider::{CompletionRequest, Delta, Provider, ProviderError};

/// The transcript sent with a side request keeps at most this many
/// characters, from the end.
const TRANSCRIPT_CHARS: usize = 48_000;

/// The goal judge reads at most this much of the conversation, from the end.
const JUDGE_CHARS: usize = 16_000;

/// Tokens the goal judge's answer takes at most; it may think first (see
/// [`crate::with_thinking_room`]).
const JUDGE_ANSWER_TOKENS: u32 = 512;

const SIDE_SYSTEM: &str = "You are Oscar, answering a quick side question about the \
conversation below while the main work goes on. You cannot use tools here and nothing you say \
becomes part of that conversation. Answer briefly and directly from what the transcript shows; \
say so when it does not tell.";

const JUDGE_SYSTEM: &str = "You decide whether a standing goal has been reached, from the \
transcript of the work so far. Be strict: done means the goal as stated is achieved and \
verified where it can be, not merely attempted or planned. When it is not done, it is \
blocked if the work cannot go on without the user (it needs their input, a decision, access or \
something only they can give) or the goal cannot be reached as stated; it is not blocked when \
there is still a step the work can take on its own. Reply with one JSON object and nothing \
else: {\"done\": true or false, \"blocked\": true or false, \"reason\": \"one sentence\", \
\"next\": \"the next concrete step when not done and not blocked\"}.";

/// The end of `messages` as a plain transcript of at most `limit`
/// characters.
pub fn transcript_tail(messages: &[Message], limit: usize) -> String {
    let entries = crate::compress::render_for_summary(messages);
    let mut kept: Vec<&str> = Vec::new();
    let mut used = 0usize;
    for entry in entries.iter().rev() {
        let len = entry.chars().count() + 2;
        if used + len > limit && !kept.is_empty() {
            break;
        }
        used += len;
        kept.push(entry);
    }
    kept.reverse();
    let mut text = kept.join("\n\n");
    if text.chars().count() > limit {
        let skip = text.chars().count() - limit;
        text = text.chars().skip(skip).collect();
    }
    if kept.len() < entries.len() {
        text.insert_str(0, "[Earlier parts of the conversation are left out.]\n\n");
    }
    text
}

async fn ask(
    provider: &dyn Provider,
    model: &str,
    system: &str,
    user: String,
    max_tokens: u32,
) -> Result<(String, Usage), ProviderError> {
    let mut request = CompletionRequest::new(
        model.to_string(),
        vec![Message::system(system), Message::user(user)],
    );
    request.max_tokens = max_tokens;
    request.no_tools = true;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<Delta>();
    let completion = provider.complete(request, tx).await?;
    Ok((
        completion.message.content.trim().to_string(),
        completion.usage,
    ))
}

/// Answer `question` from a snapshot of the conversation (`history`).
pub async fn side_question(
    provider: &dyn Provider,
    model: &str,
    history: &[Message],
    question: &str,
    max_tokens: u32,
) -> Result<(String, Usage), ProviderError> {
    let transcript = transcript_tail(history, TRANSCRIPT_CHARS);
    let user = if transcript.trim().is_empty() {
        format!("(The conversation has not started yet.)\n\nSide question: {question}")
    } else {
        format!("The conversation so far:\n\n{transcript}\n\n---\n\nSide question: {question}")
    };
    ask(
        provider,
        model,
        SIDE_SYSTEM,
        user,
        max_tokens.clamp(256, 4_096),
    )
    .await
}

/// The judge's decision on a standing goal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub done: bool,
    pub reason: String,
    /// The next step, when not done.
    pub next: Option<String>,
    /// Not done, and the work cannot go on without the user (or the goal
    /// cannot be reached as stated): the caller pauses instead of carrying
    /// on.
    pub blocked: bool,
    /// The answer could not be read: the caller should not carry on blind.
    pub unclear: bool,
}

/// Read the judge's reply: a JSON object, possibly inside a code fence or
/// with words around it.
pub fn parse_verdict(text: &str) -> Verdict {
    let parsed = text
        .find('{')
        .zip(text.rfind('}'))
        .filter(|(a, b)| a < b)
        .and_then(|(a, b)| serde_json::from_str::<serde_json::Value>(&text[a..=b]).ok());
    let Some(value) = parsed else {
        return Verdict {
            done: false,
            reason: "the judge's answer could not be read".into(),
            next: None,
            blocked: false,
            unclear: true,
        };
    };
    let flag = |key: &str, yes: &str| match value.get(key) {
        Some(serde_json::Value::Bool(b)) => Some(*b),
        Some(serde_json::Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" => Some(true),
            "false" | "no" => Some(false),
            word if word == yes => Some(true),
            _ => None,
        },
        _ => None,
    };
    let done = flag("done", "done");
    let blocked = done == Some(false) && flag("blocked", "blocked") == Some(true);
    let field = |key: &str| {
        value
            .get(key)
            .and_then(|v| v.as_str())
            .map(|s| s.trim().chars().take(400).collect::<String>())
            .filter(|s| !s.is_empty())
    };
    Verdict {
        done: done.unwrap_or(false),
        reason: field("reason").unwrap_or_default(),
        next: field("next"),
        blocked,
        unclear: done.is_none(),
    }
}

/// Whether `goal` is reached, judged from the end of `history`.
pub async fn judge_goal(
    provider: &dyn Provider,
    model: &str,
    goal: &str,
    history: &[Message],
) -> Result<(Verdict, Usage), ProviderError> {
    let transcript = transcript_tail(history, JUDGE_CHARS);
    let user = format!("Standing goal: {goal}\n\nThe work so far:\n\n{transcript}");
    let cap = crate::with_thinking_room(JUDGE_ANSWER_TOKENS);
    let (text, usage) = ask(provider, model, JUDGE_SYSTEM, user, cap).await?;
    Ok((parse_verdict(&text), usage))
}

/// The prompt for one more turn toward a standing goal.
pub fn goal_prompt(goal: &str, verdict: &Verdict) -> String {
    let mut text = format!(
        "[Standing goal, continuing on my own: {goal}]\nNot done yet: {}",
        if verdict.reason.is_empty() {
            "the goal is not reached"
        } else {
            &verdict.reason
        }
    );
    if let Some(next) = &verdict.next {
        text.push_str(&format!("\nNext step: {next}"));
    }
    text.push_str(
        "\nCarry on toward the goal. If it cannot be reached, or you need the user, say so \
         plainly and stop.",
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts_are_read_from_json_with_or_without_fences() {
        let v = parse_verdict("```json\n{\"done\": true, \"reason\": \"tests pass\"}\n```");
        assert!(v.done && !v.unclear);
        assert_eq!(v.reason, "tests pass");
        let v = parse_verdict(
            "Sure: {\"done\": \"no\", \"reason\": \"two tests fail\", \"next\": \"fix them\"}",
        );
        assert!(!v.done && !v.unclear);
        assert_eq!(v.next.as_deref(), Some("fix them"));
        let v = parse_verdict("I think it is done.");
        assert!(!v.done && v.unclear, "no JSON: not done, and unclear");
        let v = parse_verdict("{\"reason\": \"?\"}");
        assert!(v.unclear);
    }

    #[test]
    fn a_goal_that_needs_the_user_is_blocked() {
        let v = parse_verdict(
            "{\"done\": false, \"blocked\": true, \"reason\": \"it needs the database password\"}",
        );
        assert!(!v.done && v.blocked && !v.unclear);
        assert_eq!(v.reason, "it needs the database password");
        let v = parse_verdict("{\"done\": \"no\", \"blocked\": \"yes\"}");
        assert!(v.blocked);
        // Done wins; an unreadable or missing "blocked" is not blocked.
        assert!(!parse_verdict("{\"done\": true, \"blocked\": true}").blocked);
        assert!(!parse_verdict("{\"done\": false, \"blocked\": \"maybe\"}").blocked);
        assert!(!parse_verdict("{\"done\": false}").blocked);
        assert!(
            !parse_verdict("{\"blocked\": true}").blocked,
            "no verdict: unclear"
        );
    }

    /// A model that thinks `thinking` tokens before it answers `answer`,
    /// its thinking counted against the request's cap, as most APIs count
    /// it: a cap it spends thinking leaves an empty reply, cut off.
    struct Thinks {
        thinking: u32,
        answer: &'static str,
    }

    #[async_trait::async_trait]
    impl Provider for Thinks {
        fn name(&self) -> &str {
            "thinks"
        }

        async fn complete(
            &self,
            request: CompletionRequest,
            _sink: crate::provider::DeltaSink,
        ) -> Result<crate::provider::Completion, ProviderError> {
            let room = request.max_tokens >= self.thinking + 100;
            Ok(crate::provider::Completion {
                message: Message::assistant(if room { self.answer } else { "" }, Vec::new()),
                usage: Usage::default(),
                stop: if room {
                    crate::StopReason::EndTurn
                } else {
                    crate::StopReason::MaxTokens
                },
            })
        }
    }

    #[tokio::test]
    async fn the_goal_judge_leaves_a_thinking_model_room() {
        let history = [Message::user("make the tests pass")];
        let answer = "{\"done\": true, \"reason\": \"all tests pass\"}";
        let thinks = |thinking| Thinks { thinking, answer };
        let (verdict, _) = judge_goal(&thinks(2_000), "m", "tests pass", &history)
            .await
            .unwrap();
        assert!(verdict.done && !verdict.unclear, "{verdict:?}");
        // Thinking past even that: unclear, so nothing carries on blind.
        let (verdict, _) = judge_goal(&thinks(20_000), "m", "tests pass", &history)
            .await
            .unwrap();
        assert!(!verdict.done && verdict.unclear, "{verdict:?}");
    }

    #[test]
    fn the_transcript_keeps_the_end() {
        let mut messages = Vec::new();
        for i in 0..50 {
            messages.push(Message::user(format!("question {i} {}", "x".repeat(200))));
            messages.push(Message::assistant(format!("answer {i}"), Vec::new()));
        }
        let text = transcript_tail(&messages, 2_000);
        assert!(text.chars().count() <= 2_000 + 60);
        assert!(text.contains("answer 49"));
        assert!(!text.contains("question 0 "));
        assert!(text.starts_with("[Earlier parts"));
        assert!(goal_prompt("ship it", &parse_verdict("{\"done\":false}")).contains("ship it"));
    }
}
