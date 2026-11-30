//! Pet files: what a pet looks like, read from a small TOML-like text.
//!
//! ```toml
//! name = "Comet"                 # shown in the picker (default: the file's name)
//! about = "a tiny astronaut"     # one line, shown in the picker
//!
//! [colors]                       # letters of your own (optional)
//! N = "#0B1532"
//!
//! [frames]                       # stand is required; the rest fall back
//! stand = """
//! ...HHHH...
//! .HHHHHHHH.
//! HHTKHHTKHH
//! """
//! ```
//!
//! A frame is rows of letters, one pixel each, drawn two pixel rows to a
//! cell with half blocks. `.` is see-through; `H` (heading), `A` (accent),
//! `W` (warn), `O` (ok), `B` (bad) and `M` (muted) take the theme's
//! colours, `K` its background and `T` its text; a letter in `[colors]`
//! takes that colour (and may replace a theme letter). Up to 16 pixels
//! wide and 8 tall: short rows are filled with `.` on the right, short
//! frames on top (the pet stands on the ground), an odd height gets a row
//! on top. The frames are `stand`, `blink`, `walk_a`, `walk_b`, `think`,
//! `wait`, `done`, `error` and `sleep`; a missing one uses another
//! (`walk_b` → `walk_a` → `stand`, `sleep` → `blink` → `stand`, the rest
//! → `stand`).

use crate::theme::{Role, Theme};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use std::sync::{Arc, OnceLock, RwLock};

/// Widest and tallest a pet may be, in pixels.
pub const MAX_WIDTH: usize = 16;
pub const MAX_HEIGHT: usize = 8;
/// A pet file is small; anything bigger is not one.
pub const MAX_FILE_BYTES: usize = 16 * 1024;

/// The frames, in file order.
pub const FRAMES: [&str; 9] = [
    "stand", "blink", "walk_a", "walk_b", "think", "wait", "done", "error", "sleep",
];

/// Which frame stands in for a missing one (an index into [`FRAMES`]).
const FALLBACK: [usize; 9] = [0, 0, 0, 2, 0, 0, 0, 0, 1];

/// Letters that take a colour from the theme.
pub const THEME_LETTERS: &str = "HAWOBMKT";

/// The pets that come with Oscar, in the picker's order.
const BUILTIN: [(&str, &str); 12] = [
    ("blob", include_str!("../pets/blob.toml")),
    ("cat", include_str!("../pets/cat.toml")),
    ("bot", include_str!("../pets/bot.toml")),
    ("ghost", include_str!("../pets/ghost.toml")),
    ("fox", include_str!("../pets/fox.toml")),
    ("frog", include_str!("../pets/frog.toml")),
    ("duck", include_str!("../pets/duck.toml")),
    ("penguin", include_str!("../pets/penguin.toml")),
    ("crab", include_str!("../pets/crab.toml")),
    ("octopus", include_str!("../pets/octopus.toml")),
    ("rocket", include_str!("../pets/rocket.toml")),
    ("owl", include_str!("../pets/owl.toml")),
];

/// A built-in pet's file, as shipped (`/pet edit` starts a copy from it).
pub fn builtin_text(name: &str) -> Option<&'static str> {
    BUILTIN.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
}

/// One pet, ready to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PetDef {
    /// Its id: the file's name (`/pet <name>`, `pet_kind`).
    pub name: String,
    pub title: String,
    pub about: String,
    /// Came with Oscar (not from `$OSCAR_HOME/pets`).
    pub builtin: bool,
    pub width: usize,
    /// Always even (two pixel rows a cell).
    pub height: usize,
    colors: Vec<(u8, (u8, u8, u8))>,
    /// One entry per [`FRAMES`]; `None` falls back.
    frames: Vec<Option<Vec<Vec<u8>>>>,
}

impl PetDef {
    /// The rows of frame `index` (of [`FRAMES`]), falling back as needed.
    pub fn frame(&self, index: usize) -> &[Vec<u8>] {
        let mut at = index.min(FRAMES.len() - 1);
        for _ in 0..FRAMES.len() {
            if let Some(rows) = &self.frames[at] {
                return rows;
            }
            at = FALLBACK[at];
        }
        self.frames[0].as_deref().unwrap_or(&[])
    }

    /// Rows of cells it takes.
    pub fn cell_rows(&self) -> u16 {
        (self.height / 2) as u16
    }

    /// A letter's colour in `theme` (`None`: see-through, or no colour).
    pub fn colour(&self, theme: &Theme, letter: u8) -> Option<Color> {
        if letter == b'.' {
            return None;
        }
        if let Some((_, rgb)) = self.colors.iter().find(|(l, _)| *l == letter) {
            return theme.paint(*rgb);
        }
        let name = theme.name();
        let base = theme.base();
        match letter {
            b'H' => theme.paint(name.rgb(Role::Heading)),
            b'A' => theme.paint(name.rgb(Role::Accent)),
            b'W' => theme.paint(name.rgb(Role::Warn)),
            b'O' => theme.paint(name.rgb(Role::Ok)),
            b'B' => theme.paint(name.rgb(Role::Bad)),
            b'M' => theme.paint(name.rgb(Role::Muted)),
            b'K' => base.bg.or(Some(Color::Black)),
            b'T' => base.fg.or(Some(Color::White)),
            _ => None,
        }
    }

    /// Frame `index` as cells: `cell_rows` lines of `width` spans each,
    /// mirrored when it walks left.
    pub fn cells(&self, theme: &Theme, index: usize, mirrored: bool) -> Vec<Vec<Span<'static>>> {
        let rows = self.frame(index);
        let pixel = |row: usize, col: usize| -> Option<Color> {
            let col = if mirrored { self.width - 1 - col } else { col };
            let letter = rows
                .get(row)
                .and_then(|r| r.get(col))
                .copied()
                .unwrap_or(b'.');
            self.colour(theme, letter)
        };
        let base = theme.base();
        (0..self.height / 2)
            .map(|cell_row| {
                (0..self.width)
                    .map(|col| {
                        let top = pixel(cell_row * 2, col);
                        let bottom = pixel(cell_row * 2 + 1, col);
                        match (top, bottom) {
                            (None, None) => Span::raw(" "),
                            (Some(t), None) => Span::styled("▀", base.fg(t)),
                            (None, Some(b)) => Span::styled("▄", base.fg(b)),
                            (Some(t), Some(b)) => Span::styled("▀", Style::default().fg(t).bg(b)),
                        }
                    })
                    .collect()
            })
            .collect()
    }

    /// Every state side by side with its name under it, in as many rows
    /// as `width` columns need (the picker's preview).
    pub fn preview(&self, theme: &Theme, width: usize) -> Vec<Line<'static>> {
        const SHOWN: [(usize, &str); 7] = [
            (0, "idle"),
            (4, "thinking"),
            (2, "running"),
            (5, "waiting"),
            (6, "done"),
            (7, "error"),
            (8, "asleep"),
        ];
        let cell = self.width.max(8) + 2;
        let per_row = (width / cell).max(1);
        let mut out = Vec::new();
        for chunk in SHOWN.chunks(per_row) {
            let drawn: Vec<Vec<Vec<Span<'static>>>> = chunk
                .iter()
                .map(|(i, _)| self.cells(theme, *i, false))
                .collect();
            for row in 0..self.height / 2 {
                let mut spans = Vec::new();
                for frame in &drawn {
                    spans.push(Span::raw(" "));
                    spans.extend(frame[row].iter().cloned());
                    spans.push(Span::raw(" ".repeat(cell - 1 - self.width)));
                }
                out.push(Line::from(spans));
            }
            let labels: String = chunk
                .iter()
                .map(|(_, label)| format!(" {label:<w$}", w = cell - 1))
                .collect();
            out.push(Line::from(Span::styled(labels, theme.muted())));
        }
        out
    }
}

/// Read a pet file. `name` is its id (letters, digits, `-`, `_`).
pub fn parse(name: &str, text: &str, builtin: bool) -> Result<PetDef, String> {
    let name = name.trim().to_ascii_lowercase();
    if !valid_name(&name) {
        return Err(format!(
            "pet `{name}`: a name of letters, digits, - and _ (up to 40)"
        ));
    }
    let fail = |e: String| format!("pet `{name}`: {e}");
    if text.len() > MAX_FILE_BYTES {
        return Err(fail("larger than 16 KiB".into()));
    }
    let mut title = None;
    let mut about = String::new();
    let mut size: Option<(usize, usize)> = None;
    let mut colors: Vec<(u8, (u8, u8, u8))> = Vec::new();
    let mut raw: Vec<Option<Vec<String>>> = vec![None; FRAMES.len()];
    let mut section = String::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        let at = i + 1;
        i += 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') && !line.contains('=') {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            if !matches!(section.as_str(), "colors" | "colours" | "frames" | "pet") {
                return Err(fail(format!("line {at}: unknown section [{section}]")));
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(fail(format!("line {at}: expected key = value")));
        };
        let key = key.trim().trim_matches('"');
        let value = value.trim();
        // A multi-line string: """ … """ (or ''' … ''').
        let value: String =
            if let Some(quote) = ["\"\"\"", "'''"].into_iter().find(|q| value.starts_with(q)) {
                let rest = &value[3..];
                if let Some(end) = rest.find(quote) {
                    rest[..end].to_string()
                } else {
                    let mut body = vec![rest.to_string()];
                    loop {
                        let Some(next) = lines.get(i) else {
                            return Err(fail(format!("line {at}: {quote} is never closed")));
                        };
                        i += 1;
                        if let Some(end) = next.find(quote) {
                            body.push(next[..end].to_string());
                            break;
                        }
                        body.push(next.to_string());
                    }
                    body.join("\n")
                }
            } else if value.starts_with('[') && section == "frames" {
                // A list of rows (`stand = ["..HH..", ".HHHH."]`), on one
                // line or several: one row per string.
                let mut list = value.to_string();
                while !list.contains(']') {
                    let Some(next) = lines.get(i) else {
                        return Err(fail(format!("line {at}: [ is never closed")));
                    };
                    i += 1;
                    list.push('\n');
                    list.push_str(next);
                }
                let mut rows = Vec::new();
                for (n, piece) in list.split(['"', '\'']).enumerate() {
                    if n % 2 == 1 {
                        rows.push(piece.to_string());
                    }
                }
                rows.join("\n")
            } else if let Some(rest) = value.strip_prefix('"') {
                match rest.find('"') {
                    Some(end) => rest[..end].to_string(),
                    None => return Err(fail(format!("line {at}: \" is never closed"))),
                }
            } else {
                // Bare values (numbers, a list); a comment after them goes.
                value.split(" #").next().unwrap_or("").trim().to_string()
            };
        match section.as_str() {
            "colors" | "colours" => {
                let letter = match key.as_bytes() {
                    [l] if l.is_ascii_alphabetic() => *l,
                    _ => {
                        return Err(fail(format!(
                            "line {at}: a colour is named by one letter, not `{key}`"
                        )));
                    }
                };
                let rgb = hex(&value)
                    .ok_or_else(|| fail(format!("line {at}: `{value}` is not a #rrggbb colour")))?;
                colors.retain(|(l, _)| *l != letter);
                colors.push((letter, rgb));
            }
            "frames" => {
                let key = match key.to_ascii_lowercase().as_str() {
                    "idle" => "stand".to_string(),
                    "walk" => "walk_a".to_string(),
                    other => other.to_string(),
                };
                let Some(index) = FRAMES.iter().position(|f| *f == key) else {
                    return Err(fail(format!(
                        "line {at}: unknown frame `{key}` (frames: {})",
                        FRAMES.join(", ")
                    )));
                };
                let rows: Vec<String> = value
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect();
                if rows.is_empty() {
                    return Err(fail(format!(
                        "line {at}: frame `{key}` has no rows (write `{key} = \"\"\"`, then one row of letters per line, then `\"\"\"`)"
                    )));
                }
                raw[index] = Some(rows);
            }
            _ => match key {
                "name" | "title" => title = Some(value),
                "about" | "description" => about = value,
                "size" => {
                    let nums: Vec<usize> = value
                        .trim_matches(|c| c == '[' || c == ']')
                        .split(',')
                        .filter_map(|n| n.trim().parse().ok())
                        .collect();
                    match nums[..] {
                        [w, h] => size = Some((w, h)),
                        _ => return Err(fail(format!("line {at}: size is [width, height]"))),
                    }
                }
                other => return Err(fail(format!("line {at}: unknown key `{other}`"))),
            },
        }
    }
    if raw[0].as_ref().is_none_or(Vec::is_empty) {
        return Err(fail("it needs at least a `stand` frame in [frames]".into()));
    }
    // Every letter used must have a colour.
    for (index, rows) in raw.iter().enumerate() {
        for row in rows.iter().flatten() {
            for c in row.chars() {
                let known = c == '.'
                    || c == ' '
                    || THEME_LETTERS.contains(c)
                    || colors.iter().any(|(l, _)| char::from(*l) == c);
                if !known {
                    return Err(fail(format!(
                        "frame `{}` uses `{c}`, which is neither `.`, a theme letter ({}) nor in [colors]",
                        FRAMES[index], THEME_LETTERS
                    )));
                }
            }
        }
    }
    let widest = raw
        .iter()
        .flatten()
        .flatten()
        .map(|r| r.chars().count())
        .max()
        .unwrap_or(0);
    let tallest = raw.iter().flatten().map(Vec::len).max().unwrap_or(0);
    let (width, height) = match size {
        Some((w, h)) if w < widest || h < tallest => {
            return Err(fail(format!(
                "size [{w}, {h}] is smaller than the frames ({widest}×{tallest})"
            )));
        }
        Some(wh) => wh,
        None => (widest, tallest),
    };
    if !(2..=MAX_WIDTH).contains(&width) || !(1..=MAX_HEIGHT).contains(&height) {
        return Err(fail(format!(
            "{width}×{height} pixels: a pet is 2 to {MAX_WIDTH} wide and 1 to {MAX_HEIGHT} tall"
        )));
    }
    let height_even = height + height % 2;
    let frames = raw
        .into_iter()
        .map(|rows| {
            rows.filter(|r| !r.is_empty()).map(|rows| {
                let mut out: Vec<Vec<u8>> = Vec::with_capacity(height_even);
                for _ in rows.len()..height_even {
                    out.push(vec![b'.'; width]);
                }
                for row in rows {
                    let mut bytes: Vec<u8> = row
                        .bytes()
                        .map(|b| if b == b' ' { b'.' } else { b })
                        .collect();
                    bytes.resize(width, b'.');
                    out.push(bytes);
                }
                out
            })
        })
        .collect();
    Ok(PetDef {
        title: title
            .filter(|t| !t.trim().is_empty())
            .map(|t| one_line(&t, 32))
            .unwrap_or_else(|| name.clone()),
        about: one_line(&about, 80),
        name,
        builtin,
        width,
        height: height_even,
        colors,
        frames,
    })
}

/// A name a pet may have (its file's name).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn one_line(text: &str, max: usize) -> String {
    crate::app::sanitize(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

fn hex(value: &str) -> Option<(u8, u8, u8)> {
    let v = value.trim().strip_prefix('#')?;
    if v.len() != 6 || !v.is_ascii() {
        return None;
    }
    let n = u32::from_str_radix(v, 16).ok()?;
    Some(((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

/// The pets of this process: the built-in ones, then the user's.
fn registry() -> &'static RwLock<Vec<Arc<PetDef>>> {
    static PETS: OnceLock<RwLock<Vec<Arc<PetDef>>>> = OnceLock::new();
    PETS.get_or_init(|| {
        RwLock::new(
            BUILTIN
                .iter()
                .filter_map(|(name, text)| parse(name, text, true).ok())
                .map(Arc::new)
                .collect(),
        )
    })
}

/// Every pet there is, built-in ones first.
pub fn all() -> Vec<Arc<PetDef>> {
    registry().read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The pet called `name`.
pub fn find(name: &str) -> Option<Arc<PetDef>> {
    let name = name.trim().to_ascii_lowercase();
    all().into_iter().find(|p| p.name == name)
}

/// The names there are, in order.
pub fn names() -> Vec<String> {
    all().into_iter().map(|p| p.name.clone()).collect()
}

/// Add a pet of the user's (one with a built-in's name replaces it).
pub fn register(def: PetDef) -> Arc<PetDef> {
    let def = Arc::new(def);
    let mut pets = registry().write().unwrap_or_else(|e| e.into_inner());
    match pets.iter().position(|p| p.name == def.name) {
        Some(at) => pets[at] = def.clone(),
        None => pets.push(def.clone()),
    }
    def
}

/// Forget the user's pets (before reading their folder again); a built-in
/// one they replaced comes back.
pub fn clear_user_pets() {
    let mut pets = registry().write().unwrap_or_else(|e| e.into_inner());
    pets.retain(|p| p.builtin);
    for (name, text) in BUILTIN {
        if !pets.iter().any(|p| p.name == name)
            && let Ok(def) = parse(name, text, true)
        {
            let at = BUILTIN
                .iter()
                .position(|(n, _)| *n == name)
                .unwrap_or(pets.len())
                .min(pets.len());
            pets.insert(at, Arc::new(def));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Depth;

    #[test]
    fn every_builtin_pet_reads_and_has_every_state() {
        for (name, text) in BUILTIN {
            let def = parse(name, text, true).unwrap_or_else(|e| panic!("{e}"));
            for (i, frame) in FRAMES.iter().enumerate() {
                assert_eq!(def.frame(i).len(), def.height, "{name} {frame}");
                for row in def.frame(i) {
                    assert_eq!(row.len(), def.width, "{name} {frame}");
                }
            }
            assert!(!def.about.is_empty(), "{name}");
        }
        assert!(names().len() >= BUILTIN.len());
    }

    #[test]
    fn short_rows_and_frames_are_filled_and_missing_frames_fall_back() {
        let text = "name = \"Dot\"\n[colors]\nz = \"#112233\"\n[frames]\nstand = \"\"\"\n.zz\nzKz\nzz\n\"\"\"\nblink = \"\"\"\nzMz\n\"\"\"\n";
        let def = parse("dot", text, false).unwrap();
        assert_eq!((def.width, def.height), (3, 4));
        assert_eq!(def.frame(0)[0], b"...");
        assert_eq!(def.frame(0)[3], b"zz.");
        // blink: one row, on the ground.
        assert_eq!(def.frame(1)[3], b"zMz");
        // sleep falls back to blink, walk_b to walk_a to stand.
        assert_eq!(def.frame(8), def.frame(1));
        assert_eq!(def.frame(3), def.frame(0));
        let theme = Theme::new(Depth::TrueColor);
        assert_eq!(def.colour(&theme, b'z'), Some(Color::Rgb(0x11, 0x22, 0x33)));
    }

    #[test]
    fn frames_may_be_lists_of_rows() {
        let one = parse("x", "[frames]\nstand = [\"HHH\", \"H.H\"]\n", false).unwrap();
        assert_eq!(one.frame(0), [b"HHH".to_vec(), b"H.H".to_vec()]);
        let several = parse(
            "x",
            "[frames]\nstand = [\n  \"HHH\",\n  \"H.H\",\n]\nblink = \"\"\"\nMMM\nH.H\n\"\"\"\n",
            false,
        )
        .unwrap();
        assert_eq!(several.frame(1)[0], b"MMM");
        let empty = parse("x", "[frames]\nstand = \"\"\"\n\"\"\"\n", false).unwrap_err();
        assert!(empty.contains("has no rows"), "{empty}");
    }

    #[test]
    fn mistakes_are_named() {
        let unknown = parse("x", "[frames]\nstand = \"\"\"\nHQ\n\"\"\"\n", false).unwrap_err();
        assert!(unknown.contains("`Q`"), "{unknown}");
        let wide = parse(
            "x",
            &format!("[frames]\nstand = \"{}\"\n", "H".repeat(17)),
            false,
        )
        .unwrap_err();
        assert!(wide.contains("17×1"), "{wide}");
        let none = parse("x", "name = \"X\"\n", false).unwrap_err();
        assert!(none.contains("stand"), "{none}");
        let frame = parse("x", "[frames]\nstand = \"H\"\njump = \"H\"\n", false).unwrap_err();
        assert!(frame.contains("jump"), "{frame}");
        assert!(parse("../x", "[frames]\nstand = \"H\"\n", false).is_err());
        let open = parse("x", "[frames]\nstand = \"\"\"\nHH\n", false).unwrap_err();
        assert!(open.contains("never closed"), "{open}");
    }

    #[test]
    fn a_users_pet_can_replace_a_builtin_and_clearing_brings_it_back() {
        let mine = parse("zz-test", "[frames]\nstand = \"HH\"\n", false).unwrap();
        register(mine);
        assert!(find("zz-test").is_some());
        clear_user_pets();
        assert!(find("zz-test").is_none());
        assert!(find("owl").is_some_and(|p| p.builtin && p.width == 16));
    }

    #[test]
    fn the_preview_fits_the_width() {
        let theme = Theme::new(Depth::TrueColor);
        let owl = find("owl").unwrap();
        for width in [30, 60, 100] {
            for line in owl.preview(&theme, width) {
                assert!(
                    line.width() <= width.max(owl.width + 2) + 2,
                    "{width}: {}",
                    line.width()
                );
            }
        }
    }
}
