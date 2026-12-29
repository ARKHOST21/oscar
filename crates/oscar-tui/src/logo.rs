//! The wordmark: the website's pixel letters, lit from above, then the
//! terminal's cursor. Drawn with half blocks (each cell holds two pixels
//! stacked), so its pixels are square, in the theme's own colours.

use crate::theme::{Role, ThemeName};

const NAME: [&str; 9] = [
    " █████   ██████  ██████  █████  ██████ ",
    "███████ ███████ ███████ ███████ ███████",
    "██   ██ ██      ██      ██   ██ ██   ██",
    "██   ██ ██████  ██      ██   ██ ██   ██",
    "██   ██ ███████ ██      ███████ ██████ ",
    "██   ██      ██ ██      ███████ ███████",
    "██   ██      ██ ██      ██   ██ ██   ██",
    "███████ ███████ ███████ ██   ██ ██   ██",
    " █████  ██████   ██████ ██   ██ ██   ██",
];
/// Where the cursor is: its columns, from this row down.
const CURSOR: std::ops::Range<usize> = 41..45;
const CURSOR_ROW: usize = 7;

/// Columns the wordmark takes.
pub const LOGO_WIDTH: usize = CURSOR.end;
pub const TAGLINE: &str = "A I   A G E N T";

type Rgb = (u8, u8, u8);

/// Neighbouring cells that look the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogoRun {
    pub text: String,
    /// `None`: blank.
    pub fg: Option<Rgb>,
}

/// The wordmark in `theme`, row by row. The light changes between rows, never
/// halfway a cell: in fonts whose blocks leave a gap, a cell with a background
/// would stand out.
pub fn logo(theme: ThemeName) -> Vec<Vec<LogoRun>> {
    let heading = theme.rgb(Role::Heading);
    let shade = shaded(heading);
    let tones = [lit(heading), heading, heading, shade, shade];
    let name: Vec<Vec<char>> = NAME.iter().map(|row| row.chars().collect()).collect();
    let on = |row: usize, col: usize| {
        if CURSOR.contains(&col) {
            (CURSOR_ROW..NAME.len()).contains(&row)
        } else {
            name.get(row).and_then(|r| r.get(col)) == Some(&'█')
        }
    };
    tones
        .iter()
        .enumerate()
        .map(|(row, &tone)| {
            let mut runs: Vec<LogoRun> = Vec::new();
            for col in 0..LOGO_WIDTH {
                let glyph = match (on(row * 2, col), on(row * 2 + 1, col)) {
                    (false, false) => ' ',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (true, true) => '█',
                };
                let fg = (glyph != ' ').then(|| {
                    if CURSOR.contains(&col) {
                        theme.rgb(Role::Accent)
                    } else {
                        tone
                    }
                });
                match runs.last_mut() {
                    Some(run) if run.fg == fg => run.text.push(glyph),
                    _ => runs.push(LogoRun {
                        text: glyph.into(),
                        fg,
                    }),
                }
            }
            runs
        })
        .collect()
}

/// Halfway to white.
fn lit((r, g, b): Rgb) -> Rgb {
    let half = |v: u8| v / 2 + 128;
    (half(r), half(g), half(b))
}

/// Darker but as colourful (in Oklab, like the website), so the shade of a
/// pale colour does not turn grey.
fn shaded((r, g, b): Rgb) -> Rgb {
    let linear = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = (linear(r), linear(g), linear(b));
    let l = (0.41222146 * r + 0.53633255 * g + 0.051445995 * b).cbrt();
    let m = (0.2119035 * r + 0.6806995 * g + 0.10739696 * b).cbrt();
    let s = (0.08830246 * r + 0.28171885 * g + 0.6299787 * b).cbrt();
    let lightness = (0.21045426 * l + 0.7936178 * m - 0.004072047 * s - 0.14).max(0.0);
    let green_red = 1.9779985 * l - 2.4285922 * m + 0.4505937 * s;
    let blue_yellow = 0.025904037 * l + 0.78277177 * m - 0.80867577 * s;
    let chroma = green_red.hypot(blue_yellow);
    // A grey has no hue to strengthen.
    let more = if chroma > 0.01 {
        (chroma + 0.05) / chroma
    } else {
        1.0
    };
    let (a, b) = (green_red * more, blue_yellow * more);
    let l = (lightness + 0.39633778 * a + 0.21580376 * b).powi(3);
    let m = (lightness - 0.105561346 * a - 0.06385417 * b).powi(3);
    let s = (lightness - 0.08948418 * a - 1.2914855 * b).powi(3);
    let channel = |v: f32| {
        let v = if v <= 0.0031308 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (v.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    (
        channel(4.0767417 * l - 3.3077116 * m + 0.23096994 * s),
        channel(-1.268438 * l + 2.6097574 * m - 0.34131938 * s),
        channel(-0.0041960863 * l - 0.7034186 * m + 1.7076147 * s),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(rows: &[Vec<LogoRun>]) -> Vec<String> {
        rows.iter()
            .map(|row| row.iter().map(|run| run.text.as_str()).collect())
            .collect()
    }

    #[test]
    fn the_letters_are_whole() {
        let rows = logo(ThemeName::Oscar);
        assert_eq!(
            text(&rows),
            [
                "▄█████▄ ▄██████ ▄██████ ▄█████▄ ██████▄      ",
                "██   ██ ██▄▄▄▄  ██      ██   ██ ██   ██      ",
                "██   ██ ▀▀▀▀▀██ ██      ███████ ██████▄      ",
                "██▄▄▄██ ▄▄▄▄▄██ ██▄▄▄▄▄ ██   ██ ██   ██  ▄▄▄▄",
                " ▀▀▀▀▀  ▀▀▀▀▀▀   ▀▀▀▀▀▀ ▀▀   ▀▀ ▀▀   ▀▀  ▀▀▀▀",
            ]
        );
    }

    #[test]
    fn the_light_comes_from_above_in_every_theme() {
        // As the website shows the Oscar theme: #e2e5fa, #c5cbf6, #9499e6.
        let near = |a: Rgb, b: Rgb| {
            a.0.abs_diff(b.0) <= 2 && a.1.abs_diff(b.1) <= 2 && a.2.abs_diff(b.2) <= 2
        };
        let rows = logo(ThemeName::Oscar);
        assert!(near(rows[0][0].fg.unwrap(), (226, 229, 250)));
        assert_eq!(rows[1][0].fg, Some((197, 203, 246)));
        assert!(near(rows[3][0].fg.unwrap(), (148, 153, 230)));
        assert_eq!(rows[4].last().unwrap().fg, Some((110, 214, 192)));

        for id in ThemeName::ids() {
            let theme = ThemeName::parse(id).unwrap();
            let sum = |c: Rgb| c.0 as u32 + c.1 as u32 + c.2 as u32;
            let heading = theme.rgb(Role::Heading);
            assert!(sum(lit(heading)) > sum(heading), "{id}");
            assert!(sum(shaded(heading)) < sum(heading), "{id}");
        }
        // A grey stays grey, black stays black.
        let (r, g, b) = shaded((160, 160, 160));
        assert!(r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1 && r < 160);
        assert_eq!(shaded((0, 0, 0)), (0, 0, 0));
    }
}
