//! Voice: text to speech (the `text_to_speech` tool) and speech to text (a
//! [`Transcriber`] the gateways and the full-screen chat use).
//!
//! Backends:
//! - TTS: Edge TTS (Microsoft's free read-aloud voices; the default when
//!   nothing else is configured, see [`tts_effective`]), an OpenAI-compatible
//!   `POST {base}/audio/speech` (OpenAI, DeepInfra, a local server),
//!   ElevenLabs, MiniMax, Mistral, Gemini, xAI, or a local command (a
//!   template, with `piper` and `espeak-ng` presets).
//! - STT: an OpenAI-compatible `POST {base}/audio/transcriptions` (OpenAI
//!   Whisper, Groq, DeepInfra), Mistral, xAI, ElevenLabs, a local command (a
//!   template, with a `whisper.cpp` preset that is found by itself when
//!   `whisper-cli` and a model are installed), or `path`: no transcript, the
//!   audio file is handed to the model.
//!
//! Settings come through a name lookup (environment, `credentials.env`,
//! `config.toml`), so the CLI decides where names are read from and tests
//! pass a map. Keys are held as [`Secret`] and never printed.

mod edge;
pub mod long;

pub use edge::{
    DEFAULT_URL as EDGE_TTS_URL, DEFAULT_VOICE as EDGE_DEFAULT_VOICE, sec_ms_gec as edge_token,
};

use crate::{schema, spec, string_arg};
use async_trait::async_trait;
use base64::Engine;
use oscar_core::{Attachment, Secret, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Longest a backend may take for one request or command.
const TIMEOUT: Duration = Duration::from_secs(120);
/// Largest audio accepted back from a TTS backend.
const MAX_AUDIO: usize = 16 * 1024 * 1024;
/// Largest audio sent to a cloud STT backend (OpenAI's upload limit).
pub const MAX_STT_UPLOAD: usize = 25 * 1024 * 1024;

pub const OPENAI_BASE: &str = "https://api.openai.com/v1";
pub const GROQ_BASE: &str = "https://api.groq.com/openai/v1";
pub const ELEVENLABS_BASE: &str = "https://api.elevenlabs.io";
pub const MISTRAL_BASE: &str = "https://api.mistral.ai/v1";
pub const XAI_BASE: &str = "https://api.x.ai/v1";
pub const DEEPINFRA_BASE: &str = "https://api.deepinfra.com/v1/openai";
pub const MINIMAX_BASE: &str = "https://api.minimax.io/v1/t2a_v2";
pub const GEMINI_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";

/// The programs that are whisper.cpp's command-line front end, by the names
/// its releases and packages give it.
pub const WHISPER_PROGRAMS: &[&str] = &["whisper-cli", "whisper-cpp", "whisper", "main"];

/// A name lookup: environment, then credentials, then config.
pub type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Whether a component is usable, and if not, why and how to turn it on.
#[derive(Debug, Clone)]
pub enum Plan<T> {
    Use(T),
    /// Not configured. The hint says how to turn it on.
    Off {
        hint: String,
    },
    /// Configured, but not usable as configured.
    Unavailable {
        reason: String,
        hint: String,
    },
}

impl<T> Plan<T> {
    pub fn ready(self) -> Option<T> {
        match self {
            Plan::Use(t) => Some(t),
            _ => None,
        }
    }
}

/// An executable on `PATH`.
pub fn which(name: &str) -> Option<PathBuf> {
    which_on(std::env::var("PATH").ok().as_deref(), name)
}

/// An executable on the given search path (`PATH` syntax).
pub fn which_on(path: Option<&str>, name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let candidate = PathBuf::from(name);
        return is_executable(&candidate).then_some(candidate);
    }
    let path = path?;
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

/// An executable on the lookup's `PATH` (the process's when it has none).
pub fn which_in(lookup: Lookup, name: &str) -> Option<PathBuf> {
    match lookup("PATH") {
        Some(path) => which_on(Some(&path), name),
        None => which(name),
    }
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// The OpenAI key, when it really is for OpenAI: a custom `OPENAI_BASE_URL`
/// means the key belongs to some other endpoint, which may not speak audio.
fn openai_key(lookup: Lookup) -> Option<String> {
    let base = lookup("OPENAI_BASE_URL").unwrap_or_default();
    let official = base.is_empty() || base.trim_end_matches('/') == OPENAI_BASE;
    lookup("OPENAI_API_KEY").filter(|_| official)
}

/// Whether Oscar may use free public services that need no key (the
/// keyless web search tier, the Edge voice): on unless `web_keyless` is off.
pub fn keyless_allowed(lookup: Lookup) -> bool {
    !matches!(
        lookup("OSCAR_WEB_KEYLESS")
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref(),
        Some("off" | "false" | "no" | "0")
    )
}

// --- Commands -----------------------------------------------------------------

/// Quote a value for `sh`.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Fill `{name}` placeholders with shell-quoted values; `{{` and `}}` are
/// literal braces. Unknown names are left as written.
pub fn fill_template(template: &str, vars: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if let Some(after) = tail.strip_prefix("{{") {
            out.push('{');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("}}") {
            out.push('}');
            rest = after;
        } else if tail.starts_with('{')
            && let Some(end) = tail.find('}')
            && let Some((_, value)) = vars.iter().find(|(k, _)| *k == &tail[1..end])
        {
            out.push_str(&shell_quote(value));
            rest = &tail[end + 1..];
        } else {
            out.push_str(&tail[..1]);
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Run a filled command line with `sh -c`, with `stdin` piped in. Variables
/// that look like credentials are removed from its environment.
async fn run_command(command: &str, stdin: Option<&[u8]>) -> Result<Vec<u8>, String> {
    use tokio::io::AsyncWriteExt;
    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c").arg(command).kill_on_drop(true);
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if ["KEY", "TOKEN", "SECRET", "PASSWORD"]
            .iter()
            .any(|w| upper.contains(w))
        {
            cmd.env_remove(&name);
        }
    }
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("cannot run sh: {e}"))?;
    if let Some(mut pipe) = child.stdin.take() {
        if let Some(input) = stdin {
            let _ = pipe.write_all(input).await;
        }
        drop(pipe);
    }
    let output = tokio::time::timeout(TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| format!("the command did not finish within {}s", TIMEOUT.as_secs()))?
        .map_err(|e| format!("the command failed: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        // The last 400 characters: where a program says what went wrong.
        let start = stderr.char_indices().rev().nth(399).map_or(0, |(i, _)| i);
        return Err(format!(
            "the command exited with {}: {}",
            output.status,
            &stderr[start..]
        ));
    }
    Ok(output.stdout)
}

/// A private scratch directory, removed on drop.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(tag: &str) -> Result<Self, String> {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("oscar-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("temp dir: {e}"))?;
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Percent-encode one URL path segment.
fn encode_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn http_error(service: &str, status: reqwest::StatusCode, body: &str) -> String {
    let body: String = oscar_core::redact(body).chars().take(300).collect();
    format!("{service} returned HTTP {}: {body}", status.as_u16())
}

fn client() -> Result<reqwest::Client, String> {
    oscar_net::builder()
        .timeout(TIMEOUT)
        .build()
        .map_err(|e| e.to_string())
}

// --- Audio conversion -----------------------------------------------------------

/// Opus in Ogg (what chat apps show as a voice note): `audio` as it is when
/// it already is, else converted with `ffmpeg` found on `path`. `None` when
/// there is no ffmpeg or it could not convert.
pub async fn to_ogg_opus(audio: &[u8], path: Option<&str>) -> Option<Vec<u8>> {
    if audio.starts_with(b"OggS") {
        return Some(audio.to_vec());
    }
    let ffmpeg = which_on(path, "ffmpeg")?;
    let scratch = Scratch::new("ogg").ok()?;
    let input = scratch.0.join("input");
    let output = scratch.0.join("voice.ogg");
    std::fs::write(&input, audio).ok()?;
    let command = fill_template(
        "{ffmpeg} -nostdin -loglevel error -y -i {input} -vn -ac 1 -c:a libopus -b:a 32k -f ogg {output}",
        &[
            ("ffmpeg", ffmpeg.display().to_string()),
            ("input", input.display().to_string()),
            ("output", output.display().to_string()),
        ],
    );
    run_command(&command, None).await.ok()?;
    let ogg = std::fs::read(&output).ok()?;
    ogg.starts_with(b"OggS").then_some(ogg)
}

/// A WAV file around raw little-endian PCM.
pub fn wav_from_pcm(pcm: &[u8], sample_rate: u32, channels: u16, bits: u16) -> Vec<u8> {
    let block = channels * (bits / 8);
    let byte_rate = sample_rate * u32::from(block);
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

// --- Text to speech -----------------------------------------------------------

/// Audio container written by TTS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFormat {
    Mp3,
    /// Opus in Ogg: what chat apps play as a voice note.
    Opus,
    Wav,
}

impl AudioFormat {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "mp3" => Some(Self::Mp3),
            "opus" | "ogg" => Some(Self::Opus),
            "wav" => Some(Self::Wav),
            _ => None,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Opus => "ogg",
            Self::Wav => "wav",
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Self::Mp3 => "audio/mpeg",
            Self::Opus => "audio/ogg",
            Self::Wav => "audio/wav",
        }
    }

    fn openai_name(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Opus => "opus",
            Self::Wav => "wav",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Opus => "opus",
            Self::Wav => "wav",
        }
    }

    /// MP3 for a backend that cannot make Opus.
    fn without_opus(self) -> Self {
        match self {
            Self::Opus => Self::Mp3,
            other => other,
        }
    }
}

#[derive(Debug, Clone)]
pub enum TtsBackend {
    /// `POST {base}/audio/speech`. `key` may be empty for a local server.
    /// `name` is what reports call it (openai-compatible, deepinfra).
    OpenAi {
        name: String,
        base: String,
        key: Secret,
        model: String,
        voice: String,
    },
    ElevenLabs {
        base: String,
        key: Secret,
        model: String,
        voice: String,
    },
    /// Microsoft Edge's read-aloud voices over their public websocket.
    Edge {
        url: String,
        voice: String,
        /// Chosen as the free default, not configured.
        free_default: bool,
    },
    /// MiniMax `t2a_v2`: JSON in, hex-encoded audio back.
    MiniMax {
        base: String,
        key: Secret,
        model: String,
        voice: String,
        group: Option<String>,
    },
    /// Mistral (Voxtral) `POST {base}/audio/speech`: base64 audio back.
    Mistral {
        base: String,
        key: Secret,
        model: String,
        voice: String,
    },
    /// Gemini `generateContent` with an audio response: 24 kHz PCM, written
    /// as WAV.
    Gemini {
        base: String,
        key: Secret,
        model: String,
        voice: String,
    },
    /// xAI `POST {base}/tts`.
    Xai {
        base: String,
        key: Secret,
        voice: String,
        language: String,
    },
    /// A command template; `name` is what reports call it.
    Command {
        name: String,
        template: String,
        voice: String,
        model: String,
    },
}

#[derive(Debug, Clone)]
pub struct TtsConfig {
    pub backend: TtsBackend,
    pub format: AudioFormat,
    /// Speaking speed, 1.0 = normal (`tts_speed`); `None` = the voice's own.
    pub speed: Option<f32>,
}

impl TtsConfig {
    /// Backend name and the details worth showing (never the key).
    pub fn describe(&self) -> String {
        let speed = match self.speed {
            Some(s) => format!(", speed {s}"),
            None => String::new(),
        };
        let format = self.format.name();
        match &self.backend {
            TtsBackend::OpenAi {
                name,
                base,
                model,
                voice,
                ..
            } => {
                format!("{name} {base} ({model}, voice {voice}, {format}{speed})")
            }
            TtsBackend::ElevenLabs { model, voice, .. } => {
                format!("elevenlabs ({model}, voice {voice}, {format}{speed})")
            }
            TtsBackend::Edge {
                voice,
                free_default,
                ..
            } => format!(
                "edge-tts (voice {voice}, {format}{speed}; {}the text goes to Microsoft's read-aloud \
                 service)",
                if *free_default {
                    "the free default, no key; "
                } else {
                    ""
                }
            ),
            TtsBackend::MiniMax { model, voice, .. } => {
                format!("minimax ({model}, voice {voice}, {format}{speed})")
            }
            TtsBackend::Mistral { model, voice, .. } => {
                format!("mistral ({model}, voice {voice}, {format})")
            }
            TtsBackend::Gemini { model, voice, .. } => {
                format!("gemini ({model}, voice {voice}, {format})")
            }
            TtsBackend::Xai {
                voice, language, ..
            } => {
                format!("xai (voice {voice}, {language}, {format}{speed})")
            }
            TtsBackend::Command { name, .. } => {
                format!("local command: {name} ({format}{speed})")
            }
        }
    }

    /// Whether this is the free default (nothing was configured).
    pub fn is_free_default(&self) -> bool {
        matches!(
            self.backend,
            TtsBackend::Edge {
                free_default: true,
                ..
            }
        )
    }

    /// Speak `text` of any length: in parts of what one request takes,
    /// cut after sentences, joined into one file where the format allows
    /// (see [`long`]). One part, or several to play or send in order.
    pub async fn synthesize_parts(
        &self,
        text: &str,
        voice: Option<&str>,
    ) -> Result<Vec<Vec<u8>>, String> {
        let parts = long::split_for_speech(text, self.max_chars());
        let mut audio = Vec::with_capacity(parts.len());
        for (i, part) in parts.iter().enumerate() {
            let spoken = self.synthesize(part, voice).await.map_err(|e| {
                if parts.len() > 1 {
                    format!("part {} of {}: {e}", i + 1, parts.len())
                } else {
                    e
                }
            })?;
            audio.push(spoken);
        }
        Ok(match long::join_audio(&audio, self.format) {
            Some(joined) => vec![joined],
            None => audio,
        })
    }

    /// The most characters one request takes.
    pub fn max_chars(&self) -> usize {
        match self.backend {
            TtsBackend::OpenAi { .. } => 4096,
            TtsBackend::Mistral { .. } | TtsBackend::Gemini { .. } => 4000,
            _ => 5000,
        }
    }

    /// Speak `text` (already prepared) in `voice` (or the configured one).
    pub async fn synthesize(&self, text: &str, voice: Option<&str>) -> Result<Vec<u8>, String> {
        match &self.backend {
            TtsBackend::OpenAi {
                name,
                base,
                key,
                model,
                voice: default,
            } => {
                let mut post =
                    client()?.post(format!("{}/audio/speech", base.trim_end_matches('/')));
                if !key.expose().is_empty() {
                    post = post.bearer_auth(key.expose());
                }
                let mut body = json!({
                    "model": model,
                    "voice": voice.unwrap_or(default),
                    "input": text,
                    "response_format": self.format.openai_name(),
                });
                if let Some(speed) = self.speed {
                    body["speed"] = json!(speed.clamp(0.25, 4.0));
                }
                let service = if name == "deepinfra" {
                    "DeepInfra"
                } else {
                    "the speech endpoint"
                };
                read_audio(service, post.json(&body).send().await).await
            }
            TtsBackend::ElevenLabs {
                base,
                key,
                model,
                voice: default,
            } => {
                let output = match self.format {
                    AudioFormat::Opus => "opus_48000_64",
                    // ElevenLabs has no WAV container; MP3 is the safe pick.
                    AudioFormat::Mp3 | AudioFormat::Wav => "mp3_44100_128",
                };
                let url = format!(
                    "{}/v1/text-to-speech/{}?output_format={output}",
                    base.trim_end_matches('/'),
                    encode_segment(voice.unwrap_or(default))
                );
                let mut body = json!({"text": text, "model_id": model});
                if let Some(speed) = self.speed {
                    body["voice_settings"] = json!({"speed": speed.clamp(0.7, 1.2)});
                }
                let post = client()?
                    .post(url)
                    .header("xi-api-key", key.expose())
                    .json(&body);
                read_audio("ElevenLabs", post.send().await).await
            }
            TtsBackend::Edge {
                url,
                voice: default,
                ..
            } => {
                let voice = voice.unwrap_or(default);
                edge::synthesize(url, voice, &edge::rate(self.speed), text)
                    .await
                    .map_err(|e| {
                        if e.contains("without audio") || e.contains("no audio") {
                            format!(
                                "{e} (is the voice '{voice}' an Edge voice, such as {}?)",
                                edge::DEFAULT_VOICE
                            )
                        } else {
                            e
                        }
                    })
            }
            TtsBackend::MiniMax {
                base,
                key,
                model,
                voice: default,
                group,
            } => {
                let mut url = base.clone();
                if let Some(group) = group
                    && !url.contains("GroupId=")
                {
                    let separator = if url.contains('?') { '&' } else { '?' };
                    url = format!("{url}{separator}GroupId={}", encode_segment(group));
                }
                let body = json!({
                    "model": model,
                    "text": text,
                    "stream": false,
                    "voice_setting": {
                        "voice_id": voice.unwrap_or(default),
                        "speed": self.speed.unwrap_or(1.0).clamp(0.5, 2.0),
                        "vol": 1.0,
                        "pitch": 0,
                    },
                    "audio_setting": {
                        "sample_rate": 32000,
                        "bitrate": 128000,
                        "format": if self.format == AudioFormat::Wav { "wav" } else { "mp3" },
                        "channel": 1,
                    },
                });
                let reply = read_json(
                    "MiniMax",
                    client()?
                        .post(url)
                        .bearer_auth(key.expose())
                        .json(&body)
                        .send()
                        .await,
                )
                .await?;
                let status = reply
                    .pointer("/base_resp/status_code")
                    .and_then(|c| c.as_i64())
                    .unwrap_or(0);
                if status != 0 {
                    let message = reply
                        .pointer("/base_resp/status_msg")
                        .and_then(|m| m.as_str())
                        .unwrap_or("unknown error");
                    return Err(format!(
                        "MiniMax refused the request (code {status}): {}",
                        oscar_core::redact(message)
                    ));
                }
                let hex = reply
                    .pointer("/data/audio")
                    .and_then(|a| a.as_str())
                    .ok_or("MiniMax returned no audio")?;
                let audio = decode_hex(hex).ok_or("MiniMax returned audio that is not hex")?;
                checked_audio("MiniMax", audio)
            }
            TtsBackend::Mistral {
                base,
                key,
                model,
                voice: default,
            } => {
                let body = json!({
                    "model": model,
                    "input": text,
                    "voice_id": voice.unwrap_or(default),
                    "response_format": self.format.openai_name(),
                });
                let response = client()?
                    .post(format!("{}/audio/speech", base.trim_end_matches('/')))
                    .bearer_auth(key.expose())
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| format!("Mistral: {e}"))?;
                let json_reply = response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.contains("json"));
                if json_reply {
                    let reply = read_json("Mistral", Ok(response)).await?;
                    let data = reply
                        .get("audio_data")
                        .and_then(|a| a.as_str())
                        .ok_or("Mistral returned no audio")?;
                    let audio = base64::engine::general_purpose::STANDARD
                        .decode(data.trim())
                        .map_err(|_| "Mistral returned audio that is not base64".to_string())?;
                    checked_audio("Mistral", audio)
                } else {
                    read_audio("Mistral", Ok(response)).await
                }
            }
            TtsBackend::Gemini {
                base,
                key,
                model,
                voice: default,
            } => {
                let body = json!({
                    "contents": [{"parts": [{"text": text}]}],
                    "generationConfig": {
                        "responseModalities": ["AUDIO"],
                        "speechConfig": {"voiceConfig": {"prebuiltVoiceConfig": {
                            "voiceName": voice.unwrap_or(default)
                        }}},
                    },
                });
                let reply = read_json(
                    "Gemini",
                    client()?
                        .post(format!(
                            "{}/models/{}:generateContent",
                            base.trim_end_matches('/'),
                            encode_segment(model)
                        ))
                        .header("x-goog-api-key", key.expose())
                        .json(&body)
                        .send()
                        .await,
                )
                .await?;
                let data = reply
                    .pointer("/candidates/0/content/parts")
                    .and_then(|p| p.as_array())
                    .and_then(|parts| {
                        parts.iter().find_map(|p| {
                            p.get("inlineData")
                                .or_else(|| p.get("inline_data"))
                                .and_then(|d| d.get("data"))
                                .and_then(|d| d.as_str())
                        })
                    })
                    .ok_or("Gemini returned no audio")?;
                let pcm = base64::engine::general_purpose::STANDARD
                    .decode(data.trim())
                    .map_err(|_| "Gemini returned audio that is not base64".to_string())?;
                checked_audio("Gemini", wav_from_pcm(&pcm, 24_000, 1, 16))
            }
            TtsBackend::Xai {
                base,
                key,
                voice: default,
                language,
            } => {
                let mut body = json!({
                    "text": text,
                    "voice_id": voice.unwrap_or(default),
                    "language": language,
                });
                if self.format == AudioFormat::Wav {
                    body["output_format"] = json!({"codec": "wav"});
                }
                if let Some(speed) = self.speed {
                    body["speed"] = json!(speed.clamp(0.7, 1.5));
                }
                let post = client()?
                    .post(format!("{}/tts", base.trim_end_matches('/')))
                    .bearer_auth(key.expose())
                    .json(&body);
                read_audio("xAI", post.send().await).await
            }
            TtsBackend::Command {
                template,
                voice: default,
                model,
                ..
            } => {
                let scratch = Scratch::new("tts")?;
                let text_path = scratch.0.join("input.txt");
                let output_path = scratch
                    .0
                    .join(format!("speech.{}", self.format.extension()));
                std::fs::write(&text_path, text).map_err(|e| format!("write input: {e}"))?;
                let command = fill_template(
                    template,
                    &[
                        ("text_path", text_path.display().to_string()),
                        ("input_path", text_path.display().to_string()),
                        ("output_path", output_path.display().to_string()),
                        ("format", self.format.name().to_string()),
                        ("voice", voice.unwrap_or(default).to_string()),
                        ("model", model.clone()),
                        ("speed", self.speed.unwrap_or(1.0).to_string()),
                    ],
                );
                run_command(&command, Some(text.as_bytes())).await?;
                let audio = std::fs::read(&output_path).map_err(|_| {
                    "the command wrote no audio to {output_path}; the template must write there"
                        .to_string()
                })?;
                if audio.is_empty() {
                    return Err("the command wrote an empty audio file".into());
                }
                Ok(audio)
            }
        }
    }
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

fn checked_audio(service: &str, audio: Vec<u8>) -> Result<Vec<u8>, String> {
    if audio.is_empty() {
        return Err(format!("{service} returned no audio"));
    }
    if audio.len() > MAX_AUDIO {
        return Err(format!("{service} returned more than {MAX_AUDIO} bytes"));
    }
    Ok(audio)
}

async fn read_audio(
    service: &str,
    sent: Result<reqwest::Response, reqwest::Error>,
) -> Result<Vec<u8>, String> {
    let response = sent.map_err(|e| format!("{service}: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(http_error(service, status, &body));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("{service}: {e}"))?;
    checked_audio(service, bytes.to_vec())
}

async fn read_json(
    service: &str,
    sent: Result<reqwest::Response, reqwest::Error>,
) -> Result<serde_json::Value, String> {
    let response = sent.map_err(|e| format!("{service}: {e}"))?;
    let status = response.status();
    let body = response
        .bytes()
        .await
        .map_err(|e| format!("{service}: {e}"))?;
    if !status.is_success() {
        return Err(http_error(service, status, &String::from_utf8_lossy(&body)));
    }
    if body.len() > MAX_AUDIO * 3 {
        return Err(format!("{service} returned too much data"));
    }
    serde_json::from_slice(&body)
        .map_err(|_| format!("{service} returned something other than JSON"))
}

fn local_hint(lookup: Lookup) -> String {
    let found: Vec<&str> = ["piper", "espeak-ng"]
        .into_iter()
        .filter(|b| which_in(lookup, b).is_some())
        .collect();
    let local = if found.is_empty() {
        String::new()
    } else {
        format!(
            "; found {} here: set tts_backend = \"{}\"",
            found.join(" and "),
            if found[0] == "piper" {
                "piper"
            } else {
                "espeak"
            }
        )
    };
    format!(
        "set OPENAI_API_KEY or ELEVENLABS_API_KEY, or tts_backend = \"openai\" with tts_base_url \
         for a compatible server, or tts_command for a local program{local}"
    )
}

/// `tts_speed`: a multiplier, 0.25 to 4.
fn speed(lookup: Lookup) -> Result<Option<f32>, String> {
    match lookup("OSCAR_TTS_SPEED") {
        None => Ok(None),
        Some(raw) => match raw.trim().parse::<f32>() {
            Ok(s) if (0.25..=4.0).contains(&s) => Ok(Some(s)),
            _ => Err(format!(
                "tts_speed = \"{raw}\" is not a speed from 0.25 to 4 (1 is normal)"
            )),
        },
    }
}

/// The Edge voice, configured (`tts_backend = "edge"`) or as the free
/// default.
fn edge_config(lookup: Lookup, free_default: bool, speed: Option<f32>) -> TtsConfig {
    TtsConfig {
        backend: TtsBackend::Edge {
            url: lookup("OSCAR_EDGE_TTS_URL").unwrap_or_else(|| edge::DEFAULT_URL.into()),
            voice: lookup("OSCAR_TTS_VOICE").unwrap_or_else(|| edge::DEFAULT_VOICE.into()),
            free_default,
        },
        format: AudioFormat::Mp3,
        speed,
    }
}

/// The TTS configuration from `tts_backend` and friends: what is configured,
/// `Off` when nothing is. See [`tts_effective`] for the free default.
pub fn tts_plan(lookup: Lookup) -> Plan<TtsConfig> {
    let backend = lookup("OSCAR_TTS_BACKEND").map(|b| b.to_ascii_lowercase());
    let explicit_format = match lookup("OSCAR_TTS_FORMAT") {
        Some(raw) => match AudioFormat::parse(&raw) {
            Some(f) => Some(f),
            None => {
                return Plan::Unavailable {
                    reason: format!("tts_format = \"{raw}\" is not mp3, opus or wav"),
                    hint: "fix tts_format".into(),
                };
            }
        },
        None => None,
    };
    let speed = match speed(lookup) {
        Ok(s) => s,
        Err(reason) => {
            return Plan::Unavailable {
                reason,
                hint: "fix tts_speed".into(),
            };
        }
    };
    let voice = lookup("OSCAR_TTS_VOICE");
    let model = lookup("OSCAR_TTS_MODEL");
    let dedicated_base = lookup("OSCAR_TTS_BASE_URL");
    let dedicated_key = lookup("OSCAR_TTS_API_KEY");
    let openai =
        |name: &str, base: String, key: String, model_default: &str, voice_default: &str| {
            TtsConfig {
                backend: TtsBackend::OpenAi {
                    name: name.to_string(),
                    base,
                    key: Secret::new(key),
                    model: model.clone().unwrap_or_else(|| model_default.into()),
                    voice: voice.clone().unwrap_or_else(|| voice_default.into()),
                },
                format: explicit_format.unwrap_or(AudioFormat::Mp3),
                speed,
            }
        };
    let compatible = |base: String, key: String| {
        openai("openai-compatible", base, key, "gpt-4o-mini-tts", "alloy")
    };
    let elevenlabs = |key: String| TtsConfig {
        backend: TtsBackend::ElevenLabs {
            base: lookup("ELEVENLABS_BASE_URL").unwrap_or_else(|| ELEVENLABS_BASE.into()),
            key: Secret::new(key),
            model: model
                .clone()
                .unwrap_or_else(|| "eleven_multilingual_v2".into()),
            voice: voice
                .clone()
                .unwrap_or_else(|| "pNInz6obpgDQGcFmaJgB".into()),
        },
        format: match explicit_format.unwrap_or(AudioFormat::Mp3) {
            AudioFormat::Wav => AudioFormat::Mp3,
            other => other,
        },
        speed,
    };
    let command = |name: &str, template: String| TtsConfig {
        backend: TtsBackend::Command {
            name: name.to_string(),
            template,
            voice: voice.clone().unwrap_or_else(|| "en".into()),
            model: model.clone().unwrap_or_default(),
        },
        format: explicit_format.unwrap_or(AudioFormat::Wav),
        speed,
    };
    // A cloud backend with its own key variable (or OSCAR_TTS_API_KEY), its
    // default base (or tts_base_url).
    let keyed = |var: &str, also: Option<&str>| {
        dedicated_key
            .clone()
            .or_else(|| lookup(var))
            .or_else(|| also.and_then(lookup))
    };
    let base_or = |default: &str| dedicated_base.clone().unwrap_or_else(|| default.into());
    let missing = |name: &str, var: &str| Plan::Unavailable {
        reason: format!("tts_backend is {name} but {var} is not set"),
        hint: format!("add {var} to credentials.env"),
    };

    match backend.as_deref() {
        Some("off" | "none") => Plan::Off {
            hint: "tts_backend = \"off\"".into(),
        },
        Some("edge" | "edge-tts") => Plan::Use(edge_config(lookup, false, speed)),
        Some("openai" | "openai-compatible") => {
            match (
                dedicated_base.clone(),
                dedicated_key.or_else(|| openai_key(lookup)),
            ) {
                (Some(base), key) => Plan::Use(compatible(base, key.unwrap_or_default())),
                (None, Some(key)) => Plan::Use(compatible(OPENAI_BASE.into(), key)),
                (None, None) => Plan::Unavailable {
                    reason: "tts_backend is openai but no key is set".into(),
                    hint: "set OSCAR_TTS_API_KEY or OPENAI_API_KEY, or tts_base_url for a \
                           local server"
                        .into(),
                },
            }
        }
        Some("deepinfra") => match keyed("DEEPINFRA_API_KEY", None) {
            Some(key) => Plan::Use(openai(
                "deepinfra",
                base_or(DEEPINFRA_BASE),
                key,
                "hexgrad/Kokoro-82M",
                "af_bella",
            )),
            None => missing("deepinfra", "DEEPINFRA_API_KEY"),
        },
        Some("elevenlabs") => match lookup("ELEVENLABS_API_KEY") {
            Some(key) => Plan::Use(elevenlabs(key)),
            None => Plan::Unavailable {
                reason: "tts_backend is elevenlabs but ELEVENLABS_API_KEY is not set".into(),
                hint: "add ELEVENLABS_API_KEY to credentials.env".into(),
            },
        },
        Some("minimax") => match keyed("MINIMAX_API_KEY", None) {
            Some(key) => Plan::Use(TtsConfig {
                backend: TtsBackend::MiniMax {
                    base: base_or(MINIMAX_BASE),
                    key: Secret::new(key),
                    model: model.clone().unwrap_or_else(|| "speech-02-hd".into()),
                    voice: voice
                        .clone()
                        .unwrap_or_else(|| "English_expressive_narrator".into()),
                    group: lookup("MINIMAX_GROUP_ID"),
                },
                format: explicit_format.unwrap_or(AudioFormat::Mp3).without_opus(),
                speed,
            }),
            None => missing("minimax", "MINIMAX_API_KEY"),
        },
        Some("mistral") => match keyed("MISTRAL_API_KEY", None) {
            Some(key) => Plan::Use(TtsConfig {
                backend: TtsBackend::Mistral {
                    base: base_or(MISTRAL_BASE),
                    key: Secret::new(key),
                    model: model
                        .clone()
                        .unwrap_or_else(|| "voxtral-mini-tts-2603".into()),
                    voice: voice
                        .clone()
                        .unwrap_or_else(|| "c69964a6-ab8b-4f8a-9465-ec0925096ec8".into()),
                },
                format: explicit_format.unwrap_or(AudioFormat::Mp3),
                speed,
            }),
            None => missing("mistral", "MISTRAL_API_KEY"),
        },
        Some("gemini" | "google") => match keyed("GEMINI_API_KEY", Some("GOOGLE_API_KEY")) {
            Some(key) => Plan::Use(TtsConfig {
                backend: TtsBackend::Gemini {
                    base: base_or(GEMINI_BASE),
                    key: Secret::new(key),
                    model: model
                        .clone()
                        .unwrap_or_else(|| "gemini-2.5-flash-preview-tts".into()),
                    voice: voice.clone().unwrap_or_else(|| "Kore".into()),
                },
                // Gemini speaks raw PCM; Oscar writes it as WAV.
                format: AudioFormat::Wav,
                speed,
            }),
            None => missing("gemini", "GEMINI_API_KEY"),
        },
        Some("xai" | "grok") => match keyed("XAI_API_KEY", None) {
            Some(key) => Plan::Use(TtsConfig {
                backend: TtsBackend::Xai {
                    base: base_or(XAI_BASE),
                    key: Secret::new(key),
                    voice: voice.clone().unwrap_or_else(|| "eve".into()),
                    language: lookup("OSCAR_TTS_LANGUAGE").unwrap_or_else(|| "en".into()),
                },
                format: explicit_format.unwrap_or(AudioFormat::Mp3).without_opus(),
                speed,
            }),
            None => missing("xai", "XAI_API_KEY"),
        },
        Some("command") => match lookup("OSCAR_TTS_COMMAND") {
            Some(template) => Plan::Use(command("tts_command", template)),
            None => Plan::Unavailable {
                reason: "tts_backend is command but tts_command is empty".into(),
                hint: "set tts_command, e.g. \"piper --model ~/voices/en.onnx --output_file \
                       {output_path} < {text_path}\""
                    .into(),
            },
        },
        Some("piper") => match (which_in(lookup, "piper"), model.clone()) {
            (None, _) => Plan::Unavailable {
                reason: "piper is not on PATH".into(),
                hint: "install piper, or choose another tts_backend".into(),
            },
            (Some(_), None) => Plan::Unavailable {
                reason: "piper needs a voice model".into(),
                hint: "set tts_model to the voice's .onnx file".into(),
            },
            (Some(_), Some(_)) => Plan::Use(command(
                "piper",
                "piper --model {model} --output_file {output_path} < {text_path}".into(),
            )),
        },
        Some("espeak" | "espeak-ng") => {
            match ["espeak-ng", "espeak"]
                .into_iter()
                .find(|b| which_in(lookup, b).is_some())
            {
                Some(bin) => Plan::Use(command(
                    bin,
                    format!("{bin} -v {{voice}} -w {{output_path}} -f {{text_path}}"),
                )),
                None => Plan::Unavailable {
                    reason: "espeak-ng is not on PATH".into(),
                    hint: "install espeak-ng, or choose another tts_backend".into(),
                },
            }
        }
        Some(other) => Plan::Unavailable {
            reason: format!("'{other}' is not a TTS backend Oscar knows"),
            hint: "use edge, openai, elevenlabs, deepinfra, minimax, mistral, gemini, xai, \
                   command, piper, espeak or off"
                .into(),
        },
        None => {
            if let Some(template) = lookup("OSCAR_TTS_COMMAND") {
                Plan::Use(command("tts_command", template))
            } else if let Some(key) = lookup("ELEVENLABS_API_KEY") {
                Plan::Use(elevenlabs(key))
            } else if let Some(base) = dedicated_base {
                Plan::Use(compatible(base, dedicated_key.unwrap_or_default()))
            } else if let Some(key) = dedicated_key.or_else(|| openai_key(lookup)) {
                Plan::Use(compatible(OPENAI_BASE.into(), key))
            } else {
                Plan::Off {
                    hint: local_hint(lookup),
                }
            }
        }
    }
}

/// The TTS Oscar uses: [`tts_plan`], and when no backend is chosen and
/// nothing else is configured, the free Edge voice (no key; the text goes to
/// Microsoft). `web_keyless = "off"` keeps Oscar off free keyless services,
/// and `tts_backend = "off"` turns speech off.
pub fn tts_effective(lookup: Lookup) -> Plan<TtsConfig> {
    let chosen = lookup("OSCAR_TTS_BACKEND").is_some();
    match tts_plan(lookup) {
        Plan::Off { hint } if !chosen => {
            if keyless_allowed(lookup) {
                // `tts_speed` was checked by tts_plan already.
                Plan::Use(edge_config(lookup, true, speed(lookup).ok().flatten()))
            } else {
                Plan::Off {
                    hint: format!(
                        "{hint}; or tts_backend = \"edge\" for the free Edge voice (the free \
                         default is off because web_keyless is off)"
                    ),
                }
            }
        }
        other => other,
    }
}

/// Text as it should be spoken: no code blocks, Markdown marks, or link
/// targets; whitespace folded.
pub fn spoken_text(text: &str) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let line = trimmed
            .trim_start_matches('#')
            .trim_start_matches(['-', '*', '>'])
            .trim();
        // [label](target) -> label
        let mut cleaned = String::new();
        let mut rest = line;
        while let Some(open) = rest.find('[') {
            match (rest[open..].find("]("), rest[open..].find(')')) {
                (Some(mid), Some(close)) if mid < close => {
                    cleaned.push_str(&rest[..open]);
                    cleaned.push_str(&rest[open + 1..open + mid]);
                    rest = &rest[open + close + 1..];
                }
                _ => {
                    cleaned.push_str(&rest[..=open]);
                    rest = &rest[open + 1..];
                }
            }
        }
        cleaned.push_str(rest);
        let cleaned: String = cleaned
            .chars()
            .filter(|c| !matches!(c, '*' | '_' | '`'))
            .collect();
        if !cleaned.trim().is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(cleaned.trim());
        }
    }
    out
}

/// The `text_to_speech` tool. Writes an audio file in the workspace and
/// returns its path; surfaces that deliver files (Matrix) send it.
pub struct TextToSpeech {
    config: TtsConfig,
}

impl TextToSpeech {
    pub fn new(config: TtsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for TextToSpeech {
    fn spec(&self) -> ToolSpec {
        spec(
            "text_to_speech",
            "Turn text into spoken audio. Writes an audio file in the workspace and returns \
             its path; in a chat (Matrix) the audio is also sent to the room. Use it when \
             the user asks to hear something or for a voice reply.",
            schema(
                json!({
                    "text": {"type": "string", "description": "what to say, in plain words (no Markdown)"},
                    "path": {"type": "string", "description": "where to write the audio (default audio/tts-<time>.<ext> in the workspace)"},
                    "voice": {"type": "string", "description": "voice name or id for the backend (default: configured voice)"}
                }),
                &["text"],
            ),
            false,
        )
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let text = spoken_text(&string_arg("text_to_speech", &args, "text")?);
        if text.trim().is_empty() {
            return Ok(ToolOutput::error(
                "there is nothing to say: the text is empty",
            ));
        }
        // Longer than one request takes: spoken in parts (see `long`).
        let count = text.chars().count();
        if count > MAX_SPOKEN_CHARS {
            return Ok(ToolOutput::error(format!(
                "the text is {count} characters; at most {MAX_SPOKEN_CHARS} are spoken in one \
                 call. Shorten it or split it into several calls."
            )));
        }
        let ext = self.config.format.extension();
        let requested = match args.get("path").and_then(|v| v.as_str()) {
            Some(p) if !p.trim().is_empty() => p.trim().to_string(),
            _ => format!(
                "audio/tts-{}.{ext}",
                chrono::Local::now().format("%Y%m%d-%H%M%S-%3f")
            ),
        };
        let target = std::path::Path::new(&requested);
        if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
            let parent = parent.to_string_lossy().to_string();
            let dir = crate::resolve_for(ctx, &parent)?;
            std::fs::create_dir_all(&dir)
                .map_err(|e| ToolError::Failed(format!("create {}: {e}", dir.display())))?;
        }
        let resolved = crate::resolve_for(ctx, &requested)?;
        if crate::has_git_component(&resolved) {
            return Err(ToolError::Failed("refusing to write inside .git".into()));
        }
        let voice = args
            .get("voice")
            .and_then(|v| v.as_str())
            .filter(|v| !v.trim().is_empty());
        let mut parts = match self.config.synthesize_parts(&text, voice).await {
            Ok(parts) => parts,
            Err(why) => return Ok(ToolOutput::error(format!("speech failed: {why}"))),
        };
        if parts.len() > 1 {
            return self.save_parts(&resolved, parts).await;
        }
        let audio = parts.pop().unwrap_or_default();
        tokio::fs::write(&resolved, &audio)
            .await
            .map_err(|e| ToolError::Failed(format!("write {}: {e}", resolved.display())))?;
        Ok(ToolOutput::ok(format!(
            "Saved speech to {} ({} bytes, {}).",
            resolved.display(),
            audio.len(),
            self.config.format.name()
        ))
        .with_attachment(Attachment {
            path: resolved,
            mime: self.config.format.mime().to_string(),
        }))
    }
}

/// The most characters `text_to_speech` speaks in one call (in parts of
/// what the backend takes).
pub const MAX_SPOKEN_CHARS: usize = 40_000;

impl TextToSpeech {
    /// Audio that could not be joined (Ogg Opus parts): one file per part,
    /// `<name>-1.<ext>`, `<name>-2.<ext>` …, in order.
    async fn save_parts(
        &self,
        target: &std::path::Path,
        parts: Vec<Vec<u8>>,
    ) -> Result<ToolOutput, ToolError> {
        let ext = self.config.format.extension();
        let stem = target
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "tts".into());
        let mut output = ToolOutput::ok(String::new());
        let mut saved = Vec::new();
        for (i, audio) in parts.iter().enumerate() {
            let path = target.with_file_name(format!("{stem}-{}.{ext}", i + 1));
            tokio::fs::write(&path, audio)
                .await
                .map_err(|e| ToolError::Failed(format!("write {}: {e}", path.display())))?;
            saved.push(format!("{} ({} bytes)", path.display(), audio.len()));
            output = output.with_attachment(Attachment {
                path,
                mime: self.config.format.mime().to_string(),
            });
        }
        output.content = format!(
            "The text was long, so it was spoken in {} parts ({}), saved in order: {}.",
            parts.len(),
            self.config.format.name(),
            saved.join(", ")
        );
        Ok(output)
    }
}

// --- Speech to text -----------------------------------------------------------

/// How a multipart STT service takes its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyHeader {
    /// `Authorization: Bearer <key>`.
    Bearer,
    /// A header of its own (`xi-api-key`).
    Named(&'static str),
}

#[derive(Debug, Clone)]
pub enum SttBackend {
    /// `POST {base}/audio/transcriptions` (multipart). `key` may be empty
    /// for a local server.
    OpenAi {
        name: String,
        base: String,
        key: Secret,
        model: String,
    },
    /// Another multipart upload: Mistral, xAI, ElevenLabs. The fields are
    /// named the service's way; the transcript is the reply's `text`.
    Multipart {
        name: String,
        url: String,
        key: Secret,
        header: KeyHeader,
        model_field: &'static str,
        /// `None`: the service's default model.
        model: Option<String>,
        language_field: &'static str,
    },
    /// A command template; the transcript is the `{output_path}` file if the
    /// command wrote one, else its standard output.
    Command {
        name: String,
        template: String,
        model: String,
        /// Convert input to 16 kHz mono WAV with ffmpeg first (whisper.cpp
        /// reads only WAV).
        wav_input: bool,
    },
    /// No transcription: the audio file itself goes to the model
    /// (`stt_backend = "path"`), for a model or a skill that handles audio.
    PassAudio,
}

#[derive(Debug, Clone)]
pub struct Transcriber {
    pub backend: SttBackend,
    pub language: Option<String>,
}

impl Transcriber {
    pub fn describe(&self) -> String {
        match &self.backend {
            SttBackend::OpenAi {
                name, base, model, ..
            } => format!("{name} {base} ({model})"),
            SttBackend::Multipart {
                name, url, model, ..
            } => match model {
                Some(model) => format!("{name} {url} ({model})"),
                None => format!("{name} {url}"),
            },
            SttBackend::Command { name, model, .. } if name.starts_with("whisper.cpp") => {
                let model = Path::new(model)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                format!("{name}, model {model}, on this machine")
            }
            SttBackend::Command { name, .. } => format!("local command: {name}"),
            SttBackend::PassAudio => {
                "no transcription: the audio file is saved and its path goes to the model".into()
            }
        }
    }

    /// Whether audio leaves the machine with this backend.
    pub fn is_cloud(&self) -> bool {
        matches!(
            self.backend,
            SttBackend::OpenAi { .. } | SttBackend::Multipart { .. }
        )
    }

    /// Whether the audio goes to the model as a file instead of a
    /// transcript.
    pub fn passes_audio(&self) -> bool {
        matches!(self.backend, SttBackend::PassAudio)
    }

    /// Transcribe `audio` (`filename` carries the extension the backend
    /// uses to recognise the format).
    pub async fn transcribe(
        &self,
        audio: &[u8],
        filename: &str,
        mime: &str,
    ) -> Result<String, String> {
        let part = || {
            reqwest::multipart::Part::bytes(audio.to_vec())
                .file_name(filename.to_string())
                .mime_str(mime)
                .or_else(|_| {
                    reqwest::multipart::Part::bytes(audio.to_vec())
                        .file_name(filename.to_string())
                        .mime_str("application/octet-stream")
                })
                .map_err(|e| e.to_string())
        };
        let too_big = |name: &str| {
            format!(
                "the audio is {} MB; {name} takes at most {} MB",
                audio.len() / (1024 * 1024),
                MAX_STT_UPLOAD / (1024 * 1024)
            )
        };
        let text = match &self.backend {
            SttBackend::PassAudio => {
                return Err(
                    "stt_backend is path: the audio goes to the model as a file, not as text"
                        .into(),
                );
            }
            SttBackend::OpenAi {
                name,
                base,
                key,
                model,
            } => {
                if audio.len() > MAX_STT_UPLOAD {
                    return Err(too_big(name));
                }
                let mut form = reqwest::multipart::Form::new()
                    .part("file", part()?)
                    .text("model", model.clone())
                    .text("response_format", "json");
                if let Some(language) = &self.language {
                    form = form.text("language", language.clone());
                }
                let mut post = client()?
                    .post(format!(
                        "{}/audio/transcriptions",
                        base.trim_end_matches('/')
                    ))
                    .multipart(form);
                if !key.expose().is_empty() {
                    post = post.bearer_auth(key.expose());
                }
                transcript_of(name, post.send().await).await?
            }
            SttBackend::Multipart {
                name,
                url,
                key,
                header,
                model_field,
                model,
                language_field,
            } => {
                if audio.len() > MAX_STT_UPLOAD {
                    return Err(too_big(name));
                }
                let mut form = reqwest::multipart::Form::new().part("file", part()?);
                if let Some(model) = model {
                    form = form.text(*model_field, model.clone());
                }
                if let Some(language) = &self.language {
                    form = form.text(*language_field, language.clone());
                }
                let mut post = client()?.post(url).multipart(form);
                post = match header {
                    KeyHeader::Bearer => post.bearer_auth(key.expose()),
                    KeyHeader::Named(h) => post.header(*h, key.expose()),
                };
                transcript_of(name, post.send().await).await?
            }
            SttBackend::Command {
                template,
                model,
                wav_input,
                ..
            } => {
                let scratch = Scratch::new("stt")?;
                let ext = Path::new(filename)
                    .extension()
                    .and_then(|e| e.to_str())
                    .filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric()))
                    .unwrap_or("bin");
                let mut input = scratch.0.join(format!("input.{ext}"));
                std::fs::write(&input, audio).map_err(|e| format!("write input: {e}"))?;
                if *wav_input && !ext.eq_ignore_ascii_case("wav") {
                    if which("ffmpeg").is_none() {
                        return Err("whisper.cpp reads WAV only, and ffmpeg (to convert this \
                                    audio) is not on PATH"
                            .into());
                    }
                    let wav = scratch.0.join("input.wav");
                    run_command(
                        &fill_template(
                            "ffmpeg -nostdin -loglevel error -y -i {input} -ar 16000 -ac 1 -c:a pcm_s16le {output}",
                            &[
                                ("input", input.display().to_string()),
                                ("output", wav.display().to_string()),
                            ],
                        ),
                        None,
                    )
                    .await?;
                    input = wav;
                }
                let output_path = scratch.0.join("transcript.txt");
                let command = fill_template(
                    template,
                    &[
                        ("input_path", input.display().to_string()),
                        ("output_path", output_path.display().to_string()),
                        ("output_dir", scratch.0.display().to_string()),
                        (
                            "language",
                            self.language.clone().unwrap_or_else(|| "auto".into()),
                        ),
                        ("model", model.clone()),
                    ],
                );
                let stdout = run_command(&command, None).await?;
                match std::fs::read_to_string(&output_path) {
                    Ok(text) if !text.trim().is_empty() => text,
                    _ => String::from_utf8_lossy(&stdout).to_string(),
                }
            }
        };
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            return Err("the transcript is empty (no speech found)".into());
        }
        Ok(text)
    }
}

/// The `text` of a transcription reply (or the body, for a plain-text one).
async fn transcript_of(
    name: &str,
    sent: Result<reqwest::Response, reqwest::Error>,
) -> Result<String, String> {
    let response = sent.map_err(|e| format!("{name}: {e}"))?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(http_error(name, status, &body));
    }
    Ok(serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("text").and_then(|t| t.as_str()).map(str::to_string))
        .unwrap_or(body))
}

/// Where `oscar voice setup` puts whisper.cpp models: `models/whisper` in
/// Oscar's home.
pub fn whisper_model_dir(home: &Path) -> PathBuf {
    home.join("models").join("whisper")
}

/// A whisper.cpp program on the lookup's `PATH`: the first of
/// [`WHISPER_PROGRAMS`] that is not a script (a `whisper` that is a Python
/// script is OpenAI's own tool, which works differently).
pub fn find_whisper(lookup: Lookup) -> Option<PathBuf> {
    WHISPER_PROGRAMS.iter().find_map(|name| {
        let path = which_in(lookup, name)?;
        let mut head = [0u8; 2];
        let script = std::fs::File::open(&path)
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut head))
            .map(|_| &head == b"#!")
            .unwrap_or(false);
        // A test or a wrapper may be a script; only `whisper` is ambiguous.
        let python = script
            && std::fs::read_to_string(&path)
                .map(|t| t.lines().next().unwrap_or("").contains("python"))
                .unwrap_or(false);
        (!python).then_some(path)
    })
}

/// The whisper.cpp model: `stt_model` (a file, or a name such as `base`
/// looked for in Oscar's model folder), else the first `ggml-*.bin` there.
pub fn find_whisper_model(lookup: Lookup) -> Option<PathBuf> {
    let dir = lookup("OSCAR_HOME").map(|h| whisper_model_dir(Path::new(&h)));
    if let Some(model) = lookup("OSCAR_STT_MODEL") {
        let direct = PathBuf::from(&model);
        if direct.is_file() {
            return Some(direct);
        }
        let named = dir.as_ref().map(|d| d.join(format!("ggml-{model}.bin")));
        return named.filter(|p| p.is_file());
    }
    let dir = dir?;
    let mut found: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("ggml-") && n.ends_with(".bin"))
        })
        .collect();
    // The most capable small model first: base, then small, then tiny.
    let rank = |p: &PathBuf| {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        [
            "ggml-base",
            "ggml-small",
            "ggml-tiny",
            "ggml-medium",
            "ggml-large",
        ]
        .iter()
        .position(|prefix| name.starts_with(prefix))
        .unwrap_or(9)
    };
    found.sort_by_key(|p| (rank(p), p.clone()));
    found.into_iter().next()
}

/// The STT configuration from `stt_backend` and friends.
pub fn stt_plan(lookup: Lookup) -> Plan<Transcriber> {
    let backend = lookup("OSCAR_STT_BACKEND").map(|b| b.to_ascii_lowercase());
    let language = lookup("OSCAR_STT_LANGUAGE");
    let model = lookup("OSCAR_STT_MODEL");
    let dedicated_base = lookup("OSCAR_STT_BASE_URL");
    let dedicated_key = lookup("OSCAR_STT_API_KEY");
    let use_backend = |backend: SttBackend| {
        Plan::Use(Transcriber {
            backend,
            language: language.clone(),
        })
    };
    let cloud = |name: &str, base: String, key: String, default_model: &str| {
        use_backend(SttBackend::OpenAi {
            name: name.to_string(),
            base,
            key: Secret::new(key),
            model: model.clone().unwrap_or_else(|| default_model.to_string()),
        })
    };
    let command = |name: &str, template: String, wav_input: bool| {
        use_backend(SttBackend::Command {
            name: name.to_string(),
            template,
            model: model.clone().unwrap_or_default(),
            wav_input,
        })
    };
    let keyed = |var: &str| dedicated_key.clone().or_else(|| lookup(var));
    let base_or = |default: &str| {
        dedicated_base
            .clone()
            .unwrap_or_else(|| default.into())
            .trim_end_matches('/')
            .to_string()
    };
    let missing = |name: &str, var: &str| Plan::Unavailable {
        reason: format!("stt_backend is {name} but {var} is not set"),
        hint: format!("add {var} to credentials.env"),
    };
    // whisper.cpp with a model it can open; `None` when either is missing.
    let whisper_cpp = || -> Result<Plan<Transcriber>, (Option<PathBuf>, bool)> {
        let bin = find_whisper(lookup);
        let model_file = find_whisper_model(lookup);
        match (bin, model_file) {
            (Some(bin), Some(model_file)) => {
                let template = fill_template(
                    "{bin} -m {model} -f {{input_path}} -l {{language}} -nt -np",
                    &[
                        ("bin", bin.display().to_string()),
                        ("model", model_file.display().to_string()),
                    ],
                );
                let name = bin
                    .file_name()
                    .map(|n| format!("whisper.cpp ({})", n.to_string_lossy()))
                    .unwrap_or_else(|| "whisper.cpp".into());
                Ok(use_backend(SttBackend::Command {
                    name,
                    template,
                    model: model_file.display().to_string(),
                    wav_input: true,
                }))
            }
            (bin, model_file) => Err((bin, model_file.is_some())),
        }
    };
    match backend.as_deref() {
        Some("off" | "none") => Plan::Off {
            hint: "stt_backend = \"off\"".into(),
        },
        Some("path" | "file" | "audio") => use_backend(SttBackend::PassAudio),
        Some("openai" | "openai-compatible") => {
            match (dedicated_base, dedicated_key.or_else(|| openai_key(lookup))) {
                (Some(base), key) => cloud(
                    "openai-compatible",
                    base,
                    key.unwrap_or_default(),
                    "whisper-1",
                ),
                (None, Some(key)) => cloud("openai", OPENAI_BASE.into(), key, "whisper-1"),
                (None, None) => Plan::Unavailable {
                    reason: "stt_backend is openai but no key is set".into(),
                    hint: "set OSCAR_STT_API_KEY or OPENAI_API_KEY, or stt_base_url for a \
                           local server"
                        .into(),
                },
            }
        }
        Some("groq") => match lookup("GROQ_API_KEY") {
            Some(key) => cloud(
                "groq",
                lookup("GROQ_BASE_URL").unwrap_or_else(|| GROQ_BASE.into()),
                key,
                "whisper-large-v3-turbo",
            ),
            None => Plan::Unavailable {
                reason: "stt_backend is groq but GROQ_API_KEY is not set".into(),
                hint: "add GROQ_API_KEY to credentials.env".into(),
            },
        },
        Some("deepinfra") => match keyed("DEEPINFRA_API_KEY") {
            Some(key) => cloud(
                "deepinfra",
                base_or(DEEPINFRA_BASE),
                key,
                "openai/whisper-large-v3-turbo",
            ),
            None => missing("deepinfra", "DEEPINFRA_API_KEY"),
        },
        Some("mistral") => match keyed("MISTRAL_API_KEY") {
            Some(key) => use_backend(SttBackend::Multipart {
                name: "mistral".into(),
                url: format!("{}/audio/transcriptions", base_or(MISTRAL_BASE)),
                key: Secret::new(key),
                header: KeyHeader::Bearer,
                model_field: "model",
                model: Some(
                    model
                        .clone()
                        .unwrap_or_else(|| "voxtral-mini-latest".into()),
                ),
                language_field: "language",
            }),
            None => missing("mistral", "MISTRAL_API_KEY"),
        },
        Some("xai" | "grok") => match keyed("XAI_API_KEY") {
            Some(key) => use_backend(SttBackend::Multipart {
                name: "xai".into(),
                url: format!("{}/stt", base_or(XAI_BASE)),
                key: Secret::new(key),
                header: KeyHeader::Bearer,
                model_field: "model",
                model: model.clone(),
                language_field: "language",
            }),
            None => missing("xai", "XAI_API_KEY"),
        },
        Some("elevenlabs") => match keyed("ELEVENLABS_API_KEY") {
            Some(key) => {
                let base = dedicated_base
                    .clone()
                    .or_else(|| lookup("ELEVENLABS_BASE_URL"))
                    .unwrap_or_else(|| ELEVENLABS_BASE.into());
                use_backend(SttBackend::Multipart {
                    name: "elevenlabs".into(),
                    url: format!("{}/v1/speech-to-text", base.trim_end_matches('/')),
                    key: Secret::new(key),
                    header: KeyHeader::Named("xi-api-key"),
                    model_field: "model_id",
                    model: Some(model.clone().unwrap_or_else(|| "scribe_v1".into())),
                    language_field: "language_code",
                })
            }
            None => missing("elevenlabs", "ELEVENLABS_API_KEY"),
        },
        Some("command") => match lookup("OSCAR_STT_COMMAND") {
            Some(template) => command("stt_command", template, false),
            None => Plan::Unavailable {
                reason: "stt_backend is command but stt_command is empty".into(),
                hint: "set stt_command; {input_path} is the audio, print the transcript or \
                       write it to {output_path}"
                    .into(),
            },
        },
        Some("whisper-cpp" | "whisper.cpp" | "whispercpp" | "local") => match whisper_cpp() {
            Ok(plan) => plan,
            Err((None, _)) => Plan::Unavailable {
                reason: "whisper.cpp (whisper-cli) is not on PATH".into(),
                hint: "install whisper.cpp, or choose another stt_backend".into(),
            },
            Err((Some(_), _)) => Plan::Unavailable {
                reason: "whisper.cpp needs a model".into(),
                hint: "run `oscar voice setup` to download a small one, or set stt_model to a \
                       ggml model file (e.g. ggml-base.bin)"
                    .into(),
            },
        },
        Some(other) => Plan::Unavailable {
            reason: format!("'{other}' is not an STT backend Oscar knows"),
            hint: "use openai, groq, deepinfra, mistral, xai, elevenlabs, command, whisper-cpp, \
                   path or off"
                .into(),
        },
        None => {
            if let Some(template) = lookup("OSCAR_STT_COMMAND") {
                command("stt_command", template, false)
            } else if let Some(base) = dedicated_base {
                cloud(
                    "openai-compatible",
                    base,
                    dedicated_key.unwrap_or_default(),
                    "whisper-1",
                )
            } else if let Some(key) = dedicated_key {
                cloud("openai", OPENAI_BASE.into(), key, "whisper-1")
            } else if let Some(key) = lookup("GROQ_API_KEY") {
                cloud(
                    "groq",
                    lookup("GROQ_BASE_URL").unwrap_or_else(|| GROQ_BASE.into()),
                    key,
                    "whisper-large-v3-turbo",
                )
            } else if let Some(key) = openai_key(lookup) {
                cloud("openai", OPENAI_BASE.into(), key, "whisper-1")
            } else {
                // Nothing configured: a local whisper.cpp with a model works
                // as it is.
                match whisper_cpp() {
                    Ok(plan) => plan,
                    Err((bin, _)) => {
                        let local = match bin {
                            Some(bin) => format!(
                                "; {} is installed: run `oscar voice setup` to download a small \
                                 model for it (or set stt_model)",
                                bin.file_name()
                                    .map(|n| n.to_string_lossy().to_string())
                                    .unwrap_or_default()
                            ),
                            None => "; or install whisper.cpp (whisper-cli) and run `oscar voice \
                                     setup` to transcribe on this machine"
                                .into(),
                        };
                        Plan::Off {
                            hint: format!(
                                "set GROQ_API_KEY or OPENAI_API_KEY, or stt_backend = \"openai\" \
                                 with stt_base_url for a compatible server, or stt_command for a \
                                 local program{local}"
                            ),
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn templates_quote_values_and_keep_literal_braces() {
        let out = fill_template(
            "say {text_path} > {output_path} {{x}} {unknown}",
            &[
                ("text_path", "/tmp/it's here.txt".into()),
                ("output_path", "/tmp/o.wav".into()),
            ],
        );
        assert_eq!(
            out,
            r"say '/tmp/it'\''s here.txt' > '/tmp/o.wav' {x} {unknown}"
        );
    }

    #[test]
    fn nothing_configured_means_off() {
        assert!(matches!(tts_plan(&lookup(&[])), Plan::Off { .. }));
        assert!(matches!(stt_plan(&lookup(&[])), Plan::Off { .. }));
    }

    #[test]
    fn an_openai_key_for_another_endpoint_does_not_turn_voice_on() {
        let l = lookup(&[
            ("OPENAI_API_KEY", "k"),
            ("OPENAI_BASE_URL", "http://localhost:8000/v1"),
        ]);
        assert!(matches!(tts_plan(&l), Plan::Off { .. }));
        assert!(matches!(stt_plan(&l), Plan::Off { .. }));
        let l = lookup(&[("OPENAI_API_KEY", "k")]);
        assert!(
            tts_plan(&l)
                .ready()
                .unwrap()
                .describe()
                .contains("api.openai.com")
        );
        assert!(
            stt_plan(&l)
                .ready()
                .unwrap()
                .describe()
                .contains("whisper-1")
        );
    }

    #[test]
    fn explicit_backends_and_their_problems() {
        let l = lookup(&[("OSCAR_TTS_BACKEND", "elevenlabs")]);
        assert!(matches!(tts_plan(&l), Plan::Unavailable { .. }));
        let l = lookup(&[("OSCAR_STT_BACKEND", "groq"), ("GROQ_API_KEY", "g")]);
        let t = stt_plan(&l).ready().unwrap();
        assert!(t.describe().contains("whisper-large-v3-turbo"));
        assert!(t.is_cloud());
        let l = lookup(&[("OSCAR_TTS_BACKEND", "banana")]);
        assert!(matches!(tts_plan(&l), Plan::Unavailable { .. }));
        let l = lookup(&[("OSCAR_TTS_FORMAT", "flac"), ("OPENAI_API_KEY", "k")]);
        assert!(matches!(tts_plan(&l), Plan::Unavailable { .. }));
    }

    #[test]
    fn the_free_edge_voice_is_the_default_unless_keyless_services_are_off() {
        let free = tts_effective(&lookup(&[]))
            .ready()
            .expect("edge by default");
        assert!(free.is_free_default());
        assert!(free.describe().contains("edge-tts"), "{}", free.describe());
        assert_eq!(free.format, AudioFormat::Mp3);
        // Keyless services off: nothing.
        assert!(matches!(
            tts_effective(&lookup(&[("OSCAR_WEB_KEYLESS", "off")])),
            Plan::Off { .. }
        ));
        // Speech turned off on purpose: nothing.
        assert!(matches!(
            tts_effective(&lookup(&[("OSCAR_TTS_BACKEND", "off")])),
            Plan::Off { .. }
        ));
        // Something configured wins over the free default.
        let configured = tts_effective(&lookup(&[("OPENAI_API_KEY", "k")]))
            .ready()
            .unwrap();
        assert!(!configured.is_free_default());
        // Edge chosen, with a voice and a speed.
        let chosen = tts_plan(&lookup(&[
            ("OSCAR_TTS_BACKEND", "edge"),
            ("OSCAR_TTS_VOICE", "de-DE-KatjaNeural"),
            ("OSCAR_TTS_SPEED", "1.2"),
        ]))
        .ready()
        .unwrap();
        assert!(!chosen.is_free_default());
        assert!(chosen.describe().contains("de-DE-KatjaNeural"));
        assert_eq!(chosen.speed, Some(1.2));
        let bad = tts_plan(&lookup(&[("OSCAR_TTS_SPEED", "fast")]));
        assert!(matches!(bad, Plan::Unavailable { .. }));
    }

    #[test]
    fn new_cloud_backends_need_their_keys() {
        for (backend, var) in [
            ("minimax", "MINIMAX_API_KEY"),
            ("mistral", "MISTRAL_API_KEY"),
            ("gemini", "GEMINI_API_KEY"),
            ("xai", "XAI_API_KEY"),
            ("deepinfra", "DEEPINFRA_API_KEY"),
        ] {
            match tts_plan(&lookup(&[("OSCAR_TTS_BACKEND", backend)])) {
                Plan::Unavailable { reason, .. } => assert!(reason.contains(var), "{reason}"),
                other => panic!("{backend}: {other:?}"),
            }
            let ready = tts_plan(&lookup(&[("OSCAR_TTS_BACKEND", backend), (var, "k")]))
                .ready()
                .unwrap_or_else(|| panic!("{backend} with a key"));
            assert!(
                ready.describe().starts_with(backend),
                "{}",
                ready.describe()
            );
        }
        let gemini = tts_plan(&lookup(&[
            ("OSCAR_TTS_BACKEND", "gemini"),
            ("GOOGLE_API_KEY", "k"),
            ("OSCAR_TTS_FORMAT", "mp3"),
        ]))
        .ready()
        .unwrap();
        assert_eq!(gemini.format, AudioFormat::Wav, "Gemini audio is WAV");
        for (backend, var) in [
            ("mistral", "MISTRAL_API_KEY"),
            ("xai", "XAI_API_KEY"),
            ("elevenlabs", "ELEVENLABS_API_KEY"),
            ("deepinfra", "DEEPINFRA_API_KEY"),
        ] {
            assert!(matches!(
                stt_plan(&lookup(&[("OSCAR_STT_BACKEND", backend)])),
                Plan::Unavailable { .. }
            ));
            let t = stt_plan(&lookup(&[("OSCAR_STT_BACKEND", backend), (var, "k")]))
                .ready()
                .unwrap();
            assert!(t.is_cloud() && t.describe().starts_with(backend));
        }
        let path = stt_plan(&lookup(&[("OSCAR_STT_BACKEND", "path")]))
            .ready()
            .unwrap();
        assert!(path.passes_audio() && !path.is_cloud());
    }

    #[test]
    fn hex_and_wav() {
        assert_eq!(decode_hex("00ff10"), Some(vec![0, 255, 16]));
        assert_eq!(decode_hex("0"), None);
        assert_eq!(decode_hex("zz"), None);
        let wav = wav_from_pcm(&[1, 2, 3, 4], 24_000, 1, 16);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 24_000);
        assert_eq!(&wav[44..], &[1, 2, 3, 4]);
    }

    #[test]
    fn spoken_text_drops_markup() {
        assert_eq!(
            spoken_text("# Title\n\nSee **this** [page](https://x.y/z).\n```\ncode\n```\n- done"),
            "Title See this page. done"
        );
    }
}
