//! `image_generate`: an image from a prompt, through a configured backend.
//!
//! Backends (`image_backend`):
//! - `openai`: OpenAI's `POST /v1/images/generations` (`gpt-image-1` by
//!   default) with `OPENAI_API_KEY`, or any server speaking it at
//!   `image_base_url` (key `OSCAR_IMAGE_API_KEY`, may be empty locally);
//! - `provider`: the configured chat provider's own
//!   `{base}/images/generations`, with that provider's key;
//! - `fal`: fal.ai's synchronous endpoint with `FAL_KEY`.
//!
//! Off unless `image_backend` is set: every image costs money. The tool
//! asks for approval (it spends money and reaches the network). The image
//! is written into the workspace (`images/` by default) and reported as an
//! attachment, so chats show it and gateways send it.

use crate::voice::{Lookup, Plan};
use crate::{schema, spec, string_arg};
use async_trait::async_trait;
use base64::Engine;
use oscar_core::{Attachment, Secret, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;

/// Longest one generation may take (large images take a minute or more).
const TIMEOUT: Duration = Duration::from_secs(180);
/// Largest image accepted from a backend.
pub const MAX_IMAGE: usize = 25 * 1024 * 1024;
/// Longest prompt sent.
const MAX_PROMPT: usize = 8000;

pub const OPENAI_BASE: &str = "https://api.openai.com/v1";
pub const FAL_BASE: &str = "https://fal.run";
pub const OPENAI_MODEL: &str = "gpt-image-1";
pub const FAL_MODEL: &str = "fal-ai/flux/schnell";

/// The chat provider's OpenAI-style endpoint, for `image_backend = "provider"`.
#[derive(Debug, Clone)]
pub struct Endpoint {
    /// The provider's id, for messages.
    pub name: String,
    /// Base URL, e.g. `https://openrouter.ai/api/v1`.
    pub base: String,
    pub key: Secret,
}

#[derive(Debug, Clone)]
pub enum ImageBackend {
    /// `POST {base}/images/generations`, bearer key (empty: no header).
    OpenAi {
        name: String,
        base: String,
        key: Secret,
    },
    /// `POST {base}/{model}`, `Authorization: Key <key>`.
    Fal { base: String, key: Secret },
}

#[derive(Debug, Clone)]
pub struct ImageConfig {
    pub backend: ImageBackend,
    pub model: String,
}

/// The OpenAI key when it really is for OpenAI (a custom `OPENAI_BASE_URL`
/// means it belongs to another endpoint).
fn openai_key(lookup: Lookup) -> Option<String> {
    let base = lookup("OPENAI_BASE_URL").unwrap_or_default();
    let official = base.is_empty() || base.trim_end_matches('/') == OPENAI_BASE;
    lookup("OPENAI_API_KEY").filter(|_| official)
}

/// Whether `image_generate` is usable, from `image_backend`, `image_model`,
/// `image_base_url` and the keys. `provider` is the chat provider's
/// OpenAI-style endpoint, or why it has none.
pub fn image_plan(lookup: Lookup, provider: Result<Endpoint, String>) -> Plan<ImageConfig> {
    let hint = "set image_backend = \"openai\" (OPENAI_API_KEY), \"provider\" (the chat \
                provider's /images/generations) or \"fal\" (FAL_KEY); each image costs money";
    let Some(backend) = lookup("OSCAR_IMAGE_BACKEND").map(|b| b.to_ascii_lowercase()) else {
        return Plan::Off { hint: hint.into() };
    };
    let model = lookup("OSCAR_IMAGE_MODEL");
    let base = lookup("OSCAR_IMAGE_BASE_URL").map(|b| b.trim_end_matches('/').to_string());
    match backend.as_str() {
        "off" | "none" => Plan::Off {
            hint: "image_backend = \"off\"".into(),
        },
        "openai" | "openai-compatible" => {
            let (base, key) = match base {
                // Another server speaking the OpenAI images API: its own key,
                // or none for a local one.
                Some(base) => (base, lookup("OSCAR_IMAGE_API_KEY").unwrap_or_default()),
                None => match lookup("OSCAR_IMAGE_API_KEY").or_else(|| openai_key(lookup)) {
                    Some(key) => (OPENAI_BASE.to_string(), key),
                    None => {
                        return Plan::Unavailable {
                            reason: "image_backend is openai but no OpenAI key is set".into(),
                            hint: "add OPENAI_API_KEY (or OSCAR_IMAGE_API_KEY) to \
                                   credentials.env, or set image_base_url for another server"
                                .into(),
                        };
                    }
                },
            };
            Plan::Use(ImageConfig {
                backend: ImageBackend::OpenAi {
                    name: "openai".into(),
                    base,
                    key: Secret::new(key),
                },
                model: model.unwrap_or_else(|| OPENAI_MODEL.into()),
            })
        }
        "provider" => match provider {
            Err(why) => Plan::Unavailable {
                reason: why,
                hint: "use image_backend = \"openai\" or \"fal\" instead".into(),
            },
            Ok(endpoint) => match model {
                None => Plan::Unavailable {
                    reason: format!(
                        "image_backend is provider ({}) but image_model is not set",
                        endpoint.name
                    ),
                    hint: "set image_model to an image model the provider serves".into(),
                },
                Some(model) => Plan::Use(ImageConfig {
                    backend: ImageBackend::OpenAi {
                        name: endpoint.name,
                        base: base.unwrap_or(endpoint.base),
                        key: endpoint.key,
                    },
                    model,
                }),
            },
        },
        "fal" => match lookup("FAL_KEY") {
            Some(key) => Plan::Use(ImageConfig {
                backend: ImageBackend::Fal {
                    base: base.unwrap_or_else(|| FAL_BASE.into()),
                    key: Secret::new(key),
                },
                model: model.unwrap_or_else(|| FAL_MODEL.into()),
            }),
            None => Plan::Unavailable {
                reason: "image_backend is fal but FAL_KEY is not set".into(),
                hint: "add FAL_KEY to credentials.env".into(),
            },
        },
        other => Plan::Unavailable {
            reason: format!("image_backend = \"{other}\" is not openai, provider or fal"),
            hint: hint.into(),
        },
    }
}

impl ImageConfig {
    /// For `oscar doctor`: backend, model and where requests go.
    pub fn describe(&self) -> String {
        match &self.backend {
            ImageBackend::OpenAi { name, base, .. } => {
                format!("{name} {} at {base}/images/generations", self.model)
            }
            ImageBackend::Fal { base, .. } => format!("fal.ai {} at {base}", self.model),
        }
    }

    fn label(&self) -> String {
        match &self.backend {
            ImageBackend::OpenAi { name, .. } => format!("{name} {}", self.model),
            ImageBackend::Fal { .. } => format!("fal.ai {}", self.model),
        }
    }

    /// Generate one image. Returns its bytes and MIME type.
    pub async fn generate(
        &self,
        prompt: &str,
        size: Option<(u32, u32)>,
    ) -> Result<(Vec<u8>, &'static str), String> {
        let client = client()?;
        let bytes = match &self.backend {
            ImageBackend::OpenAi { base, key, .. } => {
                let mut body = json!({"model": self.model, "prompt": prompt, "n": 1});
                if let Some((w, h)) = size {
                    body["size"] = json!(format!("{w}x{h}"));
                }
                // DALL·E answers with a link unless asked for the bytes;
                // gpt-image-1 always sends the bytes and refuses the field.
                if self.model.starts_with("dall-e") {
                    body["response_format"] = json!("b64_json");
                }
                let mut post = client.post(format!("{base}/images/generations"));
                if !key.expose().is_empty() {
                    post = post.bearer_auth(key.expose());
                }
                let reply = read_json("the images endpoint", post.json(&body).send().await).await?;
                let first = reply["data"].get(0).cloned().unwrap_or(Value::Null);
                if let Some(b64) = first["b64_json"].as_str() {
                    decode_base64(b64)?
                } else if let Some(url) = first["url"].as_str() {
                    fetch(&client, url).await?
                } else {
                    return Err("the images endpoint returned no image".into());
                }
            }
            ImageBackend::Fal { base, key } => {
                let mut body = json!({"prompt": prompt, "num_images": 1});
                if let Some((w, h)) = size {
                    body["image_size"] = json!({"width": w, "height": h});
                }
                let post = client
                    .post(format!("{base}/{}", self.model.trim_matches('/')))
                    .header("Authorization", format!("Key {}", key.expose()))
                    .json(&body);
                let reply = read_json("fal.ai", post.send().await).await?;
                let url = reply["images"]
                    .get(0)
                    .and_then(|i| i["url"].as_str())
                    .ok_or("fal.ai returned no image")?;
                fetch(&client, url).await?
            }
        };
        let mime = crate::image_prep::sniff(&bytes)
            .ok_or("the backend returned something that is not a PNG, JPEG, WebP or GIF image")?;
        Ok((bytes, mime))
    }
}

/// An image given to the backend: the one to edit, or a reference.
#[derive(Debug, Clone)]
pub struct InputImage {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    /// The file name it is sent under.
    pub name: String,
}

/// At most this many input images (the image to edit and references).
pub const MAX_INPUT_IMAGES: usize = 4;

impl ImageConfig {
    /// Make an image from `images` (the first is the one to edit, the rest
    /// are references) and the prompt: OpenAI-style `images/edits`
    /// (multipart), or a fal.ai image-to-image model (`image_url`,
    /// `image_urls` as data URLs). Returns its bytes and MIME type.
    pub async fn edit(
        &self,
        prompt: &str,
        size: Option<(u32, u32)>,
        images: &[InputImage],
    ) -> Result<(Vec<u8>, &'static str), String> {
        let client = client()?;
        let bytes = match &self.backend {
            ImageBackend::OpenAi { base, key, .. } => {
                let mut form = reqwest::multipart::Form::new()
                    .text("model", self.model.clone())
                    .text("prompt", prompt.to_string())
                    .text("n", "1");
                if let Some((w, h)) = size {
                    form = form.text("size", format!("{w}x{h}"));
                }
                if self.model.starts_with("dall-e") {
                    form = form.text("response_format", "b64_json");
                }
                // gpt-image models take several images; DALL·E 2 takes one.
                let field = if images.len() > 1 { "image[]" } else { "image" };
                for image in images {
                    let part = reqwest::multipart::Part::bytes(image.bytes.clone())
                        .file_name(image.name.clone())
                        .mime_str(image.mime)
                        .map_err(|e| e.to_string())?;
                    form = form.part(field, part);
                }
                let mut post = client.post(format!("{base}/images/edits"));
                if !key.expose().is_empty() {
                    post = post.bearer_auth(key.expose());
                }
                let reply = read_json(
                    "the image edits endpoint",
                    post.multipart(form).send().await,
                )
                .await?;
                let first = reply["data"].get(0).cloned().unwrap_or(Value::Null);
                if let Some(b64) = first["b64_json"].as_str() {
                    decode_base64(b64)?
                } else if let Some(url) = first["url"].as_str() {
                    fetch(&client, url).await?
                } else {
                    return Err("the image edits endpoint returned no image".into());
                }
            }
            ImageBackend::Fal { base, key } => {
                if self.model.trim_matches('/') == FAL_MODEL {
                    return Err(format!(
                        "the fal.ai model {FAL_MODEL} makes images from text only; set \
                         image_model to an image-to-image model (for example \
                         fal-ai/flux-pro/kontext) to edit images"
                    ));
                }
                let data_url = |i: &InputImage| {
                    format!(
                        "data:{};base64,{}",
                        i.mime,
                        base64::engine::general_purpose::STANDARD.encode(&i.bytes)
                    )
                };
                let mut body = json!({
                    "prompt": prompt,
                    "num_images": 1,
                    "image_url": data_url(&images[0]),
                });
                if images.len() > 1 {
                    body["image_urls"] = json!(images.iter().map(data_url).collect::<Vec<_>>());
                }
                if let Some((w, h)) = size {
                    body["image_size"] = json!({"width": w, "height": h});
                }
                let post = client
                    .post(format!("{base}/{}", self.model.trim_matches('/')))
                    .header("Authorization", format!("Key {}", key.expose()))
                    .json(&body);
                let reply = read_json("fal.ai", post.send().await).await?;
                let url = reply["images"]
                    .get(0)
                    .and_then(|i| i["url"].as_str())
                    .ok_or("fal.ai returned no image")?;
                fetch(&client, url).await?
            }
        };
        let mime = crate::image_prep::sniff(&bytes)
            .ok_or("the backend returned something that is not a PNG, JPEG, WebP or GIF image")?;
        Ok((bytes, mime))
    }
}

/// Read an image the call names (within read reach; never a credential
/// file), checked to be a PNG, JPEG, WebP or GIF of at most the size limit.
async fn load_input(ctx: &ToolContext, requested: &str) -> Result<InputImage, String> {
    let path = crate::resolve_for_read(ctx, requested).map_err(|e| e.to_string())?;
    crate::check_readable(ctx, &path).map_err(|e| e.to_string())?;
    let target = path.clone();
    let bytes = crate::files::Fs::of(ctx)
        .blocking(move |fs| fs.read(&target, MAX_IMAGE as u64))
        .await
        .map_err(|e| format!("{requested}: {e}"))?;
    let mime = crate::image_prep::sniff(&bytes)
        .ok_or_else(|| format!("{requested} is not a PNG, JPEG, WebP or GIF image"))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("image.{}", extension(mime)));
    Ok(InputImage { bytes, mime, name })
}

fn client() -> Result<reqwest::Client, String> {
    oscar_net::builder()
        .timeout(TIMEOUT)
        .user_agent(concat!("Oscar-Agent/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

fn http_error(service: &str, status: reqwest::StatusCode, body: &str) -> String {
    let body: String = oscar_core::redact(body).chars().take(300).collect();
    format!("{service} returned HTTP {}: {body}", status.as_u16())
}

async fn read_json(
    service: &str,
    sent: Result<reqwest::Response, reqwest::Error>,
) -> Result<Value, String> {
    let response = sent.map_err(|e| format!("{service}: {e}"))?;
    let status = response.status();
    let bytes = read_capped(service, response).await?;
    if !status.is_success() {
        return Err(http_error(
            service,
            status,
            &String::from_utf8_lossy(&bytes),
        ));
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("{service} sent invalid JSON: {e}"))
}

/// The body, refusing more than [`MAX_IMAGE`] bytes (base64 adds a third).
async fn read_capped(service: &str, mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    let cap = MAX_IMAGE + MAX_IMAGE / 2;
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("{service}: {e}"))?
    {
        if out.len() + chunk.len() > cap {
            return Err(format!("{service} sent more than {cap} bytes"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn decode_base64(b64: &str) -> Result<Vec<u8>, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("the image is not valid base64: {e}"))?;
    if bytes.len() > MAX_IMAGE {
        return Err(format!("the image is larger than {MAX_IMAGE} bytes"));
    }
    Ok(bytes)
}

/// Download an image the backend linked to (`data:` URLs are decoded).
async fn fetch(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    if let Some(rest) = url.strip_prefix("data:") {
        let (_, data) = rest.split_once(";base64,").ok_or("unsupported data: URL")?;
        return decode_base64(data);
    }
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("the backend linked to the image with an unsupported URL".into());
    }
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("downloading the image: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!(
            "downloading the image returned HTTP {}",
            status.as_u16()
        ));
    }
    let bytes = read_capped("the image download", response).await?;
    if bytes.len() > MAX_IMAGE {
        return Err(format!("the image is larger than {MAX_IMAGE} bytes"));
    }
    Ok(bytes)
}

/// `WIDTHxHEIGHT` (each 256 to 4096), or `auto` / nothing for the backend's
/// default.
pub fn parse_size(raw: Option<&str>) -> Result<Option<(u32, u32)>, String> {
    let raw = match raw.map(str::trim) {
        None | Some("") | Some("auto") => return Ok(None),
        Some(raw) => raw.to_ascii_lowercase(),
    };
    let bad = || format!("size must look like 1024x1024 (or auto), got `{raw}`");
    let (w, h) = raw.split_once('x').ok_or_else(bad)?;
    let (w, h): (u32, u32) = (
        w.trim().parse().map_err(|_| bad())?,
        h.trim().parse().map_err(|_| bad())?,
    );
    if !(256..=4096).contains(&w) || !(256..=4096).contains(&h) {
        return Err(format!(
            "size {w}x{h} is out of range: each side 256 to 4096"
        ));
    }
    Ok(Some((w, h)))
}

/// A file-name piece from the prompt: lowercase ASCII words, at most 40
/// characters.
fn slug(prompt: &str) -> String {
    let mut out = String::new();
    for word in prompt
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if out.len() + word.len() + 1 > 40 {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(&word.to_ascii_lowercase());
    }
    if out.is_empty() {
        out.push_str("image");
    }
    out
}

fn extension(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "img",
    }
}

/// The `image_generate` tool.
pub struct ImageGenerate {
    config: ImageConfig,
    /// Where images go when the workspace cannot take them
    /// (`$OSCAR_HOME/media`): delivered to the user, out of the model's reach.
    fallback: Option<PathBuf>,
}

impl ImageGenerate {
    pub fn new(config: ImageConfig) -> Self {
        Self {
            config,
            fallback: None,
        }
    }

    pub fn with_fallback(mut self, dir: PathBuf) -> Self {
        self.fallback = Some(dir);
        self
    }

    /// Check the way to `requested` one folder at a time, through the file
    /// tools' path rules (reach, protected paths, no `.git`), making the
    /// missing folders when `create` is set. Returns the file's real path,
    /// or `None` when a missing folder stopped a check-only walk (every
    /// level up to it passed).
    fn prepare_target(
        ctx: &ToolContext,
        requested: &str,
        create: bool,
    ) -> Result<Option<PathBuf>, String> {
        use std::path::Component;
        let path = std::path::Path::new(requested);
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err("use a path without `..`".into());
        }
        if crate::has_git_component(path) {
            return Err("refusing to write inside .git".into());
        }
        let parts: Vec<Component> = path.components().collect();
        let mut prefix = PathBuf::new();
        for (i, part) in parts.iter().enumerate() {
            prefix.push(part);
            if matches!(
                part,
                Component::RootDir | Component::CurDir | Component::Prefix(_)
            ) {
                continue;
            }
            let resolved =
                crate::resolve_for(ctx, &prefix.to_string_lossy()).map_err(|e| e.to_string())?;
            if crate::has_git_component(&resolved) {
                return Err("refusing to write inside .git".into());
            }
            // Never into a credential location (`~/.ssh` …).
            crate::check_writable(ctx, &resolved).map_err(|e| e.to_string())?;
            if i + 1 == parts.len() {
                return Ok(Some(resolved));
            }
            if !resolved.exists() {
                if !create {
                    return Ok(None);
                }
                std::fs::create_dir(&resolved)
                    .map_err(|e| format!("create {}: {e}", resolved.display()))?;
            } else if !resolved.is_dir() {
                return Err(format!("{} is not a folder", resolved.display()));
            }
        }
        Err("the path is empty".into())
    }

    /// The size and the path to save at, after the checks made before an
    /// image is paid for: a prompt that is there and not too long, a size
    /// that can be read, a path that may be written.
    fn checked(args: &Value, ctx: &ToolContext) -> Result<Checked, String> {
        let prompt = args
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if prompt.is_empty() {
            return Err("the prompt is empty".into());
        }
        if prompt.chars().count() > MAX_PROMPT {
            return Err(format!(
                "the prompt is longer than {MAX_PROMPT} characters; shorten it"
            ));
        }
        let size = parse_size(args.get("size").and_then(Value::as_str))?;
        let chosen = args
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string);
        // Refuse a bad path before paying for an image.
        if let Some(path) = &chosen
            && let Err(why) = Self::prepare_target(ctx, path, false)
        {
            return Err(format!("cannot save there: {why}"));
        }
        Ok((size, chosen))
    }

    /// Write into the workspace at `requested`.
    fn save_in_workspace(
        ctx: &ToolContext,
        requested: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, String> {
        let resolved = Self::prepare_target(ctx, requested, true)?.ok_or("the path is empty")?;
        if resolved.is_dir() {
            return Err(format!("{} is a folder", resolved.display()));
        }
        std::fs::write(&resolved, bytes)
            .map_err(|e| format!("write {}: {e}", resolved.display()))?;
        Ok(resolved)
    }
}

/// What [`ImageGenerate::checked`] lets through: the size asked for and
/// the path to save at.
type Checked = (Option<(u32, u32)>, Option<String>);

#[async_trait]
impl Tool for ImageGenerate {
    fn spec(&self) -> ToolSpec {
        spec(
            "image_generate",
            &format!(
                "Generate an image from a text prompt with {} (asks for approval: each image \
                 costs money), or edit one: `image` is a file to change as the prompt says, \
                 `reference_images` are files whose style or content to follow (where the \
                 backend supports it). Saves it in the workspace (images/ by default) and \
                 returns the path; chats show the image and chat gateways send it to the user.",
                self.config.label()
            ),
            schema(
                json!({
                    "prompt": {"type": "string", "description": "what the image shows: subject, style, composition, colours, any text in it; when editing, what to change"},
                    "size": {"type": "string", "description": "WIDTHxHEIGHT, e.g. 1024x1024, 1536x1024 (landscape), 1024x1536 (portrait); default: the backend's"},
                    "path": {"type": "string", "description": "where to save it in the workspace (default images/<time>-<prompt>.<ext>)"},
                    "image": {"type": "string", "description": "an image file to edit (PNG, JPEG, WebP or GIF)"},
                    "reference_images": {"type": "array", "items": {"type": "string"}, "description": "image files to use as references (at most 3 with `image`, 4 without)"}
                }),
                &["prompt"],
            ),
            true,
        )
    }

    /// What `run` refuses before it asks for an image, on the same
    /// arguments (see [`Tool::refuses`]).
    fn refuses(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        Self::checked(args, ctx).err()
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let prompt = string_arg("image_generate", &args, "prompt")?;
        let prompt = prompt.trim();
        let (size, chosen) = match Self::checked(&args, ctx) {
            Ok(checked) => checked,
            Err(why) => return Ok(ToolOutput::error(why)),
        };
        // The image to edit, then the references.
        let mut wanted: Vec<String> = Vec::new();
        if let Some(image) = args
            .get("image")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            wanted.push(image.to_string());
        }
        if let Some(list) = args.get("reference_images").and_then(Value::as_array) {
            wanted.extend(
                list.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(str::to_string),
            );
        }
        if wanted.len() > MAX_INPUT_IMAGES {
            return Ok(ToolOutput::error(format!(
                "at most {MAX_INPUT_IMAGES} input images (the image to edit and references)"
            )));
        }
        let mut inputs = Vec::new();
        for path in &wanted {
            match load_input(ctx, path).await {
                Ok(image) => inputs.push(image),
                Err(why) => return Ok(ToolOutput::error(why)),
            }
        }
        let made = if inputs.is_empty() {
            self.config.generate(prompt, size).await
        } else {
            self.config.edit(prompt, size, &inputs).await
        };
        let (bytes, mime) = match made {
            Ok(image) => image,
            Err(why) => {
                return Ok(ToolOutput::error(format!("image generation failed: {why}")));
            }
        };
        let name = format!(
            "{}-{}.{}",
            chrono::Local::now().format("%Y%m%d-%H%M%S"),
            slug(prompt),
            extension(mime)
        );
        let (saved, note) = match &chosen {
            Some(path) => match Self::save_in_workspace(ctx, path, &bytes) {
                Ok(saved) => (saved, String::new()),
                Err(why) => {
                    return Ok(ToolOutput::error(format!(
                        "the image was made but not saved: {why}"
                    )));
                }
            },
            None => match Self::save_in_workspace(ctx, &format!("images/{name}"), &bytes) {
                Ok(saved) => (saved, String::new()),
                Err(why) => match &self.fallback {
                    Some(dir) => {
                        let path = dir.join(&name);
                        std::fs::create_dir_all(dir)
                            .and_then(|_| std::fs::write(&path, &bytes))
                            .map_err(|e| {
                                ToolError::Failed(format!(
                                    "the image was made but not saved ({why}; {}: {e})",
                                    dir.display()
                                ))
                            })?;
                        (
                            path,
                            format!(
                                " The workspace could not take it ({why}), so it is in Oscar's \
                                 media folder: the user gets it, your file tools cannot open it."
                            ),
                        )
                    }
                    None => {
                        return Ok(ToolOutput::error(format!(
                            "the image was made but not saved: {why}"
                        )));
                    }
                },
            },
        };
        Ok(ToolOutput::ok(format!(
            "Saved the image to {} ({mime}, {} bytes, made by {}).{note}",
            saved.display(),
            bytes.len(),
            self.config.label()
        ))
        .with_attachment(Attachment {
            path: saved,
            mime: mime.to_string(),
        }))
    }
}
