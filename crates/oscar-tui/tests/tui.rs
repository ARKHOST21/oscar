//! The TUI's behaviour through keys and a test backend.

use oscar_tui::ratatui::Terminal;
use oscar_tui::ratatui::backend::TestBackend;
use oscar_tui::ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use oscar_tui::{
    Action, App, ApprovalView, Completer, Depth, Entry, Pet, PetMode, Status, Theme, ToolState,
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
            models: vec!["deepseek-v4.1-flash".into(), "glm-5.3".into()],
            sessions: vec!["s-20261122-160102".into()],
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

#[test]
fn tab_completes_commands_and_their_arguments() {
    let mut a = app();
    typed(&mut a, "/mo");
    assert_eq!(a.suggestions()[0].label, "/model [id]");
    key(&mut a, KeyCode::Tab);
    assert_eq!(a.editor.text(), "/model ");
    typed(&mut a, "gl");
    key(&mut a, KeyCode::Tab);
    assert_eq!(a.editor.text(), "/model glm-5.3");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Submit("/model glm-5.3".into())
    );
    assert!(a.editor.is_empty());

    // Arrow keys move the highlight while the palette is open.
    typed(&mut a, "/m");
    key(&mut a, KeyCode::Down);
    key(&mut a, KeyCode::Tab);
    assert_eq!(a.editor.text(), "/memory ");
}

#[test]
fn enter_picks_the_highlighted_command_and_runs_it_when_it_takes_no_arguments() {
    let mut a = app();
    typed(&mut a, "/und");
    assert_eq!(key(&mut a, KeyCode::Enter), Action::Submit("/undo".into()));
    typed(&mut a, "/mod");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::None,
        "needs an argument: completes only"
    );
    assert_eq!(a.editor.text(), "/model ");
}

/// Seen live: after Tab gave `/model glm-5.3`, Enter picked the next match
/// (`glm-5.3-flash`) instead of sending.
#[test]
fn enter_sends_typed_arguments_as_they_are() {
    let mut a = app();
    a.completer.models.push("glm-5.3-flash".into());
    typed(&mut a, "/model glm-5.3");
    assert!(!a.suggestions().is_empty(), "glm-5.3-flash still matches");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Submit("/model glm-5.3".into())
    );
}

#[test]
fn history_recalls_earlier_lines_and_restores_the_draft() {
    let mut a = app();
    typed(&mut a, "first");
    key(&mut a, KeyCode::Enter);
    typed(&mut a, "second");
    key(&mut a, KeyCode::Enter);
    typed(&mut a, "draft");
    key(&mut a, KeyCode::Up);
    assert_eq!(a.editor.text(), "second");
    key(&mut a, KeyCode::Up);
    assert_eq!(a.editor.text(), "first");
    key(&mut a, KeyCode::Down);
    key(&mut a, KeyCode::Down);
    assert_eq!(a.editor.text(), "draft");
}

#[test]
fn an_open_approval_takes_every_key_and_anything_but_y_denies() {
    let mut a = app();
    let ask = || ApprovalView {
        tool: "bash".into(),
        reason: "shell command requires approval".into(),
        detail: "rm -rf build".into(),
        session_scope: None,
        always: None,
    };
    a.approval = Some(ask());
    typed(&mut a, "x");
    assert!(a.editor.is_empty(), "typing goes nowhere while asked");
    assert!(a.approval.is_some());
    assert_eq!(key(&mut a, KeyCode::Char('y')), Action::Approve(true));
    a.approval = Some(ask());
    assert_eq!(key(&mut a, KeyCode::Esc), Action::Approve(false));
    a.approval = Some(ask());
    assert_eq!(ctrl(&mut a, 'c'), Action::Approve(false));
    a.approval = Some(ask());
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::None,
        "Enter does not approve"
    );
}

#[test]
fn ctrl_c_stops_a_turn_clears_input_then_needs_a_second_press_to_quit() {
    let mut a = app();
    a.status.busy = true;
    assert_eq!(ctrl(&mut a, 'c'), Action::Cancel);
    a.status.busy = false;
    typed(&mut a, "half");
    assert_eq!(ctrl(&mut a, 'c'), Action::None);
    assert!(a.editor.is_empty());
    assert_eq!(ctrl(&mut a, 'c'), Action::None);
    assert_eq!(ctrl(&mut a, 'c'), Action::Quit);
    assert_eq!(ctrl(&mut a, 'd'), Action::Quit);
}

/// What the old "no message while busy" rule protected: a message typed
/// while a turn runs never starts a second, overlapping turn. It redirects,
/// queues or steers instead, as configured; commands still run.
#[test]
fn a_message_typed_while_a_turn_runs_never_starts_a_second_turn() {
    use oscar_tui::BusyMode;
    for (mode, expected) in [
        (
            BusyMode::Interrupt,
            Action::Redirect("another question".into()),
        ),
        (BusyMode::Queue, Action::Queue("another question".into())),
        (BusyMode::Steer, Action::Steer("another question".into())),
    ] {
        let mut a = app();
        a.status.busy = true;
        a.busy_mode = mode;
        typed(&mut a, "another question");
        let action = key(&mut a, KeyCode::Enter);
        assert_eq!(action, expected, "{mode:?}");
        assert!(
            !matches!(action, Action::Submit(_)),
            "never a new turn while busy"
        );
        assert!(a.editor.is_empty());
        // The line is in the history like any other.
        key(&mut a, KeyCode::Up);
        assert_eq!(a.editor.text(), "another question");
        a.editor.clear();
        // Commands still run as commands.
        typed(&mut a, "/cost");
        assert_eq!(key(&mut a, KeyCode::Enter), Action::Submit("/cost".into()));
    }
    // Idle, Enter sends as always.
    let mut a = app();
    typed(&mut a, "hello");
    assert_eq!(key(&mut a, KeyCode::Enter), Action::Submit("hello".into()));
}

#[test]
fn tab_queues_a_draft_for_after_the_turn_but_still_completes_commands() {
    let mut a = app();
    a.status.busy = true;
    typed(&mut a, "then run the tests");
    assert_eq!(
        key(&mut a, KeyCode::Tab),
        Action::Queue("then run the tests".into())
    );
    assert!(a.editor.is_empty());
    typed(&mut a, "/mo");
    assert_eq!(key(&mut a, KeyCode::Tab), Action::None);
    assert_eq!(a.editor.text(), "/model ", "Tab completes a command");
    // Idle: Tab never queues.
    let mut idle = app();
    typed(&mut idle, "words");
    assert_eq!(key(&mut idle, KeyCode::Tab), Action::None);
    assert_eq!(idle.editor.text(), "words");
}

#[test]
fn ctrl_c_clears_a_draft_before_it_stops_the_turn() {
    let mut a = app();
    a.status.busy = true;
    typed(&mut a, "half a thought");
    assert_eq!(ctrl(&mut a, 'c'), Action::None, "the draft goes first");
    assert!(a.editor.is_empty());
    assert_eq!(ctrl(&mut a, 'c'), Action::Cancel, "then the turn stops");
}

/// Unread job results show on the status line, with where to read them;
/// none, nothing.
#[test]
fn unread_inbox_results_show_on_the_status_line() {
    let mut a = app();
    assert!(!screen(&a, 160, 30).contains("/inbox"));
    a.status.inbox = 3;
    let shown = screen(&a, 160, 30);
    assert!(shown.contains("✉ 3 unread · /inbox"), "{shown}");
    // `/inbox` is offered as a command.
    let labels: Vec<String> = oscar_tui::Completer::default()
        .suggest("/inb")
        .into_iter()
        .map(|s| s.label)
        .collect();
    assert!(labels.iter().any(|l| l.starts_with("/inbox")), "{labels:?}");
}

#[test]
fn the_status_line_says_what_enter_does_while_busy() {
    use oscar_tui::BusyMode;
    let mut a = app();
    a.status.busy = true;
    let shown = screen(&a, 160, 30);
    assert!(
        shown.contains("enter redirect · tab queue · ctrl+c stop"),
        "{shown}"
    );
    a.busy_mode = BusyMode::Queue;
    assert!(screen(&a, 160, 30).contains("enter queue · ctrl+c stop"));
    a.busy_mode = BusyMode::Steer;
    a.status.queued = 2;
    a.status.goal = Some("ship v2 · 1/10".into());
    let shown = screen(&a, 200, 30);
    assert!(
        shown.contains("enter steer · tab queue · ctrl+c stop"),
        "{shown}"
    );
    assert!(shown.contains("2 queued"), "{shown}");
    assert!(shown.contains("goal ship v2 · 1/10"), "{shown}");
    // Idle: no hint.
    a.status.busy = false;
    assert!(!screen(&a, 200, 30).contains("ctrl+c stop"));
}

#[test]
fn replies_render_markdown() {
    let mut a = app();
    a.delta(
        "## Plan\n\nThis is **important** and `cargo test` runs it.\n\n- first\n- second\n\n```rust\nfn main() {}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n> a quote",
    );
    let shown = screen(&a, 100, 40);
    assert!(shown.contains("oscar › Plan"), "{shown}");
    assert!(!shown.contains("##"), "{shown}");
    assert!(shown.contains("This is important and cargo test runs it."));
    assert!(!shown.contains("**"));
    assert!(shown.contains("• first") && shown.contains("• second"));
    assert!(shown.contains(" rust "), "the language label: {shown}");
    assert!(shown.contains(" fn main() {}"));
    assert!(!shown.contains("```"));
    assert!(shown.contains("a │ b"), "{shown}");
    assert!(shown.contains("│ a quote"));
}

#[test]
fn file_edits_show_their_diff_and_any_card_expands_with_ctrl_o() {
    use oscar_tui::DiffLine;
    let mut a = app();
    a.tool_call("edit_file", "src/main.rs");
    a.tool_result("edit_file", true);
    let mut diff = vec![
        DiffLine::Removed("let x = 1;".into()),
        DiffLine::Added("let x = 2;".into()),
    ];
    for i in 0..20 {
        diff.push(DiffLine::Added(format!("line {i}")));
    }
    a.tool_output("edit_file", diff, "edited src/main.rs");
    a.tool_call("bash", "ls");
    a.tool_result("bash", true);
    a.tool_output("bash", Vec::new(), "Cargo.toml\nsrc\nREADME.md");
    let shown = screen(&a, 100, 50);
    assert!(shown.contains("- let x = 1;"), "{shown}");
    assert!(shown.contains("+ let x = 2;"));
    assert!(shown.contains("… 10 more lines"), "capped: {shown}");
    assert!(!shown.contains("line 15"));
    assert!(!shown.contains("README.md"), "output folded by default");

    // Ctrl-O picks the newest card; Enter shows its output.
    assert_eq!(ctrl(&mut a, 'o'), Action::None);
    assert!(a.selected_tool.is_some());
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::None,
        "Enter expands, never sends"
    );
    let shown = screen(&a, 100, 50);
    assert!(shown.contains("│ README.md"), "{shown}");
    // Up picks the edit; `o` shows all of its diff.
    key(&mut a, KeyCode::Up);
    key(&mut a, KeyCode::Char('o'));
    let shown = screen(&a, 100, 60);
    assert!(shown.contains("+ line 19"), "{shown}");
    // Esc puts the pick down; typing goes back to the input.
    key(&mut a, KeyCode::Esc);
    assert!(a.selected_tool.is_none());
    typed(&mut a, "ok");
    assert_eq!(a.editor.text(), "ok");
}

#[test]
fn ctrl_o_without_tool_cards_says_so() {
    let mut a = app();
    ctrl(&mut a, 'o');
    assert!(a.selected_tool.is_none());
    assert!(matches!(a.entries.last(), Some(Entry::Notice(n)) if n.contains("No tool calls")));
}

#[test]
fn skills_complete_as_commands_after_the_built_in_ones() {
    let mut a = app();
    a.completer.skills = vec![
        ("deploy-checklist".into(), "Steps before a deploy".into()),
        (
            "model".into(),
            "a skill that shares a built-in's name".into(),
        ),
    ];
    typed(&mut a, "/dep");
    let s = a.suggestions();
    assert_eq!(s[0].replacement, "/deploy-checklist ");
    assert!(s[0].help.starts_with("skill: Steps"));
    a.editor.clear();
    typed(&mut a, "/mod");
    let labels: Vec<String> = a.suggestions().into_iter().map(|s| s.label).collect();
    assert_eq!(labels, vec!["/model [id]"], "the built-in wins");
}

#[test]
fn deltas_stream_into_one_reply_until_a_tool_runs() {
    let mut a = app();
    a.user("hi");
    a.delta("\n\nHel");
    a.delta("lo");
    a.tool_call("read_file", "notes.txt");
    a.tool_result("read_file", true);
    a.delta("Done.");
    let kinds: Vec<String> = a.entries.iter().map(|e| format!("{e:?}")).collect();
    assert_eq!(a.entries[2], Entry::Assistant("Hello".into()), "{kinds:?}");
    assert!(matches!(
        &a.entries[3],
        Entry::Tool {
            state: ToolState::Ok,
            ..
        }
    ));
    assert_eq!(a.entries[4], Entry::Assistant("Done.".into()));
}

#[test]
fn the_screen_shows_the_wordmark_labels_tools_and_status() {
    let mut a = app();
    a.user("read hello.txt");
    a.tool_call("read_file", "hello.txt");
    a.tool_result("read_file", true);
    a.delta("It says hello.");
    a.finish_turn(2888, "[2888 tokens]");
    let shown = screen(&a, 120, 40);
    assert!(
        shown.contains("▄█████▄ ▄██████ ▄██████ ▄█████▄ ██████▄"),
        "{shown}"
    );
    assert!(shown.contains("A I   A G E N T"));
    // Host mode (this fixture): the workspace is where commands start.
    assert!(shown.contains("where commands start; elsewhere needs approval"));
    assert!(shown.contains("you › read hello.txt"));
    assert!(shown.contains("✓ read_file  hello.txt"));
    assert!(shown.contains("oscar › It says hello."));
    assert!(shown.contains(
        "opencode-go · deepseek-v4.1-flash │ /root/oscar-test-ws │ host │ approvals ask │ 2.9k tokens used"
    ));
}

#[test]
fn after_a_reply_that_asks_tab_fills_in_yes() {
    let mut a = app();
    a.user("clean up the logs");
    a.delta("I found 3 old log files. Should I delete them?");
    a.finish_turn(100, "[100 tokens]");
    let shown = screen(&a, 90, 30);
    assert!(
        shown.contains("yes · → or Tab fills it in, or type your own answer"),
        "{shown}"
    );
    assert_eq!(key(&mut a, KeyCode::Tab), Action::None);
    assert_eq!(a.editor.text(), "yes");
    assert_eq!(key(&mut a, KeyCode::Enter), Action::Submit("yes".into()));
}

#[test]
fn the_right_arrow_fills_in_the_suggested_answer_too() {
    let mut a = app();
    a.user("clean up the logs");
    a.delta("Should I delete them?");
    a.finish_turn(100, "[100 tokens]");
    assert_eq!(key(&mut a, KeyCode::Right), Action::None);
    assert_eq!(a.editor.text(), "yes");
    typed(&mut a, ", and the cache");
    key(&mut a, KeyCode::Left);
    key(&mut a, KeyCode::Right);
    assert_eq!(a.editor.text(), "yes, and the cache", "→ moves as usual");
}

#[test]
fn a_question_ends_past_closing_markdown_brackets_and_quotes() {
    for reply in [
        "**Should I deploy it?**",
        "Shall I go on (or skip the tests?)\n\n",
        "Want me to send it as `draft?`",
        "要我删除吗？",
    ] {
        let mut a = app();
        a.user("go");
        a.delta(reply);
        a.finish_turn(10, "[10 tokens]");
        assert_eq!(a.suggested_answer(), Some("yes"), "{reply}");
    }
}

#[test]
fn no_answer_is_suggested_unless_the_last_reply_asks() {
    let mut a = app();
    assert_eq!(a.suggested_answer(), None, "nothing was said yet");
    a.user("clean up the logs");
    a.delta("Done. Is that all? No: the cache is gone too.");
    a.finish_turn(100, "[100 tokens]");
    assert_eq!(a.suggested_answer(), None, "the reply ends in a statement");
    key(&mut a, KeyCode::Tab);
    assert_eq!(a.editor.text(), "", "Tab fills in nothing");
    let shown = screen(&a, 90, 30);
    assert!(shown.contains("Ask Oscar anything"), "{shown}");

    a.user("and the old backups?");
    assert_eq!(a.suggested_answer(), None, "the user's own question");
    a.status.busy = true;
    a.delta("There are two. Should I delete them?");
    assert_eq!(a.suggested_answer(), None, "the turn still runs");
    a.finish_turn(100, "[100 tokens]");
    assert_eq!(a.suggested_answer(), Some("yes"));
    typed(&mut a, "n");
    assert_eq!(
        a.suggested_answer(),
        None,
        "the user types their own answer"
    );
}

#[test]
fn the_idle_input_box_shows_a_hint_instead_of_a_label() {
    let a = app();
    let shown = screen(&a, 90, 30);
    assert!(
        shown.contains("Ask Oscar anything · / for commands"),
        "{shown}"
    );
    let bottom: Vec<&str> = shown.lines().rev().take(4).collect();
    assert!(
        !bottom.iter().any(|l| l.contains("you ›")),
        "no 'you' label on the input box: {bottom:?}"
    );
    let mut busy = app();
    busy.status.busy = true;
    assert!(screen(&busy, 90, 30).contains("oscar is working"));
}

#[test]
fn the_palette_lists_commands_with_help() {
    let mut a = app();
    typed(&mut a, "/");
    let shown = screen(&a, 90, 30);
    assert!(shown.contains("/model [id]"), "{shown}");
    assert!(shown.contains("remove your last message and its reply"));
}

#[test]
fn the_approval_box_shows_the_full_command() {
    let mut a = app();
    a.approval = Some(ApprovalView {
        tool: "bash".into(),
        reason: "shell command requires approval".into(),
        detail: "git push --force origin main".into(),
        session_scope: None,
        always: None,
    });
    let shown = screen(&a, 90, 30);
    assert!(shown.contains("? allow bash"), "{shown}");
    assert!(shown.contains("git push --force origin main"));
    assert!(shown.contains("[y] allow"));
}

/// A command taller than the screen scrolls inside the box (keys and the
/// mouse wheel), the choices always show, and each approval opens at the
/// top of its command.
#[test]
fn a_long_command_scrolls_in_the_approval_box_and_the_choices_stay() {
    use oscar_tui::ratatui::crossterm::event::{Event, MouseEvent, MouseEventKind};
    let long = || ApprovalView {
        tool: "bash".into(),
        reason: "shell command requires approval".into(),
        detail: (1..=80).map(|i| format!("echo step-{i:02}\n")).collect(),
        session_scope: Some("this exact command for the rest of the session".into()),
        always: Some("echo".into()),
    };
    let mut a = app();
    a.ask(long());
    let shown = screen(&a, 100, 30);
    for choice in ["[o] allow once", "[s] allow for this session", "[d] deny"] {
        assert!(shown.contains(choice), "{choice}:\n{shown}");
    }
    assert!(shown.contains("[a] always allow") && shown.contains("Esc denies"));
    assert!(shown.contains("echo step-01"), "{shown}");
    assert!(!shown.contains("echo step-80"), "{shown}");
    assert!(shown.contains("more lines below"), "{shown}");

    // End shows the end; the start scrolls out of the box.
    assert_eq!(key(&mut a, KeyCode::End), Action::None);
    let shown = screen(&a, 100, 30);
    assert!(shown.contains("echo step-80"), "{shown}");
    assert!(!shown.contains("echo step-01"), "{shown}");
    assert!(shown.contains("the command ends here"), "{shown}");
    assert!(shown.contains("[o] allow once"), "{shown}");
    // Down at the end stays at the end.
    key(&mut a, KeyCode::Down);
    assert!(screen(&a, 100, 30).contains("echo step-80"));

    // Home, then a line and a page down.
    key(&mut a, KeyCode::Home);
    assert!(screen(&a, 100, 30).contains("echo step-01"));
    key(&mut a, KeyCode::Down);
    let shown = screen(&a, 100, 30);
    assert!(!shown.contains("echo step-01") && shown.contains("echo step-02"));
    key(&mut a, KeyCode::PageDown);
    let shown = screen(&a, 100, 30);
    assert!(!shown.contains("echo step-02"), "{shown}");
    key(&mut a, KeyCode::PageUp);
    key(&mut a, KeyCode::Up);
    assert!(screen(&a, 100, 30).contains("echo step-01"));

    // The mouse wheel scrolls the command, not the transcript behind it.
    let wheel = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 50,
            row: 10,
            modifiers: KeyModifiers::NONE,
        })
    };
    a.on_event(wheel(MouseEventKind::ScrollDown));
    let shown = screen(&a, 100, 30);
    assert!(!shown.contains("echo step-01"), "{shown}");
    assert_eq!(a.scroll, 0);
    a.on_event(wheel(MouseEventKind::ScrollUp));
    assert!(screen(&a, 100, 30).contains("echo step-01"));

    // Scrolling while typing an instruction (i) too; the text stays.
    key(&mut a, KeyCode::Char('i'));
    typed(&mut a, "use a loop");
    key(&mut a, KeyCode::End);
    let shown = screen(&a, 100, 30);
    assert!(
        shown.contains("echo step-80") && shown.contains("use a loop"),
        "{shown}"
    );
    key(&mut a, KeyCode::Esc);

    // Scrolled keys still answer; the next approval opens at its top.
    key(&mut a, KeyCode::End);
    assert_eq!(key(&mut a, KeyCode::Char('o')), Action::Approve(true));
    a.ask(long());
    assert!(screen(&a, 100, 30).contains("echo step-01"));

    // A small terminal: the choices still show, with a few rows of command
    // (the lines that only explain them give way).
    let shown = screen(&a, 70, 16);
    for choice in [
        "[o] allow once",
        "[d] deny",
        "[a] always allow",
        "[i] deny and tell",
    ] {
        assert!(shown.contains(choice), "{choice}:\n{shown}");
    }
    assert!(
        shown.contains("echo step-01") && shown.contains("echo step-03"),
        "{shown}"
    );
    assert!(
        shown.contains("↓ 77 more lines below · ↑↓ PgUp PgDn End or the wheel"),
        "{shown}"
    );

    // A command that fits has no scrolling note.
    a.ask(ApprovalView {
        detail: "git push --force origin main".into(),
        ..long()
    });
    let shown = screen(&a, 100, 30);
    assert!(shown.contains("git push --force origin main"));
    assert!(!shown.contains("more lines below") && !shown.contains("ends here"));
}

/// A question taller than the box scrolls; the choices, the answer line
/// and the keys stay on screen, and the next question opens at its top.
#[test]
fn a_long_question_scrolls_and_its_choices_stay() {
    use oscar_tui::ClarifyQuestion;
    let long: String = (1..=60)
        .map(|i| format!("CONTEXT-{i:02}: one more thing to weigh.\n"))
        .collect();
    let mut a = app();
    a.ask_questions(vec![
        ClarifyQuestion {
            question: format!("{long}Which server first?"),
            choices: vec!["staging".into(), "production".into()],
            multi_select: false,
        },
        ClarifyQuestion {
            question: format!("{long}And when?"),
            choices: vec!["now".into(), "tonight".into()],
            multi_select: false,
        },
    ]);
    let shown = screen(&a, 80, 24);
    for part in [
        "1 ( ) staging",
        "2 ( ) production",
        "› or type your own answer",
    ] {
        assert!(shown.contains(part), "{part}:\n{shown}");
    }
    assert!(
        shown.contains("CONTEXT-01") && !shown.contains("Which server first?"),
        "{shown}"
    );
    assert!(shown.contains("more lines below"), "{shown}");
    // Each line of the question on its own row, never run together.
    assert!(
        shown
            .lines()
            .any(|l| l.contains("│CONTEXT-02: one more thing to weigh.")),
        "{shown}"
    );

    key(&mut a, KeyCode::End);
    let shown = screen(&a, 80, 24);
    assert!(
        shown.contains("Which server first?") && !shown.contains("CONTEXT-01"),
        "{shown}"
    );
    assert!(shown.contains("the question ends here"), "{shown}");
    assert!(shown.contains("1 ( ) staging"), "{shown}");

    // A digit still picks, Enter moves on: the next question from its top.
    key(&mut a, KeyCode::Char('1'));
    assert!(screen(&a, 80, 24).contains("1 (•) staging"));
    key(&mut a, KeyCode::Enter);
    let shown = screen(&a, 80, 24);
    assert!(
        shown.contains("question 2 of 2") && shown.contains("CONTEXT-01"),
        "{shown}"
    );
    assert!(shown.contains("1 ( ) now"), "{shown}");
}

#[test]
fn model_text_cannot_put_control_characters_on_screen() {
    let mut a = app();
    a.delta("ok \u{1b}[2J\u{1b}]0;pwned\u{7} done");
    a.tool_call("bash\u{1b}[31m", "x\u{202e}y");
    let shown = screen(&a, 90, 30);
    assert!(!shown.contains('\u{1b}') && !shown.contains('\u{7}') && !shown.contains('\u{202e}'));
    assert!(shown.contains("\\u{001b}[2J"), "{shown}");
}

#[test]
fn a_narrow_terminal_gets_a_text_wordmark_and_wrapped_lines() {
    let mut a = app();
    a.delta(&"word ".repeat(30));
    let shown = screen(&a, 36, 40);
    assert!(shown.contains("OSCAR AI AGENT"), "{shown}");
    assert!(!shown.contains('█') && !shown.contains('▄'));
    assert!(
        shown.lines().filter(|l| l.contains("word")).count() >= 4,
        "{shown}"
    );
}

#[test]
fn s_allows_for_the_session_only_when_offered() {
    let mut a = app();
    a.approval = Some(ApprovalView {
        tool: "bash".into(),
        reason: "shell command requires approval".into(),
        detail: "cargo test".into(),
        session_scope: Some("this exact command for the rest of the session".into()),
        always: None,
    });
    let shown = screen(&a, 100, 30);
    assert!(shown.contains("[s] allow for this session"), "{shown}");
    assert_eq!(key(&mut a, KeyCode::Char('s')), Action::ApproveSession);

    // Where no session option is offered (a payment card), s does nothing.
    a.approval = Some(ApprovalView {
        tool: "browser_vault".into(),
        reason: "fill a payment card into the page".into(),
        detail: "action: fill_card".into(),
        session_scope: None,
        always: None,
    });
    assert!(screen(&a, 100, 30).contains("asks every time"));
    assert_eq!(key(&mut a, KeyCode::Char('s')), Action::None);
    assert!(a.approval.is_some());
}

#[test]
fn a_allows_always_only_when_a_rule_is_offered_and_shows_it_first() {
    let mut a = app();
    a.approval = Some(ApprovalView {
        tool: "bash".into(),
        reason: "shell command requires approval".into(),
        detail: "cargo test --release".into(),
        session_scope: Some("this exact command for the rest of the session".into()),
        always: Some("cargo test".into()),
    });
    let shown = screen(&a, 100, 30);
    assert!(shown.contains("[a] always allow"), "{shown}");
    assert!(shown.contains("`cargo test`"), "{shown}");
    assert_eq!(key(&mut a, KeyCode::Char('a')), Action::ApproveAlways);
    assert!(a.approval.is_none());

    // Not offered (a dangerous command): a does nothing.
    a.approval = Some(ApprovalView {
        tool: "bash".into(),
        reason: "dangerous: recursive delete".into(),
        detail: "rm -rf build".into(),
        session_scope: None,
        always: None,
    });
    assert!(!screen(&a, 100, 30).contains("always allow"));
    assert_eq!(key(&mut a, KeyCode::Char('a')), Action::None);
    assert!(a.approval.is_some());
}

#[test]
fn clarify_modal_picks_types_skips_and_dismisses() {
    use oscar_tui::{ClarifyQuestion, ClarifyView};
    let mut app = App::default();
    app.clarify = Some(ClarifyView::new(vec![
        ClarifyQuestion {
            question: "Where?".into(),
            choices: vec!["staging".into(), "production".into()],
            multi_select: false,
        },
        ClarifyQuestion {
            question: "Which checks?".into(),
            choices: vec!["lint".into(), "tests".into(), "build".into()],
            multi_select: true,
        },
        ClarifyQuestion {
            question: "Anything else?".into(),
            choices: vec![],
            multi_select: false,
        },
        ClarifyQuestion {
            question: "Skip me".into(),
            choices: vec![],
            multi_select: false,
        },
    ]));
    // A digit picks; another digit replaces the pick.
    key(&mut app, KeyCode::Char('1'));
    key(&mut app, KeyCode::Char('2'));
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    // Multi-select toggles.
    key(&mut app, KeyCode::Char('1'));
    key(&mut app, KeyCode::Char('3'));
    key(&mut app, KeyCode::Char('3'));
    key(&mut app, KeyCode::Char('2'));
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    // Typed text (digits too, once typing started), Backspace edits.
    for c in "x2 ok!".chars() {
        key(&mut app, KeyCode::Char(c));
    }
    key(&mut app, KeyCode::Backspace);
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    // Empty Enter skips the last one and finishes.
    assert_eq!(
        key(&mut app, KeyCode::Enter),
        Action::Clarified(vec![
            Some("production".into()),
            Some("lint, tests".into()),
            Some("x2 ok".into()),
            None
        ])
    );
    assert!(app.clarify.is_none());

    // Esc dismisses; the modal takes every key while open.
    app.clarify = Some(ClarifyView::new(vec![ClarifyQuestion {
        question: "Sure?".into(),
        choices: vec![],
        multi_select: false,
    }]));
    assert!(app.suggestions().is_empty());
    assert_eq!(key(&mut app, KeyCode::Esc), Action::ClarifyCancelled);
    assert!(app.clarify.is_none());
}

#[test]
fn the_clarify_modal_shows_the_question_and_choices() {
    use oscar_tui::{ClarifyQuestion, ClarifyView};
    let mut a = app();
    a.clarify = Some(ClarifyView::new(vec![
        ClarifyQuestion {
            question: "Deploy where?".into(),
            choices: vec!["staging".into(), "production".into()],
            multi_select: false,
        },
        ClarifyQuestion {
            question: "Second".into(),
            choices: vec![],
            multi_select: false,
        },
    ]));
    let s = screen(&a, 100, 30);
    assert!(s.contains("question 1 of 2"), "{s}");
    assert!(s.contains("Deploy where?"));
    assert!(
        s.contains("1 ( ) staging") && s.contains("(recommended)"),
        "{s}"
    );
    assert!(s.contains("2 ( ) production"));
    assert!(s.contains("Esc dismisses"));
    assert!(s.contains("answer the question above"));
}

#[test]
fn themes_paint_their_background_in_truecolor() {
    use oscar_tui::ThemeName;
    use oscar_tui::ratatui::style::Color;
    let a = app();
    // The Oscar theme keeps the RGB it has always had; every theme paints
    // its own background over the whole screen, and no two share one.
    assert_eq!(
        Theme::named(Depth::TrueColor, ThemeName::Oscar).base().bg,
        Some(Color::Rgb(0x13, 0x14, 0x1c))
    );
    let mut painted = Vec::new();
    for name in ThemeName::ALL {
        let theme = Theme::named(Depth::TrueColor, name);
        let bg = theme
            .base()
            .bg
            .expect("a colour terminal paints a background");
        assert!(!painted.contains(&bg), "{name:?} shares a background");
        painted.push(bg);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| oscar_tui::render(f, &a, &theme)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        assert_eq!(buffer[(0, 0)].bg, bg, "{name:?}");
        assert_eq!(buffer[(79, 23)].bg, bg, "{name:?}");
    }
    // 256 colours: the nearest shade of the theme's background.
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let theme = Theme::named(Depth::Xterm256, ThemeName::Gruvbox);
    terminal.draw(|f| oscar_tui::render(f, &a, &theme)).unwrap();
    assert!(matches!(
        terminal.backend().buffer()[(0, 0)].bg,
        Color::Indexed(_)
    ));
    // No colour: the terminal's own.
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let theme = Theme::named(Depth::None, ThemeName::Gruvbox);
    terminal.draw(|f| oscar_tui::render(f, &a, &theme)).unwrap();
    assert_eq!(terminal.backend().buffer()[(0, 0)].bg, Color::Reset);
}

#[test]
fn theme_names_complete_after_slash_theme() {
    let c = Completer::default();
    let labels: Vec<String> = c.suggest("/theme ").into_iter().map(|s| s.label).collect();
    assert_eq!(labels, oscar_tui::ThemeName::ids());
    assert_eq!(
        labels,
        vec![
            "oscar",
            "tokyo-night",
            "gruvbox",
            "catppuccin",
            "nord",
            "dracula",
            "one-dark",
            "monokai",
            "rose-pine",
            "kanagawa",
            "everforest",
            "solarized-dark",
            "ayu-dark",
            "nightfox",
            "light",
        ]
    );
    let labels: Vec<String> = c
        .suggest("/theme gr")
        .into_iter()
        .map(|s| s.label)
        .collect();
    assert_eq!(labels, vec!["gruvbox"]);
    let labels: Vec<String> = c
        .suggest("/theme ro")
        .into_iter()
        .map(|s| s.label)
        .collect();
    assert_eq!(labels, vec!["rose-pine"]);
}

/// The input box and the status line keep off the window's edges: a blank
/// last row under the status line and a free column on each side. A tiny
/// terminal keeps every cell.
#[test]
fn the_screen_has_breathing_room_at_the_edges() {
    let a = app();
    let rows: Vec<String> = screen(&a, 80, 24).lines().map(str::to_string).collect();
    assert_eq!(rows.len(), 24);
    assert!(
        rows[23].trim().is_empty(),
        "last row is padding: {:?}",
        rows[23]
    );
    assert!(
        rows[22].contains('●'),
        "status line above it: {:?}",
        rows[22]
    );
    let input_top = rows
        .iter()
        .position(|r| r.contains('┌') || r.contains('╭'))
        .expect("the input box");
    assert!(
        rows[input_top].starts_with(' '),
        "a free column on the left: {:?}",
        rows[input_top]
    );
    assert!(
        rows[input_top].ends_with(' '),
        "and on the right: {:?}",
        rows[input_top]
    );
    for (i, row) in rows.iter().enumerate() {
        assert!(
            row.starts_with(' ') || row.trim().is_empty(),
            "row {i}: {row:?}"
        );
    }

    let tiny: Vec<String> = screen(&a, 30, 10).lines().map(str::to_string).collect();
    assert!(
        tiny[9].contains('●'),
        "tiny terminals keep every row: {tiny:?}"
    );
}

#[test]
fn reasoning_shows_dimmed_apart_from_the_reply() {
    let mut a = app();
    a.user("why?");
    a.reasoning("Checking the ");
    a.reasoning("log first.");
    a.delta("Because the cache was cold.");
    a.reasoning("Now the fix.");
    assert_eq!(
        a.entries[2],
        Entry::Reasoning("Checking the log first.".into())
    );
    assert_eq!(
        a.entries[3],
        Entry::Assistant("Because the cache was cold.".into())
    );
    assert_eq!(a.entries[4], Entry::Reasoning("Now the fix.".into()));
    let shown = screen(&a, 100, 30);
    assert!(shown.contains("~ Checking the log first."), "{shown}");
    assert!(shown.contains("oscar › Because the cache was cold."));
}

#[test]
fn the_status_line_shows_reasoning_and_context_when_known() {
    let mut a = app();
    a.status.reasoning = Some("high".into());
    a.status.context = Some("84k · 42%".into());
    let shown = screen(&a, 160, 30);
    assert!(
        shown.contains("deepseek-v4.1-flash │ reasoning high │"),
        "{shown}"
    );
    assert!(
        shown.contains("0 tokens used │ context 84k · 42% │ s-1"),
        "{shown}"
    );
}

#[test]
fn compress_and_reasoning_are_in_the_palette_with_their_arguments() {
    let mut a = app();
    typed(&mut a, "/re");
    let shown = screen(&a, 120, 30);
    assert!(shown.contains("/reasoning [level|show|hide]"), "{shown}");
    let c = Completer::default();
    let levels: Vec<String> = c
        .suggest("/reasoning h")
        .into_iter()
        .map(|s| s.replacement)
        .collect();
    // Prefix matches first, then the rest that contain the letters.
    assert_eq!(
        levels,
        [
            "/reasoning high",
            "/reasoning hide",
            "/reasoning xhigh",
            "/reasoning show"
        ]
    );
    assert!(oscar_tui::complete::is_command("/compress keep the paths"));
}

fn sessions_picker() -> oscar_tui::PickerView {
    let item = |id: &str, label: &str, detail: &str| oscar_tui::PickerItem {
        id: id.into(),
        label: label.into(),
        detail: detail.into(),
    };
    let mut view = oscar_tui::PickerView::new(
        "Continue a session",
        "resume",
        vec![
            item("s-3", "Fix the deploy script", "2h ago · 12 msg · terminal"),
            item("s-2", "Walrus migration plan", "1d ago · 40 msg · telegram"),
            item(
                "s-1",
                "Deploy notes for staging",
                "3d ago · 8 msg · terminal",
            ),
        ],
    );
    view.allow_delete = true;
    view.delete_prompt = "Delete? - Y / N".into();
    view
}

#[test]
fn the_picker_moves_filters_and_hands_back_the_choice() {
    let mut a = app();
    a.open_picker(sessions_picker());
    assert!(a.suggestions().is_empty(), "no palette over the picker");
    let shown = screen(&a, 100, 30);
    assert!(shown.contains("Continue a session"), "{shown}");
    assert!(shown.contains("Walrus migration plan"));
    assert!(shown.contains("3 of 3"));
    assert!(
        shown.contains("choose above"),
        "the input box says why it waits"
    );

    // Arrows move; Enter picks.
    key(&mut a, KeyCode::Down);
    key(&mut a, KeyCode::Down);
    key(&mut a, KeyCode::Down);
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Picked {
            purpose: "resume".into(),
            id: "s-1".into()
        },
        "the cursor stops at the last item"
    );
    assert!(a.picker.is_none());

    // Typing filters (every word, any case), Backspace widens again.
    a.open_picker(sessions_picker());
    typed(&mut a, "DEPLOY stag");
    let shown = screen(&a, 100, 30);
    assert!(shown.contains("1 of 3"), "{shown}");
    assert!(!shown.contains("Fix the deploy script"));
    for _ in 0..5 {
        key(&mut a, KeyCode::Backspace);
    }
    assert_eq!(a.picker.as_ref().unwrap().visible().len(), 2);
    typed(&mut a, "zzz");
    assert!(screen(&a, 100, 30).contains("nothing matches"));
    assert_eq!(key(&mut a, KeyCode::Enter), Action::None, "nothing to pick");
    // Esc closes without a choice; the prompt is untouched.
    assert_eq!(key(&mut a, KeyCode::Esc), Action::None);
    assert!(a.picker.is_none());
    assert!(a.editor.is_empty());
}

#[test]
fn ctrl_d_asks_y_n_and_any_other_key_cancels() {
    let mut a = app();
    a.open_picker(sessions_picker());
    // Ctrl+D asks on the selected row, instead of showing its details.
    assert_eq!(ctrl(&mut a, 'd'), Action::None);
    let shown = screen(&a, 100, 30);
    assert!(shown.contains("Delete? - Y / N"), "{shown}");
    assert!(
        !shown.contains("2h ago"),
        "the selected row's details are replaced"
    );
    assert!(shown.contains("1d ago"), "other rows keep theirs");
    assert!(
        shown.contains("Ctrl+D deletes"),
        "the keys line mentions it"
    );

    // A fresh "Y" deletes the highlighted item.
    assert_eq!(
        key(&mut a, KeyCode::Char('y')),
        Action::DeletePicked {
            purpose: "resume".into(),
            id: "s-3".into()
        }
    );
    assert!(
        !screen(&a, 100, 30).contains("Delete? - Y / N"),
        "the question is cleared; the CLI closes the picker on success"
    );

    // "N" cancels and leaves the picker open; a second Ctrl+D does not confirm.
    a.open_picker(sessions_picker());
    assert_eq!(ctrl(&mut a, 'd'), Action::None);
    assert_eq!(ctrl(&mut a, 'd'), Action::None, "Ctrl+D again cancels");
    assert!(!screen(&a, 100, 30).contains("Delete? - Y / N"));
    assert_eq!(key(&mut a, KeyCode::Char('y')), Action::None);
    assert_eq!(
        a.picker.as_ref().unwrap().filter,
        "y",
        "after cancel y filters, it does not delete"
    );

    a.open_picker(sessions_picker());
    assert_eq!(ctrl(&mut a, 'd'), Action::None);
    assert_eq!(key(&mut a, KeyCode::Char('n')), Action::None);
    assert!(!screen(&a, 100, 30).contains("Delete? - Y / N"));
    assert_eq!(a.picker.as_ref().unwrap().filter, "", "N is consumed");

    // Any other key drops the question; here Down moves on, with no delete.
    a.open_picker(sessions_picker());
    assert_eq!(ctrl(&mut a, 'd'), Action::None);
    assert_eq!(key(&mut a, KeyCode::Down), Action::None);
    let shown = screen(&a, 100, 30);
    assert!(!shown.contains("Delete? - Y / N"), "{shown}");
    assert_eq!(ctrl(&mut a, 'd'), Action::None);
    assert_eq!(
        key(&mut a, KeyCode::Char('Y')),
        Action::DeletePicked {
            purpose: "resume".into(),
            id: "s-2".into()
        }
    );

    // A held (repeated) key neither asks, confirms nor types.
    a.open_picker(sessions_picker());
    let repeat_d = |a: &mut App| {
        a.on_key(KeyEvent::new_with_kind(
            KeyCode::Char('d'),
            KeyModifiers::CONTROL,
            KeyEventKind::Repeat,
        ))
    };
    let repeat_y = |a: &mut App| {
        a.on_key(KeyEvent::new_with_kind(
            KeyCode::Char('y'),
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        ))
    };
    assert_eq!(repeat_d(&mut a), Action::None);
    assert!(!screen(&a, 100, 30).contains("Delete? - Y / N"));
    assert_eq!(ctrl(&mut a, 'd'), Action::None);
    assert!(screen(&a, 100, 30).contains("Delete? - Y / N"));
    assert_eq!(repeat_d(&mut a), Action::None, "repeat does not cancel");
    assert_eq!(repeat_y(&mut a), Action::None, "repeat does not confirm");
    assert!(
        screen(&a, 100, 30).contains("Delete? - Y / N"),
        "still asking"
    );
    assert_eq!(
        key(&mut a, KeyCode::Char('y')),
        Action::DeletePicked {
            purpose: "resume".into(),
            id: "s-3".into()
        }
    );

    // A refused delete says why in the picker itself, also with a list that
    // fills the screen, until the next key.
    let mut long = sessions_picker();
    for n in 0..60 {
        long.items.push(oscar_tui::PickerItem {
            id: format!("s-x{n}"),
            label: format!("session {n}"),
            detail: "9d ago".into(),
        });
    }
    long.refused = "s-3 is pinned; `oscar sessions unpin s-3` first".into();
    a.open_picker(long);
    // The keys are whole on a narrow screen too.
    let narrow = screen(&a, 80, 24);
    assert!(
        narrow.contains("Ctrl+D deletes") && narrow.contains("closes"),
        "{narrow}"
    );
    let shown = screen(&a, 100, 30);
    assert!(
        shown.contains("s-3 is pinned; `oscar sessions unpin s-3` first")
            && shown.contains("Ctrl+D deletes")
            && shown.contains("2h ago"),
        "{shown}"
    );
    assert_eq!(key(&mut a, KeyCode::Down), Action::None);
    assert!(!screen(&a, 100, 30).contains("is pinned"));

    // Esc cancels the question and closes the modal.
    a.open_picker(sessions_picker());
    assert_eq!(ctrl(&mut a, 'd'), Action::None);
    assert_eq!(key(&mut a, KeyCode::Esc), Action::None);
    assert!(a.picker.is_none());

    // A picker that does not allow deletion ignores Ctrl+D.
    let mut other = oscar_tui::PickerView::new(
        "Inbox",
        "inbox",
        vec![oscar_tui::PickerItem {
            id: "1".into(),
            label: "a result".into(),
            detail: "today".into(),
        }],
    );
    other.allow_delete = false;
    a.open_picker(other);
    assert_eq!(ctrl(&mut a, 'd'), Action::None);
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Picked {
            purpose: "inbox".into(),
            id: "1".into(),
        }
    );
}

#[test]
fn esc_twice_on_an_empty_prompt_asks_to_rewind() {
    let mut a = app();
    assert_eq!(key(&mut a, KeyCode::Esc), Action::None);
    assert_eq!(key(&mut a, KeyCode::Esc), Action::RewindEdit);
    // A key in between starts over.
    assert_eq!(key(&mut a, KeyCode::Esc), Action::None);
    key(&mut a, KeyCode::Left);
    assert_eq!(key(&mut a, KeyCode::Esc), Action::None);
    assert_eq!(key(&mut a, KeyCode::Esc), Action::RewindEdit);
    // Not while typing, and not while a turn runs.
    typed(&mut a, "draft");
    key(&mut a, KeyCode::Esc);
    assert_eq!(key(&mut a, KeyCode::Esc), Action::None);
    assert_eq!(a.editor.text(), "draft");
    let mut busy = app();
    busy.status.busy = true;
    key(&mut busy, KeyCode::Esc);
    assert_eq!(key(&mut busy, KeyCode::Esc), Action::None);
}

#[test]
fn the_session_title_shows_in_the_status_line_and_banner() {
    let mut a = app();
    a.status.title = Some("Walrus migration plan".into());
    let shown = screen(&a, 160, 30);
    assert!(shown.contains("Walrus migration plan · s-1"), "{shown}");
    assert!(shown.contains("Walrus migration plan (s-1)"), "{shown}");
    let names: Vec<&str> = oscar_tui::COMMANDS.iter().map(|c| c.name).collect();
    for name in [
        "/sessions",
        "/resume",
        "/branch",
        "/rewind",
        "/title",
        "/save",
        "/insights",
    ] {
        assert!(names.contains(&name), "{name}");
    }
    let formats: Vec<String> = Completer::default()
        .suggest("/save ")
        .into_iter()
        .map(|s| s.replacement)
        .collect();
    assert_eq!(formats, ["/save md", "/save json", "/save html"]);
}

/// The mouse wheel scrolls the transcript, never past its top, and a note
/// says how to get back; Page Up stops at the top too.
#[test]
fn the_mouse_wheel_scrolls_and_never_past_the_top() {
    use oscar_tui::ratatui::crossterm::event::{Event, KeyModifiers, MouseEvent, MouseEventKind};
    let mut a = app();
    for i in 0..60 {
        a.notice(&format!("line {i}"));
    }
    let _ = screen(&a, 80, 24); // lays out once: the limit is known
    let limit = a.scroll_limit.get();
    assert!(limit > 0);
    let wheel = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        })
    };
    a.on_event(wheel(MouseEventKind::ScrollUp));
    assert_eq!(a.scroll, 3);
    let shown = screen(&a, 80, 24);
    assert!(shown.contains("more lines below"), "{shown}");
    for _ in 0..100 {
        a.on_event(wheel(MouseEventKind::ScrollUp));
    }
    assert_eq!(a.scroll, limit, "stops at the top");
    for _ in 0..100 {
        a.on_event(wheel(MouseEventKind::ScrollDown));
    }
    assert_eq!(a.scroll, 0, "back to following new output");
    for _ in 0..100 {
        key(
            &mut a,
            oscar_tui::ratatui::crossterm::event::KeyCode::PageUp,
        );
    }
    assert_eq!(a.scroll, limit, "Page Up stops at the top too");
    key(
        &mut a,
        oscar_tui::ratatui::crossterm::event::KeyCode::PageDown,
    );
    assert_eq!(a.scroll, limit.saturating_sub(10));
}

#[test]
fn fast_shows_in_the_status_line_and_the_palette_offers_it() {
    let mut a = app();
    let shown = screen(&a, 160, 30);
    assert!(!shown.contains("│ fast"), "{shown}");
    a.status.reasoning = Some("max".into());
    a.status.fast = true;
    let shown = screen(&a, 160, 30);
    assert!(
        shown.contains("deepseek-v4.1-flash │ reasoning max │ fast │"),
        "{shown}"
    );
    let c = Completer::default();
    let offered: Vec<String> = c
        .suggest("/fast o")
        .into_iter()
        .map(|s| s.replacement)
        .collect();
    assert_eq!(offered, ["/fast on", "/fast off"]);
    let levels: Vec<String> = c
        .suggest("/reasoning m")
        .into_iter()
        .map(|s| s.replacement)
        .collect();
    assert!(
        levels.contains(&"/reasoning minimal".to_string()),
        "{levels:?}"
    );
    assert!(levels.contains(&"/reasoning max".to_string()), "{levels:?}");
    assert!(oscar_tui::complete::is_command("/fast on"));
}

#[test]
fn focus_and_statusbar_off_hide_the_status_line() {
    // The status line is at the bottom (above the margin).
    let last = |a: &App| {
        let s = screen(a, 120, 20);
        let lines: Vec<&str> = s.lines().rev().take(2).collect();
        lines.join("\n")
    };
    let mut a = app();
    let shown = last(&a);
    assert!(shown.contains("deepseek-v4.1-flash"), "{shown}");
    a.focus = true;
    let focused = last(&a);
    assert!(!focused.contains("deepseek"), "{focused}");
    a.focus = false;
    a.status_hidden = true;
    let hidden = last(&a);
    assert!(!hidden.contains("deepseek"), "{hidden}");
    a.status_hidden = false;
    a.status.fields = vec!["session".into()];
    let picked = last(&a);
    assert!(
        !picked.contains("deepseek-v4.1-flash") && picked.contains("s-1"),
        "{picked}"
    );
    for name in ["/focus", "/statusbar", "/history", "/skills", "/moa"] {
        assert!(oscar_tui::complete::is_command(name), "{name}");
    }
}

#[test]
fn an_approval_box_says_its_time_limit_and_what_a_session_grant_covers() {
    let mut a = app();
    a.approval_wait = Some("⏳ 30 min to answer, then it counts as denied.".into());
    // A dangerous command: `s` is offered, and what it covers and for how
    // long is said.
    a.approval = Some(ApprovalView {
        tool: "bash".into(),
        reason: "dangerous: recursive delete — a human must approve".into(),
        detail: "rm -rf build".into(),
        session_scope: Some("for this session (60 min): recursive delete in /srv/app".into()),
        always: None,
    });
    let shown = screen(&a, 110, 30);
    assert!(shown.contains("[s] allow for this session"), "{shown}");
    assert!(
        shown.contains("s allows for this session (60 min): recursive delete in /srv/app."),
        "{shown}"
    );
    assert!(
        shown.contains("30 min to answer, then it counts as denied."),
        "{shown}"
    );
    assert_eq!(key(&mut a, KeyCode::Char('s')), Action::ApproveSession);
    // One that asks every time (a payment card): no `s`, and the limit is
    // still there, also on a short screen.
    a.approval = Some(ApprovalView {
        tool: "browser_vault".into(),
        reason: "fill a payment card into the page".into(),
        detail: "action: fill_card\ncard: visa-4242\nsite: https://shop.example".into(),
        session_scope: None,
        always: None,
    });
    for height in [30, 14] {
        let shown = screen(&a, 110, height);
        assert!(!shown.contains("[s] allow"), "{shown}");
        assert!(shown.contains("asks every time"), "{shown}");
        assert!(
            shown.contains("30 min to answer, then it counts as denied."),
            "{height}: {shown}"
        );
    }
    assert_ne!(key(&mut a, KeyCode::Char('s')), Action::ApproveSession);
    // Nothing set: nothing said.
    a.approval_wait = None;
    assert!(!screen(&a, 110, 30).contains("to answer"));
}

/// The rows of a screen, and the index of the last row that contains `text`.
fn last_row_with(screen: &str, text: &str) -> (Vec<String>, usize) {
    let rows: Vec<String> = screen.lines().map(str::to_string).collect();
    let at = rows
        .iter()
        .rposition(|r| r.contains(text))
        .unwrap_or_else(|| panic!("`{text}` not on screen:\n{screen}"));
    (rows, at)
}

#[test]
fn a_blank_row_keeps_the_conversation_off_the_input_box() {
    let mut app = app();
    for i in 0..60 {
        app.notice(&format!("line {i} of the conversation"));
    }
    let (rows, at) = last_row_with(&screen(&app, 80, 30), "line 59 of the conversation");
    assert!(
        rows[at + 1].trim().is_empty(),
        "no blank row under the conversation:\n{}",
        rows.join("\n")
    );
    assert!(
        !rows[at + 2].trim().is_empty(),
        "the input box should follow the blank row:\n{}",
        rows.join("\n")
    );
}

#[test]
fn a_blank_row_keeps_the_conversation_off_the_pet() {
    let mut app = app();
    let pet = Pet::new(PetMode::Still, "blob");
    let lane = pet.lane_rows() as usize;
    app.pet = Some(pet);
    for i in 0..60 {
        app.notice(&format!("line {i} of the conversation"));
    }
    let screen = screen(&app, 80, 30);
    let (rows, at) = last_row_with(&screen, "line 59 of the conversation");
    // The pet's pixels are colours (blank on this colourless screen), so the
    // rows are counted: under the conversation one blank row, then the pet's
    // lane, then the input box.
    let boxed = rows
        .iter()
        .position(|r| r.trim_start().starts_with('┌'))
        .unwrap_or_else(|| panic!("no input box:\n{screen}"));
    assert_eq!(
        boxed - at - 1,
        lane + 1,
        "a blank row and the pet's {lane} rows:\n{screen}"
    );
}

#[test]
fn a_short_screen_gives_every_row_to_the_conversation() {
    let mut app = app();
    for i in 0..60 {
        app.notice(&format!("line {i} of the conversation"));
    }
    let (rows, at) = last_row_with(&screen(&app, 80, 12), "line 59 of the conversation");
    assert!(
        !rows[at + 1].trim().is_empty(),
        "a short screen keeps no blank row:\n{}",
        rows.join("\n")
    );
}

/// The foreground colour where `text` starts on screen.
fn colour_of(
    buffer: &oscar_tui::ratatui::buffer::Buffer,
    text: &str,
) -> Option<oscar_tui::ratatui::style::Color> {
    for y in 0..buffer.area.height {
        let mut row = String::new();
        let mut starts = Vec::new();
        for x in 0..buffer.area.width {
            starts.push((row.len(), x));
            row.push_str(buffer[(x, y)].symbol());
        }
        if let Some(at) = row.find(text) {
            let x = starts.iter().find(|(offset, _)| *offset == at)?.1;
            return Some(buffer[(x, y)].fg);
        }
    }
    None
}

#[test]
fn memory_and_skill_changes_stand_out_from_other_calls() {
    use oscar_tui::ThemeName;
    let mut a = app();
    a.tool_call("read_file", "notes.txt");
    a.tool_result("read_file", true);
    a.learning_call("memory", "add user");
    a.tool_result("memory", true);
    a.learning_call("skill_manage", "patch deploy-site");
    a.tool_result("skill_manage", true);
    a.learning_call("memory", "remove user");
    a.tool_result("memory", false);
    a.tool_call("memory", "list everything");
    a.tool_result("memory", true);
    a.notice("a plain notice");
    a.learned("Saved skill deploy-site");

    let theme = Theme::named(Depth::TrueColor, ThemeName::Oscar);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| oscar_tui::render(f, &a, &theme)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    let learned = theme.learned().fg;
    let muted = theme.muted().fg;
    assert_ne!(learned, muted);
    // Other calls stay muted; a change to memory or skills is in the
    // learning colour, and so is the learning loop's note after the turn.
    assert_eq!(colour_of(&buffer, "notes.txt"), Some(muted.unwrap()));
    assert_eq!(colour_of(&buffer, "add user"), Some(learned.unwrap()));
    assert_eq!(
        colour_of(&buffer, "patch deploy-site"),
        Some(learned.unwrap())
    );
    assert_eq!(colour_of(&buffer, "Saved skill"), Some(learned.unwrap()));
    assert_eq!(colour_of(&buffer, "a plain notice"), Some(muted.unwrap()));
    // A change that failed taught nothing: it reads like any failed call.
    assert_eq!(colour_of(&buffer, "remove user"), Some(muted.unwrap()));
    // Reading memory is no change: muted, and no sign.
    assert_eq!(colour_of(&buffer, "list everything"), Some(muted.unwrap()));

    // Each kind has its sign, which shows without colours too.
    let plain = screen(&a, 100, 30);
    let row = |text: &str| {
        plain
            .lines()
            .find(|l| l.contains(text))
            .unwrap()
            .to_string()
    };
    assert!(row("add user").contains('🧠'), "{plain}");
    assert!(row("patch deploy-site").contains('📚'), "{plain}");
    assert!(!row("notes.txt").contains('🧠'), "{plain}");
    assert!(!row("list everything").contains('🧠'), "{plain}");

    // In every theme the learning colour is clearly apart (not just a
    // shade off) from plain text, the muted calls and the background.
    use oscar_tui::ratatui::style::Color;
    let rgb = |c: Option<Color>| match c {
        Some(Color::Rgb(r, g, b)) => [r, g, b].map(i32::from),
        other => panic!("not truecolor: {other:?}"),
    };
    let apart = |a: Option<Color>, b: Option<Color>| {
        let (a, b) = (rgb(a), rgb(b));
        (0..3).map(|i| (a[i] - b[i]).abs()).sum::<i32>()
    };
    for name in ThemeName::ALL {
        let theme = Theme::named(Depth::TrueColor, name);
        let base = theme.base();
        for (what, other) in [
            ("text", base.fg),
            ("muted", theme.muted().fg),
            ("background", base.bg),
        ] {
            let d = apart(theme.learned().fg, other);
            assert!(d >= 50, "{name:?}: learned is only {d} from {what}");
        }
    }
}

/// The rows of the box titled `title` have nothing but blank space beside
/// the box: the chat lines it covers are blanked edge to edge, so no cut-off
/// words peek out at its sides.
fn assert_nothing_beside(shown: &str, title: &str) {
    let rows: Vec<&str> = shown.lines().collect();
    let top = rows
        .iter()
        .position(|r| r.contains(title))
        .unwrap_or_else(|| panic!("no box titled {title:?}:\n{shown}"));
    let bottom = (top + 1..rows.len())
        .find(|&i| rows[i].contains('└'))
        .unwrap_or_else(|| panic!("the box has no bottom:\n{shown}"));
    for row in &rows[top..=bottom] {
        let left = row.find(['┌', '│', '└']).unwrap();
        let right = row.rfind(['┐', '│', '┘']).unwrap();
        let (before, after) = (&row[..left], &row[right + '│'.len_utf8()..]);
        assert!(
            before.trim().is_empty() && after.trim().is_empty(),
            "words beside the box: {before:?} … {after:?}\n{shown}"
        );
    }
}

#[test]
fn a_pop_up_leaves_no_cut_off_words_of_the_chat_beside_it() {
    let mut a = app();
    for i in 0..30 {
        a.entries.push(Entry::User(format!(
            "line {i:02} of an earlier message {}",
            "words ".repeat(20)
        )));
    }
    a.ask(ApprovalView {
        tool: "bash".into(),
        reason: "dangerous: ssh runs a dangerous command on the other side: recursive delete"
            .into(),
        detail: "ssh web1 'rm -rf /var/www/old-site'".into(),
        session_scope: Some("dangerous commands over ssh to web1".into()),
        always: None,
    });
    assert_nothing_beside(&screen(&a, 100, 30), "? allow bash");
    assert_nothing_beside(&screen(&a, 82, 37), "? allow bash");

    let mut a = app();
    for i in 0..30 {
        a.entries.push(Entry::Assistant(format!(
            "reply {i:02}: {}",
            "more words ".repeat(12)
        )));
    }
    a.ask_questions(vec![oscar_tui::ClarifyQuestion {
        question: "Which server should I clean up?".into(),
        choices: vec!["web1".into(), "web2".into()],
        multi_select: false,
    }]);
    assert_nothing_beside(&screen(&a, 100, 30), "? question");
}

/// A styled notice (the skill list): each part in its own colour, the
/// words as they are.
#[test]
fn a_styled_notice_shows_each_part_in_its_colour() {
    use oscar_tui::{ThemeName, Tone};
    let mut a = app();
    a.styled_notice(vec![
        vec![(Tone::Muted, "3 skills: 1 bundled, 2 custom; 1 off:".into())],
        vec![
            (Tone::Strong, "/deploy-site".into()),
            (Tone::Muted, "  Ships the site.".into()),
            (Tone::Accent, " [agent-managed]".into()),
        ],
        vec![
            (Tone::Strong, "old-notes".into()),
            (Tone::Bad, " [off]".into()),
            (Tone::Warn, " [local notes: check them]".into()),
        ],
    ]);
    let theme = Theme::named(Depth::TrueColor, ThemeName::Oscar);
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    terminal.draw(|f| oscar_tui::render(f, &a, &theme)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    assert_eq!(colour_of(&buffer, "3 skills"), theme.muted().fg);
    assert_eq!(colour_of(&buffer, "Ships the site"), theme.muted().fg);
    assert_eq!(colour_of(&buffer, "agent-managed"), theme.accent().fg);
    assert_eq!(colour_of(&buffer, "off]"), theme.bad().fg);
    assert_eq!(colour_of(&buffer, "local notes"), theme.ask().fg);
    let plain = screen(&a, 100, 20);
    assert!(
        plain.contains("/deploy-site  Ships the site. [agent-managed]"),
        "{plain}"
    );
}

/// A turn: the user's message and Oscar's reply.
fn exchange(a: &mut App, user: &str, reply: &str) {
    a.user(user);
    a.status.busy = true;
    a.delta(reply);
    a.finish_turn(10, "[10 tokens]");
}

#[test]
fn a_proposed_next_message_shows_on_the_empty_prompt_and_is_never_sent_by_itself() {
    let mut a = app();
    exchange(
        &mut a,
        "fix the parser",
        "Fixed. The tests are still to run.",
    );
    assert_eq!(a.suggested_answer(), None);
    a.propose_next("Fixed. The tests are still to run.", Some("run the tests"));
    let shown = screen(&a, 90, 30);
    assert!(
        shown.contains("run the tests · → or Tab fills it in"),
        "{shown}"
    );
    // Enter alone sends nothing.
    assert_eq!(key(&mut a, KeyCode::Enter), Action::None);
    assert_eq!(key(&mut a, KeyCode::Tab), Action::None);
    assert_eq!(a.editor.text(), "run the tests");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Submit("run the tests".into())
    );
    // → does the same.
    key(&mut a, KeyCode::Right);
    assert_eq!(a.editor.text(), "run the tests");
}

#[test]
fn a_proposal_takes_the_place_of_yes_and_goes_when_the_user_types() {
    let mut a = app();
    exchange(&mut a, "clean up", "Should I delete the 3 old logs?");
    assert_eq!(a.suggested_answer(), Some("yes"), "until one is written");
    a.propose_next("Should I delete the 3 old logs?", Some("yes, delete them"));
    assert_eq!(a.suggested_answer(), Some("yes, delete them"));
    typed(&mut a, "n");
    assert_eq!(a.suggested_answer(), None);
    key(&mut a, KeyCode::Right);
    assert_eq!(a.editor.text(), "n", "what is typed stays as it is");
}

#[test]
fn no_clear_next_message_takes_yes_away_from_a_question_it_does_not_answer() {
    let mut a = app();
    exchange(&mut a, "create the repo", "What should it be called?");
    a.propose_next("What should it be called?", None);
    assert_eq!(a.suggested_answer(), None);
    let shown = screen(&a, 90, 30);
    assert!(shown.contains("Ask Oscar anything"), "{shown}");
    exchange(&mut a, "logs", "Should I create it?");
    assert_eq!(a.suggested_answer(), Some("yes"), "for that reply only");
}

#[test]
fn a_late_proposal_is_not_shown() {
    let mut a = app();
    exchange(&mut a, "one", "First done.");
    // The next turn runs, then ends in another reply.
    a.user("two");
    a.status.busy = true;
    a.propose_next("First done.", Some("now two"));
    assert_eq!(a.suggested_answer(), None, "a turn runs");
    a.delta("Second done.");
    a.finish_turn(10, "[10 tokens]");
    assert_eq!(a.suggested_answer(), None, "it was for the first reply");
    // A new message drops one that was shown.
    a.propose_next("Second done.", Some("now three"));
    assert_eq!(a.suggested_answer(), Some("now three"));
    exchange(&mut a, "something else", "Second done.");
    assert_eq!(a.suggested_answer(), None);
    // So does an error after the reply, and a cleared chat.
    a.propose_next("Second done.", Some("now three"));
    a.error("the connection dropped");
    assert_eq!(a.suggested_answer(), None);
    a.clear();
    assert_eq!(a.suggested_answer(), None);
}

#[test]
fn the_last_exchanges_are_messages_with_their_final_replies() {
    let mut a = app();
    assert!(a.last_exchanges(3).is_empty());
    exchange(&mut a, "one", "First.");
    a.user("two");
    a.delta("Let me look.");
    a.tool_call("read_file", "hello.txt");
    a.tool_result("read_file", true);
    a.delta("Second.");
    a.finish_turn(10, "[10 tokens]");
    let pair = |u: &str, r: &str| (u.to_string(), r.to_string());
    assert_eq!(
        a.last_exchanges(3),
        [pair("one", "First."), pair("two", "Second.")]
    );
    assert_eq!(a.last_exchanges(1), [pair("two", "Second.")]);
    a.user("three");
    assert!(a.last_exchanges(3).is_empty(), "no reply came last");
}
