//! The credential vault on the command line (`oscar vault …`), its line in
//! `oscar doctor`, the `browser_vault` tool for a surface, and the line
//! chat's hidden prompt for saving a login.
//!
//! Passwords never come from argv: a hidden prompt (`stty -echo`) or the
//! first line of stdin (`--password-stdin`). Nothing here prints a password;
//! `oscar vault code` prints a one-time code, on the user's own terminal.
//! Card numbers and security codes come the same way (`add-card`), and are
//! only ever shown as a brand and the last four digits.

use crate::config::Credentials;
use crate::connectors::Lookup;
use crate::{style, visible_inline};
use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use oscar_core::{Secret, SecretPrompt, SecretReply, SecretRequest};
use oscar_vault::{
    AddressFields, BackendKind, Binding, NewAddress, NewCard, NewLogin, Origin, Protection,
    SecretRef, Source, Store, Totp, TwoFactor, Vault, VaultConfig, VaultError,
};
use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;
use zeroize::Zeroize;

#[derive(Subcommand)]
pub enum VaultCmd {
    /// Save a login. The password comes from a hidden prompt or
    /// --password-stdin, never from the command line.
    Add {
        /// The site, e.g. https://github.com (https is assumed; plain http
        /// only for localhost / 127.0.0.1 / ::1).
        origin: String,
        #[arg(long)]
        username: Option<String>,
        /// Authenticator setup key (base32) or otpauth:// URI, for 2FA
        /// codes. `-` asks for it with hidden input.
        #[arg(long, value_name = "SECRET|URI")]
        totp: Option<String>,
        /// Name for the login (default: the host, e.g. github.com).
        #[arg(long)]
        handle: Option<String>,
        /// Read the password from the first line of stdin.
        #[arg(long)]
        password_stdin: bool,
        /// Also fill on subdomains of the host (https only).
        #[arg(long)]
        subdomains: bool,
        /// Take the password from a password manager instead of saving it:
        /// op://vault/item/field, bw:<item id or name>, bws:<secret id>
        /// (Bitwarden Secrets Manager), or cmd:<argument> for vault_command.
        #[arg(long, value_name = "REF")]
        from: Option<String>,
    },
    /// Save a payment card for checkout forms on the given sites. The
    /// number and security code come from hidden prompts or --stdin, never
    /// from the command line.
    AddCard {
        /// A site the card may be filled on (repeat for more), e.g.
        /// https://shop.example.
        #[arg(long = "site", value_name = "ORIGIN", required = true)]
        sites: Vec<String>,
        /// The name on the card.
        #[arg(long)]
        name: Option<String>,
        /// A label for you and the model ("work card").
        #[arg(long)]
        label: Option<String>,
        /// Name for the card (default: brand and last four digits).
        #[arg(long)]
        handle: Option<String>,
        /// Read three lines from stdin: number, expiry (MM/YY), security
        /// code (may be empty).
        #[arg(long)]
        stdin: bool,
    },
    /// Save an address for checkout forms on the given sites.
    AddAddress {
        /// A site the address may be filled on (repeat for more).
        #[arg(long = "site", value_name = "ORIGIN", required = true)]
        sites: Vec<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        organization: Option<String>,
        #[arg(long)]
        street: Option<String>,
        /// Apartment, suite, floor.
        #[arg(long)]
        street2: Option<String>,
        #[arg(long)]
        city: Option<String>,
        /// State, province or county.
        #[arg(long)]
        region: Option<String>,
        #[arg(long)]
        postal_code: Option<String>,
        /// Country code (DE, GB, US) or name, as the shop's form lists it.
        #[arg(long)]
        country: Option<String>,
        #[arg(long)]
        phone: Option<String>,
        #[arg(long)]
        email: Option<String>,
        #[arg(long)]
        label: Option<String>,
        /// Name for the address (default: address, address-2, ...).
        #[arg(long)]
        handle: Option<String>,
    },
    /// List saved logins, cards and addresses (never passwords or card
    /// numbers).
    List,
    /// Remove a saved login, card or address.
    Remove { handle: String },
    /// Print a login's current 2FA code.
    Code { handle: String },
    /// Set or change the vault passphrase (re-encrypts the vault), or go
    /// back to a key file with --remove.
    Passphrase {
        /// Read the new passphrase from the first line of stdin.
        #[arg(long)]
        stdin: bool,
        /// Stop using a passphrase: keep a random key in vault/key (0600).
        #[arg(long)]
        remove: bool,
    },
}

fn vault_config(home: &Path) -> VaultConfig {
    let lookup = Lookup::load(home);
    VaultConfig::from_lookup(home, &lookup.as_fn())
}

/// The `browser_vault` tool for an agent with this browser: offered when a
/// local vault exists or a password-manager backend is configured, and on
/// a surface that can ask, when `op` or `bw` is installed (it offers to
/// unlock it once).
pub fn tool(
    home: &Path,
    browser: Arc<oscar_browser::BrowserTool>,
    prompt: Arc<dyn SecretPrompt>,
) -> Option<Box<dyn oscar_core::Tool>> {
    let vault = Vault::new(vault_config(home));
    let offered = vault.usable() || (prompt.available() && !vault.detected().is_empty());
    offered.then(|| {
        Box::new(oscar_browser::BrowserVault::new(
            browser,
            Arc::new(vault),
            prompt,
        )) as Box<dyn oscar_core::Tool>
    })
}

// ---- hidden input ----

/// Terminal echo off for as long as this lives (`stty -echo`, restored on
/// drop). Switched off before the prompt is printed, so nothing typed after
/// the prompt appears is shown.
struct NoEcho(bool);

impl NoEcho {
    fn new() -> Self {
        let ok = std::process::Command::new("stty")
            .arg("-echo")
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        Self(ok)
    }
}

impl Drop for NoEcho {
    fn drop(&mut self) {
        if self.0 {
            let _ = std::process::Command::new("stty")
                .arg("echo")
                .stdin(std::process::Stdio::inherit())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

/// One line from stdin without its line ending; `None` at end of input.
/// In the line chat it comes through the chat's reader, as the answer to
/// this prompt: it can never reach the chat as a message.
fn read_line_secret() -> Result<Option<Secret>> {
    if crate::line_input::hub().is_some() {
        let mut answer = crate::line_input::read_answer();
        let value = answer.as_deref().map(Secret::new);
        if let Some(text) = answer.as_mut() {
            text.zeroize();
        }
        return Ok(value);
    }
    let mut line = String::with_capacity(256);
    let n = std::io::stdin().lock().read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    let value = Secret::new(line.trim_end_matches(['\n', '\r']));
    line.zeroize();
    Ok(Some(value))
}

/// A line typed with echo off.
fn read_hidden(prompt: &str) -> Result<Option<Secret>> {
    let echo = NoEcho::new();
    if !echo.0 {
        eprint!("(could not hide input; it will be visible) ");
    }
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let value = read_line_secret();
    drop(echo);
    eprintln!();
    value
}

fn read_shown(prompt: &str) -> Result<Option<String>> {
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    Ok(read_line_secret()?.map(|s| s.expose().trim().to_string()))
}

fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// A new password or passphrase: typed twice when hidden, so a typo does
/// not lock the user out.
fn new_secret(what: &str, from_stdin: bool) -> Result<Secret> {
    if from_stdin {
        return read_line_secret()?
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("no {what} on stdin"));
    }
    if !interactive() {
        bail!(
            "no terminal to ask for the {what}; pipe it in with --{}",
            if what == "password" {
                "password-stdin"
            } else {
                "stdin"
            }
        );
    }
    let first = read_hidden(&format!("{} (hidden): ", capitalize(what)))?
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("no {what} given; nothing saved"))?;
    let again = read_hidden(&format!("{} again: ", capitalize(what)))?
        .ok_or_else(|| anyhow!("input closed; nothing saved"))?;
    if first.expose() != again.expose() {
        bail!("the two entries differ; nothing saved");
    }
    Ok(first)
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// What the person at the terminal reads when a hidden prompt was declined
/// because the terminal was busy.
fn declined_note(title: &str, busy: crate::line_input::TerminalBusy) -> String {
    format!(
        "Oscar wanted to ask for a secret ({title}) but did not: {}. Nothing was asked; send a \
         message (\"go on\") and Oscar can ask again while it works on it.",
        busy.explain()
    )
}

/// What the model is told when a hidden prompt was declined.
fn declined_reason(busy: crate::line_input::TerminalBusy) -> String {
    format!(
        "the hidden prompt was not shown because the user's terminal was busy ({}); typing a \
         secret there would show it. Tell the user what you need and ask again in a turn they \
         start.",
        busy.explain()
    )
}

/// The line chat (and `oscar run` on a terminal): the username shown, the
/// password typed with echo off.
pub struct LinePrompt;

#[async_trait::async_trait]
impl SecretPrompt for LinePrompt {
    fn available(&self) -> bool {
        interactive()
    }

    async fn ask_secret(&self, request: &SecretRequest) -> SecretReply {
        if !interactive() {
            return SecretReply::Unavailable("there is no terminal to ask on".into());
        }
        // In the line chat, input is held for this prompt first; while the
        // line editor (or another program) has the terminal, what is typed
        // would show, so the prompt declines instead of starting.
        let hold = match crate::line_input::hub().map(|hub| hub.hold_for_secret()) {
            None => None,
            Some(Ok(hold)) => Some(hold),
            Some(Err(busy)) => {
                let style = style::Style::detect();
                eprintln!(
                    "\n{}",
                    style.ask(&visible_inline(&declined_note(&request.title, busy)))
                );
                return SecretReply::Unavailable(declined_reason(busy));
            }
        };
        let request = request.clone();
        // The terminal shows Oscar blocked on a sign-in until this returns.
        let _waiting = crate::term_status::blocked(crate::term_status::Kind::Auth);
        tokio::task::spawn_blocking(move || {
            let _hold = hold;
            let style = style::Style::detect();
            eprintln!(
                "\n{}\n  {}",
                style.ask(&format!("? {}", visible_inline(&request.title))),
                style.dim(&visible_inline(&request.detail))
            );
            let mut values = Vec::new();
            for field in &request.fields {
                let prompt = format!("  {}: ", visible_inline(&field.label));
                let value = if field.masked {
                    read_hidden(&prompt)
                } else {
                    read_shown(&prompt).map(|v| v.map(Secret::new))
                };
                match value {
                    Ok(Some(v)) => values.push(v),
                    _ => return SecretReply::Cancelled,
                }
            }
            SecretReply::Submitted(values)
        })
        .await
        .unwrap_or(SecretReply::Cancelled)
    }
}

// ---- `oscar vault` ----

fn describe_two_factor(t: TwoFactor) -> &'static str {
    match t {
        TwoFactor::Saved => "yes",
        TwoFactor::Unknown => "?",
        TwoFactor::None => "-",
    }
}

pub async fn run(home: &Path, cmd: VaultCmd) -> Result<()> {
    let cfg = vault_config(home);
    let configured: Vec<BackendKind> = cfg.backends();
    let vault = Vault::new(cfg);
    match cmd {
        VaultCmd::Add {
            origin,
            username,
            totp,
            handle,
            password_stdin,
            subdomains,
            from,
        } => {
            let origin = Origin::parse(&origin).map_err(|e| anyhow!(e))?;
            let binding = if subdomains {
                Binding::with_subdomains(origin.clone()).map_err(|e| anyhow!(e))?
            } else {
                Binding::exact(origin.clone())
            };
            let linked = from
                .as_deref()
                .map(SecretRef::parse)
                .transpose()
                .map_err(|e| anyhow!(e))?;
            if let Some(r) = &linked
                && !configured.contains(&r.backend)
            {
                eprintln!(
                    "note: {} is not configured yet (set vault_{} in config.toml); the login is \
                     saved but cannot be filled until it is",
                    r.backend.display(),
                    match r.backend {
                        BackendKind::OnePassword => "op = \"on\"",
                        BackendKind::Bitwarden => "bw = \"on\"",
                        BackendKind::BitwardenSecrets => "bws = \"on\"",
                        BackendKind::Command => "command = \"…\"",
                    }
                );
            }
            let username = match username {
                Some(u) => u.trim().to_string(),
                None if interactive() && !password_stdin => {
                    read_shown("Username or email (empty for none): ")?.unwrap_or_default()
                }
                None => String::new(),
            };
            let totp = match totp.as_deref() {
                None => None,
                Some("-") => {
                    let key = read_hidden("Authenticator key or otpauth:// URI (hidden): ")?
                        .ok_or_else(|| anyhow!("no authenticator key given"))?;
                    Some(Totp::parse(key.expose()).map_err(|e| anyhow!(e))?)
                }
                Some(text) => Some(Totp::parse(text).map_err(|e| anyhow!(e))?),
            };
            let password = if linked.is_some() {
                Secret::new("")
            } else {
                new_secret("password", password_stdin)?
            };
            let saved = vault
                .save(NewLogin {
                    binding,
                    username,
                    password,
                    totp,
                    notes: None,
                    linked,
                    handle,
                })
                .await
                .map_err(|e| anyhow!(e))?;
            println!(
                "saved {}: {}{}{}",
                saved.handle,
                saved.sites().join(", "),
                if saved.username.is_empty() {
                    String::new()
                } else {
                    format!(" as {}", visible_inline(&saved.username))
                },
                if saved.two_factor == TwoFactor::Saved {
                    " (2FA codes: yes)"
                } else {
                    ""
                }
            );
            if let Ok(Some(protection)) = vault.store().protection() {
                eprintln!("vault: {}", protection.describe());
            }
        }
        VaultCmd::AddCard {
            sites,
            name,
            label,
            handle,
            stdin,
        } => {
            let bindings = sites_of(&sites)?;
            let (number, expiry, cvc) = if stdin {
                let line = |what: &str| -> Result<Secret> {
                    read_line_secret()?.ok_or_else(|| anyhow!("no {what} on stdin"))
                };
                let number = line("card number")?;
                let expiry = line("expiry")?;
                let cvc = read_line_secret()?.unwrap_or_else(|| Secret::new(""));
                (number, expiry, cvc)
            } else {
                if !interactive() {
                    bail!("no terminal to ask for the card; pipe it in with --stdin");
                }
                let number = read_hidden("Card number (hidden): ")?
                    .ok_or_else(|| anyhow!("no card number given; nothing saved"))?;
                let expiry = Secret::new(
                    read_shown("Expiry (MM/YY): ")?
                        .ok_or_else(|| anyhow!("no expiry given; nothing saved"))?,
                );
                let cvc = read_hidden("Security code (hidden, empty for none): ")?
                    .unwrap_or_else(|| Secret::new(""));
                (number, expiry, cvc)
            };
            let number = oscar_vault::parse_number(number.expose()).map_err(|e| anyhow!(e))?;
            let (exp_month, exp_year) =
                oscar_vault::parse_expiry(expiry.expose()).map_err(|e| anyhow!(e))?;
            let cvc = if cvc.expose().trim().is_empty() {
                None
            } else {
                Some(oscar_vault::parse_cvc(cvc.expose()).map_err(|e| anyhow!(e))?)
            };
            let holder = match name {
                Some(n) => n.trim().to_string(),
                None if interactive() && !stdin => {
                    read_shown("Name on the card (empty for none): ")?.unwrap_or_default()
                }
                None => String::new(),
            };
            let saved = vault
                .save_card(NewCard {
                    bindings,
                    label,
                    holder,
                    number,
                    exp_month,
                    exp_year,
                    cvc,
                    handle,
                })
                .await
                .map_err(|e| anyhow!(e))?;
            println!(
                "saved {}: {} card ending {} (expires {:02}/{}) for {}",
                saved.handle,
                saved.brand,
                saved.last4,
                saved.exp_month,
                saved.exp_year,
                saved.sites().join(", ")
            );
            println!(
                "the browser fills it into checkout forms on those sites, asking you every time; \
                 the model never sees the number"
            );
        }
        VaultCmd::AddAddress {
            sites,
            name,
            organization,
            street,
            street2,
            city,
            region,
            postal_code,
            country,
            phone,
            email,
            label,
            handle,
        } => {
            let bindings = sites_of(&sites)?;
            let ask = |given: Option<String>, prompt: &str| -> Result<String> {
                match given {
                    Some(v) => Ok(v.trim().to_string()),
                    None if interactive() => Ok(read_shown(prompt)?.unwrap_or_default()),
                    None => Ok(String::new()),
                }
            };
            let fields = AddressFields {
                name: ask(name, "Full name: ")?,
                organization: organization.unwrap_or_default(),
                street1: ask(street, "Street and number: ")?,
                street2: street2.unwrap_or_default(),
                city: ask(city, "City: ")?,
                region: region.unwrap_or_default(),
                postal_code: ask(postal_code, "Postal code: ")?,
                country: ask(country, "Country (code or name): ")?,
                phone: phone.unwrap_or_default(),
                email: email.unwrap_or_default(),
            };
            let saved = vault
                .save_address(NewAddress {
                    bindings,
                    label,
                    fields,
                    handle,
                })
                .await
                .map_err(|e| anyhow!(e))?;
            println!(
                "saved {}: address{} for {}",
                saved.handle,
                if saved.city.is_empty() {
                    String::new()
                } else {
                    format!(" in {}", visible_inline(&saved.city))
                },
                saved.sites().join(", ")
            );
        }
        VaultCmd::List => {
            // A password manager found on PATH: offered once, on a terminal.
            if interactive() {
                for kind in vault.offer_unlock() {
                    let name = kind.display();
                    eprintln!(
                        "{name}'s command-line tool is installed but not unlocked; type the \
                         master password to list its logins this once (empty skips; the session \
                         key stays in memory)."
                    );
                    if let Some(master) =
                        read_hidden(&format!("{name} master password: "))?.filter(|m| !m.is_empty())
                        && let Err(e) = vault.unlock(kind, &master).await
                    {
                        eprintln!("note: {}", visible_inline(&e.to_string()));
                    }
                }
            }
            let listing = vault.list().await;
            let (cards, addresses) = vault.wallet().await.map_err(|e| anyhow!(e))?;
            for card in &cards {
                println!(
                    "card     {:<20} {} ending {} · expires {:02}/{} · {}{}",
                    visible_inline(&card.handle),
                    card.brand,
                    card.last4,
                    card.exp_month,
                    card.exp_year,
                    card.sites().join(" "),
                    card.label
                        .as_deref()
                        .map(|l| format!(" · {}", visible_inline(l)))
                        .unwrap_or_default()
                );
            }
            for address in &addresses {
                println!(
                    "address  {:<20} {}{} · {}{}",
                    visible_inline(&address.handle),
                    visible_inline(&address.city),
                    if address.country.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", visible_inline(&address.country))
                    },
                    address.sites().join(" "),
                    address
                        .label
                        .as_deref()
                        .map(|l| format!(" · {}", visible_inline(l)))
                        .unwrap_or_default()
                );
            }
            if (!cards.is_empty() || !addresses.is_empty()) && !listing.logins.is_empty() {
                println!();
            }
            if listing.logins.is_empty() && cards.is_empty() && addresses.is_empty() {
                println!("no saved logins (add one with `oscar vault add <origin>`)");
            } else if !listing.logins.is_empty() {
                let rows: Vec<[String; 5]> = listing
                    .logins
                    .iter()
                    .map(|m| {
                        [
                            visible_inline(&m.handle),
                            m.sites().join(" "),
                            visible_inline(&m.username),
                            describe_two_factor(m.two_factor).to_string(),
                            match (&m.source, &m.label) {
                                (Source::External(_), Some(label)) => {
                                    format!("{} ({})", m.source.describe(), visible_inline(label))
                                }
                                _ => m.source.describe(),
                            },
                        ]
                    })
                    .collect();
                let header = ["HANDLE", "SITE", "USERNAME", "2FA", "SOURCE"];
                let widths: Vec<usize> = (0..5)
                    .map(|i| {
                        rows.iter()
                            .map(|r| r[i].chars().count())
                            .chain([header[i].len()])
                            .max()
                            .unwrap_or(0)
                    })
                    .collect();
                let line = |cells: [&str; 5]| {
                    let mut out = String::new();
                    for (i, cell) in cells.iter().enumerate() {
                        if i == 4 {
                            out.push_str(cell);
                        } else {
                            out.push_str(&format!("{cell:<w$}  ", w = widths[i]));
                        }
                    }
                    out.trim_end().to_string()
                };
                println!("{}", line(header));
                for r in &rows {
                    println!("{}", line([&r[0], &r[1], &r[2], &r[3], &r[4]]));
                }
            }
            for problem in &listing.problems {
                eprintln!("note: {}", visible_inline(problem));
            }
        }
        VaultCmd::Remove { handle } => {
            if handle.starts_with("op:") || handle.starts_with("bw:") {
                bail!("{handle} lives in your password manager; remove it there");
            }
            let removed = vault
                .store()
                .modify(|c| {
                    c.remove_any(&handle)
                        .ok_or(VaultError::NotFound(handle.clone()))
                })
                .map_err(|e| anyhow!(e))?;
            println!("removed {}", removed.describe());
        }
        VaultCmd::Code { handle } => {
            let code = vault.code(&handle).await.map_err(|e| anyhow!(e))?;
            println!("{}", code.expose());
            if let Ok(contents) = vault.store().load()
                && let Some(totp) = contents.get(&handle).and_then(|l| l.totp.as_ref())
            {
                eprintln!("valid for {}s more", totp.now().1);
            }
        }
        VaultCmd::Passphrase { stdin, remove } => passphrase(home, &vault, stdin, remove)?,
    }
    Ok(())
}

/// `--site` values as bindings (exact origins).
fn sites_of(sites: &[String]) -> Result<Vec<Binding>> {
    sites
        .iter()
        .map(|s| Origin::parse(s).map(Binding::exact).map_err(|e| anyhow!(e)))
        .collect()
}

fn passphrase(home: &Path, vault: &Vault, stdin: bool, remove: bool) -> Result<()> {
    let store = vault.store();
    let Some(current) = store.protection().map_err(|e| anyhow!(e))? else {
        bail!(
            "there is no vault yet; `oscar vault add` creates one (with OSCAR_VAULT_PASSPHRASE set, \
             it is created with that passphrase)"
        );
    };
    // To re-encrypt, the vault must open: with the configured passphrase,
    // or one typed now.
    let typed;
    let store: &Store = if matches!(current, Protection::Passphrase { .. })
        && !store.has_passphrase()
    {
        if !interactive() {
            bail!(
                "the vault has a passphrase; set OSCAR_VAULT_PASSPHRASE to the current one first"
            );
        }
        let old = read_hidden("Current vault passphrase (hidden): ")?
            .ok_or_else(|| anyhow!("no passphrase given"))?;
        typed = Store::new(store.dir(), Some(old));
        &typed
    } else {
        store
    };
    store.load().map_err(|e| anyhow!(e))?;

    let from_env = std::env::var("OSCAR_VAULT_PASSPHRASE")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let mut credentials = Credentials::load(home).map_err(|e| anyhow!(e))?;
    let in_credentials = credentials.get("OSCAR_VAULT_PASSPHRASE").is_some();

    if remove {
        store.reprotect(None).map_err(|e| anyhow!(e))?;
        println!(
            "the vault is re-encrypted with a new random key in {} (mode 0600): it is now \
             protected by file permissions only",
            store.key_file().display()
        );
        if from_env || in_credentials {
            eprintln!(
                "OSCAR_VAULT_PASSPHRASE is no longer needed; remove it from where you set it"
            );
        }
        return Ok(());
    }

    let new = new_secret("passphrase", stdin)?;
    if new.expose().chars().count() < 8 {
        bail!("use a passphrase of at least 8 characters");
    }
    store.reprotect(Some(&new)).map_err(|e| anyhow!(e))?;
    println!(
        "the vault is re-encrypted under the new passphrase (PBKDF2-HMAC-SHA256, {} rounds){}",
        oscar_vault::PBKDF2_ITERATIONS,
        if current == Protection::KeyFile {
            "; the key file is deleted"
        } else {
            ""
        }
    );
    if in_credentials && !from_env {
        credentials.set("OSCAR_VAULT_PASSPHRASE", new.expose());
        credentials.save().map_err(|e| anyhow!(e))?;
        eprintln!(
            "updated OSCAR_VAULT_PASSPHRASE in {}",
            credentials.file().display()
        );
    } else if from_env {
        eprintln!(
            "set OSCAR_VAULT_PASSPHRASE to the new passphrase where you keep it; until then Oscar \
             cannot open the vault"
        );
    } else {
        eprintln!(
            "from now on Oscar needs OSCAR_VAULT_PASSPHRASE to open the vault: set it in the \
             environment Oscar runs in (credentials.env works too, but sits next to the vault)"
        );
    }
    Ok(())
}

/// The vault line for `oscar doctor`: logins, protection, backends.
pub fn doctor_line(home: &Path) -> String {
    let cfg = vault_config(home);
    let backends: Vec<String> = cfg
        .backends()
        .iter()
        .map(|b| match b {
            BackendKind::OnePassword => "1Password (op)".to_string(),
            BackendKind::Bitwarden => "Bitwarden (bw)".to_string(),
            BackendKind::BitwardenSecrets => "Bitwarden Secrets Manager (bws)".to_string(),
            BackendKind::Command => "command".to_string(),
        })
        .collect();
    let mut notes: Vec<String> = cfg.problems.clone();
    let has_passphrase = cfg.passphrase.is_some();
    let vault = Vault::new(cfg);
    let store = vault.store();
    let mut line = match store.protection() {
        Ok(None) => format!(
            "no vault in {} (`oscar vault add <origin>` creates one)",
            store.dir().display()
        ),
        Ok(Some(protection)) => {
            if protection == Protection::KeyFile && has_passphrase {
                notes.push(
                    "OSCAR_VAULT_PASSPHRASE is set but the vault uses a key file; `oscar vault \
                     passphrase` switches"
                        .into(),
                );
            }
            match store.load() {
                Ok(contents) => format!(
                    "{} login(s){} in {}, {}",
                    contents.logins.len(),
                    match (contents.cards.len(), contents.addresses.len()) {
                        (0, 0) => String::new(),
                        (cards, addresses) => {
                            format!(", {cards} card(s), {addresses} address(es)")
                        }
                    },
                    store.dir().display(),
                    protection.describe()
                ),
                Err(e) => format!(
                    "{}, {}: CANNOT OPEN: {e}",
                    store.dir().display(),
                    protection.describe()
                ),
            }
        }
        Err(e) => format!("{}: CANNOT READ: {e}", store.dir().display()),
    };
    line.push_str(&if backends.is_empty() {
        "; no password-manager backends".to_string()
    } else {
        format!("; backends: {}", backends.join(", "))
    });
    let detected: Vec<&str> = vault
        .detected()
        .iter()
        .map(|kind| match kind {
            BackendKind::OnePassword => "op",
            BackendKind::Bitwarden => "bw",
            BackendKind::BitwardenSecrets => "bws",
            BackendKind::Command => "command",
        })
        .collect();
    if !detected.is_empty() {
        line.push_str(&format!(
            "; found {} on PATH (offered for unlocking once in terminal chats)",
            detected.join(" and ")
        ));
    }
    notes.extend(store.problems());
    for note in notes {
        line.push_str(&format!(" — {note}"));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::line_input::TerminalBusy;

    #[test]
    fn a_declined_hidden_prompt_says_why_to_both_sides() {
        let note = declined_note("Save the login for example.org", TerminalBusy::Editing);
        assert!(note.contains("example.org"), "{note}");
        assert!(note.contains("did not"), "{note}");
        assert!(note.contains("shows on screen"), "{note}");
        let reason = declined_reason(TerminalBusy::Paused);
        assert!(reason.contains("not shown"), "{reason}");
        assert!(reason.contains("ask again"), "{reason}");
    }
}
