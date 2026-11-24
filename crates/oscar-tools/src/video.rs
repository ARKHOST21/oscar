//! `video_analyze` (opt-in): look at a video in the workspace and answer a
//! question about it.
//!
//! ffmpeg samples a few frames, evenly spread over the video (or over the
//! part asked for), and a model that can see looks at them: the auxiliary
//! vision model when one is configured (all frames in one request, its
//! answer comes back as text), else the main model (the frames are attached
//! to the result). ffprobe reads the length first.
//!
//! ffmpeg and ffprobe are optional external programs. They run where
//! Oscar's shell commands run (the configured [`Executor`]: the workspace
//! sandbox, the Docker container or the machine), with a fixed argument
//! list in which every path is quoted, and a time limit. The frames are
//! written to a temporary folder in the workspace (`.oscar/video-…`), read
//! back by Oscar and removed. The SSH backend runs commands on another
//! machine, whose files Oscar cannot read back, so the tool is not offered
//! there.
//!
//! Limits: the file's size, the length analysed (a longer video is refused
//! unless `start` and `end` pick a part within the limit), and the number
//! of frames ([`MAX_FRAMES`] at most).

use crate::image_prep;
use crate::shell::Executor;
use crate::vision::AuxVision;
use crate::{schema, spec, string_arg};
use async_trait::async_trait;
use oscar_core::{
    CompletionRequest, ImagePart, Message, Tool, ToolContext, ToolError, ToolOutput, ToolSpec,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Frames one call may ask for.
pub const MAX_FRAMES: usize = 16;
/// Frames sampled unless configured or asked otherwise.
pub const DEFAULT_FRAMES: usize = 8;
/// Largest video file, in megabytes, unless configured.
pub const DEFAULT_MAX_MB: u64 = 200;
/// Longest stretch analysed, in seconds, unless configured.
pub const DEFAULT_MAX_SECONDS: u64 = 600;
/// How long ffprobe may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long sampling every frame may take.
const FRAMES_TIMEOUT: Duration = Duration::from_secs(180);
/// How long the auxiliary model may take.
const AUX_TIMEOUT: Duration = Duration::from_secs(180);
/// Where the frames go, inside the workspace.
const SCRATCH: &str = ".oscar";

/// The limits and the programs.
#[derive(Debug, Clone)]
pub struct VideoConfig {
    /// ffmpeg as it is run where commands run (a name on the `PATH` or a
    /// path).
    pub ffmpeg: String,
    /// ffprobe, likewise (beside ffmpeg).
    pub ffprobe: String,
    pub max_bytes: u64,
    pub max_seconds: u64,
    /// Frames sampled by default (1 to [`MAX_FRAMES`]).
    pub frames: usize,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
            max_bytes: DEFAULT_MAX_MB * 1024 * 1024,
            max_seconds: DEFAULT_MAX_SECONDS,
            frames: DEFAULT_FRAMES,
        }
    }
}

impl VideoConfig {
    /// ffprobe beside `ffmpeg`: in the same folder when ffmpeg is a path.
    pub fn ffprobe_for(ffmpeg: &str) -> String {
        let path = Path::new(ffmpeg);
        match (path.parent(), path.file_name()) {
            (Some(dir), Some(_)) if !dir.as_os_str().is_empty() => {
                dir.join("ffprobe").display().to_string()
            }
            _ => "ffprobe".into(),
        }
    }
}

pub struct VideoAnalyze {
    cfg: VideoConfig,
    executor: Executor,
    /// The folder commands run in (the executor's workspace): videos are
    /// named relative to it.
    workspace: PathBuf,
    aux: Option<AuxVision>,
}

impl VideoAnalyze {
    /// `None` when `executor` cannot give the frames back (SSH runs
    /// commands on another machine).
    pub fn new(
        cfg: VideoConfig,
        executor: Executor,
        workspace: &Path,
        aux: Option<AuxVision>,
    ) -> Option<Self> {
        if matches!(executor, Executor::Ssh(_)) {
            return None;
        }
        Some(Self {
            cfg,
            executor,
            workspace: workspace.to_path_buf(),
            aux,
        })
    }

    /// Asks for approval unless the executor confines ffmpeg (the
    /// workspace sandbox, a container): on the machine itself it is a
    /// program parsing a file it was handed.
    fn confined(&self) -> bool {
        matches!(self.executor, Executor::Jail(_) | Executor::Docker(_))
    }

    async fn exec(&self, command: &str, timeout: Duration) -> Result<(String, i32), String> {
        match &self.executor {
            Executor::Jail(jail) => jail.exec(command, timeout).await,
            Executor::Host(host) => host.exec(command, timeout).await,
            Executor::Docker(docker) => docker.exec(command, timeout).await,
            Executor::Ssh(_) => Err("video_analyze cannot read frames back over SSH".into()),
            Executor::Unavailable(why) => Err(why.clone()),
        }
    }

    /// The video, checked: in the workspace, a file, not too large. Its
    /// path relative to the workspace (`./…`, so it never reads as an
    /// option) and a label.
    fn locate(&self, requested: &str, ctx: &ToolContext) -> Result<(String, String), String> {
        let resolved = crate::resolve_for_read(ctx, requested).map_err(|e| e.to_string())?;
        let workspace = self
            .workspace
            .canonicalize()
            .unwrap_or_else(|_| self.workspace.clone());
        let resolved = resolved.canonicalize().unwrap_or(resolved);
        let relative = resolved.strip_prefix(&workspace).map_err(|_| {
            format!(
                "{} is outside the workspace; video_analyze reads videos in the workspace only",
                resolved.display()
            )
        })?;
        let meta = std::fs::metadata(&resolved).map_err(|e| format!("{requested}: {e}"))?;
        if !meta.is_file() {
            return Err(format!("{requested} is not a file"));
        }
        if meta.len() > self.cfg.max_bytes {
            return Err(format!(
                "{requested} is {} MB; the limit is {} MB (video_max_mb)",
                meta.len() / (1024 * 1024),
                self.cfg.max_bytes / (1024 * 1024)
            ));
        }
        Ok((
            format!("./{}", relative.display()),
            relative.display().to_string(),
        ))
    }

    /// The video's length in seconds, from ffprobe.
    async fn duration(&self, relative: &str) -> Result<f64, String> {
        let command = format!(
            "{} -v error -show_entries format=duration -of default=noprint_wrappers=1:nokey=1 {}",
            quote(&self.cfg.ffprobe),
            quote(relative)
        );
        let (out, code) = self.exec(&command, PROBE_TIMEOUT).await?;
        let seconds = out
            .lines()
            .find_map(|l| l.trim().parse::<f64>().ok())
            .filter(|s| s.is_finite() && *s > 0.0);
        match (code, seconds) {
            (0, Some(s)) => Ok(s),
            (127, _) => Err(format!(
                "ffprobe was not found where commands run ({}); install ffmpeg there",
                self.cfg.ffprobe
            )),
            _ => Err(format!(
                "could not read the video's length (ffprobe: {})",
                clip(&out, 300)
            )),
        }
    }
}

/// `text` in single quotes for `sh`: nothing in it is interpreted.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// One line at most `max` characters, secrets masked.
fn clip(text: &str, max: usize) -> String {
    let text = oscar_core::redact(text.trim());
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max {
        return line;
    }
    let mut out: String = line.chars().take(max).collect();
    out.push('…');
    out
}

/// `seconds` as `m:ss.s`.
fn stamp(seconds: f64) -> String {
    let whole = seconds.max(0.0);
    let minutes = (whole / 60.0).floor() as u64;
    format!("{minutes}:{:04.1}", whole - minutes as f64 * 60.0)
}

/// `n` times evenly spread over `[start, end)` (each in the middle of its
/// share).
pub fn sample_times(start: f64, end: f64, n: usize) -> Vec<f64> {
    let n = n.max(1);
    let span = (end - start).max(0.0);
    (0..n)
        .map(|i| start + span * (i as f64 + 0.5) / n as f64)
        .collect()
}

/// A number argument (seconds), when given.
fn seconds_arg(args: &serde_json::Value, key: &str) -> Result<Option<f64>, ToolError> {
    match args.get(key).filter(|v| !v.is_null()) {
        None => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|s| s.is_finite() && *s >= 0.0)
            .map(Some)
            .ok_or_else(|| ToolError::InvalidArgs {
                tool: "video_analyze".into(),
                message: format!("'{key}' is a number of seconds (0 or more)"),
            }),
    }
}

/// A temporary folder in the workspace, removed when dropped (with
/// `.oscar` itself when this made it and it is left empty).
struct Scratch {
    dir: PathBuf,
    made_parent: Option<PathBuf>,
}

impl Scratch {
    fn new(workspace: &Path) -> Result<(Self, String), String> {
        let parent = workspace.join(SCRATCH);
        let made_parent = (!parent.exists()).then(|| parent.clone());
        let name = format!("video-{}", uuid::Uuid::new_v4().simple());
        let dir = parent.join(&name);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot make a folder for the frames: {e}"))?;
        Ok((Self { dir, made_parent }, format!("{SCRATCH}/{name}")))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
        if let Some(parent) = &self.made_parent {
            let _ = std::fs::remove_dir(parent);
        }
    }
}

impl VideoAnalyze {
    async fn ask_aux(
        &self,
        aux: &AuxVision,
        images: Vec<ImagePart>,
        intro: &str,
        question: &str,
    ) -> Result<String, String> {
        let prompt = format!(
            "{intro} Describe what happens across them, including any text shown, then answer \
             the question.\n\nQuestion: {question}"
        );
        let mut request = CompletionRequest::new(
            aux.model.clone(),
            vec![Message::user(prompt).with_images(images)],
        );
        request.max_tokens = 2048;
        request.temperature = 0.1;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let completion = tokio::time::timeout(AUX_TIMEOUT, aux.provider.complete(request, tx))
            .await
            .map_err(|_| {
                format!(
                    "{} did not answer within {}s",
                    aux.model,
                    AUX_TIMEOUT.as_secs()
                )
            })?
            .map_err(|e| e.to_string())?;
        let text = completion.message.content.trim().to_string();
        if text.is_empty() {
            return Err(format!("{} returned an empty answer", aux.model));
        }
        Ok(text)
    }

    async fn analyse(
        &self,
        args: &serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, String> {
        let requested = string_arg("video_analyze", args, "video").map_err(|e| e.to_string())?;
        let question = string_arg("video_analyze", args, "question").map_err(|e| e.to_string())?;
        let frames = args
            .get("frames")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .unwrap_or(self.cfg.frames)
            .clamp(1, MAX_FRAMES);
        let start = seconds_arg(args, "start").map_err(|e| e.to_string())?;
        let end = seconds_arg(args, "end").map_err(|e| e.to_string())?;
        if self.aux.is_none() && !ctx.vision.sends_images() {
            return Err(
                "the current model cannot see images and no vision model is configured \
                 (set vision_model in config.toml or OSCAR_VISION_MODEL)"
                    .into(),
            );
        }
        let (relative, label) = self.locate(&requested, ctx)?;
        let length = self.duration(&relative).await?;
        let start = start.unwrap_or(0.0);
        let end = end.unwrap_or(length).min(length);
        if start >= end {
            return Err(format!(
                "start ({start}s) must come before end ({end}s); the video is {length:.1}s long"
            ));
        }
        let span = end - start;
        if span > self.cfg.max_seconds as f64 {
            return Err(format!(
                "{label} is {length:.0}s long; video_analyze looks at {}s at most \
                 (video_max_seconds): give start and end (seconds) for the part to look at",
                self.cfg.max_seconds
            ));
        }
        let times = sample_times(start, end, frames);
        let (scratch, folder) = Scratch::new(&self.workspace)?;
        let command = times
            .iter()
            .enumerate()
            .map(|(i, t)| {
                format!(
                    "{} -nostdin -v error -ss {t:.3} -i {} -frames:v 1 -q:v 3 -y {}",
                    quote(&self.cfg.ffmpeg),
                    quote(&relative),
                    quote(&format!("{folder}/frame-{i:02}.jpg"))
                )
            })
            .collect::<Vec<_>>()
            .join(" ; ");
        let (out, code) = self.exec(&command, FRAMES_TIMEOUT).await?;
        if code == 127 {
            return Err(format!(
                "ffmpeg was not found where commands run ({}); install it there",
                self.cfg.ffmpeg
            ));
        }
        let mut images = Vec::new();
        let mut seen = Vec::new();
        let mut problems = Vec::new();
        for (i, t) in times.iter().enumerate() {
            let path = scratch.dir.join(format!("frame-{i:02}.jpg"));
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            match image_prep::prepare(&bytes, Some(&format!("{label} at {}", stamp(*t)))) {
                Ok(prepared) => {
                    images.push(prepared.image);
                    seen.push(stamp(*t));
                }
                Err(why) => problems.push(why),
            }
        }
        drop(scratch);
        if images.is_empty() {
            return Err(format!(
                "ffmpeg gave no frames of {label} ({})",
                if problems.is_empty() {
                    clip(&out, 300)
                } else {
                    clip(&problems.join("; "), 300)
                }
            ));
        }
        let intro = format!(
            "These are {} frames of the video {label} ({}), in order, at {}.",
            images.len(),
            if start > 0.0 || end < length {
                format!(
                    "from {} to {} of {}",
                    stamp(start),
                    stamp(end),
                    stamp(length)
                )
            } else {
                format!("{} long", stamp(length))
            },
            seen.join(", ")
        );
        match &self.aux {
            Some(aux) => {
                let answer = self
                    .ask_aux(aux, images, &intro, &question)
                    .await
                    .map_err(|why| format!("the vision model could not look at {label}: {why}"))?;
                Ok(ToolOutput::ok(format!(
                    "{intro} As seen by {}:\n{answer}",
                    aux.model
                )))
            }
            None => {
                let mut output = ToolOutput::ok(format!(
                    "{intro} They are attached; look at them in order and answer: {question}"
                ));
                for image in images {
                    output = output.with_image(image);
                }
                Ok(output)
            }
        }
    }
}

#[async_trait]
impl Tool for VideoAnalyze {
    fn spec(&self) -> ToolSpec {
        spec(
            "video_analyze",
            &format!(
                "Look at a video file in the workspace and answer a question about it: frames \
                 are sampled evenly (default {}, at most {MAX_FRAMES}) and looked at in order. \
                 Videos up to {} MB; at most {}s are looked at (use start and end for a part of \
                 a longer one).",
                self.cfg.frames,
                self.cfg.max_bytes / (1024 * 1024),
                self.cfg.max_seconds
            ),
            schema(
                json!({
                    "video": {"type": "string", "description": "the video file (workspace-relative or absolute, inside the workspace)"},
                    "question": {"type": "string", "description": "what to find out about the video"},
                    "frames": {"type": "integer", "minimum": 1, "maximum": MAX_FRAMES, "description": "how many frames to sample"},
                    "start": {"type": "number", "minimum": 0, "description": "where to start, in seconds (default: the beginning)"},
                    "end": {"type": "number", "minimum": 0, "description": "where to stop, in seconds (default: the end)"}
                }),
                &["video", "question"],
            ),
            !self.confined(),
        )
    }

    /// Reads only (its frames go to a folder of its own).
    fn parallel_safe(&self, _args: &serde_json::Value) -> bool {
        true
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        Ok(match self.analyse(&args, ctx).await {
            Ok(output) => output,
            Err(why) => ToolOutput::error(why),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_spread_evenly_and_stamped() {
        assert_eq!(sample_times(0.0, 10.0, 2), vec![2.5, 7.5]);
        assert_eq!(sample_times(10.0, 20.0, 1), vec![15.0]);
        assert_eq!(stamp(75.3), "1:15.3");
        assert_eq!(stamp(3.0), "0:03.0");
    }

    #[test]
    fn paths_are_quoted_for_the_shell() {
        assert_eq!(quote("./a b.mp4"), "'./a b.mp4'");
        assert_eq!(quote("./it's;rm -rf ~"), "'./it'\\''s;rm -rf ~'");
        assert_eq!(
            VideoConfig::ffprobe_for("/opt/ff/bin/ffmpeg"),
            "/opt/ff/bin/ffprobe"
        );
        assert_eq!(VideoConfig::ffprobe_for("ffmpeg"), "ffprobe");
    }
}
