//! Images in the full-screen chat's transcript (`inline_images = auto|off`):
//! the images you attach and the ones a tool makes (an image it saved for
//! you) are drawn in the conversation with half blocks (see
//! `oscar_tui::image_view`). `off` keeps the one-line notices only.

use crate::Cfg;
use oscar_tui::App;
use oscar_tui::image_view::{InlineImage, MAX_BYTES};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

static ON: AtomicBool = AtomicBool::new(false);

/// Read `inline_images` for this chat: `auto` and `on` draw images,
/// `off` does not.
pub fn configure(cfg: &Cfg) {
    let value = crate::connectors::Lookup::load(&cfg.home)
        .get("OSCAR_INLINE_IMAGES")
        .unwrap_or_else(|| "auto".into());
    ON.store(enabled(&value), Ordering::Relaxed);
}

/// Whether a value of `inline_images` draws images.
pub fn enabled(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "off" | "false" | "no" | "0"
    )
}

/// An attached image, drawn when inline images are on.
pub fn show_part(app: &mut App, part: &oscar_core::ImagePart) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    use base64::Engine as _;
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(part.data.as_bytes()) else {
        return;
    };
    let label = part.source.clone().unwrap_or_else(|| "image".into());
    if let Some(image) = InlineImage::decode(&bytes, &label) {
        app.image(image);
    }
}

/// An image file a tool saved, drawn when inline images are on.
pub fn show_file(app: &mut App, path: &Path) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if !meta.is_file() || meta.len() as usize > MAX_BYTES {
        return;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let label = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "image".into());
    if let Some(image) = InlineImage::decode(&bytes, &label) {
        app.image(image);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_turns_them_off_and_the_rest_on() {
        for off in ["off", "OFF", "false", "no", "0"] {
            assert!(!enabled(off), "{off}");
        }
        for on in ["auto", "on", "", "yes"] {
            assert!(enabled(on), "{on}");
        }
    }
}
