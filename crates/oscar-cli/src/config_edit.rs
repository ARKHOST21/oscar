//! Every write of `config.toml` goes through here, so what the owner wrote
//! survives a write: comments, blank lines, the order of keys and tables,
//! spacing and quoting, and every key and table the write does not change.
//!
//! - [`save`]: a whole [`FileConfig`] laid over the file as it is (`oscar
//!   model set`, `/model --global` and `!model --global`, `/reasoning
//!   save`, `oscar model alias`, the theme, the approval mode, skill
//!   settings, `oscar import`, `oscar setup`…). The file is read with
//!   `toml_edit`: a value that did not change keeps its line as written; a
//!   changed one keeps its comments and spacing; a removed key hands the
//!   comment lines above it to what follows; new keys go after the last
//!   key of their table (top-level ones before the first table) and new
//!   tables after their siblings, or at the end. The result must read back
//!   as exactly the settings asked for. When it cannot (a file `toml_edit`
//!   refuses, such as a key written twice), the file is written fresh and
//!   the old one kept as `config.toml.bak`.
//! - [`set_in`], [`unset_in`], [`set_list_in`]: one top-level key, on the
//!   text (`oscar config set/unset`, the dashboard, `oscar setup`
//!   sections, the approval rules).
//! - [`write_text`]: the one place config.toml text is written, after it
//!   is checked to parse. Mode 0644: it holds no secrets.

use crate::config::{FileConfig, quote, render_list, write_atomic};
use std::path::{Path, PathBuf};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value};

/// The first line of a config.toml Oscar writes from nothing.
pub(crate) const HEADER: &str =
    "# Oscar configuration. No secrets here: API keys live in credentials.env.\n";

/// Where the previous file goes when a write cannot keep its layout.
pub(crate) const BACKUP: &str = "config.toml.bak";

/// Write `file` to config.toml over what is there (see the module notes).
/// Refused under `--ignore-user-config` (see [`FileConfig::writable`]).
pub(crate) fn save(home: &Path, file: &FileConfig) -> Result<PathBuf, String> {
    FileConfig::writable()?;
    let path = FileConfig::path(home);
    let old = read(&path)?;
    let laid = render_over(old.as_deref(), file);
    no_new_reference(old.as_deref(), &laid.text)?;
    if !laid.kept
        && let Some(old) = old.as_deref().filter(|t| !t.trim().is_empty())
    {
        let backup = home.join(BACKUP);
        write_atomic(&backup, old, 0o644)?;
        tracing::warn!(
            "config.toml could not be updated in place; it was written fresh and the \
             previous file kept as {}",
            backup.display()
        );
    }
    write_atomic(&path, &laid.text, 0o644)?;
    Ok(path)
}

/// Write config.toml text (a whole file), after checking it parses. An
/// empty text becomes the header line.
pub(crate) fn write_text(home: &Path, text: &str) -> Result<PathBuf, String> {
    FileConfig::writable()?;
    FileConfig::parse(text).map_err(|e| format!("refusing to write config.toml: {e}"))?;
    let path = FileConfig::path(home);
    no_new_reference(read(&path)?.as_deref(), text)?;
    let text = if text.trim().is_empty() { HEADER } else { text };
    write_atomic(&path, text, 0o644)?;
    Ok(path)
}

/// In one of Oscar's tool shells, refuses a text with a `${NAME}` that the
/// file does not have yet: it would put a saved key's value into a setting
/// that is shown or sent (a model's name). Those a person wrote stay.
fn no_new_reference(old: Option<&str>, new: &str) -> Result<(), String> {
    if !crate::tool_shell_guard::here() {
        return Ok(());
    }
    match added_reference(old.unwrap_or_default(), new) {
        Some(name) => Err(format!(
            "refused: only a person puts a variable ({name}) into config.toml, and this runs in \
             one of Oscar's tool shells ({} is set). Write the value itself, or run the command \
             in your own terminal.",
            oscar_approval::oscar_self::TOOL_SHELL_VAR
        )),
        None => Ok(()),
    }
}

/// The first `${NAME}` that stands in `new` more often than in `old`.
fn added_reference<'a>(old: &str, new: &'a str) -> Option<&'a str> {
    new.match_indices("${")
        .map(|(at, _)| {
            let rest = &new[at..];
            &rest[..rest.find('}').map_or(rest.len(), |end| end + 1)]
        })
        .find(|name| new.matches(name).count() > old.matches(name).count())
}

/// The file's text, `None` when there is none yet.
fn read(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// A config.toml text and whether the old layout was kept.
#[derive(Debug)]
pub(crate) struct Laid {
    pub text: String,
    /// False when the old text could not be kept (written fresh).
    pub kept: bool,
}

/// `file` as config.toml text, laid over `old` (`None` or blank: a new
/// file, written whole).
pub(crate) fn render_over(old: Option<&str>, file: &FileConfig) -> Laid {
    let fresh = file.render();
    match old.filter(|t| !t.trim().is_empty()) {
        None => Laid {
            text: fresh,
            kept: true,
        },
        Some(old) => match merge(old, &fresh) {
            Some(text) => Laid { text, kept: true },
            None => Laid {
                text: fresh,
                kept: false,
            },
        },
    }
}

/// `old` changed into what `fresh` says, keeping everything of `old` that
/// `fresh` does not change. `None` when `old` cannot be read this way or
/// the result would not read back as `fresh` does.
fn merge(old: &str, fresh: &str) -> Option<String> {
    let mut doc: DocumentMut = old.parse().ok()?;
    let new: DocumentMut = fresh.parse().ok()?;
    if doc.as_table().is_empty() {
        // Only comments: they stay on top, above the new keys.
        let lead = doc.trailing().as_str().unwrap_or("").to_string();
        doc.set_trailing("");
        doc.decor_mut().set_prefix(lead);
    }
    let mut merger = Merger::new(&doc);
    merger.table(doc.as_table_mut(), new.as_table(), true);
    merger.settle(&mut doc);
    let text = doc.to_string();
    let want = FileConfig::parse(fresh).ok()?;
    (FileConfig::parse(&text).ok()? == want).then_some(text)
}

/// `text` with top-level `key` set to the string `value`: its line kept
/// (spacing, a trailing comment) with the new value, or a new line after
/// the last top-level key (before the first table, where it would belong
/// to the table).
pub(crate) fn set_in(text: &str, key: &str, value: &str) -> String {
    match (text.parse::<DocumentMut>(), quote(value).parse::<Value>()) {
        (Ok(mut doc), Ok(value)) if top_level_or_free(&doc, key) => {
            put(doc.as_table_mut(), key, value);
            doc.to_string()
        }
        _ => lines::set_in(text, key, value),
    }
}

/// `text` without top-level `key` (the comment lines above it stay), and
/// whether it was there.
pub(crate) fn unset_in(text: &str, key: &str) -> (String, bool) {
    let Ok(mut doc) = text.parse::<DocumentMut>() else {
        return lines::unset_in(text, key);
    };
    if !doc.get(key).is_some_and(Item::is_value) {
        return (text.to_string(), false);
    }
    let mut merger = Merger::new(&doc);
    merger.remove(doc.as_table_mut(), key);
    merger.settle(&mut doc);
    (doc.to_string(), true)
}

/// `text` with list `key` set to `items` (no items: no key), like
/// [`set_in`].
pub(crate) fn set_list_in(text: &str, key: &str, items: &[String]) -> String {
    if items.is_empty() {
        return unset_in(text, key).0;
    }
    match (
        text.parse::<DocumentMut>(),
        render_list(items).parse::<Value>(),
    ) {
        (Ok(mut doc), Ok(value)) if top_level_or_free(&doc, key) => {
            put(doc.as_table_mut(), key, value);
            doc.to_string()
        }
        _ => lines::set_list_in(text, key, items),
    }
}

/// Whether `key` is a top-level value or not there at all (not a table).
fn top_level_or_free(doc: &DocumentMut, key: &str) -> bool {
    doc.get(key).is_none_or(Item::is_value)
}

/// Set `key` in `table` to `value`, keeping the old value's spacing and
/// trailing comment.
fn put(table: &mut Table, key: &str, mut value: Value) {
    match table.get_mut(key) {
        Some(Item::Value(old)) => {
            *value.decor_mut() = old.decor().clone();
            *old = value;
        }
        _ => {
            value.decor_mut().clear();
            table.insert(key, Item::Value(value));
        }
    }
}

/// Comment lines left without their key or table, and the position of the
/// table they were in (or of the table removed): they go above the next
/// table shown, or at the end.
struct Orphan {
    after: isize,
    text: String,
}

/// One merge: where new top-level tables go, and the comments to place.
struct Merger {
    next: isize,
    orphans: Vec<Orphan>,
}

impl Merger {
    fn new(doc: &DocumentMut) -> Self {
        Self {
            next: last_position(doc.as_item()).unwrap_or(0) + 1,
            orphans: Vec::new(),
        }
    }

    /// Make `old` say what `new` says.
    fn table(&mut self, old: &mut Table, new: &Table, root: bool) {
        // An empty top-level value means unset: one the owner left in the
        // file stays, and none is added.
        let gone: Vec<String> = old
            .iter()
            .filter(|(key, item)| !new.contains_key(key) && !(root && blank(item)))
            .map(|(key, _)| key.to_string())
            .collect();
        for key in gone {
            self.remove(old, &key);
        }
        for (key, item) in new.iter() {
            if let Some(slot) = old.get_mut(key) {
                self.item(slot, item);
            } else if !(root && blank(item)) {
                self.insert(old, key, item, root);
            }
        }
    }

    fn item(&mut self, old: &mut Item, new: &Item) {
        if let (Item::Value(o), Item::Value(n)) = (&mut *old, new) {
            if !same_value(o, n) {
                let decor = o.decor().clone();
                *o = n.clone();
                *o.decor_mut() = decor;
            }
            return;
        }
        if let (Item::Table(o), Item::Table(n)) = (&mut *old, new) {
            self.table(o, n, false);
            return;
        }
        if let (Item::ArrayOfTables(o), Item::ArrayOfTables(n)) = (&mut *old, new) {
            self.array(o, n);
            return;
        }
        // Another kind of item: replaced where the old one was.
        let anchor = last_position(old).unwrap_or_else(|| self.take_next());
        self.orphan_tables(old);
        let mut fresh = new.clone();
        if let Item::Value(v) = &mut fresh {
            v.decor_mut().clear();
        }
        place(&mut fresh, anchor);
        *old = fresh;
    }

    /// Add `key` (absent from `table`): a value after the table's last
    /// one, a table after its siblings (a new top-level one at the end).
    fn insert(&mut self, table: &mut Table, key: &str, item: &Item, root: bool) {
        let mut item = item.clone();
        match &mut item {
            Item::None => return,
            Item::Value(v) => v.decor_mut().clear(),
            Item::Table(_) | Item::ArrayOfTables(_) => {
                let anchor = if root {
                    self.take_next()
                } else {
                    match last_position(&Item::Table(table.clone())) {
                        Some(p) => p,
                        None => self.take_next(),
                    }
                };
                place(&mut item, anchor);
            }
        }
        table.insert(key, item);
    }

    /// Remove `key` from `table`. The comment lines above a value go to the
    /// next value of the table (or the next table); those above a removed
    /// table's header go to the next table.
    fn remove(&mut self, table: &mut Table, key: &str) {
        let keys: Vec<(String, bool)> = table
            .iter()
            .map(|(k, item)| (k.to_string(), item.is_value()))
            .collect();
        let Some(at) = keys.iter().position(|(k, _)| k == key) else {
            return;
        };
        let next = keys[at + 1..]
            .iter()
            .find(|(_, value)| *value)
            .map(|(k, _)| k.clone());
        let here = table.position().unwrap_or(0);
        let Some((removed, item)) = table.remove_entry(key) else {
            return;
        };
        if !item.is_value() {
            self.orphan_tables(&item);
            return;
        }
        let lead = lines_above(removed.leaf_decor().prefix().and_then(|p| p.as_str()));
        if lead.is_empty() {
            return;
        }
        match next.and_then(|k| table.key_mut(&k)) {
            Some(mut k) => {
                let decor = k.leaf_decor_mut();
                let own = decor.prefix().and_then(|p| p.as_str()).unwrap_or("");
                let joined = format!("{lead}{own}");
                decor.set_prefix(joined);
            }
            None if lead.contains('#') => self.orphans.push(Orphan {
                after: here,
                text: lead,
            }),
            None => {}
        }
    }

    /// The comment lines above every table header in `item`, kept.
    fn orphan_tables(&mut self, item: &Item) {
        let mut found = Vec::new();
        each_table(item, &mut |t| {
            let lead = lines_above(t.decor().prefix().and_then(|p| p.as_str()));
            if lead.contains('#') {
                found.push(Orphan {
                    after: t.position().unwrap_or(0),
                    text: lead,
                });
            }
        });
        self.orphans.extend(found);
    }

    /// `[[name]]` entries: unchanged ones kept as they are (matched in
    /// order), changed ones edited in place, removed ones dropped and new
    /// ones added where they stand.
    fn array(&mut self, old: &mut ArrayOfTables, new: &ArrayOfTables) {
        let olds: Vec<Table> = old.iter().cloned().collect();
        let news: Vec<&Table> = new.iter().collect();
        let matched = common(&olds, &news);
        let mut out: Vec<Table> = Vec::new();
        let (mut i, mut j) = (0, 0);
        let ends = matched
            .iter()
            .copied()
            .chain(std::iter::once((olds.len(), news.len())));
        for (mi, mj) in ends {
            let (a, b) = (mi - i, mj - j);
            for k in 0..a.min(b) {
                let mut t = olds[i + k].clone();
                self.table(&mut t, news[j + k], false);
                out.push(t);
            }
            for t in &olds[i + a.min(b)..mi] {
                self.orphan_tables(&Item::Table(t.clone()));
            }
            for t in &news[j + a.min(b)..mj] {
                let anchor = match out.last() {
                    Some(prev) => last_position(&Item::Table(prev.clone())),
                    None => olds.get(i).and_then(Table::position),
                };
                let anchor = anchor.unwrap_or_else(|| self.take_next());
                let mut item = Item::Table((*t).clone());
                place(&mut item, anchor);
                if let Item::Table(t) = item {
                    out.push(t);
                }
            }
            if let Some(t) = olds.get(mi) {
                out.push(t.clone());
            }
            (i, j) = (mi + 1, mj + 1);
        }
        let mut fresh = ArrayOfTables::new();
        for t in out {
            fresh.push(t);
        }
        *old = fresh;
    }

    fn take_next(&mut self) -> isize {
        let n = self.next;
        self.next += 1;
        n
    }

    /// Put the left-over comments above the first table shown after the
    /// one they were in, or at the end of the file.
    fn settle(&mut self, doc: &mut DocumentMut) {
        for orphan in std::mem::take(&mut self.orphans) {
            let mut shown = Vec::new();
            headers(doc.as_table(), &mut Vec::new(), &mut shown);
            // As the file is written: by position, ties in table order.
            shown.sort_by_key(|(pos, _)| *pos);
            let target = shown
                .into_iter()
                .find(|(pos, _)| *pos > orphan.after)
                .map(|(_, path)| path);
            match target.and_then(|path| table_at(doc.as_table_mut(), &path)) {
                Some(t) => {
                    let own = t.decor().prefix().and_then(|p| p.as_str()).unwrap_or("");
                    let joined = format!("{}{own}", orphan.text);
                    t.decor_mut().set_prefix(joined);
                }
                None => {
                    let own = doc.trailing().as_str().unwrap_or("").to_string();
                    doc.set_trailing(format!("{}{own}", orphan.text));
                }
            }
        }
    }
}

/// The whole lines of a decor prefix (comments and blank lines), without
/// the indentation of the line it belonged to.
fn lines_above(prefix: Option<&str>) -> String {
    let prefix = prefix.unwrap_or("");
    match prefix.rfind('\n') {
        Some(end) => prefix[..=end].to_string(),
        None => String::new(),
    }
}

/// An empty string or an empty array.
fn blank(item: &Item) -> bool {
    match item {
        Item::Value(Value::String(s)) => s.value().is_empty(),
        Item::Value(Value::Array(a)) => a.is_empty(),
        _ => false,
    }
}

/// Whether two values say the same, however they are written. A list
/// setting written as an array and the same one joined with `, ` (how
/// Oscar keeps it) count as the same.
fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::String(x), Value::String(y)) => x.value() == y.value(),
        (Value::Integer(x), Value::Integer(y)) => x.value() == y.value(),
        (Value::Float(x), Value::Float(y)) => x.value() == y.value(),
        (Value::Boolean(x), Value::Boolean(y)) => x.value() == y.value(),
        (Value::Datetime(x), Value::Datetime(y)) => x.value() == y.value(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| same_value(p, q))
        }
        (Value::InlineTable(x), Value::InlineTable(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|((kx, vx), (ky, vy))| kx == ky && same_value(vx, vy))
        }
        _ => joined(a).is_some_and(|text| joined(b) == Some(text)),
    }
}

/// A string, or an array of strings joined with `, `.
fn joined(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.value().clone()),
        Value::Array(items) => items
            .iter()
            .map(|i| i.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .map(|items| items.join(", ")),
        _ => None,
    }
}

fn same_item(a: &Item, b: &Item) -> bool {
    match (a, b) {
        (Item::Value(x), Item::Value(y)) => same_value(x, y),
        (Item::Table(x), Item::Table(y)) => same_table(x, y),
        (Item::ArrayOfTables(x), Item::ArrayOfTables(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| same_table(p, q))
        }
        _ => false,
    }
}

fn same_table(a: &Table, b: &Table) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(key, item)| b.get(key).is_some_and(|other| same_item(item, other)))
}

/// The pairs (old index, new index) of the longest run of equal entries
/// both lists have in the same order.
fn common(olds: &[Table], news: &[&Table]) -> Vec<(usize, usize)> {
    let (n, m) = (olds.len(), news.len());
    let mut len = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            len[i][j] = if same_table(&olds[i], news[j]) {
                len[i + 1][j + 1] + 1
            } else {
                len[i + 1][j].max(len[i][j + 1])
            };
        }
    }
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if same_table(&olds[i], news[j]) {
            out.push((i, j));
            i += 1;
            j += 1;
        } else if len[i + 1][j] >= len[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

/// Call `f` on every table in `item` (itself, the tables in it, the
/// entries of an array of tables).
fn each_table(item: &Item, f: &mut dyn FnMut(&Table)) {
    match item {
        Item::Table(t) => {
            f(t);
            for (_, child) in t.iter() {
                each_table(child, f);
            }
        }
        Item::ArrayOfTables(a) => {
            for t in a.iter() {
                f(t);
                for (_, child) in t.iter() {
                    each_table(child, f);
                }
            }
        }
        _ => {}
    }
}

/// The last position of a table in `item`.
fn last_position(item: &Item) -> Option<isize> {
    let mut last = None;
    each_table(item, &mut |t| {
        if let Some(p) = t.position() {
            last = Some(last.map_or(p, |l: isize| l.max(p)));
        }
    });
    last
}

/// Give every table in `item` position `at`: the file shows them at that
/// place, in their own order.
fn place(item: &mut Item, at: isize) {
    match item {
        Item::Table(t) => {
            t.set_position(Some(at));
            for (_, child) in t.iter_mut() {
                place(child, at);
            }
        }
        Item::ArrayOfTables(a) => {
            for t in a.iter_mut() {
                t.set_position(Some(at));
                for (_, child) in t.iter_mut() {
                    place(child, at);
                }
            }
        }
        _ => {}
    }
}

/// One step to a table: a key, or an entry of an array of tables.
#[derive(Clone)]
enum Step {
    Key(String),
    Entry(String, usize),
}

/// The tables written with a header, in table order: (position, path).
fn headers(table: &Table, path: &mut Vec<Step>, out: &mut Vec<(isize, Vec<Step>)>) {
    for (key, item) in table.iter() {
        match item {
            Item::Table(t) => {
                path.push(Step::Key(key.to_string()));
                let shown = !t.is_implicit() || t.iter().any(|(_, i)| i.is_value());
                if shown && !t.is_dotted() {
                    out.push((t.position().unwrap_or(0), path.clone()));
                }
                headers(t, path, out);
                path.pop();
            }
            Item::ArrayOfTables(a) => {
                for (n, t) in a.iter().enumerate() {
                    path.push(Step::Entry(key.to_string(), n));
                    out.push((t.position().unwrap_or(0), path.clone()));
                    headers(t, path, out);
                    path.pop();
                }
            }
            _ => {}
        }
    }
}

fn table_at<'a>(table: &'a mut Table, path: &[Step]) -> Option<&'a mut Table> {
    let (first, rest) = path.split_first()?;
    let next = match first {
        Step::Key(k) => table.get_mut(k)?.as_table_mut()?,
        Step::Entry(k, n) => table.get_mut(k)?.as_array_of_tables_mut()?.get_mut(*n)?,
    };
    if rest.is_empty() {
        Some(next)
    } else {
        table_at(next, rest)
    }
}

/// Line edits for a text `toml_edit` refuses (a key written twice, which
/// the flat reader takes): the same edits, one line at a time.
mod lines {
    use crate::config::{quote, render_list};
    use crate::config_cmd::line_key;

    /// Where the quoted value after `=` ends in `rest` (the text after
    /// `=`): (start of the value, end just past its closing quote).
    fn value_span(rest: &str) -> Option<(usize, usize)> {
        let start = rest.len() - rest.trim_start().len();
        let mut chars = rest[start..].char_indices();
        let (_, quote) = chars.next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let mut escaped = false;
        for (i, c) in chars {
            if quote == '"' && escaped {
                escaped = false;
            } else if quote == '"' && c == '\\' {
                escaped = true;
            } else if c == quote {
                return Some((start, start + i + c.len_utf8()));
            }
        }
        None
    }

    /// Whether `line` starts a table. Tables come after the top-level keys,
    /// so every line from the first one on belongs to a table.
    fn starts_table(line: &str) -> bool {
        line.trim_start().starts_with('[')
    }

    /// `text` with `key` set to `value`: the first line of the key
    /// rewritten in place (its spacing and trailing comment kept, later
    /// duplicates removed), or a new line before the first table.
    pub(super) fn set_in(text: &str, key: &str, value: &str) -> String {
        let mut out: Vec<String> = Vec::new();
        let mut done = false;
        let mut in_tables = false;
        for line in text.lines() {
            if !in_tables && starts_table(line) {
                in_tables = true;
                // A new key goes before the tables, or it would land in one.
                if !done {
                    out.push(format!("{key} = {}", quote(value)));
                    done = true;
                }
            }
            if !in_tables && line_key(line) == Some(key) {
                if done {
                    continue;
                }
                done = true;
                let (head, rest) = line.split_once('=').unwrap_or((line, ""));
                let (lead, tail) = match value_span(rest) {
                    Some((start, end)) => (&rest[..start], &rest[end..]),
                    // Not a quoted value (the checker reports it): keep any
                    // comment after it.
                    None => {
                        let lead_len = rest.len() - rest.trim_start().len();
                        let tail = rest.find(" #").map(|i| &rest[i..]).unwrap_or("");
                        (&rest[..lead_len], tail)
                    }
                };
                let lead = if lead.is_empty() { " " } else { lead };
                out.push(format!("{head}={lead}{}{tail}", quote(value)));
            } else {
                out.push(line.to_string());
            }
        }
        if !done {
            out.push(format!("{key} = {}", quote(value)));
        }
        let mut joined = out.join("\n");
        joined.push('\n');
        joined
    }

    /// `text` without any top-level line for `key`, and whether there was
    /// one.
    pub(super) fn unset_in(text: &str, key: &str) -> (String, bool) {
        let mut found = false;
        let mut in_tables = false;
        let kept: Vec<&str> = text
            .lines()
            .filter(|line| {
                in_tables |= starts_table(line);
                let hit = !in_tables && line_key(line) == Some(key);
                found |= hit;
                !hit
            })
            .collect();
        let mut joined = kept.join("\n");
        if !joined.is_empty() {
            joined.push('\n');
        }
        (joined, found)
    }

    /// `text` with list `key` set to `items`: the first top-level line for
    /// it rewritten (later ones removed), or a new line before the first
    /// table. No items: no line.
    pub(super) fn set_list_in(text: &str, key: &str, items: &[String]) -> String {
        let rendered = format!("{key} = {}", render_list(items));
        let mut out: Vec<String> = Vec::new();
        let mut done = false;
        let mut in_table = false;
        for line in text.lines() {
            if starts_table(line) {
                if !done && !items.is_empty() {
                    out.push(rendered.clone());
                    done = true;
                }
                in_table = true;
            }
            if !in_table && line_key(line) == Some(key) {
                if !done && !items.is_empty() {
                    out.push(rendered.clone());
                }
                done = true;
                continue;
            }
            out.push(line.to_string());
        }
        if !done && !items.is_empty() {
            out.push(rendered);
        }
        let mut joined = out.join("\n");
        if !joined.is_empty() {
            joined.push('\n');
        }
        joined
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SettingValue;

    /// A config the owner wrote by hand: comments everywhere, aligned
    /// values, a literal string, blank lines, tables in their own order.
    const OWNED: &str = "\
# My Oscar setup — keep these notes!
#
# Provider first.
provider  = \"openrouter\"   # the main one
model     = 'anthropic/claude-sonnet-4'

# Looks
theme = \"gruvbox\"  # dark
# web search
web_backend = \"brave\"

# Rules I trust
allow = [\"git status\", \"cargo test\"]

# My aliases
[model_aliases]
fast = \"openrouter:x/fast\"   # cheap
deep = \"openrouter:x/deep\"

# A skill's settings
[skills.weather]
city = \"Lisbon\" # home

# Hooks run in this order.
[[hooks]]
event = \"turn_end\"
command = \"true\"  # nothing

[[hooks]]
event = \"session_start\"
command = \"echo hi\"

# The end.
";

    fn parsed(text: &str) -> FileConfig {
        FileConfig::parse(text).unwrap_or_else(|e| panic!("{e}\n{text}"))
    }

    fn over(old: &str, file: &FileConfig) -> String {
        let laid = render_over(Some(old), file);
        assert!(laid.kept, "the layout was not kept:\n{}", laid.text);
        laid.text
    }

    #[test]
    fn nothing_changed_writes_the_file_back_byte_for_byte() {
        assert_eq!(over(OWNED, &parsed(OWNED)), OWNED);
        let plain = "model = \"m\"\n";
        assert_eq!(over(plain, &parsed(plain)), plain);
    }

    #[test]
    fn a_changed_value_keeps_its_line_and_everything_else() {
        let mut file = parsed(OWNED);
        file.model = Some("x/new".into());
        file.provider = Some("anthropic".into());
        let out = over(OWNED, &file);
        let want = OWNED
            .replace(
                "provider  = \"openrouter\"   # the main one",
                "provider  = \"anthropic\"   # the main one",
            )
            .replace(
                "model     = 'anthropic/claude-sonnet-4'",
                "model     = \"x/new\"",
            );
        assert_eq!(out, want);
    }

    #[test]
    fn new_keys_go_after_the_last_top_level_key_and_blank_ones_are_not_added() {
        let mut file = parsed(OWNED);
        file.connectors
            .insert("reasoning_effort".into(), "high".into());
        let out = over(OWNED, &file);
        let want = OWNED.replace(
            "allow = [\"git status\", \"cargo test\"]\n",
            "allow = [\"git status\", \"cargo test\"]\nreasoning_effort = \"high\"\n",
        );
        assert_eq!(out, want);
        // `base_url`, `workspace`, `approve`, `sandbox` (unset) were not
        // added as empty lines.
        assert!(!out.contains("base_url"), "{out}");
    }

    #[test]
    fn a_removed_key_leaves_its_comment_lines() {
        let mut file = parsed(OWNED);
        file.connectors.remove("web_backend");
        let out = over(OWNED, &file);
        assert!(!out.contains("web_backend"), "{out}");
        assert!(
            out.contains(
                "# Looks\ntheme = \"gruvbox\"  # dark\n# web search\n\n# Rules I trust\nallow"
            ),
            "{out}"
        );
        // A removed alias: the line goes, the table and its comments stay.
        let mut file = parsed(OWNED);
        file.model_aliases.remove("fast");
        let out = over(OWNED, &file);
        assert!(
            out.contains("# My aliases\n[model_aliases]\ndeep = \"openrouter:x/deep\"\n"),
            "{out}"
        );
        // The last alias: the table goes, the comment above it stays.
        file.model_aliases.clear();
        let out = over(OWNED, &file);
        assert!(!out.contains("[model_aliases]"), "{out}");
        assert!(out.contains("# My aliases\n"), "{out}");
        assert!(
            out.contains("# A skill's settings\n[skills.weather]"),
            "{out}"
        );
        assert_eq!(parsed(&out), file);
    }

    #[test]
    fn new_tables_go_after_their_siblings_or_at_the_end() {
        let mut file = parsed(OWNED);
        file.model_aliases
            .insert("mid".into(), "openrouter:x/mid".into());
        file.skills
            .entry("maps".into())
            .or_default()
            .insert("zoom".into(), SettingValue::Number(3));
        file.personalities
            .entry("pirate".into())
            .or_default()
            .insert("text".into(), SettingValue::Text("Arr.".into()));
        let out = over(OWNED, &file);
        // The alias joins its table, after the last one there.
        assert!(
            out.contains("deep = \"openrouter:x/deep\"\nmid = \"openrouter:x/mid\"\n"),
            "{out}"
        );
        // The skill table follows the other skill table, before the hooks.
        let maps = out.find("[skills.maps]").unwrap();
        assert!(out.find("[skills.weather]").unwrap() < maps, "{out}");
        assert!(maps < out.find("[[hooks]]").unwrap(), "{out}");
        // A table of a new kind goes at the end, before the closing comment.
        let pirate = out.find("[personalities.pirate]").unwrap();
        assert!(out.rfind("[[hooks]]").unwrap() < pirate, "{out}");
        assert!(pirate < out.find("# The end.").unwrap(), "{out}");
        assert_eq!(parsed(&out), file);
        // Everything that was there is still there, in its order.
        let mut at = 0;
        for line in OWNED.lines().filter(|l| !l.is_empty()) {
            let found = out[at..]
                .find(line)
                .unwrap_or_else(|| panic!("{line}\n{out}"));
            at += found + line.len();
        }
    }

    #[test]
    fn array_of_tables_entries_are_matched_in_order() {
        let mut file = parsed(OWNED);
        // Drop the first hook: the second keeps its lines; the first's
        // comment stays.
        file.hooks.remove(0);
        let out = over(OWNED, &file);
        assert!(!out.contains("turn_end"), "{out}");
        assert!(out.contains("# Hooks run in this order.\n"), "{out}");
        assert!(
            out.contains("[[hooks]]\nevent = \"session_start\"\ncommand = \"echo hi\"\n"),
            "{out}"
        );
        assert_eq!(parsed(&out), file);
        // Change one: edited in place, its comments kept.
        let mut file = parsed(OWNED);
        file.hooks[0].command = "false".into();
        let out = over(OWNED, &file);
        assert!(out.contains("command = \"false\"  # nothing\n"), "{out}");
        assert_eq!(parsed(&out), file);
        // Add one: after the others.
        let mut file = parsed(OWNED);
        let mut extra = file.hooks[1].clone();
        extra.command = "echo bye".into();
        file.hooks.push(extra);
        let out = over(OWNED, &file);
        assert!(
            out.find("echo hi").unwrap() < out.find("echo bye").unwrap(),
            "{out}"
        );
        assert!(
            out.find("echo bye").unwrap() < out.find("# The end.").unwrap(),
            "{out}"
        );
        assert_eq!(parsed(&out), file);
    }

    #[test]
    fn lists_written_as_arrays_or_strings_count_as_the_same() {
        let text = "# c\nfallback = [\"a:b\", \"c:d\"]  # order matters\nallow = \"git status\"\n";
        assert_eq!(over(text, &parsed(text)), text);
    }

    #[test]
    fn references_and_comment_only_files_are_kept() {
        let text =
            "# Keys come from the environment.\nbase_url = \"${OSCAR_CONFIG_EDIT_TEST_URL}\"\n";
        let home = oscar_testkit::TempDir::new("cfg-edit-ref");
        std::fs::write(home.path().join("config.toml"), text).unwrap();
        // No such variable: the reference stays as written on load and
        // on save.
        let mut file = FileConfig::load(home.path()).unwrap().unwrap();
        file.model = Some("m".into());
        save(home.path(), &file).unwrap();
        let out = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
        assert_eq!(
            out,
            "# Keys come from the environment.\nbase_url = \"${OSCAR_CONFIG_EDIT_TEST_URL}\"\nmodel = \"m\"\n"
        );
        // A file of comments only: they stay on top.
        let notes = "# notes\n# more\n";
        let file = FileConfig {
            model: Some("m".into()),
            ..FileConfig::default()
        };
        assert_eq!(over(notes, &file), "# notes\n# more\nmodel = \"m\"\n");
    }

    #[test]
    fn a_file_toml_edit_refuses_is_written_fresh_and_backed_up() {
        let home = oscar_testkit::TempDir::new("cfg-edit-bak");
        // The flat reader takes a list key twice; TOML does not.
        let text = "# mine\nallow = [\"a b\"]\nallow = [\"c d\"]\n";
        std::fs::write(home.path().join("config.toml"), text).unwrap();
        let mut file = FileConfig::load(home.path()).unwrap().unwrap();
        file.model = Some("m".into());
        save(home.path(), &file).unwrap();
        let out = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
        assert_eq!(parsed(&out), parsed(&file.render()));
        assert_eq!(
            std::fs::read_to_string(home.path().join(BACKUP)).unwrap(),
            text
        );
        // A new file starts with the header.
        let fresh = oscar_testkit::TempDir::new("cfg-edit-new");
        save(fresh.path(), &file).unwrap();
        let out = std::fs::read_to_string(fresh.path().join("config.toml")).unwrap();
        assert!(out.starts_with(HEADER), "{out}");
        assert!(!fresh.path().join(BACKUP).exists());
    }

    #[test]
    fn line_edits_keep_comments_and_tables() {
        let out = set_in(OWNED, "theme", "oscar");
        assert_eq!(
            out,
            OWNED.replace("theme = \"gruvbox\"  # dark", "theme = \"oscar\"  # dark")
        );
        let out = set_in(OWNED, "approve", "ask");
        assert!(
            out.contains(
                "allow = [\"git status\", \"cargo test\"]\napprove = \"ask\"\n\n# My aliases"
            ),
            "{out}"
        );
        let (out, found) = unset_in(OWNED, "theme");
        assert!(found);
        assert!(out.contains("# Looks\n# web search\nweb_backend"), "{out}");
        // Not a top-level key: nothing to remove, the table stays.
        let (out, found) = unset_in(OWNED, "fast");
        assert!(!found);
        assert_eq!(out, OWNED);
        let out = set_list_in(OWNED, "allow", &["git status".into()]);
        assert!(
            out.contains("# Rules I trust\nallow = [\"git status\"]\n"),
            "{out}"
        );
        let out = set_list_in(OWNED, "allow", &[]);
        assert!(!out.contains("allow ="), "{out}");
        assert!(out.contains("# Rules I trust\n"), "{out}");
        for text in [
            set_in(OWNED, "theme", "oscar"),
            unset_in(OWNED, "theme").0,
            set_list_in(OWNED, "deny", &["rm *".into()]),
        ] {
            parsed(&text);
        }
    }

    /// Every comment line of [`OWNED`] is in `text`, in order.
    fn comments_kept(text: &str) {
        let mut at = 0;
        for line in OWNED.lines().filter(|l| l.starts_with('#')) {
            match text[at..].find(line) {
                Some(found) => at += found + line.len(),
                None => panic!("lost `{line}`:\n{text}"),
            }
        }
        parsed(text);
    }

    #[test]
    fn every_writer_keeps_a_commented_config() {
        use crate::model_switch::{AliasCmd, Switch, alias_command, save_global};
        let home = oscar_testkit::TempDir::new("cfg-edit-writers");
        let path = home.path().join("config.toml");
        std::fs::write(&path, OWNED).unwrap();
        let now = || std::fs::read_to_string(&path).unwrap();

        // `oscar config set/unset` (and the dashboard, `fallback`, chats).
        crate::config_cmd::set_key(home.path(), "theme", "oscar").unwrap();
        assert!(now().contains("theme = \"oscar\"  # dark\n"), "{}", now());
        crate::config_cmd::unset_key(home.path(), "web_backend").unwrap();
        assert!(!now().contains("web_backend"), "{}", now());
        comments_kept(&now());

        // `/reasoning high save`.
        crate::tuning::save_reasoning(home.path(), oscar_core::ReasoningEffort::High).unwrap();
        assert!(now().contains("reasoning_effort = \"high\"\n"), "{}", now());
        comments_kept(&now());

        // `oscar model set`, `/model --global`, `!model --global`.
        let settings = crate::config::Settings::for_provider(
            home.path(),
            oscar_providers::ProviderId::OpenRouter,
            "x/other",
        )
        .unwrap();
        let switch = Switch {
            label: "openrouter:x/other".into(),
            settings,
            reasoning: Some(oscar_core::ReasoningEffort::Low),
            global: true,
            reset: false,
        };
        save_global(home.path(), &switch).unwrap();
        let text = now();
        assert!(
            text.contains("provider  = \"openrouter\"   # the main one\nmodel     = \"x/other\"\n"),
            "{text}"
        );
        assert!(text.contains("reasoning_effort = \"low\"\n"), "{text}");
        comments_kept(&text);

        // `oscar model alias add/remove`.
        let file = || FileConfig::load(home.path()).unwrap();
        alias_command(
            home.path(),
            file(),
            AliasCmd::Add {
                name: "mid".into(),
                target: "openrouter:x/mid".into(),
            },
        )
        .unwrap();
        alias_command(
            home.path(),
            file(),
            AliasCmd::Remove {
                name: "fast".into(),
            },
        )
        .unwrap();
        let text = now();
        assert!(
            text.contains(
                "[model_aliases]\ndeep = \"openrouter:x/deep\"\nmid = \"openrouter:x/mid\"\n"
            ),
            "{text}"
        );
        comments_kept(&text);

        // `oscar approvals add/remove` and the approval prompt's "always".
        let book = crate::approvals::RuleBook::shared(home.path());
        book.add("make test", false).unwrap();
        assert!(
            now().contains(
                "# Rules I trust\nallow = [\"git status\", \"cargo test\", \"make test\"]\n"
            ),
            "{}",
            now()
        );
        book.remove("git status", false, false).unwrap();
        comments_kept(&now());

        // `oscar setup --reset web`.
        crate::config_cmd::set_key(home.path(), "web_backend", "brave").unwrap();
        crate::setup_sections::reset(home.path(), crate::setup_sections::Section::Web).unwrap();
        assert!(!now().contains("web_backend"), "{}", now());
        comments_kept(&now());

        // Skill settings, the theme, the approval mode: a whole FileConfig.
        let mut config = file().unwrap();
        config
            .skills
            .entry("weather".into())
            .or_default()
            .insert("units".into(), SettingValue::Text("metric".into()));
        config.approve = Some("ask".into());
        config.save(home.path()).unwrap();
        let text = now();
        assert!(
            text.contains("city = \"Lisbon\" # home\nunits = \"metric\"\n"),
            "{text}"
        );
        comments_kept(&text);
        assert!(!home.path().join(BACKUP).exists());
    }

    #[test]
    fn write_text_checks_first_and_writes_the_header_for_nothing() {
        let home = oscar_testkit::TempDir::new("cfg-edit-text");
        assert!(write_text(home.path(), "colour = \"red\"\n").is_err());
        assert!(!home.path().join("config.toml").exists());
        write_text(home.path(), "").unwrap();
        assert_eq!(
            std::fs::read_to_string(home.path().join("config.toml")).unwrap(),
            HEADER
        );
    }
}
