//! `oscar voice …`: what voice input and output use here, and `setup`, which
//! downloads a small whisper.cpp model (only when asked) so speech-to-text
//! works on this machine with nothing else to configure.
//!
//! Models come from the whisper.cpp model repository and are checked
//! against the SHA-1 checksums whisper.cpp publishes; a file that does not
//! match is deleted and nothing is installed.

use crate::connectors::Lookup;
use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use oscar_tools::voice::{Plan, find_whisper, whisper_model_dir};
use sha1::{Digest, Sha1};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub enum VoiceCmd {
    /// What voice uses here: speech-to-text, text-to-speech, the recorder
    /// and the player for voice mode, ffmpeg for voice notes.
    Status,
    /// Download a whisper.cpp model for local speech-to-text (default: base,
    /// 142 MB; checked against its published SHA-1).
    Setup {
        /// tiny, tiny.en, base, base.en, small or small.en.
        #[arg(long, default_value = "base")]
        model: String,
        /// Download from this URL instead (a mirror); the checksum is still
        /// checked.
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// The SHA-1 the file must have, for a model not in the list above.
        #[arg(long, value_name = "HEX")]
        sha1: Option<String>,
        /// Download again even if the model is there.
        #[arg(long)]
        force: bool,
    },
}

/// whisper.cpp's models and their published SHA-1 checksums.
const MODELS: &[(&str, &str, &str)] = &[
    ("tiny", "bd577a113a864445d4c299885e0cb97d4ba92b5f", "75 MB"),
    (
        "tiny.en",
        "c78c86eb1a8faa21b369bcd33207cc90d64ae9df",
        "75 MB",
    ),
    ("base", "465707469ff3a37a2b9b8d8f89f2f99de7299dac", "142 MB"),
    (
        "base.en",
        "137c40403d78fd54d454da0f9bd998f78703390c",
        "142 MB",
    ),
    (
        "small",
        "55356645c2b361a969dfd0ef2c5a50d530afd8d5",
        "466 MB",
    ),
    (
        "small.en",
        "db8a495a91d927739e50b3fc1cc4c6b8f6c2d022",
        "466 MB",
    ),
];
const MODEL_URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";
/// No whisper model this size is real; stop a runaway download.
const MAX_MODEL_BYTES: u64 = 4 * 1024 * 1024 * 1024;

pub async fn run(home: &Path, cmd: VoiceCmd) -> Result<()> {
    match cmd {
        VoiceCmd::Status => {
            for (name, line) in status_lines(home) {
                println!("{name:<12}{line}");
            }
            Ok(())
        }
        VoiceCmd::Setup {
            model,
            url,
            sha1,
            force,
        } => setup(home, &model, url.as_deref(), sha1.as_deref(), force).await,
    }
}

fn status_lines(home: &Path) -> Vec<(String, String)> {
    let lookup = Lookup::load(home);
    let get = crate::media::voice_lookup(&lookup);
    let mut out = Vec::new();
    out.push((
        "stt".into(),
        match crate::media::transcriber(home) {
            Plan::Use(t) => format!(
                "on: {}{}",
                t.describe(),
                if t.is_cloud() {
                    "; audio is sent there"
                } else {
                    ""
                }
            ),
            Plan::Off { hint } => format!("off — {hint}"),
            Plan::Unavailable { reason, hint } => format!("NOT ACTIVE: {reason} — {hint}"),
        },
    ));
    out.push((
        "tts".into(),
        match crate::media::speech(home) {
            Plan::Use(c) => format!("on: {}", c.describe()),
            Plan::Off { hint } => format!("off — {hint}"),
            Plan::Unavailable { reason, hint } => format!("NOT ACTIVE: {reason} — {hint}"),
        },
    ));
    out.push((
        "whisper.cpp".into(),
        match find_whisper(&get) {
            Some(bin) => format!(
                "{} · models in {}",
                bin.display(),
                whisper_model_dir(home).display()
            ),
            None => "not found (whisper-cli, whisper-cpp, whisper or main on PATH)".into(),
        },
    ));
    out.push((
        "recorder".into(),
        crate::voice_mode::find_recorder(&get)
            .map(|r| format!("{} (Ctrl+B in the full-screen chat)", r.name))
            .unwrap_or_else(|| {
                "none: install arecord, ffmpeg or sox, or set voice_recorder".into()
            }),
    ));
    let player = |format| crate::voice_mode::find_player(&get, format).map(|p| p.name);
    out.push((
        "player".into(),
        match (
            player(oscar_tools::voice::AudioFormat::Mp3),
            player(oscar_tools::voice::AudioFormat::Wav),
        ) {
            (Some(mp3), _) => format!("{mp3} (spoken replies in the full-screen chat)"),
            (None, Some(wav)) => format!("{wav} (WAV only; install ffplay or mpv for MP3)"),
            (None, None) => {
                "none: install ffplay (ffmpeg), mpv, paplay or aplay, or set voice_player".into()
            }
        },
    ));
    out.push((
        "ffmpeg".into(),
        match oscar_tools::voice::which_in(&get, "ffmpeg") {
            Some(path) => format!(
                "{} (voice notes go out as Ogg/Opus voice bubbles)",
                path.display()
            ),
            None => "not found: spoken replies in chats go out as MP3 audio".into(),
        },
    ));
    out
}

/// Download `model` into Oscar's model folder, checked against its SHA-1.
async fn setup(
    home: &Path,
    model: &str,
    url: Option<&str>,
    sha1: Option<&str>,
    force: bool,
) -> Result<()> {
    let model = model
        .trim()
        .trim_start_matches("ggml-")
        .trim_end_matches(".bin");
    let known = MODELS.iter().find(|(name, _, _)| *name == model);
    let expected = match (sha1, known) {
        (Some(hex), _) => {
            let hex = hex.trim().to_ascii_lowercase();
            if hex.len() != 40 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                bail!("--sha1 must be 40 hexadecimal characters");
            }
            hex
        }
        (None, Some((_, hex, _))) => hex.to_string(),
        (None, None) => bail!(
            "unknown model '{model}'; choose one of {} (or give --url and --sha1 for another)",
            MODELS
                .iter()
                .map(|(n, _, _)| *n)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    if !model
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        || model.is_empty()
    {
        bail!("'{model}' is not a model name");
    }
    let dir = whisper_model_dir(home);
    let target = dir.join(format!("ggml-{model}.bin"));
    if target.is_file() && !force {
        println!(
            "{} is already there (--force downloads it again)",
            target.display()
        );
        return Ok(());
    }
    std::fs::create_dir_all(&dir).map_err(|e| anyhow!("create {}: {e}", dir.display()))?;
    let url = match url {
        Some(url) => url.to_string(),
        None => format!("{MODEL_URL}/ggml-{model}.bin"),
    };
    let size = known.map(|(_, _, size)| *size).unwrap_or("?");
    eprintln!("downloading ggml-{model}.bin ({size}) from {url}");
    let partial = dir.join(format!(".ggml-{model}.bin.part-{}", std::process::id()));
    let result = download(&url, &partial, &expected).await;
    match result {
        Ok(bytes) => {
            std::fs::rename(&partial, &target)
                .map_err(|e| anyhow!("move into {}: {e}", target.display()))?;
            println!(
                "saved {} ({} MB, SHA-1 checked)",
                target.display(),
                bytes / (1024 * 1024)
            );
            if find_whisper(&crate::media::voice_lookup(&Lookup::load(home))).is_none() {
                println!(
                    "whisper.cpp itself is not on PATH yet: install it (its program is \
                     whisper-cli) and voice messages are transcribed here"
                );
            } else {
                println!("speech-to-text now runs on this machine (`oscar voice status`)");
            }
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&partial);
            Err(e)
        }
    }
}

/// Stream `url` into `path`, hashing as it comes; the SHA-1 must be
/// `expected`. Returns the size.
async fn download(url: &str, path: &PathBuf, expected: &str) -> Result<u64> {
    let client = oscar_net::builder()
        .connect_timeout(std::time::Duration::from_secs(20))
        .build()?;
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|e| anyhow!("download failed: {}", oscar_core::redact(&e.to_string())))?;
    if !response.status().is_success() {
        bail!("download failed: HTTP {}", response.status().as_u16());
    }
    let total = response.content_length();
    if total.is_some_and(|t| t > MAX_MODEL_BYTES) {
        bail!("the file is larger than any whisper model; not downloaded");
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| anyhow!("create {}: {e}", path.display()))?;
    let mut hasher = Sha1::new();
    let mut written: u64 = 0;
    let mut shown = 0u64;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| anyhow!("download interrupted: {e}"))?
    {
        written += chunk.len() as u64;
        if written > MAX_MODEL_BYTES {
            bail!("the file is larger than any whisper model; stopped");
        }
        hasher.update(&chunk);
        file.write_all(&chunk)
            .map_err(|e| anyhow!("write {}: {e}", path.display()))?;
        if let Some(total) = total.filter(|t| *t > 0) {
            let tenth = written * 10 / total;
            if tenth > shown {
                shown = tenth;
                eprint!("\r{}%", tenth * 10);
            }
        }
    }
    if shown > 0 {
        eprintln!();
    }
    file.sync_all().ok();
    let got: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got != expected {
        bail!(
            "the downloaded file's SHA-1 is {got}, not {expected}: it was deleted and nothing was \
             installed"
        );
    }
    Ok(written)
}
