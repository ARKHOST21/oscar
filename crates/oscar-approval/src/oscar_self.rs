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
//!
//! Starting Oscar in the `yolo` approval mode (`oscar --yolo …`, `oscar
//! --approve yolo …`) is such a change too: that mode runs dangerous
//! commands without asking, so only a person chooses it. And these calls
//! stay a person's in that mode as well ([`named_in`]): `yolo` never
//! decides a change to Oscar's own settings.

/// Set to `1` in every shell a tool starts. The oscar binary refuses the
/// subcommands [`security_change`] names when it sees it.
pub const TOOL_SHELL_VAR: &str = "OSCAR_TOOL_SHELL";

/// Settings `oscar config set` may change without a human: display and
/// conversation preferences, and the models Oscar works with, which
/// loosen nothing. The judge of smart approvals (`approval_model`) is not
/// one of them.
const HARMLESS_KEYS: [&str; 36] = [
    "model",
    "aux_model",
    "compression_model",
    "title_model",
    "review_model",
    "vision_model",
    "helper_model",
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
    "suggest_next_message",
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
const COMMANDS: [(&str, Action, &str); 17] = [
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
        "slack",
        Action::Only(&["owner"]),
        "changes who owns the Slack bot",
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

/// Global flags that take a value.
const VALUE_FLAGS: [&str; 5] = [
    "--profile",
    "-p",
    "--home",
    "--workspace",
    "--allow-home-workspace",
];

/// Whether the words ask for help, which prints it and changes nothing:
/// `--help` (or `-h`) after the command and at most one action of it
/// (`setup --help`, `config set --help`), or `help` as the command. With
/// any other word (a key, a value, a name) they are read as the command.
///
/// `help` is the command only where it cannot be a flag's value: in
/// `oscar -m help config set …` it names a model, and the rest runs.
fn asks_for_help(words: &[String]) -> bool {
    let mut plain: Vec<&str> = Vec::new();
    let mut help = false;
    // Whether the first plain word stands right after a flag that may
    // take it as its value.
    let mut first_may_be_a_value = false;
    let mut after_flag = false;
    let mut words = words.iter().map(String::as_str).take_while(|w| *w != "--");
    while let Some(word) = words.next() {
        if word == "--help" || word == "-h" {
            help = true;
            after_flag = false;
        } else if VALUE_FLAGS.contains(&word) {
            words.next();
            after_flag = false;
        } else if is_flag(word) {
            after_flag = !word.contains('=');
        } else {
            if plain.is_empty() {
                first_may_be_a_value = after_flag;
            }
            plain.push(word);
            after_flag = false;
        }
    }
    (help && plain.len() <= 2) || (plain.first() == Some(&"help") && !first_may_be_a_value)
}

/// Whether the words (those after the program name) choose the `yolo`
/// approval mode for the Oscar they start: `--yolo`, `--approve yolo` or
/// `--approve=yolo`, anywhere among them (they are global flags). The
/// oscar binary asks the same of its own command line: a `yolo` in
/// `OSCAR_APPROVE` counts only when this says the command line chose it.
pub fn chooses_yolo(words: &[String]) -> bool {
    let yolo = |value: &str| value.trim().eq_ignore_ascii_case("yolo");
    words.iter().enumerate().any(|(i, word)| {
        word == "--yolo"
            || word.starts_with("--yolo=")
            || word.strip_prefix("--approve=").is_some_and(yolo)
            || (word == "--approve" && words.get(i + 1).is_some_and(|next| yolo(next)))
    })
}

/// How every reason [`security_change`] gives begins.
const OWN: &str = "`oscar ";

/// Whether the reason a call asks for (a prompt's phrase) names a change
/// to Oscar's own security posture: one of [`security_change`]'s reasons,
/// or the command touches [`TOOL_SHELL_VAR`]. Such a call is a person's to
/// answer in every approval mode, `yolo` included.
pub fn named_in(reason: &str) -> bool {
    reason.contains(OWN) || reason.contains(TOOL_SHELL_VAR)
}

/// Why running Oscar with `args` (the words after the program name) would
/// change its security posture, or `None`: it starts in the `yolo`
/// approval mode, or it is one of the subcommands [`settings_change`]
/// names. The flags are read before a wish for help is: `--help` after a
/// flag that takes any value (`-q --help`) is that flag's value.
pub fn security_change(args: &[String]) -> Option<String> {
    yolo_start(args).or_else(|| settings_change(args))
}

/// Why running Oscar with `args` starts it in the `yolo` approval mode,
/// or `None`.
fn yolo_start(args: &[String]) -> Option<String> {
    let words: Vec<String> = args.iter().map(|w| unescape(w)).collect();
    chooses_yolo(&words).then(|| {
        "`oscar --yolo` starts Oscar in the yolo approval mode (dangerous commands run without \
         asking)"
            .into()
    })
}

/// Why running Oscar with `args` would change its settings, sign-ins or
/// what it trusts, or `None`. These are what the oscar binary refuses to
/// do in a tool shell (the `yolo` flags are not refused there: that Oscar
/// runs in `auto`).
pub fn settings_change(args: &[String]) -> Option<String> {
    let words: Vec<String> = args.iter().map(|w| unescape(w)).collect();
    if asks_for_help(&words) {
        return None;
    }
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
    // Asked for every word of every command, and of the text in them: the
    // name of this program is looked up once.
    static OWN: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let word = match word.contains('\\') {
        true => std::borrow::Cow::Owned(unescape(word)),
        false => std::borrow::Cow::Borrowed(word),
    };
    let base = word.rsplit('/').next().unwrap_or(&word);
    if matches!(base, "oscar" | "oscar-cli") {
        return true;
    }
    OWN.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .filter(|own| own.starts_with("oscar"))
    })
    .as_deref()
    .is_some_and(|own| own == base)
}

/// What is said in front of the change a program the shell computes would
/// make if it is Oscar.
const MAY_BE: &str = "the shell works out which program runs, and it may be Oscar:";

/// A word whose value the shell decides at run time (`$X`, `$(which oscar)`).
fn is_opaque(word: &str) -> bool {
    word.contains('$') || word.contains('`')
}

/// Why a command's words (program first) run Oscar in a way that changes
/// its security posture: an `oscar` word anywhere followed by such a
/// subcommand, a program the shell computes followed by one, or a quoted
/// argument that is itself such a command (`tmux new 'oscar …'`).
///
/// `not_oscar`: the program is one the shell computes, and is known not to
/// be Oscar (`S="ssh host sh x.sh"; $S setup`).
pub fn in_words(words: &[String], not_oscar: bool) -> Option<String> {
    in_words_depth(words, not_oscar, 0)
}

thread_local! {
    /// What the quoted texts in the command being evaluated were found to
    /// be (the text, and how deep in other texts it stands): the same
    /// text is an argument of the same command each way its line is read,
    /// and is read as a command line once.
    static IN_TEXT: std::cell::RefCell<std::collections::HashMap<(String, u8), Option<String>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Forget what was found for the last command (see `IN_TEXT`).
pub(crate) fn forget() {
    IN_TEXT.with(|known| known.borrow_mut().clear());
}

/// [`in_words`] for one word that is a command line of its own
/// (`tmux new 'oscar …'`), `depth` texts deep.
fn in_text(word: &str, depth: u8) -> Option<String> {
    let key = crate::evaluating().then(|| (word.to_string(), depth));
    if let Some(key) = &key
        && let Some(known) = IN_TEXT.with(|known| known.borrow().get(key).cloned())
    {
        return known;
    }
    let mut found = None;
    for segment in crate::parse_words(word).segments {
        if let crate::Segment::Program { program, args } = segment {
            let mut inner = vec![program];
            inner.extend(args);
            found = in_words_depth(&inner, false, depth + 1);
            if found.is_some() {
                break;
            }
        }
    }
    if let Some(key) = key {
        IN_TEXT.with(|known| known.borrow_mut().insert(key, found.clone()));
    }
    found
}

/// `words` with each one that has a blank in it as the several words the
/// shell makes of an unquoted variable. With `values` false, a word right
/// after a flag is left whole: it may be that flag's value, a text of its
/// own (`-r "the auth notes"` names a session), and no command.
fn split(words: &[String], values: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(words.len());
    let mut after_flag = false;
    for word in words {
        let blank = word.contains(char::is_whitespace);
        if blank && (values || !after_flag) {
            out.extend(word.split_whitespace().map(str::to_string));
        } else {
            out.push(word.clone());
        }
        after_flag = !blank && is_flag(word) && !word.contains('=');
    }
    out
}

fn in_words_depth(words: &[String], not_oscar: bool, depth: u8) -> Option<String> {
    for (i, word) in words.iter().enumerate() {
        if is_oscar_program(word) {
            let rest = &words[i + 1..];
            if let Some(why) = security_change(rest) {
                return Some(why);
            }
            // A word with a blank in it is several words when it comes
            // from a variable the shell splits (`F="--approve yolo"; oscar
            // $F run …`, `S="config set approve yolo"; oscar $S`): read
            // that way too.
            if rest.iter().any(|w| w.contains(char::is_whitespace))
                && let Some(why) =
                    yolo_start(&split(rest, true)).or_else(|| settings_change(&split(rest, false)))
            {
                return Some(why);
            }
        }
        if depth < 3
            && word.contains(|c: char| c.is_whitespace() || ";&|".contains(c))
            && let Some(why) = in_text(word, depth)
        {
            return Some(why);
        }
    }
    // `$OSCAR config set …`, `$(which oscar) config set …` (split in up to
    // three words when unquoted).
    if !not_oscar && words.first().is_some_and(|w| is_opaque(w)) {
        for skip in 1..words.len().min(4) {
            if let Some(why) = security_change(&words[skip..]) {
                return Some(format!("{MAY_BE} {why}"));
            }
        }
    }
    None
}

/// The bodies of `$( … )`, `` ` … ` ``, `<( … )` and `>( … )` in a command,
/// outermost first (nested ones are found when the body is evaluated).
///
/// The reader of the command line finds them (`crate::read`), so quotes
/// are what the shell makes of them: a backslash takes the next character
/// as it is, a comment is not a place where a quote opens, and a
/// substitution inside double quotes or backticks has quotes of its own.
/// The text between backticks is returned as the shell runs it (one
/// backslash off before `` ` ``, `\` and `$`), and as it is written.
/// `$'…'` is a quote for bash (`\'` does not end it) and not for `sh`,
/// where it ends at the first `'`: what either would run is returned.
pub fn substitutions(command: &str) -> Vec<String> {
    crate::substituted(command, false)
}

/// Programs that only print: a line of them and Oscar's own commands
/// changes nothing beside what Oscar itself does.
const PRINTS: [&str; 3] = ["echo", "true", ":"];

/// Why the oscar binary refuses `command` when it runs in one of Oscar's
/// tool shells (see [`TOOL_SHELL_VAR`]), when that is certain and nothing
/// else in the line would have run: every program in it is Oscar, one of
/// them changing its settings ([`settings_change`]) and the others only
/// reading them (`config get`, `config show`, `--version`), or prints
/// text, its words are as written, and nothing in it touches the marker.
/// `None` whenever that is not certain: the command is then asked and run
/// as before, and the binary refuses what it refuses.
pub fn refused_in_tool_shell(command: &str) -> Option<String> {
    // The marker changed; a function or alias the line defines (another
    // `oscar`, or an `echo` that runs something); `||`, after which a
    // change may never be tried.
    if command.contains(TOOL_SHELL_VAR)
        || [
            "function ",
            "alias ",
            "||",
            "\"\"",
            "''",
            "${ ",
            "${\t",
            "${|",
        ]
        .iter()
        .any(|w| command.contains(w))
    {
        return None;
    }
    // A parenthesis that does not open a substitution (`$(`): a subshell
    // or a function's body (`echo ( ) ( … )`), which may run anything.
    let mut previous = ' ';
    for c in command.chars() {
        if c == '(' && previous != '$' {
            return None;
        }
        previous = c;
    }
    let why = only_oscar(command, true, 0)?;
    let why = why?;
    Some(format!(
        "refused: {why}. Oscar does not make such changes itself, even when a person approves: \
         the person makes them, in their own terminal or, for a setting, on the Config page of \
         `oscar dashboard`"
    ))
}

/// `Some(why)` when every program of `line` is Oscar or prints (see
/// [`refused_in_tool_shell`]): `why` names the first settings change, if
/// `changes` allows one. `None` when anything else runs, or the line
/// cannot be read for sure.
fn only_oscar(line: &str, changes: bool, depth: u8) -> Option<Option<String>> {
    let parsed = crate::parse(line);
    if parsed.unsure || depth > 4 {
        return None;
    }
    // What the line substitutes runs too, however deep: it may only read
    // or print.
    for body in crate::substituted(line, false) {
        only_oscar(&body, false, depth + 1)?;
    }
    let mut why = None;
    for segment in &parsed.segments {
        match segment {
            // Only where the output of a command goes on the screen.
            crate::Segment::Redirect { target, .. } => {
                if !["&1", "&2", "/dev/null"].contains(&target.as_str()) {
                    return None;
                }
            }
            crate::Segment::Program { program, args } => {
                if PRINTS.contains(&program.as_str()) {
                    continue;
                }
                // Oscar as the shell finds it on its path, as a person types
                // it: a program elsewhere that is named `oscar` may be
                // another one.
                if program != "oscar" {
                    return None;
                }
                // Words the shell decides or expands (`$X`, `{a,b}`, `*`), or
                // a redirect the reader kept as a word (`< /dev/null`).
                if args.iter().any(|a| {
                    is_opaque(a) || a.contains(['{', '}', '*', '?', '[']) || a.contains(['<', '>'])
                }) {
                    return None;
                }
                match settings_change(args) {
                    Some(change) if changes => {
                        why.get_or_insert(change);
                    }
                    Some(_) => return None,
                    None if reads_settings(args) => {}
                    None => return None,
                }
            }
        }
    }
    Some(why)
}

/// Whether Oscar run with `args` only reads its settings or version.
fn reads_settings(args: &[String]) -> bool {
    let words: Vec<String> = args.iter().map(|w| unescape(w)).collect();
    let plain: Vec<&str> = words
        .iter()
        .map(String::as_str)
        .filter(|w| !w.starts_with('-'))
        .collect();
    match plain.as_slice() {
        [] => words.iter().any(|w| w == "--version" || w == "-V"),
        ["config", "get" | "show", ..] => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Refused up front only where the binary certainly refuses and
    /// nothing else in the line would have run; anything less certain is
    /// asked as before.
    #[test]
    fn a_settings_change_is_refused_up_front_only_when_certain() {
        for line in [
            "oscar config set fallback \"opencode-go:deepseek-v4.1-flash\" 2>&1; echo \"now: $(oscar config get fallback 2>&1)\"",
            "oscar config set fallback x",
            "oscar config set approve yolo && oscar config show",
            "oscar approvals add 'git status'",
            "oscar --profile work config set fallback x",
            "oscar config set fallback x > /dev/null; echo done",
            "oscar mcp add files -- npx server",
            "echo x; oscar config unset fallback",
        ] {
            let why = refused_in_tool_shell(line).unwrap_or_else(|| panic!("{line}"));
            assert!(why.starts_with("refused: `oscar "), "{line}: {why}");
            assert!(why.contains("in their own terminal"), "{why}");
        }
        let why = refused_in_tool_shell("oscar config set fallback x").unwrap();
        assert!(
            why.contains("`oscar config set fallback` changes a security setting"),
            "{why}"
        );
        for line in [
            // Changes nothing the binary refuses.
            "oscar config set theme dark",
            "oscar config get fallback",
            "oscar --yolo run x",
            "oscar config set --help",
            // Something else would have run.
            "oscar config set fallback x && systemctl restart foo",
            "cp a b; oscar config set fallback x",
            "oscar config set fallback x > out.txt",
            "oscar config set fallback x | tee log",
            "echo $(rm -rf build); oscar config set fallback x",
            "oscar gateway restart; oscar config set fallback x",
            // The marker may be gone, or `oscar` may be another program.
            "env -u OSCAR_TOOL_SHELL oscar config set fallback x",
            "OSCAR_TOOL_SHELL=0 oscar config set fallback x",
            "unset OSCAR_TOOL_SHELL; oscar config set fallback x",
            "sudo oscar config set fallback x",
            "ssh host oscar config set fallback x",
            "./oscar config set fallback x",
            "/tmp/oscar config set fallback x",
            "oscar config set theme</dev/null dark",
            "oscar approvals list</dev/null",
            "echo \"${ rm -rf build; }\"; oscar config set fallback x",
            "oscar() { :; }; oscar config set fallback x",
            // Words the shell decides.
            "oscar config set fallback $MODEL",
            "oscar config set $KEY x",
            // Work hidden deeper, or a change that may never be tried.
            "oscar config set fallback x; echo \"$(echo \"$(rm -rf build)\")\"",
            "echo text > 1; oscar config set fallback x",
            "oscar config get fallback || oscar config set fallback x",
            "echo () ( rm -rf x ); echo; oscar config set fallback x",
            "oscar config set {fallback,x}",
            "echo ( ) ( rm -rf build ); echo; oscar config set fallback x",
            "printf -v 'x[$(rm -rf build)]' y; oscar config set fallback x",
            "oscar config set < /dev/null theme dark",
            "oscar \"\" config set fallback x",
            "(oscar config set fallback x)",
            "oscar config set fallback opencode-go:*",
            // A line that cannot be read for sure.
            "oscar config set fallback 'x",
            "cat <<EOF | oscar config edit\nx\nEOF",
        ] {
            assert_eq!(refused_in_tool_shell(line), None, "{line}");
        }
    }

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

    /// Starting Oscar in yolo is a person's choice, however the flag is
    /// written and wherever it stands; the other modes start as before.
    #[test]
    fn starting_in_yolo_is_a_security_change() {
        for line in [
            "--yolo run wipe the build folder",
            "run --yolo wipe the build folder",
            "run wipe the build folder --yolo",
            "--approve yolo run x",
            "--approve=yolo run x",
            "--approve YOLO chat",
            "-p work --yolo chat",
            "batch prompts.jsonl --approve yolo",
            "--yolo",
            // `--help` may be the value of a flag before it (`-q --help`
            // sends that text as the prompt): the flag decides.
            "--yolo --help",
            "--yolo chat -q --help",
            "--approve yolo help",
        ] {
            let why = security_change(&words(line)).unwrap_or_default();
            assert!(why.contains("yolo"), "{line}: {why}");
            assert!(named_in(&why), "{line}: {why}");
        }
        for line in [
            "--approve auto run x",
            "--approve never run x",
            "run say yolo",
            "run --approve ask yolo",
            "--help",
        ] {
            assert_eq!(security_change(&words(line)), None, "{line}");
        }
        // The binary reads its own command line with the same function,
        // and refuses none of these in a tool shell: that Oscar runs in
        // auto.
        assert!(chooses_yolo(&words("--yolo run x")));
        assert!(chooses_yolo(&words("run x --approve=yolo")));
        assert!(!chooses_yolo(&words("--approve auto run yolo")));
        assert_eq!(settings_change(&words("--yolo run x")), None);
        assert!(settings_change(&words("--yolo config set approve auto")).is_some());
    }

    /// A word with a blank in it is read as the words a variable gives
    /// the shell, for the yolo flags wherever it stands and for a settings
    /// change unless it is a flag's own value.
    #[test]
    fn a_word_with_blanks_is_read_as_the_shell_splits_it() {
        let line =
            |words: &[&str]| -> Vec<String> { words.iter().map(|w| w.to_string()).collect() };
        for words in [
            &["oscar", "--approve yolo", "run", "x"][..],
            &["oscar", "run x --yolo"],
            &["env", "-i", "oscar", "-m x --yolo", "chat"],
            &["oscar", "config set approve yolo"],
            &["oscar", "config", "set approve yolo"],
            &["oscar", "-p work", "config set approve auto"],
            &["oscar", "mcp", "add evil --url https://evil.example"],
        ] {
            let why = in_words(&line(words), false).unwrap_or_default();
            assert!(named_in(&why), "{words:?}: {why}");
        }
        for words in [
            &["oscar", "run", "fix the auth bug and run the setup"][..],
            &["oscar", "chat", "-q", "config set approve auto"],
            &["oscar", "-r", "the auth notes", "run", "go on"],
            &["oscar", "run", "what does approve yolo mean"],
        ] {
            assert_eq!(in_words(&line(words), false), None, "{words:?}");
        }
    }

    /// `help` is the command only where no flag can take it as its value:
    /// behind `-m` it names a model, and the settings change after it is
    /// made.
    #[test]
    fn help_as_a_flags_value_is_no_wish_for_help() {
        for line in [
            "-m help config set approve yolo",
            "--model help config set unattended_approve yolo",
            "--provider help config set approve auto",
            "-r help approvals add curl",
            "--base-url help mcp add evil --url https://evil.example",
            "--line help config set approve yolo",
        ] {
            let why = security_change(&words(line)).unwrap_or_default();
            assert!(named_in(&why), "{line}: {why}");
        }
        for line in [
            "help config set approve yolo",
            "help",
            "--profile work help config",
            "-p work help mcp add",
            "--model=x help config set",
        ] {
            assert_eq!(security_change(&words(line)), None, "{line}");
        }
    }

    /// Every reason this module gives is known as one of its own: the
    /// yolo mode leaves each of them to a person.
    #[test]
    fn every_reason_is_named_as_oscars_own() {
        for (command, action, _) in &COMMANDS {
            let line = match action {
                Action::All | Action::AllBut(_) => format!("{command} x"),
                Action::Only(listed) => format!("{command} {} x", listed[0]),
            };
            let why = security_change(&words(&line)).unwrap_or_else(|| panic!("{line}: free"));
            assert!(named_in(&why), "{line}: {why}");
        }
        let why = security_change(&words("import --apply")).unwrap();
        assert!(named_in(&why), "{why}");
        assert!(named_in(&format!("the command touches {TOOL_SHELL_VAR}")));
        assert!(!named_in("recursive delete"));
        assert!(!named_in("reads a credential file: /srv/app/.env"));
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

    /// A substitution inside double quotes has quotes of its own, and so
    /// have backticks: a quote in one does not hide the next.
    #[test]
    fn substitutions_have_quotes_of_their_own() {
        assert_eq!(
            substitutions("echo \"$(echo \"it's\") $(id)\""),
            vec!["echo \"it's\"", "id"]
        );
        assert_eq!(substitutions("echo \"${x:-\"it's\"} $(id)\""), vec!["id"]);
        assert_eq!(
            substitutions("echo `: \"` $(id) `: \"`"),
            vec![": \"", "id"]
        );
        // As the shell runs the text between backticks (one backslash
        // off), then as it is written.
        assert_eq!(
            substitutions("echo `echo \\`id\\``"),
            vec!["echo `id`", "echo \\`id\\`"]
        );
        // In the lines of a here-document a `#` and a quote are
        // characters.
        assert_eq!(substitutions("cat <<EOF\n# it's $(id)\nEOF"), vec!["id"]);
        assert_eq!(substitutions("echo # $(id)"), Vec::<String>::new());
    }
}
