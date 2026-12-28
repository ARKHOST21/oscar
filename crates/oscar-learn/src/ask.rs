//! One question to a model whose answer is JSON, asked once more when the
//! answer cannot be used: a small model leaves out a brace now and then, a
//! thinking one can think until there is no room to answer.

use oscar_core::{CompletionRequest, Message, Provider, ProviderError, ReasoningEffort};

/// Why there is no answer.
pub(crate) enum Failed {
    /// The model could not be asked.
    Provider(ProviderError),
    /// It answered, twice, and neither could be used: why the last one.
    Answer(String),
}

/// What `read` makes of the answer to `messages`, in at most `tokens`
/// tokens. `read` says in words for the model why an answer is of no use.
pub(crate) async fn ask<T>(
    provider: &dyn Provider,
    model: &str,
    mut messages: Vec<Message>,
    tokens: u32,
    read: impl Fn(&str) -> Result<T, String>,
) -> Result<T, Failed> {
    let mut reasoning = None;
    let mut first: Option<String> = None;
    loop {
        let mut request = CompletionRequest::new(model, messages.clone());
        request.max_tokens = tokens;
        request.temperature = 0.0;
        request.reasoning = reasoning;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let reply = match (provider.complete(request, tx).await, &first) {
            (Ok(reply), _) => reply,
            (Err(e), None) => return Err(Failed::Provider(e)),
            // It may not take the setting.
            (Err(_), Some(why)) if reasoning.is_some() => {
                return Err(Failed::Answer(why.clone()));
            }
            (Err(e), Some(_)) => return Err(Failed::Provider(e)),
        };
        let cut = reply.cut_off();
        let reply = reply.message.content;
        let why = match read(&reply) {
            Ok(answer) => return Ok(answer),
            Err(_) if cut => format!("the answer was cut off at {tokens} tokens"),
            Err(why) => why,
        };
        if first.is_some() {
            return Err(Failed::Answer(why));
        }
        if cut {
            reasoning = Some(ReasoningEffort::Low);
        } else {
            messages.push(Message::assistant(reply, Vec::new()));
            messages.push(Message::user(format!(
                "That cannot be used: {why}. Reply again with the whole JSON, corrected, and \
                 nothing else."
            )));
        }
        first = Some(why);
    }
}
