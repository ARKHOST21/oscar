//! What a shell command changed, for the turn's automatic checkpoint.
//!
//! Models often change a file with a command or a script instead of
//! `edit_file`, and nothing says beforehand which files a command writes.
//! So the files its text names (words, redirect targets, names inside a
//! script it passes along, simple globs) are kept in memory before it runs
//! and compared afterwards; only those that differ go into the checkpoint.
//! A command that only reads leaves nothing behind. Not seen: files the
//! command does not name (a formatter over a folder, a script run from a
//! file), and what it does later in the background.

use crate::auto_checkpoint::{AUTO_MAX_FILE_BYTES, AutoCheckpoints};
use oscar_core::ToolContext;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Names looked at in one command.
const MAX_NAMES: usize = 1_500;
/// Folders a command names that its other names may be relative to.
const MAX_BASES: usize = 12;
/// Files kept in memory for one command, and their size together.
const MAX_FILES: usize = 256;
const MAX_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
/// Entries of a folder a glob is matched against.
const MAX_GLOB_ENTRIES: usize = 5_000;

/// A file as it was before a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Before {
    Absent,
    Text {
        bytes: Vec<u8>,
        /// Permission bits, for a file that has to be made again.
        mode: Option<u32>,
    },
    /// Not kept, with why.
    Skipped(String),
}

/// The files a running command may change. Compared when it is finished, or
/// when it is dropped (the user stopped the turn).
pub(crate) struct Watch {
    auto: Arc<AutoCheckpoints>,
    ctx: ToolContext,
    /// Files that are there: path, state, size and time of change.
    there: Vec<(PathBuf, Before, Stamp)>,
    /// Names that led to nothing.
    missing: Vec<PathBuf>,
    done: bool,
}

type Stamp = (u64, Option<std::time::SystemTime>);

fn stamp(meta: &std::fs::Metadata) -> Stamp {
    (meta.len(), meta.modified().ok())
}

impl Watch {
    /// Keep what `command`, run in `workdir`, names. `mounted`: how the
    /// command sees the workspace when not at its own path.
    pub(crate) fn start(
        auto: Arc<AutoCheckpoints>,
        command: &str,
        workdir: &Path,
        ctx: &ToolContext,
        mounted: Option<&Path>,
    ) -> Self {
        let mut watch = Self {
            auto,
            ctx: ctx.clone(),
            there: Vec::new(),
            missing: Vec::new(),
            done: false,
        };
        let names = names(command);
        let place = |base: &Path, name: &str| -> PathBuf {
            let path = match name.strip_prefix("~/") {
                Some(rest) => std::env::home_dir().unwrap_or_default().join(rest),
                None => base.join(name),
            };
            match mounted.and_then(|m| path.strip_prefix(m).ok()) {
                Some(inside) => ctx.workspace.join(inside),
                None => path,
            }
        };
        let mut bases = vec![workdir.to_path_buf()];
        for name in &names {
            let dir = place(workdir, name);
            if bases.len() <= MAX_BASES && dir.is_dir() && !bases.contains(&dir) {
                bases.push(dir);
            }
        }
        let mut seen = HashSet::new();
        let mut total = 0;
        for name in &names {
            for (at, base) in bases.iter().enumerate() {
                // Absolute names lead to the same place from every folder.
                if at > 0 && (name.starts_with('/') || name.starts_with("~/")) {
                    break;
                }
                let path = place(base, name);
                let found = if name.contains(['*', '?']) {
                    matching(&path)
                } else {
                    vec![path]
                };
                for path in found {
                    if seen.insert(path.clone()) {
                        watch.look(path, &mut total);
                    }
                }
            }
        }
        watch
    }

    /// Keep one path's state: the file it leads to, when a file tool might
    /// change that too (never `.git`, credential files or Oscar's own data).
    fn look(&mut self, path: PathBuf, total: &mut u64) {
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => {
                if self.there.len() >= MAX_FILES || !self.concerns(&path) {
                    return;
                }
                let Some(path) = self.allowed(&path) else {
                    return;
                };
                if self.there.iter().any(|(p, _, _)| *p == path) {
                    return;
                }
                let before = if *total + meta.len().min(AUTO_MAX_FILE_BYTES) > MAX_TOTAL_BYTES {
                    Before::Skipped("too many files in one command".into())
                } else {
                    let kept = self.auto.state_of(&path);
                    if let Ok(Before::Text { bytes, .. }) = &kept {
                        *total += bytes.len() as u64;
                    }
                    match kept {
                        Ok(kept) => kept,
                        Err(_) => return,
                    }
                };
                self.there.push((path, before, stamp(&meta)));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && self.concerns(&path) => {
                self.missing.push(path);
            }
            _ => {}
        }
    }

    /// Files for temporary use are not worth a checkpoint, unless that is
    /// where the workspace is.
    fn concerns(&self, path: &Path) -> bool {
        let workspace = &self.ctx.workspace;
        path.starts_with(workspace)
            || !["/tmp", "/var/tmp", "/dev", "/proc", "/sys", "/run"]
                .into_iter()
                .map(PathBuf::from)
                .chain([std::env::temp_dir()])
                .any(|dir| path.starts_with(&dir) && !workspace.starts_with(&dir))
    }

    fn allowed(&self, path: &Path) -> Option<PathBuf> {
        let real = crate::resolve_for_write(&self.ctx, path.to_str()?)
            .ok()?
            .path;
        crate::check_readable(&self.ctx, &real).ok()?;
        Some(real)
    }

    /// Compare, and put what changed into the turn's checkpoint. A problem
    /// comes back as a note for the command's output.
    pub(crate) fn finish(mut self) -> Option<String> {
        self.compare()
    }

    fn compare(&mut self) -> Option<String> {
        if std::mem::replace(&mut self.done, true) {
            return None;
        }
        let mut changed: Vec<(PathBuf, Before)> = Vec::new();
        for (path, before, was) in std::mem::take(&mut self.there) {
            // The content decides where it is known: a file written twice
            // within one tick of the clock keeps its time of change.
            let differs = match (std::fs::metadata(&path), &before) {
                (Ok(meta), Before::Text { bytes, .. }) => {
                    meta.len() != bytes.len() as u64
                        || std::fs::read(&path).map_or(true, |now| now != *bytes)
                }
                (Ok(meta), _) => stamp(&meta) != was,
                (Err(_), _) => true,
            };
            if differs {
                changed.push((path, before));
            }
        }
        for path in std::mem::take(&mut self.missing) {
            // Only what a checkpoint could keep: taking the file away again
            // must be possible to undo.
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
                && let Some(path) = self.allowed(&path)
                && matches!(self.auto.state_of(&path), Ok(Before::Text { .. }))
                && !changed.iter().any(|(p, _)| *p == path)
            {
                changed.push((path, Before::Absent));
            }
        }
        self.auto.after_change(self.ctx.turn, changed)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // Nobody is left to read a problem.
        let _ = self.compare();
    }
}

/// The files a glob in a path's last part matches.
fn matching(path: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(last)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return Vec::new();
    };
    let Ok(glob) = globset::Glob::new(last) else {
        return Vec::new();
    };
    let glob = glob.compile_matcher();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .take(MAX_GLOB_ENTRIES)
        .filter(|e| glob.is_match(e.file_name()))
        .map(|e| e.path())
        .collect()
}

/// Every text in `command` that may name a file, once each.
fn names(command: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |name: &str| {
        let name = name.trim_start_matches("./");
        if name.is_empty() || name.len() > 1_024 || matches!(name, "." | ".." | "/") {
            return;
        }
        if out.len() < MAX_NAMES && seen.insert(name.to_string()) {
            out.push(name.to_string());
        }
    };
    // As the shell reads them (names with spaces, quotes taken off).
    for segment in oscar_approval::parse(command).segments {
        match segment {
            oscar_approval::Segment::Program { args, .. } => {
                args.iter()
                    .filter(|a| !a.contains('\n'))
                    .for_each(|a| add(a));
            }
            oscar_approval::Segment::Redirect { target, .. } => add(&target),
        }
    }
    // And as they stand in a script the command passes along.
    let part = |c: char| {
        c.is_alphanumeric()
            || matches!(c, '_' | '.' | '/' | '-' | '+' | '@' | '~' | '%' | '*' | '?')
    };
    for word in command.split(|c: char| !part(c)) {
        add(word);
        add(word.trim_end_matches('.'));
        // A patch names its files `a/…` and `b/…`.
        if let Some(rest) = word.strip_prefix("a/").or_else(|| word.strip_prefix("b/")) {
            add(rest);
        }
        // `${DIR}/name`: the folder is looked for among the other names.
        if let Some(rest) = word.strip_prefix('/') {
            add(rest);
        }
    }
    // `$DIR/name`, the same.
    for word in command.split('$').skip(1) {
        let word = word.split(|c: char| !part(c)).next().unwrap_or_default();
        if let Some((_, rest)) = word.split_once('/') {
            add(rest);
        }
    }
    // Names with spaces, in a script's quotes.
    for line in command.lines() {
        for quote in ['"', '\''] {
            for text in line.split(quote).skip(1).step_by(2) {
                if text.contains(' ') && text.contains(['/', '.']) {
                    add(text);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_found_in_words_redirects_and_scripts() {
        let all = names(
            "cd app && sed -i 's/a/b/' src/one.rs \"with space.txt\" && echo x >out/two.txt && \
             python3 - <<'PY'\nfrom pathlib import Path\np = Path('lib/three.py')\n\
             open(\"a b/four.md\", 'w').write('x')\nPY\nD=conf; tee ${D}/five.ini $D/seven.ini --out=six.log",
        );
        for name in [
            "app",
            "src/one.rs",
            "with space.txt",
            "out/two.txt",
            "lib/three.py",
            "a b/four.md",
            "conf",
            "five.ini",
            "six.log",
            "seven.ini",
        ] {
            assert!(all.iter().any(|n| n == name), "{name}: {all:?}");
        }
        assert!(
            names("git apply <<'E'\n--- a/src/x.c\n+++ b/src/x.c\nE").contains(&"src/x.c".into())
        );
        assert!(names(&"word ".repeat(5)).len() < 5);
    }
}
