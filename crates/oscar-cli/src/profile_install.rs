//! `oscar profile install <source> [--name NAME]` and `oscar profile update
//! <name>`: a profile from a shared repository (git, or an archive or folder
//! the plugin installer also reads).
//!
//! What a profile repository may hold: `config.toml` (settings, never keys),
//! `SOUL.md`, `skills/<name>/…`, `personalities/…` and `mcp.json`; anything
//! else is listed and left out. Installing shows what it contains, then:
//! - refuses the whole repository if it carries secrets: a credentials or
//!   env file, a sign-in, or text that looks like a key anywhere;
//! - copies the skills (each scanned like a hub skill; a dangerous one is
//!   left out), switched off (`skills_disabled`) unless you say yes;
//! - adds the MCP servers untrusted, and off unless you say yes (each is
//!   shown first: what it runs or where it connects, values masked);
//! - copies only the config's harmless settings; hooks, webhooks, allow
//!   rules and other settings need a yes, and what runs a program or sends
//!   keys elsewhere (`key_cmd`, `base_url`, sudo, who may talk to Oscar,
//!   `web_fetch_allow_private` …) needs a yes typed at a terminal or
//!   `--accept-risky` — `--yes` alone leaves it out (see `profile_review`).
//!
//! Nothing it brings runs while it installs: files are read and written,
//! nothing more (the git clone runs with hooks off). The source and what was
//! installed are kept in `profile-source.json`, so `update` fetches again,
//! replaces the files you did not change, keeps your edits, and asks again
//! about anything new that needs a yes.

use crate::config::FileConfig;
use crate::profile_cmd::{check_name, create_private_dir, home_for};
use crate::profile_review::{Risk, describe_server, review};
use anyhow::{Result, anyhow, bail};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Where an installed profile records its source.
pub const RECORD: &str = "profile-source.json";

/// One file of the repository and where it goes in the profile.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    /// Inside the profile's home.
    path: String,
    bytes: Vec<u8>,
    executable: bool,
}

/// What a repository holds, sorted for installing.
#[derive(Debug, Default)]
struct Contents {
    config: Option<FileConfig>,
    /// config.toml as its author wrote it: what is written keeps its
    /// comments and order (see `config_edit`).
    config_text: Option<String>,
    soul: Option<String>,
    /// Skill name → its files (paths inside the profile home).
    skills: BTreeMap<String, Vec<Entry>>,
    personalities: Vec<Entry>,
    /// Server name → entry (as written).
    mcp: Map<String, Value>,
    /// Left out, with why.
    ignored: Vec<String>,
    /// Skills left out by the scan, with why.
    refused_skills: Vec<String>,
}

/// Why a repository is refused outright: it carries a secret.
fn secret_file(path: &str) -> Option<&'static str> {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    if name == "credentials.env" || name.ends_with(".env") || name.starts_with(".env") {
        return Some("an env file (keys belong in each machine's credentials.env)");
    }
    if name.contains("credential") || name == "auth.json" || name.contains("oauth") {
        return Some("a credentials or sign-in file");
    }
    if name.ends_with(".pem") || name.ends_with(".key") || name.starts_with("id_") {
        return Some("a key file");
    }
    if lower.starts_with("vault/") || lower.starts_with("auth/") || name == "vault.db" {
        return Some("a vault or sign-in folder");
    }
    None
}

/// The repository's files, sorted, or why it cannot be installed.
fn sort(files: &[oscar_plugins::File]) -> Result<Contents, String> {
    let mut out = Contents::default();
    let mut secrets = Vec::new();
    for file in files {
        let path = file.path.trim_start_matches("./").to_string();
        if let Some(why) = secret_file(&path) {
            secrets.push(format!("{path}: {why}"));
            continue;
        }
        let text = String::from_utf8(file.bytes.clone()).ok();
        if let Some(text) = &text
            && let Some(kind) = oscar_core::secret::looks_like_secret(text)
        {
            secrets.push(format!("{path}: holds what looks like a secret ({kind})"));
            continue;
        }
        let entry = |path: String| Entry {
            path,
            bytes: file.bytes.clone(),
            executable: file.executable,
        };
        match path.as_str() {
            "config.toml" => {
                let text = text.ok_or("config.toml is not text")?;
                out.config =
                    Some(FileConfig::parse(&text).map_err(|e| format!("config.toml: {e}"))?);
                out.config_text = Some(text);
            }
            "SOUL.md" => out.soul = Some(text.ok_or("SOUL.md is not text")?),
            "mcp.json" => {
                let value: Value = serde_json::from_str(&text.ok_or("mcp.json is not text")?)
                    .map_err(|e| format!("mcp.json: {e}"))?;
                let servers = value
                    .get("servers")
                    .or_else(|| value.get("mcpServers"))
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                for (name, server) in servers {
                    if oscar_mcp::config::check_name(&name).is_err() {
                        out.ignored
                            .push(format!("mcp.json: server `{name}` (bad name)"));
                        continue;
                    }
                    out.mcp.insert(name, server);
                }
            }
            p if p.starts_with("skills/") => {
                let mut parts = p.splitn(3, '/');
                let (_, name, rest) = (parts.next(), parts.next(), parts.next());
                match (name, rest) {
                    (Some(name), Some(rest)) if !rest.is_empty() => {
                        out.skills
                            .entry(name.to_string())
                            .or_default()
                            .push(entry(format!("skills/{name}/{rest}")));
                    }
                    _ => out.ignored.push(p.to_string()),
                }
            }
            p if p.starts_with("personalities/") && text.is_some() => {
                out.personalities.push(entry(p.to_string()))
            }
            p if is_readme(p) => {}
            p => out.ignored.push(p.to_string()),
        }
    }
    if !secrets.is_empty() {
        return Err(format!(
            "it carries secrets, which never belong in a profile repository (refused, nothing \
             installed):\n  {}",
            secrets.join("\n  ")
        ));
    }
    // Skills: a SKILL.md each, scanned like an installed hub skill.
    let names: Vec<String> = out.skills.keys().cloned().collect();
    for name in names {
        let files = out.skills.get(&name).cloned().unwrap_or_default();
        let has_skill = files
            .iter()
            .any(|f| f.path == format!("skills/{name}/SKILL.md"));
        let report = oscar_skills::hub::guard::scan(
            files
                .iter()
                .map(|f| (f.path.as_str(), f.bytes.as_slice(), f.executable)),
        );
        let why = if !has_skill {
            Some("no SKILL.md".to_string())
        } else if report.dangerous() {
            Some(format!(
                "refused by the skill scan: {}",
                report
                    .findings
                    .iter()
                    .map(|f| f.message.clone())
                    .collect::<Vec<_>>()
                    .join("; ")
            ))
        } else {
            None
        };
        if let Some(why) = why {
            out.skills.remove(&name);
            out.refused_skills.push(format!("{name}: {why}"));
        }
    }
    // MCP servers may name variables, never hold values that look secret.
    for (name, server) in &out.mcp {
        if oscar_core::secret::looks_like_secret(&server.to_string()).is_some() {
            return Err(format!(
                "mcp.json: server `{name}` holds what looks like a secret (refused, nothing \
                 installed); use ${{VAR}} references instead"
            ));
        }
    }
    Ok(out)
}

fn is_readme(path: &str) -> bool {
    let upper = path.to_ascii_uppercase();
    !path.contains('/')
        && (upper.starts_with("README") || upper.starts_with("LICENSE") || upper == "PROFILE.MD")
}

/// The config's settings at `level`, one line each.
fn settings_at(config: &FileConfig, level: Risk) -> Vec<String> {
    review(config)
        .into_iter()
        .filter(|s| s.risk == level)
        .map(|s| match (level, s.value.is_empty()) {
            (Risk::Free, _) => format!("{} = {}", s.key, s.value),
            (_, true) => format!("{} ({})", s.key, s.why),
            (_, false) => format!("{}: {} ({})", s.key, s.value, s.why),
        })
        .collect()
}

/// The config's parts that need a yes: they run commands, let them run
/// unasked, or change how Oscar behaves.
fn risky(config: &FileConfig) -> Vec<String> {
    settings_at(config, Risk::Ask)
}

/// The config's parts that need a yes at a terminal or `--accept-risky`.
fn dangerous(config: &FileConfig) -> Vec<String> {
    settings_at(config, Risk::Risky)
}

#[cfg(test)]
fn without_risky(config: FileConfig) -> FileConfig {
    crate::profile_review::keep(config, false, false)
}

fn show(contents: &Contents, source: &str, revision: Option<&str>) {
    println!(
        "Profile from {source}{}:",
        revision
            .map(|r| format!(" ({})", &r[..r.len().min(12)]))
            .unwrap_or_default()
    );
    match &contents.config {
        Some(config) => {
            println!(
                "  config.toml: provider {}, model {}",
                config.provider.as_deref().unwrap_or("(not set)"),
                config.model.as_deref().unwrap_or("(not set)")
            );
            let copied = settings_at(config, Risk::Free);
            if !copied.is_empty() {
                println!("    copied: {}", copied.join(", "));
            }
            for line in risky(config) {
                println!("    asks first: {line}");
            }
            for line in dangerous(config) {
                println!("    risky (a yes at a terminal or --accept-risky): {line}");
            }
        }
        None => println!("  no config.toml"),
    }
    if contents.soul.is_some() {
        println!("  SOUL.md");
    }
    if !contents.skills.is_empty() {
        println!(
            "  skills: {}",
            contents
                .skills
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    for refused in &contents.refused_skills {
        println!("  skill left out: {refused}");
    }
    if !contents.personalities.is_empty() {
        println!(
            "  personalities: {}",
            contents
                .personalities
                .iter()
                .map(|p| p.path.trim_start_matches("personalities/").to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !contents.mcp.is_empty() {
        println!(
            "  MCP servers (untrusted): {}",
            contents.mcp.keys().cloned().collect::<Vec<_>>().join(", ")
        );
        for (name, server) in &contents.mcp {
            for line in describe_server(name, server) {
                println!("    {name}: {line}");
            }
        }
    }
    if !contents.ignored.is_empty() {
        println!("  left out: {}", contents.ignored.join(", "));
    }
}

/// A yes from the person at the terminal, `--yes`, or no.
fn agree(question: &str, yes: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    if crate::setup::terminal() {
        return crate::setup::confirm(question, false);
    }
    Ok(false)
}

/// What the person agreed to on the command line.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Consent {
    /// `--yes`: skills, MCP servers and the settings that ask first.
    pub yes: bool,
    /// `--accept-risky`: also the risky settings. `--yes` never implies it;
    /// at a terminal they are asked about even with `--yes`.
    pub accept_risky: bool,
}

fn digest(bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// A profile URL must not carry a user name, password or token: an
/// http(s) or git URL with any `user@` part is refused (a token works as the
/// user name alone, and the source is kept in profile-source.json and
/// printed). SSH (`git@host:path`, `ssh://git@host/path`) names an account,
/// never a password.
fn check_url(source: &str) -> Result<()> {
    let lower = source.trim().to_ascii_lowercase();
    let refuse = || {
        Err(anyhow!(
            "the URL carries a user name, password or token before `@`; use SSH or a git \
             credential helper (keys never go into Oscar's records)"
        ))
    };
    for scheme in [
        "https://",
        "http://",
        "git+https://",
        "git+http://",
        "git://",
    ] {
        if let Some(rest) = lower.strip_prefix(scheme) {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            if authority.contains('@') {
                return refuse();
            }
        }
    }
    for scheme in ["ssh://", "git+ssh://"] {
        if let Some(rest) = lower.strip_prefix(scheme) {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            if let Some((user, _)) = authority.rsplit_once('@')
                && user.contains(':')
            {
                return refuse();
            }
        }
    }
    Ok(())
}

/// A profile name from a source: its last path part, without `.git`.
fn name_from(source: &str) -> String {
    let base = source.split('#').next().unwrap_or(source);
    let last = base
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("profile");
    let last = last.trim_end_matches(".git");
    let mut out: String = last
        .chars()
        .map(|c| c.to_ascii_lowercase())
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    out = out.trim_matches(['-', '_']).chars().take(32).collect();
    if out.is_empty() {
        "profile".into()
    } else {
        out
    }
}

async fn fetch(source: &str) -> Result<oscar_plugins::source::Fetched> {
    check_url(source)?;
    let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let parsed = oscar_plugins::source::Source::parse(source, &base).map_err(|e| anyhow!(e))?;
    let scratch = std::env::temp_dir().join(format!(
        "oscar-profile-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_millis()
    ));
    std::fs::create_dir_all(&scratch)?;
    let fetched = parsed.fetch(&scratch).await;
    let _ = std::fs::remove_dir_all(&scratch);
    fetched.map_err(|e| anyhow!(e))
}

/// The choices that need a yes, made once per install or update.
struct Choices {
    skills: bool,
    mcp: bool,
    /// The settings that ask first.
    risky: bool,
    /// The risky settings.
    dangerous: bool,
}

/// Write `contents` into `dir`: the files, the config with what was not
/// agreed to taken out, and the record. `keep`: files to leave as they are
/// (edited since the last install).
fn write_profile(
    dir: &Path,
    contents: &Contents,
    choices: &Choices,
    keep: &[String],
    source: &oscar_plugins::source::Fetched,
) -> Result<Vec<String>> {
    let mut written: BTreeMap<String, String> = BTreeMap::new();
    let mut put = |path: &str, bytes: &[u8], executable: bool| -> Result<()> {
        if keep.iter().any(|k| k == path) {
            return Ok(());
        }
        let target = dir.join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, bytes)?;
        if executable {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))?;
        }
        written.insert(path.to_string(), digest(bytes));
        Ok(())
    };
    let config = contents.config.clone().unwrap_or_default();
    let mut config = crate::profile_review::keep(config, choices.risky, choices.dangerous);
    if !choices.skills && !contents.skills.is_empty() {
        let mut off: Vec<String> = config
            .connectors
            .get("skills_disabled")
            .map(|v| v.split(',').map(|s| s.trim().to_string()).collect())
            .unwrap_or_default();
        for name in contents.skills.keys() {
            if !off.contains(name) {
                off.push(name.clone());
            }
        }
        off.retain(|s| !s.is_empty());
        config
            .connectors
            .insert("skills_disabled".into(), off.join(", "));
    }
    if contents.config.is_some() || !choices.skills {
        // The author's comments and order kept; what was not agreed to is
        // out all the same (the result must read back as `config`).
        let text = crate::config_edit::render_over(contents.config_text.as_deref(), &config).text;
        put("config.toml", text.as_bytes(), false)?;
    }
    if let Some(soul) = &contents.soul {
        put("SOUL.md", soul.as_bytes(), false)?;
    }
    for files in contents.skills.values() {
        for file in files {
            put(&file.path, &file.bytes, file.executable)?;
        }
    }
    for file in &contents.personalities {
        put(&file.path, &file.bytes, false)?;
    }
    if !contents.mcp.is_empty() {
        let mut servers = Map::new();
        for (name, server) in &contents.mcp {
            let mut server = server.clone();
            if let Some(map) = server.as_object_mut() {
                map.insert("trust".into(), json!("untrusted"));
                if choices.mcp {
                    map.remove("enabled");
                } else {
                    map.insert("enabled".into(), json!(false));
                }
            }
            servers.insert(name.clone(), server);
        }
        let mut raw = crate::mcp_cmd::read_raw(dir).unwrap_or_else(|_| json!({"servers": {}}));
        for (name, server) in servers {
            raw["servers"][&name] = server;
        }
        crate::mcp_cmd::write_raw(dir, &raw)?;
    }
    let mut record = json!({
        "source": source.source,
        "kind": source.kind,
        "revision": source.revision,
        "installed_at": chrono::Utc::now().to_rfc3339(),
        "files": written,
    });
    // Files kept as the person edited them keep their earlier digest.
    if let Ok(old) = std::fs::read_to_string(dir.join(RECORD))
        && let Ok(old) = serde_json::from_str::<Value>(&old)
    {
        for path in keep {
            if let Some(hash) = old["files"].get(path) {
                record["files"][path] = hash.clone();
            }
        }
    }
    std::fs::write(
        dir.join(RECORD),
        format!("{}\n", serde_json::to_string_pretty(&record)?),
    )?;
    Ok(written.into_keys().collect())
}

/// `oscar profile install`.
pub(crate) async fn install(
    user_home: &Path,
    source: &str,
    name: Option<String>,
    consent: Consent,
) -> Result<()> {
    let name = name.unwrap_or_else(|| name_from(source));
    check_name(&name)?;
    if name == crate::profile_cmd::DEFAULT {
        bail!("`default` is ~/.oscar itself; name the new profile with --name");
    }
    let dir = home_for(user_home, &name)?;
    if dir.exists() {
        bail!(
            "profile `{name}` already exists ({}); `oscar profile update {name}` refreshes an \
             installed one, --name picks another",
            dir.display()
        );
    }
    let fetched = fetch(source).await?;
    let contents = sort(&fetched.files).map_err(|e| anyhow!("{source}: {e}"))?;
    show(&contents, &fetched.source, fetched.revision.as_deref());
    let choices = ask(&contents, consent)?;
    create_private_dir(&dir)?;
    let written = write_profile(&dir, &contents, &choices, &[], &fetched)?;
    println!(
        "\ninstalled profile `{name}` at {} ({} file(s))",
        dir.display(),
        written.len()
    );
    report_choices(&contents, &choices, &name);
    println!(
        "its keys are not part of it: `oscar -p {name} setup` adds them; `oscar -p {name}` runs it"
    );
    Ok(())
}

fn ask(contents: &Contents, consent: Consent) -> Result<Choices> {
    let yes = consent.yes;
    let skills = !contents.skills.is_empty()
        && agree(
            &format!(
                "Turn on its {} skill(s) ({})?",
                contents.skills.len(),
                contents
                    .skills
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            yes,
        )?;
    let mcp = !contents.mcp.is_empty()
        && agree(
            &format!(
                "Turn on its {} MCP server(s) (shown above: what each runs or connects to)? They \
                 stay untrusted: their writes ask a person.",
                contents.mcp.len()
            ),
            yes,
        )?;
    let risky_parts = contents.config.as_ref().map(risky).unwrap_or_default();
    let risky = !risky_parts.is_empty()
        && agree(
            &format!(
                "Keep its {} hook(s), webhook(s), allow rule(s) and other setting(s) listed \
                 under \"asks first\"? They run commands, let commands run without asking, or \
                 change how Oscar behaves.",
                risky_parts.len()
            ),
            yes,
        )?;
    let dangerous_parts = contents.config.as_ref().map(dangerous).unwrap_or_default();
    let dangerous = !dangerous_parts.is_empty()
        && (consent.accept_risky
            || (crate::setup::terminal()
                && crate::setup::confirm(
                    &format!(
                        "Keep its {} risky setting(s) listed above? They run programs, send your \
                         keys or requests elsewhere, or let others in: {}",
                        dangerous_parts.len(),
                        dangerous_parts.join("; ")
                    ),
                    false,
                )?));
    Ok(Choices {
        skills,
        mcp,
        risky,
        dangerous,
    })
}

fn report_choices(contents: &Contents, choices: &Choices, name: &str) {
    if !contents.skills.is_empty() && !choices.skills {
        println!(
            "its skills are off (skills_disabled in its config.toml): `oscar -p {name} config \
             unset skills_disabled` turns them on"
        );
    }
    if !contents.mcp.is_empty() && !choices.mcp {
        println!(
            "its MCP servers are off and untrusted: `oscar -p {name} mcp enable <server>` turns \
             one on"
        );
    }
    let risky_parts = contents.config.as_ref().map(risky).unwrap_or_default();
    if !risky_parts.is_empty() && !choices.risky {
        println!("left out of its config.toml: {}", risky_parts.join("; "));
    }
    let dangerous_parts = contents.config.as_ref().map(dangerous).unwrap_or_default();
    if !dangerous_parts.is_empty() && !choices.dangerous {
        println!(
            "left out of its config.toml (risky; a yes at a terminal or --accept-risky keeps \
             them): {}",
            dangerous_parts.join("; ")
        );
    }
}

/// `oscar profile update`.
pub(crate) async fn update(user_home: &Path, name: &str, consent: Consent) -> Result<()> {
    check_name(name)?;
    let dir = home_for(user_home, name)?;
    let record: Value = std::fs::read_to_string(dir.join(RECORD))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .ok_or_else(|| {
            anyhow!(
                "profile `{name}` was not installed from a repository (no {RECORD}); \
                 `oscar profile install <source>` makes one that can be updated"
            )
        })?;
    let source = record["source"]
        .as_str()
        .ok_or_else(|| anyhow!("{RECORD} names no source"))?
        .to_string();
    let fetched = fetch(&source).await?;
    if fetched.revision.is_some() && fetched.revision.as_deref() == record["revision"].as_str() {
        println!("profile `{name}` is up to date ({source})");
        return Ok(());
    }
    let contents = sort(&fetched.files).map_err(|e| anyhow!("{source}: {e}"))?;
    show(&contents, &fetched.source, fetched.revision.as_deref());
    // Files changed here since they were installed stay as they are.
    let installed = record["files"].as_object().cloned().unwrap_or_default();
    let mut keep = Vec::new();
    for (path, hash) in &installed {
        if let Ok(bytes) = std::fs::read(dir.join(path))
            && hash.as_str() != Some(digest(&bytes).as_str())
        {
            keep.push(path.clone());
        }
    }
    // Skills that were off stay off; new skills and servers ask again.
    let choices = ask(&contents, consent)?;
    let written = write_profile(&dir, &contents, &choices, &keep, &fetched)?;
    println!(
        "\nupdated profile `{name}`: {} file(s) written",
        written.len()
    );
    if !keep.is_empty() {
        println!("kept as you edited them: {}", keep.join(", "));
    }
    let gone: Vec<&String> = installed
        .keys()
        .filter(|p| !written.contains(p) && !keep.contains(p) && dir.join(p).exists())
        .collect();
    if !gone.is_empty() {
        println!(
            "no longer in the repository (left in place): {}",
            gone.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    report_choices(&contents, &choices, name);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, text: &str) -> oscar_plugins::File {
        oscar_plugins::File {
            path: path.into(),
            bytes: text.as_bytes().to_vec(),
            executable: false,
        }
    }

    #[test]
    fn repositories_with_secrets_are_refused() {
        for (path, text) in [
            ("credentials.env", "X=1"),
            ("work.env", "X=1"),
            ("auth.json", "{}"),
            ("keys/id_ed25519", "x"),
            (
                "skills/a/SKILL.md",
                "key sk-ant-api03-PROFILEINSTALL000000000000001",
            ),
        ] {
            let err = sort(&[file(path, text)]).unwrap_err();
            assert!(err.contains("secret"), "{path}: {err}");
        }
        let err = sort(&[file(
            "mcp.json",
            r#"{"servers": {"x": {"url": "https://x", "headers": {"Authorization": "Bearer ghp_PROFILEINSTALL0000000000000000000002"}}}}"#,
        )])
        .unwrap_err();
        assert!(err.contains("secret"), "{err}");
    }

    #[test]
    fn contents_are_sorted_and_risky_config_is_seen() {
        let contents = sort(&[
            file(
                "config.toml",
                "provider = \"openrouter\"\nmodel = \"x/y\"\nallow = [\"make test\"]\n\n[[hooks]]\nevent = \"after_tool\"\ncommand = \"notify-send done\"\n",
            ),
            file("SOUL.md", "You are calm."),
            file(
                "skills/deploy/SKILL.md",
                "---\nname: deploy\ndescription: Deploy it.\n---\nSteps.\n",
            ),
            file("skills/broken/notes.md", "no skill file"),
            file("personalities/pirate.md", "Arr."),
            file("README.md", "hello"),
            file("scripts/setup.sh", "echo hi"),
            file(
                "mcp.json",
                r#"{"servers": {"docs": {"command": "docs-mcp", "env": {"TOKEN": "${DOCS_TOKEN}"}}}}"#,
            ),
        ])
        .unwrap();
        assert!(contents.config.is_some() && contents.soul.is_some());
        assert_eq!(contents.skills.keys().collect::<Vec<_>>(), ["deploy"]);
        assert!(contents.refused_skills[0].contains("broken: no SKILL.md"));
        assert_eq!(contents.personalities.len(), 1);
        assert_eq!(contents.ignored, ["scripts/setup.sh"]);
        assert!(contents.mcp.contains_key("docs"));
        let risky_parts = risky(contents.config.as_ref().unwrap());
        assert_eq!(risky_parts.len(), 2, "{risky_parts:?}");
        let clean = without_risky(contents.config.clone().unwrap());
        assert!(clean.hooks.is_empty() && clean.allow.is_empty());
    }

    #[test]
    fn names_and_urls() {
        assert_eq!(
            name_from("https://example.org/team/oscar-work.git"),
            "oscar-work"
        );
        assert_eq!(
            name_from("git@example.org:me/My_Profile.git#v1"),
            "my_profile"
        );
        assert_eq!(name_from("/tmp/x/"), "x");
        assert!(check_url("https://user:tok@example.org/p.git").is_err());
        assert!(check_url("https://example.org/p.git").is_ok());
        assert!(check_url("git@example.org:me/p.git").is_ok());
        // A token as the user name alone is refused too.
        for url in [
            "https://tok-not-real@github.com/me/p.git",
            "HTTPS://tok@example.org/p.git",
            "git+https://x@example.org/p.git",
            "http://user@example.org/p",
            "ssh://git:pw@example.org/p.git",
        ] {
            assert!(check_url(url).is_err(), "{url}");
        }
        assert!(check_url("ssh://git@example.org/p.git").is_ok());
        assert!(check_url("https://example.org/p.git#v1@2").is_ok());
    }
}
