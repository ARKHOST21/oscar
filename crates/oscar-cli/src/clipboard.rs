//! The clipboard's image, for Ctrl+V / Alt+V and `/paste` in the chats.
//!
//! Nothing is linked in for it: Oscar asks `wl-paste` (Wayland,
//! wl-clipboard) or `xclip` (X11) which types the clipboard offers, and
//! takes the first `image/*` one (PNG first). A copied image file (a file
//! manager puts its `file://` address on the clipboard) counts too, and so
//! does a copied path to an image file; `xsel` can only read text, so with
//! it only those work. What comes back is attached like `/image`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

/// How long a clipboard tool may take.
const TOOL_TIMEOUT: Duration = Duration::from_secs(5);

/// What the clipboard held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// Image bytes of this type.
    Image { bytes: Vec<u8>, mime: String },
    /// A copied image file.
    File(PathBuf),
}

/// Where to look for the clipboard tools, and which display servers run.
#[derive(Debug, Clone, Default)]
pub struct Clipboard {
    pub path: Option<OsString>,
    /// `WAYLAND_DISPLAY` is set.
    pub wayland: bool,
    /// `DISPLAY` is set.
    pub x11: bool,
    /// Over SSH (`SSH_CONNECTION` or `SSH_TTY`): the clipboard is on the
    /// other computer.
    pub ssh: bool,
}

impl Clipboard {
    pub fn from_env() -> Self {
        let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
        Self {
            path: std::env::var_os("PATH"),
            wayland: set("WAYLAND_DISPLAY"),
            x11: set("DISPLAY"),
            ssh: set("SSH_CONNECTION") || set("SSH_TTY"),
        }
    }

    fn tool(&self, name: &str) -> Option<PathBuf> {
        crate::ext_editor::on_path(name, self.path.as_deref())
    }

    /// The image on the clipboard, or why there is none.
    pub async fn image(&self) -> Result<Found, String> {
        let mut tried = Vec::new();
        if self.wayland
            && let Some(wl) = self.tool("wl-paste")
        {
            tried.push("wl-paste");
            let types = lines(&run(&wl, &["--list-types"]).await?);
            if let Some(found) = self
                .pick(&types, |mime| {
                    let wl = wl.clone();
                    let mime = mime.to_string();
                    async move { run(&wl, &["--no-newline", "--type", &mime]).await }
                })
                .await?
            {
                return Ok(found);
            }
        }
        if self.x11
            && let Some(xclip) = self.tool("xclip")
        {
            tried.push("xclip");
            let types =
                lines(&run(&xclip, &["-selection", "clipboard", "-t", "TARGETS", "-o"]).await?);
            if let Some(found) = self
                .pick(&types, |mime| {
                    let xclip = xclip.clone();
                    let mime = mime.to_string();
                    async move { run(&xclip, &["-selection", "clipboard", "-t", &mime, "-o"]).await }
                })
                .await?
            {
                return Ok(found);
            }
        }
        if self.x11
            && tried.is_empty()
            && let Some(xsel) = self.tool("xsel")
        {
            let text = String::from_utf8_lossy(&run(&xsel, &["--clipboard", "--output"]).await?)
                .into_owned();
            if let Some(path) = image_path(&text) {
                return Ok(Found::File(path));
            }
            return Err(
                "no image file on the clipboard (xsel reads text only: install xclip or \
                        wl-clipboard to paste images themselves)"
                    .into(),
            );
        }
        // A terminal passes text over SSH, never an image: say what works.
        if tried.is_empty() && self.ssh && !self.wayland && !self.x11 {
            return Err(
                "over SSH the clipboard is on your own computer, and a terminal passes no \
                 images: copy the picture here (scp shot.png <this server>:) and attach it \
                 with /image <path>, or paste the path of an image file on this server"
                    .into(),
            );
        }
        if tried.is_empty() {
            return Err(
                "no clipboard tool found: install wl-clipboard (wl-paste) on Wayland or \
                        xclip on X11, or attach a file with /image <path>"
                    .into(),
            );
        }
        Err("no image on the clipboard".into())
    }

    /// From the offered `types`: an image, else a copied image file.
    async fn pick<F, Fut>(&self, types: &[String], read: F) -> Result<Option<Found>, String>
    where
        F: Fn(&str) -> Fut,
        Fut: std::future::Future<Output = Result<Vec<u8>, String>>,
    {
        let image = types
            .iter()
            .find(|t| t.as_str() == "image/png")
            .or_else(|| types.iter().find(|t| t.starts_with("image/")));
        if let Some(mime) = image {
            let bytes = read(mime).await?;
            if bytes.is_empty() {
                return Err(format!("the clipboard's {mime} was empty"));
            }
            return Ok(Some(Found::Image {
                bytes,
                mime: mime.clone(),
            }));
        }
        for text_type in [
            "text/uri-list",
            "text/plain;charset=utf-8",
            "text/plain",
            "UTF8_STRING",
        ] {
            if types.iter().any(|t| t == text_type) {
                let text = String::from_utf8_lossy(&read(text_type).await?).into_owned();
                if let Some(path) = image_path(&text) {
                    return Ok(Some(Found::File(path)));
                }
            }
        }
        Ok(None)
    }
}

fn lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// The first line of `text` naming an existing image file (`file://…` or
/// an absolute path).
fn image_path(text: &str) -> Option<PathBuf> {
    text.lines().find_map(|line| {
        let line = line.trim();
        let raw = line.strip_prefix("file://").unwrap_or(line);
        let path = PathBuf::from(percent_decode(raw));
        (path.is_absolute()
            && path.is_file()
            && oscar_tools::image_prep::has_image_extension(&path))
        .then_some(path)
    })
}

/// `%20` and friends in a `file://` address.
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(byte) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Run a clipboard tool; its output (at most what an image may be).
async fn run(program: &std::path::Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let name = program
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let child = tokio::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("{name}: {e}"))?;
    let output = tokio::time::timeout(TOOL_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| format!("{name} did not answer within {}s", TOOL_TIMEOUT.as_secs()))?
        .map_err(|e| format!("{name}: {e}"))?;
    if output.stdout.len() > oscar_tools::image_prep::MAX_INPUT_BYTES {
        return Err(format!(
            "the clipboard holds too much ({} bytes)",
            output.stdout.len()
        ));
    }
    // Most tools exit non-zero when the clipboard is empty or lacks the type.
    if !output.status.success() && output.stdout.is_empty() {
        return Ok(Vec::new());
    }
    Ok(output.stdout)
}

/// The clipboard's image as a picture for the next message, with how to
/// name it in a notice.
pub async fn attach(cfg: &crate::Cfg) -> Result<(oscar_core::ImagePart, String), String> {
    attach_from(&Clipboard::from_env(), cfg).await
}

pub async fn attach_from(
    clipboard: &Clipboard,
    cfg: &crate::Cfg,
) -> Result<(oscar_core::ImagePart, String), String> {
    match clipboard.image().await? {
        Found::Image { bytes, mime } => {
            let prepared = oscar_tools::image_prep::prepare(&bytes, Some("clipboard image"))
                .map_err(|e| format!("the clipboard's {mime}: {e}"))?;
            let label = format!("the clipboard image ({})", prepared.describe());
            Ok((prepared.image.clone(), label))
        }
        Found::File(path) => crate::media::load_image(&path.display().to_string(), cfg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1×1 PNG.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8,
        0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    fn temp(name: &str) -> oscar_testkit::TempDir {
        oscar_testkit::TempDir::new(&format!("clipboard-{name}"))
    }

    /// A fake clipboard tool in `dir`: a shell script.
    fn tool(dir: &std::path::Path, name: &str, body: &str) {
        let path = dir.join(name);
        oscar_testkit::write_executable(&path, format!("#!/bin/sh\n{body}\n"));
    }

    fn clipboard(dir: &std::path::Path, wayland: bool, x11: bool) -> Clipboard {
        Clipboard {
            path: Some(dir.as_os_str().to_owned()),
            wayland,
            x11,
            ssh: false,
        }
    }

    #[tokio::test]
    async fn wl_paste_offers_an_image_and_png_is_preferred() {
        let dir = temp("wl");
        let png = dir.join("pic.bin");
        std::fs::write(&png, PNG).unwrap();
        tool(
            &dir,
            "wl-paste",
            &format!(
                r#"case "$*" in
  --list-types) printf 'text/plain\nimage/jpeg\nimage/png\n' ;;
  "--no-newline --type image/png") cat '{}' ;;
  *) exit 1 ;;
esac"#,
                png.display()
            ),
        );
        let found = clipboard(&dir, true, false).image().await.unwrap();
        assert_eq!(
            found,
            Found::Image {
                bytes: PNG.to_vec(),
                mime: "image/png".into()
            }
        );
        // Not on Wayland: wl-paste is not asked.
        let err = clipboard(&dir, false, false).image().await.unwrap_err();
        assert!(err.contains("no clipboard tool"), "{err}");
        // Over SSH, without a display: no install advice, the way that works.
        let over_ssh = Clipboard {
            ssh: true,
            ..clipboard(&dir, false, false)
        };
        let err = over_ssh.image().await.unwrap_err();
        assert!(
            err.starts_with("over SSH") && err.contains("/image"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn xclip_reads_targets_and_a_copied_file_counts() {
        let dir = temp("x11");
        let pic = dir.join("copied photo.png");
        std::fs::write(&pic, PNG).unwrap();
        tool(
            &dir,
            "xclip",
            &format!(
                r#"case "$*" in
  "-selection clipboard -t TARGETS -o") printf 'TARGETS\ntext/uri-list\n' ;;
  "-selection clipboard -t text/uri-list -o") printf '%s\n' 'file://{}' ;;
  *) exit 1 ;;
esac"#,
                pic.display().to_string().replace(' ', "%20")
            ),
        );
        let found = clipboard(&dir, false, true).image().await.unwrap();
        assert_eq!(found, Found::File(pic.clone()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn text_only_clipboards_say_there_is_no_image() {
        let dir = temp("text");
        tool(
            &dir,
            "xclip",
            r#"case "$*" in
  "-selection clipboard -t TARGETS -o") printf 'UTF8_STRING\n' ;;
  "-selection clipboard -t UTF8_STRING -o") printf 'just some words' ;;
  *) exit 1 ;;
esac"#,
        );
        let err = clipboard(&dir, false, true).image().await.unwrap_err();
        assert_eq!(err, "no image on the clipboard");
        // xsel: text only, but a copied path to an image works.
        let only_xsel = temp("xsel");
        let pic = only_xsel.join("shot.png");
        std::fs::write(&pic, PNG).unwrap();
        tool(
            &only_xsel,
            "xsel",
            &format!("printf '%s' '{}'", pic.display()),
        );
        let found = clipboard(&only_xsel, false, true).image().await.unwrap();
        assert_eq!(found, Found::File(pic));
        tool(&only_xsel, "xsel", "printf 'words'");
        let err = clipboard(&only_xsel, false, true)
            .image()
            .await
            .unwrap_err();
        assert!(err.contains("xsel reads text only"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&only_xsel);
    }
}
