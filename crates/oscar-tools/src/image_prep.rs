//! Images for a model: recognise, bound, and inline.
//!
//! Providers take PNG, JPEG, WebP and GIF. Pixels cost tokens and bytes hit
//! request limits, so anything with a side longer than [`MAX_EDGE`] or
//! bigger than [`MAX_IMAGE_BYTES`] is decoded, scaled down, and re-encoded
//! (JPEG, or PNG when it has transparency and still fits). Smaller images go
//! through untouched. Decoding is pure Rust (the `image` crate with only
//! these four codecs).

use base64::Engine;
use oscar_core::ImagePart;
use std::io::Cursor;

/// Longest side sent to a model.
pub const MAX_EDGE: u32 = 1568;
/// Largest encoded image sent (about 5 MB once base64-encoded, the
/// strictest per-image limit among the supported APIs).
pub const MAX_IMAGE_BYTES: usize = 3_750_000;
/// Files larger than this are refused before decoding.
pub const MAX_INPUT_BYTES: usize = 50 * 1024 * 1024;
/// Images with more pixels than this are refused (decompression bombs).
pub const MAX_PIXELS: u64 = 100_000_000;

/// An image ready for a message, and what was done to it.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub image: ImagePart,
    /// Size as found.
    pub original: (u32, u32),
    /// Size as sent.
    pub size: (u32, u32),
    /// Encoded bytes as sent.
    pub bytes: usize,
}

impl Prepared {
    pub fn resized(&self) -> bool {
        self.original != self.size
    }

    /// One line for a tool result: "PNG, 1200×800" or
    /// "PNG, 3000×2000, sent as JPEG 1568×1045".
    pub fn describe(&self) -> String {
        let (w, h) = self.original;
        let kind = self
            .image
            .mime
            .strip_prefix("image/")
            .unwrap_or(&self.image.mime)
            .to_ascii_uppercase();
        if self.resized() {
            format!(
                "{w}×{h}, sent as {kind} {}×{} ({} KB)",
                self.size.0,
                self.size.1,
                self.bytes / 1024
            )
        } else {
            format!("{kind}, {w}×{h} ({} KB)", self.bytes / 1024)
        }
    }
}

/// The image type from its first bytes, or `None` for anything else.
pub fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Whether a file name looks like an image Oscar can show a model.
pub fn has_image_extension(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .is_some_and(|e| matches!(e.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif"))
}

fn format_of(mime: &str) -> image::ImageFormat {
    match mime {
        "image/png" => image::ImageFormat::Png,
        "image/jpeg" => image::ImageFormat::Jpeg,
        "image/gif" => image::ImageFormat::Gif,
        _ => image::ImageFormat::WebP,
    }
}

fn encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Make `bytes` sendable, or say why not. `source` names the image in notes
/// (a path or URL).
pub fn prepare(bytes: &[u8], source: Option<&str>) -> Result<Prepared, String> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(format!(
            "image is {} MB; the limit is {} MB",
            bytes.len() / (1024 * 1024),
            MAX_INPUT_BYTES / (1024 * 1024)
        ));
    }
    let mime = sniff(bytes).ok_or("not a PNG, JPEG, WebP or GIF image")?;
    let format = format_of(mime);
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    reader.no_limits();
    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| format!("unreadable {mime} image: {e}"))?;
    if w == 0 || h == 0 {
        return Err("the image has no pixels".into());
    }
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(format!(
            "image is {w}×{h}; too many pixels to decode safely"
        ));
    }
    let label = |part: ImagePart| match source {
        Some(s) => part.with_source(s),
        None => part,
    };

    if w.max(h) <= MAX_EDGE && bytes.len() <= MAX_IMAGE_BYTES {
        return Ok(Prepared {
            image: label(ImagePart::new(mime, encode(bytes))),
            original: (w, h),
            size: (w, h),
            bytes: bytes.len(),
        });
    }

    let decoded = image::load_from_memory_with_format(bytes, format)
        .map_err(|e| format!("could not decode the {mime} image: {e}"))?;
    let (mut edge, mut attempt) = (MAX_EDGE.min(w.max(h)), 0);
    loop {
        let scaled = if decoded.width().max(decoded.height()) > edge {
            decoded.resize(edge, edge, image::imageops::FilterType::Triangle)
        } else {
            decoded.clone()
        };
        let size = (scaled.width(), scaled.height());
        // Transparency survives only as PNG; try that first when it fits.
        if scaled.color().has_alpha() {
            let mut png = Vec::new();
            if scaled
                .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
                .is_ok()
                && png.len() <= MAX_IMAGE_BYTES
            {
                return Ok(Prepared {
                    bytes: png.len(),
                    image: label(ImagePart::new("image/png", encode(&png))),
                    original: (w, h),
                    size,
                });
            }
        }
        let rgb = flatten(&scaled);
        for quality in [85u8, 70, 50] {
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality)
                .encode_image(&rgb)
                .map_err(|e| format!("could not re-encode the image: {e}"))?;
            if jpeg.len() <= MAX_IMAGE_BYTES {
                return Ok(Prepared {
                    bytes: jpeg.len(),
                    image: label(ImagePart::new("image/jpeg", encode(&jpeg))),
                    original: (w, h),
                    size,
                });
            }
        }
        attempt += 1;
        edge /= 2;
        if attempt >= 5 || edge < 64 {
            return Err("could not bring the image under the size limit".into());
        }
    }
}

/// RGB with any transparency composited onto white (JPEG has no alpha).
fn flatten(image: &image::DynamicImage) -> image::RgbImage {
    if !image.color().has_alpha() {
        return image.to_rgb8();
    }
    let rgba = image.to_rgba8();
    let mut out = image::RgbImage::new(rgba.width(), rgba.height());
    for (x, y, px) in rgba.enumerate_pixels() {
        let [r, g, b, a] = px.0;
        let blend =
            |c: u8| ((u16::from(c) * u16::from(a) + 255 * (255 - u16::from(a))) / 255) as u8;
        out.put_pixel(x, y, image::Rgb([blend(r), blend(g), blend(b)]));
    }
    out
}

/// A small PNG of `w`×`h` pixels, for tests and fakes.
pub fn test_png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
    });
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode png");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_images_pass_through_untouched() {
        let png = test_png(40, 30);
        let out = prepare(&png, Some("a.png")).unwrap();
        assert_eq!(out.image.mime, "image/png");
        assert_eq!(out.size, (40, 30));
        assert!(!out.resized());
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&out.image.data)
                .unwrap(),
            png
        );
        assert_eq!(out.image.source.as_deref(), Some("a.png"));
    }

    #[test]
    fn large_images_are_scaled_to_the_edge_cap() {
        let png = test_png(3136, 200);
        let out = prepare(&png, None).unwrap();
        assert!(out.resized());
        assert_eq!(out.size.0, MAX_EDGE);
        assert_eq!(out.size.1, 100);
        assert_eq!(out.image.mime, "image/jpeg");
        assert!(out.bytes <= MAX_IMAGE_BYTES);
        assert!(out.describe().contains("sent as JPEG 1568×100"));
    }

    #[test]
    fn transparency_stays_png_when_it_fits() {
        let img = image::RgbaImage::from_pixel(2000, 100, image::Rgba([10, 20, 30, 128]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let out = prepare(&png, None).unwrap();
        assert_eq!(out.image.mime, "image/png");
        assert_eq!(out.size, (MAX_EDGE, 78));
    }

    #[test]
    fn non_images_and_broken_images_are_refused() {
        assert!(prepare(b"hello", None).unwrap_err().contains("not a PNG"));
        assert!(
            prepare(b"\x89PNG\r\n\x1a\nFAKE-IMAGE", None)
                .unwrap_err()
                .contains("unreadable")
        );
    }

    #[test]
    fn sniffing_and_extensions() {
        assert_eq!(sniff(b"GIF89a...."), Some("image/gif"));
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert!(has_image_extension(std::path::Path::new("x/Shot.JPG")));
        assert!(!has_image_extension(std::path::Path::new("x/notes.txt")));
    }
}
