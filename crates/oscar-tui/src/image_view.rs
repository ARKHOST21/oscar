//! Images in the transcript, drawn with half blocks: each cell holds two
//! pixels stacked (`▀`, the upper one in the foreground colour, the lower
//! one in the background colour), so every colour terminal shows a
//! recognisable picture in the conversation, scrolling with it. Without
//! colour a line names the image instead.
//!
//! Pixel graphics protocols (kitty, iTerm2, sixel) are told apart by
//! [`Protocol::detect`] for the notice the chat shows, but the transcript
//! draws half blocks on every terminal: an image placed outside the cell
//! grid would not scroll or redraw with the text.

use crate::theme::Theme;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

/// Widest an image is drawn, in columns.
pub const MAX_COLS: u32 = 64;
/// Tallest an image is drawn, in rows (two pixels each).
pub const MAX_ROWS: u32 = 20;
/// Largest file decoded for a preview.
pub const MAX_BYTES: usize = 20 * 1024 * 1024;

/// An image shrunk to fit the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineImage {
    pub label: String,
    /// Its size as given (pixels).
    pub source_size: (u32, u32),
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

impl InlineImage {
    /// Decode a PNG, JPEG, WebP or GIF (its first frame) and shrink it to
    /// fit [`MAX_COLS`] × [`MAX_ROWS`] cells. `None` when it cannot be
    /// read, or is too large to decode safely.
    pub fn decode(bytes: &[u8], label: &str) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > MAX_BYTES {
            return None;
        }
        let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .ok()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(12_000);
        limits.max_image_height = Some(12_000);
        limits.max_alloc = Some(256 * 1024 * 1024);
        reader.limits(limits);
        let decoded = reader.decode().ok()?;
        let source_size = (decoded.width(), decoded.height());
        let small = decoded.thumbnail(MAX_COLS, MAX_ROWS * 2).to_rgb8();
        let (width, height) = small.dimensions();
        if width == 0 || height == 0 {
            return None;
        }
        Some(Self {
            label: crate::app::sanitize(label).replace('\n', " "),
            source_size,
            width,
            height,
            rgb: small.into_raw(),
        })
    }

    fn pixel(&self, x: u32, y: u32) -> (u8, u8, u8) {
        let at = ((y * self.width + x) * 3) as usize;
        (self.rgb[at], self.rgb[at + 1], self.rgb[at + 2])
    }

    /// The lines that draw it, at most `width` columns wide: a caption,
    /// then the picture (or only the caption without colour).
    pub fn lines(&self, theme: &Theme, width: usize) -> Vec<Line<'static>> {
        let caption = format!(
            "▣ {} ({}×{})",
            self.label, self.source_size.0, self.source_size.1
        );
        let mut out = vec![Line::from(Span::styled(caption, theme.muted()))];
        if theme.paint((0, 0, 0)).is_none() || width < 4 {
            return out;
        }
        // Narrower than the picture: every n-th column.
        let step = (self.width as usize).div_ceil(width.max(1)).max(1) as u32;
        for row in (0..self.height).step_by(2) {
            let mut spans = Vec::new();
            for x in (0..self.width).step_by(step as usize) {
                let top = self.pixel(x, row);
                let bottom = if row + 1 < self.height {
                    self.pixel(x, row + 1)
                } else {
                    top
                };
                let mut style = Style::default();
                if let Some(fg) = theme.paint(top) {
                    style = style.fg(fg);
                }
                if let Some(bg) = theme.paint(bottom) {
                    style = style.bg(bg);
                }
                spans.push(Span::styled("▀", style));
            }
            out.push(Line::from(spans));
        }
        out
    }
}

/// How a terminal could show pixels, as far as its environment says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Kitty,
    Iterm2,
    Sixel,
    /// Half blocks only.
    HalfBlocks,
}

impl Protocol {
    /// From the environment (`TERM`, `TERM_PROGRAM`, `KITTY_WINDOW_ID`).
    pub fn detect(get: &dyn Fn(&str) -> Option<String>) -> Self {
        let term = get("TERM").unwrap_or_default().to_ascii_lowercase();
        let program = get("TERM_PROGRAM").unwrap_or_default().to_ascii_lowercase();
        if get("KITTY_WINDOW_ID").is_some()
            || term == "xterm-kitty"
            || term == "xterm-ghostty"
            || program == "wezterm"
            || program == "ghostty"
        {
            Self::Kitty
        } else if program == "iterm.app" {
            Self::Iterm2
        } else if term.contains("sixel") || program == "mlterm" || term == "foot" {
            Self::Sixel
        } else {
            Self::HalfBlocks
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Kitty => "kitty graphics",
            Self::Iterm2 => "iTerm2 images",
            Self::Sixel => "sixel",
            Self::HalfBlocks => "half blocks",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{Depth, ThemeName};

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut img = image::RgbImage::new(width, height);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = if y < height / 2 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 0, 255])
            };
            let _ = x;
        }
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn an_image_is_shrunk_and_drawn_in_half_blocks() {
        let image = InlineImage::decode(&png(400, 200), "chart.png").unwrap();
        assert_eq!(image.source_size, (400, 200));
        assert!(image.width <= MAX_COLS && image.height <= MAX_ROWS * 2);
        let theme = Theme::named(Depth::TrueColor, ThemeName::Oscar);
        let lines = image.lines(&theme, 80);
        assert!(lines[0].to_string().contains("chart.png (400×200)"));
        assert_eq!(lines.len() as u32, 1 + image.height.div_ceil(2));
        let top = &lines[1].spans[0];
        assert_eq!(top.content, "▀");
        assert_eq!(top.style.fg, theme.paint((255, 0, 0)));
        // Narrow: fewer columns, never wider than asked.
        let narrow = image.lines(&theme, 20);
        assert!(narrow[1].spans.len() <= 20);
        // No colour: the caption alone.
        let plain = Theme::named(Depth::None, ThemeName::Oscar);
        assert_eq!(image.lines(&plain, 80).len(), 1);
    }

    #[test]
    fn what_is_no_image_is_refused() {
        assert!(InlineImage::decode(b"not an image", "x").is_none());
        assert!(InlineImage::decode(&[], "x").is_none());
    }

    #[test]
    fn protocols_are_told_apart_by_the_environment() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(
            Protocol::detect(&env(&[("TERM", "xterm-kitty")])),
            Protocol::Kitty
        );
        assert_eq!(
            Protocol::detect(&env(&[("TERM_PROGRAM", "iTerm.app")])),
            Protocol::Iterm2
        );
        assert_eq!(
            Protocol::detect(&env(&[("TERM", "xterm-256color")])),
            Protocol::HalfBlocks
        );
    }
}
