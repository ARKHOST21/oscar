//! Voice mode in the full-screen chat: push-to-talk through an external
//! recorder, the speech-to-text backend into the input box, and replies
//! spoken through the text-to-speech backend and an external player.
//!
//! No audio library is linked. Recording uses the first of `arecord`,
//! `ffmpeg` (PulseAudio when it is running, else ALSA) and `sox` found on
//! `PATH`, or the `voice_recorder` command; playback uses `paplay`, `aplay`,
//! `ffplay` or `mpv` (whichever plays the format), or the `voice_player`
//! command. A recorder runs in its own process group and is stopped with
//! SIGINT, so it finishes its WAV file.
//!
//! Settings: `voice_mode` (on unless "off": Ctrl+B records), `voice_reply`
//! (off, voice: replies to spoken messages are spoken, always).
//!
//! Hands-free (`voice_hands_free = "on"`, or `/voice handsfree on`): a
//! recording ends by itself once you stop talking (see `voice_vad`), and
//! what you said is sent at once. `voice_continuous = "on"` (`/voice
//! continuous on`) listens again after each spoken turn's reply; while the
//! reply is spoken, talking over it stops the playback (barge-in, on unless
//! `voice_barge_in = "off"`; headphones keep the speakers out of the
//! microphone).

use oscar_tools::voice::{AudioFormat, Plan, Scratch, fill_template, which_on};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The longest a recording may run before it stops by itself.
const MAX_RECORDING: Duration = Duration::from_secs(300);
/// Hands-free: how long a recording waits for speech before it gives up.
const NO_SPEECH: Duration = Duration::from_secs(10);
/// How long a recorder gets to finish its file after SIGINT.
const STOP_GRACE: Duration = Duration::from_secs(3);
/// The longest reply spoken (the rest is on the screen); past what one
/// speech request takes, it is spoken in parts.
const SPOKEN_CHARS: usize = 16_000;

/// When replies are spoken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyMode {
    Off,
    /// Replies to messages that were spoken.
    Voice,
    Always,
}

impl ReplyMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "no" | "false" | "0" => Some(Self::Off),
            "voice" | "spoken" => Some(Self::Voice),
            "always" | "on" | "yes" | "true" | "1" => Some(Self::Always),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Voice => "voice",
            Self::Always => "always",
        }
    }
}

/// A program and its arguments; `{output}` / `{input}` stand for the
/// audio file. A configured command runs through `sh -c exec …`.
#[derive(Debug, Clone)]
pub struct Program {
    pub name: String,
    program: PathBuf,
    args: Vec<String>,
}

impl Program {
    fn command(&self, file: &Path) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new(&self.program);
        for arg in &self.args {
            cmd.arg(arg.replace("{file}", &file.display().to_string()));
        }
        cmd
    }

    fn shell(name: &str, template: &str, placeholder: &str) -> Self {
        // The template's placeholder becomes the (quoted) file path.
        let filled = fill_template(template, &[(placeholder, "{file}".to_string())]);
        // fill_template quoted the marker; unquote it so it is replaced
        // with a quoted path below.
        let filled = filled.replace("'{file}'", "\"$OSCAR_VOICE_FILE\"");
        Self {
            name: name.to_string(),
            program: PathBuf::from("sh"),
            args: vec!["-c".into(), format!("exec {filled}")],
        }
    }

    fn uses_env_file(&self) -> bool {
        self.args.iter().any(|a| a.contains("$OSCAR_VOICE_FILE"))
    }
}

/// The recorder to use: `voice_recorder`, else the first found on `PATH`.
pub fn find_recorder(get: &dyn Fn(&str) -> Option<String>) -> Option<Program> {
    if let Some(template) = get("OSCAR_VOICE_RECORDER") {
        return Some(Program::shell("voice_recorder", &template, "output_path"));
    }
    let path = get("PATH").or_else(|| std::env::var("PATH").ok());
    let found = |name: &str| which_on(path.as_deref(), name);
    let words = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    if let Some(program) = found("arecord") {
        return Some(Program {
            name: "arecord".into(),
            program,
            args: words(&[
                "-q", "-f", "S16_LE", "-r", "16000", "-c", "1", "-t", "wav", "{file}",
            ]),
        });
    }
    if let Some(program) = found("ffmpeg") {
        let pulse = found("pactl").is_some()
            || get("PULSE_SERVER").is_some()
            || get("XDG_RUNTIME_DIR")
                .is_some_and(|dir| Path::new(&dir).join("pulse/native").exists());
        let input = if pulse { "pulse" } else { "alsa" };
        return Some(Program {
            name: format!("ffmpeg ({input})"),
            program,
            args: words(&[
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                input,
                "-i",
                "default",
                "-ac",
                "1",
                "-ar",
                "16000",
                "-y",
                "{file}",
            ]),
        });
    }
    if let Some(program) = found("sox") {
        return Some(Program {
            name: "sox".into(),
            program,
            args: words(&["-q", "-d", "-r", "16000", "-c", "1", "-b", "16", "{file}"]),
        });
    }
    None
}

/// A player for `format`: `voice_player`, else the first found on `PATH`
/// that plays it.
pub fn find_player(get: &dyn Fn(&str) -> Option<String>, format: AudioFormat) -> Option<Program> {
    if let Some(template) = get("OSCAR_VOICE_PLAYER") {
        return Some(Program::shell("voice_player", &template, "input_path"));
    }
    let path = get("PATH").or_else(|| std::env::var("PATH").ok());
    let found = |name: &str| which_on(path.as_deref(), name);
    let words = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let candidates: &[(&str, &[&str], &[AudioFormat])] = &[
        (
            "paplay",
            &["{file}"],
            &[AudioFormat::Wav, AudioFormat::Opus],
        ),
        ("aplay", &["-q", "{file}"], &[AudioFormat::Wav]),
        (
            "ffplay",
            &["-nodisp", "-autoexit", "-loglevel", "error", "{file}"],
            &[AudioFormat::Wav, AudioFormat::Mp3, AudioFormat::Opus],
        ),
        (
            "mpv",
            &["--no-video", "--really-quiet", "{file}"],
            &[AudioFormat::Wav, AudioFormat::Mp3, AudioFormat::Opus],
        ),
    ];
    candidates.iter().find_map(|(name, args, formats)| {
        if !formats.contains(&format) {
            return None;
        }
        found(name).map(|program| Program {
            name: name.to_string(),
            program,
            args: words(args),
        })
    })
}

/// What the screen hears back from work done beside it.
#[derive(Debug, Clone)]
pub enum Event {
    /// A recording became text (or a saved file, for `stt_backend = path`).
    Transcript { generation: u64, text: String },
    /// A recording could not become text.
    Failed { generation: u64, why: String },
    /// Speaking a reply failed (or there was nothing to play it with).
    SpeechFailed(String),
}

/// A recorder at work.
pub struct Recording {
    child: tokio::process::Child,
    pid: u32,
    file: PathBuf,
    stderr: Arc<Mutex<String>>,
    _scratch: Scratch,
    name: String,
}

fn signal_group(pid: u32, signal: rustix::process::Signal) {
    if let Ok(raw) = i32::try_from(pid)
        && raw > 0
        && let Some(pid) = rustix::process::Pid::from_raw(raw)
    {
        let _ = rustix::process::kill_process_group(pid, signal);
    }
}

impl Recording {
    /// Start `recorder` writing a WAV file of its own.
    pub fn start(recorder: &Program) -> Result<Self, String> {
        let scratch = Scratch::new("voice")?;
        let file = scratch.0.join("recording.wav");
        let mut cmd = recorder.command(&file);
        if recorder.uses_env_file() {
            cmd.env("OSCAR_VOICE_FILE", &file);
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", recorder.name))?;
        let stderr: Arc<Mutex<String>> = Arc::default();
        if let Some(mut pipe) = child.stderr.take() {
            let keep = stderr.clone();
            tokio::spawn(async move {
                use tokio::io::AsyncReadExt;
                let mut buf = [0u8; 1024];
                while let Ok(n) = pipe.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut text) = keep.lock() {
                        text.push_str(&String::from_utf8_lossy(&buf[..n]));
                        let len = text.chars().count();
                        if len > 2000 {
                            *text = text.chars().skip(len - 2000).collect();
                        }
                    }
                }
            });
        }
        Ok(Self {
            pid: child.id().unwrap_or(0),
            child,
            file,
            stderr,
            _scratch: scratch,
            name: recorder.name.clone(),
        })
    }

    /// Whether the recorder stopped on its own (no microphone, refused).
    pub fn exited(&mut self) -> Option<String> {
        match self.child.try_wait() {
            Ok(Some(status)) => Some(self.problem(&format!("{} stopped ({status})", self.name))),
            _ => None,
        }
    }

    fn problem(&self, what: &str) -> String {
        let said = self
            .stderr
            .lock()
            .map(|t| t.trim().lines().last().unwrap_or("").to_string())
            .unwrap_or_default();
        if said.is_empty() {
            what.to_string()
        } else {
            format!("{what}: {}", oscar_core::redact(&said))
        }
    }

    /// Stop recording (SIGINT, so the file is finished) and return the WAV
    /// bytes, and the scratch folder that holds them.
    pub async fn stop(mut self) -> Result<Vec<u8>, String> {
        signal_group(self.pid, rustix::process::Signal::INT);
        if tokio::time::timeout(STOP_GRACE, self.child.wait())
            .await
            .is_err()
        {
            signal_group(self.pid, rustix::process::Signal::KILL);
            let _ = self.child.wait().await;
        }
        let audio = std::fs::read(&self.file).unwrap_or_default();
        // A WAV header alone is 44 bytes: nothing was heard.
        if audio.len() <= 44 {
            return Err(self.problem(&format!("{} recorded nothing", self.name)));
        }
        Ok(audio)
    }

    /// The loudness of what was recorded so far, frame by frame (empty
    /// until the recorder wrote a readable header).
    pub fn levels(&self) -> Vec<f32> {
        let bytes = std::fs::read(&self.file).unwrap_or_default();
        match crate::voice_vad::pcm16(&bytes) {
            Some((rate, channels, data)) => crate::voice_vad::levels(rate, channels, data),
            None => Vec::new(),
        }
    }

    /// Drop the recording.
    pub fn cancel(mut self) {
        signal_group(self.pid, rustix::process::Signal::KILL);
        let _ = self.child.start_kill();
    }
}

/// A player at work; stopping it kills its process group.
pub struct Playback {
    pid: Arc<Mutex<Option<u32>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Playback {
    pub fn stop(self) {
        if let Ok(pid) = self.pid.lock()
            && let Some(pid) = *pid
        {
            signal_group(pid, rustix::process::Signal::KILL);
        }
        self.task.abort();
    }

    pub fn finished(&self) -> bool {
        self.task.is_finished()
    }
}

/// Run `player` on `audio` until it ends; its process id goes into `pid`
/// (so the playback can be stopped).
async fn run_player(
    player: &Program,
    audio: &[u8],
    format: AudioFormat,
    pid: &Mutex<Option<u32>>,
) -> Result<(), String> {
    let scratch = Scratch::new("play")?;
    let file = scratch.0.join(format!("reply.{}", format.extension()));
    std::fs::write(&file, audio).map_err(|e| format!("cannot write the audio: {e}"))?;
    let mut cmd = player.command(&file);
    if player.uses_env_file() {
        cmd.env("OSCAR_VOICE_FILE", &file);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", player.name))?;
    if let Ok(mut slot) = pid.lock() {
        *slot = child.id();
    }
    let status = child
        .wait()
        .await
        .map_err(|e| format!("{}: {e}", player.name))?;
    if !status.success() {
        return Err(format!(
            "{} could not play the reply ({status})",
            player.name
        ));
    }
    Ok(())
}

/// Turn a recording into text for the input box, with the configured
/// speech-to-text backend. With `stt_backend = path` the recording is saved
/// in the workspace's `inbox/` and the text says where.
pub async fn transcribe(home: &Path, workspace: &Path, wav: &[u8]) -> Result<String, String> {
    let transcriber = match crate::media::transcriber(home) {
        Plan::Use(t) => t,
        Plan::Off { hint } => {
            return Err(format!("speech-to-text is not set up: {hint}"));
        }
        Plan::Unavailable { reason, hint } => {
            return Err(format!("speech-to-text is not usable: {reason} — {hint}"));
        }
    };
    if transcriber.passes_audio() {
        let dir = workspace.join("inbox");
        std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let name = format!("voice-{}.wav", chrono::Local::now().format("%Y%m%d-%H%M%S"));
        std::fs::write(dir.join(&name), wav).map_err(|e| format!("save {name}: {e}"))?;
        return Ok(crate::media::passed_audio_text(
            &format!("inbox/{name}"),
            "audio/wav",
            wav.len(),
            "",
        ));
    }
    transcriber
        .transcribe(wav, "recording.wav", "audio/wav")
        .await
}

/// Speak `reply` through the TTS backend and a player found for its
/// format, until the player ends.
pub async fn speak(home: &Path, reply: &str, pid: &Mutex<Option<u32>>) -> Result<(), String> {
    let lookup = crate::connectors::Lookup::load(home);
    let config = match crate::media::speech(home) {
        Plan::Use(config) => config,
        Plan::Off { hint } => return Err(format!("text-to-speech is off: {hint}")),
        Plan::Unavailable { reason, hint } => {
            return Err(format!("text-to-speech is not usable: {reason} — {hint}"));
        }
    };
    let mut text = oscar_tools::voice::spoken_text(reply);
    if text.chars().count() > SPOKEN_CHARS {
        text = text.chars().take(SPOKEN_CHARS).collect::<String>() + "…";
    }
    if text.trim().is_empty() {
        return Ok(());
    }
    // Find the player before spending a request on audio nobody can hear.
    let format = config.format;
    let Some(player) = find_player(&lookup.as_fn(), format) else {
        return Err(no_player(format));
    };
    // Longer than one request takes: in parts, played in order (one file
    // when they join).
    for audio in config.synthesize_parts(&text, None).await? {
        run_player(&player, &audio, format, pid).await?;
    }
    Ok(())
}

fn no_player(format: AudioFormat) -> String {
    format!(
        "no player for {} audio was found: install ffplay (ffmpeg), mpv, paplay or aplay, or set \
         voice_player to a command that plays {{input_path}}",
        format.extension()
    )
}

/// Why voice input cannot start, if it cannot.
pub fn not_ready(home: &Path) -> Option<String> {
    let lookup = crate::connectors::Lookup::load(home);
    if find_recorder(&lookup.as_fn()).is_none() {
        return Some(
            "no recorder was found: install arecord (alsa-utils), ffmpeg or sox, or set \
             voice_recorder to a command that records a WAV file to {output_path}"
                .into(),
        );
    }
    match crate::media::transcriber(home) {
        Plan::Use(_) => None,
        Plan::Off { hint } => Some(format!("speech-to-text is not set up: {hint}")),
        Plan::Unavailable { reason, hint } => {
            Some(format!("speech-to-text is not usable: {reason} — {hint}"))
        }
    }
}

fn on_off(word: &str) -> Option<bool> {
    match word.to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" => Some(true),
        "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// The chat's voice mode: settings, the recording and the reply playing.
pub struct VoiceMode {
    pub enabled: bool,
    pub reply: ReplyMode,
    recording: Option<Recording>,
    playback: Option<Playback>,
    /// Bumped by every start and cancel: a transcript for an older
    /// recording is dropped.
    generation: u64,
    started: Option<std::time::Instant>,
    /// A recording ends when you stop talking, and is sent at once.
    pub hands_free: bool,
    /// Listen again after a spoken turn's reply (hands-free only).
    pub continuous: bool,
    /// Talking over a reply being spoken stops it.
    pub barge_in: bool,
    vad: crate::voice_vad::Vad,
    /// A spoken turn ended: listen again once nothing plays or runs.
    relisten: bool,
    /// The recording was started while a reply plays (for barge-in).
    barging: bool,
}

impl VoiceMode {
    pub fn load(home: &Path) -> Self {
        let lookup = crate::connectors::Lookup::load(home);
        let enabled = !matches!(
            lookup
                .get("OSCAR_VOICE_MODE")
                .map(|v| v.to_ascii_lowercase())
                .as_deref(),
            Some("off" | "false" | "no" | "0")
        );
        let reply = lookup
            .get("OSCAR_VOICE_REPLY")
            .and_then(|v| ReplyMode::parse(&v))
            .unwrap_or(ReplyMode::Off);
        let flag = |name: &str, default: bool| match lookup
            .get(name)
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("on" | "true" | "yes" | "1") => true,
            Some("off" | "false" | "no" | "0") => false,
            _ => default,
        };
        Self {
            enabled,
            reply,
            recording: None,
            playback: None,
            generation: 0,
            started: None,
            hands_free: flag("OSCAR_VOICE_HANDS_FREE", false),
            continuous: flag("OSCAR_VOICE_CONTINUOUS", false),
            barge_in: flag("OSCAR_VOICE_BARGE_IN", true),
            vad: crate::voice_vad::Vad::from_lookup(&lookup.as_fn()),
            relisten: false,
            barging: false,
        }
    }

    /// Start a recording (Ctrl+B, or hands-free listening again); `false`
    /// when it could not start (said in the chat).
    fn start_recording(&mut self, app: &mut oscar_tui::App, home: &Path) -> bool {
        if let Some(why) = not_ready(home) {
            app.error(&format!("Voice input is not available: {why}"));
            return false;
        }
        let lookup = crate::connectors::Lookup::load(home);
        let Some(recorder) = find_recorder(&lookup.as_fn()) else {
            return false;
        };
        match Recording::start(&recorder) {
            Ok(recording) => {
                self.generation += 1;
                self.recording = Some(recording);
                self.started = Some(std::time::Instant::now());
                app.voice = oscar_tui::VoiceState::Recording(std::time::Instant::now());
                true
            }
            Err(e) => {
                app.error(&format!("Recording did not start: {e}"));
                false
            }
        }
    }

    fn stop_playback(&mut self) {
        if let Some(playback) = self.playback.take() {
            playback.stop();
        }
    }

    /// Ctrl+B: start recording, or stop and transcribe.
    pub fn toggle(
        &mut self,
        app: &mut oscar_tui::App,
        home: &Path,
        workspace: &Path,
        send: Arc<dyn Fn(Event) + Send + Sync>,
    ) {
        use oscar_tui::VoiceState;
        if let Some(recording) = self.recording.take() {
            app.voice = VoiceState::Transcribing;
            let generation = self.generation;
            let (home, workspace) = (home.to_path_buf(), workspace.to_path_buf());
            tokio::spawn(async move {
                let result = match recording.stop().await {
                    Ok(wav) => transcribe(&home, &workspace, &wav).await,
                    Err(e) => Err(e),
                };
                send(match result {
                    Ok(text) => Event::Transcript { generation, text },
                    Err(why) => Event::Failed { generation, why },
                });
            });
            return;
        }
        if !self.enabled {
            app.notice("Voice mode is off: /voice on turns it on (voice_mode in config.toml).");
            return;
        }
        // Ctrl+B while a reply is spoken stops it (barge-in by hand).
        self.stop_playback();
        self.barging = false;
        self.relisten = false;
        self.start_recording(app, home);
    }

    /// Called every second: a recorder that stopped by itself is reported,
    /// and a recording that runs too long is stopped.
    pub fn tick(
        &mut self,
        app: &mut oscar_tui::App,
        home: &Path,
        workspace: &Path,
        send: Arc<dyn Fn(Event) + Send + Sync>,
    ) {
        if let Some(recording) = self.recording.as_mut()
            && let Some(problem) = recording.exited()
        {
            self.recording = None;
            app.voice = oscar_tui::VoiceState::Idle;
            app.error(&format!("Recording stopped: {problem}"));
            return;
        }
        if self.recording.is_some() && self.started.is_some_and(|t| t.elapsed() >= MAX_RECORDING) {
            app.notice("Recording reached 5 minutes and stopped.");
            self.toggle(app, home, workspace, send);
            return;
        }
        let playing = self.playback.as_ref().is_some_and(|p| !p.finished());
        if self.playback.as_ref().is_some_and(Playback::finished) {
            self.playback = None;
        }
        if self.hands_free {
            self.listen(app, home, workspace, send, playing);
        }
    }

    /// Hands-free, every tick: barge-in while a reply plays, the end of
    /// speech, and listening again after a spoken turn.
    fn listen(
        &mut self,
        app: &mut oscar_tui::App,
        home: &Path,
        workspace: &Path,
        send: Arc<dyn Fn(Event) + Send + Sync>,
        playing: bool,
    ) {
        use crate::voice_vad::{Heard, barged, heard};
        if let Some(recording) = self.recording.as_ref() {
            let levels = recording.levels();
            if self.barging {
                if playing {
                    if self.barge_in && barged(&levels, &self.vad) {
                        self.stop_playback();
                        self.barging = false;
                        app.notice("You spoke: the reply stopped, listening.");
                    }
                    return;
                }
                // The reply ended by itself: what was recorded holds its
                // sound, so listening starts afresh.
                self.barging = false;
                if let Some(recording) = self.recording.take() {
                    recording.cancel();
                }
                self.start_recording(app, home);
                return;
            }
            match heard(&levels, &self.vad) {
                Heard::Done => self.toggle(app, home, workspace, send),
                Heard::Waiting if self.started.is_some_and(|t| t.elapsed() >= NO_SPEECH) => {
                    self.generation += 1;
                    if let Some(recording) = self.recording.take() {
                        recording.cancel();
                    }
                    app.voice = oscar_tui::VoiceState::Idle;
                    app.notice("Nothing heard: hands-free listening stopped (Ctrl+B talks).");
                }
                _ => {}
            }
            return;
        }
        if self.relisten && !playing && !app.status.busy && self.enabled {
            self.relisten = false;
            self.start_recording(app, home);
        }
    }

    /// Esc: drop the recording, or ignore the transcription under way.
    pub fn cancel(&mut self, app: &mut oscar_tui::App) {
        self.generation += 1;
        if let Some(recording) = self.recording.take() {
            recording.cancel();
            app.notice("Recording dropped.");
        } else {
            app.notice("Transcription dropped.");
        }
        app.voice = oscar_tui::VoiceState::Idle;
    }

    /// Work done beside the screen came back. Hands-free, a transcript is
    /// returned to be sent at once (when no turn runs).
    pub fn event(&mut self, app: &mut oscar_tui::App, event: Event, busy: bool) -> Option<String> {
        match event {
            Event::Transcript { generation, text } if generation == self.generation => {
                if self.hands_free && !busy && !text.trim().is_empty() {
                    app.voice = oscar_tui::VoiceState::Idle;
                    return Some(text.trim().to_string());
                }
                app.voice_transcript(&text);
            }
            Event::Failed { generation, why } if generation == self.generation => {
                app.voice = oscar_tui::VoiceState::Idle;
                app.error(&format!("The recording could not be transcribed: {why}"));
            }
            Event::SpeechFailed(why) => app.notice(&format!("The reply was not spoken: {why}")),
            // For a recording that was dropped meanwhile.
            _ => {}
        }
        None
    }

    /// After a turn: speak the reply when `voice_reply` wants it.
    pub fn after_turn(
        &mut self,
        home: &Path,
        reply: &str,
        spoken_input: bool,
        send: Arc<dyn Fn(Event) + Send + Sync>,
    ) {
        // Continuous: a spoken turn is followed by listening again.
        self.relisten = self.hands_free && self.continuous && spoken_input && self.enabled;
        let wanted = match self.reply {
            ReplyMode::Off => false,
            ReplyMode::Voice => spoken_input,
            ReplyMode::Always => true,
        };
        if !wanted || reply.trim().is_empty() {
            return;
        }
        self.stop_playback();
        let (owned, reply) = (home.to_path_buf(), reply.to_string());
        let pid: Arc<Mutex<Option<u32>>> = Arc::default();
        let slot = pid.clone();
        let task = tokio::spawn(async move {
            if let Err(why) = speak(&owned, &reply, &slot).await {
                send(Event::SpeechFailed(why));
            }
        });
        self.playback = Some(Playback { pid, task });
        // Listening during the reply, for barge-in.
        if self.relisten && self.barge_in && self.recording.is_none() {
            let lookup = crate::connectors::Lookup::load(home);
            if not_ready(home).is_none()
                && let Some(recorder) = find_recorder(&lookup.as_fn())
                && let Ok(recording) = Recording::start(&recorder)
            {
                self.generation += 1;
                self.recording = Some(recording);
                self.started = Some(std::time::Instant::now());
                self.barging = true;
                self.relisten = false;
            }
        }
    }

    /// `/voice …` in the chat.
    pub fn command(&mut self, home: &Path, rest: &str) -> String {
        let words: Vec<&str> = rest.split_whitespace().collect();
        match words.as_slice() {
            [] | ["status"] => self.status(home),
            ["on"] => {
                self.enabled = true;
                match not_ready(home) {
                    None => "Voice mode on: Ctrl+B records, Ctrl+B again stops and puts the \
                             transcript in the input (Enter or Ctrl+B sends it), Esc drops it."
                        .into(),
                    Some(why) => format!("Voice mode on, but recording cannot start yet: {why}"),
                }
            }
            ["off"] => {
                self.enabled = false;
                self.generation += 1;
                if let Some(recording) = self.recording.take() {
                    recording.cancel();
                }
                self.stop_playback();
                "Voice mode off for this chat (voice_mode = \"off\" in config.toml makes it the \
                 default)."
                    .into()
            }
            ["stop"] => {
                self.stop_playback();
                "Stopped speaking.".into()
            }
            ["handsfree" | "hands-free"] => format!(
                "Hands-free: {} · /voice handsfree on|off (a recording ends when you stop \
                 talking, and is sent at once).",
                if self.hands_free { "on" } else { "off" }
            ),
            ["handsfree" | "hands-free", state] => match on_off(state) {
                Some(on) => {
                    self.hands_free = on;
                    if !on {
                        self.relisten = false;
                    }
                    if on {
                        "Hands-free on: Ctrl+B starts listening; when you stop talking, what you \
                         said is sent. /voice continuous on listens again after each reply."
                            .into()
                    } else {
                        "Hands-free off: Ctrl+B starts and stops a recording.".into()
                    }
                }
                None => "usage: /voice handsfree on|off".into(),
            },
            ["continuous", state] => match on_off(state) {
                Some(on) => {
                    self.continuous = on;
                    if on {
                        self.hands_free = true;
                        "Continuous on (hands-free too): after each spoken turn's reply Oscar \
                         listens again; talking over a reply stops it (/voice bargein off \
                         keeps it playing)."
                            .into()
                    } else {
                        self.relisten = false;
                        "Continuous off: Ctrl+B starts each recording.".into()
                    }
                }
                None => "usage: /voice continuous on|off".into(),
            },
            ["bargein" | "barge-in", state] => match on_off(state) {
                Some(on) => {
                    self.barge_in = on;
                    format!(
                        "Barge-in {}.",
                        if on {
                            "on: talking over a spoken reply stops it"
                        } else {
                            "off: spoken replies play to the end"
                        }
                    )
                }
                None => "usage: /voice bargein on|off".into(),
            },
            ["reply"] => format!(
                "Spoken replies: {} · /voice reply off|voice|always (voice: replies to what you \
                 said with Ctrl+B).",
                self.reply.name()
            ),
            ["reply", mode] => match ReplyMode::parse(mode) {
                Some(mode) => {
                    self.reply = mode;
                    if mode == ReplyMode::Off {
                        self.stop_playback();
                    }
                    let lookup = crate::connectors::Lookup::load(home);
                    let tts = crate::media::speech(home);
                    let player = match &tts {
                        Plan::Use(c) => find_player(&lookup.as_fn(), c.format).map(|p| p.name),
                        _ => None,
                    };
                    match (mode, tts, player) {
                        (ReplyMode::Off, _, _) => "Replies are not spoken.".into(),
                        (_, Plan::Use(c), Some(player)) => format!(
                            "Replies are spoken ({}) with {}, played by {player}.",
                            if mode == ReplyMode::Voice {
                                "after a spoken message"
                            } else {
                                "always"
                            },
                            c.describe()
                        ),
                        (_, Plan::Use(c), None) => {
                            format!("Replies would be spoken, but {}", no_player(c.format))
                        }
                        (_, Plan::Off { hint }, _) => {
                            format!("Replies would be spoken, but text-to-speech is off: {hint}")
                        }
                        (_, Plan::Unavailable { reason, .. }, _) => format!(
                            "Replies would be spoken, but text-to-speech is not usable: {reason}"
                        ),
                    }
                }
                None => "usage: /voice reply off|voice|always".into(),
            },
            _ => "usage: /voice [on|off|stop|status|reply off|voice|always|handsfree on|off|\
                  continuous on|off|bargein on|off]"
                .into(),
        }
    }

    fn status(&self, home: &Path) -> String {
        let lookup = crate::connectors::Lookup::load(home);
        let get = lookup.as_fn();
        let recorder = find_recorder(&get)
            .map(|r| r.name)
            .unwrap_or_else(|| "none found (arecord, ffmpeg or sox)".into());
        let stt = match crate::media::transcriber(home) {
            Plan::Use(t) => t.describe(),
            Plan::Off { .. } => "off".into(),
            Plan::Unavailable { reason, .. } => format!("not usable: {reason}"),
        };
        let (tts, player) = match crate::media::speech(home) {
            Plan::Use(c) => (
                c.describe(),
                find_player(&get, c.format)
                    .map(|p| p.name)
                    .unwrap_or_else(|| "none found (ffplay, mpv, paplay or aplay)".into()),
            ),
            Plan::Off { .. } => ("off".into(), "-".into()),
            Plan::Unavailable { reason, .. } => (format!("not usable: {reason}"), "-".into()),
        };
        format!(
            "voice mode: {} (Ctrl+B records) · recorder: {recorder} · speech-to-text: {stt}\n\
             spoken replies: {} · text-to-speech: {tts} · player: {player}\n\
             hands-free: {} · continuous: {} · barge-in: {}\n\
             /voice on|off · /voice reply off|voice|always · /voice stop · /voice handsfree \
             on|off · /voice continuous on|off · /voice bargein on|off",
            if self.enabled { "on" } else { "off" },
            self.reply.name(),
            if self.hands_free { "on" } else { "off" },
            if self.continuous { "on" } else { "off" },
            if self.barge_in { "on" } else { "off" },
        )
    }

    /// The chat is closing: nothing keeps recording or playing.
    pub fn stop_all(&mut self) {
        if let Some(recording) = self.recording.take() {
            recording.cancel();
        }
        self.stop_playback();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn scratch(tag: &str) -> oscar_testkit::TempDir {
        oscar_testkit::TempDir::new(&format!("voice-mode-{tag}"))
    }

    fn script(dir: &Path, name: &str, body: &str) {
        let path = dir.join(name);
        oscar_testkit::write_executable(&path, format!("#!/bin/sh\n{body}\n"));
    }

    #[test]
    fn recorders_and_players_are_found_in_order_and_configurable() {
        let dir = scratch("find");
        let path = dir.display().to_string();
        assert!(find_recorder(&lookup(&[("PATH", &path)])).is_none());
        assert!(find_player(&lookup(&[("PATH", &path)]), AudioFormat::Mp3).is_none());
        script(&dir, "sox", "exit 0");
        assert_eq!(
            find_recorder(&lookup(&[("PATH", &path)])).unwrap().name,
            "sox"
        );
        script(&dir, "ffmpeg", "exit 0");
        let ff = find_recorder(&lookup(&[("PATH", &path)])).unwrap();
        assert_eq!(ff.name, "ffmpeg (alsa)");
        let ff = find_recorder(&lookup(&[("PATH", &path), ("PULSE_SERVER", "unix:/x")])).unwrap();
        assert_eq!(ff.name, "ffmpeg (pulse)");
        script(&dir, "arecord", "exit 0");
        assert_eq!(
            find_recorder(&lookup(&[("PATH", &path)])).unwrap().name,
            "arecord"
        );
        let custom = find_recorder(&lookup(&[
            ("PATH", &path),
            ("OSCAR_VOICE_RECORDER", "my-rec --out {output_path}"),
        ]))
        .unwrap();
        assert_eq!(custom.name, "voice_recorder");

        // aplay plays WAV only; MP3 needs ffplay or mpv.
        script(&dir, "aplay", "exit 0");
        assert_eq!(
            find_player(&lookup(&[("PATH", &path)]), AudioFormat::Wav)
                .unwrap()
                .name,
            "aplay"
        );
        assert!(find_player(&lookup(&[("PATH", &path)]), AudioFormat::Mp3).is_none());
        script(&dir, "ffplay", "exit 0");
        assert_eq!(
            find_player(&lookup(&[("PATH", &path)]), AudioFormat::Mp3)
                .unwrap()
                .name,
            "ffplay"
        );
        assert!(ReplyMode::parse("voice") == Some(ReplyMode::Voice));
        assert!(ReplyMode::parse("loud").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_recorder_is_stopped_with_sigint_and_its_file_read() {
        let dir = scratch("record");
        // Waits for SIGINT (the handler set before anything is written) and
        // appends a mark, as a real recorder finishes its header there.
        script(
            &dir,
            "arecord",
            r#"for a in "$@"; do out="$a"; done
trap 'printf -- "-finished" >> "$out"; exit 0' INT
printf 'RIFF----WAVEfmt 0123456789012345678901234567890123456789-audio' > "$out"
while true; do sleep 0.05; done"#,
        );
        let path = dir.display().to_string();
        let recorder = find_recorder(&lookup(&[("PATH", &path)])).unwrap();
        let mut recording = Recording::start(&recorder).unwrap();
        // Stopped once it is recording (the file written: the handler is
        // set), however slow a loaded machine is to start it.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::fs::metadata(&recording.file).map_or(true, |m| m.len() <= 44) {
            assert!(
                std::time::Instant::now() < deadline,
                "the recorder never started"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(recording.exited().is_none(), "still recording");
        let audio = recording.stop().await.unwrap();
        let text = String::from_utf8_lossy(&audio);
        assert!(text.starts_with("RIFF"), "{text}");
        assert!(text.ends_with("-finished"), "stopped with SIGINT: {text}");

        // A recorder that gives up at once says why.
        script(&dir, "arecord", "echo 'no soundcards found' >&2; exit 1");
        let mut failing = Recording::start(&recorder).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let problem = failing.exited().expect("it stopped");
        assert!(problem.contains("no soundcards found"), "{problem}");

        // Nothing recorded: an error, not an empty transcript.
        script(
            &dir,
            "arecord",
            "trap 'exit 0' INT; while true; do sleep 0.05; done",
        );
        let silent = Recording::start(&recorder).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            silent
                .stop()
                .await
                .unwrap_err()
                .contains("recorded nothing")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_configured_player_gets_the_file() {
        let dir = scratch("play");
        let log = dir.join("played");
        let player = find_player(
            &lookup(&[(
                "OSCAR_VOICE_PLAYER",
                &format!("cp {{input_path}} {}", log.display()),
            )]),
            AudioFormat::Mp3,
        )
        .unwrap();
        let pid = Mutex::new(None);
        run_player(&player, b"ID3-reply", AudioFormat::Mp3, &pid)
            .await
            .unwrap();
        assert!(pid.lock().unwrap().is_some());
        assert_eq!(std::fs::read(&log).unwrap(), b"ID3-reply");
        // A player that fails says so.
        let broken = find_player(
            &lookup(&[("OSCAR_VOICE_PLAYER", "exit 3")]),
            AudioFormat::Wav,
        )
        .unwrap();
        let err = run_player(&broken, b"RIFF", AudioFormat::Wav, &Mutex::new(None))
            .await
            .unwrap_err();
        assert!(err.contains("could not play"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A 16 kHz mono WAV: half a second of quiet, a second of tone, then
    /// two seconds of quiet, as a recorder still writing leaves it.
    fn speech_then_silence() -> Vec<u8> {
        let mut data = Vec::new();
        for i in 0..(16_000 * 7 / 2) {
            let loud = (8_000..24_000).contains(&i);
            let v = if loud {
                ((i as f32 * 0.3).sin() * 12_000.0) as i16
            } else {
                0
            };
            data.extend_from_slice(&v.to_le_bytes());
        }
        let mut out = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&16_000u32.to_le_bytes());
        out.extend_from_slice(&32_000u32.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data\0\0\0\0");
        out.extend_from_slice(&data);
        out
    }

    #[tokio::test]
    async fn a_growing_recording_tells_speech_from_silence() {
        let dir = scratch("vad");
        let wav = dir.join("sample.wav");
        std::fs::write(&wav, speech_then_silence()).unwrap();
        // A recorder that writes the sample, then waits to be stopped.
        script(
            &dir,
            "arecord",
            &format!(
                r#"for a in "$@"; do out="$a"; done
cp '{}' "$out"
trap 'exit 0' INT
while true; do sleep 0.05; done"#,
                wav.display()
            ),
        );
        let path = dir.display().to_string();
        let recorder = find_recorder(&lookup(&[("PATH", &path)])).unwrap();
        let recording = Recording::start(&recorder).unwrap();
        let mut state = crate::voice_vad::Heard::Waiting;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            state = crate::voice_vad::heard(&recording.levels(), &crate::voice_vad::Vad::default());
            if state == crate::voice_vad::Heard::Done {
                break;
            }
        }
        assert_eq!(state, crate::voice_vad::Heard::Done);
        recording.cancel();
    }

    fn mode() -> VoiceMode {
        let home = scratch("hands-free-home");
        VoiceMode::load(&home)
    }

    #[test]
    fn hands_free_continuous_and_barge_in_are_switched_in_the_chat() {
        let home = scratch("hands-free-cmd");
        let mut voice = mode();
        assert!(!voice.hands_free && !voice.continuous && voice.barge_in);
        assert!(
            voice
                .command(&home, "handsfree on")
                .contains("Hands-free on")
        );
        assert!(voice.hands_free);
        assert!(
            voice
                .command(&home, "continuous on")
                .contains("Continuous on")
        );
        assert!(voice.continuous && voice.hands_free);
        assert!(
            voice
                .command(&home, "bargein off")
                .contains("play to the end")
        );
        assert!(!voice.barge_in);
        let status = voice.status(&home);
        assert!(
            status.contains("hands-free: on · continuous: on · barge-in: off"),
            "{status}"
        );
        assert!(voice.command(&home, "handsfree maybe").contains("usage"));
        assert!(
            voice
                .command(&home, "continuous off")
                .contains("Continuous off")
        );
        assert!(!voice.continuous && !voice.relisten);
    }

    #[test]
    fn hands_free_transcripts_are_sent_unless_a_turn_runs() {
        let mut app = oscar_tui::App::new(Default::default(), Default::default());
        let mut voice = mode();
        let said = Event::Transcript {
            generation: 0,
            text: " book a table ".into(),
        };
        // Push-to-talk: into the input box.
        assert_eq!(voice.event(&mut app, said.clone(), false), None);
        voice.hands_free = true;
        assert_eq!(
            voice.event(&mut app, said.clone(), false).as_deref(),
            Some("book a table")
        );
        // A turn is running: it waits in the input box instead.
        assert_eq!(voice.event(&mut app, said, true), None);
        // An old recording's transcript is dropped.
        let old = Event::Transcript {
            generation: 7,
            text: "late".into(),
        };
        assert_eq!(voice.event(&mut app, old, false), None);
        // Continuous: a spoken turn arms listening again.
        voice.continuous = true;
        voice.reply = ReplyMode::Off;
        voice.after_turn(Path::new("/nonexistent"), "ok", true, Arc::new(|_| {}));
        assert!(voice.relisten);
        voice.after_turn(Path::new("/nonexistent"), "ok", false, Arc::new(|_| {}));
        assert!(!voice.relisten, "typed turns do not start listening");
    }
}
