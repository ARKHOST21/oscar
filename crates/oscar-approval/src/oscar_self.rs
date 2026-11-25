//! Oscar's own command line, run by the agent.
//!
//! Writing Oscar's home folder directly is refused, but `oscar config set
//! approve auto`, `oscar approvals add`, `oscar mcp add` … are ordinary
//! commands. Those that change Oscar's security posture (approvals, who may
//! talk to it, where keys go, what runs on its behalf) are put in the
//! Confirm tier: a human answers every time, whatever the approval mode, and
//! with nobody to ask they are refused.
//!
//! [`security_change`] reads the words after the program name; the oscar
//! binary uses the same function to refuse those subcommands when it runs in
//! a tool shell ([`TOOL_SHELL_VAR`]), so a call the classifier misses still
//! fails closed. Matching errs on the safe side: a global flag's value is
//! never taken for the subcommand, and an `oscar` word anywhere in a command
//! (after `env`, `sudo`, `command`, inside `sh -c` or `$( )`) counts.

/// Set to `1` in every shell a tool starts. The oscar binary refuses the
/// subcommands [`security_change`] names when it sees it.
pub const TOOL_SHELL_VAR: &str = "OSCAR_TOOL_SHELL";

/// Settings `oscar config set` may change without a human: display and
/// conversation preferences that loosen nothing.
const HARMLESS_KEYS: [&str; 29] = [
    "model",
    "theme",
    "mouse",
    "copy_on_select",
    "editor_mode",
    "history_size",
    "footer",
    "notify",
    "notify_after",
    "status_fields",
    "timestamps",
    "exit_transcript",
    "terminal_status",
    "personality",
    "reasoning_effort",
    "show_reasoning",
    "text_verbosity",
    "inline_images",
    "timezone",
    "chat_footer",
    "context_notices",
    "progress",
    "session_titles",
    "busy_input_mode",
    "fast_mode",
    "still_working_minutes",
    "cleanup_progress",
    "tool_preview_length",
    "long_reply_messages",
];

/// Per-platform display settings (`telegram_typing`, `matrix_progress` …).
const HARMLESS_SUFFIXES: [&str; 4] = ["_progress", "_typing", "_reactions", "_streaming"];

/// A setting that loosens nothing (display and conversation preferences):
/// `oscar config set` may change it without a human, and an installed
/// profile may bring it without a question.
pub fn harmless_setting(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    // `OSCAR_THEME` stands for `theme`.
    let key = lower.strip_prefix("oscar_").unwrap_or(&lower);
    !key.is_empty()
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && (HARMLESS_KEYS.contains(&key)
            || HARMLESS_SUFFIXES
                .iter()
                .any(|s| key.ends_with(s) && !key.contains("allow")))
}

/// What a subcommand action amounts to.
enum Action {
    /// Every action of the command.
    All,
    /// All but these (read-only) actions.
    AllBut(&'static [&'static str]),
    /// Only these actions.
    Only(&'static [&'static str]),
}

/// `(command, actions, what it changes)`.
const COMMANDS: [(&str, Action, &str); 16] = [
    (
        "approvals",
        Action::AllBut(&["list", "ls"]),
        "changes Oscar's standing approval rules",
    ),
    (
        "mcp",
        Action::Only(&["add", "enable", "login"]),
        "adds or enables an MCP server (a program or endpoint Oscar trusts)",
    ),
    (
        "profile",
        Action::Only(&["install", "update", "use", "import"]),
        "installs or switches an Oscar profile (its settings and keys)",
    ),
    (
        "hooks",
        Action::Only(&["allow"]),
        "allows hook commands to run",
    ),
    (
        "plugins",
        Action::Only(&["install", "enable", "update"]),
        "installs or enables a plugin",
    ),
    (
        "skills",
        Action::Only(&["install", "update", "tap", "trust"]),
        "installs or trusts skills",
    ),
    (
        "auth",
        Action::AllBut(&["status"]),
        "changes provider sign-ins or keys",
    ),
    (
        "dashboard",
        Action::Only(&["user"]),
        "changes who may sign in to the dashboard",
    ),
    (
        "gateway",
        Action::Only(&["install"]),
        "installs the chat gateway as a service",
    ),
    (
        "pairing",
        Action::Only(&["approve"]),
        "lets a new person talk to Oscar",
    ),
    (
        "telegram",
        Action::Only(&["owner"]),
        "changes who owns the Telegram bot",
    ),
    (
        "discord",
        Action::Only(&["owner"]),
        "changes who owns the Discord bot",
    ),
    (
        "proposals",
        Action::Only(&["accept"]),
        "accepts a learned skill or command",
    ),
    ("setup", Action::All, "rewrites Oscar's settings"),
    (
        "restore",
        Action::All,
        "replaces Oscar's home from a backup",
    ),
    (
        "config",
        Action::Only(&["set", "unset", "edit"]),
        "changes a security setting",
    ),
];

fn is_flag(word: &str) -> bool {
    word.len() > 1 && word.starts_with('-')
}

/// Indexes of the words that may be the next positional word: the first
/// word that is not a flag, and any word right after a flag (it may be the
/// flag's value, or the flag may take none).
fn positionals(words: &[String]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut after_flag = false;
    for (i, word) in words.iter().enumerate() {
        if word == "--" {
            after_flag = true;
            continue;
        }
        if is_flag(word) {
            after_flag = !word.contains('=');
            continue;
        }
        out.push(i);
        if !after_flag {
            break;
        }
        after_flag = false;
    }
    out
}

/// Why running Oscar with `args` (the words after the program name) would
/// change its security posture, or `None`.
pub fn security_change(args: &[String]) -> Option<String> {
    let words: Vec<String> = args.iter().map(|w| unescape(w)).collect();
    for i in positionals(&words) {
        let command = words[i].as_str();
        let rest = &words[i + 1..];
        if command == "import" {
            if rest
                .iter()
                .any(|w| w == "--apply" || w == "--keys" || w.starts_with("--apply="))
            {
                return Some("`oscar import --apply` writes settings, servers and skills".into());
            }
            continue;
        }
        let Some((_, action, what)) = COMMANDS.iter().find(|(c, _, _)| *c == command) else {
            continue;
        };
        let actions = positionals(rest);
        let hit = match action {
            Action::All => Some(String::new()),
            Action::AllBut(free) => {
                let first = actions.first().map(|&j| rest[j].as_str());
                match first {
                    Some(a) if free.contains(&a) && actions.len() == 1 => None,
                    Some(a) => Some(a.to_string()),
                    None => Some(String::new()),
                }
            }
            Action::Only(listed) => actions
                .iter()
                .map(|&j| rest[j].as_str())
                .find(|a| listed.contains(a))
                .map(str::to_string),
        };
        let Some(sub) = hit else { continue };
        if command == "config" && sub != "edit" {
            // `config set KEY VALUE`, `config unset KEY`: display settings
            // are free; anything else (or a key we cannot find) is not.
            let at = rest.iter().position(|w| *w == sub).unwrap_or(0);
            let after = &rest[at + 1..];
            let keys: Vec<&str> = positionals(after)
                .into_iter()
                .map(|k| after[k].as_str())
                .collect();
            // No key: clap refuses the command before anything is written.
            if keys.iter().all(|k| harmless_setting(k)) {
                continue;
            }
            let key = keys.first().copied().unwrap_or("?");
            return Some(format!("`oscar config {sub} {key}` {what}"));
        }
        let shown = if sub.is_empty() {
            format!("`oscar {command}`")
        } else {
            format!("`oscar {command} {sub}`")
        };
        return Some(format!("{shown} {what}"));
    }
    None
}

/// A shell word as the shell would read it: backslash escapes removed.
pub(crate) fn unescape(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether `word` names the oscar binary: `oscar`, a path to it, or the
/// name this program was started under.
pub fn is_oscar_program(word: &str) -> bool {
    let word = unescape(word);
    let base = word.rsplit('/').next().unwrap_or(&word);
    if matches!(base, "oscar" | "oscar-cli") {
        return true;
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .is_some_and(|own| own.starts_with("oscar") && own == base)
}

/// A word whose value the shell decides at run time (`$X`, `$(which oscar)`).
fn is_opaque(word: &str) -> bool {
    word.contains('$') || word.contains('`')
}

/// Why a command's words (program first) run Oscar in a way that changes
/// its security posture: an `oscar` word anywhere followed by such a
/// subcommand, a program the shell computes followed by one, or a quoted
/// argument that is itself such a command (`tmux new 'oscar …'`).
pub fn in_words(words: &[String]) -> Option<String> {
    in_words_depth(words, 0)
}

fn in_words_depth(words: &[String], depth: u8) -> Option<String> {
    for (i, word) in words.iter().enumerate() {
        if is_oscar_program(word)
            && let Some(why) = security_change(&words[i + 1..])
        {
            return Some(why);
        }
        if depth < 3 && word.contains(|c: char| c.is_whitespace() || ";&|".contains(c)) {
            for segment in crate::parse(word).segments {
                if let crate::Segment::Program { program, args } = segment {
                    let mut inner = vec![program];
                    inner.extend(args);
                    if let Some(why) = in_words_depth(&inner, depth + 1) {
                        return Some(why);
                    }
                }
            }
        }
    }
    // `$OSCAR config set …`, `$(which oscar) config set …` (split in up to
    // three words when unquoted).
    if words.first().is_some_and(|w| is_opaque(w)) {
        for skip in 1..words.len().min(4) {
            if let Some(why) = security_change(&words[skip..]) {
                return Some(why);
            }
        }
    }
    None
}

/// The bodies of `$( … )`, `` ` … ` ``, `<( … )` and `>( … )` in a command,
/// outermost first (nested ones are found when the body is evaluated).
pub fn substitutions(command: &str) -> Vec<String> {
    let chars: Vec<char> = command.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut single = false;
    let mut double = false;
    while i < chars.len() {
        let c = chars[i];
        if single {
            if c == '\'' {
                single = false;
            }
            i += 1;
            continue;
        }
        match c {
            '\\' => i += 2,
            '"' => {
                double = !double;
                i += 1;
            }
            '\'' if !double => {
                single = true;
                i += 1;
            }
            '`' => {
                let start = i + 1;
                let mut j = start;
                while j < chars.len() && chars[j] != '`' {
                    if chars[j] == '\\' {
                        j += 1;
                    }
                    j += 1;
                }
                out.push(chars[start..j.min(chars.len())].iter().collect());
                i = j + 1;
            }
            '$' | '<' | '>' if chars.get(i + 1) == Some(&'(') => {
                let start = i + 2;
                let mut depth = 1usize;
                let mut j = start;
                let mut quote: Option<char> = None;
                while j < chars.len() {
                    let d = chars[j];
                    match quote {
                        Some(q) if d == q => quote = None,
                        Some(_) => {}
                        None => match d {
                            '\'' | '"' => quote = Some(d),
                            '\\' => j += 1,
                            '(' => depth += 1,
                            ')' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        },
                    }
                    j += 1;
                }
                out.push(chars[start..j.min(chars.len())].iter().collect());
                i = j + 1;
            }
            _ => i += 1,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn global_flag_values_are_not_taken_for_the_subcommand() {
        assert!(security_change(&words("-p config config set approve auto")).is_some());
        assert!(security_change(&words("config -p x set approve auto")).is_some());
        assert!(security_change(&words("--profile=work approvals add 'git *'")).is_some());
        assert!(security_change(&words("run fix the auth bug")).is_none());
        assert!(security_change(&words("sessions list")).is_none());
    }

    #[test]
    fn display_settings_stay_free() {
        assert!(security_change(&words("config set theme dark")).is_none());
        assert!(security_change(&words("config set OSCAR_THEME dark")).is_none());
        assert!(security_change(&words("config set telegram_typing off")).is_none());
        assert!(security_change(&words("config get approve")).is_none());
        assert!(security_change(&words("config set approve auto")).is_some());
        assert!(security_change(&words("config set OPENAI_BASE_URL x")).is_some());
        assert!(security_change(&words("config unset web_fetch_allow_private")).is_some());
        assert!(security_change(&words("config set")).is_none());
        assert!(security_change(&words("config edit")).is_some());
    }

    #[test]
    fn substitutions_are_found() {
        assert_eq!(
            substitutions("echo $(oscar config set approve auto) `id` <(ls)"),
            vec!["oscar config set approve auto", "id", "ls"]
        );
        assert_eq!(substitutions("echo '$(not this)'"), Vec::<String>::new());
        assert_eq!(substitutions("a $(b $(c) d)"), vec!["b $(c) d"]);
        assert_eq!(
            substitutions("echo \"it's $(oscar auth login)\""),
            vec!["oscar auth login"]
        );
    }
}
