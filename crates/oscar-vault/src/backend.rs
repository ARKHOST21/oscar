//! Optional external password managers, through the user's own CLI tools.
//! Read-only: Oscar lists logins and resolves one secret at a time; it never
//! signs in, unlocks, writes, or installs anything.
//!
//! - 1Password (`op`): logins with website URLs are listed
//!   (`op item list --categories Login --format json`); a password comes
//!   from `op read op://<vault>/<item>/password`, a code from
//!   `op item get <item> --otp`. The user's `op` session or
//!   `OP_SERVICE_ACCOUNT_TOKEN` is used as is.
//! - Bitwarden (`bw`): logins with URIs are listed (`bw list items`); a
//!   password comes from `bw get password <id>`, a code from
//!   `bw get totp <id>`. The vault must be unlocked (`BW_SESSION`).
//! - Bitwarden Secrets Manager (`bws`): no list; a login saved with
//!   `--from bws:<secret id>` keeps its site binding locally and its
//!   password comes from `bws secret get <id>` (see [`crate::reference`],
//!   which also resolves `bws://<id>` API keys). `bws` authenticates with
//!   `BWS_ACCESS_TOKEN`, passed to its runs only.
//! - A command: prints the secret for a reference, given as its last
//!   argument (`pass show`, `secret-tool lookup …`, a script). It has no
//!   list: a login saved with `--from cmd:<reference>` is bound to its site
//!   in the local vault and only its password comes from the command.
//!
//! Each run has a 20-second limit, gets no stdin, and never sees
//! `OSCAR_VAULT_PASSPHRASE`. A command's stderr is discarded (it may carry
//! secrets); for `op` and `bw` its first line is reported, redacted.
//!
//! With `vault_op` / `vault_bw` unset, an `op` or `bw` found on `PATH` is
//! *detected* but not used: on a terminal, Oscar offers once to unlock it
//! ([`Vault::unlock`]) with the master password typed hidden. The session
//! key that comes back is kept in this process's memory only (passed to
//! later runs in the child's environment) and never written anywhere.

use crate::error::VaultError;
use crate::item::{BackendKind, NewLogin, SecretRef};
use crate::origin::{Binding, Origin};
use crate::store::Store;
use crate::wallet::{Address, AddressMeta, Card, CardMeta, NewAddress, NewCard};
use oscar_core::Secret;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use zeroize::Zeroizing;

const RUN_LIMIT: Duration = Duration::from_secs(20);

/// A session key from an unlock, and the variable it travels in.
#[derive(Clone)]
pub struct SessionKey {
    pub var: String,
    pub key: Secret,
}

impl std::fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SessionKey({}=***)", self.var)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OnePasswordConfig {
    /// `op`, or a path to it.
    pub program: String,
    /// `--account` (shorthand, sign-in address or id).
    pub account: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitwardenConfig {
    pub program: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandConfig {
    /// Program and arguments; the reference is appended as the last one.
    pub argv: Vec<String>,
}

/// Names read from the environment, credentials.env or config.toml.
pub const CONFIG_KEYS: &[&str] = &[
    "OSCAR_VAULT_PASSPHRASE",
    "OSCAR_VAULT_OP",
    "OSCAR_VAULT_OP_ACCOUNT",
    "OSCAR_VAULT_BW",
    "OSCAR_VAULT_BWS",
    "OSCAR_VAULT_COMMAND",
];

/// Where the vault lives and which backends are on.
#[derive(Debug)]
pub struct VaultConfig {
    /// `$OSCAR_HOME/vault`.
    pub dir: PathBuf,
    pub passphrase: Option<Secret>,
    pub onepassword: Option<OnePasswordConfig>,
    pub bitwarden: Option<BitwardenConfig>,
    pub command: Option<CommandConfig>,
    /// Bitwarden Secrets Manager is set up: `vault_bws` is on (or a path),
    /// or `BWS_ACCESS_TOKEN` is in Oscar's settings.
    pub bws: bool,
    /// The programs (and the `bws` access token) that read `bws:` and
    /// other references.
    pub programs: crate::reference::Programs,
    /// `op` found on PATH while `vault_op` is unset: offered for unlocking.
    pub detected_op: Option<OnePasswordConfig>,
    /// `bw` found on PATH while `vault_bw` is unset.
    pub detected_bw: Option<BitwardenConfig>,
    /// Settings that could not be used (for `oscar doctor`).
    pub problems: Vec<String>,
}

/// A program on the lookup's `PATH` (the process's when it has none).
fn on_path(get: &dyn Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let path = get("PATH").or_else(|| std::env::var("PATH").ok())?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| {
            std::fs::metadata(p)
                .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        })
        .map(|p| p.display().to_string())
}

/// `on`/`true` → the default program; `off`/empty → off; else a path.
fn switch(value: Option<String>, program: &str) -> Option<String> {
    let value = value?.trim().to_string();
    match value.to_ascii_lowercase().as_str() {
        "" | "off" | "false" | "no" | "0" => None,
        "on" | "true" | "yes" | "1" | "auto" => Some(program.to_string()),
        _ => Some(value),
    }
}

/// Split a command line into words: whitespace separates, single quotes
/// are literal, double quotes allow `\"` and `\\`. No shell is involved.
pub fn split_command(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return Err("unterminated ' in the command".into()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c @ ('"' | '\\')) => word.push(c),
                            Some(c) => {
                                word.push('\\');
                                word.push(c);
                            }
                            None => return Err("unterminated \" in the command".into()),
                        },
                        Some(c) => word.push(c),
                        None => return Err("unterminated \" in the command".into()),
                    }
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

impl VaultConfig {
    /// `get` looks a name up (the CLI: environment, then credentials.env,
    /// then config.toml). See [`CONFIG_KEYS`].
    pub fn from_lookup(home: &Path, get: &dyn Fn(&str) -> Option<String>) -> Self {
        let mut problems = Vec::new();
        let command = match get("OSCAR_VAULT_COMMAND").filter(|c| !c.trim().is_empty()) {
            None => None,
            Some(line) => match split_command(&line) {
                Ok(argv) if !argv.is_empty() => Some(CommandConfig { argv }),
                Ok(_) => None,
                Err(e) => {
                    problems.push(format!("vault_command: {e}"));
                    None
                }
            },
        };
        let account = get("OSCAR_VAULT_OP_ACCOUNT").filter(|a| !a.trim().is_empty());
        let unset = |name: &str| get(name).is_none_or(|v| v.trim().is_empty());
        Self {
            dir: home.join("vault"),
            passphrase: get("OSCAR_VAULT_PASSPHRASE")
                .filter(|p| !p.is_empty())
                .map(Secret::new),
            onepassword: switch(get("OSCAR_VAULT_OP"), "op").map(|program| OnePasswordConfig {
                program,
                account: account.clone(),
            }),
            bitwarden: switch(get("OSCAR_VAULT_BW"), "bw")
                .map(|program| BitwardenConfig { program }),
            command,
            bws: switch(get("OSCAR_VAULT_BWS"), "bws").is_some() || !unset("BWS_ACCESS_TOKEN"),
            programs: crate::reference::Programs::from_lookup(get),
            detected_op: unset("OSCAR_VAULT_OP")
                .then(|| on_path(get, "op"))
                .flatten()
                .map(|program| OnePasswordConfig { program, account }),
            detected_bw: unset("OSCAR_VAULT_BW")
                .then(|| on_path(get, "bw"))
                .flatten()
                .map(|program| BitwardenConfig { program }),
            problems,
        }
    }

    /// The local vault only, no backends (tests, simple callers).
    pub fn local(dir: impl Into<PathBuf>, passphrase: Option<Secret>) -> Self {
        Self {
            dir: dir.into(),
            passphrase,
            onepassword: None,
            bitwarden: None,
            command: None,
            bws: false,
            programs: crate::reference::Programs::default(),
            detected_op: None,
            detected_bw: None,
            problems: Vec::new(),
        }
    }

    pub fn backends(&self) -> Vec<BackendKind> {
        let mut out = Vec::new();
        if self.onepassword.is_some() {
            out.push(BackendKind::OnePassword);
        }
        if self.bitwarden.is_some() {
            out.push(BackendKind::Bitwarden);
        }
        if self.bws {
            out.push(BackendKind::BitwardenSecrets);
        }
        if self.command.is_some() {
            out.push(BackendKind::Command);
        }
        out
    }
}

/// Where a listed login comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Local,
    /// Saved locally, password from an external manager.
    Linked(BackendKind),
    /// Listed from the manager itself.
    External(BackendKind),
}

impl Source {
    pub fn describe(self) -> String {
        match self {
            Self::Local => "local".into(),
            Self::Linked(kind) => format!("local, password from {}", kind.display()),
            Self::External(kind) => kind.display().to_string(),
        }
    }
}

/// Whether a code can be generated for the login.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TwoFactor {
    Saved,
    /// 1Password does not say in its list.
    Unknown,
    None,
}

/// A login without its secrets: what the model may see.
#[derive(Clone, Debug)]
pub struct LoginMeta {
    pub handle: String,
    pub bindings: Vec<Binding>,
    pub username: String,
    pub source: Source,
    pub two_factor: TwoFactor,
    /// The item's title in an external manager.
    pub label: Option<String>,
}

impl LoginMeta {
    pub fn binding_for(&self, page: &Origin) -> Option<&Binding> {
        self.bindings.iter().find(|b| b.allows(page))
    }

    pub fn sites(&self) -> Vec<String> {
        self.bindings.iter().map(Binding::describe).collect()
    }
}

/// Logins from every source, and what could not be read.
#[derive(Debug, Default)]
pub struct Listing {
    pub logins: Vec<LoginMeta>,
    pub problems: Vec<String>,
}

/// The vault as the browser tool and the CLI use it.
pub struct Vault {
    store: Arc<Store>,
    /// Configured, or unlocked in this process (with its session key).
    onepassword: std::sync::Mutex<Option<(OnePasswordConfig, Option<SessionKey>)>>,
    bitwarden: std::sync::Mutex<Option<(BitwardenConfig, Option<SessionKey>)>>,
    command: Option<CommandConfig>,
    /// Who reads `bws:` passwords.
    programs: crate::reference::Programs,
    detected_op: Option<OnePasswordConfig>,
    detected_bw: Option<BitwardenConfig>,
    /// The unlock was offered already (it is offered once).
    offered: std::sync::atomic::AtomicBool,
}

fn local_meta(login: &crate::item::Login) -> LoginMeta {
    LoginMeta {
        handle: login.handle.clone(),
        bindings: vec![login.binding.clone()],
        username: login.username.clone(),
        source: match &login.linked {
            Some(r) => Source::Linked(r.backend),
            None => Source::Local,
        },
        two_factor: if login.totp.is_some() {
            TwoFactor::Saved
        } else {
            TwoFactor::None
        },
        label: None,
    }
}

impl Vault {
    pub fn new(cfg: VaultConfig) -> Self {
        Self {
            store: Arc::new(Store::new(cfg.dir, cfg.passphrase)),
            onepassword: std::sync::Mutex::new(cfg.onepassword.map(|c| (c, None))),
            bitwarden: std::sync::Mutex::new(cfg.bitwarden.map(|c| (c, None))),
            command: cfg.command,
            programs: cfg.programs,
            detected_op: cfg.detected_op,
            detected_bw: cfg.detected_bw,
            offered: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    fn active_op(&self) -> Option<(OnePasswordConfig, Option<SessionKey>)> {
        self.onepassword.lock().ok().and_then(|o| o.clone())
    }

    fn active_bw(&self) -> Option<(BitwardenConfig, Option<SessionKey>)> {
        self.bitwarden.lock().ok().and_then(|b| b.clone())
    }

    pub fn has_backend(&self) -> bool {
        self.active_op().is_some() || self.active_bw().is_some() || self.command.is_some()
    }

    /// Password managers found on PATH but not in use yet (not configured,
    /// not unlocked).
    pub fn detected(&self) -> Vec<BackendKind> {
        let mut out = Vec::new();
        if self.detected_op.is_some() && self.active_op().is_none() {
            out.push(BackendKind::OnePassword);
        }
        if self.detected_bw.is_some() && self.active_bw().is_none() {
            out.push(BackendKind::Bitwarden);
        }
        out
    }

    /// The managers to offer unlocking, the first time this is asked (it
    /// is offered once per vault); empty afterwards or when none.
    pub fn offer_unlock(&self) -> Vec<BackendKind> {
        let detected = self.detected();
        if detected.is_empty() || self.offered.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Vec::new();
        }
        detected
    }

    /// Unlock a detected manager with its master password: the session key
    /// it returns is kept in memory for this process and used for every
    /// later call; it is never written anywhere.
    pub async fn unlock(&self, kind: BackendKind, master: &Secret) -> Result<(), VaultError> {
        match kind {
            BackendKind::Bitwarden => {
                let bw = self
                    .detected_bw
                    .clone()
                    .ok_or_else(|| VaultError::Backend {
                        backend: "Bitwarden",
                        message: "bw was not found".into(),
                    })?;
                let key = bw_unlock(&bw, master).await?;
                if let Ok(mut slot) = self.bitwarden.lock() {
                    *slot = Some((
                        bw,
                        Some(SessionKey {
                            var: "BW_SESSION".into(),
                            key,
                        }),
                    ));
                }
                Ok(())
            }
            BackendKind::OnePassword => {
                let op = self
                    .detected_op
                    .clone()
                    .ok_or_else(|| VaultError::Backend {
                        backend: "1Password",
                        message: "op was not found".into(),
                    })?;
                let session = op_signin(&op, master).await?;
                if let Ok(mut slot) = self.onepassword.lock() {
                    *slot = Some((op, Some(session)));
                }
                Ok(())
            }
            BackendKind::Command => Err(VaultError::Invalid(
                "a secret command is not unlocked".into(),
            )),
            BackendKind::BitwardenSecrets => Err(VaultError::Invalid(
                "Bitwarden Secrets Manager is not unlocked: bws uses its access token \
                 (BWS_ACCESS_TOKEN)"
                    .into(),
            )),
        }
    }

    /// Worth offering the browser tool: a local vault exists or a backend
    /// is configured (a detected one counts where it can be unlocked: see
    /// [`Self::detected`]).
    pub fn usable(&self) -> bool {
        self.store.exists() || self.has_backend()
    }

    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Store) -> Result<T, VaultError> + Send + 'static,
    ) -> Result<T, VaultError> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || f(&store))
            .await
            .map_err(|e| VaultError::Io(format!("vault task failed: {e}")))?
    }

    /// Every login, without secrets.
    pub async fn list(&self) -> Listing {
        let mut out = Listing::default();
        if self.store.exists() {
            match self
                .blocking(|s| Ok(s.load()?.logins.iter().map(local_meta).collect::<Vec<_>>()))
                .await
            {
                Ok(logins) => out.logins.extend(logins),
                Err(e) => out.problems.push(format!("local vault: {e}")),
            }
        }
        if let Some((op, session)) = &self.active_op() {
            match op_list(op, session).await {
                Ok(logins) => out.logins.extend(logins.into_iter().map(|i| i.meta)),
                Err(e) => out.problems.push(e.to_string()),
            }
        }
        if let Some((bw, session)) = &self.active_bw() {
            match bw_list(bw, session).await {
                Ok(logins) => out.logins.extend(logins),
                Err(e) => out.problems.push(e.to_string()),
            }
        }
        out
    }

    /// One login's metadata.
    pub async fn get(&self, handle: &str) -> Result<LoginMeta, VaultError> {
        if let Some(id) = handle.strip_prefix("op:") {
            let (op, session) = self.op()?;
            return op_list(&op, &session)
                .await?
                .into_iter()
                .find(|i| i.id == id)
                .map(|i| i.meta)
                .ok_or_else(|| VaultError::NotFound(handle.to_string()));
        }
        if let Some(id) = handle.strip_prefix("bw:") {
            let (bw, session) = self.bw()?;
            return bw_list(&bw, &session)
                .await?
                .into_iter()
                .find(|m| m.handle.strip_prefix("bw:") == Some(id))
                .ok_or_else(|| VaultError::NotFound(handle.to_string()));
        }
        let wanted = handle.to_string();
        self.blocking(move |s| {
            s.load()?
                .get(&wanted)
                .map(local_meta)
                .ok_or(VaultError::NotFound(wanted.clone()))
        })
        .await
    }

    fn op(&self) -> Result<(OnePasswordConfig, Option<SessionKey>), VaultError> {
        self.active_op().ok_or_else(|| VaultError::Backend {
            backend: "1Password",
            message: "not configured (set vault_op = \"on\")".into(),
        })
    }

    fn bw(&self) -> Result<(BitwardenConfig, Option<SessionKey>), VaultError> {
        self.active_bw().ok_or_else(|| VaultError::Backend {
            backend: "Bitwarden",
            message: "not configured (set vault_bw = \"on\")".into(),
        })
    }

    /// The password, resolved locally or from the login's manager.
    pub async fn password(&self, handle: &str) -> Result<Secret, VaultError> {
        if let Some(id) = handle.strip_prefix("op:") {
            let (op, session) = self.op()?;
            let item = op_list(&op, &session)
                .await?
                .into_iter()
                .find(|i| i.id == id)
                .ok_or_else(|| VaultError::NotFound(handle.to_string()))?;
            let reference = format!("op://{}/{}/password", item.vault, item.id);
            return op_read(&op, &session, &reference).await;
        }
        if let Some(id) = handle.strip_prefix("bw:") {
            let (bw, session) = self.bw()?;
            return bw_get(&bw, &session, "password", id).await;
        }
        let wanted = handle.to_string();
        let (password, linked) = self
            .blocking(move |s| {
                let contents = s.load()?;
                let login = contents
                    .get(&wanted)
                    .ok_or(VaultError::NotFound(wanted.clone()))?;
                Ok((login.password.clone(), login.linked.clone()))
            })
            .await?;
        match linked {
            None => Ok(password),
            Some(SecretRef {
                backend: BackendKind::OnePassword,
                reference,
            }) => {
                let (op, session) = self.op()?;
                op_read(&op, &session, &reference).await
            }
            Some(SecretRef {
                backend: BackendKind::Bitwarden,
                reference,
            }) => {
                let (bw, session) = self.bw()?;
                bw_get(&bw, &session, "password", &reference).await
            }
            Some(SecretRef {
                backend: BackendKind::BitwardenSecrets,
                reference,
            }) => bws_secret(&self.programs, reference).await,
            Some(SecretRef {
                backend: BackendKind::Command,
                reference,
            }) => {
                let command = self.command.as_ref().ok_or_else(|| VaultError::Backend {
                    backend: "command",
                    message: "the login's password comes from a command, but vault_command is \
                              not set"
                        .into(),
                })?;
                command_secret(command, &reference).await
            }
        }
    }

    /// The current one-time code for the login.
    pub async fn code(&self, handle: &str) -> Result<Secret, VaultError> {
        let code = if let Some(id) = handle.strip_prefix("op:") {
            let (op, session) = self.op()?;
            let item = op_list(&op, &session)
                .await?
                .into_iter()
                .find(|i| i.id == id)
                .ok_or_else(|| VaultError::NotFound(handle.to_string()))?;
            op_otp(&op, &session, &item.vault, &item.id).await?
        } else if let Some(id) = handle.strip_prefix("bw:") {
            let (bw, session) = self.bw()?;
            bw_get(&bw, &session, "totp", id).await?
        } else {
            let wanted = handle.to_string();
            self.blocking(move |s| {
                let contents = s.load()?;
                let login = contents
                    .get(&wanted)
                    .ok_or(VaultError::NotFound(wanted.clone()))?;
                let totp = login.totp.as_ref().ok_or_else(|| {
                    VaultError::Invalid(format!(
                        "login '{wanted}' has no authenticator key; save one with `oscar vault \
                         add … --totp <key>`"
                    ))
                })?;
                Ok(totp.now().0)
            })
            .await?
        };
        let code_text = code.expose();
        if !(4..=10).contains(&code_text.len()) || !code_text.chars().all(|c| c.is_ascii_digit()) {
            return Err(VaultError::Invalid(
                "the password manager did not return a one-time code for this login".into(),
            ));
        }
        Ok(code)
    }

    /// Save a login in the local vault.
    pub async fn save(&self, new: NewLogin) -> Result<LoginMeta, VaultError> {
        self.blocking(move |s| s.modify(move |c| c.add(new).map(local_meta)))
            .await
    }

    /// Save a payment card in the local vault.
    pub async fn save_card(&self, new: NewCard) -> Result<CardMeta, VaultError> {
        self.blocking(move |s| s.modify(move |c| c.add_card(new).map(Card::meta)))
            .await
    }

    /// Save an address in the local vault.
    pub async fn save_address(&self, new: NewAddress) -> Result<AddressMeta, VaultError> {
        self.blocking(move |s| s.modify(move |c| c.add_address(new).map(Address::meta)))
            .await
    }

    /// Saved cards and addresses, without secrets; empty when there is no
    /// local vault.
    pub async fn wallet(&self) -> Result<(Vec<CardMeta>, Vec<AddressMeta>), VaultError> {
        if !self.store.exists() {
            return Ok((Vec::new(), Vec::new()));
        }
        self.blocking(|s| {
            let contents = s.load()?;
            Ok((
                contents.cards.iter().map(Card::meta).collect(),
                contents.addresses.iter().map(Address::meta).collect(),
            ))
        })
        .await
    }

    /// One card, with its number and security code, for filling a form.
    pub async fn card(&self, handle: &str) -> Result<Card, VaultError> {
        let wanted = handle.to_string();
        self.blocking(move |s| {
            let mut contents = s.load()?;
            let at = contents
                .cards
                .iter()
                .position(|c| c.handle == wanted)
                .ok_or(VaultError::NotFound(wanted.clone()))?;
            Ok(contents.cards.remove(at))
        })
        .await
    }

    /// One address, for filling a form.
    pub async fn address(&self, handle: &str) -> Result<Address, VaultError> {
        let wanted = handle.to_string();
        self.blocking(move |s| {
            s.load()?
                .address(&wanted)
                .cloned()
                .ok_or(VaultError::NotFound(wanted.clone()))
        })
        .await
    }
}

// ---- running the CLIs ----

fn first_line_redacted(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect::<String>();
    oscar_core::redact(&line)
}

/// Run `program args…`; stdout on success. `name` labels errors;
/// `report_stderr` passes the first stderr line on.
async fn run(
    name: &'static str,
    program: &str,
    args: &[&str],
    report_stderr: bool,
) -> Result<Zeroizing<Vec<u8>>, VaultError> {
    run_with(name, program, args, report_stderr, &[], None).await
}

/// [`run`] with variables for the child (a session key, a password for an
/// unlock) and text on its stdin.
async fn run_with(
    name: &'static str,
    program: &str,
    args: &[&str],
    report_stderr: bool,
    env: &[(&str, &Secret)],
    input: Option<&Secret>,
) -> Result<Zeroizing<Vec<u8>>, VaultError> {
    use tokio::io::AsyncWriteExt;
    let fail = |message: String| VaultError::Backend {
        backend: name,
        message,
    };
    let mut command = tokio::process::Command::new(program);
    for (var, value) in env {
        command.env(var, value.expose());
    }
    let mut child = command
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(if report_stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .env_remove("OSCAR_VAULT_PASSPHRASE")
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                fail(format!(
                    "`{program}` was not found; install it or set its path"
                ))
            } else {
                fail(format!("`{program}` could not be started: {e}"))
            }
        })?;
    if let (Some(text), Some(mut pipe)) = (input, child.stdin.take()) {
        let mut line = Zeroizing::new(text.expose().as_bytes().to_vec());
        line.push(b'\n');
        let _ = pipe.write_all(&line).await;
        drop(pipe);
    }
    let output = tokio::time::timeout(RUN_LIMIT, child.wait_with_output())
        .await
        .map_err(|_| {
            fail(format!(
                "`{program}` did not answer within {}s (is it waiting to be unlocked?)",
                RUN_LIMIT.as_secs()
            ))
        })?
        .map_err(|e| fail(format!("`{program}` failed: {e}")))?;
    let stdout = Zeroizing::new(output.stdout);
    if !output.status.success() {
        let why = if report_stderr {
            first_line_redacted(&output.stderr)
        } else {
            String::new()
        };
        let status = output
            .status
            .code()
            .map(|c| format!("exit status {c}"))
            .unwrap_or_else(|| "killed by a signal".into());
        return Err(fail(if why.is_empty() {
            format!("`{program}` failed ({status})")
        } else {
            format!("`{program}` failed ({status}): {why}")
        }));
    }
    Ok(stdout)
}

/// stdout as a secret, without its trailing newline.
fn into_secret(name: &'static str, mut stdout: Zeroizing<Vec<u8>>) -> Result<Secret, VaultError> {
    while stdout.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
        stdout.pop();
    }
    let bytes = std::mem::take(&mut *stdout);
    let text = String::from_utf8(bytes).map_err(|e| {
        let mut bytes = e.into_bytes();
        zeroize::Zeroize::zeroize(&mut bytes);
        VaultError::Backend {
            backend: name,
            message: "the secret is not valid UTF-8".into(),
        }
    })?;
    let secret = Secret::new(text);
    if secret.is_empty() {
        return Err(VaultError::Backend {
            backend: name,
            message: "returned an empty secret".into(),
        });
    }
    Ok(secret)
}

// ---- 1Password ----

#[derive(Deserialize)]
struct OpItem {
    id: String,
    #[serde(default)]
    title: String,
    vault: Option<OpVault>,
    #[serde(default)]
    urls: Vec<OpUrl>,
    #[serde(default)]
    additional_information: Option<String>,
}

#[derive(Deserialize)]
struct OpVault {
    id: String,
}

#[derive(Deserialize)]
struct OpUrl {
    #[serde(default)]
    href: String,
}

struct OpListed {
    id: String,
    vault: String,
    meta: LoginMeta,
}

fn op_args<'a>(op: &'a OnePasswordConfig, mut args: Vec<&'a str>) -> Vec<&'a str> {
    if let Some(account) = &op.account {
        args.push("--account");
        args.push(account);
    }
    args
}

/// Exact origins from site URLs; http only for loopback, as for local
/// logins. Scheme-less entries are taken as https.
fn bindings_from(urls: impl IntoIterator<Item = String>) -> Vec<Binding> {
    let mut out: Vec<Binding> = Vec::new();
    for url in urls {
        if let Ok(origin) = Origin::parse(&url) {
            let binding = Binding::exact(origin);
            if !out.contains(&binding) {
                out.push(binding);
            }
        }
    }
    out
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The session variable for a run, when the manager was unlocked here.
fn session_env(session: &Option<SessionKey>) -> Vec<(&str, &Secret)> {
    session.iter().map(|s| (s.var.as_str(), &s.key)).collect()
}

/// `op signin` with the master password on stdin; its output names the
/// session variable (`export OP_SESSION_<account>="<key>"`).
async fn op_signin(op: &OnePasswordConfig, master: &Secret) -> Result<SessionKey, VaultError> {
    let args = op_args(op, vec!["signin"]);
    let out = run_with("1Password", &op.program, &args, true, &[], Some(master)).await?;
    let text = Zeroizing::new(String::from_utf8_lossy(&out).to_string());
    let parsed = text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("export ")?;
        let (var, value) = rest.split_once('=')?;
        let value = value.trim().trim_matches('"');
        let ok_var = var.starts_with("OP_SESSION_")
            && var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        (ok_var && !value.is_empty() && !value.chars().any(char::is_control))
            .then(|| (var.to_string(), Secret::new(value)))
    });
    match parsed {
        Some((var, key)) => Ok(SessionKey { var, key }),
        None => Err(VaultError::Backend {
            backend: "1Password",
            message: "`op signin` gave no session (with the 1Password app's CLI integration, \
                      unlock the app instead)"
                .into(),
        }),
    }
}

async fn op_list(
    op: &OnePasswordConfig,
    session: &Option<SessionKey>,
) -> Result<Vec<OpListed>, VaultError> {
    let args = op_args(
        op,
        vec!["item", "list", "--categories", "Login", "--format", "json"],
    );
    let stdout = run_with(
        "1Password",
        &op.program,
        &args,
        true,
        &session_env(session),
        None,
    )
    .await?;
    let items: Vec<OpItem> = serde_json::from_slice(&stdout).map_err(|_| VaultError::Backend {
        backend: "1Password",
        message: "`op item list` did not return the expected JSON".into(),
    })?;
    Ok(items
        .into_iter()
        .filter(|i| valid_id(&i.id))
        .filter_map(|i| {
            let vault = i
                .vault
                .as_ref()
                .map(|v| v.id.clone())
                .filter(|v| valid_id(v))?;
            let bindings = bindings_from(i.urls.into_iter().map(|u| u.href));
            (!bindings.is_empty()).then(|| OpListed {
                meta: LoginMeta {
                    handle: format!("op:{}", i.id),
                    bindings,
                    username: i.additional_information.unwrap_or_default(),
                    source: Source::External(BackendKind::OnePassword),
                    two_factor: TwoFactor::Unknown,
                    label: Some(i.title).filter(|t| !t.is_empty()),
                },
                id: i.id,
                vault,
            })
        })
        .collect())
}

async fn op_read(
    op: &OnePasswordConfig,
    session: &Option<SessionKey>,
    reference: &str,
) -> Result<Secret, VaultError> {
    let args = op_args(op, vec!["read", reference]);
    into_secret(
        "1Password",
        run_with(
            "1Password",
            &op.program,
            &args,
            true,
            &session_env(session),
            None,
        )
        .await?,
    )
}

async fn op_otp(
    op: &OnePasswordConfig,
    session: &Option<SessionKey>,
    vault: &str,
    item: &str,
) -> Result<Secret, VaultError> {
    let args = op_args(op, vec!["item", "get", item, "--vault", vault, "--otp"]);
    into_secret(
        "1Password",
        run_with(
            "1Password",
            &op.program,
            &args,
            true,
            &session_env(session),
            None,
        )
        .await?,
    )
}

// ---- Bitwarden ----

#[derive(Deserialize)]
struct BwItem {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    kind: u8,
    login: Option<BwLogin>,
}

#[derive(Deserialize)]
struct BwLogin {
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    uris: Option<Vec<BwUri>>,
    #[serde(default)]
    totp: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct BwUri {
    #[serde(default)]
    uri: Option<String>,
    #[serde(rename = "match", default)]
    match_type: Option<u8>,
}

/// `bw unlock --raw`, the master password passed in a variable of the
/// child's own (`--passwordenv`): the session key.
async fn bw_unlock(bw: &BitwardenConfig, master: &Secret) -> Result<Secret, VaultError> {
    let out = run_with(
        "Bitwarden",
        &bw.program,
        &[
            "unlock",
            "--raw",
            "--nointeraction",
            "--passwordenv",
            "OSCAR_VAULT_UNLOCK",
        ],
        true,
        &[("OSCAR_VAULT_UNLOCK", master)],
        None,
    )
    .await?;
    into_secret("Bitwarden", out)
}

async fn bw_list(
    bw: &BitwardenConfig,
    session: &Option<SessionKey>,
) -> Result<Vec<LoginMeta>, VaultError> {
    // The list carries every password; it is parsed into metadata only and
    // the buffer is wiped.
    let stdout = run_with(
        "Bitwarden",
        &bw.program,
        &["list", "items", "--nointeraction"],
        true,
        &session_env(session),
        None,
    )
    .await?;
    let items: Vec<BwItem> = serde_json::from_slice(&stdout).map_err(|_| VaultError::Backend {
        backend: "Bitwarden",
        message: "`bw list items` did not return the expected JSON (is the vault unlocked? \
                  export BW_SESSION)"
            .into(),
    })?;
    Ok(items
        .into_iter()
        .filter(|i| i.kind == 1 && valid_id(&i.id))
        .filter_map(|i| {
            let login = i.login?;
            // Regular-expression (4) and "never" (5) URIs name no origin.
            let urls = login
                .uris
                .unwrap_or_default()
                .into_iter()
                .filter(|u| !matches!(u.match_type, Some(4) | Some(5)))
                .filter_map(|u| u.uri);
            let bindings = bindings_from(urls);
            (!bindings.is_empty()).then(|| LoginMeta {
                handle: format!("bw:{}", i.id),
                bindings,
                username: login.username.unwrap_or_default(),
                source: Source::External(BackendKind::Bitwarden),
                two_factor: if login.totp.is_some() {
                    TwoFactor::Saved
                } else {
                    TwoFactor::None
                },
                label: Some(i.name).filter(|n| !n.is_empty()),
            })
        })
        .collect())
}

async fn bw_get(
    bw: &BitwardenConfig,
    session: &Option<SessionKey>,
    what: &str,
    id: &str,
) -> Result<Secret, VaultError> {
    into_secret(
        "Bitwarden",
        run_with(
            "Bitwarden",
            &bw.program,
            &["get", what, id, "--nointeraction"],
            true,
            &session_env(session),
            None,
        )
        .await?,
    )
}

// ---- Bitwarden Secrets Manager ----

/// A `bws` secret's value, through the reference resolver (its time limit,
/// no input, stderr discarded, failures in fixed words).
async fn bws_secret(
    programs: &crate::reference::Programs,
    id: String,
) -> Result<Secret, VaultError> {
    const NAME: &str = "Bitwarden Secrets Manager";
    let programs = programs.clone();
    tokio::task::spawn_blocking(move || {
        crate::reference::resolve(
            &crate::reference::Reference::BitwardenSecrets(id),
            &programs,
        )
    })
    .await
    .map_err(|e| VaultError::Io(format!("{NAME} task failed: {e}")))?
    .map_err(|why| VaultError::Backend {
        backend: NAME,
        message: why
            .strip_prefix(NAME)
            .map(|rest| rest.trim_start_matches(':').trim().to_string())
            .unwrap_or(why),
    })
}

// ---- command ----

async fn command_secret(command: &CommandConfig, reference: &str) -> Result<Secret, VaultError> {
    let (program, rest) = command
        .argv
        .split_first()
        .ok_or_else(|| VaultError::Backend {
            backend: "command",
            message: "vault_command is empty".into(),
        })?;
    let mut args: Vec<&str> = rest.iter().map(String::as_str).collect();
    args.push(reference);
    into_secret("command", run("command", program, &args, false).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_split_like_a_shell_without_one() {
        assert_eq!(
            split_command("pass show  'web/my site' \"a \\\"b\\\"\"").unwrap(),
            vec!["pass", "show", "web/my site", "a \"b\""]
        );
        assert!(split_command("echo 'open").is_err());
        assert!(split_command("").unwrap().is_empty());
    }

    #[test]
    fn config_switches() {
        let get = |name: &str| match name {
            "OSCAR_VAULT_OP" => Some("on".to_string()),
            "OSCAR_VAULT_BW" => Some("/opt/bw/bw".to_string()),
            "OSCAR_VAULT_COMMAND" => Some("helper --flag".to_string()),
            _ => None,
        };
        let cfg = VaultConfig::from_lookup(Path::new("/h"), &get);
        assert_eq!(cfg.dir, Path::new("/h/vault"));
        assert_eq!(cfg.onepassword.unwrap().program, "op");
        assert_eq!(cfg.bitwarden.unwrap().program, "/opt/bw/bw");
        assert_eq!(cfg.command.unwrap().argv, vec!["helper", "--flag"]);
        assert!(cfg.passphrase.is_none());
        let off = |name: &str| (name == "OSCAR_VAULT_OP").then(|| "off".to_string());
        assert!(
            VaultConfig::from_lookup(Path::new("/h"), &off)
                .onepassword
                .is_none()
        );
    }
}
