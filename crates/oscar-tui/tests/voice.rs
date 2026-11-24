//! Push-to-talk keys in the full-screen chat: Ctrl+B records and stops, Esc
//! drops the recording, the transcript lands in the input and a second
//! Ctrl+B (or Enter) sends it.

use oscar_tui::ratatui::Terminal;
use oscar_tui::ratatui::backend::TestBackend;
use oscar_tui::ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use oscar_tui::{Action, App, ApprovalView, Completer, Depth, Status, Theme, VoiceState};

fn app() -> App {
    App::new(
        Status {
            version: "0.0.1".into(),
            provider: "p".into(),
            model: "m".into(),
            session: "s-1".into(),
            ..Default::default()
        },
        Completer::default(),
    )
}

fn key(app: &mut App, code: KeyCode) -> Action {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl_b(app: &mut App) -> Action {
    app.on_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL))
}

fn screen(app: &App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(110, 24)).unwrap();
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
fn ctrl_b_records_stops_and_sends_the_transcript() {
    let mut a = app();
    // Idle: Ctrl+B asks the chat to start recording.
    assert_eq!(ctrl_b(&mut a), Action::VoiceToggle);
    a.voice = VoiceState::Recording(std::time::Instant::now());
    assert!(screen(&a).contains("recording"), "{}", screen(&a));
    // Recording: Ctrl+B stops it.
    assert_eq!(ctrl_b(&mut a), Action::VoiceToggle);
    a.voice = VoiceState::Transcribing;
    assert!(screen(&a).contains("transcribing"));
    // Transcribing: Ctrl+B waits.
    assert_eq!(ctrl_b(&mut a), Action::None);
    // The transcript lands in the input, and is not sent by itself.
    a.voice_transcript("turn on the lights\n");
    assert_eq!(a.voice, VoiceState::Idle);
    assert_eq!(a.editor.text(), "turn on the lights");
    assert!(a.voice_draft);
    assert!(screen(&a).contains("Enter or Ctrl+B sends"));
    // A second Ctrl+B sends it, marked as spoken.
    assert_eq!(ctrl_b(&mut a), Action::Submit("turn on the lights".into()));
    assert!(a.last_submit_voice);
    assert!(!a.voice_draft);
    assert!(a.editor.is_empty());

    // A typed message is not spoken.
    for c in "typed".chars() {
        key(&mut a, KeyCode::Char(c));
    }
    assert_eq!(key(&mut a, KeyCode::Enter), Action::Submit("typed".into()));
    assert!(!a.last_submit_voice);
}

#[test]
fn enter_sends_an_edited_transcript_and_esc_drops_a_recording() {
    let mut a = app();
    for c in "please".chars() {
        key(&mut a, KeyCode::Char(c));
    }
    // A transcript joins what was typed.
    a.voice_transcript("read the news");
    assert_eq!(a.editor.text(), "please read the news");
    key(&mut a, KeyCode::Char('!'));
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Submit("please read the news!".into())
    );
    assert!(a.last_submit_voice);

    // Esc while recording cancels it (and nothing else).
    a.voice = VoiceState::Recording(std::time::Instant::now());
    assert_eq!(key(&mut a, KeyCode::Esc), Action::VoiceCancel);
    assert_eq!(a.voice, VoiceState::Idle);
    // Esc while transcribing too.
    a.voice = VoiceState::Transcribing;
    assert_eq!(key(&mut a, KeyCode::Esc), Action::VoiceCancel);
    // Idle, Esc is Esc again.
    assert_eq!(key(&mut a, KeyCode::Esc), Action::None);

    // Ctrl-C on a transcript clears it: Ctrl+B records again.
    a.voice_transcript("never mind");
    a.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(a.editor.is_empty() && !a.voice_draft);
    assert_eq!(ctrl_b(&mut a), Action::VoiceToggle);
}

#[test]
fn a_modal_takes_ctrl_b_like_any_other_key() {
    let mut a = app();
    a.approval = Some(ApprovalView {
        tool: "bash".into(),
        reason: "r".into(),
        detail: "ls".into(),
        session_scope: None,
        always: None,
    });
    assert_eq!(ctrl_b(&mut a), Action::None);
    assert!(a.approval.is_some(), "the approval is still open");
    let names: Vec<&str> = oscar_tui::COMMANDS.iter().map(|c| c.name).collect();
    assert!(names.contains(&"/voice") && names.contains(&"/browser"));
}
