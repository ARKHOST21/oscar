//! Mail that leaves, and mail that is gone: what a person wants to see
//! before it happens, because neither can be taken back.
//!
//! The policy judges a command without this first, and its answer stands
//! as it is. A command that names a mail program is then judged once more,
//! by the same rules, for mail alone ([`found`]). So nothing else in a
//! command can hide behind its mail, and a run with nobody to ask, or an
//! allow rule the user wrote, gets the answer it had without it
//! ([`only`], [`without`]).
//!
//! Known are the programs people send mail with from a shell. A script in
//! a file, a web service's own API and a program under a name of its own
//! are not: what they do is not in the command.

use crate::{MUST_APPROVE, PathGuard, Policy, Prompt, Tier, after_global_options, git_subcommand};

/// Mail goes out.
pub const SENDS: &str = "sending mail";
/// Mail or a mailbox is deleted and in no trash.
pub const DELETES: &str = "deleting mail for good";

/// Words one of which is in every command this module knows.
const NAMES: [&str; 32] = [
    "himalaya",
    "sendmail",
    "msmtp",
    "ssmtp",
    "esmtp",
    "exim",
    "exim4",
    "dma",
    "nullmailer-inject",
    "mail",
    "mailx",
    "s-nail",
    "nail",
    "mutt",
    "neomutt",
    "swaks",
    "mailsend",
    "mailsend-go",
    "sendemail",
    "sendEmail",
    "smtp-cli",
    "mpack",
    "send-email",
    "gws",
    "gog",
    "ses",
    "sesv2",
    "doveadm",
    "postsuper",
    "smtplib",
    "imaplib",
    "nodemailer",
];

/// What `command`, started in `workdir`, does with mail: [`SENDS`],
/// [`DELETES`], both or nothing.
pub(crate) fn found(guard: &PathGuard, command: &str, workdir: Option<&str>) -> Vec<&'static str> {
    let named = command
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .any(|word| NAMES.contains(&word) || word.starts_with("--mail-rcpt") || word == "EXPUNGE");
    if !named || command.len() > crate::MAX_COMMAND_BYTES {
        return Vec::new();
    }
    let verdict = Policy::default()
        .with_guard(guard.clone())
        .looking_for_mail()
        .evaluate_from(command, workdir);
    if verdict.tier != Tier::Confirm {
        return Vec::new();
    }
    [SENDS, DELETES]
        .into_iter()
        .filter(|what| verdict.reason.contains(what))
        .collect()
}

/// The dangers a prompt names, `said`, that are about mail.
pub(crate) fn among(said: &str) -> Vec<&'static str> {
    [SENDS, DELETES]
        .into_iter()
        .filter(|what| said.split("; ").any(|part| part == *what))
        .collect()
}

/// Whether mail is all that makes a call dangerous.
pub fn only(prompt: &Prompt) -> bool {
    prompt.dangerous
        && crate::session::dangers(prompt).is_some_and(|said| {
            said.split("; ")
                .all(|part| part == SENDS || part == DELETES)
        })
}

/// The call as it is judged where nobody can be asked: a scheduled job that
/// sends its report by mail goes on as the mode there says. `None` for a
/// call that is dangerous for another reason, or not at all.
pub fn without(prompt: &Prompt) -> Option<Prompt> {
    only(prompt).then(|| Prompt {
        phrase: match prompt.phrase.split_once(": ") {
            Some((input, _)) if prompt.tool == "process_manage" => {
                input.trim_start_matches("dangerous ").to_string()
            }
            _ => "shell command requires approval".into(),
        },
        dangerous: false,
        ..prompt.clone()
    })
}

/// What a person is told of a command: `others`, the dangers it has
/// without its mail, and what it does with mail.
pub(crate) fn told(others: Option<&str>, mail: &[&str]) -> String {
    let all: Vec<&str> = others.into_iter().chain(mail.iter().copied()).collect();
    format!("{}{MUST_APPROVE}", all.join("; "))
}

/// The words of a call that are no options: `values` are the short options
/// (letters) and the long ones that take the next word as their value.
fn words<'a>(args: &'a [String], letters: &str, long: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            out.extend(args.map(String::as_str));
            break;
        }
        // `< body.txt` is no word of the call.
        if let Some(file) = arg.strip_prefix('<') {
            if file.trim_start_matches('<').is_empty() {
                args.next();
            }
            continue;
        }
        if let Some(name) = arg.strip_prefix("--") {
            if long.contains(&name) {
                args.next();
            }
        } else if let Some(group) = arg.strip_prefix('-').filter(|group| !group.is_empty()) {
            // The value stands behind the letter (`-sSubject`) or next.
            if group.find(|c| letters.contains(c)) == Some(group.len() - 1) {
                args.next();
            }
        } else {
            out.push(arg.as_str());
        }
    }
    out
}

/// Whether these words are who a mail goes to: an address, a variable, or
/// one name alone (`mail root`). A sentence or a line of a zone file that
/// starts with the word "mail" is not.
fn to_someone(words: &[&str]) -> bool {
    words.len() == 1 || words.iter().any(|word| word.contains(['@', '$']))
}

/// Whether one of the letters in `wanted` is given as an option: in a
/// group too, up to a letter of `letters`, which takes the rest as value.
fn letter(args: &[String], wanted: &str, letters: &str) -> bool {
    args.iter()
        .take_while(|arg| *arg != "--")
        .filter_map(|arg| arg.strip_prefix('-').filter(|rest| !rest.starts_with('-')))
        .any(|group| {
            let end = group
                .find(|c| letters.contains(c))
                .map_or(group.len(), |at| at + 1);
            group
                .get(..end)
                .unwrap_or(group)
                .contains(|c| wanted.contains(c))
        })
}

/// What a simple command does with mail, by its program.
pub(crate) fn danger(base: &str, args: &[String]) -> Option<&'static str> {
    if told_only(args) {
        return None;
    }
    let has = |names: &[&str]| {
        args.iter()
            .any(|arg| names.contains(&arg.split('=').next().unwrap_or(arg)))
    };
    let sends = |yes: bool| yes.then_some(SENDS);
    match base {
        "sendmail" | "ssmtp" | "esmtp" | "exim" | "exim4" | "dma" | "nullmailer-inject" => {
            if args.iter().any(|arg| arg.starts_with("-Mrm")) {
                return Some(DELETES);
            }
            // The queue, an address test, a daemon: no mail of this call.
            let other = args.iter().any(|arg| {
                arg.starts_with("-q")
                    || arg.starts_with("-M")
                    || (arg.starts_with("-b") && !matches!(arg.as_str(), "-bm" | "-bs"))
            });
            sends(!other && (has(&["-t", "-ti"]) || to_someone(&words(args, "fFrBCNRVXhLpO", &[]))))
        }
        "msmtp" => {
            let other = has(&["-P", "--pretend", "-S", "--serverinfo", "--configure"]);
            let to = words(
                args,
                "aCfFXNR",
                &["account", "file", "from", "host", "port"],
            );
            sends(!other && (has(&["-t", "--read-recipients"]) || to_someone(&to)))
        }
        "mail" | "mailx" | "s-nail" | "nail" => {
            const VALUES: &str = "aAbcfhqrsuSXT";
            let sent = letter(args, "stbc", VALUES) || has(&["--subject", "--to"]);
            let reads = letter(args, "feHu", VALUES) || has(&["--file", "--user", "--headers"]);
            let to = words(args, VALUES, &["append", "attach", "return-address"]);
            sends(sent || (!reads && to_someone(&to)))
        }
        "mutt" | "neomutt" => {
            const VALUES: &str = "aAbcdDeFfHilmnQs";
            sends(letter(args, "sbcH", VALUES) || to_someone(&words(args, VALUES, &[])))
        }
        "swaks" => sends(
            has(&["--to", "-t"])
                && !has(&["--quit-after", "--quit", "-q", "-qa", "--dump", "--support"]),
        ),
        "mailsend" | "mailsend-go" | "sendemail" | "sendEmail" | "smtp-cli" => {
            sends(has(&["-t", "-to", "--to"]) && !has(&["--print-only"]))
        }
        "mpack" => sends(!has(&["-o"]) && words(args, "sdmco", &[]).len() > 1),
        "curl" => {
            let expunges = args.iter().any(|arg| {
                arg.trim_start_matches("-X")
                    .trim_start_matches("--request=")
                    == "EXPUNGE"
            });
            match expunges {
                true => Some(DELETES),
                false => sends(has(&["--mail-rcpt"])),
            }
        }
        "git" => match git_subcommand(args) {
            [sub, rest @ ..] if sub == "send-email" => {
                sends(!rest.iter().any(|arg| arg == "--dry-run"))
            }
            _ => None,
        },
        "aws" => after_global_options(args).find_map(|words| match words {
            [ses, call, ..] if (ses == "ses" || ses == "sesv2") && call.starts_with("send-") => {
                Some(SENDS)
            }
            _ => None,
        }),
        "postsuper" => letter(args, "d", "dhHrsS").then_some(DELETES),
        _ => named(base, args),
    }
}

/// [`danger`] for the programs whose name and subcommand together are no
/// words of anything else: they count wherever they stand among the words
/// of a program the policy does not know.
pub(crate) fn named(base: &str, args: &[String]) -> Option<&'static str> {
    if told_only(args) {
        return None;
    }
    match base {
        "himalaya" => himalaya(args),
        "doveadm" => match words(args, "cfiouFS", &[])[..] {
            ["expunge", ..] | ["mailbox", "delete", ..] => Some(DELETES),
            _ => None,
        },
        "gws" => match words(args, "", &["params", "json", "format"])[..] {
            ["gmail", "+send" | "+reply" | "+reply-all" | "+forward", ..]
            | ["gmail", "users", "messages" | "drafts", "send", ..] => Some(SENDS),
            [
                "gmail",
                "users",
                "messages" | "threads",
                "delete" | "batchDelete",
                ..,
            ] => Some(DELETES),
            _ => None,
        },
        "gog" => match words(args, "a", &["account", "client"])[..] {
            ["send", ..]
            | ["gmail" | "mail" | "email", "send", ..]
            | ["gmail" | "mail" | "email", "drafts" | "draft", "send", ..] => Some(SENDS),
            ["gmail" | "mail" | "email", "batch", "delete", ..] => Some(DELETES),
            _ => None,
        },
        _ => None,
    }
}

/// Only its help, its version or what it would do is asked for.
fn told_only(args: &[String]) -> bool {
    args.iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "--version" | "--dry-run"))
}

/// `himalaya`, its first version and its second.
fn himalaya(args: &[String]) -> Option<&'static str> {
    const MESSAGES: [&str; 3] = ["message", "messages", "msg"];
    const REMOVE: [&str; 5] = ["delete", "del", "remove", "rm", "batch-delete"];
    let long = [
        "account", "config", "backend", "output", "folder", "mailbox",
    ];
    let words = words(args, "acbofm", &long);
    let send = args.iter().any(|arg| arg == "--send");
    match words[..] {
        ["smtp" | "template" | "tpl", "send", ..] | ["jmap", "submission", "create", ..] => {
            Some(SENDS)
        }
        ["gmail" | "msgraph", what, "send", ..] if what == "drafts" || MESSAGES.contains(&what) => {
            Some(SENDS)
        }
        [what, "send", ..] if MESSAGES.contains(&what) => Some(SENDS),
        [what, "compose" | "write" | "reply" | "forward" | "fwd", ..]
            if send && MESSAGES.contains(&what) =>
        {
            Some(SENDS)
        }
        [
            "folder" | "folders" | "mailbox" | "mailboxes" | "mbox",
            "purge" | "delete" | "expunge",
            ..,
        ]
        | ["imap", "expunge" | "delete", ..]
        | ["maildir", "delete", ..]
        | ["jmap", "mailbox" | "mbox", "destroy", ..] => Some(DELETES),
        ["gmail" | "msgraph" | "jmap", _, call, ..] if REMOVE.contains(&call) => Some(DELETES),
        // A message goes to the trash first; from there it is gone.
        [what, call, ..] if MESSAGES.contains(&what) && REMOVE.contains(&call) => {
            let folder = args
                .iter()
                .enumerate()
                .find_map(|(at, arg)| match arg.as_str() {
                    "-f" | "--folder" | "-m" | "--mailbox" => args.get(at + 1).cloned(),
                    arg => ["--folder=", "--mailbox=", "-f", "-m"]
                        .iter()
                        .find_map(|name| arg.strip_prefix(name))
                        .map(str::to_string),
                })?;
            let folder = folder.to_lowercase();
            ["trash", "deleted", "bin"]
                .iter()
                .any(|name| folder.contains(name))
                .then_some(DELETES)
        }
        _ => None,
    }
}

/// What code for an interpreter does with mail, by the libraries people
/// use for it.
pub(crate) fn code(code: &str) -> Option<&'static str> {
    let calls = |library: &str, calls: &[&str]| {
        code.contains(library) && calls.iter().any(|call| code.contains(call))
    };
    // PHP's own `mail(…)`: no method, and no function of that name made
    // here.
    let php = code.match_indices("mail(").any(|(at, _)| {
        let before = &code[..at];
        !before.ends_with(|c: char| c.is_alphanumeric() || "_$.>:".contains(c))
            && !before.ends_with("function ")
            && !before.ends_with("def ")
    });
    if php
        || calls("smtplib", &[".sendmail(", ".send_message("])
        || calls("nodemailer", &[".sendMail("])
    {
        Some(SENDS)
    } else if calls("imaplib", &[".expunge("]) {
        Some(DELETES)
    } else {
        None
    }
}
