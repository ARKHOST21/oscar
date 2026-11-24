//! The user documentation keeps up with the code: every `oscar` command and
//! flag is in docs/cli-reference.md, every config.toml key in
//! docs/configuration.md, every chat command (and its other names) in
//! docs/chat-gateways.md, every slash command of the terminal chats in
//! docs/chat-and-tui.md, and docs/README.md lists every page. A new key,
//! command or flag fails here until it is documented.

use clap::CommandFactory;
use std::path::PathBuf;

fn doc(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Whether `word` appears in `text` with no `inner` character right before
/// or after it.
fn has_word(text: &str, word: &str, inner: impl Fn(char) -> bool) -> bool {
    text.match_indices(word).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + word.len()..].chars().next();
        !before.is_some_and(&inner) && !after.is_some_and(&inner)
    })
}

fn key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

/// A chat command written as code: `` `name …` ``, `` `!name` `` or
/// `` `/name` ``, the name ending at a space, a backtick, `\|`, `[` or `]`.
fn names_command(text: &str, name: &str) -> bool {
    ["`", "`!", "`/"].iter().any(|prefix| {
        let needle = format!("{prefix}{name}");
        text.match_indices(&needle).any(|(at, _)| {
            text[at + needle.len()..]
                .chars()
                .next()
                .is_some_and(|c| matches!(c, ' ' | '`' | '\\' | '[' | ']' | ','))
        })
    })
}

/// The `!name` words in `text`, with `_` written as `-`.
fn bang_names(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (at, _) in text.match_indices('!') {
        let name: String = text[at + 1..]
            .chars()
            .take_while(|c| name_char(*c))
            .collect();
        if name.starts_with(|c: char| c.is_ascii_lowercase()) {
            out.push(name.replace('_', "-"));
        }
    }
    out
}

fn report(what: &str, page: &str, missing: Vec<String>) {
    assert!(
        missing.is_empty(),
        "{what} missing from docs/{page}: {}",
        missing.join(", ")
    );
}

#[test]
fn every_config_key_is_documented() {
    let page = doc("configuration.md");
    let keys = crate::config::KEYS
        .iter()
        .chain(crate::config::CONNECTOR_KEYS.iter().map(|(key, _)| key))
        .chain(crate::config::LIST_KEYS.iter())
        .chain(crate::config::ROOM_KEYS.iter())
        .chain(crate::config::HINT_KEYS.iter())
        .chain(crate::config::BUNDLE_KEYS.iter());
    let missing: Vec<String> = keys
        .filter(|key| !has_word(&page, key, key_char))
        .map(|key| key.to_string())
        .collect();
    report("config keys", "configuration.md", missing);

    let hooks = doc("hooks.md");
    let missing: Vec<String> = crate::config::HOOK_EVENTS
        .iter()
        .filter(|event| !has_word(&hooks, event, key_char))
        .map(|event| event.to_string())
        .collect();
    report("hook events", "hooks.md", missing);
}

#[test]
fn every_chat_command_is_documented() {
    use oscar_gateway::commands;
    let page = doc("chat-gateways.md");
    let mut names: Vec<String> = Vec::new();
    // `!help`'s list (its first line explains the `!` and names nothing),
    // then the lines of every topic it offers.
    let mut lines = commands::HELP.lines();
    lines.next();
    let rest: Vec<&str> = lines.collect();
    names.extend(bang_names(&rest.join("\n")));
    let topics = commands::HELP
        .rsplit_once("!help <topic>:")
        .map(|(_, topics)| topics)
        .expect("!help names its topics");
    for topic in topics.split(',').map(str::trim) {
        let text = commands::help_for(topic).unwrap_or_else(|| panic!("no help topic {topic}"));
        names.extend(bang_names(&text));
    }
    names.extend(
        commands::MENU
            .iter()
            .map(|(name, _)| name.replace('_', "-")),
    );
    for (alias, name) in commands::ALIASES {
        names.push(alias.to_string());
        names.push(name.to_string());
    }
    // The admin commands.
    names.extend(
        crate::chat_admin::MENU
            .iter()
            .map(|(name, _)| name.replace('_', "-")),
    );
    names.extend(bang_names(crate::chat_admin::HELP));
    names.sort();
    names.dedup();
    assert!(names.len() > 50, "found only {names:?}");
    let missing: Vec<String> = names
        .into_iter()
        .filter(|name| !names_command(&page, name))
        .collect();
    report("chat commands", "chat-gateways.md", missing);
}

#[test]
fn every_slash_command_is_documented() {
    let page = doc("chat-and-tui.md");
    let missing: Vec<String> = oscar_tui::COMMANDS
        .iter()
        .map(|command| command.name)
        .filter(|name| {
            let needle = format!("`{name}");
            !page.match_indices(&needle).any(|(at, _)| {
                page[at + needle.len()..]
                    .chars()
                    .next()
                    .is_some_and(|c| matches!(c, ' ' | '`' | '\\' | '[' | ']'))
            })
        })
        .map(str::to_string)
        .collect();
    report("slash commands", "chat-and-tui.md", missing);
}

/// The reference's chunks: a bullet with its continuation lines (nested
/// bullets included), a table row, or a paragraph.
fn chunks(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        if line.starts_with("- ") || line.starts_with('|') || line.trim().is_empty() {
            out.push(std::mem::take(&mut current));
        }
        current.push_str(line);
        current.push('\n');
    }
    out.push(current);
    out
}

/// `oscar a b c` as written, or one chunk naming `oscar a` that has `b` and
/// `c` as words (the reference writes `oscar a b|c <x>|d`).
fn names_subcommand(page: &str, chunks: &[String], path: &[String]) -> bool {
    let full = format!("oscar {}", path.join(" "));
    if has_word(page, &full, name_char) {
        return true;
    }
    let head = format!("oscar {}", path[0]);
    chunks.iter().any(|chunk| {
        has_word(chunk, &head, name_char)
            && path[1..]
                .iter()
                .all(|word| has_word(chunk, word, name_char))
    })
}

fn walk_cli(
    command: &clap::Command,
    path: &mut Vec<String>,
    page: &str,
    chunks: &[String],
    missing: &mut Vec<String>,
) {
    if !path.is_empty() && !names_subcommand(page, chunks, path) {
        missing.push(format!("oscar {}", path.join(" ")));
    }
    for arg in command.get_arguments() {
        if arg.is_hide_set() {
            continue;
        }
        let Some(long) = arg.get_long() else {
            continue;
        };
        if matches!(long, "help" | "version") {
            continue;
        }
        let flag = format!("--{long}");
        if !has_word(page, &flag, name_char) {
            let at = if path.is_empty() {
                "oscar".to_string()
            } else {
                format!("oscar {}", path.join(" "))
            };
            missing.push(format!("{at} {flag}"));
        }
    }
    for sub in command.get_subcommands() {
        if sub.is_hide_set() {
            continue;
        }
        path.push(sub.get_name().to_string());
        walk_cli(sub, path, page, chunks, missing);
        path.pop();
    }
}

#[test]
fn every_cli_command_and_flag_is_documented() {
    let page = doc("cli-reference.md");
    let chunks = chunks(&page);
    let mut missing = Vec::new();
    walk_cli(
        &crate::Cli::command(),
        &mut Vec::new(),
        &page,
        &chunks,
        &mut missing,
    );
    report("commands and flags", "cli-reference.md", missing);
}

#[test]
fn the_docs_index_lists_every_page() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs");
    let index = doc("README.md");
    let mut missing = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().to_string();
        if name.ends_with(".md") && name != "README.md" && !index.contains(&format!("({name})")) {
            missing.push(name);
        }
    }
    missing.sort();
    report("pages", "README.md", missing);
}

#[test]
fn the_matching_rules_hold() {
    assert!(has_word("a `tools_cli` b", "tools_cli", key_char));
    assert!(!has_word("tools_cli_extra", "tools_cli", key_char));
    assert!(names_command("| `new [title]` (or `reset`) |", "new"));
    assert!(names_command("| `mention on\\|off` |", "mention"));
    assert!(names_command("`!handoff cli` hands it back", "handoff"));
    assert!(!names_command("`newer`", "new"));
    assert_eq!(bang_names("!a_b · !c, !<skill>"), vec!["a-b", "c"]);
    let page = "- `oscar config show|get <key>|set <key> <value>`\n- `oscar run`\n";
    let chunks = chunks(page);
    let path = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert!(names_subcommand(page, &chunks, &path(&["config", "get"])));
    assert!(names_subcommand(page, &chunks, &path(&["run"])));
    assert!(!names_subcommand(page, &chunks, &path(&["config", "edit"])));
}
