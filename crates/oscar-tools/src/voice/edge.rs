//! Edge TTS: the read-aloud voices Microsoft Edge uses, over the same public
//! websocket the browser opens. No account and no key; the text goes to
//! Microsoft's speech service.
//!
//! One synthesis is one connection: a `speech.config` message (MP3 out), an
//! `ssml` message with the text, then binary `Path:audio` frames until a
//! `Path:turn.end` text frame. The URL carries a `Sec-MS-GEC` token: SHA-256
//! of the current Windows file time (rounded down to five minutes) and the
//! browser's fixed client token. If the service refuses the token because
//! this machine's clock is off, the clock difference from its `Date` header
//! is applied once and the connection retried.

use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_tungstenite::tungstenite::{self, Message, client::IntoClientRequest};

/// The public read-aloud endpoint.
pub const DEFAULT_URL: &str =
    "wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1";
/// A natural voice that reads English well; any Edge voice name works.
pub const DEFAULT_VOICE: &str = "en-US-AriaNeural";
/// The client token every Edge browser sends (public, not a secret).
const CLIENT_TOKEN: &str = "6A5AA1D4EAFF4E9FB37E23D68491D6F4";
/// The Edge release the requests present themselves as.
const EDGE_VERSION: &str = "143.0.3650.75";
const EDGE_MAJOR: &str = "143";
const OUTPUT_FORMAT: &str = "audio-24khz-48kbitrate-mono-mp3";
/// Seconds between the Unix and the Windows epochs.
const WINDOWS_EPOCH: i64 = 11_644_473_600;
/// Text per request; longer text is spoken in pieces and the MP3 frames
/// joined (MP3 concatenates cleanly).
const PIECE_CHARS: usize = 2_000;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const SYNTH_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_AUDIO: usize = super::MAX_AUDIO;

/// The `Sec-MS-GEC` token for a Unix time in seconds.
pub fn sec_ms_gec(unix_secs: i64) -> String {
    let mut ticks = unix_secs + WINDOWS_EPOCH;
    ticks -= ticks.rem_euclid(300);
    let ticks = i128::from(ticks) * 10_000_000;
    let digest = Sha256::digest(format!("{ticks}{CLIENT_TOKEN}").as_bytes());
    digest.iter().map(|b| format!("{b:02X}")).collect()
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// `en-US-AriaNeural` → the long name the service expects; a long name, or
/// anything else, is kept. Only characters a voice name can have pass.
pub fn voice_name(short: &str) -> Result<String, String> {
    let short = short.trim();
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | ' ' | '(' | ')' | ',');
    if short.is_empty() || short.len() > 120 || !short.chars().all(allowed) {
        return Err(format!(
            "'{short}' is not an Edge voice name (such as {DEFAULT_VOICE})"
        ));
    }
    let parts: Vec<&str> = short.splitn(3, '-').collect();
    if parts.len() == 3
        && parts[0].len() >= 2
        && parts[0].chars().all(|c| c.is_ascii_lowercase())
        && parts[1].len() >= 2
        && parts[1].chars().all(|c| c.is_ascii_uppercase())
        && parts[2].ends_with("Neural")
        && !parts[2].contains(' ')
    {
        // Regional variants keep their dash in the name (zh-CN-liaoning-XiaobeiNeural).
        let (region, name) = match parts[2].split_once('-') {
            Some((extra, name)) => (format!("{}-{extra}", parts[1]), name.to_string()),
            None => (parts[1].to_string(), parts[2].to_string()),
        };
        return Ok(format!(
            "Microsoft Server Speech Text to Speech Voice ({}-{region}, {name})",
            parts[0]
        ));
    }
    Ok(short.to_string())
}

/// A speed multiplier as Edge's relative rate: 1.25 → `+25%`.
pub fn rate(speed: Option<f32>) -> String {
    let percent = speed.map_or(0, |s| ((s - 1.0) * 100.0).round() as i32);
    let percent = percent.clamp(-90, 200);
    if percent >= 0 {
        format!("+{percent}%")
    } else {
        format!("{percent}%")
    }
}

/// Text safe inside SSML: the XML specials escaped, characters XML cannot
/// carry dropped.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Split `text` into pieces of at most `limit` characters, at sentence ends
/// or spaces where possible.
pub fn pieces(text: &str, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text.trim();
    while rest.chars().count() > limit {
        let cut = rest
            .char_indices()
            .nth(limit)
            .map(|(i, _)| i)
            .unwrap_or(rest.len());
        let window = &rest[..cut];
        let at = window
            .rfind(['.', '!', '?', ';'])
            .map(|i| i + 1)
            .filter(|i| *i > cut / 3)
            .or_else(|| window.rfind(' ').filter(|i| *i > cut / 3))
            .unwrap_or(cut);
        out.push(rest[..at].trim().to_string());
        rest = rest[at..].trim_start();
    }
    if !rest.is_empty() {
        out.push(rest.to_string());
    }
    out.retain(|p| !p.is_empty());
    out
}

fn timestamp() -> String {
    chrono::Utc::now()
        .format("%a %b %d %Y %H:%M:%S GMT+0000 (Coordinated Universal Time)")
        .to_string()
}

fn hex_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>, String> {
    // The bundled roots, the system store and any configured ca_bundle.
    let roots = oscar_net::root_store();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS setup: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Why a connection failed: refused with a clock hint (the server's time),
/// or anything else.
enum ConnectError {
    Skewed(i64),
    Other(String),
}

async fn connect(base: &str, skew: i64) -> Result<Socket, ConnectError> {
    let separator = if base.contains('?') { '&' } else { '?' };
    let url = format!(
        "{base}{separator}TrustedClientToken={CLIENT_TOKEN}&Sec-MS-GEC={}&Sec-MS-GEC-Version=1-{EDGE_VERSION}&ConnectionId={}",
        sec_ms_gec(now_secs() + skew),
        hex_id()
    );
    let mut request = url
        .into_client_request()
        .map_err(|e| ConnectError::Other(format!("bad Edge TTS URL: {e}")))?;
    let headers = request.headers_mut();
    let mut set = |name: &'static str, value: String| {
        if let Ok(value) = value.parse() {
            headers.insert(name, value);
        }
    };
    set("Pragma", "no-cache".into());
    set("Cache-Control", "no-cache".into());
    set(
        "Origin",
        "chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold".into(),
    );
    set(
        "User-Agent",
        format!(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
             Chrome/{EDGE_MAJOR}.0.0.0 Safari/537.36 Edg/{EDGE_MAJOR}.0.0.0"
        ),
    );
    set("Accept-Language", "en-US,en;q=0.9".into());
    set("Cookie", format!("muid={};", hex_id().to_ascii_uppercase()));
    let connector =
        tokio_tungstenite::Connector::Rustls(tls_config().map_err(ConnectError::Other)?);
    let connect =
        tokio_tungstenite::connect_async_tls_with_config(request, None, false, Some(connector));
    match tokio::time::timeout(CONNECT_TIMEOUT, connect).await {
        Err(_) => Err(ConnectError::Other(
            "Edge TTS did not answer within 20s".into(),
        )),
        Ok(Ok((socket, _))) => Ok(socket),
        Ok(Err(tungstenite::Error::Http(response))) => {
            let status = response.status().as_u16();
            let server_time = response
                .headers()
                .get("date")
                .and_then(|d| d.to_str().ok())
                .and_then(|d| chrono::DateTime::parse_from_rfc2822(d).ok())
                .map(|t| t.timestamp());
            match (status, server_time) {
                (403, Some(server)) => Err(ConnectError::Skewed(server - now_secs())),
                _ => Err(ConnectError::Other(format!(
                    "Edge TTS refused the connection (HTTP {status})"
                ))),
            }
        }
        Ok(Err(e)) => Err(ConnectError::Other(format!(
            "cannot reach Edge TTS: {}",
            oscar_core::redact(&e.to_string())
        ))),
    }
}

/// The header block of a text frame (before the blank line).
fn path_of(header: &str) -> Option<&str> {
    header
        .lines()
        .find_map(|l| l.trim().strip_prefix("Path:"))
        .map(str::trim)
}

/// One piece of text, spoken on one connection.
async fn speak_piece(
    socket: &mut Socket,
    voice: &str,
    rate: &str,
    text: &str,
) -> Result<Vec<u8>, String> {
    let config = format!(
        "X-Timestamp:{}\r\nContent-Type:application/json; charset=utf-8\r\nPath:speech.config\r\n\r\n\
         {{\"context\":{{\"synthesis\":{{\"audio\":{{\"metadataoptions\":{{\"sentenceBoundaryEnabled\":\"false\",\
         \"wordBoundaryEnabled\":\"false\"}},\"outputFormat\":\"{OUTPUT_FORMAT}\"}}}}}}}}\r\n",
        timestamp()
    );
    let ssml = format!(
        "X-RequestId:{}\r\nContent-Type:application/ssml+xml\r\nX-Timestamp:{}Z\r\nPath:ssml\r\n\r\n\
         <speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='en-US'>\
         <voice name='{}'><prosody pitch='+0Hz' rate='{rate}' volume='+0%'>{}</prosody></voice></speak>",
        hex_id(),
        timestamp(),
        escape(voice),
        escape(text)
    );
    let send = |m: String| Message::Text(m.into());
    socket
        .send(send(config))
        .await
        .map_err(|e| format!("Edge TTS: {e}"))?;
    socket
        .send(send(ssml))
        .await
        .map_err(|e| format!("Edge TTS: {e}"))?;
    let mut audio = Vec::new();
    while let Some(frame) = socket.next().await {
        match frame.map_err(|e| format!("Edge TTS: {e}"))? {
            Message::Text(text) => {
                let header = text.split("\r\n\r\n").next().unwrap_or("");
                if path_of(header) == Some("turn.end") {
                    return Ok(audio);
                }
            }
            Message::Binary(data) => {
                if data.len() < 2 {
                    continue;
                }
                let header_len = usize::from(u16::from_be_bytes([data[0], data[1]]));
                if data.len() < 2 + header_len {
                    return Err("Edge TTS sent a damaged audio frame".into());
                }
                let header = String::from_utf8_lossy(&data[2..2 + header_len]);
                if path_of(&header) != Some("audio") {
                    continue;
                }
                audio.extend_from_slice(&data[2 + header_len..]);
                if audio.len() > MAX_AUDIO {
                    return Err(format!("Edge TTS sent more than {MAX_AUDIO} bytes"));
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    if audio.is_empty() {
        Err("Edge TTS closed the connection without audio".into())
    } else {
        // Closed after the audio but before turn.end: keep what came.
        Ok(audio)
    }
}

/// Speak `text` with `voice` at `rate` (`+0%`): MP3 bytes. `base` is the
/// websocket endpoint ([`DEFAULT_URL`] unless configured).
pub async fn synthesize(
    base: &str,
    voice: &str,
    rate: &str,
    text: &str,
) -> Result<Vec<u8>, String> {
    let voice = voice_name(voice)?;
    let mut audio = Vec::new();
    let mut skew = 0i64;
    for piece in pieces(text, PIECE_CHARS) {
        let mut socket = match connect(base, skew).await {
            Ok(socket) => socket,
            Err(ConnectError::Skewed(by)) if skew == 0 => {
                skew = by;
                match connect(base, skew).await {
                    Ok(socket) => socket,
                    Err(ConnectError::Skewed(_)) => {
                        return Err("Edge TTS refused the connection (HTTP 403)".into());
                    }
                    Err(ConnectError::Other(e)) => return Err(e),
                }
            }
            Err(ConnectError::Skewed(_)) => {
                return Err("Edge TTS refused the connection (HTTP 403)".into());
            }
            Err(ConnectError::Other(e)) => return Err(e),
        };
        let spoken = tokio::time::timeout(
            SYNTH_TIMEOUT,
            speak_piece(&mut socket, &voice, rate, &piece),
        )
        .await
        .map_err(|_| {
            format!(
                "Edge TTS did not finish within {}s",
                SYNTH_TIMEOUT.as_secs()
            )
        })??;
        let _ = socket.close(None).await;
        audio.extend(spoken);
        if audio.len() > MAX_AUDIO {
            return Err(format!("Edge TTS sent more than {MAX_AUDIO} bytes"));
        }
    }
    if audio.is_empty() {
        return Err("Edge TTS returned no audio".into());
    }
    Ok(audio)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_follows_the_five_minute_clock() {
        let a = sec_ms_gec(1_700_000_000);
        assert_eq!(a.len(), 64);
        assert!(
            a.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())
        );
        // The same five-minute window gives the same token, the next one not.
        let window_start = 1_700_000_000 - (1_700_000_000 + WINDOWS_EPOCH).rem_euclid(300);
        assert_eq!(sec_ms_gec(window_start), sec_ms_gec(window_start + 299));
        assert_ne!(sec_ms_gec(window_start), sec_ms_gec(window_start + 300));
        // Known value: Windows ticks for the window, then the client token.
        let ticks = i128::from(window_start + WINDOWS_EPOCH) * 10_000_000;
        let expected: String = Sha256::digest(format!("{ticks}{CLIENT_TOKEN}").as_bytes())
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect();
        assert_eq!(a, expected);
    }

    #[test]
    fn voices_rates_and_text() {
        assert_eq!(
            voice_name("en-US-AriaNeural").unwrap(),
            "Microsoft Server Speech Text to Speech Voice (en-US, AriaNeural)"
        );
        assert_eq!(
            voice_name("zh-CN-liaoning-XiaobeiNeural").unwrap(),
            "Microsoft Server Speech Text to Speech Voice (zh-CN-liaoning, XiaobeiNeural)"
        );
        assert!(voice_name("x'/><evil").is_err());
        assert!(voice_name("").is_err());
        assert_eq!(rate(None), "+0%");
        assert_eq!(rate(Some(1.25)), "+25%");
        assert_eq!(rate(Some(0.8)), "-20%");
        assert_eq!(rate(Some(9.0)), "+200%");
        assert_eq!(escape("a < b & 'c'\n"), "a &lt; b &amp; &apos;c&apos; ");
        let long = "One sentence here. ".repeat(300);
        let parts = pieces(&long, 2000);
        assert!(parts.len() > 2);
        assert!(parts.iter().all(|p| p.chars().count() <= 2000));
        assert!(parts[0].ends_with('.'));
        assert_eq!(pieces("  short  ", 2000), vec!["short"]);
    }
}
