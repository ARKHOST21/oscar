//! Rendering. Layout, top to bottom: transcript, command palette (only while
//! typing a command), input box, status bar; an approval prompt is drawn over
//! the transcript.

use crate::app::{App, DiffLine, Entry, Tone, ToolBody, ToolState, WorkItem, WorkKind, WorkState};
use crate::select::{RowInfo, Rows, Sink};
use crate::theme::Theme;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthChar;

/// Block-letter wordmark, `LOGO_WIDTH` columns wide.
pub const LOGO: [&str; 5] = [
    " ██████  ███████  ██████  █████  ██████ ",
    "██    ██ ██      ██      ██   ██ ██   ██",
    "██    ██ ███████ ██      ███████ ██████ ",
    "██    ██      ██ ██      ██   ██ ██   ██",
    " ██████  ███████  ██████ ██   ██ ██   ██",
];
pub const LOGO_WIDTH: usize = 40;
pub const TAGLINE: &str = "A I   A G E N T";

const PALETTE_ROWS: usize = 8;
const INPUT_ROWS: usize = 6;
/// Lines of a file change shown on a card before it is expanded.
const DIFF_PREVIEW: usize = 12;
/// Lines of a card's output shown when it is expanded.
const EXPANDED_LINES: usize = 400;

/// The smallest screen that keeps a blank row above the input box (and the
/// pet): below it every row goes to the conversation.
const GAP_MIN_ROWS: u16 = 16;

pub fn render(frame: &mut Frame, app: &App, theme: &Theme) {
    app.drawn_status.set(None);
    app.drawn_cursor.set(None);
    let full = frame.area();
    // The theme's background, edge to edge.
    frame.render_widget(Block::default().style(theme.base()), full);
    let area = padded(full);
    // The work monitor takes everything above the status line; the draft
    // waits, untouched, until it closes.
    let transcript = if app.monitor.is_some() {
        let [main, status] =
            Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).areas(area);
        render_monitor(frame, app, theme, main);
        render_status(frame, app, theme, status);
        main
    } else {
        let suggestions = app.suggestions();
        let palette_height = suggestions.len().min(PALETTE_ROWS) as u16;
        let inner_width = area.width.saturating_sub(2).max(1) as usize;
        let (shown, at) = app.input_shown();
        let (input_lines, cursor) = wrap_input(&shown, at, inner_width);
        let input_height = (input_lines.len().clamp(1, INPUT_ROWS) + 2) as u16;
        // The dock never takes more than a quarter of the screen; `/focus`
        // hides it and the status line (`/statusbar off` the line only).
        let mut dock = if app.focus {
            Vec::new()
        } else {
            dock_lines(app, theme, area.width as usize)
        };
        dock.truncate((area.height as usize / 4).max(1));
        let status_rows = u16::from(!(app.focus || app.status_hidden));
        // The pet's lane, above the input box, on a screen tall enough.
        let lane_rows = match &app.pet {
            Some(pet)
                if pet.visible() && !app.focus && area.height >= crate::pet::MIN_SCREEN_ROWS =>
            {
                pet.lane_rows()
            }
            _ => 0,
        };
        // A blank row between the conversation and what follows it (the
        // pet, the suggestions, the input box), on a screen with room.
        let gap_rows = u16::from(area.height >= GAP_MIN_ROWS);
        let [transcript, _gap, lane, palette, input, dock_area, status] = Layout::vertical([
            Constraint::Min(3),
            Constraint::Length(gap_rows),
            Constraint::Length(lane_rows),
            Constraint::Length(palette_height),
            Constraint::Length(input_height),
            Constraint::Length(dock.len() as u16),
            Constraint::Length(status_rows),
        ])
        .areas(area);

        render_transcript(frame, app, theme, transcript);
        if lane_rows > 0
            && let Some(pet) = &app.pet
        {
            frame.render_widget(Paragraph::new(pet.lines(theme, lane.width)), lane);
        }
        if palette_height > 0 {
            render_palette(frame, app, theme, palette, &suggestions);
        }
        render_input(frame, app, theme, input, &input_lines, cursor);
        if !dock.is_empty() {
            frame.render_widget(Paragraph::new(dock), dock_area);
        }
        if status_rows > 0 {
            render_status(frame, app, theme, status);
        }
        transcript
    };
    if app.approval.is_some() {
        render_approval(frame, app, theme, transcript);
    }
    if app.clarify.is_some() {
        render_clarify(frame, app, theme, transcript);
    }
    if app.secret.is_some() {
        render_secret(frame, app, theme, transcript);
    }
    if app.picker.is_some() {
        render_picker(frame, app, theme, transcript);
    }
    if app.transcript.is_some() && app.approval.is_none() {
        render_browser(frame, app, theme, transcript);
    }
}

/// The sign on a card that changes what Oscar knows: 🧠 for his memory,
/// 📚 for his skills.
fn learning_icon(tool: &str) -> Option<&'static str> {
    match tool {
        "memory" => Some("🧠"),
        _ => Some("📚"),
    }
}

/// The transcript browser: earlier messages (`›`) with the start of each
/// reply (`•`), the picked one highlighted and kept in view.
fn render_browser(frame: &mut Frame, app: &App, theme: &Theme, area: Rect) {
    let Some(view) = &app.transcript else {
        return;
    };
    let width = area.width.saturating_sub(4).clamp(20, 120);
    let inner_width = width.saturating_sub(2) as usize;
    let max_height = area.height.saturating_sub(2).max(6);
    let room = (max_height as usize).saturating_sub(4).max(2);
    // Every message's lines, then the window around the picked one.
    let mut blocks: Vec<Vec<Line<'static>>> = Vec::new();
    for (i, prompt) in view.prompts.iter().enumerate() {
        let picked = i == view.selected;
        let mut block = Vec::new();
        let first = prompt.text.lines().next().unwrap_or("").to_string();
        let more = if prompt.text.lines().nth(1).is_some() {
            " …"
        } else {
            ""
        };
        let style = if picked {
            theme.selected()
        } else {
            Style::default()
        };
        let at = if prompt.at.is_empty() {
            String::new()
        } else {
            format!("{} ", prompt.at)
        };
        block.push(fit(
            vec![
                Span::styled(if picked { "› " } else { "  " }, theme.ask()),
                Span::styled(at, theme.muted()),
                Span::styled(format!("{first}{more}"), style),
            ],
            inner_width,
        ));
        if !prompt.reply.is_empty() {
            block.push(fit(
                vec![
                    Span::raw("    "),
                    Span::styled(
                        format!("• {}", prompt.reply.replace('\n', " ")),
                        theme.muted(),
                    ),
                ],
                inner_width,
            ));
        }
        blocks.push(block);
    }
    // From the picked message back, as many as fit; then forward.
    let mut first = view.selected.min(blocks.len().saturating_sub(1));
    let mut used = blocks.get(first).map_or(0, Vec::len);
    while first > 0 && used + blocks[first - 1].len() <= room {
        first -= 1;
        used += blocks[first].len();
    }
    let mut lines: Vec<Line<'static>> = Vec::new();
    for block in blocks.iter().skip(first) {
        if lines.len() + block.len() > room {
            break;
        }
        lines.extend(block.iter().cloned());
    }
    lines.push(Line::default());
    push_wrapped(
        &mut lines,
        vec![Span::styled(
            format!(
                "{} of {} · ↑↓ pick · Enter edits it and forks there when sent · f forks there now · Esc closes (nothing changes until then)",
                view.selected + 1,
                view.prompts.len()
            ),
            theme.muted(),
        )],
        inner_width,
        0,
    );
    let height = (lines.len() as u16 + 2).min(max_height);
    let rect = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    clear_rows(frame, theme, area, rect);
    frame.render_widget(Clear, rect);
    frame.render_widget(Block::default().style(theme.surface()), rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.ask())
        .title(Span::styled(" earlier messages ", theme.ask()));
    frame.render_widget(Paragraph::new(lines).block(block), rect);
}

/// The last `turns` exchanges of the transcript as text for the normal
/// scrollback (on leaving the full screen): wrapped at `width`, coloured
/// with ANSI escapes when `color` (the theme's colours), plain otherwise.
/// Empty when there is no exchange.
pub fn transcript_text(
    app: &App,
    theme: &Theme,
    width: usize,
    turns: usize,
    color: bool,
) -> String {
    if turns == 0 {
        return String::new();
    }
    let users: Vec<usize> = app
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e, Entry::User(_)))
        .map(|(i, _)| i)
        .collect();
    let Some(&from) = users.iter().rev().nth(turns - 1).or(users.first()) else {
        return String::new();
    };
    let (rows, _) = entries_layout(app, theme, width.max(20), from);
    let mut out = String::new();
    for line in rows.lines {
        let mut text = String::new();
        for span in &line.spans {
            if color {
                text.push_str(&ansi(span.style));
                text.push_str(&span.content);
                text.push_str("\u{1b}[0m");
            } else {
                text.push_str(&span.content);
            }
        }
        out.push_str(text.trim_end());
        out.push('\n');
    }
    out
}

/// The escape sequence that starts `style` (its foreground colour and
/// weight; backgrounds stay the terminal's own).
fn ansi(style: Style) -> String {
    use ratatui::style::{Color, Modifier};
    let mut codes: Vec<String> = Vec::new();
    if style.add_modifier.contains(Modifier::BOLD) {
        codes.push("1".into());
    }
    if style.add_modifier.contains(Modifier::ITALIC) {
        codes.push("3".into());
    }
    match style.fg {
        Some(Color::Rgb(r, g, b)) => codes.push(format!("38;2;{r};{g};{b}")),
        Some(Color::Indexed(i)) => codes.push(format!("38;5;{i}")),
        _ => {}
    }
    if codes.is_empty() {
        String::new()
    } else {
        format!("\u{1b}[{}m", codes.join(";"))
    }
}

/// Breathing room: a column on each side and a blank row under the status
/// line, so the input box and the status line don't sit against the
/// window's edge. Very small terminals keep every cell.
pub fn padded(area: Rect) -> Rect {
    if area.width < 40 || area.height < 12 {
        return area;
    }
    Rect {
        x: area.x + 1,
        y: area.y,
        width: area.width - 2,
        height: area.height - 1,
    }
}

/// The transcript rows (with what each is, for copying), and where each
/// entry's rows start.
fn transcript_layout(app: &App, theme: &Theme, width: usize) -> (Rows, Vec<usize>) {
    entries_layout(app, theme, width, 0)
}

/// [`transcript_layout`] from entry `from` on.
fn entries_layout(app: &App, theme: &Theme, width: usize, from: usize) -> (Rows, Vec<usize>) {
    use crate::app::ToolDetail;
    let mut out = Rows::default();
    let mut starts = Vec::with_capacity(app.entries.len());
    // A label with the entry's time before it, when times are shown.
    let stamped = |index: usize, label: &str| match app.stamp(index) {
        Some(at) => format!("{at} {label}"),
        None => label.to_string(),
    };
    for (index, entry) in app.entries.iter().enumerate() {
        starts.push(out.len());
        if index < from {
            continue;
        }
        match entry {
            Entry::Banner => banner(app, theme, width, &mut out),
            Entry::User(text) => {
                out.push(Line::default());
                labelled(
                    &mut out,
                    &stamped(index, &theme.user_label()),
                    theme.you(),
                    text,
                    Style::default(),
                    width,
                );
            }
            Entry::Assistant(text) => {
                out.push(Line::default());
                markdown_labelled(
                    &mut out,
                    theme,
                    &stamped(index, &theme.agent_label()),
                    theme.oscar(),
                    text,
                    width,
                );
            }
            Entry::Aside { label, text } => {
                out.push(Line::default());
                markdown_labelled(
                    &mut out,
                    theme,
                    &stamped(index, label),
                    theme.tagline(),
                    text,
                    width,
                );
            }
            // `/verbose off`: no cards (a picked one still shows).
            Entry::Tool { .. }
                if app.tool_detail == ToolDetail::Off && app.selected_tool != Some(index) => {}
            Entry::Tool {
                name,
                summary,
                state,
                took,
                body,
                learning,
                ..
            } => {
                let picked = app.selected_tool == Some(index);
                let (mark, style, tail) = match state {
                    ToolState::Running => ("…", theme.muted(), String::new()),
                    ToolState::Ok => ("✓", theme.ok(), String::new()),
                    ToolState::Failed => ("✗", theme.bad(), " failed".to_string()),
                    ToolState::NotRun(why) => ("×", theme.bad(), format!(" {why}")),
                };
                let time = took
                    .map(|t| format!("  {:.1}s", t.as_secs_f32()))
                    .unwrap_or_default();
                let text = if summary.is_empty() {
                    format!("{name}{tail}{time}")
                } else {
                    format!("{name}  {summary}{tail}{time}")
                };
                // A change to Oscar's memory or skills: in the learning colour, with
                // its own sign, so it is not lost among the other calls.
                let learning = learning_icon(name).filter(|_| *learning);
                let text = match learning {
                    Some(icon) => format!("{icon} {text}"),
                    None => text,
                };
                let (label_style, text_style) = if picked {
                    (theme.selected(), theme.selected())
                } else if learning.is_some()
                    && !matches!(state, ToolState::Failed | ToolState::NotRun(_))
                {
                    (theme.learned(), theme.learned())
                } else {
                    (style, theme.muted())
                };
                labelled(
                    &mut out,
                    &format!("  {mark} "),
                    label_style,
                    &text,
                    text_style,
                    width,
                );
                if let Some(body) = body {
                    match app.tool_detail {
                        // One line a call, unless picked.
                        ToolDetail::Off | ToolDetail::Brief if !picked => {}
                        ToolDetail::Full => {
                            let open = ToolBody {
                                expanded: true,
                                ..body.clone()
                            };
                            tool_body(&mut out, theme, &open, picked, width);
                        }
                        _ => tool_body(&mut out, theme, body, picked, width),
                    }
                }
            }
            Entry::Image(image) => {
                out.push(Line::default());
                out.extend(image.lines(theme, width));
            }
            Entry::Learned(text) => {
                for line in text.lines() {
                    push_wrapped(
                        &mut out,
                        vec![Span::styled(line.to_string(), theme.learned())],
                        width,
                        0,
                    );
                }
            }
            Entry::Notice(text) => {
                for line in text.lines() {
                    push_wrapped(
                        &mut out,
                        vec![Span::styled(line.to_string(), theme.muted())],
                        width,
                        0,
                    );
                }
            }
            Entry::Styled(lines) => {
                for line in lines {
                    let spans = line
                        .iter()
                        .map(|(tone, text)| {
                            let style = match tone {
                                Tone::Strong => Style::default().add_modifier(Modifier::BOLD),
                                Tone::Muted => theme.muted(),
                                Tone::Accent => theme.accent(),
                                Tone::Warn => theme.ask(),
                                Tone::Bad => theme.bad(),
                            };
                            Span::styled(text.clone(), style)
                        })
                        .collect();
                    push_wrapped(&mut out, spans, width, 0);
                }
            }
            Entry::Error(text) => {
                labelled(&mut out, "error: ", theme.bad(), text, theme.bad(), width);
            }
            Entry::Footer(text) => {
                push_wrapped(
                    &mut out,
                    vec![Span::styled(text.clone(), theme.muted())],
                    width,
                    0,
                );
            }
            Entry::Reasoning(text) => {
                let dimmed = theme.muted().add_modifier(ratatui::style::Modifier::ITALIC);
                labelled(&mut out, "  ~ ", theme.muted(), text, dimmed, width);
            }
        }
    }
    (out, starts)
}

/// Under a finished card: the change a file tool made (a few lines, all
/// when expanded) and, expanded, the call's output.
fn tool_body(out: &mut Rows, theme: &Theme, body: &ToolBody, picked: bool, width: usize) {
    let indent = 6;
    // Copied without the card's margin (and the `│` of its output).
    let margin = indent as u16;
    let shown = if body.expanded {
        body.diff.len()
    } else {
        body.diff.len().min(DIFF_PREVIEW)
    };
    for line in &body.diff[..shown] {
        let (mark, text, style) = match line {
            DiffLine::Added(t) => ("+ ", t, theme.added()),
            DiffLine::Removed(t) => ("- ", t, theme.removed()),
            DiffLine::Context(t) => ("  ", t, theme.muted()),
            DiffLine::Header(t) => ("", t, theme.muted()),
        };
        wrap_rows(
            out,
            vec![
                Span::raw(" ".repeat(indent)),
                Span::styled(format!("{mark}{text}"), style),
            ],
            width,
            indent + 2,
            margin,
        );
    }
    let hidden_diff = body.diff.len() - shown;
    if body.expanded && !body.output.trim().is_empty() {
        let lines: Vec<&str> = body.output.lines().collect();
        for line in lines.iter().take(EXPANDED_LINES) {
            wrap_rows(
                out,
                vec![
                    Span::raw(" ".repeat(indent)),
                    Span::styled(format!("│ {line}"), theme.muted()),
                ],
                width,
                indent + 2,
                margin + 2,
            );
        }
        if lines.len() > EXPANDED_LINES {
            wrap_rows(
                out,
                vec![Span::styled(
                    format!(
                        "{}… {} more lines not shown",
                        " ".repeat(indent),
                        lines.len() - EXPANDED_LINES
                    ),
                    theme.muted(),
                )],
                width,
                indent,
                margin,
            );
        }
    }
    let hint = if body.expanded {
        picked.then(|| "enter or o folds it · esc done".to_string())
    } else if hidden_diff > 0 {
        Some(format!(
            "… {hidden_diff} more lines{}",
            if picked {
                " · enter or o shows all"
            } else {
                " · ctrl+o, then enter shows all"
            }
        ))
    } else if picked {
        Some(if body.output.trim().is_empty() {
            "no output".to_string()
        } else {
            "enter or o shows the output · esc done".to_string()
        })
    } else {
        None
    };
    if let Some(hint) = hint {
        wrap_rows(
            out,
            vec![Span::styled(
                format!("{}{hint}", " ".repeat(indent)),
                theme.muted(),
            )],
            width,
            indent,
            margin,
        );
    }
}

fn banner(app: &App, theme: &Theme, width: usize, out: &mut Rows) {
    out.push(Line::default());
    if width >= LOGO_WIDTH + 2 {
        for row in LOGO {
            out.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(row, theme.brand()),
            ]));
        }
        let pad = LOGO_WIDTH - TAGLINE.chars().count() - 3;
        out.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(TAGLINE, theme.tagline()),
            Span::raw(" ".repeat(pad)),
            Span::styled("■", theme.brand()),
            Span::raw(" "),
            Span::styled("■", theme.tagline()),
        ]));
    } else {
        out.push(Line::from(vec![
            Span::styled("  OSCAR ", theme.brand()),
            Span::styled("AI AGENT", theme.tagline()),
        ]));
    }
    let rule = "─".repeat(LOGO_WIDTH.min(width.saturating_sub(2)));
    out.push(Line::from(vec![
        Span::raw("  "),
        Span::styled(rule.clone(), theme.muted()),
    ]));
    let s = &app.status;
    let approve_note = match s.approve.as_str() {
        "auto" => "runs without asking, each logged; dangerous ones still ask",
        "yolo" => "runs without asking, each logged; dangerous ones too",
        "never" => "refuses anything that needs approval",
        _ => "asks before commands that change things",
    };
    for (name, value, note) in [
        ("model", format!("{} · {}", s.provider, s.model), ""),
        (
            "workspace",
            s.workspace.clone(),
            if s.sandbox == "workspace" {
                "the only folder Oscar can read and change"
            } else {
                "where commands start; elsewhere needs approval"
            },
        ),
        ("approvals", s.approve.clone(), approve_note),
        (
            "sandbox",
            s.sandbox.clone(),
            match s.sandbox.as_str() {
                "workspace" => "commands see only the workspace, no network",
                "host" => "commands run on this machine as you, with network",
                _ => "",
            },
        ),
        (
            "session",
            match &s.title {
                Some(title) => format!("{title} ({})", s.session),
                None => s.session.clone(),
            },
            "",
        ),
    ] {
        let mut spans = vec![
            Span::raw("  "),
            Span::styled(format!("{name:<10} "), theme.muted()),
            Span::raw(value),
        ];
        if !note.is_empty() {
            spans.push(Span::styled(format!("  {note}"), theme.muted()));
        }
        push_wrapped(out, spans, width, 13);
    }
    out.push(Line::from(vec![
        Span::raw("  "),
        Span::styled(rule, theme.muted()),
    ]));
    push_wrapped(
        out,
        vec![Span::styled(
            format!(
                "  v{} · Tab completes · Enter sends · Ctrl+J or Alt+Enter new line · Ctrl+R history · PgUp/PgDn scroll · Ctrl-C stops or quits",
                s.version
            ),
            theme.muted(),
        )],
        width,
        2,
    );
}

/// `label`, then `text` as Markdown drawn at the width beside it.
fn markdown_labelled(
    out: &mut Rows,
    theme: &Theme,
    label: &str,
    label_style: Style,
    text: &str,
    width: usize,
) {
    let indent = display_width(label).min(width / 2);
    let body = crate::markdown::render_rows(text, theme, width.saturating_sub(indent));
    let column = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    for (i, (mut line, info)) in body.lines.into_iter().zip(body.info).enumerate() {
        // Under the label, its indent is copied as nothing.
        let (lead, lead_width, gutter) = if i == 0 {
            let width = display_width(label);
            (Span::styled(label.to_string(), label_style), width, 0)
        } else {
            let gutter = column(indent).saturating_add(info.gutter);
            (Span::raw(" ".repeat(indent)), indent, gutter)
        };
        line.spans.insert(0, lead);
        let info = RowInfo {
            gutter,
            end: info.end.map(|end| end.saturating_add(column(lead_width))),
            ..info
        };
        out.row(line, info);
    }
}

/// `label` then `text`; continuation lines indented under the text.
fn labelled(
    out: &mut Rows,
    label: &str,
    label_style: Style,
    text: &str,
    style: Style,
    width: usize,
) {
    let indent = display_width(label);
    for (i, line) in text.split('\n').enumerate() {
        let (lead, gutter) = if i == 0 {
            (Span::styled(label.to_string(), label_style), 0)
        } else {
            (
                Span::raw(" ".repeat(indent)),
                u16::try_from(indent).unwrap_or(u16::MAX),
            )
        };
        wrap_rows(
            out,
            vec![lead, Span::styled(line.to_string(), style)],
            width,
            indent,
            gutter,
        );
    }
}

/// Wrap one logical line made of styled spans at `width` display columns,
/// breaking at spaces where possible; continuation lines start with `indent`
/// spaces.
fn push_wrapped(out: &mut impl Sink, spans: Vec<Span<'static>>, width: usize, indent: usize) {
    wrap_rows(out, spans, width, indent, 0);
}

/// [`push_wrapped`], saying what each row is: the first row's first
/// `gutter` columns are layout (copied as nothing), and so is the indent of
/// the rows after it, which the wrap made (copied as the line they go on).
fn wrap_rows(
    out: &mut impl Sink,
    spans: Vec<Span<'static>>,
    width: usize,
    indent: usize,
    gutter: u16,
) {
    let width = width.max(indent + 8);
    let mut info = RowInfo {
        gutter,
        ..Default::default()
    };
    let mut chars: Vec<(char, Style)> = Vec::new();
    for span in &spans {
        for c in span.content.chars() {
            chars.push((c, span.style));
        }
    }
    let mut start = 0;
    let mut first = true;
    while start < chars.len() || first {
        let budget = if first { width } else { width - indent };
        let mut used = 0;
        let mut end = start;
        let mut last_space = None;
        while end < chars.len() {
            let w = chars[end].0.width().unwrap_or(0);
            if used + w > budget {
                break;
            }
            if chars[end].0 == ' ' {
                last_space = Some(end);
            }
            used += w;
            end += 1;
        }
        if end < chars.len()
            && let Some(space) = last_space
            && space > start
        {
            end = space + 1;
        }
        let mut line_spans: Vec<Span<'static>> = Vec::new();
        if !first {
            line_spans.push(Span::raw(" ".repeat(indent)));
        }
        let mut run = String::new();
        let mut run_style = chars.get(start).map(|c| c.1).unwrap_or_default();
        for &(c, style) in &chars[start..end] {
            if style != run_style && !run.is_empty() {
                line_spans.push(Span::styled(std::mem::take(&mut run), run_style));
            }
            run_style = style;
            run.push(c);
        }
        if !run.is_empty() {
            line_spans.push(Span::styled(run, run_style));
        }
        out.row(Line::from(line_spans), info);
        first = false;
        if end == start {
            break;
        }
        // The next row goes on with this line: broken at a blank (which
        // it skips), or inside a word.
        if end < chars.len() {
            info = RowInfo {
                gutter: u16::try_from(indent).unwrap_or(u16::MAX),
                wraps: Some(chars[end - 1].0 == ' ' || chars[end].0 == ' '),
                ..Default::default()
            };
        }
        start = end;
        while !first && start < chars.len() && chars[start].0 == ' ' {
            start += 1;
        }
    }
}

fn display_width(s: &str) -> usize {
    s.chars().map(|c| c.width().unwrap_or(0)).sum()
}

fn render_transcript(frame: &mut Frame, app: &App, theme: &Theme, area: Rect) {
    let (rows, starts) = transcript_layout(app, theme, area.width as usize);
    let lines = &rows.lines;
    let height = area.height as usize;
    let max_scroll = lines.len().saturating_sub(height);
    app.scroll_limit.set(max_scroll);
    let mut scroll = app.scroll.min(max_scroll);
    // A picked tool card stays on screen: its first line at least.
    if let Some(start) = app.selected_tool.and_then(|i| starts.get(i).copied()) {
        let bottom = lines.len() - scroll;
        if start + 1 > bottom || start < bottom.saturating_sub(height) {
            scroll = lines
                .len()
                .saturating_sub(start + height.min(lines.len() - start))
                .min(max_scroll);
        }
    }
    let end = lines.len() - scroll;
    let start = end.saturating_sub(height);
    let mut visible: Vec<Line> = lines[start..end].to_vec();
    // Scrolled up: the last row says so, and how to get back.
    let mut note = None;
    if scroll > 0
        && height > 1
        && let Some(last) = visible.last_mut()
    {
        *last = Line::from(Span::styled(
            format!("  ↓ {scroll} more lines below · PgDn or the mouse wheel to follow"),
            theme.muted(),
        ));
        note = Some(end - 1);
    }
    frame.render_widget(Paragraph::new(visible), area);
    if app.hyperlinks {
        crate::hyperlink::mark(
            frame.buffer_mut(),
            area,
            lines,
            &rows.info,
            start,
            end,
            note,
        );
    }
    // The text marked with the mouse, reversed. A finished selection goes
    // when new output (or another width) has moved the text it marked.
    let mut selection = app.selection.get();
    if let Some(sel) = selection
        && (sel.width != area.width || (!sel.dragging && sel.lines != lines.len()))
    {
        app.selection.set(None);
        selection = None;
    }
    if let Some(sel) = selection {
        let buf = frame.buffer_mut();
        for (row, line) in (start..end).enumerate() {
            if note == Some(line) {
                continue;
            }
            if let Some((from, to)) = sel.columns(line, area.width) {
                for x in from..=to {
                    buf[(area.x + x, area.y + row as u16)].set_style(theme.selection());
                }
            }
        }
    }
    // What a selection made with the mouse copies: the rows as laid out.
    *app.drawn.borrow_mut() = crate::app::Drawn {
        area,
        top: start,
        note,
        lines: rows.lines,
        rows: rows.info,
    };
}

fn render_palette(
    frame: &mut Frame,
    app: &App,
    theme: &Theme,
    area: Rect,
    suggestions: &[crate::complete::Suggestion],
) {
    let selected = app.selected.min(suggestions.len().saturating_sub(1));
    let rows = area.height as usize;
    let first = selected.saturating_sub(rows.saturating_sub(1));
    let label_width = suggestions
        .iter()
        .map(|s| display_width(&s.label))
        .max()
        .unwrap_or(0)
        .min(36);
    let lines: Vec<Line> = suggestions
        .iter()
        .enumerate()
        .skip(first)
        .take(rows)
        .map(|(i, s)| {
            let label = format!(" {:<w$} ", s.label, w = label_width);
            if i == selected {
                Line::from(vec![
                    Span::styled(label, theme.selected()),
                    Span::styled(format!(" {}", s.help), theme.muted()),
                ])
            } else {
                Line::from(vec![
                    Span::raw(label),
                    Span::styled(format!(" {}", s.help), theme.muted()),
                ])
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}

/// Hard-wrap the input at `width` chars and find the cursor's row/column.
fn wrap_input(text: &str, cursor: usize, width: usize) -> (Vec<String>, (usize, usize)) {
    let mut lines = vec![String::new()];
    let mut col = 0;
    let mut pos = (0, 0);
    for (i, c) in text.chars().enumerate() {
        if i == cursor {
            pos = (lines.len() - 1, col);
        }
        if c == '\n' {
            lines.push(String::new());
            col = 0;
            continue;
        }
        let w = c.width().unwrap_or(0);
        if col + w > width {
            lines.push(String::new());
            col = 0;
        }
        lines.last_mut().unwrap().push(c);
        col += w;
    }
    if cursor >= text.chars().count() {
        if col >= width {
            lines.push(String::new());
            col = 0;
        }
        pos = (lines.len() - 1, col);
    }
    (lines, pos)
}

fn render_input(
    frame: &mut Frame,
    app: &App,
    theme: &Theme,
    area: Rect,
    lines: &[String],
    cursor: (usize, usize),
) {
    // A title only when the box is not simply waiting for input.
    let voice_title = match app.voice {
        crate::app::VoiceState::Recording(since) => Some(format!(
            " ● recording {}s · Ctrl+B stops · Esc cancels ",
            since.elapsed().as_secs()
        )),
        crate::app::VoiceState::Transcribing => Some(" transcribing… · Esc cancels ".to_string()),
        crate::app::VoiceState::Idle if app.voice_draft && !app.editor.is_empty() => {
            Some(" transcript · Enter or Ctrl+B sends · edit it first if you like ".to_string())
        }
        crate::app::VoiceState::Idle => None,
    };
    let title = if app.approval.is_some() {
        Some(" answer the approval above ")
    } else if app.secret.is_some() {
        Some(" answer the prompt above ")
    } else if app.clarify.is_some() {
        Some(" answer the question above ")
    } else if app.picker.is_some() {
        Some(" choose above · Esc closes ")
    } else if app.transcript.is_some() {
        Some(" pick an earlier message above · Enter edits it · f forks there · Esc closes ")
    } else if app.editing_from.is_some() {
        Some(
            " editing an earlier message · Enter forks the session there and sends it · Esc Esc drops the edit ",
        )
    } else if app.selected_tool.is_some() {
        Some(" tool cards: ↑/↓ pick · enter or o shows all · esc done ")
    } else if app.status.busy {
        Some(" oscar is working… type to redirect · Ctrl-C stops it ")
    } else if app.shell_running {
        Some(" your command is running · Ctrl-C stops it ")
    } else if app.editor_mode == crate::app::EditorMode::Vim && app.vim_normal {
        Some(" -- NORMAL -- · i a o insert · Enter sends ")
    } else {
        None
    };
    let modal_open = app.approval.is_some()
        || app.secret.is_some()
        || app.clarify.is_some()
        || app.picker.is_some()
        || app.transcript.is_some();
    // Ctrl+R's search says what it looks for.
    let search_title = app.search.as_ref().map(|search| {
        let query = if search.query.is_empty() {
            "type to search".to_string()
        } else {
            format!("\"{}\"", search.query.replace('\n', " "))
        };
        let none = if app.search_match().is_none() {
            " · no match"
        } else {
            ""
        };
        format!(" history search: {query}{none} · Ctrl+R older · Enter takes it · Esc cancels ")
    });
    let title = match (&search_title, &voice_title, modal_open) {
        (_, _, true) => title,
        (Some(search), _, false) => Some(search.as_str()),
        (None, Some(voice), false) => Some(voice.as_str()),
        _ => title,
    };
    // A short word on what just happened (`copied 120 characters`), for a
    // few seconds, unless something waits for an answer.
    let flash = app
        .flash_text()
        .filter(|_| !modal_open)
        .map(|text| format!(" {text} "));
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.muted());
    if let Some(flash) = flash {
        block = block.title(Span::styled(flash, theme.ok()));
    } else if let Some(title) = title {
        block = block.title(Span::styled(title.to_string(), theme.ask()));
    }
    let inner = block.inner(area);
    let rows = inner.height as usize;
    let first = cursor.0.saturating_sub(rows.saturating_sub(1));
    let modal = app.approval.is_some()
        || app.clarify.is_some()
        || app.secret.is_some()
        || app.picker.is_some()
        || app.transcript.is_some();
    let nothing_shown = if app.search.is_some() {
        app.search_match().is_none_or(str::is_empty)
    } else {
        app.editor.is_empty()
    };
    let suggested = app.suggested_answer().map(|answer| match answer {
        "yes" => "yes · → or Tab fills it in, or type your own answer".to_string(),
        next => format!("{next} · → or Tab fills it in"),
    });
    let visible: Vec<Line> = if nothing_shown && !modal {
        vec![Line::from(Span::styled(
            if let Some(hint) = &suggested {
                hint.as_str()
            } else if app.search.is_some() {
                "No earlier line matches: keep typing, Backspace, or Esc"
            } else if app.status.busy {
                match app.busy_mode {
                    crate::app::BusyMode::Interrupt => {
                        "Type to redirect Oscar · Tab queues it for after · /btw asks aside"
                    }
                    crate::app::BusyMode::Queue => {
                        "Type a message for after this turn · /btw asks aside"
                    }
                    crate::app::BusyMode::Steer => {
                        "Type to add to the running turn · Tab queues it for after"
                    }
                }
            } else {
                "Ask Oscar anything · / for commands · Tab completes"
            },
            theme.muted(),
        ))]
    } else {
        lines
            .iter()
            .skip(first)
            .take(rows)
            .map(|l| Line::raw(l.clone()))
            .collect()
    };
    frame.render_widget(Paragraph::new(visible).block(block), area);
    if !modal {
        let at = (
            inner.x + cursor.1 as u16,
            inner.y + (cursor.0 - first) as u16,
        );
        frame.set_cursor_position(at);
        app.drawn_cursor.set(Some(at));
    }
}

/// A spinner tick: the last full frame `last` again with only the status
/// line drawn anew over it, so a long transcript is not laid out again
/// several times a second. False, with nothing drawn, when the screen's
/// size changed or the last frame had no status line: draw it all then.
pub fn render_spinner_tick(
    frame: &mut Frame,
    app: &App,
    theme: &Theme,
    last: &ratatui::buffer::Buffer,
) -> bool {
    let Some(status) = app.drawn_status.get() else {
        return false;
    };
    if frame.area() != last.area {
        return false;
    }
    frame.buffer_mut().clone_from(last);
    frame.render_widget(Clear, status);
    frame.render_widget(Block::default().style(theme.base()), status);
    render_status(frame, app, theme, status);
    if let Some(at) = app.drawn_cursor.get() {
        frame.set_cursor_position(at);
    }
    true
}

/// The status line's fields, in their usual order: `status_fields` in
/// config.toml picks some of them (and their order). `turn` is the running
/// turn's time beside `working`; `branch` goes with the workspace.
pub const STATUS_FIELDS: [&str; 16] = [
    "model",
    "reasoning",
    "fast",
    "workspace",
    "branch",
    "sandbox",
    "approvals",
    "tokens",
    "context",
    "tasks",
    "session",
    "turn",
    "duration",
    "speed",
    "cache",
    "compressions",
];

/// How readily a field leaves the status line when it does not fit (the
/// higher, the sooner); the model never does.
fn field_rank(field: &str) -> u8 {
    match field {
        "model" => 0,
        "context" => 1,
        "tokens" => 2,
        "session" => 3,
        "approvals" => 4,
        "workspace" => 5,
        "branch" => 6,
        "reasoning" => 7,
        "fast" => 8,
        "sandbox" => 9,
        "duration" => 10,
        "speed" => 11,
        "cache" => 12,
        "tasks" => 3,
        _ => 13,
    }
}

/// `42%` → 42.
/// A token count to read at a glance: `950`, `3.6k`, `25k`, `670k`, `1.2M`.
pub fn short_count(n: u64) -> String {
    let trimmed = |text: String| text.replace(".0", "");
    match n {
        0..=999 => n.to_string(),
        1_000..=9_949 => trimmed(format!("{:.1}k", n as f64 / 1_000.0)),
        9_950..=999_499 => format!("{}k", (n + 500) / 1_000),
        _ => trimmed(format!("{:.1}M", n as f64 / 1_000_000.0)),
    }
}

/// The share in a context label (`25k · 3%` → 3).
fn percent(label: &str) -> Option<u64> {
    let before = &label[..label.find('%')?];
    let digits: String = before
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse().ok()
}

/// The style of the context field: green below half the window, yellow
/// to 80 %, red beyond.
fn context_style(theme: &Theme, label: &str) -> Style {
    match percent(label) {
        Some(p) if p >= 80 => theme.bad(),
        Some(p) if p >= 50 => theme.ask(),
        Some(_) => theme.ok(),
        None => theme.muted(),
    }
}

/// The fields the status line would show, in order, each with its spans.
fn status_fields(app: &App, theme: &Theme) -> Vec<(&'static str, Vec<Span<'static>>)> {
    let s = &app.status;
    let chosen: Vec<&'static str> = if s.fields.is_empty() {
        STATUS_FIELDS.to_vec()
    } else {
        s.fields
            .iter()
            .filter_map(|f| {
                STATUS_FIELDS
                    .iter()
                    .copied()
                    .find(|k| k.eq_ignore_ascii_case(f.trim()))
            })
            .collect()
    };
    let shows = |name: &str| chosen.contains(&name);
    let muted = |text: String| vec![Span::styled(text, theme.muted())];
    let mut out = Vec::new();
    for field in chosen.iter().copied() {
        let spans = match field {
            "model" => Some(muted(format!("{} · {}", s.provider, s.model))),
            "reasoning" => s
                .reasoning
                .as_ref()
                .map(|r| muted(format!("reasoning {r}"))),
            "fast" => s.fast.then(|| muted("fast".to_string())),
            "workspace" => Some(muted(match (&s.branch, shows("branch")) {
                (Some(branch), true) => format!("{} ({branch})", s.workspace),
                _ => s.workspace.clone(),
            })),
            // With the workspace when both show.
            "branch" if shows("workspace") => None,
            "branch" => s.branch.as_ref().map(|b| muted(format!("⎇ {b}"))),
            "sandbox" => Some(muted(s.sandbox.clone())),
            "approvals" => Some(muted(format!("approvals {}", s.approve))),
            // What the session cost, or (no price known) the tokens it
            // used: every request re-sends the conversation, so the total
            // is far more than what the context holds (`/cost` breaks it
            // down).
            "tokens" => Some(muted(match &s.cost {
                Some(cost) => format!("{cost} spent"),
                None => format!("{} tokens used", short_count(s.tokens + s.turn_tokens)),
            })),
            "context" => s.context.as_ref().map(|c| {
                vec![
                    Span::styled("context ", theme.muted()),
                    Span::styled(c.clone(), context_style(theme, c)),
                ]
            }),
            "session" => Some(muted(match &s.title {
                Some(title) => format!("{title} · {}", s.session),
                None => s.session.clone(),
            })),
            "duration" => s
                .session_started
                .map(|t| muted(format!("up {}", short_elapsed(t.elapsed().as_secs())))),
            "speed" => s.tokens_per_sec.map(|n| muted(format!("{n} tok/s"))),
            "cache" => s.cache_hit.map(|n| muted(format!("cache {n}%"))),
            "compressions" => {
                (s.compressions > 0).then(|| muted(format!("compressed {}×", s.compressions)))
            }
            "tasks" => app
                .tasks
                .field()
                .map(|f| vec![Span::styled(f, theme.ask())]),
            _ => None,
        };
        if let Some(spans) = spans {
            out.push((field, spans));
        }
    }
    out
}

/// The spinner's frame for a turn that has run `elapsed`.
pub fn spinner_frame(elapsed: std::time::Duration) -> &'static str {
    use crate::app::{SPIN_FRAME, SPINNER};
    let at = elapsed.as_millis() / SPIN_FRAME.as_millis();
    SPINNER[(at % SPINNER.len() as u128) as usize]
}

/// `42s`, `3m`, `1h 02m`: a duration on the status line.
fn short_elapsed(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        _ => format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60),
    }
}

fn render_status(frame: &mut Frame, app: &App, theme: &Theme, area: Rect) {
    app.drawn_status.set(Some(area));
    let s = &app.status;
    let mut spans = Vec::new();
    let turn_time = s
        .turn_started
        .filter(|_| s.fields.is_empty() || s.fields.iter().any(|f| f.trim() == "turn"))
        .map(|t| format!("{} ", short_elapsed(t.elapsed().as_secs())))
        .unwrap_or_default();
    if s.busy {
        let mark = match s.turn_started {
            Some(started) if app.spinning() => spinner_frame(started.elapsed()),
            _ => "●",
        };
        spans.push(Span::styled(
            format!(" {mark} working {turn_time}"),
            theme.ask(),
        ));
        spans.push(Span::styled(
            format!("· {} ", app.busy_mode.hint()),
            theme.muted(),
        ));
        spans.push(Span::styled("│ ", theme.muted()));
    } else {
        spans.push(Span::styled(" ● ", theme.ok()));
    }
    let mut extras = Vec::new();
    // Unread job results: `/inbox` lists them.
    if s.inbox > 0 {
        extras.push(format!("✉ {} unread · /inbox", s.inbox));
    }
    if s.queued > 0 {
        extras.push(format!("{} queued", s.queued));
    }
    if s.background > 0 {
        extras.push(format!("{} in background", s.background));
    }
    if let Some(goal) = &s.goal {
        extras.push(format!("goal {goal}"));
    }
    if let Some(repeating) = &s.repeating {
        extras.push(repeating.clone());
    }
    // Drafts put aside with Ctrl+S (Ctrl+S on an empty prompt brings the
    // last one back).
    if !app.stash.is_empty() {
        extras.push(format!("{} stashed · ctrl+s", app.stash.len()));
    }
    if !extras.is_empty() {
        spans.push(Span::styled(
            format!("{} │ ", extras.join(" · ")),
            theme.ask(),
        ));
    }
    // The fields that fit: the ones that matter least leave first.
    let width = area.width as usize;
    let lead: usize = spans.iter().map(|s| display_width(&s.content)).sum();
    let mut fields = status_fields(app, theme);
    let measure = |fields: &[(&str, Vec<Span<'static>>)]| -> usize {
        let parts: usize = fields
            .iter()
            .map(|(_, spans)| {
                spans
                    .iter()
                    .map(|s| display_width(&s.content))
                    .sum::<usize>()
            })
            .sum();
        parts + 3 * fields.len().saturating_sub(1)
    };
    while fields.len() > 1 && lead + measure(&fields) > width {
        let worst = fields
            .iter()
            .enumerate()
            .max_by_key(|(at, (name, _))| (field_rank(name), *at))
            .map(|(at, _)| at)
            .unwrap_or(0);
        fields.remove(worst);
    }
    for (i, (_, field)) in fields.into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" │ ", theme.muted()));
        }
        spans.extend(field);
    }
    frame.render_widget(Paragraph::new(fit(spans, width)), area);
}

/// Fewest rows of its body (a command, a question, help text) a question
/// box keeps on a short screen before anything else gives way: first the
/// lines that only explain the choices, then the blank rows, then the head.
/// The choices, an answer line and fields always show.
const MODAL_BODY_ROWS: usize = 3;

/// A row of a question box's foot (under the part that scrolls).
enum Foot {
    /// Always shown: choices, the answer line, fields.
    Keep(Vec<Line<'static>>),
    /// Only explains the choices: gives way first on a short screen.
    Explain(Vec<Line<'static>>),
    /// A blank row: gives way next.
    Blank,
}

/// What a question box shows, by how each part behaves on a short screen.
struct Modal {
    /// Above the body (an approval's reason): gives way last.
    head: Vec<Line<'static>>,
    /// What scrolls when the box is too short for all of it.
    body: Vec<Line<'static>>,
    foot: Vec<Foot>,
    /// What the body is, for the line under it ("command", "question").
    what: &'static str,
}

/// The rows of `modal` for a box with `rows` rows inside its border: all of
/// it when it fits, with a blank row between head, body and foot. Else the
/// body scrolls from the app's `modal_scroll`, a line under it saying how
/// much is below (or that it ends there), and on a very short screen the
/// explaining lines, the blank rows and the head give way in turn. Sets the
/// app's scroll limit and page for the keys and the wheel.
fn modal_lines(
    app: &App,
    theme: &Theme,
    rows: usize,
    inner_width: usize,
    modal: Modal,
) -> Vec<Line<'static>> {
    let Modal {
        head,
        mut body,
        foot,
        what,
    } = modal;
    let foot_rows = |blanks: bool, explaining: bool| -> usize {
        foot.iter()
            .map(|f| match f {
                Foot::Keep(lines) => lines.len(),
                Foot::Explain(lines) if explaining => lines.len(),
                Foot::Blank if blanks => 1,
                _ => 0,
            })
            .sum()
    };
    let gaps = |with_head: bool| usize::from(with_head && !head.is_empty()) + 1;
    let all = head.len() + gaps(true) + body.len() + foot_rows(true, true);
    let ((with_head, blanks, explaining), room) = if all <= rows {
        ((true, true, true), body.len())
    } else {
        // Taller than the box: the body scrolls, one row saying where.
        let room = |(with_head, blanks, explaining): (bool, bool, bool)| {
            rows.saturating_sub(
                if with_head { head.len() } else { 0 }
                    + if blanks { gaps(with_head) } else { 0 }
                    + foot_rows(blanks, explaining)
                    + 1,
            )
        };
        let layouts = [
            (true, true, true),
            (true, true, false),
            (true, false, false),
            (false, false, false),
        ];
        let layout = layouts
            .into_iter()
            .find(|&l| room(l) >= MODAL_BODY_ROWS)
            .unwrap_or((false, false, false));
        (layout, room(layout).max(1))
    };
    let limit = body.len().saturating_sub(room);
    let offset = app.modal_scroll.min(limit);
    app.modal_scroll_limit.set(limit);
    app.modal_rows.set(room);
    let end = (offset + room).min(body.len());
    let below = body.len() - end;

    let mut lines: Vec<Line<'static>> = Vec::new();
    if with_head && !head.is_empty() {
        lines.extend(head);
        if blanks {
            lines.push(Line::default());
        }
    }
    lines.extend(body.drain(offset..end));
    if limit > 0 {
        let (note, style) = if below > 0 {
            (
                format!("  ↓ {below} more lines below · ↑↓ PgUp PgDn End or the wheel"),
                theme.ask(),
            )
        } else {
            (
                format!("  the {what} ends here · ↑ PgUp Home or the wheel go back"),
                theme.muted(),
            )
        };
        lines.push(fit(vec![Span::styled(note, style)], inner_width));
    }
    if blanks {
        lines.push(Line::default());
    }
    for f in foot {
        match f {
            Foot::Keep(rows) => lines.extend(rows),
            Foot::Explain(rows) if explaining => lines.extend(rows),
            Foot::Blank if blanks => lines.push(Line::default()),
            _ => {}
        }
    }
    lines
}

/// `spans` wrapped to `width` (rows after the first indented by `indent`).
fn wrapped(spans: Vec<Span<'static>>, width: usize, indent: usize) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    push_wrapped(&mut rows, spans, width, indent);
    rows
}

/// `text` in `style`, each of its lines wrapped to `width` on its own (the
/// wrap takes one line: a line break inside it would be lost and the lines
/// run together).
fn wrapped_lines(text: &str, style: Style, width: usize) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    for line in text.lines() {
        push_wrapped(
            &mut rows,
            vec![Span::styled(line.to_string(), style)],
            width,
            0,
        );
    }
    rows
}

fn render_approval(frame: &mut Frame, app: &App, theme: &Theme, area: Rect) {
    let Some(approval) = &app.approval else {
        return;
    };
    let width = area.width.saturating_sub(4).clamp(20, 100);
    let inner_width = width.saturating_sub(2) as usize;
    let head = wrapped_lines(&approval.reason, theme.muted(), inner_width);
    let mut body: Vec<Line<'static>> = Vec::new();
    for detail in approval.detail.lines() {
        // The command is what the human approves: full weight, never muted.
        push_wrapped(
            &mut body,
            vec![Span::raw(detail.to_string())],
            inner_width,
            2,
        );
    }
    let mut foot: Vec<Foot> = Vec::new();
    if let Some(note) = &app.approval_note {
        // Denying, with an instruction for Oscar instead.
        foot.push(Foot::Keep(wrapped(
            vec![
                Span::styled("instead › ", theme.ask()),
                Span::raw(note.clone()),
                Span::styled("▏", theme.ask()),
            ],
            inner_width,
            10,
        )));
        foot.push(Foot::Explain(wrapped(
            vec![Span::styled(
                "Enter denies this and sends Oscar what you typed (it joins the turn) · Esc goes back to the choices",
                theme.muted(),
            )],
            inner_width,
            0,
        )));
    } else {
        match &approval.session_scope {
            Some(scope) => {
                foot.push(Foot::Keep(wrapped(
                    vec![
                        Span::styled("[o] allow once", theme.ask()),
                        Span::raw("    "),
                        Span::styled("[s] allow for this session", theme.ask()),
                        Span::raw("    "),
                        Span::styled("[d] deny", theme.ask()),
                    ],
                    inner_width,
                    0,
                )));
                foot.push(Foot::Explain(wrapped(
                    vec![Span::styled(format!("s allows {scope}."), theme.muted())],
                    inner_width,
                    0,
                )));
            }
            None => foot.push(Foot::Keep(wrapped(
                vec![
                    Span::styled("[o] allow once", theme.ask()),
                    Span::raw("    "),
                    Span::styled("[d] deny", theme.ask()),
                    Span::styled("    asks every time", theme.muted()),
                ],
                inner_width,
                0,
            ))),
        }
        // "Allow always": the exact rule it saves, before the choice.
        if let Some(rule) = &approval.always {
            foot.push(Foot::Keep(wrapped(
                vec![
                    Span::styled("[a] always allow", theme.ask()),
                    Span::styled(
                        format!(" — saves the allow rule `{rule}` in config.toml"),
                        theme.muted(),
                    ),
                ],
                inner_width,
                0,
            )));
        }
        foot.push(Foot::Keep(wrapped(
            vec![Span::styled(
                "[i] deny and tell Oscar what to do instead",
                theme.ask(),
            )],
            inner_width,
            0,
        )));
        foot.push(Foot::Explain(wrapped(
            vec![Span::styled(
                "[y] allow and [n] deny work too · Esc denies",
                theme.muted(),
            )],
            inner_width,
            0,
        )));
    }
    // How long there is to answer, and what no answer means: kept in view
    // however long the command is.
    if let Some(wait) = &app.approval_wait {
        foot.push(Foot::Keep(wrapped(
            vec![Span::styled(wait.clone(), theme.muted())],
            inner_width,
            0,
        )));
    }
    let max_height = area.height.saturating_sub(2).max(5);
    let lines = modal_lines(
        app,
        theme,
        max_height.saturating_sub(2) as usize,
        inner_width,
        Modal {
            head,
            body,
            foot,
            what: "command",
        },
    );
    let height = (lines.len() as u16 + 2).min(max_height);
    let rect = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    clear_rows(frame, theme, area, rect);
    frame.render_widget(Clear, rect);
    frame.render_widget(Block::default().style(theme.surface()), rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.ask())
        .title(Span::styled(
            format!(" ? allow {} ", approval.tool),
            theme.ask(),
        ));
    frame.render_widget(Paragraph::new(lines).block(block), rect);
}

/// A pop-up's rows, edge to edge: what the chat shows on them is blanked
/// across the whole width before the box is drawn, so no cut-off words of
/// the lines behind it peek out at its sides.
fn clear_rows(frame: &mut Frame, theme: &Theme, area: Rect, rect: Rect) {
    let band = Rect {
        x: area.x,
        width: area.width,
        ..rect
    };
    frame.render_widget(Clear, band);
    frame.render_widget(Block::default().style(theme.base()), band);
}

/// The secret prompt: masked fields are bullets, never their text.
fn render_secret(frame: &mut Frame, app: &App, theme: &Theme, area: Rect) {
    let Some(view) = &app.secret else {
        return;
    };
    let width = area.width.saturating_sub(4).clamp(20, 100);
    let inner_width = width.saturating_sub(2) as usize;
    // The help text scrolls; the fields (the one being typed into among
    // them) and the keys always show.
    let body = wrapped_lines(
        &crate::app::sanitize(&view.detail),
        theme.muted(),
        inner_width,
    );
    let mut fields: Vec<Line<'static>> = Vec::new();
    for (i, field) in view.fields.iter().enumerate() {
        let value = if i < view.index {
            view.values.get(i)
        } else if i == view.index {
            Some(&view.input)
        } else {
            None
        };
        let shown = match value {
            Some(v) if field.masked => "•".repeat(v.chars()),
            Some(v) => crate::app::sanitize(v.expose()).replace('\n', " "),
            None => String::new(),
        };
        let marker = if i == view.index { "› " } else { "  " };
        let mut spans = vec![
            Span::styled(marker.to_string(), theme.ask()),
            Span::styled(
                format!("{}: ", crate::app::sanitize(&field.label)),
                theme.ask(),
            ),
            Span::raw(shown),
        ];
        if i == view.index && field.masked {
            spans.push(Span::styled("  (hidden)".to_string(), theme.muted()));
        }
        push_wrapped(&mut fields, spans, inner_width, 4);
    }
    let keys = wrapped(
        vec![Span::styled(
            if view.index + 1 >= view.fields.len() {
                "Enter saves · Esc cancels"
            } else {
                "Enter moves to the next field · Esc cancels"
            },
            theme.muted(),
        )],
        inner_width,
        0,
    );
    let max_height = area.height.saturating_sub(2).max(5);
    let lines = modal_lines(
        app,
        theme,
        max_height.saturating_sub(2) as usize,
        inner_width,
        Modal {
            head: Vec::new(),
            body,
            foot: vec![Foot::Keep(fields), Foot::Blank, Foot::Keep(keys)],
            what: "text",
        },
    );
    let height = (lines.len() as u16 + 2).min(max_height);
    let rect = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    clear_rows(frame, theme, area, rect);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.ask())
        .title(Span::styled(
            format!(" {} ", crate::app::sanitize(&view.title)),
            theme.ask(),
        ));
    frame.render_widget(Paragraph::new(lines).block(block), rect);
}

/// The picker: a filter line, the matching items (the chosen one
/// highlighted, scrolled into view), and the keys.
fn render_picker(frame: &mut Frame, app: &App, theme: &Theme, area: Rect) {
    let Some(view) = &app.picker else {
        return;
    };
    let width = area.width.saturating_sub(4).clamp(20, 110);
    let inner_width = width.saturating_sub(2) as usize;
    let visible = view.visible();
    let max_height = area.height.saturating_sub(2).max(6);
    // The `/pet` pickers show the pet picked in every state, in the room
    // the list leaves when it keeps a few rows (and a blank before it).
    let keep = visible.len().clamp(1, 5);
    let room = (max_height as usize).saturating_sub(6 + keep + 1);
    let preview = crate::pet::picker_preview(app, view, theme, inner_width, room);
    let mut refused: Vec<Line<'static>> = Vec::new();
    if !view.refused.is_empty() {
        refused.push(Line::default());
        let why = crate::app::sanitize(&view.refused).replace('\n', " ");
        let why = vec![Span::styled(why, theme.bad())];
        push_wrapped(&mut refused, why, inner_width, 0);
    }
    // The keys, on as many rows as they need.
    let keys = if view.allow_delete {
        "↑↓ move · type to filter · Enter opens · Ctrl+D deletes · Esc closes"
    } else {
        "↑↓ move · type to filter · Enter opens · Esc closes"
    };
    let mut foot: Vec<Line<'static>> = Vec::new();
    push_wrapped(
        &mut foot,
        vec![Span::styled(
            format!("{} of {} · {keys}", visible.len(), view.items.len()),
            theme.muted(),
        )],
        inner_width,
        0,
    );
    // Filter line, blank, items, blank, keys; plus the border.
    let rows = (max_height as usize)
        .saturating_sub(
            5 + foot.len() + preview.len() + usize::from(!preview.is_empty()) + refused.len(),
        )
        .max(1);
    let selected = view.selected.min(visible.len().saturating_sub(1));
    let first = selected.saturating_sub(rows.saturating_sub(1));
    let mut lines: Vec<Line<'static>> = Vec::new();
    let filter = if view.filter.is_empty() {
        Span::styled("type to filter".to_string(), theme.muted())
    } else {
        Span::raw(crate::app::sanitize(&view.filter))
    };
    lines.push(Line::from(vec![Span::styled("› ", theme.ask()), filter]));
    lines.push(Line::default());
    if visible.is_empty() {
        lines.push(Line::from(Span::styled(
            "nothing matches".to_string(),
            theme.muted(),
        )));
    }
    for (i, item) in visible.iter().enumerate().skip(first).take(rows) {
        let label = crate::app::sanitize(&item.label).replace('\n', " ");
        let confirming = view.confirm_delete && i == selected;
        let detail = if confirming {
            crate::app::sanitize(&view.delete_prompt).replace('\n', " ")
        } else {
            crate::app::sanitize(&item.detail).replace('\n', " ")
        };
        let detail_style = if confirming {
            theme.bad()
        } else {
            theme.muted()
        };
        let room = inner_width
            .saturating_sub(display_width(&detail) + 4)
            .max(10);
        let label: String = if display_width(&label) > room {
            let mut cut = String::new();
            for c in label.chars() {
                if display_width(&cut) + c.width().unwrap_or(0) + 1 > room {
                    break;
                }
                cut.push(c);
            }
            cut.push('…');
            cut
        } else {
            label
        };
        let (marker, style) = if i == selected {
            ("› ", theme.selected())
        } else {
            ("  ", Style::default())
        };
        lines.push(Line::from(vec![
            Span::styled(marker.to_string(), theme.ask()),
            Span::styled(label, style),
            Span::styled(format!("  {detail}"), detail_style),
        ]));
    }
    if !preview.is_empty() {
        lines.push(Line::default());
        lines.extend(preview);
    }
    lines.extend(refused);
    lines.push(Line::default());
    lines.extend(foot);
    let height = (lines.len() as u16 + 2).min(max_height);
    let rect = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    clear_rows(frame, theme, area, rect);
    frame.render_widget(Clear, rect);
    frame.render_widget(Block::default().style(theme.surface()), rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.ask())
        .title(Span::styled(
            format!(" {} ", crate::app::sanitize(&view.title)),
            theme.ask(),
        ));
    frame.render_widget(Paragraph::new(lines).block(block), rect);
}

fn render_clarify(frame: &mut Frame, app: &App, theme: &Theme, area: Rect) {
    let Some(view) = &app.clarify else {
        return;
    };
    let Some(q) = view.current() else {
        return;
    };
    let width = area.width.saturating_sub(4).clamp(20, 100);
    let inner_width = width.saturating_sub(2) as usize;
    // The question scrolls; the choices, the answer line and the keys
    // always show.
    let body = wrapped_lines(
        &crate::app::sanitize(&q.question),
        Style::default(),
        inner_width,
    );
    let mut choices: Vec<Line<'static>> = Vec::new();
    for (i, choice) in q.choices.iter().enumerate() {
        let mark = if view.picked.get(i).copied().unwrap_or(false) {
            if q.multi_select { "[x]" } else { "(•)" }
        } else if q.multi_select {
            "[ ]"
        } else {
            "( )"
        };
        let recommended = if i == 0 && q.choices.len() > 1 {
            "  (recommended)"
        } else {
            ""
        };
        push_wrapped(
            &mut choices,
            vec![
                Span::styled(format!("{} {mark} ", i + 1), theme.ask()),
                Span::raw(crate::app::sanitize(choice)),
                Span::styled(recommended.to_string(), theme.muted()),
            ],
            inner_width,
            6,
        );
    }
    let typed = if view.input.is_empty() {
        Span::styled(
            if q.choices.is_empty() {
                "type your answer"
            } else {
                "or type your own answer"
            },
            theme.muted(),
        )
    } else {
        Span::raw(crate::app::sanitize(&view.input))
    };
    let answer = vec![Line::from(vec![Span::styled("› ", theme.ask()), typed])];
    let pick_hint = match (q.choices.is_empty(), q.multi_select) {
        (true, _) => "",
        (false, true) => "digits toggle · ",
        (false, false) => "a digit picks · ",
    };
    let keys = wrapped(
        vec![Span::styled(
            format!("{pick_hint}Enter answers (empty skips) · Esc dismisses"),
            theme.muted(),
        )],
        inner_width,
        0,
    );
    let mut foot = Vec::new();
    if !choices.is_empty() {
        foot.push(Foot::Keep(choices));
        foot.push(Foot::Blank);
    }
    foot.extend([Foot::Keep(answer), Foot::Blank, Foot::Explain(keys)]);
    let max_height = area.height.saturating_sub(2).max(5);
    let lines = modal_lines(
        app,
        theme,
        max_height.saturating_sub(2) as usize,
        inner_width,
        Modal {
            head: Vec::new(),
            body,
            foot,
            what: "question",
        },
    );
    let height = (lines.len() as u16 + 2).min(max_height);
    let rect = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    clear_rows(frame, theme, area, rect);
    frame.render_widget(Clear, rect);
    frame.render_widget(Block::default().style(theme.surface()), rect);
    let title = if view.questions.len() > 1 {
        format!(
            " ? question {} of {} ",
            view.index + 1,
            view.questions.len()
        )
    } else {
        " ? question ".to_string()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.ask())
        .title(Span::styled(title, theme.ask()));
    frame.render_widget(Paragraph::new(lines).block(block), rect);
}

// ---- running work: the dock and the monitor ----

/// Rows the dock shows at most (more: a line says how many are left out).
const DOCK_ROWS: usize = 6;
/// Queued messages the dock lists.
const DOCK_QUEUED: usize = 2;

/// `42s`, `3m 05s`, `1h 02m`.
fn elapsed(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60),
    }
}

/// `spans` cut to `width` display columns (an ellipsis where cut).
fn fit(spans: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for span in spans {
        let w = display_width(&span.content);
        if used + w <= width {
            used += w;
            out.push(span);
            continue;
        }
        let mut cut = String::new();
        for c in span.content.chars() {
            let cw = c.width().unwrap_or(0);
            if used + cw + 1 > width {
                break;
            }
            used += cw;
            cut.push(c);
        }
        cut.push('…');
        out.push(Span::styled(cut, span.style));
        break;
    }
    Line::from(out)
}

/// The mark and word for an item's state.
fn work_mark(item: &WorkItem) -> (&'static str, &'static str) {
    match (item.state, item.kind) {
        (WorkState::Running, WorkKind::Helper) => ("◆", "running"),
        (WorkState::Running, WorkKind::Process) => ("⚙", "running"),
        (WorkState::Done, _) => ("✓", "finished"),
        (WorkState::Failed, _) => ("✗", "failed"),
        (WorkState::Stopped, _) => ("■", "stopped"),
    }
}

fn work_style(item: &WorkItem, theme: &Theme) -> Style {
    match item.state {
        WorkState::Running => theme.ask(),
        WorkState::Done => theme.ok(),
        WorkState::Failed | WorkState::Stopped => theme.bad(),
    }
}

/// One item on one line: mark, id, time, model, label, last activity.
fn work_spans(item: &WorkItem, theme: &Theme) -> Vec<Span<'static>> {
    let (mark, word) = work_mark(item);
    let mut spans = vec![
        Span::styled(format!("{mark} "), work_style(item, theme)),
        Span::raw(format!("{}  ", item.id)),
    ];
    let time = if item.state == WorkState::Running {
        elapsed(item.secs)
    } else {
        format!("{word} after {}", elapsed(item.secs))
    };
    spans.push(Span::styled(format!("{time}  "), theme.muted()));
    if let Some(model) = &item.model {
        spans.push(Span::styled(format!("{model}  "), theme.muted()));
    }
    spans.push(Span::raw(item.label.clone()));
    if item.state == WorkState::Running && !item.activity.is_empty() {
        spans.push(Span::styled(format!("  {}", item.activity), theme.muted()));
    }
    spans
}

/// The live dock above the status line: running helpers and background
/// processes (and those that just ended), the standing goal and the queued
/// messages; one summary line when folded (Alt+R or F7). Empty when there is
/// nothing to show.
pub fn dock_lines(app: &App, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    if !app.dock_visible() {
        return Vec::new();
    }
    let items = app.dock_items();
    let running = |kind: WorkKind| {
        items
            .iter()
            .filter(|w| w.kind == kind && w.state == WorkState::Running)
            .count()
    };
    let (helpers, processes) = (running(WorkKind::Helper), running(WorkKind::Process));
    let hint = |folded: bool| {
        Span::styled(
            format!(
                "   ctrl+t monitor · alt+r {}",
                if folded { "expand" } else { "fold" }
            ),
            theme.muted(),
        )
    };
    if app.dock_compact {
        let mut parts: Vec<String> = Vec::new();
        if helpers > 0 {
            parts.push(format!(
                "◆ {helpers} helper{}",
                if helpers == 1 { "" } else { "s" }
            ));
        }
        if processes > 0 {
            parts.push(format!(
                "⚙ {processes} process{}",
                if processes == 1 { "" } else { "es" }
            ));
        }
        let ended = items.len() - helpers - processes;
        if ended > 0 {
            parts.push(format!("{ended} just ended"));
        }
        if let Some(goal) = &app.status.goal {
            parts.push(format!("◎ goal {goal}"));
        }
        if !app.queued_preview.is_empty() {
            parts.push(format!("{} queued", app.queued_preview.len()));
        }
        if let Some(row) = app.tasks.dock_rows(theme, true, 1).into_iter().next() {
            let text: String = row.iter().map(|s| s.content.as_ref()).collect();
            parts.insert(0, text.trim().to_string());
        }
        return vec![fit(
            vec![
                Span::styled(format!(" {}", parts.join(" · ")), theme.ask()),
                hint(true),
            ],
            width,
        )];
    }
    let mut rows: Vec<Vec<Span<'static>>> = Vec::new();
    if let Some(goal) = &app.status.goal {
        rows.push(vec![
            Span::styled("◎ ", theme.ask()),
            Span::styled("goal  ", theme.muted()),
            Span::raw(goal.clone()),
        ]);
    }
    // The task list first: what Oscar works through.
    let task_room = if items.is_empty() && app.queued_preview.is_empty() {
        DOCK_ROWS - 1
    } else {
        3
    };
    rows.extend(app.tasks.dock_rows(theme, false, task_room));
    for item in &items {
        rows.push(work_spans(item, theme));
    }
    for text in app.queued_preview.iter().take(DOCK_QUEUED) {
        rows.push(vec![
            Span::styled("… ", theme.muted()),
            Span::styled("queued  ", theme.muted()),
            Span::raw(text.clone()),
        ]);
    }
    if app.queued_preview.len() > DOCK_QUEUED {
        rows.push(vec![Span::styled(
            format!(
                "  +{} more queued (/queue lists them)",
                app.queued_preview.len() - DOCK_QUEUED
            ),
            theme.muted(),
        )]);
    }
    if rows.len() > DOCK_ROWS {
        let hidden = rows.len() - (DOCK_ROWS - 1);
        rows.truncate(DOCK_ROWS - 1);
        rows.push(vec![Span::styled(
            format!("  +{hidden} more · ctrl+t opens the monitor"),
            theme.muted(),
        )]);
    }
    if let Some(first) = rows.first_mut() {
        first.push(hint(false));
    }
    rows.into_iter()
        .map(|mut spans| {
            spans.insert(0, Span::raw(" "));
            fit(spans, width)
        })
        .collect()
}

/// The work monitor: every helper and background process of this
/// conversation, the selected one's log, and the keys.
fn render_monitor(frame: &mut Frame, app: &App, theme: &Theme, area: Rect) {
    let Some(monitor) = &app.monitor else {
        return;
    };
    frame.render_widget(Clear, area);
    frame.render_widget(Block::default().style(theme.base()), area);
    let running = app
        .work
        .iter()
        .filter(|w| w.state == WorkState::Running)
        .count();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.ask())
        .title(Span::styled(
            format!(" work · {running} running · {} in all ", app.work.len()),
            theme.ask(),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let width = inner.width as usize;
    let height = inner.height as usize;
    let selected = app.monitor_index();
    let item = selected.and_then(|i| app.work.get(i));

    // The bottom: what typing does now, a note, the keys.
    let mut footer: Vec<Line<'static>> = Vec::new();
    if let (Some(text), Some(item)) = (&monitor.steer, item) {
        footer.push(fit(
            vec![
                Span::styled(format!("steer {} › ", item.id), theme.ask()),
                Span::raw(text.clone()),
                Span::styled("▏", theme.ask()),
            ],
            width,
        ));
        footer.push(fit(
            vec![Span::styled(
                "enter sends it (the helper takes it after its next tool result) · esc cancels",
                theme.muted(),
            )],
            width,
        ));
    } else if let (true, Some(item)) = (monitor.confirm_stop, item) {
        footer.push(fit(
            vec![
                Span::styled(format!("stop {} ({})? ", item.id, item.label), theme.bad()),
                Span::styled("y stops it · any other key keeps it", theme.ask()),
            ],
            width,
        ));
    } else {
        if let Some(note) = &monitor.note {
            footer.push(fit(vec![Span::styled(note.clone(), theme.ask())], width));
        }
        footer.push(fit(
            vec![Span::styled(
                "↑↓ select · enter log · s steer · x stop · pgup/pgdn scroll · esc back to the chat",
                theme.muted(),
            )],
            width,
        ));
    }

    let body = height.saturating_sub(footer.len() + 1);
    let mut lines: Vec<Line<'static>> = Vec::new();
    if app.work.is_empty() {
        lines.push(fit(
            vec![Span::styled(
                "Nothing runs in this conversation. Helpers started with task (background) \
                 and background commands show here."
                    .to_string(),
                theme.muted(),
            )],
            width,
        ));
    }
    // The list: with the log open it keeps a third of the room, scrolled
    // to keep the selection in view.
    let list_room = if monitor.log_open {
        (body / 3).max(3).min(body)
    } else {
        body
    };
    let at = selected.unwrap_or(0);
    let first = at.saturating_sub(list_room.saturating_sub(1));
    for (i, work) in app.work.iter().enumerate().skip(first).take(list_room) {
        let picked = Some(i) == selected;
        let mut spans = work_spans(work, theme);
        if picked {
            spans = spans
                .into_iter()
                .map(|s| Span::styled(s.content, theme.selected()))
                .collect();
        }
        spans.insert(
            0,
            Span::styled(if picked { "› " } else { "  " }, theme.ask()),
        );
        lines.push(fit(spans, width));
    }
    if monitor.log_open
        && let Some(item) = item
    {
        lines.push(Line::default());
        lines.push(fit(
            vec![Span::styled(
                format!("── {} · {} ", item.id, item.label),
                theme.ask(),
            )],
            width,
        ));
        let room = body.saturating_sub(lines.len());
        if item.log.is_empty() {
            lines.push(Line::from(Span::styled(
                "(nothing yet)".to_string(),
                theme.muted(),
            )));
        } else {
            let end = item
                .log
                .len()
                .saturating_sub(monitor.scroll.min(item.log.len()));
            let start = end.saturating_sub(room);
            for line in &item.log[start..end] {
                lines.push(fit(vec![Span::raw(line.clone())], width));
            }
        }
    }
    lines.truncate(body);
    while lines.len() < height.saturating_sub(footer.len()) {
        lines.push(Line::default());
    }
    lines.extend(footer);
    frame.render_widget(Paragraph::new(lines), inner);
}
