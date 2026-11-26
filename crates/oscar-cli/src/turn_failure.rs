//! What a chat hears when a turn fails: what happened and what to do, in
//! plain words. A generic "please resend" is never the answer: a request
//! the provider refuses, or a conversation too long for the model, fails
//! the same way when it is sent again.

use oscar_core::{AgentError, ProviderError};

/// The reply for a turn that ended in `error`. `prefix` is the chat's
/// command prefix (`!` or `/`).
pub(crate) fn chat_reply(error: &AgentError, model: &str, prefix: &str) -> String {
    let p = prefix;
    match error {
        AgentError::Provider(e) => provider_reply(e, model, p),
        AgentError::Tool(e) => format!(
            "A tool failed in a way I couldn't recover from ({}). Send {p}retry to try again, \
             or start fresh with {p}new if it keeps happening.",
            short(&e.to_string())
        ),
        other => format!(
            "I couldn't finish that ({}). Send {p}retry to try again, or start fresh with \
             {p}new if it keeps happening.",
            short(&other.to_string())
        ),
    }
}

fn provider_reply(e: &ProviderError, model: &str, p: &str) -> String {
    let provider = e.provider();
    if e.is_context_overflow() {
        return format!(
            "This conversation has grown too long for {model} to read, and I couldn't shrink \
             it enough. Start fresh with {p}new (this conversation stays saved), or try \
             {p}compress. A model with a bigger context window also works ({p}model)."
        );
    }
    match e {
        ProviderError::NotConfigured(what) => format!(
            "{model} can't be reached: {} is not set up. `oscar doctor` on the machine I run \
             on shows what is missing.",
            short(what)
        ),
        ProviderError::Http {
            status: 401 | 403, ..
        } => format!(
            "{provider} refused the key or sign-in, so {model} can't be reached. `oscar \
             doctor` on the machine I run on shows which one."
        ),
        ProviderError::Http { status: 402, .. } => format!(
            "{provider} says the account's credit is used up, so {model} can't answer. Top it \
             up, or switch models with {p}model."
        ),
        ProviderError::Http { status: 404, .. } => {
            format!("{provider} doesn't know the model '{model}'. Pick another with {p}model.")
        }
        _ if e.is_transient() => format!(
            "{provider} didn't answer ({}). Wait a minute and send {p}retry, or switch models \
             with {p}model.",
            e.short_reason()
        ),
        ProviderError::Http {
            status: 429, body, ..
        } => format!(
            "{provider} says the account's quota is used up, so {model} can't answer ({}). \
             Wait for it to reset, or switch models with {p}model.",
            short(&words(body))
        ),
        ProviderError::Http { status, body, .. } => format!(
            "{provider} rejected this request (HTTP {status}: {}), so sending it again won't \
             help. Start fresh with {p}new (this conversation stays saved), or switch models \
             with {p}model.",
            short(&words(body))
        ),
        ProviderError::Api { message, .. } => format!(
            "{provider} reported: {}. Send {p}retry, or switch models with {p}model if it keeps \
             happening.",
            short(message.trim_end_matches('.'))
        ),
        other => format!(
            "{provider} sent an answer I couldn't use ({}). Send {p}retry, or start fresh with \
             {p}new if it keeps happening.",
            short(&other.to_string())
        ),
    }
}

/// The provider's own words from an error body: its `error.message` (or
/// `message`, or `detail`) when the body is JSON, else the body.
fn words(body: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    let said = [
        &v["error"]["message"],
        &v["message"],
        &v["detail"],
        &v["error"],
    ]
    .into_iter()
    .find_map(|x| x.as_str().map(str::to_string));
    said.unwrap_or_else(|| body.to_string())
}

/// One line, at most 200 characters, secrets masked.
fn short(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = oscar_core::redact(&line);
    if line.chars().count() <= 200 {
        return line;
    }
    let kept: String = line.chars().take(200).collect();
    format!("{kept}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http(status: u16, body: &str) -> AgentError {
        AgentError::Provider(ProviderError::http("deepseek", status, body))
    }

    #[test]
    fn an_overflow_names_the_way_out() {
        let r = chat_reply(
            &http(
                400,
                r#"{"error":{"message":"This model's maximum context length is 131072 tokens"}}"#,
            ),
            "deepseek-v4-flash",
            "!",
        );
        assert!(r.contains("too long for deepseek-v4-flash"), "{r}");
        assert!(r.contains("!new") && r.contains("!compress"), "{r}");
        let big = chat_reply(&http(413, "Request Entity Too Large"), "m", "/");
        assert!(big.contains("too long") && big.contains("/new"), "{big}");
    }

    #[test]
    fn a_refused_request_says_resending_will_not_help_and_quotes_the_provider() {
        let r = chat_reply(
            &http(
                400,
                r#"{"error":{"message":"Invalid tool_call_id: call_9"}}"#,
            ),
            "m",
            "!",
        );
        assert!(r.contains("deepseek rejected this request"), "{r}");
        assert!(r.contains("Invalid tool_call_id: call_9"), "{r}");
        assert!(r.contains("won't help") && r.contains("!new"), "{r}");
        assert!(!r.contains("resend the message"));
    }

    #[test]
    fn passing_trouble_suggests_retry_and_lasting_trouble_does_not() {
        let busy = chat_reply(&http(503, "overloaded"), "m", "!");
        assert!(
            busy.contains("!retry") && busy.contains("Wait a minute"),
            "{busy}"
        );
        let key = chat_reply(&http(401, "invalid api key"), "m", "!");
        assert!(
            key.contains("refused the key") && key.contains("oscar doctor"),
            "{key}"
        );
        let quota = chat_reply(
            &http(429, r#"{"error":{"message":"insufficient_quota"}}"#),
            "m",
            "!",
        );
        assert!(quota.contains("quota is used up"), "{quota}");
        let gone = chat_reply(&http(404, "no such model"), "x-1", "!");
        assert!(gone.contains("doesn't know the model 'x-1'"), "{gone}");
    }

    #[test]
    fn secrets_in_what_the_provider_said_are_masked() {
        let r = chat_reply(
            &http(
                400,
                r#"{"error":{"message":"bad key sk-abcdefghijklmnopqrstuvwxyz123456"}}"#,
            ),
            "m",
            "!",
        );
        assert!(!r.contains("sk-abcdefghijklmnopqrstuvwxyz123456"), "{r}");
    }

    #[test]
    fn a_rate_limit_worded_like_an_overflow_is_not_one() {
        let r = chat_reply(
            &http(400, "token limit per minute exceeded, try again"),
            "m",
            "!",
        );
        assert!(!r.contains("too long"), "{r}");
    }
}
