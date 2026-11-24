//! `/browser` in the terminal chats: what the browser tool drives, and
//! attaching it to the user's running Chrome over the DevTools Protocol
//! (`/browser connect [url]`; Chrome started with
//! `--remote-debugging-port=9222`). The chat keeps one browser tool across
//! agent rebuilds, so an attachment lasts for the chat.
//!
//! Not offered in chat gateways: a message in a chat room must not point
//! the host's browser tool at a browser on the host.

use oscar_browser::BrowserTool;
use std::sync::Arc;

/// Where Chrome listens when started with `--remote-debugging-port=9222`.
pub const DEFAULT_CDP_URL: &str = "http://127.0.0.1:9222";

/// A `/browser` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserCommand {
    Status,
    Connect(String),
    Disconnect,
    Close,
    Usage,
}

pub fn parse(rest: &str) -> BrowserCommand {
    let mut words = rest.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (None, _, _) | (Some("status"), None, _) => BrowserCommand::Status,
        (Some("connect" | "attach"), None, _) => BrowserCommand::Connect(DEFAULT_CDP_URL.into()),
        (Some("connect" | "attach"), Some(url), None) => {
            // A bare port or host:port means http on it.
            let url = if url.chars().all(|c| c.is_ascii_digit()) {
                format!("http://127.0.0.1:{url}")
            } else if !url.contains("://") {
                format!("http://{url}")
            } else {
                url.to_string()
            };
            BrowserCommand::Connect(url)
        }
        (Some("disconnect" | "detach"), None, _) => BrowserCommand::Disconnect,
        (Some("close"), None, _) => BrowserCommand::Close,
        _ => BrowserCommand::Usage,
    }
}

pub const USAGE: &str = "usage: /browser [status] · /browser connect [url] (default \
http://127.0.0.1:9222: Chrome started with --remote-debugging-port=9222) · /browser disconnect · \
/browser close";

/// Carry out `command` on `tool` (or say there is none); the text is for
/// the chat.
pub async fn run(tool: Option<Arc<BrowserTool>>, command: BrowserCommand) -> String {
    let Some(tool) = tool else {
        return match command {
            BrowserCommand::Usage => USAGE.into(),
            _ => "The browser tool is not offered here (no browser backend is usable: `oscar \
                  doctor` says why). /browser connect [url] attaches to your running Chrome."
                .into(),
        };
    };
    match command {
        BrowserCommand::Status => tool.status().await,
        BrowserCommand::Connect(url) => match tool.attach(&url).await {
            Ok(said) => format!(
                "{said} Oscar still asks before each browser action. /browser disconnect lets it go."
            ),
            Err(why) => format!(
                "Not connected: {why}. Start Chrome with --remote-debugging-port=9222 (Chrome 136 \
                 and later also want --user-data-dir pointing at a separate folder), then \
                 /browser connect again."
            ),
        },
        BrowserCommand::Disconnect => match tool.detach().await {
            Some(url) => format!(
                "Let go of the browser at {url} (it keeps running; the tabs Oscar opened are \
                 closed)."
            ),
            None => "The browser tool was not attached to a running browser.".into(),
        },
        BrowserCommand::Close => {
            if tool.close_session().await {
                "Browser sessions closed.".into()
            } else {
                "No browser session was open.".into()
            }
        }
        BrowserCommand::Usage => USAGE.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_parse() {
        assert_eq!(parse(""), BrowserCommand::Status);
        assert_eq!(parse("status"), BrowserCommand::Status);
        assert_eq!(
            parse("connect"),
            BrowserCommand::Connect(DEFAULT_CDP_URL.into())
        );
        assert_eq!(
            parse("connect 9333"),
            BrowserCommand::Connect("http://127.0.0.1:9333".into())
        );
        assert_eq!(
            parse("connect localhost:9222"),
            BrowserCommand::Connect("http://localhost:9222".into())
        );
        assert_eq!(
            parse("connect ws://127.0.0.1:9222/devtools/browser/x"),
            BrowserCommand::Connect("ws://127.0.0.1:9222/devtools/browser/x".into())
        );
        assert_eq!(parse("disconnect"), BrowserCommand::Disconnect);
        assert_eq!(parse("close"), BrowserCommand::Close);
        assert_eq!(parse("fly away"), BrowserCommand::Usage);
    }
}
