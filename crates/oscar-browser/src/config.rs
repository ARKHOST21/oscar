//! Browser configuration: which backend to use and how to start it.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

/// Which browser backend the tool may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Browserbase if configured, then `cdp_url`, then a local Chromium.
    #[default]
    Auto,
    /// The tool is disabled.
    Off,
    /// Launch a local Chromium-family browser.
    Local,
    /// Connect to an already running browser over CDP (`cdp_url`).
    Cdp,
    /// Create a Browserbase cloud session.
    Browserbase,
}

impl Mode {
    /// Parse `auto|off|local|cdp|browserbase` (case-insensitive). An empty
    /// string is `Auto`.
    pub fn parse(value: &str) -> Option<Mode> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Some(Mode::Auto),
            "off" | "none" | "disabled" | "false" => Some(Mode::Off),
            "local" => Some(Mode::Local),
            "cdp" => Some(Mode::Cdp),
            "browserbase" => Some(Mode::Browserbase),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Mode::Auto => "auto",
            Mode::Off => "off",
            Mode::Local => "local",
            Mode::Cdp => "cdp",
            Mode::Browserbase => "browserbase",
        }
    }
}

impl FromStr for Mode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Mode::parse(s).ok_or_else(|| {
            format!("unknown browser mode '{s}'; expected auto, off, local, cdp or browserbase")
        })
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Browserbase cloud browser settings. `Debug` never prints the API key.
#[derive(Clone, PartialEq, Eq)]
pub struct Browserbase {
    pub api_key: String,
    pub project_id: String,
    /// API root, without a trailing slash. Default `https://api.browserbase.com`.
    pub base_url: String,
    /// Browserbase's own stealth option (`browserSettings.advancedStealth`).
    /// Passed through only; Oscar ships no evasion code. Default false.
    pub advanced_stealth: bool,
    /// Ask for Browserbase proxies. Default true.
    pub proxies: bool,
    /// Ask for a keep-alive session. Default false.
    pub keep_alive: bool,
}

impl Browserbase {
    pub const DEFAULT_BASE_URL: &'static str = "https://api.browserbase.com";

    pub fn new(api_key: impl Into<String>, project_id: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            project_id: project_id.into(),
            base_url: Self::DEFAULT_BASE_URL.to_string(),
            advanced_stealth: false,
            proxies: true,
            keep_alive: false,
        }
    }
}

impl fmt::Debug for Browserbase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Browserbase")
            .field("api_key", &"<redacted>")
            .field("project_id", &self.project_id)
            .field("base_url", &self.base_url)
            .field("advanced_stealth", &self.advanced_stealth)
            .field("proxies", &self.proxies)
            .field("keep_alive", &self.keep_alive)
            .finish()
    }
}

/// Which profile a local browser starts with.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProfileMode {
    /// A fresh temporary profile (or `user_data_dir`, when set).
    #[default]
    Temporary,
    /// A private copy of the user's own Chrome/Chromium profile: cookies
    /// and local storage, copied into a temporary profile for the session
    /// and deleted with it. The live profile is never used in place.
    Real {
        /// The browser's user data folder (`~/.config/google-chrome`);
        /// `None` = look in the usual places.
        source: Option<PathBuf>,
        /// The profile inside it (`Default`, `Profile 1`).
        profile: String,
    },
}

/// How long an unused browser session stays open by default.
pub const DEFAULT_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// Everything the browser tool needs to pick and start a backend.
#[derive(Debug, Clone, Default)]
pub struct BrowserConfig {
    pub mode: Mode,
    /// Explicit browser binary (`BROWSER_EXECUTABLE`). When set, it is the
    /// only local browser considered.
    pub executable: Option<PathBuf>,
    /// `ws://…/devtools/browser/<id>` or `http://host:port` (resolved through
    /// `GET /json/version`). May carry a token; it is redacted in messages.
    pub cdp_url: Option<String>,
    pub browserbase: Option<Browserbase>,
    /// Persistent profile. `None` = a fresh temporary profile per launch,
    /// deleted when the session closes.
    pub user_data_dir: Option<PathBuf>,
    /// Show the window. Only true when asked for and a display is present.
    pub headed: bool,
    /// Extra Chromium flags, appended after Oscar's own.
    pub extra_args: Vec<String>,
    /// Allow navigating to private, loopback and link-local hosts.
    pub allow_private: bool,
    /// JavaScript dialogs nobody answered yet (`BROWSER_DIALOGS`).
    pub dialogs: crate::dialogs::DialogPolicy,
    /// How long a held dialog waits for the model before it is dismissed
    /// (`BROWSER_DIALOG_TIMEOUT`, seconds; default 60). Zero means the
    /// default.
    pub dialog_timeout: std::time::Duration,
    /// `BROWSER_PROFILE`: a temporary profile, or a copy of the user's own.
    pub profile: ProfileMode,
    /// Sessions unused this long are closed (`BROWSER_IDLE_TIMEOUT`,
    /// seconds; 0 = never). `None` here means never too.
    pub idle_timeout: Option<std::time::Duration>,
}

impl BrowserConfig {
    /// The dialog timeout in effect.
    pub fn dialog_wait(&self) -> std::time::Duration {
        if self.dialog_timeout.is_zero() {
            crate::dialogs::DEFAULT_DIALOG_TIMEOUT
        } else {
            self.dialog_timeout
        }
    }
}

/// Variables read by [`BrowserConfig::from_lookup`]. Each is asked for in
/// upper case first, then in lower case (so `browser_executable` from a config
/// file works too).
pub const CONFIG_KEYS: &[&str] = &[
    "BROWSER_MODE",
    "BROWSER_EXECUTABLE",
    "BROWSER_CDP_URL",
    "BROWSER_USER_DATA_DIR",
    "BROWSER_HEADED",
    "BROWSER_CHROMIUM_ARGS",
    "BROWSER_ALLOW_PRIVATE",
    "BROWSER_DIALOGS",
    "BROWSER_DIALOG_TIMEOUT",
    "BROWSER_PROFILE",
    "BROWSER_PROFILE_PATH",
    "BROWSER_PROFILE_NAME",
    "BROWSER_IDLE_TIMEOUT",
    "BROWSERBASE_API_KEY",
    "BROWSERBASE_PROJECT_ID",
    "BROWSERBASE_BASE_URL",
    "BROWSERBASE_ADVANCED_STEALTH",
    "BROWSERBASE_PROXIES",
    "BROWSERBASE_KEEP_ALIVE",
];

impl BrowserConfig {
    /// Build the configuration from a lookup function. `get` looks up a
    /// variable (the CLI passes env, then credentials.env, then config.toml
    /// keys). See [`CONFIG_KEYS`]. `DISPLAY` / `WAYLAND_DISPLAY` are asked for
    /// through `get` as well, falling back to the process environment.
    ///
    /// An unknown `BROWSER_MODE` falls back to `auto` with a warning; use
    /// [`Mode::parse`] to validate it up front.
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Self {
        let var = |key: &str| -> Option<String> {
            get(key)
                .or_else(|| get(&key.to_ascii_lowercase()))
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let flag = |key: &str, default: bool| -> bool {
            var(key).and_then(|v| parse_bool(&v)).unwrap_or(default)
        };

        let mode = match var("BROWSER_MODE") {
            None => Mode::Auto,
            Some(raw) => Mode::parse(&raw).unwrap_or_else(|| {
                tracing::warn!("unknown BROWSER_MODE '{raw}'; using auto");
                Mode::Auto
            }),
        };

        let browserbase = match (var("BROWSERBASE_API_KEY"), var("BROWSERBASE_PROJECT_ID")) {
            (Some(api_key), Some(project_id)) => Some(Browserbase {
                api_key,
                project_id,
                base_url: var("BROWSERBASE_BASE_URL")
                    .map(|u| u.trim_end_matches('/').to_string())
                    .unwrap_or_else(|| Browserbase::DEFAULT_BASE_URL.to_string()),
                advanced_stealth: flag("BROWSERBASE_ADVANCED_STEALTH", false),
                proxies: flag("BROWSERBASE_PROXIES", true),
                keep_alive: flag("BROWSERBASE_KEEP_ALIVE", false),
            }),
            _ => None,
        };

        let display = cfg!(target_os = "macos")
            || ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|k| {
                get(k)
                    .or_else(|| std::env::var(k).ok())
                    .is_some_and(|v| !v.trim().is_empty())
            });

        BrowserConfig {
            mode,
            executable: var("BROWSER_EXECUTABLE").map(PathBuf::from),
            cdp_url: var("BROWSER_CDP_URL"),
            browserbase,
            user_data_dir: var("BROWSER_USER_DATA_DIR").map(PathBuf::from),
            headed: flag("BROWSER_HEADED", false) && display,
            extra_args: var("BROWSER_CHROMIUM_ARGS")
                .map(|v| v.split_whitespace().map(str::to_string).collect())
                .unwrap_or_default(),
            allow_private: flag("BROWSER_ALLOW_PRIVATE", false),
            dialogs: match var("BROWSER_DIALOGS") {
                None => crate::dialogs::DialogPolicy::Ask,
                Some(raw) => crate::dialogs::DialogPolicy::parse(&raw).unwrap_or_else(|| {
                    tracing::warn!("unknown BROWSER_DIALOGS '{raw}'; using ask");
                    crate::dialogs::DialogPolicy::Ask
                }),
            },
            dialog_timeout: var("BROWSER_DIALOG_TIMEOUT")
                .and_then(|v| v.parse::<u64>().ok())
                .map(|secs| std::time::Duration::from_secs(secs.clamp(1, 3600)))
                .unwrap_or(crate::dialogs::DEFAULT_DIALOG_TIMEOUT),
            profile: match var("BROWSER_PROFILE")
                .map(|v| v.to_ascii_lowercase())
                .as_deref()
            {
                Some("real" | "mine" | "own" | "copy") => ProfileMode::Real {
                    source: var("BROWSER_PROFILE_PATH").map(PathBuf::from),
                    profile: var("BROWSER_PROFILE_NAME").unwrap_or_else(|| "Default".into()),
                },
                None | Some("temp" | "temporary" | "fresh" | "default") => ProfileMode::Temporary,
                Some(other) => {
                    tracing::warn!("unknown BROWSER_PROFILE '{other}'; using a temporary profile");
                    ProfileMode::Temporary
                }
            },
            idle_timeout: match var("BROWSER_IDLE_TIMEOUT").map(|v| v.parse::<u64>()) {
                None => Some(DEFAULT_IDLE_TIMEOUT),
                Some(Ok(0)) => None,
                Some(Ok(secs)) => Some(std::time::Duration::from_secs(secs.max(1))),
                Some(Err(_)) => {
                    tracing::warn!("BROWSER_IDLE_TIMEOUT is not a number of seconds; using 600");
                    Some(DEFAULT_IDLE_TIMEOUT)
                }
            },
        }
    }
}

/// `true|1|yes|on` / `false|0|no|off`, case-insensitive.
pub fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn modes_parse() {
        assert_eq!(Mode::parse("auto"), Some(Mode::Auto));
        assert_eq!(Mode::parse(" Browserbase "), Some(Mode::Browserbase));
        assert_eq!(Mode::parse("CDP"), Some(Mode::Cdp));
        assert_eq!(Mode::parse("off"), Some(Mode::Off));
        assert_eq!(Mode::parse("local"), Some(Mode::Local));
        assert_eq!(Mode::parse("chrome"), None);
        assert!("chrome".parse::<Mode>().is_err());
    }

    #[test]
    fn defaults_from_an_empty_lookup() {
        let cfg = BrowserConfig::from_lookup(&|_| None);
        assert_eq!(cfg.mode, Mode::Auto);
        assert!(cfg.executable.is_none());
        assert!(cfg.cdp_url.is_none());
        assert!(cfg.browserbase.is_none());
        assert!(!cfg.headed);
        assert!(!cfg.allow_private);
        assert!(cfg.extra_args.is_empty());
        assert_eq!(cfg.dialogs, crate::dialogs::DialogPolicy::Ask);
        assert_eq!(cfg.dialog_wait(), crate::dialogs::DEFAULT_DIALOG_TIMEOUT);
    }

    #[test]
    fn dialog_policy_and_timeout() {
        let cfg = BrowserConfig::from_lookup(&lookup(&[
            ("BROWSER_DIALOGS", "Dismiss"),
            ("BROWSER_DIALOG_TIMEOUT", "15"),
        ]));
        assert_eq!(cfg.dialogs, crate::dialogs::DialogPolicy::Dismiss);
        assert_eq!(cfg.dialog_wait(), std::time::Duration::from_secs(15));
        let cfg = BrowserConfig::from_lookup(&lookup(&[
            ("browser_dialogs", "accept"),
            ("browser_dialog_timeout", "0"),
        ]));
        assert_eq!(cfg.dialogs, crate::dialogs::DialogPolicy::Accept);
        assert_eq!(
            cfg.dialog_wait(),
            std::time::Duration::from_secs(1),
            "clamped"
        );
        let cfg = BrowserConfig::from_lookup(&lookup(&[("BROWSER_DIALOGS", "sometimes")]));
        assert_eq!(cfg.dialogs, crate::dialogs::DialogPolicy::Ask);
        assert_eq!(
            BrowserConfig::default().dialog_wait(),
            crate::dialogs::DEFAULT_DIALOG_TIMEOUT
        );
    }

    #[test]
    fn reads_every_key() {
        let get = lookup(&[
            ("BROWSER_MODE", "local"),
            ("BROWSER_EXECUTABLE", "/opt/chrome/chrome"),
            ("BROWSER_CDP_URL", "http://127.0.0.1:9222"),
            ("BROWSER_USER_DATA_DIR", "/tmp/profile"),
            ("BROWSER_HEADED", "true"),
            ("DISPLAY", ":0"),
            ("BROWSER_CHROMIUM_ARGS", "  --lang=en   --mute-audio "),
            ("BROWSER_ALLOW_PRIVATE", "yes"),
            ("BROWSERBASE_API_KEY", "bb_live_secret"),
            ("BROWSERBASE_PROJECT_ID", "proj"),
            ("BROWSERBASE_BASE_URL", "http://127.0.0.1:1/"),
            ("BROWSERBASE_ADVANCED_STEALTH", "true"),
            ("BROWSERBASE_PROXIES", "false"),
            ("BROWSERBASE_KEEP_ALIVE", "1"),
        ]);
        let cfg = BrowserConfig::from_lookup(&get);
        assert_eq!(cfg.mode, Mode::Local);
        assert_eq!(cfg.executable, Some(PathBuf::from("/opt/chrome/chrome")));
        assert_eq!(cfg.cdp_url.as_deref(), Some("http://127.0.0.1:9222"));
        assert_eq!(cfg.user_data_dir, Some(PathBuf::from("/tmp/profile")));
        assert!(cfg.headed);
        assert_eq!(cfg.extra_args, vec!["--lang=en", "--mute-audio"]);
        assert!(cfg.allow_private);
        let bb = cfg.browserbase.clone().unwrap();
        assert_eq!(bb.api_key, "bb_live_secret");
        assert_eq!(bb.project_id, "proj");
        assert_eq!(bb.base_url, "http://127.0.0.1:1");
        assert!(bb.advanced_stealth);
        assert!(!bb.proxies);
        assert!(bb.keep_alive);
        let debug = format!("{cfg:?}");
        assert!(!debug.contains("bb_live_secret"), "{debug}");
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn lower_case_keys_work_and_browserbase_needs_both_values() {
        let cfg = BrowserConfig::from_lookup(&lookup(&[
            ("browser_executable", "/x/chrome"),
            ("BROWSERBASE_API_KEY", "k"),
        ]));
        assert_eq!(cfg.executable, Some(PathBuf::from("/x/chrome")));
        assert!(cfg.browserbase.is_none());

        let cfg = BrowserConfig::from_lookup(&lookup(&[
            ("BROWSERBASE_API_KEY", "k"),
            ("BROWSERBASE_PROJECT_ID", "p"),
        ]));
        let bb = cfg.browserbase.unwrap();
        assert_eq!(bb.base_url, Browserbase::DEFAULT_BASE_URL);
        assert!(!bb.advanced_stealth);
        assert!(bb.proxies);
        assert!(!bb.keep_alive);
    }

    #[test]
    fn real_profile_and_idle_timeout() {
        let cfg = BrowserConfig::from_lookup(&|_| None);
        assert_eq!(cfg.profile, ProfileMode::Temporary);
        assert_eq!(cfg.idle_timeout, Some(DEFAULT_IDLE_TIMEOUT));
        let cfg = BrowserConfig::from_lookup(&lookup(&[
            ("BROWSER_PROFILE", "real"),
            ("BROWSER_PROFILE_PATH", "/srv/u/.config/chromium"),
            ("BROWSER_PROFILE_NAME", "Profile 1"),
            ("BROWSER_IDLE_TIMEOUT", "0"),
        ]));
        assert_eq!(
            cfg.profile,
            ProfileMode::Real {
                source: Some(PathBuf::from("/srv/u/.config/chromium")),
                profile: "Profile 1".into()
            }
        );
        assert_eq!(cfg.idle_timeout, None);
        let cfg = BrowserConfig::from_lookup(&lookup(&[
            ("browser_profile", "Real"),
            ("browser_idle_timeout", "120"),
        ]));
        assert_eq!(
            cfg.profile,
            ProfileMode::Real {
                source: None,
                profile: "Default".into()
            }
        );
        assert_eq!(cfg.idle_timeout, Some(std::time::Duration::from_secs(120)));
    }

    #[test]
    fn unknown_mode_falls_back_to_auto() {
        let cfg = BrowserConfig::from_lookup(&lookup(&[("BROWSER_MODE", "chrome")]));
        assert_eq!(cfg.mode, Mode::Auto);
    }
}
