//! OS-enforced confinement.
//!
//! Approval decides *whether* a command runs; this decides *what it can touch*.
//! We build a minimal root inside a private user+mount namespace and `chroot`
//! into it, so the process cannot see the host's `/home`, `/root`, `/srv`, or
//! any other path that was not deliberately mounted.
//!
//! If the kernel refuses (no unprivileged user namespaces, no `unshare`, no
//! `chroot` capability), the backend reports itself unavailable and callers must
//! refuse to execute. It never silently degrades to an unconfined shell.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JailBackend {
    /// user + mount namespace, tmpfs root, `chroot` into it
    UserNamespaceChroot,
    Unavailable,
}

#[derive(Debug, Clone)]
pub struct Jail {
    backend: JailBackend,
    workspace: PathBuf,
    scratch: PathBuf,
    /// Secret variables passed in anyway (skills' declared ones, the
    /// configured list); nothing else of Oscar's environment enters.
    env: Option<crate::env_pass::EnvPass>,
}

/// The name of a process's scratch folder in TMPDIR: `oscar-jail-<pid>`.
const SCRATCH_PREFIX: &str = "oscar-jail-";

/// A scratch folder whose process is gone is swept once it is this old.
pub const STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(3600);

/// This process's scratch folder: the jail's root is built in it (empty
/// mount points on the host side; the mounts live in the jail's own
/// namespace).
pub fn scratch_dir() -> PathBuf {
    std::env::temp_dir().join(format!("{SCRATCH_PREFIX}{}", std::process::id()))
}

/// Remove this process's scratch folder (when the process ends; again is
/// harmless). Only the folder this process named, never anything else.
pub fn remove_scratch() {
    remove_folder(&scratch_dir());
}

/// Remove `dir` when it is a folder (not a symbolic link put in its place).
fn remove_folder(dir: &Path) {
    if std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Removes this process's scratch folder when dropped: owned by `main`, so
/// a normal exit cleans up (an explicit exit calls [`remove_scratch`]).
#[must_use = "the folder is removed when the guard is dropped"]
pub struct ScratchGuard(());

impl ScratchGuard {
    pub fn new() -> Self {
        Self(())
    }
}

impl Default for ScratchGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        remove_scratch();
    }
}

/// Remove scratch folders processes left behind in `tmp` (killed before
/// they could clean up): only folders named `oscar-jail-<pid>`, owned by
/// this user, whose process is not running and that are older than
/// [`STALE_AFTER`] at `now`. Returns what was removed.
pub fn sweep_stale(tmp: &Path, now: std::time::SystemTime) -> Vec<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let mut removed = Vec::new();
    // Without /proc nobody can say a process is gone: leave everything.
    let Ok(me) = std::fs::metadata("/proc/self") else {
        return removed;
    };
    let Ok(entries) = std::fs::read_dir(tmp) else {
        return removed;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|n| n.strip_prefix(SCRATCH_PREFIX))
            .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
            .and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == std::process::id() || Path::new(&format!("/proc/{pid}")).exists() {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let old = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age >= STALE_AFTER);
        if meta.is_dir() && meta.uid() == me.uid() && old && std::fs::remove_dir_all(&path).is_ok()
        {
            removed.push(path);
        }
    }
    removed
}

impl Jail {
    /// Probe once at startup. Cheap: a single `unshare` invocation.
    pub fn detect(workspace: &Path) -> Self {
        let scratch = scratch_dir();
        let backend = if probe() {
            JailBackend::UserNamespaceChroot
        } else {
            JailBackend::Unavailable
        };
        Self {
            backend,
            workspace: workspace.to_path_buf(),
            scratch,
            env: None,
        }
    }

    /// Pass these variables into the sandbox.
    pub fn with_env(mut self, env: crate::env_pass::EnvPass) -> Self {
        self.env = Some(env);
        self
    }

    fn passed_env(&self) -> Vec<(String, String)> {
        let mut vars = self.env.as_ref().map(|e| e.vars()).unwrap_or_default();
        // The oscar binary refuses security changes in a tool shell.
        vars.push((
            oscar_approval::oscar_self::TOOL_SHELL_VAR.into(),
            "1".into(),
        ));
        vars
    }

    /// The sandbox's root and the real workspace, ready for a command.
    fn prepare(&self) -> Result<(PathBuf, PathBuf), String> {
        if !self.available() {
            return Err(self.unavailable_reason().to_string());
        }
        let root = self.scratch.join("root");
        std::fs::create_dir_all(&root).map_err(|e| format!("jail root: {e}"))?;
        std::fs::create_dir_all(root.join("work")).map_err(|e| format!("jail work: {e}"))?;
        let workspace = self
            .workspace
            .canonicalize()
            .map_err(|e| format!("workspace: {e}"))?;
        Ok((root, workspace))
    }

    /// Start `command` in the sandbox on a pseudo-terminal (an interactive
    /// program). The check runs when it exits, as for a background command.
    #[allow(clippy::type_complexity)]
    pub fn spawn_pty(
        &self,
        command: &str,
    ) -> Result<
        (
            crate::process::Spawned,
            Box<dyn FnOnce() -> Option<String> + Send>,
        ),
        String,
    > {
        let (root, workspace) = self.prepare()?;
        let (pty, pts) = pty_process::open().map_err(|e| format!("open a terminal: {e}"))?;
        let _ = pty.resize(pty_process::Size::new(
            crate::host::PTY_ROWS,
            crate::host::PTY_COLS,
        ));
        let mut cmd = pty_process::Command::new("unshare")
            .args([
                "-Umrnp",
                "--fork",
                "--kill-child",
                "--propagation",
                "private",
            ])
            .arg("--")
            .arg("/bin/sh")
            .arg("-c")
            .arg(JAIL_SCRIPT)
            .arg("oscar-jail")
            .arg(root.as_os_str())
            .arg(workspace.as_os_str())
            .current_dir(&self.workspace)
            .env_clear()
            .env(
                "PATH",
                "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            )
            .env("HOME", "/work")
            .env("TMPDIR", "/tmp")
            .env("TERM", "xterm-256color")
            .env("OSCAR_CMD", command)
            .kill_on_drop(true);
        for (name, value) in self.passed_env() {
            cmd = cmd.env(name, value);
        }
        let child = cmd.spawn(pts).map_err(|e| format!("spawn unshare: {e}"))?;
        let before = Self::git_entries(&workspace);
        let check = Box::new(move || match Self::sweep_git(&workspace, &before) {
            Ok(touched) if !touched.is_empty() => Some(format!(
                "the command created or moved a .git entry ({}); it was disarmed",
                touched
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            Ok(_) => None,
            Err(e) => Some(e),
        });
        let (read, write) = pty.into_split();
        Ok((
            crate::process::Spawned {
                child,
                input: Some(Box::new(write)),
                outputs: vec![Box::new(read)],
            },
            check,
        ))
    }

    pub fn backend(&self) -> JailBackend {
        self.backend
    }

    pub fn available(&self) -> bool {
        self.backend != JailBackend::Unavailable
    }

    /// Human-readable reason when unavailable, for `oscar doctor`.
    pub fn unavailable_reason(&self) -> &'static str {
        "no unprivileged user namespace + capability-drop backend on this host \
         (needs Linux with unprivileged userns enabled and /usr/sbin/capsh); \
         execution is disabled rather than run unconfined"
    }

    /// Snapshot of every `.git` entry: path -> (len, mtime, inode). Unreadable
    /// directories are returned as errors: if we cannot see the tree, we cannot
    /// promise no `.git` appeared in it.
    fn git_entries(root: &std::path::Path) -> GitSnapshot {
        use std::os::unix::fs::MetadataExt;
        let mut out = std::collections::BTreeMap::new();
        let mut unreadable = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(e) => e,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => {
                    unreadable.push(dir);
                    continue;
                }
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let path = entry.path();
                if name == ".git" {
                    if let Ok(meta) = entry.metadata() {
                        let mtime = meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_nanos() as i64)
                            .unwrap_or(0);
                        out.insert(path, (meta.len(), mtime, meta.ino()));
                    }
                    continue;
                }
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    stack.push(path);
                }
            }
        }
        GitSnapshot {
            entries: out,
            unreadable,
        }
    }

    /// Ensure we can rename entries in `parent`, even if the command chmod'ed it.
    fn make_writable(parent: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(parent) {
            let mut perms = meta.permissions();
            let mode = perms.mode();
            if mode & 0o700 != 0o700 {
                perms.set_mode(mode | 0o700);
                let _ = std::fs::set_permissions(parent, perms);
            }
        }
    }

    /// Remove or move aside every `.git` entry the command created or moved.
    /// New inodes are deleted; moved originals are renamed aside. Returns the
    /// paths acted on, or an error if one could not be disarmed.
    fn sweep_git(root: &std::path::Path, before: &GitSnapshot) -> Result<Vec<PathBuf>, String> {
        let after = Self::git_entries(root);
        if !after.unreadable.is_empty() {
            return Err(format!(
                "cannot verify .git safety: unreadable directory {}",
                after.unreadable[0].display()
            ));
        }
        let known_inodes: std::collections::BTreeSet<u64> =
            before.entries.values().map(|(_, _, ino)| *ino).collect();

        let mut touched = Vec::new();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);

        for (path, (_, _, ino)) in &after.entries {
            let unchanged = before
                .entries
                .get(path)
                .map(|(_, _, before_ino)| before_ino == ino)
                .unwrap_or(false);
            if unchanged {
                continue;
            }
            let parent = path.parent().unwrap_or(root);
            Self::make_writable(parent);
            if let Some(parent) = path.parent() {
                Self::make_writable(parent);
            }

            let moved = known_inodes.contains(ino);
            if moved {
                let target = path.with_file_name(format!(".oscar-quarantined-git-{stamp}"));
                if std::fs::rename(path, &target).is_ok() {
                    touched.push(target);
                } else if let Err(e) = remove_path(path) {
                    return Err(format!(
                        "could not disarm moved .git entry {}: {e}",
                        path.display()
                    ));
                } else {
                    touched.push(path.clone());
                }
            } else {
                // New inode: the command created it. Deleting it is safe.
                remove_path(path)?;
                touched.push(path.clone());
            }
        }
        Ok(touched)
    }

    /// Run `command` inside the jail.    /// Run `command` inside the jail.
    ///
    /// The command runs as namespace-root but with **every capability dropped**
    /// and `no_new_privs` set, after `chroot`. Dropping `CAP_SYS_CHROOT` is what
    /// makes the classic double-chroot escape fail: the trick needs to call
    /// `chroot(2)` a second time.
    pub async fn exec(
        &self,
        command: &str,
        timeout: std::time::Duration,
    ) -> Result<(String, i32), String> {
        if !self.available() {
            return Err(self.unavailable_reason().to_string());
        }

        let root = self.scratch.join("root");
        std::fs::create_dir_all(&root).map_err(|e| format!("jail root: {e}"))?;
        std::fs::create_dir_all(root.join("work")).map_err(|e| format!("jail work: {e}"))?;

        let workspace = self
            .workspace
            .canonicalize()
            .map_err(|e| format!("workspace: {e}"))?;

        // Paths and the command are passed as arguments/environment, never
        // interpolated into the script text.
        let child = Command::new("unshare")
            .args([
                "-Umrnp",
                "--fork",
                "--kill-child",
                "--propagation",
                "private",
            ])
            .arg("--")
            .arg("/bin/sh")
            .arg("-c")
            .arg(JAIL_SCRIPT)
            .arg("oscar-jail")
            .arg(root.as_os_str())
            .arg(workspace.as_os_str())
            .current_dir(&self.workspace)
            .env_clear()
            .env(
                "PATH",
                "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            )
            .env("HOME", "/work")
            .env("TMPDIR", "/tmp")
            .env("OSCAR_CMD", command)
            .envs(self.passed_env())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("spawn unshare: {e}"))?;

        // A .git entry created during the call would be discovered by the host
        // on its next git command; quarantine it and fail the call.
        let before_git = Self::git_entries(&workspace);
        let waited = tokio::time::timeout(timeout, child.wait_with_output()).await;
        match Self::sweep_git(&workspace, &before_git) {
            Ok(touched) if !touched.is_empty() => {
                return Err(format!(
                    "refusing to run: the command created or moved a .git entry ({}); it was disarmed",
                    touched
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            Ok(_) => {}
            Err(e) => return Err(e),
        }

        let output = waited
            .map_err(|_| {
                // `--kill-child` ties the pid namespace's init to this process,
                // so dropping the child kills grandchildren too.
                format!("command timed out after {}s", timeout.as_secs())
            })?
            .map_err(|e| format!("wait: {e}"))?;

        let mut text = String::from_utf8_lossy(&output.stdout).to_string();
        let err = String::from_utf8_lossy(&output.stderr);
        if !err.trim().is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&err);
        }
        Ok((text, output.status.code().unwrap_or(-1)))
    }
}

impl Jail {
    /// Start `command` in the sandbox without waiting (a background process).
    /// The returned check runs when it exits: a `.git` entry it created or
    /// moved is disarmed and the run is marked refused.
    #[allow(clippy::type_complexity)]
    pub fn spawn_background(
        &self,
        command: &str,
    ) -> Result<
        (
            tokio::process::Child,
            Box<dyn FnOnce() -> Option<String> + Send>,
        ),
        String,
    > {
        if !self.available() {
            return Err(self.unavailable_reason().to_string());
        }
        let root = self.scratch.join("root");
        std::fs::create_dir_all(&root).map_err(|e| format!("jail root: {e}"))?;
        std::fs::create_dir_all(root.join("work")).map_err(|e| format!("jail work: {e}"))?;
        let workspace = self
            .workspace
            .canonicalize()
            .map_err(|e| format!("workspace: {e}"))?;
        let child = Command::new("unshare")
            .args([
                "-Umrnp",
                "--fork",
                "--kill-child",
                "--propagation",
                "private",
            ])
            .arg("--")
            .arg("/bin/sh")
            .arg("-c")
            .arg(JAIL_SCRIPT)
            .arg("oscar-jail")
            .arg(root.as_os_str())
            .arg(workspace.as_os_str())
            .current_dir(&self.workspace)
            .env_clear()
            .env(
                "PATH",
                "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            )
            .env("HOME", "/work")
            .env("TMPDIR", "/tmp")
            .env("OSCAR_CMD", command)
            .envs(self.passed_env())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0)
            .spawn()
            .map_err(|e| format!("spawn unshare: {e}"))?;
        let before = Self::git_entries(&workspace);
        let check = Box::new(move || match Self::sweep_git(&workspace, &before) {
            Ok(touched) if !touched.is_empty() => Some(format!(
                "the command created or moved a .git entry ({}); it was disarmed",
                touched
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            Ok(_) => None,
            Err(e) => Some(e),
        });
        Ok((child, check))
    }
}

/// The `.git` entries under `root` right now (the paths a container must
/// mount read-only).
pub(crate) fn git_paths(root: &Path) -> Vec<PathBuf> {
    Jail::git_entries(root).entries.into_keys().collect()
}

/// A snapshot of the `.git` entries under `root`, taken before a command.
pub(crate) struct GitBefore {
    root: PathBuf,
    before: GitSnapshot,
}

impl GitBefore {
    pub(crate) fn take(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            before: Jail::git_entries(root),
        }
    }

    /// After the command: a `.git` entry it created or moved is disarmed
    /// (deleted, or moved aside), and the reason to refuse is returned.
    pub(crate) fn check(&self) -> Option<String> {
        match Jail::sweep_git(&self.root, &self.before) {
            Ok(touched) if !touched.is_empty() => Some(format!(
                "the command created or moved a .git entry ({}); it was disarmed",
                touched
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            Ok(_) => None,
            Err(e) => Some(e),
        }
    }
}

const JAIL_SCRIPT: &str = r#"
set -eu
ROOT="$1"; WS="$2"
for d in usr bin lib lib64; do
  [ -d "/$d" ] || continue
  mkdir -p "$ROOT/$d"
  mount --bind "/$d" "$ROOT/$d"
  mount -o remount,bind,ro "$ROOT/$d"
done
mkdir -p "$ROOT/tmp" "$ROOT/proc" "$ROOT/dev" "$ROOT/work"
mount -t tmpfs tmpfs "$ROOT/tmp"
mount -t proc proc "$ROOT/proc"
for d in null zero urandom random; do
  [ -e "/dev/$d" ] || continue
  : > "$ROOT/dev/$d"
  mount --bind "/dev/$d" "$ROOT/dev/$d"
done
mount --bind "$WS" "$ROOT/work"
# Every existing .git entry is read-only inside the jail: git config and hooks
# are commands the HOST runs later, outside the jail. A .git created during the
# call cannot be mounted here (the mount point would itself be a new directory
# on the host), so it is quarantined by the post-exec check instead.
if [ -d "$WS/.git" ]; then
  mkdir -p "$ROOT/work/.git"
  mount --bind "$WS/.git" "$ROOT/work/.git"
  mount -o remount,bind,ro "$ROOT/work/.git"
elif [ -f "$WS/.git" ]; then
  mount --bind "$WS/.git" "$ROOT/work/.git"
  mount -o remount,bind,ro "$ROOT/work/.git"
fi

# Worktrees, submodules and nested repos: .git files or directories at any depth.
find "$WS" -name .git -prune -print 2>/dev/null | while IFS= read -r p; do
  rel=${p#"$WS"/}
  [ "$rel" = ".git" ] && continue
  t="$ROOT/work/$rel"
  if [ -d "$p" ]; then
    mkdir -p "$t"
  fi
  mount --bind "$p" "$t" || true
  mount -o remount,bind,ro "$t" || true
done
exec /usr/sbin/chroot "$ROOT" /usr/sbin/capsh --drop=all --caps="" --no-new-privs -- -c 'cd /work && eval "$OSCAR_CMD"'
"#;

/// Probe by running the *same* script `exec` runs, so a passing probe means the
/// mounts, chroot and capability drop all work — not just that `unshare` exists.
struct GitSnapshot {
    entries: std::collections::BTreeMap<PathBuf, (u64, i64, u64)>,
    unreadable: Vec<PathBuf>,
}

fn remove_path(path: &std::path::Path) -> Result<(), String> {
    if path.is_dir() {
        std::fs::remove_dir_all(path).map_err(|e| e.to_string())
    } else {
        std::fs::remove_file(path).map_err(|e| e.to_string())
    }
}

fn probe() -> bool {
    // Probe once per process: concurrent detections were racing on namespace
    // setup and producing spurious "unavailable" results.
    static RESULT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *RESULT.get_or_init(probe_once)
}

fn probe_once() -> bool {
    if !std::path::Path::new("/usr/sbin/capsh").exists()
        || !std::path::Path::new("/usr/sbin/chroot").exists()
    {
        return false;
    }
    // Unique per call: tests detect the jail concurrently and must not delete
    // each other's probe roots.
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let base =
        std::env::temp_dir().join(format!("oscar-jail-probe-{}-{nonce}", std::process::id()));
    let root = base.join("root");
    let ws = base.join("ws");
    if std::fs::create_dir_all(&root).is_err() || std::fs::create_dir_all(&ws).is_err() {
        return false;
    }
    let ok = std::process::Command::new("unshare")
        .args([
            "-Umrnp",
            "--fork",
            "--kill-child",
            "--propagation",
            "private",
            "--",
        ])
        .arg("/bin/sh")
        .arg("-c")
        .arg(JAIL_SCRIPT)
        .arg("oscar-probe")
        .arg(root.as_os_str())
        .arg(ws.as_os_str())
        .env_clear()
        .env(
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        )
        .env("OSCAR_CMD", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let _ = std::fs::remove_dir_all(&base);
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[test]
    fn stale_scratch_folders_of_dead_processes_are_swept_and_nothing_else() {
        let tmp = oscar_testkit::TempDir::new("jail-sweep");
        let make = |name: &str| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(dir.join("root/work")).unwrap();
            dir
        };
        // No process has this pid (above any pid_max).
        let dead = make("oscar-jail-4294967295");
        let mine = make(&format!("oscar-jail-{}", std::process::id()));
        let probe = make("oscar-jail-probe-1-2");
        let odd = make("oscar-jail-12x");
        let file = tmp.path().join("oscar-jail-4294967294");
        std::fs::write(&file, "not a folder").unwrap();
        // Young: left alone even when its process is gone.
        assert!(sweep_stale(tmp.path(), SystemTime::now()).is_empty());
        assert!(dead.exists());
        // Old: only the dead process's folder goes.
        let later = SystemTime::now() + STALE_AFTER + Duration::from_secs(60);
        assert_eq!(sweep_stale(tmp.path(), later), vec![dead.clone()]);
        assert!(!dead.exists());
        for kept in [&mine, &probe, &odd, &file] {
            assert!(kept.exists(), "{} was removed", kept.display());
        }
        // A folder that is not there: nothing happens.
        assert!(sweep_stale(&tmp.path().join("missing"), later).is_empty());
    }

    #[test]
    fn the_scratch_folder_is_this_process_and_removing_never_follows_a_link() {
        assert!(scratch_dir().ends_with(format!("oscar-jail-{}", std::process::id())));
        // (This process's own folder is not removed here: other tests'
        // jails use it while they run.)
        let tmp = oscar_testkit::TempDir::new("jail-remove");
        let dir = tmp.path().join("oscar-jail-1");
        std::fs::create_dir_all(dir.join("root/dev")).unwrap();
        std::fs::write(dir.join("root/dev/null"), "").unwrap();
        remove_folder(&dir);
        assert!(!dir.exists());
        // Again, with nothing there: harmless.
        remove_folder(&dir);
        // A link in its place: neither it nor what it points at is touched.
        let target = tmp.path().join("precious");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("keep"), "x").unwrap();
        std::os::unix::fs::symlink(&target, &dir).unwrap();
        remove_folder(&dir);
        assert!(target.join("keep").exists());
        assert!(std::fs::symlink_metadata(&dir).is_ok());
    }
}
