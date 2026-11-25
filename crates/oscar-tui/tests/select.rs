//! Selecting the transcript with the mouse: press, drag, let go, and the
//! text comes back as `Action::Copy` (the CLI puts it on the clipboard);
//! a click, a key, Esc and new output take the selection away.

use oscar_tui::ratatui::Terminal;
use oscar_tui::ratatui::backend::TestBackend;
use oscar_tui::ratatui::buffer::Buffer;
use oscar_tui::ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use oscar_tui::ratatui::style::Modifier;
use oscar_tui::{Action, App, ApprovalView, Completer, Depth, Status, Theme, ToolDetail};

const W: u16 = 60;
const H: u16 = 24;

fn app() -> App {
    App::new(
        Status {
            version: "0.0.1".into(),
            provider: "fake".into(),
            model: "fake".into(),
            workspace: "/ws".into(),
            approve: "ask".into(),
            sandbox: "host".into(),
            session: "s-1".into(),
            ..Default::default()
        },
        Completer::default(),
    )
}

fn draw(app: &App) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(W, H)).unwrap();
    let theme = Theme::new(Depth::None);
    terminal
        .draw(|f| oscar_tui::render(f, app, &theme))
        .unwrap();
    terminal.backend().buffer().clone()
}

/// Where `needle` starts on the screen (column, row).
fn find(buf: &Buffer, needle: &str) -> (u16, u16) {
    for y in 0..buf.area.height {
        let mut row = String::new();
        let mut columns = Vec::new();
        for x in 0..buf.area.width {
            for c in buf[(x, y)].symbol().chars() {
                row.push(c);
                columns.push(x);
            }
        }
        if let Some(at) = row.find(needle) {
            return (columns[row[..at].chars().count()], y);
        }
    }
    panic!("{needle:?} is not on the screen:\n{}", text(buf));
}

fn text(buf: &Buffer) -> String {
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn mouse(app: &mut App, kind: MouseEventKind, (x, y): (u16, u16)) -> Action {
    app.on_event(Event::Mouse(MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    }))
}

/// Press at `from`, drag through to `to`, let go there.
fn select(app: &mut App, from: (u16, u16), to: (u16, u16)) -> Action {
    mouse(app, MouseEventKind::Down(MouseButton::Left), from);
    let mid = (from.0.max(to.0), from.1.midpoint(to.1));
    mouse(app, MouseEventKind::Drag(MouseButton::Left), mid);
    mouse(app, MouseEventKind::Drag(MouseButton::Left), to);
    mouse(app, MouseEventKind::Up(MouseButton::Left), to)
}

fn click(app: &mut App, at: (u16, u16)) -> Action {
    mouse(app, MouseEventKind::Down(MouseButton::Left), at);
    mouse(app, MouseEventKind::Up(MouseButton::Left), at)
}

fn reversed(buf: &Buffer, (x, y): (u16, u16)) -> bool {
    buf[(x, y)]
        .style()
        .add_modifier
        .contains(Modifier::REVERSED)
}

const PARAGRAPH: &str = "Alpha bravo charlie delta echo foxtrot golf hotel india juliet \
                         kilo lima mike november oscar papa quebec romeo sierra tango.";

fn with_reply(reply: &str) -> App {
    let mut a = app();
    a.user("hello");
    a.delta(reply);
    a.end_reply();
    a
}

#[test]
fn dragging_over_a_wrapped_reply_copies_it_as_one_line() {
    let mut a = with_reply(&format!("{PARAGRAPH}\n\nSecond paragraph."));
    let buf = draw(&a);
    let start = find(&buf, "Alpha");
    let end = find(&buf, "paragraph.");
    // The reply wraps over several rows on this screen.
    assert!(end.1 >= start.1 + 3, "{}", text(&buf));
    let action = select(&mut a, start, (end.0 + 9, end.1));
    assert_eq!(
        action,
        Action::Copy(format!("{PARAGRAPH}\n\nSecond paragraph."))
    );
    // Still marked after the copy: reversed cells, from the press on.
    let buf = draw(&a);
    assert!(reversed(&buf, start));
    assert!(reversed(&buf, (end.0 + 9, end.1)));
    assert!(!reversed(&buf, (start.0 - 1, start.1)), "before it");
    assert!(!reversed(&buf, (end.0 + 10, end.1)), "after it");
    let label = find(&buf, "oscar ›");
    assert!(!reversed(&buf, label));
    assert!(a.selection.get().is_some());
}

#[test]
fn part_of_a_row_and_rows_dragged_backwards_copy_what_is_shown() {
    let mut a = with_reply("one two three four");
    let buf = draw(&a);
    // (The banner's "network" has a `two` in it too.)
    let one = find(&buf, "one two");
    let two = (one.0 + 4, one.1);
    // Backwards: from the end of `three` to the start of `two`.
    let three = find(&buf, "three");
    assert_eq!(
        select(&mut a, (three.0 + 4, three.1), two),
        Action::Copy("two three".into())
    );
    // From the user's line into the reply: the labels are on the screen,
    // so they are copied, each row on a line of its own.
    let you = find(&buf, "you ›");
    let four = find(&buf, "four");
    assert_eq!(
        select(&mut a, you, (four.0 + 3, four.1)),
        Action::Copy("you › hello\n\noscar › one two three four".into())
    );
}

#[test]
fn a_click_without_a_drag_selects_nothing_and_clears_a_selection() {
    let mut a = with_reply(PARAGRAPH);
    let buf = draw(&a);
    let alpha = find(&buf, "Alpha");
    assert_eq!(click(&mut a, alpha), Action::None);
    assert!(a.selection.get().is_none());
    assert!(matches!(
        select(&mut a, alpha, (alpha.0 + 10, alpha.1)),
        Action::Copy(_)
    ));
    assert!(a.selection.get().is_some());
    // A click elsewhere takes it away.
    std::thread::sleep(std::time::Duration::from_millis(600));
    assert_eq!(click(&mut a, (alpha.0 + 20, alpha.1)), Action::None);
    assert!(a.selection.get().is_none());
    let buf = draw(&a);
    assert!(!reversed(&buf, alpha));
}

#[test]
fn a_key_or_esc_clears_the_selection_and_esc_does_nothing_else() {
    let mut a = with_reply(PARAGRAPH);
    let buf = draw(&a);
    let alpha = find(&buf, "Alpha");
    select(&mut a, alpha, (alpha.0 + 10, alpha.1));
    assert!(a.selection.get().is_some());
    // Esc only clears it: the empty prompt's double Esc is not armed.
    let esc = |a: &mut App| a.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(esc(&mut a), Action::None);
    assert!(a.selection.get().is_none());
    assert_eq!(esc(&mut a), Action::None, "a first Esc on the empty prompt");
    assert!(a.transcript.is_none());
    // A key clears it and types as usual.
    select(&mut a, alpha, (alpha.0 + 10, alpha.1));
    a.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(a.selection.get().is_none());
    assert_eq!(a.editor.text(), "x");
    // So does a paste.
    select(&mut a, alpha, (alpha.0 + 10, alpha.1));
    a.on_event(Event::Paste("y".into()));
    assert!(a.selection.get().is_none());
}

#[test]
fn new_output_that_moves_the_view_clears_a_finished_selection() {
    let mut a = with_reply(PARAGRAPH);
    let buf = draw(&a);
    let alpha = find(&buf, "Alpha");
    select(&mut a, alpha, (alpha.0 + 10, alpha.1));
    // A redraw with nothing new keeps it.
    draw(&a);
    assert!(a.selection.get().is_some());
    a.notice("something happened");
    let buf = draw(&a);
    assert!(a.selection.get().is_none());
    assert!(!reversed(&buf, alpha));
    // Another size lays the transcript out again.
    select(&mut a, alpha, (alpha.0 + 10, alpha.1));
    a.on_event(Event::Resize(80, 30));
    assert!(a.selection.get().is_none());
}

#[test]
fn the_highlight_follows_the_drag() {
    let mut a = with_reply(PARAGRAPH);
    let buf = draw(&a);
    let alpha = find(&buf, "Alpha");
    mouse(&mut a, MouseEventKind::Down(MouseButton::Left), alpha);
    mouse(
        &mut a,
        MouseEventKind::Drag(MouseButton::Left),
        (alpha.0 + 4, alpha.1 + 1),
    );
    let buf = draw(&a);
    assert!(reversed(&buf, alpha));
    // The rest of the first row, and the second up to the pointer.
    assert!(reversed(&buf, (W - 3, alpha.1)));
    assert!(reversed(&buf, (alpha.0 + 4, alpha.1 + 1)));
    assert!(!reversed(&buf, (alpha.0 + 5, alpha.1 + 1)));
    // Let go: copied.
    let action = mouse(
        &mut a,
        MouseEventKind::Up(MouseButton::Left),
        (alpha.0 + 4, alpha.1 + 1),
    );
    let Action::Copy(text) = action else {
        panic!("{action:?}")
    };
    assert!(text.starts_with("Alpha bravo"), "{text}");
    assert!(!text.contains('\n'), "one wrapped paragraph: {text:?}");
}

#[test]
fn a_double_click_copies_a_word_and_a_triple_click_a_line() {
    let mut a = with_reply("see /tmp/notes-1.txt for more");
    let buf = draw(&a);
    let path = find(&buf, "notes");
    click(&mut a, path);
    mouse(&mut a, MouseEventKind::Down(MouseButton::Left), path);
    assert_eq!(
        mouse(&mut a, MouseEventKind::Up(MouseButton::Left), path),
        Action::Copy("/tmp/notes-1.txt".into())
    );
    mouse(&mut a, MouseEventKind::Down(MouseButton::Left), path);
    assert_eq!(
        mouse(&mut a, MouseEventKind::Up(MouseButton::Left), path),
        Action::Copy("oscar › see /tmp/notes-1.txt for more".into())
    );
}

#[test]
fn tool_output_is_copied_without_the_card_border() {
    let mut a = app();
    a.tool_detail = ToolDetail::Full;
    a.tool_call("bash", "ls");
    a.tool_result("bash", true);
    a.tool_output("bash", Vec::new(), "first.txt\n  indented.txt");
    let buf = draw(&a);
    let first = find(&buf, "│ first.txt");
    let indented = find(&buf, "indented.txt");
    // From the card's margin (left of the border) to the end of the output.
    assert_eq!(
        select(
            &mut a,
            (first.0 - 2, first.1),
            (indented.0 + 11, indented.1)
        ),
        Action::Copy("first.txt\n  indented.txt".into())
    );
}

#[test]
fn a_code_block_is_copied_without_its_padding() {
    let mut a = with_reply("Run this:\n\n```sh\necho one\n  echo two\n```\n");
    let buf = draw(&a);
    let one = find(&buf, "echo one");
    let two = find(&buf, "echo two");
    // From the transcript's first column (the screen's first is padding)
    // to past its last.
    assert_eq!(
        select(&mut a, (1, one.1), (W - 1, two.1)),
        Action::Copy("echo one\n  echo two".into())
    );
}

#[test]
fn a_code_line_longer_than_the_screen_is_copied_back_whole() {
    // The block is 48 columns wide here: the line is cut right after a
    // blank, which must survive.
    let long = format!("{} tail end", "x".repeat(47));
    let mut a = with_reply(&format!("```\n{long}\nnext\n```\n"));
    let buf = draw(&a);
    let start = find(&buf, "xxxx");
    let tail = find(&buf, "tail end");
    assert_eq!(
        tail.1,
        start.1 + 1,
        "cut onto a second row:\n{}",
        text(&buf)
    );
    let next = find(&buf, "next");
    assert_eq!(
        select(&mut a, start, (next.0 + 3, next.1)),
        Action::Copy(format!("{long}\nnext"))
    );
}

#[test]
fn wide_characters_are_copied_once() {
    let mut a = with_reply("日本語 and 🙂 too");
    let buf = draw(&a);
    let start = find(&buf, "日");
    let end = find(&buf, "too");
    assert_eq!(
        select(&mut a, start, (end.0 + 2, end.1)),
        Action::Copy("日本語 and 🙂 too".into())
    );
}

#[test]
fn copy_on_select_off_shift_and_open_boxes_leave_the_mouse_alone() {
    let mut a = with_reply(PARAGRAPH);
    let buf = draw(&a);
    let alpha = find(&buf, "Alpha");
    a.copy_on_select = false;
    assert_eq!(select(&mut a, alpha, (alpha.0 + 10, alpha.1)), Action::None);
    assert!(a.selection.get().is_none());
    a.copy_on_select = true;
    // Shift+drag is the terminal's own selection.
    a.on_event(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: alpha.0,
        row: alpha.1,
        modifiers: KeyModifiers::SHIFT,
    }));
    assert_eq!(
        mouse(
            &mut a,
            MouseEventKind::Up(MouseButton::Left),
            (alpha.0 + 10, alpha.1)
        ),
        Action::None
    );
    // An approval waiting over the transcript.
    a.approval = Some(ApprovalView {
        tool: "bash".into(),
        reason: "r".into(),
        detail: "d".into(),
        session_scope: None,
        always: None,
    });
    assert_eq!(select(&mut a, alpha, (alpha.0 + 10, alpha.1)), Action::None);
    a.approval = None;
    // Outside the transcript (the input box) nothing starts.
    let input = find(&draw(&a), "Ask Oscar");
    assert_eq!(select(&mut a, input, (input.0 + 5, input.1)), Action::None);
    // The wheel still scrolls.
    for i in 0..60 {
        a.notice(&format!("line {i}"));
    }
    draw(&a);
    mouse(&mut a, MouseEventKind::ScrollUp, alpha);
    assert_eq!(a.scroll, 3);
}

#[test]
fn the_more_lines_note_is_not_copied_and_dragging_below_scrolls() {
    let mut a = app();
    for i in 0..60 {
        a.notice(&format!("line {i}"));
    }
    draw(&a);
    for _ in 0..3 {
        mouse(&mut a, MouseEventKind::ScrollUp, (5, 5));
    }
    let buf = draw(&a);
    let note = find(&buf, "more lines below");
    let top = find(&buf, "line ");
    let first = text(&buf)
        .lines()
        .nth(top.1 as usize)
        .unwrap()
        .trim()
        .to_string();
    // Over the whole transcript: every line but the note.
    let action = select(&mut a, top, (W - 1, note.1));
    let Action::Copy(copied) = action else {
        panic!("{action:?}")
    };
    assert!(copied.starts_with(&first), "{copied}");
    assert!(!copied.contains("more lines"), "{copied}");
    // Dragging below the transcript scrolls it down a line at a time.
    let before = a.scroll;
    mouse(&mut a, MouseEventKind::Down(MouseButton::Left), top);
    mouse(&mut a, MouseEventKind::Drag(MouseButton::Left), (5, H - 1));
    assert_eq!(a.scroll, before - 1);
    draw(&a);
    mouse(&mut a, MouseEventKind::Drag(MouseButton::Left), (5, H - 1));
    assert_eq!(a.scroll, before - 2);
}

#[test]
fn dragging_up_on_the_top_row_scrolls_up() {
    let mut a = app();
    for i in 0..60 {
        a.notice(&format!("line {i}"));
    }
    let buf = draw(&a);
    // Pressed on the end of the last line.
    let last = find(&buf, "line 59");
    let pressed = (last.0 + 6, last.1);
    let first = text(&buf).lines().next().unwrap().trim().to_string();
    let shown_first: usize = first.trim_start_matches("line ").parse().unwrap();
    let top = (last.0, 0);
    mouse(&mut a, MouseEventKind::Down(MouseButton::Left), pressed);
    mouse(&mut a, MouseEventKind::Drag(MouseButton::Left), top);
    assert_eq!(a.scroll, 1);
    draw(&a);
    mouse(&mut a, MouseEventKind::Drag(MouseButton::Left), top);
    assert_eq!(a.scroll, 2);
    draw(&a);
    let action = mouse(&mut a, MouseEventKind::Up(MouseButton::Left), top);
    let Action::Copy(copied) = action else {
        panic!("{action:?}")
    };
    // From two lines above what the top row showed when the drag began
    // down to the line pressed (scrolled below the screen now), the line
    // under the "more lines" note on the way included.
    assert!(
        copied.starts_with(&format!("line {}\n", shown_first - 2)),
        "{copied}"
    );
    assert!(copied.ends_with("line 57\nline 58\nline 59"), "{copied}");
}

#[test]
fn how_a_copy_went_shows_in_the_input_box_title_for_a_while() {
    let mut a = app();
    a.flash("copied 12 characters");
    assert_eq!(a.flash_text(), Some("copied 12 characters"));
    let shown = text(&draw(&a));
    assert!(shown.contains(" copied 12 characters "), "{shown}");
    // Not over a question waiting for an answer.
    a.approval = Some(ApprovalView {
        tool: "bash".into(),
        reason: "r".into(),
        detail: "d".into(),
        session_scope: None,
        always: None,
    });
    let shown = text(&draw(&a));
    assert!(!shown.contains("copied 12"), "{shown}");
    assert!(shown.contains("answer the approval above"), "{shown}");
}
