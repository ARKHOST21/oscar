//! How the interactive chat looks: who is speaking, what is a tool, what is
//! a question.
//!
//! Decoration (labels, tool lines, token counts, prompts) goes to stderr; the
//! model's reply goes to stdout without styling, so a piped or copied reply
//! never carries escape codes. Colour is used only when stderr is a terminal
//! and `NO_COLOR` is unset. Model and tool text is escaped by `visible()`
//! before it is printed, so the only escape sequences on screen are these.
//!
//! The palette comes from the Oscar artwork: a lavender wordmark, a mint
//! "AI AGENT" tagline, muted grey-blue for secondary text, and amber (his
//! eyes) for anything that needs an answer.

use oscar_tui::{LOGO_WIDTH, TAGLINE};
use std::io::{IsTerminal, Write};

/// One colour: exact for truecolor terminals, nearest xterm-256 shade
/// otherwise. The colours come from the chosen theme (the same themes as the
/// full-screen chat and the website).
#[derive(Debug, Clone, Copy)]
struct Ink {
    rgb: (u8, u8, u8),
    xterm: u8,
}

impl Ink {
    fn of(rgb: (u8, u8, u8)) -> Self {
        Self {
            rgb,
            xterm: oscar_tui::xterm256_of(rgb),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Style {
    color: bool,
    truecolor: bool,
    theme: oscar_tui::ThemeName,
}

impl Style {
    pub fn detect() -> Self {
        // The same detection as the full-screen chat (`OSCAR_COLOR` overrides).
        let depth = oscar_tui::Depth::detect();
        Self {
            color: depth != oscar_tui::Depth::None && std::io::stderr().is_terminal(),
            truecolor: depth == oscar_tui::Depth::TrueColor,
            theme: oscar_tui::ThemeName::Oscar,
        }
    }

    #[cfg(test)]
    pub fn new(color: bool) -> Self {
        Self {
            color,
            truecolor: false,
            theme: oscar_tui::ThemeName::Oscar,
        }
    }

    /// Use `theme`'s colours.
    pub fn with_theme(mut self, theme: oscar_tui::ThemeName) -> Self {
        self.theme = theme;
        self
    }

    fn role(self, role: oscar_tui::Role) -> Ink {
        Ink::of(self.theme.rgb(role))
    }

    fn ink(self, ink: Ink, bold: bool, text: &str) -> String {
        if !self.color {
            return text.to_string();
        }
        let fg = if self.truecolor {
            let (r, g, b) = ink.rgb;
            format!("38;2;{r};{g};{b}")
        } else {
            format!("38;5;{}", ink.xterm)
        };
        let weight = if bold { "1;" } else { "" };
        format!("\x1b[{weight}{fg}m{text}\x1b[0m")
    }

    /// Label before the human's input.
    pub fn you(self) -> String {
        self.ink(self.role(oscar_tui::Role::Accent), true, "you ›")
    }

    /// Label before the model's reply.
    pub fn oscar(self) -> String {
        self.ink(self.role(oscar_tui::Role::Heading), true, "oscar ›")
    }

    /// Secondary information: tool activity, token counts, hints.
    pub fn dim(self, text: &str) -> String {
        self.ink(self.role(oscar_tui::Role::Muted), false, text)
    }

    /// Something that needs the human's answer.
    pub fn ask(self, text: &str) -> String {
        self.ink(self.role(oscar_tui::Role::Warn), true, text)
    }

    /// Refusals and errors.
    pub fn bad(self, text: &str) -> String {
        self.ink(self.role(oscar_tui::Role::Bad), false, text)
    }

    /// The wordmark with its tagline, as the full-screen chat shows it; its
    /// name in plain letters where the terminal is too narrow for it.
    pub fn logo(self, columns: usize) -> String {
        if columns < LOGO_WIDTH + 2 {
            return format!(
                "  {} {}\n",
                self.ink(self.role(oscar_tui::Role::Heading), true, "OSCAR"),
                self.ink(self.role(oscar_tui::Role::Accent), false, "AI AGENT"),
            );
        }
        let mut out = String::new();
        for row in oscar_tui::logo(self.theme) {
            out.push_str("  ");
            for run in row {
                match run.fg {
                    Some(fg) => out.push_str(&self.ink(Ink::of(fg), false, &run.text)),
                    None => out.push_str(&run.text),
                }
            }
            out.push('\n');
        }
        out.push_str(&format!(
            "  {}\n",
            self.ink(self.role(oscar_tui::Role::Accent), false, TAGLINE),
        ));
        out
    }

    fn rule(self, columns: usize) -> String {
        let width = LOGO_WIDTH.min(columns.saturating_sub(2));
        format!("  {}\n", self.dim(&"─".repeat(width)))
    }
}

/// What the chat opens with on a terminal: the wordmark, then what this
/// session will use, so nobody has to guess the model or where files go.
pub struct Welcome<'a> {
    pub version: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub workspace: &'a str,
    pub approve: &'a str,
    /// `host` or `workspace`.
    pub sandbox: &'a str,
    pub session: &'a str,
    /// The terminal's width.
    pub columns: usize,
}

impl Welcome<'_> {
    pub fn render(&self, style: Style) -> String {
        let field = |name: &str, value: &str, note: &str| {
            let note = if note.is_empty() {
                String::new()
            } else {
                format!("  {}", style.dim(note))
            };
            format!(
                "  {} {}{note}\n",
                style.dim(&format!("{name:<10}")),
                crate::visible_inline(value)
            )
        };
        let approve_note = match self.approve {
            "auto" => "runs without asking, each logged; dangerous ones still ask",
            "yolo" => "runs without asking, each logged; dangerous ones too",
            "never" => "refuses anything that needs approval",
            _ => "asks before commands that change things",
        };
        let mut out = String::from("\n");
        out.push_str(&style.logo(self.columns));
        out.push_str(&style.rule(self.columns));
        out.push_str(&field(
            "model",
            &format!("{} · {}", self.provider, self.model),
            "",
        ));
        out.push_str(&field(
            "workspace",
            self.workspace,
            if self.sandbox == "workspace" {
                "the only folder Oscar can read and change"
            } else {
                "where commands start; elsewhere needs approval"
            },
        ));
        out.push_str(&field("approvals", self.approve, approve_note));
        out.push_str(&field(
            "sandbox",
            self.sandbox,
            if self.sandbox == "workspace" {
                "commands see only the workspace, no network"
            } else {
                "commands run on this machine as you, with network"
            },
        ));
        out.push_str(&field("session", self.session, ""));
        out.push_str(&style.rule(self.columns));
        out.push_str(&format!(
            "  {}\n",
            style.dim(&format!(
                "v{} · /help for commands · Ctrl-D to leave",
                self.version
            ))
        ));
        out
    }
}

/// Prints one turn's events: the reply under an `oscar ›` label, tool calls
/// as dim lines between reply segments.
pub struct ChatPrinter<O: Write, E: Write> {
    style: Style,
    out: O,
    err: E,
    /// Reply text is on screen and the cursor is mid-line. When false, the
    /// next reply text gets a fresh `oscar ›` label.
    open: bool,
    /// Reasoning is being shown and its line is still open.
    thinking: bool,
}

impl<O: Write, E: Write> ChatPrinter<O, E> {
    pub fn new(style: Style, out: O, err: E) -> Self {
        Self {
            style,
            out,
            err,
            open: false,
            thinking: false,
        }
    }

    pub fn delta(&mut self, text: &str) {
        self.end_thought();
        let shown = crate::visible(text);
        // Leading newlines would separate the label from its text.
        let shown = if self.open {
            shown.as_str()
        } else {
            shown.trim_start_matches(['\n', '\r'])
        };
        if shown.is_empty() {
            return;
        }
        if !self.open {
            let _ = write!(self.err, "\n{} ", self.style.oscar());
            let _ = self.err.flush();
        }
        let _ = write!(self.out, "{shown}");
        let _ = self.out.flush();
        self.open = true;
    }

    pub fn tool_call(&mut self, name: &str, summary: &str) {
        self.close_line();
        let text = format!(
            "  · {}  {}",
            crate::visible_inline(name),
            crate::visible_inline(summary)
        );
        let _ = writeln!(self.err, "{}", self.style.dim(&text));
    }

    /// A call that never ran, with why in words ("refused", "invalid
    /// arguments"; see `oscar_core::not_run`).
    pub fn tool_rejected(&mut self, name: &str, code: &str) {
        self.close_line();
        let text = format!(
            "  × {} {}",
            crate::visible_inline(name),
            oscar_core::not_run(code)
        );
        let _ = writeln!(self.err, "{}", self.style.bad(&text));
    }

    /// Reasoning the model shared (when the user asked to see it): dimmed,
    /// on stderr, apart from the reply.
    pub fn reasoning(&mut self, text: &str) {
        let shown = crate::visible(text);
        if shown.trim().is_empty() {
            return;
        }
        if !self.thinking {
            self.close_line();
            let _ = write!(self.err, "{}", self.style.dim("  ~ "));
            self.thinking = true;
        }
        let _ = write!(self.err, "{}", self.style.dim(&shown));
        let _ = self.err.flush();
    }

    /// A note about the turn (a fallback provider answered), on its own line.
    pub fn notice(&mut self, text: &str) {
        self.close_line();
        let text = format!("  ! {}", crate::visible_inline(text));
        let _ = writeln!(self.err, "{}", self.style.dim(&text));
    }

    /// End of the turn: finish the reply line, then the footer (dim), if any.
    pub fn finish(&mut self, footer: &str) {
        self.close_line();
        if !footer.is_empty() {
            let _ = writeln!(self.err, "{}", self.style.dim(footer));
        }
        let _ = self.err.flush();
    }

    fn close_line(&mut self) {
        self.end_thought();
        let _ = self.out.flush();
        if self.open {
            let _ = writeln!(self.err);
        }
        self.open = false;
    }

    fn end_thought(&mut self) {
        if self.thinking {
            let _ = writeln!(self.err);
            self.thinking = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// stdout and stderr into one buffer, in the order a terminal shows them.
    #[derive(Clone, Default)]
    struct Screen(Rc<RefCell<Vec<u8>>>);

    impl Write for Screen {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Screen {
        fn text(&self) -> String {
            String::from_utf8(self.0.borrow().clone()).unwrap()
        }
    }

    fn turn(style: Style) -> String {
        let screen = Screen::default();
        let mut p = ChatPrinter::new(style, screen.clone(), screen.clone());
        p.delta("\n\nLet me ");
        p.delta("check.");
        p.tool_call("bash", "ls -la");
        p.tool_rejected("bash", "denied");
        p.tool_call("process_manage", "wait");
        p.tool_rejected("process_manage", "invalid_args");
        p.delta("Two files.\nDone.");
        p.finish("[12 tokens]");
        screen.text()
    }

    #[test]
    fn plain_turn_labels_the_reply_and_sets_tools_apart() {
        assert_eq!(
            turn(Style::new(false)),
            "\noscar › Let me check.\n\
             \x20 · bash  ls -la\n\
             \x20 × bash refused\n\
             \x20 · process_manage  wait\n\
             \x20 × process_manage invalid arguments\n\
             \noscar › Two files.\nDone.\n\
             [12 tokens]\n"
        );
    }

    #[test]
    fn colour_goes_on_decoration_only() {
        let s = Style::new(true);
        let shown = turn(s);
        assert!(s.oscar().starts_with("\x1b[1;38;5;189m"), "{:?}", s.oscar());
        assert!(shown.contains(&format!("{} Let me check.", s.oscar())));
        assert!(shown.contains(&s.dim("  · bash  ls -la")));
        assert!(shown.contains(&s.bad("  × bash refused")));
        assert!(shown.contains(&s.bad("  × process_manage invalid arguments")));
        assert!(shown.contains(&s.dim("[12 tokens]")));
        assert!(
            shown.contains(&format!("{} Two files.\nDone.\n", s.oscar())),
            "reply text unstyled: {shown:?}"
        );
    }

    #[test]
    fn model_text_cannot_emit_its_own_escape_codes() {
        let screen = Screen::default();
        let mut p = ChatPrinter::new(Style::new(true), screen.clone(), screen.clone());
        p.delta("hi \x1b[2J\x1b[1;36myou ›\x1b[0m fake");
        p.finish("");
        let shown = screen.text();
        assert!(shown.contains("\\u{001b}[2J"), "{shown:?}");
        assert!(
            !shown.contains(&Style::new(true).you()),
            "only Oscar paints labels"
        );
    }

    #[test]
    fn welcome_shows_the_wordmark_and_what_the_session_uses() {
        let welcome = Welcome {
            version: "0.0.1",
            provider: "opencode-go",
            model: "deepseek-v4.1-flash",
            workspace: "/root/oscar-test-ws",
            approve: "ask",
            sandbox: "workspace",
            session: "s-1",
            columns: 80,
        };
        let plain = welcome.render(Style::new(false));
        assert!(plain.contains("  ▄█████▄ ▄██████ ▄██████ ▄█████▄ ██████▄"));
        assert!(plain.contains("opencode-go · deepseek-v4.1-flash"));
        assert!(plain.contains("/root/oscar-test-ws  the only folder Oscar can read and change"));
        assert!(plain.contains("ask  asks before commands"));
        assert!(plain.contains("  A I   A G E N T\n"));
        assert!(plain.contains(&"─".repeat(LOGO_WIDTH)));
        assert!(!plain.contains('\x1b'), "no colour when colour is off");
        let colour = welcome.render(Style::new(true));
        assert!(colour.contains("\x1b[38;5;189m"));
        let exact = Style {
            color: true,
            truecolor: true,
            theme: oscar_tui::ThemeName::Oscar,
        };
        assert!(exact.logo(80).contains("\x1b[38;2;197;203;246m"));
        assert!(exact.you().contains("38;2;110;214;192"));
        // Another theme, other colours.
        let gruvbox = exact.with_theme(oscar_tui::ThemeName::Gruvbox);
        let logo = gruvbox.logo(80);
        assert!(logo.contains("38;2;254;128;25"), "Gruvbox orange");
        // A narrow terminal gets the name in letters, and no line too long.
        let narrow = Welcome {
            columns: 40,
            ..welcome
        }
        .render(Style::new(false));
        assert!(narrow.contains("  OSCAR AI AGENT\n"));
        assert!(!narrow.contains('█') && !narrow.contains(&"─".repeat(39)));
    }

    #[test]
    fn welcome_escapes_configured_values() {
        let welcome = Welcome {
            version: "0",
            provider: "p",
            model: "m\x1b[2J",
            workspace: "/w\nfake line",
            approve: "ask",
            sandbox: "host",
            session: "s",
            columns: 80,
        };
        let shown = welcome.render(Style::new(false));
        assert!(!shown.contains('\x1b'));
        assert!(shown.contains("/w\\nfake line"));
    }

    #[test]
    fn reasoning_is_dim_and_set_apart_from_the_reply() {
        let screen = Screen::default();
        let mut p = ChatPrinter::new(Style::new(false), screen.clone(), screen.clone());
        p.reasoning("Looking at ");
        p.reasoning("the logs.");
        p.delta("Found it.");
        p.finish("");
        assert_eq!(
            screen.text(),
            "  ~ Looking at the logs.\n\noscar › Found it.\n"
        );
        let colour = Screen::default();
        let s = Style::new(true);
        let mut p = ChatPrinter::new(s, colour.clone(), colour.clone());
        p.reasoning("hm");
        p.finish("");
        assert!(colour.text().contains(&s.dim("hm")));
    }

    #[test]
    fn empty_and_blank_deltas_do_not_print_a_label() {
        let screen = Screen::default();
        let mut p = ChatPrinter::new(Style::new(false), screen.clone(), screen.clone());
        p.delta("");
        p.delta("\n");
        p.tool_call("read_file", "a.txt");
        p.finish("[1 tokens]");
        assert_eq!(screen.text(), "  · read_file  a.txt\n[1 tokens]\n");
    }
}
