//! Files for tool arguments, read the way `read_file` reads.
//!
//! An MCP tool argument may name a local file (`oscar-file+base64:<path>`,
//! see `oscar_mcp::file_args`) and Oscar sends its content. The file is
//! found and judged by the file tools' own functions, in their order:
//! [`crate::resolve_for_read`] (the workspace only in the workspace and
//! Docker sandboxes, the other machine over SSH, anywhere but Oscar's own
//! data in host mode; links followed first, so the real path is what is
//! judged), then [`crate::check_readable`] (credential files, secret
//! stores, `.env` files, `protected_paths`), then the read through
//! [`Fs`]. What `read_file` refuses is refused here with the same words.
//!
//! Three things are stricter than `read_file`, because the content goes
//! to a server and not into a reply: only a regular file is read (not a
//! folder, a device or a pipe), at most the size the caller allows, and
//! not a file that holds what looks like a key or token. `read_file`
//! shows the model such text masked (or not at all, when the file is not
//! clean text); here nothing would mask it, so the file is not sent (the
//! rule `send_file` has). Every file is searched, whatever it looks
//! like: see [`oscar_core::bytes_hold_secret`].

#![forbid(unsafe_code)]

use crate::files::{Fs, Kind};
use oscar_core::{Reach, ToolContext};
use oscar_mcp::file_args::ArgFile;
use std::path::Path;

/// The file tools' reading, for the arguments of MCP tool calls.
pub struct ArgFiles;

#[async_trait::async_trait]
impl oscar_mcp::FileReader for ArgFiles {
    async fn read(&self, ctx: &ToolContext, path: &str, max: u64) -> Result<ArgFile, String> {
        read(ctx, path, max).await
    }

    fn refuses(&self, ctx: &ToolContext, path: &str) -> Option<String> {
        // Over SSH the check asks the other machine: left to `read`.
        if matches!(ctx.reach, Reach::Remote(_)) {
            return None;
        }
        readable(ctx, path).err()
    }
}

/// `~` and `~/…` as the home folder of the user running Oscar, as in an
/// `@` reference. Not over SSH: the home there is another one.
fn expand_home(ctx: &ToolContext, requested: &str) -> String {
    let rest = match requested {
        "~" => "",
        other => match other.strip_prefix("~/") {
            Some(rest) => rest,
            None => return requested.to_string(),
        },
    };
    if matches!(ctx.reach, Reach::Remote(_)) {
        return requested.to_string();
    }
    let home = ctx.paths.homes.first().cloned().or_else(|| {
        std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .filter(|h| h.is_absolute())
    });
    match home {
        Some(home) => home.join(rest).display().to_string(),
        None => requested.to_string(),
    }
}

/// Where `requested` is, if `read_file` may read it under `ctx`: given,
/// within reach, not a credential or Oscar's own data. Nothing is read.
fn readable(ctx: &ToolContext, requested: &str) -> Result<std::path::PathBuf, String> {
    if requested.trim().is_empty() {
        return Err("no path given".into());
    }
    let expanded = expand_home(ctx, requested);
    let resolved = crate::resolve_for_read(ctx, &expanded).map_err(|e| e.to_string())?;
    crate::check_readable(ctx, &resolved).map_err(|e| e.to_string())?;
    Ok(resolved)
}

/// The whole file at `requested` as `read_file` may read it under `ctx`,
/// refused when it is larger than `max` bytes or holds a key or token. The
/// error says why, for the model; it never holds the content. The file is
/// read and searched on the blocking pool: megabytes of either do not hold
/// up a thread other conversations are served from.
pub async fn read(ctx: &ToolContext, requested: &str, max: u64) -> Result<ArgFile, String> {
    let resolved = readable(ctx, requested)?;
    let remote_home = matches!(ctx.reach, Reach::Remote(_)) && requested.starts_with('~');
    let (fs, target) = (Fs::of(ctx), resolved.clone());
    let read = tokio::task::spawn_blocking(move || {
        let bytes = read_regular(&fs, &target, max)?;
        let secret = oscar_core::bytes_hold_secret(&bytes);
        Ok::<_, String>((bytes, secret))
    })
    .await
    .unwrap_or_else(|e| Err(format!("read {}: {e}", resolved.display())));
    let (bytes, secret) = read.map_err(|why| {
        if remote_home {
            format!("{why} (`~` is not expanded on the remote machine: write the whole path)")
        } else {
            why
        }
    })?;
    if secret || document_holds_secret(&resolved.display().to_string(), &bytes).await {
        return Err(format!(
            "{} contains what looks like a key or token; it is not sent",
            resolved.display()
        ));
    }
    Ok(ArgFile {
        path: resolved,
        bytes,
    })
}

/// Whether a document `read_file` would read as its text (PDF, Word,
/// PowerPoint, Excel, OpenDocument) holds a key or token in that text:
/// there it is compressed, so the bytes do not show it. A document whose
/// text cannot be read holds nothing `read_file` would have shown.
pub(crate) async fn document_holds_secret(name: &str, bytes: &[u8]) -> bool {
    let Some(kind) = crate::documents::DocKind::detect("", name, bytes) else {
        return false;
    };
    let extracted = crate::documents::default_extractor()
        .extract(kind, bytes.to_vec())
        .await;
    match extracted {
        Ok(text) => tokio::task::spawn_blocking(move || oscar_core::holds_secret(&text))
            .await
            .unwrap_or(true),
        Err(_) => false,
    }
}

fn too_large(path: &Path, len: u64, max: u64) -> String {
    format!(
        "{} is {len} bytes; a file for a tool argument may be up to {} MiB",
        path.display(),
        max / 1024 / 1024
    )
}

/// A regular file's bytes, at most `max` of them.
fn read_regular(fs: &Fs, path: &Path, max: u64) -> Result<Vec<u8>, String> {
    let shown = path.display();
    match fs.kind(path) {
        Err(e) => return Err(format!("{shown}: {e}")),
        Ok(None) => return Err(format!("{shown} does not exist")),
        Ok(Some(Kind::Dir)) => return Err(format!("{shown} is a folder, not a file")),
        Ok(Some(Kind::Other)) => return Err(format!("{shown} is not a regular file")),
        Ok(Some(Kind::File { len })) if len > max => return Err(too_large(path, len, max)),
        Ok(Some(Kind::File { .. })) => {}
    }
    match fs {
        Fs::Remote(_) => fs.read(path, max).map_err(|e| format!("read {shown}: {e}")),
        Fs::Local => {
            use std::io::Read;
            let file = std::fs::File::open(path).map_err(|e| format!("read {shown}: {e}"))?;
            // What was opened, not what the name pointed at a moment ago;
            // and no more than `max` even if the file grows meanwhile.
            let meta = file.metadata().map_err(|e| format!("read {shown}: {e}"))?;
            if !meta.is_file() {
                return Err(format!("{shown} is not a regular file"));
            }
            let mut bytes = Vec::with_capacity(meta.len().min(max) as usize);
            file.take(max.saturating_add(1))
                .read_to_end(&mut bytes)
                .map_err(|e| format!("read {shown}: {e}"))?;
            if bytes.len() as u64 > max {
                return Err(format!(
                    "{shown} grew past {} MiB while it was read",
                    max / 1024 / 1024
                ));
            }
            Ok(bytes)
        }
    }
}
