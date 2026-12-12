//! The input box's editing keys, through `App::on_key` / `on_event` and a
//! test backend: new lines, `$EDITOR`, words and kills, undo, multi-line
//! movement, vim mode, the stash, pastes, shell mode, history search and
//! leaving.

use oscar_tui::ratatui::Terminal;
use oscar_tui::ratatui::backend::TestBackend;
use oscar_tui::ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use oscar_tui::{Action, App, Completer, Depth, EditorMode, Status, Theme};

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
        Completer::default(),
    )
}

fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Action {
    app.on_key(KeyEvent::new(code, modifiers))
}

fn key(app: &mut App, code: KeyCode) -> Action {
    press(app, code, KeyModifiers::NONE)
}

fn ctrl(app: &mut App, c: char) -> Action {
    press(app, KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn alt(app: &mut App, c: char) -> Action {
    press(app, KeyCode::Char(c), KeyModifiers::ALT)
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
fn new_lines_come_from_ctrl_j_shift_alt_ctrl_enter_and_a_trailing_backslash() {
    let mut a = app();
    typed(&mut a, "one");
    assert_eq!(ctrl(&mut a, 'j'), Action::None);
    typed(&mut a, "two");
    press(&mut a, KeyCode::Enter, KeyModifiers::SHIFT);
    typed(&mut a, "three");
    press(&mut a, KeyCode::Enter, KeyModifiers::ALT);
    typed(&mut a, "four");
    press(&mut a, KeyCode::Enter, KeyModifiers::CONTROL);
    typed(&mut a, "five\\");
    assert_eq!(key(&mut a, KeyCode::Enter), Action::None, "continued");
    typed(&mut a, "six");
    assert_eq!(a.editor.text(), "one\ntwo\nthree\nfour\nfive\nsix");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Submit("one\ntwo\nthree\nfour\nfive\nsix".into())
    );
    // A backslash in the middle of a line is just a backslash.
    typed(&mut a, "C:\\dir");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Submit("C:\\dir".into())
    );
}

#[test]
fn ctrl_g_and_ctrl_x_ctrl_e_hand_the_draft_to_the_editor() {
    let mut a = app();
    typed(&mut a, "a long prompt");
    assert_eq!(
        ctrl(&mut a, 'g'),
        Action::OpenEditor("a long prompt".into())
    );
    assert_eq!(ctrl(&mut a, 'x'), Action::None);
    assert_eq!(
        ctrl(&mut a, 'e'),
        Action::OpenEditor("a long prompt".into())
    );
    // Ctrl+X then another key: that key does what it always does.
    ctrl(&mut a, 'x');
    ctrl(&mut a, 'a');
    assert_eq!(a.editor.cursor(), 0, "Ctrl+A went to the start");
    assert_eq!(ctrl(&mut a, 'e'), Action::None, "Ctrl+E alone: the end");
    assert_eq!(a.editor.cursor(), a.editor.len());
    // What the editor wrote comes back as the draft.
    a.set_draft("edited\nin vim");
    assert_eq!(a.editor.text(), "edited\nin vim");
}

#[test]
fn words_kills_and_yank() {
    let mut a = app();
    typed(&mut a, "git commit --amend now");
    alt(&mut a, 'b');
    assert_eq!(a.editor.cursor(), 19, "Alt+B: back a word");
    press(&mut a, KeyCode::Left, KeyModifiers::CONTROL);
    assert_eq!(a.editor.cursor(), 13, "Ctrl+←: back a word");
    alt(&mut a, 'f');
    assert_eq!(a.editor.cursor(), 18, "Alt+F: past the next word");
    press(&mut a, KeyCode::Right, KeyModifiers::CONTROL);
    assert_eq!(a.editor.cursor(), 22);
    ctrl(&mut a, 'w');
    assert_eq!(a.editor.text(), "git commit --amend ");
    press(&mut a, KeyCode::Backspace, KeyModifiers::ALT);
    assert_eq!(
        a.editor.text(),
        "git commit --",
        "Alt+Backspace: a word back"
    );
    ctrl(&mut a, 'a');
    alt(&mut a, 'd');
    assert_eq!(a.editor.text(), " commit --", "Alt+D: a word forward");
    ctrl(&mut a, 'k');
    assert_eq!(a.editor.text(), "", "Ctrl+K: to the end of the line");
    ctrl(&mut a, 'y');
    assert_eq!(a.editor.text(), " commit --", "Ctrl+Y: yank");
    key(&mut a, KeyCode::Left);
    ctrl(&mut a, 'u');
    assert_eq!(a.editor.text(), "-", "Ctrl+U: to the start of the line");
}

#[test]
fn undo_and_redo_have_keys_that_do_not_suspend() {
    let mut a = app();
    typed(&mut a, "first second");
    // Ctrl+_ arrives as Ctrl+7 (or Ctrl+/) on most terminals.
    ctrl(&mut a, '7');
    assert_eq!(a.editor.text(), "first");
    alt(&mut a, '_');
    assert_eq!(a.editor.text(), "first second", "Alt+_ redoes");
    ctrl(&mut a, '/');
    assert_eq!(a.editor.text(), "first");
    ctrl(&mut a, '_');
    assert_eq!(a.editor.text(), "");
    press(
        &mut a,
        KeyCode::Char('z'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    assert_eq!(a.editor.text(), "first", "Ctrl+Shift+Z redoes too");
    // A draft cleared with Ctrl+C comes back with undo.
    ctrl(&mut a, 'c');
    assert!(a.editor.is_empty());
    ctrl(&mut a, '_');
    assert_eq!(a.editor.text(), "first");
    // Plain Ctrl+Z suspends.
    assert_eq!(ctrl(&mut a, 'z'), Action::Suspend);
    assert_eq!(a.editor.text(), "first");
}

#[test]
fn home_end_and_arrows_work_inside_multi_line_text_before_history() {
    let mut a = app();
    a.set_history(vec!["older message".into()]);
    typed(&mut a, "line one");
    ctrl(&mut a, 'j');
    typed(&mut a, "line two");
    key(&mut a, KeyCode::Home);
    assert_eq!(a.editor.cursor(), 9, "Home: start of this line");
    key(&mut a, KeyCode::Home);
    assert_eq!(a.editor.cursor(), 0, "Home again: start of the text");
    key(&mut a, KeyCode::End);
    assert_eq!(a.editor.cursor(), 8, "End: end of this line");
    key(&mut a, KeyCode::End);
    assert_eq!(a.editor.cursor(), 17, "End again: end of the text");
    key(&mut a, KeyCode::Up);
    assert_eq!(a.editor.text(), "line one\nline two", "↑ moved up a line");
    assert_eq!(a.editor.cursor(), 8);
    key(&mut a, KeyCode::Down);
    assert_eq!(a.editor.cursor(), 17, "↓ moved back down");
    key(&mut a, KeyCode::Up);
    key(&mut a, KeyCode::Up);
    assert_eq!(
        a.editor.text(),
        "older message",
        "↑ on the first line: history"
    );
    key(&mut a, KeyCode::Down);
    assert_eq!(a.editor.text(), "line one\nline two", "the draft is back");
}

#[test]
fn ctrl_d_deletes_under_the_cursor_and_leaves_only_on_an_empty_prompt() {
    let mut a = app();
    typed(&mut a, "abc");
    key(&mut a, KeyCode::Home);
    assert_eq!(ctrl(&mut a, 'd'), Action::None);
    assert_eq!(a.editor.text(), "bc");
    ctrl(&mut a, 'd');
    ctrl(&mut a, 'd');
    assert!(a.editor.is_empty());
    assert_eq!(ctrl(&mut a, 'd'), Action::Quit);
}

#[test]
fn in_vim_normal_mode_the_right_arrow_fills_in_the_suggested_answer() {
    let mut a = app();
    a.editor_mode = EditorMode::Vim;
    a.user("clean up the logs");
    a.delta("Should I delete them?");
    a.finish_turn(100, "[100 tokens]");
    key(&mut a, KeyCode::Esc);
    assert!(a.vim_normal);
    key(&mut a, KeyCode::Right);
    assert_eq!(a.editor.text(), "yes");
    assert_eq!(key(&mut a, KeyCode::Enter), Action::Submit("yes".into()));
}

#[test]
fn vim_mode_has_normal_and_insert_modes_with_the_common_motions() {
    let mut a = app();
    a.editor_mode = EditorMode::Vim;
    typed(&mut a, "hello wide world");
    assert!(!a.vim_normal, "vim mode starts inserting");
    key(&mut a, KeyCode::Esc);
    assert!(a.vim_normal);
    assert!(screen(&a, 100, 20).contains("-- NORMAL --"));
    assert_eq!(a.editor.cursor(), 15, "Esc steps back onto the last char");
    typed(&mut a, "0");
    assert_eq!(a.editor.cursor(), 0);
    typed(&mut a, "w");
    assert_eq!(a.editor.cursor(), 6);
    typed(&mut a, "e");
    assert_eq!(a.editor.cursor(), 9);
    typed(&mut a, "b");
    assert_eq!(a.editor.cursor(), 6);
    typed(&mut a, "x");
    assert_eq!(a.editor.text(), "hello ide world", "x deletes, never types");
    typed(&mut a, "u");
    assert_eq!(a.editor.text(), "hello wide world", "u undoes");
    ctrl(&mut a, 'r');
    assert_eq!(a.editor.text(), "hello ide world", "Ctrl+R redoes");
    typed(&mut a, "$");
    assert_eq!(a.editor.cursor(), 15);
    typed(&mut a, "l");
    assert_eq!(a.editor.cursor(), 15, "l stops at the end of the line");
    typed(&mut a, "hh");
    assert_eq!(a.editor.cursor(), 13);
    typed(&mut a, "A!");
    assert_eq!(a.editor.text(), "hello ide world!", "A appends at the end");
    key(&mut a, KeyCode::Esc);
    typed(&mut a, "I>");
    assert_eq!(
        a.editor.text(),
        ">hello ide world!",
        "I inserts at the start"
    );
    key(&mut a, KeyCode::Esc);
    typed(&mut a, "onext");
    assert_eq!(a.editor.text(), ">hello ide world!\nnext", "o opens a line");
    key(&mut a, KeyCode::Esc);
    typed(&mut a, "k");
    assert!(a.editor.on_first_line(), "k moves up a line");
    typed(&mut a, "j");
    assert!(a.editor.on_last_line(), "j moves down");
    typed(&mut a, "dd");
    assert_eq!(a.editor.text(), ">hello ide world!", "dd deletes the line");
    typed(&mut a, "0a");
    assert!(!a.vim_normal);
    typed(&mut a, "-");
    assert_eq!(a.editor.text(), ">-hello ide world!", "a inserts after");
    key(&mut a, KeyCode::Esc);
    typed(&mut a, "i");
    assert!(!a.vim_normal, "i inserts");
    key(&mut a, KeyCode::Esc);
    // Enter sends from normal mode; the next draft starts inserting.
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Submit(">-hello ide world!".into())
    );
    assert!(!a.vim_normal);
    // Emacs mode (the default): Esc never changes how keys type.
    let mut e = app();
    typed(&mut e, "x");
    key(&mut e, KeyCode::Esc);
    typed(&mut e, "y");
    assert_eq!(e.editor.text(), "xy");
    assert_eq!(EditorMode::parse("vim"), EditorMode::Vim);
    assert_eq!(EditorMode::parse("emacs"), EditorMode::Emacs);
}

#[test]
fn ctrl_s_stashes_the_draft_and_brings_it_back() {
    let mut a = app();
    typed(&mut a, "half-written plan");
    assert_eq!(ctrl(&mut a, 's'), Action::None);
    assert!(a.editor.is_empty());
    assert!(screen(&a, 160, 20).contains("1 stashed · ctrl+s"));
    typed(&mut a, "quick question");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Submit("quick question".into())
    );
    ctrl(&mut a, 's');
    assert_eq!(a.editor.text(), "half-written plan");
    assert!(a.stash.is_empty());
    assert!(!screen(&a, 160, 20).contains("stashed"));
    // Two stashed drafts come back newest first; none is lost.
    ctrl(&mut a, 's');
    typed(&mut a, "second draft");
    ctrl(&mut a, 's');
    assert_eq!(a.stash.len(), 2);
    ctrl(&mut a, 's');
    assert_eq!(a.editor.text(), "second draft");
}

#[test]
fn ctrl_v_and_alt_v_ask_for_the_clipboard_image() {
    let mut a = app();
    assert_eq!(ctrl(&mut a, 'v'), Action::PasteImage);
    assert_eq!(alt(&mut a, 'v'), Action::PasteImage);
}

#[test]
fn a_long_paste_becomes_a_chip_that_tab_opens_and_sending_expands() {
    let mut a = app();
    let long: String = (1..=120).map(|i| format!("line {i}\n")).collect();
    typed(&mut a, "look at this: ");
    a.on_event(Event::Paste(long.clone()));
    assert_eq!(a.editor.text(), "look at this: [pasted 120 lines]");
    assert!(screen(&a, 100, 20).contains("[pasted 120 lines]"));
    typed(&mut a, " thanks");
    // Sent: the chip opens up into what was pasted.
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Submit(format!("look at this: {long} thanks"))
    );
    assert!(a.pastes.is_empty());
    // A long single line counts characters; Tab on the chip opens it.
    let wide = "x".repeat(2500);
    a.on_event(Event::Paste(wide.clone()));
    assert_eq!(a.editor.text(), "[pasted 2500 chars]");
    assert_eq!(key(&mut a, KeyCode::Tab), Action::None);
    assert_eq!(a.editor.text(), wide);
    a.editor.clear();
    // Two equal pastes get their own chips; $EDITOR sees the text.
    a.on_event(Event::Paste(long.clone()));
    a.on_event(Event::Paste(long.clone()));
    assert_eq!(a.editor.text(), "[pasted 120 lines][pasted 120 lines #2]");
    assert_eq!(
        ctrl(&mut a, 'g'),
        Action::OpenEditor(format!("{long}{long}"))
    );
    a.set_draft("");
    // A short paste goes in as it is (control characters dropped).
    a.on_event(Event::Paste("two\r\nlines\u{1b}".into()));
    assert_eq!(a.editor.text(), "two\nlines");
}

#[test]
fn a_line_starting_with_a_bang_is_a_shell_command_never_a_turn() {
    let mut a = app();
    typed(&mut a, "!git status");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Shell {
            command: "git status".into(),
            share: false
        }
    );
    typed(&mut a, "!!cargo test");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Shell {
            command: "cargo test".into(),
            share: true
        }
    );
    // While a turn runs it is still a shell command, and Tab never queues
    // it as a message.
    a.status.busy = true;
    typed(&mut a, "!ls");
    assert_eq!(key(&mut a, KeyCode::Tab), Action::None);
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Shell {
            command: "ls".into(),
            share: false
        }
    );
    a.status.busy = false;
    // A bare `!` asks the CLI for the usage line.
    typed(&mut a, "!");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Shell {
            command: String::new(),
            share: false
        }
    );
    // A running command stops with Ctrl+C on an empty prompt.
    a.shell_running = true;
    assert_eq!(ctrl(&mut a, 'c'), Action::Cancel);
    assert!(screen(&a, 100, 20).contains("your command is running"));
    a.shell_running = false;
    // Shell lines are in the history like any other.
    assert_eq!(
        a.take_history_added(),
        vec!["!git status", "!!cargo test", "!ls", "!"]
    );
    // A blank before the `!`: a message after all.
    typed(&mut a, " !important: read this");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Submit(" !important: read this".into())
    );
}

#[test]
fn history_is_loaded_deduplicated_and_handed_back_for_saving() {
    let mut a = app();
    a.set_history(vec!["alpha".into(), "beta".into()]);
    typed(&mut a, "alpha");
    key(&mut a, KeyCode::Enter);
    assert_eq!(a.take_history_added(), vec!["alpha"]);
    assert!(a.take_history_added().is_empty());
    key(&mut a, KeyCode::Up);
    assert_eq!(a.editor.text(), "alpha");
    key(&mut a, KeyCode::Up);
    assert_eq!(a.editor.text(), "beta", "the older copy moved to the end");
    key(&mut a, KeyCode::Up);
    assert_eq!(a.editor.text(), "beta", "no third entry");
}

#[test]
fn ctrl_r_searches_the_history_backwards() {
    let mut a = app();
    a.set_history(vec![
        "deploy to staging".into(),
        "run the tests".into(),
        "deploy to production".into(),
        "write the changelog".into(),
    ]);
    typed(&mut a, "my draft");
    assert_eq!(ctrl(&mut a, 'r'), Action::None);
    assert!(a.search.is_some());
    let s = screen(&a, 120, 20);
    assert!(s.contains("history search"), "{s}");
    assert!(
        s.contains("write the changelog"),
        "empty query: the newest\n{s}"
    );
    typed(&mut a, "DEP");
    assert_eq!(a.search_match(), Some("deploy to production"));
    assert!(screen(&a, 120, 20).contains("\"DEP\""));
    ctrl(&mut a, 'r');
    assert_eq!(a.search_match(), Some("deploy to staging"), "Ctrl+R: older");
    ctrl(&mut a, 'r');
    assert_eq!(a.search_match(), Some("deploy to staging"), "no older one");
    // Esc: the draft as it was.
    key(&mut a, KeyCode::Esc);
    assert!(a.search.is_none());
    assert_eq!(a.editor.text(), "my draft");
    // Enter takes the match into the prompt; nothing is sent.
    ctrl(&mut a, 'r');
    typed(&mut a, "tests");
    assert_eq!(key(&mut a, KeyCode::Enter), Action::None);
    assert!(a.search.is_none());
    assert_eq!(a.editor.text(), "run the tests");
    assert_eq!(
        key(&mut a, KeyCode::Enter),
        Action::Submit("run the tests".into())
    );
    // No match says so; Backspace widens again.
    ctrl(&mut a, 'r');
    typed(&mut a, "zzz");
    assert_eq!(a.search_match(), None);
    assert!(screen(&a, 120, 20).contains("no match"));
    key(&mut a, KeyCode::Backspace);
    key(&mut a, KeyCode::Backspace);
    key(&mut a, KeyCode::Backspace);
    assert_eq!(a.search_match(), Some("run the tests"));
    ctrl(&mut a, 'c');
    assert!(a.search.is_none(), "Ctrl+C closes the search");
}

#[test]
fn ctrl_c_twice_while_a_turn_runs_leaves() {
    let mut a = app();
    a.status.busy = true;
    assert_eq!(ctrl(&mut a, 'c'), Action::Cancel);
    assert_eq!(ctrl(&mut a, 'c'), Action::ForceQuit);
    // Another key in between: the next Ctrl+C only stops again.
    let mut a = app();
    a.status.busy = true;
    assert_eq!(ctrl(&mut a, 'c'), Action::Cancel);
    key(&mut a, KeyCode::Left);
    assert_eq!(ctrl(&mut a, 'c'), Action::Cancel);
    // A draft is cleared first, then the turn stops, then Oscar leaves.
    let mut a = app();
    a.status.busy = true;
    typed(&mut a, "draft");
    assert_eq!(ctrl(&mut a, 'c'), Action::None);
    assert_eq!(ctrl(&mut a, 'c'), Action::Cancel);
    assert_eq!(ctrl(&mut a, 'c'), Action::ForceQuit);
}
