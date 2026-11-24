//! `image_generate`: which backend is used and why not, the requests each
//! backend gets, where the image is saved, and failures. A local fake
//! server only; no network.

use base64::Engine;
use oscar_core::{Secret, Tool, ToolContext};
use oscar_tools::ImageGenerate;
use oscar_tools::image_gen::{Endpoint, ImageBackend, ImageConfig, image_plan, parse_size};
use oscar_tools::voice::Plan;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// A PNG as far as anyone sniffing it can tell.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDRfake-image-bytes";

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    headers: HashMap<String, String>,
    body: Value,
    /// The body as text (multipart requests are not JSON).
    raw: String,
}

type Log = Arc<Mutex<Vec<Seen>>>;

fn server() -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log: Log = Arc::default();
    let seen = log.clone();
    let base = url.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 16384];
            let head_end = loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break None;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(p);
                }
            };
            let Some(head_end) = head_end else { continue };
            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            let mut headers = HashMap::new();
            for line in head.lines().skip(1) {
                if let Some((k, v)) = line.split_once(':') {
                    headers.insert(k.trim().to_lowercase(), v.trim().to_string());
                }
            }
            let len: usize = headers
                .get("content-length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            while buf.len() < head_end + 4 + len {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let path = head
                .lines()
                .next()
                .unwrap_or("")
                .split(' ')
                .nth(1)
                .unwrap_or("")
                .to_string();
            let body: Value = serde_json::from_slice(&buf[head_end + 4..]).unwrap_or(Value::Null);
            let raw = String::from_utf8_lossy(&buf[head_end + 4..]).to_string();
            seen.lock().unwrap().push(Seen {
                path: path.clone(),
                headers,
                body,
                raw,
            });
            let b64 = base64::engine::general_purpose::STANDARD.encode(PNG);
            let (status, kind, reply): (&str, &str, Vec<u8>) = match path.as_str() {
                "/v1/images/generations" | "/v1/images/edits" => (
                    "200 OK",
                    "application/json",
                    json!({"data": [{"b64_json": b64}]}).to_string().into_bytes(),
                ),
                "/fal-ai/flux-pro/kontext" => (
                    "200 OK",
                    "application/json",
                    json!({"images": [{"url": format!("{base}/files/out.png")}]})
                        .to_string()
                        .into_bytes(),
                ),
                "/linked/images/generations" => (
                    "200 OK",
                    "application/json",
                    json!({"data": [{"url": format!("{base}/files/out.png")}]})
                        .to_string()
                        .into_bytes(),
                ),
                "/text/images/generations" => (
                    "200 OK",
                    "application/json",
                    json!({"data": [{"b64_json": base64::engine::general_purpose::STANDARD.encode(b"not an image")}]})
                        .to_string()
                        .into_bytes(),
                ),
                "/broken/images/generations" => (
                    "400 Bad Request",
                    "application/json",
                    br#"{"error":{"message":"your prompt was refused"}}"#.to_vec(),
                ),
                "/fal-ai/flux/schnell" => (
                    "200 OK",
                    "application/json",
                    json!({"images": [{"url": format!("{base}/files/out.png"), "content_type": "image/png"}]})
                        .to_string()
                        .into_bytes(),
                ),
                "/files/out.png" => ("200 OK", "image/png", PNG.to_vec()),
                _ => ("404 Not Found", "text/plain", b"no".to_vec()),
            };
            let mut out = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                reply.len()
            )
            .into_bytes();
            out.extend_from_slice(&reply);
            let _ = stream.write_all(&out);
        }
    });
    (url, log)
}

fn workspace(tag: &str) -> oscar_testkit::TempDir {
    oscar_testkit::TempDir::canonical(&format!("imagegen-{tag}"))
}

fn openai(base: &str, model: &str) -> ImageConfig {
    ImageConfig {
        backend: ImageBackend::OpenAi {
            name: "openai".into(),
            base: base.into(),
            key: Secret::new("sk-image-test-key"),
        },
        model: model.into(),
    }
}

fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |name| map.get(name).cloned()
}

fn endpoint() -> Result<Endpoint, String> {
    Ok(Endpoint {
        name: "openrouter".into(),
        base: "https://openrouter.example/api/v1".into(),
        key: Secret::new("provider-key"),
    })
}

#[test]
fn the_backend_is_chosen_explicitly_and_explained_when_unusable() {
    let off = image_plan(&lookup(&[("OPENAI_API_KEY", "k")]), endpoint());
    assert!(
        matches!(off, Plan::Off { ref hint } if hint.contains("costs money")),
        "a key alone does not turn on a paid tool: {off:?}"
    );

    match image_plan(
        &lookup(&[("OSCAR_IMAGE_BACKEND", "openai"), ("OPENAI_API_KEY", "k")]),
        endpoint(),
    ) {
        Plan::Use(cfg) => {
            assert_eq!(cfg.model, "gpt-image-1");
            assert!(
                cfg.describe()
                    .contains("https://api.openai.com/v1/images/generations")
            );
        }
        other => panic!("{other:?}"),
    }
    // An OpenAI key that belongs to another endpoint is not sent to OpenAI.
    assert!(matches!(
        image_plan(
            &lookup(&[
                ("OSCAR_IMAGE_BACKEND", "openai"),
                ("OPENAI_API_KEY", "k"),
                ("OPENAI_BASE_URL", "http://localhost:1234/v1")
            ]),
            endpoint()
        ),
        Plan::Unavailable { .. }
    ));
    // Any server speaking the images API, with its own (optional) key.
    match image_plan(
        &lookup(&[
            ("OSCAR_IMAGE_BACKEND", "openai"),
            ("OSCAR_IMAGE_BASE_URL", "http://localhost:7860/v1/"),
            ("OSCAR_IMAGE_MODEL", "sdxl"),
        ]),
        endpoint(),
    ) {
        Plan::Use(cfg) => assert_eq!(
            cfg.describe(),
            "openai sdxl at http://localhost:7860/v1/images/generations"
        ),
        other => panic!("{other:?}"),
    }

    // The chat provider's endpoint needs an image model named.
    assert!(matches!(
        image_plan(&lookup(&[("OSCAR_IMAGE_BACKEND", "provider")]), endpoint()),
        Plan::Unavailable { ref hint, .. } if hint.contains("image_model")
    ));
    match image_plan(
        &lookup(&[
            ("OSCAR_IMAGE_BACKEND", "provider"),
            ("OSCAR_IMAGE_MODEL", "img-1"),
        ]),
        endpoint(),
    ) {
        Plan::Use(cfg) => assert_eq!(
            cfg.describe(),
            "openrouter img-1 at https://openrouter.example/api/v1/images/generations"
        ),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        image_plan(
            &lookup(&[("OSCAR_IMAGE_BACKEND", "provider"), ("OSCAR_IMAGE_MODEL", "x")]),
            Err("anthropic has no OpenAI-style images endpoint".into())
        ),
        Plan::Unavailable { ref reason, .. } if reason.contains("anthropic")
    ));

    assert!(matches!(
        image_plan(&lookup(&[("OSCAR_IMAGE_BACKEND", "fal")]), endpoint()),
        Plan::Unavailable { ref reason, .. } if reason.contains("FAL_KEY")
    ));
    match image_plan(
        &lookup(&[("OSCAR_IMAGE_BACKEND", "fal"), ("FAL_KEY", "f")]),
        endpoint(),
    ) {
        Plan::Use(cfg) => assert_eq!(cfg.model, "fal-ai/flux/schnell"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        image_plan(
            &lookup(&[("OSCAR_IMAGE_BACKEND", "midjourney")]),
            endpoint()
        ),
        Plan::Unavailable { .. }
    ));
}

#[test]
fn sizes_are_checked() {
    assert_eq!(parse_size(None), Ok(None));
    assert_eq!(parse_size(Some("auto")), Ok(None));
    assert_eq!(parse_size(Some("1536x1024")), Ok(Some((1536, 1024))));
    assert!(parse_size(Some("huge")).is_err());
    assert!(parse_size(Some("10x10")).is_err());
    assert!(parse_size(Some("9000x1024")).is_err());
}

#[tokio::test]
async fn openai_images_are_saved_in_the_workspace_and_attached() {
    let (url, log) = server();
    let ws = workspace("openai");
    let tool = ImageGenerate::new(openai(&format!("{url}/v1"), "gpt-image-1"));
    assert!(tool.spec().needs_approval, "it costs money: it asks");

    let out = tool
        .run(
            json!({"prompt": "A lighthouse at dusk, oil painting", "size": "1024x1536"}),
            &ToolContext::new(ws.to_path_buf()),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(out.attachments.len(), 1);
    let file = &out.attachments[0];
    assert_eq!(file.mime, "image/png");
    assert!(file.path.starts_with(ws.join("images")), "{:?}", file.path);
    assert!(
        file.path
            .to_string_lossy()
            .ends_with("-a-lighthouse-at-dusk-oil-painting.png")
    );
    assert_eq!(std::fs::read(&file.path).unwrap(), PNG);
    assert!(out.content.contains("Saved the image to"));

    let seen = log.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/v1/images/generations");
    assert_eq!(seen[0].body["model"], "gpt-image-1");
    assert_eq!(seen[0].body["size"], "1024x1536");
    assert_eq!(seen[0].body["n"], 1);
    assert!(seen[0].body.get("response_format").is_none());
    assert_eq!(seen[0].headers["authorization"], "Bearer sk-image-test-key");
    assert!(seen[0].headers["user-agent"].starts_with("Oscar-Agent/"));
}

#[tokio::test]
async fn linked_images_are_downloaded_and_a_chosen_path_is_used() {
    let (url, log) = server();
    let ws = workspace("linked");
    let tool = ImageGenerate::new(openai(&format!("{url}/linked"), "dall-e-3"));
    let out = tool
        .run(
            json!({"prompt": "logo", "path": "art/new/logo.png"}),
            &ToolContext::new(ws.to_path_buf()),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(out.attachments[0].path, ws.join("art/new/logo.png"));
    assert_eq!(std::fs::read(ws.join("art/new/logo.png")).unwrap(), PNG);
    let seen = log.lock().unwrap().clone();
    assert_eq!(seen[0].body["response_format"], "b64_json");
    assert_eq!(seen[1].path, "/files/out.png");
}

#[tokio::test]
async fn fal_gets_its_own_request_shape() {
    let (url, log) = server();
    let ws = workspace("fal");
    let tool = ImageGenerate::new(ImageConfig {
        backend: ImageBackend::Fal {
            base: url.clone(),
            key: Secret::new("fal-test-key"),
        },
        model: "fal-ai/flux/schnell".into(),
    });
    let out = tool
        .run(
            json!({"prompt": "a red fox", "size": "1024x1024"}),
            &ToolContext::new(ws.path()),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let seen = log.lock().unwrap().clone();
    assert_eq!(seen[0].path, "/fal-ai/flux/schnell");
    assert_eq!(seen[0].headers["authorization"], "Key fal-test-key");
    assert_eq!(seen[0].body["prompt"], "a red fox");
    assert_eq!(
        seen[0].body["image_size"],
        json!({"width": 1024, "height": 1024})
    );
    assert!(out.content.contains("fal.ai fal-ai/flux/schnell"));
}

#[tokio::test]
async fn failures_are_told_to_the_model_and_nothing_is_saved() {
    let (url, log) = server();
    let ws = workspace("fail");
    let ctx = ToolContext::new(ws.to_path_buf());

    let out = ImageGenerate::new(openai(&format!("{url}/broken"), "gpt-image-1"))
        .run(json!({"prompt": "x"}), &ctx)
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(
        out.content.contains("HTTP 400") && out.content.contains("refused"),
        "{}",
        out.content
    );

    let out = ImageGenerate::new(openai(&format!("{url}/text"), "gpt-image-1"))
        .run(json!({"prompt": "x"}), &ctx)
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(out.content.contains("not a PNG"), "{}", out.content);
    assert!(!ws.join("images").exists());

    // A path into .git, or out of the workspace, is refused before paying.
    let before = log.lock().unwrap().len();
    let tool = ImageGenerate::new(openai(&format!("{url}/v1"), "gpt-image-1"));
    let out = tool
        .run(
            json!({"prompt": "x", "path": ".git/hooks/pre-commit"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error, "{}", out.content);
    for path in ["/etc/oscar.png", "new/../../x.png"] {
        let out = tool
            .run(json!({"prompt": "x", "path": path}), &ctx)
            .await
            .unwrap();
        assert!(
            out.is_error && out.content.contains("cannot save there"),
            "{path}: {}",
            out.content
        );
    }
    let out = tool
        .run(json!({"prompt": "x", "size": "big"}), &ctx)
        .await
        .unwrap();
    assert!(out.is_error);
    assert_eq!(log.lock().unwrap().len(), before, "no request was sent");
}

#[tokio::test]
async fn an_image_the_workspace_cannot_take_goes_to_the_media_folder() {
    let (url, _) = server();
    let ws = workspace("fallback");
    // `images` is a file, so the default folder cannot be made.
    std::fs::write(ws.join("images"), "in the way").unwrap();
    // Outside the workspace, not made yet.
    let elsewhere = oscar_testkit::TempDir::new("imagegen-media");
    let media = elsewhere.join("media");
    let out = ImageGenerate::new(openai(&format!("{url}/v1"), "gpt-image-1"))
        .with_fallback(media.clone())
        .run(json!({"prompt": "x"}), &ToolContext::new(ws.path()))
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.attachments[0].path.starts_with(&media));
    assert!(out.content.contains("media folder"), "{}", out.content);
}

#[tokio::test]
async fn images_are_edited_with_references_where_the_backend_can() {
    let (url, log) = server();
    let ws = workspace("edit");
    std::fs::write(ws.join("photo.png"), PNG).unwrap();
    std::fs::write(ws.join("style.png"), PNG).unwrap();
    std::fs::write(ws.join("notes.txt"), "not an image").unwrap();
    let ctx = ToolContext::new(ws.to_path_buf());
    // OpenAI-style: multipart to images/edits, every image as image[].
    let tool = ImageGenerate::new(openai(&format!("{url}/v1"), "gpt-image-1"));
    let out = tool
        .run(
            json!({"prompt": "make the sky purple", "image": "photo.png", "reference_images": ["style.png"]}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let seen = log.lock().unwrap().clone();
    let edit = seen.iter().find(|s| s.path == "/v1/images/edits").unwrap();
    assert!(edit.headers["content-type"].starts_with("multipart/form-data"));
    assert_eq!(
        edit.raw.matches("name=\"image[]\"").count(),
        2,
        "{}",
        edit.raw
    );
    assert!(edit.raw.contains("make the sky purple"));
    assert!(edit.raw.contains("filename=\"photo.png\""));
    // Not an image, too many, or out of reach: refused before any request.
    let before = log.lock().unwrap().len();
    for args in [
        json!({"prompt": "x", "image": "notes.txt"}),
        json!({"prompt": "x", "image": "photo.png", "reference_images": ["style.png", "style.png", "style.png", "style.png"]}),
        json!({"prompt": "x", "image": "/etc/hostname"}),
        json!({"prompt": "x", "image": "missing.png"}),
    ] {
        let out = tool.run(args.clone(), &ctx).await.unwrap();
        assert!(out.is_error, "{args}: {}", out.content);
    }
    assert_eq!(log.lock().unwrap().len(), before);

    // fal.ai: an image-to-image model gets data URLs; the text-only
    // default says how to edit instead.
    let fal = |model: &str| {
        ImageGenerate::new(ImageConfig {
            backend: ImageBackend::Fal {
                base: url.clone(),
                key: Secret::new("fal-test-key"),
            },
            model: model.into(),
        })
    };
    let out = fal("fal-ai/flux-pro/kontext")
        .run(json!({"prompt": "purple sky", "image": "photo.png"}), &ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let seen = log.lock().unwrap().clone();
    let request = seen
        .iter()
        .find(|s| s.path == "/fal-ai/flux-pro/kontext")
        .unwrap();
    assert!(
        request.body["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    let out = fal("fal-ai/flux/schnell")
        .run(json!({"prompt": "purple sky", "image": "photo.png"}), &ctx)
        .await
        .unwrap();
    assert!(
        out.is_error && out.content.contains("text only"),
        "{}",
        out.content
    );
}
