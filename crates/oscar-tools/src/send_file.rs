//! `send_file`: give the user a file in the chat — a chart the agent drew, a
//! report it wrote, a picture it made. Registered only where there is a chat
//! to send into (the gateways); the file goes out with the reply, a picture
//! as a picture, audio as audio, anything else as an attachment.
//!
//! The bytes leave the machine without the redaction text gets, so the tool
//! is stricter than `read_file`: only files inside the workspace, nothing
//! named like a key or credentials file, and no text file that carries what
//! looks like a key or token.

use oscar_core::mime::{Family, describe};
use oscar_core::{Attachment, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde_json::json;

/// The largest file sent (the platforms take less for some kinds; the
/// gateway then says it could not be sent).
pub const MAX_SEND_BYTES: u64 = 50 * 1024 * 1024;

pub struct SendFile;

/// Names that hold keys, passwords or tokens, whatever is inside.
fn secret_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let ext = std::path::Path::new(&lower)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    lower == ".env"
        || lower.starts_with(".env.")
        || lower.ends_with(".env")
        || lower.starts_with("credentials")
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_dsa")
        || lower.starts_with("id_ecdsa")
        || lower.starts_with("id_ed25519")
        || matches!(lower.as_str(), ".netrc" | ".pgpass" | ".npmrc" | ".pypirc")
        || matches!(
            ext,
            "pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "kdbx" | "gpg" | "asc"
        )
}

#[async_trait::async_trait]
impl Tool for SendFile {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "send_file".into(),
            description: "Send a file from the workspace to the user in this chat, with your \
                          reply: an image is shown as a picture, audio as an audio message, \
                          anything else as an attachment. Up to 50 MB. Write the file first \
                          (e.g. a chart or a report), then send it. Files that hold keys or \
                          tokens are refused."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "workspace-relative path of the file to send"
                    }
                },
                "required": ["path"]
            }),
            needs_approval: false,
        }
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let requested = crate::string_arg("send_file", &args, "path")?;
        // The workspace, whatever the reach: copy a file in to send it.
        let path = crate::resolve_in_workspace(&ctx.workspace, &requested)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if secret_name(&name) {
            return Ok(ToolOutput::error(format!(
                "{name} looks like a key or credentials file; it is not sent"
            )));
        }
        // What the read guard keeps from the file tools never leaves either,
        // even inside the workspace: Oscar's own data (host mode), credential
        // folders (`~/.ssh` …), `.env` files, `protected_paths`.
        if let oscar_core::Reach::Host { protected, .. } = &ctx.reach {
            let real = path.canonicalize().unwrap_or_else(|_| path.clone());
            let inside = |dir: &std::path::PathBuf| {
                path.starts_with(dir) || dir.canonicalize().is_ok_and(|dir| real.starts_with(dir))
            };
            if protected.iter().any(inside) {
                return Ok(ToolOutput::error(format!(
                    "{requested} is in Oscar's own data folder; it is not sent"
                )));
            }
        }
        if let Some(why) = ctx.paths.read_block(&path) {
            return Ok(ToolOutput::error(format!("{why}; it is not sent")));
        }
        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|e| ToolError::Failed(format!("{requested}: {e}")))?;
        if !meta.is_file() {
            return Ok(ToolOutput::error(format!("{requested} is not a file")));
        }
        if meta.len() > MAX_SEND_BYTES {
            return Ok(ToolOutput::error(format!(
                "{requested} is {} MB; at most {} MB can be sent",
                meta.len() / (1024 * 1024),
                MAX_SEND_BYTES / (1024 * 1024)
            )));
        }
        if meta.len() == 0 {
            return Ok(ToolOutput::error(format!("{requested} is empty")));
        }
        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|e| ToolError::Failed(format!("{requested}: {e}")))?;
        // Whatever the file looks like: a key in it is a key, also behind
        // escape codes, in UTF-16, or after a picture's signature. Searched
        // on the blocking pool (the file may be tens of megabytes).
        let (bytes, secret) = tokio::task::spawn_blocking(move || {
            let secret = oscar_core::bytes_hold_secret(&bytes);
            (bytes, secret)
        })
        .await
        .map_err(|e| ToolError::Failed(format!("{requested}: {e}")))?;
        // A document's text is compressed in it: read as `read_file` reads it.
        if secret || crate::arg_files::document_holds_secret(&name, &bytes).await {
            return Ok(ToolOutput::error(format!(
                "{requested} contains what looks like a key or token; it is not sent"
            )));
        }
        let (mime, family) = describe(&bytes);
        let shown = match family {
            Family::Image => "picture",
            Family::Audio => "audio",
            _ => "file",
        };
        Ok(ToolOutput::ok(format!(
            "{name} ({mime}, {} KB) will be sent as a {shown} with your reply.",
            bytes.len().div_ceil(1024)
        ))
        .with_attachment(Attachment {
            path,
            mime: mime.to_string(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(tag: &str) -> oscar_testkit::TempDir {
        oscar_testkit::TempDir::new(&format!("send-file-{tag}"))
    }

    async fn send(ws: &std::path::Path, path: &str) -> ToolOutput {
        SendFile
            .run(json!({"path": path}), &ToolContext::new(ws))
            .await
            .unwrap_or_else(|e| ToolOutput::error(e.to_string()))
    }

    #[tokio::test]
    async fn workspace_files_become_attachments_typed_by_their_bytes() {
        let ws = workspace("ok");
        std::fs::write(ws.join("chart.dat"), b"\x89PNG\r\n\x1a\nrest").unwrap();
        let out = send(&ws, "chart.dat").await;
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.attachments.len(), 1);
        assert_eq!(out.attachments[0].mime, "image/png");
        assert!(out.content.contains("picture"), "{}", out.content);

        std::fs::write(ws.join("notes.md"), "# Plan\n\nShip on Friday.\n").unwrap();
        let out = send(&ws, "notes.md").await;
        assert_eq!(out.attachments[0].mime, "text/plain");
    }

    #[tokio::test]
    async fn the_read_guard_and_oscars_home_hold_inside_the_workspace() {
        let ws = workspace("guarded");
        // A home folder that is the workspace: its credential folders and
        // Oscar's own data stay in, ordinary files go.
        std::fs::create_dir_all(ws.join(".ssh")).unwrap();
        std::fs::write(ws.join(".ssh/authorized_keys"), "ssh-ed25519 AAAA me\n").unwrap();
        std::fs::create_dir_all(ws.join(".oscar")).unwrap();
        std::fs::write(ws.join(".oscar/state.txt"), "notes\n").unwrap();
        std::fs::write(ws.join(".envrc"), "export A=1\n").unwrap();
        std::fs::write(ws.join("report.md"), "# Report\n").unwrap();
        let ctx = ToolContext::new(&ws)
            .with_reach(oscar_core::Reach::Host {
                protected: vec![ws.join(".oscar")],
                readable: Vec::new(),
            })
            .with_paths(oscar_approval::PathGuard::for_home(&ws));
        for path in [".ssh/authorized_keys", ".oscar/state.txt", ".envrc"] {
            let out = SendFile
                .run(json!({ "path": path }), &ctx)
                .await
                .unwrap_or_else(|e| ToolOutput::error(e.to_string()));
            assert!(out.is_error, "{path} was accepted: {}", out.content);
            assert!(out.attachments.is_empty());
        }
        let out = SendFile
            .run(json!({ "path": "report.md" }), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
    }

    #[tokio::test]
    async fn secrets_and_paths_outside_the_workspace_are_refused() {
        let ws = workspace("refused");
        std::fs::write(ws.join(".env"), "A=1\n").unwrap();
        std::fs::write(ws.join("server.pem"), "x").unwrap();
        std::fs::write(
            ws.join("config.txt"),
            "token = sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789abcdefghij\n",
        )
        .unwrap();
        std::fs::write(ws.join("empty.txt"), "").unwrap();
        for path in [
            ".env",
            "server.pem",
            "config.txt",
            "empty.txt",
            "../outside.txt",
            "/etc/hostname",
        ] {
            let out = send(&ws, path).await;
            assert!(out.is_error, "{path} was accepted: {}", out.content);
            assert!(out.attachments.is_empty());
        }
    }

    const KEY: &str = "sk-abcdefghijklmnopqrstuvwxyz012345";

    fn utf16(text: &str, big_endian: bool) -> Vec<u8> {
        let mut out = if big_endian {
            vec![0xFE, 0xFF]
        } else {
            vec![0xFF, 0xFE]
        };
        for unit in text.encode_utf16() {
            out.extend(if big_endian {
                unit.to_be_bytes()
            } else {
                unit.to_le_bytes()
            });
        }
        out
    }

    /// A zip with one deflated part, as office files are.
    fn docx(text: &str) -> Vec<u8> {
        use std::io::Write;
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("word/document.xml", options).unwrap();
        let filler = "<w:p><w:r><w:t>An ordinary paragraph of the report.</w:t></w:r></w:p>";
        write!(
            writer,
            "<?xml version=\"1.0\"?><w:document xmlns:w=\"x\"><w:body>{}<w:p><w:r><w:t>{text}\
             </w:t></w:r></w:p></w:body></w:document>",
            filler.repeat(200)
        )
        .unwrap();
        writer.finish().unwrap().into_inner()
    }

    /// A real picture: every pixel different, so the file is as long and
    /// as full of every byte as a photo's.
    fn picture(format: image::ImageFormat) -> Vec<u8> {
        let mut state: u32 = 0x9E37_79B9;
        let image = image::RgbImage::from_fn(640, 480, |x, y| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (state >> 24) as u8;
            image::Rgb([noise, (x / 3) as u8 ^ noise, (y / 2) as u8])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        image.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    #[tokio::test]
    async fn a_key_is_found_in_a_file_that_is_not_clean_text() {
        let ws = workspace("dressed");
        let with =
            |before: &[u8], after: &[u8]| [before, b"token=", KEY.as_bytes(), after].concat();
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("colours.log", with(b"\x1b[32mok\x1b[0m ", b"\x1b[0m\n")),
            ("latin1.txt", with(b"caf\xe9 ", b"\n")),
            ("formfeed.txt", with(b"page\x0c", b"\n")),
            ("nul.bin", with(b"text\0", b"\0more")),
            ("fake.pdf", with(b"%PDF-1.7\n", b"\n%%EOF\n")),
            ("fake.gif", with(b"GIF89a\x01\x00\x01\x00", b"\x00;")),
            ("utf16le.txt", utf16(&format!("token={KEY}\n"), false)),
            ("utf16be.txt", utf16(&format!("token={KEY}\n"), true)),
            ("report.docx", docx(&format!("the token is {KEY}"))),
        ];
        // In the document the key is compressed: its bytes do not show it,
        // its text does.
        assert!(!oscar_core::bytes_hold_secret(&cases[8].1));
        for (name, bytes) in &cases {
            assert!(!bytes.is_empty());
            std::fs::write(ws.join(name), bytes).unwrap();
            let out = send(&ws, name).await;
            assert!(out.is_error, "{name} was accepted: {}", out.content);
            assert!(
                out.content.contains("looks like a key or token"),
                "{name}: {}",
                out.content
            );
            assert!(!out.content.contains(KEY), "{}", out.content);
            assert!(out.attachments.is_empty());
        }
        // A registered secret, behind a picture's signature.
        oscar_core::register_secret("send-file-registered-4be2");
        std::fs::write(
            ws.join("shot.png"),
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR send-file-registered-4be2 \xff".as_slice(),
        )
        .unwrap();
        assert!(send(&ws, "shot.png").await.is_error);
    }

    #[tokio::test]
    async fn real_pictures_and_documents_without_keys_still_go() {
        let ws = workspace("real");
        let files: Vec<(&str, Vec<u8>, &str)> = vec![
            ("photo.png", picture(image::ImageFormat::Png), "image/png"),
            ("photo.jpg", picture(image::ImageFormat::Jpeg), "image/jpeg"),
            (
                "photo.webp",
                picture(image::ImageFormat::WebP),
                "image/webp",
            ),
            ("anim.gif", picture(image::ImageFormat::Gif), "image/gif"),
            (
                "report.docx",
                docx("Nothing but the quarterly numbers."),
                "application/zip",
            ),
            (
                "notes.txt",
                utf16("an ordinary note about risk-taking\n", false),
                "",
            ),
        ];
        for (name, bytes, mime) in &files {
            assert!(bytes.len() > 60, "{name}");
            std::fs::write(ws.join(name), bytes).unwrap();
            let out = send(&ws, name).await;
            assert!(!out.is_error, "{name}: {}", out.content);
            assert_eq!(out.attachments.len(), 1, "{name}");
            if !mime.is_empty() {
                assert_eq!(out.attachments[0].mime, *mime, "{name}");
            }
        }
        // The pictures are of a real size.
        assert!(files[0].1.len() > 500_000, "{}", files[0].1.len());
        assert!(files[1].1.len() > 100_000, "{}", files[1].1.len());
    }
}
