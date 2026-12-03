//! A stdio server's stderr. It never reaches the terminal: in the
//! full-screen chat a server's log lines would draw over the screen and stay
//! there. Each line goes to Oscar's log under the server's name (the chat
//! screen's log file while it runs, the gateway's log, stderr for a plain
//! command), and the last few are kept so a server that fails to start says
//! why in the error.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

/// The longest stretch of one line kept; the rest of that line is dropped.
const LINE_MAX: usize = 4096;
/// Lines kept for an error.
const TAIL_LINES: usize = 8;
/// Characters of those lines an error carries (the end of them).
const TAIL_CHARS: usize = 600;

/// Follows one server's stderr until it closes.
pub(crate) struct Stderr {
    tail: Arc<Mutex<VecDeque<String>>>,
    reader: tokio::task::JoinHandle<()>,
}

impl Stderr {
    /// Read `stream` line by line in the background. Dropping the result
    /// leaves the reading going: the lines are logged for as long as the
    /// server writes them.
    pub(crate) fn follow<R>(server: &str, stream: R) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
    {
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let kept = tail.clone();
        let server = server.to_string();
        let reader = tokio::spawn(async move {
            let mut reader = BufReader::new(stream);
            let mut line = Vec::new();
            loop {
                let (used, ends) = match reader.fill_buf().await {
                    Ok(buf) if !buf.is_empty() => {
                        let (used, ends) = match buf.iter().position(|&b| b == b'\n') {
                            Some(i) => (i + 1, true),
                            None => (buf.len(), false),
                        };
                        let room = LINE_MAX.saturating_sub(line.len());
                        line.extend_from_slice(&buf[..used.min(room)]);
                        (used, ends)
                    }
                    _ => break,
                };
                reader.consume(used);
                if ends {
                    heard(&server, &kept, &line);
                    line.clear();
                }
            }
            if !line.is_empty() {
                heard(&server, &kept, &line);
            }
        });
        Self { tail, reader }
    }

    /// The server's last lines on stderr, joined, once the stream has closed
    /// or `wait` has passed; `None` when it wrote nothing.
    pub(crate) async fn last_words(self, wait: Duration) -> Option<String> {
        let _ = tokio::time::timeout(wait, self.reader).await;
        let tail = self.tail.lock().ok()?;
        if tail.is_empty() {
            return None;
        }
        let joined = tail.iter().cloned().collect::<Vec<_>>().join(" / ");
        Some(keep_end(joined, TAIL_CHARS))
    }
}

fn heard(server: &str, tail: &Mutex<VecDeque<String>>, raw: &[u8]) {
    let text = clean(&String::from_utf8_lossy(raw));
    if text.is_empty() {
        return;
    }
    tracing::info!(server, "mcp server stderr: {text}");
    if let Ok(mut tail) = tail.lock() {
        if tail.len() == TAIL_LINES {
            tail.pop_front();
        }
        tail.push_back(text);
    }
}

/// One line as plain text: terminal escape sequences and other control
/// characters taken out, a tab as a space, the ends trimmed.
pub(crate) fn clean(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                // CSI: parameters, then one final byte.
                Some('[') => {
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ESC \.
                Some(']') => {
                    while let Some(n) = chars.next() {
                        if n == '\x07' {
                            break;
                        }
                        if n == '\x1b' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.trim().to_string()
}

/// The last `max` characters of `text`, marked with … when cut.
fn keep_end(text: String, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text;
    }
    let skip = count - (max - 1);
    format!("…{}", text.chars().skip(skip).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_sequences_and_control_characters_are_taken_out() {
        assert_eq!(clean("\x1b[31merror\x1b[0m:\tno key\r"), "error: no key");
        assert_eq!(
            clean("\x1b]8;;https://x.test\x07link\x1b]8;;\x1b\\ done"),
            "link done"
        );
        assert_eq!(clean("a\x07b\x08c\u{9b}d"), "abcd");
        assert_eq!(clean("  \x1b[2K  "), "");
    }

    #[test]
    fn the_end_is_kept_when_cut() {
        assert_eq!(keep_end("abcdef".into(), 10), "abcdef");
        assert_eq!(keep_end("abcdef".into(), 4), "…def");
    }

    #[tokio::test]
    async fn lines_are_kept_up_to_a_length_and_only_the_last_few() {
        let mut text = String::new();
        for i in 0..20 {
            text.push_str(&format!("line {i}\n"));
        }
        text.push_str(&"x".repeat(LINE_MAX * 3));
        text.push_str("\nlast words, no newline");
        let stderr = Stderr::follow("t", std::io::Cursor::new(text.into_bytes()));
        let tail = stderr.tail.clone();
        let words = stderr.last_words(Duration::from_secs(5)).await.unwrap();
        assert!(words.ends_with("x / last words, no newline"), "{words}");
        let tail = tail.lock().unwrap();
        assert_eq!(tail.len(), TAIL_LINES);
        assert_eq!(tail[0], "line 14");
        assert_eq!(tail[TAIL_LINES - 2].len(), LINE_MAX);
    }

    #[tokio::test]
    async fn nothing_written_is_no_words() {
        let stderr = Stderr::follow("t", std::io::Cursor::new(Vec::new()));
        assert_eq!(stderr.last_words(Duration::from_secs(5)).await, None);
    }
}
