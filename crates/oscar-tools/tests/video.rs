//! `video_analyze` with a fake ffmpeg and ffprobe (shell scripts that write
//! a small PNG per frame) and a fake vision model: frames sampled evenly,
//! paths quoted, limits, the auxiliary model or the main model, and the
//! temporary folder removed. No real ffmpeg, no network.

use async_trait::async_trait;
use oscar_core::{
    Completion, CompletionRequest, DeltaSink, Message, Provider, ProviderError, StopReason, Tool,
    ToolContext, Usage, Vision,
};
use oscar_testkit::{TempDir, write_executable};
use oscar_tools::shell::Executor;
use oscar_tools::{AuxVision, VideoAnalyze, VideoConfig};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

struct Setup {
    root: TempDir,
    ws: PathBuf,
    log: PathBuf,
    cfg: VideoConfig,
}

/// A workspace with `clip.mp4`, and fake programs: ffprobe says the video
/// is `length` seconds long, ffmpeg copies a 4×4 PNG to its last argument
/// and logs its arguments.
fn setup(length: &str) -> Setup {
    let root = TempDir::canonical("video");
    let ws = root.join("ws");
    let bin = root.join("bin");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(ws.join("clip.mp4"), b"not really a video").unwrap();
    let frame = root.join("frame.png");
    image::RgbImage::from_pixel(4, 4, image::Rgb([200, 30, 30]))
        .save_with_format(&frame, image::ImageFormat::Png)
        .unwrap();
    let log = root.join("ffmpeg.log");
    write_executable(
        &bin.join("ffprobe"),
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\necho {length}\n",
            log.display()
        ),
    );
    write_executable(
        &bin.join("ffmpeg"),
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\nfor last; do :; done\ncp '{}' \"$last\"\n",
            log.display(),
            frame.display()
        ),
    );
    let cfg = VideoConfig {
        ffmpeg: bin.join("ffmpeg").display().to_string(),
        ffprobe: bin.join("ffprobe").display().to_string(),
        ..VideoConfig::default()
    };
    Setup { root, ws, log, cfg }
}

fn tool(s: &Setup, cfg: VideoConfig, aux: Option<AuxVision>) -> VideoAnalyze {
    let host = oscar_tools::host::HostShell::new(&s.ws, Vec::new(), None);
    VideoAnalyze::new(cfg, Executor::Host(host), &s.ws, aux).unwrap()
}

fn seeing(ws: &Path) -> ToolContext {
    ToolContext::new(ws.to_path_buf()).with_vision(Vision::Yes)
}

/// A vision model that records what it was shown.
struct Eyes(Mutex<Vec<CompletionRequest>>);

#[async_trait]
impl Provider for Eyes {
    fn name(&self) -> &str {
        "eyes"
    }

    async fn complete(
        &self,
        request: CompletionRequest,
        _sink: DeltaSink,
    ) -> Result<Completion, ProviderError> {
        self.0.lock().unwrap().push(request);
        Ok(Completion {
            message: Message::assistant("A red square stays still.", Vec::new()),
            usage: Usage::default(),
            stop: StopReason::EndTurn,
        })
    }
}

#[tokio::test]
async fn frames_go_to_the_main_model_spread_over_the_video() {
    let s = setup("12.0");
    let video = tool(&s, s.cfg.clone(), None);
    assert!(video.spec().needs_approval, "on the machine itself it asks");
    let out = video
        .run(
            serde_json::json!({"video": "clip.mp4", "question": "what moves?", "frames": 4}),
            &seeing(&s.ws),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(out.images.len(), 4);
    // Evenly spread: 1.5, 4.5, 7.5, 10.5.
    assert!(
        out.content.contains("at 0:01.5, 0:04.5, 0:07.5, 0:10.5"),
        "{}",
        out.content
    );
    assert!(out.content.contains("what moves?"));
    let log = std::fs::read_to_string(&s.log).unwrap();
    assert!(log.contains("-ss 1.500 -i ./clip.mp4 -frames:v 1"), "{log}");
    assert!(log.contains("-ss 10.500"), "{log}");
    // The frames' folder is gone, and `.oscar` with it (it was made here).
    assert!(!s.ws.join(".oscar").exists());
}

#[tokio::test]
async fn an_auxiliary_model_sees_every_frame_in_one_request() {
    let s = setup("8");
    let eyes = Arc::new(Eyes(Mutex::new(Vec::new())));
    let aux = AuxVision {
        provider: eyes.clone(),
        model: "eye-model".into(),
    };
    let video = tool(&s, s.cfg.clone(), Some(aux));
    // The main model is blind: the auxiliary one looks.
    let ctx = ToolContext::new(s.ws.clone()).with_vision(Vision::No);
    let out = video
        .run(
            serde_json::json!({"video": "clip.mp4", "question": "what happens?"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("A red square stays still."));
    assert!(out.content.contains("eye-model"));
    assert!(out.images.is_empty());
    let asked = eyes.0.lock().unwrap();
    assert_eq!(asked.len(), 1);
    let message = &asked[0].messages[0];
    assert_eq!(message.images.len(), oscar_tools::video::DEFAULT_FRAMES);
    assert!(message.content.contains("what happens?"));
}

#[tokio::test]
async fn limits_are_kept_and_a_part_of_a_long_video_can_be_asked_for() {
    let s = setup("1200");
    let cfg = VideoConfig {
        max_seconds: 60,
        ..s.cfg.clone()
    };
    let video = tool(&s, cfg, None);
    let ctx = seeing(&s.ws);
    let out = video
        .run(
            serde_json::json!({"video": "clip.mp4", "question": "q"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(
        out.content.contains("video_max_seconds") && out.content.contains("start and end"),
        "{}",
        out.content
    );
    let out = video
        .run(
            serde_json::json!({"video": "clip.mp4", "question": "q", "start": 100, "end": 130, "frames": 2}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("from 1:40.0 to 2:10.0"),
        "{}",
        out.content
    );
    let out = video
        .run(
            serde_json::json!({"video": "clip.mp4", "question": "q", "start": 50, "end": 40}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(
        out.is_error && out.content.contains("before end"),
        "{}",
        out.content
    );

    // The file's size.
    let small = VideoConfig {
        max_bytes: 4,
        ..s.cfg.clone()
    };
    let out = tool(&s, small, None)
        .run(
            serde_json::json!({"video": "clip.mp4", "question": "q"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(
        out.is_error && out.content.contains("video_max_mb"),
        "{}",
        out.content
    );
}

#[tokio::test]
async fn names_are_quoted_and_only_workspace_files_are_read() {
    let s = setup("4");
    let video = tool(&s, s.cfg.clone(), None);
    let ctx = seeing(&s.ws);
    // A name the shell would act on, if it were not quoted.
    let tricky = "it's $(touch pwned) `touch pwned2`.mp4";
    std::fs::write(s.ws.join(tricky), b"x").unwrap();
    let out = video
        .run(
            serde_json::json!({"video": tricky, "question": "q", "frames": 1}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(!s.ws.join("pwned").exists() && !s.ws.join("pwned2").exists());
    assert!(!s.root.join("pwned").exists());
    // Outside the workspace: refused.
    std::fs::write(s.root.join("elsewhere.mp4"), b"x").unwrap();
    let out = video
        .run(
            serde_json::json!({"video": s.root.join("elsewhere.mp4"), "question": "q"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error, "{}", out.content);
}

#[tokio::test]
async fn missing_programs_and_blind_models_are_explained() {
    let s = setup("4");
    let missing = VideoConfig {
        ffprobe: s.root.join("bin/none").display().to_string(),
        ..s.cfg.clone()
    };
    let out = tool(&s, missing, None)
        .run(
            serde_json::json!({"video": "clip.mp4", "question": "q"}),
            &seeing(&s.ws),
        )
        .await
        .unwrap();
    assert!(
        out.is_error && out.content.contains("ffprobe"),
        "{}",
        out.content
    );
    let blind = ToolContext::new(s.ws.clone()).with_vision(Vision::No);
    let out = tool(&s, s.cfg.clone(), None)
        .run(
            serde_json::json!({"video": "clip.mp4", "question": "q"}),
            &blind,
        )
        .await
        .unwrap();
    assert!(
        out.is_error && out.content.contains("vision_model"),
        "{}",
        out.content
    );
}
