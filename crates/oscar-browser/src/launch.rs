//! Local Chromium: launch in its own process group, find the DevTools
//! endpoint, and tear everything down (process group and temporary profile)
//! on close or drop.

use crate::config::{BrowserConfig, ProfileMode};
use crate::detect::{NotUsable, needs_no_sandbox};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, BufReader};

/// How long Chromium gets to write `DevToolsActivePort`.
pub(crate) const STARTUP_DEADLINE: Duration = Duration::from_secs(20);
const STDERR_LINES: usize = 30;

pub(crate) struct LocalBrowser {
    child: Option<tokio::process::Child>,
    pid: u32,
    profile: PathBuf,
    temporary: bool,
    stderr: Arc<Mutex<VecDeque<String>>>,
    /// What was copied from the user's own profile (`browser_profile =
    /// real`).
    pub(crate) copied: Option<crate::profile::Copied>,
}

impl LocalBrowser {
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    pub(crate) fn profile_dir(&self) -> &Path {
        &self.profile
    }

    fn stderr_tail(&self) -> String {
        stderr_tail(&self.stderr)
    }

    fn kill_group(&mut self) {
        #[cfg(unix)]
        {
            // The browser was spawned with process_group(0), so its pgid is
            // its pid. The leader is not reaped before this runs, so the id
            // cannot have been recycled.
            // Never signal pgid 0: that is our own process group.
            if let Ok(pid) = i32::try_from(self.pid)
                && pid > 0
            {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(pid),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
        }
        #[cfg(not(unix))]
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
        }
    }

    fn remove_profile(&self) {
        if !self.temporary {
            return;
        }
        for _ in 0..5 {
            match std::fs::remove_dir_all(&self.profile) {
                Ok(()) => return,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// Kill the process group, reap the browser, delete a temporary profile.
    /// (Chrome's `chrome_crashpad_handler` daemonizes out of the group; it
    /// exits by itself once the browser it watches is gone.)
    /// Callers that can, ask the browser to close first (`Browser.close`).
    pub(crate) async fn shutdown(&mut self) {
        self.kill_group();
        if let Some(mut child) = self.child.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        }
        self.remove_profile();
    }
}

impl Drop for LocalBrowser {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        self.kill_group();
        // Reap without blocking for long; tokio reaps stragglers later.
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        self.remove_profile();
    }
}

fn stderr_tail(buf: &Arc<Mutex<VecDeque<String>>>) -> String {
    let lines: Vec<String> = buf
        .lock()
        .map(|b| b.iter().cloned().collect())
        .unwrap_or_default();
    if lines.is_empty() {
        "(no output on stderr)".to_string()
    } else {
        lines.join("\n")
    }
}

fn temp_profile(root: &Path) -> std::io::Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::fs::create_dir_all(root)?;
    let dir = root.join(format!("oscar-browser-{}-{nanos}-{n}", std::process::id()));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir)?;
    Ok(dir)
}

/// Where a temporary profile goes: the system temp folder, or, for a
/// browser installed as a snap (Ubuntu's Chromium), the snap's own folder in
/// the home directory (`~/snap/chromium/common`). A snap has a /tmp of its
/// own: a profile in the system's is one the browser cannot see, so it
/// writes its DevTools port where Oscar never finds it.
fn profile_root(exe: &Path) -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match (snap_name(exe), home) {
        (Some(name), Some(home)) => home.join("snap").join(name).join("common"),
        _ => std::env::temp_dir(),
    }
}

/// The snap `exe` runs, if it is one: a command in /snap/bin (a link to
/// `snap` itself), a program inside /snap/<name>/, or a small script that
/// starts /snap/bin/<name> (Ubuntu's `chromium-browser`).
pub(crate) fn snap_name(exe: &Path) -> Option<String> {
    let real = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let named = |name: &std::ffi::OsStr| {
        let name = name.to_str()?;
        let ok = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        ok.then(|| name.to_string())
    };
    if real.file_name().is_some_and(|n| n == "snap") || exe.starts_with("/snap/bin") {
        return exe.file_name().filter(|n| *n != "snap").and_then(named);
    }
    if let Ok(rest) = real.strip_prefix("/snap") {
        return rest.iter().next().and_then(named);
    }
    // A wrapper script: only its first few kilobytes are read.
    let mut head = vec![0u8; 4096];
    let read = std::fs::File::open(&real)
        .and_then(|mut f| std::io::Read::read(&mut f, &mut head))
        .ok()?;
    let head = String::from_utf8_lossy(&head[..read]);
    if !head.starts_with("#!") {
        return None;
    }
    let at = head.find("/snap/bin/")? + "/snap/bin/".len();
    let name: String = head[at..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    (!name.is_empty()).then_some(name)
}

/// The command line, minus the executable.
pub(crate) fn chromium_args(cfg: &BrowserConfig, profile: &Path, no_sandbox: bool) -> Vec<String> {
    let mut args = vec![
        "--remote-debugging-port=0".to_string(),
        format!("--user-data-dir={}", profile.display()),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--disable-background-networking".to_string(),
        "--disable-sync".to_string(),
        "--disable-dev-shm-usage".to_string(),
    ];
    if !cfg.headed {
        args.push("--headless=new".to_string());
        // A desktop-sized viewport; a later --window-size in extra_args wins.
        args.push("--window-size=1280,900".to_string());
    }
    if no_sandbox {
        args.push("--no-sandbox".to_string());
    }
    // A copied profile keeps its folder name.
    if let ProfileMode::Real { profile, .. } = &cfg.profile
        && profile != "Default"
    {
        args.push(format!("--profile-directory={profile}"));
    }
    args.extend(cfg.extra_args.iter().cloned());
    args.push("about:blank".to_string());
    args
}

/// Launch the browser and return it with its browser-level websocket URL.
pub(crate) async fn launch(
    exe: &Path,
    cfg: &BrowserConfig,
) -> Result<(LocalBrowser, String), NotUsable> {
    let fail = |reason: String, hint: &str| NotUsable {
        reason,
        hint: hint.to_string(),
    };
    let mut copied = None;
    let (profile, temporary) = match (&cfg.profile, &cfg.user_data_dir) {
        (ProfileMode::Real { .. }, Some(_)) => {
            return Err(fail(
                "browser_profile = real and browser_user_data_dir are both set".to_string(),
                "choose one: unset browser_user_data_dir to use a private copy of your own \
                 profile, or unset browser_profile to keep a profile of Oscar's own",
            ));
        }
        (
            ProfileMode::Real {
                source,
                profile: name,
            },
            None,
        ) => {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let from = crate::profile::locate(source.as_deref(), name, home.as_deref())
                .map_err(|e| fail(e, "set BROWSER_PROFILE_PATH (and BROWSER_PROFILE_NAME)"))?;
            let dir = temp_profile(&profile_root(exe)).map_err(|e| {
                fail(
                    format!("cannot create a temporary browser profile: {e}"),
                    "check that the temp directory is writable",
                )
            })?;
            match crate::profile::copy(&from, &dir) {
                Ok(done) => copied = Some(done),
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&dir);
                    return Err(fail(
                        format!("cannot copy the browser profile: {e}"),
                        "check BROWSER_PROFILE_PATH, or unset browser_profile",
                    ));
                }
            }
            (dir, true)
        }
        (_, Some(dir)) => {
            std::fs::create_dir_all(dir).map_err(|e| {
                fail(
                    format!("cannot create browser profile {}: {e}", dir.display()),
                    "fix BROWSER_USER_DATA_DIR",
                )
            })?;
            // A stale file from an earlier run would point at a dead port.
            let _ = std::fs::remove_file(dir.join("DevToolsActivePort"));
            (dir.clone(), false)
        }
        (_, None) => (
            temp_profile(&profile_root(exe)).map_err(|e| {
                fail(
                    format!("cannot create a temporary browser profile: {e}"),
                    "check that the temp directory is writable",
                )
            })?,
            true,
        ),
    };

    let mut command = tokio::process::Command::new(exe);
    command
        .args(chromium_args(cfg, &profile, needs_no_sandbox()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            if temporary {
                let _ = std::fs::remove_dir_all(&profile);
            }
            return Err(fail(
                format!("cannot start {}: {e}", exe.display()),
                "set BROWSER_EXECUTABLE to a working Chromium-family binary",
            ));
        }
    };

    let stderr: Arc<Mutex<VecDeque<String>>> = Arc::default();
    if let Some(pipe) = child.stderr.take() {
        // Keep draining for the browser's whole life: a full pipe would
        // block it.
        let buf = stderr.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(pipe).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(mut b) = buf.lock() {
                    if b.len() == STDERR_LINES {
                        b.pop_front();
                    }
                    b.push_back(line.chars().take(300).collect());
                }
            }
        });
    }

    let mut browser = LocalBrowser {
        pid: child.id().unwrap_or(0),
        child: Some(child),
        profile,
        temporary,
        stderr,
        copied,
    };

    let port_file = browser.profile.join("DevToolsActivePort");
    let started = Instant::now();
    loop {
        if let Ok(text) = std::fs::read_to_string(&port_file) {
            let mut lines = text.lines();
            if let (Some(port), Some(path)) = (lines.next(), lines.next())
                && let Ok(port) = port.trim().parse::<u16>()
                && port != 0
                && path.starts_with('/')
            {
                let ws = format!("ws://127.0.0.1:{port}{}", path.trim());
                return Ok((browser, ws));
            }
        }
        let exited = browser
            .child
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten());
        if let Some(status) = exited {
            // The leader is reaped now; clean up its group right away.
            browser.kill_group();
            browser.child = None;
            browser.remove_profile();
            let tail = browser.stderr_tail();
            let hint = startup_hint(&tail, cfg);
            return Err(fail(
                format!(
                    "{} exited during startup ({status}). stderr:\n{tail}",
                    exe.display()
                ),
                &hint,
            ));
        }
        if started.elapsed() > STARTUP_DEADLINE {
            let tail = browser.stderr_tail();
            let hint = startup_hint(&tail, cfg);
            return Err(fail(
                format!(
                    "{} did not report a DevTools port within {}s. stderr:\n{tail}",
                    exe.display(),
                    STARTUP_DEADLINE.as_secs()
                ),
                &hint,
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn startup_hint(stderr: &str, cfg: &BrowserConfig) -> String {
    if stderr.contains("--no-sandbox") || stderr.contains("No usable sandbox") {
        return "the Chromium sandbox cannot start here; add --no-sandbox to BROWSER_CHROMIUM_ARGS"
            .to_string();
    }
    if let Some(dir) = &cfg.user_data_dir {
        return format!(
            "the profile {} may be in use by another browser; close it or change BROWSER_USER_DATA_DIR",
            dir.display()
        );
    }
    "check that the browser starts by hand (`<browser> --headless=new --dump-dom about:blank`), \
     install its missing libraries, or set BROWSER_EXECUTABLE / BROWSER_CHROMIUM_ARGS"
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A snap browser is recognised by its link to `snap`, its place under
    /// /snap, or a script that starts it; anything else is not a snap.
    #[test]
    fn a_snap_browser_is_recognised_however_it_is_started() {
        let dir = oscar_testkit::TempDir::new("snap-name");
        let snap = dir.join("snap");
        std::fs::write(&snap, b"\x7fELF").unwrap();
        let link = dir.join("chromium");
        std::os::unix::fs::symlink(&snap, &link).unwrap();
        assert_eq!(snap_name(&link).as_deref(), Some("chromium"));
        assert_eq!(snap_name(&snap), None);
        assert_eq!(
            snap_name(Path::new("/snap/bin/chromium")).as_deref(),
            Some("chromium")
        );
        assert_eq!(
            snap_name(Path::new(
                "/snap/chromium/3302/usr/lib/chromium-browser/chrome"
            ))
            .as_deref(),
            Some("chromium")
        );
        let script = dir.join("chromium-browser");
        std::fs::write(&script, "#!/bin/sh\nexec /snap/bin/chromium \"$@\"\n").unwrap();
        assert_eq!(snap_name(&script).as_deref(), Some("chromium"));
        let other = dir.join("chrome-wrapper");
        std::fs::write(&other, "#!/bin/sh\nexec /opt/google/chrome/chrome \"$@\"\n").unwrap();
        assert_eq!(snap_name(&other), None);
        let binary = dir.join("chrome");
        std::fs::write(&binary, b"\x7fELF /snap/bin/chromium").unwrap();
        assert_eq!(snap_name(&binary), None);
    }

    #[test]
    fn command_line() {
        let cfg = BrowserConfig {
            extra_args: vec!["--lang=en".into()],
            ..Default::default()
        };
        let args = chromium_args(&cfg, Path::new("/tmp/p"), true);
        assert_eq!(args[0], "--remote-debugging-port=0");
        assert!(args.contains(&"--user-data-dir=/tmp/p".to_string()));
        assert!(args.contains(&"--headless=new".to_string()));
        assert!(args.contains(&"--no-sandbox".to_string()));
        assert_eq!(args[args.len() - 2], "--lang=en");
        assert_eq!(args.last().unwrap(), "about:blank");

        let headed = BrowserConfig {
            headed: true,
            ..Default::default()
        };
        let args = chromium_args(&headed, Path::new("/tmp/p"), false);
        assert!(!args.iter().any(|a| a.starts_with("--headless")));
        assert!(!args.contains(&"--no-sandbox".to_string()));

        let copy = BrowserConfig {
            profile: ProfileMode::Real {
                source: None,
                profile: "Profile 2".into(),
            },
            ..Default::default()
        };
        let args = chromium_args(&copy, Path::new("/tmp/p"), false);
        assert!(args.contains(&"--profile-directory=Profile 2".to_string()));
    }
}
