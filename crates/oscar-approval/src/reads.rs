//! Commands that read a secret store (see `paths`): another agent's key
//! files, SSH private keys, cloud, registry and database logins, Oscar's
//! own keys, `.env` files outside the workspace.
//!
//! Such a command is put in the Confirm tier: a human answers every time,
//! whatever the approval mode, and with nobody to ask it is refused. The
//! reason names the file in plain words, never its contents.
//!
//! What counts as reading:
//! - any program naming such a file, except those that only look at names
//!   or metadata (`ls`, `stat`, `echo`, `test`, `find` without `-exec` …);
//! - input redirection (`< file`, `$(< file)`), whatever the program;
//! - for programs that copy, archive or search folders (`cp`, `tar`,
//!   `rsync`, `grep -r`, `rg` …), a folder that holds such files (the home
//!   folder included);
//! - a path inside a script or a quoted command (`python3 -c '…'`, `ssh
//!   host 'cat …'`), and names passed through `xargs`.
//!
//! What a searcher is told to look for is no name of a file, and neither
//! is the script of `sed` or the program of `awk`: only the files such a
//! text names itself are read (see `told`).
//!
//! Writing one counts like reading it: a redirect to the file (`>`, `>>`,
//! `&>`), and where a copy or a move goes (`cp new ~/.npmrc`, `dd of=`).
//! Not for a `.env` file, which is a store by its name alone: making one
//! is no write of a store.
//!
//! Paths are seen through `~`, `$HOME`, `$OSCAR_HOME`, variables set in
//! the same command, `cd`, globs and braces, inside `sh -c`, `eval`, `$( )`,
//! backticks and wrappers such as `env`, `sudo`, `timeout` or `xargs`.
//! A name that is not written from the root is a file of the folder the
//! line stands in: the line is followed there from command to command
//! (see `Scan::folders`). Using a key without showing it (`ssh -i key`,
//! `ssh-add`) is not reading it. Like the rest of the classifier this
//! reads words: it is a guard, not a sandbox.

use crate::oscar_self::unescape;
use crate::paths::{
    PathGuard, StoreHit, Stores, env_outside_kind, is_oscars_own, path_segments, relative_segments,
};
use crate::{Mark, Placed};
use std::rc::Rc;

/// How deep `sh -c`, `eval` and substitutions are followed.
const MAX_DEPTH: u8 = 4;

/// At most this many forms of one word (variables, braces).
const MAX_FORMS: usize = 32;

/// How many values of the variables in a word are followed (`for d in a
/// b c …; do cd "$d"`): a word with more leads where this does not know.
const MAX_VALUES: usize = 256;

/// At most this many folders a command may stand in are followed, all
/// its commands taken together. A line is followed from command to
/// command (see [`Scan::folders`]), so one that goes into a folder and
/// comes back, however often, stands in few; no line a person writes
/// comes near this many. A command with more is not read to its end: a
/// person decides (see [`TOO_MANY_FOLDERS`]).
const MAX_DIRS: usize = 1024;

/// How many values of variables a line sets are followed. A line with
/// more is not read to its end where it names a file through a variable
/// (see [`TOO_MANY_VARIABLES`]).
const MAX_VARS: usize = 512;

/// The reason for a command that sets more variables than are followed
/// and names something through one: dangerous, a person decides.
pub(crate) const TOO_MANY_VARIABLES: &str = "the command sets more variables than this policy \
     follows, so which files it reads is not known";

/// A command that may stand in more folders than this at one of its
/// commands has the ones no secret store lies in or under followed as
/// one (see [`Dir::Under`]): a `cd` that may fail leaves the line in
/// either folder, and a row of those in twice as many each time.
const WIDE: usize = 64;

/// How many parentheses inside one another are followed for where a line
/// stands; with more, every folder so far is one it may stand in.
const DEPTH: usize = 1024;

/// How often the commands of a loop are followed once more, from where
/// the line stood when they ended: what a loop reads in its second turn
/// it reads where its first one left the line (`for k in a b; do cat
/// id_rsa; cd ~/.ssh; done`).
const TURNS: usize = 4;

/// How many paths may be looked up for a command of `len` bytes: each
/// name it gives a program, in each folder it may stand in. A few for
/// every byte, so that judging takes a time that grows with the length of
/// the command and no faster; ordinary commands stay far below it (one
/// folder, or a few).
fn lookups_for(len: usize) -> u64 {
    // None where only the words of the command are judged, as they stand
    // (`crate::as_written`).
    if crate::as_written() {
        return 0;
    }
    // Never more than the work left for the command being evaluated pays
    // for (see `crate::work_for`, and the `Drop` of [`Scan`]).
    (20_000 + 4 * len as u64).min(crate::work_left() / LOOKUP_STEPS)
}

/// The steps of work one path looked up costs (see `crate::work_for`).
const LOOKUP_STEPS: u64 = 16;

/// The steps of work one path costs that is held against the stores, as
/// it is written; a long one costs one more for every sixteen characters.
pub(crate) const PATH_STEPS: usize = 40;

/// The steps one more costs where the path is held against the stores
/// from the root on (a name in a home folder, or in a folder a store
/// may lie under): against every store there is.
const ROOTED_STEPS: usize = 200;

/// What is said of a command that takes more work to read than a command
/// may (see `crate::work_for`): not read to its end.
fn too_much_work() -> StoreRead {
    StoreRead {
        reason: crate::TOO_MUCH.to_string(),
        oscars_own: false,
    }
}

/// The store of Oscar's own that a word of `command` names where the
/// command starts (`workdir`, as for [`store_read`]): a path from the
/// root, from a home (`~/…`, `$HOME/…`) or from Oscar's home
/// (`$OSCAR_HOME/…`), or a name in the folder the command starts in; a
/// folder of such stores included. For a command that took more work to
/// judge than a command may (see `crate::work_for`): what was not read
/// to its end is still not given Oscar's own keys, whatever stands around
/// their name.
///
/// The words are the text between blanks, quotes and the characters that
/// end a word for the shell, each looked up once and whatever program it
/// is given to: one pass over the text, and no folder followed. Each is
/// first held against Oscar's own stores alone (a megabyte of paths is a
/// few hundred thousand words), and one that may be one of them against
/// all the stores, as any other word is.
pub(crate) fn oscars_own_named(
    guard: &PathGuard,
    command: &str,
    workdir: Option<&str>,
) -> Option<StoreRead> {
    let stores = guard.stores(true);
    if stores.is_empty() {
        return None;
    }
    let scan = |stores: Stores| Scan {
        guard,
        stores,
        home: guard
            .homes
            .first()
            .map(|h| h.to_string_lossy().trim_end_matches('/').to_string()),
        vars: Vec::new(),
        var_names: std::collections::HashSet::new(),
        vars_full: false,
        start: Vec::new(),
        own_only: false,
        gave_up: std::cell::Cell::new(false),
        captured: false,
        lookups: std::cell::Cell::new(0),
        limit: u64::MAX,
        scanned: std::collections::HashSet::new(),
        workspaces: guard
            .workspaces
            .iter()
            .map(|w| format!("/{}", path_segments(&w.to_string_lossy()).join("/")))
            .collect(),
        written: None,
        whole: String::new(),
        options: true,
        widens: true,
        writes: false,
        guarded: std::cell::OnceCell::new(),
        named: std::cell::OnceCell::new(),
        held: std::cell::RefCell::new(std::collections::HashMap::new()),
        roots: std::cell::RefCell::new(std::collections::HashMap::new()),
        calls: std::collections::HashMap::new(),
        reads_texts: None,
    };
    let own = scan(stores.oscars_own());
    let all = scan(stores);
    let workspace = match guard.workspaces.first() {
        Some(w) => all.at(&w.to_string_lossy()),
        None => Dir::Workspace,
    };
    let start = match workdir
        .map(str::trim)
        .filter(|w| !w.is_empty() && *w != ".")
    {
        Some(dir) => all.chdir(&workspace, dir),
        None => workspace,
    };
    let ends_word = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ';' | '|' | '&' | '<' | '>' | '(' | ')' | '`' | '"' | '\'' | '=' | ','
            )
    };
    let named = |scan: &Scan<'_>, word: &str| {
        scan.check(word, std::slice::from_ref(&start), Reads::Folders, false)
            .filter(|read| read.oscars_own)
    };
    let mut seen = std::collections::HashSet::new();
    command
        .split(ends_word)
        .filter(|word| !word.is_empty() && seen.insert(*word))
        .filter(|word| named(&own, word).is_some())
        .find_map(|word| named(&all, word))
}

/// The word of `command` that may name something of Oscar's own, read
/// with no trust in how it is written: for a command that was not read to
/// its end (more work than a command may take, nested too deep, more
/// folders or variables than are followed, longer than is read).
///
/// Every quote and backslash is taken out first (`~/.osc''ar`, `"$HOME"/
/// .oscar`), and the escapes of a `$'…'` are read (`~/$'\x2eoscar'`).
/// Then a word names Oscar's own where it has `OSCAR_HOME` in it, or the
/// name of one of Oscar's homes as a name of a path (`.oscar`
/// in `~/.oscar/credentials.env`, and by itself behind a `cd`), with or
/// without what the shell puts into the word (`.osc$(:)ar`). A word the
/// shell works out in part (`$dir/credentials.env`, `~/.osc*`,
/// `~/.{oscar,x}`) names it where what is written out fits a path to one
/// of Oscar's homes, whatever the rest turns out to be.
///
/// This refuses more than a command that is read to its end would be
/// refused for; it is asked of commands that were not.
pub(crate) fn oscars_own_spelled(guard: &PathGuard, command: &str) -> Option<String> {
    let homes: Vec<String> = guard
        .oscar_homes
        .iter()
        .map(|home| format!("/{}", path_segments(&home.to_string_lossy()).join("/")))
        .filter(|home| home.len() > 1)
        .collect();
    if homes.is_empty() {
        return None;
    }
    let user: Option<String> = guard
        .homes
        .first()
        .map(|home| format!("/{}", path_segments(&home.to_string_lossy()).join("/")));
    // Each home as a command may write it: from the root, from the home
    // folder (`~/…`, and `$HOME/…` with the variable taken out), and by
    // its last name alone.
    let mut spellings: Vec<String> = Vec::new();
    let mut names: Vec<&str> = Vec::new();
    for home in &homes {
        spellings.push(home.clone());
        if let Some(rest) = user
            .as_deref()
            .and_then(|user| home.strip_prefix(user))
            .filter(|rest| rest.starts_with('/'))
        {
            spellings.push(format!("~{rest}"));
            spellings.push(rest[1..].to_string());
        }
        if let Some(name) = home.rsplit('/').next().filter(|name| !name.is_empty()) {
            names.push(name);
            spellings.push(name.to_string());
        }
    }
    // As it is written, and with each `$'…'` in it as bash reads one
    // (`~/$'\x2eoscar'` is `~/.oscar`), wherever that stands: what is
    // found in either is found.
    let look = |command: &str| -> Option<String> {
        // Without the quotes and backslashes.
        let mut text = String::with_capacity(command.len());
        let mut chars = command.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\'' | '"' => {}
                '$' if matches!(chars.peek(), Some('"' | '\'')) => {}
                '\\' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                }
                c => text.push(c),
            }
        }
        let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
        // The name of a home as a name of a path in `text`.
        let named = |text: &str| -> Option<String> {
            if text.contains("OSCAR_HOME") {
                return Some("$OSCAR_HOME".to_string());
            }
            names.iter().find_map(|name| {
                let mut from = 0usize;
                while let Some(found) = text[from..].find(name) {
                    let at = from + found;
                    from = at + name.len();
                    let before = text[..at].chars().next_back();
                    let after = text[from..].chars().next();
                    if !before.is_some_and(part) && !after.is_some_and(part) {
                        return Some(name.to_string());
                    }
                }
                None
            })
        };
        if let Some(found) = named(&text) {
            return Some(found);
        }
        // What the shell puts into a word may be nothing (`.osc$(:)ar`).
        if text.contains(['$', '`'])
            && let Some(found) = named(&without_values(&text))
        {
            return Some(found);
        }
        // What the line sets its variables to (`a=.os; b=car; cd ~; cd
        // $a$b`): a word with one of them in it is the word with what
        // it holds. A variable the line does not set (`$ROOT`, `$OUT`)
        // may be anything, and says nothing: `cat $ROOT/README.md` names
        // nothing of Oscar's.
        let values = line_values(&text);
        let ends_word =
            |c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '<' | '>' | '=');
        // Each such word once, however many there are: a word is held
        // against a handful of paths, in a time that grows with its
        // length. (More than four thousand of them were taken for a path
        // of Oscar's unseen: eleven thousand `cd a*N` were refused.)
        let mut looked = std::collections::HashSet::new();
        for word in text.split(ends_word) {
            let set = word.contains('$') && !values.is_empty() && holds_one(word, &values);
            if !(set || word.contains(['*', '?', '[', '{'])) || !looked.insert(word) {
                continue;
            }
            let forms = match set {
                true => with_values(word, &values),
                false => vec![word.to_string()],
            };
            for form in forms {
                if form != word
                    && let Some(found) = named(&form).or_else(|| named(&without_values(&form)))
                {
                    return Some(found);
                }
                if !form.contains(['*', '?', '[', '{']) {
                    continue;
                }
                let form = form.replace("${HOME}", "~").replace("$HOME", "~");
                // A list in braces is each of its words; a pattern is
                // held against the paths to Oscar's homes, up to where a
                // value the line does not show stands in it.
                for way in braces(&form).into_iter().take(64) {
                    if way != form
                        && let Some(found) = named(&way)
                    {
                        return Some(found);
                    }
                    let shown = match way.find(['$', '`']) {
                        Some(at) => way[..at].rfind('/').map_or("", |slash| &way[..slash]),
                        None => way.as_str(),
                    };
                    if !shown.contains(['*', '?', '[']) {
                        continue;
                    }
                    let pattern = pattern_of(shown);
                    // No more of it written out than a `/` or a `~`: any
                    // path at all.
                    if !pattern
                        .iter()
                        .any(|piece| matches!(piece, Piece::Is(c) if !matches!(c, '/' | '~' | '.')))
                    {
                        continue;
                    }
                    if spellings.iter().any(|path| fits_under(&pattern, path)) {
                        return Some(word.to_string());
                    }
                }
            }
        }
        None
    };
    look(command).or_else(|| {
        command
            .contains("$'")
            .then(|| crate::ansi_c_decoded(command))
            .and_then(|decoded| look(&decoded))
    })
}

/// `text` without what the shell puts into it (`$x`, `${…}`, `$(…)`,
/// `` `…` ``): what stands there may be nothing.
fn without_values(text: &str) -> String {
    let mut bare = String::with_capacity(text.len());
    let all: Vec<char> = text.chars().collect();
    let mut at = 0usize;
    while at < all.len() {
        match all[at] {
            '$' if matches!(all.get(at + 1), Some('(' | '{')) => {
                let (open, close) = match all[at + 1] {
                    '(' => ('(', ')'),
                    _ => ('{', '}'),
                };
                let mut depth = 0usize;
                at += 1;
                while at < all.len() {
                    if all[at] == open {
                        depth += 1;
                    } else if all[at] == close {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    at += 1;
                }
            }
            '$' => {
                while all
                    .get(at + 1)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
                {
                    at += 1;
                }
            }
            '`' => {
                at += 1;
                while at < all.len() && all[at] != '`' {
                    at += 1;
                }
            }
            c => bare.push(c),
        }
        at += 1;
    }
    bare
}

/// What a line that was not read sets its variables to, by its words
/// alone (quotes taken out already): `name=value`, and the words of `for
/// name in …`. A few values for each name; every name, however many the
/// line sets (six hundred assignments in front of `a=.os; b=car` hide
/// neither).
fn line_values(text: &str) -> std::collections::HashMap<&str, Vec<&str>> {
    let mut values: std::collections::HashMap<&str, Vec<&str>> = std::collections::HashMap::new();
    if !text.contains('=') && !text.contains("for ") {
        return values;
    }
    let name = |word: &str| {
        let mut chars = word.chars();
        chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let ends = |c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')');
    fn keep<'a>(
        values: &mut std::collections::HashMap<&'a str, Vec<&'a str>>,
        key: &'a str,
        value: &'a str,
    ) {
        let held = values.entry(key).or_default();
        if held.len() < 8 && !held.contains(&value) {
            held.push(value);
        }
    }
    for statement in text.split([';', '\n', '&', '|']) {
        let mut words = statement.split(ends).filter(|word| !word.is_empty());
        let Some(first) = words.next() else {
            continue;
        };
        if matches!(first, "for" | "select") {
            let (Some(key), Some("in")) = (words.next(), words.next()) else {
                continue;
            };
            if name(key) {
                for value in words.take(64) {
                    keep(&mut values, key, value);
                }
            }
            continue;
        }
        for word in std::iter::once(first).chain(words).take(64) {
            if let Some((key, value)) = word.split_once('=')
                && name(key)
            {
                keep(&mut values, key, value);
            }
        }
    }
    values
}

/// Whether `word` has a variable in it that `values` holds.
fn holds_one(word: &str, values: &std::collections::HashMap<&str, Vec<&str>>) -> bool {
    variables_in(word).any(|(_, _, name)| values.contains_key(name))
}

/// The variables written in `word` (`$name`, `${name}`): where each
/// starts and ends, and its name.
fn variables_in(word: &str) -> impl Iterator<Item = (usize, usize, &str)> {
    let mut from = 0usize;
    std::iter::from_fn(move || {
        while let Some(found) = word[from..].find('$') {
            let at = from + found;
            from = at + 1;
            let rest = &word[at + 1..];
            let (name, end) = match rest.strip_prefix('{') {
                Some(inner) => match inner.find('}') {
                    Some(close) => (&inner[..close], at + close + 3),
                    None => continue,
                },
                None => {
                    let len: usize = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .map(char::len_utf8)
                        .sum();
                    (&rest[..len], at + 1 + len)
                }
            };
            if !name.is_empty() {
                from = end;
                return Some((at, end, name));
            }
        }
        None
    })
}

/// `word` with what the line sets its variables to in their place: each
/// way of it, a few dozen at most (a value may name another variable).
fn with_values(word: &str, values: &std::collections::HashMap<&str, Vec<&str>>) -> Vec<String> {
    let mut forms = vec![word.to_string()];
    for _ in 0..4 {
        let mut next: Vec<String> = Vec::new();
        let mut changed = false;
        for form in &forms {
            let known = variables_in(form).find(|(_, _, name)| values.contains_key(name));
            match known {
                Some((at, end, name)) => {
                    changed = true;
                    for value in &values[name] {
                        if next.len() < 32 {
                            next.push(format!("{}{value}{}", &form[..at], &form[end..]));
                        }
                    }
                }
                None => next.push(form.clone()),
            }
        }
        forms = next;
        if !changed {
            break;
        }
    }
    forms
}

/// A piece of a word the shell works out in part (see
/// [`oscars_own_spelled`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Piece {
    /// This character.
    Is(char),
    /// Any characters of one name (`*`, `?`): not a dot at its start,
    /// which a pattern does not match unless it is written.
    Name,
    /// The same, a dot at the start of a name too (`[…]`).
    Set,
    /// Anything at all (`$x`, `$(…)`, `` `…` ``, `{a,b}`).
    Any,
}

fn pattern_of(word: &str) -> Vec<Piece> {
    let all: Vec<char> = word.chars().collect();
    let mut out: Vec<Piece> = Vec::with_capacity(all.len());
    let mut at = 0usize;
    let closed = |from: usize, open: char, close: char| -> usize {
        let mut depth = 0usize;
        let mut at = from;
        while at < all.len() {
            if all[at] == open {
                depth += 1;
            } else if all[at] == close {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return at;
                }
            }
            at += 1;
        }
        all.len()
    };
    while at < all.len() {
        match all[at] {
            '$' if all.get(at + 1) == Some(&'(') => {
                at = closed(at + 1, '(', ')');
                out.push(Piece::Any);
            }
            '$' if all.get(at + 1) == Some(&'{') => {
                at = closed(at + 1, '{', '}');
                out.push(Piece::Any);
            }
            '$' => {
                while all
                    .get(at + 1)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
                {
                    at += 1;
                }
                out.push(Piece::Any);
            }
            '`' => {
                at += 1;
                while at < all.len() && all[at] != '`' {
                    at += 1;
                }
                out.push(Piece::Any);
            }
            '{' => {
                at = closed(at, '{', '}');
                out.push(Piece::Any);
            }
            '[' => {
                while at < all.len() && all[at] != ']' {
                    at += 1;
                }
                out.push(Piece::Set);
            }
            '*' | '?' => out.push(Piece::Name),
            c => out.push(Piece::Is(c)),
        }
        at += 1;
    }
    out.dedup_by(|a, b| a == b && !matches!(a, Piece::Is(_)));
    out
}

/// Whether `pattern` may be `path`, or a path under it.
fn fits_under(pattern: &[Piece], path: &str) -> bool {
    let path: Vec<char> = path.chars().collect();
    // Whether pattern[..i] may be path[..j], for every i and j: one row
    // for each piece.
    let mut row: Vec<bool> = vec![false; path.len() + 1];
    row[0] = true;
    for (i, piece) in pattern.iter().enumerate() {
        // The whole path is written, and what follows is under it.
        if row[path.len()]
            && (matches!(piece, Piece::Is('/')) || matches!(piece, Piece::Any))
            && i > 0
        {
            return true;
        }
        let mut next = vec![false; path.len() + 1];
        match piece {
            Piece::Is(c) => {
                for j in 0..path.len() {
                    next[j + 1] = row[j] && path[j] == *c;
                }
            }
            Piece::Name | Piece::Set | Piece::Any => {
                let mut open = false;
                for j in 0..=path.len() {
                    open |= row[j];
                    next[j] = open;
                    let in_name = *piece != Piece::Any;
                    let hidden = *piece == Piece::Name
                        && j < path.len()
                        && path[j] == '.'
                        && (j == 0 || path[j - 1] == '/');
                    if j < path.len() && ((path[j] == '/' && in_name) || hidden) {
                        open = false;
                    }
                }
            }
        }
        row = next;
    }
    row[path.len()]
}

/// The paths a scan looked up are work done for the command being
/// evaluated (see `crate::work_for`): counted when the scan ends, however
/// it ends.
impl Drop for Scan<'_> {
    fn drop(&mut self) {
        let steps = self.lookups.get().saturating_mul(LOOKUP_STEPS);
        crate::work(usize::try_from(steps).unwrap_or(usize::MAX));
    }
}

/// What is said of a command that moves between more folders, or names
/// more paths in them, than are followed.
pub(crate) const TOO_MANY_FOLDERS: &str = "the command changes folder more often than this policy \
     follows, so which files it reads is not known";

/// Programs that look at names or metadata only: naming a credential file
/// to them is not reading it (input redirection still is).
const NAMES_ONLY: &[&str] = &[
    "ls",
    "dir",
    "vdir",
    "echo",
    "printf",
    "stat",
    "test",
    "[",
    "[[",
    "file",
    "du",
    "realpath",
    "readlink",
    "dirname",
    "basename",
    "which",
    "whereis",
    "type",
    "tree",
    "rm",
    "rmdir",
    "unlink",
    "shred",
    "touch",
    "mkdir",
    "chmod",
    "chown",
    "chgrp",
    "chattr",
    "lsattr",
    "getfacl",
    "namei",
    "true",
    "false",
    ":",
    "cd",
    "pushd",
    "popd",
    "export",
    "unset",
    "local",
    "declare",
    "readonly",
    "typeset",
    "alias",
    "hash",
    "for",
    "select",
    "case",
    "read",
    "mapfile",
    "readarray",
    // The shell's own, which are given numbers and names of its own and
    // no file.
    "exit",
    "return",
    "break",
    "continue",
    "shift",
    "wait",
    "set",
    "shopt",
    "umask",
    "ulimit",
    "enable",
    "let",
    "pwd",
    "sleep",
    "kill",
];

/// Programs that use a key without showing it: loading it into the agent,
/// printing its public half or fingerprint, installing the public key.
const KEY_USERS: &[&str] = &["ssh-add", "ssh-keygen", "ssh-copy-id"];

/// SSH clients: `-i key` (and `-F`, `-o …`) name a key to use, not to read.
const SSH_CLIENTS: &[&str] = &["ssh", "scp", "sftp", "autossh", "sshfs"];

/// Programs that copy, archive or move what they are given, folders
/// included: a folder that holds credential files counts.
const FOLDER_READERS: &[&str] = &[
    "cp", "scp", "rsync", "rclone", "mv", "ln", "tar", "bsdtar", "zip", "7z", "7za", "7zz", "rar",
    "pax", "ack", "ugrep", "rgrep",
];

/// Programs whose last name is where they copy to, not what they read
/// (unless `-t DIR` says where).
const COPIERS: &[&str] = &["cp", "mv", "ln", "scp", "rsync", "rclone", "install"];

/// Programs that change a file they are given without reading it: its
/// times, its mode, its owner. Changing a secret store is writing it.
const CHANGERS: &[&str] = &["touch", "chmod", "chown", "chgrp"];

/// Programs that delete the files they are given: so is deleting one.
const DELETERS: &[&str] = &["rm", "unlink"];

/// Programs whose first word that is no option says what to look for or
/// what to do, and names no file unless nothing else does.
const PATTERN_FIRST: &[&str] = &["grep", "egrep", "fgrep", "zgrep", "rg", "ag", "ack", "sed"];

/// How a program takes what it is told to look for or to do: the pattern
/// of a searcher, the script of `sed`, the program of `awk`. That is its
/// first operand, or the value of an option, and no name of a file (see
/// [`told`]).
struct Told {
    /// The letters that are options and take no value.
    flags: &'static str,
    /// The letters whose value follows: the rest of the word, or the next
    /// word.
    values: &'static str,
    /// The letters whose value, if there is one, is the rest of the word
    /// (`sed -i.bak`).
    joined: &'static str,
    /// The long options whose value is the next word (`--name=value` is
    /// one word), with a blank between them.
    long_values: &'static str,
    /// The option whose value it is: its letter and its long name.
    given: (char, &'static str),
    /// The options that name a file it is read from: their letters and
    /// their long names.
    files: (&'static str, &'static str),
    /// An option may stand behind an operand.
    anywhere: bool,
    /// The paths such a text names itself; `None` where that is not
    /// known, and the word is read as before.
    names: fn(&str) -> Option<Vec<String>>,
}

const GREP: Told = Told {
    flags: "EFGHILPRTUVZabchilnoqrsuvwxyz0123456789",
    values: "ABCDdm",
    joined: "",
    long_values: "after-context before-context context max-count binary-files devices \
                  directories exclude exclude-from exclude-dir include label",
    given: ('e', "regexp"),
    files: ("f", "file"),
    anywhere: true,
    names: |_| Some(Vec::new()),
};
const RG: Told = Told {
    flags: "FHILNPSUVabchilnopqsuvwxz0.",
    values: "ABCEMTdgjmrt",
    joined: "",
    long_values: "after-context before-context context color colors context-separator \
                  dfa-size-limit encoding engine field-context-separator \
                  field-match-separator generate glob iglob hostname-bin hyperlink-format \
                  ignore-file max-columns max-count max-depth max-filesize path-separator \
                  pre pre-glob regex-size-limit replace sort sortr threads type type-add \
                  type-clear type-not",
    given: ('e', "regexp"),
    files: ("f", "file"),
    anywhere: true,
    names: |_| Some(Vec::new()),
};
const SED: Told = Told {
    flags: "Enrsuz",
    values: "l",
    joined: "i",
    long_values: "line-length",
    given: ('e', "expression"),
    files: ("f", "file"),
    anywhere: true,
    names: sed_files,
};
const AWK: Told = Told {
    flags: "CIMNOPSVbcghknrst",
    values: "Filv",
    joined: "DLdop",
    long_values: "field-separator assign include load",
    given: ('e', "source"),
    files: ("fE", "file exec"),
    anywhere: false,
    names: |program| {
        let mut names = code_tokens(program);
        names.extend(joined_names(program));
        Some(names)
    },
};

/// For each word of `args`: the paths it names when it is what `base` is
/// told to look for or to do, and no name of a file itself. A pattern of
/// `grep` or `rg` names none, a script of `sed` the files it reads and
/// writes ([`sed_files`]), a program of `awk` the paths written in it.
/// Such a word is the first operand, unless an option gives one or names
/// a file to take it from (`-e`, `-f`): then every operand is a file. The
/// part of a word behind the option that gives it counts the same
/// (`-es/a/b/`, `--regexp=x`).
///
/// Nothing for a program that is none of these, and nothing where an
/// option is not known or may be a longer one cut short (`--reg`): it may
/// take the next word, so which word is the pattern is not known, and
/// every word is read as the name of a file it may be.
fn told(base: &str, args: &[String]) -> Vec<Option<Vec<String>>> {
    let how = match base {
        "grep" | "egrep" | "fgrep" | "zgrep" => &GREP,
        "rg" => &RG,
        "sed" => &SED,
        "awk" | "gawk" | "mawk" => &AWK,
        _ => return Vec::new(),
    };
    // Each such word, and where its text starts in it.
    let mut found: Vec<(usize, usize)> = Vec::new();
    let mut operand: Option<usize> = None;
    let mut by_option = false;
    let mut at = 0usize;
    while let Some(arg) = args.get(at) {
        at += 1;
        if arg == "--" {
            operand = operand.or(Some(at));
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((name, _)) => (name, Some(name.len() + 3)),
                None => (long, None),
            };
            let named = |names: &str| names.split(' ').any(|full| full == name);
            let takes_next = if name == how.given.1 {
                by_option = true;
                found.push(inline.map_or((at, 0), |start| (at - 1, start)));
                true
            } else if named(how.files.1) {
                by_option = true;
                true
            } else if named(how.long_values) {
                true
            } else if [how.given.1, how.files.1, how.long_values]
                .iter()
                .flat_map(|names| names.split(' '))
                .any(|full| full.starts_with(name))
            {
                // One of those cut short, as getopt takes it.
                return Vec::new();
            } else {
                false
            };
            if takes_next && inline.is_none() {
                at += 1;
            }
            continue;
        }
        if arg.len() > 1 && arg.starts_with('-') {
            for (i, letter) in arg.char_indices().skip(1) {
                let behind = i + letter.len_utf8();
                let takes_value = if letter == how.given.0 {
                    by_option = true;
                    found.push(match behind == arg.len() {
                        true => (at, 0),
                        false => (at - 1, behind),
                    });
                    true
                } else if how.files.0.contains(letter) {
                    by_option = true;
                    true
                } else {
                    how.values.contains(letter)
                };
                if takes_value {
                    if behind == arg.len() {
                        at += 1;
                    }
                    break;
                }
                if how.joined.contains(letter) {
                    break;
                }
                if !how.flags.contains(letter) {
                    return Vec::new();
                }
            }
            continue;
        }
        operand = operand.or(Some(at - 1));
        if !how.anywhere {
            break;
        }
    }
    if !by_option && let Some(first) = operand {
        found.push((first, 0));
    }
    let mut out = vec![None; args.len()];
    for (k, start) in found {
        if let Some(text) = args.get(k).and_then(|arg| arg.get(start..)) {
            out[k] = (how.names)(text);
        }
    }
    out
}

/// The files a `sed` script names: what stands behind its `r`, `R`, `w`
/// and `W` commands and the `w` flag of an `s`, up to the end of the
/// line. The rest of a script is addresses, patterns and texts, which
/// name no file.
///
/// `None` for a script that runs a command (the `e` command, the `e` flag
/// of an `s`) or that is not read to its end here (a command this does
/// not know, a pattern that does not close): what it reads is not known,
/// and it is read as before, as text any path in which may be read.
fn sed_files(script: &str) -> Option<Vec<String>> {
    /// What stands behind the `close` that ends a pattern or a text; in
    /// a pattern (`brackets`) a `close` between `[` and `]` ends nothing.
    fn behind(text: &str, close: char, brackets: bool) -> Option<&str> {
        let mut rest = text.chars();
        while let Some(c) = rest.next() {
            if c == '\\' {
                rest.next();
            } else if c == close {
                return Some(rest.as_str());
            } else if c == '[' && brackets {
                // A `]` right behind the `[` or its `^` is one of the set.
                let set = rest.as_str();
                let mut inner = set.strip_prefix('^').unwrap_or(set).chars();
                inner.next()?;
                let inner = inner.as_str();
                rest = inner[inner.find(']')? + 1..].chars();
            }
        }
        None
    }
    /// The line `text` starts with, and what stands behind it.
    fn line(text: &str) -> (&str, &str) {
        text.split_once('\n').unwrap_or((text, ""))
    }
    let mut files = Vec::new();
    let mut rest = script;
    loop {
        // Addresses: numbers, `$`, steps, `/pattern/` and `\,pattern,`.
        loop {
            rest = rest.trim_start_matches(|c: char| {
                c.is_whitespace() || c.is_ascii_digit() || ";$,~+!".contains(c)
            });
            let mut chars = rest.chars();
            let close = match chars.next() {
                Some('/') => '/',
                Some('\\') => chars.next()?,
                _ => break,
            };
            rest = behind(chars.as_str(), close, true)?.trim_start_matches(['I', 'M']);
        }
        let mut chars = rest.chars();
        let Some(command) = chars.next() else {
            return Some(files);
        };
        rest = chars.as_str();
        match command {
            'r' | 'R' | 'w' | 'W' => {
                let (name, after) = line(rest);
                files.push(name.trim().to_string());
                rest = after;
            }
            // A text: its lines, each that ends with a backslash going on.
            'a' | 'i' | 'c' => loop {
                let (text, after) = line(rest);
                rest = after;
                if !text.ends_with('\\') {
                    break;
                }
            },
            '#' => rest = line(rest).1,
            // A label, up to what ends it.
            ':' | 'b' | 't' | 'T' | 'v' => {
                rest = rest
                    .trim_start_matches([' ', '\t'])
                    .trim_start_matches(|c: char| !c.is_whitespace() && c != ';' && c != '}');
            }
            'y' => {
                let close = chars.next()?;
                rest = behind(behind(chars.as_str(), close, false)?, close, false)?;
            }
            's' => {
                let close = chars.next()?;
                rest = behind(behind(chars.as_str(), close, true)?, close, false)?;
                // Its flags.
                loop {
                    let mut flags = rest.chars();
                    match flags.next() {
                        Some('w') => {
                            let (name, after) = line(flags.as_str());
                            files.push(name.trim().to_string());
                            rest = after;
                            break;
                        }
                        Some('e') => return None,
                        Some(flag) if flag.is_ascii_alphanumeric() => rest = flags.as_str(),
                        _ => break,
                    }
                }
            }
            '{' | '}' | '=' | 'd' | 'D' | 'g' | 'G' | 'h' | 'H' | 'l' | 'n' | 'N' | 'p' | 'P'
            | 'q' | 'Q' | 'x' | 'z' | 'F' => {}
            _ => return None,
        }
    }
}

/// Searchers that go into folders with `-r`, `-R` or `--recursive`.
const RECURSIVE_WITH_FLAG: &[&str] = &["grep", "egrep", "fgrep", "zgrep", "diff"];

/// Searchers that go into folders but skip hidden files unless told to
/// (`--hidden`, `-u`).
const SKIP_HIDDEN: &[&str] = &["rg", "ag"];

/// Interpreters whose `-c` / `-e` code may build a path from parts
/// (`os.path.join(home, '.ssh', 'id_rsa')`).
const INTERPRETERS: &[&str] = &[
    "perl",
    "ruby",
    "node",
    "nodejs",
    "deno",
    "bun",
    "php",
    "lua",
    "luajit",
    "Rscript",
    "julia",
    "tclsh",
    "pwsh",
    "osascript",
    "awk",
    "gawk",
    "mawk",
];

/// Shells whose `-c` string is a command.
const SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "ksh", "ash", "mksh", "fish"];

/// Words that start a compound command, before its first program.
const KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "do", "done", "while", "until", "{", "}", "!", "esac",
    "function", "coproc",
];

/// Programs that run the command after their options, and those options
/// that take a value (`sudo -u root …`, `timeout -s KILL 5 …`).
fn wrapper_options(base: &str) -> Option<&'static [&'static str]> {
    Some(match base {
        "env" => &["-u", "--unset", "-C", "--chdir", "-S", "--split-string"],
        "sudo" | "doas" => &[
            "-u",
            "-g",
            "-C",
            "-h",
            "-p",
            "-r",
            "-t",
            "-U",
            "-D",
            "--user",
            "--group",
            "--chdir",
            "--host",
            "--prompt",
            "--role",
            "--type",
            "--other-user",
            "--close-from",
        ],
        "nice" => &["-n", "--adjustment"],
        "ionice" => &["-c", "-n", "-p", "-P", "-u", "--class", "--classdata"],
        "timeout" => &["-s", "-k", "--signal", "--kill-after"],
        "stdbuf" => &["-i", "-o", "-e", "--input", "--output", "--error"],
        "exec" => &["-a"],
        "time" => &["-f", "-o", "--format", "--output"],
        "xargs" => &[
            "-a",
            "-I",
            "-n",
            "-P",
            "-d",
            "-E",
            "-e",
            "-s",
            "-L",
            "--arg-file",
            "--delimiter",
            "--max-args",
            "--max-procs",
            "--replace",
            "--eof",
            "--max-chars",
            "--max-lines",
            "--process-slot-var",
        ],
        "nohup" | "setsid" | "builtin" | "command" | "unbuffer" | "chronic" | "busybox" => &[],
        _ => return None,
    })
}

/// Which folders a program reads, besides the files it is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reads {
    /// Files only (a folder given to `cat` is an error, not a read).
    Files,
    /// Folders too, whatever they hold.
    Folders,
    /// Folders, but not their hidden files: a folder counts only when it
    /// is itself hidden or inside one (`rg KEY ~/.someapp`).
    HiddenFolders,
}

impl Reads {
    fn folder(self, names: &[String]) -> bool {
        match self {
            Reads::Files => false,
            Reads::Folders => true,
            Reads::HiddenFolders => names.iter().any(|n| n.starts_with('.') && n != ".."),
        }
    }
}

/// Where relative paths in a command start.
#[derive(Debug, Clone)]
enum Dir {
    /// This folder (absolute; a name may hold a glob), and whether a
    /// secret store may lie in it or under it at all (see
    /// `Stores::may_hold`). The same folder is the same `Dir` whatever
    /// the second says.
    At(String, bool),
    /// This folder or one under it, which of them not followed. It is a
    /// folder no secret store lies in or under ([`Stores::may_hold`]), so
    /// a name read there is none unless it leads out of the folder
    /// (`../x`) or is a store by itself (`.env`, outside the workspace).
    Under(String),
    /// The workspace, where exactly not known: a `.env` there is the
    /// owner's project.
    Workspace,
    /// A folder the shell computes (`cd "$X"`).
    Unknown,
    /// This path under a folder the shell computes, where it starts with
    /// a hidden name (`cd "$X" && cd .ssh`): were that folder a home,
    /// a store may lie here. Under any other name none does, and such a
    /// folder is [`Unknown`](Self::Unknown) like the one it lies in.
    Somewhere(String),
}

impl PartialEq for Dir {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Dir::At(a, _), Dir::At(b, _))
            | (Dir::Under(a), Dir::Under(b))
            | (Dir::Somewhere(a), Dir::Somewhere(b)) => a == b,
            (Dir::Workspace, Dir::Workspace) | (Dir::Unknown, Dir::Unknown) => true,
            _ => false,
        }
    }
}

impl Eq for Dir {}

impl std::hash::Hash for Dir {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        match self {
            Dir::At(path, _) => (0u8, path).hash(state),
            Dir::Workspace => 1u8.hash(state),
            Dir::Unknown => 2u8.hash(state),
            Dir::Under(path) => (3u8, path).hash(state),
            Dir::Somewhere(path) => (4u8, path).hash(state),
        }
    }
}

/// A path a word names, resolved as far as it can be.
#[derive(Debug, Clone)]
enum Target {
    Absolute(Vec<String>),
    /// Relative to a home folder (a command started there, or a script
    /// joining the parts).
    HomeRelative(Vec<String>),
    /// Relative to Oscar's home (`$OSCAR_HOME/…`).
    OscarRelative(Vec<String>),
    /// In a folder that is not known to be the workspace.
    Elsewhere(Vec<String>),
}

/// A command's read of a secret store, or its write of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoreRead {
    /// What it reads, in plain words.
    pub reason: String,
    /// The store is Oscar's own (its keys, sign-ins, vault): out of reach
    /// for tools, like the rest of Oscar's home, so refused outright.
    pub oscars_own: bool,
}

/// Why `command` reads a secret store, in plain words, or `None`.
/// `workdir` is where it starts (the `bash` tool's argument), if not the
/// workspace. `captured`: the text is the body of a substitution, so the
/// lines of every here-document in it are read as commands; anywhere else
/// those that `cat` or `tee` only prints are text (a file that is written
/// may name a key file without reading it).
pub(crate) fn store_read(
    guard: &PathGuard,
    command: &str,
    workdir: Option<&str>,
    captured: bool,
) -> Option<StoreRead> {
    let said = spelled(command, &[]);
    let dotglob = said.contains("dotglob") || said.contains("GLOBIGNORE");
    let stores = guard.stores(dotglob);
    if stores.is_empty() {
        return None;
    }
    let mut scan = Scan {
        guard,
        stores,
        home: guard
            .homes
            .first()
            .map(|h| h.to_string_lossy().trim_end_matches('/').to_string()),
        vars: Vec::new(),
        var_names: std::collections::HashSet::new(),
        vars_full: false,
        start: Vec::new(),
        own_only: false,
        gave_up: std::cell::Cell::new(false),
        captured,
        lookups: std::cell::Cell::new(0),
        limit: lookups_for(command.len()),
        scanned: std::collections::HashSet::new(),
        workspaces: guard
            .workspaces
            .iter()
            .map(|w| format!("/{}", path_segments(&w.to_string_lossy()).join("/")))
            .collect(),
        written: None,
        whole: spelled(command, &[]),
        options: true,
        widens: true,
        writes: false,
        guarded: std::cell::OnceCell::new(),
        named: std::cell::OnceCell::new(),
        held: std::cell::RefCell::new(std::collections::HashMap::new()),
        roots: std::cell::RefCell::new(std::collections::HashMap::new()),
        calls: std::collections::HashMap::new(),
        reads_texts: None,
    };
    let workspace = match guard.workspaces.first() {
        Some(w) => scan.at(&w.to_string_lossy()),
        None => Dir::Workspace,
    };
    let start = match workdir
        .map(str::trim)
        .filter(|w| !w.is_empty() && *w != ".")
    {
        Some(dir) => scan.chdir(&workspace, dir),
        None => workspace,
    };
    scan.start = vec![start.clone()];
    let found = scan.command(command, std::slice::from_ref(&start), 0);
    match found {
        // Something else was found first, or the line was not read to
        // its end: Oscar's own keys anywhere in it are refused all the
        // same. Looked for once more, passing over every other find;
        // and where the line is not followed, in the words that name
        // one as they stand ([`oscars_own_named`]).
        Some(read) if !read.oscars_own => {
            scan.own_only = true;
            scan.scanned.clear();
            scan.lookups.set(0);
            scan.command(command, &[start], 0)
                .filter(|again| again.oscars_own)
                .or_else(|| {
                    scan.gave_up
                        .get()
                        .then(|| oscars_own_named(guard, command, workdir))
                        .flatten()
                })
                .or(Some(read))
        }
        found => found,
    }
}

struct Scan<'g> {
    guard: &'g PathGuard,
    stores: Stores,
    /// What `~` means.
    home: Option<String>,
    /// Variables the command sets (`F=…`, `export F=…`, `for F in …`),
    /// their names, and whether there were more than are kept.
    vars: Vec<(String, String)>,
    var_names: std::collections::HashSet<String>,
    vars_full: bool,
    /// The folder the command being evaluated starts in (the workspace,
    /// or the `workdir` of the call): where what it unpacks in place goes
    /// (see [`written_by`](Self::written_by)).
    start: Vec<Dir>,
    /// Only what is Oscar's own is looked for (see [`store_read`]): any
    /// other find is passed over, and what the line is not followed for
    /// does not end the search.
    own_only: bool,
    /// The line was not read to its end (too many folders, too deep,
    /// too many variables).
    gave_up: std::cell::Cell<bool>,
    /// The text being read is the body of a substitution, or inside one:
    /// the lines of every here-document in it are read as commands.
    captured: bool,
    /// The paths looked up so far, and how many may be (see
    /// [`lookups_for`]).
    lookups: std::cell::Cell<u64>,
    limit: u64,
    /// The texts read so far (see [`command`](Self::command)): each by
    /// what it is, how deep it stands, and what was known where it was
    /// read. A text whose substitutions never close has each of its
    /// rests as a text inside it, and each of those has the same again:
    /// read once, not once for every way to reach it.
    scanned: std::collections::HashSet<(u64, usize, bool, u8, u64, usize)>,
    /// The workspaces, each written one way (see [`at`](Self::at)).
    workspaces: Vec<String>,
    /// The folders the command being judged stands in when it runs, for
    /// what it writes (see [`command`](Self::command)); `None`: any of
    /// the folders of the line.
    written: Option<Vec<Dir>>,
    /// The whole command being evaluated, as it is spelled (see
    /// [`spelled`]): what it sets for every shell it starts counts in
    /// the texts those run (`CDPATH`, `cdable_vars`).
    whole: String,
    /// An option of the command being judged is looked at as the name of
    /// a file (`curl -Tkey`): where the command stands when it runs.
    /// Off where a command whose folders are known is looked at once
    /// more in every folder of the line: there `-xf` is no file.
    options: bool,
    /// The folder each folder was widened to (see [`root_of`](Self::root_of)).
    roots: std::cell::RefCell<std::collections::HashMap<String, String>>,
    /// What the line calls each of its functions with: `"$@"` and `$1`
    /// in the function are those words.
    calls: std::collections::HashMap<String, Vec<Vec<String>>>,
    /// Whether the command reads a text into a variable (`read`,
    /// `mapfile`), once its whole text was looked through for that (see
    /// [`learn_texts`](Self::learn_texts)).
    reads_texts: Option<bool>,
    /// Folders are followed more widely where there are many (see
    /// [`widen`](Self::widen)).
    widens: bool,
    /// The folders are followed for the write guard ([`stood`]): one
    /// that guard keeps something in or under is followed by itself.
    writes: bool,
    guarded: std::cell::OnceCell<crate::paths::Guarded>,
    /// The folders the command names anywhere (see
    /// [`named_anywhere`](Self::named_anywhere)), found once.
    named: std::cell::OnceCell<Vec<Dir>>,
    /// Whether each folder asked about so far may hold something (see
    /// [`holds`](Self::holds)).
    held: std::cell::RefCell<std::collections::HashMap<String, bool>>,
}

/// Where the line starts, for [`stood`]: a folder of no machine, deep
/// enough that no row of `cd ..` a line has leads out of what is known
/// to be above it.
const START: &str =
    "/\u{1}s/\u{1}s/\u{1}s/\u{1}s/\u{1}s/\u{1}s/\u{1}s/\u{1}s/\u{1}s/\u{1}s/\u{1}s/\u{1}s";

/// The folders a line may stand in at each of its commands, as the write
/// guard names folders: written from the root, from the home (`~/.ssh`),
/// or from wherever the line started (`.ssh`, `build/out`). Where the
/// line stands at its start, and above that, is not among them: nothing
/// is known of that folder.
#[derive(Debug, Default)]
pub(crate) struct Stood {
    /// For each command of the line, in order: where it runs, where its
    /// redirects are opened, and where a redirect with no program behind
    /// it is.
    ///
    /// The name of a folder is kept once, however many commands stand in
    /// it, and so is a list of them that commands one after the other
    /// share.
    pub commands: Vec<[Rc<[Rc<str>]>; 3]>,
    /// Where the line stands in the end.
    pub last: Rc<[Rc<str>]>,
}

/// [`Stood`] for the line `command`, read as `placing` has it; `None`
/// where it may stand in more folders than are followed.
pub(crate) fn stood(guard: &PathGuard, command: &str, placing: &crate::Placing) -> Option<Stood> {
    let home = guard
        .homes
        .first()
        .map(|h| h.to_string_lossy().trim_end_matches('/').to_string())
        .unwrap_or_else(|| "/root".to_string());
    let mut scan = Scan {
        guard,
        stores: guard.stores(false),
        home: Some(home.clone()),
        vars: Vec::new(),
        var_names: std::collections::HashSet::new(),
        vars_full: false,
        start: Vec::new(),
        own_only: false,
        gave_up: std::cell::Cell::new(false),
        captured: false,
        lookups: std::cell::Cell::new(0),
        limit: lookups_for(command.len()),
        scanned: std::collections::HashSet::new(),
        workspaces: Vec::new(),
        written: None,
        whole: spelled(command, &[]),
        options: true,
        widens: true,
        writes: true,
        guarded: std::cell::OnceCell::new(),
        named: std::cell::OnceCell::new(),
        held: std::cell::RefCell::new(std::collections::HashMap::new()),
        roots: std::cell::RefCell::new(std::collections::HashMap::new()),
        calls: std::collections::HashMap::new(),
        reads_texts: None,
    };
    scan.learn(&placing.commands, &placing.bodies);
    // From a folder of no machine, for the names as they are written
    // from where the line starts (`.ssh`, `../.ssh`), and from the
    // workspace where the guard knows it: `cd ../../.. && cd
    // home/yuri/.ssh` leads to the folder it is.
    let mut start = vec![scan.at(START)];
    if let Some(workspace) = guard.workspaces.first() {
        start.push(scan.at(&workspace.to_string_lossy()));
    }
    let followed = scan.folders(command, &placing.commands, placing.moved_otherwise, &start)?;
    // A line that stands nowhere but where it started (`$CMD; echo x >
    // out`, `bash -c 'cd dir'; touch x`) is judged by its names as they
    // are written, like a line with no `cd` in it: the workspace it
    // started in is then no folder a name is put behind.
    let unmoved = followed.dirs.len() <= start.len();
    let named = |dir: &Dir| -> Option<String> {
        match dir {
            started if unmoved && start.get(1) == Some(started) => None,
            Dir::At(path, _) | Dir::Under(path) => match path.strip_prefix(START) {
                Some("") => None,
                Some(rest) if rest.starts_with('/') => Some(rest[1..].to_string()),
                // Many folders followed as one, from above where the
                // line started: nothing is known of that.
                _ if matches!(dir, Dir::Under(_)) && START.starts_with(path.as_str()) => None,
                // Beside or above where the line started: `..`, `../.ssh`.
                _ if path.starts_with("/\u{1}s") => {
                    let from: Vec<&str> = START.split('/').filter(|n| !n.is_empty()).collect();
                    let to: Vec<&str> = path.split('/').filter(|n| !n.is_empty()).collect();
                    let same = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
                    let mut name = vec![".."; from.len() - same];
                    name.extend(&to[same..]);
                    Some(name.join("/"))
                }
                _ => Some(match path.strip_prefix(home.as_str()) {
                    Some("") => "~".to_string(),
                    Some(rest) if rest.starts_with('/') => format!("~{rest}"),
                    _ => path.clone(),
                }),
            },
            Dir::Somewhere(path) => Some(path.clone()),
            Dir::Workspace | Dir::Unknown => None,
        }
    };
    // A folder deeper than a path may be is none this knows (see
    // `FOLDER_BYTES`): no folder of credentials lies there.
    let each: Vec<Option<Rc<str>>> = followed
        .dirs
        .iter()
        .map(|dir| {
            named(dir)
                .filter(|name| name.len() <= crate::FOLDER_BYTES)
                .map(Rc::from)
        })
        .collect();
    let all: Rc<[Rc<str>]> = each
        .iter()
        .enumerate()
        .filter(|(at, _)| !followed.foreign.get(*at).copied().unwrap_or(false))
        .filter_map(|(_, name)| name.clone())
        .collect();
    let none: Rc<[Rc<str>]> = Rc::from(Vec::new());
    // The list made last, and of which places: most commands stand where
    // the one in front of them stood.
    let mut made: Option<(Places, Rc<[Rc<str>]>)> = None;
    let mut names = |places: &Option<Places>| -> Rc<[Rc<str>]> {
        let Some(places) = places else {
            return all.clone();
        };
        if let Some((known, names)) = &made
            && known == places
        {
            return names.clone();
        }
        let names: Rc<[Rc<str>]> = places
            .iter()
            .filter_map(|place| each[place as usize].clone())
            .collect();
        made = Some((places.clone(), names.clone()));
        names
    };
    let mut commands: Vec<[Rc<[Rc<str>]>; 3]> = Vec::with_capacity(placing.commands.len());
    let mut next = 0usize;
    for index in 0..placing.commands.len() {
        while followed
            .wrote
            .get(next)
            .is_some_and(|wrote| wrote.index < index)
        {
            next += 1;
        }
        commands.push(
            match followed
                .wrote
                .get(next)
                .filter(|wrote| wrote.index == index)
            {
                Some(wrote) => [
                    names(&wrote.stands),
                    names(&wrote.redirected),
                    names(&wrote.bare),
                ],
                // A line with no `cd` in it stands where it started.
                None => [none.clone(), none.clone(), none.clone()],
            },
        );
    }
    let last = names(&followed.last);
    Some(Stood { commands, last })
}

impl Scan<'_> {
    /// The folder `path`, written one way however the command wrote it
    /// (`/w/a/..` is `/w`): the names [`path_segments`] makes of it, so a
    /// path read from it is the same path. With whether a secret store
    /// may lie in it at all (see [`Stores::may_hold`]): found once for
    /// the folder, and not once for every name read from it.
    fn at(&self, path: &str) -> Dir {
        // Deeper than a path may be (`cd a` a thousand times over): a
        // folder this does not know, and no longer one made and kept by
        // its ever longer name.
        if path.len() > crate::FOLDER_BYTES {
            crate::work(ROOTED_STEPS);
            return Dir::Unknown;
        }
        // A long path costs as much as it is long, to split and to hold
        // against every store.
        crate::work(ROOTED_STEPS + path.len() / 2);
        let names = path_segments(path);
        let path = format!("/{}", names.join("/"));
        if let Some(near) = self.held.borrow().get(&path) {
            return Dir::At(path, *near);
        }
        // Under a folder nothing may lie in or under, nothing may: a
        // row of `cd`s one into the other is not held against every
        // store for each (the write guard keeps a hidden name wherever
        // it stands, and a pattern may be any name).
        let under_nothing = path.rsplit_once('/').is_some_and(|(above, last)| {
            !above.is_empty()
                && !last.contains(['*', '?', '['])
                && !(self.writes && last.starts_with('.'))
                && self.held.borrow().get(above) == Some(&false)
        });
        let near = !under_nothing && self.holds(&names, &path);
        self.held.borrow_mut().insert(path.clone(), near);
        Dir::At(path, near)
    }

    /// Whether something that is looked for may lie in or under the
    /// folder `path` (its names `names`): a secret store, and for the
    /// write guard ([`stood`]) anything that guard keeps. Such a folder
    /// is followed by itself, however many there are.
    fn holds(&self, names: &[String], path: &str) -> bool {
        if !self.writes {
            return self.stores.may_hold(names);
        }
        // For the write guard: what that guard keeps (a hidden name
        // anywhere in the path is enough), and a name the shell works
        // out. Where the line starts, and above that: `.ssh` there, by
        // its name alone, is a folder of credentials to it (a command
        // may be started in a home folder). Not the secret stores: a
        // write to one is found by the search for those, and where they
        // may lie anywhere (under `/tmp`) every folder of a project there
        // was followed by itself, a thousand of them for a loop over
        // eight names.
        START.starts_with(path)
            || path.contains(['*', '?', '['])
            || self
                .guarded
                .get_or_init(|| self.guard.guarded())
                .may_guard(path)
    }

    /// The variables the commands of a line set, for the words that use
    /// them.
    fn learn(&mut self, commands: &[Placed], bodies: &[(usize, String)]) {
        for placed in commands {
            self.learn_vars(&placed.words);
            // One set behind the shell's own words, or a parenthesis
            // (`{ F=…`, `then F=…`, `(F=…`).
            let words = &placed.words[placed.start.min(placed.words.len())..];
            if let Some(first) = words.first()
                && (placed.start > 0 || first.starts_with('('))
            {
                let mut own = words.to_vec();
                own[0] = first.trim_start_matches('(').to_string();
                self.learn_vars(&own);
            }
        }
        // What the line calls each of its functions with (`run() { "$@";
        // }; run npm ci`): not a call the function makes of itself.
        let functions: std::collections::HashSet<&str> = commands
            .iter()
            .filter_map(|placed| placed.function.as_deref())
            .collect();
        if !functions.is_empty() {
            for placed in commands {
                let Some(at) = program_at(placed) else {
                    continue;
                };
                let name = base_name(&placed.words[at]);
                if !functions.contains(name.as_str()) || placed.function.as_deref() == Some(&*name)
                {
                    continue;
                }
                let calls = self.calls.entry(name).or_default();
                if calls.len() < 16 {
                    calls.push(placed.words[at + 1..].to_vec());
                }
            }
        }
        self.learn_texts(commands, bodies);
    }

    /// What a variable holds that the line reads from a text it shows:
    /// `read x <<EOF`, `read x <<< "…"`, `mapfile -t lines <<EOF`, a
    /// `read` in a loop the here-document is fed to (`while read l; do
    /// $l; done <<EOF`), and `x=$(cat <<EOF … EOF)`. Each line of the
    /// text is one thing the variable may hold (for `read a b`, a word
    /// each and the rest of the line).
    fn learn_texts(&mut self, commands: &[Placed], bodies: &[(usize, String)]) {
        // The text of the whole command is looked through once, however
        // many texts in it are read (each substitution is one).
        let reads = match self.reads_texts {
            Some(reads) => reads,
            None => {
                let whole = std::mem::take(&mut self.whole);
                for (name, body) in cat_texts(&whole) {
                    for line in text_lines(&body) {
                        self.remember(&name, line);
                    }
                    let joined = body.split_whitespace().collect::<Vec<_>>().join(" ");
                    if body.contains('\n') && joined.len() <= TEXT_LINE {
                        self.remember(&name, &joined);
                    }
                }
                let reads = whole.contains("read") || whole.contains("mapfile");
                self.whole = whole;
                self.reads_texts = Some(reads);
                reads
            }
        };
        if !reads {
            return;
        }
        // Fed to what closes a loop or a group: any `read` in the line
        // may be the one that reads it.
        let around: Vec<&str> = bodies
            .iter()
            .take(16)
            .filter(|(segment, _)| {
                commands
                    .iter()
                    .find(|placed| placed.segment == *segment)
                    .and_then(|placed| placed.words.first())
                    .is_some_and(|word| {
                        matches!(
                            word.trim_start_matches(')'),
                            "done" | "}" | "fi" | "esac" | ""
                        )
                    })
            })
            .map(|(_, body)| body.as_str())
            .collect();
        for placed in commands {
            let Some(at) = program_at(placed) else {
                continue;
            };
            let base = base_name(&placed.words[at]);
            let valued: &[&str] = match base.as_str() {
                "read" => &["-d", "-i", "-n", "-N", "-p", "-t", "-u"],
                "mapfile" | "readarray" => &["-d", "-n", "-O", "-s", "-u", "-C", "-c"],
                _ => continue,
            };
            let rest = &placed.words[at + 1..];
            let (plain, strings) = crate::here_strings(rest);
            let args = plain.unwrap_or_else(|| rest.to_vec());
            let mut names: Vec<&str> = Vec::new();
            let mut i = 0usize;
            while let Some(word) = args.get(i) {
                i += 1;
                if word.starts_with('-') {
                    i += usize::from(valued.contains(&word.as_str()));
                } else if assignment(&format!("{word}=")).is_some() {
                    names.push(word);
                }
            }
            if names.is_empty() {
                names.push(if base == "read" { "REPLY" } else { "MAPFILE" });
            }
            let mut texts: Vec<&str> = strings.iter().map(|(_, text)| text.as_str()).collect();
            texts.extend(
                bodies
                    .iter()
                    .filter(|(segment, _)| *segment == placed.segment)
                    .map(|(_, body)| body.as_str()),
            );
            if texts.is_empty() {
                texts.extend(around.iter().copied());
            }
            for text in texts {
                for line in text_lines(text) {
                    let words: Vec<&str> = line.split_whitespace().collect();
                    for (k, name) in names.iter().enumerate() {
                        let value = match (names.len(), k + 1 < names.len()) {
                            (1, _) => line.to_string(),
                            (_, true) => words.get(k).copied().unwrap_or("").to_string(),
                            (_, false) => words[k.min(words.len())..].join(" "),
                        };
                        self.remember(name, &value);
                    }
                }
            }
        }
    }

    /// The `cd`s, `pushd`s and `popd`s a program word the shell works
    /// out may be, by what the line shows of it: a variable the line
    /// sets (`x=cd; $x dir`, also to a whole command: `x="cd dir"; $x`,
    /// `read x <<EOF`), what a function of the line is called with
    /// (`run() { "$@"; }; run cd dir`), a word behind `:-`
    /// (`${Z:-cd}`), and letters of the name written out around what
    /// the shell puts in (`c${x}d`, `c?`, `{cd,}`, `"$(echo cd)"`). A
    /// word the line shows nothing of (`$CMD`, `"$@"` of a caller that
    /// is not in the line, `${HOOK:-true}`) is none of them: it moves
    /// the line no more than any program does.
    fn visible_moves(&self, placed: &Placed, word: &str, rest: &[String]) -> Vec<Cd> {
        let word = unescape(word);
        let word = word.trim_start_matches('(');
        let mut lists: Vec<Vec<String>> = Vec::new();
        let calls = || {
            placed
                .function
                .as_deref()
                .and_then(|name| self.calls.get(name))
                .map_or(&[][..], |calls| calls.as_slice())
        };
        let inner = word
            .strip_prefix("${")
            .and_then(|inner| inner.strip_suffix('}'))
            .or_else(|| word.strip_prefix('$'))
            .unwrap_or("");
        // The words behind it, with what the function is called with
        // where they are `$1`, `"$@"` and the like (`run() { $1 "$2"; }`).
        let behind = |given: &[String]| -> Vec<String> {
            rest.iter()
                .flat_map(|word| given_for(word, given).unwrap_or_else(|| vec![word.clone()]))
                .collect()
        };
        if matches!(inner, "@" | "*") {
            for given in calls().iter().filter(|given| !given.is_empty()) {
                lists.push(given.iter().cloned().chain(behind(given)).collect());
            }
        } else if let Ok(place @ 1..) = inner.parse::<usize>() {
            for given in calls() {
                if let Some(program) = given.get(place - 1) {
                    lists.push(
                        std::iter::once(program.clone())
                            .chain(behind(given))
                            .collect(),
                    );
                }
            }
        } else {
            // `${lines[0]}` is one of what `lines` holds.
            let plain = match inner.split_once('[') {
                Some((name, _)) if word.starts_with("${") => format!("${{{name}}}"),
                _ => word.to_string(),
            };
            for form in self.forms(&plain) {
                // What a variable holds is split into words: the first
                // is the program.
                let mut words: Vec<String> = match form == plain {
                    true => vec![form],
                    false => form.split_whitespace().map(str::to_string).collect(),
                };
                if words.is_empty() {
                    continue;
                }
                words.extend(rest.iter().cloned());
                lists.push(words);
            }
        }
        lists.truncate(MAX_VALUES);
        let mut out = Vec::new();
        for list in lists {
            let mut at = 0usize;
            while list
                .get(at)
                .is_some_and(|word| matches!(word.as_str(), "builtin" | "command"))
            {
                at += 1;
                while list.get(at).is_some_and(|word| word.starts_with('-')) {
                    at += 1;
                }
            }
            let Some(program) = list.get(at) else {
                continue;
            };
            let program = unescape(program);
            for name in MOVE_NAMES {
                if program == name || (worked_out(&program) && may_spell(&program, name)) {
                    out.push(Cd {
                        base: name.to_string(),
                        rest: list[at + 1..].to_vec(),
                        direct: false,
                    });
                }
            }
        }
        out
    }

    /// Whether a variable this command sets, declares or reads may be
    /// one that says where a `cd` leads (`CDPATH`, `HOME`, `OLDPWD`, the
    /// shell's list of folders, the option `cdable_vars`), under a name
    /// the shell works out with what the line shows of it (`x=PATH;
    /// export CD$x=…`, `declare -n r=CDPA${Z}TH`), or through another
    /// name for it (`declare -n r=CDPATH; r=…`). A name the line shows
    /// nothing of (`read "$1"`, `printf -v "$name"`, `local -n ref=$1`)
    /// is none of them.
    fn odd_names(&self, placed: &Placed) -> bool {
        let words = &placed.words;
        let place = |name: &str| {
            self.forms(name).iter().any(|form| {
                PLACE_NAMES
                    .iter()
                    .any(|place| form == place || (worked_out(form) && may_spell(form, place)))
            })
        };
        // The name in front of `=`, or of `[index]=`.
        let odd = |word: &str| {
            let name = match word.split_once('=') {
                Some((name, _)) => name,
                None => word,
            };
            let name = name.strip_suffix('+').unwrap_or(name);
            let name = name.split('[').next().unwrap_or(name);
            name.contains(['$', '`', '{', '*', '?']) && place(name)
        };
        let from = placed.start.min(words.len());
        let Some(at) = program_at(placed) else {
            // Assignments alone.
            return words[from..].iter().any(|word| odd(word));
        };
        if words[from..at].iter().any(|word| odd(word)) {
            return true;
        }
        let rest = &words[at + 1..];
        let base = base_name(&words[at]);
        match base.as_str() {
            "export" | "declare" | "typeset" | "local" | "readonly" | "read" | "mapfile"
            | "readarray" | "shopt" | "set" => {
                // Another name for one of them: what is set through it
                // is set there.
                let other_name = matches!(base.as_str(), "declare" | "typeset" | "local")
                    && rest
                        .iter()
                        .take_while(|word| word.starts_with('-'))
                        .any(|option| !option.starts_with("--") && option.contains('n'));
                rest.iter()
                    .filter(|word| !word.starts_with('-'))
                    .any(|word| {
                        odd(word)
                            || (other_name
                                && word
                                    .split_once('=')
                                    .is_some_and(|(_, target)| place(target)))
                    })
            }
            "printf" => rest
                .iter()
                .position(|word| word == "-v")
                .and_then(|v| rest.get(v + 1))
                .is_some_and(|word| odd(word)),
            _ => false,
        }
    }

    /// The command was not read to its end (see [`TOO_MANY_FOLDERS`]).
    fn too_many(&self) -> StoreRead {
        self.gave_up.set(true);
        StoreRead {
            reason: TOO_MANY_FOLDERS.to_string(),
            oscars_own: false,
        }
    }

    fn command(&mut self, command: &str, dirs: &[Dir], depth: u8) -> Option<StoreRead> {
        if depth > MAX_DEPTH {
            return None;
        }
        // The work for the command being evaluated is used up (see
        // `crate::work_for`): nothing more is read, the command itself
        // included, and it is dangerous as it stands.
        if crate::out_of_work() {
            return Some(too_much_work());
        }
        // More was read for the command being evaluated than may be (a
        // text of substitutions that never close has every rest of
        // itself as one, and each of those the same again): not read
        // further, and dangerous as it stands. The command itself is
        // read whatever that takes, as it always was: what may not take
        // more is what is read of the texts in it.
        let too_deep = || {
            Some(StoreRead {
                reason: crate::TOO_DEEP.to_string(),
                oscars_own: false,
            })
        };
        let first = depth == 0 && crate::whole_command(command);
        if !first && crate::read_for_stores(0) {
            self.gave_up.set(true);
            return too_deep();
        }
        let read_before = crate::spent();
        // The same text, as deep, in the same folders and with the same
        // variables known, was read before and read nothing.
        let key = {
            use std::hash::{Hash, Hasher};
            let mut text = std::collections::hash_map::DefaultHasher::new();
            command.hash(&mut text);
            let mut folders = std::collections::hash_map::DefaultHasher::new();
            dirs.hash(&mut folders);
            (
                text.finish(),
                command.len(),
                self.captured,
                depth,
                folders.finish(),
                self.vars.len(),
            )
        };
        if !self.scanned.insert(key) {
            return None;
        }
        let captured = self.captured;
        // What runs in substitutions is judged on its own (below); out here
        // it is a value the shell computes.
        let placing = crate::placed(&without_substitutions(command, captured), captured);
        let texts = placing.bodies;
        let segments = placing.commands;
        let redirects = placing.redirects;
        let bodies = crate::substituted(command, captured);
        // What reading this text took: where its substitutions stand,
        // its words, what the substitutions run.
        if crate::read_for_stores(crate::spent().saturating_sub(read_before)) && !first {
            self.gave_up.set(true);
            return too_deep();
        }
        // Variables first, then every folder the command may stand in,
        // followed from its first command to its last: a relative path
        // is judged in each of them.
        self.learn(&segments, &texts);
        // A file named through a variable, in a line with more variables
        // than are followed: not known which.
        if self.vars_full && command.contains('$') {
            self.gave_up.set(true);
            if !self.own_only {
                return Some(StoreRead {
                    reason: TOO_MANY_VARIABLES.to_string(),
                    oscars_own: false,
                });
            }
        }
        let followed = match self.folders(command, &segments, placing.moved_otherwise, dirs) {
            Some(followed) => followed,
            // Looking for Oscar's own only: in the folders the text
            // starts in, where the line is not followed further.
            // And in every folder the line names from the root or a home
            // (`cd ~/.oscar && cat credentials.env; cd a*; cd b*; …`).
            None if self.own_only => {
                self.gave_up.set(true);
                let mut dirs = dirs.to_vec();
                // Those one of Oscar's homes lies in, at or under: a
                // name in any other is none of Oscar's own.
                let homes: Vec<String> = self
                    .guard
                    .oscar_homes
                    .iter()
                    .map(|home| format!("/{}", path_segments(&home.to_string_lossy()).join("/")))
                    .collect();
                dirs.extend(self.named_anywhere().into_iter().filter(|dir| match dir {
                    Dir::At(path, _) => homes.iter().any(|home| {
                        let within = |inner: &str, outer: &str| {
                            inner == outer
                                || outer == "/"
                                || inner
                                    .strip_prefix(outer)
                                    .is_some_and(|rest| rest.starts_with('/'))
                        };
                        within(path, home) || within(home, path)
                    }),
                    _ => false,
                }));
                Followed {
                    dirs,
                    wrote: Vec::new(),
                    last: None,
                    foreign: Vec::new(),
                }
            }
            None => {
                self.gave_up.set(true);
                return Some(self.too_many());
            }
        };
        let Followed {
            dirs,
            wrote,
            last,
            foreign,
        } = followed;
        // The folders the line's own commands may stand in: not those
        // only the lines of a here-document stand in that another program
        // runs (`ssh host <<EOF … cd ~/.ssh … EOF; cat id_rsa` reads the
        // project's file). Those lines are judged in all of them.
        let own_dirs: Vec<Dir> = match foreign.is_empty() {
            true => Vec::new(),
            false => dirs
                .iter()
                .zip(&foreign)
                .filter(|(_, only)| !**only)
                .map(|(dir, _)| dir.clone())
                .collect(),
        };
        let line_dirs: &[Dir] = match foreign.is_empty() {
            true => &dirs,
            false => &own_dirs,
        };
        let piped_to_reader = segments.iter().any(|placed| xargs_reads(&placed.words));
        // The folders a command stands in when it runs, where the line
        // says them.
        let these = |places: &Places| -> Vec<Dir> {
            places
                .iter()
                .map(|place| dirs[place as usize].clone())
                .collect()
        };
        // A command is its words behind the shell's own: the header of a
        // function, the pattern of a `case` arm, `{` and `then` name no
        // file (`f() { cat key`, `case $x in a) cat key`).
        let own = |placed: &'_ Placed| -> std::ops::Range<usize> {
            placed.start.min(placed.words.len())..placed.words.len()
        };
        // First where each command stands when it runs, as the line says
        // it: what is found there is what the line reads, by its own
        // name. Then (below) in every folder of the line.
        let mut next = 0usize;
        for (index, placed) in segments.iter().enumerate() {
            while wrote.get(next).is_some_and(|wrote| wrote.index < index) {
                next += 1;
            }
            let wrote = wrote.get(next).filter(|wrote| wrote.index == index);
            let written: Option<Vec<Dir>> =
                wrote.and_then(|wrote| wrote.stands.as_ref()).map(these);
            // What its redirects write (`echo k=v >>
            // "$OSCAR_HOME/credentials.env"`).
            let redirected: Option<Vec<Dir>> =
                wrote.and_then(|wrote| wrote.redirected.as_ref()).map(these);
            for target in &placed.redirects {
                let found = self.check_written(target, redirected.as_deref().unwrap_or(line_dirs));
                if found.is_some() {
                    return found;
                }
            }
            // Those with no program, behind it.
            let alone: Option<Vec<Dir>> = wrote.and_then(|wrote| wrote.bare.as_ref()).map(these);
            for (target, _) in &placed.bare {
                let found = self.check_written(target, alone.as_deref().unwrap_or(line_dirs));
                if found.is_some() {
                    return found;
                }
            }
            let words = &placed.words[own(placed)];
            if words.is_empty() {
                continue;
            }
            if let Some(stands) = &written {
                let outer = std::mem::replace(&mut self.written, written.clone());
                let options = std::mem::replace(&mut self.options, true);
                let found = self.segment(words, stands, depth, piped_to_reader);
                self.written = outer;
                self.options = options;
                if found.is_some() {
                    return found;
                }
            }
        }
        for body in bodies {
            if body.trim().is_empty() || body.len() >= command.len() {
                continue;
            }
            // What it prints is used by the command around it.
            self.captured = true;
            let found = self.command(&body, &dirs, depth + 1);
            self.captured = captured;
            if let Some(why) = found {
                return Some(why);
            }
        }
        // In every folder of the line: the body of a function runs where
        // it is called, and a line this did not follow to its end stands
        // where this did not see.
        let mut next = 0usize;
        for (index, placed) in segments.iter().enumerate() {
            let words = &placed.words[own(placed)];
            if words.is_empty() {
                continue;
            }
            while wrote.get(next).is_some_and(|wrote| wrote.index < index) {
                next += 1;
            }
            let written: Option<Vec<Dir>> = wrote
                .get(next)
                .filter(|wrote| wrote.index == index)
                .and_then(|wrote| wrote.stands.as_ref())
                .map(these);
            // Its options were looked at where it stands, if that is
            // known.
            let options = std::mem::replace(&mut self.options, written.is_none());
            let outer = std::mem::replace(&mut self.written, written);
            let all = match placed.document {
                true => dirs.as_slice(),
                false => line_dirs,
            };
            let found = self.segment(words, all, depth, piped_to_reader);
            self.written = outer;
            self.options = options;
            if let Some(why) = found {
                return Some(why);
            }
        }
        // The redirects of a command with no program, at the end.
        let written = last.as_ref().map(these);
        for target in &redirects {
            if let Some(why) = self.check_written(target, written.as_deref().unwrap_or(line_dirs)) {
                return Some(why);
            }
        }
        None
    }

    /// Every folder the commands of a line may stand in, the ones it
    /// starts in (`start`) first; `None` for more than are followed (see
    /// [`MAX_DIRS`]).
    ///
    /// The line is followed from its first command to its last, as the
    /// shell runs it:
    ///
    /// - A `cd` that is followed by `&&` leaves the commands behind it in
    ///   the folder it names, and in no other: had it failed, they would
    ///   not run. Where the line stood before counts again from the next
    ///   `;`, new line, `||`, `|` or `&` on: there the `cd` may have
    ///   failed.
    /// - Any other `cd` leaves the line in either folder: one in a
    ///   pipeline, behind `||` or `!`, in the lines of a here-document, or
    ///   whose folder the shell works out.
    /// - `( … )` is a shell of its own: behind its `)` the line stands
    ///   where it stood in front of its `(`. The parentheses are the
    ///   shell's own, outside quotes (`placed`); the `)` after the
    ///   pattern of a `case` closes nothing.
    /// - `cd ..` leads to the folder above, by its name (`a/b/..` is `a`).
    /// - `popd` leads to where the line stood at one of the `pushd`s of
    ///   its shell ([`Folders::pushed`]), and `cd -` to where it stood
    ///   before the last `cd` that moved it ([`Folders::old`]), where
    ///   those are known.
    /// - A loop runs again from where its last turn left the line: its
    ///   commands are followed from there too, [`TURNS`] times over at
    ///   most, as long as that leads somewhere new.
    ///
    /// Where the line may stand in many folders at once ([`WIDE`]), the
    /// ones no secret store lies in or under are followed as one each
    /// ([`Dir::Under`]).
    ///
    /// Where the line does not say which shell a `cd` moves, or what
    /// closes what, every folder so far is one the line may stand in, as
    /// if each `cd` in front might or might not have run: a function of
    /// the line with a `cd` in it, `cd` given another meaning, `eval` and
    /// `source`, a program the shell works out (`$tool`), a `popd` or a
    /// `cd -` that leads where this does not know (no `pushd` in front
    /// of it, `pushd -n`, `pushd +1`, `OLDPWD` as the shell was started
    /// with), a `)` in a `case` that is no pattern this knows.
    ///
    /// Every folder found is kept, in the order found, and a name is
    /// judged in each of them whichever command reads it: the body of a
    /// function and of a loop runs later than it is written. Where each
    /// command stands when it runs is kept as well ([`Wrote`]), for what
    /// it writes and for the write guard ([`stood`]).
    fn folders(
        &self,
        command: &str,
        commands: &[Placed],
        moved_otherwise: bool,
        start: &[Dir],
    ) -> Option<Followed> {
        // What the line says, as the shell reads it: a name is the same
        // name with a quote or a backslash in it (`c''d`, `c\d`, `CDPA\TH`).
        let said = spelled(command, commands);
        // Most commands have no `cd` in them, and stand where they
        // started.
        // A program whose name the shell works out may be one, and a
        // variable whose name it works out may be `CDPATH`.
        let odd_program = commands
            .iter()
            .any(|placed| program_at(placed).is_some_and(|at| may_be_a_move(&placed.words, at)));
        let odd_names = commands.iter().any(|placed| self.odd_names(placed));
        if !said.contains("cd")
            && !said.contains("pushd")
            && !said.contains("popd")
            && !odd_program
            && !odd_names
        {
            return Some(Followed {
                dirs: start.to_vec(),
                wrote: Vec::new(),
                last: None,
                foreign: Vec::new(),
            });
        }
        let mut folders = Folders::new(start);
        // The shell's list of kept folders, set by name: not followed.
        // A name the shell works out may be that name, or `OLDPWD`.
        if said.contains("DIRSTACK") || odd_names {
            folders.pushed = None;
        }
        folders.odd_names = odd_names;
        folders.olds = !said.contains("OLDPWD") && !odd_names;
        // `cd -P`, `set -P`, `set -o physical`: `..` is the folder above
        // the one a link leads to, which this does not know.
        // An option of `set` the shell works out may be that one.
        folders.physical = said.contains("physical")
            || said
                .split(|c: char| c.is_whitespace() || c == ';')
                .any(|word| word == "-P" || (word.starts_with("-o") && word.contains("physical")))
                && said.contains("set ")
            || commands.iter().any(|placed| {
                program_at(placed).is_some_and(|at| {
                    base_name(&placed.words[at]) == "set"
                        && placed.words[at + 1..]
                            .iter()
                            .filter(|word| worked_out(word))
                            .any(|word| {
                                self.forms(word).iter().any(|form| {
                                    form != word
                                        && (form.contains("physical")
                                            || (form.starts_with('-') && form.contains('P')))
                                })
                            })
                })
            });
        (folders.clobbered, folders.clobbers) = clobbered(commands, in_background(&said));
        // `CDPATH` and `cdable_vars` hold for the shells the line starts
        // as well (`CDPATH=~ bash -c 'cd .ssh'`, `bash -O cdable_vars`).
        let whole = self.whole.clone();
        let names = |name: &str| said.contains(name) || whole.contains(name);
        let cdpath = match names("CDPATH") || odd_names {
            true => self.cdpath(odd_names),
            false => Vec::new(),
        };
        let cdable = names("cdable_vars") || odd_names;
        // `cd` given another meaning in a way the functions of the line
        // do not show (`BASH_ALIASES[cd]=…`, `\alias cd=…`, a header in a
        // quoted text, `cd ( ) { …`), or run when the line does not say
        // (`trap 'cd …' DEBUG`).
        let renamed = said.contains("alias")
            || said.contains("ALIASES")
            || said.contains("trap")
            || ["cd", "pushd", "popd"]
                .iter()
                .any(|name| redefined(&said, name));
        let followed = !moved_otherwise
            && !renamed
            && cdpath.is_empty()
            && !cdable
            && !commands.iter().any(|placed| {
                let unseen = unseen_move(placed);
                unseen == Unseen::Anywhere
                    || (placed.in_function
                        && (unseen != Unseen::No || !cds_of(placed, 0).is_empty()))
            });
        // The loops that are open: where each starts, and where the line
        // may have stood there.
        let mut open: Vec<(usize, Places)> = Vec::new();
        let mut again = 0usize;
        let marks = |placed: &Placed, mark: Mark| {
            placed
                .before
                .iter()
                .chain(&placed.after)
                .filter(|known| **known == mark)
                .count()
        };
        for (index, placed) in commands.iter().enumerate() {
            // The lines of a here-document end in front of this command,
            // or start with it: a loop that opens or ends here stands
            // where the line stands, not where those lines left what ran
            // them (`sh <<EOF`, `cd ~/.oscar`, `EOF`, `for i in 1 2; do cd
            // ~/.oscar > credentials.env; done` was a loop that started in
            // `~/.oscar` and led nowhere new: its second turn, which
            // opens the file there, was not followed).
            if followed {
                folders.lines_for(placed.document);
            }
            for _ in 0..marks(placed, Mark::Loop) {
                let mut stood = folders.cur.clone();
                stood.join(&folders.pending);
                open.push((index, stood));
            }
            // A loop that ends here runs again from where the line stands
            // now: its commands are followed from there too, a few times
            // over, as long as that leads the line somewhere new.
            for _ in 0..marks(placed, Mark::Done) {
                let Some((start, mut stood)) = open.pop() else {
                    continue;
                };
                // Up to the command in front of `done`, which this one is.
                for _ in 0..TURNS {
                    let mut next = stood.clone();
                    next.join(&folders.cur);
                    next.join(&folders.pending);
                    if next.len() == stood.len() || again > 8 * commands.len() + 256 {
                        break;
                    }
                    stood = next;
                    folders.cur = stood.clone();
                    folders.pending = Places::none();
                    folders.narrow = folders.boring;
                    folders.pending_narrow = false;
                    folders.old = Old::Unknown;
                    folders.old_pending = Old::Nowhere;
                    folders.again = true;
                    // Its header opens it once more.
                    folders.loops = folders.loops.saturating_sub(1);
                    folders.close_scope();
                    for (at, inside) in commands.iter().enumerate().take(index).skip(start) {
                        self.step(&mut folders, at, inside, followed, &cdpath, cdable);
                        again += 1;
                        self.lookups
                            .set(self.lookups.get() + std::mem::take(&mut folders.work));
                        if folders.dirs.len() > MAX_DIRS
                            || self.lookups.get() > self.limit
                            || folders.scattered
                            || crate::out_of_work()
                        {
                            return None;
                        }
                    }
                    folders.again = false;
                }
            }
            self.step(&mut folders, index, placed, followed, &cdpath, cdable);
            self.lookups
                .set(self.lookups.get() + std::mem::take(&mut folders.work));
            // Not followed further: too many folders, or the work a
            // command may take is used up (see `crate::work_for`).
            if folders.dirs.len() > MAX_DIRS
                || self.lookups.get() > self.limit
                || folders.scattered
                || crate::out_of_work()
            {
                return None;
            }
        }
        // Where the line stands in the end, where it says so.
        let last = (followed && folders.region.is_none() && folders.loops == 0).then(|| {
            let mut last = folders.cur.clone();
            last.join(&folders.pending);
            last
        });
        let foreign = match folders.foreign.iter().any(|only| *only) {
            true => {
                folders.foreign.resize(folders.dirs.len(), false);
                folders.foreign
            }
            false => Vec::new(),
        };
        Some(Followed {
            dirs: folders.dirs,
            wrote: folders.wrote,
            last,
            foreign,
        })
    }

    /// One simple command of the line [`folders`](Self::folders) follows,
    /// the `index`th. `followed`: the line says which shell each `cd`
    /// moves.
    fn step(
        &self,
        folders: &mut Folders,
        index: usize,
        placed: &Placed,
        followed: bool,
        cdpath: &[Dir],
        cdable: bool,
    ) {
        let words = &placed.words;
        if followed {
            folders.lines_for(placed.document);
        }
        let lines = folders.region.is_some();
        if !placed.after_and || lines {
            folders.settle();
        }
        // A parenthesis that may open or close a shell, and is none the
        // reader took for one: where the line stands is not what its
        // `cd`s say, in front of this command and behind it.
        let unsure = followed && !lines && placed.unsure;
        if unsure {
            folders.lose();
        }
        // The variables it sets are set for the commands that run in the
        // same shell, in the same branch, behind it (see
        // [`Folders::set`]). Not by the lines of a here-document, the
        // body of a function, or a command that may be passed over.
        folders.unscoped |= placed.unsure;
        if !placed.document {
            for mark in &placed.before {
                folders.scope(*mark);
            }
            if !placed.in_function && !placed.after_and && !placed.after_or && !placed.piped {
                let scope = folders.scopes.last().copied().unwrap_or(0);
                for name in set_by(placed) {
                    match folders.unscoped {
                        true => folders.set.retain(|(known, _)| *known != name),
                        false => folders.set.push((name, scope)),
                    }
                }
            }
        }
        if followed && !lines {
            for mark in &placed.before {
                folders.mark(*mark);
            }
            if placed.feeds {
                let here = folders.cur.clone();
                // Code or text where everything they feed takes them
                // for that.
                folders.fed_code = fed_code(placed) && (folders.fed.is_empty() || folders.fed_code);
                folders.fed.join(&here);
                folders.fed_own |= runs_its_lines(placed);
            }
        }
        // Where the line stands when this command runs: what it reads
        // and writes it reads and writes there, and a redirect is opened
        // there before the command runs (`cd /tmp > file` writes where
        // the line stood). The body of a function runs where it is
        // called: in any folder of the line. A loop followed again adds
        // where its later turns stand.
        let known = !placed.in_function;
        match folders.again {
            false => {
                let stands = known.then(|| folders.cur.clone());
                folders.wrote.push(Wrote {
                    index,
                    redirected: stands.clone(),
                    stands,
                    bare: None,
                });
            }
            true => {
                let at = folders.wrote.partition_point(|wrote| wrote.index < index);
                let cur = &folders.cur;
                if let Some(wrote) = folders.wrote.get_mut(at).filter(|w| w.index == index) {
                    for places in [&mut wrote.stands, &mut wrote.redirected]
                        .into_iter()
                        .flatten()
                    {
                        places.join(cur);
                    }
                }
            }
        }
        // `[[ a && cd x ]]`, `(( a && cd ))`: its words are no commands.
        let quiet = folders.quiet(words);
        // In lines that are code or text, a word the shell would work
        // out is no program of a shell.
        let unseen = match unseen_move(placed) {
            Unseen::Here if folders.region.as_ref().is_some_and(|lines| lines.code) => Unseen::No,
            unseen => unseen,
        };
        let cds = cds_of(placed, 0);
        match unseen {
            Unseen::No => {}
            Unseen::Here => {
                folders.lose();
                // It is `cd` where the line shows that it may be
                // (`c${x}d ~/.ssh`, `x=cd; $x ~/.ssh`, `builtin {cd,} gh`
                // with a `CDPATH`): where that `cd` leads is one more
                // folder the line may stand in. A word the line shows
                // nothing of (`$CMD`, `"$@"`) leads nowhere.
                if let Some(at) = program_at(placed).and_then(|at| odd_program(words, at)) {
                    for cd in self.visible_moves(placed, &words[at], &words[at + 1..]) {
                        self.go(folders, &cd, false, cdpath, cdable);
                    }
                }
            }
            Unseen::Later | Unseen::Anywhere => {
                folders.lose();
                folders.sure = false;
            }
        }
        for cd in cds {
            // A program worked out in a text that is read once more
            // (`eval "{cd,} x"`): what the line shows it may be.
            if !MOVE_NAMES.contains(&cd.base.as_str()) {
                for cd in self.visible_moves(placed, &cd.base, &cd.rest) {
                    self.go(folders, &cd, false, cdpath, cdable);
                }
                continue;
            }
            // In a function, `cd "$1"` leads where the line calls the
            // function with (`go() { cd "$1"; }; go src`): each of those
            // folders, where the line writes it out. Called with a word
            // the line shows nothing of (`go "$dir"`), or not called in
            // the line at all, it leads nowhere this follows: as before
            // 0.1.34, which followed no `cd` in a function.
            if let Some(function) = placed.function.as_deref()
                && cd.rest.iter().any(|word| names_given(word))
            {
                let calls = self
                    .calls
                    .get(function)
                    .map_or(&[][..], |calls| calls.as_slice());
                for given in calls {
                    let rest: Vec<String> = cd
                        .rest
                        .iter()
                        .flat_map(|word| with_given(word, given))
                        .collect();
                    let shown = rest.iter().all(|word| {
                        let behind = ["${HOME}", "$HOME", "${PWD}", "$PWD", "${OLDPWD}", "$OLDPWD"]
                            .iter()
                            .find_map(|known| word.strip_prefix(known))
                            .unwrap_or(word);
                        !behind.contains(['$', '`'])
                    });
                    if shown {
                        let cd = Cd {
                            base: cd.base.clone(),
                            rest,
                            direct: false,
                        };
                        self.go(folders, &cd, false, cdpath, cdable);
                    }
                }
                continue;
            }
            // From many folders: from fewer, each followed more widely.
            if self.widens && folders.narrow && folders.cur.len() > WIDE {
                self.widen(folders);
            }
            let sure = followed
                && !lines
                && !unsure
                && folders.sure
                && !quiet
                && folders.lists == 0
                && !placed.piped
                && !placed.after_or
                && cd.direct;
            self.go(folders, &cd, sure, cdpath, cdable);
        }
        // A redirect with no program behind it (`cd x && > file`) runs
        // where this command leaves the line, in the shell it runs in:
        // behind `&&` only where the command did what it was asked.
        if known && !placed.bare.is_empty() {
            let mut here = folders.cur.clone();
            if placed.bare.iter().any(|(_, after_and)| !after_and) {
                here.join(&folders.pending);
            }
            let at = folders.wrote.partition_point(|wrote| wrote.index < index);
            if let Some(wrote) = folders.wrote.get_mut(at).filter(|w| w.index == index) {
                match &mut wrote.bare {
                    Some(places) => places.join(&here),
                    None => wrote.bare = Some(here),
                }
            }
        }
        if followed && !lines {
            for mark in &placed.after {
                folders.mark(*mark);
            }
        }
        if !placed.document {
            for mark in &placed.after {
                folders.scope(*mark);
            }
        }
        if unsure {
            folders.lose();
        }
        // A redirect behind the `)` of a shell of its own is that
        // shell's, opened where the line stands outside it (`(cd a &&
        // make) > log`). One in front of the command is the command's
        // (`(cd a && > log make)`): the line does not say which, so in
        // either place.
        if placed.closes_behind_word {
            let at = folders.wrote.partition_point(|wrote| wrote.index < index);
            let cur = &folders.cur;
            if let Some(Wrote {
                redirected: Some(places),
                ..
            }) = folders.wrote.get_mut(at).filter(|w| w.index == index)
            {
                places.join(cur);
            }
        }
    }

    /// The `cd` (or `pushd`, `popd`) `cd` moves the line. `sure`: the
    /// commands behind it run only when it did, so they stand where it
    /// leads and nowhere else.
    fn go(&self, folders: &mut Folders, cd: &Cd, sure: bool, cdpath: &[Dir], cdable: bool) {
        let named = |word: &&String| !word.starts_with('-') || *word == "-";
        let target = cd.rest.iter().find(named);
        // `cd a b` moves nowhere, and the words of a list that read as
        // one are no `cd` (`cd x ]]`): one folder is named, or none. A
        // `)` by itself closes a shell and is no word of the command.
        let one = cd
            .rest
            .iter()
            .filter(named)
            .filter(|word| !word.trim_end_matches(')').is_empty())
            .count()
            <= 1;
        // The line may stand in many folders already: the ones it moves
        // to are followed as widely (see [`widen`](Self::widen)).
        // `~-` is where the line stood before, `~+` where it stands,
        // `~2` a folder `pushd` kept.
        let kept = |word: &str| kept_rest(word).is_some_and(str::is_empty);
        // `$PWD/x`, `$(pwd)/x` and `~+/x` are `x` from where the line
        // stands, a name like any other: not a folder the shell works
        // out (a row of `cd "$PWD/aN"` led on from every folder so far,
        // each time).
        let word = target.map(|target| {
            let word = clean_word(target);
            match self.var_names.contains("PWD") {
                true => word,
                false => from_where_it_stands(&word).unwrap_or(word),
            }
        });
        // Where the target leads, each form of it: `~+/x` is `x` from
        // where the line stands, `~-/x` and `~2/x` lie under a folder
        // the shell works out, and so does a word with more forms than
        // are followed.
        let forms: Option<Vec<String>> = word.as_deref().map(|word| self.forms(word));
        let held = word.as_deref().is_some_and(|word| {
            word.contains('$')
                && !word.contains(['`', '(', '{'])
                && forms
                    .as_ref()
                    .is_some_and(|forms| forms.iter().all(|form| !form.contains('$')))
                && !folders.clobbers
                && !folders
                    .clobbered
                    .iter()
                    .any(|name| names_variable(word, name))
                && self
                    .vars
                    .iter()
                    .all(|(name, _)| !names_variable(word, name) || folders.is_set(name))
        });
        // What stands behind a folder the shell works out, in the word
        // and in each form of it (`cd $OLDPWD/gh`, `cd ~-/gh`, and
        // `g=$OLDPWD/gh; cd $g`).
        let mut behind: Vec<String> = word
            .iter()
            .map(String::as_str)
            .chain(forms.iter().flatten().map(String::as_str))
            .filter_map(|form| after_variable(form).or_else(|| kept_rest(form)))
            .map(|rest| rest.trim_start_matches('/').to_string())
            .filter(|rest| !rest.is_empty())
            .collect();
        behind.sort_unstable();
        behind.dedup();
        behind.truncate(WIDE);
        let tos: Option<Vec<Result<Dir, String>>> = forms.map(|forms| {
            let many = forms.len() >= MAX_VALUES;
            let mut tos: Vec<Result<Dir, String>> = forms
                .into_iter()
                .map(|form| match kept_rest(&form) {
                    Some(_) => Ok(Dir::Unknown),
                    None => self.destination_of(form),
                })
                .collect();
            if tos.is_empty() || many {
                tos.push(Ok(Dir::Unknown));
            }
            tos
        });
        let wide = self.widens
            && folders.cur.len() * tos.as_ref().map_or(1, |tos| tos.len().max(1)) > WIDE;
        // A name for each of many folders (a loop over the folders of a
        // project, followed once more from where each turn may have left
        // the line): from fewer folders, each followed more widely.
        if wide && folders.narrow {
            self.widen(folders);
        }
        // `cd ""` moves nowhere: the line stands where it stood. (`pushd
        // ""` is refused by the shell, and keeps nothing.)
        if word.as_deref() == Some("") && one {
            return;
        }
        // `pushd -n dir` keeps the folder and moves nowhere.
        if cd.base == "pushd"
            && cd
                .rest
                .iter()
                .take_while(|word| word.starts_with('-') && *word != "-")
                .any(|option| option == "-n")
        {
            // What it keeps is a folder a later `popd` may lead to: one
            // of the folders of the line from here on.
            folders.pushed = None;
            for to in tos.clone().unwrap_or_default() {
                let dir = to.unwrap_or(Dir::Unknown);
                self.place(folders, dir, false);
            }
            return;
        }
        let back = match (cd.base.as_str(), word.as_deref()) {
            ("popd", _) | ("pushd", None) => true,
            (base, Some(word)) => {
                word == "-" || kept(word) || (base == "pushd" && word.starts_with('+'))
            }
            _ => false,
        };
        // `popd` leads back to where the line stood at one of the
        // `pushd`s of its shell, where all of those are known.
        if cd.base == "popd"
            && cd.rest.is_empty()
            && let Some(kept) = folders.pushed.clone().filter(|kept| !kept.is_empty())
        {
            self.back(folders, kept, sure);
            return;
        }
        // `cd -` leads back to where the line stood before the last `cd`
        // that moved it, where that is known.
        if cd.base == "cd"
            && word.as_deref() == Some("-")
            && one
            && folders.olds
            && let Old::Known(old) = folders.old.clone()
            && !old.is_empty()
        {
            self.back(folders, old, sure);
            return;
        }
        // A folder the line stood in before, which of them the shell
        // knows: any so far, or one this did not see.
        if back {
            folders.lose();
            let unknown = self.place(folders, Dir::Unknown, false);
            folders.cur.add(&[unknown]);
            // `OLDPWD=dir; cd -`: where the line says that is, too.
            if word.as_deref() == Some("-") && !folders.olds {
                let from: Vec<u32> = folders.cur.iter().collect();
                folders.work += from.len() as u64;
                let mut found = Vec::new();
                for to in self.destinations("$OLDPWD") {
                    match to {
                        Ok(dir) => found.push(dir),
                        Err(name) => {
                            for at in &from {
                                let dir = folders.dirs[*at as usize].clone();
                                self.below_all(&dir, &name, &mut found);
                            }
                        }
                    }
                }
                // Under a name the shell works out (`export OLD$x=dir`):
                // any folder the line names.
                if folders.odd_names {
                    found.extend(self.named_anywhere());
                }
                for dir in found {
                    let at = self.place(folders, dir, false);
                    folders.cur.add(&[at]);
                }
            }
            return;
        }
        let mut moved: Vec<u32> = Vec::new();
        // The folder is written out: no variable, no list of names.
        let mut plain = !self.vars.iter().any(|(name, _)| name == "HOME");
        match target {
            None => {
                let home = self
                    .home
                    .as_deref()
                    .map_or(Dir::Unknown, |home| self.at(home));
                moved.push(self.place(folders, home, wide));
                // `HOME=~/.config cd`: where the line says home is.
                for (_, value) in self.vars.iter().filter(|(name, _)| name == "HOME") {
                    let dir = self.destination(value).unwrap_or(Dir::Unknown);
                    moved.push(self.place(folders, dir, wide));
                }
                // `export HO$x=~/.config; cd`: any folder the line names.
                if folders.odd_names {
                    for dir in self.named_anywhere() {
                        moved.push(self.place(folders, dir, wide));
                    }
                }
            }
            Some(target) => {
                // A variable the line sets for this command, to folders
                // that are written out, is one of those (`for d in api
                // web; do cd "$d" && make && cd ..; done`).
                plain &= (held
                    && tos
                        .as_ref()
                        .is_some_and(|tos| tos.iter().all(|to| !matches!(to, Ok(Dir::Unknown)))))
                    || !word
                        .as_deref()
                        .is_some_and(|word| word.contains(['$', '`', '{']));
                // A variable that may not be set here, or not to that:
                // a folder the shell works out (`(d=src); cd $d` goes
                // home).
                let names = names_variable;
                // One the line sets, but not for this command (only
                // further on, in a shell of its own that has ended, in a
                // branch that may not have run), is not set here, or not
                // to that: `cd $d` is `cd` then, which goes home, unless
                // what started the line set it.
                let changed = word.as_deref().is_some_and(|word| {
                    folders.clobbered.iter().any(|name| names(word, name))
                        || (folders.clobbers && word.contains('$'))
                });
                if changed
                    || word.as_deref().is_some_and(|word| {
                        self.vars
                            .iter()
                            .any(|(name, _)| names(word, name) && !folders.is_set(name))
                    })
                {
                    // What it holds may be any folder the line names.
                    if changed {
                        for dir in self.named_anywhere() {
                            moved.push(self.place(folders, dir, false));
                        }
                    }
                    moved.push(self.place(folders, Dir::Unknown, false));
                    if let Some(home) = self.home.as_deref() {
                        let home = self.at(home);
                        moved.push(self.place(folders, home, wide));
                    }
                }
                let _ = target;
                // The folders the names lead to, from each folder the
                // command may stand in.
                let mut found: Vec<Dir> = Vec::new();
                for to in tos.clone().unwrap_or_default() {
                    match to {
                        // The same folder wherever the command stands.
                        Ok(dir) => moved.push(self.place(folders, dir, wide)),
                        // One from each folder it may stand in: that many
                        // paths are made, and count as looked up.
                        Err(name) => {
                            // With `CDPATH` set to what this does not
                            // know, in any folder the line stood in.
                            let from: Vec<u32> =
                                match cdpath.iter().any(|dir| matches!(dir, Dir::Unknown)) {
                                    true => folders.all().iter().collect(),
                                    false => folders.cur.iter().collect(),
                                };
                            folders.work += from.len() as u64;
                            // A name that leads no further up stays
                            // under the folder everything is followed
                            // under: the same one, for every such name.
                            let down = !name.split('/').any(|part| part == "..");
                            // And under a folder nothing may lie in or
                            // under, where many are followed, a plain
                            // name leads to another such folder: under
                            // the same root, with no path made for it.
                            let plain_name =
                                down && !name.split('/').any(|part| part.starts_with('.'));
                            for at in from {
                                // The work a command may take is used
                                // up: `folders` ends it.
                                if crate::out_of_work() {
                                    break;
                                }
                                if down && matches!(folders.dirs[at as usize], Dir::Under(_)) {
                                    moved.push(at);
                                    continue;
                                }
                                if wide
                                    && plain_name
                                    && let Dir::At(path, false) = &folders.dirs[at as usize]
                                {
                                    let root = self.root_of(path);
                                    moved.push(self.place(folders, Dir::Under(root), false));
                                    continue;
                                }
                                let dir = folders.dirs[at as usize].clone();
                                self.below_all(&dir, &name, &mut found);
                            }
                            // `CDPATH`: the name is looked for in those
                            // folders too.
                            for entry in cdpath {
                                self.below_all(entry, &name, &mut found);
                            }
                            // `shopt -s cdable_vars`: a name that is no
                            // folder is a variable that holds one.
                            if cdable {
                                for (_, value) in
                                    self.vars.iter().filter(|(known, _)| *known == name)
                                {
                                    found.push(self.destination(value).unwrap_or(Dir::Unknown));
                                    // `g=$OLDPWD/gh; cd g`: what stands
                                    // behind a folder the shell works
                                    // out, as for `cd $g`.
                                    if let Some(rest) = after_variable(value)
                                        .or_else(|| kept_rest(value))
                                        .map(|rest| rest.trim_start_matches('/'))
                                        .filter(|rest| !rest.is_empty())
                                        && behind.len() < WIDE
                                        && !behind.iter().any(|known| known == rest)
                                    {
                                        behind.push(rest.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                // Many names from many folders (a loop over the folders
                // of a project, followed again from where each turn may
                // have left the line, one folder further up each time):
                // the folders no store lies in or under are too many to
                // follow one by one, and count as one this does not
                // know. One a store may lie in is followed by itself.
                // (What each may hold is found here: a folder made by
                // its name has not been asked yet.)
                if wide {
                    for dir in found.iter_mut() {
                        if let Dir::At(path, _) = dir {
                            *dir = self.at(path);
                        }
                    }
                }
                let scattered = wide && {
                    let mut roots = std::collections::HashSet::new();
                    for dir in &found {
                        if let Dir::At(path, false) = dir {
                            roots.insert(self.root_of(path));
                        }
                    }
                    roots.len() > WIDE
                };
                if scattered && self.writes {
                    // For the write guard, which goes by the names of
                    // the folders: the line is not followed.
                    folders.scattered = true;
                    return;
                }
                if scattered {
                    moved.push(self.place(folders, Dir::Unknown, false));
                }
                for dir in found {
                    if scattered && matches!(dir, Dir::At(_, false)) {
                        continue;
                    }
                    moved.push(self.place(folders, dir, wide));
                }
                // A variable behind the start of a path may be empty
                // (`cd ~/.ssh/$sub` is `cd ~/.ssh/` then).
                if let Some(word) = word.as_deref()
                    && let Some(emptied) = without_variables(word)
                {
                    for to in self.destinations(&emptied) {
                        match to {
                            Ok(dir) => moved.push(self.place(folders, dir, wide)),
                            Err(name) => {
                                let from: Vec<u32> = folders.cur.iter().collect();
                                folders.work += from.len() as u64;
                                let mut found = Vec::new();
                                for at in from {
                                    let dir = folders.dirs[at as usize].clone();
                                    self.below_all(&dir, &name, &mut found);
                                }
                                for dir in found {
                                    moved.push(self.place(folders, dir, wide));
                                }
                            }
                        }
                    }
                }
            }
        }
        moved.sort_unstable();
        moved.dedup();
        // A folder the shell works out may be any the line stood in
        // before (`cd "$OLDPWD"`, `d=$PWD; …; cd "$d"`, `cd
        // "${DIRSTACK[1]}"`), as behind `cd -`. And with `-P` the shell
        // follows links: where `cd -P link` and `cd -P ..` lead is not
        // what the names say.
        let physical = folders.physical
            || cd
                .rest
                .iter()
                .take_while(|word| word.starts_with('-'))
                .any(|option| {
                    option.len() > 1 && !option.starts_with("--") && option.contains('P')
                });
        let computed = moved
            .iter()
            .any(|at| matches!(folders.dirs[*at as usize], Dir::Unknown));
        if computed || physical {
            if cd.base == "pushd" {
                folders.pushed = None;
            }
            folders.lose();
            let unknown = self.place(folders, Dir::Unknown, false);
            folders.cur.add(&[unknown]);
            for at in moved {
                folders.cur.add(&[at]);
            }
            // A name behind what the shell works out (`cd $OLDPWD/gh`,
            // `cd ~-/gh`): under any of those folders. Only where
            // something may lie: from a folder that may hold a store, to
            // one that may. Any other is a folder this does not know,
            // which the line stands in already (`cd "$ROOT/api"; … cd
            // "$ROOT/web"; …` makes no folder for each of those under
            // each other).
            if !behind.is_empty() {
                let from: Vec<u32> = folders
                    .cur
                    .iter()
                    .filter(|at| matches!(folders.dirs[*at as usize], Dir::At(_, true)))
                    .collect();
                folders.work += (from.len() * behind.len()) as u64;
                crate::work(PATH_STEPS * from.len() * behind.len());
                let mut found = Vec::new();
                for at in from {
                    let dir = folders.dirs[at as usize].clone();
                    for rest in &behind {
                        self.below_all(&dir, rest, &mut found);
                    }
                }
                for dir in found {
                    let dir = match dir {
                        Dir::At(path, _) => self.at(&path),
                        other => other,
                    };
                    if matches!(dir, Dir::At(_, false)) {
                        continue;
                    }
                    let at = self.place(folders, dir, false);
                    folders.cur.add(&[at]);
                }
            }
            folders.narrow = folders.boring;
            return;
        }
        let narrow = moved
            .iter()
            .any(|at| matches!(folders.dirs[*at as usize], Dir::At(_, false)));
        // `pushd folder` keeps where the line stands, for `popd`. Any
        // other `pushd` keeps what this does not follow (`pushd -n`).
        if cd.base == "pushd" {
            match (&mut folders.pushed, one && cd.rest.len() == 1) {
                (Some(kept), true) => kept.join(&folders.cur),
                _ => folders.pushed = None,
            }
        }
        if sure && plain && one {
            let before = std::mem::replace(&mut folders.cur, Places::These(moved));
            folders.pending.join(&before);
            folders.pending_narrow |= folders.narrow;
            folders.narrow = narrow;
            folders.moved_from(before, true);
        } else {
            let before = folders.cur.clone();
            folders.cur.add(&moved);
            folders.narrow |= narrow;
            folders.moved_from(before, false);
        }
    }

    /// The line moves back to one of the folders `to`, which it stood in
    /// before (`popd`, `cd -`). `sure`: as in [`go`](Self::go).
    fn back(&self, folders: &mut Folders, to: Places, sure: bool) {
        match sure {
            true => {
                let before = std::mem::replace(&mut folders.cur, to);
                folders.pending.join(&before);
                folders.pending_narrow |= folders.narrow;
                folders.narrow = folders.boring;
                folders.moved_from(before, true);
            }
            false => {
                let before = folders.cur.clone();
                folders.cur.join(&to);
                folders.narrow |= folders.boring;
                folders.moved_from(before, false);
            }
        }
    }

    /// Where `dir` stands in the list of the folders so far, put at its
    /// end when it is new: what a new folder may hold is found now, once.
    /// `wide`: a folder no secret store lies in or under is followed as
    /// its [`root`](Self::root_of), with everything under that.
    fn place(&self, folders: &mut Folders, dir: Dir, wide: bool) -> u32 {
        let before = folders.dirs.len();
        let at = self.placed(folders, dir, wide);
        folders.stands_in(at, folders.dirs.len() > before);
        at
    }

    fn placed(&self, folders: &mut Folders, dir: Dir, wide: bool) -> u32 {
        if let Some(at) = folders.known.get(&dir)
            && !(wide && matches!(folders.dirs[*at as usize], Dir::At(_, false)))
        {
            return *at;
        }
        let dir = match dir {
            Dir::At(path, _) => self.at(&path),
            other => other,
        };
        let dir = match dir {
            Dir::At(path, false) if wide => Dir::Under(self.root_of(&path)),
            other => other,
        };
        if let Some(at) = folders.known.get(&dir) {
            return *at;
        }
        let at = folders.dirs.len() as u32;
        folders.boring |= matches!(dir, Dir::At(_, false));
        folders.known.insert(dir.clone(), at);
        folders.dirs.push(dir);
        at
    }

    /// The folders the line may stand in are many ([`WIDE`]): each one no
    /// secret store lies in or under is followed as its
    /// [`root`](Self::root_of) from here on, with everything under that.
    /// Not one that is its own root and the only folder under it: as one
    /// folder it is no more to follow than as all of them.
    fn widen(&self, folders: &mut Folders) {
        let cur: Vec<u32> = folders.cur.iter().collect();
        folders.work += cur.len() as u64;
        let roots: Vec<Option<String>> = cur
            .iter()
            .map(|at| match &folders.dirs[*at as usize] {
                Dir::At(path, false) => Some(self.root_of(path)),
                _ => None,
            })
            .collect();
        let mut under: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for root in roots.iter().flatten() {
            *under.entry(root.as_str()).or_default() += 1;
        }
        let alone: Vec<bool> = cur
            .iter()
            .zip(&roots)
            .map(|(at, root)| match (&folders.dirs[*at as usize], root) {
                (Dir::At(path, _), Some(root)) => path == root && under[root.as_str()] == 1,
                _ => true,
            })
            .collect();
        let mut wide = Vec::with_capacity(cur.len());
        for ((at, root), alone) in cur.into_iter().zip(roots.iter()).zip(alone) {
            wide.push(match root {
                Some(root) if !alone => self.place(folders, Dir::Under(root.clone()), false),
                _ => at,
            });
        }
        wide.sort_unstable();
        wide.dedup();
        folders.cur = Places::These(wide);
        folders.narrow = false;
    }

    /// The folder furthest up from `path` (one no secret store lies in or
    /// under) that is such a folder too, and holds no workspace it is not
    /// itself: a workspace, a project in a home, `/srv/app`.
    fn root_of(&self, path: &str) -> String {
        if let Some(root) = self.roots.borrow().get(path) {
            return root.clone();
        }
        // Up to a folder whose root is known already: a row of `cd`s one
        // into the other went all the way up for each of its folders,
        // and held every folder on the way against every store.
        let mut climbed: Vec<&str> = Vec::new();
        let mut root = path;
        let found = loop {
            if let Some(known) = self.roots.borrow().get(root) {
                break known.clone();
            }
            climbed.push(root);
            if self.workspaces.iter().any(|workspace| workspace == root) {
                break root.to_string();
            }
            let above = parent(root);
            let holds = match self.at(above) {
                Dir::At(_, near) => near,
                _ => true,
            };
            if above == root || holds {
                break root.to_string();
            }
            root = above;
        };
        let mut roots = self.roots.borrow_mut();
        for folder in climbed {
            roots.insert(folder.to_string(), found.clone());
        }
        found
    }

    /// The folders `CDPATH` names, when the command sets it: `cd name`
    /// looks for `name` in each of them.
    fn cdpath(&self, unknown: bool) -> Vec<Dir> {
        let mut out: Vec<Dir> = Vec::new();
        // Set under a name the shell works out: any folder, with what
        // the line says it is.
        if unknown {
            out.push(Dir::Unknown);
            out.extend(self.named_anywhere());
        }
        for (name, value) in &self.vars {
            if name == "CDPATH" {
                out.extend(
                    value
                        .split(':')
                        .map(|entry| self.destination(entry).unwrap_or(Dir::Unknown)),
                );
            }
        }
        if out.is_empty() {
            out.push(Dir::Unknown);
            // Set in a way this does not follow (`printf -v CDPATH`,
            // `export $x=…`): any folder the line names may be in it.
            out.extend(self.named_anywhere());
        }
        out
    }

    /// Every folder the line names from the root or from a home, wherever
    /// in it: what a variable may hold that is set in a way this does not
    /// follow (`read d <<< ~/.ssh`, `printf -v d %s ~/.ssh`, `eval
    /// 'd=~/.ssh'`). A few dozen at most. The files an `ssh` signs in with
    /// are none of them (see [`without_ssh_files`]).
    fn named_anywhere(&self) -> Vec<Dir> {
        self.named.get_or_init(|| self.names_anywhere()).clone()
    }

    fn names_anywhere(&self) -> Vec<Dir> {
        // A key to sign in with is a file, and no folder to stand in.
        without_ssh_files(&self.whole)
            .split(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        ';' | '=' | ':' | '(' | ')' | '<' | '>' | '&' | '|' | '`' | '{' | '}'
                    )
            })
            // From where a path from the root or a home starts in the
            // word (`/../$HOME/.ssh`, `d/\/tmp/$HOME/.ssh`).
            .filter_map(|word| {
                let from = ["$HOME", "~/"]
                    .iter()
                    .filter_map(|start| word.find(start))
                    .min()
                    .or_else(|| word.starts_with(['/', '~']).then_some(0))?;
                Some(&word[from..])
            })
            .take(64)
            .filter_map(|word| self.destination(word).ok())
            .flat_map(|dir| {
                // And the folder above it (`d=~/.ssh/x; d=${d%/*}`).
                let above = match &dir {
                    Dir::At(path, _) if parent(path) != path.as_str() => {
                        Some(self.at(parent(path)))
                    }
                    _ => None,
                };
                std::iter::once(dir).chain(above)
            })
            .collect()
    }

    /// One simple command. `piped_to_reader`: the command line hands names
    /// to a reader through `xargs`, so names count wherever they appear.
    fn segment(
        &mut self,
        words: &[String],
        dirs: &[Dir],
        depth: u8,
        piped_to_reader: bool,
    ) -> Option<StoreRead> {
        // See `command`: nothing more is read.
        if crate::out_of_work() {
            return Some(too_much_work());
        }
        crate::work(crate::COMMAND_STEPS);
        // Input redirection reads, whatever the program.
        for (i, word) in words.iter().enumerate() {
            if let Some(target) = input_redirect(word) {
                let target = if target.is_empty() {
                    words.get(i + 1).map(String::as_str).unwrap_or("")
                } else {
                    target
                };
                if let Some(why) = self.check(target, dirs, Reads::Files, false) {
                    return Some(why);
                }
            }
        }
        let mut dirs = std::borrow::Cow::Borrowed(dirs);
        let mut i = first_program(words)?;
        // Wrappers: the program they run is what reads.
        loop {
            let base = base_name(&words[i]);
            match base.as_str() {
                "su" => return self.su(&words[i + 1..], &dirs, depth),
                "watch" => {
                    let rest: Vec<&str> = words[i + 1..]
                        .iter()
                        .skip_while(|w| w.starts_with('-'))
                        .map(String::as_str)
                        .collect();
                    return self.command(&rest.join(" "), &dirs, depth + 1);
                }
                "command" if words[i + 1..].iter().any(|a| a == "-v" || a == "-V") => {
                    return None;
                }
                _ => {}
            }
            let Some(options) = wrapper_options(&base) else {
                break;
            };
            let mut j = i + 1;
            let mut positional = usize::from(base == "timeout");
            while j < words.len() {
                let arg = &words[j];
                if arg == "--" {
                    j += 1;
                    break;
                }
                if matches!(base.as_str(), "env" | "sudo" | "doas") && is_assignment(arg) {
                    j += 1;
                    continue;
                }
                if arg.len() > 1 && arg.starts_with('-') {
                    let (option, inline) = split_option(arg, options);
                    let value = if options.contains(&option.as_str()) {
                        match inline {
                            Some(v) => Some(v),
                            None => {
                                j += 1;
                                words.get(j).cloned()
                            }
                        }
                    } else {
                        None
                    };
                    if let Some(value) = value {
                        match (base.as_str(), option.as_str()) {
                            ("env", "-C" | "--chdir") | ("sudo", "-D" | "--chdir") => {
                                let mut moved: Vec<Dir> = Vec::new();
                                for dir in dirs.iter() {
                                    self.chdir_all(dir, &value, &mut moved);
                                }
                                // A folder the shell works out (`env -C
                                // "$OLDPWD"`) may be any of the line's.
                                if moved.iter().any(|dir| matches!(dir, Dir::Unknown)) {
                                    moved.extend(dirs.iter().cloned());
                                }
                                dirs = std::borrow::Cow::Owned(moved);
                            }
                            ("env", "-S" | "--split-string") => {
                                let rest: Vec<&str> =
                                    words[j + 1..].iter().map(String::as_str).collect();
                                let line = format!("{value} {}", rest.join(" "));
                                return self.command(&line, &dirs, depth + 1);
                            }
                            ("xargs", "-a" | "--arg-file") => {
                                if let Some(why) = self.check(&value, &dirs, Reads::Files, false) {
                                    return Some(why);
                                }
                            }
                            _ => {}
                        }
                    }
                    j += 1;
                    continue;
                }
                if positional > 0 {
                    positional -= 1;
                    j += 1;
                    continue;
                }
                break;
            }
            if j >= words.len() {
                return None;
            }
            i = j;
        }
        let args = &words[i + 1..];
        // The parentheses of a shell of its own around a name are no
        // part of it (`(cd`, `ls)`).
        let program = {
            let named = words[i].trim_start_matches('(');
            &named[..named.len() - crate::unmatched_closes(named)]
        };
        // The header of a function this did not take for one (`(f() {
        // cat key; }; f)`): the command is what stands behind it.
        if let Some(name) = program.strip_suffix("()")
            && !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
        {
            return self.segment(&words[i + 1..], &dirs, depth, piped_to_reader);
        }
        let base = base_name(program);
        // A script in the program's place (a here-document's lines), also
        // one that reads as a path with a parenthesis of the script's on
        // it: named without that.
        if (is_code(program) || (is_code(&words[i]) && program.contains(['/', '~', '$'])))
            && let Some(why) = self.check(program, &dirs, Reads::Files, true)
        {
            return Some(why);
        }
        if SHELLS.contains(&base.as_str())
            && let Some(at) = args.iter().position(|a| {
                a == "-c" || (!a.starts_with("--") && a.starts_with('-') && a.contains('c'))
            })
        {
            let inner = args.get(at + 1)?;
            return self.command(inner, &dirs, depth + 1);
        }
        if base == "eval" {
            let line: Vec<&str> = args.iter().map(String::as_str).collect();
            return self.command(&line.join(" "), &dirs, depth + 1);
        }
        let execs = args
            .iter()
            .position(|a| matches!(a.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir"));
        if base == "find"
            && let Some(at) = execs
        {
            return self.find(args, at, &dirs, depth);
        }
        // What it writes without reading it: the file an option of its
        // own names, a folder it puts files into, a file it changes or
        // deletes. In the folders the command stands in when it runs,
        // unless a wrapper moved it (`env -C`).
        let stands: &[Dir] = match (&self.written, &dirs) {
            (Some(written), std::borrow::Cow::Borrowed(_)) => written,
            _ => &dirs,
        };
        if let Some(why) = self.written_by(&base, args, stands) {
            return Some(why);
        }
        if base == "find"
            || NAMES_ONLY.contains(&base.as_str())
            || KEY_USERS.contains(&base.as_str())
        {
            // Names handed to a reader by `xargs` are read after all.
            if piped_to_reader && !KEY_USERS.contains(&base.as_str()) {
                for arg in args {
                    if let Some(why) = self.check_word(arg, &dirs, Reads::Folders, false) {
                        return Some(why);
                    }
                }
            }
            return None;
        }
        let reads = reads_of(&base, args);
        // Words that name no file read: where a copy goes, where `tar -C`
        // moves to, where `dd of=` writes, the key an SSH client uses.
        let mut skip = vec![false; args.len()];
        if COPIERS.contains(&base.as_str()) {
            let mut goes: Option<usize> = None;
            match args
                .iter()
                .position(|a| a == "-t" || a == "--target-directory")
            {
                Some(t) if t + 1 < args.len() => goes = Some(t + 1),
                _ => {
                    let positional: Vec<usize> = (0..args.len())
                        .filter(|&k| !args[k].starts_with('-'))
                        .collect();
                    if positional.len() >= 2
                        && !args.iter().any(|a| a.starts_with("--target-directory="))
                    {
                        goes = Some(positional[positional.len() - 1]);
                    }
                }
            }
            // Where the copy goes is not read, but written: the file
            // named, or, in a folder, one under the name each file
            // copied has (`cp new.env ~/.oscar/credentials.env`, `mv
            // credentials.env "$OSCAR_HOME"`).
            let folder = args
                .iter()
                .find_map(|a| a.strip_prefix("--target-directory="));
            if let Some(at) = goes {
                skip[at] = true;
            }
            // In the folders the command stands in when it runs, unless
            // a wrapper moved it (`env -C`).
            let stands: Vec<Dir> = match (&self.written, &dirs) {
                (Some(written), std::borrow::Cow::Borrowed(_)) => written.clone(),
                _ => dirs.to_vec(),
            };
            if let Some(to) = goes.map(|at| args[at].as_str()).or(folder) {
                if let Some(why) = self.check_written(to, &stands) {
                    return Some(why);
                }
                let into = clean_word(to);
                let into = into.trim_end_matches('/');
                for (k, source) in args.iter().enumerate() {
                    if Some(k) == goes || source.starts_with('-') {
                        continue;
                    }
                    let source = clean_word(source);
                    let name = source
                        .trim_end_matches('/')
                        .rsplit(['/', ':'])
                        .next()
                        .unwrap_or_default();
                    if name.is_empty() || name == "." || name == ".." {
                        continue;
                    }
                    if let Some(why) = self.check_written(&format!("{into}/{name}"), &stands) {
                        return Some(why);
                    }
                }
            }
        }
        // Where `tar` stands behind its last `-C`.
        let mut tar_stands: Option<Vec<Dir>> = None;
        for (k, arg) in args.iter().enumerate() {
            if base == "tar" {
                // `tar -C DIR`: the names after it are in DIR.
                let dir = if arg == "-C" || arg == "--directory" {
                    skip[k] = true;
                    if k + 1 < args.len() {
                        skip[k + 1] = true;
                    }
                    args.get(k + 1).cloned()
                } else if let Some(d) = arg.strip_prefix("--directory=") {
                    skip[k] = true;
                    Some(d.to_string())
                } else if let Some(d) = arg.strip_prefix("-C").filter(|d| !d.is_empty()) {
                    skip[k] = true;
                    Some(d.to_string())
                } else {
                    None
                };
                // Each `-C` leads on from where the one in front of it
                // led (`tar -C a -C b` stands in `a/b`): one folder more
                // for each folder the command stands in, not one for
                // every folder so far, which doubled them at each `-C`.
                if let Some(dir) = dir {
                    let from: Vec<Dir> = match tar_stands.take() {
                        Some(last) => last,
                        None => dirs.to_vec(),
                    };
                    let mut moved: Vec<Dir> = Vec::new();
                    for from in &from {
                        self.chdir_all(from, &dir, &mut moved);
                    }
                    crate::work(PATH_STEPS * (moved.len() + 1));
                    // Each folder once: a thousand `-C` behind the
                    // deepest path that is followed all lead to one this
                    // does not know.
                    moved.dedup();
                    for dir in &moved {
                        if !matches!(dir, Dir::Unknown) || !dirs.contains(&Dir::Unknown) {
                            dirs.to_mut().push(dir.clone());
                        }
                    }
                    tar_stands = Some(moved);
                }
            }
            if base == "dd"
                && let Some(to) = arg.strip_prefix("of=")
            {
                skip[k] = true;
                let stands = match (&self.written, &dirs) {
                    (Some(written), std::borrow::Cow::Borrowed(_)) => written.as_slice(),
                    _ => &dirs[..],
                };
                if let Some(why) = self.check_written(to, stands) {
                    return Some(why);
                }
            }
            if SSH_CLIENTS.contains(&base.as_str()) {
                if matches!(arg.as_str(), "-i" | "-F" | "-o" | "-S" | "-E" | "-I") {
                    skip[k] = true;
                    if k + 1 < args.len() {
                        skip[k + 1] = true;
                    }
                } else if arg.starts_with("-i") || arg.starts_with("-o") || arg.starts_with("-F") {
                    skip[k] = true;
                }
            }
        }
        let interpreter = base.starts_with("python") || INTERPRETERS.contains(&base.as_str());
        // The words that look like the name of a file come first, then a
        // number, what a searcher is told to look for, and an option
        // (`head -n 1 key`, `grep -c KEY key`): what is found is told by
        // the name that is the likeliest one. An option is looked at
        // all the same: the name of a file may stand right behind its
        // letter (`curl -Tkey`).
        let option = |arg: &String| {
            arg.len() > 1 && arg.starts_with('-') && !arg.contains(['/', '~', '$', '=', '@', ':'])
        };
        let sought = PATTERN_FIRST
            .contains(&base.as_str())
            .then(|| (0..args.len()).find(|k| !skip[*k] && !option(&args[*k])))
            .flatten();
        let unlikely = |k: usize| {
            Some(k) == sought || option(&args[k]) || args[k].chars().all(|c| c.is_ascii_digit())
        };
        // What the program is told to look for or to do is no name of a
        // file: only the paths it names itself are looked at.
        let told = told(&base, args);
        for later in [false, true] {
            for (k, arg) in args.iter().enumerate() {
                if skip[k] || unlikely(k) != later || (!self.options && option(arg)) {
                    continue;
                }
                let Some(names) = told.get(k).and_then(Option::as_ref) else {
                    if let Some(why) = self.check_word(arg, &dirs, reads, interpreter) {
                        return Some(why);
                    }
                    continue;
                };
                if crate::out_of_work() {
                    return Some(too_much_work());
                }
                for name in names {
                    if let Some(why) = self.check(name, &dirs, reads, true) {
                        return Some(why);
                    }
                }
            }
        }
        None
    }

    /// Why what the program `base` writes is a secret store, for the
    /// ways of writing one that are no redirect and no copy (those are
    /// judged in [`segment`](Self::segment)). Each is judged like a
    /// redirect to the same file (see
    /// [`check_written`](Self::check_written)), in the folders the
    /// command stands in when it runs (`stands`):
    ///
    /// - the file an option of its own names (`curl -o FILE`, `wget -O
    ///   FILE`, `sort -o FILE`, `sponge FILE`; see `outputs`);
    /// - a file it puts into a folder under a name the command shows,
    ///   the last name of a URL (`wget -P ~ https://…/.npmrc`, `cd
    ///   ~/.oscar && curl -O https://…/credentials.env`);
    /// - a folder it puts files into under names the command does not
    ///   show (`tar -x -C DIR`, `unzip -d DIR`, `git clone URL DIR`, or
    ///   where the command stands): judged like a copy of `*` there, so a
    ///   folder a key file lies in is written (`~/.oscar`, `~/.oscar/auth`,
    ///   `~/.docker`), and of `.*`: a home folder is one too, whose key
    ///   files have names that start with a dot (`~/.npmrc`);
    /// - a file whose times, mode or owner it changes (`touch`, `chmod`,
    ///   `chown`, `chgrp`), and one it deletes (`rm`, `unlink`), by a
    ///   name the write guard does not read from its start (`rm
    ///   ../.oscar/credentials.env`); with `rm -r` and `chmod -R` also
    ///   all there is in a folder.
    ///
    /// A program is looked up by its name; one that is none of these
    /// costs that lookup.
    fn written_by(&self, base: &str, args: &[String], stands: &[Dir]) -> Option<StoreRead> {
        let changes = CHANGERS.contains(&base);
        let deletes = DELETERS.contains(&base);
        let outputs = match changes || deletes {
            true => None,
            false => Some(crate::outputs::outputs(base, args)?),
        };
        let told = |found: Option<StoreRead>, how: &str| {
            found.map(|mut why| {
                why.reason = why.reason.replacen("writes", how, 1);
                why
            })
        };
        let Some(outputs) = outputs else {
            // The mode or the owner comes first, and names no file.
            let mut first =
                changes && base != "touch" && !args.iter().any(|a| a.starts_with("--reference"));
            // The file `touch -r` takes the times of is not changed.
            let mut value = false;
            // With all there is in a folder (`rm -r`, `chmod -R`; `chmod
            // -r` takes a permission away).
            let recursive = args.iter().any(|a| {
                a == "--recursive"
                    || (a.starts_with('-')
                        && !a.starts_with("--")
                        && (a.contains('R') || (deletes && a.contains('r'))))
            });
            for arg in args {
                if std::mem::take(&mut value) {
                    continue;
                }
                if arg.len() > 1 && arg.starts_with('-') {
                    value = base == "touch"
                        && matches!(arg.as_str(), "-r" | "-d" | "-t" | "--reference" | "--date");
                    continue;
                }
                if std::mem::take(&mut first) {
                    continue;
                }
                let mut found = self.check_written(arg, stands);
                // All there is in a folder, where one may hold a store:
                // not for a name alone in a folder none lies under.
                if found.is_none() && recursive {
                    let folder = clean_word(arg);
                    let near = folder.contains(['/', '~', '$'])
                        || stands.iter().any(|dir| {
                            !matches!(dir, Dir::At(_, false) | Dir::Under(_) | Dir::Workspace)
                        });
                    if near {
                        let all = format!("{}/*", folder.trim_end_matches('/'));
                        found = self.check_written(&all, stands);
                    }
                }
                if found.is_some() {
                    return told(found, if deletes { "deletes" } else { "changes" });
                }
            }
            return None;
        };
        for file in &outputs.files {
            let found = self.check_written(file, stands);
            if found.is_some() {
                return found;
            }
        }
        for into in &outputs.folders {
            let folder = into.folder.as_deref().map(clean_word);
            let below = |name: &str| match &folder {
                Some(folder) => format!("{}/{name}", folder.trim_end_matches('/')),
                None => name.to_string(),
            };
            for name in &into.names {
                let found = self.check_written(&below(name), stands);
                if found.is_some() {
                    return found;
                }
            }
            // What an archive or a repository holds may have any name,
            // one that starts with a dot too: unpacked into a home folder
            // it may replace `~/.npmrc` or `~/.netrc`.
            if into.unseen || into.names.is_empty() {
                // The hidden names only in a folder the line names: one
                // the shell works out (`tar -x -C "$dir"`, `cd "$dir" &&
                // tar -x`) is a folder of a project as far as the line
                // says, like any other write there.
                // And not in the folder the command starts in, where it
                // names none: an archive unpacked in place, in a
                // workspace that is the home folder, is unpacked like in
                // any other workspace. The home folder counts where the
                // line goes there or names it (`-C ~`, `cd ~ && tar -x`
                // from elsewhere).
                let named: Vec<Dir> = stands
                    .iter()
                    .filter(|dir| !matches!(dir, Dir::Unknown | Dir::Somewhere(_)))
                    .filter(|dir| folder.is_some() || !self.start.contains(dir))
                    .cloned()
                    .collect();
                let worked_out = folder.as_deref().is_some_and(|folder| {
                    folder.starts_with('$') && home_rest(folder).is_none()
                        || folder.contains("$(")
                        || folder.contains('`')
                });
                for all in ["*", ".*"] {
                    let stands = match all {
                        "*" => stands,
                        _ if worked_out => continue,
                        _ => named.as_slice(),
                    };
                    // (Hidden names in the home folder the guard is
                    // for, told as `~/.*`, and in another home the line
                    // writes out, `-C /home/bob`: a folder beside a home
                    // under `/home` is no home because of where it lies,
                    // `git worktree add ../feature` from a home.)
                    let spelled_out = |why: &StoreRead| {
                        why.reason
                            .split_once(": ")
                            .and_then(|(_, rest)| rest.split_once("/.*"))
                            .is_some_and(|(folder, _)| {
                                folder.starts_with('/') && self.whole.contains(folder)
                            })
                    };
                    if let Some(mut why) = self.check_written(&below(all), stands).filter(|why| {
                        all == "*"
                            || why.oscars_own
                            || why.reason.contains(": ~/")
                            || spelled_out(why)
                    }) {
                        why.reason = format!(
                            "{}: which files {base} writes there is not in the command",
                            why.reason
                        );
                        return Some(why);
                    }
                }
            }
        }
        None
    }

    /// `find ROOTS … -exec PROGRAM …`: the program reads what is found.
    fn find(&mut self, args: &[String], exec: usize, dirs: &[Dir], depth: u8) -> Option<StoreRead> {
        let command: Vec<String> = args[exec + 1..]
            .iter()
            .take_while(|a| !matches!(a.as_str(), ";" | "\\;" | "+"))
            .cloned()
            .collect();
        let program = base_name(command.first()?);
        if NAMES_ONLY.contains(&program.as_str()) || KEY_USERS.contains(&program.as_str()) {
            return None;
        }
        for root in args
            .iter()
            .take_while(|a| !a.starts_with('-') && *a != "(" && *a != "!")
        {
            if let Some(why) = self.check(root, dirs, Reads::Folders, false) {
                return Some(why);
            }
        }
        self.segment(&command, dirs, depth + 1, false)
    }

    /// `su … -c COMMAND`.
    fn su(&mut self, args: &[String], dirs: &[Dir], depth: u8) -> Option<StoreRead> {
        let at = args.iter().position(|a| a == "-c" || a == "--command")?;
        self.command(args.get(at + 1)?, dirs, depth + 1)
    }

    /// The paths one word of a command may name.
    fn check_word(
        &self,
        word: &str,
        dirs: &[Dir],
        reads: Reads,
        joined: bool,
    ) -> Option<StoreRead> {
        // See `command`: nothing more is read (a command may have a
        // hundred thousand words).
        if crate::out_of_work() {
            return Some(too_much_work());
        }
        let word = clean_word(word);
        if word.is_empty() || word == "-" {
            return None;
        }
        // Each form: the text, whether it came out of code, how it is read.
        let mut forms: Vec<(String, bool, Reads)> = Vec::new();
        if let Some(file) = word.strip_prefix("file://") {
            forms.push((file.to_string(), false, Reads::Files));
        } else if word.contains("://") {
            // Another machine's address.
            return None;
        } else {
            forms.push((word.clone(), false, reads));
            // `--file=PATH`, `if=PATH`.
            if let Some((_, value)) = word.split_once('=') {
                forms.push((value.to_string(), false, reads));
            }
            // `@PATH`, `name=@PATH` (curl).
            if let Some((_, value)) = word.split_once('@') {
                forms.push((value.to_string(), false, reads));
            }
            // `host:PATH` (scp, rsync): a file there is fetched; a folder
            // there may only be where a copy goes.
            if let Some((host, value)) = word.split_once(':')
                && !host.contains('/')
            {
                forms.push((value.to_string(), false, Reads::Files));
            }
            // `-fPATH`.
            if word.len() > 2
                && word.starts_with('-')
                && !word.starts_with("--")
                && word
                    .get(2..)
                    .is_some_and(|w| w.starts_with(['/', '~', '$']))
            {
                forms.push((word[2..].to_string(), false, reads));
            }
        }
        if is_code(&word) {
            for token in code_tokens(&word) {
                forms.push((token, true, reads));
            }
            if joined {
                for path in joined_names(&word) {
                    forms.push((path, true, reads));
                }
            }
        }
        for (form, code, reads) in forms {
            if let Some(why) = self.check(&form, dirs, reads, code) {
                return Some(why);
            }
        }
        None
    }

    /// Why the path `text` is a secret store a program that `reads` this
    /// way would read. `code`: the path came out of a script, where a home
    /// folder is often joined in by the script itself.
    fn check(&self, text: &str, dirs: &[Dir], reads: Reads, code: bool) -> Option<StoreRead> {
        let text = clean_word(text);
        if text.is_empty() {
            return None;
        }
        for form in self.forms(&text) {
            // Counted, and never stopped for it here: whoever asks for
            // many paths stops (`command`, `segment`), and
            // `oscars_own_named` asks once the work is used up.
            crate::work(PATH_STEPS + form.len() / 16);
            for target in self.targets(&form, dirs, code) {
                if let Target::Absolute(names) = &target {
                    let long: usize = names.iter().map(String::len).sum();
                    crate::work(ROOTED_STEPS + long / 2);
                }
                if let Some(why) = self.judge(&target, &form, reads) {
                    return Some(why);
                }
            }
            // A name looked up in many folders, many times over: the
            // command is not read to its end.
            if self.lookups.get() > self.limit {
                return Some(self.too_many());
            }
        }
        None
    }

    /// Why writing to the path `text` writes a secret store: where a
    /// redirect writes, where a copy or a move goes. A file that is one
    /// by where it lies, written from its start (`~/.npmrc`,
    /// `$OSCAR_HOME/credentials.env`, `/root/.pgpass`) or under a folder
    /// the command stands in (`cd ~/.oscar && … > credentials.env`). A
    /// `.env` file is one only by its name: making one somewhere is not
    /// writing a store.
    fn check_written(&self, text: &str, dirs: &[Dir]) -> Option<StoreRead> {
        // See `command`: nothing more is read.
        if crate::out_of_work() {
            return Some(too_much_work());
        }
        crate::work(ROOTED_STEPS + text.len() / 16);
        let text = clean_word(text);
        if text.is_empty() || text == "-" {
            return None;
        }
        // A name alone, in folders no store lies in or under: none.
        if !text.contains(['/', '~', '$', '{', '*', '?', '['])
            && dirs
                .iter()
                .all(|dir| matches!(dir, Dir::At(_, false) | Dir::Under(_) | Dir::Workspace))
        {
            return None;
        }
        // A folder the shell works out may be a home (`cd "$dir" && … >
        // .npmrc`); the workspace, where it is not known which folder
        // that is, is the project, and a name written there the
        // project's own file.
        let worked_out = dirs
            .iter()
            .any(|dir| matches!(dir, Dir::Unknown | Dir::Somewhere(_)));
        for form in self.forms(&text) {
            let form = form.trim();
            let from_home = home_rest(form).is_some()
                || form.starts_with('$')
                || (worked_out && !form.starts_with(['/', '~']));
            for target in self.targets(form, dirs, false) {
                let (hit, shown) = match &target {
                    Target::Absolute(names) => {
                        (self.stores.absolute(names), self.stores.display(names))
                    }
                    // Only a hidden name at the start can lead to a store.
                    Target::HomeRelative(names)
                        if from_home
                            && names
                                .first()
                                .is_some_and(|name| name.starts_with('.') && name != "..") =>
                    {
                        (
                            self.stores.home_relative(names),
                            format!("~/{}", names.join("/")),
                        )
                    }
                    Target::OscarRelative(names) => (
                        self.stores.oscar_relative(names),
                        format!("$OSCAR_HOME/{}", names.join("/")),
                    ),
                    _ => (None, String::new()),
                };
                if let Some(StoreHit::File(kind)) = hit
                    && (!self.own_only || is_oscars_own(kind))
                {
                    return Some(StoreRead {
                        reason: format!(
                            "writes a credential file: {} ({kind})",
                            shown_safely(&shown)
                        ),
                        oscars_own: is_oscars_own(kind),
                    });
                }
            }
            if self.lookups.get() > self.limit {
                return Some(self.too_many());
            }
        }
        None
    }

    fn judge(&self, target: &Target, written: &str, reads: Reads) -> Option<StoreRead> {
        let (hit, names, shown) = match target {
            Target::Absolute(names) => {
                // A folder this does not read says nothing of the path as a
                // file (`cat ~/.env*`, where `.env*` could also be a folder).
                let hit = match self.stores.absolute(names) {
                    Some(StoreHit::Folder(_)) if !reads.folder(names) => None,
                    hit => hit,
                }
                .or_else(|| {
                    self.stores
                        .env_outside(names)
                        .then(|| StoreHit::File(env_outside_kind()))
                });
                (hit?, names, self.stores.display(names))
            }
            Target::HomeRelative(names) => {
                // Only a hidden name at the start can lead to a store.
                if names
                    .first()
                    .is_none_or(|n| !n.starts_with('.') || n == "..")
                {
                    return None;
                }
                (
                    self.stores.home_relative(names)?,
                    names,
                    format!("~/{}", names.join("/")),
                )
            }
            Target::OscarRelative(names) => (
                self.stores.oscar_relative(names)?,
                names,
                if names.is_empty() {
                    "$OSCAR_HOME".to_string()
                } else {
                    format!("$OSCAR_HOME/{}", names.join("/"))
                },
            ),
            Target::Elsewhere(names) => {
                let last = names.last()?;
                (
                    self.stores
                        .env_name(last)
                        .then(|| StoreHit::File(env_outside_kind()))?,
                    names,
                    written.to_string(),
                )
            }
        };
        let (reason, kind) = match hit {
            StoreHit::File(kind) => (
                format!("reads a credential file: {} ({kind})", shown_safely(&shown)),
                Some(kind),
            ),
            StoreHit::Folder(kind) if reads.folder(names) => (
                match kind {
                    Some(kind) => format!(
                        "reads a folder of credential files: {} ({kind})",
                        shown_safely(&shown)
                    ),
                    None => format!(
                        "reads a folder that holds credential files: {}",
                        shown_safely(&shown)
                    ),
                },
                kind,
            ),
            StoreHit::Folder(_) => return None,
        };
        if self.own_only && !kind.is_some_and(is_oscars_own) {
            return None;
        }
        Some(StoreRead {
            reason,
            oscars_own: kind.is_some_and(is_oscars_own),
        })
    }

    /// Where a path written in a command may lead.
    fn targets(&self, form: &str, dirs: &[Dir], code: bool) -> Vec<Target> {
        let mut out = Vec::new();
        let form = form.trim();
        if form.is_empty() || form == "-" {
            return out;
        }
        if let Some(rest) = home_rest(form) {
            if let Some(home) = &self.home {
                out.push(Target::Absolute(path_segments(&format!("{home}/{rest}"))));
            }
            out.push(Target::HomeRelative(relative_segments(rest)));
        } else if let Some(rest) = kept_rest(form) {
            // `~-/x`, `~+/x`: under where the line stood, or stands.
            if !rest.is_empty() {
                out.push(Target::HomeRelative(relative_segments(rest)));
                self.relative(rest, dirs, code, &mut out);
            }
        } else if let Some(path) = tilde_user(form) {
            out.push(Target::Absolute(path_segments(&path)));
        } else if let Some(rest) = var_rest(form, "OSCAR_HOME") {
            for home in &self.guard.oscar_homes {
                out.push(Target::Absolute(path_segments(&format!(
                    "{}/{rest}",
                    home.to_string_lossy()
                ))));
            }
            out.push(Target::OscarRelative(relative_segments(rest)));
        } else if let Some(rest) = var_rest(form, "PWD") {
            self.relative(rest, dirs, code, &mut out);
        } else if let Some(rest) = crate::paths::temp_rest(form) {
            // Among the temporary files, wherever those are kept.
            let kept = self.guard.temp_dirs.iter().map(|dir| dir.to_string_lossy());
            for dir in kept.chain(std::iter::once("/tmp".into())) {
                out.push(Target::Absolute(path_segments(&format!("{dir}/{rest}"))));
            }
            out.push(Target::Elsewhere(relative_segments(rest)));
        } else if form.starts_with('/') {
            out.push(Target::Absolute(path_segments(form)));
            if code {
                out.push(Target::HomeRelative(relative_segments(form)));
            }
        } else if form.starts_with('$') {
            // A folder the shell computes (`$DIR/.env`).
            if let Some(rest) = after_variable(form).filter(|r| !r.is_empty()) {
                out.push(Target::HomeRelative(relative_segments(rest)));
                out.push(Target::Elsewhere(relative_segments(rest)));
                // And any folder the line stands or stood in
                // (`$OLDPWD/gh/hosts.yml`, `d=$PWD; …; cat $d/x`).
                self.relative(rest, dirs, code, &mut out);
            }
        } else {
            self.relative(form, dirs, code, &mut out);
        }
        out
    }

    fn relative(&self, rel: &str, dirs: &[Dir], code: bool, out: &mut Vec<Target>) {
        let names = relative_segments(rel);
        let mut known = true;
        // A name is looked up in the folders where a store may lie (see
        // [`Stores::may_hold`]): in most there is none, whatever the
        // name. In every folder for a name that leads out of it (`../x`)
        // and for one that is a store by itself, outside the workspace
        // (`.env`).
        let anywhere = names.first().is_none_or(|name| name == "..")
            || names.last().is_some_and(|name| self.stores.env_name(name));
        let mut looked = 0u64;
        for dir in dirs {
            match dir {
                Dir::At(_, false) | Dir::Under(_) if !anywhere => {}
                Dir::At(path, _) => {
                    looked += 1;
                    out.push(Target::Absolute(path_segments(&format!("{path}/{rel}"))))
                }
                // From the folder itself, and from as far under it as
                // the name leads up: the name in the folder, and in each
                // folder above it that the `..`s in front reach.
                Dir::Under(root) => {
                    let ups = names.iter().take_while(|name| *name == "..").count();
                    let rest = names[ups..].join("/");
                    let mut above = root.as_str();
                    for up in 0..=ups {
                        looked += 1;
                        out.push(Target::Absolute(path_segments(&format!("{above}/{rest}"))));
                        if above == "/" || up == ups {
                            break;
                        }
                        above = parent(above);
                    }
                }
                Dir::Workspace => {
                    known = false;
                    if names.first().is_some_and(|n| n == "..") {
                        out.push(Target::Elsewhere(names.clone()));
                    }
                }
                Dir::Unknown => {
                    known = false;
                    out.push(Target::Elsewhere(names.clone()));
                }
                Dir::Somewhere(path) => {
                    known = false;
                    let under = relative_segments(&format!("{path}/{rel}"));
                    out.push(Target::Elsewhere(under.clone()));
                    out.push(Target::HomeRelative(under));
                }
            }
        }
        // What the folders beyond the first cost: with one folder a name
        // is looked up once, as it always was.
        self.lookups
            .set(self.lookups.get() + looked.saturating_sub(1));
        // Where the folder is not known (or a script joins a home folder
        // in), a path that starts with a hidden folder may be in a home.
        if code || !known {
            out.push(Target::HomeRelative(names));
        }
    }

    /// The folder `cd TARGET` leads to from `from`.
    fn chdir(&self, from: &Dir, target: &str) -> Dir {
        match self.destination(target) {
            Ok(dir) => dir,
            Err(name) => self.below(from, &name),
        }
    }

    /// The folders `cd TARGET` may lead to from `from`, put on `out`:
    /// one, or more from a folder that is not followed to the name
    /// ([`Dir::Under`]).
    fn chdir_all(&self, from: &Dir, target: &str, out: &mut Vec<Dir>) {
        match self.destination(target) {
            Ok(dir) => out.push(dir),
            Err(name) => {
                let first = out.len();
                self.below_all(from, &name, out);
                for dir in &mut out[first..] {
                    if let Dir::At(path, _) = dir {
                        *dir = self.at(path);
                    }
                }
            }
        }
    }

    /// The folder `cd TARGET` leads to wherever the command stands (one
    /// written from the root, from a home or from a variable), or the
    /// name it leads to from where it stands (see [`below`](Self::below)).
    fn destination(&self, target: &str) -> Result<Dir, String> {
        let target = clean_word(target);
        match self.forms(&target).into_iter().next() {
            Some(form) => self.destination_of(form),
            None => Ok(Dir::Unknown),
        }
    }

    /// [`destination`](Self::destination) for each form of `target`: a
    /// variable the command sets more than once leads to each folder it
    /// is set to (`d=a; …; d=~/.ssh; cd $d`).
    fn destinations(&self, target: &str) -> Vec<Result<Dir, String>> {
        let forms = self.forms(&clean_word(target));
        if forms.is_empty() {
            return vec![Ok(Dir::Unknown)];
        }
        forms
            .into_iter()
            .map(|form| self.destination_of(form))
            .collect()
    }

    fn destination_of(&self, t: String) -> Result<Dir, String> {
        if t == "-" || t.contains("$(") || t.contains('`') {
            return Ok(Dir::Unknown);
        }
        if let Some(rest) = home_rest(&t) {
            return Ok(self
                .home
                .as_ref()
                .map_or(Dir::Unknown, |h| self.at(&format!("{h}/{rest}"))));
        }
        if let Some(path) = tilde_user(&t) {
            return Ok(self.at(&path));
        }
        if t.starts_with('/') {
            return Ok(self.at(&t));
        }
        if let Some(rest) = var_rest(&t, "OSCAR_HOME") {
            return Ok(self.guard.oscar_homes.first().map_or(Dir::Unknown, |h| {
                self.at(&format!("{}/{rest}", h.to_string_lossy()))
            }));
        }
        if t.starts_with('$') {
            return Ok(Dir::Unknown);
        }
        Err(t)
    }

    /// The folder `name` (not written from the root) is from `from`.
    fn below(&self, from: &Dir, name: &str) -> Dir {
        match Self::named_below(from, name) {
            Dir::At(path, _) => self.at(&path),
            other => other,
        }
    }

    /// [`below`](Self::below) by its path alone: what the folder may hold
    /// is not looked for (the caller knows the folder already, or asks
    /// [`at`](Self::at) for it).
    fn named_below(from: &Dir, name: &str) -> Dir {
        match from {
            // `path` is written one way already (see `at`): one name
            // more, or one less, is put on it as it stands.
            Dir::At(path, _) => {
                let plain = !name.is_empty() && !name.contains('/') && name != "." && name != "..";
                let child = if plain && path == "/" {
                    format!("/{name}")
                } else if plain {
                    format!("{path}/{name}")
                } else if name == ".." && !path.starts_with("/proc/") {
                    match path.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(end) => path[..end].to_string(),
                    }
                } else {
                    format!("/{}", path_segments(&format!("{path}/{name}")).join("/"))
                };
                Dir::At(child, true)
            }
            Dir::Workspace if relative_segments(name).first().is_none_or(|n| n != "..") => {
                Dir::Workspace
            }
            // Under a folder the shell works out: kept by its path where
            // that starts with a hidden name, which a store's does.
            Dir::Unknown | Dir::Somewhere(_) => {
                let under = match from {
                    Dir::Somewhere(path) => format!("{path}/{name}"),
                    _ => name.to_string(),
                };
                let names = relative_segments(&under);
                match names.first() {
                    Some(first) if first.starts_with('.') && first != ".." => {
                        Dir::Somewhere(names.join("/"))
                    }
                    _ => Dir::Unknown,
                }
            }
            _ => Dir::Unknown,
        }
    }

    /// [`named_below`](Self::named_below), from a folder that may be one
    /// under another too ([`Dir::Under`]): the folders are put on `out`.
    /// From under `root` a name leads to a folder under `root` again,
    /// and, with `..` in front, to the folders above `root` those reach.
    fn below_all(&self, from: &Dir, name: &str, out: &mut Vec<Dir>) {
        let Dir::Under(root) = from else {
            out.push(Self::named_below(from, name));
            return;
        };
        out.push(Dir::Under(root.clone()));
        let names = relative_segments(name);
        let ups = names.iter().take_while(|name| *name == "..").count();
        let rest = names[ups..].join("/");
        let mut above = root.as_str();
        for _ in 0..ups {
            if above == "/" {
                break;
            }
            above = parent(above);
            out.push(Dir::At(
                format!("/{}", path_segments(&format!("{above}/{rest}")).join("/")),
                true,
            ));
        }
    }

    /// Variables the command sets, for the words that use them.
    fn learn_vars(&mut self, words: &[String]) {
        let mut i = 0;
        while let Some(word) = words.get(i)
            && let Some((name, value)) = assignment(word)
        {
            self.remember(name, value);
            i += 1;
        }
        let Some(program) = words.get(i) else {
            return;
        };
        match base_name(program).as_str() {
            "export" | "declare" | "local" | "readonly" | "typeset" => {
                for word in &words[i + 1..] {
                    if let Some((name, value)) = assignment(word) {
                        self.remember(name, value);
                    }
                }
            }
            "for" | "select" if words.get(i + 2).is_some_and(|w| w == "in") => {
                let name = words[i + 1].clone();
                for value in &words[i + 3..] {
                    self.remember(&name, value);
                }
            }
            _ => {}
        }
    }

    fn remember(&mut self, name: &str, value: &str) {
        let value = clean_word(value);
        if value.is_empty() || value.contains("$(") || value.contains('`') {
            return;
        }
        // More variables than are followed: what a `$name` of the line
        // holds is not known from here on (see `command`).
        if self.vars.len() >= MAX_VARS {
            self.vars_full = true;
            return;
        }
        if self
            .vars
            .iter()
            .any(|(known, held)| known == name && *held == value)
        {
            return;
        }
        self.var_names.insert(name.to_string());
        self.vars.push((name.to_string(), value));
    }

    /// A word with the command's own variables filled in and braces
    /// expanded.
    fn forms(&self, text: &str) -> Vec<String> {
        // Longer than a path may be: no name of a file or a folder, and
        // not put together in every way its variables allow (a megabyte
        // of text with `$x` in it two thousand times, and `x` set to the
        // lines of a here-document, was more than the machine holds).
        if text.len() > crate::FOLDER_BYTES {
            return vec![text.to_string()];
        }
        let mut out = vec![text.to_string()];
        // `${NAME:-word}` and the like: the path with the word, and with
        // the variable (`"${OSCAR_HOME:-$HOME/.oscar}"/auth/x.json`).
        out.extend(crate::paths::respelled(text));
        for _ in 0..3 {
            let mut changed = false;
            let mut next = Vec::new();
            for form in &out {
                // No more are made than are kept (each value of a
                // variable in each place it stands in the word).
                if next.len() >= MAX_VALUES {
                    break;
                }
                match self.expand_once(form) {
                    Some(list) => {
                        changed = true;
                        next.extend(list);
                    }
                    None => next.push(form.clone()),
                }
            }
            next.truncate(MAX_VALUES);
            out = next;
            if !changed {
                break;
            }
        }
        // `OH="${OSCAR_HOME:-$HOME/.oscar}"; cat "$OH/credentials.env"`:
        // the word in place of a variable, in what a variable holds.
        let mut more: Vec<String> = Vec::new();
        for form in &out {
            if form != text && form.contains("${") {
                more.extend(crate::paths::respelled(form));
            }
        }
        out.extend(more);
        out.truncate(MAX_VALUES);
        let mut expanded = Vec::new();
        for form in out {
            for e in braces(&form) {
                if expanded.len() < MAX_VALUES && !expanded.contains(&e) {
                    expanded.push(e);
                }
            }
        }
        expanded
    }

    /// `text` with the first known variable in it replaced by each of
    /// its values. Found by the names in the text, each looked up once:
    /// the cost does not grow with how many variables the line sets.
    fn expand_once(&self, text: &str) -> Option<Vec<String>> {
        let mut from = 0usize;
        while let Some(found) = text[from..].find('$') {
            let at = from + found;
            from = at + 1;
            let rest = &text[at + 1..];
            let (name, end) = match rest.strip_prefix('{') {
                Some(inner) => match inner.find('}') {
                    Some(close) => (&inner[..close], at + close + 3),
                    None => continue,
                },
                None => {
                    let len: usize = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .map(char::len_utf8)
                        .sum();
                    (&rest[..len], at + 1 + len)
                }
            };
            // `${key%/*}`: the folder of the file the variable holds;
            // `${key##*/}`: the name it has in there.
            let (name, above, last) = match (name.strip_suffix("%/*"), name.strip_suffix("##*/")) {
                (Some(name), _) => (name, true, false),
                (None, Some(name)) => (name, false, true),
                (None, None) => (name, false, false),
            };
            if name.is_empty() || !self.var_names.contains(name) {
                continue;
            }
            return Some(
                self.vars
                    .iter()
                    .filter(|(n, _)| n == name)
                    .map(|(_, value)| {
                        let value = match value.rfind('/') {
                            Some(slash) if above => &value[..slash],
                            Some(slash) if last => &value[slash + 1..],
                            _ => value.as_str(),
                        };
                        format!("{}{value}{}", &text[..at], &text[end..])
                    })
                    .collect(),
            );
        }
        None
    }
}

/// Some of the folders a line has been found to stand in: places in the
/// list of them all ([`Folders::dirs`]).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Places {
    /// The first so many: all of them, when the list was that long.
    Upto(u32),
    /// These, in order, each once.
    These(Vec<u32>),
}

impl Places {
    fn none() -> Self {
        Places::These(Vec::new())
    }

    fn len(&self) -> usize {
        match self {
            Places::Upto(end) => *end as usize,
            Places::These(these) => these.len(),
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        let (end, these): (u32, &[u32]) = match self {
            Places::Upto(end) => (*end, &[]),
            Places::These(these) => (0, these),
        };
        (0..end).chain(these.iter().copied())
    }

    fn has(&self, place: u32) -> bool {
        match self {
            Places::Upto(end) => place < *end,
            Places::These(these) => these.binary_search(&place).is_ok(),
        }
    }

    /// With `more` (in order, each once).
    fn add(&mut self, more: &[u32]) {
        match self {
            Places::Upto(end) => {
                let from = more.partition_point(|place| place < end);
                let more = &more[from..];
                // The next ones in the list: still the first so many.
                if more
                    .iter()
                    .enumerate()
                    .all(|(nth, place)| *place == *end + nth as u32)
                {
                    *end += more.len() as u32;
                    return;
                }
                let mut these: Vec<u32> = (0..*end).collect();
                these.extend(more);
                *self = Places::These(these);
            }
            Places::These(these) => {
                if more.is_empty() {
                    return;
                }
                let mut both = Vec::with_capacity(these.len() + more.len());
                let (mut own, mut other) = (0usize, 0usize);
                while own < these.len() || other < more.len() {
                    let next = match (these.get(own), more.get(other)) {
                        (Some(a), Some(b)) => *a.min(b),
                        (Some(a), None) => *a,
                        (None, Some(b)) => *b,
                        (None, None) => break,
                    };
                    own += usize::from(these.get(own) == Some(&next));
                    other += usize::from(more.get(other) == Some(&next));
                    both.push(next);
                }
                *these = both;
            }
        }
    }

    /// With every place of `other`.
    fn join(&mut self, other: &Places) {
        match other {
            Places::These(these) => self.add(these),
            Places::Upto(end) => {
                let rest: Vec<u32> = self.iter().filter(|place| place >= end).collect();
                *self = Places::Upto(*end);
                self.add(&rest);
            }
        }
    }
}

/// What [`Scan::folders`] found: every folder the line may stand in, the
/// commands that write a file with where each stands (places in
/// `dirs`; `None`: in any of them), and where the line stands in the end.
struct Followed {
    dirs: Vec<Dir>,
    wrote: Vec<Wrote>,
    last: Option<Places>,
    /// For each folder: only the lines of a here-document that another
    /// program runs stand in it (`ssh host <<EOF`, `sh <<EOF`): none of
    /// the line's own commands does. Empty where there is none.
    foreign: Vec<bool>,
}

/// A command that writes a file: which one it is, where the line stands
/// when it runs (for where a copy goes), and where its redirects are
/// opened: the same, or outside the shell its words close. Places in the
/// list of folders; `None`: in any folder of the line.
#[derive(Debug)]
struct Wrote {
    index: usize,
    stands: Option<Places>,
    redirected: Option<Places>,
    /// Where the redirects with no program behind it are opened.
    bare: Option<Places>,
}

/// A parenthesis that is open around the command being read.
#[derive(Debug)]
enum Frame {
    /// `(`: a shell of its own. Where the line stood in front of it, and
    /// where it may stand had a `cd` of the `&&`s it is in failed: both
    /// hold again behind its `)`.
    Shell {
        cur: Places,
        pending: Places,
        /// [`Folders::narrow`] and [`Folders::pending_narrow`] there.
        narrow: (bool, bool),
        /// [`Folders::pushed`] there.
        pushed: Option<Places>,
        /// [`Folders::old`] and [`Folders::old_pending`] there.
        old: (Old, Old),
        cases: usize,
    },
    /// One inside a word (`x=(`, `$((`): a list, no commands.
    List { cases: usize },
}

impl Frame {
    /// How many `case`s were open where it opened.
    fn cases(&self) -> usize {
        match self {
            Frame::Shell { cases, .. } | Frame::List { cases } => *cases,
        }
    }
}

/// The lines of a here-document being read: where the line around them
/// stood, and where what runs them started.
#[derive(Debug)]
struct Lines {
    cur: Places,
    pending: Places,
    /// [`Folders::narrow`] and [`Folders::pending_narrow`] there.
    narrow: (bool, bool),
    start: Places,
    /// The shell of the line may run them (see [`Folders::fed_own`]).
    own: bool,
    /// They are no lines of a shell (see [`Folders::fed_code`]).
    code: bool,
}

/// Where a line may stand, command by command (see [`Scan::folders`]).
#[derive(Debug)]
struct Folders {
    /// Every folder so far, each once, in the order found.
    dirs: Vec<Dir>,
    known: std::collections::HashMap<Dir, u32>,
    /// Where the command being read may stand.
    cur: Places,
    /// Where the next command may stand as well, once the `&&`s the line
    /// is in are over: where it stood in front of each `cd` of them.
    pending: Places,
    /// The parentheses open around the command, outermost first, and how
    /// many of them are lists.
    stack: Vec<Frame>,
    lists: usize,
    /// How many `case`s are open, and how many loops.
    cases: usize,
    loops: usize,
    /// The commands of a loop are being followed once more (see
    /// `Scan::folders`).
    again: bool,
    /// Where the line stood at the `pushd`s of the shell the command runs
    /// in, all of them together: `popd` leads to one of those. `None`
    /// once this does not know them all (a `pushd` it does not follow,
    /// `eval`, a function that moves, the shell's own list set by name).
    pushed: Option<Places>,
    /// Where the line stood before the last `cd` that moved it (what the
    /// shell keeps as `OLDPWD`): `cd -` leads there. For where the
    /// command being read may stand, and for where the next may stand as
    /// well once the `&&`s are over (see [`pending`](Self::pending)).
    old: Old,
    old_pending: Old,
    /// That is followed: not where the line names `OLDPWD` itself.
    olds: bool,
    /// The line sets a variable whose name the shell works out (`export
    /// OLD$x=…`, `read $n`): it may be `OLDPWD`, `HOME`, `CDPATH`, and
    /// hold any folder the line names.
    odd_names: bool,
    /// The shell follows links as it moves (`set -P`): see `Scan::go`.
    physical: bool,
    /// The variables the line changes in a way this does not follow
    /// (see [`clobbered`]): what one holds where it is used is not
    /// known.
    clobbered: Vec<String>,
    /// Any variable of the line may be one of those.
    clobbers: bool,
    /// The line leads to more folders at once than are followed by
    /// their names (see `Scan::go`).
    scattered: bool,
    /// A command the lines of a here-document feed may be the shell of
    /// the line itself: `.`, `source` and `eval` read them as its own
    /// commands, and so may a program the shell works out or a loop
    /// around one of those. Any other program is a shell of its own
    /// (`ssh host <<EOF`, `sh <<EOF`, `docker exec -i c sh <<EOF`): a
    /// `cd` in its lines moves nothing here.
    fed_own: bool,
    /// The lines of the here-document that comes next are code for an
    /// interpreter the line names, or text for `cat` or `tee` (`python3
    /// - <<EOF`): no lines of a shell, so a word of theirs with a `*`, a
    /// `$` or a `{` in it is no program a shell works out.
    fed_code: bool,
    /// For each folder so far: only such lines of another shell stand in
    /// it (see [`Followed::foreign`]).
    foreign: Vec<bool>,
    /// The shells of their own, loops, `if`s and `case`s open around the
    /// command, each by a number of its own, and the next number.
    scopes: Vec<u32>,
    scoped: u32,
    /// The variables set so far, each with the innermost of those it was
    /// set in (0: in none): set for a command while that is still open.
    set: Vec<(String, u32)>,
    /// What is open is not known any more (a parenthesis the reader did
    /// not take for the shell's own): nothing set from here on counts.
    unscoped: bool,
    /// The commands that write a file (a redirect, a copy), in order
    /// (see `Scan::step`).
    wrote: Vec<Wrote>,
    /// A `[[` is open, and how many parentheses of a `((` or `$((` and
    /// brackets of a `$[`: the words up to where those close are no
    /// commands (see [`quiet`](Self::quiet)).
    tested: bool,
    counted: i32,
    bracketed: i32,
    /// A folder among [`cur`](Self::cur), among [`pending`](Self::pending)
    /// and among all of them may be one that is followed more widely
    /// when there are many (see `Scan::widen`): one no secret store lies
    /// in or under, followed by itself.
    narrow: bool,
    pending_narrow: bool,
    boring: bool,
    /// Where the commands stood that the lines of a here-document feed,
    /// until those lines are read.
    fed: Places,
    region: Option<Lines>,
    /// A `cd` followed by `&&` still leaves the line in one folder:
    /// `false` behind `eval` and `source`, which may give any later
    /// command another meaning.
    sure: bool,
    /// What following the line cost since this was last asked: counted
    /// with the paths looked up (see [`lookups_for`]).
    work: u64,
}

impl Folders {
    fn new(start: &[Dir]) -> Self {
        let mut dirs: Vec<Dir> = Vec::with_capacity(start.len());
        let mut known = std::collections::HashMap::new();
        for dir in start {
            if !known.contains_key(dir) {
                known.insert(dir.clone(), dirs.len() as u32);
                dirs.push(dir.clone());
            }
        }
        let boring = dirs.iter().any(|dir| matches!(dir, Dir::At(_, false)));
        Self {
            cur: Places::Upto(dirs.len() as u32),
            dirs,
            known,
            pending: Places::none(),
            stack: Vec::new(),
            lists: 0,
            cases: 0,
            loops: 0,
            again: false,
            pushed: Some(Places::none()),
            old: Old::Unknown,
            old_pending: Old::Nowhere,
            olds: true,
            odd_names: false,
            physical: false,
            clobbered: Vec::new(),
            clobbers: false,
            scattered: false,
            fed_own: false,
            fed_code: false,
            foreign: Vec::new(),
            scopes: Vec::new(),
            scoped: 0,
            set: Vec::new(),
            unscoped: false,
            wrote: Vec::new(),
            tested: false,
            counted: 0,
            bracketed: 0,
            narrow: boring,
            pending_narrow: false,
            boring,
            fed: Places::none(),
            region: None,
            sure: true,
            work: 0,
        }
    }

    /// What a mark opens or closes around the commands, for the
    /// variables set there.
    fn scope(&mut self, mark: Mark) {
        match mark {
            Mark::Opens(_) | Mark::Loop | Mark::If | Mark::Case => {
                self.scoped += 1;
                self.scopes.push(self.scoped);
            }
            Mark::Closes | Mark::Done | Mark::Fi | Mark::Esac => {
                self.unscoped |= !self.close_scope();
            }
        }
    }

    /// The innermost of what is open closes: what was set in it counts
    /// no more, and is kept no longer (a line of thousands of loops kept
    /// the variable of each, and looked through them all at every `cd`).
    /// `false` with nothing open.
    fn close_scope(&mut self) -> bool {
        let Some(closed) = self.scopes.pop() else {
            return false;
        };
        self.set.retain(|(_, scope)| *scope != closed);
        true
    }

    /// Whether the variable `name` is set for the command being read: by
    /// a command in front of it, in the same shell and branch or in one
    /// around it.
    fn is_set(&self, name: &str) -> bool {
        self.set
            .iter()
            .any(|(known, scope)| known == name && (*scope == 0 || self.scopes.contains(scope)))
    }

    /// The `&&`s the line was in are over: it may stand wherever it
    /// stood in front of a `cd` of them.
    fn settle(&mut self) {
        let old = std::mem::replace(&mut self.old_pending, Old::Nowhere);
        self.old.join(old);
        if !self.pending.is_empty() {
            let pending = std::mem::replace(&mut self.pending, Places::none());
            self.cur.join(&pending);
            self.narrow |= std::mem::take(&mut self.pending_narrow);
        }
    }

    /// Every folder so far that a command of the line may stand in: all
    /// of them inside the lines of a here-document, and outside those
    /// all but the ones only the lines of another shell stand in.
    fn all(&self) -> Places {
        let inside = self.region.as_ref().is_some_and(|lines| !lines.own);
        if inside || !self.foreign.iter().any(|only| *only) {
            return Places::Upto(self.dirs.len() as u32);
        }
        Places::These(
            (0..self.dirs.len() as u32)
                .filter(|at| !self.foreign.get(*at as usize).copied().unwrap_or(false))
                .collect(),
        )
    }

    /// The folder `at` is one the line stands in now: inside the lines of
    /// another shell it is theirs alone if it is new, and outside them it
    /// is the line's own from here on.
    fn stands_in(&mut self, at: u32, new: bool) {
        let inside = self.region.as_ref().is_some_and(|lines| !lines.own);
        if !inside && !self.foreign.iter().any(|only| *only) {
            return;
        }
        if self.foreign.len() < self.dirs.len() {
            self.foreign.resize(self.dirs.len(), false);
        }
        match inside {
            true if new => self.foreign[at as usize] = true,
            true => {}
            false => self.foreign[at as usize] = false,
        }
    }

    /// Where the line stands is not what its `cd`s say from here on:
    /// every folder so far is one it may stand in.
    fn lose(&mut self) {
        self.cur = self.all();
        self.pending = Places::none();
        self.narrow = self.boring;
        self.pending_narrow = false;
        self.pushed = None;
        self.old = Old::Unknown;
        self.old_pending = Old::Nowhere;
    }

    /// A `cd` has moved the line from one of the folders `before`, or
    /// may have: there `cd -` leads back to. `only`: the commands behind
    /// it run only where it did move.
    fn moved_from(&mut self, before: Places, only: bool) {
        match only {
            true => {
                let old = std::mem::replace(&mut self.old, Old::Known(before));
                self.old_pending.join(old);
            }
            false => self.old.join(Old::Known(before)),
        }
    }

    /// Whether the words of this simple command are, or may be, words of
    /// a list that only reads as commands: a test (`[[ a && cd x ]]`),
    /// arithmetic (`(( a && cd ))`, `echo $(( a && cd ))`, `$[ a && cd
    /// ]`). A `cd` among them moves nothing. Followed from word to word,
    /// each to where it closes.
    fn quiet(&mut self, words: &[String]) -> bool {
        let mut quiet = self.tested || self.counted > 0 || self.bracketed > 0;
        let count = |word: &str, open: char, close: char| {
            word.chars().fold(0i32, |sum, c| {
                sum + i32::from(c == open) - i32::from(c == close)
            })
        };
        for word in words {
            if word.trim_start_matches('(') == "[[" {
                self.tested = true;
            } else if word == "]]" {
                self.tested = false;
            }
            if self.counted > 0 || word.contains("((") {
                self.counted = (self.counted + count(word, '(', ')')).max(0);
                quiet = true;
            }
            if self.bracketed > 0 || word.contains("$[") {
                self.bracketed = (self.bracketed + count(word, '[', ']')).max(0);
                quiet = true;
            }
            quiet |= self.tested;
        }
        quiet
    }

    /// What closes what is not known: the same, and no parenthesis that
    /// is open gives the line back where it stood.
    fn confuse(&mut self) {
        self.lose();
        self.stack.clear();
        self.lists = 0;
    }

    fn mark(&mut self, mark: Mark) {
        match mark {
            Mark::Opens(_) if self.stack.len() >= DEPTH => self.confuse(),
            Mark::Opens(true) => {
                self.work += 1;
                self.stack.push(Frame::Shell {
                    cur: self.cur.clone(),
                    pending: std::mem::replace(&mut self.pending, Places::none()),
                    narrow: (self.narrow, std::mem::take(&mut self.pending_narrow)),
                    pushed: self.pushed.clone(),
                    old: (
                        self.old.clone(),
                        std::mem::replace(&mut self.old_pending, Old::Nowhere),
                    ),
                    cases: self.cases,
                });
            }
            Mark::Opens(false) => {
                self.lists += 1;
                self.stack.push(Frame::List { cases: self.cases });
            }
            Mark::Closes => {
                // With none open it closes a shell that opened in front
                // of this text; in a `case` it may be the end of a
                // pattern this did not take for one.
                if self
                    .stack
                    .last()
                    .is_none_or(|frame| self.cases > frame.cases())
                {
                    return self.confuse();
                }
                match self.stack.pop() {
                    Some(Frame::Shell {
                        cur,
                        pending,
                        narrow,
                        pushed,
                        old,
                        ..
                    }) => {
                        self.cur = cur;
                        self.pending = pending;
                        (self.narrow, self.pending_narrow) = narrow;
                        self.pushed = pushed;
                        (self.old, self.old_pending) = old;
                    }
                    Some(Frame::List { .. }) => self.lists -= 1,
                    None => {}
                }
            }
            Mark::Case => self.cases += 1,
            Mark::Esac => {
                let floor = self.stack.last().map_or(0, Frame::cases);
                if self.cases > floor {
                    self.cases -= 1;
                }
            }
            Mark::Loop => self.loops += 1,
            Mark::Done => self.loops = self.loops.saturating_sub(1),
            Mark::If | Mark::Fi => {}
        }
    }

    /// The lines of a here-document are run by what they feed, in the
    /// folder that started in: they start with a command that is one of
    /// them (`document`), and are over with one that is none.
    fn lines_for(&mut self, document: bool) {
        match (document, self.region.is_some()) {
            (true, false) => self.enter_lines(),
            (false, true) => self.leave_lines(),
            _ => {}
        }
    }

    /// The lines of a here-document start: what runs them started where
    /// the command they feed stood, or in any folder so far when that is
    /// not known.
    fn enter_lines(&mut self) {
        // What they feed is not known: the shell of the line, for all
        // this knows.
        let code = !self.fed.is_empty() && std::mem::take(&mut self.fed_code);
        let own = self.fed.is_empty() || std::mem::take(&mut self.fed_own);
        let start = match self.fed.is_empty() {
            true => self.all(),
            false => std::mem::replace(&mut self.fed, Places::none()),
        };
        self.region = Some(Lines {
            cur: std::mem::replace(&mut self.cur, start.clone()),
            pending: std::mem::replace(&mut self.pending, Places::none()),
            narrow: (self.narrow, std::mem::take(&mut self.pending_narrow)),
            start,
            own,
            code,
        });
        self.narrow = self.boring;
        self.old = Old::Unknown;
        self.old_pending = Old::Nowhere;
    }

    /// They are over: the line stands where it stood, or, were it the
    /// shell of the line that ran them (`. /dev/stdin <<EOF`), where a
    /// `cd` in them led.
    fn leave_lines(&mut self) {
        let Some(lines) = self.region.take() else {
            return;
        };
        // Run by another program, they moved that program and no shell
        // of the line.
        let moved: Vec<u32> = match lines.own {
            true => self
                .cur
                .iter()
                .filter(|place| !lines.start.has(*place))
                .collect(),
            false => Vec::new(),
        };
        self.work += self.cur.len() as u64;
        self.cur = lines.cur;
        self.cur.add(&moved);
        self.pending = lines.pending;
        self.fed = Places::none();
        self.narrow = lines.narrow.0 || (!moved.is_empty() && self.boring);
        self.pending_narrow = lines.narrow.1;
        self.old = Old::Unknown;
        self.old_pending = Old::Nowhere;
        self.settle();
    }
}

/// Where a line stood before the last `cd` that moved it, for `cd -`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Old {
    /// No command stands where this would say it.
    Nowhere,
    /// In one of these folders.
    Known(Places),
    /// Not known: what the shell was started with, or a `cd` this did
    /// not follow.
    Unknown,
}

impl Old {
    /// Either this or `other`.
    fn join(&mut self, other: Old) {
        *self = match (std::mem::replace(self, Old::Nowhere), other) {
            (Old::Unknown, _) | (_, Old::Unknown) => Old::Unknown,
            (Old::Nowhere, known) | (known, Old::Nowhere) => known,
            (Old::Known(mut these), Old::Known(those)) => {
                these.join(&those);
                Old::Known(these)
            }
        };
    }
}

/// Whether the lines of a here-document this command is fed are no lines
/// of a shell: code for an interpreter it names, or text for `cat` or
/// `tee`.
fn fed_code(placed: &Placed) -> bool {
    let Some(at) = program_at(placed) else {
        return false;
    };
    let base = base_name(&placed.words[at]);
    base.starts_with("python")
        || INTERPRETERS.contains(&base.as_str())
        || matches!(base.as_str(), "cat" | "tee")
}

/// Whether the shell of the line may run the lines of a here-document
/// this command is fed: `.`, `source` and `eval` (which read them as its
/// own commands), a program the shell works out, and one of the shell's
/// own words around other commands (`while read l; do eval "$l"; done
/// <<EOF`). Any other program runs them itself, if it runs them at all.
fn runs_its_lines(placed: &Placed) -> bool {
    let words = &placed.words;
    let own = |word: &str| {
        matches!(
            word.trim_start_matches(['(', '{', '\\']),
            "." | "source" | "eval"
        )
    };
    if words.iter().any(|word| own(word)) {
        return true;
    }
    let Some(at) = program_at(placed) else {
        return true;
    };
    let program = words[at].trim_start_matches('\\');
    program.contains(['$', '`'])
        || program.starts_with(['(', '{'])
        || matches!(
            program,
            "while"
                | "until"
                | "for"
                | "if"
                | "case"
                | "select"
                | "function"
                | "done"
                | "fi"
                | "esac"
                | "}"
                | "then"
                | "else"
                | "do"
                | "time"
                | "!"
                | "builtin"
                | "command"
                | "exec"
                | "coproc"
        )
        || program.ends_with("()")
}

/// Whether `word` uses the variable `name`: `$name`, `${name}`.
fn names_variable(word: &str, name: &str) -> bool {
    let mut from = 0usize;
    while let Some(found) = word[from..].find('$') {
        let at = from + found + 1;
        from = at;
        let rest = &word[at..];
        let rest = rest.strip_prefix('{').unwrap_or(rest);
        if rest.strip_prefix(name).is_some_and(|behind| {
            !behind
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        }) {
            return true;
        }
    }
    false
}

/// `word` with every variable in it taken out, where one stands behind
/// its start (`~/.ssh/$sub` is `~/.ssh/`): `None` for a word with none
/// there.
fn without_variables(word: &str) -> Option<String> {
    let first = word.find('$')?;
    if first == 0 && !word[1..].contains('$') {
        return None;
    }
    let mut out = String::with_capacity(word.len());
    let mut chars = word.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('{') => {
                for inner in chars.by_ref() {
                    if inner == '}' {
                        break;
                    }
                }
            }
            Some('(') => return None,
            _ => {
                while chars
                    .peek()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
                {
                    chars.next();
                }
            }
        }
    }
    (out != word && !out.is_empty()).then_some(out)
}

/// The variables a line changes in a way that is not followed, and
/// whether that may be any of them:
///
/// - `unset d`, `read d`, `mapfile d`, `getopts … d`, `printf -v d`;
/// - `d=` (empty from there on), `d+=…`, `d[0]=…`, `d=(…)`, and a value
///   the shell works out (`d=$(…)`, `d=$1`, `d=${d%/*}`);
/// - one set in the text of an `eval` or a `trap` that is written out;
/// - one set between `{` and `}` in a line with a pipeline or a job in
///   the background (`{ d=/tmp; } | cat`: each part of a pipeline is a
///   shell of its own, and what it set is gone), or in a command of a
///   pipeline or the background itself.
///
/// Any of them: where the name is worked out (`read $x`, `unset $x`,
/// `declare -n`), and behind `eval`, `source` and `.` with a text that
/// is not written out.
fn clobbered(commands: &[Placed], background: bool) -> (Vec<String>, bool) {
    let name = |word: &str| -> Option<String> {
        let mut chars = word.chars();
        (chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then(|| word.to_string())
    };
    let assigned = |text: &str, out: &mut Vec<String>| {
        let mut start = None;
        for (at, c) in text.char_indices() {
            if c.is_ascii_alphanumeric() || c == '_' {
                start.get_or_insert(at);
                continue;
            }
            if let Some(from) = start.take()
                && (c == '=' || c == '[' || (c == '+' && text[at..].starts_with("+=")))
                && let Some(found) = name(&text[from..at])
            {
                out.push(found);
            }
        }
    };
    // A value the shell works out, or none.
    let computed = |value: &str| {
        value.is_empty()
            || value.starts_with('(')
            || value.contains("$(")
            || value.contains("$__SUB")
            || value.contains('`')
            || value.contains("${")
            || value.match_indices('$').any(|(at, _)| {
                value[at + 1..]
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_ascii_digit() || matches!(c, '@' | '*' | '#' | '?' | '!'))
            })
    };
    let mut out: Vec<String> = Vec::new();
    // A job in the background sets nothing for the line: which command
    // is one is not followed, so with one in the line what any variable
    // holds is not known.
    let mut all = background;
    let mut grouped: Vec<String> = Vec::new();
    let mut depth = 0usize;
    let mut apart = background;
    // What the command in front set, should it turn out to be the first
    // of a pipeline (`d=/tmp | cat`).
    let mut before: Vec<String> = Vec::new();
    for placed in commands {
        let words = &placed.words;
        apart |= placed.piped;
        match placed.piped {
            true => out.append(&mut before),
            false => before.clear(),
        }
        before.extend(set_by(placed));
        for word in &words[..placed.start.min(words.len())] {
            match word.as_str() {
                "{" => depth += 1,
                "}" => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        for word in words {
            let word = word.trim_start_matches('(');
            let Some((left, value)) = word.split_once('=') else {
                continue;
            };
            let left = left.strip_suffix('+').unwrap_or(left);
            let (left, indexed) = match left.split_once('[') {
                Some((left, _)) => (left, true),
                None => (left, false),
            };
            if let Some(found) = name(left)
                && (indexed
                    || word.contains("+=")
                    || computed(value)
                    || placed.piped
                    || names_variable(value, &found))
            {
                out.push(found);
            }
        }
        if depth > 0 {
            grouped.extend(set_by(placed));
        }
        let Some(at) = program_at(placed) else {
            continue;
        };
        if words[at] == "}" {
            depth = depth.saturating_sub(1);
        }
        let rest = &words[at + 1..];
        let worked_out = rest.iter().any(|word| word.contains(['$', '`']));
        match base_name(&words[at]).as_str() {
            "unset" | "read" | "mapfile" | "readarray" | "getopts" => {
                all |= worked_out;
                out.extend(rest.iter().filter_map(|word| name(word)));
            }
            "printf" => {
                if let Some(v) = rest.iter().position(|word| word == "-v") {
                    match rest.get(v + 1).and_then(|word| name(word)) {
                        Some(found) => out.push(found),
                        None => all = true,
                    }
                }
            }
            "declare" | "typeset" | "local" | "export" | "readonly" => {
                all |= rest
                    .iter()
                    .take_while(|word| word.starts_with('-'))
                    .any(|option| option.contains('n'));
            }
            "eval" | "trap" | "let" => {
                all |= worked_out;
                for word in rest {
                    assigned(word, &mut out);
                    // `eval unset d`, `eval "read d"`.
                    out.extend(
                        word.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                            .filter_map(name),
                    );
                }
            }
            "source" | "." => all = true,
            _ => {}
        }
    }
    if apart {
        out.append(&mut grouped);
    }
    out.sort_unstable();
    out.dedup();
    (out, all)
}

/// Whether `said` (see [`spelled`]) puts a command in the background: an
/// `&` that is no part of `&&`, `&>`, `>&`, `<&` or `|&`.
fn in_background(said: &str) -> bool {
    let bytes = said.as_bytes();
    bytes.iter().enumerate().any(|(at, byte)| {
        *byte == b'&'
            && !matches!(bytes.get(at + 1), Some(b'&' | b'>'))
            && !at
                .checked_sub(1)
                .is_some_and(|before| matches!(bytes[before], b'&' | b'>' | b'<' | b'|'))
    })
}

/// A word without the quotes and backslashes in it, where it has any:
/// the text of an `eval` is read by a shell once more (`eval "c''d x"`).
/// With a `$'…'` in it, also as that shell reads the escapes of one
/// (`eval "$'c\x64' x"` is `cd x`): for what a text may say, not what
/// it is.
fn respelled_word(word: &str) -> std::borrow::Cow<'_, str> {
    if !word.contains(['\'', '"', '\\']) {
        return std::borrow::Cow::Borrowed(word);
    }
    let mut said = String::with_capacity(word.len());
    unquoted(word, &mut said);
    if word.contains("$'") {
        said.push(' ');
        unquoted(&crate::ansi_c_decoded(word), &mut said);
    }
    std::borrow::Cow::Owned(said)
}

/// `text` added to `said` without its quotes and backslashes: `$"…"` and
/// `$'…'` are quotes with a `$` in front, and a line goes on behind a
/// backslash at its end.
fn unquoted(text: &str, said: &mut String) {
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {}
            '$' if matches!(chars.peek(), Some('"' | '\'')) => {}
            '\\' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
            }
            c => said.push(c),
        }
    }
}

/// The texts the words of an `eval`, a `trap` or a here-string may be
/// to the shell that reads them once more: with every backslash taken
/// out (`eval c\\d x`), and, where they have a `$'…'`, with those only
/// that double quotes take out, so that the escapes of the `$'…'` are
/// still there to read (`eval "\$'c\x64' x"` and `eval "$'c\x64' x"`
/// are `cd x`).
fn read_again(words: &[String]) -> Vec<String> {
    let plain: Vec<String> = words.iter().map(|word| unescape(word)).collect();
    let mut texts = vec![plain.join(" ")];
    if words.iter().any(|word| word.contains("$'")) {
        let quoted: Vec<String> = words
            .iter()
            .map(|word| {
                let mut out = String::with_capacity(word.len());
                let mut chars = word.chars().peekable();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' if matches!(chars.peek(), Some('$' | '`' | '"' | '\\' | '\n')) => {
                            out.extend(chars.next().filter(|next| *next != '\n'));
                        }
                        c => out.push(c),
                    }
                }
                out
            })
            .collect();
        let quoted = quoted.join(" ");
        if quoted != texts[0] {
            texts.push(quoted);
        }
    }
    texts
}

/// The text of a line with what its names are told by, however they are
/// written: without quotes and backslashes (`c''d`, `c\d`, `c"d"`, a
/// backslash at the end of a line), and with the words as the reader
/// took them where the line has a `$'…'` in it (`$'c\x64'`), and the
/// text with every `$'…'` read as one.
pub(crate) fn spelled(command: &str, commands: &[Placed]) -> String {
    let mut said = String::with_capacity(command.len());
    unquoted(command, &mut said);
    // A `$'…'` wherever it stands, as a shell reads its escapes: in a
    // text that is read once more it is one (`eval "$'c\x64' x"`,
    // `trap "$'c\x64' x" DEBUG`).
    if command.contains("$'") {
        crate::work(command.len() / 2);
        said.push(' ');
        unquoted(&crate::ansi_c_decoded(command), &mut said);
    }
    // And the words as the reader took them, whatever they were written
    // with: what the text says is never decided by its characters alone.
    for placed in commands {
        for word in &placed.words {
            said.push(' ');
            said.push_str(&respelled_word(word));
        }
    }
    said
}

/// `text` (see [`spelled`]) without the files `ssh`, `scp` and `sftp` are
/// told to use by an option: the key and the list of known hosts of `ssh -i
/// ~/.ssh/key -o UserKnownHostsFile=~/.ssh/hosts host`. They are files, and
/// say nothing about where a line stands: `cd "$(mktemp -d)"` in front of
/// such a command does not lead to `~/.ssh`.
///
/// Also where the options are kept for later (`S="ssh -i …"`, `K="-i …"`),
/// and for a key in a variable that is used for nothing else (`K=~/.ssh/key;
/// ssh -i $K host`). Only the option's own value is left out: the same path
/// anywhere else in the line counts, and so do the files a `scp` copies.
fn without_ssh_files(text: &str) -> std::borrow::Cow<'_, str> {
    if !["-i", "-o", "-F"]
        .iter()
        .any(|option| text.contains(option))
    {
        return std::borrow::Cow::Borrowed(text);
    }
    crate::work(text.len() / 2);
    // Options with a value: those all three programs share, and the
    // others of `ssh` (`-p` and `-R` are other options of the others).
    const SHARED: &str = "cFiJloPS";
    const SSH: &str = "BbcDEeFIiJLlmOoPpQRSWw";
    // Behind which options the word stands, and whether it is the value
    // of the one in front of it.
    let mut options: Option<&str> = None;
    let mut value = false;
    let mut cut: Vec<std::ops::Range<usize>> = Vec::new();
    let mut keys: Vec<&str> = Vec::new();
    let mut at = 0usize;
    for piece in text.split_inclusive(char::is_whitespace) {
        let from = at;
        at += piece.len();
        let word = piece.trim_end();
        if !word.is_empty() {
            // Up to where the command ends (`-i key; cd x`).
            let end = word.find([';', '|', '&', ')', '<', '>', '`']);
            let own = &word[..end.unwrap_or(word.len())];
            let mut starts = false;
            if options.is_some() && value {
                cut.push(from..from + own.len());
                if let Some(name) = own.strip_prefix('$') {
                    let name = name
                        .strip_prefix('{')
                        .and_then(|name| name.strip_suffix('}'))
                        .unwrap_or(name);
                    if is_name(name) && keys.len() < 8 && !keys.contains(&name) {
                        keys.push(name);
                    }
                }
                value = false;
            } else {
                // The first word of a command, or of a text that is kept
                // (`x=$(ssh`, `S=ssh`, `S=(ssh`, `K=-i`).
                let first = word
                    .rfind(['=', '(', ';', '|', '&', '`'])
                    .map_or(word, |start| &word[start + 1..]);
                let program = first.rsplit('/').next().unwrap_or(first);
                starts = matches!(program, "ssh" | "scp" | "sftp");
                match program {
                    "ssh" => options = Some(SSH),
                    "scp" | "sftp" => options = Some(SHARED),
                    _ => {
                        let kept = assignment(word).is_some_and(|(_, value)| {
                            ["-i", "-o", "-F"]
                                .iter()
                                .any(|option| value.trim_start_matches('(') == *option)
                        });
                        let letters = match kept {
                            true => {
                                options = Some(SHARED);
                                first.strip_prefix('-')
                            }
                            false => own.strip_prefix('-'),
                        };
                        match (options, letters) {
                            (Some(known), Some(letters)) => {
                                // `-i key`, `-qi key`, `-ikey`,
                                // `-oIdentityFile=key`.
                                let taking = letters.find(|c| known.contains(c));
                                value = taking.is_some_and(|taking| taking + 1 == letters.len());
                                if !kept && taking.is_some() && !value {
                                    cut.push(from..from + own.len());
                                }
                            }
                            // The host, or what a `scp` copies.
                            _ => options = None,
                        }
                    }
                }
            }
            // Behind the end of the command stands another one, which has
            // no options yet (`-i key;ls -i x`).
            if end.is_some() && !starts {
                options = None;
                value = false;
            }
        }
        if piece.ends_with('\n') {
            options = None;
            value = false;
        }
    }
    if cut.is_empty() {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    for range in cut {
        out.push_str(&text[last..range.start]);
        last = range.end;
    }
    out.push_str(&text[last..]);
    // A key in a variable, where that was all it was used for.
    for name in keys {
        crate::work(out.len() / 2);
        if names_variable(&out, name) {
            continue;
        }
        let set = format!("{name}=");
        let kept: String = out
            .split_inclusive(char::is_whitespace)
            .map(|piece| match piece.strip_prefix(set.as_str()) {
                Some(rest) => {
                    let end = rest
                        .find(|c: char| c.is_whitespace() || ";|&()<>`".contains(c))
                        .unwrap_or(rest.len());
                    &rest[end..]
                }
                None => piece,
            })
            .collect();
        out = kept;
    }
    std::borrow::Cow::Owned(out)
}

/// Whether `word` is a name a variable may have.
fn is_name(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with(|c: char| c.is_ascii_digit())
        && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether `word` is no name written out: the shell works out what it is
/// (`$x`, `` `x` ``, `{cd,}`, `c?`, `c[d]`), so it may be any name: `cd`,
/// `pushd`, `popd`, `CDPATH`. The words `[`, `[[`, `{` and `}` are the shell's own.
pub(crate) fn worked_out(word: &str) -> bool {
    !matches!(word, "[" | "[[" | "{" | "}") && word.contains(['$', '`', '{', '*', '?', '['])
}

/// The word of a command that starts at `at` which the shell works out
/// and which may be its program: the program itself, or the one behind
/// `builtin`, `command` and a program that runs another (`builtin
/// {cd,} x`, `command $go x`, `env -i c{d,} x`).
pub(crate) fn odd_program<S: AsRef<str>>(words: &[S], at: usize) -> Option<usize> {
    let mut at = at;
    for _ in 0..8 {
        let word = words.get(at)?.as_ref();
        if worked_out(word.trim_start_matches('(')) {
            return Some(at);
        }
        let base = base_name(word);
        let valued: &[&str] = match base.as_str() {
            "builtin" | "command" | "nohup" | "setsid" | "chrt" | "taskset" | "eval" => &[],
            base => wrapper_options(base)?,
        };
        at += 1;
        while let Some(word) = words.get(at).map(AsRef::as_ref) {
            if word.starts_with('-') && !worked_out(word) {
                at += 1 + usize::from(valued.contains(&word));
            } else if base == "env" && is_assignment(word) {
                at += 1;
            } else {
                break;
            }
        }
    }
    None
}

/// Whether a command whose program stands at `at` may move the line by
/// a name the shell works out: its program (see [`odd_program`]), or a
/// word of a text the shell reads once more (`eval "{c,}d x"`, `trap
/// '$go x' DEBUG`, `source /dev/stdin <<< '{cd,} x'`).
pub(crate) fn may_be_a_move<S: AsRef<str>>(words: &[S], at: usize) -> bool {
    if odd_program(words, at).is_some() {
        return true;
    }
    let Some(program) = words.get(at) else {
        return false;
    };
    let rest = &words[at + 1..];
    let again = matches!(
        base_name(program.as_ref()).as_str(),
        "eval" | "trap" | "source" | "."
    ) || rest.iter().any(|word| word.as_ref().starts_with("<<<"));
    again && rest.iter().any(|word| worked_out(word.as_ref()))
}

/// The names a line moves by.
const MOVE_NAMES: [&str; 3] = ["cd", "pushd", "popd"];

/// The names that say where a `cd` leads.
const PLACE_NAMES: [&str; 6] = ["CDPATH", "HOME", "OLDPWD", "PWD", "DIRSTACK", "cdable_vars"];

/// Whether `word`, which the shell works out in part, may come to `name`
/// by what is written of it: its letters fit the name around whatever
/// the shell puts in (`c${x}d`, `c?`, `[c]d`, `CD$x`), and at least one
/// of them is written out, or the name stands in a substitution that is
/// the word (`"$(echo cd)"`). A word that is nothing but a value the
/// line does not show (`$CMD`) is no name.
fn may_spell(word: &str, name: &str) -> bool {
    let pattern = pattern_of(word);
    if !pattern
        .iter()
        .any(|piece| matches!(piece, Piece::Is(c) if c.is_alphanumeric() || *c == '_'))
    {
        return (word.starts_with("$(") || word.starts_with('`')) && word.contains(name);
    }
    // Whether pattern[..i] may be name[..j].
    let name: Vec<char> = name.chars().collect();
    let mut row = vec![false; name.len() + 1];
    row[0] = true;
    for piece in &pattern {
        let mut next = vec![false; name.len() + 1];
        match piece {
            Piece::Is(c) => {
                for j in 0..name.len() {
                    next[j + 1] = row[j] && name[j] == *c;
                }
            }
            _ => {
                let mut open = false;
                for j in 0..=name.len() {
                    open |= row[j];
                    next[j] = open;
                }
            }
        }
        row = next;
    }
    row[name.len()]
}

/// What `word` is in a function called with the words `given`, where it
/// is one of them and nothing else: `$1`, `${2}`, `"$@"`, `$*`,
/// `"${@:2}"`. `None` for any other word.
fn given_for(word: &str, given: &[String]) -> Option<Vec<String>> {
    let inner = word
        .strip_prefix("${")
        .and_then(|inner| inner.strip_suffix('}'))
        .or_else(|| word.strip_prefix('$'))?;
    if matches!(inner, "@" | "*") {
        return Some(given.to_vec());
    }
    if let Some(from) = inner
        .strip_prefix("@:")
        .or_else(|| inner.strip_prefix("*:"))
    {
        let from = from.parse::<usize>().ok()?.max(1);
        return Some(given.get(from - 1..).unwrap_or(&[]).to_vec());
    }
    let place = inner.parse::<usize>().ok().filter(|place| *place > 0)?;
    Some(given.get(place - 1).cloned().into_iter().collect())
}

/// Whether `word` has something in it a function is called with: `$1`,
/// `${2}`, `$@`, `$*`.
fn names_given(word: &str) -> bool {
    let bytes = word.as_bytes();
    bytes.windows(2).any(|pair| {
        pair[0] == b'$'
            && (pair[1].is_ascii_digit() && pair[1] != b'0' || matches!(pair[1], b'@' | b'*'))
    }) || bytes.windows(3).any(|three| {
        three[0] == b'$'
            && three[1] == b'{'
            && (three[2].is_ascii_digit() && three[2] != b'0' || matches!(three[2], b'@' | b'*'))
    })
}

/// `word` in a function called with the words `given`: those words
/// where it is `$1`, `"$@"` and the like by itself, and with them in the
/// place of `$1` … `$9` where they stand in it (`"$1/src"`).
fn with_given(word: &str, given: &[String]) -> Vec<String> {
    if let Some(words) = given_for(word, given) {
        return words;
    }
    let mut out = word.to_string();
    for place in 1..=9usize {
        let value = given.get(place - 1).map_or("", String::as_str);
        for written in [format!("${{{place}}}"), format!("${place}")] {
            if out.contains(&written) {
                out = out.replace(&written, value);
            }
        }
    }
    vec![out]
}

/// How long a line of a text may be that a variable is taken to hold as
/// a command (see `Scan::learn_texts`), and how many of them: what a
/// person writes as a command. (Every line of a megabyte kept in a
/// variable, in every place the variable stands in a word, was more than
/// the machine holds.)
const TEXT_LINE: usize = 1024;
const TEXT_LINES: usize = 32;

/// The lines of `text` a variable may hold as a command.
fn text_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .take(4096)
        .map(str::trim)
        .filter(|line| !line.is_empty() && line.len() <= TEXT_LINE)
        .take(TEXT_LINES)
}

/// The lines a variable holds that is set to what `cat` prints of a
/// here-document (`x=$(cat <<EOF … EOF)`), by the text of the line.
fn cat_texts(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut from = 0usize;
    const OPENS: &str = "=$(cat <<";
    while let Some(found) = text[from..].find(OPENS) {
        let at = from + found;
        from = at + OPENS.len();
        let name: String = text[..at]
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let rest = &text[from..];
        let rest = rest.strip_prefix('-').unwrap_or(rest);
        let Some((tag, lines)) = rest.split_once('\n') else {
            continue;
        };
        let tag = tag.trim();
        if name.is_empty() || tag.is_empty() {
            continue;
        }
        // Its lines that may be a command a person writes: a megabyte
        // kept in a variable is none.
        let body: Vec<&str> = lines
            .lines()
            .take(4096)
            .take_while(|line| line.trim() != tag)
            .filter(|line| line.len() <= TEXT_LINE)
            .take(TEXT_LINES)
            .collect();
        out.push((name, body.join("\n")));
        if out.len() >= 16 {
            break;
        }
    }
    out
}

/// Whether `said` (see [`spelled`]) gives `name` another meaning as a
/// function: `name()`, `name ( )`, `function name`, however spaced.
fn redefined(said: &str, name: &str) -> bool {
    let bytes = said.as_bytes();
    let mut from = 0usize;
    while let Some(found) = said[from..].find(name) {
        let at = from + found;
        from = at + name.len();
        let before = said[..at].trim_end_matches([' ', '\t']);
        let boundary = !said[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_');
        if !boundary {
            continue;
        }
        if before.len() < at && before.ends_with("function") {
            return true;
        }
        let mut next = from;
        let skip = |next: &mut usize| {
            while bytes.get(*next).is_some_and(|b| matches!(b, b' ' | b'\t')) {
                *next += 1;
            }
        };
        skip(&mut next);
        if bytes.get(next) == Some(&b'(') {
            next += 1;
            skip(&mut next);
            if bytes.get(next) == Some(&b')') {
                return true;
            }
        }
    }
    false
}

/// A `cd`, `pushd` or `popd` of a simple command.
#[derive(Debug)]
struct Cd {
    base: String,
    /// The words behind it.
    rest: Vec<String>,
    /// It is the command itself, behind nothing but the shell's own words
    /// that leave what follows it to its outcome (`{`, `then`, `do`, `(`):
    /// not behind `!`, `time`, `builtin`, the header of a function or
    /// the pattern of a `case`, and not the text of an `eval`.
    direct: bool,
}

/// Whether a simple command may move the shell without a `cd` this
/// reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unseen {
    No,
    /// Here: a program the shell works out (`$tool`, `"$@"`).
    Here,
    /// Here, and wherever a later command is one it defined: `eval`,
    /// `source`, `.`.
    Later,
    /// At any command of the line: a `trap` whose text may move it,
    /// `enable` (which may turn the `cd` of the shell off).
    Anywhere,
}

/// The word a simple command's program stands at, behind the shell's own
/// words and the variables set for it.
fn program_at(placed: &Placed) -> Option<usize> {
    let words = &placed.words;
    (placed.start.min(words.len())..words.len()).find(|at| !is_assignment(&words[*at]))
}

fn unseen_move(placed: &Placed) -> Unseen {
    let words = &placed.words;
    // `eval` and `source` wherever they stand: behind a pattern or a
    // word this does not take for the shell's own, too.
    let named = words
        .iter()
        .any(|word| matches!(word.trim_start_matches(['(', '{', '\\']), "eval" | "source"));
    let Some(at) = program_at(placed) else {
        return Unseen::No;
    };
    if odd_program(words, at).is_some() {
        return match named {
            true => Unseen::Later,
            false => Unseen::Here,
        };
    }
    let mut base = base_name(&words[at]);
    let mut next = at + 1;
    if matches!(base.as_str(), "builtin" | "command") {
        while words.get(next).is_some_and(|word| word.starts_with('-')) {
            next += 1;
        }
        let Some(word) = words.get(next) else {
            return Unseen::No;
        };
        base = base_name(word);
        next += 1;
    }
    let moves = |text: &String| {
        let said = respelled_word(text);
        worked_out(text)
            || ["cd", "pushd", "popd", "eval", "source", ". "]
                .iter()
                .any(|word| said.contains(word))
    };
    match base.as_str() {
        "enable" => Unseen::Anywhere,
        "trap" if words[next.min(words.len())..].iter().any(moves) => Unseen::Anywhere,
        "." => Unseen::Later,
        _ if named => Unseen::Later,
        _ => Unseen::No,
    }
}

/// The `cd`s, `pushd`s and `popd`s of a simple command: its own, the one
/// `builtin` or `command` runs, and those in the text of an `eval`.
fn cds_of(placed: &Placed, depth: u8) -> Vec<Cd> {
    let words = &placed.words;
    let moves = |base: &str| matches!(base, "cd" | "pushd" | "popd");
    let mut out = Vec::new();
    // None of the names in its words, and no word the shell works out
    // (which may be one of them where a text is read once more: `eval
    // "{c,}d x"`).
    if !words.iter().any(|word| {
        let said = respelled_word(word);
        said.contains("cd") || said.contains("pushd") || said.contains("popd") || worked_out(word)
    }) {
        return out;
    }
    let from = placed.start.min(words.len());
    let at = program_at(placed);
    // A here-string fed to what the shell of the line may run it with
    // (`source /dev/stdin <<< 'cd x'`, `eval "$(cat)" <<< 'cd x'`, `$run
    // <<< 'cd x'`): its text moves the line, like the text of `eval`.
    if depth < 2 && words.iter().any(|word| word.starts_with("<<<")) && runs_its_lines(placed) {
        for (_, text) in crate::here_strings(&words[from..]).1 {
            for text in read_again(&[text]) {
                for inner in crate::placed(&text, false).commands {
                    out.extend(cds_of(&inner, depth + 1).into_iter().map(|cd| Cd {
                        direct: false,
                        ..cd
                    }));
                }
            }
        }
    }
    // In a text the shell reads once more, a program it works out then
    // may be `cd` (`eval "{cd,} x"`): the word as it is, with the words
    // behind it, for `step` to say what it may be (see
    // `Scan::visible_moves`). (One of the line itself is followed where
    // it stands.)
    if depth > 0
        && let Some(odd) = at.and_then(|at| odd_program(words, at))
    {
        out.push(Cd {
            base: words[odd].clone(),
            rest: words[odd + 1..].to_vec(),
            direct: false,
        });
        return out;
    }
    if let Some(at) = at {
        let base = base_name(&words[at]);
        if moves(&base) {
            // The shell's own, by its name alone (`/usr/bin/cd` moves
            // nothing).
            let own = unescape(&words[at]).trim_start_matches('(') == base;
            let shells = |word: &String| {
                matches!(
                    word.trim_start_matches('('),
                    "" | "{" | "then" | "do" | "else" | "if" | "elif" | "while" | "until"
                )
            };
            out.push(Cd {
                base,
                rest: words[at + 1..].to_vec(),
                direct: own && words[..from].iter().all(shells),
            });
            return out;
        }
        if matches!(base.as_str(), "builtin" | "command")
            && let Some(next) = (at + 1..words.len()).find(|next| !words[*next].starts_with('-'))
            && moves(&base_name(&words[next]))
        {
            out.push(Cd {
                base: base_name(&words[next]),
                rest: words[next + 1..].to_vec(),
                direct: false,
            });
            return out;
        }
        // Behind a program that runs another (`env -i cd x`, `nice cd
        // x`, `exec cd x`): the shell's own `cd` does not run there, but
        // which program runs is the wrapper's to say, so the folder is
        // one more the line may stand in.
        if (wrapper_options(&base).is_some()
            || matches!(
                base.as_str(),
                "nice" | "nohup" | "exec" | "stdbuf" | "setsid" | "ionice" | "chrt" | "taskset"
            ))
            && let Some(next) = (at + 1..words.len()).find(|next| moves(&base_name(&words[*next])))
        {
            out.push(Cd {
                base: base_name(&words[next]),
                rest: words[next + 1..].to_vec(),
                direct: false,
            });
            return out;
        }
        // `trap 'cd x' DEBUG` runs its text when the line does not say.
        if matches!(base.as_str(), "eval" | "trap") && depth < 2 {
            for text in read_again(&words[at + 1..]) {
                for inner in crate::placed(&text, false).commands {
                    out.extend(cds_of(&inner, depth + 1).into_iter().map(|cd| Cd {
                        direct: false,
                        ..cd
                    }));
                }
            }
            return out;
        }
    }
    // `eval` behind a word this does not take apart (`(f() { eval cd x;
    // }`): what its text moves, the line may move.
    if depth < 2
        && let Some(found) = words
            .iter()
            .position(|word| word.trim_start_matches(['(', '{', '\\']) == "eval")
        && Some(found) != at
    {
        for text in read_again(&words[found + 1..]) {
            for inner in crate::placed(&text, false).commands {
                out.extend(cds_of(&inner, depth + 1).into_iter().map(|cd| Cd {
                    direct: false,
                    ..cd
                }));
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    // As it was found before the shell's own words were told from a
    // command's: behind the first word that is none of them.
    if let Some(old) = first_program(words)
        && Some(old) != at
        && moves(&base_name(&words[old]))
    {
        out.push(Cd {
            base: base_name(&words[old]),
            rest: words[old + 1..].to_vec(),
            direct: false,
        });
        return out;
    }
    // Behind a word that may be the shell's own in a form this does not
    // take apart (`(f() { cd x`, `(a|b) cd x`, `coproc cd x`): one that
    // opens or closes something, or a word of the shell's. Taken for a
    // `cd` that may have run; if it is none, the folder is one more a
    // name is looked up in.
    let opens = |word: &String| {
        word.ends_with([')', '{', '('])
            || matches!(
                word.as_str(),
                "then"
                    | "do"
                    | "else"
                    | "!"
                    | "time"
                    | "if"
                    | "elif"
                    | "while"
                    | "until"
                    | "coproc"
            )
    };
    if let Some(found) =
        (1..words.len()).find(|found| moves(&base_name(&words[*found])) && opens(&words[found - 1]))
    {
        out.push(Cd {
            base: base_name(&words[found]),
            rest: words[found + 1..].to_vec(),
            direct: false,
        });
    }
    out
}

/// The variables a simple command sets for the commands behind it: one
/// that is nothing but `NAME=value` words, `export` and the like, and
/// the variable of a `for`. Not `NAME=value program`, which sets it for
/// that program alone, and not a command that is a shell of its own by
/// itself (`(NAME=value)`).
fn set_by(placed: &Placed) -> Vec<String> {
    let words = &placed.words[placed.start.min(placed.words.len())..];
    fn name(word: &str) -> Option<String> {
        assignment(word.trim_start_matches('(')).map(|(name, _)| name.to_string())
    }
    if words.first().is_some_and(|word| word.starts_with('('))
        && !placed.before.contains(&Mark::Opens(true))
    {
        return Vec::new();
    }
    let mut names: Vec<String> = Vec::new();
    let mut at = 0usize;
    while let Some(set) = words.get(at).and_then(|word| name(word)) {
        names.push(set);
        at += 1;
    }
    let Some(program) = words.get(at) else {
        return names;
    };
    match base_name(program).as_str() {
        "export" | "declare" | "local" | "readonly" | "typeset" => words[at + 1..]
            .iter()
            .filter_map(|word| name(word))
            .collect(),
        "for" | "select" => words.get(at + 1).cloned().into_iter().collect(),
        _ => Vec::new(),
    }
}

/// The folder above `path` (written one way, see [`Scan::at`]); `/` is
/// its own.
fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(end) => &path[..end],
    }
}

/// The index of a simple command's program: after assignments
/// (`NAME=value`) and keywords (`if`, `then`, `do` …).
fn first_program(words: &[String]) -> Option<usize> {
    words.iter().position(|w| {
        let w = w.trim_start_matches(['(', '{']);
        !w.is_empty() && !is_assignment(w) && !KEYWORDS.contains(&w)
    })
}

/// A program's name as the shell finds it: no path, no backslashes, no
/// opening parenthesis (`(cat …)`).
fn base_name(word: &str) -> String {
    let word = unescape(word);
    let word = word.trim_start_matches(['(', '{']);
    word.rsplit('/').next().unwrap_or(word).to_string()
}

/// `NAME=value` (or `NAME+=value`): the name and the value.
fn assignment(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    let name = name.strip_suffix('+').unwrap_or(name);
    let mut chars = name.chars();
    let first = chars.next()?;
    ((first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then_some((name, value))
}

fn is_assignment(word: &str) -> bool {
    assignment(word).is_some()
}

/// `-uVALUE` / `--user=VALUE` / `-u`: the option and a value written in
/// the same word.
fn split_option(arg: &str, options: &[&str]) -> (String, Option<String>) {
    if arg.starts_with("--") {
        return match arg.split_once('=') {
            Some((o, v)) => (o.to_string(), Some(v.to_string())),
            None => (arg.to_string(), None),
        };
    }
    if arg.len() > 2 && arg.is_char_boundary(2) && options.contains(&&arg[..2]) {
        return (arg[..2].to_string(), Some(arg[2..].to_string()));
    }
    (arg.to_string(), None)
}

/// How a searcher or copier reads folders, given its options.
fn reads_of(base: &str, args: &[String]) -> Reads {
    if base == "tar" || base == "bsdtar" {
        // Extracting or listing reads the archive, not the names given.
        let old_style = args
            .first()
            .filter(|a| !a.starts_with('-') && a.chars().all(|c| c.is_ascii_alphabetic()));
        let extracts = old_style.is_some_and(|a| a.contains(['x', 't']))
            || args.iter().any(|a| {
                matches!(a.as_str(), "--extract" | "--get" | "--list")
                    || (a.starts_with('-') && !a.starts_with("--") && a.contains(['x', 't']))
            });
        return if extracts {
            Reads::Files
        } else {
            Reads::Folders
        };
    }
    if FOLDER_READERS.contains(&base) {
        return Reads::Folders;
    }
    let short = |c: char| {
        args.iter()
            .any(|a| a.starts_with('-') && !a.starts_with("--") && a[1..].contains(c))
    };
    if RECURSIVE_WITH_FLAG.contains(&base) {
        let recursive = short('r')
            || short('R')
            || args.iter().any(|a| {
                a == "--recursive" || a == "--dereference-recursive" || a == "--directories=recurse"
            })
            || args.windows(2).any(|w| w[0] == "-d" && w[1] == "recurse");
        return if recursive {
            Reads::Folders
        } else {
            Reads::Files
        };
    }
    if SKIP_HIDDEN.contains(&base) {
        let hidden = short('u')
            || short('.')
            || args
                .iter()
                .any(|a| a == "--hidden" || a == "--unrestricted" || a == "--all-types");
        return if hidden {
            Reads::Folders
        } else {
            Reads::HiddenFolders
        };
    }
    Reads::Files
}

/// Whether `xargs` in these words runs a program that reads.
fn xargs_reads(words: &[String]) -> bool {
    let Some(at) = words.iter().position(|w| base_name(w) == "xargs") else {
        return false;
    };
    let options = wrapper_options("xargs").unwrap_or(&[]);
    let mut j = at + 1;
    while let Some(arg) = words.get(j) {
        if arg.len() > 1 && arg.starts_with('-') {
            let (option, inline) = split_option(arg, options);
            if options.contains(&option.as_str()) && inline.is_none() {
                j += 1;
            }
            j += 1;
            continue;
        }
        break;
    }
    words.get(j).is_some_and(|program| {
        let base = base_name(program);
        !NAMES_ONLY.contains(&base.as_str()) && !KEY_USERS.contains(&base.as_str())
    })
}

/// The file an input redirection in `word` reads (`<file`, `0<file`,
/// `cat<file`); empty when it is the next word (`<` alone). Here-documents,
/// here-strings, process substitution and descriptor copies are not files.
fn input_redirect(word: &str) -> Option<&str> {
    let at = word.find('<')?;
    let rest = &word[at + 1..];
    if rest.starts_with(['<', '(', '&']) {
        return None;
    }
    Some(rest.strip_prefix('>').unwrap_or(rest))
}

/// Whether a word looks like code or a quoted command (it has spaces,
/// quotes, parentheses or joins): paths inside it are looked for.
fn is_code(word: &str) -> bool {
    word.contains(|c: char| c.is_whitespace() || "'\"(),;+".contains(c))
}

/// Path-like pieces of a script or quoted command. The value after `-i`
/// or `IdentityFile` names a key to use and is left out.
fn code_tokens(code: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip = false;
    let mut rest = code;
    // What came right before the piece (a space, a quote …; none at the
    // start), and how many quotes of each kind came before it, to tell a
    // quote that opens a text from one that closes it.
    let mut before: Option<char> = None;
    let (mut singles, mut doubles) = (0usize, 0usize);
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| c.is_whitespace() || "'\"(),;+=<>|&`".contains(c))
            .unwrap_or(rest.len());
        let raw = &rest[..end];
        let after = &rest[end..];
        // A substitution that starts the code or a quoted text in it
        // (`s/.*` of `"s/.*\| (a|b)/x/"`, read with or without its
        // backslash), its `|` before a group.
        let opens = match before {
            None => true,
            Some('"') => doubles % 2 == 1,
            Some('\'') => singles % 2 == 1,
            Some(_) => false,
        };
        let alternative = opens
            && raw.starts_with("s/")
            && after
                .strip_prefix('|')
                .is_some_and(|rest| rest.trim_start().starts_with('('));
        // Followed by a group: `(` right after it, or that `|` and then `(`.
        let called = after.starts_with('(') || alternative;
        before = after.chars().next();
        match before {
            Some('"') => doubles += 1,
            Some('\'') => singles += 1,
            _ => {}
        }
        rest = &rest[end..];
        rest = &rest[rest.chars().next().map_or(0, char::len_utf8)..];
        if raw.is_empty() {
            continue;
        }
        if skip {
            skip = false;
            continue;
        }
        if raw == "-i" || raw.to_ascii_lowercase().ends_with("identityfile") {
            skip = true;
            continue;
        }
        // Right before a group, a pattern and its group: a relative piece
        // whose last part has no letter and no digit (`s/.*` of
        // `s/.*(error|already)/\1/`, and of `"s/.*\| (a|b)/"`) names no
        // file. A path stays one there (`~/.netrc(N)`, `/srv/app/.env*(x)`,
        // `.env(N)`: globs with a qualifier), and so does a word of a shell
        // line before a pipe (`cat sub/.*|(head)`, also in `os.system('…')`
        // or after `""`).
        if called
            && !raw.starts_with(['/', '~', '$', '.'])
            && !raw
                .rsplit('/')
                .next()
                .is_some_and(|last| last.chars().any(char::is_alphanumeric))
        {
            continue;
        }
        // `{home}/.x`, `]}/.x`: what follows the closing brace.
        let token = match raw.rfind('}') {
            Some(at) if !raw.starts_with("${") && raw[at + 1..].starts_with('/') => &raw[at + 1..],
            _ => raw,
        };
        if token.trim_matches('/').is_empty() {
            continue;
        }
        // No letter and no digit in it, and not from a home or a
        // variable: a piece of a pattern, not the name of a file (`.*`
        // in `grep -oP "(?<=password = ).*(?=;)" config.php`, `/.*/` in
        // an `awk` script). A text is no line of a shell: nothing in it
        // is matched against the names of a folder.
        // The same when the piece only starts with such a pattern: `.*/\1/`
        // of `sed "s/.*= *'\([^']*\)'.*/\1/"` is a regular expression and
        // its back-reference, not a folder `.*` with a file `1` in it.
        let first = token.split('/').next().unwrap_or("");
        let pattern_first = !first.chars().any(char::is_alphanumeric)
            && first.contains(['*', '?', '[', '+', '^', '\\']);
        if !token.starts_with(['~', '$'])
            && (!token.chars().any(char::is_alphanumeric) || pattern_first)
        {
            continue;
        }
        if token.contains('/') || token.starts_with(['.', '~', '$']) {
            out.push(token.to_string());
        }
    }
    out
}

/// Paths a script builds from parts (`os.path.join(home, '.ssh',
/// 'id_rsa')`, `Path.home() / '.codex' / 'auth.json'`): each hidden name
/// joined with up to five names after it.
fn joined_names(code: &str) -> Vec<String> {
    let names: Vec<&str> = code
        .split(|c: char| c.is_whitespace() || "'\"(),;+=<>|&`/[]{}".contains(c))
        .filter(|n| !n.is_empty())
        .collect();
    let mut out = Vec::new();
    for (i, name) in names.iter().enumerate() {
        // A hidden name: not a piece of a pattern (`.*` in `/.*/
        // {print}`), which has no letter in it.
        if !name.starts_with('.')
            || *name == "."
            || *name == ".."
            || !name.chars().any(char::is_alphanumeric)
        {
            continue;
        }
        for len in 2..=6 {
            if i + len > names.len() {
                break;
            }
            out.push(names[i..i + len].join("/"));
        }
    }
    out
}

/// A word as the shell reads it: backslashes removed, an unmatched `)`
/// at the end dropped (`$(cat x)` split by the outer command).
fn clean_word(word: &str) -> String {
    let mut word = unescape(word.trim());
    word.truncate(word.len() - crate::unmatched_closes(&word));
    word
}

/// `~`, `~/…`, `$HOME`, `${HOME}`, `$HOME/…`: the part after the home.
fn home_rest(form: &str) -> Option<&str> {
    if form == "~" {
        return Some("");
    }
    if let Some(rest) = form.strip_prefix("~/") {
        return Some(rest);
    }
    var_rest(form, "HOME")
}

/// A path written from where the line stands, as the name it is from
/// there: `~+/x`, `$PWD/x` and `$(pwd)/x` are `./x`, and `$(dirname
/// "$PWD")/x` is `../x`. `None` for any other word, and for those alone
/// (`cd ~+` moves nowhere that is not followed already).
fn from_where_it_stands(word: &str) -> Option<String> {
    const HERE: [&str; 5] = ["~+", "${PWD}", "$PWD", "$(pwd)", "`pwd`"];
    const ABOVE: [&str; 6] = [
        "$(dirname $PWD)",
        "$(dirname ${PWD})",
        "$(dirname $(pwd))",
        "$(dirname ~+)",
        "`dirname $PWD`",
        "`dirname ${PWD}`",
    ];
    let word: String = word.chars().filter(|c| !matches!(c, '"' | '\'')).collect();
    let rest = |prefix: &str| {
        word.strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('/'))
            .map(str::to_string)
    };
    if let Some(rest) = ABOVE.iter().find_map(|prefix| rest(prefix)) {
        return Some(format!("../{rest}"));
    }
    if ABOVE.contains(&word.as_str()) {
        return Some("..".to_string());
    }
    HERE.iter()
        .find_map(|prefix| rest(prefix))
        .map(|rest| format!("./{rest}"))
}

/// `~-`, `~+`, `~2` and what stands behind them (`~-/gh/hosts.yml`): a
/// folder the shell keeps, with the path under it.
fn kept_rest(form: &str) -> Option<&str> {
    let rest = form.strip_prefix('~')?;
    let name = rest.split('/').next().unwrap_or(rest);
    let kept = matches!(name, "+" | "-")
        || (!name.is_empty()
            && name
                .trim_start_matches(['+', '-'])
                .chars()
                .all(|c| c.is_ascii_digit())
            && name.chars().any(|c| c.is_ascii_digit()));
    kept.then(|| rest[name.len()..].trim_start_matches('/'))
}

/// `$NAME`, `${NAME}`, `$NAME/…`: the part after the variable.
fn var_rest<'a>(form: &'a str, name: &str) -> Option<&'a str> {
    for written in [format!("${{{name}}}"), format!("${name}")] {
        if let Some(rest) = form.strip_prefix(written.as_str()) {
            if rest.is_empty() {
                return Some("");
            }
            if let Some(rest) = rest.strip_prefix('/') {
                return Some(rest);
            }
        }
    }
    None
}

/// `~user/…`: `/root/…` or `/home/user/…`.
fn tilde_user(form: &str) -> Option<String> {
    let rest = form.strip_prefix('~')?;
    let (user, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if user.is_empty()
        || !user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    {
        return None;
    }
    Some(if user == "root" {
        format!("/root/{tail}")
    } else {
        format!("/home/{user}/{tail}")
    })
}

/// What follows a variable at the start of a word (`$DIR/.env` → `.env`);
/// `None` for a substitution.
fn after_variable(form: &str) -> Option<&str> {
    let rest = form.strip_prefix('$')?;
    let rest = if let Some(braced) = rest.strip_prefix('{') {
        &braced[braced.find('}')? + 1..]
    } else {
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        if end == 0 {
            return None;
        }
        &rest[end..]
    };
    Some(rest.trim_start_matches('/'))
}

/// `command` with each `$( … )`, `` ` … ` ``, `<( … )` and `>( … )` replaced
/// by a variable (`$__SUB`), quotes respected as in
/// [`substitutions`](crate::oscar_self::substitutions). `captured` as for
/// [`store_read`].
fn without_substitutions(command: &str, captured: bool) -> String {
    let chars: Vec<char> = command.chars().collect();
    let mut out = String::with_capacity(command.len());
    let mut i = 0usize;
    for span in crate::substitution_spans(command, captured) {
        // One inside another is replaced with it.
        if span.start < i {
            continue;
        }
        out.extend(&chars[i..span.start.min(chars.len())]);
        // `$(pwd)` is where the line stands, and `$(dirname "$PWD")` the
        // folder above: a path, like `$PWD` itself.
        let inner: String = chars[span.start.min(chars.len())..span.end.min(chars.len())]
            .iter()
            .filter(|c| !matches!(c, '"' | '\''))
            .collect();
        let inner = inner.split_whitespace().collect::<Vec<_>>().join(" ");
        out.push_str(match inner.as_str() {
            "$(pwd)" | "`pwd`" => "$PWD",
            "$(dirname $PWD)" | "$(dirname ${PWD})" | "$(dirname $(pwd))" | "`dirname $PWD`"
            | "`dirname ${PWD}`" => "$PWD/..",
            _ => "$__SUB",
        });
        i = span.end.min(chars.len());
    }
    out.extend(&chars[i..]);
    out
}

/// Brace expansion (`{a,b}`), as many forms as [`MAX_FORMS`]. `${…}` is a
/// variable, not a brace.
///
/// The forms come in the order the shell writes them (the list furthest
/// to the right changes fastest), so the first [`MAX_FORMS`] differ only
/// in the last few lists: those are expanded, and every list in front of
/// them is written once, with its first form. A long text with many
/// lists in it (code, JSON) is read through once, not once for every list.
fn braces(text: &str) -> Vec<String> {
    if !text.contains('{') {
        return vec![text.to_string()];
    }
    Braces::new(text).forms(0, text.chars().count(), 0)
}

/// How deep lists in braces inside lists in braces are expanded; deeper
/// ones are left as they are written.
const MAX_BRACE_DEPTH: usize = 32;

/// A text and the lists in braces in it.
struct Braces {
    chars: Vec<char>,
    /// For each `{` that opens a list (it closes, it has commas of its
    /// own, no `$` stands in front of it): where it closes, and where its
    /// commas are. `None` for every other character.
    lists: Vec<Option<(usize, Vec<usize>)>>,
}

impl Braces {
    fn new(text: &str) -> Self {
        let chars: Vec<char> = text.chars().collect();
        let mut lists: Vec<Option<(usize, Vec<usize>)>> = vec![None; chars.len()];
        // The braces that are open, each with its commas so far.
        let mut open: Vec<(usize, Vec<usize>)> = Vec::new();
        for (at, &c) in chars.iter().enumerate() {
            match c {
                '{' => open.push((at, Vec::new())),
                '}' => {
                    if let Some((start, commas)) = open.pop()
                        && !commas.is_empty()
                        && !(start > 0 && chars[start - 1] == '$')
                    {
                        lists[start] = Some((at, commas));
                    }
                }
                ',' => {
                    if let Some((_, commas)) = open.last_mut() {
                        commas.push(at);
                    }
                }
                _ => {}
            }
        }
        Self { chars, lists }
    }

    /// The first form of `chars[from..to]`: each list replaced by the
    /// first form of its first part.
    fn first(&self, from: usize, to: usize, out: &mut String) {
        // Where to go on after the part being written, and up to where.
        let mut later: Vec<(usize, usize)> = Vec::new();
        let (mut at, mut to) = (from, to);
        loop {
            while at < to {
                match &self.lists[at] {
                    Some((close, commas)) if later.len() < MAX_BRACE_DEPTH => {
                        later.push((close + 1, to));
                        to = commas[0];
                        at += 1;
                    }
                    _ => {
                        out.push(self.chars[at]);
                        at += 1;
                    }
                }
            }
            match later.pop() {
                Some(next) => (at, to) = next,
                None => return,
            }
        }
    }

    /// The forms of `chars[from..to]`, at most [`MAX_FORMS`], in order.
    fn forms(&self, from: usize, to: usize, depth: usize) -> Vec<String> {
        if depth >= MAX_BRACE_DEPTH {
            return vec![self.chars[from..to].iter().collect()];
        }
        // The lists of this text, not those inside them.
        let mut lists = Vec::new();
        let mut at = from;
        while at < to {
            match &self.lists[at] {
                Some((close, _)) => {
                    lists.push(at);
                    at = close + 1;
                }
                None => at += 1,
            }
        }
        // From the right, until there are forms enough: the forms of what
        // stands from `end` on.
        let mut tails = vec![String::new()];
        let mut end = to;
        while tails.len() < MAX_FORMS
            && let Some(start) = lists.pop()
        {
            let Some((close, commas)) = &self.lists[start] else {
                continue;
            };
            let between: String = self.chars[close + 1..end].iter().collect();
            let mut bounds = vec![start];
            bounds.extend(commas);
            bounds.push(*close);
            let mut parts: Vec<String> = Vec::new();
            for pair in bounds.windows(2) {
                if parts.len() >= MAX_FORMS {
                    break;
                }
                parts.extend(self.forms(pair[0] + 1, pair[1], depth + 1));
            }
            let mut next = Vec::new();
            'all: for part in &parts {
                for tail in &tails {
                    if next.len() >= MAX_FORMS {
                        break 'all;
                    }
                    next.push(format!("{part}{between}{tail}"));
                }
            }
            tails = next;
            end = start;
        }
        // Every list in front of those changes only after more forms
        // than are kept.
        let mut head = String::new();
        self.first(from, end, &mut head);
        tails
            .into_iter()
            .map(|tail| format!("{head}{tail}"))
            .collect()
    }
}

/// A path for the approval prompt: control characters replaced, at most
/// 120 characters.
fn shown_safely(path: &str) -> String {
    let clean: String = path
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect();
    if clean.chars().count() > 120 {
        let cut: String = clean.chars().take(119).collect();
        format!("{cut}…")
    } else {
        clean
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn braces_variables_and_redirections() {
        assert_eq!(braces("~/.x/{a,b}"), vec!["~/.x/a", "~/.x/b"]);
        assert_eq!(braces("${HOME}/.env"), vec!["${HOME}/.env"]);
        assert_eq!(braces("{a,{b,c}}d"), vec!["ad", "bd", "cd"]);
        assert_eq!(input_redirect("<~/.env"), Some("~/.env"));
        assert_eq!(input_redirect("cat<f"), Some("f"));
        assert_eq!(input_redirect("0<"), Some(""));
        assert_eq!(input_redirect("<<EOF"), None);
        assert_eq!(input_redirect("<<<"), None);
        assert_eq!(input_redirect("<(ls)"), None);
        assert_eq!(after_variable("$DIR/.env"), Some(".env"));
        assert_eq!(after_variable("${X}/a"), Some("a"));
        assert_eq!(after_variable("$(x)"), None);
        assert_eq!(clean_word("~/.someapp/.env)"), "~/.someapp/.env");
        assert_eq!(clean_word("f(x)"), "f(x)");
        assert_eq!(
            without_substitutions("a $(b $(c) d) `e` <(f) 'x $(y)' \"$(z)\"", false),
            "a $__SUB $__SUB $__SUB 'x $(y)' \"$__SUB\""
        );
    }

    /// Brace expansion as it was written first: the text is copied and
    /// read again for every list in it. Kept to compare with.
    fn braces_one_list_at_a_time(text: &str) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        for i in 0..chars.len() {
            if chars[i] != '{' || (i > 0 && chars[i - 1] == '$') {
                continue;
            }
            let mut depth = 0usize;
            let mut commas = Vec::new();
            let mut close = None;
            for (j, &c) in chars.iter().enumerate().skip(i) {
                match c {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(j);
                            break;
                        }
                    }
                    ',' if depth == 1 => commas.push(j),
                    _ => {}
                }
            }
            let Some(close) = close else {
                continue;
            };
            if commas.is_empty() {
                continue;
            }
            let prefix: String = chars[..i].iter().collect();
            let suffix: String = chars[close + 1..].iter().collect();
            let mut bounds = vec![i];
            bounds.extend(commas);
            bounds.push(close);
            let mut out = Vec::new();
            for pair in bounds.windows(2) {
                let alternative: String = chars[pair[0] + 1..pair[1]].iter().collect();
                for form in braces_one_list_at_a_time(&format!("{prefix}{alternative}{suffix}")) {
                    if out.len() >= MAX_FORMS {
                        return out;
                    }
                    out.push(form);
                }
            }
            return out;
        }
        vec![text.to_string()]
    }

    /// The forms are the ones a list-by-list expansion gives, in the same
    /// order, for every short text of braces, commas and names.
    #[test]
    fn braces_give_the_same_forms_read_once_as_list_by_list() {
        let mut state = 0x0b5e_55ed_u64;
        let mut next = move |n: usize| {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            ((state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) % n as u64) as usize
        };
        const PIECES: [&str; 12] = ["{", "{", "}", "}", ",", ",", "a", "b", "/", "$", ".x", "~"];
        for _ in 0..20_000 {
            let text: String = (0..1 + next(18))
                .map(|_| PIECES[next(PIECES.len())])
                .collect();
            // A list right after one whose part ends in `$`: read list by
            // list it was a variable (`a${c,d}`); the shell expands both.
            if text.contains("$,") || text.contains("$}") {
                continue;
            }
            assert_eq!(braces(&text), braces_one_list_at_a_time(&text), "{text:?}");
        }
        assert_eq!(braces("{a$,b}{c,d}"), vec!["a$c", "a$d", "bc", "bd"]);
    }

    /// Code or JSON in one word has a list in braces every few characters:
    /// it is read through once.
    #[test]
    fn braces_in_a_long_text_are_expanded_quickly() {
        let text = "fn f() { g(a, b); } let x = {\"k\": [1, 2], \"v\": {\"a\": 1, \"b\": 2}};\n"
            .repeat(2000);
        let start = std::time::Instant::now();
        let forms = braces(&text);
        assert_eq!(forms.len(), MAX_FORMS);
        // Every list but the last few is written with its first part.
        assert!(
            forms
                .iter()
                .all(|form| form.starts_with("fn f()  g(a let x = \"k\": [1;\n"))
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn code_tokens_skip_identity_files() {
        assert!(
            code_tokens("print(open('/root/.x/.env').read())").contains(&"/root/.x/.env".into())
        );
        assert!(code_tokens("ssh -i ~/.ssh/id_rsa host").is_empty());
        // A piece of a pattern is no path; a pattern from a home is one.
        assert!(
            code_tokens("(?<=db_password = .).*(?=.;)")
                .iter()
                .all(|t| t != ".*")
        );
        assert!(code_tokens("/.*/ {print}").is_empty());
        assert_eq!(code_tokens("glob('~/.*')"), vec!["~/.*"]);
        assert!(code_tokens("-oIdentityFile=~/.ssh/k").is_empty());
        assert_eq!(
            code_tokens("f\"{home}/.codex/auth.json\""),
            vec!["/.codex/auth.json"]
        );
        assert!(
            joined_names("os.path.join(h, '.codex', 'auth.json')")
                .contains(&".codex/auth.json".to_string())
        );
    }

    #[test]
    fn a_sed_script_names_the_files_of_its_own_commands() {
        let names = |names: &[&str]| Some(names.iter().map(|n| n.to_string()).collect::<Vec<_>>());
        // Addresses, patterns, texts and labels name none.
        for script in [
            "s/^PORT=.*/PORT=8080/",
            "s#=.*#= <set>#g; s/@.*/@x/2p",
            "/^a=.*/,/^b=.*/{s/x/y/;p}",
            "\\,/srv/.*,d",
            "0~3!d;$!N;10q",
            ":a;N;$!ba;s/\\n/ /g",
            "y/abc/xyz/",
            "s/[/]r x/y/",
            "$a server = /srv/.*\\\nr is text too",
            "# r /tmp/a",
        ] {
            assert_eq!(sed_files(script), names(&[]), "{script}");
        }
        assert_eq!(sed_files("1r /tmp/a"), names(&["/tmp/a"]));
        assert_eq!(sed_files("$!{/x/R /tmp/a\n}"), names(&["/tmp/a"]));
        assert_eq!(sed_files("s/[/]/x/;r /tmp/a"), names(&["/tmp/a"]));
        assert_eq!(sed_files(":a;N;ba;w out.txt"), names(&["out.txt"]));
        assert_eq!(
            sed_files("s/a/b/gw out.txt\n/x/I W /tmp/b"),
            names(&["out.txt", "/tmp/b"])
        );
        assert_eq!(sed_files("i\\\ntext\nr /tmp/c"), names(&["/tmp/c"]));
        // One that runs a command, or is not read to its end.
        for script in ["1e date", "s/a/date/e", "s/a/b/ge", "s/a/b", "/a", "k", "s"] {
            assert_eq!(sed_files(script), None, "{script}");
        }
    }

    #[test]
    fn what_a_program_is_told_is_its_first_operand_or_an_options_value() {
        // The words that are it, by their place.
        let places = |line: &str| -> Vec<usize> {
            let words: Vec<String> = line.split(' ').map(str::to_string).collect();
            told(&words[0], &words[1..])
                .iter()
                .enumerate()
                .filter_map(|(at, names)| names.as_ref().map(|_| at))
                .collect()
        };
        assert_eq!(places("grep -rn x src"), [1]);
        assert_eq!(places("grep -A 3 --include *.c x src -i"), [4]);
        assert_eq!(places("grep -m1 -- -x src"), [2]);
        assert_eq!(places("grep -e x -ie y --regexp=z src"), [1, 3, 4]);
        assert_eq!(places("grep -ex src"), [0]);
        assert_eq!(places("grep src -f list"), [0usize; 0]);
        assert_eq!(places("sed -n -i.bak s/a/b/ file"), [2]);
        assert_eq!(places("sed -ne p --expression=p file"), [1, 2]);
        assert_eq!(places("sed -f edit.sed file"), [0usize; 0]);
        assert_eq!(places("awk -F: -v n=1 {print} file -e"), [3]);
        assert_eq!(places("awk -f prog.awk file"), [0usize; 0]);
        assert_eq!(places("rg -g *.rs -tpy x src"), [3]);
        // An option that is not known, or may be one cut short: none.
        for line in [
            "grep -X x src",
            "grep --reg x src",
            "grep --fil=list src",
            "sed --exp p file",
            "awk -W version {print} file",
            "cat x file",
        ] {
            assert_eq!(places(line), [0usize; 0], "{line}");
        }
    }
}
