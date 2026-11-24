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
//!
//! The program paths come from the vault's settings (`vault_op`,
//! `vault_bw`, `vault_bws`), defaulting to `op`, `bw` and `bws` on the
//! `PATH`. Each run gets no standard input, never sees
//! `OSCAR_VAULT_PASSPHRASE`, has its standard error discarded (it may name
//! items or carry secrets) and is stopped after a time limit. Failures are
//! described by kind only, never with the reference or any output.

use crate::backend::split_command;
use crate::item::BackendKind;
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
}

impl std::fmt::Debug for Reference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Item names can be telling: only the kind.
        write!(f, "Reference({})", self.kind().display())
    }
}

impl Reference {
    pub fn kind(&self) -> BackendKind {
        match self {
            Self::OnePassword(_) => BackendKind::OnePassword,
            Self::Bitwarden { .. } => BackendKind::Bitwarden,
            Self::BitwardenSecrets(_) => BackendKind::BitwardenSecrets,
            Self::Command(_) => BackendKind::Command,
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
        }
    }
}

/// Run `program args…` and return its standard output; failures in fixed
/// words (`what` names the manager).
fn run(what: &str, program: &str, args: &[&str]) -> Result<Zeroizing<Vec<u8>>, String> {
    run_with(what, program, args, &[])
}

/// [`run`] with variables for this child only (an access token).
fn run_with(
    what: &str,
    program: &str,
    args: &[&str],
    env: &[(&str, &str)],
) -> Result<Zeroizing<Vec<u8>>, String> {
    let mut command = Command::new(program);
    for (name, value) in env {
        command.env(name, value);
    }
    let mut child = command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_remove("OSCAR_VAULT_PASSPHRASE")
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!("{what}: the program was not found")
            } else {
                format!("{what}: the program could not be started")
            }
        })?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("{what}: no output"))?;
    let reader = std::thread::spawn(move || {
        let mut buffer = Zeroizing::new(Vec::new());
        let _ = stdout.read_to_end(&mut buffer);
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
    if !status.success() {
        return Err(match status.code() {
            Some(code) => format!("{what}: the program failed (exit status {code})"),
            None => format!("{what}: the program was stopped by a signal"),
        });
    }
    Ok(output)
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
