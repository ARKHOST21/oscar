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

/// A help text taller than the box (a skill's setup with several settings)
/// scrolls; every field, the one being typed into among them, and the keys
/// stay on screen.
#[test]
fn long_help_text_scrolls_and_every_field_stays_on_screen() {
    let mut app = App::default();
    let help: String = (1..=40)
        .map(|i| format!("HELP-{i:02}: what setting {i} is for.\n"))
        .collect();
    let field = |label: &str, masked| SecretFieldView {
        label: label.into(),
        masked,
    };
    app.ask_secret(SecretView::new(
        "Set up the pixel-art skill".into(),
        help,
        vec![
            field("API host", false),
            field("API user", false),
            field("API key", true),
            field("Project", false),
        ],
    ));
    let shown = screen(&app);
    for label in ["› API host:", "API user:", "API key:", "Project:"] {
        assert!(shown.contains(label), "{label}:\n{shown}");
    }
    assert!(
        shown.contains("Enter moves to the next field · Esc cancels"),
        "{shown}"
    );
    assert!(
        shown.contains("HELP-01") && !shown.contains("HELP-40"),
        "{shown}"
    );
    assert!(shown.contains("more lines below"), "{shown}");

    // End shows the end of the help; typing still fills the field.
    key(&mut app, KeyCode::End);
    let shown = screen(&app);
    assert!(
        shown.contains("HELP-40") && !shown.contains("HELP-01"),
        "{shown}"
    );
    assert!(shown.contains("the text ends here"), "{shown}");
    typed(&mut app, "pixel.example");
    key(&mut app, KeyCode::Enter);
    let shown = screen(&app);
    assert!(
        shown.contains("API host: pixel.example") && shown.contains("› API user:"),
        "{shown}"
    );
    key(&mut app, KeyCode::Home);
    assert!(screen(&app).contains("HELP-01"));
}
