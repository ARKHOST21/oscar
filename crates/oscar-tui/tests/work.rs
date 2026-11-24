//! The live dock and the work monitor: running helpers and background
//! processes, through keys and a test backend.

use oscar_tui::ratatui::Terminal;
use oscar_tui::ratatui::backend::TestBackend;
use oscar_tui::ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use oscar_tui::{
    Action, App, ApprovalView, Completer, Depth, Status, Theme, WorkItem, WorkKind, WorkState,
};

fn app() -> App {
    App::new(
        Status {
            version: "0.0.1".into(),
            provider: "opencode-go".into(),
            model: "glm-5.1".into(),
            workspace: "/root/oscar-test-ws".into(),
            approve: "ask".into(),
            sandbox: "host".into(),
            session: "s-1".into(),
            ..Default::default()
        },
        Completer::default(),
    )
}

fn key(app: &mut App, code: KeyCode) -> Action {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl(app: &mut App, c: char) -> Action {
    app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

fn alt(app: &mut App, c: char) -> Action {
    app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT))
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

fn helper(id: &str, label: &str, state: WorkState) -> WorkItem {
    WorkItem {
        id: id.into(),
        kind: WorkKind::Helper,
        label: label.into(),
        state,
        secs: 42,
        ended_secs: (state != WorkState::Running).then_some(3),
        model: Some("cheap-model".into()),
        activity: "→ bash cargo test".into(),
        log: vec![
            "[1s] → read_file src/parser.rs".into(),
            "[5s] → bash cargo test".into(),
        ],
    }
}

fn process(id: &str, label: &str) -> WorkItem {
    WorkItem {
        id: id.into(),
        kind: WorkKind::Process,
        label: label.into(),
        state: WorkState::Running,
        secs: 185,
        ended_secs: None,
        model: None,
        activity: "Compiling oscar-core".into(),
        log: vec!["Compiling oscar-tui".into(), "Compiling oscar-core".into()],
    }
}

#[test]
fn the_dock_is_hidden_until_something_runs() {
    let mut a = app();
    assert!(!a.dock_visible());
    assert!(!screen(&a, 100, 24).contains("ctrl+t monitor"));

    a.set_work(vec![
        helper("h2", "fix the parser", WorkState::Running),
        process("proc_ab12cd", "cargo build"),
    ]);
    assert!(a.dock_visible());
    let s = screen(&a, 120, 24);
    assert!(s.contains("◆ h2"), "{s}");
    assert!(s.contains("fix the parser"), "{s}");
    assert!(s.contains("cheap-model"), "{s}");
    assert!(s.contains("→ bash cargo test"), "{s}");
    assert!(s.contains("⚙ proc_ab12cd"), "{s}");
    assert!(s.contains("3m 05s"), "{s}");
    assert!(s.contains("ctrl+t monitor"), "{s}");
    // The dock sits above the status line, below the input box.
    let lines: Vec<&str> = s.lines().collect();
    let dock = lines.iter().position(|l| l.contains("◆ h2")).unwrap();
    let input = lines.iter().position(|l| l.contains("Ask Oscar")).unwrap();
    let status = lines
        .iter()
        .rposition(|l| l.contains("approvals ask │"))
        .unwrap();
    assert!(input < dock && dock < status, "{s}");

    // Just ended: still there for a moment; long ended: gone.
    let mut done = helper("h2", "fix the parser", WorkState::Done);
    a.set_work(vec![done.clone()]);
    assert!(screen(&a, 120, 24).contains("finished after 42s"));
    done.ended_secs = Some(oscar_tui::DOCK_LINGER_SECS + 1);
    a.set_work(vec![done]);
    assert!(!a.dock_visible());
}

#[test]
fn the_dock_shows_the_goal_and_queued_messages_and_folds_to_one_line() {
    let mut a = app();
    a.status.goal = Some("ship v2 · 3/10".into());
    assert!(a.dock_visible(), "a standing goal alone shows the dock");
    a.set_queued(vec![
        "then run the tests".into(),
        "and deploy".into(),
        "x".into(),
    ]);
    a.set_work(vec![helper("h1", "write docs", WorkState::Running)]);
    let s = screen(&a, 120, 30);
    assert!(s.contains("◎ goal  ship v2 · 3/10"), "{s}");
    assert!(s.contains("queued  then run the tests"), "{s}");
    assert!(s.contains("+1 more queued"), "{s}");

    // Alt+R (or F7) folds the dock; Ctrl+R searches the input history.
    assert_eq!(alt(&mut a, 'r'), Action::None);
    assert!(a.dock_compact);
    let s = screen(&a, 120, 30);
    assert!(
        s.contains("◆ 1 helper · ◎ goal ship v2 · 3/10 · 3 queued"),
        "{s}"
    );
    assert!(s.contains("alt+r expand"), "{s}");
    assert!(!s.contains("write docs"), "folded: one line\n{s}");
    key(&mut a, KeyCode::F(7));
    assert!(!a.dock_compact);
    assert_eq!(ctrl(&mut a, 'r'), Action::None);
    assert!(!a.dock_compact, "Ctrl+R opens the history search instead");
    assert!(a.search.is_some());
}

#[test]
fn a_long_dock_says_how_much_is_left_out() {
    let mut a = app();
    a.set_work(
        (1..=9)
            .map(|i| helper(&format!("h{i}"), &format!("task {i}"), WorkState::Running))
            .collect(),
    );
    let s = screen(&a, 120, 40);
    assert!(s.contains("+4 more · ctrl+t opens the monitor"), "{s}");
    assert!(!s.contains("task 9"), "{s}");
}

#[test]
fn ctrl_t_opens_the_monitor_and_esc_returns_with_the_draft() {
    let mut a = app();
    a.set_work(vec![
        helper("h1", "write docs", WorkState::Done),
        helper("h2", "fix the parser", WorkState::Running),
        process("proc_ab12cd", "cargo build"),
    ]);
    typed(&mut a, "half a thought");
    assert_eq!(ctrl(&mut a, 't'), Action::None);
    assert!(a.monitor.is_some());
    // It starts on the first running item.
    assert_eq!(a.monitor_index(), Some(1));
    let s = screen(&a, 120, 30);
    assert!(s.contains("work · 2 running · 3 in all"), "{s}");
    assert!(s.contains("› ◆ h2"), "{s}");
    assert!(s.contains("esc back to the chat"), "{s}");
    assert!(
        !s.contains("half a thought"),
        "the draft waits underneath\n{s}"
    );

    // Typing does not reach the draft; Esc returns to it untouched.
    typed(&mut a, "q");
    assert!(a.monitor.is_none(), "q closes it");
    assert_eq!(a.editor.text(), "half a thought");
    key(&mut a, KeyCode::F(6));
    assert!(a.monitor.is_some(), "F6 opens it too");
    key(&mut a, KeyCode::Esc);
    assert!(a.monitor.is_none());
    assert_eq!(a.editor.text(), "half a thought");
    assert!(screen(&a, 120, 30).contains("half a thought"));
    // Ctrl-C in the monitor closes it and keeps the draft.
    ctrl(&mut a, 't');
    assert_eq!(ctrl(&mut a, 'c'), Action::None);
    assert!(a.monitor.is_none());
    assert_eq!(a.editor.text(), "half a thought");
}

#[test]
fn arrows_select_and_enter_shows_the_log() {
    let mut a = app();
    a.set_work(vec![
        helper("h2", "fix the parser", WorkState::Running),
        process("proc_ab12cd", "cargo build"),
    ]);
    ctrl(&mut a, 't');
    key(&mut a, KeyCode::Down);
    assert_eq!(a.monitor_index(), Some(1));
    key(&mut a, KeyCode::Down);
    assert_eq!(a.monitor_index(), Some(1), "stays on the last");
    key(&mut a, KeyCode::Enter);
    let s = screen(&a, 120, 30);
    assert!(s.contains("── proc_ab12cd · cargo build"), "{s}");
    assert!(s.contains("Compiling oscar-tui"), "{s}");
    key(&mut a, KeyCode::Up);
    let s = screen(&a, 120, 30);
    assert!(s.contains("── h2 · fix the parser"), "{s}");
    assert!(s.contains("[1s] → read_file src/parser.rs"), "{s}");
    // Esc folds the log first, then leaves.
    key(&mut a, KeyCode::Esc);
    assert!(a.monitor.as_ref().is_some_and(|m| !m.log_open));
    key(&mut a, KeyCode::Esc);
    assert!(a.monitor.is_none());
}

#[test]
fn s_steers_a_running_helper_and_not_a_process() {
    let mut a = app();
    a.set_work(vec![
        helper("h2", "fix the parser", WorkState::Running),
        process("proc_ab12cd", "cargo build"),
    ]);
    ctrl(&mut a, 't');
    key(&mut a, KeyCode::Char('s'));
    assert!(a.monitor.as_ref().unwrap().steer.is_some());
    typed(&mut a, "use the ");
    // A paste goes to the steer, not to the hidden draft.
    a.on_event(Event::Paste("staging db".into()));
    assert!(screen(&a, 120, 30).contains("steer h2 › use the staging db"));
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::SteerWork {
            id: "h2".into(),
            text: "use the staging db".into()
        }
    );
    assert!(a.editor.is_empty());
    assert!(screen(&a, 120, 30).contains("sent to h2"));

    key(&mut a, KeyCode::Down);
    key(&mut a, KeyCode::Char('s'));
    assert!(a.monitor.as_ref().unwrap().steer.is_none());
    assert!(screen(&a, 140, 30).contains("a process cannot be steered"));

    // Esc while typing drops the steer only.
    key(&mut a, KeyCode::Up);
    key(&mut a, KeyCode::Char('s'));
    typed(&mut a, "never mind");
    assert_eq!(key(&mut a, KeyCode::Esc), Action::None);
    assert!(a.monitor.is_some());
    assert!(a.monitor.as_ref().unwrap().steer.is_none());
}

#[test]
fn x_stops_only_after_y() {
    let mut a = app();
    a.set_work(vec![
        helper("h1", "write docs", WorkState::Done),
        helper("h2", "fix the parser", WorkState::Running),
    ]);
    ctrl(&mut a, 't');
    key(&mut a, KeyCode::Char('x'));
    assert!(screen(&a, 120, 30).contains("stop h2 (fix the parser)? y stops it"));
    assert_eq!(key(&mut a, KeyCode::Char('n')), Action::None);
    assert!(screen(&a, 120, 30).contains("not stopped"));
    key(&mut a, KeyCode::Char('x'));
    assert_eq!(
        key(&mut a, KeyCode::Char('y')),
        Action::StopWork("h2".into())
    );
    // A finished one cannot be stopped.
    key(&mut a, KeyCode::Up);
    key(&mut a, KeyCode::Char('x'));
    assert!(!a.monitor.as_ref().unwrap().confirm_stop);
    assert!(screen(&a, 120, 30).contains("h1 is not running"));
}

#[test]
fn an_approval_keeps_priority_over_the_monitor() {
    let mut a = app();
    a.set_work(vec![helper("h2", "fix the parser", WorkState::Running)]);
    ctrl(&mut a, 't');
    a.approval = Some(ApprovalView {
        tool: "bash".into(),
        reason: "[helper h2] shell command requires approval".into(),
        detail: "cargo test".into(),
        session_scope: None,
        always: None,
    });
    let s = screen(&a, 120, 30);
    assert!(s.contains("[helper h2] shell command"), "{s}");
    assert_eq!(key(&mut a, KeyCode::Char('y')), Action::Approve(true));
    assert!(a.monitor.is_some(), "back in the monitor after answering");
}

#[test]
fn the_monitor_says_when_nothing_runs_and_a_gone_selection_moves_on() {
    let mut a = app();
    ctrl(&mut a, 't');
    let s = screen(&a, 120, 30);
    assert!(s.contains("Nothing runs in this conversation"), "{s}");
    key(&mut a, KeyCode::Char('x'));
    assert!(screen(&a, 120, 30).contains("nothing to stop"));
    a.set_work(vec![
        helper("h1", "a", WorkState::Running),
        helper("h2", "b", WorkState::Running),
    ]);
    key(&mut a, KeyCode::Down);
    assert_eq!(a.monitor.as_ref().unwrap().selected.as_deref(), Some("h2"));
    a.set_work(vec![helper("h1", "a", WorkState::Running)]);
    assert_eq!(a.monitor_index(), Some(0));
}

#[test]
fn in_the_monitor_the_mouse_wheel_scrolls_the_log_not_the_transcript() {
    use oscar_tui::ratatui::crossterm::event::{MouseEvent, MouseEventKind};
    let wheel = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        })
    };
    let mut a = app();
    let mut item = helper("h1", "long", WorkState::Running);
    item.log = (0..100).map(|i| format!("step {i}")).collect();
    a.set_work(vec![item]);
    ctrl(&mut a, 't');
    key(&mut a, KeyCode::Enter);
    assert!(screen(&a, 100, 30).contains("step 99"));
    a.on_event(wheel(MouseEventKind::ScrollUp));
    a.on_event(wheel(MouseEventKind::ScrollUp));
    assert_eq!(a.monitor.as_ref().unwrap().scroll, 6);
    assert_eq!(a.scroll, 0, "the transcript stays where it was");
    let s = screen(&a, 100, 30);
    assert!(!s.contains("step 99") && s.contains("step 93"), "{s}");
    a.on_event(wheel(MouseEventKind::ScrollDown));
    assert_eq!(a.monitor.as_ref().unwrap().scroll, 3);
}

#[test]
fn work_text_is_made_safe_to_draw() {
    let mut a = app();
    let mut item = helper("h1", "evil\u{1b}[2Jtask", WorkState::Running);
    item.activity = "line one\nline two".into();
    a.set_work(vec![item]);
    assert!(!a.work[0].label.contains('\u{1b}'));
    assert!(!a.work[0].activity.contains('\n'));
}
