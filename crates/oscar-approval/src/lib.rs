//! Command policy.
//!
//! Approval decides *whether* a command runs. It is not a sandbox; confinement
//! is a separate mechanism (`oscar-tools::jail`). This module only answers:
//! allow silently, ask the human, or refuse.
//!
//! Parsing is deliberately conservative and conservative in one direction: an
//! unparseable or unrecognised command becomes `Ask`, never `Allow`.

#![forbid(unsafe_code)]

pub mod aliases;
pub mod content;
pub mod oscar_self;
pub mod paths;
mod reads;
pub mod rules;

pub use paths::{PathGuard, StoreHit};
pub use rules::{Rule, Rules};

use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Allow,
    Ask,
    /// Dangerous but recoverable (recursive deletes, `git reset --hard`,
    /// force pushes, recursive permission changes): always needs a human.
    /// `--approve auto` does not approve it, and with nobody to ask it is
    /// refused. Ordered between Ask and Deny so the worst segment wins.
    Confirm,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub tier: Tier,
    pub reason: String,
}

impl Verdict {
    fn new(tier: Tier, reason: impl Into<String>) -> Self {
        Self {
            tier,
            reason: reason.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Program { program: String, args: Vec<String> },
    Redirect { operator: String, target: String },
}

#[derive(Debug, Clone, Default)]
pub struct ParsedCommand {
    pub segments: Vec<Segment>,
    pub has_pipe: bool,
}

pub struct Policy {
    allow: BTreeSet<&'static str>,
    ask: BTreeSet<&'static str>,
    deny: BTreeSet<&'static str>,
    /// Credential locations a command may not write.
    guard: PathGuard,
}

impl Default for Policy {
    fn default() -> Self {
        let allow: BTreeSet<&'static str> = [
            "ls",
            "cat",
            "head",
            "tail",
            "wc",
            "pwd",
            "echo",
            "printf",
            "true",
            "test",
            "date",
            "whoami",
            "basename",
            "dirname",
            "realpath",
            "stat",
            "file",
            "du",
            "df",
            "grep",
            "diff",
            "cmp",
            "md5sum",
            "sha256sum",
            "cut",
            "tr",
            "jq",
        ]
        .into_iter()
        .collect();

        let ask: BTreeSet<&'static str> = [
            "uniq",
            "hexdump",
            "xxd",
            "fd",
            "rg",
            "tree",
            "sort",
            "find",
            "awk",
            "sed",
            "rm",
            "rmdir",
            "mv",
            "cp",
            "mkdir",
            "touch",
            "ln",
            "chmod",
            "chown",
            "chgrp",
            "truncate",
            "tee",
            "dd",
            "install",
            "patch",
            "tar",
            "zip",
            "unzip",
            "gzip",
            "gunzip",
            "git",
            "cargo",
            "rustc",
            "make",
            "cmake",
            "npm",
            "pnpm",
            "yarn",
            "bun",
            "pip",
            "uv",
            "poetry",
            "go",
            "rustup",
            "curl",
            "wget",
            "ssh",
            "scp",
            "rsync",
            "kill",
            "pkill",
            "systemctl",
            "service",
            "docker",
            "podman",
            "kubectl",
            "mount",
            "umount",
            "crontab",
            "useradd",
            "usermod",
            "passwd",
            "sudo",
            "su",
            "doas",
        ]
        .into_iter()
        .collect();

        let deny: BTreeSet<&'static str> = [
            "mkfs",
            "mkfs.ext4",
            "mkfs.xfs",
            "fdisk",
            "parted",
            "wipefs",
            "shred",
            "shutdown",
            "reboot",
            "halt",
            "poweroff",
            "init",
            "telinit",
        ]
        .into_iter()
        .collect();

        Self {
            allow,
            ask,
            deny,
            guard: PathGuard::process_default(),
        }
    }
}

/// Programs that change the files named in their arguments.
const WRITERS: [&str; 16] = [
    "tee",
    "mv",
    "rm",
    "rmdir",
    "unlink",
    "shred",
    "truncate",
    "touch",
    "chmod",
    "chown",
    "chgrp",
    "mkdir",
    "sed",
    "perl",
    "ssh-keygen",
    "chattr",
];

/// Programs whose last argument (or `-t` folder, or `of=`) is where they
/// write.
const COPIERS: [&str; 6] = ["cp", "install", "ln", "rsync", "scp", "dd"];

impl Policy {
    /// The same policy, guarding these credential locations.
    pub fn with_guard(mut self, guard: PathGuard) -> Self {
        self.guard = guard;
        self
    }

    /// The credential location `program args` writes, if any.
    fn credential_write(&self, base: &str, args: &[String]) -> Option<String> {
        let named = |word: &str| self.guard.word_credential(word);
        let short = |c: char| {
            args.iter()
                .any(|a| a.starts_with('-') && !a.starts_with("--") && a[1..].contains(c))
        };
        // Only some modes of these write: in-place edits, generating a key.
        let writes = match base {
            "sed" | "perl" => short('i') || args.iter().any(|a| a.starts_with("--in-place")),
            "ssh-keygen" => !(short('l') || short('y') || short('F') || short('L')),
            _ => true,
        };
        if WRITERS.contains(&base) && writes {
            for arg in args {
                let value = arg
                    .split_once('=')
                    .filter(|(k, _)| k.starts_with("--"))
                    .map_or(arg.as_str(), |(_, v)| v);
                if value.starts_with('-') {
                    continue;
                }
                if let Some(kind) = named(value) {
                    return Some(format!("{base} writes {value}, {kind}"));
                }
            }
        }
        if COPIERS.contains(&base) {
            for (i, arg) in args.iter().enumerate() {
                let target = if let Some(of) = arg.strip_prefix("of=") {
                    Some(of)
                } else if let Some(t) = arg.strip_prefix("--target-directory=") {
                    Some(t)
                } else if arg == "-t" || arg == "--target-directory" {
                    args.get(i + 1).map(String::as_str)
                } else {
                    None
                };
                if let Some(target) = target
                    && let Some(kind) = named(target)
                {
                    return Some(format!("{base} writes {target}, {kind}"));
                }
            }
            if base != "dd"
                && let Some(last) = args.iter().rev().find(|a| !a.starts_with('-'))
                && let Some(kind) = named(last)
            {
                return Some(format!("{base} writes {last}, {kind}"));
            }
        }
        None
    }

    pub fn evaluate(&self, command: &str) -> Verdict {
        self.evaluate_from(command, None)
    }

    /// [`evaluate`](Self::evaluate) for a command that starts in `workdir`
    /// (relative to the workspace, or absolute) instead of the workspace.
    ///
    /// A command that reads a secret store (another agent's key file, an
    /// SSH private key, a `.env` file outside the workspace; see `reads`)
    /// is dangerous: a human answers every time. Oscar's own keys are out
    /// of reach for tools, like the rest of its home: refused.
    pub fn evaluate_from(&self, command: &str, workdir: Option<&str>) -> Verdict {
        let verdict = self.evaluate_command(command);
        if verdict.tier == Tier::Deny {
            return verdict;
        }
        let Some(read) = reads::store_read(&self.guard, command, workdir) else {
            return verdict;
        };
        if read.oscars_own {
            return Verdict::new(
                Tier::Deny,
                format!(
                    "{}: Oscar's own data is out of reach for tools, in every approval mode",
                    read.reason
                ),
            );
        }
        let read = read.reason;
        // The same read seen again inside a substitution or `sh -c` is not
        // repeated; other dangers are.
        let mut reasons = vec![read.clone()];
        if verdict.tier == Tier::Confirm {
            reasons.extend(
                verdict
                    .reason
                    .split("; ")
                    .filter(|r| !r.contains(&read))
                    .map(str::to_string),
            );
        }
        Verdict::new(Tier::Confirm, reasons.join("; "))
    }

    fn evaluate_command(&self, command: &str) -> Verdict {
        // What a human reads must be what runs.
        if let Some(what) = content::invisible(command) {
            return Verdict::new(
                Tier::Deny,
                format!(
                    "the command contains an invisible or direction-changing character {what}; \
                     what you would approve is not what would run"
                ),
            );
        }
        let parsed = parse(command);

        if parsed.segments.is_empty() {
            return Verdict::new(Tier::Ask, "could not parse the command");
        }

        let mut worst = Tier::Allow;
        let mut reasons: Vec<String> = Vec::new();

        // The marker that makes the oscar binary refuse security changes
        // in a tool shell: changing or removing it is for a human.
        if command.contains(oscar_self::TOOL_SHELL_VAR) {
            worst = Tier::Confirm;
            reasons.push(format!(
                "the command touches {}, the marker that keeps Oscar's own settings out of \
                 the agent's reach",
                oscar_self::TOOL_SHELL_VAR
            ));
        }

        // What runs inside `$( )`, backticks and `<( )` is judged too: a
        // refusal or a dangerous command there counts for the whole line.
        for body in oscar_self::substitutions(command) {
            if body.trim().is_empty() || body.len() >= command.len() {
                continue;
            }
            let inner = self.evaluate(&body);
            if inner.tier >= Tier::Confirm {
                worst = worst.max(inner.tier);
                reasons.push(format!("inside a substitution: {}", inner.reason));
            }
        }
        if worst == Tier::Deny {
            return Verdict::new(Tier::Deny, reasons.join("; "));
        }

        // Command substitution, process substitution and eval are execution
        // sites in their own right. They start at Ask; parsing may still find a
        // Deny inside.
        for (needle, reason) in [
            ("$(", "command substitution"),
            ("`", "backtick substitution"),
            ("<(", "process substitution"),
            (">(", "process substitution"),
            ("eval ", "eval"),
            ("$IFS", "IFS expansion"),
        ] {
            if command.contains(needle) && worst < Tier::Ask {
                worst = Tier::Ask;
                reasons.push(reason.to_string());
            }
        }

        for segment in &parsed.segments {
            let verdict = match segment {
                Segment::Redirect { operator, target } => {
                    if target.trim().is_empty() {
                        Verdict::new(Tier::Ask, format!("redirect {operator} has no target"))
                    } else if target.trim() == "/dev/null" || is_fd_dup(target) {
                        Verdict::new(Tier::Allow, "discarded or duplicated output")
                    } else if let Some(kind) = self.guard.word_credential(target) {
                        Verdict::new(
                            Tier::Deny,
                            format!("redirect {operator} writes {}, {kind}", target.trim()),
                        )
                    } else if let Some(system) = system_path(target) {
                        Verdict::new(
                            Tier::Deny,
                            format!("redirect {operator} writes to protected path {system}"),
                        )
                    } else if target.starts_with(".git/") || target.contains("/.git/") {
                        Verdict::new(
                            Tier::Ask,
                            format!("redirect {operator} writes into .git/ (hooks are executable)"),
                        )
                    } else if is_outside_or_absolute(target) {
                        Verdict::new(
                            Tier::Ask,
                            format!("redirect {operator} writes to an absolute or outside path"),
                        )
                    } else {
                        // Writing a file is a mutation even inside the
                        // workspace; `write_file` asks for the same thing.
                        Verdict::new(Tier::Ask, "redirect writes a file")
                    }
                }
                Segment::Program { program, args } => self.classify_program(program, args),
            };
            if verdict.tier > worst {
                worst = verdict.tier;
            }
            if verdict.tier != Tier::Allow {
                reasons.push(verdict.reason);
            }
            if worst == Tier::Deny {
                break;
            }
        }

        if parsed.has_pipe && worst < Tier::Ask {
            return Verdict::new(Tier::Ask, "pipeline: output feeds another command");
        }

        let reason = if reasons.is_empty() {
            "read-only command".to_string()
        } else {
            reasons.join("; ")
        };
        Verdict::new(worst, reason)
    }

    fn classify_program(&self, program: &str, args: &[String]) -> Verdict {
        let verdict = self.classify_program_inner(program, args);
        if verdict.tier == Tier::Deny {
            return verdict;
        }
        let base = program
            .rsplit('/')
            .next()
            .unwrap_or(program)
            .trim_start_matches('\\');
        if let Some(why) = dangerous(base, args) {
            return Verdict::new(Tier::Confirm, why);
        }
        // Oscar's own command line, changing its security posture.
        let mut words = Vec::with_capacity(args.len() + 1);
        words.push(program.to_string());
        words.extend(args.iter().cloned());
        if let Some(why) = oscar_self::in_words(&words) {
            return Verdict::new(Tier::Confirm, why);
        }
        verdict
    }

    fn classify_program_inner(&self, program: &str, args: &[String]) -> Verdict {
        let base = program.rsplit('/').next().unwrap_or(program);

        if self.deny.contains(base) {
            return Verdict::new(
                Tier::Deny,
                format!("{base} is destructive at the system level"),
            );
        }

        // Hard denies regardless of the program table.
        // A leading backslash only changes shell lookup, not intent.
        let base = base.trim_start_matches('\\');

        // Credentials: never written, never sent away.
        if let Some(why) = self.credential_write(base, args) {
            return Verdict::new(Tier::Deny, why);
        }
        if let Some(why) = content::exfiltration(base, args, &self.guard) {
            return Verdict::new(
                Tier::Deny,
                format!("{why}: refused as exfiltration of a secret"),
            );
        }

        const WRAPPERS: [&str; 8] = [
            "env", "nice", "nohup", "timeout", "xargs", "stdbuf", "setsid", "exec",
        ];
        if WRAPPERS.contains(&base) {
            let mut i = 0usize;
            while i < args.len() {
                let arg = &args[i];
                if arg.starts_with('-')
                    || (arg.contains('=') && !arg.starts_with('/'))
                    || is_duration(arg)
                {
                    i += 1;
                    continue;
                }
                break;
            }
            if i < args.len() {
                let nested = self.classify_program(&args[i], &args[i + 1..]);
                if nested.tier == Tier::Deny {
                    return Verdict::new(
                        Tier::Deny,
                        format!("{base} wraps a denied command: {}", nested.reason),
                    );
                }
                if nested.tier == Tier::Confirm {
                    return Verdict::new(
                        Tier::Confirm,
                        format!("{base} wraps a dangerous command: {}", nested.reason),
                    );
                }
                return Verdict::new(Tier::Ask, format!("{base} wraps another program"));
            }
            return Verdict::new(Tier::Ask, format!("{base} with no command"));
        }

        if matches!(base, "sh" | "bash" | "dash" | "zsh")
            && let Some(pos) = args.iter().position(|a| {
                a == "-c" || (!a.starts_with("--") && a.starts_with('-') && a.contains('c'))
            })
            && let Some(inner) = args.get(pos + 1)
        {
            let verdict = self.evaluate(inner);
            if verdict.tier == Tier::Deny {
                return Verdict::new(
                    Tier::Deny,
                    format!("shell -c runs a denied command: {}", verdict.reason),
                );
            }
            if verdict.tier == Tier::Confirm {
                return Verdict::new(
                    Tier::Confirm,
                    format!("shell -c runs a dangerous command: {}", verdict.reason),
                );
            }
            return Verdict::new(Tier::Ask, "shell -c runs a program string");
        }
        if base == "eval" && !args.is_empty() {
            let verdict = self.evaluate(&args.join(" "));
            if verdict.tier >= Tier::Confirm {
                return Verdict::new(verdict.tier, format!("eval runs: {}", verdict.reason));
            }
            return Verdict::new(Tier::Ask, "eval runs a program string");
        }

        if base == "sed" && sed_script_executes(args) {
            return Verdict::new(
                Tier::Ask,
                "sed script has an e/w command (executes or writes)",
            );
        }
        if base == "awk"
            && args
                .iter()
                .any(|a| a == "-f" || a.starts_with("-f") && !a.starts_with("--"))
        {
            return Verdict::new(Tier::Ask, "awk runs a script file");
        }
        if base == "sort"
            && args.iter().any(|a| {
                a == "-o"
                    || a.starts_with("-o")
                    || a == "--output"
                    || a.starts_with("--output=")
                    || a.starts_with("--compress-program")
            })
        {
            return Verdict::new(Tier::Ask, "sort can write or execute a program");
        }
        if base == "find"
            && args.iter().any(|a| {
                a.starts_with("-fprint") || a.starts_with("-fls") || a.starts_with("-fprintf")
            })
        {
            return Verdict::new(Tier::Ask, "find writes files");
        }
        const GIT_WRITERS: [&str; 8] = ["find", "awk", "sort", "sed", "tee", "cp", "mv", "ln"];
        if GIT_WRITERS.contains(&base) && args.iter().any(|a| a.contains(".git/")) {
            return Verdict::new(Tier::Ask, format!("{base} writes into .git/"));
        }

        if base == "rg" && args.iter().any(|a| a.starts_with("--pre")) {
            return Verdict::new(Tier::Ask, "rg --pre executes a command per file");
        }
        if base == "fd"
            && args
                .iter()
                .any(|a| a == "-x" || a == "-X" || a.starts_with("--exec"))
        {
            return Verdict::new(Tier::Ask, "fd executes a command per result");
        }
        if base == "awk"
            && args
                .iter()
                .any(|a| a.contains("system(") || a.contains("|"))
        {
            return Verdict::new(Tier::Ask, "awk can execute a command");
        }

        if base == "rm"
            && let Some(v) = catastrophic_rm(args)
        {
            return Verdict::new(Tier::Deny, v);
        }
        if base == "dd" && args.iter().any(|a| a.starts_with("of=/dev/")) {
            return Verdict::new(Tier::Deny, "dd writes directly to a block device");
        }
        if base == "chmod" && args.iter().any(|a| a == "777") && args.iter().any(|a| a == "/") {
            return Verdict::new(Tier::Deny, "chmod 777 /");
        }
        if base == "sudo" || base == "su" || base == "doas" {
            // Classify the wrapped program too: `sudo rm -rf /` is a deny,
            // not merely an ask. Flags with values are skipped.
            let takes_value = [
                "-u", "-g", "-C", "-h", "-p", "-r", "-t", "-U", "--user", "--group",
            ];
            let mut i = 0usize;
            while i < args.len() {
                if args[i].starts_with('-') {
                    if takes_value.contains(&args[i].as_str()) {
                        i += 1;
                    }
                    i += 1;
                    continue;
                }
                break;
            }
            if i < args.len() {
                let nested = self.classify_program(&args[i], &args[i + 1..]);
                if nested.tier == Tier::Deny {
                    return Verdict::new(
                        Tier::Deny,
                        format!(
                            "privilege escalation wrapping a denied command: {}",
                            nested.reason
                        ),
                    );
                }
                if nested.tier == Tier::Confirm {
                    return Verdict::new(
                        Tier::Confirm,
                        format!(
                            "privilege escalation wrapping a dangerous command: {}",
                            nested.reason
                        ),
                    );
                }
            }
            return Verdict::new(Tier::Ask, "privilege escalation");
        }
        if (base == "curl" || base == "wget")
            && args.iter().any(|a| a == "|" || a == "sh" || a == "bash")
        {
            return Verdict::new(Tier::Ask, "download piped into a shell");
        }
        if base == "sed"
            && args.iter().any(|a| {
                a.starts_with("-i")
                    || a.starts_with("--in-place")
                    || (!a.starts_with("--") && a.starts_with('-') && a.contains('i'))
            })
        {
            return Verdict::new(Tier::Ask, "sed edits files in place");
        }
        if base == "find"
            && args
                .iter()
                .any(|a| a == "-delete" || a.starts_with("-exec"))
        {
            return Verdict::new(Tier::Ask, "find can delete or execute");
        }
        if base == "git" && args.iter().any(|a| a == "push") {
            if args.iter().any(|a| a == "--force" || a == "-f") {
                return Verdict::new(Tier::Ask, "force push");
            }
            return Verdict::new(Tier::Ask, "git push");
        }
        if base == "cargo" {
            return Verdict::new(Tier::Ask, "build tool writes to disk");
        }
        if self.allow.contains(base) {
            return Verdict::new(Tier::Allow, format!("{base} is read-only"));
        }
        if self.ask.contains(base) {
            return Verdict::new(Tier::Ask, format!("{base} can modify state"));
        }
        Verdict::new(Tier::Ask, format!("unrecognised program '{base}'"))
    }
}

fn catastrophic_rm(args: &[String]) -> Option<String> {
    let flags: String = args
        .iter()
        .filter(|a| a.starts_with('-'))
        .cloned()
        .collect();
    let targets: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let recursive =
        flags.contains('r') || flags.contains('R') || args.iter().any(|a| a == "--recursive");
    for t in &targets {
        let t = t.trim_end_matches('/');
        if t == "/" || t.is_empty() {
            return Some("recursive delete of the filesystem root".into());
        }
        if t == "~"
            || t == "$HOME"
            || t == "${HOME}"
            || t.starts_with('~')
            || t.starts_with("$HOME/")
            || t.starts_with("${HOME}")
        {
            return Some("recursive delete of a home directory".into());
        }
        if t == "/usr" || t == "/etc" || t == "/var" || t == "/boot" || t == "/bin" {
            return Some(format!("recursive delete of system path {t}"));
        }
    }
    if recursive && targets.is_empty() {
        return Some("recursive delete with no explicit target".into());
    }
    None
}

fn is_outside_or_absolute(target: &str) -> bool {
    let t = target.trim();
    t.starts_with('/') || t.starts_with('~') || t == "/dev/null"
}

fn system_path(target: &str) -> Option<String> {
    let t = target.trim();
    const PROTECTED: [&str; 9] = [
        "/etc", "/usr", "/bin", "/sbin", "/boot", "/lib", "/var", "/dev", "/proc",
    ];
    for p in PROTECTED {
        if t == p || t.starts_with(&format!("{p}/")) {
            return Some(p.to_string());
        }
    }
    None
}

/// Minimal shell tokenizer: splits on `;`, `&&`, `||`, `|`, and extracts
/// `>`/`>>` redirects. Handles single and double quotes so a quoted `;` does
/// not split. It is not a full POSIX parser and does not pretend to be.
pub fn parse(command: &str) -> ParsedCommand {
    let mut out = ParsedCommand::default();
    let mut args: Vec<String> = Vec::new();
    let mut buf = String::new();
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    let mut current_redirect: Option<String> = None;

    let flush_token = |buf: &mut String, args: &mut Vec<String>| {
        if !buf.is_empty() {
            args.push(std::mem::take(buf));
        }
    };

    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                buf.push(c);
            }
            continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            ' ' | '\t' => flush_token(&mut buf, &mut args),
            ';' | '|' | '&' | '\n' => {
                flush_token(&mut buf, &mut args);
                if let Some(op) = current_redirect.take() {
                    out.segments.push(Segment::Redirect {
                        operator: op,
                        target: args.pop().unwrap_or_default(),
                    });
                }
                if !args.is_empty() {
                    let program = args.remove(0);
                    out.segments.push(Segment::Program {
                        program,
                        args: std::mem::take(&mut args),
                    });
                }
                if c == '|' {
                    out.has_pipe = true;
                }
            }
            '>' => {
                flush_token(&mut buf, &mut args);
                let op = if chars.peek() == Some(&'>') {
                    chars.next();
                    ">>".to_string()
                } else {
                    ">".to_string()
                };
                current_redirect = Some(op.clone());
                // Consume the target immediately.
                while chars.peek() == Some(&' ') {
                    chars.next();
                }
                let mut target = String::new();
                let mut tq: Option<char> = None;
                for tc in chars.by_ref() {
                    if let Some(q) = tq {
                        if tc == q {
                            tq = None;
                        } else {
                            target.push(tc);
                        }
                        continue;
                    }
                    match tc {
                        '\'' | '"' => tq = Some(tc),
                        '&' if target.is_empty() => target.push('&'),
                        ' ' | '\t' | '\n' | ';' | '|' | '&' => break,
                        _ => target.push(tc),
                    }
                }
                out.segments.push(Segment::Redirect {
                    operator: op,
                    target,
                });
            }
            _ => buf.push(c),
        }
    }
    flush_token(&mut buf, &mut args);
    if !args.is_empty() {
        let program = args.remove(0);
        out.segments.push(Segment::Program { program, args });
    }
    out
}

/// `>&2`, `2>&1`, `>&-` duplicate a descriptor. `>& file` writes a file and
/// must not share this exception.
/// Commands that destroy work in ways a human should see first, even when
/// ask-tier commands are auto-approved. `None` for everything else.
fn dangerous(base: &str, args: &[String]) -> Option<&'static str> {
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let short = |c: char| {
        args.iter()
            .any(|a| a.starts_with('-') && !a.starts_with("--") && a[1..].contains(c))
    };
    match base {
        "rm" if short('r') || short('R') || has("--recursive") => Some("recursive delete"),
        "find"
            if has("-delete")
                || args.windows(2).any(|w| {
                    (w[0] == "-exec" || w[0] == "-execdir") && w[1].rsplit('/').next() == Some("rm")
                }) =>
        {
            Some("find deletes files")
        }
        "fd" | "fdfind"
            if args.windows(2).any(|w| {
                matches!(w[0].as_str(), "-x" | "-X" | "--exec" | "--exec-batch")
                    && w[1].rsplit('/').next() == Some("rm")
            }) =>
        {
            Some("fd runs rm on every result")
        }
        "xargs" if args.iter().any(|a| a.rsplit('/').next() == Some("rm")) => {
            Some("xargs runs rm on every input")
        }
        "chmod" | "chown" | "chgrp" if short('R') || has("--recursive") => {
            Some("recursive permission or ownership change")
        }
        "shred" | "wipefs" => Some("destroys file contents"),
        "truncate"
            if args.iter().any(|a| {
                a.starts_with("-s")
                    || a.starts_with("--size")
                    || a.starts_with("-r")
                    || a.starts_with("--reference")
            }) =>
        {
            Some("truncate discards file contents")
        }
        "dd" if args.iter().any(|a| a.starts_with("of=")) => Some("dd overwrites data in place"),
        "git" => {
            let sub = args
                .iter()
                .find(|a| !a.starts_with('-'))
                .map(String::as_str);
            match sub {
                Some("reset") if has("--hard") => {
                    Some("git reset --hard discards uncommitted work")
                }
                Some("clean") if short('f') || has("--force") => {
                    Some("git clean deletes untracked files")
                }
                Some("push")
                    if short('f')
                        || has("--force")
                        || args.iter().any(|a| a.starts_with("--force-with-lease"))
                        || args.iter().skip(1).any(|a| a.starts_with('+')) =>
                {
                    Some("force push rewrites remote history")
                }
                Some("branch") if has("-D") => Some("git branch -D deletes an unmerged branch"),
                Some("stash") if has("drop") || has("clear") => {
                    Some("git stash drop/clear discards work")
                }
                Some("checkout") | Some("restore") if has(".") => {
                    Some("discards local changes to every file")
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn is_fd_dup(target: &str) -> bool {
    let t = target.trim();
    let Some(rest) = t.strip_prefix('&') else {
        return false;
    };
    !rest.is_empty() && (rest == "-" || rest.chars().all(|c| c.is_ascii_digit()))
}

fn is_duration(arg: &str) -> bool {
    let trimmed = arg.trim_end_matches(['s', 'm', 'h', 'd']);
    !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit())
}

fn sed_script_executes(args: &[String]) -> bool {
    for arg in args {
        if arg.starts_with('-') {
            continue;
        }
        for part in arg.split(';') {
            let trimmed = part.trim_start_matches(|c: char| {
                c.is_ascii_digit() || c == ',' || c == '$' || c == ' ' || c == '!'
            });
            if trimmed.starts_with('e') || trimmed.starts_with('w') {
                return true;
            }
        }
        if arg.starts_with('s')
            && let Some(flags) = arg.rsplit('/').next()
            && (flags.contains('e') || flags.contains('w'))
        {
            return true;
        }
    }
    false
}

/// What a human is asked to approve. `detail` is the complete command or
/// arguments, verbatim (renderers escape it for their channel). `phrase` never
/// contains model text.
#[derive(Debug, Clone)]
pub struct Prompt {
    pub tool: String,
    pub phrase: String,
    pub detail: String,
    /// 0 for the main agent, 1 for a task helper, 2 for its helper, and so on.
    pub depth: u8,
    /// `Tier::Confirm`: a human must answer; auto mode does not approve it.
    pub dangerous: bool,
}

/// A denial reason. Deliberately has no `Display`: it may contain model text
/// and must never be printed to a terminal by accident.
#[derive(Debug, Clone)]
pub struct Reason(pub String);

#[derive(Debug, Clone)]
pub enum Gate {
    Allow,
    Deny(Reason),
    Ask(Prompt),
}

/// The one policy decision for a tool call. `oscar_core::gate` is the only
/// caller: the agent loop, scripts and helpers all reach it through there.
pub fn gate(tool: &str, args: &serde_json::Value, needs_approval: bool) -> Gate {
    gate_with(tool, args, needs_approval, &PathGuard::process_default())
}

/// A word for a shell command line: as is when plain, else single-quoted.
pub fn shell_word(word: &str) -> String {
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%,=".contains(c))
    {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// [`gate`] with the credential locations of the agent making the call. A
/// call under another name for a tool (`terminal`, `delegate_task` …) is
/// judged as that tool.
pub fn gate_with(
    tool: &str,
    args: &serde_json::Value,
    needs_approval: bool,
    guard: &PathGuard,
) -> Gate {
    if aliases::is_alias(tool) {
        let canonical = aliases::canonical(tool).into_owned();
        let args = aliases::translate_args(tool, args);
        return gate_with(&canonical, &args, needs_approval, guard);
    }
    if tool == "bash" {
        let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
        if command.is_empty() {
            return Gate::Ask(Prompt {
                tool: tool.to_string(),
                phrase: "shell command requires approval".into(),
                detail: args.to_string(),
                depth: 0,
                dangerous: false,
            });
        }
        // A command run in another folder is shown as what it amounts to.
        let workdir = args
            .get("workdir")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|w| !w.is_empty() && *w != ".");
        if let Some(dir) = workdir
            && let Some(kind) = guard.word_credential(dir)
        {
            return Gate::Deny(Reason(format!(
                "workdir {dir} is {kind}: commands do not run there"
            )));
        }
        let detail = match workdir {
            Some(dir) => format!("cd {} && {command}", shell_word(dir)),
            None => command.to_string(),
        };
        let verdict = Policy::default()
            .with_guard(guard.clone())
            .evaluate_from(command, workdir);
        return match verdict.tier {
            Tier::Allow => Gate::Allow,
            Tier::Deny => Gate::Deny(Reason(verdict.reason)),
            Tier::Ask => Gate::Ask(Prompt {
                tool: tool.to_string(),
                phrase: "shell command requires approval".into(),
                detail,
                depth: 0,
                dangerous: false,
            }),
            Tier::Confirm => Gate::Ask(Prompt {
                tool: tool.to_string(),
                phrase: format!("dangerous: {} — a human must approve", verdict.reason),
                detail,
                depth: 0,
                dangerous: true,
            }),
        };
    }

    // A file tool naming a credential location outright is refused before
    // anyone is asked (the tool checks the real path again).
    if matches!(tool, "write_file" | "edit_file")
        && let Some(path) = args.get("path").and_then(|v| v.as_str())
        && let Some(kind) = guard.word_credential(path)
        && (path.starts_with('/') || path.starts_with('~') || path.starts_with('$'))
    {
        return Gate::Deny(Reason(format!(
            "{path} is {kind}: tools never write credential files"
        )));
    }

    if tool == "skill_manage" {
        return skill_manage_gate(args);
    }

    // Input sent to a background process can drive a shell, so it is
    // judged like a command: refused or dangerous input stays refused or
    // asks a human every time; anything else asks. Reading, waiting and
    // stopping one's own processes do not.
    if tool == "process_manage" {
        let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
        if !matches!(action, "write" | "submit") {
            return Gate::Allow;
        }
        let data = args.get("data").and_then(|v| v.as_str()).unwrap_or("");
        let target = args
            .get("process_id")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        let verdict = Policy::default().with_guard(guard.clone()).evaluate(data);
        return match verdict.tier {
            Tier::Deny => Gate::Deny(Reason(verdict.reason)),
            Tier::Confirm => Gate::Ask(Prompt {
                tool: tool.to_string(),
                phrase: format!(
                    "dangerous input for background process {target}: {} — a human must approve",
                    verdict.reason
                ),
                detail: data.to_string(),
                depth: 0,
                dangerous: true,
            }),
            Tier::Allow | Tier::Ask => Gate::Ask(Prompt {
                tool: tool.to_string(),
                phrase: format!("send input to background process {target}"),
                detail: data.to_string(),
                depth: 0,
                dangerous: false,
            }),
        };
    }

    if tool == "browser_vault" {
        return vault_gate(args);
    }

    if tool == "cronjob" {
        return cronjob_gate(args);
    }

    if tool == "send_message" {
        return send_message_gate(args);
    }

    if tool == "vision_analyze" {
        return vision_gate(args);
    }

    if needs_approval {
        // A script is judged by reading it: show its code as written, not
        // escaped inside JSON. The calls it makes are each gated again.
        let script = (tool == "execute_code")
            .then(|| args.get("code").and_then(|c| c.as_str()))
            .flatten();
        // A multi-file patch is read the same way: as the patch text.
        let patch = (tool == "patch")
            .then(|| args.get("patch").and_then(|c| c.as_str()))
            .flatten();
        Gate::Ask(Prompt {
            tool: tool.to_string(),
            phrase: match script {
                Some(_) => "execute_code requires approval; each tool call the script makes \
                            is approved on its own"
                    .to_string(),
                None => format!("{tool} requires approval"),
            },
            detail: script
                .or(patch)
                .map(str::to_string)
                .unwrap_or_else(|| args.to_string()),
            depth: 0,
            dangerous: false,
        })
    } else {
        Gate::Allow
    }
}

/// The credential vault (`browser_vault`). Listing shows no secret and runs
/// freely. Filling a login into the page, entering a 2FA code and saving a
/// login ask; the detail names the action, the login and the site, and
/// "allow for this session" covers exactly that (see [`SessionAllows`]), never
/// another login or another site.
fn vault_gate(args: &serde_json::Value) -> Gate {
    let text = |key: &str| {
        args.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let action = text("action").unwrap_or("");
    let site = text("origin");
    let ask = |phrase: &str, detail: String| {
        Gate::Ask(Prompt {
            tool: "browser_vault".into(),
            phrase: phrase.into(),
            detail,
            depth: 0,
            dangerous: false,
        })
    };
    match action {
        "list" => Gate::Allow,
        "fill" | "enter_code" => {
            let Some(handle) = text("handle") else {
                return Gate::Deny(Reason(format!(
                    "browser_vault {action} needs the `handle` of a saved login (see action list)"
                )));
            };
            let phrase = if action == "fill" {
                "fill a saved login into the browser page (the password stays hidden from the model)"
            } else {
                "enter a 2FA code from a saved login into the browser page (the code stays hidden \
                 from the model)"
            };
            ask(
                phrase,
                format!(
                    "action: {action}\nlogin: {handle}\nsite: {}",
                    site.unwrap_or("the login's saved site")
                ),
            )
        }
        "save_login" => ask(
            "ask you to type a login for this site and save it in the vault",
            format!(
                "action: save_login\nsite: {}",
                site.unwrap_or("the current page's site")
            ),
        ),
        // A payment card is money: every fill asks a human, in every mode,
        // and is never remembered for the session.
        "fill_card" => match text("handle") {
            None => Gate::Deny(Reason(
                "browser_vault fill_card needs the `handle` of a saved card (see action list)"
                    .into(),
            )),
            Some(handle) => Gate::Ask(Prompt {
                tool: "browser_vault".into(),
                phrase: "fill a saved payment card into the browser page (the card number stays \
                         hidden from the model; nothing is submitted)"
                    .into(),
                detail: format!(
                    "action: fill_card\ncard: {handle}\nsite: {}",
                    site.unwrap_or("the card's saved sites")
                ),
                depth: 0,
                dangerous: true,
            }),
        },
        "fill_address" => match text("handle") {
            None => Gate::Deny(Reason(
                "browser_vault fill_address needs the `handle` of a saved address (see action \
                 list)"
                    .into(),
            )),
            Some(handle) => ask(
                "fill a saved address into the browser page",
                format!(
                    "action: fill_address\naddress: {handle}\nsite: {}",
                    site.unwrap_or("the address's saved sites")
                ),
            ),
        },
        _ => ask("browser_vault requires approval", args.to_string()),
    }
}

/// The user's own skills (`skill_manage`): every change asks, like a file
/// write, and the human sees which skill, which file and the new text.
fn skill_manage_gate(args: &serde_json::Value) -> Gate {
    let text = |key: &str| {
        args.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let action = text("action").unwrap_or("");
    let phrase = match action {
        "create" => "create a new skill in your skill folder",
        "edit" => "rewrite one of your skills",
        "patch" => "change text in one of your skills",
        "delete" => "delete one of your skills (it is moved to the skill archive)",
        "write_file" => "write a file inside one of your skills",
        "remove_file" => "remove a file from one of your skills",
        _ => "skill_manage requires approval",
    };
    let mut detail = format!("action: {action}");
    for key in ["name", "file"] {
        if let Some(value) = text(key) {
            detail.push_str(&format!("\n{key}: {value}"));
        }
    }
    for key in ["old", "new", "content"] {
        if let Some(value) = args.get(key).and_then(|v| v.as_str()) {
            detail.push_str(&format!("\n{key}:\n{value}"));
        }
    }
    Gate::Ask(Prompt {
        tool: "skill_manage".into(),
        phrase: phrase.into(),
        detail,
        depth: 0,
        dangerous: false,
    })
}

/// Scheduled jobs (`cronjob`). Listing runs freely. Everything else asks:
/// a job runs later with nobody watching, so the human sees what it will
/// do (the prompt), when (the schedule) and where its result goes.
fn cronjob_gate(args: &serde_json::Value) -> Gate {
    let text = |key: &str| {
        args.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let action = text("action").unwrap_or("");
    if action == "list" {
        return Gate::Allow;
    }
    let phrase = match action {
        "create" => "schedule a job that runs unattended, later and repeatedly",
        "update" => "change a scheduled job",
        "remove" => "remove a scheduled job",
        "run" => "run a scheduled job now, unattended",
        "pause" => "pause a scheduled job",
        "resume" => "resume a scheduled job",
        _ => "cronjob requires approval",
    };
    let mut detail = format!("action: {action}");
    for key in [
        "job_id",
        "name",
        "schedule",
        "deliver",
        "model",
        "reasoning",
        "workdir",
        "timezone",
        "toolsets",
        "context_from",
    ] {
        if let Some(value) = text(key) {
            detail.push_str(&format!("\n{key}: {value}"));
        }
    }
    for key in ["repeat", "catch_up", "skills", "grace_minutes", "wrap"] {
        if let Some(value) = args.get(key).filter(|v| !v.is_null()) {
            detail.push_str(&format!("\n{key}: {value}"));
        }
    }
    // Commands that will run unattended are shown in full, as written.
    for key in ["check", "script"] {
        if let Some(command) = text(key) {
            detail.push_str(&format!(
                "\n{key} (a shell command run unattended):\n{command}"
            ));
        }
    }
    if let Some(prompt) = text("prompt") {
        detail.push_str(&format!("\nprompt:\n{prompt}"));
    }
    Gate::Ask(Prompt {
        tool: "cronjob".into(),
        phrase: phrase.into(),
        detail,
        depth: 0,
        dangerous: false,
    })
}

/// `vision_analyze`: a local file or a `data:` URL is only read and runs
/// freely; an http(s) address is a request to wherever the model points, and
/// the address itself can carry data away, so it asks like `web_fetch` (the
/// fetch makes the same address checks).
fn vision_gate(args: &serde_json::Value) -> Gate {
    let source = args
        .get("image_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if !fetches_url(source) {
        return Gate::Allow;
    }
    Gate::Ask(Prompt {
        tool: "vision_analyze".into(),
        phrase: "vision_analyze fetches an image from the web".into(),
        detail: format!("image_url: {source}"),
        depth: 0,
        dangerous: false,
    })
}

/// Whether a tool's source argument is a network address rather than a
/// file or inline data: http(s), any case, or a scheme-relative `//host`.
pub fn fetches_url(source: &str) -> bool {
    let lower = source.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("//")
}

/// The target of a `send_message` call as the prompt's first line names
/// it, so "allow for this session" covers that chat and no other.
fn send_message_target(args: &serde_json::Value) -> String {
    let target = args
        .get("target")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    match target.split_once(':') {
        Some((platform, room)) => {
            format!("{}:{}", platform.trim().to_ascii_lowercase(), room.trim())
        }
        None => target.to_ascii_lowercase(),
    }
}

/// `send_message` reaches people. Listing the chats Oscar may post to, and
/// posting into the chat the conversation is in (where the reply goes
/// anyway), run freely; any other chat asks, and a session grant covers
/// only that chat.
fn send_message_gate(args: &serde_json::Value) -> Gate {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("send");
    if action == "list" {
        return Gate::Allow;
    }
    let target = send_message_target(args);
    if matches!(target.as_str(), "" | "here" | "origin") {
        return Gate::Allow;
    }
    let mut detail = format!("to: {target}");
    if let Some(file) = args
        .get("file")
        .and_then(|v| v.as_str())
        .filter(|f| !f.trim().is_empty())
    {
        detail.push_str(&format!("\nfile: {}", file.trim()));
    }
    let message = args.get("message").and_then(|v| v.as_str()).unwrap_or("");
    detail.push_str(&format!("\n\n{message}"));
    Gate::Ask(Prompt {
        tool: "send_message".into(),
        phrase: "send a message to another chat".into(),
        detail,
        depth: 0,
        dangerous: false,
    })
}

/// Approvals a human granted "for this session". A shell command is covered
/// only when it is exactly the same text; a vault action only for the same
/// login and site; any other tool is covered as a whole (the prompt says so).
/// A dangerous (Confirm) command is never remembered: it asks every time.
#[derive(Debug, Default)]
pub struct SessionAllows {
    keys: std::sync::Mutex<BTreeSet<String>>,
}

impl SessionAllows {
    fn key(prompt: &Prompt) -> Option<String> {
        if prompt.dangerous {
            None
        } else if prompt.tool == "bash"
            || prompt.tool == "process_manage"
            || prompt.tool == "browser_vault"
        {
            // Commands and input to a process: exactly this text only. Vault
            // actions: this action, login and site only (the detail names
            // all three).
            Some(format!("{}\u{0}{}", prompt.tool, prompt.detail))
        } else if prompt.tool == "send_message" {
            // Messages: this chat only, whatever the text (the detail's
            // first line names the chat).
            let to = prompt.detail.lines().next().unwrap_or("");
            Some(format!("send_message\u{0}{to}"))
        } else {
            Some(format!("tool\u{0}{}", prompt.tool))
        }
    }

    pub fn covers(&self, prompt: &Prompt) -> bool {
        Self::key(prompt).is_some_and(|k| {
            self.keys
                .lock()
                .map(|keys| keys.contains(&k))
                .unwrap_or(false)
        })
    }

    /// Remember the grant; `false` when the prompt cannot be remembered.
    pub fn remember(&self, prompt: &Prompt) -> bool {
        match (Self::key(prompt), self.keys.lock()) {
            (Some(k), Ok(mut keys)) => {
                keys.insert(k);
                true
            }
            _ => false,
        }
    }

    /// What "allow for this session" would cover, for the prompt text.
    pub fn scope(prompt: &Prompt) -> Option<String> {
        if prompt.dangerous {
            None
        } else if prompt.tool == "bash" {
            Some("this exact command for the rest of the session".into())
        } else if prompt.tool == "process_manage" {
            Some("this exact input for the rest of the session".into())
        } else if prompt.tool == "send_message" {
            Some("messages to this chat for the rest of the session".into())
        } else if prompt.tool == "browser_vault" {
            Some(if prompt.detail.starts_with("action: save_login") {
                "saving logins for this site for the rest of the session".into()
            } else {
                "this action with this login on this site for the rest of the session".into()
            })
        } else {
            Some(format!("{} for the rest of the session", prompt.tool))
        }
    }
}
