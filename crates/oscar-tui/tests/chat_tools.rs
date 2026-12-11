//! The approval box's keys, the transcript browser, the command palette,
//! timestamps, `/verbose`, the status line's fields and the transcript left
//! in the scrollback on leaving.

use oscar_tui::ratatui::Terminal;
use oscar_tui::ratatui::backend::TestBackend;
use oscar_tui::ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use oscar_tui::{
    Action, App, ApprovalView, Completer, Depth, PromptEntry, Status, Theme, Timestamps, ToolDetail,
};

fn app() -> App {
    App::new(
        Status {
            version: "0.0.1".into(),
            provider: "opencode-go".into(),
            model: "deepseek-v4.1-flash".into(),
            workspace: "/root/oscar-test-ws".into(),
            approve: "ask".into(),
            sandbox: "host".into(),
            session: "s-1".into(),
            ..Default::default()
        },
        Completer {
            skills: vec![("deploy-checklist".into(), "steps before a deploy".into())],
            quick: vec![("gpu".into(), "nvidia-smi".into())],
            ..Default::default()
        },
    )
}

fn key(app: &mut App, code: KeyCode) -> Action {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl(app: &mut App, c: char) -> Action {
    app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        key(app, KeyCode::Char(c));
    }
}

fn screen(app: &App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let theme = Theme::new(Depth::None);
    terminal
        .draw(|f| oscar_tui::render(f, app, &theme))
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    let mut out = String::new();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            out.push_str(buffer[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn status_line(app: &App, width: u16) -> String {
    let shown = screen(app, width, 30);
    shown
        .lines()
        .rev()
        .find(|l| l.contains('●') || oscar_tui::app::SPINNER.iter().any(|f| l.contains(f)))
        .unwrap_or("")
        .to_string()
}

fn ask(scope: bool) -> ApprovalView {
    ApprovalView {
        tool: "bash".into(),
        reason: "shell command requires approval".into(),
        detail: "cargo publish".into(),
        session_scope: scope.then(|| "this exact command".into()),
        always: scope.then(|| "cargo publish".into()),
    }
}

#[test]
fn the_approval_box_takes_o_s_a_d_and_an_instruction() {
    let mut a = app();
    a.approval = Some(ask(true));
    let shown = screen(&a, 110, 30);
    for label in [
        "[o] allow once",
        "[s] allow for this session",
        "[d] deny",
        "[a] always allow",
        "[i] deny and tell Oscar what to do instead",
    ] {
        assert!(shown.contains(label), "{label}: {shown}");
    }
    assert_eq!(key(&mut a, KeyCode::Char('o')), Action::Approve(true));
    a.approval = Some(ask(true));
    assert_eq!(key(&mut a, KeyCode::Char('d')), Action::Approve(false));
    assert!(a.approval.is_none());

    // `i`: type what to do instead; Enter denies with it.
    a.approval = Some(ask(true));
    assert_eq!(key(&mut a, KeyCode::Char('i')), Action::None);
    assert!(a.approval.is_some(), "still asking");
    typed(&mut a, "do a dry run");
    a.on_event(Event::Paste(" first\nplease".into()));
    assert!(screen(&a, 110, 30).contains("instead › do a dry run first please"));
    // Letters type now; they choose nothing.
    assert!(a.approval.is_some());
    key(&mut a, KeyCode::Backspace);
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::DenyWithInstruction("do a dry run first pleas".into())
    );
    assert!(a.approval.is_none() && a.approval_note.is_none());
    assert!(a.editor.is_empty(), "nothing reached the draft");

    // Esc goes back to the choices; an empty instruction is a plain deny.
    a.approval = Some(ask(false));
    key(&mut a, KeyCode::Char('i'));
    typed(&mut a, "x");
    assert_eq!(key(&mut a, KeyCode::Esc), Action::None);
    assert!(a.approval.is_some() && a.approval_note.is_none());
    key(&mut a, KeyCode::Char('i'));
    assert_eq!(key(&mut a, KeyCode::Enter), Action::Approve(false));
    // A dangerous command offers no session or always choice.
    a.approval = Some(ask(false));
    assert_eq!(key(&mut a, KeyCode::Char('a')), Action::None);
    assert_eq!(key(&mut a, KeyCode::Char('s')), Action::None);
    assert_eq!(ctrl(&mut a, 'c'), Action::Approve(false));
}

fn prompts() -> Vec<PromptEntry> {
    [
        "plan the trip",
        "book the train\nsecond line",
        "find a hotel",
    ]
    .iter()
    .enumerate()
    .map(|(i, text)| PromptEntry {
        id: format!("{}", i * 4 + 1),
        text: text.to_string(),
        reply: format!("reply {i}"),
        at: format!("10:0{i}"),
    })
    .collect()
}

#[test]
fn esc_twice_opens_the_browser_and_enter_edits_an_earlier_message() {
    let mut a = app();
    key(&mut a, KeyCode::Esc);
    assert_eq!(key(&mut a, KeyCode::Esc), Action::RewindEdit);
    // The CLI opens the browser with the session's messages.
    a.open_transcript(prompts());
    let shown = screen(&a, 120, 30);
    assert!(shown.contains("earlier messages"), "{shown}");
    assert!(
        shown.contains("› 10:02 find a hotel"),
        "newest picked: {shown}"
    );
    assert!(shown.contains("book the train …"), "{shown}");
    assert!(shown.contains("• reply 0"), "{shown}");
    assert!(shown.contains("3 of 3"), "{shown}");
    // Looking changes nothing; typing goes nowhere.
    typed(&mut a, "zz");
    assert!(a.editor.is_empty());
    key(&mut a, KeyCode::Up);
    key(&mut a, KeyCode::Up);
    key(&mut a, KeyCode::Up);
    assert_eq!(a.transcript.as_ref().unwrap().selected, 0);
    key(&mut a, KeyCode::Down);
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::EditFrom {
            id: "5".into(),
            text: "book the train\nsecond line".into()
        }
    );
    assert!(a.transcript.is_none());
    assert_eq!(a.editor.text(), "book the train\nsecond line");
    assert_eq!(a.editing_from.as_deref(), Some("5"));
    assert!(screen(&a, 140, 30).contains("editing an earlier message"));
    // Sending: the CLI forks there; the id stays for it to take.
    key(&mut a, KeyCode::End);
    typed(&mut a, " by night");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Submit("book the train\nsecond line by night".into())
    );
    assert_eq!(a.editing_from.as_deref(), Some("5"));
}

#[test]
fn the_browser_forks_with_f_and_esc_esc_drops_an_edit() {
    let mut a = app();
    a.open_transcript(prompts());
    assert_eq!(
        key(&mut a, KeyCode::Char('f')),
        Action::ForkFrom {
            id: "9".into(),
            text: "find a hotel".into()
        }
    );
    assert!(a.transcript.is_none());
    // Esc closes without a choice.
    a.open_transcript(prompts());
    assert_eq!(key(&mut a, KeyCode::Esc), Action::None);
    assert!(a.transcript.is_none());
    assert!(a.editing_from.is_none());
    // An edit is dropped with Esc, Esc (or Ctrl-C).
    a.open_transcript(prompts());
    key(&mut a, KeyCode::Enter);
    assert!(a.editing_from.is_some());
    key(&mut a, KeyCode::Esc);
    key(&mut a, KeyCode::Esc);
    assert!(a.editing_from.is_none());
    assert!(a.editor.is_empty());
    a.open_transcript(prompts());
    key(&mut a, KeyCode::Enter);
    ctrl(&mut a, 'c');
    assert!(a.editing_from.is_none() && a.editor.is_empty());
    // Nothing to browse: a note instead.
    a.open_transcript(Vec::new());
    assert!(a.transcript.is_none());
}

#[test]
fn ctrl_p_searches_commands_skills_and_quick_commands() {
    let mut a = app();
    assert_eq!(ctrl(&mut a, 'p'), Action::None);
    let picker = a.picker.as_ref().expect("the palette");
    assert!(picker.fuzzy);
    // Letters in order are enough.
    typed(&mut a, "cmprs");
    let first = a.picker.as_ref().unwrap().visible()[0].id.clone();
    assert_eq!(first, "/compress ");
    // A command that takes arguments goes to the input box.
    assert_eq!(key(&mut a, KeyCode::Enter), Action::None);
    assert_eq!(a.editor.text(), "/compress ");
    assert!(a.picker.is_none());
    // One that takes none runs.
    a.editor.clear();
    ctrl(&mut a, 'p');
    typed(&mut a, "status");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Submit("/status".into())
    );
    // Skills and quick commands are there too.
    ctrl(&mut a, 'p');
    typed(&mut a, "deploy");
    let shown = screen(&a, 120, 30);
    assert!(shown.contains("/deploy-checklist"), "{shown}");
    assert!(shown.contains("skill: steps before a deploy"), "{shown}");
    key(&mut a, KeyCode::Esc);
    ctrl(&mut a, 'p');
    typed(&mut a, "gpu");
    assert_eq!(key(&mut a, KeyCode::Enter), Action::Submit("/gpu".into()));
}

fn clock() -> String {
    "2026-11-23 14:02:05".into()
}

#[test]
fn timestamps_show_beside_messages_when_asked() {
    let mut a = app();
    a.clock = Some(clock);
    a.user("hello");
    a.delta("hi there");
    a.notice("a notice");
    assert!(screen(&a, 100, 40).contains("you › hello"));
    assert!(!screen(&a, 100, 40).contains("14:02"), "off by default");
    a.timestamps = Timestamps::Time;
    let shown = screen(&a, 100, 40);
    assert!(shown.contains("14:02 you › hello"), "{shown}");
    assert!(shown.contains("14:02 oscar › hi there"), "{shown}");
    assert!(!shown.contains("14:02 a notice"));
    a.timestamps = Timestamps::Full;
    assert!(screen(&a, 100, 40).contains("2026-11-23 14:02:05 you › hello"));
    assert_eq!(Timestamps::parse("FULL"), Some(Timestamps::Full));
    assert_eq!(Timestamps::parse("sometimes"), None);
}

#[test]
fn verbose_levels_hide_or_open_tool_cards() {
    let mut a = app();
    a.tool_call("write_file", "notes.md");
    a.tool_result("write_file", true);
    a.tool_output(
        "write_file",
        vec![oscar_tui::DiffLine::Added("first line".into())],
        "wrote notes.md",
    );
    let normal = screen(&a, 100, 40);
    assert!(normal.contains("✓ write_file  notes.md"));
    assert!(normal.contains("+ first line"));
    assert!(!normal.contains("wrote notes.md"));
    a.tool_detail = ToolDetail::Brief;
    let brief = screen(&a, 100, 40);
    assert!(brief.contains("✓ write_file") && !brief.contains("+ first line"));
    a.tool_detail = ToolDetail::Full;
    assert!(screen(&a, 100, 40).contains("│ wrote notes.md"));
    a.tool_detail = ToolDetail::Off;
    assert!(!screen(&a, 100, 40).contains("write_file"));
    assert_eq!(ToolDetail::Off.next(), ToolDetail::Brief);
    assert_eq!(ToolDetail::Full.next(), ToolDetail::Off);
    assert_eq!(ToolDetail::parse("verbose"), Some(ToolDetail::Full));
}

#[test]
fn the_status_line_shows_branch_speed_cache_and_drops_fields_to_fit() {
    let mut a = app();
    a.status.branch = Some("main".into());
    a.status.context = Some("42%".into());
    a.status.tokens_per_sec = Some(38);
    a.status.cache_hit = Some(63);
    a.status.compressions = 2;
    a.status.session_started = Some(std::time::Instant::now());
    let wide = status_line(&a, 220);
    for part in [
        "/root/oscar-test-ws (main)",
        "context 42%",
        "38 tok/s",
        "cache 63%",
        "compressed 2×",
        "up 0s",
        "s-1",
    ] {
        assert!(wide.contains(part), "{part}: {wide}");
    }
    // Narrow: the least important fields go first; the model stays.
    let narrow = status_line(&a, 70);
    assert!(narrow.contains("deepseek-v4.1-flash"), "{narrow}");
    assert!(narrow.contains("context 42%"), "{narrow}");
    assert!(!narrow.contains("compressed"), "{narrow}");
    assert!(!narrow.contains("cache"), "{narrow}");
    // `status_fields` picks and orders them.
    a.status.fields = vec!["context".into(), "model".into(), "branch".into()];
    let picked = status_line(&a, 160);
    assert!(
        picked.contains("context 42% │ opencode-go · deepseek-v4.1-flash │ ⎇ main"),
        "{picked}"
    );
    assert!(!picked.contains("approvals"), "{picked}");
    // While busy, the turn's time.
    a.status.fields.clear();
    a.status.busy = true;
    a.status.turn_started = Some(std::time::Instant::now());
    assert!(status_line(&a, 220).contains("working 0s"));
}

/// While Oscar works, the status line's dot is a spinner that moves on with
/// the turn's time; it stands still while an approval waits for the user,
/// and is the still dot again when Oscar is idle.
#[test]
fn the_status_dot_spins_while_oscar_works_and_stands_still_for_the_user() {
    use oscar_tui::app::SPINNER;
    use oscar_tui::view::spinner_frame;
    use std::time::Duration;
    assert_eq!(spinner_frame(Duration::ZERO), "⠋");
    assert_eq!(spinner_frame(Duration::from_millis(250)), "⠹");
    assert_eq!(spinner_frame(Duration::from_millis(1_050)), "⠋", "it wraps");

    let mut a = app();
    assert!(!a.spinning() && !a.spinner_animating());
    a.status.busy = true;
    a.status.turn_started = Some(std::time::Instant::now());
    assert!(a.spinning() && a.spinner_animating());
    let line = status_line(&a, 220);
    assert!(
        SPINNER
            .iter()
            .any(|f| line.contains(&format!("{f} working"))),
        "{line}"
    );
    assert!(!line.contains('●'), "{line}");

    // Without the terminal's focus no frame redraws are asked for; the
    // once-a-second redraw still moves it on.
    a.focused = Some(false);
    assert!(a.spinning() && !a.spinner_animating());
    a.focused = Some(true);

    // An approval waits for the user: the dot stands still.
    a.approval = Some(ask(false));
    assert!(!a.spinning() && !a.spinner_animating());
    let waiting = status_line(&a, 220);
    assert!(waiting.contains("● working"), "{waiting}");
    a.approval = None;

    a.status.busy = false;
    a.status.turn_started = None;
    let idle = status_line(&a, 220);
    assert!(idle.contains('●') && !idle.contains("working"), "{idle}");
}

/// A spinner tick draws only the status line again, over the last full
/// frame: the rest of the screen stays exactly as it was (the transcript is
/// not laid out again), the input cursor stays put, and a screen whose size
/// changed is drawn in full instead.
#[test]
fn a_spinner_tick_draws_only_the_status_line_again() {
    use oscar_tui::ratatui::backend::Backend;
    use oscar_tui::ratatui::buffer::Buffer;
    use std::time::{Duration, Instant};
    let mut a = app();
    for i in 0..30 {
        a.user(&format!("question {i}"));
        a.delta("an answer\n\nwith **markdown** and `code`");
    }
    a.status.busy = true;
    a.status.turn_started = Some(Instant::now());
    let theme = Theme::new(Depth::None);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let last = terminal
        .draw(|f| oscar_tui::render(f, &a, &theme))
        .unwrap()
        .buffer
        .clone();
    let cursor = terminal.backend_mut().get_cursor_position().unwrap();
    let status_y = a.drawn_status.get().expect("a status line").y;

    // Later in the turn; an entry added since shows only with the next full
    // frame.
    a.status.turn_started = Some(Instant::now() - Duration::from_millis(2_350));
    a.user("drawn by the next full frame");
    let mut ticked = false;
    terminal
        .draw(|f| ticked = oscar_tui::view::render_spinner_tick(f, &a, &theme, &last))
        .unwrap();
    assert!(ticked);
    let now = terminal.backend().buffer().clone();
    let row =
        |b: &Buffer, y: u16| -> String { (0..b.area.width).map(|x| b[(x, y)].symbol()).collect() };
    for y in (0..now.area.height).filter(|y| *y != status_y) {
        assert_eq!(row(&now, y), row(&last, y), "row {y}");
    }
    assert!(
        row(&last, status_y).contains("working 0s"),
        "{}",
        row(&last, status_y)
    );
    assert!(
        row(&now, status_y).contains("working 2s"),
        "{}",
        row(&now, status_y)
    );
    assert_eq!(
        terminal.backend_mut().get_cursor_position().unwrap(),
        cursor
    );

    terminal.backend_mut().resize(80, 24);
    let mut ticked = true;
    terminal
        .draw(|f| ticked = oscar_tui::view::render_spinner_tick(f, &a, &theme, &last))
        .unwrap();
    assert!(!ticked, "another size: the whole screen is drawn");
}

#[test]
fn the_token_count_grows_with_each_model_call_of_a_running_turn() {
    let mut a = app();
    a.status.tokens = 1_000;
    a.status.busy = true;
    assert!(status_line(&a, 220).contains("1k tokens used"));
    // Each call of the running turn counts as it comes.
    a.call_tokens(15_000);
    a.call_tokens(16_500);
    assert!(status_line(&a, 220).contains("33k tokens used"));
    // The finished turn's total replaces what its calls counted.
    a.finish_turn(31_600, "[done]");
    assert!(status_line(&a, 220).contains("33k tokens used"));
    assert_eq!(a.status.tokens, 32_600);
    // A turn that did not finish keeps what it used when the next starts.
    a.call_tokens(900);
    a.start_turn_tokens();
    assert_eq!((a.status.tokens, a.status.turn_tokens), (33_500, 0));
    // With a price: what it cost, not a token total that reads like the
    // context's size.
    a.status.cost = Some("$0.01".into());
    let line = status_line(&a, 220);
    assert!(
        line.contains("$0.01 spent") && !line.contains("tokens used"),
        "{line}"
    );
}

#[test]
fn the_context_field_shows_its_size_and_share() {
    assert_eq!(oscar_tui::short_count(950), "950");
    assert_eq!(oscar_tui::short_count(3_609), "3.6k");
    assert_eq!(oscar_tui::short_count(24_400), "24k");
    assert_eq!(oscar_tui::short_count(670_333), "670k");
    assert_eq!(oscar_tui::short_count(1_048_576), "1M");
    assert_eq!(oscar_tui::short_count(1_250_000), "1.2M");
    let mut a = app();
    a.status.context = Some("25k · 3%".into());
    assert!(status_line(&a, 220).contains("context 25k · 3%"));
}

#[test]
fn the_context_field_is_coloured_by_how_full_the_window_is() {
    use oscar_tui::ratatui::style::Color;
    let colour_of = |label: &str| {
        let mut a = app();
        a.status.context = Some(label.into());
        let mut terminal = Terminal::new(TestBackend::new(200, 10)).unwrap();
        let theme = Theme::new(Depth::TrueColor);
        terminal.draw(|f| oscar_tui::render(f, &a, &theme)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        let y = (0..buffer.area.height)
            .rev()
            .find(|&y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect::<String>()
                    .contains("context")
            })
            .unwrap();
        let row: String = (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol().to_string())
            .collect();
        let at = row.find(label).unwrap();
        let x = row[..at].chars().count() as u16;
        buffer[(x, y)].fg
    };
    let green = colour_of("12%");
    let yellow = colour_of("64%");
    let red = colour_of("91%");
    assert!(matches!(green, Color::Rgb(..)));
    assert_ne!(green, yellow);
    assert_ne!(yellow, red);
    assert_ne!(green, red);
    // With the size in front, the share decides: 91k is not 91%.
    assert_eq!(colour_of("91k · 9%"), green);
    assert_eq!(colour_of("640k · 64%"), yellow);
}

#[test]
fn leaving_prints_the_last_exchanges_as_text() {
    let mut a = app();
    for i in 1..=4 {
        a.user(&format!("question {i}"));
        a.delta(&format!("**answer** {i}"));
    }
    let theme = Theme::new(Depth::TrueColor);
    let plain = oscar_tui::transcript_text(&a, &theme, 80, 2, false);
    assert!(!plain.contains("question 2"), "{plain}");
    assert!(plain.contains("you › question 3"), "{plain}");
    assert!(plain.contains("oscar › answer 4"), "{plain}");
    assert!(!plain.contains("\u{1b}["), "plain text");
    assert!(!plain.contains("A I   A G E N T"), "no banner");
    let coloured = oscar_tui::transcript_text(&a, &theme, 80, 1, true);
    assert!(coloured.contains("\u{1b}[") && coloured.contains("question 4"));
    assert!(!coloured.contains("question 3"));
    assert_eq!(oscar_tui::transcript_text(&a, &theme, 80, 0, false), "");
    assert_eq!(
        oscar_tui::transcript_text(&app(), &theme, 80, 5, false),
        "",
        "nothing said yet"
    );
}

#[test]
fn focus_changes_are_remembered() {
    let mut a = app();
    assert_eq!(a.focused, None);
    a.on_event(Event::FocusLost);
    assert_eq!(a.focused, Some(false));
    a.on_event(Event::FocusGained);
    assert_eq!(a.focused, Some(true));
}
