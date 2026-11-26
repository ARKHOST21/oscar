//! `oscar auth`: sign in to subscription providers, sign out, and show the
//! state of every sign-in.
//!
//! Device-code sign-ins work on any machine: the address and code are
//! printed, and the browser can be on another device. The browser sign-in
//! for openai-codex waits for OpenAI's redirect on localhost:1455; on a
//! machine without a local browser, forward that port over SSH or paste the
//! address the browser ended up on. Tokens are never printed.
//!
//! `oscar auth login openrouter` mints an OpenRouter key through its PKCE
//! flow and saves it in credentials.env. `oscar auth keys …` manages the
//! key pools (several keys for one provider), showing only each key's
//! place and fingerprint.

use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use oscar_providers::ProviderId;
use oscar_providers::oauth::{self, CodexMethod, Endpoints, LoginOptions, Notice};
use std::io::IsTerminal;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::config::{Credentials, FileConfig};
use oscar_providers::failover::{Cooldowns, fingerprint};

#[derive(Subcommand)]
pub enum AuthCmd {
    /// Sign in to a provider: openai-codex, qwen-oauth or minimax-oauth.
    Login {
        provider: String,
        /// openai-codex: sign in through the browser (PKCE; OpenAI redirects
        /// to localhost:1455) instead of with a device code.
        #[arg(long, conflicts_with = "import_codex_cli")]
        browser: bool,
        /// openai-codex: copy the Codex CLI's login (~/.codex/auth.json, or
        /// $CODEX_HOME/auth.json). That file is only read.
        #[arg(long)]
        import_codex_cli: bool,
        /// Print the sign-in address without trying to open a browser.
        #[arg(long)]
        no_browser: bool,
        /// minimax-oauth: `global` (minimax.io) or `cn` (minimaxi.com).
        #[arg(long, default_value = "global")]
        region: String,
        /// Seconds to wait for the sign-in to complete.
        #[arg(long, default_value_t = 600)]
        timeout: u64,
    },
    /// Forget a provider's saved sign-in.
    Logout { provider: String },
    /// Sign-in state of every subscription provider.
    Status,
    /// Several keys for one provider (a pool, tried in turn when one is
    /// rate-limited or refused): list, add, remove, reset cooldowns, change
    /// the order. Keys live in credentials.env (`VAR`, `VAR_2` … `VAR_16`);
    /// they are never shown, only their place and a fingerprint.
    Keys {
        #[command(subcommand)]
        cmd: KeysCmd,
    },
}

#[derive(Subcommand)]
pub enum KeysCmd {
    /// The provider's keys in the order they are tried, each with the
    /// variable it is in, a fingerprint and whether it is cooling down.
    List { provider: String },
    /// Add a key as the next numbered variable. The key is read from the
    /// first line of stdin, or asked for hidden on a terminal; never from
    /// the command line. `--oauth` (OpenRouter) mints a key in the browser.
    Add {
        provider: String,
        /// Mint the key through the provider's sign-in (OpenRouter's PKCE).
        #[arg(long)]
        oauth: bool,
        /// Print the sign-in address without trying to open a browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Remove the key at a place in `list` (from credentials.env).
    Remove { provider: String, index: usize },
    /// Put a cooling-down key back in service now (all, without an index).
    Reset {
        provider: String,
        index: Option<usize>,
    },
    /// Move the key at `index` to `position` (1 = tried first).
    Priority {
        provider: String,
        index: usize,
        position: usize,
    },
}

/// How to sign in, as chosen on the command line or in setup.
pub struct LoginChoice {
    pub codex: CodexMethod,
    pub open_browser: bool,
    pub region: String,
    pub timeout: Duration,
    /// Read pasted redirect addresses from stdin while the browser flow
    /// waits. Off inside setup, whose prompts read stdin afterwards.
    pub paste: bool,
}

impl Default for LoginChoice {
    fn default() -> Self {
        Self {
            codex: CodexMethod::DeviceCode,
            open_browser: true,
            region: "global".into(),
            timeout: Duration::from_secs(600),
            paste: false,
        }
    }
}

pub fn parse_oauth_provider(value: &str) -> Result<ProviderId> {
    let provider = ProviderId::parse(value)
        .ok_or_else(|| anyhow!("unknown provider `{value}`; known: {}", ProviderId::ids()))?;
    if provider.spec().auth == oscar_providers::Auth::Program {
        bail!(
            "{provider} signs in with Claude Code's own sign-in, never Oscar's: run `claude` once \
             and sign in with /login, then `oscar model set {provider}:sonnet`"
        );
    }
    if !provider.spec().is_oauth() {
        bail!(
            "{provider} does not use a sign-in; it takes an API key ({}). Run `oscar setup --provider {provider}`",
            provider.spec().key_env
        );
    }
    Ok(provider)
}

/// The providers that sign in, in table order.
pub fn oauth_providers() -> impl Iterator<Item = ProviderId> {
    ProviderId::listed().filter(|p| p.spec().is_oauth())
}

/// A browser can be opened here: not over SSH, and a display on Linux.
fn graphical() -> bool {
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    if set("SSH_CONNECTION") || set("SSH_TTY") {
        return false;
    }
    cfg!(target_os = "macos") || set("DISPLAY") || set("WAYLAND_DISPLAY")
}

fn open_browser(url: &str) -> bool {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

/// Run one sign-in and save the tokens. Prints the steps to stderr.
pub async fn login(home: &Path, provider: ProviderId, choice: LoginChoice) -> Result<()> {
    let endpoints = Endpoints::from_env(&|k| std::env::var(k).ok());
    let browser_ok = choice.open_browser && graphical();
    let paste = choice.paste;
    let notify: Arc<dyn Fn(Notice) + Send + Sync> = Arc::new(move |notice| match notice {
        Notice::DeviceCode { uri, code } => {
            eprintln!("\nTo sign in, open this address in a browser (on any device):");
            eprintln!("  {uri}");
            eprintln!("and enter the code:");
            eprintln!("  {code}\n");
            if browser_ok && open_browser(&uri) {
                eprintln!("(opened your browser)");
            }
            eprintln!("Waiting for the sign-in to be approved (Ctrl-C to cancel)...");
        }
        Notice::Browser { url, redirect } => {
            eprintln!("\nOpen this address to sign in:\n  {url}\n");
            if browser_ok && open_browser(&url) {
                eprintln!("(opened your browser)");
            }
            let port = redirect
                .rsplit(':')
                .next()
                .and_then(|rest| rest.split('/').next())
                .unwrap_or("1455")
                .to_string();
            eprintln!(
                "The browser will be sent to {redirect}.\n\
                 If that browser runs on another machine, forward the port first:\n  \
                 ssh -L {port}:localhost:{port} <this host>"
            );
            if paste {
                eprintln!(
                    "or, after signing in, paste the full address from the browser's address bar here."
                );
            }
            eprintln!("Waiting for the sign-in (Ctrl-C to cancel)...");
        }
        Notice::Info(text) => eprintln!("note: {text}"),
    });
    let mut options = LoginOptions::new(endpoints.clone(), notify);
    options.codex = choice.codex;
    options.region = choice.region;
    options.timeout = choice.timeout;
    if provider.spec().auth.oauth() == Some(oscar_providers::OAuthFlow::Codex)
        && choice.codex == CodexMethod::Browser
        && choice.paste
    {
        options.paste = Some(stdin_lines());
    }
    if choice.codex == CodexMethod::DeviceCode
        && provider.spec().auth.oauth() == Some(oscar_providers::OAuthFlow::Codex)
        && endpoints.codex_cli_auth.is_file()
    {
        eprintln!(
            "note: a Codex CLI login exists at {}; `oscar auth login openai-codex --import-codex-cli` copies it instead",
            endpoints.codex_cli_auth.display()
        );
    }
    let source = oauth::login(home, provider, options)
        .await
        .map_err(|e| anyhow!("{provider}: {e}"))?;
    let path = oauth::token_path(home, provider);
    eprintln!(
        "signed in to {provider} ({}); saved to {} (mode 600)",
        source.replace('_', " "),
        path.display()
    );
    Ok(())
}

/// Lines typed at the terminal, for pasting a redirect address. The reader
/// thread ends with the process.
fn stdin_lines() -> tokio::sync::mpsc::Receiver<String> {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    std::thread::spawn(move || {
        use std::io::BufRead;
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            if tx.blocking_send(line).is_err() {
                break;
            }
        }
    });
    rx
}

/// Mint an OpenRouter key through its PKCE flow (the browser signs in at
/// OpenRouter; the key it returns is the user's own, revocable at
/// openrouter.ai/keys). Never printed.
async fn openrouter_login(
    home: &Path,
    open: bool,
    timeout: Duration,
) -> Result<oscar_core::Secret> {
    let base = crate::secret_refs::env_var(home, "OPENROUTER_BASE_URL")
        .unwrap_or_else(|| ProviderId::OpenRouter.spec().default_base.to_string());
    let browser_ok = open && graphical();
    let notify: Arc<dyn Fn(Notice) + Send + Sync> = Arc::new(move |notice| match notice {
        Notice::Browser { url, redirect } => {
            eprintln!("\nOpen this address to sign in to OpenRouter and create a key:\n  {url}\n");
            if browser_ok && open_browser(&url) {
                eprintln!("(opened your browser)");
            }
            let port = redirect
                .rsplit(':')
                .next()
                .and_then(|rest| rest.split('/').next())
                .unwrap_or("0")
                .to_string();
            eprintln!(
                "The browser comes back to {redirect}. If it runs on another machine, forward \
                 the port first (ssh -L {port}:localhost:{port} <this host>), or paste the \
                 address it ends on (or the code it shows) here."
            );
            eprintln!("Waiting (Ctrl-C to cancel)...");
        }
        Notice::Info(text) => eprintln!("note: {text}"),
        Notice::DeviceCode { .. } => {}
    });
    let mut login = oauth::OpenRouterLogin::for_base(&base, notify);
    login.timeout = timeout;
    if std::io::stdin().is_terminal() {
        login.paste = Some(stdin_lines());
    }
    oauth::openrouter_key(login)
        .await
        .map_err(|e| anyhow!("openrouter: {e}"))
}

pub async fn run(home: &Path, cmd: AuthCmd) -> Result<()> {
    match cmd {
        AuthCmd::Keys { cmd } => keys(home, cmd).await,
        AuthCmd::Login {
            provider,
            no_browser,
            timeout,
            ..
        } if ProviderId::parse(&provider) == Some(ProviderId::OpenRouter) => {
            let key = openrouter_login(
                home,
                !no_browser && std::io::stderr().is_terminal(),
                Duration::from_secs(timeout.max(1)),
            )
            .await?;
            let var = save_key(home, ProviderId::OpenRouter.spec().key_env, key.expose())?;
            println!(
                "openrouter: a new key was created and saved as {var} in {} (mode 600)",
                Credentials::path(home).display()
            );
            Ok(())
        }
        AuthCmd::Login {
            provider,
            browser,
            import_codex_cli,
            no_browser,
            region,
            timeout,
        } => {
            let provider = parse_oauth_provider(&provider)?;
            let is_codex = provider.spec().auth.oauth() == Some(oscar_providers::OAuthFlow::Codex);
            if (browser || import_codex_cli) && !is_codex {
                bail!("--browser and --import-codex-cli apply to openai-codex only");
            }
            if !matches!(region.as_str(), "global" | "cn") {
                bail!("--region must be global or cn");
            }
            let choice = LoginChoice {
                codex: if import_codex_cli {
                    CodexMethod::ImportCli
                } else if browser {
                    CodexMethod::Browser
                } else {
                    CodexMethod::DeviceCode
                },
                open_browser: !no_browser && std::io::stderr().is_terminal(),
                region,
                timeout: Duration::from_secs(timeout.max(1)),
                paste: true,
            };
            login(home, provider, choice).await
        }
        AuthCmd::Logout { provider } => {
            let provider = parse_oauth_provider(&provider)?;
            let path = oauth::token_path(home, provider);
            if oauth::remove(home, provider).map_err(|e| anyhow!("{}: {e}", path.display()))? {
                println!("signed out of {provider} (removed {})", path.display());
            } else {
                println!("{provider} was not signed in");
            }
            Ok(())
        }
        AuthCmd::Status => {
            for provider in oauth_providers() {
                let state = oauth::login_state(home, provider);
                let path = oauth::token_path(home, provider);
                let location = match state {
                    oauth::LoginState::NotSignedIn => String::new(),
                    _ => format!("  ({})", path.display()),
                };
                println!(
                    "{:<15} {}{location}",
                    provider.id(),
                    crate::visible_inline(&state.label())
                );
            }
            Ok(())
        }
    }
}

// ---- key pools -------------------------------------------------------------------------

/// A provider whose keys are pooled: its table row (requests and cooldowns
/// go by it), its name, and the variable its keys are numbered after.
struct PoolOwner {
    id: ProviderId,
    label: String,
    var: String,
}

fn pool_owner(home: &Path, value: &str) -> Result<PoolOwner> {
    use crate::model_config::ProviderChoice;
    let file = FileConfig::load(home).map_err(|e| anyhow!(e))?;
    match crate::model_config::parse_provider(value, file.as_ref()) {
        Some(ProviderChoice::Builtin(id)) => {
            let var = id.spec().key_env;
            if var.is_empty() {
                bail!("{id} takes no API key (it signs in: `oscar auth login {id}`)");
            }
            Ok(PoolOwner {
                id,
                label: id.id().to_string(),
                var: var.to_string(),
            })
        }
        Some(choice @ ProviderChoice::Custom(_)) => {
            let ProviderChoice::Custom(custom) = &choice else {
                bail!("unknown provider `{value}`")
            };
            let var = custom.key_env.clone().ok_or_else(|| {
                anyhow!(
                    "[providers.{}] has no key_env; set one to keep keys in credentials.env",
                    custom.name
                )
            })?;
            Ok(PoolOwner {
                id: choice.id(),
                label: custom.name.clone(),
                var,
            })
        }
        Some(ProviderChoice::Moa) => bail!(
            "moa is a mixture of other models and takes no key of its own; add the keys of \
             its models' providers"
        ),
        None => bail!(
            "unknown provider `{value}`; known: {}",
            crate::model_config::known_providers(file.as_ref())
        ),
    }
}

/// The variables a pool lives in, in order: `VAR`, `VAR_2` … `VAR_16`.
fn slots(var: &str) -> Vec<String> {
    std::iter::once(var.to_string())
        .chain((2..=crate::failover::POOL_MAX).map(|i| format!("{var}_{i}")))
        .collect()
}

/// One key of a pool as listed: where it is, and its fingerprint.
struct Listed {
    var: String,
    print: String,
    /// In the environment (not editable here).
    from_env: bool,
    value: String,
}

/// The pool in the order requests try it (the environment wins over
/// credentials.env for the same variable, as everywhere).
fn listed(home: &Path, owner: &PoolOwner, credentials: &Credentials) -> Vec<Listed> {
    let env = |name: &str| crate::secret_refs::env_var(home, name).filter(|v| !v.trim().is_empty());
    let mut out: Vec<Listed> = Vec::new();
    for var in slots(&owner.var) {
        let (value, from_env) = match env(&var) {
            Some(v) => (v, true),
            None => match credentials.get(&var) {
                Some(v) => (v.to_string(), false),
                None => continue,
            },
        };
        let value = value.trim().to_string();
        if value.is_empty() || out.iter().any(|l| l.value == value) {
            continue;
        }
        out.push(Listed {
            print: fingerprint(owner.id, &value),
            var,
            from_env,
            value,
        });
    }
    out
}

/// Write `keys` to credentials.env as `VAR`, `VAR_2`, … in this order,
/// clearing the slots after them.
fn repack(credentials: &mut Credentials, var: &str, keys: &[String]) {
    for (i, slot) in slots(var).iter().enumerate() {
        match keys.get(i) {
            Some(key) => credentials.set(slot, key),
            None => {
                credentials.remove(slot);
            }
        }
    }
}

/// Save `key` in the first free slot of `var`'s pool in credentials.env;
/// the variable it went to. A key already there is not saved twice.
fn save_key(home: &Path, var: &str, key: &str) -> Result<String> {
    let mut credentials = Credentials::load(home).map_err(|e| anyhow!(e))?;
    let key = key.trim();
    if key.is_empty() {
        bail!("the key is empty");
    }
    for slot in slots(var) {
        if credentials.get(&slot) == Some(key) {
            bail!("that key is already saved as {slot}");
        }
    }
    let slot = slots(var)
        .into_iter()
        .find(|s| !credentials.contains(s))
        .ok_or_else(|| {
            anyhow!(
                "{var} already has {} keys, the most a pool takes",
                crate::failover::POOL_MAX
            )
        })?;
    credentials.set(&slot, key);
    credentials.save().map_err(|e| anyhow!(e))?;
    Ok(slot)
}

fn remaining(until: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let left = until.saturating_sub(now);
    if left >= 120 {
        format!("{}m", left.div_ceil(60))
    } else {
        format!("{left}s")
    }
}

async fn keys(home: &Path, cmd: KeysCmd) -> Result<()> {
    let cooldowns = Cooldowns::at(Cooldowns::file(home));
    let no_key =
        |i: usize, label: &str| anyhow!("no key #{i} (see `oscar auth keys list {label}`)");
    match cmd {
        KeysCmd::List { provider } => {
            let owner = pool_owner(home, &provider)?;
            let credentials = Credentials::load(home).map_err(|e| anyhow!(e))?;
            let pool = listed(home, &owner, &credentials);
            if pool.is_empty() {
                println!(
                    "{}: no keys; add one with `oscar auth keys add {}`",
                    owner.label, owner.label
                );
                return Ok(());
            }
            println!(
                "{} ({} key(s), tried in this order):",
                owner.label,
                pool.len()
            );
            for (i, key) in pool.iter().enumerate() {
                let state = cooldowns
                    .get(owner.id, &key.print)
                    .map(|c| format!("  cooling down {}: {}", remaining(c.until), c.reason))
                    .unwrap_or_default();
                println!(
                    "  #{} {:<28} {}{}{state}",
                    i + 1,
                    key.var,
                    key.print,
                    if key.from_env { "  (environment)" } else { "" }
                );
            }
            Ok(())
        }
        KeysCmd::Add {
            provider,
            oauth,
            no_browser,
        } => {
            let owner = pool_owner(home, &provider)?;
            let key = if oauth {
                if owner.id != ProviderId::OpenRouter || owner.label != "openrouter" {
                    bail!("--oauth mints keys for openrouter only");
                }
                openrouter_login(
                    home,
                    !no_browser && std::io::stderr().is_terminal(),
                    Duration::from_secs(600),
                )
                .await?
                .expose()
                .to_string()
            } else if std::io::stdin().is_terminal() {
                crate::setup::read_hidden(&format!("Key for {} (input hidden): ", owner.label))?
            } else {
                let mut line = String::new();
                std::io::BufRead::read_line(&mut std::io::stdin().lock(), &mut line)?;
                line.trim().to_string()
            };
            let var = save_key(home, &owner.var, &key)?;
            let print = fingerprint(owner.id, key.trim());
            println!(
                "added a key for {} as {var} ({print}) in {} (mode 600)",
                owner.label,
                Credentials::path(home).display()
            );
            Ok(())
        }
        KeysCmd::Remove { provider, index } => {
            let owner = pool_owner(home, &provider)?;
            let mut credentials = Credentials::load(home).map_err(|e| anyhow!(e))?;
            let pool = listed(home, &owner, &credentials);
            let key = pool
                .get(index.wrapping_sub(1))
                .ok_or_else(|| no_key(index, &owner.label))?;
            if key.from_env {
                bail!(
                    "key #{index} comes from the environment ({}); unset it there",
                    key.var
                );
            }
            let (var, print) = (key.var.clone(), key.print.clone());
            let rest: Vec<String> = pool
                .iter()
                .filter(|k| !k.from_env && k.var != var)
                .map(|k| k.value.clone())
                .collect();
            repack(&mut credentials, &owner.var, &rest);
            credentials.save().map_err(|e| anyhow!(e))?;
            cooldowns.clear(owner.id, &print);
            println!("removed key #{index} ({print}) of {}", owner.label);
            Ok(())
        }
        KeysCmd::Reset { provider, index } => {
            let owner = pool_owner(home, &provider)?;
            let credentials = Credentials::load(home).map_err(|e| anyhow!(e))?;
            let pool = listed(home, &owner, &credentials);
            let chosen: Vec<&Listed> = match index {
                Some(i) => vec![
                    pool.get(i.wrapping_sub(1))
                        .ok_or_else(|| no_key(i, &owner.label))?,
                ],
                None => pool.iter().collect(),
            };
            let mut cleared = 0;
            for key in chosen {
                if cooldowns.get(owner.id, &key.print).is_some() {
                    cleared += 1;
                }
                cooldowns.clear(owner.id, &key.print);
            }
            println!(
                "{}: {cleared} key(s) were cooling down; all are back in service",
                owner.label
            );
            Ok(())
        }
        KeysCmd::Priority {
            provider,
            index,
            position,
        } => {
            let owner = pool_owner(home, &provider)?;
            let mut credentials = Credentials::load(home).map_err(|e| anyhow!(e))?;
            let pool = listed(home, &owner, &credentials);
            if pool.iter().any(|k| k.from_env) {
                bail!(
                    "some of {}'s keys come from the environment; their order is set there",
                    owner.label
                );
            }
            if index == 0 || index > pool.len() {
                return Err(no_key(index, &owner.label));
            }
            let mut order: Vec<String> = pool.iter().map(|k| k.value.clone()).collect();
            let moved = order.remove(index - 1);
            let at = position.clamp(1, order.len() + 1) - 1;
            order.insert(at, moved);
            repack(&mut credentials, &owner.var, &order);
            credentials.save().map_err(|e| anyhow!(e))?;
            println!(
                "{}: key #{index} is now #{} (tried {})",
                owner.label,
                at + 1,
                if at == 0 {
                    "first"
                } else {
                    "after the others above it"
                }
            );
            Ok(())
        }
    }
}
