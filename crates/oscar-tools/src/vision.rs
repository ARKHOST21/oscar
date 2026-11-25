//! `vision_analyze`: look at an image file or URL and answer a question.
//!
//! Two ways to look:
//! - **an auxiliary model** (`OSCAR_VISION_MODEL`), when one is configured:
//!   the image and the question go to it and its answer comes back as text.
//!   This is how a model that cannot see gets to use images.
//! - **the main model itself**, otherwise: the image is attached to the tool
//!   result, so the model sees it on its next step.
//!
//! The tool is registered only when one of the two can see (see the CLI's
//! media module); a model with no way to see never gets offered it.

use crate::image_prep;
use crate::{schema, spec, string_arg};
use async_trait::async_trait;
use base64::Engine;
use oscar_core::{
    CompletionRequest, ImagePart, Message, Provider, Tool, ToolContext, ToolError, ToolOutput,
    ToolSpec,
};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

/// How long the auxiliary model may take.
const AUX_TIMEOUT: Duration = Duration::from_secs(120);
/// Largest image fetched from a URL.
const MAX_DOWNLOAD: usize = 20 * 1024 * 1024;

/// A model used only to look at images.
#[derive(Clone)]
pub struct AuxVision {
    pub provider: Arc<dyn Provider>,
    pub model: String,
}

pub struct VisionAnalyze {
    aux: Option<AuxVision>,
    allow_private: bool,
}

impl VisionAnalyze {
    /// `aux`: the auxiliary model, or `None` to show images to the main
    /// model.
    pub fn new(aux: Option<AuxVision>) -> Self {
        Self {
            aux,
            allow_private: false,
        }
    }

    /// Test-only: fetch from private addresses (local fake servers).
    pub fn allow_private(mut self, allow: bool) -> Self {
        self.allow_private = allow;
        self
    }

    async fn load(&self, source: &str, ctx: &ToolContext) -> Result<(Vec<u8>, String), String> {
        let source = source.trim();
        if let Some(rest) = source.strip_prefix("data:") {
            let (meta, data) = rest
                .split_once(',')
                .ok_or("a data: URL needs a comma before the data")?;
            if !meta.ends_with(";base64") {
                return Err("only base64 data: URLs are supported".into());
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data.trim())
                .map_err(|e| format!("data: URL is not valid base64: {e}"))?;
            return Ok((bytes, "data: URL".into()));
        }
        if source.starts_with("http://") || source.starts_with("https://") {
            let fetched = crate::web::fetch_bytes(source, self.allow_private, MAX_DOWNLOAD).await?;
            return Ok((fetched.body, source.to_string()));
        }
        let path = source.strip_prefix("file://").unwrap_or(source);
        let resolved = crate::resolve_for_read(ctx, path).map_err(|e| e.to_string())?;
        let size = tokio::fs::metadata(&resolved)
            .await
            .map_err(|e| format!("{}: {e}", resolved.display()))?
            .len();
        if size as usize > image_prep::MAX_INPUT_BYTES {
            return Err(format!(
                "{} is too large ({size} bytes)",
                resolved.display()
            ));
        }
        let bytes = tokio::fs::read(&resolved)
            .await
            .map_err(|e| format!("read {}: {e}", resolved.display()))?;
        Ok((bytes, resolved.display().to_string()))
    }

    async fn ask_aux(
        &self,
        aux: &AuxVision,
        image: ImagePart,
        question: &str,
    ) -> Result<String, String> {
        let prompt = format!(
            "Describe this image in detail, including any text in it, then answer the question. \
             Name an app, site or product only when its name is visible in the image, and say \
             when you are not sure.\n\n\
             Question: {question}"
        );
        let mut request = CompletionRequest::new(
            aux.model.clone(),
            vec![Message::user(prompt).with_images(vec![image])],
        );
        // Room for a reasoning model's thinking before its answer: with a
        // small budget the thinking used it all and the answer came empty.
        request.max_tokens = 8192;
        request.temperature = 0.1;
        // An empty answer is asked once more; still empty, what the model
        // reasoned is better than nothing.
        let mut reasoning = String::new();
        for _ in 0..2 {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let completion =
                tokio::time::timeout(AUX_TIMEOUT, aux.provider.complete(request.clone(), tx))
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
            if !text.is_empty() {
                return Ok(text);
            }
            let mut thought = String::new();
            while let Ok(delta) = rx.try_recv() {
                if let oscar_core::Delta::Reasoning(part) = delta {
                    thought.push_str(&part);
                }
            }
            if !thought.trim().is_empty() {
                reasoning = thought.trim().to_string();
            }
        }
        if reasoning.is_empty() {
            return Err(format!("{} returned an empty answer", aux.model));
        }
        Ok(format!(
            "(the vision model gave no answer; this is what it reasoned while looking)\n{reasoning}"
        ))
    }
}

#[async_trait]
impl Tool for VisionAnalyze {
    fn spec(&self) -> ToolSpec {
        spec(
            "vision_analyze",
            "Look at an image and answer a question about it: a file in the workspace, an \
             http(s) URL, or a data: URL. Use it for screenshots, photos, diagrams and \
             scanned text.",
            schema(
                json!({
                    "image_url": {"type": "string", "description": "image path (workspace-relative or absolute), http(s) URL, or data: URL"},
                    "question": {"type": "string", "description": "what to find out about the image"}
                }),
                &["image_url", "question"],
            ),
            // Files and data: URLs run freely; the approval gate asks for an
            // http(s) address (`oscar_approval::fetches_url`).
            false,
        )
    }

    /// Only reads: runs alongside other reads of the same reply.
    fn parallel_safe(&self, _args: &serde_json::Value) -> bool {
        true
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let source = string_arg("vision_analyze", &args, "image_url")?;
        let question = string_arg("vision_analyze", &args, "question")?;
        let (bytes, label) = match self.load(&source, ctx).await {
            Ok(loaded) => loaded,
            Err(why) => return Ok(ToolOutput::error(format!("cannot load the image: {why}"))),
        };
        let prepared = match image_prep::prepare(&bytes, Some(&label)) {
            Ok(p) => p,
            Err(why) => return Ok(ToolOutput::error(format!("{label}: {why}"))),
        };
        let note = prepared.describe();
        match &self.aux {
            Some(aux) => match self.ask_aux(aux, prepared.image, &question).await {
                Ok(answer) => Ok(ToolOutput::ok(format!(
                    "{label} ({note}), as seen by {}:\n{answer}",
                    aux.model
                ))),
                Err(why) => Ok(ToolOutput::error(format!(
                    "the vision model could not analyse {label}: {why}"
                ))),
            },
            None if !ctx.vision.sends_images() => Ok(ToolOutput::error(
                "the current model cannot see images and no vision model is configured \
                 (set vision_model in config.toml or OSCAR_VISION_MODEL)",
            )),
            None => Ok(ToolOutput::ok(format!(
                "{label} ({note}) is attached; look at it and answer: {question}"
            ))
            .with_image(prepared.image)),
        }
    }
}
