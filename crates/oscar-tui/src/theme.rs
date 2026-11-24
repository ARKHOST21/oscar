//! Colour themes, the same four as the website: Oscar (lavender wordmark,
//! mint accents, amber for questions — from the Oscar artwork), Tokyo Night,
//! Gruvbox and Catppuccin, in each theme's signature colours. Exact RGB on
//! truecolor terminals, the nearest xterm-256 shades elsewhere (background
//! included); nothing with `NO_COLOR`. `OSCAR_COLOR=truecolor|256|none`
//! overrides the detection.

use ratatui::style::{Color, Modifier, Style};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    None,
    Xterm256,
    TrueColor,
}

impl Depth {
    /// `NO_COLOR` wins; `OSCAR_COLOR` (`truecolor`, `256`, `none`) overrides;
    /// otherwise truecolor when the terminal says so. `COLORTERM` is not
    /// passed through SSH, so `TERM` and `TERM_PROGRAM` of terminals known
    /// to support 24-bit colour count too.
    pub fn detect() -> Self {
        let get = |name: &str| std::env::var(name).ok().map(|v| v.to_ascii_lowercase());
        Self::from_env(&get)
    }

    pub fn from_env(get: &dyn Fn(&str) -> Option<String>) -> Self {
        if get("NO_COLOR").is_some_and(|v| !v.is_empty()) {
            return Self::None;
        }
        match get("OSCAR_COLOR").as_deref().map(str::trim) {
            Some("none" | "off" | "0") => return Self::None,
            Some("256" | "xterm256" | "xterm-256") => return Self::Xterm256,
            Some("truecolor" | "24bit" | "24-bit") => return Self::TrueColor,
            _ => {}
        }
        if get("COLORTERM").is_some_and(|v| v == "truecolor" || v == "24bit") {
            return Self::TrueColor;
        }
        let term = get("TERM").unwrap_or_default();
        const TRUECOLOR_TERMS: [&str; 9] = [
            "xterm-kitty",
            "xterm-ghostty",
            "alacritty",
            "foot",
            "foot-extra",
            "wezterm",
            "contour",
            "rio",
            "xterm-direct",
        ];
        if term.contains("direct")
            || term.contains("truecolor")
            || term.contains("24bit")
            || TRUECOLOR_TERMS.contains(&term.as_str())
        {
            return Self::TrueColor;
        }
        const TRUECOLOR_PROGRAMS: [&str; 8] = [
            "iterm.app",
            "wezterm",
            "vscode",
            "ghostty",
            "hyper",
            "tabby",
            "warpterminal",
            "rio",
        ];
        if get("TERM_PROGRAM").is_some_and(|p| TRUECOLOR_PROGRAMS.contains(&p.as_str())) {
            return Self::TrueColor;
        }
        Self::Xterm256
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rgb(u8, u8, u8);

const fn hex(v: u32) -> Rgb {
    Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// One theme's colours, by role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Palette {
    background: Rgb,
    surface: Rgb,
    text: Rgb,
    /// The wordmark, Oscar's name, headings, the selection.
    heading: Rgb,
    /// The tagline, the user's label.
    accent: Rgb,
    /// Questions and approvals.
    warn: Rgb,
    muted: Rgb,
    ok: Rgb,
    bad: Rgb,
}

/// The themes, by name: the four built in, and skins of your own
/// (`$OSCAR_HOME/skins/<name>.toml`, see [`register_skin`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeName {
    #[default]
    Oscar,
    TokyoNight,
    Gruvbox,
    Catppuccin,
    /// Dark text on a light background, for light terminals.
    Light,
    /// A registered skin, by its place in the registry.
    Custom(u16),
}

/// Skins registered in this process: name and colours. Names are kept for
/// the life of the process (a handful, registered once each).
static SKINS: std::sync::RwLock<Vec<(&'static str, Palette)>> = std::sync::RwLock::new(Vec::new());

fn skins() -> std::sync::RwLockReadGuard<'static, Vec<(&'static str, Palette)>> {
    SKINS.read().unwrap_or_else(|e| e.into_inner())
}

/// The keys a skin file sets: the roles of a built-in theme.
pub const SKIN_KEYS: [&str; 9] = [
    "background",
    "surface",
    "text",
    "heading",
    "accent",
    "warn",
    "muted",
    "ok",
    "bad",
];

/// Register the skin `name` from the text of its file: `key = "#rrggbb"`
/// lines for the keys in [`SKIN_KEYS`], `#` comments, and `base = "<theme>"`
/// for the colours it leaves out (the Oscar theme by default). Registering
/// a name again replaces its colours. The theme it now is, or why the file
/// was not taken.
pub fn register_skin(name: &str, text: &str) -> Result<ThemeName, String> {
    let name = name.trim().to_ascii_lowercase();
    let valid = !name.is_empty()
        && name.len() <= 40
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !valid {
        return Err(format!(
            "skin `{name}`: a name of letters, digits, - and _ (up to 40)"
        ));
    }
    if ThemeName::builtin(&name).is_some() {
        return Err(format!(
            "skin `{name}`: that is the name of a built-in theme"
        ));
    }
    let palette = parse_skin(text).map_err(|e| format!("skin `{name}`: {e}"))?;
    let branding = parse_branding(text).map_err(|e| format!("skin `{name}`: {e}"))?;
    {
        let mut brands = BRANDS.write().unwrap_or_else(|e| e.into_inner());
        brands.retain(|(n, _)| *n != name);
        if branding != Branding::default() {
            let leaked: &'static str = Box::leak(name.clone().into_boxed_str());
            brands.push((leaked, branding));
        }
    }
    let mut all = SKINS.write().unwrap_or_else(|e| e.into_inner());
    if let Some(at) = all.iter().position(|(n, _)| *n == name) {
        all[at].1 = palette;
        return Ok(ThemeName::Custom(at as u16));
    }
    if all.len() >= u16::MAX as usize {
        return Err("too many skins".into());
    }
    let leaked: &'static str = Box::leak(name.into_boxed_str());
    all.push((leaked, palette));
    Ok(ThemeName::Custom((all.len() - 1) as u16))
}

/// The keys a skin file sets besides colours: the assistant's name in the
/// transcript (`name = "Ada"`) and the symbol after the labels
/// (`prompt = "❯"`).
pub const BRANDING_KEYS: [&str; 2] = ["name", "prompt"];

/// What a skin says about the assistant besides colours.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Branding {
    /// The assistant's name in the transcript (`oscar ›` by default).
    pub name: Option<&'static str>,
    /// The symbol after the labels (`›` by default).
    pub prompt: Option<&'static str>,
}

/// Skins' branding, by skin name.
static BRANDS: std::sync::RwLock<Vec<(&'static str, Branding)>> =
    std::sync::RwLock::new(Vec::new());

/// A skin file's `name` and `prompt`: plain text, one line, short.
fn parse_branding(text: &str) -> Result<Branding, String> {
    let mut out = Branding::default();
    for raw in text.lines() {
        let Some((key, value)) = raw.trim().split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        if !BRANDING_KEYS.contains(&key.as_str()) {
            continue;
        }
        let value = value.trim();
        let value = match value.strip_prefix('"') {
            Some(rest) => rest.split_once('"').map(|(v, _)| v).unwrap_or(rest),
            None => value.split('#').next().unwrap_or("").trim(),
        };
        let value = value.trim();
        let (limit, what) = if key == "name" {
            (24, "a name")
        } else {
            (4, "a prompt symbol")
        };
        if value.is_empty()
            || value.chars().count() > limit
            || value
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        {
            return Err(format!(
                "`{key}` must be {what} of 1 to {limit} visible characters"
            ));
        }
        let leaked: &'static str = Box::leak(value.to_string().into_boxed_str());
        if key == "name" {
            out.name = Some(leaked);
        } else {
            out.prompt = Some(leaked);
        }
    }
    Ok(out)
}

/// A skin file's colours (see [`register_skin`]).
fn parse_skin(text: &str) -> Result<Palette, String> {
    let mut values: Vec<(String, String)> = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("line {}: expected `key = \"#rrggbb\"`", n + 1))?;
        let key = key.trim().to_ascii_lowercase();
        // A value in quotes; a comment may follow it.
        let value = value.trim();
        let value = match value.strip_prefix('"') {
            Some(rest) => rest
                .split_once('"')
                .map(|(v, _)| v)
                .ok_or_else(|| format!("line {}: the value has no closing quote", n + 1))?,
            None => value.split('#').next().unwrap_or("").trim(),
        };
        // The branding keys are read by `parse_branding`.
        if BRANDING_KEYS.contains(&key.as_str()) {
            continue;
        }
        if key != "base" && !SKIN_KEYS.contains(&key.as_str()) {
            return Err(format!(
                "line {}: unknown key `{key}` (known: base, {}, {})",
                n + 1,
                SKIN_KEYS.join(", "),
                BRANDING_KEYS.join(", ")
            ));
        }
        values.push((key, value.trim().to_string()));
    }
    let base = match values.iter().find(|(k, _)| k == "base") {
        Some((_, b)) => ThemeName::builtin(b).ok_or_else(|| {
            format!(
                "base `{b}` is not a built-in theme ({})",
                ThemeName::ALL.map(|t| t.id()).join(", ")
            )
        })?,
        None => ThemeName::Oscar,
    };
    let mut p = base.palette();
    for (key, value) in values.iter().filter(|(k, _)| k != "base") {
        let colour = parse_hex(value)
            .ok_or_else(|| format!("`{key}` must be a colour like \"#1e1e2e\" (got `{value}`)"))?;
        let slot = match key.as_str() {
            "background" => &mut p.background,
            "surface" => &mut p.surface,
            "text" => &mut p.text,
            "heading" => &mut p.heading,
            "accent" => &mut p.accent,
            "warn" => &mut p.warn,
            "muted" => &mut p.muted,
            "ok" => &mut p.ok,
            _ => &mut p.bad,
        };
        *slot = colour;
    }
    Ok(p)
}

fn parse_hex(value: &str) -> Option<Rgb> {
    let digits = value.trim().trim_start_matches('#');
    if digits.len() != 6 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, 16).ok().map(hex)
}

impl ThemeName {
    /// The built-in themes.
    pub const ALL: [ThemeName; 5] = [
        ThemeName::Oscar,
        ThemeName::TokyoNight,
        ThemeName::Gruvbox,
        ThemeName::Catppuccin,
        ThemeName::Light,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Oscar => "oscar",
            Self::TokyoNight => "tokyo-night",
            Self::Gruvbox => "gruvbox",
            Self::Catppuccin => "catppuccin",
            Self::Light => "light",
            Self::Custom(at) => skins().get(at as usize).map(|(n, _)| *n).unwrap_or("oscar"),
        }
    }

    /// A built-in theme by one of its names.
    fn builtin(value: &str) -> Option<Self> {
        let v = value.trim().to_ascii_lowercase().replace(['_', ' '], "-");
        match v.as_str() {
            "" | "oscar" | "default" => Some(Self::Oscar),
            "tokyo-night" | "tokyonight" | "tokyo" => Some(Self::TokyoNight),
            "gruvbox" => Some(Self::Gruvbox),
            "catppuccin" | "mocha" | "catppuccin-mocha" => Some(Self::Catppuccin),
            "light" | "oscar-light" | "day" => Some(Self::Light),
            _ => None,
        }
    }

    /// A theme by name: a built-in one, or a registered skin.
    pub fn parse(value: &str) -> Option<Self> {
        if let Some(found) = Self::builtin(value) {
            return Some(found);
        }
        let v = value.trim().to_ascii_lowercase();
        skins()
            .iter()
            .position(|(n, _)| *n == v)
            .map(|at| Self::Custom(at as u16))
    }

    /// Every theme's name: the built-in ones, then the registered skins.
    pub fn ids() -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Self::ALL.iter().map(|t| t.id()).collect();
        out.extend(skins().iter().map(|(n, _)| *n));
        out
    }

    /// Whether this is a skin of the user's own.
    pub fn is_skin(self) -> bool {
        matches!(self, Self::Custom(_))
    }

    fn palette(self) -> Palette {
        match self {
            Self::Custom(at) => skins()
                .get(at as usize)
                .map(|(_, p)| *p)
                .unwrap_or_else(|| Self::Oscar.palette()),
            Self::Oscar => Palette {
                background: hex(0x13141c),
                surface: hex(0x1f2230),
                text: hex(0xc0caf5),
                heading: hex(0xc5cbf6),
                accent: hex(0x6ed6c0),
                warn: hex(0xe8a848),
                muted: hex(0x8b93b8),
                ok: hex(0x6ed6c0),
                bad: hex(0xeb6f6f),
            },
            // Each theme's signature colours: Tokyo Night's blue and magenta,
            // Gruvbox's orange, aqua and yellow on its warm dark background,
            // Catppuccin Mocha's mauve, blue and peach.
            Self::TokyoNight => Palette {
                background: hex(0x1a1b26),
                surface: hex(0x24283b),
                text: hex(0xc0caf5),
                heading: hex(0x7aa2f7),
                accent: hex(0xbb9af7),
                warn: hex(0xe0af68),
                muted: hex(0x8b93b8),
                ok: hex(0x9ece6a),
                bad: hex(0xf7768e),
            },
            Self::Gruvbox => Palette {
                background: hex(0x282828),
                surface: hex(0x3c3836),
                text: hex(0xebdbb2),
                heading: hex(0xfe8019),
                accent: hex(0x8ec07c),
                warn: hex(0xfabd2f),
                muted: hex(0xa89984),
                ok: hex(0xb8bb26),
                bad: hex(0xfb4934),
            },
            // Oscar's colours, darkened to read on a light background.
            Self::Light => Palette {
                background: hex(0xf7f7fb),
                surface: hex(0xe8e9f2),
                text: hex(0x1f2230),
                heading: hex(0x4b44b8),
                accent: hex(0x0b7d68),
                warn: hex(0x9a5b00),
                muted: hex(0x5f6585),
                ok: hex(0x1c7c45),
                bad: hex(0xb3261e),
            },
            Self::Catppuccin => Palette {
                background: hex(0x1e1e2e),
                surface: hex(0x313244),
                text: hex(0xcdd6f4),
                heading: hex(0xcba6f7),
                accent: hex(0x89b4fa),
                warn: hex(0xfab387),
                muted: hex(0x9399b2),
                ok: hex(0xa6e3a1),
                bad: hex(0xf38ba8),
            },
        }
    }
}

impl ThemeName {
    /// The skin's branding (the built-in themes have none).
    pub fn branding(self) -> Branding {
        let Self::Custom(_) = self else {
            return Branding::default();
        };
        let name = self.id();
        BRANDS
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, b)| *b)
            .unwrap_or_default()
    }

    /// Whether the theme is meant for a light background.
    pub fn is_light(self) -> bool {
        let Rgb(r, g, b) = self.palette().background;
        luminance(r, g, b) > 0.5
    }
}

/// Relative brightness of a colour, 0 (black) to 1 (white).
fn luminance(r: u8, g: u8, b: u8) -> f32 {
    (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32) / 255.0
}

/// The terminal's background from its answer to an OSC 11 query
/// (`ESC ] 11 ; rgb:RRRR/GGGG/BBBB` and BEL or ST): whether it is light.
pub fn background_is_light(answer: &str) -> Option<bool> {
    let start = answer.find("]11;")? + 4;
    let rest = &answer[start..];
    let rest = rest
        .strip_prefix("rgba:")
        .or_else(|| rest.strip_prefix("rgb:"))?;
    let end = rest
        .find(|c: char| !(c.is_ascii_hexdigit() || c == '/'))
        .unwrap_or(rest.len());
    let parts: Vec<&str> = rest[..end].split('/').collect();
    if parts.len() < 3 {
        return None;
    }
    // Each part is 1 to 4 hex digits; its first two say enough.
    let channel = |p: &str| -> Option<u8> {
        if p.is_empty() || p.len() > 4 {
            return None;
        }
        let v = u32::from_str_radix(p, 16).ok()?;
        let max = (1u32 << (4 * p.len())) - 1;
        Some((v * 255 / max) as u8)
    };
    let (r, g, b) = (channel(parts[0])?, channel(parts[1])?, channel(parts[2])?);
    Some(luminance(r, g, b) > 0.5)
}

/// The background from `COLORFGBG` (`15;0`: light text on black), which
/// some terminals set: whether it is light.
pub fn colorfgbg_is_light(value: &str) -> Option<bool> {
    let bg: u8 = value.rsplit(';').next()?.trim().parse().ok()?;
    Some(matches!(bg, 7 | 9..=15))
}

/// A colour's job, for surfaces that draw their own text (the line chat).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Heading,
    Accent,
    Warn,
    Muted,
    Ok,
    Bad,
}

impl ThemeName {
    /// The RGB colour for `role` in this theme.
    pub fn rgb(self, role: Role) -> (u8, u8, u8) {
        let p = self.palette();
        let c = match role {
            Role::Heading => p.heading,
            Role::Accent => p.accent,
            Role::Warn => p.warn,
            Role::Muted => p.muted,
            Role::Ok => p.ok,
            Role::Bad => p.bad,
        };
        (c.0, c.1, c.2)
    }
}

/// The nearest xterm-256 colour index for an RGB colour.
pub fn xterm256_of(rgb: (u8, u8, u8)) -> u8 {
    xterm256(Rgb(rgb.0, rgb.1, rgb.2))
}

/// The nearest xterm-256 colour (the 6×6×6 cube or the grey ramp).
fn xterm256(c: Rgb) -> u8 {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let nearest = |v: u8| {
        LEVELS
            .iter()
            .enumerate()
            .min_by_key(|(_, l)| (v as i32 - **l as i32).abs())
            .map(|(i, _)| i)
            .unwrap_or(0)
    };
    let (r, g, b) = (nearest(c.0), nearest(c.1), nearest(c.2));
    let cube = Rgb(LEVELS[r], LEVELS[g], LEVELS[b]);
    let cube_index = 16 + 36 * r as u8 + 6 * g as u8 + b as u8;
    let grey = ((c.0 as u32 + c.1 as u32 + c.2 as u32) / 3) as i32;
    let grey_step = ((grey - 8).max(0) / 10).min(23);
    let grey_value = 8 + grey_step * 10;
    let dist = |a: Rgb, (r, g, b): (i32, i32, i32)| {
        (a.0 as i32 - r).pow(2) + (a.1 as i32 - g).pow(2) + (a.2 as i32 - b).pow(2)
    };
    let cube_d = dist(c, (cube.0 as i32, cube.1 as i32, cube.2 as i32));
    let grey_d = dist(c, (grey_value, grey_value, grey_value));
    if grey_d < cube_d {
        232 + grey_step as u8
    } else {
        cube_index
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    depth: Depth,
    name: ThemeName,
}

impl Theme {
    /// The Oscar theme.
    pub fn new(depth: Depth) -> Self {
        Self::named(depth, ThemeName::Oscar)
    }

    pub fn named(depth: Depth, name: ThemeName) -> Self {
        Self { depth, name }
    }

    pub fn name(&self) -> ThemeName {
        self.name
    }

    /// The label before the user's messages (`you › `; a skin's prompt
    /// symbol replaces `›`).
    pub fn user_label(&self) -> String {
        format!("you {} ", self.name.branding().prompt.unwrap_or("›"))
    }

    /// The label before the assistant's replies (`oscar › `; a skin may
    /// give it another name and symbol).
    pub fn agent_label(&self) -> String {
        let b = self.name.branding();
        format!(
            "{} {} ",
            b.name
                .map(str::to_lowercase)
                .unwrap_or_else(|| "oscar".into()),
            b.prompt.unwrap_or("›")
        )
    }

    fn color(&self, c: Rgb) -> Option<Color> {
        match self.depth {
            Depth::None => None,
            Depth::Xterm256 => Some(Color::Indexed(xterm256(c))),
            Depth::TrueColor => Some(Color::Rgb(c.0, c.1, c.2)),
        }
    }

    /// A colour of an image as this terminal shows it (`None` without
    /// colour).
    pub fn paint(&self, (r, g, b): (u8, u8, u8)) -> Option<Color> {
        self.color(Rgb(r, g, b))
    }

    fn fg(&self, c: Rgb) -> Style {
        match self.color(c) {
            Some(color) => Style::default().fg(color),
            None => Style::default(),
        }
    }

    /// The whole screen: the theme's background and text (the nearest
    /// shades on 256-colour terminals); nothing with `NO_COLOR`.
    pub fn base(&self) -> Style {
        let p = self.name.palette();
        match (self.color(p.background), self.color(p.text)) {
            (Some(bg), Some(fg)) => Style::default().bg(bg).fg(fg),
            _ => Style::default(),
        }
    }

    /// Raised boxes (approval, questions, the palette).
    pub fn surface(&self) -> Style {
        let p = self.name.palette();
        match (self.color(p.surface), self.color(p.text)) {
            (Some(bg), Some(fg)) => Style::default().bg(bg).fg(fg),
            _ => Style::default(),
        }
    }

    pub fn brand(&self) -> Style {
        self.fg(self.name.palette().heading)
            .add_modifier(Modifier::BOLD)
    }
    pub fn you(&self) -> Style {
        self.fg(self.name.palette().accent)
            .add_modifier(Modifier::BOLD)
    }
    pub fn oscar(&self) -> Style {
        self.brand()
    }
    pub fn tagline(&self) -> Style {
        self.fg(self.name.palette().accent)
    }
    pub fn muted(&self) -> Style {
        self.fg(self.name.palette().muted)
    }
    pub fn ask(&self) -> Style {
        self.fg(self.name.palette().warn)
            .add_modifier(Modifier::BOLD)
    }
    pub fn bad(&self) -> Style {
        self.fg(self.name.palette().bad)
    }
    pub fn ok(&self) -> Style {
        self.fg(self.name.palette().ok)
    }
    /// Markdown headings.
    pub fn heading(&self) -> Style {
        self.fg(self.name.palette().heading)
            .add_modifier(Modifier::BOLD)
    }
    /// Block quotes.
    pub fn quote(&self) -> Style {
        self.muted().add_modifier(Modifier::ITALIC)
    }
    /// `inline code`.
    pub fn code_inline(&self) -> Style {
        self.fg(self.name.palette().accent)
    }
    /// Code blocks: the raised background, the theme's text.
    pub fn code_block(&self) -> Style {
        self.surface()
    }
    /// The language label above a code block.
    pub fn code_label(&self) -> Style {
        match self.depth {
            Depth::None => Style::default().add_modifier(Modifier::REVERSED),
            _ => self.surface().patch(self.muted()),
        }
    }
    /// Links.
    pub fn link(&self) -> Style {
        self.fg(self.name.palette().accent)
            .add_modifier(Modifier::UNDERLINED)
    }
    /// Lines a file change added.
    pub fn added(&self) -> Style {
        self.fg(self.name.palette().ok)
    }
    /// Lines a file change removed.
    pub fn removed(&self) -> Style {
        self.fg(self.name.palette().bad)
    }
    pub fn selected(&self) -> Style {
        match self.depth {
            Depth::None => Style::default().add_modifier(Modifier::REVERSED),
            _ => self
                .fg(self.name.palette().heading)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_aliases_parse() {
        for t in ThemeName::ALL {
            assert_eq!(ThemeName::parse(t.id()), Some(t));
        }
        assert_eq!(ThemeName::parse("Tokyo Night"), Some(ThemeName::TokyoNight));
        assert_eq!(ThemeName::parse("mocha"), Some(ThemeName::Catppuccin));
        assert_eq!(ThemeName::parse("solarized"), None);
    }

    #[test]
    fn the_light_theme_is_light_and_the_others_dark() {
        assert_eq!(ThemeName::parse("light"), Some(ThemeName::Light));
        assert_eq!(ThemeName::parse("day"), Some(ThemeName::Light));
        assert!(ThemeName::Light.is_light());
        for t in [
            ThemeName::Oscar,
            ThemeName::TokyoNight,
            ThemeName::Gruvbox,
            ThemeName::Catppuccin,
        ] {
            assert!(!t.is_light(), "{}", t.id());
        }
    }

    #[test]
    fn the_terminal_background_is_read_from_its_answer() {
        assert_eq!(
            background_is_light("\u{1b}]11;rgb:ffff/ffff/ffff\u{7}"),
            Some(true)
        );
        assert_eq!(
            background_is_light("\u{1b}]11;rgb:1e1e/1e1e/2e2e\u{1b}\\"),
            Some(false)
        );
        assert_eq!(background_is_light("\u{1b}]11;rgb:f/f/e\u{7}"), Some(true));
        assert_eq!(background_is_light("garbage"), None);
        assert_eq!(background_is_light("\u{1b}]11;rgb:zz/00\u{7}"), None);
        assert_eq!(colorfgbg_is_light("15;0"), Some(false));
        assert_eq!(colorfgbg_is_light("0;default;15"), Some(true));
        assert_eq!(colorfgbg_is_light("0;7"), Some(true));
        assert_eq!(colorfgbg_is_light("nonsense"), None);
    }

    #[test]
    fn a_skin_may_name_the_assistant_and_its_prompt_symbol() {
        let skin = register_skin(
            "branded-test",
            "base = \"light\"\nname = \"Ada\"\nprompt = \"❯\"\naccent = \"#112233\"\n",
        )
        .unwrap();
        let theme = Theme::named(Depth::TrueColor, skin);
        assert_eq!(theme.agent_label(), "ada ❯ ");
        assert_eq!(theme.user_label(), "you ❯ ");
        assert!(skin.is_light(), "its base is the light theme");
        let plain = Theme::named(Depth::TrueColor, ThemeName::Oscar);
        assert_eq!(plain.agent_label(), "oscar › ");
        assert!(register_skin("bad-brand", "name = \"\u{202e}evil\"\n").is_err());
        assert!(register_skin("long-brand", &format!("name = \"{}\"\n", "x".repeat(40))).is_err());
        // Registering again without branding drops it.
        let skin = register_skin("branded-test", "accent = \"#112233\"\n").unwrap();
        assert_eq!(skin.branding(), Branding::default());
    }

    #[test]
    fn the_oscar_theme_keeps_its_256_colour_shades() {
        // The values the TUI used before themes existed.
        assert_eq!(xterm256(hex(0xc5cbf6)), 189);
        assert_eq!(xterm256(hex(0x6ed6c0)), 79);
        assert_eq!(xterm256(hex(0xe8a848)), 179);
    }

    #[test]
    fn the_background_is_painted_whenever_there_is_colour() {
        let t = Theme::named(Depth::TrueColor, ThemeName::Gruvbox);
        assert_eq!(t.base().bg, Some(Color::Rgb(0x28, 0x28, 0x28)));
        assert_eq!(
            Theme::named(Depth::Xterm256, ThemeName::Gruvbox).base().bg,
            Some(Color::Indexed(xterm256(hex(0x282828))))
        );
        assert_eq!(Theme::new(Depth::None).base().bg, None);
    }

    #[test]
    fn skins_of_your_own_take_the_theme_keys_and_a_base() {
        let skin = register_skin(
            "Night-Owl",
            "# my colours\nbase = \"gruvbox\"\nheading = \"#82aaff\"  # blue\naccent = 'x'\n",
        );
        assert!(
            skin.unwrap_err().contains("accent"),
            "a bad colour is refused"
        );
        let skin = register_skin(
            "night-owl",
            "base = \"gruvbox\"\nheading = \"#82aaff\" # blue\nbad = \"ff5874\"\n",
        )
        .unwrap();
        assert!(skin.is_skin());
        assert_eq!(skin.id(), "night-owl");
        assert_eq!(ThemeName::parse("Night-Owl"), Some(skin));
        assert!(ThemeName::ids().contains(&"night-owl"));
        assert_eq!(skin.rgb(Role::Heading), (0x82, 0xaa, 0xff));
        assert_eq!(skin.rgb(Role::Bad), (0xff, 0x58, 0x74));
        // What it leaves out comes from its base.
        assert_eq!(skin.rgb(Role::Ok), ThemeName::Gruvbox.rgb(Role::Ok));
        let t = Theme::named(Depth::TrueColor, skin);
        assert_eq!(t.base().bg, Some(Color::Rgb(0x28, 0x28, 0x28)));
        // Registered again: the same theme, new colours.
        let again = register_skin("night-owl", "heading = \"#000000\"").unwrap();
        assert_eq!(again, skin);
        assert_eq!(skin.rgb(Role::Heading), (0, 0, 0));
        assert!(register_skin("gruvbox", "").is_err(), "a built-in name");
        assert!(register_skin("a b", "").is_err());
        assert!(register_skin("x", "colour = \"#000000\"").is_err());
        assert!(register_skin("y", "base = \"solarized\"").is_err());
    }

    #[test]
    fn gruvbox_is_orange() {
        assert_eq!(ThemeName::Gruvbox.rgb(Role::Heading), (0xfe, 0x80, 0x19));
    }

    #[test]
    fn truecolor_is_detected_without_colorterm() {
        fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.to_string())
            }
        }
        assert_eq!(
            Depth::from_env(&env(&[("TERM", "xterm-ghostty")])),
            Depth::TrueColor
        );
        assert_eq!(
            Depth::from_env(&env(&[("TERM_PROGRAM", "wezterm")])),
            Depth::TrueColor
        );
        assert_eq!(
            Depth::from_env(&env(&[("TERM", "xterm-256color")])),
            Depth::Xterm256
        );
        assert_eq!(
            Depth::from_env(&env(&[
                ("TERM", "xterm-256color"),
                ("OSCAR_COLOR", "truecolor")
            ])),
            Depth::TrueColor
        );
        assert_eq!(
            Depth::from_env(&env(&[("TERM", "xterm-kitty"), ("NO_COLOR", "1")])),
            Depth::None
        );
    }
}
