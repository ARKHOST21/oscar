//! `oscar kanban`, `!kanban` in chats and `/kanban` in the terminal chats:
//! the board the user and the agent share (see `oscar_state::kanban`).

use crate::{Cfg, visible, visible_inline};
use anyhow::{Result, anyhow};
use clap::Subcommand;
use oscar_state::kanban::parse_assignee;
use oscar_state::{CardFilter, NewCard, Store};

#[derive(Subcommand)]
pub(crate) enum KanbanCmd {
    /// The boards, with how many cards each column holds.
    Boards,
    /// Create a board.
    NewBoard {
        /// Short name: lowercase letters, digits, dashes.
        slug: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value = "")]
        description: String,
        /// Columns, comma-separated; the last counts as finished. Default:
        /// todo, ready, doing, blocked, review, done.
        #[arg(long)]
        columns: Option<String>,
    },
    /// Remove a board and all its cards.
    RemoveBoard { slug: String },
    /// The cards, by column (one board, or all).
    List {
        #[arg(long)]
        board: Option<String>,
        #[arg(long)]
        status: Option<String>,
        /// user, agent or helper.
        #[arg(long)]
        assignee: Option<String>,
        /// Archived cards too.
        #[arg(long)]
        all: bool,
    },
    /// One card with its description, links and comments.
    Show { card: String },
    /// Add a card.
    Add {
        title: String,
        #[arg(long)]
        board: Option<String>,
        #[arg(long, default_value = "")]
        description: String,
        /// user, agent or helper.
        #[arg(long)]
        assignee: Option<String>,
        #[arg(long, default_value_t = 0)]
        priority: i64,
        /// The column (default: the board's first).
        #[arg(long)]
        status: Option<String>,
    },
    /// Move a card to another column.
    Move { card: String, status: String },
    /// Assign a card: user, agent, helper or none.
    Assign { card: String, who: String },
    /// Comment on a card.
    Comment { card: String, text: String },
    /// Link a card: session, job, card, depends_on or url.
    Link {
        card: String,
        kind: String,
        target: String,
    },
    /// Archive a card.
    Archive { card: String },
    /// Delete a card for good.
    Remove { card: String },
}

fn card_number(text: &str) -> Result<i64> {
    text.trim()
        .trim_start_matches('#')
        .parse()
        .map_err(|_| anyhow!("`{text}` is not a card number"))
}

fn err(e: oscar_state::StateError) -> anyhow::Error {
    anyhow!(visible(&e.to_string()))
}

/// One card on one line.
fn card_line(store: &Store, card: &oscar_state::Card) -> String {
    let who = card
        .assignee
        .as_deref()
        .map(|a| format!(" @{a}"))
        .unwrap_or_default();
    let priority = if card.priority != 0 {
        format!(" (p{})", card.priority)
    } else {
        String::new()
    };
    let waiting = store
        .kanban_blockers(card.id)
        .map(|b| {
            if b.is_empty() {
                String::new()
            } else {
                format!(
                    " — waits for {}",
                    b.iter()
                        .map(|c| format!("#{}", c.id))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        })
        .unwrap_or_default();
    format!("#{} {}{who}{priority}{waiting}", card.id, card.title)
}

/// A card in full, for terminals and chats.
fn card_text(store: &Store, id: i64) -> Result<String, String> {
    let card = store
        .kanban_card(id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("no card #{id}"))?;
    let mut out = format!(
        "#{} {} [{} / {}]{}\n",
        card.id,
        card.title,
        card.board,
        card.status,
        card.assignee
            .as_deref()
            .map(|a| format!(" @{a}"))
            .unwrap_or_default()
    );
    if !card.description.is_empty() {
        out.push_str(&format!("{}\n", card.description));
    }
    let links = store.kanban_links(id).map_err(|e| e.to_string())?;
    if !links.is_empty() {
        out.push_str("links: ");
        out.push_str(
            &links
                .iter()
                .map(|l| format!("{} {}", l.kind, l.target))
                .collect::<Vec<_>>()
                .join(", "),
        );
        out.push('\n');
    }
    for c in store.kanban_comments(id, 20).map_err(|e| e.to_string())? {
        let date = c
            .created_at
            .get(..16)
            .unwrap_or(&c.created_at)
            .replace('T', " ");
        let mark = if c.kind == "event" { "·" } else { "—" };
        out.push_str(&format!("{mark} {date} {}: {}\n", c.author, c.body));
    }
    Ok(out.trim_end().to_string())
}

/// The board by column, a few cards each: for `!kanban` and `/kanban`.
/// `arg` names another board, or `#n` a card.
pub(crate) fn overview(store: &Store, arg: Option<&str>) -> String {
    let arg = arg.map(str::trim).filter(|a| !a.is_empty());
    if let Some(card) = arg.and_then(|a| a.strip_prefix('#').or(Some(a)))
        && let Ok(id) = card.parse::<i64>()
    {
        return card_text(store, id).unwrap_or_else(|e| e);
    }
    let board = match store.kanban_board_or_default(arg) {
        Ok(b) => b,
        Err(e) => return e.to_string(),
    };
    let cards = match store.kanban_cards(&CardFilter {
        board: Some(board.slug.clone()),
        ..Default::default()
    }) {
        Ok(c) => c,
        Err(e) => return e.to_string(),
    };
    let mut out = format!("Board {} ({} open cards)\n", board.name, cards.len());
    for column in &board.columns {
        let here: Vec<&oscar_state::Card> = cards.iter().filter(|c| &c.status == column).collect();
        out.push_str(&format!("\n{column} ({})\n", here.len()));
        // The finished column shows only its latest few.
        let shown = if column == board.done_column() { 3 } else { 8 };
        for card in here.iter().take(shown) {
            out.push_str(&format!("  {}\n", card_line(store, card)));
        }
        if here.len() > shown {
            out.push_str(&format!("  … and {} more\n", here.len() - shown));
        }
    }
    let others: Vec<String> = store
        .kanban_boards()
        .unwrap_or_default()
        .into_iter()
        .filter(|b| b.slug != board.slug)
        .map(|b| b.slug)
        .collect();
    if !others.is_empty() {
        out.push_str(&format!("\nOther boards: {}", others.join(", ")));
    }
    out.trim_end().to_string()
}

/// The fewest words after the action each one needs.
pub(crate) fn chat_action_arity(action: &str) -> Option<usize> {
    Some(match action {
        "add" | "show" | "archive" => 1,
        "move" | "assign" | "comment" => 2,
        "link" => 3,
        "next" | "boards" | "watch" | "unwatch" | "watching" | "help" | "list" => 0,
        _ => return None,
    })
}

const CHAT_HELP: &str = "!kanban — the board; !kanban <board> another board; !kanban #n a card\n\
!kanban add [board:<slug>] [@agent|@user|@helper] <title> — add a card\n\
!kanban move #n <column> · !kanban assign #n <agent|user|helper|none>\n\
!kanban comment #n <text> · !kanban link #n <session|job|card|depends_on|url> <target>\n\
!kanban show #n · !kanban archive #n · !kanban next [agent|user|helper] · !kanban boards\n\
!kanban watch [board|#n] [wake] — tell this chat when cards finish, block or fail (wake: and \
start a turn about it)\n\
!kanban unwatch [board|#n|all] · !kanban watching";

/// A watch's target: `None` (every board), a board slug, or `#n`.
fn watch_scope(word: Option<&str>) -> Result<(Option<String>, Option<i64>), String> {
    match word.map(str::trim).filter(|w| !w.is_empty()) {
        None | Some("all") | Some("*") => Ok((None, None)),
        Some(w) => match w.strip_prefix('#').map(str::parse::<i64>) {
            Some(Ok(card)) => Ok((None, Some(card))),
            Some(Err(_)) => Err(format!("`{w}` is not a card number")),
            None => Ok((Some(w.to_ascii_lowercase()), None)),
        },
    }
}

/// `!kanban …` in a chat: the whole board, usable while a turn runs. The
/// person typing is an allowed user; changes are recorded as theirs
/// (`user`) and cards added here belong to this chat.
pub(crate) fn chat_command(
    store: &Store,
    platform: &str,
    room: &str,
    sender: &str,
    args: Option<&str>,
    prefix: &str,
) -> String {
    let help = || CHAT_HELP.replace('!', prefix);
    let args = args.map(str::trim).unwrap_or("");
    let mut words = args.split_whitespace();
    let Some(first) = words.next() else {
        return overview(store, None);
    };
    let action = first.to_ascii_lowercase();
    if chat_action_arity(&action).is_none() {
        // A board or a card.
        return overview(store, Some(first));
    }
    let rest: Vec<&str> = words.collect();
    let tail = |from: usize| rest.get(from..).map(|w| w.join(" ")).unwrap_or_default();
    let card = |i: usize| -> Result<i64, String> {
        let word = rest.get(i).ok_or_else(help)?;
        card_number(word).map_err(|e| e.to_string())
    };
    let user = "user";
    let here = format!("{platform}:{room}");
    let result: Result<String, String> = (|| match action.as_str() {
        "help" => Ok(help()),
        "list" => Ok(overview(store, rest.first().copied())),
        "boards" => {
            store
                .kanban_board_or_default(None)
                .map_err(|e| e.to_string())?;
            let boards = store.kanban_boards().map_err(|e| e.to_string())?;
            Ok(boards
                .iter()
                .map(|b| format!("{} — {} ({})", b.slug, b.name, b.columns.join(", ")))
                .collect::<Vec<_>>()
                .join("\n"))
        }
        "show" => card_text(store, card(0)?),
        "add" => {
            let mut board = String::new();
            let mut assignee = None;
            let mut title_words = Vec::new();
            for word in &rest {
                if title_words.is_empty() {
                    if let Some(slug) = word.strip_prefix("board:") {
                        board = slug.to_string();
                        continue;
                    }
                    if let Some(who) = word.strip_prefix('@') {
                        assignee = parse_assignee(who)?;
                        continue;
                    }
                }
                title_words.push(*word);
            }
            if title_words.is_empty() {
                return Err(format!(
                    "Usage: {prefix}kanban add [board:<slug>] [@agent] <title>"
                ));
            }
            let card = store
                .create_kanban_card(&NewCard {
                    board,
                    title: title_words.join(" "),
                    assignee,
                    origin: Some(here.clone()),
                    created_by: user.into(),
                    ..Default::default()
                })
                .map_err(|e| e.to_string())?;
            Ok(format!(
                "Added {} to {} / {}.",
                card_line(store, &card),
                card.board,
                card.status
            ))
        }
        "move" => {
            let id = card(0)?;
            let column = rest.get(1).ok_or_else(help)?;
            let card = store
                .move_kanban_card(id, column, user)
                .map_err(|e| e.to_string())?;
            Ok(format!("#{} is now in {}.", card.id, card.status))
        }
        "assign" => {
            let id = card(0)?;
            let who = parse_assignee(rest.get(1).ok_or_else(help)?)?;
            let card = store
                .edit_kanban_card(id, None, None, Some(who), None, user)
                .map_err(|e| e.to_string())?;
            Ok(card_line(store, &card))
        }
        "comment" => {
            let id = card(0)?;
            let text = tail(1);
            store
                .add_kanban_comment(id, user, "comment", &text)
                .map_err(|e| e.to_string())?;
            Ok(format!("Commented on #{id}."))
        }
        "link" => {
            let id = card(0)?;
            let kind = rest.get(1).ok_or_else(help)?;
            let target = tail(2);
            store
                .link_kanban_card(id, kind, &target, user)
                .map_err(|e| e.to_string())?;
            Ok(format!("Linked #{id} ({kind} {target})."))
        }
        "archive" => {
            let card = store
                .archive_kanban_card(card(0)?, true, user)
                .map_err(|e| e.to_string())?;
            Ok(format!("Archived #{}.", card.id))
        }
        "next" => {
            let who = rest.first().copied().unwrap_or("agent");
            let who = parse_assignee(who)?.unwrap_or_else(|| "agent".into());
            match store
                .next_kanban_card(None, &who)
                .map_err(|e| e.to_string())?
            {
                Some(card) => Ok(format!(
                    "Next for {who}: {}",
                    card_text(store, card.id).unwrap_or_else(|e| e)
                )),
                None => Ok(format!(
                    "Nothing is ready for {who} (cards assigned to {who} in a ready column, \
                     waiting for nothing)."
                )),
            }
        }
        "watch" => {
            let wake = rest.iter().any(|w| w.eq_ignore_ascii_case("wake"));
            let scope = rest
                .iter()
                .copied()
                .find(|w| !w.eq_ignore_ascii_case("wake"));
            let (board, card) = watch_scope(scope)?;
            let watch = store
                .add_kanban_watch(platform, room, board.as_deref(), card, wake, Some(sender))
                .map_err(|e| e.to_string())?;
            Ok(format!(
                "This chat now hears when cards on {} finish, block or fail{}. {prefix}kanban \
                 unwatch stops it.",
                watch.scope(),
                if watch.wake {
                    ", and I start working on it here"
                } else {
                    ""
                }
            ))
        }
        "unwatch" => {
            let all = rest.first().is_some_and(|w| w.eq_ignore_ascii_case("all"));
            let (board, card) = if all {
                (None, None)
            } else {
                watch_scope(rest.first().copied())?
            };
            let n = store
                .remove_kanban_watch(platform, room, board.as_deref(), card, all)
                .map_err(|e| e.to_string())?;
            Ok(if n == 0 {
                "This chat was not watching that.".to_string()
            } else {
                format!("Stopped {n} watch(es) in this chat.")
            })
        }
        "watching" => {
            let mine: Vec<String> = store
                .kanban_watches(Some(platform))
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter(|w| w.room == room)
                .map(|w| format!("• {}{}", w.scope(), if w.wake { " (wakes me)" } else { "" }))
                .collect();
            Ok(if mine.is_empty() {
                format!("This chat watches nothing. {prefix}kanban watch [board|#n] starts.")
            } else {
                format!("This chat hears about:\n{}", mine.join("\n"))
            })
        }
        _ => Ok(help()),
    })();
    result.unwrap_or_else(|e| e)
}

/// The chats `kanban_notify` names on `platform` (every board), with
/// `kanban_notify_wake`.
pub(crate) fn configured_watches(
    home: &std::path::Path,
    platform: &str,
) -> Vec<oscar_state::Watch> {
    let lookup = crate::connectors::Lookup::load(home);
    let wake = lookup
        .get("OSCAR_KANBAN_NOTIFY_WAKE")
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "on" | "true" | "1" | "yes"));
    lookup
        .get("OSCAR_KANBAN_NOTIFY")
        .unwrap_or_default()
        .split(',')
        .filter_map(oscar_cron::Target::parse)
        .filter(|t| t.platform == platform)
        .map(|t| oscar_state::Watch {
            id: 0,
            platform: t.platform,
            room: t.room,
            board: None,
            card: None,
            wake,
            created_by: None,
        })
        .collect()
}

/// What a watcher is told about `event` (`kind`: completed, blocked or
/// failed).
pub(crate) fn event_notice(event: &oscar_state::BoardEvent, kind: &str) -> String {
    let what = match kind {
        "completed" => "is finished",
        "blocked" => "is blocked",
        _ => "failed",
    };
    format!(
        "🗂 Card #{} \"{}\" {what} (board {}, now in {}; {}).",
        event.card, event.title, event.board, event.status, event.body
    )
}

pub(crate) fn run(cfg: &Cfg, cmd: KanbanCmd) -> Result<()> {
    let store = Store::open(&cfg.db)?;
    let user = "user";
    match cmd {
        KanbanCmd::Boards => {
            store.kanban_board_or_default(None).map_err(err)?;
            for board in store.kanban_boards().map_err(err)? {
                let cards = store
                    .kanban_cards(&CardFilter {
                        board: Some(board.slug.clone()),
                        ..Default::default()
                    })
                    .map_err(err)?;
                let counts: Vec<String> = board
                    .columns
                    .iter()
                    .map(|c| format!("{c} {}", cards.iter().filter(|x| &x.status == c).count()))
                    .collect();
                println!(
                    "{}  {} — {}",
                    board.slug,
                    visible_inline(&board.name),
                    counts.join(", ")
                );
            }
        }
        KanbanCmd::NewBoard {
            slug,
            name,
            description,
            columns,
        } => {
            let columns: Vec<String> = columns
                .unwrap_or_default()
                .split(',')
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .collect();
            let board = store
                .create_kanban_board(&slug, name.as_deref().unwrap_or(""), &description, &columns)
                .map_err(err)?;
            println!(
                "Created board {} ({}).",
                board.slug,
                board.columns.join(", ")
            );
        }
        KanbanCmd::RemoveBoard { slug } => {
            if !store.delete_kanban_board(&slug).map_err(err)? {
                return Err(anyhow!("no board `{}`", visible_inline(&slug)));
            }
            println!("Removed board {slug} and its cards.");
        }
        KanbanCmd::List {
            board,
            status,
            assignee,
            all,
        } => {
            let cards = store
                .kanban_cards(&CardFilter {
                    board,
                    status,
                    assignee,
                    include_archived: all,
                    limit: 0,
                })
                .map_err(err)?;
            if cards.is_empty() {
                println!("No cards.");
            }
            let mut last = String::new();
            for card in cards {
                let heading = format!("{} / {}", card.board, card.status);
                if heading != last {
                    println!("{heading}");
                    last = heading;
                }
                let archived = if card.archived { " (archived)" } else { "" };
                println!("  {}{archived}", visible_inline(&card_line(&store, &card)));
            }
        }
        KanbanCmd::Show { card } => {
            let text = card_text(&store, card_number(&card)?).map_err(|e| anyhow!(e))?;
            println!("{}", visible(&text));
        }
        KanbanCmd::Add {
            title,
            board,
            description,
            assignee,
            priority,
            status,
        } => {
            let card = store
                .create_kanban_card(&NewCard {
                    board: board.unwrap_or_default(),
                    title,
                    description,
                    status,
                    assignee,
                    priority,
                    origin: Some("cli".into()),
                    created_by: user.into(),
                })
                .map_err(err)?;
            println!("Added {}", visible_inline(&card_line(&store, &card)));
        }
        KanbanCmd::Move { card, status } => {
            let card = store
                .move_kanban_card(card_number(&card)?, &status, user)
                .map_err(err)?;
            println!("#{} is now in {}.", card.id, card.status);
        }
        KanbanCmd::Assign { card, who } => {
            let who = parse_assignee(&who).map_err(|e| anyhow!(e))?;
            let card = store
                .edit_kanban_card(card_number(&card)?, None, None, Some(who), None, user)
                .map_err(err)?;
            println!("{}", visible_inline(&card_line(&store, &card)));
        }
        KanbanCmd::Comment { card, text } => {
            let id = card_number(&card)?;
            store
                .add_kanban_comment(id, user, "comment", &text)
                .map_err(err)?;
            println!("Commented on #{id}.");
        }
        KanbanCmd::Link { card, kind, target } => {
            let id = card_number(&card)?;
            store
                .link_kanban_card(id, &kind, &target, user)
                .map_err(err)?;
            println!("Linked #{id} ({kind} {}).", visible_inline(&target));
        }
        KanbanCmd::Archive { card } => {
            let card = store
                .archive_kanban_card(card_number(&card)?, true, user)
                .map_err(err)?;
            println!("Archived #{}.", card.id);
        }
        KanbanCmd::Remove { card } => {
            let id = card_number(&card)?;
            if !store.delete_kanban_card(id).map_err(err)? {
                return Err(anyhow!("no card #{id}"));
            }
            println!("Deleted #{id}.");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_overview_shows_columns_cards_and_single_cards() {
        let store = Store::in_memory().unwrap();
        let card = store
            .create_kanban_card(&NewCard {
                title: "Plan the trip".into(),
                assignee: Some("agent".into()),
                status: Some("doing".into()),
                created_by: "user".into(),
                ..Default::default()
            })
            .unwrap();
        store
            .add_kanban_comment(card.id, "agent", "comment", "Booked the train")
            .unwrap();
        let text = overview(&store, None);
        assert!(text.starts_with("Board Main (1 open cards)"), "{text}");
        assert!(
            text.contains("doing (1)\n  #1 Plan the trip @agent"),
            "{text}"
        );
        let one = overview(&store, Some("#1"));
        assert!(one.contains("[main / doing] @agent"), "{one}");
        assert!(one.contains("agent: Booked the train"), "{one}");
        assert!(overview(&store, Some("nope")).contains("no board"));
    }

    #[test]
    fn the_chat_command_does_the_whole_board() {
        let store = Store::in_memory().unwrap();
        let say = |args: &str| chat_command(&store, "telegram", "5", "anna", Some(args), "!");
        let added = say("add @agent Plan the trip");
        assert!(added.contains("#1 Plan the trip @agent"), "{added}");
        assert_eq!(
            store.kanban_card(1).unwrap().unwrap().origin.as_deref(),
            Some("telegram:5"),
            "the card belongs to the chat it was added in"
        );
        assert!(say("move #1 doing").contains("now in doing"));
        assert!(say("comment #1 Booked the train").contains("Commented"));
        assert!(say("link #1 url https://example.org").contains("Linked"));
        assert!(say("assign #1 user").contains("@user"));
        let shown = say("show #1");
        assert!(
            shown.contains("Booked the train") && shown.contains("url https://example.org"),
            "{shown}"
        );
        assert!(say("add board:main @user Pack the bags").contains("#2 Pack the bags @user"));
        assert!(say("move #2 ready").contains("ready"));
        let next = say("next user");
        assert!(
            next.contains("Next for user") && next.contains("#2"),
            "{next}"
        );
        assert!(say("next helper").contains("Nothing is ready"));
        let watch = say("watch main wake");
        assert!(
            watch.contains("board main") && watch.contains("start working"),
            "{watch}"
        );
        assert!(say("watching").contains("board main (wakes me)"));
        assert!(say("unwatch main").contains("Stopped 1"));
        assert!(say("watch #1").contains("card #1"));
        assert!(say("watch").contains("every board"));
        assert!(say("unwatch all").contains("Stopped 2"));
        assert!(say("watching").contains("watches nothing"));
        assert!(say("archive #2").contains("Archived #2"));
        assert!(say("boards").contains("main"));
        assert!(say("help").contains("!kanban add"));
        assert!(say("#1").contains("Plan the trip"));
        assert!(say("move #1 nowhere").contains("no column"));
        assert!(say("watch nope").contains("no board"));
        assert!(chat_command(&store, "telegram", "5", "anna", None, "/").starts_with("Board"));
    }
}
