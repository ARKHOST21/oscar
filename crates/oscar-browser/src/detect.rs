//! Cheap backend detection. Nothing here touches the network or starts a
//! process: it only reads configuration and the filesystem.

use crate::config::{BrowserConfig, Browserbase, Mode};
use std::path::{Path, PathBuf};

/// Whether the browser tool can be offered, and with which backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// `backend` is `"local"`, `"cdp"` or `"browserbase"`.
    Ready {
        backend: &'static str,
        detail: String,
    },
    /// `BROWSER_MODE=off`.
    Off,
    Unavailable {
        reason: String,
        hint: String,
    },
}

/// The backend a session would use.
#[derive(Debug, Clone)]
pub(crate) enum Backend {
    Local(PathBuf),
    Cdp(String),
    Browserbase(Browserbase),
}

impl Backend {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Backend::Local(_) => "local",
            Backend::Cdp(_) => "cdp",
            Backend::Browserbase(_) => "browserbase",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct NotUsable {
    pub reason: String,
    pub hint: String,
}

fn not_usable(reason: impl Into<String>, hint: impl Into<String>) -> NotUsable {
    NotUsable {
        reason: reason.into(),
        hint: hint.into(),
    }
}

const INSTALL_HINT: &str = "install Chromium (e.g. `apt install chromium` or `brew install --cask chromium`), \
     set BROWSER_EXECUTABLE to a Chromium-family binary, or set BROWSER_CDP_URL, \
     or BROWSERBASE_API_KEY and BROWSERBASE_PROJECT_ID";

/// Report whether a backend is usable. No network I/O, no launch.
pub fn detect(cfg: &BrowserConfig) -> Availability {
    match select_backend(cfg) {
        Ok(None) => Availability::Off,
        Ok(Some(backend)) => Availability::Ready {
            backend: backend.name(),
            detail: describe(&backend, cfg),
        },
        Err(e) => Availability::Unavailable {
            reason: e.reason,
            hint: e.hint,
        },
    }
}

fn describe(backend: &Backend, cfg: &BrowserConfig) -> String {
    match backend {
        Backend::Local(exe) => format!(
            "{} ({}{})",
            exe.display(),
            if cfg.headed { "headed" } else { "headless" },
            if cfg.user_data_dir.is_some() {
                ", persistent profile"
            } else {
                ", temporary profile"
            }
        ),
        Backend::Cdp(url) => format!("CDP endpoint {}", redact_url(url)),
        Backend::Browserbase(bb) => format!(
            "Browserbase project {} via {}",
            bb.project_id,
            redact_url(&bb.base_url)
        ),
    }
}

/// Pick the backend per the mode. `Ok(None)` means the tool is off.
pub(crate) fn select_backend(cfg: &BrowserConfig) -> Result<Option<Backend>, NotUsable> {
    match cfg.mode {
        Mode::Off => Ok(None),
        Mode::Browserbase => match &cfg.browserbase {
            Some(bb) => Ok(Some(Backend::Browserbase(bb.clone()))),
            None => Err(not_usable(
                "BROWSER_MODE is browserbase but Browserbase is not configured",
                "set both BROWSERBASE_API_KEY and BROWSERBASE_PROJECT_ID (e.g. in credentials.env)",
            )),
        },
        Mode::Cdp => match &cfg.cdp_url {
            Some(url) => cdp_backend(url).map(Some),
            None => Err(not_usable(
                "BROWSER_MODE is cdp but BROWSER_CDP_URL is not set",
                "set BROWSER_CDP_URL to ws://host:port/devtools/browser/<id> or http://host:port \
                 of a browser started with --remote-debugging-port",
            )),
        },
        Mode::Local => resolve_executable(cfg).map(|exe| Some(Backend::Local(exe))),
        Mode::Auto => {
            if let Some(bb) = &cfg.browserbase {
                return Ok(Some(Backend::Browserbase(bb.clone())));
            }
            if let Some(url) = &cfg.cdp_url {
                return cdp_backend(url).map(Some);
            }
            match resolve_executable(cfg) {
                Ok(exe) => Ok(Some(Backend::Local(exe))),
                Err(e) if cfg.executable.is_some() => Err(e),
                Err(_) => Err(not_usable(
                    "no browser backend: no Chromium-family browser was found, and neither \
                     BROWSER_CDP_URL nor Browserbase keys are set",
                    INSTALL_HINT,
                )),
            }
        }
    }
}

fn cdp_backend(url: &str) -> Result<Backend, NotUsable> {
    let scheme = url.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
    match scheme.as_deref() {
        Some("ws" | "wss" | "http" | "https") => Ok(Backend::Cdp(url.to_string())),
        _ => Err(not_usable(
            format!(
                "BROWSER_CDP_URL '{}' is not a ws://, wss://, http:// or https:// URL",
                redact_url(url)
            ),
            "use the browser's webSocketDebuggerUrl (ws://host:port/devtools/browser/<id>) \
             or its DevTools HTTP root (http://host:port)",
        )),
    }
}

/// The local browser binary: the explicit executable when one is configured
/// (and only that one), otherwise [`find_chromium`].
pub(crate) fn resolve_executable(cfg: &BrowserConfig) -> Result<PathBuf, NotUsable> {
    if let Some(exe) = &cfg.executable {
        let exe = expand_home(exe);
        return if !exe.exists() {
            Err(not_usable(
                format!("browser executable {} does not exist", exe.display()),
                "fix BROWSER_EXECUTABLE, or unset it to search PATH and the Playwright cache",
            ))
        } else if !is_executable(&exe) {
            Err(not_usable(
                format!(
                    "browser executable {} is not an executable file",
                    exe.display()
                ),
                "point BROWSER_EXECUTABLE at the browser binary itself (e.g. .../chrome)",
            ))
        } else {
            Ok(exe)
        };
    }
    find_chromium().ok_or_else(|| not_usable("no Chromium-family browser was found", INSTALL_HINT))
}

const PATH_NAMES: &[&str] = &[
    "chromium",
    "chromium-browser",
    "google-chrome",
    "google-chrome-stable",
    "chrome",
    "microsoft-edge",
    "brave-browser",
];

const MAC_APPS: &[&str] = &[
    "Chromium.app/Contents/MacOS/Chromium",
    "Google Chrome.app/Contents/MacOS/Google Chrome",
    "Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "Brave Browser.app/Contents/MacOS/Brave Browser",
];

/// Find a Chromium-family browser: PATH, then the Playwright cache (newest
/// revision first), then macOS application bundles. Filesystem only.
pub fn find_chromium() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in PATH_NAMES {
                let candidate = dir.join(name);
                if is_executable(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    if let Some(found) = playwright_root().and_then(|root| newest_playwright(&root)) {
        return Some(found);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    for base in [
        Some(PathBuf::from("/Applications")),
        home.map(|h| h.join("Applications")),
    ]
    .into_iter()
    .flatten()
    {
        for app in MAC_APPS {
            let candidate = base.join(app);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn playwright_root() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("PLAYWRIGHT_BROWSERS_PATH")
        && !custom.is_empty()
        && custom != "0"
    {
        return Some(PathBuf::from(custom));
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    if cfg!(target_os = "macos") {
        Some(home.join("Library/Caches/ms-playwright"))
    } else {
        Some(home.join(".cache/ms-playwright"))
    }
}

/// Newest browser in a Playwright cache. Layouts:
/// `chromium-<rev>/chrome-linux*/chrome`,
/// `chromium-<rev>/chrome-mac*/Chromium.app/...`,
/// `chromium_headless_shell-<rev>/chrome-linux*/headless_shell`,
/// `chromium_headless_shell-<rev>/chrome-headless-shell-<platform>/chrome-headless-shell`.
/// Higher revision wins; on a tie the full browser beats the headless shell.
pub(crate) fn newest_playwright(root: &Path) -> Option<PathBuf> {
    let mut found: Vec<(u64, u8, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let (rank, rev) = if let Some(rev) = name.strip_prefix("chromium_headless_shell-") {
            (0u8, rev)
        } else if let Some(rev) = name.strip_prefix("chromium-") {
            (1u8, rev)
        } else {
            continue;
        };
        let Ok(rev) = rev.parse::<u64>() else {
            continue;
        };
        let Ok(subdirs) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for sub in subdirs.flatten() {
            let dir = sub.path();
            let candidates = [
                "chrome",
                "headless_shell",
                "chrome-headless-shell",
                "Chromium.app/Contents/MacOS/Chromium",
                "Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
            ];
            if let Some(exe) = candidates
                .iter()
                .map(|c| dir.join(c))
                .find(|p| is_executable(p))
            {
                found.push((rev, rank, exe));
                break;
            }
        }
    }
    found
        .into_iter()
        .max_by_key(|f| (f.0, f.1))
        .map(|(_, _, p)| p)
}

fn expand_home(path: &Path) -> PathBuf {
    if let Ok(rest) = path.strip_prefix("~")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    path.to_path_buf()
}

pub(crate) fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// `scheme://host:port/path` with user info and query removed, so tokens
/// (`?token=`, `?signingKey=`, `user:pass@`) never reach a message or log.
pub fn redact_url(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(u) => {
            let mut out = format!("{}://", u.scheme());
            if let Some(host) = u.host_str() {
                out.push_str(host);
            }
            if let Some(port) = u.port() {
                out.push_str(&format!(":{port}"));
            }
            out.push_str(u.path());
            if u.query().is_some() || !u.username().is_empty() || u.password().is_some() {
                out.push_str(" (credentials hidden)");
            }
            out
        }
        Err(_) => "<unparseable URL>".to_string(),
    }
}

/// Chromium refuses to start as root with its sandbox on, and its sandbox
/// cannot work in most containers or where unprivileged user namespaces are
/// switched off. In those cases (and only those) `--no-sandbox` is added.
pub(crate) fn needs_no_sandbox() -> bool {
    running_as_root() || in_container() || userns_restricted()
}

fn running_as_root() -> bool {
    #[cfg(unix)]
    {
        nix::unistd::geteuid().is_root()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn in_container() -> bool {
    Path::new("/.dockerenv").exists() || Path::new("/run/.containerenv").exists()
}

fn userns_restricted() -> bool {
    let read = |p: &str| {
        std::fs::read_to_string(p)
            .ok()
            .map(|s| s.trim().to_string())
    };
    read("/proc/sys/kernel/unprivileged_userns_clone").as_deref() == Some("0")
        || read("/proc/sys/user/max_user_namespaces").as_deref() == Some("0")
        || read("/proc/sys/kernel/apparmor_restrict_unprivileged_userns").as_deref() == Some("1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_tokens() {
        assert_eq!(
            redact_url("wss://connect.example.com/x?signingKey=abc"),
            "wss://connect.example.com/x (credentials hidden)"
        );
        assert_eq!(
            redact_url("http://user:pw@127.0.0.1:9222"),
            "http://127.0.0.1:9222/ (credentials hidden)"
        );
        assert_eq!(
            redact_url("ws://127.0.0.1:9222/devtools/browser/a"),
            "ws://127.0.0.1:9222/devtools/browser/a"
        );
    }

    #[test]
    fn playwright_picks_newest_and_prefers_full_browser() {
        let root = oscar_testkit::TempDir::new("browser-pw-test");
        let mk = |rel: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            oscar_testkit::write_executable(&p, b"#!/bin/sh\n");
            p
        };
        mk("chromium-1100/chrome-linux/chrome");
        let shell =
            mk("chromium_headless_shell-1200/chrome-headless-shell-linux64/chrome-headless-shell");
        assert_eq!(newest_playwright(&root), Some(shell));
        let full = mk("chromium-1200/chrome-linux64/chrome");
        assert_eq!(newest_playwright(&root), Some(full));
        mk("chromium_headless_shell-1300/chrome-linux/headless_shell");
        assert!(
            newest_playwright(&root)
                .unwrap()
                .ends_with("headless_shell")
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
