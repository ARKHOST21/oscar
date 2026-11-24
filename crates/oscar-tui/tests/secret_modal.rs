//! The masked-input modal used to save a login: the password is never drawn,
//! never in `Debug`, and the modal takes every key while open.

use oscar_tui::ratatui::Terminal;
use oscar_tui::ratatui::backend::TestBackend;
use oscar_tui::ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use oscar_tui::{Action, App, Depth, Masked, SecretFieldView, SecretView, Theme};

const PASSWORD: &str = "Hidden-Pa55-q7";

fn key(app: &mut App, code: KeyCode) -> Action {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        key(app, KeyCode::Char(c));
    }
}

fn screen(app: &App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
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

fn prompt() -> SecretView {
    SecretView::new(
        "Save a login for https://github.com".into(),
        "The password is encrypted on this machine.".into(),
        vec![
            SecretFieldView {
                label: "Username or email".into(),
                masked: false,
            },
            SecretFieldView {
                label: "Password".into(),
                masked: true,
            },
        ],
    )
}

#[test]
fn typing_fills_fields_and_the_password_is_never_drawn() {
    let mut app = App::default();
    app.secret = Some(prompt());
    assert!(app.suggestions().is_empty());
    let s = screen(&app);
    assert!(s.contains("Save a login for https://github.com"), "{s}");
    assert!(s.contains("answer the prompt above"), "{s}");

    typed(&mut app, "alice");
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    typed(&mut app, PASSWORD);
    key(&mut app, KeyCode::Char('!'));
    key(&mut app, KeyCode::Backspace);
    let s = screen(&app);
    assert!(s.contains("alice"), "the username is shown: {s}");
    assert!(!s.contains(PASSWORD) && !s.contains("Hidden"), "{s}");
    assert!(s.contains(&"•".repeat(PASSWORD.len())), "{s}");
    assert!(s.contains("Enter saves"), "{s}");
    assert!(
        !format!("{app:?}").contains(PASSWORD),
        "Debug shows no secret"
    );

    match key(&mut app, KeyCode::Enter) {
        Action::SecretSubmitted(values) => {
            assert_eq!(values.len(), 2);
            assert_eq!(values[0].expose(), "alice");
            assert_eq!(values[1].expose(), PASSWORD);
            assert!(!format!("{values:?}").contains(PASSWORD));
        }
        other => panic!("{other:?}"),
    }
    assert!(app.secret.is_none());
    assert!(
        app.editor.text().is_empty(),
        "nothing leaked into the input box"
    );
}

#[test]
fn a_paste_lands_in_the_field_and_esc_cancels() {
    let mut app = App::default();
    app.secret = Some(prompt());
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::Paste(format!("{PASSWORD}\n")));
    let s = screen(&app);
    assert!(!s.contains(PASSWORD), "{s}");
    assert_eq!(app.secret.as_ref().unwrap().input, Masked::new(PASSWORD));
    assert_eq!(key(&mut app, KeyCode::Esc), Action::SecretCancelled);
    assert!(app.secret.is_none());

    app.secret = Some(prompt());
    assert_eq!(
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        Action::SecretCancelled
    );
}
