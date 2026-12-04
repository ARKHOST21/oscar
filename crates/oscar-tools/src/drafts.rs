//! A `drafts` folder Oscar writes into inside a git repository stays out of
//! commits. The bundled email skills keep message drafts in `drafts/` of
//! the folder a chat works in, and that folder may be a project: the
//! `drafts` folder goes on the repository's local ignore list
//! (`info/exclude`, which is never committed), so git does not show its
//! files and never offers them for a commit. A `drafts` folder the
//! repository already tracks files in is part of the project and is left
//! alone, as is one git already ignores.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

/// The comment written above the entry, once per entry.
const NOTE: &str = "# Oscar: drafts it writes there stay out of commits";

/// `git -C dir args…`, its output when it succeeds. No hooks run for these
/// commands, and inherited `GIT_*` overrides are dropped.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The `drafts` folder `path` is in: itself or the nearest ancestor of that
/// name.
pub fn folder_of(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("drafts"))
        })
        .map(Path::to_path_buf)
}

/// Folders already looked at in this process (put on the list, tracked,
/// ignored or not in a repository): each is checked once.
fn seen() -> &'static Mutex<HashSet<PathBuf>> {
    static SEEN: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    SEEN.get_or_init(Mutex::default)
}

/// Put `folder` (a `drafts` folder) on its repository's local ignore list
/// when it is inside a git work tree, git tracks nothing in it and does not
/// ignore it yet. The line to tell the model when it did; `None` otherwise.
pub fn keep_out_of_git(folder: &Path) -> Option<String> {
    let folder = folder.canonicalize().ok()?;
    if !folder.is_dir() {
        return None;
    }
    {
        let mut seen = seen().lock().unwrap_or_else(|e| e.into_inner());
        if !seen.insert(folder.clone()) {
            return None;
        }
    }
    let root = PathBuf::from(git(&folder, &["rev-parse", "--show-toplevel"])?)
        .canonicalize()
        .ok()?;
    let rel = folder
        .strip_prefix(&root)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    if rel.is_empty() {
        return None;
    }
    // Files git tracks there: the project's own `drafts` (a blog's).
    if !git(&root, &["ls-files", "--", &rel])?.is_empty() {
        return None;
    }
    // Already ignored (exit 0 means ignored).
    if git(&root, &["check-ignore", "-q", "--", &format!("{rel}/")]).is_some() {
        return None;
    }
    let exclude = git(&root, &["rev-parse", "--git-path", "info/exclude"])?;
    let exclude = if Path::new(&exclude).is_absolute() {
        PathBuf::from(exclude)
    } else {
        root.join(exclude)
    };
    let entry = format!("/{rel}/");
    let mut text = std::fs::read_to_string(&exclude).unwrap_or_default();
    if text.lines().any(|l| l.trim() == entry) {
        return None;
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(NOTE);
    text.push('\n');
    text.push_str(&entry);
    text.push('\n');
    std::fs::create_dir_all(exclude.parent()?).ok()?;
    std::fs::write(&exclude, text).ok()?;
    Some(format!(
        "{rel}/ is on this git repository's local ignore list now ({}): drafts there stay out \
         of commits",
        exclude.strip_prefix(&root).unwrap_or(&exclude).display()
    ))
}

/// [`keep_out_of_git`] for the `drafts` folder each of `paths` is in, each
/// folder once; the lines to tell the model.
pub fn keep_all_out_of_git<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Vec<String> {
    let mut folders: Vec<PathBuf> = Vec::new();
    for path in paths {
        if let Some(folder) = folder_of(path)
            && !folders.contains(&folder)
        {
            folders.push(folder);
        }
    }
    folders.iter().filter_map(|f| keep_out_of_git(f)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_drafts_folder_of_a_path_is_its_nearest_one() {
        assert_eq!(
            folder_of(Path::new("/w/drafts/reply.eml")),
            Some(PathBuf::from("/w/drafts"))
        );
        assert_eq!(
            folder_of(Path::new("/w/Drafts/a/b.txt")),
            Some(PathBuf::from("/w/Drafts"))
        );
        assert_eq!(folder_of(Path::new("/w/src/main.rs")), None);
        assert_eq!(folder_of(Path::new("/w/drafts-old/x")), None);
    }
}
