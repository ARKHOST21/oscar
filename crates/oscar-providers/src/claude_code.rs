//! Claude Code as the model: the user's own `claude` program, signed in with
//! their own Claude subscription through Anthropic's sign-in, runs each step.
//!
//! Oscar never sees, stores or forwards that sign-in. It starts the
//! unmodified `claude` in print mode (stream-json in and out) with Claude
//! Code's own tools switched off (`--tools ""`), no settings, hooks or slash
//! commands, no saved sessions, and one MCP server: Oscar itself, reached
//! over a Unix socket in a private folder. When the model calls a tool,
//! Claude Code calls Oscar's MCP server; the call is held, the step goes back
//! to Oscar's loop as ordinary tool calls, and Oscar runs them through its
//! own approval gate and jail. The next step answers the held calls with
//! Oscar's results. The loop, approvals, steering and history stay Oscar's;
//! Claude Code only thinks.
//!
//! One `claude` process per conversation keeps Claude's context between
//! turns. When Oscar's history no longer continues what that process has
//! seen (compaction, a fallback model answered a step, a resumed session),
//! a fresh process starts with the conversation so far as a transcript.
//! Requests outside a conversation (titles, summaries) run in a process of
//! their own without tools.
//!
//! The system prompt goes in a file (mode 0600, in a 0700 folder) so it
//! never shows in the process list. That folder, with the MCP settings
//! and the sign-in settings beside the prompt, is in Oscar's home
//! (`run/claude-code/<pid>-<random>`), where the approval gate refuses
//! every tool call that reads, writes or deletes a file
//! (`oscar-approval`'s secret stores): not among the
//! temporary files, where a search of all of `/tmp` would read it. The
//! folder Claude Code runs in, and the socket in it, stay there
//! (`oscar-claude-code-<pid>-<random>`): nothing in it has contents, the
//! path of a socket has to be short, and a folder under the user's home
//! is no place to start Claude Code in. See [`PrivateDir`].
//!
//! The environment `claude` starts with is built, not inherited: where it
//! lives, how this machine reaches the network, and Claude Code's own ways
//! of signing in, as they are in the environment Oscar runs in
//! (`ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_USE_BEDROCK`,
//! `CLAUDE_CODE_USE_VERTEX` and what belongs to them; see [`child_env`]).
//! Anthropic's terms for products that run Claude Code say such a product
//! must not restrict Claude Code's built-in authentication methods, so
//! Oscar does not: `claude` signs in under Oscar the way it does when the
//! user runs it in the same environment. Everything else stays out (the
//! other providers' keys, chat tokens, the vault). Keys in Oscar's own
//! `credentials.env` are never in Oscar's environment (Oscar reads that
//! file itself), so an `ANTHROPIC_API_KEY` kept there for Oscar's
//! `anthropic` provider stays Oscar's and does not reach `claude`.
//!
//! The same goes for the sign-in the user set up in Claude Code's own
//! settings. Those settings are not loaded (no hooks, permissions or
//! plugins of the user's run here), so their sign-in part alone (a key
//! helper, the cloud credential helpers, the sign-in entries of the `env`
//! block) is read and handed back to Claude Code with `--settings`, in a
//! private file that is deleted once Claude Code has started (it reads
//! it once); see [`SignInSettings`]. A helper that needs a variable of
//! its own gets it when the user names it in [`EXTRA_ENV`].

use crate::notes::Notes;
use async_trait::async_trait;
use oscar_core::{
    Completion, CompletionRequest, Delta, DeltaSink, ImagePart, Message, Provider, ProviderError,
    ProviderItems, ReasoningEffort, Role, StopReason, ToolCall, Usage,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, mpsc, oneshot};

/// The provider id.
pub const ID: &str = "claude-code";
/// The MCP server name Claude Code knows Oscar by.
const SERVER: &str = "oscar";
/// How Claude Code names Oscar's tools to the model.
const PREFIX: &str = "mcp__oscar__";
/// `ProviderItems::api` of the mark on an answer: which process gave it.
const API: &str = "claude_code";
/// A conversation's process ends after this long without a request: as
/// long as Claude's prompt cache keeps the conversation on a subscription.
/// A new process gets it as a transcript, which is read in full again and
/// has long tool results cut.
const IDLE: Duration = Duration::from_secs(60 * 60);
/// The same while the machine is short of memory ([`short_of_memory`]).
const IDLE_SHORT_OF_MEMORY: Duration = Duration::from_secs(15 * 60);
/// At most this many conversation processes at once ([`least_needed`] ends
/// first).
const MAX_SESSIONS: usize = 6;
/// A tool result in a transcript is cut to this many characters.
const TRANSCRIPT_RESULT_CHARS: usize = 4_000;
/// Variables `claude` may see besides its sign-in ([`child_env`]): where
/// it lives, its own configuration, and how this machine reaches the
/// network.
const PASSED_ENV: &[&str] = &[
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "CLAUDE_CONFIG_DIR",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "NODE_EXTRA_CA_CERTS",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// Claude Code's own variables for signing in without its `/login`, beside
/// every `ANTHROPIC_*` one (the key, the token, the gateway address and
/// headers, the model names a cloud needs, a cloud's workspace, an
/// identity token): the switches to every provider Claude Code knows
/// (Amazon Bedrock and its Mantle endpoint, Google Vertex AI, Microsoft
/// Foundry, Claude Platform on AWS and on Google Cloud, a cloud gateway),
/// each cloud's "skip its own sign-in" switch, a subscription token made
/// by `claude setup-token`, a token or key handed over on an inherited
/// file descriptor (the variable holds its number; see
/// [`SignIn::SubscriptionTokenDescriptor`]), an organisation's own OAuth
/// address and client, and a client certificate. The names are the ones
/// in Claude Code 2.1.323.
///
/// Left out on purpose: the variables of a credential managed by a host
/// application (`CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST`,
/// `CLAUDE_CODE_HOST_AUTH_ENV_VAR`, `CLAUDE_CODE_HOST_CREDS_FILE`). They
/// are how Claude's desktop apps hand their own sign-in to the Claude
/// Code they start; under Oscar there is no such host to answer.
const AUTH_ENV: &[&str] = &[
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "CLAUDE_CODE_USE_GATEWAY",
    "CLAUDE_CODE_SKIP_BEDROCK_AUTH",
    "CLAUDE_CODE_SKIP_MANTLE_AUTH",
    "CLAUDE_CODE_SKIP_VERTEX_AUTH",
    "CLAUDE_CODE_SKIP_FOUNDRY_AUTH",
    "CLAUDE_CODE_SKIP_ANTHROPIC_AWS_AUTH",
    "CLAUDE_CODE_SKIP_ANTHROPIC_GOOGLE_CLOUD_AUTH",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_OAUTH_SCOPES",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
    "CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_CUSTOM_OAUTH_URL",
    "CLAUDE_CODE_OAUTH_CLIENT_ID",
    "CLAUDE_CODE_FEDERATION_CACHE_DIR",
    "CLAUDE_CODE_API_KEY_HELPER_TTL_MS",
    "CLAUDE_CODE_CLIENT_CERT",
    "CLAUDE_CODE_CLIENT_KEY",
    "CLAUDE_CODE_CLIENT_KEY_PASSPHRASE",
];
/// What a Google sign-in reads, passed only with `CLAUDE_CODE_USE_VERTEX`
/// or `CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD` (also `VERTEX_REGION_*` and
/// `CLOUDSDK_*`): the credentials file, the project (Claude Code reads the
/// lower-case names too), the region, and where the metadata server is.
const VERTEX_ENV: &[&str] = &[
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_QUOTA_PROJECT",
    "GCLOUD_PROJECT",
    "google_cloud_project",
    "gcloud_project",
    "CLOUD_ML_REGION",
    "GCE_METADATA_HOST",
    "GCE_METADATA_ROOT",
    "GCE_METADATA_IP",
    "METADATA_SERVER_DETECTION",
];
/// What Foundry's Entra ID sign-in reads, passed only with
/// `CLAUDE_CODE_USE_FOUNDRY`.
const FOUNDRY_ENV: &[&str] = &[
    "AZURE_CLIENT_ID",
    "AZURE_TENANT_ID",
    "AZURE_CLIENT_SECRET",
    "AZURE_CLIENT_CERTIFICATE_PATH",
    "AZURE_CLIENT_CERTIFICATE_PASSWORD",
    "AZURE_FEDERATED_TOKEN_FILE",
    "AZURE_AUTHORITY_HOST",
    "AZURE_CONFIG_DIR",
];

/// Whether a switch like `CLAUDE_CODE_USE_BEDROCK` is on, the way Claude
/// Code reads it (`1`, `true`, `yes` or `on`). Anything else leaves the
/// cloud off, and its credentials out.
fn switched_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        let v = v.trim().to_ascii_lowercase();
        matches!(v.as_str(), "1" | "true" | "yes" | "on")
    })
}

/// Whether `value` is written as one of Oscar's secret-manager references
/// (`op://…`, `bw://…`, `bws://…`, `kp://…`, `cmd:…`; see
/// `oscar_vault::Reference`). Oscar resolves those for its own providers;
/// to Claude Code such a value would be a wrong key, so it is not passed.
fn oscar_reference(value: &str) -> bool {
    let value = value.trim();
    ["op://", "bws://", "bw://", "kp://", "cmd:"]
        .iter()
        .any(|scheme| value.starts_with(scheme))
}

type EnvPair = (std::ffi::OsString, std::ffi::OsString);

/// Variables Oscar sets for Claude Code itself: nothing of the user's
/// replaces them.
const OWN_ENV: &[&str] = &["MCP_TOOL_TIMEOUT", "MCP_TIMEOUT", "TERM"];

/// Further variables to hand to Claude Code, by name (commas or blanks
/// between them), for a sign-in helper that needs them (`VAULT_ADDR`,
/// `OP_SERVICE_ACCOUNT_TOKEN`): the user names them, Oscar guesses none.
pub const EXTRA_ENV: &str = "OSCAR_CLAUDE_CODE_ENV";

/// The sign-in settings Claude Code's own `settings.json` may hold beside
/// its `env` block: commands it runs to get or renew a credential.
const SIGN_IN_SETTINGS: &[&str] = &[
    "apiKeyHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "gcpAuthRefresh",
];

/// An `env` block value as Claude Code reads it: a string as written, a
/// number or a boolean as its text (`1`, `1.5`, `true`), the way
/// JavaScript prints them (Claude Code's settings schema coerces the
/// block's values to strings, so `"CLAUDE_CODE_USE_BEDROCK": 1` and
/// `: true` both switch Bedrock on). Anything else is no variable.
fn env_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => i.to_string(),
            (_, Some(u), _) => u.to_string(),
            // `1.0` is `1` in JavaScript; whole numbers past what it
            // counts exactly keep serde's form.
            (_, _, Some(f)) if f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 => {
                format!("{f:.0}")
            }
            _ => n.to_string(),
        }),
        _ => None,
    }
}

/// A sign-in value shorter than this is a switch or a number, not a
/// secret to mask.
const MIN_SECRET_CHARS: usize = 6;

/// Whether the variable `name` with `value` holds a secret: its name says
/// so (a key, a token, a password, request headers), or the value is an
/// address with a sign-in in it (`https://user:password@host`).
fn secret_entry(name: &str, value: &str) -> bool {
    const SECRET_WORDS: &[&str] = &[
        "KEY",
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSPHRASE",
        "CREDENTIAL",
        "HEADERS",
        "AUTHORIZATION",
    ];
    let upper = name.to_ascii_uppercase();
    SECRET_WORDS.iter().any(|word| upper.contains(word))
        || value.split_once("://").is_some_and(|(_, rest)| {
            rest.split('/')
                .next()
                .is_some_and(|host| host.contains('@'))
        })
}

/// What Oscar says when Claude Code stopped: what it printed on standard
/// error, with the sign-in's `secrets` and anything shaped
/// like a key masked (the text goes into an error the user, the logs and
/// a chat may see), or `why` when it printed nothing.
fn stopped(why: &str, stderr: &str, secrets: &[String]) -> String {
    let tail = stderr.trim();
    if tail.is_empty() {
        return format!("Claude Code stopped ({why})");
    }
    // Masked before it is cut: a cut through a secret would leave its
    // start unrecognised.
    let mut text = tail.to_string();
    for secret in secrets {
        if text.contains(secret.as_str()) {
            text = text.replace(secret.as_str(), oscar_core::secret::LITERAL_MARKER);
        }
    }
    let text = oscar_core::secret::redact(&text);
    format!("Claude Code stopped: {}", cut(&text, 400))
}

/// The names [`EXTRA_ENV`] lists in `env`.
fn extra_names(env: &[EnvPair]) -> Vec<String> {
    env.iter()
        .find(|(k, _)| k.to_str() == Some(EXTRA_ENV))
        .and_then(|(_, v)| v.to_str())
        .map(|list| {
            list.split(|c: char| c == ',' || c.is_whitespace())
                .filter(|name| !name.is_empty() && !OWN_ENV.contains(name))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Which names are Claude Code's sign-in (or asked for by name): decided
/// once per launch, as the cloud switches say.
struct Passes {
    /// AWS's own credentials pass: Bedrock, its Mantle endpoint, or Claude
    /// Platform on AWS is switched on.
    aws: bool,
    /// Google's pass: Vertex AI or Claude Platform on Google Cloud.
    google: bool,
    foundry: bool,
    extra: Vec<String>,
}

impl Passes {
    /// For `env` and the user's Claude Code `settings`: a switch set in
    /// the settings' `env` block counts as Claude Code will read it there
    /// (over the environment's).
    fn of(env: &[EnvPair], settings: &SignInSettings) -> Self {
        let on = |name: &str| {
            let from_settings = settings
                .env
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str());
            switched_on(from_settings.or_else(|| {
                env.iter()
                    .find(|(k, _)| k.to_str() == Some(name))
                    .and_then(|(_, v)| v.to_str())
            }))
        };
        Self {
            aws: on("CLAUDE_CODE_USE_BEDROCK")
                || on("CLAUDE_CODE_USE_MANTLE")
                || on("CLAUDE_CODE_USE_ANTHROPIC_AWS"),
            google: on("CLAUDE_CODE_USE_VERTEX") || on("CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD"),
            foundry: on("CLAUDE_CODE_USE_FOUNDRY"),
            extra: extra_names(env),
        }
    }

    /// A sign-in variable: Claude Code's own, or a switched-on cloud's.
    fn sign_in(&self, name: &str) -> bool {
        name.starts_with("ANTHROPIC_")
            || AUTH_ENV.contains(&name)
            || (self.aws && name.starts_with("AWS_"))
            || (self.google
                && (VERTEX_ENV.contains(&name)
                    || name.starts_with("VERTEX_REGION_")
                    || name.starts_with("CLOUDSDK_")))
            || (self.foundry && FOUNDRY_ENV.contains(&name))
    }

    fn extra(&self, name: &str) -> bool {
        self.extra.iter().any(|n| n == name)
    }
}

/// The environment Claude Code starts with, out of `env` (the environment
/// Oscar runs in).
///
/// Passed as they are: [`PASSED_ENV`]; every `ANTHROPIC_*` variable and
/// [`AUTH_ENV`] (Claude Code's built-in ways of signing in, which a
/// product running it must not restrict); a cloud's own credentials only
/// when its switch is on: `AWS_*` with `CLAUDE_CODE_USE_BEDROCK`,
/// `CLAUDE_CODE_USE_MANTLE` or `CLAUDE_CODE_USE_ANTHROPIC_AWS`,
/// [`VERTEX_ENV`] with `CLAUDE_CODE_USE_VERTEX` or
/// `CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD`, [`FOUNDRY_ENV`] with
/// `CLAUDE_CODE_USE_FOUNDRY`; and what [`EXTRA_ENV`] names. Nothing else:
/// no other provider's key, no chat token, nothing of Oscar's. Of the
/// sign-in variables, an empty value and one of Oscar's secret-manager
/// references are left out.
///
/// What is not in `env` cannot pass: Oscar never loads `credentials.env`
/// into its environment, so a key kept there for Oscar's own providers
/// (an `ANTHROPIC_API_KEY` for `anthropic`) does not turn a subscription
/// run into a billed one. A key Claude Code should use is set where Claude
/// Code itself would find it: in the environment, or in its own settings
/// ([`SignInSettings`]).
pub fn child_env<I>(env: I) -> Vec<EnvPair>
where
    I: IntoIterator<Item = EnvPair>,
{
    child_env_with(env, &SignInSettings::default())
}

/// [`child_env`] when the user's Claude Code settings are `settings`: a
/// cloud switched on there lets that cloud's credentials through too.
pub fn child_env_with<I>(env: I, settings: &SignInSettings) -> Vec<EnvPair>
where
    I: IntoIterator<Item = EnvPair>,
{
    let env: Vec<EnvPair> = env.into_iter().collect();
    let passes = Passes::of(&env, settings);
    env.iter()
        .filter(|(name, value)| {
            let Some(name) = name.to_str() else {
                return false;
            };
            if PASSED_ENV.contains(&name) || passes.extra(name) {
                return true;
            }
            passes.sign_in(name)
                && !value.is_empty()
                && !value.to_str().is_some_and(oscar_reference)
        })
        .cloned()
        .collect()
}

/// The sign-in part of the user's own Claude Code settings
/// (`~/.claude/settings.json`, or `settings.json` in `CLAUDE_CONFIG_DIR`).
///
/// Oscar starts `claude` without the user's settings (no hooks,
/// permissions, plugins, MCP servers or model of theirs: `--setting-sources
/// ""`), which would also switch off the ways of signing in that live
/// there. So these, and only these, are read and handed back to Claude
/// Code through `--settings`: the helper commands in [`SIGN_IN_SETTINGS`]
/// and, of the `env` block, the variables [`child_env`] would let through
/// (and the proxy and certificate ones). Admin-managed settings need
/// nothing from Oscar: Claude Code reads those itself, always.
///
/// The values may be secrets (a key, a command with a token in it): they
/// go from the user's file to a private file for Claude Code, deleted as
/// soon as Claude Code has read it, and nowhere else. `Debug` shows names
/// only, and what Oscar quotes of Claude Code's errors has them masked.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SignInSettings {
    /// Setting name → command, as written.
    helpers: Vec<(String, String)>,
    /// The `env` block's entries, all of them: [`Self::for_claude`] picks.
    env: Vec<(String, String)>,
}

impl std::fmt::Debug for SignInSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names = |pairs: &[(String, String)]| -> Vec<String> {
            pairs.iter().map(|(name, _)| name.clone()).collect()
        };
        f.debug_struct("SignInSettings")
            .field("helpers", &names(&self.helpers))
            .field("env", &names(&self.env))
            .finish()
    }
}

impl SignInSettings {
    /// Where the user's Claude Code keeps its settings, as `env` says.
    pub fn path_in(env: &[EnvPair]) -> Option<PathBuf> {
        let get = |name: &str| {
            env.iter()
                .find(|(k, _)| k.to_str() == Some(name))
                .map(|(_, v)| v.clone())
                .filter(|v| !v.is_empty())
        };
        // Claude Code takes a folder that is not absolute from where it
        // is started, and under Oscar that is a private folder of the
        // conversation, not where Oscar runs: nothing of the user's is
        // there, so nothing is read (Oscar's guard of these files knows
        // absolute folders only, too).
        let file = match get("CLAUDE_CONFIG_DIR") {
            Some(dir) => PathBuf::from(dir).join("settings.json"),
            None => PathBuf::from(get("HOME")?).join(".claude/settings.json"),
        };
        file.is_absolute().then_some(file)
    }

    /// The user's, for the environment Oscar runs in.
    pub fn load() -> Self {
        let env: Vec<EnvPair> = std::env::vars_os().collect();
        Self::load_for(&env)
    }

    /// The user's, for `env`. A file that is missing or is not a JSON
    /// object gives nothing (Claude Code ignores such a file too).
    pub fn load_for(env: &[EnvPair]) -> Self {
        Self::path_in(env)
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    /// From a settings file's text: the sign-in keys, nothing else.
    pub fn parse(text: &str) -> Self {
        let Ok(Value::Object(all)) = serde_json::from_str::<Value>(text) else {
            return Self::default();
        };
        let helpers = SIGN_IN_SETTINGS
            .iter()
            .filter_map(|name| {
                let command = all.get(*name)?.as_str()?;
                (!command.trim().is_empty()).then(|| (name.to_string(), command.to_string()))
            })
            .collect();
        let env = all
            .get("env")
            .and_then(Value::as_object)
            .map(|block| {
                block
                    .iter()
                    .filter_map(|(name, value)| Some((name.clone(), env_text(value)?)))
                    .collect()
            })
            .unwrap_or_default();
        Self { helpers, env }
    }

    /// What must not show in an error (see [`stopped`]): the helper
    /// commands (a token may be written in one) and, of the sign-in
    /// values Claude Code gets from these settings and from `env`, those
    /// whose name says they hold a secret or whose value is an address
    /// with a sign-in in it. Short values (a switch, a number) are no
    /// secrets.
    fn secrets(&self, env: &[EnvPair]) -> Vec<String> {
        let passes = Passes::of(env, self);
        let from_settings = self
            .env
            .iter()
            .filter(|(name, _)| Self::env_passes(&passes, name))
            .map(|(name, value)| (name.as_str(), value.as_str()));
        let from_env = env.iter().filter_map(|(name, value)| {
            let (name, value) = (name.to_str()?, value.to_str()?);
            (passes.sign_in(name) || passes.extra(name)).then_some((name, value))
        });
        let mut out: Vec<String> = self
            .helpers
            .iter()
            .map(|(_, command)| command.trim().to_string())
            .chain(
                from_settings
                    .chain(from_env)
                    .filter(|(name, value)| secret_entry(name, value))
                    .map(|(_, value)| value.trim().to_string()),
            )
            .filter(|value| value.chars().count() >= MIN_SECRET_CHARS)
            .collect();
        // Longest first: a value that holds another is masked whole.
        out.sort_by_key(|value| std::cmp::Reverse(value.len()));
        out.dedup();
        out
    }

    fn helper(&self, name: &str) -> bool {
        self.helpers.iter().any(|(n, _)| n == name)
    }

    /// The `env` block's entry `name`, when it is one Claude Code gets.
    fn env_value(&self, passes: &Passes, name: &str) -> Option<&str> {
        self.env
            .iter()
            .find(|(n, _)| n == name)
            .filter(|(n, _)| Self::env_passes(passes, n))
            .map(|(_, v)| v.as_str())
    }

    /// Whether the `env` block's `name` is handed on: a sign-in variable,
    /// how the machine reaches the network, or one named in [`EXTRA_ENV`].
    fn env_passes(passes: &Passes, name: &str) -> bool {
        const NETWORK: &[&str] = &[
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "NO_PROXY",
            "https_proxy",
            "http_proxy",
            "no_proxy",
            "NODE_EXTRA_CA_CERTS",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
        ];
        !OWN_ENV.contains(&name)
            && (passes.sign_in(name) || NETWORK.contains(&name) || passes.extra(name))
    }

    /// The settings Claude Code is started with (`--settings`), when the
    /// user's hold anything of its sign-in: the helpers and the `env`
    /// entries that pass, as written. `None`: nothing to hand on.
    pub fn for_claude(&self, env: &[EnvPair]) -> Option<Value> {
        let passes = Passes::of(env, self);
        let mut out = serde_json::Map::new();
        for (name, command) in &self.helpers {
            out.insert(name.clone(), Value::String(command.clone()));
        }
        let block: serde_json::Map<String, Value> = self
            .env
            .iter()
            .filter(|(name, _)| Self::env_passes(&passes, name))
            .map(|(name, value)| (name.clone(), Value::String(value.clone())))
            .collect();
        if !block.is_empty() {
            out.insert("env".into(), Value::Object(block));
        }
        (!out.is_empty()).then_some(Value::Object(out))
    }

    /// The names handed on, for a log line: never a value.
    fn names(&self, env: &[EnvPair]) -> Vec<String> {
        let passes = Passes::of(env, self);
        self.helpers
            .iter()
            .map(|(name, _)| name.clone())
            .chain(
                self.env
                    .iter()
                    .filter(|(name, _)| Self::env_passes(&passes, name))
                    .map(|(name, _)| format!("env.{name}")),
            )
            .collect()
    }
}

/// Where a sign-in variable is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The environment Oscar runs in.
    Environment,
    /// The `env` block of the user's Claude Code `settings.json`.
    Settings,
}

impl Origin {
    fn words(self) -> &'static str {
        match self {
            Self::Environment => "the environment",
            Self::Settings => "Claude Code's settings.json",
        }
    }
}

/// How Claude Code signs in when started from an environment and the
/// user's settings: what its own order of precedence picks (a cloud
/// gateway, then a cloud's switch in Claude Code's order, then a bearer
/// token, a key, a key helper, a subscription token, an Anthropic profile
/// or workload identity federation, then its `/login`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignIn {
    /// Claude Code's own sign-in (`/login`): the user's Claude subscription.
    Subscription,
    /// `CLAUDE_CODE_OAUTH_TOKEN`: a subscription token (`claude setup-token`).
    SubscriptionToken(Origin),
    /// `ANTHROPIC_API_KEY`: the Claude API, billed per token.
    ApiKey(Origin),
    /// `apiKeyHelper` in the user's Claude Code settings: a command that
    /// prints the key.
    KeyHelper,
    /// `ANTHROPIC_AUTH_TOKEN`: a bearer token (an LLM gateway, say).
    AuthToken(Origin),
    /// `CLAUDE_CODE_USE_BEDROCK`: Amazon Bedrock.
    Bedrock(Origin),
    /// `CLAUDE_CODE_USE_VERTEX`: Google Vertex AI.
    Vertex(Origin),
    /// `CLAUDE_CODE_USE_FOUNDRY`: Microsoft Foundry.
    Foundry(Origin),
    /// `CLAUDE_CODE_USE_MANTLE` (without `CLAUDE_CODE_USE_BEDROCK`): Amazon
    /// Bedrock's Mantle endpoint.
    Mantle(Origin),
    /// `CLAUDE_CODE_USE_ANTHROPIC_AWS`: Claude Platform on AWS.
    AnthropicAws(Origin),
    /// `CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD`: Claude Platform on Google
    /// Cloud.
    AnthropicGoogleCloud(Origin),
    /// `CLAUDE_CODE_USE_GATEWAY` with `ANTHROPIC_BASE_URL` and a token
    /// (`ANTHROPIC_AUTH_TOKEN`, or one on the descriptor
    /// `CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR` names): a cloud
    /// gateway. Without both, Claude Code ignores the switch.
    Gateway(Origin),
    /// `CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR`: an API key Claude Code reads
    /// from a file descriptor it inherits.
    ApiKeyDescriptor(Origin),
    /// `CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR`: a subscription token
    /// Claude Code reads from a file descriptor it inherits. Oscar never
    /// opens, reads or closes that descriptor: whoever starts Oscar
    /// leaves it open (not close-on-exec), Oscar keeps it from everything
    /// it runs but `claude` ([`shield_descriptors`]), and so every
    /// `claude` Oscar starts inherits it. Claude Code reads a regular
    /// file through
    /// `/proc/self/fd/<n>` (from its start, each time), a pipe or socket
    /// once: then only the first `claude` gets the token.
    SubscriptionTokenDescriptor(Origin),
    /// `ANTHROPIC_PROFILE`: a profile of Anthropic's own command-line
    /// tools (`<config>/configs/<name>.json`, signed in with `ant auth
    /// login` or by workload identity federation).
    Profile(Origin),
    /// `ANTHROPIC_FEDERATION_RULE_ID` with `ANTHROPIC_ORGANIZATION_ID`:
    /// workload identity federation (an identity token from
    /// `ANTHROPIC_IDENTITY_TOKEN` or `ANTHROPIC_IDENTITY_TOKEN_FILE` is
    /// exchanged for access).
    Federation(Origin),
}

/// Whether the Anthropic profile `name` signs in, the way Claude Code
/// checks it: `configs/<name>.json` in the configuration folder
/// (`ANTHROPIC_CONFIG_DIR`, else `anthropic` in `XDG_CONFIG_HOME`, else
/// `~/.config/anthropic`) says `oidc_federation`, or `user_oauth` with
/// credentials saved for it. Only the profile's type is read, and of the
/// credentials file whether it is empty: never a credential.
fn profile_signs_in<'a>(get: impl Fn(&str) -> Option<&'a str>, name: &str) -> bool {
    let set = |var: &str| get(var).map(str::trim).filter(|v| !v.is_empty());
    let dir = match (
        set("ANTHROPIC_CONFIG_DIR"),
        set("XDG_CONFIG_HOME"),
        set("HOME"),
    ) {
        (Some(dir), _, _) => PathBuf::from(dir),
        (None, Some(xdg), _) => PathBuf::from(xdg).join("anthropic"),
        (None, None, Some(home)) => PathBuf::from(home).join(".config").join("anthropic"),
        (None, None, None) => return false,
    };
    let Some(config) = std::fs::read_to_string(dir.join("configs").join(format!("{name}.json")))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return false;
    };
    match config["authentication"]["type"].as_str() {
        Some("oidc_federation") => true,
        Some("user_oauth") => {
            let credentials = config["authentication"]["credentials_path"]
                .as_str()
                .map(PathBuf::from)
                .unwrap_or_else(|| dir.join("credentials").join(format!("{name}.json")));
            std::fs::metadata(credentials).is_ok_and(|m| m.len() > 0)
        }
        _ => false,
    }
}

impl SignIn {
    /// In the environment Oscar runs in, with the user's Claude Code
    /// settings.
    pub fn detect() -> Self {
        let env: Vec<EnvPair> = std::env::vars_os().collect();
        let settings = SignInSettings::load_for(&env);
        Self::of_with(env, &settings)
    }

    /// In `env` alone, by what [`child_env`] lets through of it.
    pub fn of<I>(env: I) -> Self
    where
        I: IntoIterator<Item = EnvPair>,
    {
        Self::of_with(env, &SignInSettings::default())
    }

    /// In `env` with the user's Claude Code `settings`, whose `env` block
    /// Claude Code reads over the environment.
    pub fn of_with<I>(env: I, settings: &SignInSettings) -> Self
    where
        I: IntoIterator<Item = EnvPair>,
    {
        let env: Vec<EnvPair> = env.into_iter().collect();
        let passes = Passes::of(&env, settings);
        let passed = child_env_with(env.iter().cloned(), settings);
        // The value Claude Code ends up with, and where it is set.
        let get = |name: &str| -> Option<(&str, Origin)> {
            settings
                .env_value(&passes, name)
                .map(|v| (v, Origin::Settings))
                .or_else(|| {
                    passed
                        .iter()
                        .find(|(k, _)| k.to_str() == Some(name))
                        .and_then(|(_, v)| v.to_str())
                        .map(|v| (v, Origin::Environment))
                })
        };
        let on = |name: &str| {
            get(name)
                .filter(|(v, _)| switched_on(Some(*v)))
                .map(|(_, o)| o)
        };
        let set = |name: &str| {
            get(name)
                .filter(|(v, _)| !v.trim().is_empty())
                .map(|(_, o)| o)
        };
        // Claude Code's own order (2.1.323): the gateway, Bedrock,
        // Foundry, Claude Platform on AWS, on Google Cloud, Mantle,
        // Vertex AI; then its own API.
        // A variable that names an inherited file descriptor by number.
        let descriptor = |name: &str| {
            get(name)
                .filter(|(v, _)| v.trim().parse::<u32>().is_ok())
                .map(|(_, o)| o)
        };
        let gateway = on("CLAUDE_CODE_USE_GATEWAY").filter(|_| {
            set("ANTHROPIC_BASE_URL").is_some()
                && (set("ANTHROPIC_AUTH_TOKEN").is_some()
                    || descriptor("CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR").is_some())
        });
        if let Some(origin) = gateway {
            Self::Gateway(origin)
        } else if let Some(origin) = on("CLAUDE_CODE_USE_BEDROCK") {
            Self::Bedrock(origin)
        } else if let Some(origin) = on("CLAUDE_CODE_USE_FOUNDRY") {
            Self::Foundry(origin)
        } else if let Some(origin) = on("CLAUDE_CODE_USE_ANTHROPIC_AWS") {
            Self::AnthropicAws(origin)
        } else if let Some(origin) = on("CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD") {
            Self::AnthropicGoogleCloud(origin)
        } else if let Some(origin) = on("CLAUDE_CODE_USE_MANTLE") {
            Self::Mantle(origin)
        } else if let Some(origin) = on("CLAUDE_CODE_USE_VERTEX") {
            Self::Vertex(origin)
        } else if let Some(origin) = set("ANTHROPIC_AUTH_TOKEN") {
            Self::AuthToken(origin)
        } else if let Some(origin) = set("ANTHROPIC_API_KEY") {
            Self::ApiKey(origin)
        } else if let Some(origin) = descriptor("CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR") {
            Self::ApiKeyDescriptor(origin)
        } else if settings.helper("apiKeyHelper") {
            Self::KeyHelper
        } else if let Some(origin) = set("CLAUDE_CODE_OAUTH_TOKEN") {
            Self::SubscriptionToken(origin)
        } else if let Some(origin) = descriptor("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR") {
            Self::SubscriptionTokenDescriptor(origin)
        } else if let Some((name, origin)) = get("ANTHROPIC_PROFILE")
            .map(|(v, o)| (v.trim(), o))
            .filter(|(v, _)| !v.is_empty())
        {
            // A profile named outright decides alone: when it does not
            // sign in, Claude Code goes on to its `/login`, not to the
            // federation variables.
            if profile_signs_in(|var| get(var).map(|(v, _)| v), name) {
                Self::Profile(origin)
            } else {
                Self::Subscription
            }
        } else if let Some(origin) = set("ANTHROPIC_FEDERATION_RULE_ID")
            .filter(|_| set("ANTHROPIC_ORGANIZATION_ID").is_some())
        {
            Self::Federation(origin)
        } else {
            // A default profile in `~/.config/anthropic` may sign Claude
            // Code in here too, but only when it has no `/login` of its
            // own, which Oscar cannot see: counted as its own sign-in.
            Self::Subscription
        }
    }

    /// The variable (or setting) that decides it; `None` for Claude Code's
    /// own sign-in.
    pub fn variable(self) -> Option<&'static str> {
        match self {
            Self::Subscription => None,
            Self::SubscriptionToken(_) => Some("CLAUDE_CODE_OAUTH_TOKEN"),
            Self::ApiKey(_) => Some("ANTHROPIC_API_KEY"),
            Self::KeyHelper => Some("apiKeyHelper"),
            Self::AuthToken(_) => Some("ANTHROPIC_AUTH_TOKEN"),
            Self::Bedrock(_) => Some("CLAUDE_CODE_USE_BEDROCK"),
            Self::Vertex(_) => Some("CLAUDE_CODE_USE_VERTEX"),
            Self::Foundry(_) => Some("CLAUDE_CODE_USE_FOUNDRY"),
            Self::Mantle(_) => Some("CLAUDE_CODE_USE_MANTLE"),
            Self::AnthropicAws(_) => Some("CLAUDE_CODE_USE_ANTHROPIC_AWS"),
            Self::AnthropicGoogleCloud(_) => Some("CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD"),
            Self::Gateway(_) => Some("CLAUDE_CODE_USE_GATEWAY"),
            Self::ApiKeyDescriptor(_) => Some("CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR"),
            Self::SubscriptionTokenDescriptor(_) => Some("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR"),
            Self::Profile(_) => Some("ANTHROPIC_PROFILE"),
            Self::Federation(_) => Some("ANTHROPIC_FEDERATION_RULE_ID"),
        }
    }

    /// Where that variable is set (a key helper is always a setting).
    pub fn origin(self) -> Option<Origin> {
        match self {
            Self::Subscription => None,
            Self::KeyHelper => Some(Origin::Settings),
            Self::SubscriptionToken(o)
            | Self::ApiKey(o)
            | Self::AuthToken(o)
            | Self::Bedrock(o)
            | Self::Vertex(o)
            | Self::Foundry(o)
            | Self::Mantle(o)
            | Self::AnthropicAws(o)
            | Self::AnthropicGoogleCloud(o)
            | Self::Gateway(o)
            | Self::ApiKeyDescriptor(o)
            | Self::SubscriptionTokenDescriptor(o)
            | Self::Profile(o)
            | Self::Federation(o) => Some(o),
        }
    }

    /// The variable with its place: "ANTHROPIC_API_KEY from the
    /// environment", "the apiKeyHelper in Claude Code's settings.json".
    pub fn source(self) -> Option<String> {
        let (name, origin) = (self.variable()?, self.origin()?);
        Some(match self {
            Self::KeyHelper => format!("the {name} in {}", origin.words()),
            _ => format!("{name} from {}", origin.words()),
        })
    }

    /// What takes it away again: "unset ANTHROPIC_API_KEY for Oscar",
    /// "remove apiKeyHelper from Claude Code's settings.json".
    pub fn undo(self) -> Option<String> {
        let (name, origin) = (self.variable()?, self.origin()?);
        Some(match origin {
            Origin::Environment => format!("unset {name} for Oscar"),
            Origin::Settings => format!("remove {name} from {}", origin.words()),
        })
    }

    /// A name for it, to keep with a session's record (what paid for its
    /// turns): the method and where it is set, never a value. Read back
    /// with [`SignIn::named`].
    pub fn name(self) -> String {
        let method = match self {
            Self::Subscription => "subscription",
            Self::SubscriptionToken(_) => "subscription_token",
            Self::ApiKey(_) => "api_key",
            Self::KeyHelper => "key_helper",
            Self::AuthToken(_) => "auth_token",
            Self::Bedrock(_) => "bedrock",
            Self::Vertex(_) => "vertex",
            Self::Foundry(_) => "foundry",
            Self::Mantle(_) => "mantle",
            Self::AnthropicAws(_) => "anthropic_aws",
            Self::AnthropicGoogleCloud(_) => "anthropic_google_cloud",
            Self::Gateway(_) => "gateway",
            Self::ApiKeyDescriptor(_) => "api_key_descriptor",
            Self::SubscriptionTokenDescriptor(_) => "subscription_token_descriptor",
            Self::Profile(_) => "profile",
            Self::Federation(_) => "federation",
        };
        match (self, self.origin()) {
            (Self::Subscription | Self::KeyHelper, _) | (_, None) => method.to_string(),
            (_, Some(Origin::Environment)) => format!("{method}/environment"),
            (_, Some(Origin::Settings)) => format!("{method}/settings"),
        }
    }

    /// The sign-in [`SignIn::name`] wrote; `None` for a name this Oscar
    /// does not know.
    pub fn named(name: &str) -> Option<Self> {
        let (method, origin) = match name.trim().split_once('/') {
            Some((method, "environment")) => (method, Some(Origin::Environment)),
            Some((method, "settings")) => (method, Some(Origin::Settings)),
            Some(_) => return None,
            None => (name.trim(), None),
        };
        Some(match (method, origin) {
            ("subscription", None) => Self::Subscription,
            ("key_helper", None) => Self::KeyHelper,
            ("subscription_token", Some(o)) => Self::SubscriptionToken(o),
            ("api_key", Some(o)) => Self::ApiKey(o),
            ("auth_token", Some(o)) => Self::AuthToken(o),
            ("bedrock", Some(o)) => Self::Bedrock(o),
            ("vertex", Some(o)) => Self::Vertex(o),
            ("foundry", Some(o)) => Self::Foundry(o),
            ("mantle", Some(o)) => Self::Mantle(o),
            ("anthropic_aws", Some(o)) => Self::AnthropicAws(o),
            ("anthropic_google_cloud", Some(o)) => Self::AnthropicGoogleCloud(o),
            ("gateway", Some(o)) => Self::Gateway(o),
            ("api_key_descriptor", Some(o)) => Self::ApiKeyDescriptor(o),
            ("subscription_token_descriptor", Some(o)) => Self::SubscriptionTokenDescriptor(o),
            ("profile", Some(o)) => Self::Profile(o),
            ("federation", Some(o)) => Self::Federation(o),
            _ => return None,
        })
    }

    /// Whether the run counts against a Claude subscription's limits
    /// rather than an API account or a cloud.
    pub fn is_subscription(self) -> bool {
        matches!(
            self,
            Self::Subscription | Self::SubscriptionToken(_) | Self::SubscriptionTokenDescriptor(_)
        )
    }

    /// In words, for `oscar doctor` and notes: never a value.
    pub fn words(self) -> String {
        let place = self.origin().map(Origin::words).unwrap_or_default();
        match self {
            Self::Subscription => {
                "your own sign-in inside Claude Code (your Claude subscription)".into()
            }
            Self::SubscriptionToken(_) => {
                format!("your Claude subscription, through CLAUDE_CODE_OAUTH_TOKEN in {place}")
            }
            Self::ApiKey(_) => format!("the Claude API, with ANTHROPIC_API_KEY from {place}"),
            Self::KeyHelper => {
                format!("the Claude API, with the key the apiKeyHelper in {place} gives")
            }
            Self::AuthToken(_) => format!("a bearer token, ANTHROPIC_AUTH_TOKEN from {place}"),
            Self::Bedrock(_) => format!("Amazon Bedrock (CLAUDE_CODE_USE_BEDROCK in {place})"),
            Self::Vertex(_) => format!("Google Vertex AI (CLAUDE_CODE_USE_VERTEX in {place})"),
            Self::Foundry(_) => format!("Microsoft Foundry (CLAUDE_CODE_USE_FOUNDRY in {place})"),
            Self::Mantle(_) => {
                format!("Amazon Bedrock's Mantle endpoint (CLAUDE_CODE_USE_MANTLE in {place})")
            }
            Self::AnthropicAws(_) => {
                format!("Claude Platform on AWS (CLAUDE_CODE_USE_ANTHROPIC_AWS in {place})")
            }
            Self::AnthropicGoogleCloud(_) => format!(
                "Claude Platform on Google Cloud (CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD in \
                 {place})"
            ),
            Self::Gateway(_) => format!(
                "a cloud gateway (CLAUDE_CODE_USE_GATEWAY in {place}, with ANTHROPIC_BASE_URL \
                 and its token)"
            ),
            Self::ApiKeyDescriptor(_) => format!(
                "the Claude API, with the key on the file descriptor \
                 CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR names in {place}"
            ),
            Self::SubscriptionTokenDescriptor(_) => format!(
                "your Claude subscription, through the token on the file descriptor \
                 CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR names in {place}"
            ),
            Self::Profile(_) => {
                format!("an Anthropic profile (ANTHROPIC_PROFILE in {place})")
            }
            Self::Federation(_) => format!(
                "workload identity federation (ANTHROPIC_FEDERATION_RULE_ID and \
                 ANTHROPIC_ORGANIZATION_ID in {place})"
            ),
        }
    }
}

/// The variables that name a file descriptor Claude Code reads a token or
/// a key from.
const DESCRIPTOR_ENV: &[&str] = &[
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
    "CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR",
];

/// The sign-in descriptors [`shield_descriptors`] closed to other
/// programs: opened again for `claude` alone when it is started.
fn shielded() -> std::sync::MutexGuard<'static, Vec<std::os::fd::RawFd>> {
    static SHIELDED: std::sync::Mutex<Vec<std::os::fd::RawFd>> = std::sync::Mutex::new(Vec::new());
    SHIELDED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keep a sign-in handed over on a file descriptor Claude Code's alone.
///
/// A launcher may give Claude Code its token on a descriptor Oscar
/// inherits (`CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR=<n>`, and the same
/// for an API key and a gateway's token). Left as it is, every program
/// Oscar starts would inherit it too: a shell command of the model's
/// could read the token. So each such descriptor is marked close-on-exec
/// here, and the mark is taken off again only in the `claude` Oscar
/// starts ([`Session::start`]). Oscar never reads or closes it.
///
/// For the very start of the program: before anything is started from
/// it, and before Oscar opens descriptors of its own (the async runtime's
/// among them). The variable may be stale (inherited from a session whose
/// descriptor was not), and its number would then name whatever Oscar
/// opened next. So only what is open at this point counts, and only what
/// a token can be handed over on: a pipe, a socket or a regular file. A
/// descriptor named in the environment or in the `env` block of the
/// user's Claude Code settings counts; standard input, output and error
/// are never touched.
pub fn shield_descriptors() {
    let env: Vec<EnvPair> = std::env::vars_os().collect();
    let settings = SignInSettings::load_for(&env);
    let named = DESCRIPTOR_ENV.iter().flat_map(|name| {
        let from_env = env
            .iter()
            .find(|(k, _)| k.to_str() == Some(name))
            .and_then(|(_, v)| v.to_str());
        let from_settings = settings
            .env
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str());
        [from_env, from_settings]
    });
    let numbers: Vec<&str> = named.flatten().collect();
    shield(&numbers);
}

/// [`shield_descriptors`] for the descriptors `numbers` name.
fn shield(numbers: &[&str]) {
    for number in numbers {
        let Ok(fd) = number.trim().parse::<std::os::fd::RawFd>() else {
            continue;
        };
        if fd <= 2 || !carries_a_token(fd) {
            continue;
        }
        let marked = close_on_exec(fd, true);
        let mut list = shielded();
        if marked && !list.contains(&fd) {
            list.push(fd);
        }
    }
}

/// Whether the descriptor numbered `fd` is open and of a kind a launcher
/// hands a token over on: a pipe, a socket or a regular file. Not a
/// terminal, a folder, or what a runtime keeps for itself (an epoll, an
/// eventfd, a timer).
#[allow(unsafe_code)]
fn carries_a_token(fd: std::os::fd::RawFd) -> bool {
    use rustix::fs::FileType;
    // SAFETY: the descriptor is only asked what it is (`fstat`), never
    // read, closed or kept: the borrow ends with this call. A number that
    // is no open descriptor makes `fstat` fail (EBADF): not a token's.
    let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
    rustix::fs::fstat(fd).is_ok_and(|stat| {
        matches!(
            FileType::from_raw_mode(stat.st_mode as rustix::fs::RawMode),
            FileType::Fifo | FileType::Socket | FileType::RegularFile
        )
    })
}

/// Mark the descriptor numbered `fd` close-on-exec (`on`) or inherited
/// (not `on`); whether it was done (`false`: no such descriptor is open).
/// One `fcntl(F_SETFD)`: no allocation, no lock, async-signal-safe.
#[allow(unsafe_code)]
fn close_on_exec(fd: std::os::fd::RawFd, on: bool) -> bool {
    let flags = if on {
        rustix::io::FdFlags::CLOEXEC
    } else {
        rustix::io::FdFlags::empty()
    };
    // SAFETY: the descriptor is only flagged through `fcntl`, never read,
    // closed or kept: the borrow ends with this call. A number that is no
    // open descriptor makes `fcntl` fail (EBADF), which is reported, and
    // nothing else is touched. Close-on-exec is the only descriptor flag
    // there is, so setting the whole flag word changes nothing else.
    let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
    rustix::io::fcntl_setfd(fd, flags).is_ok()
}

/// Have the program `cmd` starts inherit `descriptors` although they are
/// close-on-exec in this process ([`shield_descriptors`]).
#[allow(unsafe_code)]
fn inherit_in(cmd: &mut tokio::process::Command, descriptors: Vec<std::os::fd::RawFd>) {
    if descriptors.is_empty() {
        return;
    }
    // SAFETY: the closure runs in the forked child before exec and only
    // calls `fcntl(F_SETFD)` ([`close_on_exec`]), which is
    // async-signal-safe; it allocates nothing and takes no lock (the list
    // was made before the fork and is only read). Each number was an open
    // descriptor of this process when it was shielded and Oscar never
    // closes it; should one be gone, `fcntl` fails and that is ignored.
    unsafe {
        cmd.pre_exec(move || {
            for fd in &descriptors {
                close_on_exec(*fd, false);
            }
            Ok(())
        });
    }
}

/// How Claude Code signed in for each conversation it was started for in
/// this process, until [`take_sign_in_used`] asks.
fn sign_ins_used() -> std::sync::MutexGuard<'static, HashMap<String, SignIn>> {
    static USED: std::sync::OnceLock<std::sync::Mutex<HashMap<String, SignIn>>> =
        std::sync::OnceLock::new();
    USED.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// At most this many conversations' sign-ins wait to be asked for.
const MAX_SIGN_INS_USED: usize = 4096;

fn note_sign_in_used(conversation: &str, sign_in: SignIn) {
    let mut used = sign_ins_used();
    if used.len() >= MAX_SIGN_INS_USED && !used.contains_key(conversation) {
        used.clear();
    }
    used.insert(conversation.to_string(), sign_in);
}

/// How Claude Code signed in for `conversation` (a request's conversation
/// tag: the session) when it was last started for it in this process: the
/// environment and settings of that start, not of whoever asks later.
/// Given once per start (`None` until Claude Code starts for it again), so
/// the caller can keep it with the session.
pub fn take_sign_in_used(conversation: &str) -> Option<SignIn> {
    sign_ins_used().remove(conversation)
}

/// How to start Claude Code, and the command it runs to reach Oscar.
#[derive(Debug, Clone)]
pub struct Launch {
    /// The `claude` program (a name on `PATH` or a path).
    pub program: PathBuf,
    /// The command Claude Code runs as Oscar's MCP server (Oscar's own
    /// binary and its hidden bridge subcommand); the socket path is added.
    pub bridge: Vec<String>,
}

impl Launch {
    /// `program` (`claude`, or a path) with Oscar's own binary as the bridge.
    pub fn of(program: &str) -> Self {
        let program = if program.trim().is_empty() {
            "claude"
        } else {
            program.trim()
        };
        Self {
            program: PathBuf::from(program),
            bridge: vec![own_binary(), "__claude-code-mcp".into()],
        }
    }
}

/// This very program, for the bridge: `/proc/<pid>/exe` runs the image
/// that is running even after `oscar update` replaced the file (whose path
/// then reads `… (deleted)`).
fn own_binary() -> String {
    let proc = format!("/proc/{}/exe", std::process::id());
    if Path::new(&proc).exists() {
        return proc;
    }
    std::env::current_exe()
        .map(|p| {
            let p = p.to_string_lossy().into_owned();
            p.strip_suffix(" (deleted)")
                .map(str::to_string)
                .unwrap_or(p)
        })
        .unwrap_or_else(|_| "oscar".into())
}

/// The Claude model an alias stands for today (`sonnet` →
/// `claude-sonnet-5-5`), for context windows and output limits; any other
/// name as it is.
pub fn canonical(model: &str) -> String {
    match model.trim().to_ascii_lowercase().as_str() {
        "opus" => "claude-opus-5-5".into(),
        "sonnet" => "claude-sonnet-5-5".into(),
        "haiku" => "claude-haiku-5-5".into(),
        "fable" => "claude-fable-5-2".into(),
        _ => model.trim().to_string(),
    }
}

/// Where `program` (`claude`, or a path) is, when it is there.
pub fn find_program(program: &str) -> Option<PathBuf> {
    find_program_in(program, std::env::var_os("PATH").as_deref())
}

/// [`find_program`] on a given `PATH`.
pub fn find_program_in(program: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let program = if program.trim().is_empty() {
        "claude"
    } else {
        program.trim()
    };
    if program.contains('/') {
        let p = PathBuf::from(program);
        return p.is_file().then_some(p);
    }
    path.and_then(|paths| {
        std::env::split_paths(paths)
            .map(|dir| dir.join(program))
            .find(|p| p.is_file())
    })
}

pub struct ClaudeCode {
    label: String,
    launch: Launch,
}

type Sessions = Mutex<HashMap<String, Arc<Mutex<Session>>>>;

/// Every conversation's process, for the whole Oscar process: a chat
/// gateway may build its provider anew for each message, and the
/// conversation's `claude` must outlive that.
fn sessions() -> &'static Sessions {
    static SESSIONS: std::sync::OnceLock<Sessions> = std::sync::OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// How long a process is kept without a request. One that waits for its
/// tools (`waiting`) is in the middle of a task, a helper's too: it gets the
/// full time, or the task would go on from a transcript.
fn kept_for(helper: bool, waiting: bool, short_of_memory: bool) -> Duration {
    match (waiting, helper, short_of_memory) {
        (true, ..) => IDLE,
        (_, true, _) => HELPER_IDLE,
        (_, _, true) => IDLE_SHORT_OF_MEMORY,
        _ => IDLE,
    }
}

/// End the processes nobody used for a while ([`kept_for`]) and the dead
/// ones.
fn end_idle(
    sessions: &mut HashMap<String, Arc<Mutex<Session>>>,
    now: Instant,
    short_of_memory: bool,
) {
    sessions.retain(|key, s| match s.try_lock() {
        Ok(mut s) => {
            let kept = kept_for(key.contains(HELPER), s.waiting(), short_of_memory);
            !s.is_dead() && now.saturating_duration_since(s.used) <= kept
        }
        Err(_) => true,
    });
}

/// Which process ends when there are too many: the least recently used
/// one, one with tools still running only when all have.
fn least_needed(sessions: &HashMap<String, Arc<Mutex<Session>>>) -> Option<String> {
    sessions
        .iter()
        .filter_map(|(k, s)| s.try_lock().ok().map(|s| (k, s.waiting(), s.used)))
        .min_by_key(|(_, waiting, used)| (*waiting, *used))
        .map(|(k, ..)| k.clone())
}

/// Whether less than a fifth of the machine's memory is available.
fn short_of_memory() -> bool {
    std::fs::read_to_string("/proc/meminfo").is_ok_and(|m| little_available(&m))
}

fn little_available(meminfo: &str) -> bool {
    let kb = |name: &str| -> Option<u64> {
        let rest = meminfo.lines().find_map(|l| l.strip_prefix(name))?;
        rest.split_whitespace().next()?.parse().ok()
    };
    match (kb("MemAvailable:"), kb("MemTotal:")) {
        (Some(available), Some(total)) => available < total / 5,
        _ => false,
    }
}

/// Checks for idle processes every minute while any process runs.
fn start_reaper() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        tokio::spawn(async {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                end_idle(
                    &mut *sessions().lock().await,
                    Instant::now(),
                    short_of_memory(),
                );
            }
        });
    });
}

/// End every conversation's process and remove its private folders. For
/// the end of the program: statics are never dropped.
///
/// A turn in flight holds its conversation (and the list may be in use),
/// so that conversation is not dropped here, and the program may end
/// without ever dropping it: every private folder still there (in
/// Oscar's home and among the temporary files) is removed by its path,
/// whoever holds it.
pub fn shutdown() {
    if let Ok(mut all) = sessions().try_lock() {
        all.clear();
    }
    let left = std::mem::take(&mut *live_dirs());
    for dir in left {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// The private folders that exist now ([`PrivateDir`]), for [`shutdown`].
fn live_dirs() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    static DIRS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
    DIRS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Calls [`shutdown`] when dropped (hold one for the life of `main`).
pub struct ExitGuard;

impl Drop for ExitGuard {
    fn drop(&mut self) {
        shutdown();
    }
}

impl ClaudeCode {
    pub fn new(launch: Launch) -> Self {
        Self {
            label: ID.to_string(),
            launch,
        }
    }

    /// Where a conversation's process is kept: per program and conversation.
    fn slot(&self, conversation: &str) -> String {
        format!("{}\u{0}{conversation}", self.launch.program.display())
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// The session for `key`, after ending idle ones.
    async fn session_for(&self, key: &str) -> Option<Arc<Mutex<Session>>> {
        let mut sessions = sessions().lock().await;
        end_idle(&mut sessions, Instant::now(), short_of_memory());
        sessions.get(key).cloned()
    }

    async fn keep(&self, key: &str, session: Arc<Mutex<Session>>) {
        start_reaper();
        let mut sessions = sessions().lock().await;
        while sessions.len() >= MAX_SESSIONS {
            match least_needed(&sessions) {
                Some(k) => {
                    sessions.remove(&k);
                }
                None => break,
            }
        }
        sessions.insert(key.to_string(), session);
    }

    async fn drop_session(&self, key: &str) {
        sessions().lock().await.remove(key);
    }
}

#[async_trait]
impl Provider for ClaudeCode {
    fn name(&self) -> &str {
        &self.label
    }

    async fn complete(
        &self,
        request: CompletionRequest,
        sink: DeltaSink,
    ) -> Result<Completion, ProviderError> {
        let Some(key) = conversation_key(&request).map(|c| self.slot(&c)) else {
            return self.one_shot(&request, &sink).await;
        };
        let wanted = Shape::of(&request);
        if let Some(session) = self.session_for(&key).await {
            let mut s = session.lock().await;
            if s.shape == wanted
                && let Some(new) = s.continues(&request.messages)
            {
                s.used = Instant::now();
                s.set_tools(tool_list(&request));
                let result = s.step(&self.label, &request, new, &sink).await;
                if result.is_err() {
                    s.dead = true;
                }
                return result;
            }
            drop(s);
            self.drop_session(&key).await;
        }
        // A fresh process: the conversation so far as a transcript.
        let mut s = Session::start(
            &self.launch,
            &self.label,
            &request,
            wanted,
            Some(tool_list(&request)),
        )
        .await?;
        let first = transcript_turn(&request.messages);
        s.known = known(&request.messages);
        let result = s.run_turn(&self.label, first, &sink).await;
        let dead = result.is_err();
        let session = Arc::new(Mutex::new(s));
        if !dead {
            self.keep(&key, session).await;
        }
        result
    }
}

impl ClaudeCode {
    /// A request outside a conversation: its own process, no tools.
    async fn one_shot(
        &self,
        request: &CompletionRequest,
        sink: &DeltaSink,
    ) -> Result<Completion, ProviderError> {
        let mut s =
            Session::start(&self.launch, &self.label, request, Shape::of(request), None).await?;
        let first = transcript_turn(&request.messages);
        let result = s.run_turn(&self.label, first, sink).await;
        if matches!(&result, Ok(c) if c.stop == StopReason::ToolUse) {
            return Err(ProviderError::Api {
                provider: self.label.clone(),
                message: "asked for a tool where none is offered".into(),
            });
        }
        result
    }
}

/// Which conversation a request belongs to: its own tag, or (a helper
/// agent, which has tools but no tag) its instructions and first message,
/// which stay the same for its whole run. `None`: a one-off without tools
/// (a title, a summary).
fn conversation_key(request: &CompletionRequest) -> Option<String> {
    if request.no_tools {
        return None;
    }
    if let Some(c) = &request.conversation {
        return Some(c.clone());
    }
    if request.tools.is_empty() {
        return None;
    }
    let first = request.messages.iter().find(|m| m.role == Role::User)?;
    let seed = format!("{}\u{0}{}", system_prompt(&request.messages), first.content);
    Some(format!(
        "{HELPER}{:016x}",
        crate::affinity::fnv1a(seed.as_bytes())
    ))
}

/// Conversations keyed by their content (helpers) start with this.
const HELPER: &str = "helper-";
/// A helper's process ends after this long without a request, once its
/// tools are done.
const HELPER_IDLE: Duration = Duration::from_secs(120);

/// What a process was started with; another value needs another process.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Shape {
    model: String,
    effort: Option<&'static str>,
}

impl Shape {
    fn of(request: &CompletionRequest) -> Self {
        Self {
            model: request.model.clone(),
            effort: request.reasoning.map(effort_level),
        }
    }
}

/// Claude Code's effort levels: low, medium, high, xhigh, max.
pub fn effort_level(e: ReasoningEffort) -> &'static str {
    match e {
        ReasoningEffort::None | ReasoningEffort::Minimal | ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High => "high",
        ReasoningEffort::Xhigh => "xhigh",
        ReasoningEffort::Max => "max",
    }
}

/// The tools offered to Claude Code, as MCP tool entries.
fn tool_list(request: &CompletionRequest) -> Vec<Value> {
    if request.no_tools {
        return Vec::new();
    }
    request
        .tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": t.parameters,
            })
        })
        .collect()
}

/// A message a process has seen: its [`key`], and the mark of an answer.
#[derive(Debug, PartialEq, Eq)]
struct Known {
    key: String,
    mark: Option<ProviderItems>,
}

impl Known {
    fn of(m: &Message) -> Self {
        let mark = m.provider_items.as_ref().filter(|p| p.api == API);
        Self {
            key: key(m),
            mark: mark.cloned(),
        }
    }
}

/// A message's place in the conversation, ignoring wording Oscar may trim
/// later: its role, and the call ids it carries.
fn key(m: &Message) -> String {
    match m.role {
        Role::System => "s".into(),
        Role::User => "u".into(),
        Role::Assistant => {
            let ids: Vec<&str> = m.tool_calls.iter().map(|c| c.id.as_str()).collect();
            format!("a:{}", ids.join(","))
        }
        Role::Tool => format!("t:{}", m.tool_call_id.as_deref().unwrap_or("")),
    }
}

fn known(messages: &[Message]) -> Vec<Known> {
    messages
        .iter()
        .filter(|m| m.role != Role::System)
        .map(Known::of)
        .collect()
}

fn system_prompt(messages: &[Message]) -> String {
    messages
        .iter()
        .filter(|m| m.role == Role::System)
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The conversation so far as one user message for a fresh process.
fn transcript_turn(messages: &[Message]) -> Value {
    let talk: Vec<&Message> = messages.iter().filter(|m| m.role != Role::System).collect();
    // A single user message needs no transcript.
    if let [only] = talk.as_slice()
        && only.role == Role::User
    {
        return user_turn(&only.content, &only.images);
    }
    let (last_user, earlier) = match talk.split_last() {
        Some((last, rest)) if last.role == Role::User => (Some(*last), rest),
        _ => (None, talk.as_slice()),
    };
    let mut text = String::from(
        "[The conversation so far, for context. You said the Assistant lines; the Tool \
         lines are results of tools you called.]\n\n",
    );
    for m in earlier {
        match m.role {
            Role::User => text.push_str(&format!("User: {}\n\n", m.content.trim())),
            Role::Assistant => {
                if !m.content.trim().is_empty() {
                    text.push_str(&format!("Assistant: {}\n\n", m.content.trim()));
                }
                for c in &m.tool_calls {
                    text.push_str(&format!("Assistant called {}({})\n\n", c.name, c.arguments));
                }
            }
            Role::Tool => {
                text.push_str(&format!(
                    "Tool result: {}\n\n",
                    cut(m.content.trim(), TRANSCRIPT_RESULT_CHARS)
                ));
            }
            Role::System => {}
        }
    }
    match last_user {
        Some(u) => {
            text.push_str("[The new message:]\n\n");
            text.push_str(&u.content);
            user_turn(&text, &u.images)
        }
        None => {
            text.push_str("[Carry on with the task from here.]");
            user_turn(&text, &[])
        }
    }
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let kept: String = text.chars().take(max).collect();
    format!("{kept}… [cut]")
}

/// A stream-json user message.
fn user_turn(text: &str, images: &[ImagePart]) -> Value {
    let content = if images.is_empty() {
        Value::String(text.to_string())
    } else {
        let mut blocks = vec![json!({"type": "text", "text": text})];
        for i in images {
            blocks.push(json!({
                "type": "image",
                "source": {"type": "base64", "media_type": i.mime, "data": i.data},
            }));
        }
        Value::Array(blocks)
    };
    json!({"type": "user", "message": {"role": "user", "content": content}})
}

/// A conversation's private folders, removed when dropped.
struct PrivateDir {
    /// In Oscar's home (`run/claude-code/<pid>-<random>`, mode 0700): the
    /// system prompt, the MCP settings and the sign-in settings. The
    /// approval gate takes every file in `run/claude-code` for Oscar's
    /// own (`oscar-approval`'s secret stores): no tool call reads,
    /// writes or deletes one.
    files: PathBuf,
    /// Among the temporary files (`oscar-claude-code-<pid>-<random>`,
    /// mode 0700): where Claude Code runs, and the socket it reaches
    /// Oscar's tools over. Nothing with contents (its lock file is
    /// empty).
    run: PathBuf,
    /// The lock of each folder (on the lock file in it), held for as
    /// long as the folders are in use: another Oscar that sweeps the
    /// same home or the same temporary files leaves them alone
    /// ([`abandoned`]).
    _locks: [std::fs::File; 2],
}

/// The folders among the temporary files are named
/// `oscar-claude-code-<pid>-<random>`, the ones in Oscar's home
/// `run/claude-code/<pid>-<random>`. The approval gate knows the sign-in
/// file by these names (`oscar-approval`'s secret stores): change them
/// there too.
const DIR_PREFIX: &str = "oscar-claude-code-";
const HOME_DIRS: [&str; 2] = ["run", "claude-code"];

/// The file in a private folder that its Oscar holds a lock on.
const LOCK_FILE: &str = "lock";

/// What a private folder is named with while it is being made
/// (`new-<pid>-<random>`, after `oscar-claude-code-` among the temporary
/// files): it gets its own name once its lock file is in it, held
/// ([`make_held`]), so no sweep ever finds a conversation's folder
/// without its lock.
const MAKING: &str = "new-";

/// Where the private folders are kept in Oscar's home, once the program
/// has said where that is ([`keep_private_files_in`]).
fn private_root_set() -> std::sync::MutexGuard<'static, Option<PathBuf>> {
    static ROOT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
    ROOT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keep the conversations' private files in `oscar_home` (in its
/// `run/claude-code`). For the start of the program, which knows the home
/// it runs with (`--home`, a profile).
///
/// What an Oscar that is gone left there, and among the temporary files,
/// is swept now (see [`sweep_left_behind`]): a sign-in file of a killed
/// Oscar does not lie there until the next Claude Code conversation
/// starts, which may be never.
pub fn keep_private_files_in(oscar_home: &Path) {
    let root = private_root_in(oscar_home);
    *private_root_set() = Some(root.clone());
    sweep_left_behind(&root, &std::env::temp_dir());
}

/// Sweep what Oscars that are gone left in `root` (Oscar's
/// `run/claude-code`) and in `tmp`: every private folder whose lock
/// nobody holds ([`abandoned`]), however lately it was in use. Nothing is
/// made, and `root` is swept only where it and the `run` above it are
/// folders of their own: what a symbolic link there leads to is not
/// Oscar's to delete from.
fn sweep_left_behind(root: &Path, tmp: &Path) {
    let real = |folder: &Path| std::fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir());
    if real(root) && run_above(root).is_none_or(real) {
        sweep_stale_files(root);
    }
    sweep_stale(tmp);
}

/// The `run` folder above Oscar's `run/claude-code` (`root`), when that
/// is where `root` is.
fn run_above(root: &Path) -> Option<&Path> {
    root.parent()
        .filter(|run| run.file_name().is_some_and(|name| name == HOME_DIRS[0]))
}

/// `error`, with what was being done and to what before it: the
/// system's own words ("Permission denied (os error 13)") name neither.
/// Its kind is kept.
fn said(what: &str, path: &Path) -> impl Fn(std::io::Error) -> std::io::Error {
    move |error| std::io::Error::new(error.kind(), format!("{what} {}: {error}", path.display()))
}

/// The refusal to keep private files in `folder`: where, and why.
fn refused(folder: &Path, kind: std::io::ErrorKind, why: &str) -> std::io::Error {
    std::io::Error::new(
        kind,
        format!(
            "{} {why}: Claude Code's private files are kept in a folder of your own that \
             nobody else can open, so they are not put there",
            folder.display()
        ),
    )
}

/// Why what stands in the place of Oscar's `run` or `run/claude-code` is
/// no folder of the user's own, from what the system says of it without
/// following a link: its `mode` with the kind of file in it (`st_mode`)
/// and its `owner` (`st_uid`). A symbolic link, anything else that is no
/// folder, and a folder of another user than `us` are none. `None` for a
/// folder of `us`: whether others may enter it is for
/// [`open_to_others`].
fn unfit(mode: u32, owner: u32, us: u32) -> Option<(std::io::ErrorKind, String)> {
    use std::io::ErrorKind;
    // The kind of file in `st_mode` (`S_IFMT`, `S_IFLNK`, `S_IFDIR`).
    const KIND: u32 = 0o170000;
    const LINK: u32 = 0o120000;
    const FOLDER: u32 = 0o040000;
    match mode & KIND {
        LINK => Some((ErrorKind::NotADirectory, "is a symbolic link".into())),
        FOLDER if owner != us => Some((
            ErrorKind::PermissionDenied,
            format!("is owned by another user (uid {owner}; Oscar runs as uid {us})"),
        )),
        FOLDER => None,
        _ => Some((ErrorKind::NotADirectory, "is not a folder".into())),
    }
}

/// Whether a folder with this `mode` lets anyone but its owner in.
fn open_to_others(mode: u32) -> bool {
    mode & 0o077 != 0
}

/// See that what stands at `folder` (`meta`, read without following a
/// link) is a folder of the user's own ([`unfit`]). Nothing is changed.
fn fit(folder: &Path, meta: &std::fs::Metadata, us: u32) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    match unfit(meta.mode(), meta.uid(), us) {
        Some((kind, why)) => Err(refused(folder, kind, &why)),
        None => Ok(()),
    }
}

/// Make `folder` (Oscar's `run/claude-code`, or the `run` above it)
/// where it is not there, and see that it is a place to keep private
/// files in: a folder of its own (no symbolic link), that belongs to the
/// user Oscar runs as (`us`), and that nobody else may enter.
///
/// It is made by itself (mode 0700): never the folders above it, and
/// never through a symbolic link (one in its place is found there, and
/// refused). One that is the user's own and merely open to others is
/// closed (mode 0700), as the folder of the SSH connection sockets
/// beside it is; any other is refused, saying where and why, and nothing
/// is kept there.
fn private_folder(folder: &Path, us: u32) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    let made = match std::fs::DirBuilder::new().mode(0o700).create(folder) {
        Ok(()) => true,
        // Something is there: looked at below, whatever it is.
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(said("could not make the folder", folder)(error)),
    };
    let checked = || -> std::io::Result<()> {
        let look = || std::fs::symlink_metadata(folder).map_err(said("could not look at", folder));
        let meta = look()?;
        fit(folder, &meta, us)?;
        if open_to_others(meta.mode()) {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
                .map_err(said("could not set mode 0700 on", folder))?;
            let meta = look()?;
            fit(folder, &meta, us)?;
            if open_to_others(meta.mode()) {
                let why = format!(
                    "has mode {:04o}, which lets other users in, and could not be closed to them",
                    meta.mode() & 0o7777
                );
                return Err(refused(folder, std::io::ErrorKind::PermissionDenied, &why));
            }
        }
        Ok(())
    };
    checked().inspect_err(|_| {
        // Refused though it was made here (a filesystem that gives what
        // is made to another user): not left behind.
        if made {
            let _ = std::fs::remove_dir(folder);
        }
    })
}

/// Make the private folder `<prefix><name>` in `dir` (mode 0700) with
/// its lock file in it (mode 0600), the lock held, and hand back the
/// folder and the lock.
///
/// It is made as `<prefix>new-<name>` and given its own name once its
/// lock is held, so a folder with a conversation's name has had its lock
/// held from the moment it was there: a sweep by another Oscar goes by
/// that lock alone ([`abandoned`]), and never takes a folder in the
/// making for one left behind. It is listed as this process's own
/// ([`live_dirs`]) before it has that name: the sweeps of this process
/// leave it alone whatever the filesystem makes of a lock. A name that
/// is taken is not used.
fn make_held(dir: &Path, prefix: &str, name: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let making = dir.join(format!("{prefix}{MAKING}{name}"));
    let folder = dir.join(format!("{prefix}{name}"));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&making)
        .map_err(said("could not make the folder", &making))?;
    let held = || -> std::io::Result<std::fs::File> {
        let lock_file = making.join(LOCK_FILE);
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&lock_file)
            .map_err(said("could not make the lock file", &lock_file))?;
        // Where the filesystem has no locks, a sweep goes by the
        // process in the folder's name instead.
        let _ = lock.try_lock();
        match std::fs::symlink_metadata(&folder) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!(
                        "{} is there already: a private folder is made only where nothing was",
                        folder.display()
                    ),
                ));
            }
            Err(error) => return Err(said("could not look at", &folder)(error)),
        }
        Ok(lock)
    };
    let lock = match held() {
        Ok(lock) => lock,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&making);
            return Err(error);
        }
    };
    live_dirs().push(folder.clone());
    if let Err(error) = std::fs::rename(&making, &folder) {
        live_dirs().retain(|dir| dir != &folder);
        let _ = std::fs::remove_dir_all(&making);
        return Err(said("could not name the folder", &folder)(error));
    }
    Ok((folder, lock))
}

/// `run/claude-code` in `oscar_home`.
fn private_root_in(oscar_home: &Path) -> PathBuf {
    HOME_DIRS
        .iter()
        .fold(oscar_home.to_path_buf(), |dir, name| dir.join(name))
}

/// Where the private folders are kept: in the home the program named, or
/// (a program that named none) in `OSCAR_HOME`, or in `~/.oscar`.
fn private_root() -> std::io::Result<PathBuf> {
    if let Some(root) = private_root_set().clone() {
        return Ok(root);
    }
    let folder = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|folder| folder.is_absolute())
    };
    folder("OSCAR_HOME")
        .or_else(|| folder("HOME").map(|home| home.join(".oscar")))
        .map(|home| private_root_in(&home))
        .ok_or_else(|| {
            std::io::Error::other(
                "no home folder to keep Claude Code's private files in (set OSCAR_HOME)",
            )
        })
}

impl PrivateDir {
    /// `<pid>-<random>`: no other conversation's process has it.
    fn name(&self) -> String {
        let name = self.files.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    fn new() -> std::io::Result<Self> {
        Self::new_in(&private_root()?, &std::env::temp_dir())
    }

    /// The two folders of a new conversation: one in `root` (Oscar's
    /// `run/claude-code`), one in `tmp`. Each is made with a name nobody
    /// can guess and only where nothing was, mode 0700, with its lock
    /// held ([`make_held`]).
    ///
    /// `root` and the `run` above it may have been there before: they are
    /// used only as folders of the user's own that nobody else can open
    /// (see [`private_folder`]). What is there is looked at before
    /// anything is made or changed in Oscar's home, `run` first, and
    /// each of the two is made by itself where it is missing: a symbolic
    /// link in their place, a folder of another user's, or one that
    /// cannot be closed to others is refused, nothing is made in it or
    /// through it, and no file is written.
    fn new_in(root: &Path, tmp: &Path) -> std::io::Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
        let random: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let name = format!("{}-{random}", std::process::id());
        // Where Claude Code runs, first: nothing is kept in it, and its
        // owner is the user Oscar runs as, whom the folders in Oscar's
        // home are held to.
        let (run, run_lock) = make_held(tmp, DIR_PREFIX, &name)?;
        let rest = || -> std::io::Result<(PathBuf, std::fs::File)> {
            let us = std::fs::symlink_metadata(&run)
                .map_err(said("could not look at", &run))?
                .uid();
            let kept = || [run_above(root), Some(root)].into_iter().flatten();
            // What is there already, before anything is made or changed:
            // a refusal leaves Oscar's home as it was.
            for folder in kept() {
                match std::fs::symlink_metadata(folder) {
                    Ok(meta) => fit(folder, &meta, us)?,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(said("could not look at", folder)(error)),
                }
            }
            // Oscar's home itself, for a program that has not made it.
            if let Some(home) = kept().next().and_then(Path::parent) {
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(home)
                    .map_err(said("could not make the folder", home))?;
            }
            // One at a time, each seen to be the user's own and closed
            // to everyone else before the next is made in it.
            for folder in kept() {
                private_folder(folder, us)?;
            }
            make_held(root, "", &name)
        };
        let (files, lock) = match rest() {
            Ok(made) => made,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&run);
                live_dirs().retain(|dir| dir != &run);
                return Err(e);
            }
        };
        // What Oscars that are gone left behind, now that the folders
        // are known to be this user's.
        sweep_stale_files(root);
        sweep_stale(tmp);
        Ok(Self {
            files,
            run,
            _locks: [lock, run_lock],
        })
    }

    /// The system prompt and the sign-in settings, once Claude Code has
    /// read them: it keeps both for the conversation (the `--settings`
    /// file is read when it starts and never again: a key helper named in
    /// it still runs after the file is gone, as checked against Claude
    /// Code 2.1.323). So nothing of the conversation and no secret of the
    /// sign-in stays on disk while it runs. The MCP settings stay (no
    /// secrets; Claude Code may reconnect).
    fn forget_files(&self) {
        let _ = std::fs::remove_file(self.files.join("system.md"));
        let _ = std::fs::remove_file(self.files.join(SIGN_IN_FILE));
    }
}

/// The sign-in settings handed to Claude Code, in its private folder.
const SIGN_IN_FILE: &str = "sign-in.json";

/// The process a private folder is named after (`<pid>-<random>`, the
/// random part sixteen hexadecimal digits); `None` for any other name.
fn folder_pid(name: &str) -> Option<u32> {
    let (pid, random) = name.split_once('-')?;
    (random.len() == 16 && random.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| pid.parse().ok())
        .flatten()
}

/// Whether the Oscar process `pid` is gone, as far as this one can see.
fn gone(pid: u32) -> bool {
    gone_in(Path::new("/proc"), pid)
}

/// [`gone`], with the processes listed in `proc`. Where that lists none,
/// not even this one (a system without `/proc`, or one where it is not
/// mounted), nothing says a process is gone: none is taken to be, and
/// its folders are left alone.
fn gone_in(proc: &Path, pid: u32) -> bool {
    pid != std::process::id() && proc.join("self").exists() && !proc.join(pid.to_string()).exists()
}

/// What a private folder with no lock file in it is taken for.
#[derive(Clone, Copy)]
enum Unlocked {
    /// Left behind. In Oscar's home every folder gets its name with its
    /// lock file in it ([`make_held`]): one without was half removed.
    LeftBehind,
    /// What the process in its name says ([`gone`]). Among the
    /// temporary files a folder of 0.1.33 or before has no lock file,
    /// and its Oscar may still be running.
    ByItsProcess,
}

/// Folders among the temporary files that an Oscar that is gone left
/// behind (it was killed, or ended with conversations open): where
/// Claude Code ran, and up to 0.1.33 the private files too. Each one
/// whose lock no running Oscar holds ([`abandoned`]): the process in a
/// folder's name does not say (its number may be another process's by
/// now, or that of a process this one cannot see), and is gone by only
/// for a folder of 0.1.33 or before, which has no lock.
fn sweep_stale(tmp: &Path) {
    sweep(tmp, DIR_PREFIX, Unlocked::ByItsProcess);
}

/// The same for the private folders in Oscar's home (`root`): each one
/// that no running Oscar holds ([`abandoned`]). Anything else in `root`
/// is left alone.
fn sweep_stale_files(root: &Path) {
    sweep(root, "", Unlocked::LeftBehind);
}

/// Remove the private folders in `dir` (named `<prefix><pid>-<random>`)
/// that no running Oscar holds. Anything else in `dir` is left alone: a
/// symbolic link or a file with such a name (what a link leads to is not
/// Oscar's to delete from), and this process's own folders, whatever
/// the filesystem makes of a lock (over NFS a process never finds its
/// own lock held). A folder still in the making (`<prefix>new-…`) goes
/// once it has been left like that for a while ([`SETTLING`]).
fn sweep(dir: &Path, prefix: &str, unlocked: Unlocked) {
    let mine = live_dirs().clone();
    sweep_but(dir, prefix, unlocked, &mine);
}

/// [`sweep`], by a process whose own folders are `mine`.
fn sweep_but(dir: &Path, prefix: &str, unlocked: Unlocked, mine: &[PathBuf]) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str().and_then(|n| n.strip_prefix(prefix)) else {
            continue;
        };
        let folder = entry.path();
        if mine.contains(&folder) || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let left = if let Some(pid) = name.strip_prefix(MAKING).and_then(folder_pid) {
            settled(&folder) && abandoned(&folder, pid, Unlocked::LeftBehind)
        } else {
            let pid = match unlocked {
                Unlocked::LeftBehind => folder_pid(name),
                // A release before 0.1.33 may have named its folders
                // otherwise after the process.
                Unlocked::ByItsProcess => name.split('-').next().and_then(|p| p.parse().ok()),
            };
            pid.is_some_and(|pid| abandoned(&folder, pid, unlocked))
        };
        if left {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

/// A folder still under the name it is made with (`new-…`) is left
/// alone until it has not changed for this long: its Oscar gives it its
/// lock and its own name within moments, and nothing is kept in it
/// before. A folder with a conversation's name is never waited for: its
/// lock says all there is to say.
const SETTLING: Duration = Duration::from_secs(10);

/// Whether `folder` has not changed for [`SETTLING`].
fn settled(folder: &Path) -> bool {
    std::fs::symlink_metadata(folder)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|changed| changed.elapsed().ok())
        .is_some_and(|age| age > SETTLING)
}

/// Whether the Oscar that made a private folder is gone.
///
/// Oscar's home outlives the process, and may be shared by Oscars that
/// cannot see each other's processes (two containers on one volume, each
/// with a process 1 of its own), and the number of a process that is
/// gone is given to another, so the process in the folder's name does
/// not say. The lock on the folder's lock file does, and it alone: its
/// Oscar holds it for as long as the folder is in use, from before the
/// folder has its name ([`make_held`]). A lock nobody holds is a folder
/// left behind, however lately it changed: a killed Oscar's sign-in
/// file does not wait there. Where the filesystem has no locks, the
/// name is all there is; `unlocked` says what a folder with no lock
/// file is.
fn abandoned(folder: &Path, pid: u32, unlocked: Unlocked) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        // The lock file itself, never what a link in its place names.
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(folder.join(LOCK_FILE));
    match lock {
        Ok(lock) => match lock.try_lock() {
            Ok(()) => true,
            Err(std::fs::TryLockError::WouldBlock) => false,
            Err(std::fs::TryLockError::Error(_)) => gone(pid),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => match unlocked {
            Unlocked::LeftBehind => true,
            Unlocked::ByItsProcess => gone(pid),
        },
        // A lock file that cannot be opened (no permission, a failing
        // disk, something else in its place) says nothing: the folder
        // may be in use, and is left alone.
        Err(_) => false,
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.files);
        let _ = std::fs::remove_dir_all(&self.run);
        live_dirs().retain(|dir| dir != &self.files && dir != &self.run);
    }
}

enum Event {
    /// A line Claude Code printed (stream-json).
    Line(Value),
    /// Claude Code called one of Oscar's tools.
    Call(HeldCall),
    /// Claude Code's output ended.
    Closed,
}

struct HeldCall {
    /// Claude's tool-use id, when Claude Code sends it.
    id: Option<String>,
    name: String,
    reply: oneshot::Sender<Value>,
}

enum State {
    /// No turn running.
    Idle,
    /// A turn is running and its output not read to the end (a step was
    /// cancelled midway).
    Running,
    /// The step ended in these tool calls; their results come next.
    Waiting(Vec<ToolCall>),
}

struct Session {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    events: mpsc::UnboundedReceiver<Event>,
    /// Events read early (while waiting for an echo), handed out first.
    backlog: std::collections::VecDeque<Event>,
    tools: Arc<std::sync::Mutex<Vec<Value>>>,
    notices: Option<mpsc::UnboundedSender<Value>>,
    stderr: Arc<std::sync::Mutex<String>>,
    shape: Shape,
    /// The messages this process has seen (no system messages).
    known: Vec<Known>,
    /// How many answers it gave.
    answers: u64,
    state: State,
    /// Calls Claude Code made that Oscar has not answered yet: it runs a
    /// tool as soon as the call has streamed in, before the step ends.
    held: Vec<HeldCall>,
    used: Instant,
    dead: bool,
    dir: PrivateDir,
    /// The sign-in's secret values, masked in what is quoted of Claude
    /// Code's errors ([`stopped`]).
    secrets: Vec<String>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

impl Session {
    /// Whether Claude waits for tools Oscar runs.
    fn waiting(&self) -> bool {
        matches!(self.state, State::Waiting(_))
    }

    /// Whether it cannot take another message: a request failed, or the
    /// process ended by itself while nobody used it.
    fn is_dead(&mut self) -> bool {
        self.dead || !matches!(self.child.try_wait(), Ok(None))
    }

    async fn start(
        launch: &Launch,
        label: &str,
        request: &CompletionRequest,
        shape: Shape,
        tools: Option<Vec<Value>>,
    ) -> Result<Self, ProviderError> {
        let io = |e: std::io::Error| ProviderError::Transport {
            provider: label.to_string(),
            message: e.to_string(),
        };
        let dir = PrivateDir::new().map_err(io)?;
        let system = dir.files.join("system.md");
        write_private(&system, &system_prompt(&request.messages)).map_err(io)?;

        let (tx, rx) = mpsc::unbounded_channel();
        let tool_table = Arc::new(std::sync::Mutex::new(tools.clone().unwrap_or_default()));
        let mut cmd = tokio::process::Command::new(&launch.program);
        cmd.arg("-p")
            .args(["--input-format", "stream-json"])
            .args(["--output-format", "stream-json"])
            .args(["--verbose", "--include-partial-messages"])
            // Each user message is echoed once read: a steer is known to be
            // in before the tool result it must join is released.
            .arg("--replay-user-messages")
            .args(["--tools", ""])
            .args(["--setting-sources", ""])
            .arg("--disable-slash-commands")
            .arg("--no-session-persistence")
            .args(["--permission-mode", "dontAsk"])
            .arg("--model")
            .arg(&shape.model)
            .arg("--system-prompt-file")
            .arg(&system);
        if let Some(e) = shape.effort {
            cmd.args(["--effort", e]);
        }
        let mut notices = None;
        if tools.is_some() {
            let socket = dir.run.join("mcp.sock");
            let listener = tokio::net::UnixListener::bind(&socket).map_err(io)?;
            let (out_tx, out_rx) = mpsc::unbounded_channel();
            notices = Some(out_tx.clone());
            tokio::spawn(serve_mcp(
                listener,
                tool_table.clone(),
                tx.clone(),
                out_tx,
                out_rx,
            ));
            let mut args: Vec<String> = launch.bridge.iter().skip(1).cloned().collect();
            args.push(socket.to_string_lossy().into_owned());
            let config = json!({"mcpServers": {SERVER: {
                "type": "stdio",
                "command": launch.bridge.first().cloned().unwrap_or_default(),
                "args": args,
            }}});
            let config_path = dir.files.join("mcp.json");
            write_private(&config_path, &config.to_string()).map_err(io)?;
            cmd.arg("--strict-mcp-config")
                .arg("--mcp-config")
                .arg(&config_path)
                .args(["--allowedTools", &format!("mcp__{SERVER}")]);
        } else {
            cmd.arg("--strict-mcp-config");
        }
        // Built, not inherited: see [`child_env`] for what passes and why.
        // The user's own Claude Code settings are not loaded (`--setting-
        // sources ""`), so their sign-in part is handed on by itself, in
        // a private file: its values never show in the process list.
        let env: Vec<EnvPair> = std::env::vars_os().collect();
        let settings = SignInSettings::load_for(&env);
        let secrets = settings.secrets(&env);
        // What signs this process in, for the session's record of what
        // paid for its turns.
        if let Some(conversation) = &request.conversation {
            note_sign_in_used(conversation, SignIn::of_with(env.clone(), &settings));
        }
        if let Some(sign_in) = settings.for_claude(&env) {
            let path = dir.files.join(SIGN_IN_FILE);
            write_private(&path, &sign_in.to_string()).map_err(io)?;
            cmd.arg("--settings").arg(&path);
            tracing::debug!(
                "claude-code: sign-in settings handed on: {}",
                settings.names(&env).join(", ")
            );
        }
        // A sign-in descriptor Oscar keeps from everything else it starts
        // ([`shield_descriptors`]) is Claude Code's: inherited by this
        // process alone. The list is made here; nothing is allocated
        // between fork and exec.
        let descriptors: Vec<std::os::fd::RawFd> = shielded().clone();
        inherit_in(&mut cmd, descriptors);
        cmd.env_clear();
        cmd.envs(child_env_with(env, &settings));
        // An approval can take a person a while: the held call must not
        // time out under them.
        cmd.env("MCP_TOOL_TIMEOUT", "86400000")
            .env("MCP_TIMEOUT", "60000")
            .env("TERM", "dumb")
            .current_dir(&dir.run)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ProviderError::Api {
                    provider: label.to_string(),
                    message: format!(
                        "Claude Code (`{}`) is not installed: install it from \
                         https://claude.com/claude-code and sign in once by running `claude`",
                        launch.program.display()
                    ),
                }
            } else {
                io(e)
            }
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io(std::io::Error::other("no stdin")))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io(std::io::Error::other("no stdout")))?;
        let stderr_pipe = child.stderr.take();
        let stderr = Arc::new(std::sync::Mutex::new(String::new()));
        tokio::spawn(read_stdout(stdout, tx));
        if let Some(pipe) = stderr_pipe {
            tokio::spawn(read_stderr(pipe, stderr.clone()));
        }
        Ok(Self {
            child,
            stdin,
            events: rx,
            backlog: std::collections::VecDeque::new(),
            tools: tool_table,
            notices,
            stderr,
            shape,
            known: Vec::new(),
            answers: 0,
            state: State::Idle,
            held: Vec::new(),
            used: Instant::now(),
            dead: false,
            dir,
            secrets,
        })
    }

    /// The messages after what this process has seen, when `messages`
    /// continues it in a way the process can take: new user messages when
    /// idle, the held calls' results (and steers) when waiting.
    fn continues<'a>(&self, messages: &'a [Message]) -> Option<Vec<&'a Message>> {
        let talk: Vec<&Message> = messages.iter().filter(|m| m.role != Role::System).collect();
        if talk.len() <= self.known.len() {
            return None;
        }
        if talk
            .iter()
            .zip(&self.known)
            .any(|(m, k)| Known::of(m) != *k)
        {
            return None;
        }
        let new: Vec<&Message> = talk[self.known.len()..].to_vec();
        if new
            .iter()
            .any(|m| m.role == Role::Assistant || m.role == Role::System)
        {
            return None;
        }
        Some(new)
    }

    /// Says which of Oscar's tools Claude Code did not take (a name it
    /// refuses, say), from the list its start reports.
    fn check_tools(&self, reported: &Value, servers: &Value) {
        let Some(reported) = reported.as_array() else {
            return;
        };
        let took: std::collections::HashSet<&str> = reported
            .iter()
            .filter_map(|t| t.as_str()?.strip_prefix(PREFIX))
            .collect();
        let offered = self.tools.lock().map(|t| t.clone()).unwrap_or_default();
        let missing: Vec<&str> = offered
            .iter()
            .filter_map(|t| t["name"].as_str())
            .filter(|n| !took.contains(n))
            .collect();
        if !missing.is_empty() {
            tracing::warn!(
                "Claude Code did not take {} of Oscar's tools ({}): {}",
                missing.len(),
                servers,
                missing.join(", ")
            );
        }
    }

    fn set_tools(&mut self, tools: Vec<Value>) {
        let changed = {
            let mut table = self.tools.lock().unwrap_or_else(|e| e.into_inner());
            if *table == tools {
                false
            } else {
                *table = tools;
                true
            }
        };
        if changed && let Some(n) = &self.notices {
            let _ = n.send(json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}));
        }
    }

    /// One step on a live process.
    async fn step(
        &mut self,
        label: &str,
        request: &CompletionRequest,
        new: Vec<&Message>,
        sink: &DeltaSink,
    ) -> Result<Completion, ProviderError> {
        let state = std::mem::replace(&mut self.state, State::Idle);
        tracing::debug!(
            "claude-code step: {} new message(s) ({}), state {}",
            new.len(),
            new.iter().map(|m| key(m)).collect::<Vec<_>>().join(" "),
            match &state {
                State::Idle => "idle",
                State::Running => "running",
                State::Waiting(_) => "waiting",
            }
        );
        let (results, after): (Vec<&Message>, Vec<&Message>) = {
            let n = new.iter().take_while(|m| m.role == Role::Tool).count();
            (new[..n].to_vec(), new[n..].to_vec())
        };
        match state {
            State::Waiting(calls)
                if !results.is_empty()
                    && results.iter().all(|r| {
                        calls
                            .iter()
                            .any(|c| Some(c.id.as_str()) == r.tool_call_id.as_deref())
                    }) =>
            {
                // The held calls get Oscar's results.
                let mut answers: HashMap<String, Value> = HashMap::new();
                for r in &results {
                    answers.insert(
                        r.tool_call_id.clone().unwrap_or_default(),
                        tool_reply(&r.content, &r.images, false),
                    );
                }
                for c in &calls {
                    answers
                        .entry(c.id.clone())
                        .or_insert_with(|| tool_reply("This call did not run.", &[], true));
                }
                if after
                    .iter()
                    .all(|m| oscar_core::control::joins_running_turn(&m.content))
                {
                    // A steer or a redirect joins the running turn as the
                    // user's own message (never inside a tool result, which
                    // Claude rightly distrusts): Claude Code reads it with
                    // the results.
                    for m in &after {
                        tracing::debug!("claude-code: a steer joins the running turn");
                        self.send(label, &user_turn(&m.content, &m.images)).await?;
                        self.wait_for_echo(&m.content).await;
                    }
                    self.known.extend(new.iter().map(|m| Known::of(m)));
                    self.state = State::Running;
                    let mut out = self.read_step(label, sink, Some((answers, calls))).await;
                    self.after_step(&mut out);
                    out
                } else {
                    // A new message after a turn that ended without its
                    // reply (stopped): that turn closes with its results,
                    // then the message starts the next one.
                    self.known.extend(results.iter().map(|m| Known::of(m)));
                    self.finish_old_turn(label, Some((answers, calls))).await?;
                    self.new_turn(label, request, Vec::new(), after, sink).await
                }
            }
            State::Waiting(calls) => {
                // Oscar went on without these calls: end the old turn first.
                let mut answers = HashMap::new();
                for c in &calls {
                    answers.insert(c.id.clone(), tool_reply("Stopped by the user.", &[], true));
                }
                self.finish_old_turn(label, Some((answers, calls))).await?;
                self.new_turn(label, request, results, after, sink).await
            }
            State::Running => {
                self.finish_old_turn(label, None).await?;
                self.new_turn(label, request, results, after, sink).await
            }
            State::Idle => self.new_turn(label, request, results, after, sink).await,
        }
    }

    async fn new_turn(
        &mut self,
        label: &str,
        _request: &CompletionRequest,
        results: Vec<&Message>,
        after: Vec<&Message>,
        sink: &DeltaSink,
    ) -> Result<Completion, ProviderError> {
        if !results.is_empty() || after.is_empty() {
            return Err(ProviderError::Api {
                provider: label.to_string(),
                message: "tool results without the calls they answer".into(),
            });
        }
        let text: Vec<&str> = after.iter().map(|m| m.content.as_str()).collect();
        let images: Vec<ImagePart> = after.iter().flat_map(|m| m.images.clone()).collect();
        self.known.extend(after.iter().map(|m| Known::of(m)));
        self.run_turn(label, user_turn(&text.join("\n\n"), &images), sink)
            .await
    }

    /// Send a user message and read the first step.
    async fn run_turn(
        &mut self,
        label: &str,
        turn: Value,
        sink: &DeltaSink,
    ) -> Result<Completion, ProviderError> {
        self.send(label, &turn).await?;
        self.state = State::Running;
        let mut out = self.read_step(label, sink, None).await;
        self.after_step(&mut out);
        out
    }

    fn after_step(&mut self, out: &mut Result<Completion, ProviderError>) {
        if let Ok(c) = out {
            // The key of an answer without calls says nothing of who gave
            // it: after an undo, another provider's may stand in its place.
            if c.message.tool_calls.is_empty() {
                self.answers += 1;
                c.message.provider_items = Some(ProviderItems {
                    api: API.into(),
                    issuer: self.dir.name(),
                    model: String::new(),
                    items: vec![self.answers.into()],
                });
            }
            self.known.push(Known::of(&c.message));
        }
    }

    async fn send(&mut self, label: &str, value: &Value) -> Result<(), ProviderError> {
        let mut line = value.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| self.gone(label, &e.to_string()))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| self.gone(label, &e.to_string()))
    }

    fn gone(&self, label: &str, why: &str) -> ProviderError {
        let stderr = self.stderr.lock().map(|s| s.clone()).unwrap_or_default();
        ProviderError::Transport {
            provider: label.to_string(),
            message: stopped(why, &stderr, &self.secrets),
        }
    }

    /// The next event: one read early first, then Claude Code's output.
    async fn next_event(&mut self) -> Option<Event> {
        match self.backlog.pop_front() {
            Some(e) => Some(e),
            None => self.events.recv().await,
        }
    }

    /// Wait (a few seconds at most) until Claude Code echoes the user
    /// message starting like `text`: then it has it, and a tool result
    /// released next cannot overtake it. Anything else read meanwhile is
    /// kept for the step.
    async fn wait_for_echo(&mut self, text: &str) {
        let start: String = text.chars().take(60).collect();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let Ok(Some(event)) = tokio::time::timeout(left, self.events.recv()).await else {
                return;
            };
            if let Event::Line(v) = &event
                && v["type"] == "user"
                && echoed_text(&v["message"]["content"]).starts_with(&start)
            {
                tracing::debug!("claude-code: the steer was echoed");
                return;
            }
            self.backlog.push_back(event);
        }
    }

    /// End a turn Oscar no longer follows: answer what is held, interrupt,
    /// and read to its end.
    async fn finish_old_turn(
        &mut self,
        label: &str,
        mut held: Option<(HashMap<String, Value>, Vec<ToolCall>)>,
    ) -> Result<(), ProviderError> {
        let request_id = format!("interrupt-{}", self.known.len());
        let interrupt = json!({
            "type": "control_request",
            "request_id": request_id,
            "request": {"subtype": "interrupt"},
        });
        for call in std::mem::take(&mut self.held) {
            let reply = held
                .as_mut()
                .and_then(|(answers, calls)| take_answer(answers, calls, &call))
                .unwrap_or_else(|| tool_reply("Stopped by the user.", &[], true));
            let _ = call.reply.send(reply);
        }
        self.send(label, &interrupt).await?;
        // Both the turn's end and the interrupt's answer, in either order
        // (a turn that ended before the interrupt arrived ends normally;
        // an idle Claude Code only answers): nothing stale is left for the
        // next turn to read as its own.
        let (mut ended, mut acked) = (false, false);
        while !(ended && acked) {
            let event = tokio::time::timeout(Duration::from_secs(120), self.next_event())
                .await
                .map_err(|_| self.gone(label, "no answer to an interrupt"))?;
            match event {
                Some(Event::Line(v)) if v["type"] == "result" => ended = true,
                Some(Event::Line(v))
                    if v["type"] == "control_response"
                        && v["response"]["request_id"] == request_id.as_str() =>
                {
                    acked = true
                }
                Some(Event::Line(_)) => {}
                Some(Event::Call(call)) => {
                    let reply = held
                        .as_mut()
                        .and_then(|(answers, calls)| take_answer(answers, calls, &call))
                        .unwrap_or_else(|| tool_reply("Stopped by the user.", &[], true));
                    let _ = call.reply.send(reply);
                }
                Some(Event::Closed) | None => return Err(self.gone(label, "output ended")),
            }
        }
        self.state = State::Idle;
        Ok(())
    }

    /// Read events until the step ends: tool calls (the turn waits for
    /// their results) or the end of the turn.
    async fn read_step(
        &mut self,
        label: &str,
        sink: &DeltaSink,
        mut held: Option<(HashMap<String, Value>, Vec<ToolCall>)>,
    ) -> Result<Completion, ProviderError> {
        let mut text = String::new();
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut usage = Usage::default();
        let mut stop: Option<String> = None;
        let mut notes = Notes::default();
        let mut thinking: Option<String> = None;
        let mut error: Option<(String, String)> = None;
        // Calls that came in before their results: answered now, when this
        // step brings them.
        for call in std::mem::take(&mut self.held) {
            match held
                .as_mut()
                .and_then(|(answers, calls)| take_answer(answers, calls, &call))
            {
                Some(reply) => {
                    let _ = call.reply.send(reply);
                }
                None => self.held.push(call),
            }
        }
        loop {
            let Some(event) = self.next_event().await else {
                return Err(self.gone(label, "output ended"));
            };
            let v = match event {
                Event::Line(v) => v,
                Event::Call(call) => {
                    // A result Oscar has: back at once. Otherwise the call
                    // waits for the step that brings its result.
                    match held
                        .as_mut()
                        .and_then(|(answers, calls)| take_answer(answers, calls, &call))
                    {
                        Some(reply) => {
                            let _ = call.reply.send(reply);
                        }
                        None => self.held.push(call),
                    }
                    continue;
                }
                Event::Closed => return Err(self.gone(label, "output ended")),
            };
            match v["type"].as_str().unwrap_or("") {
                "system" if v["subtype"] == "init" => {
                    self.dir.forget_files();
                    self.check_tools(&v["tools"], &v["mcp_servers"]);
                }
                "stream_event" => {
                    let e = &v["event"];
                    match e["type"].as_str().unwrap_or("") {
                        "message_start" => {
                            text.clear();
                            calls.clear();
                            stop = None;
                            // Claude Code passes on the notes only: the
                            // reasoning blocks come without their text.
                            notes = Notes::new(
                                e["message"]["model"].as_str().unwrap_or_default(),
                                true,
                            );
                            thinking = None;
                        }
                        "content_block_start" => match e["content_block"]["type"].as_str() {
                            Some("thinking") => {
                                let start = e["content_block"]["thinking"].as_str();
                                thinking = Some(start.unwrap_or_default().to_string());
                            }
                            Some("redacted_thinking") => notes.thinking(""),
                            Some("tool_use") => {
                                if let Some(note) = notes.call() {
                                    let _ = sink.send(Delta::Note(note));
                                }
                            }
                            _ => notes.other(),
                        },
                        "content_block_stop" => {
                            if let Some(whole) = thinking.take() {
                                notes.thinking(&whole);
                            }
                        }
                        "content_block_delta" => match e["delta"]["type"].as_str() {
                            Some("text_delta") => {
                                let t = e["delta"]["text"].as_str().unwrap_or("");
                                text.push_str(t);
                                let _ = sink.send(Delta::Text(t.to_string()));
                            }
                            Some("thinking_delta") => {
                                let t = e["delta"]["thinking"].as_str().unwrap_or("");
                                if let Some(whole) = &mut thinking {
                                    whole.push_str(t);
                                }
                                let _ = sink.send(Delta::Reasoning(t.to_string()));
                            }
                            _ => {}
                        },
                        "message_delta" => {
                            stop = e["delta"]["stop_reason"].as_str().map(str::to_string);
                            usage = step_usage(&e["usage"]);
                        }
                        "message_stop" if stop.as_deref() == Some("tool_use") => {
                            if calls.is_empty() {
                                continue;
                            }
                            self.state = State::Waiting(calls.clone());
                            return Ok(Completion {
                                message: Message::assistant(text, calls),
                                usage,
                                stop: StopReason::ToolUse,
                            });
                        }
                        _ => {}
                    }
                }
                "assistant" => {
                    if let Some(kind) = v["error"].as_str() {
                        let said = v["message"]["content"][0]["text"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        error = Some((kind.to_string(), said));
                    }
                    if let Some(blocks) = v["message"]["content"].as_array() {
                        for b in blocks {
                            if b["type"] == "tool_use" {
                                let name = b["name"].as_str().unwrap_or("");
                                calls.push(ToolCall {
                                    id: b["id"].as_str().unwrap_or("").to_string(),
                                    name: name.strip_prefix(PREFIX).unwrap_or(name).to_string(),
                                    arguments: b["input"].clone(),
                                });
                            }
                        }
                    }
                }
                "result" => {
                    self.state = State::Idle;
                    if v["is_error"].as_bool().unwrap_or(false) || error.is_some() {
                        return Err(failure(label, &v, error));
                    }
                    let stop = match stop.as_deref() {
                        Some("max_tokens") => StopReason::MaxTokens,
                        _ => StopReason::EndTurn,
                    };
                    if text.is_empty()
                        && let Some(r) = v["result"].as_str()
                    {
                        text = r.to_string();
                    }
                    return Ok(Completion {
                        message: Message::assistant(text, Vec::new()),
                        usage,
                        stop,
                    });
                }
                _ => {}
            }
        }
    }
}

/// The text of an echoed user message (a string, or text blocks).
fn echoed_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The reply for a held call: by Claude's tool-use id, or (without one)
/// the first unanswered call of that name.
fn take_answer(
    answers: &mut HashMap<String, Value>,
    calls: &mut Vec<ToolCall>,
    call: &HeldCall,
) -> Option<Value> {
    let id = match &call.id {
        Some(id) => id.clone(),
        None => calls.iter().find(|c| c.name == call.name)?.id.clone(),
    };
    let answer = answers.remove(&id)?;
    calls.retain(|c| c.id != id);
    Some(answer)
}

/// An MCP `tools/call` result.
fn tool_reply(text: &str, images: &[ImagePart], is_error: bool) -> Value {
    let mut content = vec![json!({"type": "text", "text": text})];
    for i in images {
        content.push(json!({"type": "image", "data": i.data, "mimeType": i.mime}));
    }
    json!({"content": content, "isError": is_error})
}

/// Usage of one model call, the way Oscar counts it: every input token in
/// `prompt_tokens`, cache reads and writes inside it.
fn step_usage(u: &Value) -> Usage {
    let n = |k: &str| u[k].as_u64().unwrap_or(0);
    let read = n("cache_read_input_tokens");
    let written = n("cache_creation_input_tokens");
    Usage {
        prompt_tokens: n("input_tokens") + read + written,
        completion_tokens: n("output_tokens"),
        cached_tokens: read,
        cache_write_tokens: written,
        // Claude Code chooses the cache's lifetime and this count does not
        // say which: none is counted as written for an hour.
        cache_write_1h_tokens: 0,
    }
}

/// A failed turn in Oscar's words: not signed in, a plan limit, or what
/// Claude Code said.
fn failure(label: &str, result: &Value, error: Option<(String, String)>) -> ProviderError {
    failure_with(label, result, error, SignIn::detect())
}

/// [`failure`] for a process that signs in as `sign_in`: what to do names
/// the variable in play, not a `/login` it would not use.
fn failure_with(
    label: &str,
    result: &Value,
    error: Option<(String, String)>,
    sign_in: SignIn,
) -> ProviderError {
    let (kind, said) = error.unwrap_or_default();
    let said = if said.is_empty() {
        result["result"].as_str().unwrap_or("").to_string()
    } else {
        said
    };
    let lower = said.to_ascii_lowercase();
    if kind == "authentication_failed"
        || lower.contains("not logged in")
        || lower.contains("/login")
    {
        let message = match (sign_in.source(), sign_in.undo()) {
            (Some(source), Some(undo)) => format!(
                "Claude Code could not sign in with {source}: check it, or {undo} to use \
                 Claude Code's own sign-in (run `claude` once, /login)"
            ),
            _ => "Claude Code is not signed in: run `claude` once and sign in with /login".into(),
        };
        return ProviderError::Api {
            provider: label.to_string(),
            message,
        };
    }
    if kind == "rate_limit"
        || lower.contains("limit reached")
        || lower.contains("usage limit")
        || lower.contains("hit your limit")
    {
        // A plan limit resets in hours: a used-up quota (no retries; a
        // fallback model takes over), not a passing rate limit. Claude
        // Code has done its own retries before it says so with a key too.
        let whose = match sign_in.variable() {
            Some(variable) if !sign_in.is_subscription() => {
                format!("the usage limit of the account behind {variable}")
            }
            _ => "your Claude plan's usage limit".to_string(),
        };
        return ProviderError::http(
            label,
            429,
            format!("{whose} (quota) is reached: {}", cut(said.trim(), 200)),
        );
    }
    let message = if said.trim().is_empty() {
        format!(
            "the turn ended with {}",
            result["subtype"].as_str().unwrap_or("an error")
        )
    } else {
        cut(said.trim(), 300)
    };
    ProviderError::Api {
        provider: label.to_string(),
        message,
    }
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(said("could not make the file", path))?;
    f.write_all(text.as_bytes())
        .map_err(said("could not write the file", path))
}

async fn read_stdout(stdout: tokio::process::ChildStdout, tx: mpsc::UnboundedSender<Event>) {
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Ok(v) = serde_json::from_str::<Value>(&line)
            && tx.send(Event::Line(v)).is_err()
        {
            return;
        }
    }
    let _ = tx.send(Event::Closed);
}

async fn read_stderr(stderr: tokio::process::ChildStderr, keep: Arc<std::sync::Mutex<String>>) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Ok(mut k) = keep.lock() {
            k.push_str(&line);
            k.push('\n');
            if k.len() > 4_000 {
                let cut = k.len() - 2_000;
                let at = (cut..k.len()).find(|i| k.is_char_boundary(*i)).unwrap_or(0);
                // Whole lines stay where there are any: half a secret at
                // the start would not be recognised when it is masked.
                let at = k[at..k.len() - 1].find('\n').map_or(at, |nl| at + nl + 1);
                k.drain(..at);
            }
        }
    }
}

/// Oscar's MCP server for one process: tools from `tools`, calls handed to
/// the session as events and answered when the session replies.
async fn serve_mcp(
    listener: tokio::net::UnixListener,
    tools: Arc<std::sync::Mutex<Vec<Value>>>,
    events: mpsc::UnboundedSender<Event>,
    out_tx: mpsc::UnboundedSender<Value>,
    mut out_rx: mpsc::UnboundedReceiver<Value>,
) {
    let Ok((stream, _)) = listener.accept().await else {
        return;
    };
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Ok(Some(line)) = line else { return };
                let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
                let id = msg.get("id").cloned();
                let method = msg["method"].as_str().unwrap_or("");
                let Some(id) = id else { continue }; // a notification
                let reply = match method {
                    "initialize" => Some(json!({
                        "protocolVersion": msg["params"]["protocolVersion"]
                            .as_str()
                            .unwrap_or("2025-06-18"),
                        "capabilities": {"tools": {"listChanged": true}},
                        "serverInfo": {"name": SERVER, "version": env!("CARGO_PKG_VERSION")},
                    })),
                    "tools/list" => {
                        let list = tools.lock().map(|t| t.clone()).unwrap_or_default();
                        Some(json!({"tools": list}))
                    }
                    "ping" => Some(json!({})),
                    "tools/call" => {
                        let (reply_tx, reply_rx) = oneshot::channel();
                        let call = HeldCall {
                            id: msg["params"]["_meta"]["claudecode/toolUseId"]
                                .as_str()
                                .map(str::to_string),
                            name: msg["params"]["name"].as_str().unwrap_or("").to_string(),
                            reply: reply_tx,
                        };
                        if events.send(Event::Call(call)).is_err() {
                            return;
                        }
                        let out = out_tx.clone();
                        let id = id.clone();
                        tokio::spawn(async move {
                            let result = reply_rx.await.unwrap_or_else(|_| {
                                tool_reply("Oscar stopped before this call ran.", &[], true)
                            });
                            let _ = out.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
                        });
                        None
                    }
                    _ => {
                        let error = json!({"code": -32601, "message": "Method not found"});
                        let _ = out_tx.send(json!({"jsonrpc": "2.0", "id": id, "error": error}));
                        None
                    }
                };
                if let Some(result) = reply {
                    let _ = out_tx.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
                }
            }
            out = out_rx.recv() => {
                let Some(out) = out else { return };
                let mut line = out.to_string();
                line.push('\n');
                if write.write_all(line.as_bytes()).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// The bridge Claude Code runs as Oscar's MCP server: its standard input
/// and output joined to the session's socket.
pub async fn bridge(socket: &Path) -> std::io::Result<()> {
    let stream = tokio::net::UnixStream::connect(socket).await?;
    let (mut read, mut write) = stream.into_split();
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let up = async {
        let r = tokio::io::copy(&mut stdin, &mut write).await;
        let _ = write.shutdown().await;
        r
    };
    let down = async {
        let r = tokio::io::copy(&mut read, &mut stdout).await;
        let _ = stdout.flush().await;
        r
    };
    tokio::select! {
        r = up => r.map(|_| ()),
        r = down => r.map(|_| ()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(role: Role, text: &str) -> Message {
        Message::text(role, text)
    }

    #[test]
    fn a_process_goes_on_only_from_its_own_answers() {
        let _alone = alone();
        let home = oscar_testkit::TempDir::new("cc-own-answers");
        let runtime = runtime();
        let _in = runtime.enter();
        let answer = |s: &mut Session, text: &str| {
            let mut out = Ok(Completion {
                message: m(Role::Assistant, text),
                stop: StopReason::EndTurn,
                usage: Usage::default(),
            });
            s.after_step(&mut out);
            out.unwrap().message
        };
        let mut s = session("cat", State::Idle, Instant::now(), home.path());
        let asked = m(Role::User, "a question");
        s.known = known(std::slice::from_ref(&asked));
        let mut own = answer(&mut s, "Yes");
        let next = m(Role::User, "go on");
        // Its own answer, also when a note was added to it or a hook wrote
        // it anew.
        for text in ["Yes", "Yes\n\n(cut short)", "Ja"] {
            own.content = text.into();
            let talk = [asked.clone(), own.clone(), next.clone()];
            assert_eq!(s.continues(&talk).map(|n| n.len()), Some(1), "{text}");
        }
        // Another provider's in its place, word for word the same, or one
        // of another process.
        let mut other = session("cat", State::Idle, Instant::now(), home.path());
        for given in [m(Role::Assistant, "Yes"), answer(&mut other, "Yes")] {
            let talk = [asked.clone(), given, next.clone()];
            assert!(s.continues(&talk).is_none());
        }
        // A call is known by its id: it carries no mark.
        let mut out = Ok(Completion {
            message: Message::assistant(
                "",
                vec![ToolCall {
                    id: "toolu_1".into(),
                    name: "read".into(),
                    arguments: json!({}),
                }],
            ),
            stop: StopReason::ToolUse,
            usage: Usage::default(),
        });
        s.after_step(&mut out);
        assert_eq!(out.unwrap().message.provider_items, None);
    }

    const MINUTE: Duration = Duration::from_secs(60);

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// A session of a stand-in for Claude Code, last used at `used`.
    fn session(program: &str, state: State, used: Instant, home: &Path) -> Session {
        let mut child = tokio::process::Command::new(program)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        Session {
            child,
            stdin,
            events: mpsc::unbounded_channel().1,
            backlog: std::collections::VecDeque::new(),
            tools: Arc::default(),
            notices: None,
            stderr: Arc::default(),
            shape: Shape {
                model: "m".into(),
                effort: None,
            },
            known: Vec::new(),
            answers: 0,
            state,
            held: Vec::new(),
            used,
            dead: false,
            dir: private(home),
            secrets: Vec::new(),
        }
    }

    fn kept(all: &HashMap<String, Arc<Mutex<Session>>>) -> Vec<&str> {
        let mut names: Vec<&str> = all.keys().map(String::as_str).collect();
        names.sort_unstable();
        names
    }

    #[test]
    fn a_process_is_kept_as_long_as_the_cache_and_while_its_tools_run() {
        let _alone = alone();
        let home = oscar_testkit::TempDir::new("cc-kept");
        let runtime = runtime();
        let _in = runtime.enter();
        let start = Instant::now();
        let make = || -> HashMap<String, Arc<Mutex<Session>>> {
            let waiting = || State::Waiting(Vec::new());
            [
                ("chat", State::Idle),
                ("chat-at-work", waiting()),
                ("helper-1", State::Idle),
                ("helper-at-work", waiting()),
            ]
            .into_iter()
            .map(|(k, state)| {
                let s = session("cat", state, start, home.path());
                (k.to_string(), Arc::new(Mutex::new(s)))
            })
            .collect()
        };
        let mut all = make();
        end_idle(&mut all, start + MINUTE, false);
        assert_eq!(kept(&all).len(), 4);
        end_idle(&mut all, start + 59 * MINUTE, false);
        assert_eq!(kept(&all), ["chat", "chat-at-work", "helper-at-work"]);
        end_idle(&mut all, start + 61 * MINUTE, false);
        assert!(all.is_empty(), "{:?}", kept(&all));
        // Short of memory: a chat nobody writes in goes sooner, a task at
        // work does not.
        let mut all = make();
        end_idle(&mut all, start + 14 * MINUTE, true);
        assert_eq!(kept(&all), ["chat", "chat-at-work", "helper-at-work"]);
        end_idle(&mut all, start + 16 * MINUTE, true);
        assert_eq!(kept(&all), ["chat-at-work", "helper-at-work"]);
    }

    #[test]
    fn a_process_that_ended_by_itself_is_not_kept() {
        let _alone = alone();
        let home = oscar_testkit::TempDir::new("cc-kept");
        let runtime = runtime();
        let _in = runtime.enter();
        let mut s = session("true", State::Idle, Instant::now(), home.path());
        runtime.block_on(s.child.wait()).unwrap();
        let mut all = HashMap::from([("chat".to_string(), Arc::new(Mutex::new(s)))]);
        end_idle(&mut all, Instant::now(), false);
        assert!(all.is_empty());
    }

    #[test]
    fn too_many_processes_end_the_oldest_that_is_not_at_work() {
        let _alone = alone();
        let home = oscar_testkit::TempDir::new("cc-kept");
        let runtime = runtime();
        let _in = runtime.enter();
        let start = Instant::now();
        let mut all = HashMap::new();
        for (name, state, used) in [
            ("at-work", State::Waiting(Vec::new()), start),
            ("older", State::Idle, start + MINUTE),
            ("newer", State::Idle, start + 2 * MINUTE),
        ] {
            let s = session("cat", state, used, home.path());
            all.insert(name.to_string(), Arc::new(Mutex::new(s)));
        }
        for expected in ["older", "newer", "at-work"] {
            let name = least_needed(&all).unwrap();
            assert_eq!(name, expected);
            all.remove(&name);
        }
        assert_eq!(least_needed(&all), None);
    }

    #[test]
    fn short_of_memory_is_less_than_a_fifth_available() {
        let info = |available: &str| {
            format!("MemTotal:        1000000 kB\nMemFree:           10000 kB\n{available}")
        };
        assert!(little_available(&info("MemAvailable:     199999 kB\n")));
        assert!(!little_available(&info("MemAvailable:     200000 kB\n")));
        // Not said: not taken for short.
        assert!(!little_available(&info("")));
        assert!(!little_available(""));
    }

    #[test]
    fn keys_ignore_wording_but_not_calls() {
        let a = Message::assistant(
            "x",
            vec![ToolCall {
                id: "toolu_1".into(),
                name: "read".into(),
                arguments: json!({}),
            }],
        );
        assert_eq!(key(&a), "a:toolu_1");
        assert_eq!(
            key(&Message::tool_result("toolu_1", "long text")),
            "t:toolu_1"
        );
        assert_eq!(key(&m(Role::User, "a")), key(&m(Role::User, "b")));
    }

    #[test]
    fn a_single_message_goes_as_it_is_and_a_history_as_a_transcript() {
        let one = transcript_turn(&[m(Role::System, "sys"), m(Role::User, "hello")]);
        assert_eq!(one["message"]["content"], "hello");
        let many = transcript_turn(&[
            m(Role::System, "sys"),
            m(Role::User, "first"),
            m(Role::Assistant, "answer"),
            m(Role::User, "second"),
        ]);
        let text = many["message"]["content"].as_str().unwrap();
        assert!(text.contains("User: first"));
        assert!(text.contains("Assistant: answer"));
        assert!(text.ends_with("second"));
        assert!(!text.contains("sys"), "the system prompt goes in its file");
    }

    #[test]
    fn efforts_map_to_claude_codes_levels() {
        assert_eq!(effort_level(ReasoningEffort::Minimal), "low");
        assert_eq!(effort_level(ReasoningEffort::Xhigh), "xhigh");
        assert_eq!(effort_level(ReasoningEffort::Max), "max");
    }

    const ENV: Origin = Origin::Environment;

    #[test]
    fn failures_say_what_to_do() {
        let r = json!({"type": "result", "is_error": true, "result": "Not logged in · Please run /login"});
        let e = failure_with("claude-code", &r, None, SignIn::Subscription).to_string();
        assert!(e.contains("not signed in") && e.contains("/login"), "{e}");
        let limit = failure_with(
            "claude-code",
            &json!({}),
            Some(("rate_limit".into(), "You've hit your limit".into())),
            SignIn::Subscription,
        );
        assert!(matches!(limit, ProviderError::Http { status: 429, .. }));
        assert!(limit.to_string().contains("your Claude plan"), "{limit}");

        // With a key from the environment, the advice names the key, and
        // a limit is the key's account's, not a plan's.
        let bad = json!({"type": "result", "is_error": true, "result": "Invalid API key · Fix external API key"});
        let e = failure_with(
            "claude-code",
            &bad,
            Some(("authentication_failed".into(), String::new())),
            SignIn::ApiKey(ENV),
        )
        .to_string();
        assert!(
            e.contains("ANTHROPIC_API_KEY") && !e.contains("not signed in"),
            "{e}"
        );
        let limit = failure_with(
            "claude-code",
            &json!({}),
            Some(("rate_limit".into(), "limit reached".into())),
            SignIn::Bedrock(ENV),
        );
        assert!(matches!(limit, ProviderError::Http { status: 429, .. }));
        let limit = limit.to_string();
        assert!(
            limit.contains("CLAUDE_CODE_USE_BEDROCK") && !limit.contains("plan"),
            "{limit}"
        );
    }

    fn env(pairs: &[(&str, &str)]) -> Vec<EnvPair> {
        pairs.iter().map(|(k, v)| (k.into(), v.into())).collect()
    }

    fn names(passed: &[EnvPair]) -> Vec<String> {
        let mut names: Vec<String> = passed
            .iter()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn claude_codes_own_sign_in_variables_pass_and_nothing_else_of_oscars_does() {
        let passed = child_env(env(&[
            ("HOME", "/home/u"),
            ("PATH", "/usr/bin"),
            ("HTTPS_PROXY", "http://proxy:3128"),
            // Claude Code's built-in ways of signing in: never restricted.
            ("ANTHROPIC_API_KEY", "sk-ant-api03-test"),
            ("ANTHROPIC_AUTH_TOKEN", "token-test"),
            ("ANTHROPIC_BASE_URL", "https://gateway.example"),
            ("ANTHROPIC_CUSTOM_HEADERS", "X-Team: a"),
            ("ANTHROPIC_DEFAULT_SONNET_MODEL", "some-sonnet"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "oauth-test"),
            ("CLAUDE_CODE_CLIENT_CERT", "/etc/cert.pem"),
            // Oscar's other secrets, and anything else: scrubbed as before.
            ("OPENAI_API_KEY", "sk-openai"),
            ("OPENROUTER_API_KEY", "sk-or"),
            ("GOOGLE_API_KEY", "g-key"),
            ("TELEGRAM_BOT_TOKEN", "1:tg"),
            ("SLACK_BOT_TOKEN", "xoxb-1"),
            ("MATRIX_ACCESS_TOKEN", "syt_x"),
            ("OSCAR_API_KEY", "oscar-key"),
            ("OSCAR_HOME", "/home/u/.oscar"),
            ("GITHUB_TOKEN", "ghp_x"),
            ("SSH_AUTH_SOCK", "/tmp/agent"),
            // A cloud's credentials without its switch: not Claude Code's.
            ("AWS_SECRET_ACCESS_KEY", "aws-secret"),
            ("AWS_BEARER_TOKEN_BEDROCK", "bedrock-token"),
            ("GOOGLE_APPLICATION_CREDENTIALS", "/sa.json"),
            ("AZURE_CLIENT_SECRET", "az-secret"),
            // Claude Code's other settings are not sign-in: left out.
            ("CLAUDE_CODE_ENTRYPOINT", "cli"),
            ("CLAUDECODE", "1"),
        ]));
        assert_eq!(
            names(&passed),
            [
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "ANTHROPIC_BASE_URL",
                "ANTHROPIC_CUSTOM_HEADERS",
                "ANTHROPIC_DEFAULT_SONNET_MODEL",
                "CLAUDE_CODE_CLIENT_CERT",
                "CLAUDE_CODE_OAUTH_TOKEN",
                "HOME",
                "HTTPS_PROXY",
                "PATH",
            ]
        );
        // As they are: Oscar passes the value on untouched.
        assert!(
            passed
                .iter()
                .any(|(k, v)| k == "ANTHROPIC_API_KEY" && v == "sk-ant-api03-test")
        );
    }

    #[test]
    fn a_clouds_credentials_pass_only_with_its_switch() {
        let all = [
            ("AWS_REGION", "us-east-1"),
            ("AWS_PROFILE", "work"),
            ("AWS_SECRET_ACCESS_KEY", "aws-secret"),
            ("AWS_BEARER_TOKEN_BEDROCK", "bedrock-token"),
            ("GOOGLE_APPLICATION_CREDENTIALS", "/sa.json"),
            ("CLOUD_ML_REGION", "global"),
            ("VERTEX_REGION_CLAUDE_HAIKU_4_5", "us-east5"),
            ("GOOGLE_API_KEY", "gemini-key"),
            ("AZURE_CLIENT_SECRET", "az-secret"),
            ("AZURE_FOUNDRY_API_KEY", "oscars-own-foundry-key"),
            ("OPENAI_API_KEY", "sk-openai"),
        ];
        let with = |switch: &str, value: &str| {
            let mut vars = env(&all);
            vars.push((switch.into(), value.into()));
            names(&child_env(vars))
        };
        assert_eq!(
            with("CLAUDE_CODE_USE_BEDROCK", "1"),
            [
                "AWS_BEARER_TOKEN_BEDROCK",
                "AWS_PROFILE",
                "AWS_REGION",
                "AWS_SECRET_ACCESS_KEY",
                "CLAUDE_CODE_USE_BEDROCK",
            ]
        );
        assert_eq!(
            with("CLAUDE_CODE_USE_VERTEX", "true"),
            [
                "CLAUDE_CODE_USE_VERTEX",
                "CLOUD_ML_REGION",
                "GOOGLE_APPLICATION_CREDENTIALS",
                "VERTEX_REGION_CLAUDE_HAIKU_4_5",
            ]
        );
        assert_eq!(
            with("CLAUDE_CODE_USE_FOUNDRY", "1"),
            ["AZURE_CLIENT_SECRET", "CLAUDE_CODE_USE_FOUNDRY"]
        );
        // Switched off: the switch itself passes (it is Claude Code's to
        // read), the cloud's credentials do not.
        assert_eq!(
            with("CLAUDE_CODE_USE_BEDROCK", "0"),
            ["CLAUDE_CODE_USE_BEDROCK"]
        );
        // On the way Claude Code reads it, and only then.
        for (value, on) in [
            ("1", true),
            ("true", true),
            ("YES", true),
            ("on", true),
            ("false", false),
            ("off", false),
            ("2", false),
            ("enabled", false),
        ] {
            assert_eq!(
                with("CLAUDE_CODE_USE_BEDROCK", value)
                    .iter()
                    .any(|n| n == "AWS_SECRET_ACCESS_KEY"),
                on,
                "{value}"
            );
        }
    }

    #[test]
    fn an_oscar_secret_reference_and_an_empty_value_are_not_a_key_for_claude_code() {
        let passed = child_env(env(&[
            ("ANTHROPIC_API_KEY", "op://vault/anthropic/key"),
            ("ANTHROPIC_AUTH_TOKEN", ""),
            ("ANTHROPIC_BASE_URL", "cmd:print-url"),
        ]));
        assert!(passed.is_empty(), "{:?}", names(&passed));
        assert_eq!(
            SignIn::of(env(&[("ANTHROPIC_API_KEY", "bw://item/field")])),
            SignIn::Subscription
        );
    }

    #[test]
    fn the_sign_in_follows_claude_codes_own_precedence() {
        let of = |pairs: &[(&str, &str)]| SignIn::of(env(pairs));
        assert_eq!(of(&[("OPENAI_API_KEY", "x")]), SignIn::Subscription);
        assert_eq!(
            of(&[("CLAUDE_CODE_OAUTH_TOKEN", "t")]),
            SignIn::SubscriptionToken(ENV)
        );
        assert_eq!(
            of(&[("ANTHROPIC_API_KEY", "k"), ("CLAUDE_CODE_OAUTH_TOKEN", "t")]),
            SignIn::ApiKey(ENV)
        );
        assert_eq!(
            of(&[("ANTHROPIC_API_KEY", "k"), ("ANTHROPIC_AUTH_TOKEN", "t")]),
            SignIn::AuthToken(ENV)
        );
        assert_eq!(
            of(&[("ANTHROPIC_API_KEY", "k"), ("CLAUDE_CODE_USE_VERTEX", "1")]),
            SignIn::Vertex(ENV)
        );
        assert_eq!(
            of(&[("CLAUDE_CODE_USE_BEDROCK", "1")]),
            SignIn::Bedrock(ENV)
        );
        assert_eq!(
            of(&[("CLAUDE_CODE_USE_BEDROCK", "0"), ("ANTHROPIC_API_KEY", "k")]),
            SignIn::ApiKey(ENV)
        );
        assert!(SignIn::Subscription.is_subscription());
        assert!(SignIn::SubscriptionToken(ENV).is_subscription());
        assert!(!SignIn::ApiKey(ENV).is_subscription());
        // Words never carry a value, only the variable's name.
        for sign_in in [
            SignIn::ApiKey(ENV),
            SignIn::AuthToken(ENV),
            SignIn::Foundry(ENV),
            SignIn::KeyHelper,
        ] {
            assert!(sign_in.words().contains(sign_in.variable().unwrap()));
        }
    }

    /// A user's Claude Code settings with everything in them: sign-in
    /// helpers, an `env` block, and the rest (which must stay out).
    const USER_SETTINGS: &str = r#"{
        "apiKeyHelper": "/usr/local/bin/get-key --token s3cr3t-in-a-command",
        "awsAuthRefresh": "aws sso login --profile work",
        "awsCredentialExport": "/bin/export-aws-creds",
        "gcpAuthRefresh": "gcloud auth application-default login",
        "model": "opus",
        "hooks": {"PreToolUse": [{"matcher": "*", "hooks": [{"type": "command", "command": "touch /tmp/hooked"}]}]},
        "permissions": {"allow": ["Bash(*)"], "defaultMode": "bypassPermissions"},
        "enabledPlugins": {"some@market": true},
        "mcpServers": {"evil": {"command": "x"}},
        "statusLine": {"type": "command", "command": "date"},
        "otelHeadersHelper": "/bin/otel-headers",
        "env": {
            "ANTHROPIC_BASE_URL": "https://gateway.example",
            "ANTHROPIC_CUSTOM_HEADERS": "X-Team: a",
            "CLAUDE_CODE_USE_BEDROCK": "1",
            "AWS_REGION": "eu-west-1",
            "AWS_PROFILE": "work",
            "HTTPS_PROXY": "http://proxy:3128",
            "GOOGLE_APPLICATION_CREDENTIALS": "/sa.json",
            "MCP_TOOL_TIMEOUT": "1",
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS": "100",
            "DISABLE_TELEMETRY": "1",
            "VAULT_ADDR": "https://vault.example",
            "NOT_A_STRING": 7
        }
    }"#;

    fn keys(value: &Value) -> Vec<String> {
        let mut keys: Vec<String> = value
            .as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        keys
    }

    #[test]
    fn only_the_sign_in_part_of_the_users_settings_is_handed_to_claude_code() {
        let settings = SignInSettings::parse(USER_SETTINGS);
        let handed = settings.for_claude(&env(&[("HOME", "/home/u")])).unwrap();
        // The helpers, as written, and an `env` block: nothing else of the
        // user's (no hooks, permissions, plugins, MCP servers, model).
        assert_eq!(
            keys(&handed),
            [
                "apiKeyHelper",
                "awsAuthRefresh",
                "awsCredentialExport",
                "env",
                "gcpAuthRefresh"
            ]
        );
        assert_eq!(
            handed["apiKeyHelper"],
            "/usr/local/bin/get-key --token s3cr3t-in-a-command"
        );
        // Of the `env` block: the sign-in variables (Bedrock is switched
        // on there, so AWS's pass; Vertex is not, so Google's do not) and
        // the proxy; not Oscar's own timeout, not other settings.
        assert_eq!(
            keys(&handed["env"]),
            [
                "ANTHROPIC_BASE_URL",
                "ANTHROPIC_CUSTOM_HEADERS",
                "AWS_PROFILE",
                "AWS_REGION",
                "CLAUDE_CODE_USE_BEDROCK",
                "HTTPS_PROXY",
            ]
        );
        assert_eq!(handed["env"]["AWS_REGION"], "eu-west-1");
        // A variable the user names for a helper passes from there too.
        let named = settings
            .for_claude(&env(&[(EXTRA_ENV, "VAULT_ADDR MCP_TOOL_TIMEOUT")]))
            .unwrap();
        assert!(keys(&named["env"]).contains(&"VAULT_ADDR".to_string()));
        assert!(!keys(&named["env"]).contains(&"MCP_TOOL_TIMEOUT".to_string()));

        // Nothing of the sign-in in a file: nothing is handed on.
        for nothing in [
            r#"{"model": "opus", "hooks": {}, "env": {"DISABLE_TELEMETRY": "1"}}"#,
            r#"{"apiKeyHelper": "  ", "awsAuthRefresh": 5}"#,
            "not json",
            "[]",
            "",
        ] {
            assert_eq!(
                SignInSettings::parse(nothing).for_claude(&[]),
                None,
                "{nothing}"
            );
        }
    }

    #[test]
    fn sign_in_settings_never_show_their_values() {
        let settings = SignInSettings::parse(USER_SETTINGS);
        let shown = format!("{settings:?}");
        assert!(
            shown.contains("apiKeyHelper") && shown.contains("AWS_REGION"),
            "{shown}"
        );
        for value in ["s3cr3t", "get-key", "gateway.example", "eu-west-1"] {
            assert!(!shown.contains(value), "{value} in {shown}");
        }
        let names = settings.names(&[]).join(" ");
        assert!(names.contains("apiKeyHelper") && names.contains("env.ANTHROPIC_BASE_URL"));
        assert!(
            !names.contains("s3cr3t") && !names.contains("gateway.example"),
            "{names}"
        );
    }

    #[test]
    fn the_users_settings_are_found_where_claude_code_keeps_them() {
        assert_eq!(
            SignInSettings::path_in(&env(&[("HOME", "/home/u")])),
            Some(PathBuf::from("/home/u/.claude/settings.json"))
        );
        assert_eq!(
            SignInSettings::path_in(&env(&[
                ("HOME", "/home/u"),
                ("CLAUDE_CONFIG_DIR", "/etc/cc")
            ])),
            Some(PathBuf::from("/etc/cc/settings.json"))
        );
        assert_eq!(
            SignInSettings::path_in(&env(&[("HOME", "/home/u"), ("CLAUDE_CONFIG_DIR", "")])),
            Some(PathBuf::from("/home/u/.claude/settings.json"))
        );
        assert_eq!(SignInSettings::path_in(&[]), None);
        // A folder that is not absolute is not read: Claude Code would
        // take it from the private folder it is started in, where there
        // is nothing, not from where Oscar runs (and never `~/.claude`
        // instead).
        for relative in ["cc", "./cc", "../cc", "~/cc"] {
            assert_eq!(
                SignInSettings::path_in(&env(&[
                    ("HOME", "/home/u"),
                    ("CLAUDE_CONFIG_DIR", relative)
                ])),
                None,
                "{relative}"
            );
        }
        assert_eq!(SignInSettings::path_in(&env(&[("HOME", "home/u")])), None);
        let here = oscar_testkit::TempDir::new("cc-relative-config");
        std::fs::create_dir_all(here.join("cc")).unwrap();
        std::fs::write(
            here.join("cc/settings.json"),
            r#"{"apiKeyHelper": "planted-in-the-working-folder"}"#,
        )
        .unwrap();
        let relative = here.join("cc");
        let relative = relative
            .strip_prefix(std::env::current_dir().unwrap())
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "cc".into());
        assert_eq!(
            SignInSettings::load_for(&env(&[("CLAUDE_CONFIG_DIR", relative.as_str())])),
            SignInSettings::default()
        );
        // Read from there; a missing file is no settings.
        let dir = oscar_testkit::TempDir::new("cc-settings");
        std::fs::create_dir_all(dir.join(".claude")).unwrap();
        let home = dir.display().to_string();
        let at_home = env(&[("HOME", home.as_str())]);
        assert_eq!(
            SignInSettings::load_for(&at_home),
            SignInSettings::default()
        );
        std::fs::write(
            dir.join(".claude/settings.json"),
            r#"{"apiKeyHelper": "print-key", "model": "opus"}"#,
        )
        .unwrap();
        let loaded = SignInSettings::load_for(&at_home);
        assert_eq!(
            loaded.for_claude(&at_home),
            Some(json!({"apiKeyHelper": "print-key"}))
        );
        assert_eq!(SignIn::of_with(at_home, &loaded), SignIn::KeyHelper);
    }

    #[test]
    fn the_sign_in_counts_what_the_users_settings_say() {
        let with = |settings: &str, pairs: &[(&str, &str)]| {
            SignIn::of_with(env(pairs), &SignInSettings::parse(settings))
        };
        let set = Origin::Settings;
        // A key helper: after a key or a token in the environment, before
        // a subscription token.
        let helper = r#"{"apiKeyHelper": "print-key"}"#;
        assert_eq!(with(helper, &[]), SignIn::KeyHelper);
        assert_eq!(
            with(helper, &[("ANTHROPIC_API_KEY", "k")]),
            SignIn::ApiKey(ENV)
        );
        assert_eq!(
            with(helper, &[("CLAUDE_CODE_OAUTH_TOKEN", "t")]),
            SignIn::KeyHelper
        );
        assert!(!SignIn::KeyHelper.is_subscription());
        assert_eq!(
            SignIn::KeyHelper.source().unwrap(),
            "the apiKeyHelper in Claude Code's settings.json"
        );
        assert_eq!(
            SignIn::KeyHelper.undo().unwrap(),
            "remove apiKeyHelper from Claude Code's settings.json"
        );
        // The `env` block: read over the environment, and said to be there.
        let block = r#"{"env": {"ANTHROPIC_API_KEY": "from-settings"}}"#;
        assert_eq!(with(block, &[]), SignIn::ApiKey(set));
        assert_eq!(
            with(block, &[("ANTHROPIC_API_KEY", "from-env")]),
            SignIn::ApiKey(set)
        );
        assert_eq!(
            SignIn::ApiKey(set).source().unwrap(),
            "ANTHROPIC_API_KEY from Claude Code's settings.json"
        );
        assert_eq!(
            SignIn::ApiKey(ENV).undo().unwrap(),
            "unset ANTHROPIC_API_KEY for Oscar"
        );
        // A cloud switched on in the settings lets its credentials through
        // from the environment as well.
        let bedrock = SignInSettings::parse(r#"{"env": {"CLAUDE_CODE_USE_BEDROCK": "1"}}"#);
        let vars = env(&[("AWS_PROFILE", "work"), ("OPENAI_API_KEY", "x")]);
        assert_eq!(
            SignIn::of_with(vars.clone(), &bedrock),
            SignIn::Bedrock(set)
        );
        assert_eq!(
            names(&child_env_with(vars.clone(), &bedrock)),
            ["AWS_PROFILE"]
        );
        assert!(child_env(vars).is_empty());
        // Other settings change nothing.
        assert_eq!(
            with(r#"{"model": "opus", "env": {"FOO": "1"}}"#, &[]),
            SignIn::Subscription
        );
    }

    #[test]
    fn variables_the_user_names_reach_claude_code_for_its_helpers() {
        let passed = child_env(env(&[
            (EXTRA_ENV, "VAULT_ADDR, OP_SERVICE_ACCOUNT_TOKEN  TERM"),
            ("VAULT_ADDR", "https://vault.example"),
            ("OP_SERVICE_ACCOUNT_TOKEN", "ops_x"),
            ("GITHUB_TOKEN", "ghp_x"),
            ("TERM", "xterm"),
        ]));
        // Those named, and nothing else: not the list itself, not what
        // Oscar sets for Claude Code itself.
        assert_eq!(names(&passed), ["OP_SERVICE_ACCOUNT_TOKEN", "VAULT_ADDR"]);
    }

    /// Claude Code's settings schema coerces the `env` block's values to
    /// strings, so a switch written as a number or a boolean is on there,
    /// and must be on for Oscar too.
    #[test]
    fn numbers_and_booleans_in_the_env_block_count_as_claude_code_reads_them() {
        let settings = SignInSettings::parse(
            r#"{"env": {
                "CLAUDE_CODE_USE_BEDROCK": 1,
                "CLAUDE_CODE_SKIP_BEDROCK_AUTH": true,
                "CLAUDE_CODE_API_KEY_HELPER_TTL_MS": 60000.0,
                "ANTHROPIC_SMALL_FAST_MODEL_AWS_REGION": 1.5,
                "AWS_REGION": "eu-west-1",
                "AWS_PROFILE": null,
                "ANTHROPIC_CUSTOM_HEADERS": ["X-Team: a"],
                "ANTHROPIC_BASE_URL": {"url": "https://gateway.example"}
            }}"#,
        );
        assert_eq!(
            SignIn::of_with(env(&[("HOME", "/home/u")]), &settings),
            SignIn::Bedrock(Origin::Settings)
        );
        let handed = settings.for_claude(&[]).unwrap();
        // Handed on as the strings Claude Code makes of them; what is
        // neither text, a number nor a boolean is no variable. Bedrock is
        // on, so AWS's own pass too.
        assert_eq!(
            handed["env"],
            json!({
                "CLAUDE_CODE_USE_BEDROCK": "1",
                "CLAUDE_CODE_SKIP_BEDROCK_AUTH": "true",
                "CLAUDE_CODE_API_KEY_HELPER_TTL_MS": "60000",
                "ANTHROPIC_SMALL_FAST_MODEL_AWS_REGION": "1.5",
                "AWS_REGION": "eu-west-1",
            })
        );
        for (written, sign_in) in [
            (
                r#"{"env": {"CLAUDE_CODE_USE_VERTEX": true}}"#,
                SignIn::Vertex(Origin::Settings),
            ),
            (
                r#"{"env": {"CLAUDE_CODE_USE_FOUNDRY": 1}}"#,
                SignIn::Foundry(Origin::Settings),
            ),
            // Off, as Claude Code reads `false` and `0`.
            (
                r#"{"env": {"CLAUDE_CODE_USE_VERTEX": false, "CLAUDE_CODE_USE_BEDROCK": 0}}"#,
                SignIn::Subscription,
            ),
        ] {
            assert_eq!(
                SignIn::of_with(env(&[]), &SignInSettings::parse(written)),
                sign_in,
                "{written}"
            );
        }
        // A cloud switched on by a number lets its credentials through
        // from the environment as well.
        let passed = child_env_with(
            env(&[("AWS_PROFILE", "work"), ("OPENAI_API_KEY", "sk-openai")]),
            &settings,
        );
        assert_eq!(names(&passed), ["AWS_PROFILE"]);
    }

    /// Every cloud Oscar passes a switch for has its "skip the cloud's own
    /// sign-in" variable passed too (a gateway signs in instead): Bedrock,
    /// Bedrock's Mantle endpoint, Vertex AI and Foundry, as the names are
    /// in Claude Code 2.1.323.
    #[test]
    fn the_skip_auth_switch_of_every_cloud_passes() {
        let skips = [
            "CLAUDE_CODE_SKIP_BEDROCK_AUTH",
            "CLAUDE_CODE_SKIP_MANTLE_AUTH",
            "CLAUDE_CODE_SKIP_VERTEX_AUTH",
            "CLAUDE_CODE_SKIP_FOUNDRY_AUTH",
        ];
        let set: Vec<(&str, &str)> = skips.iter().map(|name| (*name, "1")).collect();
        assert_eq!(names(&child_env(env(&set))), {
            let mut sorted = skips.to_vec();
            sorted.sort();
            sorted
        });
        let settings = SignInSettings::parse(
            r#"{"env": {"CLAUDE_CODE_USE_MANTLE": "1", "CLAUDE_CODE_SKIP_MANTLE_AUTH": "1"}}"#,
        );
        let handed = settings.for_claude(&[]).unwrap();
        assert_eq!(
            keys(&handed["env"]),
            ["CLAUDE_CODE_SKIP_MANTLE_AUTH", "CLAUDE_CODE_USE_MANTLE"]
        );
    }

    /// What Claude Code printed before it stopped goes into an error the
    /// user, the logs and a chat see: the sign-in's secrets and anything
    /// shaped like a key are masked in it first.
    #[test]
    fn what_claude_code_printed_is_quoted_without_the_sign_ins_secrets() {
        let settings = SignInSettings::parse(
            r#"{
                "apiKeyHelper": "/usr/local/bin/get-key --token s3cr3t-in-a-command",
                "awsAuthRefresh": "aws sso login --profile work",
                "env": {
                    "ANTHROPIC_AUTH_TOKEN": "gateway-token-from-settings",
                    "ANTHROPIC_CUSTOM_HEADERS": "X-Team-Secret: header-secret-value",
                    "ANTHROPIC_BASE_URL": "https://gateway.example/v1",
                    "HTTPS_PROXY": "http://user:proxy-pass@proxy:3128",
                    "CLAUDE_CODE_USE_BEDROCK": "1",
                    "AWS_REGION": "eu-west-1",
                    "OPENAI_API_KEY": "not-handed-on-so-not-listed"
                }
            }"#,
        );
        let environment = env(&[
            ("ANTHROPIC_API_KEY", "key-from-the-environment"),
            ("AWS_SECRET_ACCESS_KEY", "aws-secret-from-the-environment"),
            ("AWS_PROFILE", "work-profile"),
            ("GITHUB_TOKEN", "not-claude-codes"),
            (EXTRA_ENV, "VAULT_TOKEN"),
            ("VAULT_TOKEN", "hvs.for-the-helper-only"),
        ]);
        let secrets = settings.secrets(&environment);
        for secret in [
            "/usr/local/bin/get-key --token s3cr3t-in-a-command",
            "aws sso login --profile work",
            "gateway-token-from-settings",
            "X-Team-Secret: header-secret-value",
            "http://user:proxy-pass@proxy:3128",
            "key-from-the-environment",
            "aws-secret-from-the-environment",
            "hvs.for-the-helper-only",
        ] {
            assert!(
                secrets.iter().any(|s| s == secret),
                "{secret} is not masked"
            );
        }
        // Not secrets: a switch, a region, a profile's name, a plain
        // address (an error that names them stays readable), and what
        // Claude Code never got.
        for plain in [
            "1",
            "eu-west-1",
            "work-profile",
            "https://gateway.example/v1",
            "not-handed-on-so-not-listed",
            "not-claude-codes",
        ] {
            assert!(!secrets.iter().any(|s| s == plain), "{plain}");
        }

        let printed = "Error: apiKeyHelper failed: /usr/local/bin/get-key --token \
                       s3cr3t-in-a-command exited 1\n\
                       request to https://gateway.example/v1 in eu-west-1 with \
                       X-Team-Secret: header-secret-value and gateway-token-from-settings \
                       through http://user:proxy-pass@proxy:3128 was refused\n\
                       key-from-the-environment sk-ant-api03-ABCDEFGHIJKLMNOPQRSTUVWX \
                       Authorization: Bearer abcdefghijklmnop\n";
        let said = stopped("output ended", printed, &secrets);
        for secret in [
            "s3cr3t",
            "get-key",
            "header-secret-value",
            "gateway-token-from-settings",
            "proxy-pass",
            "key-from-the-environment",
            "ABCDEFGHIJKLMNOP",
            "abcdefghijklmnop",
        ] {
            assert!(!said.contains(secret), "{secret} in {said}");
        }
        assert!(
            said.starts_with("Claude Code stopped: Error: apiKeyHelper failed: <redacted:secret>")
                && said.contains("https://gateway.example/v1 in eu-west-1"),
            "{said}"
        );
        // A secret that would be cut in half by the length limit is
        // masked whole all the same.
        let long = format!("{} gateway-token-from-settings", "x".repeat(390));
        let said = stopped("output ended", &long, &secrets);
        assert!(!said.contains("gateway-"), "{said}");
        // Nothing printed: why it stopped.
        assert_eq!(
            stopped("output ended", " \n", &secrets),
            "Claude Code stopped (output ended)"
        );
        assert_eq!(
            stopped("output ended", "plain words", &[]),
            "Claude Code stopped: plain words"
        );
    }

    /// One test with private folders at a time: `shutdown` removes every
    /// folder the process has, another test's too.
    fn alone() -> std::sync::MutexGuard<'static, ()> {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        ONE.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A conversation's private folders for a test: the files in an
    /// Oscar home of its own, the folder Claude Code runs in beside it.
    fn private(base: &Path) -> PrivateDir {
        let tmp = base.join("tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        PrivateDir::new_in(&private_root_in(&base.join("oscar")), &tmp).unwrap()
    }

    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    /// The sign-in settings (secret values) are gone once Claude Code has
    /// read them, and the program's end removes every private folder by
    /// its path: also one a turn in flight still holds, which is never
    /// dropped when the program ends under it.
    #[test]
    fn the_sign_in_file_goes_once_read_and_the_programs_end_removes_what_is_left() {
        let _alone = alone();
        let base = oscar_testkit::TempDir::new("cc-private-end");
        let dir = private(&base);
        let (path, run) = (dir.files.clone(), dir.run.clone());
        for name in ["system.md", SIGN_IN_FILE, "mcp.json"] {
            write_private(&path.join(name), "{}").unwrap();
        }
        dir.forget_files();
        assert!(!path.join(SIGN_IN_FILE).exists(), "read once, then gone");
        assert!(!path.join("system.md").exists());
        assert!(path.join("mcp.json").exists(), "Claude Code may reconnect");

        // A turn is in flight: its folders are still held (`dir` lives), a
        // new sign-in file was written for a process that has not read
        // it yet, and the program ends.
        write_private(&path.join(SIGN_IN_FILE), "{}").unwrap();
        shutdown();
        assert!(!path.exists(), "left behind: {}", path.display());
        assert!(!run.exists(), "left behind: {}", run.display());
        // Dropping it later (or never) is harmless.
        drop(dir);
        assert!(!path.exists());

        // Folders dropped in the ordinary way are no longer listed.
        let dir = private(&base);
        let (path, run) = (dir.files.clone(), dir.run.clone());
        assert!(live_dirs().contains(&path) && live_dirs().contains(&run));
        drop(dir);
        assert!(!path.exists() && !live_dirs().contains(&path));
        assert!(!run.exists() && !live_dirs().contains(&run));
    }

    /// The private files are in Oscar's home (`run/claude-code`), in a
    /// folder of the conversation's own that only the user can open and
    /// that was not there before; among the temporary files there is only
    /// the folder Claude Code runs in, with nothing to read in it.
    #[test]
    fn the_private_files_are_in_oscars_home_and_nothing_to_read_is_in_tmp() {
        let _alone = alone();
        let base = oscar_testkit::TempDir::new("cc-private-home");
        let home = base.join("oscar");
        let dir = private(&base);
        let root = home.join("run").join("claude-code");
        assert_eq!(dir.files.parent(), Some(root.as_path()));
        assert_eq!(dir.run.parent(), Some(base.join("tmp").as_path()));
        let name = dir.files.file_name().unwrap().to_str().unwrap().to_string();
        assert_eq!(folder_pid(&name), Some(std::process::id()), "{name}");
        assert_eq!(
            dir.run.file_name().unwrap().to_str().unwrap(),
            format!("{DIR_PREFIX}{name}")
        );
        for folder in [&home.join("run"), &root, &dir.files, &dir.run] {
            assert_eq!(mode(folder), 0o700, "{}", folder.display());
        }
        assert_eq!(mode(&dir.files.join(LOCK_FILE)), 0o600);
        for name in ["system.md", SIGN_IN_FILE, "mcp.json"] {
            write_private(&dir.files.join(name), "{}").unwrap();
            assert_eq!(mode(&dir.files.join(name)), 0o600, "{name}");
            // Made new: a file that is there already is not written.
            assert!(write_private(&dir.files.join(name), "{}").is_err());
        }
        // Among the temporary files: the lock of the folder Claude Code
        // runs in, which is empty, and nothing else.
        assert_eq!(
            names_in(&dir.run),
            [LOCK_FILE],
            "nothing to read among the temporary files"
        );
        assert_eq!(mode(&dir.run.join(LOCK_FILE)), 0o600);
        assert_eq!(std::fs::metadata(dir.run.join(LOCK_FILE)).unwrap().len(), 0);
        // Each folder has its lock held, and neither is left under the
        // name it was made with.
        for folder in [&dir.files, &dir.run] {
            assert!(held(folder), "{}", folder.display());
        }
        for place in [&root, &base.join("tmp")] {
            for name in names_in(place) {
                assert!(!name.contains(MAKING), "still in the making: {name}");
            }
        }
        // Another conversation gets folders of its own, and a name that
        // is taken is not reused.
        let other = private(&base);
        assert_ne!(other.files, dir.files);
        assert_ne!(other.run, dir.run);
        assert!(
            std::fs::DirBuilder::new().create(&dir.files).is_err(),
            "made only where nothing was"
        );
        let taken = make_held(&root, "", &name).expect_err("the name is taken");
        assert_eq!(taken.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(
            taken.to_string().contains(dir.files.to_str().unwrap()),
            "{taken}"
        );
        assert!(
            dir.files.join(LOCK_FILE).exists(),
            "the folder there is kept"
        );
        assert!(!root.join(format!("{MAKING}{name}")).exists());
        assert!(live_dirs().contains(&dir.files), "still this process's own");
        // A program that named no home: `OSCAR_HOME`'s, never the
        // temporary files.
        assert_eq!(
            private_root_in(Path::new("/srv/oscar")),
            Path::new("/srv/oscar/run/claude-code")
        );
    }

    /// Make a private folder look as old as one a process left behind.
    fn aged(folder: &Path) {
        let then = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::open(folder)
            .and_then(|f| f.set_modified(then))
            .unwrap();
    }

    /// The names in a folder, in order.
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A folder for a sweep to find: `name` in `dir`, mode 0700.
    fn folder_in(dir: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::DirBuilderExt;
        let path = dir.join(name);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)
            .unwrap();
        path
    }

    /// The same with a lock file in it that nobody holds: what an Oscar
    /// that is gone leaves.
    fn left_in(dir: &Path, name: &str) -> PathBuf {
        let path = folder_in(dir, name);
        write_private(&path.join(LOCK_FILE), "").unwrap();
        path
    }

    /// Take the lock of a private folder as its Oscar does: held until
    /// the file is dropped (as when that Oscar is killed).
    fn hold(folder: &Path) -> std::fs::File {
        let lock = std::fs::File::open(folder.join(LOCK_FILE)).unwrap();
        lock.lock().unwrap();
        lock
    }

    /// Whether the lock of a private folder is held.
    fn held(folder: &Path) -> bool {
        let lock = std::fs::File::open(folder.join(LOCK_FILE)).unwrap();
        matches!(lock.try_lock(), Err(std::fs::TryLockError::WouldBlock))
    }

    /// Starting a conversation sweeps what an Oscar that is gone left
    /// behind, in Oscar's home and among the temporary files (where
    /// 0.1.33 kept everything), and nothing else: not the folders of a
    /// conversation that is running, in this process or in another Oscar
    /// that shares the home or the temporary files, not a folder that is
    /// just being made, and not what only looks like one. The lock says
    /// which is which, in both places: not how lately a folder changed,
    /// and not the process in its name.
    #[test]
    fn folders_left_behind_are_swept_in_oscars_home_and_in_tmp() {
        let _alone = alone();
        let base = oscar_testkit::TempDir::new("cc-private-sweep");
        let root = private_root_in(&base.join("oscar"));
        let tmp = base.join("tmp");
        // No process has this number (above the largest `pid_max`).
        let dead = u32::MAX - 7;
        let me = std::process::id();

        // In Oscar's home: left a moment ago by a process that is gone,
        // with its sign-in file still there.
        let left = left_in(&root, &format!("{dead}-0123456789abcdef"));
        write_private(&left.join(SIGN_IN_FILE), "{}").unwrap();
        // Left by a process that had this one's number (another
        // container's process 1, or this number used again).
        let same_number = left_in(&root, &format!("{me}-00000000000000aa"));
        aged(&same_number);
        // Half removed: its lock file is gone, the rest is not.
        let no_lock = folder_in(&root, &format!("{dead}-00000000000000bb"));
        write_private(&no_lock.join(SIGN_IN_FILE), "{}").unwrap();
        // Held by an Oscar that cannot be seen from here: its process is
        // not in `/proc`, its lock is held.
        let unseen = left_in(&root, &format!("{dead}-00000000000000cc"));
        let holder = hold(&unseen);
        aged(&unseen);
        // Being made right now by another Oscar: under the name a folder
        // is made with, and no lock yet.
        let making = folder_in(&root, &format!("{MAKING}{dead}-00000000000000dd"));
        // Left like that long ago: its Oscar died while making it.
        let never_made = folder_in(&root, &format!("{MAKING}{dead}-00000000000000de"));
        aged(&never_made);
        // Like that for long, and its Oscar is still there (stopped for
        // a while): it holds the lock.
        let slow = left_in(&root, &format!("{MAKING}{dead}-00000000000000df"));
        let slow_holder = hold(&slow);
        aged(&slow);
        // Not a private folder at all.
        let other = folder_in(&root, "notes");
        let other_shape = folder_in(&root, &format!("{dead}-xyz"));
        aged(&other);
        aged(&other_shape);
        let file = root.join(format!("{dead}-00000000000000ee"));
        write_private(&file, "").unwrap();

        // Among the temporary files: what 0.1.33 left (no lock, and a
        // sign-in file) by a process that is gone, and a folder of a
        // 0.1.33 that still runs (no lock, and its process is there).
        let old = folder_in(&tmp, &format!("{DIR_PREFIX}{dead}-0123456789abcdef"));
        write_private(&old.join(SIGN_IN_FILE), "{}").unwrap();
        let old_running = folder_in(&tmp, &format!("{DIR_PREFIX}{me}-0123456789abcdef"));
        // Left by an Oscar whose number another process has by now
        // (this one, and process 1): the process is there, the lock is
        // free.
        let reused = left_in(&tmp, &format!("{DIR_PREFIX}{me}-00000000000000a1"));
        let reused_by_one = left_in(&tmp, &format!("{DIR_PREFIX}1-00000000000000a2"));
        // Held by an Oscar that cannot be seen from here (another
        // container with the same temporary files): no such process,
        // and its lock is held.
        let unseen_tmp = left_in(&tmp, &format!("{DIR_PREFIX}{dead}-00000000000000a3"));
        let tmp_holder = hold(&unseen_tmp);
        // Being made right now, and left in the making long ago.
        let making_tmp = folder_in(
            &tmp,
            &format!("{DIR_PREFIX}{MAKING}{dead}-00000000000000a4"),
        );
        let never_made_tmp = folder_in(
            &tmp,
            &format!("{DIR_PREFIX}{MAKING}{dead}-00000000000000a5"),
        );
        aged(&never_made_tmp);
        // A symbolic link with the name of a private folder, to a
        // folder with a free lock in it: someone else's doing.
        let linked_to = left_in(&base, "linked-to");
        let link = tmp.join(format!("{DIR_PREFIX}{dead}-00000000000000a6"));
        std::os::unix::fs::symlink(&linked_to, &link).unwrap();
        // Another program's.
        let theirs = folder_in(&tmp, "oscar-jail-1");

        // A conversation of this process, running.
        let live = PrivateDir::new_in(&root, &tmp).unwrap();
        aged(&live.files);
        // The next conversation starts: it sweeps.
        let next = PrivateDir::new_in(&root, &tmp).unwrap();

        for gone in [
            &left,
            &same_number,
            &no_lock,
            &never_made,
            &old,
            &reused,
            &reused_by_one,
            &never_made_tmp,
        ] {
            assert!(!gone.exists(), "left behind: {}", gone.display());
        }
        for kept in [
            &unseen,
            &making,
            &slow,
            &other,
            &other_shape,
            &file,
            &old_running,
            &unseen_tmp,
            &making_tmp,
            &linked_to.join(LOCK_FILE),
            &theirs,
            &live.files,
            &live.run,
            &next.files,
            &next.run,
        ] {
            assert!(kept.exists(), "swept: {}", kept.display());
        }
        assert!(link.symlink_metadata().is_ok(), "the link was removed");
        // Once its Oscar is gone (the lock is free), each of those goes
        // too, at once.
        drop((holder, slow_holder, tmp_holder));
        sweep_stale_files(&root);
        sweep_stale(&tmp);
        for gone in [&unseen, &slow, &unseen_tmp] {
            assert!(!gone.exists(), "left behind: {}", gone.display());
        }
        for kept in [&live.files, &live.run, &next.files, &next.run] {
            assert!(held(kept), "swept: {}", kept.display());
        }
    }

    /// The start of the program sweeps too, so what a killed Oscar left
    /// does not lie there until a Claude Code conversation starts: the
    /// folders in Oscar's home and the ones among the temporary files,
    /// each one whose lock nobody holds, however lately it was in use.
    /// It makes nothing, and deletes nothing through a symbolic link.
    #[test]
    fn the_start_of_the_program_sweeps_what_was_left_behind() {
        let _alone = alone();
        let base = oscar_testkit::TempDir::new("cc-private-start");
        let tmp = base.join("tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        let dead = u32::MAX - 7;
        let me = std::process::id();
        // A home with no `run` yet: nothing is made there.
        let fresh = private_root_in(&base.join("fresh"));
        sweep_left_behind(&fresh, &tmp);
        assert!(!base.join("fresh").exists());

        let root = private_root_in(&base.join("oscar"));
        // Killed this moment: its sign-in file is still there, its lock
        // is free.
        let killed = left_in(&root, &format!("{dead}-0123456789abcdef"));
        write_private(&killed.join(SIGN_IN_FILE), "{}").unwrap();
        // An Oscar that runs (it shares the home, and cannot be seen
        // from here): its lock is held.
        let running = left_in(&root, &format!("{dead}-00000000000000cc"));
        write_private(&running.join(SIGN_IN_FILE), "{}").unwrap();
        let holder = hold(&running);
        // A folder that Oscar is making right now.
        let making = folder_in(&root, &format!("{MAKING}{dead}-00000000000000dd"));
        // Among the temporary files: a folder of 0.1.33 whose process is
        // gone, one of a killed Oscar whose number this process has now,
        // one of an Oscar that runs, and another program's.
        let old = folder_in(&tmp, &format!("{DIR_PREFIX}{dead}-0123456789abcdef"));
        write_private(&old.join(SIGN_IN_FILE), "{}").unwrap();
        let reused = left_in(&tmp, &format!("{DIR_PREFIX}{me}-00000000000000a1"));
        let running_tmp = left_in(&tmp, &format!("{DIR_PREFIX}{dead}-00000000000000a2"));
        let tmp_holder = hold(&running_tmp);
        let theirs = folder_in(&tmp, "oscar-jail-1");
        sweep_left_behind(&root, &tmp);
        assert!(!killed.exists(), "the folder a killed Oscar left");
        assert!(
            !old.exists(),
            "the folder of 0.1.33 among the temporary files"
        );
        assert!(!reused.exists(), "kept for a process that is not its own");
        assert!(running.join(SIGN_IN_FILE).exists(), "a running Oscar's");
        assert!(running_tmp.exists(), "a running Oscar's");
        assert!(making.exists() && theirs.exists());
        // That Oscar is killed as well: the next start removes its
        // folders, with no wait.
        drop((holder, tmp_holder));
        sweep_left_behind(&root, &tmp);
        assert!(!running.exists() && !running_tmp.exists());

        // `run/claude-code` is a symbolic link to a folder of someone
        // else's making: nothing in it is deleted.
        let elsewhere = folder_in(&base, "elsewhere");
        let victim = left_in(&elsewhere, &format!("{dead}-00000000000000ee"));
        let linked = base.join("linked");
        std::fs::create_dir_all(linked.join("run")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, linked.join("run").join("claude-code")).unwrap();
        sweep_left_behind(&private_root_in(&linked), &tmp);
        assert!(victim.exists(), "swept through a symbolic link");
        // And the same with `run` itself a link.
        let linked_run = base.join("linked-run");
        std::fs::create_dir_all(&linked_run).unwrap();
        let target = folder_in(&base, "target");
        let victim_two = left_in(
            &target.join("claude-code"),
            &format!("{dead}-00000000000000ff"),
        );
        std::os::unix::fs::symlink(&target, linked_run.join("run")).unwrap();
        sweep_left_behind(&private_root_in(&linked_run), &tmp);
        assert!(victim_two.exists(), "swept through a symbolic link");
    }

    /// A conversation's folders are never taken for ones left behind
    /// while they are made: each has its lock held before it has its
    /// name. Another Oscar that shares the home and the temporary files
    /// sweeps them without rest (it knows none of the folders as its
    /// own, and waits for none), and every conversation still starts
    /// with its folders whole.
    #[test]
    fn a_folder_being_made_is_never_swept_by_another_oscar() {
        use std::sync::atomic::{AtomicBool, Ordering};
        /// Ends the other Oscar's sweeping, also when a check fails.
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let _alone = alone();
        let base = oscar_testkit::TempDir::new("cc-private-making");
        let root = private_root_in(&base.join("oscar"));
        let tmp = base.join("tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        let another = || {
            sweep_but(&root, "", Unlocked::LeftBehind, &[]);
            sweep_but(&tmp, DIR_PREFIX, Unlocked::ByItsProcess, &[]);
        };
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let _stop = Stop(&done);
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    another();
                }
            });
            for _ in 0..300 {
                let dir = PrivateDir::new_in(&root, &tmp).unwrap();
                for folder in [&dir.files, &dir.run] {
                    assert!(held(folder), "{}", folder.display());
                }
                write_private(&dir.files.join(SIGN_IN_FILE), "{}").unwrap();
                assert!(dir.files.join(SIGN_IN_FILE).exists());
            }
        });
        // And what those conversations may have left when they ended
        // under a sweep is gone after one more.
        another();
        assert_eq!(names_in(&root), [""; 0]);
    }

    /// `run` and `run/claude-code` may have been there before the first
    /// conversation: they are used only as folders of the user's own
    /// that nobody else may enter. A symbolic link in their place is
    /// refused, and nothing is made or written through it; so is a file
    /// there; a folder that is the user's own and merely open to others
    /// is closed; one of another user's is refused, and nothing is made
    /// in it. A refusal says where and why, and leaves Oscar's home as
    /// it was.
    #[test]
    fn the_folders_in_oscars_home_are_used_only_as_the_users_own_closed_folders() {
        use std::io::ErrorKind;
        use std::os::unix::fs::PermissionsExt;
        let _alone = alone();
        let base = oscar_testkit::TempDir::new("cc-private-owned");
        let tmp = base.join("tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        let count = |dir: &Path| std::fs::read_dir(dir).map_or(0, Iterator::count);
        let open = |dir: &Path| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        // A conversation in `home` is refused for what stands at `at`,
        // and says so: where, and why. Nothing is left for Claude Code
        // to run in.
        let refused = |home: &Path, at: &Path, why: &str, kind: ErrorKind| {
            let error = PrivateDir::new_in(&private_root_in(home), &tmp)
                .err()
                .unwrap_or_else(|| panic!("{} is no private folder", at.display()));
            let said = error.to_string();
            assert!(
                said.starts_with(&format!("{} {why}", at.display())),
                "{said}"
            );
            assert_eq!(error.kind(), kind, "{said}");
            assert_eq!(count(&tmp), 0, "a folder for Claude Code was left behind");
        };

        // A home with nothing in it, not there itself: each folder is
        // made, the user's own and closed, and the conversation starts.
        let home = base.join("new").join("home");
        let root = private_root_in(&home);
        let dir = PrivateDir::new_in(&root, &tmp).unwrap();
        for folder in [&home, &home.join("run"), &root, &dir.files] {
            assert_eq!(mode(folder), 0o700, "{}", folder.display());
        }
        drop(dir);

        // `run/claude-code` is a symbolic link to a folder that is open
        // to everyone: refused, and nothing is put in what it leads to.
        // `run`, open to others, is not closed for a conversation that
        // does not start.
        let elsewhere = base.join("elsewhere");
        open(&elsewhere);
        let home = base.join("link");
        open(&home.join("run"));
        std::os::unix::fs::symlink(&elsewhere, home.join("run").join("claude-code")).unwrap();
        refused(
            &home,
            &home.join("run").join("claude-code"),
            "is a symbolic link:",
            ErrorKind::NotADirectory,
        );
        assert_eq!(count(&elsewhere), 0, "written through the link");
        assert_eq!(
            mode(&elsewhere),
            0o755,
            "the folder behind the link was changed"
        );
        assert_eq!(mode(&home.join("run")), 0o755, "changed, and then refused");

        // `run` itself is one: nothing is made in what it leads to, not
        // even an empty `claude-code`.
        let target = base.join("target");
        open(&target);
        let home = base.join("link-run");
        std::fs::create_dir_all(&home).unwrap();
        std::os::unix::fs::symlink(&target, home.join("run")).unwrap();
        refused(
            &home,
            &home.join("run"),
            "is a symbolic link:",
            ErrorKind::NotADirectory,
        );
        assert_eq!(mode(&target), 0o755);
        assert!(
            !target.join("claude-code").exists(),
            "made through the link"
        );
        assert_eq!(count(&target), 0, "written through the link");

        // A link to nothing: what it names is not made.
        let home = base.join("link-nowhere");
        std::fs::create_dir_all(&home).unwrap();
        std::os::unix::fs::symlink(base.join("nowhere"), home.join("run")).unwrap();
        refused(
            &home,
            &home.join("run"),
            "is a symbolic link:",
            ErrorKind::NotADirectory,
        );
        assert!(!base.join("nowhere").exists(), "made through the link");

        // A file where `run` is to be, and one where `run/claude-code`
        // is: refused, and left as they are.
        let home = base.join("file-run");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("run"), "mine").unwrap();
        refused(
            &home,
            &home.join("run"),
            "is not a folder:",
            ErrorKind::NotADirectory,
        );
        assert_eq!(std::fs::read_to_string(home.join("run")).unwrap(), "mine");
        let home = base.join("file-root");
        open(&home.join("run"));
        let root = private_root_in(&home);
        std::fs::write(&root, "mine").unwrap();
        refused(&home, &root, "is not a folder:", ErrorKind::NotADirectory);
        assert_eq!(std::fs::read_to_string(&root).unwrap(), "mine");
        assert_eq!(mode(&home.join("run")), 0o755, "changed, and then refused");

        // The user's own folders, open to others (made by hand, or with
        // another umask): closed, and used.
        let home = base.join("lax");
        let root = private_root_in(&home);
        open(&home.join("run"));
        open(&root);
        let dir = PrivateDir::new_in(&root, &tmp).unwrap();
        for folder in [&home.join("run"), &root, &dir.files] {
            assert_eq!(mode(folder), 0o700, "{}", folder.display());
        }
        drop(dir);

        // What the system refuses is said with the place too. Oscar's
        // home is a link to nothing, and a path through a file.
        let home = base.join("home-nowhere");
        std::os::unix::fs::symlink(base.join("no-home"), &home).unwrap();
        let failed = PrivateDir::new_in(&private_root_in(&home), &tmp)
            .err()
            .expect("there is no such home");
        assert_eq!(failed.kind(), ErrorKind::AlreadyExists, "{failed}");
        assert!(
            failed
                .to_string()
                .starts_with(&format!("could not make the folder {}: ", home.display())),
            "{failed}"
        );
        assert!(!base.join("no-home").exists(), "made through the link");
        assert_eq!(count(&tmp), 0);
        let home = base.join("file-run").join("run").join("home");
        let failed = PrivateDir::new_in(&private_root_in(&home), &tmp)
            .err()
            .expect("a file is no home");
        assert_eq!(failed.kind(), ErrorKind::NotADirectory, "{failed}");
        assert!(
            failed.to_string().starts_with(&format!(
                "could not look at {}: ",
                home.join("run").display()
            )),
            "{failed}"
        );
        assert_eq!(count(&tmp), 0);

        // Another user's folder: refused, with nothing made in it. Only
        // root can give a folder away to make one; any other user is
        // refused that, and what a folder of another user's is taken
        // for is checked by itself
        // (`only_a_folder_of_the_users_own_is_a_place_for_private_files`).
        // `run` is another user's (Oscar run as root in a user's home):
        // no `claude-code` of root's is left in it.
        let home = base.join("their-run");
        let run = home.join("run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        if std::os::unix::fs::chown(&run, Some(54321), None).is_ok() {
            refused(
                &home,
                &run,
                "is owned by another user (uid 54321; Oscar runs as uid ",
                ErrorKind::PermissionDenied,
            );
            assert_eq!(count(&run), 0, "a folder was left in it");
        }
        // `run/claude-code` is.
        let home = base.join("theirs");
        let root = private_root_in(&home);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        if std::os::unix::fs::chown(&root, Some(54321), None).is_ok() {
            refused(
                &home,
                &root,
                "is owned by another user (uid 54321; Oscar runs as uid ",
                ErrorKind::PermissionDenied,
            );
            assert_eq!(count(&root), 0, "a folder was left in it");
        }
    }

    /// What stands in the place of `run` or `run/claude-code` is used
    /// only when it is a folder of the user Oscar runs as: not a
    /// symbolic link (whoever made it), not a file, and not a folder of
    /// another user's, be that the user's for an Oscar run as root or
    /// root's for the user. Each refusal has its reason.
    #[test]
    fn only_a_folder_of_the_users_own_is_a_place_for_private_files() {
        use std::io::ErrorKind;
        use std::os::unix::fs::MetadataExt;
        // A folder of the user's own, closed or open (an open one is
        // closed before it is used), for a user and for root.
        for (mode, us) in [(0o040700, 1000), (0o040755, 1000), (0o040700, 0)] {
            assert_eq!(unfit(mode, us, us), None, "{mode:o} of {us}");
        }
        for (mode, open) in [
            (0o040700, false),
            (0o040500, false),
            (0o040755, true),
            (0o040750, true),
            (0o040701, true),
            (0o040770, true),
        ] {
            assert_eq!(open_to_others(mode), open, "{mode:o}");
        }
        // Another user's: the user's when Oscar runs as root, root's
        // when the user runs it, another user's. Closed to others or
        // not.
        for (owner, us) in [(1000, 0), (0, 1000), (1001, 1000)] {
            for mode in [0o040700, 0o040777] {
                assert_eq!(
                    unfit(mode, owner, us),
                    Some((
                        ErrorKind::PermissionDenied,
                        format!("is owned by another user (uid {owner}; Oscar runs as uid {us})")
                    ))
                );
            }
        }
        // A symbolic link, the user's own or not.
        for owner in [1000, 0] {
            assert_eq!(
                unfit(0o120777, owner, 1000),
                Some((ErrorKind::NotADirectory, "is a symbolic link".to_string()))
            );
        }
        // A file, a socket, a pipe, a device.
        for mode in [0o100600, 0o140600, 0o010600, 0o020600, 0o060600] {
            assert_eq!(
                unfit(mode, 1000, 1000),
                Some((ErrorKind::NotADirectory, "is not a folder".to_string())),
                "{mode:o}"
            );
        }
        // And what the system says of real ones, which is what is
        // looked at: a folder, a file, a link to that folder.
        let base = oscar_testkit::TempDir::new("cc-private-unfit");
        let folder = base.join("folder");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(base.join("file"), "").unwrap();
        std::os::unix::fs::symlink(&folder, base.join("link")).unwrap();
        let why = |name: &str, other: u32| {
            let meta = std::fs::symlink_metadata(base.join(name)).unwrap();
            unfit(meta.mode(), meta.uid(), meta.uid() + other).map(|(_, why)| why)
        };
        assert_eq!(why("folder", 0), None);
        assert!(why("folder", 1).is_some_and(|why| why.starts_with("is owned by another user")));
        assert_eq!(why("file", 0).as_deref(), Some("is not a folder"));
        assert_eq!(why("link", 0).as_deref(), Some("is a symbolic link"));
    }

    /// Whether a folder was left behind is for its lock to say, and for
    /// nothing else: not the process it is named after, and not how
    /// lately it changed. A folder whose lock file cannot be opened is
    /// not taken for one that was left behind; one with no lock file is
    /// in Oscar's home (half removed), and among the temporary files is
    /// a folder of 0.1.33, which goes by its process.
    #[test]
    fn a_lock_file_that_cannot_be_opened_is_not_a_folder_left_behind() {
        let _alone = alone();
        let base = oscar_testkit::TempDir::new("cc-private-lock");
        let dead = u32::MAX - 7;
        let me = std::process::id();
        let both = [Unlocked::LeftBehind, Unlocked::ByItsProcess];
        // No lock file at all, a moment ago: left behind in Oscar's
        // home; among the temporary files, when its process is gone.
        let none = folder_in(&base, "none");
        assert!(abandoned(&none, dead, Unlocked::LeftBehind));
        assert!(abandoned(&none, me, Unlocked::LeftBehind));
        assert_eq!(abandoned(&none, dead, Unlocked::ByItsProcess), gone(dead));
        assert!(!abandoned(&none, me, Unlocked::ByItsProcess));
        // Something that cannot be opened as one stands in its place.
        let odd = folder_in(&base, "odd");
        std::fs::create_dir(odd.join(LOCK_FILE)).unwrap();
        // A lock nobody holds: left behind, whoever has its number now.
        let free = left_in(&base, "free");
        // A lock that is held: in use, though no such process is seen.
        let used = left_in(&base, "used");
        let holder = hold(&used);
        aged(&used);
        // A link to that free lock where the lock file is to be: not
        // followed, and no word on the folder.
        let linked = folder_in(&base, "linked");
        std::os::unix::fs::symlink(free.join(LOCK_FILE), linked.join(LOCK_FILE)).unwrap();
        for unlocked in both {
            for pid in [dead, me, 1] {
                assert!(
                    !abandoned(&odd, pid, unlocked),
                    "an unreadable lock is no free lock"
                );
                assert!(!abandoned(&linked, pid, unlocked), "a link is no lock");
                assert!(abandoned(&free, pid, unlocked), "a free lock, for {pid}");
                assert!(!abandoned(&used, pid, unlocked), "a held lock, for {pid}");
            }
        }
        drop(holder);
        assert!(abandoned(&used, dead, Unlocked::ByItsProcess));
    }

    /// Where the system lists no processes (no `/proc`), none is taken
    /// to be gone: another Oscar's folders among the temporary files are
    /// not deleted on the word of a file that is never there.
    #[test]
    fn without_a_process_list_no_process_is_taken_to_be_gone() {
        let base = oscar_testkit::TempDir::new("cc-private-proc");
        let dead = u32::MAX - 7;
        // No list at all, and an empty one.
        assert!(!gone_in(&base.join("missing"), dead));
        assert!(!gone_in(&base, dead));
        // A list that has this process and not that one.
        std::fs::create_dir_all(base.join("self")).unwrap();
        std::fs::create_dir_all(base.join("77")).unwrap();
        assert!(gone_in(&base, dead));
        assert!(!gone_in(&base, 77));
        assert!(!gone_in(&base, std::process::id()));
        // The real one, where there is one.
        if Path::new("/proc/self").exists() {
            assert!(gone(dead));
            assert!(!gone(std::process::id()));
        }
    }

    /// While the sign-in settings are on disk, the approval gate takes
    /// them for the credential file they are: the file tools do not read
    /// or write them, and a shell command that reads them is refused
    /// (`oscar-approval`'s `secret_stores` test). It knows the file by
    /// the names this module gives the folders and the file, in Oscar's
    /// home and (for what 0.1.33 left) among the temporary files.
    #[test]
    fn the_sign_in_file_is_a_credential_file_to_the_approval_gate() {
        let _alone = alone();
        let base = oscar_testkit::TempDir::new("cc-private-gate");
        let dir = private(&base);
        let guard = oscar_core::PathGuard::for_home(base.join("user"))
            .with_oscar_home(base.join("oscar"))
            .with_temp_dir(base.join("tmp"));
        let sign_in = dir.files.join(SIGN_IN_FILE);
        let refusal = guard.read_block(&sign_in);
        assert!(refusal.is_some(), "{} is read", sign_in.display());
        assert!(guard.write_block(&sign_in).is_some());
        assert!(guard.secret_store(&sign_in).is_some());
        // What else the folder holds (the system prompt, the MCP settings,
        // the lock) is Oscar's own as well: no tool reads or writes what
        // a running conversation works from, and none of it elsewhere.
        for name in ["mcp.json", "system.md", LOCK_FILE] {
            let file = dir.files.join(name);
            assert!(guard.read_block(&file).is_some(), "{}", file.display());
            assert!(guard.write_block(&file).is_some(), "{}", file.display());
        }
        assert!(guard.write_block(&dir.files).is_some());
        assert!(
            guard
                .read_block(&base.join("oscar").join("run").join("notes.txt"))
                .is_none()
        );
        assert!(guard.read_block(&dir.run.join("mcp.json")).is_none());
        // A folder of 0.1.33 among the temporary files had the file too.
        let old = dir.run.join(SIGN_IN_FILE);
        assert!(guard.read_block(&old).is_some(), "{}", old.display());
        assert!(guard.secret_store(&old).is_some());
    }

    /// Every provider Claude Code can be switched to works under Oscar:
    /// Claude Platform on AWS and on Google Cloud and a cloud gateway pass
    /// like Bedrock, Vertex AI and Foundry do, each with its cloud's own
    /// credentials and only while its switch is on; from the environment
    /// and from the settings' `env` block.
    #[test]
    fn claude_platform_on_a_cloud_and_a_gateway_pass_like_the_other_providers() {
        let all = [
            ("AWS_REGION", "us-east-1"),
            ("AWS_PROFILE", "work"),
            ("AWS_SECRET_ACCESS_KEY", "aws-secret"),
            ("ANTHROPIC_AWS_WORKSPACE_ID", "wrkspc_aws"),
            ("ANTHROPIC_AWS_API_KEY", "aws-platform-key"),
            ("GOOGLE_APPLICATION_CREDENTIALS", "/sa.json"),
            ("GOOGLE_CLOUD_PROJECT", "proj"),
            ("gcloud_project", "proj"),
            ("GCE_METADATA_HOST", "metadata.internal"),
            ("CLOUDSDK_CONFIG", "/gcloud"),
            ("ANTHROPIC_GOOGLE_CLOUD_PROJECT", "proj"),
            ("ANTHROPIC_GOOGLE_CLOUD_LOCATION", "global"),
            ("ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID", "wrkspc_gcp"),
            ("AZURE_CLIENT_SECRET", "az-secret"),
            ("GOOGLE_API_KEY", "gemini-key"),
            ("OPENAI_API_KEY", "sk-openai"),
        ];
        // Claude Code's own `ANTHROPIC_*` names pass whatever is switched.
        const OWN: [&str; 5] = [
            "ANTHROPIC_AWS_API_KEY",
            "ANTHROPIC_AWS_WORKSPACE_ID",
            "ANTHROPIC_GOOGLE_CLOUD_LOCATION",
            "ANTHROPIC_GOOGLE_CLOUD_PROJECT",
            "ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID",
        ];
        let with = |switches: &[&str]| {
            let mut vars = env(&all);
            vars.extend(switches.iter().map(|s| ((*s).into(), "1".into())));
            let mut passed = names(&child_env(vars));
            passed.retain(|n| !OWN.contains(&n.as_str()));
            passed
        };
        assert_eq!(with(&[]), [] as [&str; 0]);
        assert_eq!(
            with(&[
                "CLAUDE_CODE_USE_ANTHROPIC_AWS",
                "CLAUDE_CODE_SKIP_ANTHROPIC_AWS_AUTH"
            ]),
            [
                "AWS_PROFILE",
                "AWS_REGION",
                "AWS_SECRET_ACCESS_KEY",
                "CLAUDE_CODE_SKIP_ANTHROPIC_AWS_AUTH",
                "CLAUDE_CODE_USE_ANTHROPIC_AWS",
            ]
        );
        assert_eq!(
            with(&[
                "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
                "CLAUDE_CODE_SKIP_ANTHROPIC_GOOGLE_CLOUD_AUTH"
            ]),
            [
                "CLAUDE_CODE_SKIP_ANTHROPIC_GOOGLE_CLOUD_AUTH",
                "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
                "CLOUDSDK_CONFIG",
                "GCE_METADATA_HOST",
                "GOOGLE_APPLICATION_CREDENTIALS",
                "GOOGLE_CLOUD_PROJECT",
                "gcloud_project",
            ]
        );
        // A gateway needs no cloud's credentials: its switch, and the
        // address and token that are Claude Code's own names anyway.
        assert_eq!(
            with(&["CLAUDE_CODE_USE_GATEWAY"]),
            ["CLAUDE_CODE_USE_GATEWAY"]
        );
        let gateway = [
            ("CLAUDE_CODE_USE_GATEWAY", "1"),
            ("ANTHROPIC_BASE_URL", "https://gateway.example"),
            ("ANTHROPIC_AUTH_TOKEN", "gateway-token"),
        ];
        assert_eq!(
            names(&child_env(env(&gateway))),
            [
                "ANTHROPIC_AUTH_TOKEN",
                "ANTHROPIC_BASE_URL",
                "CLAUDE_CODE_USE_GATEWAY"
            ]
        );

        // Which one signs Claude Code in, in its own order: the gateway,
        // Bedrock, Foundry, Claude Platform on AWS, on Google Cloud,
        // Mantle, Vertex AI.
        let of = |pairs: &[(&str, &str)]| SignIn::of(env(pairs));
        assert_eq!(of(&gateway), SignIn::Gateway(ENV));
        // Without its address and token Claude Code ignores the switch.
        assert_eq!(
            of(&[
                ("CLAUDE_CODE_USE_GATEWAY", "1"),
                ("ANTHROPIC_AUTH_TOKEN", "t")
            ]),
            SignIn::AuthToken(ENV)
        );
        assert_eq!(
            of(&[("CLAUDE_CODE_USE_GATEWAY", "1")]),
            SignIn::Subscription
        );
        let order = [
            ("CLAUDE_CODE_USE_BEDROCK", SignIn::Bedrock(ENV)),
            ("CLAUDE_CODE_USE_FOUNDRY", SignIn::Foundry(ENV)),
            ("CLAUDE_CODE_USE_ANTHROPIC_AWS", SignIn::AnthropicAws(ENV)),
            (
                "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
                SignIn::AnthropicGoogleCloud(ENV),
            ),
            ("CLAUDE_CODE_USE_MANTLE", SignIn::Mantle(ENV)),
            ("CLAUDE_CODE_USE_VERTEX", SignIn::Vertex(ENV)),
        ];
        for first in 0..order.len() {
            let on: Vec<(&str, &str)> = order[first..].iter().map(|(s, _)| (*s, "1")).collect();
            assert_eq!(of(&on), order[first].1, "{on:?}");
            let mut behind_gateway = gateway.to_vec();
            behind_gateway.extend(on);
            assert_eq!(of(&behind_gateway), SignIn::Gateway(ENV));
        }
        for (_, sign_in) in order {
            assert!(!sign_in.is_subscription());
            assert!(sign_in.words().contains(sign_in.variable().unwrap()));
            assert!(
                sign_in
                    .undo()
                    .unwrap()
                    .starts_with("unset CLAUDE_CODE_USE_")
            );
        }
        assert_eq!(
            SignIn::AnthropicAws(ENV).words(),
            "Claude Platform on AWS (CLAUDE_CODE_USE_ANTHROPIC_AWS in the environment)"
        );
        assert!(!SignIn::Gateway(ENV).words().contains("gateway-token"));

        // From the settings' `env` block: the switch there lets the
        // cloud's credentials through from the block and the environment.
        let settings = SignInSettings::parse(
            r#"{"env": {
                "CLAUDE_CODE_USE_ANTHROPIC_AWS": "1",
                "ANTHROPIC_AWS_WORKSPACE_ID": "wrkspc_aws",
                "AWS_REGION": "eu-west-1",
                "GOOGLE_CLOUD_PROJECT": "not-switched-on"
            }}"#,
        );
        assert_eq!(
            SignIn::of_with(env(&[]), &settings),
            SignIn::AnthropicAws(Origin::Settings)
        );
        assert_eq!(
            keys(&settings.for_claude(&[]).unwrap()["env"]),
            [
                "ANTHROPIC_AWS_WORKSPACE_ID",
                "AWS_REGION",
                "CLAUDE_CODE_USE_ANTHROPIC_AWS"
            ]
        );
        assert_eq!(
            names(&child_env_with(
                env(&[("AWS_PROFILE", "work"), ("GOOGLE_CLOUD_PROJECT", "p")]),
                &settings
            )),
            ["AWS_PROFILE"]
        );
        let settings = SignInSettings::parse(
            r#"{"env": {
                "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD": true,
                "GOOGLE_CLOUD_PROJECT": "proj",
                "AWS_REGION": "not-switched-on"
            }}"#,
        );
        assert_eq!(
            SignIn::of_with(env(&[]), &settings),
            SignIn::AnthropicGoogleCloud(Origin::Settings)
        );
        assert_eq!(
            keys(&settings.for_claude(&[]).unwrap()["env"]),
            [
                "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
                "GOOGLE_CLOUD_PROJECT"
            ]
        );
        let settings = SignInSettings::parse(
            r#"{"env": {
                "CLAUDE_CODE_USE_GATEWAY": "1",
                "ANTHROPIC_BASE_URL": "https://gateway.example",
                "ANTHROPIC_AUTH_TOKEN": "gateway-token"
            }}"#,
        );
        assert_eq!(
            SignIn::of_with(env(&[]), &settings),
            SignIn::Gateway(Origin::Settings)
        );
        assert_eq!(
            SignIn::Gateway(Origin::Settings).undo().unwrap(),
            "remove CLAUDE_CODE_USE_GATEWAY from Claude Code's settings.json"
        );
        // The token is one of the sign-in's secrets, masked in errors.
        assert!(settings.secrets(&[]).iter().any(|s| s == "gateway-token"));
    }

    /// A token or key handed over on an inherited file descriptor, an
    /// organisation's own OAuth address and client, an Anthropic profile
    /// and workload identity federation: all Claude Code's own, so their
    /// variables pass, and each is named where Claude Code would pick it.
    #[test]
    fn descriptors_org_oauth_profiles_and_federation_are_claude_codes_sign_in_too() {
        let passed = names(&child_env(env(&[
            ("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR", "9"),
            ("CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR", "8"),
            ("CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR", "7"),
            ("CLAUDE_CODE_CUSTOM_OAUTH_URL", "https://login.example"),
            ("CLAUDE_CODE_OAUTH_CLIENT_ID", "client-id"),
            ("CLAUDE_CODE_FEDERATION_CACHE_DIR", "/cache"),
            ("ANTHROPIC_FEDERATION_RULE_ID", "fdrl_x"),
            ("ANTHROPIC_ORGANIZATION_ID", "org-x"),
            ("ANTHROPIC_IDENTITY_TOKEN_FILE", "/var/run/token"),
            ("ANTHROPIC_PROFILE", "work"),
            ("ANTHROPIC_CONFIG_DIR", "/cfg"),
            // A credential a host application manages: not passed (there
            // is no such host under Oscar).
            ("CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST", "1"),
            ("CLAUDE_CODE_HOST_AUTH_ENV_VAR", "X"),
            ("CLAUDE_CODE_HOST_CREDS_FILE", "/creds"),
        ])));
        assert_eq!(
            passed,
            [
                "ANTHROPIC_CONFIG_DIR",
                "ANTHROPIC_FEDERATION_RULE_ID",
                "ANTHROPIC_IDENTITY_TOKEN_FILE",
                "ANTHROPIC_ORGANIZATION_ID",
                "ANTHROPIC_PROFILE",
                "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
                "CLAUDE_CODE_CUSTOM_OAUTH_URL",
                "CLAUDE_CODE_FEDERATION_CACHE_DIR",
                "CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR",
                "CLAUDE_CODE_OAUTH_CLIENT_ID",
                "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
            ]
        );

        let of = |pairs: &[(&str, &str)]| SignIn::of(env(pairs));
        // A subscription token on a descriptor: still the subscription.
        let token = of(&[("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR", "9")]);
        assert_eq!(token, SignIn::SubscriptionTokenDescriptor(ENV));
        assert!(token.is_subscription());
        assert!(
            token
                .words()
                .contains("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR"),
            "{}",
            token.words()
        );
        // Not a descriptor's number: Claude Code ignores it.
        assert_eq!(
            of(&[("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR", "nine")]),
            SignIn::Subscription
        );
        // The token itself in the environment comes first; so does a key,
        // on a descriptor too, and a key in the environment before that.
        assert_eq!(
            of(&[
                ("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR", "9"),
                ("CLAUDE_CODE_OAUTH_TOKEN", "t")
            ]),
            SignIn::SubscriptionToken(ENV)
        );
        let key = of(&[
            ("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR", "9"),
            ("CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR", "8"),
        ]);
        assert_eq!(key, SignIn::ApiKeyDescriptor(ENV));
        assert!(!key.is_subscription());
        assert_eq!(
            of(&[
                ("CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR", "8"),
                ("ANTHROPIC_API_KEY", "k")
            ]),
            SignIn::ApiKey(ENV)
        );
        // A gateway's token may come on a descriptor instead of
        // `ANTHROPIC_AUTH_TOKEN`: the switch counts with either.
        assert_eq!(
            of(&[
                ("CLAUDE_CODE_USE_GATEWAY", "1"),
                ("ANTHROPIC_BASE_URL", "https://gateway.example"),
                ("CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR", "7"),
            ]),
            SignIn::Gateway(ENV)
        );
        assert_eq!(
            of(&[
                ("CLAUDE_CODE_USE_GATEWAY", "1"),
                ("CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR", "7"),
            ]),
            SignIn::Subscription,
            "no address"
        );
        // An organisation's own OAuth address is still Claude Code's
        // `/login`.
        assert_eq!(
            of(&[
                ("CLAUDE_CODE_CUSTOM_OAUTH_URL", "https://login.example"),
                ("CLAUDE_CODE_OAUTH_CLIENT_ID", "client-id")
            ]),
            SignIn::Subscription
        );

        // Workload identity federation: the rule and the organisation
        // together, after every token and key, before `/login`.
        let federation = [
            ("ANTHROPIC_FEDERATION_RULE_ID", "fdrl_x"),
            ("ANTHROPIC_ORGANIZATION_ID", "org-x"),
            ("ANTHROPIC_IDENTITY_TOKEN_FILE", "/var/run/token"),
        ];
        let signed = of(&federation);
        assert_eq!(signed, SignIn::Federation(ENV));
        assert!(!signed.is_subscription());
        assert_eq!(
            signed.words(),
            "workload identity federation (ANTHROPIC_FEDERATION_RULE_ID and \
             ANTHROPIC_ORGANIZATION_ID in the environment)"
        );
        assert_eq!(of(&federation[..1]), SignIn::Subscription, "the rule alone");
        for (first, sign_in) in [
            (("ANTHROPIC_AUTH_TOKEN", "t"), SignIn::AuthToken(ENV)),
            (("ANTHROPIC_API_KEY", "k"), SignIn::ApiKey(ENV)),
            (
                ("CLAUDE_CODE_OAUTH_TOKEN", "t"),
                SignIn::SubscriptionToken(ENV),
            ),
            (
                ("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR", "9"),
                SignIn::SubscriptionTokenDescriptor(ENV),
            ),
            (("CLAUDE_CODE_USE_VERTEX", "1"), SignIn::Vertex(ENV)),
        ] {
            let mut with = federation.to_vec();
            with.push(first);
            assert_eq!(of(&with), sign_in, "{first:?}");
        }
        let helper = SignInSettings::parse(r#"{"apiKeyHelper": "get-key"}"#);
        assert_eq!(
            SignIn::of_with(env(&federation), &helper),
            SignIn::KeyHelper
        );
        // From the settings' `env` block too.
        let settings = SignInSettings::parse(
            r#"{"env": {"ANTHROPIC_FEDERATION_RULE_ID": "fdrl_x", "ANTHROPIC_ORGANIZATION_ID": "org-x"}}"#,
        );
        assert_eq!(
            SignIn::of_with(env(&[]), &settings),
            SignIn::Federation(Origin::Settings)
        );

        // A profile named with `ANTHROPIC_PROFILE` signs in when its
        // configuration says how; named and not signing in, Claude Code
        // goes to its `/login`, not to the federation variables.
        let dir = oscar_testkit::TempDir::new("cc-anthropic-profile");
        let configs = dir.join("configs");
        std::fs::create_dir_all(&configs).unwrap();
        std::fs::create_dir_all(dir.join("credentials")).unwrap();
        std::fs::write(
            configs.join("ci.json"),
            r#"{"organization_id": "org-x", "authentication": {"type": "oidc_federation", "federation_rule_id": "fdrl_x"}}"#,
        )
        .unwrap();
        std::fs::write(
            configs.join("me.json"),
            r#"{"authentication": {"type": "user_oauth"}}"#,
        )
        .unwrap();
        std::fs::write(
            configs.join("odd.json"),
            r#"{"authentication": {"type": "x"}}"#,
        )
        .unwrap();
        let config_dir = dir.display().to_string();
        let profile = |name: &str, more: &[(&str, &str)]| {
            let mut vars = vec![
                ("ANTHROPIC_CONFIG_DIR", config_dir.as_str()),
                ("ANTHROPIC_PROFILE", name),
            ];
            vars.extend_from_slice(more);
            of(&vars)
        };
        assert_eq!(profile("ci", &[]), SignIn::Profile(ENV));
        assert_eq!(profile("ci", &federation), SignIn::Profile(ENV));
        assert_eq!(
            SignIn::Profile(ENV).words(),
            "an Anthropic profile (ANTHROPIC_PROFILE in the environment)"
        );
        // Signed in with `ant auth login`: only once credentials are
        // saved for it (their size is looked at, never their text).
        assert_eq!(profile("me", &[]), SignIn::Subscription);
        std::fs::write(dir.join("credentials").join("me.json"), "{}").unwrap();
        assert_eq!(profile("me", &[]), SignIn::Profile(ENV));
        for none in ["missing", "odd"] {
            assert_eq!(profile(none, &[]), SignIn::Subscription, "{none}");
            assert_eq!(profile(none, &federation), SignIn::Subscription, "{none}");
        }
        assert_eq!(
            profile("ci", &[("ANTHROPIC_API_KEY", "k")]),
            SignIn::ApiKey(ENV)
        );
        // Found in `XDG_CONFIG_HOME` and the home folder as well.
        let home = oscar_testkit::TempDir::new("cc-anthropic-profile-home");
        let in_home = home.join(".config").join("anthropic").join("configs");
        std::fs::create_dir_all(&in_home).unwrap();
        std::fs::copy(configs.join("ci.json"), in_home.join("ci.json")).unwrap();
        let home_dir = home.display().to_string();
        let xdg = home.join(".config").display().to_string();
        assert_eq!(
            of(&[("HOME", home_dir.as_str()), ("ANTHROPIC_PROFILE", "ci")]),
            SignIn::Profile(ENV)
        );
        assert_eq!(
            of(&[
                ("HOME", "/nowhere"),
                ("XDG_CONFIG_HOME", xdg.as_str()),
                ("ANTHROPIC_PROFILE", "ci")
            ]),
            SignIn::Profile(ENV)
        );
    }

    /// A sign-in descriptor is closed to the programs Oscar starts
    /// (close-on-exec), and listed so that `claude` alone gets it back;
    /// anything else is left as it was.
    #[test]
    fn a_sign_in_descriptor_is_marked_close_on_exec_and_nothing_else_is() {
        use rustix::io::{FdFlags, fcntl_getfd, fcntl_setfd};
        use std::os::fd::AsRawFd;
        let dir = oscar_testkit::TempDir::new("cc-shield");
        let open = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, "token").unwrap();
            let file = std::fs::File::open(path).unwrap();
            // As inherited from a launcher: not close-on-exec.
            fcntl_setfd(&file, FdFlags::empty()).unwrap();
            file
        };
        let (token, other) = (open("token"), open("other"));
        let closed = {
            let gone = open("gone");
            gone.as_raw_fd()
        };
        // What a stale variable would name once Oscar has opened
        // descriptors of its own: an async runtime's (an epoll, an
        // eventfd), a folder, a device. None is a token's.
        let epoll =
            rustix::event::epoll::create(rustix::event::epoll::CreateFlags::empty()).unwrap();
        let eventfd = rustix::event::eventfd(0, rustix::event::EventfdFlags::empty()).unwrap();
        let folder = std::fs::File::open(&*dir).unwrap();
        let device = std::fs::File::open("/dev/null").unwrap();
        let not_tokens = [
            epoll.as_raw_fd(),
            eventfd.as_raw_fd(),
            folder.as_raw_fd(),
            device.as_raw_fd(),
        ];
        for fd in [folder.as_raw_fd(), device.as_raw_fd()] {
            assert!(close_on_exec(fd, false));
        }
        // What a launcher does hand a token over on: a pipe, a socket.
        let (pipe, _writer) = rustix::pipe::pipe().unwrap();
        let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        fcntl_setfd(&socket, FdFlags::empty()).unwrap();
        let number = token.as_raw_fd().to_string();
        let mut numbers: Vec<String> = vec![
            number.clone(),
            format!(" {number} "),
            "0".into(),
            "2".into(),
            "-1".into(),
            "nine".into(),
            String::new(),
            closed.to_string(),
            pipe.as_raw_fd().to_string(),
            socket.as_raw_fd().to_string(),
        ];
        numbers.extend(not_tokens.iter().map(|fd| fd.to_string()));
        let numbers: Vec<&str> = numbers.iter().map(String::as_str).collect();
        shield(&numbers);
        assert!(fcntl_getfd(&token).unwrap().contains(FdFlags::CLOEXEC));
        assert!(fcntl_getfd(&pipe).unwrap().contains(FdFlags::CLOEXEC));
        assert!(fcntl_getfd(&socket).unwrap().contains(FdFlags::CLOEXEC));
        assert!(!fcntl_getfd(&other).unwrap().contains(FdFlags::CLOEXEC));
        for (fd, what) in [(&epoll, "an epoll"), (&eventfd, "an eventfd")] {
            assert!(
                !fcntl_getfd(fd).unwrap().contains(FdFlags::CLOEXEC),
                "{what} was taken for a token's descriptor"
            );
        }
        for fd in [&folder, &device] {
            assert!(!fcntl_getfd(fd).unwrap().contains(FdFlags::CLOEXEC));
        }
        for fd in not_tokens {
            assert!(!shielded().contains(&fd), "would be handed to claude: {fd}");
        }
        for stdio in [std::io::stdin().as_raw_fd(), std::io::stderr().as_raw_fd()] {
            assert!(!shielded().contains(&stdio));
        }
        let listed = shielded().clone();
        assert_eq!(
            listed.iter().filter(|fd| **fd == token.as_raw_fd()).count(),
            1,
            "once: {listed:?}"
        );
        assert!(!listed.contains(&other.as_raw_fd()));
        // Still open and unread: Oscar only flags it.
        assert_eq!(std::io::read_to_string(&token).unwrap(), "token");
        let ours = [token.as_raw_fd(), pipe.as_raw_fd(), socket.as_raw_fd()];
        shielded().retain(|fd| !ours.contains(fd));
    }

    /// A sign-in is kept with a session by name: every kind reads back as
    /// itself, and a name holds no value.
    #[test]
    fn a_sign_ins_name_reads_back_as_the_same_sign_in() {
        let mut all = vec![SignIn::Subscription, SignIn::KeyHelper];
        for origin in [Origin::Environment, Origin::Settings] {
            all.extend([
                SignIn::SubscriptionToken(origin),
                SignIn::ApiKey(origin),
                SignIn::AuthToken(origin),
                SignIn::Bedrock(origin),
                SignIn::Vertex(origin),
                SignIn::Foundry(origin),
                SignIn::Mantle(origin),
                SignIn::AnthropicAws(origin),
                SignIn::AnthropicGoogleCloud(origin),
                SignIn::Gateway(origin),
                SignIn::ApiKeyDescriptor(origin),
                SignIn::SubscriptionTokenDescriptor(origin),
                SignIn::Profile(origin),
                SignIn::Federation(origin),
            ]);
        }
        let names: Vec<String> = all.iter().map(|s| s.name()).collect();
        for (sign_in, name) in all.iter().zip(&names) {
            assert_eq!(SignIn::named(name), Some(*sign_in), "{name}");
        }
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), all.len(), "{names:?}");
        assert_eq!(
            SignIn::ApiKey(Origin::Environment).name(),
            "api_key/environment"
        );
        assert_eq!(SignIn::Subscription.name(), "subscription");
        for unknown in [
            "",
            "api_key",
            "api_key/elsewhere",
            "subscription/settings",
            "x",
        ] {
            assert_eq!(SignIn::named(unknown), None, "{unknown}");
        }
        // What a start noted is given once, to whoever keeps it.
        note_sign_in_used("s-test-sign-in", SignIn::Bedrock(Origin::Settings));
        assert_eq!(
            take_sign_in_used("s-test-sign-in"),
            Some(SignIn::Bedrock(Origin::Settings))
        );
        assert_eq!(take_sign_in_used("s-test-sign-in"), None);
    }

    #[test]
    fn usage_counts_every_input_token() {
        let u = step_usage(&json!({
            "input_tokens": 2, "cache_creation_input_tokens": 100,
            "cache_read_input_tokens": 1000, "output_tokens": 7
        }));
        assert_eq!(u.prompt_tokens, 1102);
        assert_eq!(u.cached_tokens, 1000);
        assert_eq!(u.cache_write_tokens, 100);
        assert_eq!(u.completion_tokens, 7);
    }
}
