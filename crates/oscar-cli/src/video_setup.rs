//! `video_analyze` as configured (off unless `video_analyze = "on"`): the
//! limits (`video_max_mb`, `video_max_seconds`, `video_frames`), ffmpeg
//! (`ffmpeg_path`, else `ffmpeg` on the `PATH`; ffprobe beside it), and the
//! executor Oscar's shell commands use, so ffmpeg runs in the same sandbox.
//!
//! Offered only when it is turned on, ffmpeg is found (on this machine; in
//! the Docker sandbox the container's image must have it, which a run
//! reports), commands do not run over SSH, and some model can see (the
//! vision model, or the main model).

use crate::connectors::Lookup;
use crate::{Cfg, SandboxMode};
use oscar_core::Vision;
use oscar_tools::shell::Executor;
use oscar_tools::video::{
    DEFAULT_FRAMES, DEFAULT_MAX_MB, DEFAULT_MAX_SECONDS, MAX_FRAMES, VideoAnalyze, VideoConfig,
};
use oscar_tools::{AuxVision, Jail};
use std::path::{Path, PathBuf};

fn on(lookup: &Lookup) -> bool {
    oscar_tools::search::switch(lookup.get("OSCAR_VIDEO_ANALYZE"), false)
}

fn number(lookup: &Lookup, var: &str, default: u64, low: u64, high: u64) -> u64 {
    lookup
        .get(var)
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|n| n.clamp(low, high))
        .unwrap_or(default)
}

/// The limits and programs from the settings.
pub(crate) fn config(lookup: &Lookup) -> VideoConfig {
    let ffmpeg = lookup
        .get("OSCAR_FFMPEG")
        .unwrap_or_else(|| "ffmpeg".to_string());
    VideoConfig {
        ffprobe: VideoConfig::ffprobe_for(&ffmpeg),
        ffmpeg,
        max_bytes: number(lookup, "OSCAR_VIDEO_MAX_MB", DEFAULT_MAX_MB, 1, 4096) * 1024 * 1024,
        max_seconds: number(
            lookup,
            "OSCAR_VIDEO_MAX_SECONDS",
            DEFAULT_MAX_SECONDS,
            1,
            86_400,
        ),
        frames: number(
            lookup,
            "OSCAR_VIDEO_FRAMES",
            DEFAULT_FRAMES as u64,
            1,
            MAX_FRAMES as u64,
        ) as usize,
    }
}

/// `program` as found on this machine: a path that is an executable file,
/// or a name on the `PATH`.
fn found(program: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let executable = |p: &Path| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        let path = PathBuf::from(program);
        return executable(&path).then_some(path);
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(program))
            .find(|p| executable(p))
    })
}

/// Where Oscar's commands run, as `bash` runs them.
fn executor(cfg: &Cfg) -> Executor {
    match cfg.sandbox {
        SandboxMode::Workspace => Executor::Jail(Jail::detect(&cfg.workspace)),
        SandboxMode::Docker | SandboxMode::Ssh => crate::backends::executor(cfg),
        SandboxMode::Host => Executor::Host(
            oscar_tools::host::HostShell::new(
                &cfg.workspace,
                cfg.protected(),
                Some(cfg.home.join("audit").join("commands.jsonl")),
            )
            .with_readable(cfg.readable_dirs()),
        ),
    }
}

/// Why the tool is not offered, or `None` when it can be.
fn blocked(cfg: &Cfg, lookup: &Lookup, can_see: bool) -> Option<String> {
    if !on(lookup) {
        return Some("off (video_analyze = \"on\" turns it on; it needs ffmpeg)".into());
    }
    if cfg.sandbox == SandboxMode::Ssh {
        return Some(
            "not offered: commands run over SSH, where Oscar cannot read the frames back".into(),
        );
    }
    let config = config(lookup);
    if cfg.sandbox != SandboxMode::Docker && found(&config.ffmpeg).is_none() {
        return Some(format!(
            "not offered: {} was not found (install ffmpeg, or set ffmpeg_path)",
            config.ffmpeg
        ));
    }
    if !can_see {
        return Some(
            "not offered: no model here can see (set vision_model to a model that sees)".into(),
        );
    }
    None
}

/// The tool, when it is turned on and can work. `aux` is the vision model;
/// `main` whether the main model sees.
pub(crate) fn tool(
    cfg: &Cfg,
    lookup: &Lookup,
    aux: Option<AuxVision>,
    main: Vision,
) -> Option<VideoAnalyze> {
    if blocked(cfg, lookup, aux.is_some() || main == Vision::Yes).is_some() {
        return None;
    }
    VideoAnalyze::new(config(lookup), executor(cfg), &cfg.workspace, aux)
}

/// The `doctor` line.
pub(crate) fn report(cfg: &Cfg, lookup: &Lookup, can_see: bool) -> (String, String) {
    let line = match blocked(cfg, lookup, can_see) {
        Some(why) => why,
        None => {
            let config = config(lookup);
            format!(
                "on: {} frames, videos up to {} MB and {}s, ffmpeg runs where commands run{}",
                config.frames,
                config.max_bytes / (1024 * 1024),
                config.max_seconds,
                if matches!(cfg.sandbox, SandboxMode::Workspace | SandboxMode::Docker) {
                    ""
                } else {
                    " (each use asks: no sandbox)"
                }
            )
        }
    };
    ("video".to_string(), line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_read_and_kept_within_limits() {
        let home = oscar_testkit::TempDir::new("video-setup");
        let lookup = Lookup::load(&home);
        assert!(!on(&lookup), "off by default");
        let defaults = config(&lookup);
        assert_eq!(defaults.frames, DEFAULT_FRAMES);
        assert_eq!(defaults.ffmpeg, "ffmpeg");
        assert_eq!(defaults.ffprobe, "ffprobe");
        std::fs::write(
            home.join("config.toml"),
            "video_analyze = \"on\"\nvideo_frames = \"40\"\nvideo_max_mb = \"10\"\n\
             video_max_seconds = \"90\"\nffmpeg_path = \"/opt/ff/bin/ffmpeg\"\n",
        )
        .unwrap();
        let lookup = Lookup::load(&home);
        assert!(on(&lookup));
        let cfg = config(&lookup);
        assert_eq!(cfg.frames, MAX_FRAMES, "capped");
        assert_eq!(cfg.max_bytes, 10 * 1024 * 1024);
        assert_eq!(cfg.max_seconds, 90);
        assert_eq!(cfg.ffprobe, "/opt/ff/bin/ffprobe");
        assert!(found("/opt/ff/bin/ffmpeg-that-is-not-there").is_none());
    }
}
