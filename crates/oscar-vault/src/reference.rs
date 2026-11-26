//! Secret-manager references in place of a value: an API key in
//! `credentials.env` (or the environment) written as
//!
//! - `op://<vault>/<item>/<field>`: read with the 1Password CLI
//!   (`op read`, with `--account` when `vault_op_account` is set);
//! - `bw://<item>/<field>`: read with the Bitwarden CLI (`bw get <field>
//!   <item>` for password, username, totp, notes and uri; any other field
//!   name is looked up among the item's custom fields);
//! - `bws://<secret id>`: read with the Bitwarden Secrets Manager CLI
//!   (`bws secret get <id> --output json`, the secret's `value`). `bws`
//!   authenticates with `BWS_ACCESS_TOKEN`: when Oscar's settings hold it
//!   (credentials.env), it is passed to that run's environment only.
//! - `cmd:<command>`: the command is run without a shell (split into
//!   words like `vault_command`), and its standard output is the value.
//! - `kp://<entry path>/<field>`: read from the KeePass database
//!   `vault_keepass_db` with KeePassXC's CLI (`keepassxc-cli show`): the
//!   last part is the field (password, username, url, notes, title, totp,
//!   or a custom attribute), the rest the entry's path. The database opens
//!   with `vault_keepass_key_file` and/or `OSCAR_KEEPASS_PASSWORD` (given on
//!   standard input, never the command line).
//!
//! The program paths come from the vault's settings (`vault_op`,
//! `vault_bw`, `vault_bws`, `vault_keepassxc`), defaulting to `op`, `bw`,
//! `bws` and `keepassxc-cli` on the `PATH`. Each run gets no standard input
//! (a KeePass password excepted), never sees `OSCAR_VAULT_PASSPHRASE`, and
//! is stopped after a time limit. Its standard error is only read to
//! recognise a common failure, told in fixed words; never shown (it may
//! name items). Failures never carry the reference or any output.

use crate::backend::split_command;
use oscar_core::Secret;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// How long one resolution may take (a locked manager waiting for a
/// fingerprint has that long).
pub const RESOLVE_LIMIT: Duration = Duration::from_secs(30);

/// A parsed reference.
#[derive(Clone, PartialEq, Eq)]
pub enum Reference {
    /// The whole `op://…` reference, passed to `op read` as is.
    OnePassword(String),
    Bitwarden {
        item: String,
        field: String,
    },
    /// A Bitwarden Secrets Manager secret, by its id.
    BitwardenSecrets(String),
    /// Program and arguments.
    Command(Vec<String>),
    /// A KeePass entry (its path in the database) and one of its fields.
    KeePass {
        entry: String,
        field: String,
    },
}

impl std::fmt::Debug for Reference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Item names can be telling: only the kind.
        write!(f, "Reference({})", self.name())
    }
}

impl Reference {
    /// The manager, as messages name it.
    pub fn name(&self) -> &'static str {
        match self {
            Self::OnePassword(_) => "1Password",
            Self::Bitwarden { .. } => "Bitwarden",
            Self::BitwardenSecrets(_) => "Bitwarden Secrets Manager",
            Self::Command(_) => "command",
            Self::KeePass { .. } => "KeePass",
        }
    }

    /// `None`: `value` is a plain value, not a reference. `Some(Err)`: it
    /// looks like one but cannot be used (the error names no part of it).
    pub fn parse(value: &str) -> Option<Result<Self, String>> {
        let value = value.trim();
        if let Some(rest) = value.strip_prefix("op://") {
            let parts: Vec<&str> = rest.split('/').collect();
            return Some(
                if parts.len() >= 3 && parts.iter().all(|p| !p.trim().is_empty()) {
                    Ok(Self::OnePassword(value.to_string()))
                } else {
                    Err("a 1Password reference has the form op://vault/item/field".into())
                },
            );
        }
        if let Some(rest) = value.strip_prefix("bws://") {
            let id = rest.trim();
            return Some(if valid_secret_id(id) {
                Ok(Self::BitwardenSecrets(id.to_string()))
            } else {
                Err("a Bitwarden Secrets Manager reference has the form bws://<secret id>".into())
            });
        }
        if let Some(rest) = value.strip_prefix("bw://") {
            return Some(match rest.split_once('/') {
                Some((item, field))
                    if !item.trim().is_empty()
                        && !field.trim().is_empty()
                        && !field.contains('/') =>
                {
                    Ok(Self::Bitwarden {
                        item: item.trim().to_string(),
                        field: field.trim().to_string(),
                    })
                }
                _ => Err("a Bitwarden reference has the form bw://item/field".into()),
            });
        }
        if let Some(rest) = value.strip_prefix("kp://") {
            // The field is the last part; an entry's path may have groups.
            return Some(match rest.rsplit_once('/') {
                Some((entry, field))
                    if !entry.trim().is_empty()
                        && !field.trim().is_empty()
                        && !entry.trim_start().starts_with('-') =>
                {
                    Ok(Self::KeePass {
                        entry: entry.trim().to_string(),
                        field: field.trim().to_string(),
                    })
                }
                _ => Err("a KeePass reference has the form kp://entry/field".into()),
            });
        }
        if let Some(rest) = value.strip_prefix("cmd:") {
            return Some(match split_command(rest) {
                Ok(argv) if !argv.is_empty() => Ok(Self::Command(argv)),
                Ok(_) => Err("cmd: needs a command after it".into()),
                Err(_) => Err("the cmd: command has an unterminated quote".into()),
            });
        }
        None
    }
}

/// A Bitwarden Secrets Manager id as `bws` takes it: letters, digits and
/// dashes (a UUID), starting with a letter or digit (so it can never pass
/// for an option), at most 128 characters.
pub fn valid_secret_id(id: &str) -> bool {
    id.len() <= 128
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `BWS_ACCESS_TOKEN` from Oscar's settings, for the `bws` runs only.
/// `Debug` is `***`.
#[derive(Clone)]
pub struct AccessToken(Secret);

impl AccessToken {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Secret::new(value))
    }

    pub fn expose(&self) -> &str {
        self.0.expose()
    }
}

impl std::fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccessToken(***)")
    }
}

impl PartialEq for AccessToken {
    fn eq(&self, other: &Self) -> bool {
        self.0.expose() == other.0.expose()
    }
}

impl Eq for AccessToken {}

/// Which programs resolve references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Programs {
    pub op: String,
    pub op_account: Option<String>,
    pub bw: String,
    pub bws: String,
    /// `BWS_ACCESS_TOKEN` when Oscar's settings hold it; otherwise `bws`
    /// finds it in the environment it inherits, if anywhere.
    pub bws_token: Option<AccessToken>,
    /// `BWS_SERVER_URL` (a self-hosted server) when Oscar's settings hold
    /// it.
    pub bws_server: Option<String>,
    /// KeePassXC's CLI.
    pub keepassxc: String,
    /// The KeePass database (`vault_keepass_db`).
    pub keepass_db: Option<String>,
    /// Its key file (`vault_keepass_key_file`).
    pub keepass_key_file: Option<String>,
    /// Its password (`OSCAR_KEEPASS_PASSWORD`), given on standard input.
    pub keepass_password: Option<AccessToken>,
}

impl Default for Programs {
    fn default() -> Self {
        Self {
            op: "op".into(),
            op_account: None,
            bw: "bw".into(),
            bws: "bws".into(),
            bws_token: None,
            bws_server: None,
            keepassxc: "keepassxc-cli".into(),
            keepass_db: None,
            keepass_key_file: None,
            keepass_password: None,
        }
    }
}

impl Programs {
    /// From the vault's settings (`vault_op`, `vault_op_account`,
    /// `vault_bw`, `vault_bws`): a path there names the program; `on`,
    /// `off` or nothing keep the default (a reference is an explicit
    /// request to use it). `BWS_ACCESS_TOKEN` and `BWS_SERVER_URL` are
    /// taken along for `bws` (a token written as a reference itself is
    /// not: it would be passed unresolved).
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Self {
        let program = |var: &str, default: &str| {
            get(var)
                .map(|v| v.trim().to_string())
                .filter(|v| {
                    !v.is_empty()
                        && !matches!(
                            v.to_ascii_lowercase().as_str(),
                            "on" | "off" | "true" | "false" | "yes" | "no" | "1" | "0" | "auto"
                        )
                })
                .unwrap_or_else(|| default.to_string())
        };
        let plain = |name: &str| {
            get(name)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty() && Reference::parse(v).is_none())
        };
        Self {
            op: program("OSCAR_VAULT_OP", "op"),
            op_account: get("OSCAR_VAULT_OP_ACCOUNT").filter(|a| !a.trim().is_empty()),
            bw: program("OSCAR_VAULT_BW", "bw"),
            bws: program("OSCAR_VAULT_BWS", "bws"),
            bws_token: plain("BWS_ACCESS_TOKEN").map(AccessToken::new),
            bws_server: plain("BWS_SERVER_URL"),
            keepassxc: program("OSCAR_VAULT_KEEPASSXC", "keepassxc-cli"),
            keepass_db: plain("OSCAR_VAULT_KEEPASS_DB").map(|p| home_path(&p)),
            keepass_key_file: plain("OSCAR_VAULT_KEEPASS_KEY_FILE").map(|p| home_path(&p)),
            keepass_password: plain("OSCAR_KEEPASS_PASSWORD").map(AccessToken::new),
        }
    }
}

/// `~/…` in a configured path, as the user means it (the CLI would take
/// the `~` literally).
fn home_path(path: &str) -> String {
    match (path.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) if !home.is_empty() => {
            format!("{}/{rest}", home.trim_end_matches('/'))
        }
        _ => path.to_string(),
    }
}

/// Run `program args…` and return its standard output; failures in fixed
/// words (`what` names the manager).
fn run(what: &str, program: &str, args: &[&str]) -> Result<Zeroizing<Vec<u8>>, String> {
    run_with(what, program, args, &[], None)
}

/// [`run`] with variables for this child only (an access token).
fn run_with(
    what: &str,
    program: &str,
    args: &[&str],
    env: &[(&str, &str)],
    input: Option<&[u8]>,
) -> Result<Zeroizing<Vec<u8>>, String> {
    let mut command = Command::new(program);
    for (name, value) in env {
        command.env(name, value);
    }
    let mut child = command
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("OSCAR_VAULT_PASSPHRASE")
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!("{what}: the program was not found")
            } else {
                format!("{what}: the program could not be started")
            }
        })?;
    // A password the program reads (KeePass), then end of input.
    if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
        use std::io::Write;
        let _ = stdin.write_all(bytes);
        let _ = stdin.write_all(b"\n");
    }
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("{what}: no output"))?;
    let reader = std::thread::spawn(move || {
        let mut buffer = Zeroizing::new(Vec::new());
        let _ = stdout.read_to_end(&mut buffer);
        buffer
    });
    // What the program says when it fails ("Vault is locked."), kept short.
    let mut stderr = child.stderr.take();
    let complaint = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(stderr) = stderr.as_mut() {
            let _ = stderr.take(8 * 1024).read_to_end(&mut buffer);
        }
        buffer
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= RESOLVE_LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{what}: no answer within {}s (is it locked?)",
                    RESOLVE_LIMIT.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return Err(format!("{what}: the program failed")),
        }
    };
    let output = reader
        .join()
        .map_err(|_| format!("{what}: the output could not be read"))?;
    let said = complaint
        .join()
        .map(|b| String::from_utf8_lossy(&b).to_ascii_lowercase())
        .unwrap_or_default();
    if !status.success() {
        // Its output is never passed on (it can name the reference); a
        // common failure is told in Oscar's own words, with the way out.
        let reason = reason(what, &said)
            .map(|r| format!(" — {r}"))
            .unwrap_or_default();
        return Err(match status.code() {
            Some(code) => format!("{what}: the program failed (exit status {code}){reason}"),
            None => format!("{what}: the program was stopped by a signal{reason}"),
        });
    }
    Ok(output)
}

/// A common failure of a password manager's CLI, recognised in what it
/// printed (lower-cased), in Oscar's words and with the way out; never the
/// output itself.
fn reason(what: &str, said: &str) -> Option<&'static str> {
    let has = |words: &[&str]| words.iter().any(|w| said.contains(w));
    Some(match what {
        "Bitwarden" if has(&["locked"]) => {
            "the vault is locked (unlock it with `bw unlock` and export the BW_SESSION it prints)"
        }
        "Bitwarden" if has(&["not logged in"]) => {
            "not logged in (`bw login`; for a Vaultwarden server, `bw config server <url>` first)"
        }
        "Bitwarden" if has(&["not found"]) => "no such item",
        "1Password" if has(&["not signed in", "no account", "sign in"]) => {
            "not signed in (`op signin`)"
        }
        "1Password" if has(&["no such item", "isn't an item", "could not find"]) => "no such item",
        "Bitwarden Secrets Manager" if has(&["unauthorized", "401", "invalid token"]) => {
            "the access token was refused"
        }
        "Bitwarden Secrets Manager" if has(&["not found", "404"]) => "no such secret",
        "KeePass" if has(&["invalid credentials"]) => {
            "the database password or key file was not accepted (OSCAR_KEEPASS_PASSWORD, \
             vault_keepass_key_file)"
        }
        "KeePass" if has(&["could not find entry"]) => "no such entry",
        "KeePass" if has(&["unknown attribute"]) => "no such field",
        "KeePass" if has(&["no such file", "failed to open"]) => {
            "the database could not be opened (vault_keepass_db)"
        }
        _ => return None,
    })
}

/// Standard output as the value: without its trailing newline, valid
/// UTF-8, not empty.
fn into_secret(what: &str, mut bytes: Zeroizing<Vec<u8>>) -> Result<Secret, String> {
    while bytes.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
        bytes.pop();
    }
    let text = String::from_utf8(std::mem::take(&mut *bytes)).map_err(|e| {
        let mut raw = e.into_bytes();
        zeroize::Zeroize::zeroize(&mut raw);
        format!("{what}: the value is not valid UTF-8")
    })?;
    let secret = Secret::new(text);
    if secret.is_empty() {
        return Err(format!("{what}: the value is empty"));
    }
    Ok(secret)
}

/// The standard Bitwarden objects `bw get` returns directly.
const BW_OBJECTS: [&str; 5] = ["password", "username", "totp", "notes", "uri"];

/// Resolve `reference` now (blocking; up to [`RESOLVE_LIMIT`]).
pub fn resolve(reference: &Reference, programs: &Programs) -> Result<Secret, String> {
    match reference {
        Reference::OnePassword(full) => {
            let mut args = vec!["read", full.as_str()];
            if let Some(account) = &programs.op_account {
                args.push("--account");
                args.push(account);
            }
            into_secret("1Password", run("1Password", &programs.op, &args)?)
        }
        Reference::Bitwarden { item, field } => {
            let lower = field.to_ascii_lowercase();
            if BW_OBJECTS.contains(&lower.as_str()) {
                return into_secret(
                    "Bitwarden",
                    run(
                        "Bitwarden",
                        &programs.bw,
                        &["get", &lower, item, "--nointeraction"],
                    )?,
                );
            }
            // A custom field: the item's JSON, parsed for that field only.
            let json = run(
                "Bitwarden",
                &programs.bw,
                &["get", "item", item, "--nointeraction"],
            )?;
            let value: serde_json::Value = serde_json::from_slice(&json)
                .map_err(|_| "Bitwarden: the item could not be read".to_string())?;
            let found = value["fields"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|f| f["name"].as_str() == Some(field.as_str()))
                .and_then(|f| f["value"].as_str())
                .map(|s| Zeroizing::new(s.as_bytes().to_vec()))
                .ok_or_else(|| "Bitwarden: the item has no such field".to_string())?;
            into_secret("Bitwarden", found)
        }
        Reference::BitwardenSecrets(id) => bws_secret(id, programs),
        Reference::KeePass { entry, field } => keepass(entry, field, programs),
        Reference::Command(argv) => {
            let (program, args) = argv
                .split_first()
                .ok_or_else(|| "command: nothing to run".to_string())?;
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            into_secret("command", run("command", program, &args)?)
        }
    }
}

/// `text` without terminal colour codes (`ESC [ … letter`), in case a
/// `bws` build colours its JSON.
fn strip_ansi(text: &[u8]) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(text.len()));
    let mut i = 0;
    while i < text.len() {
        if text[i] == 0x1b && text.get(i + 1) == Some(&b'[') {
            i += 2;
            while i < text.len() && !text[i].is_ascii_alphabetic() {
                i += 1;
            }
            i += 1;
            continue;
        }
        out.push(text[i]);
        i += 1;
    }
    out
}

/// `keepassxc-cli show` of one field of `entry` in `vault_keepass_db`: the
/// key file and/or the password (on standard input) open it.
fn keepass(entry: &str, field: &str, programs: &Programs) -> Result<Secret, String> {
    const WHAT: &str = "KeePass";
    let db = programs
        .keepass_db
        .as_deref()
        .ok_or_else(|| format!("{WHAT}: set vault_keepass_db to your database file"))?;
    if programs.keepass_password.is_none() && programs.keepass_key_file.is_none() {
        return Err(format!(
            "{WHAT}: give OSCAR_KEEPASS_PASSWORD or vault_keepass_key_file to open the database"
        ));
    }
    // The usual names, else a custom attribute as written.
    let attribute = match field.to_ascii_lowercase().as_str() {
        "password" => "Password".to_string(),
        "username" | "user" => "UserName".to_string(),
        "url" | "uri" => "URL".to_string(),
        "notes" => "Notes".to_string(),
        "title" => "Title".to_string(),
        "totp" => String::new(),
        _ => field.to_string(),
    };
    // Not `-q`: it also silences the errors a reason is recognised in (the
    // prompt goes to standard error, which is never shown).
    let mut args: Vec<&str> = vec!["show", "-s"];
    if attribute.is_empty() {
        args.push("-t");
    } else {
        args.extend(["-a", attribute.as_str()]);
    }
    if let Some(key) = programs.keepass_key_file.as_deref() {
        args.extend(["-k", key]);
    }
    if programs.keepass_password.is_none() {
        args.push("--no-password");
    }
    // `--` so an entry path is never read as an option.
    args.extend(["--", db, entry]);
    let input = programs
        .keepass_password
        .as_ref()
        .map(|p| p.expose().as_bytes());
    into_secret(
        WHAT,
        run_with(WHAT, &programs.keepassxc, &args, &[], input)?,
    )
}

/// `bws secret get <id> --output json`: the secret object's `value`.
fn bws_secret(id: &str, programs: &Programs) -> Result<Secret, String> {
    const WHAT: &str = "Bitwarden Secrets Manager";
    // Checked again here: a stored login's reference reaches this too.
    if !valid_secret_id(id) {
        return Err(format!("{WHAT}: the secret id is not valid"));
    }
    let mut env: Vec<(&str, &str)> = Vec::new();
    if let Some(token) = &programs.bws_token {
        env.push(("BWS_ACCESS_TOKEN", token.expose()));
    }
    if let Some(server) = &programs.bws_server {
        env.push(("BWS_SERVER_URL", server.as_str()));
    }
    let raw = run_with(
        WHAT,
        &programs.bws,
        &["secret", "get", id, "--output", "json"],
        &env,
        None,
    )?;
    let json = strip_ansi(&raw);
    drop(raw);
    let value: serde_json::Value = serde_json::from_slice(&json)
        .map_err(|_| format!("{WHAT}: the output was not the expected JSON"))?;
    let found = value
        .get("value")
        .and_then(|v| v.as_str())
        .map(|s| Zeroizing::new(s.as_bytes().to_vec()))
        .ok_or_else(|| format!("{WHAT}: the secret has no value"))?;
    drop(value);
    into_secret(WHAT, found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keepass_references_parse_with_groups_in_the_entry() {
        assert_eq!(
            Reference::parse("kp://API/OpenAI/password"),
            Some(Ok(Reference::KeePass {
                entry: "API/OpenAI".into(),
                field: "password".into()
            }))
        );
        assert!(matches!(Reference::parse("kp://onlyentry"), Some(Err(_))));
        assert!(matches!(Reference::parse("kp://-x/password"), Some(Err(_))));
        assert_eq!(
            format!("{:?}", Reference::parse("kp://a/b").unwrap().unwrap()),
            "Reference(KeePass)"
        );
    }

    /// A fake keepassxc-cli: the password must come on standard input and
    /// never among the arguments; it prints what it was asked.
    fn fake_keepassxc(dir: &std::path::Path) -> String {
        let fake = dir.join("keepassxc-cli");
        oscar_testkit::write_executable(
            &fake,
            "#!/bin/sh\n\
             case \"$*\" in *db-pw*) echo 'password on the command line' >&2; exit 9;; esac\n\
             if printf '%s' \"$*\" | grep -q -- '--no-password'; then\n\
               printf 'keyfile:%s\\n' \"$*\"; exit 0\n\
             fi\n\
             read -r pw\n\
             if [ \"$pw\" != db-pw ]; then\n\
               echo 'Error while reading the database: Invalid credentials were provided, please try again.' >&2; exit 1\n\
             fi\n\
             printf 'value:%s\\n' \"$*\"\n",
        );
        fake.display().to_string()
    }

    #[test]
    fn keepass_opens_with_a_password_on_stdin_or_a_key_file() {
        let dir = oscar_testkit::TempDir::new("ref-kp");
        let keepassxc = fake_keepassxc(dir.path());
        let reference = Reference::parse("kp://API/OpenAI/password")
            .unwrap()
            .unwrap();
        let with = |password: Option<&str>, key: Option<&str>| Programs {
            keepassxc: keepassxc.clone(),
            keepass_db: Some("/data/vault.kdbx".into()),
            keepass_key_file: key.map(str::to_string),
            keepass_password: password.map(AccessToken::new),
            ..Programs::default()
        };
        let got = resolve(&reference, &with(Some("db-pw"), None)).unwrap();
        assert_eq!(
            got.expose(),
            "value:show -s -a Password -- /data/vault.kdbx API/OpenAI"
        );
        let got = resolve(&reference, &with(None, Some("/data/vault.keyx"))).unwrap();
        assert_eq!(
            got.expose(),
            "keyfile:show -s -a Password -k /data/vault.keyx --no-password -- /data/vault.kdbx API/OpenAI"
        );
        let totp = Reference::parse("kp://API/OpenAI/totp").unwrap().unwrap();
        let got = resolve(&totp, &with(Some("db-pw"), None)).unwrap();
        assert!(
            got.expose().starts_with("value:show -s -t -- "),
            "{}",
            got.expose()
        );
        // A wrong password: named in Oscar's words, never the entry.
        let err = resolve(&reference, &with(Some("wrong"), None)).unwrap_err();
        assert!(
            err.contains("password or key file was not accepted"),
            "{err}"
        );
        assert!(!err.contains("OpenAI"), "{err}");
        // Nothing to open it with, or no database: said plainly.
        let none = resolve(&reference, &with(None, None)).unwrap_err();
        assert!(none.contains("OSCAR_KEEPASS_PASSWORD"), "{none}");
        let no_db = resolve(
            &reference,
            &Programs {
                keepass_db: None,
                ..with(Some("db-pw"), None)
            },
        )
        .unwrap_err();
        assert!(no_db.contains("vault_keepass_db"), "{no_db}");
    }

    #[test]
    fn a_locked_vault_is_named_with_the_way_out() {
        let dir = oscar_testkit::TempDir::new("ref-fail");
        let fake = dir.path().join("bw");
        oscar_testkit::write_executable(
            &fake,
            "#!/bin/sh\nprintf '\\033[31mVault is locked.\\033[0m\\n' >&2\nexit 1\n",
        );
        let programs = Programs {
            bw: fake.display().to_string(),
            ..Programs::default()
        };
        let reference = Reference::parse("bw://item/password").unwrap().unwrap();
        let err = resolve(&reference, &programs).unwrap_err();
        assert!(err.contains("the vault is locked"), "{err}");
        assert!(err.contains("bw unlock"), "{err}");
        assert!(!err.contains("Vault is locked."), "never its output: {err}");
    }

    #[test]
    fn a_failure_names_the_reason_but_never_the_reference() {
        let dir = oscar_testkit::TempDir::new("ref-op-fail");
        let fake = dir.path().join("op");
        oscar_testkit::write_executable(
            &fake,
            "#!/bin/sh\necho '[ERROR] no such item op://Private/Secret-Name' >&2\nexit 1\n",
        );
        let programs = Programs {
            op: fake.display().to_string(),
            ..Programs::default()
        };
        let reference = Reference::parse("op://Private/Secret-Name/credential")
            .unwrap()
            .unwrap();
        let err = resolve(&reference, &programs).unwrap_err();
        assert!(
            err.contains("1Password: the program failed (exit status 1)"),
            "{err}"
        );
        assert!(err.ends_with("no such item"), "{err}");
        assert!(
            !err.contains("Secret-Name") && !err.contains("op://"),
            "{err}"
        );
    }

    #[test]
    fn references_parse_and_plain_values_do_not() {
        assert_eq!(Reference::parse("sk-or-abc"), None);
        assert_eq!(
            Reference::parse("op://Private/OpenRouter/credential"),
            Some(Ok(Reference::OnePassword(
                "op://Private/OpenRouter/credential".into()
            )))
        );
        assert!(matches!(Reference::parse("op://Private"), Some(Err(_))));
        assert_eq!(
            Reference::parse("bw://openrouter/password"),
            Some(Ok(Reference::Bitwarden {
                item: "openrouter".into(),
                field: "password".into()
            }))
        );
        assert!(matches!(Reference::parse("bw://item"), Some(Err(_))));
        assert_eq!(
            Reference::parse("cmd:pass show 'api/open router'"),
            Some(Ok(Reference::Command(vec![
                "pass".into(),
                "show".into(),
                "api/open router".into()
            ])))
        );
        assert!(matches!(Reference::parse("cmd:  "), Some(Err(_))));
        assert!(matches!(Reference::parse("cmd:echo 'x"), Some(Err(_))));
        assert_eq!(
            format!("{:?}", Reference::parse("op://a/b/c").unwrap().unwrap()),
            "Reference(1Password)"
        );
    }

    #[test]
    fn bitwarden_secrets_references_name_a_secret_id() {
        assert_eq!(
            Reference::parse("bws://be8e0ad8-d545-4017-a55a-b02f014d4158"),
            Some(Ok(Reference::BitwardenSecrets(
                "be8e0ad8-d545-4017-a55a-b02f014d4158".into()
            )))
        );
        for bad in ["bws://", "bws://-rf", "bws://a/b", "bws://a b", "bws://x;y"] {
            assert!(matches!(Reference::parse(bad), Some(Err(_))), "{bad}");
        }
        assert_eq!(
            format!("{:?}", Reference::parse("bws://abc").unwrap().unwrap()),
            "Reference(Bitwarden Secrets Manager)"
        );
        // An access token written as a reference is not passed on as is.
        let get = |name: &str| match name {
            "BWS_ACCESS_TOKEN" => Some("op://Private/bws/token".to_string()),
            _ => None,
        };
        assert_eq!(Programs::from_lookup(&get).bws_token, None);
        let get = |name: &str| match name {
            "BWS_ACCESS_TOKEN" => Some("0.abc.def:ghi".to_string()),
            "OSCAR_VAULT_BWS" => Some("on".to_string()),
            _ => None,
        };
        let programs = Programs::from_lookup(&get);
        assert_eq!(programs.bws, "bws");
        assert_eq!(programs.bws_token, Some(AccessToken::new("0.abc.def:ghi")));
        assert!(!format!("{programs:?}").contains("abc"));
    }

    #[test]
    fn colour_codes_are_stripped() {
        assert_eq!(
            strip_ansi(b"\x1b[1;32m{\"value\":\"v\"}\x1b[0m").as_slice(),
            b"{\"value\":\"v\"}"
        );
    }

    #[test]
    fn programs_come_from_the_vault_settings() {
        let get = |name: &str| match name {
            "OSCAR_VAULT_OP" => Some("on".to_string()),
            "OSCAR_VAULT_BW" => Some("/opt/bw".to_string()),
            "OSCAR_VAULT_OP_ACCOUNT" => Some("me.1password.com".to_string()),
            _ => None,
        };
        let programs = Programs::from_lookup(&get);
        assert_eq!(programs.op, "op");
        assert_eq!(programs.bw, "/opt/bw");
        assert_eq!(programs.op_account.as_deref(), Some("me.1password.com"));
    }

    #[test]
    fn commands_run_without_a_shell_and_fail_in_plain_words() {
        let ok = Reference::parse("cmd:printf 'k3y\n'").unwrap().unwrap();
        assert_eq!(resolve(&ok, &Programs::default()).unwrap().expose(), "k3y");
        // No shell: `$HOME` is passed literally.
        let literal = Reference::parse("cmd:printf %s $HOME").unwrap().unwrap();
        assert_eq!(
            resolve(&literal, &Programs::default()).unwrap().expose(),
            "$HOME"
        );
        let empty = Reference::parse("cmd:true").unwrap().unwrap();
        assert_eq!(
            resolve(&empty, &Programs::default()).unwrap_err(),
            "command: the value is empty"
        );
        let failing = Reference::parse("cmd:false").unwrap().unwrap();
        assert!(
            resolve(&failing, &Programs::default())
                .unwrap_err()
                .contains("exit status 1")
        );
        let missing = Reference::parse("cmd:/nonexistent/oscar-helper")
            .unwrap()
            .unwrap();
        assert_eq!(
            resolve(&missing, &Programs::default()).unwrap_err(),
            "command: the program was not found"
        );
    }
}
