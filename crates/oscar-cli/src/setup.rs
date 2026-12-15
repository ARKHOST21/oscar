//! `oscar setup` and `oscar model`.
//!
//! Setup is interactive on a terminal and scriptable otherwise. Providers
//! are offered by group (subscriptions, model APIs, aggregators, clouds,
//! local). An API key comes from a hidden prompt, from stdin
//! (`--key-stdin`), or from the provider's environment variable — never from
//! argv — and is written only to `credentials.env` (0600). Subscription
//! providers sign in instead (`oscar auth login`), and the clouds use their
//! own credentials. Nothing is written until the configuration has been
//! verified with one small live request, unless the user says so.

use crate::auth_cmd::{self, LoginChoice};
use crate::config::{Credentials, FileConfig, Flags, Settings, Source};
use crate::{Cli, ModelCmd, visible_inline};
use anyhow::{Result, anyhow, bail};
use oscar_providers::oauth::{self, CodexMethod, Endpoints};
use oscar_providers::{
    Auth, Catalog, CatalogSource, Credential, OAuthFlow, ProviderId, ProviderSpec, Target, catalog,
    normalize_model,
};
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

static NON_INTERACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `oscar setup --non-interactive`: never ask, as without a terminal.
pub fn set_non_interactive() {
    NON_INTERACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Both ends of the conversation are a terminal (and asking is allowed).
pub fn terminal() -> bool {
    !NON_INTERACTIVE.load(std::sync::atomic::Ordering::Relaxed)
        && std::io::stdin().is_terminal()
        && std::io::stderr().is_terminal()
}

pub(crate) fn ask(prompt: &str) -> Result<String> {
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line)? == 0 {
        bail!("input closed");
    }
    Ok(line.trim().to_string())
}

pub fn confirm(question: &str, default: bool) -> Result<bool> {
    let hint = if default { "[Y/n]" } else { "[y/N]" };
    loop {
        let answer = ask(&format!("{question} {hint} "))?;
        match answer.to_ascii_lowercase().as_str() {
            "" => return Ok(default),
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => eprintln!("Please answer y or n."),
        }
    }
}

/// Read a line with terminal echo off (`stty -echo`), restoring echo after.
/// Echo is switched off *before* the prompt is printed: anything typed after
/// the prompt appears is hidden, however fast it arrives.
pub(crate) fn read_hidden(prompt: &str) -> Result<String> {
    use std::process::{Command, Stdio};
    let stty = |arg: &str| {
        Command::new("stty")
            .arg(arg)
            .stdin(Stdio::inherit())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };
    struct Echo(bool);
    impl Drop for Echo {
        fn drop(&mut self) {
            if self.0 {
                let _ = std::process::Command::new("stty")
                    .arg("echo")
                    .stdin(std::process::Stdio::inherit())
                    .status();
            }
        }
    }
    let hidden = stty("-echo");
    let _restore = Echo(hidden);
    if !hidden {
        eprint!("(could not hide input; it will be visible) ");
    }
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    eprintln!();
    Ok(line.trim().to_string())
}

pub(crate) fn cache_dir(home: &Path) -> PathBuf {
    home.join("cache")
}

/// The listed providers in picker order: by group, then table order.
pub(crate) fn picker_order() -> Vec<ProviderId> {
    let mut providers: Vec<ProviderId> = ProviderId::listed().collect();
    providers.sort_by_key(|p| p.spec().group);
    providers
}

fn choose_provider(current: Option<ProviderId>) -> Result<ProviderId> {
    let providers = picker_order();
    let mut group = None;
    for (i, provider) in providers.iter().enumerate() {
        let spec = provider.spec();
        if group != Some(spec.group) {
            group = Some(spec.group);
            eprintln!("\n{}:", spec.group.label());
        }
        eprintln!(
            "  {:>2}) {:<24} {}",
            i + 1,
            spec.id,
            visible_inline(spec.description)
        );
    }
    let default = current.unwrap_or(ProviderId::OpenCodeGo);
    loop {
        let answer = ask(&format!("\nProvider [{default}]: "))?;
        if answer.is_empty() {
            return Ok(default);
        }
        if let Ok(n) = answer.parse::<usize>()
            && (1..=providers.len()).contains(&n)
        {
            return Ok(providers[n - 1]);
        }
        if let Some(provider) = ProviderId::parse(&answer) {
            return Ok(provider);
        }
        eprintln!("Choose a number or a provider id (e.g. opencode-go, openai-codex, deepseek).");
    }
}

fn print_catalog(catalog: &Catalog, current: Option<&str>, numbered: bool) -> Vec<String> {
    let mut usable = Vec::new();
    for entry in &catalog.entries {
        let marker = if Some(entry.id.as_str()) == current {
            "  (current)"
        } else {
            ""
        };
        match entry.problem() {
            None => {
                usable.push(entry.id.clone());
                let index = if numbered {
                    format!("{:>3})", usable.len())
                } else {
                    // Same width as "  1)" so ids line up with the "  -  " rows.
                    "    ".into()
                };
                // The lab that makes it (routers serve many), then the API.
                let note = match oscar_providers::maker(&entry.id) {
                    Some(lab) => format!("{lab} · {}", entry.mode.label()),
                    None => entry.mode.label().to_string(),
                };
                println!("{index} {:<36} {note}{marker}", visible_inline(&entry.id));
            }
            Some(problem) => println!(
                "  -  {:<36} cannot be used: {problem}{marker}",
                visible_inline(&entry.id)
            ),
        }
    }
    usable
}

fn choose_model(catalog: &Catalog, current: Option<&str>) -> Result<String> {
    eprintln!(
        "\nModels from {} ({}):",
        catalog.provider,
        catalog.source.label()
    );
    if let Some(note) = &catalog.note {
        eprintln!("  note: {}", visible_inline(note));
    }
    let usable = print_catalog(catalog, current, true);
    let preferred = if catalog.provider == ProviderId::OpenCodeGo {
        Some("deepseek-v4.1-flash")
    } else {
        None
    };
    let default = current
        .map(str::to_string)
        .or_else(|| {
            preferred
                .filter(|p| usable.iter().any(|u| u == p))
                .map(str::to_string)
        })
        .or_else(|| usable.first().cloned());
    loop {
        let prompt = match &default {
            Some(d) => format!("Model [{d}]: "),
            None => "Model id: ".to_string(),
        };
        let answer = ask(&prompt)?;
        if answer.is_empty() {
            if let Some(d) = &default {
                return Ok(d.clone());
            }
            continue;
        }
        if let Ok(n) = answer.parse::<usize>()
            && (1..=usable.len()).contains(&n)
        {
            return Ok(usable[n - 1].clone());
        }
        return Ok(normalize_model(catalog.provider, &answer));
    }
}

/// Where commands run: on the machine (default) or in the workspace sandbox.
fn choose_sandbox(existing: Option<&FileConfig>, interactive: bool) -> Result<String> {
    let current = existing
        .and_then(|f| f.sandbox.clone())
        .unwrap_or_else(|| "host".into());
    if !interactive {
        return Ok(current);
    }
    eprintln!(
        "\nWhere may Oscar run commands?\n  \
         host       on this machine as you, with network — like a terminal. Commands go\n             \
         through the approval gate (next question); dangerous ones always ask; Oscar's own\n             \
         folder is off-limits.\n  \
         workspace  sandboxed: only the workspace folder exists, no network."
    );
    loop {
        let answer = ask(&format!("Sandbox [{current}]: "))?;
        let answer = if answer.is_empty() {
            current.clone()
        } else {
            answer
        };
        match answer.as_str() {
            "host" => return Ok(answer),
            "workspace" => {
                // Said now rather than at the first command: the sandbox
                // needs the kernel's user namespaces.
                let jail = oscar_tools::jail::Jail::detect(Path::new("/"));
                if jail.available() {
                    return Ok(answer);
                }
                eprintln!(
                    "The workspace sandbox cannot start on this machine, so every command \
                     would be refused: {}",
                    visible_inline(jail.unavailable_reason())
                );
                if confirm("Keep workspace anyway (and fix the machine later)?", false)? {
                    return Ok(answer);
                }
            }
            other => eprintln!("{other}: choose host or workspace."),
        }
    }
}

/// How calls that need approval are handled; `auto` unless the
/// configuration already says otherwise.
fn choose_approve(existing: Option<&FileConfig>, interactive: bool) -> Result<String> {
    let current = existing
        .and_then(|f| f.approve.clone())
        .unwrap_or_else(|| "auto".into());
    if !interactive {
        return Ok(current);
    }
    eprintln!(
        "\nHow should Oscar handle commands, writes and web or MCP calls that need approval?\n  \
         auto   run them and write each to the audit log (recommended). Dangerous commands\n         \
         (recursive deletes, force pushes, hard resets …) still ask you; refused ones\n         \
         stay refused.\n  \
         ask    ask you before each one.\n  \
         smart  a cheap model approves routine ones and refuses clearly harmful ones; the\n         \
         rest ask you.\n  \
         never  refuse them all.\n  \
         yolo   as auto, and dangerous commands run too, without asking (each in the audit\n         \
         log). Refused ones stay refused."
    );
    loop {
        let answer = ask(&format!("Approvals [{current}]: "))?;
        let answer = if answer.is_empty() {
            current.clone()
        } else {
            answer.to_ascii_lowercase()
        };
        match answer.as_str() {
            "auto" | "ask" | "smart" | "never" | "yolo" => return Ok(answer),
            other => eprintln!("{other}: choose auto, ask, smart, never or yolo."),
        }
    }
}

fn choose_workspace(existing: Option<&FileConfig>, sandbox: &str) -> Result<Option<String>> {
    let current = existing.and_then(|f| f.workspace.clone());
    eprintln!("\n{}", workspace_help(sandbox));
    let prompt = match &current {
        Some(w) => format!(
            "Workspace directory [{w}] (Enter keeps it, `-` to use the directory you start oscar in): "
        ),
        None => "Workspace directory (Enter: the directory you start oscar in): ".to_string(),
    };
    loop {
        let answer = ask(&prompt)?;
        if answer.is_empty() {
            return Ok(current);
        }
        if answer == "-" {
            return Ok(None);
        }
        match PathBuf::from(&answer).canonicalize() {
            Ok(path) if path.is_dir() => return Ok(Some(path.display().to_string())),
            _ => eprintln!("{answer} is not an existing directory."),
        }
    }
}

/// What the workspace means in the sandbox mode just chosen.
fn workspace_help(sandbox: &str) -> &'static str {
    if sandbox == "workspace" {
        "The workspace is the folder Oscar works in: its file tools and shell can read and \
         change files there and nowhere else (the shell sees it as /work, with no network). \
         Leave it empty to use whichever folder you start `oscar` in."
    } else {
        "The workspace is the folder Oscar works in: commands start there and it is the \
         project Oscar looks at (in host mode the rest of the machine stays reachable, \
         through the approval gate). Leave it empty to use whichever folder you start \
         `oscar` in."
    }
}

/// Refuse models Oscar cannot drive; warn about ones the catalogue lacks.
pub(crate) fn check_model(catalog: &Catalog, target: &Target) -> Result<()> {
    if !target.mode().supported() {
        bail!(oscar_providers::registry::unsupported(target));
    }
    match catalog.find(&target.model) {
        Some(entry) if entry.tools == Some(false) => bail!(
            "{} does not accept tool calls (according to {}'s model list); Oscar needs tool calls",
            target.model,
            target.provider
        ),
        Some(_) => {}
        None if catalog.source != CatalogSource::Static => eprintln!(
            "note: {} is not in {}'s model list; the verification request will show whether it exists",
            visible_inline(&target.model),
            target.provider
        ),
        None => {}
    }
    Ok(())
}

/// What setup verifies and saves.
pub(crate) enum Obtained {
    /// A key; `source` is where it already lives (`None`: write it to
    /// credentials.env under `var`).
    Key {
        key: String,
        source: Option<Source>,
        var: &'static str,
    },
    /// A sign-in, AWS or Google credential, or none at all (a local server).
    Other(Credential),
}

impl Obtained {
    pub(crate) fn credential(&self) -> Credential {
        match self {
            Self::Key { key, .. } => Credential::Key(oscar_core::Secret::new(key.clone())),
            Self::Other(credential) => credential.clone(),
        }
    }

    /// A token for the model list.
    pub(crate) async fn listing_key(&self) -> Option<String> {
        match self {
            Self::Key { key, .. } => Some(key.clone()),
            Self::Other(Credential::Token(source)) => source
                .token(false)
                .await
                .ok()
                .map(|t| t.expose().to_string()),
            Self::Other(_) => None,
        }
    }
}

pub(crate) fn env_lookup(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// A key already in the environment or credentials.env, offered on a
/// terminal.
fn existing_key(
    spec: &ProviderSpec,
    credentials: &Credentials,
    interactive: bool,
) -> Result<Option<(String, Source, &'static str)>> {
    for name in spec.key_envs() {
        if let Some(key) = env_lookup(name)
            && (!interactive || confirm(&format!("Use {name} from the environment?"), true)?)
        {
            return Ok(Some((key, Source::Env(name.into()), name)));
        }
    }
    for name in spec.key_envs() {
        if let Some(key) = credentials.get(name)
            && (!interactive
                || confirm(
                    &format!(
                        "Keep the key already saved in {}?",
                        credentials.file().display()
                    ),
                    true,
                )?)
        {
            return Ok(Some((
                key.to_string(),
                Source::File(credentials.file().to_path_buf()),
                name,
            )));
        }
    }
    Ok(None)
}

/// How to sign in, asked on a terminal.
pub(crate) fn login_choice(flow: OAuthFlow) -> Result<LoginChoice> {
    let mut choice = LoginChoice::default();
    match flow {
        OAuthFlow::Codex => {
            eprintln!(
                "How do you want to sign in to ChatGPT?\n  \
                 1) with a code on any device (works over SSH)\n  \
                 2) in a browser on this machine\n  \
                 3) copy the Codex CLI's login (~/.codex/auth.json; that file is not changed)"
            );
            loop {
                match ask("Sign-in [1]: ")?.as_str() {
                    "" | "1" => break,
                    "2" => {
                        choice.codex = CodexMethod::Browser;
                        break;
                    }
                    "3" => {
                        choice.codex = CodexMethod::ImportCli;
                        break;
                    }
                    _ => eprintln!("Choose 1, 2 or 3."),
                }
            }
        }
        OAuthFlow::MiniMax => loop {
            match ask("Region: global (minimax.io) or cn (minimaxi.com) [global]: ")?.as_str() {
                "" | "global" => break,
                "cn" => {
                    choice.region = "cn".into();
                    break;
                }
                _ => eprintln!("Choose global or cn."),
            }
        },
        OAuthFlow::QwenCli => {}
    }
    Ok(choice)
}

/// The credential to verify and save: a key, a sign-in, AWS or Google
/// credentials. Keys never come from argv.
pub(crate) async fn obtain(
    provider: ProviderId,
    home: &Path,
    credentials: &Credentials,
    key_stdin: bool,
    interactive: bool,
) -> Result<Obtained> {
    let spec = provider.spec();
    if key_stdin {
        if spec.key_env.is_empty() {
            bail!(
                "{provider} takes no API key on stdin: {}",
                match spec.auth {
                    Auth::OAuth(_) => format!("sign in with `oscar auth login {provider}` first"),
                    _ => "it uses Google credentials (VERTEX_CREDENTIALS_PATH or gcloud)".into(),
                }
            );
        }
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        let key = line.trim().to_string();
        if key.is_empty() {
            bail!("no API key given for {provider}");
        }
        return Ok(Obtained::Key {
            key,
            source: None,
            var: spec.key_env,
        });
    }
    let hidden_prompt = |optional: bool| {
        format!(
            "Paste your {} API key ({}, input hidden{}): ",
            spec.display,
            spec.key_env,
            if optional { "; Enter for none" } else { "" }
        )
    };
    match spec.auth {
        Auth::Program => {
            let program = env_lookup(spec.base_env).unwrap_or_else(|| spec.default_base.into());
            if oscar_providers::claude_code::find_program(&program).is_none() {
                bail!(
                    "{} needs Claude Code: install it from {} and sign in once by running `claude` \
                     (Anthropic's own sign-in; Oscar never sees it)",
                    spec.display,
                    spec.signup_url
                );
            }
            eprintln!(
                "Oscar uses your own Claude Code. If you have not yet, sign in once by running \
                 `claude` (Anthropic's own sign-in; Oscar never sees it). It is for your own use: \
                 in chat gateways it answers only you. Claude Code's other ways of signing in \
                 work too: an ANTHROPIC_API_KEY (or its Bedrock or Vertex settings) in the \
                 environment Oscar runs in is left for it to use, which suits unattended use \
                 (gateways, scheduled jobs, scripts) better than a subscription."
            );
            Ok(Obtained::Other(Credential::None))
        }
        Auth::Key | Auth::OptionalKey => {
            let optional = spec.auth == Auth::OptionalKey;
            if let Some((key, source, var)) = existing_key(spec, credentials, interactive)? {
                return Ok(Obtained::Key {
                    key,
                    source: Some(source),
                    var,
                });
            }
            if interactive {
                let key = read_hidden(&hidden_prompt(optional))?;
                if key.is_empty() {
                    if optional {
                        return Ok(Obtained::Other(Credential::None));
                    }
                    bail!("no API key given for {provider}");
                }
                return Ok(Obtained::Key {
                    key,
                    source: None,
                    var: spec.key_env,
                });
            }
            if optional {
                return Ok(Obtained::Other(Credential::None));
            }
            bail!(
                "{} is not set: pipe the key with --key-stdin, export {}, or add it to {}",
                spec.key_env,
                spec.key_env,
                credentials.file().display()
            );
        }
        Auth::OAuth(flow) => {
            if let Some((key, source, var)) = existing_key(spec, credentials, interactive)? {
                return Ok(Obtained::Key {
                    key,
                    source: Some(source),
                    var,
                });
            }
            let state = oauth::login_state(home, provider);
            let usable = matches!(
                state,
                oauth::LoginState::SignedIn { .. }
                    | oauth::LoginState::Expired {
                        refreshable: true,
                        ..
                    }
            );
            let keep = usable
                && (!interactive
                    || confirm(
                        &format!("Keep the current {provider} sign-in ({})?", state.label()),
                        true,
                    )?);
            if !keep {
                if !interactive {
                    bail!(crate::config::not_signed_in(provider));
                }
                auth_cmd::login(home, provider, login_choice(flow)?).await?;
            }
            let source = oauth::StoreSource::new(home, provider, Endpoints::from_env(&env_lookup))
                .ok_or_else(|| anyhow!("{provider} has no sign-in flow"))?;
            Ok(Obtained::Other(Credential::Token(Arc::new(source))))
        }
        Auth::Aws => {
            if let Some((key, source, var)) = existing_key(spec, credentials, interactive)? {
                return Ok(Obtained::Key {
                    key,
                    source: Some(source),
                    var,
                });
            }
            let region = oscar_providers::bedrock::region(&env_lookup);
            match oscar_providers::bedrock::AwsCredentials::resolve(&env_lookup, &region) {
                Ok(creds) => {
                    eprintln!(
                        "Using AWS credentials ({}), region {region}.",
                        visible_inline(&creds.source)
                    );
                    Ok(Obtained::Other(Credential::Aws(creds)))
                }
                Err(why) if interactive => {
                    eprintln!("{why}");
                    let key = read_hidden(&hidden_prompt(false))?;
                    if key.is_empty() {
                        bail!(why);
                    }
                    Ok(Obtained::Key {
                        key,
                        source: None,
                        var: spec.key_env,
                    })
                }
                Err(why) => bail!(why),
            }
        }
        Auth::Google => {
            let auth = oscar_providers::vertex::GoogleAuth::resolve(&env_lookup)
                .map_err(|e| anyhow!(e))?;
            eprintln!(
                "Using Google credentials from {} (project {}, region {}).",
                auth.source, auth.project, auth.region
            );
            Ok(Obtained::Other(Credential::Token(Arc::new(auth))))
        }
    }
}

/// Interactive or scripted setup. Returns whether to start a chat afterwards.
pub async fn setup(
    cli: &Cli,
    home: &Path,
    existing: Option<&FileConfig>,
    key_stdin: bool,
    skip_verify: bool,
) -> Result<bool> {
    setup_provider(cli, home, existing, key_stdin, skip_verify, false).await?;
    Ok(terminal() && !key_stdin && confirm("Start a chat now?", true)?)
}

/// The provider part of setup: provider, credential, base URL, model,
/// verification, sandbox and workspace, written once verified. `quick`:
/// only the provider and the model are asked; the sandbox, approvals and
/// workspace stay as they are.
pub async fn setup_provider(
    cli: &Cli,
    home: &Path,
    existing: Option<&FileConfig>,
    key_stdin: bool,
    skip_verify: bool,
    quick: bool,
) -> Result<()> {
    let interactive = terminal() && !key_stdin;
    let mut credentials = Credentials::load(home).map_err(|e| anyhow!(e))?;
    let existing_provider = existing
        .and_then(|f| f.provider.as_deref())
        .and_then(ProviderId::parse);

    // 1. Provider (`-m provider:model` names both).
    let (flag_provider, flag_model) = crate::model_flags(cli);
    let provider = match &flag_provider {
        Some(p) => ProviderId::parse(p)
            .ok_or_else(|| anyhow!("unknown provider `{p}`; known: {}", ProviderId::ids()))?,
        None if interactive => choose_provider(existing_provider)?,
        None => bail!(
            "oscar setup without a terminal needs --provider ({}), --model, and the API key \
             on stdin (--key-stdin) or in the provider's key variable (sign-in providers: run \
             `oscar auth login <provider>` first)",
            ProviderId::ids()
        ),
    };
    let spec = provider.spec();
    let same_provider = existing_provider == Some(provider);
    if interactive {
        eprintln!("\n{} — {}", spec.display, visible_inline(spec.description));
        match spec.auth {
            Auth::OAuth(_) => eprintln!(
                "  sign-in; tokens are kept in {}",
                oauth::token_path(home, provider).display()
            ),
            Auth::Aws => eprintln!(
                "  AWS credentials, or a Bedrock API key in {}",
                spec.key_env
            ),
            Auth::Google => {
                eprintln!("  Google service-account key or gcloud application-default credentials")
            }
            _ => eprintln!("  key variable {}", spec.key_env),
        }
        if !spec.signup_url.is_empty() {
            eprintln!("  {}", spec.signup_url);
        }
    }

    // 2. Credential.
    let obtained = obtain(provider, home, &credentials, key_stdin, interactive).await?;

    // 3. Base URL (stored only when given; the provider default and URLs
    // implied by the credential or environment are not written).
    let existing_base = existing
        .filter(|_| same_provider)
        .and_then(|f| f.base_url.clone());
    let implied = Settings::resolve(
        home,
        &Flags {
            provider: Some(provider.id().to_string()),
            ..Flags::default()
        },
        &env_lookup,
        None,
        &credentials,
    )
    .ok()
    .and_then(|s| s.base)
    .map(|(b, _)| b)
    .unwrap_or_default();
    let base = match &cli.base_url {
        Some(b) => Some(b.trim().to_string()),
        None if interactive => {
            let current = existing_base.clone().unwrap_or_else(|| implied.clone());
            loop {
                let prompt = if current.is_empty() {
                    format!("Base URL ({} needs one): ", spec.display)
                } else {
                    format!("Base URL [{current}] (Enter keeps it): ")
                };
                let answer = ask(&prompt)?;
                if !answer.is_empty() {
                    break Some(answer);
                }
                if !current.is_empty() {
                    break existing_base;
                }
            }
        }
        None => existing_base,
    }
    .filter(|b| !b.is_empty() && b.trim_end_matches('/') != spec.default_base);
    let effective_base = base
        .clone()
        .or_else(|| (!implied.is_empty()).then(|| implied.clone()));
    if spec.base_required && effective_base.is_none() {
        bail!(
            "{provider} needs a base URL: pass --base-url or set {}",
            spec.base_env
        );
    }

    // 4. Model, from the live list when it can be fetched.
    let listing_key = obtained.listing_key().await;
    let catalog = catalog(
        provider,
        effective_base.as_deref(),
        listing_key.as_deref(),
        Some(&cache_dir(home)),
        true,
    )
    .await;
    let existing_model = existing
        .filter(|_| same_provider)
        .and_then(|f| f.model.clone());
    let model = match &flag_model {
        Some(m) => normalize_model(provider, m),
        None if interactive => choose_model(&catalog, existing_model.as_deref())?,
        None => bail!(
            "oscar setup without a terminal needs --model <id> (see `oscar model list --provider {provider}`)"
        ),
    };
    let target = Target::new(provider, &model, effective_base.as_deref());
    check_model(&catalog, &target)?;

    // 5. One small live request.
    if skip_verify {
        eprintln!("Skipping the verification request (--skip-verify).");
    } else {
        eprintln!("Checking {provider} with {} ...", target.model);
        let credential = obtained.credential();
        let keyless = matches!(credential, Credential::None);
        match oscar_providers::verify_with(&target, credential).await {
            Ok(()) => eprintln!(
                "  ok: {} and {} accepts a tool definition.",
                if keyless {
                    "the endpoint answers"
                } else {
                    "the credential works"
                },
                target.model
            ),
            Err(e) => {
                eprintln!(
                    "  failed: {}",
                    visible_inline(&oscar_core::redact(&e.to_string()))
                );
                if !(interactive && confirm("Save the configuration anyway?", false)?) {
                    bail!("verification failed; nothing was written");
                }
            }
        }
    }

    // 6. Where commands run, how approvals work, and the workspace (kept
    // as they are by `--quick`).
    let asks = interactive && !quick;
    let sandbox = choose_sandbox(existing, asks)?;
    let approve = choose_approve(existing, asks)?;
    let workspace = match &cli.workspace {
        Some(w) => Some(
            w.canonicalize()
                .map_err(|e| anyhow!("workspace {}: {e}", w.display()))?
                .display()
                .to_string(),
        ),
        None if asks => choose_workspace(existing, &sandbox)?,
        None => existing.and_then(|f| f.workspace.clone()),
    };

    // 7. Write: a new key to credentials.env (0600), the rest to config.toml.
    if let Obtained::Key {
        key,
        source: None,
        var,
    } = &obtained
    {
        credentials.set(var, key);
        credentials.save().map_err(|e| anyhow!(e))?;
    }
    let config = FileConfig {
        provider: Some(provider.id().to_string()),
        model: Some(target.model.clone()),
        base_url: base,
        workspace,
        approve: (existing.and_then(|f| f.approve.as_ref()).is_some() || approve != "auto")
            .then_some(approve),
        sandbox: Some(sandbox),
        // Setup does not ask about optional components; keep what is there.
        connectors: existing.map(|f| f.connectors.clone()).unwrap_or_default(),
        hooks: existing.map(|f| f.hooks.clone()).unwrap_or_default(),
        skills: existing.map(|f| f.skills.clone()).unwrap_or_default(),
        rooms: existing.map(|f| f.rooms.clone()).unwrap_or_default(),
        webhooks: existing.map(|f| f.webhooks.clone()).unwrap_or_default(),
        quick_commands: existing
            .map(|f| f.quick_commands.clone())
            .unwrap_or_default(),
        event_webhooks: existing
            .map(|f| f.event_webhooks.clone())
            .unwrap_or_default(),
        bundles: existing.map(|f| f.bundles.clone()).unwrap_or_default(),
        platform_hints: existing
            .map(|f| f.platform_hints.clone())
            .unwrap_or_default(),
        allow: existing.map(|f| f.allow.clone()).unwrap_or_default(),
        deny: existing.map(|f| f.deny.clone()).unwrap_or_default(),
        expanded: existing.map(|f| f.expanded.clone()).unwrap_or_default(),
        model_aliases: existing
            .map(|f| f.model_aliases.clone())
            .unwrap_or_default(),
        providers: existing.map(|f| f.providers.clone()).unwrap_or_default(),
        models: existing.map(|f| f.models.clone()).unwrap_or_default(),
        provider_settings: existing
            .map(|f| f.provider_settings.clone())
            .unwrap_or_default(),
        personalities: existing
            .map(|f| f.personalities.clone())
            .unwrap_or_default(),
        moa: existing.map(|f| f.moa.clone()).unwrap_or_default(),
    };
    let config_path = config.save(home).map_err(|e| anyhow!(e))?;
    eprintln!();
    eprintln!("wrote {} (mode 0644, no secrets)", config_path.display());
    match &obtained {
        Obtained::Key {
            source: None, var, ..
        } => eprintln!(
            "wrote {} (mode {:o}): {var} configured",
            credentials.file().display(),
            Credentials::mode(home).unwrap_or(0)
        ),
        Obtained::Key {
            source: Some(source),
            var,
            ..
        } => eprintln!("{var} configured ({source}); credentials.env not changed"),
        Obtained::Other(Credential::Token(_)) if spec.is_oauth() => eprintln!(
            "signed in; tokens in {} (mode 600)",
            oauth::token_path(home, provider).display()
        ),
        Obtained::Other(Credential::None) => eprintln!("no key (local server)"),
        Obtained::Other(_) => eprintln!("credentials are read from your cloud configuration"),
    }
    eprintln!(
        "provider {provider}, model {} ({})",
        target.model,
        target.mode().label()
    );
    Ok(())
}

/// Provider/model/base/api/credential lines with sources. Never a key or
/// token.
pub fn describe(settings: &Settings) -> Vec<(&'static str, String)> {
    let mut lines = Vec::new();
    let Some((provider, provider_source)) = &settings.provider else {
        lines.push(("provider", "not configured — run `oscar setup`".to_string()));
        return lines;
    };
    let label = settings
        .provider_label()
        .unwrap_or_else(|| provider.id().to_string());
    lines.push(("provider", format!("{label} ({provider_source})")));
    match &settings.model {
        Some((model, source)) => lines.push(("model", format!("{model} ({source})"))),
        None => lines.push(("model", "not set — run `oscar model set <id>`".to_string())),
    }
    if let Some((base, source)) = &settings.base {
        if provider.spec().auth == Auth::Program {
            // Claude Code: the program, not a URL.
            let shown = match oscar_providers::claude_code::find_program(base) {
                Some(path) => format!("{base} → {} ({source})", path.display()),
                None => format!(
                    "{base} not found ({source}) — install Claude Code from {}",
                    provider.spec().signup_url
                ),
            };
            lines.push(("program", shown));
        } else {
            let shown = if base.is_empty() {
                format!("not set — {} or --base-url", provider.spec().base_env)
            } else {
                format!("{base} ({source})")
            };
            lines.push(("base url", shown));
        }
    }
    if let Some(model) = settings.model_id() {
        let target = Target::new(
            *provider,
            model,
            settings.base.as_ref().map(|(b, _)| b.as_str()),
        )
        .with_custom(settings.custom.as_ref().map(|c| c.wire()));
        lines.push(("api", target.mode().label().to_string()));
    }
    let spec = provider.spec();
    let key_var = settings
        .custom
        .as_ref()
        .and_then(|c| c.key_env.as_deref())
        .unwrap_or(spec.key_env);
    match (settings.key_source(), settings.special()) {
        (Some(source @ Source::File(_)), _) => {
            let mode = Credentials::mode(&settings.home)
                .map(|m| format!(", mode {m:o}"))
                .unwrap_or_default();
            let loose = Credentials::mode(&settings.home).is_some_and(|m| m & 0o077 != 0);
            lines.push((
                "key",
                format!(
                    "{} configured ({source}{mode}){}",
                    key_var,
                    if loose {
                        " — WARNING: readable by others; run chmod 600"
                    } else {
                        ""
                    }
                ),
            ));
        }
        (Some(source), _) => {
            let name = match source {
                Source::Env(name) => name.as_str(),
                _ => key_var,
            };
            lines.push(("key", format!("{name} configured ({source})")));
        }
        (None, Some(Ok((_, source)))) => match spec.auth {
            Auth::OAuth(_) => lines.push((
                "sign-in",
                format!(
                    "{} ({source})",
                    oauth::login_state(&settings.home, *provider).label()
                ),
            )),
            Auth::Aws => lines.push(("aws", format!("credentials found ({source})"))),
            _ => lines.push(("google", format!("credentials found ({source})"))),
        },
        (None, Some(Err(why))) => lines.push((
            if spec.is_oauth() { "sign-in" } else { "key" },
            format!("missing — {why}"),
        )),
        (None, None) if spec.auth == Auth::Program => lines.push((
            "sign-in",
            crate::claude_code_notes::doctor_line(oscar_providers::claude_code::SignIn::detect()),
        )),
        (None, None) if settings.keyless(*provider) => {
            lines.push(("key", "none needed (local server)".to_string()))
        }
        (None, None) => lines.push((
            "key",
            format!("missing — {}", settings.missing_key_message(*provider)),
        )),
    }
    lines
}

pub async fn model_command(
    cli: &Cli,
    home: &Path,
    file: Option<FileConfig>,
    settings: Settings,
    cmd: Option<ModelCmd>,
) -> Result<()> {
    match cmd {
        None => {
            for (label, value) in describe(&settings) {
                println!("{label:<9} {value}");
            }
            if settings.provider.is_none() {
                bail!(settings.missing_provider_message());
            }
            Ok(())
        }
        Some(ModelCmd::Alias { cmd }) => crate::model_switch::alias_command(home, file, cmd),
        Some(ModelCmd::Catalogue { refresh, model }) => {
            crate::catalogue::command(home, &settings, refresh, model).await
        }
        Some(ModelCmd::List { refresh }) => {
            let provider = settings
                .provider_id()
                .ok_or_else(|| anyhow!(settings.missing_provider_message()))?;
            let base = settings.base.as_ref().map(|(b, _)| b.as_str());
            let key = settings.listing_key().await;
            let catalog = catalog(
                provider,
                base,
                key.as_deref(),
                Some(&cache_dir(home)),
                refresh,
            )
            .await;
            println!("{provider} models ({})", catalog.source.label());
            if let Some(note) = &catalog.note {
                println!("  note: {}", visible_inline(note));
            }
            if catalog.entries.is_empty() {
                println!("  (no list available; set a model id with `oscar model set <id>`)");
            }
            print_catalog(&catalog, settings.model_id(), false);
            Ok(())
        }
        Some(ModelCmd::Set { id }) => {
            let provider = settings
                .provider_id()
                .ok_or_else(|| anyhow!(settings.missing_provider_message()))?;
            let mut config = file.unwrap_or_default();
            let label = settings
                .provider_label()
                .unwrap_or_else(|| provider.id().to_string());
            let provider_changed = match config.provider.as_deref() {
                Some(written) => {
                    crate::model_config::parse_provider(written, Some(&config))
                        .map(|p| p.label())
                        .as_deref()
                        != Some(label.as_str())
                }
                None => true,
            };
            let base = match &cli.base_url {
                Some(b) => Some(b.clone()),
                None if provider_changed => None,
                None => config.base_url.clone(),
            };
            let model = normalize_model(provider, &id);
            let effective = base
                .clone()
                .or_else(|| settings.base.as_ref().map(|(b, _)| b.clone()));
            let target = Target::new(provider, &model, effective.as_deref())
                .with_custom(settings.custom.as_ref().map(|c| c.wire()));
            let key = settings.listing_key().await;
            let catalog = catalog(
                provider,
                effective.as_deref(),
                key.as_deref(),
                Some(&cache_dir(home)),
                false,
            )
            .await;
            check_model(&catalog, &target)?;

            config.provider = Some(label.clone());
            config.model = Some(target.model.clone());
            // A custom provider brings its own base URL.
            config.base_url = base
                .filter(|b| !b.is_empty())
                .filter(|_| settings.custom.is_none());
            let path = config.save(home).map_err(|e| anyhow!(e))?;
            println!(
                "model set: {label} {} ({}) — written to {}",
                target.model,
                target.mode().label(),
                path.display()
            );
            let mut overrides = vec!["OSCAR_PROVIDER", "OSCAR_MODEL"];
            overrides.extend(provider.spec().model_env);
            for name in overrides {
                if std::env::var(name).is_ok_and(|v| !v.is_empty()) {
                    println!("note: {name} is set in the environment and overrides config.toml");
                }
            }
            if let Err(why) = settings.credential(provider) {
                println!("note: {why}");
            }
            Ok(())
        }
    }
}
