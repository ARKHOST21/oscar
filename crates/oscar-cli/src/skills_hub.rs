//! `oscar skills install | search | uninstall | update | browse | inspect |
//! audit | tap`: skills from GitHub, a URL, an archive, a public hub or a
//! tap of your own (see `oscar_skills::hub`).
//!
//! Nothing a skill ships is run at install. A skill that ships scripts is
//! installed only after an explicit yes (a prompt on a terminal, `--yes`
//! elsewhere); one the scan calls dangerous is refused unless `--force`,
//! and then still needs that yes. These commands need only Oscar's home,
//! not a workspace or a provider.

use crate::connectors::Lookup;
use crate::{setup, visible_inline};
use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use oscar_skills::hub::fetch::{Client, Endpoints};
use oscar_skills::hub::{self, Lock, Prepared, Source};
use oscar_skills::{Library, Severity};
use std::path::{Path, PathBuf};

#[derive(Subcommand)]
pub enum HubCmd {
    /// Install a skill: owner/repo[/path][@ref] (GitHub), a URL to a SKILL.md
    /// or an archive (.zip, .tar.gz), skills-sh:owner/repo/skill, or
    /// clawhub:slug.
    Install {
        source: String,
        /// Install under this name instead of the one the skill gives itself.
        #[arg(long)]
        name: Option<String>,
        /// Replace an installed skill of the same name; install despite
        /// dangerous findings (after you read them).
        #[arg(long)]
        force: bool,
        /// Confirm without a prompt (needed off a terminal for skills that
        /// ship scripts).
        #[arg(long, short)]
        yes: bool,
    },
    /// Search skills.sh and ClawHub, or a site's skill index with --site.
    Search {
        /// Words to look for.
        #[arg(required = true)]
        query: Vec<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// A site that publishes /.well-known/skills/index.json.
        #[arg(long)]
        site: Option<String>,
    },
    /// Remove a skill installed with `oscar skills install`.
    Uninstall {
        name: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Update installed skills (all, or the one named) from their source.
    Update {
        name: Option<String>,
        /// Only report what would change.
        #[arg(long)]
        check: bool,
        /// Replace local edits; update despite dangerous findings.
        #[arg(long)]
        force: bool,
        #[arg(long, short)]
        yes: bool,
    },
    /// List the skills a source offers, a page at a time: a tap of yours
    /// (`oscar skills tap list`), clawhub, or an index URL.
    Browse {
        /// A tap's name, `clawhub`, or an index URL (default: your first
        /// tap, else clawhub).
        #[arg(long)]
        source: Option<String>,
        #[arg(long, default_value_t = 1)]
        page: usize,
        #[arg(long, default_value_t = 20)]
        per_page: usize,
    },
    /// Fetch a skill and show its files, what the scan finds and where it
    /// comes from, without installing it.
    Inspect {
        source: String,
        /// The name it would be installed under.
        #[arg(long)]
        name: Option<String>,
    },
    /// Scan the installed skills again as they are on disk (`--all`: every
    /// skill in your skill folder).
    Audit {
        #[arg(long)]
        all: bool,
    },
    /// Your own skill sources: GitHub repositories or index URLs.
    Tap {
        #[command(subcommand)]
        cmd: TapCmd,
    },
}

#[derive(Subcommand)]
pub enum TapCmd {
    /// Add a GitHub repository (owner/repo[/path][@ref]) or an index URL.
    Add {
        source: String,
        /// The tap's short name (default: from the source).
        #[arg(long)]
        name: Option<String>,
    },
    /// Remove a tap (by name or source).
    Remove { name: String },
    /// The taps.
    List,
}

/// The skill library under `home`, as the rest of Oscar sees it.
pub fn library_at(home: &Path) -> Library {
    let user = home.join("skills");
    let bundled = std::env::var_os("OSCAR_BUNDLED_SKILLS")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("skills-bundled"));
    let library = if bundled.exists() {
        Library::with_bundled(bundled, user)
    } else {
        Library::new(user)
    };
    let library = match create_dir(home) {
        Some(dir) => library.with_create_dir(dir),
        None => library,
    };
    library.with_plugin_roots(crate::plugins::skill_roots(home))
}

/// `skills_create_dir`: where new skills of the user's go (`~/` is the home
/// directory, a relative path is inside Oscar's home).
pub fn create_dir(home: &Path) -> Option<PathBuf> {
    let raw = Lookup::load(home).get("OSCAR_SKILLS_CREATE_DIR")?;
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    Some(match raw.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None if Path::new(raw).is_absolute() => PathBuf::from(raw),
        None => home.join(raw),
    })
}

pub fn client(home: &Path) -> Result<Client> {
    let lookup = Lookup::load(home);
    let token = lookup
        .get("GITHUB_TOKEN")
        .or_else(|| lookup.get("GH_TOKEN"));
    Client::new(Endpoints::from_lookup(&lookup.as_fn()), token).map_err(|e| anyhow!(e))
}

pub async fn run(home: &Path, cmd: HubCmd) -> Result<()> {
    let lib = library_at(home);
    match cmd {
        HubCmd::Install {
            source,
            name,
            force,
            yes,
        } => install(home, &lib, &source, name.as_deref(), force, yes).await,
        HubCmd::Search { query, limit, site } => search(home, &query.join(" "), limit, site).await,
        HubCmd::Uninstall { name, yes } => uninstall(&lib, &name, yes),
        HubCmd::Update {
            name,
            check,
            force,
            yes,
        } => update(home, &lib, name.as_deref(), check, force, yes).await,
        HubCmd::Browse {
            source,
            page,
            per_page,
        } => browse(home, &lib, source.as_deref(), page, per_page).await,
        HubCmd::Inspect { source, name } => inspect(home, &lib, &source, name.as_deref()).await,
        HubCmd::Audit { all } => audit(&lib, all),
        HubCmd::Tap { cmd } => tap(&lib, cmd),
    }
}

fn tap(lib: &Library, cmd: TapCmd) -> Result<()> {
    use oscar_skills::hub::taps;
    match cmd {
        TapCmd::Add { source, name } => {
            let tap = taps::Tap::parse(&source, name.as_deref()).map_err(|e| anyhow!(e))?;
            let shown = format!("{} ({} {})", tap.name, tap.kind, tap.target);
            taps::add(lib.root(), tap).map_err(|e| anyhow!(e))?;
            println!(
                "added tap {}; `oscar skills browse --source <name>` lists its skills",
                visible_inline(&shown)
            );
        }
        TapCmd::Remove { name } => {
            if taps::remove(lib.root(), &name).map_err(|e| anyhow!(e))? {
                println!("removed tap {}", visible_inline(&name));
            } else {
                bail!("no tap `{name}` (`oscar skills tap list`)");
            }
        }
        TapCmd::List => {
            let all = taps::load(lib.root());
            if all.is_empty() {
                println!(
                    "no taps; `oscar skills tap add owner/repo` or `oscar skills tap add \
                     https://…/index.json` adds one"
                );
            }
            for t in all {
                println!(
                    "{}  {}  {}",
                    visible_inline(&t.name),
                    t.kind,
                    visible_inline(&t.target)
                );
            }
        }
    }
    Ok(())
}

async fn browse(
    home: &Path,
    lib: &Library,
    source: Option<&str>,
    page: usize,
    per_page: usize,
) -> Result<()> {
    use oscar_skills::hub::taps;
    let page = page.max(1);
    let per_page = per_page.clamp(1, 100);
    let start = (page - 1) * per_page;
    let all_taps = taps::load(lib.root());
    let chosen = match source {
        Some(s) => s.to_string(),
        None => all_taps
            .first()
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "clawhub".into()),
    };
    let client = client(home)?;
    // (hits on this page, total when known)
    let (hits, total): (Vec<hub::fetch::Hit>, Option<usize>) = if chosen == "clawhub" {
        let hits = client
            .list_clawhub(per_page, start)
            .await
            .map_err(|e| anyhow!(e))?;
        (hits, None)
    } else if let Some(t) = all_taps.iter().find(|t| t.name == chosen) {
        let all = match t.repository() {
            Some((owner, repo, path, reference)) => client
                .list_repo(
                    &owner,
                    &repo,
                    &path,
                    reference.as_deref(),
                    start..start + per_page,
                )
                .await
                .map_err(|e| anyhow!(e))?,
            None => client.list_index(&t.target).await.map_err(|e| anyhow!(e))?,
        };
        let total = all.len();
        (
            all.into_iter().skip(start).take(per_page).collect(),
            Some(total),
        )
    } else if chosen.starts_with("https://") || chosen.starts_with("http://") {
        let url = if chosen.ends_with(".json") {
            chosen.clone()
        } else {
            format!(
                "{}/.well-known/skills/index.json",
                chosen
                    .split("/.well-known/")
                    .next()
                    .unwrap_or(&chosen)
                    .trim_end_matches('/')
            )
        };
        let all = client.list_index(&url).await.map_err(|e| anyhow!(e))?;
        let total = all.len();
        (
            all.into_iter().skip(start).take(per_page).collect(),
            Some(total),
        )
    } else {
        let names: Vec<String> = all_taps.iter().map(|t| t.name.clone()).collect();
        bail!(
            "no source `{chosen}`: use clawhub, an index URL{}",
            if names.is_empty() {
                " or a tap (`oscar skills tap add`)".to_string()
            } else {
                format!(" or one of your taps: {}", names.join(", "))
            }
        );
    };
    if hits.is_empty() {
        println!("no skills on page {page} of {}", visible_inline(&chosen));
        return Ok(());
    }
    let width = hits
        .iter()
        .map(|h| h.identifier.chars().count())
        .max()
        .unwrap_or(0)
        .min(60);
    for hit in &hits {
        let about = if hit.description.is_empty() {
            hit.name.clone()
        } else {
            format!("{} — {}", hit.name, hit.description)
        };
        println!(
            "{:<width$}  {}",
            visible_inline(&hit.identifier),
            visible_inline(&about)
        );
    }
    match total {
        Some(total) => {
            let pages = total.div_ceil(per_page);
            println!(
                "page {page} of {pages} ({total} skills in {}){}",
                visible_inline(&chosen),
                if page < pages {
                    format!("; --page {} for more", page + 1)
                } else {
                    String::new()
                }
            );
        }
        None => println!(
            "page {page} of {}; --page {} for more",
            visible_inline(&chosen),
            page + 1
        ),
    }
    println!(
        "`oscar skills inspect <id>` shows a skill's files and scan before `oscar skills install <id>`."
    );
    Ok(())
}

async fn inspect(home: &Path, lib: &Library, raw: &str, name: Option<&str>) -> Result<()> {
    let source = Source::parse(raw).map_err(|e| anyhow!(e))?;
    eprintln!("fetching {} …", visible_inline(&source.canonical()));
    let fetched = client(home)?.fetch(&source).await.map_err(|e| anyhow!(e))?;
    let prepared = hub::prepare(fetched, name).map_err(|e| anyhow!(e))?;
    describe(&prepared);
    println!("  hash    {}", prepared.hash);
    if let Some(url) = &prepared.fetched.url {
        println!("  link    {}", visible_inline(url));
    }
    for file in &prepared.files {
        println!(
            "  file    {} ({}{})",
            visible_inline(&file.path),
            kib(file.bytes.len() as u64),
            if prepared.report.scripts.contains(&file.path) {
                ", a script"
            } else {
                ""
            }
        );
    }
    let verdict = if !prepared.failures().is_empty() {
        "it fails the lint: it would not install"
    } else if prepared.report.dangerous() {
        "the scan calls it dangerous: install refuses it without --force"
    } else if prepared.report.has_scripts() {
        "it ships scripts: install asks before it goes in"
    } else {
        "nothing stands in the way of installing it"
    };
    println!("  verdict {verdict}");
    let existing = match lib.get(&prepared.name) {
        Ok(skill) => format!(
            "; a {} skill named {} exists already",
            skill.origin.label(),
            prepared.name
        ),
        Err(_) => String::new(),
    };
    println!(
        "Nothing was installed{existing}. `oscar skills install {}` installs it.",
        visible_inline(&source.canonical())
    );
    Ok(())
}

fn audit(lib: &Library, all: bool) -> Result<()> {
    let found = hub::audit(lib, all);
    if found.is_empty() {
        println!(
            "no installed skills to audit{}",
            if all {
                ""
            } else {
                " (--all scans your own too)"
            }
        );
        return Ok(());
    }
    let mut dangerous = 0usize;
    for audit in &found {
        let from = audit
            .source
            .as_deref()
            .map(|s| format!(" (from {})", visible_inline(s)))
            .unwrap_or_default();
        if audit.missing {
            println!("{}{from}: its folder is gone", audit.name);
            continue;
        }
        let edited = if audit.edited {
            " — edited since it was installed"
        } else {
            ""
        };
        if audit.report.findings.is_empty() {
            println!(
                "{}{from}: clean{}{edited}",
                audit.name,
                if audit.report.has_scripts() {
                    format!(", scripts: {}", audit.report.scripts.join(", "))
                } else {
                    String::new()
                }
            );
            continue;
        }
        if audit.report.dangerous() {
            dangerous += 1;
        }
        println!("{}{from}{edited}:", audit.name);
        for f in audit.report.findings.iter().take(20) {
            let at = if f.line > 0 {
                format!("{}:{}", f.file, f.line)
            } else {
                f.file.clone()
            };
            println!(
                "  {} {} {} — {}",
                f.level.label(),
                f.rule,
                visible_inline(&at),
                f.message
            );
        }
    }
    println!(
        "{} skill(s) scanned, {dangerous} with dangerous findings",
        found.len()
    );
    if dangerous > 0 {
        bail!("the audit found dangerous content; read it, then archive or fix those skills");
    }
    Ok(())
}

fn kib(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else {
        format!("{} KiB", bytes.div_ceil(1024))
    }
}

fn short(revision: &str) -> &str {
    if revision.len() == 40 && revision.chars().all(|c| c.is_ascii_hexdigit()) {
        &revision[..12]
    } else {
        revision
    }
}

/// What a skill is and what the checks found, before anyone decides.
pub fn describe(prepared: &Prepared) {
    print!("{}", describe_text(prepared));
}

/// [`describe`] as text (the chats show it).
pub fn describe_text(prepared: &Prepared) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    macro_rules! say {
        ($($t:tt)*) => {{
            let _ = writeln!(out, $($t)*);
        }};
    }
    let skill = &prepared.skill;
    say!(
        "{} {} — {}",
        visible_inline(&prepared.name),
        visible_inline(&skill.version),
        visible_inline(&skill.description)
    );
    let fetched = &prepared.fetched;
    let revision = fetched
        .revision
        .as_deref()
        .map(|r| format!(", {}", short(r)))
        .unwrap_or_default();
    say!(
        "  from    {} ({}{revision})",
        visible_inline(&fetched.source),
        fetched.kind
    );
    let names: Vec<&str> = prepared
        .files
        .iter()
        .map(|f| f.path.as_str())
        .take(12)
        .collect();
    let more = prepared.files.len().saturating_sub(names.len());
    say!(
        "  files   {} ({}): {}{}",
        prepared.files.len(),
        kib(prepared.total_bytes()),
        visible_inline(&names.join(", ")),
        if more > 0 {
            format!(", and {more} more")
        } else {
            String::new()
        }
    );
    if prepared.report.has_scripts() {
        say!(
            "  scripts {} — not run now, and installed without the executable bit; the model \
             can run them later through the approval gate",
            visible_inline(&prepared.report.scripts.join(", "))
        );
    }
    for lint in &prepared.lint {
        let tag = match lint.severity {
            Severity::Fail => "FAIL",
            Severity::Warn => "warn",
        };
        say!(
            "  lint    {tag} {}: {}",
            lint.field,
            visible_inline(&lint.message)
        );
    }
    for finding in prepared.report.findings.iter().take(20) {
        let at = if finding.line > 0 {
            format!("{}:{}", finding.file, finding.line)
        } else {
            finding.file.clone()
        };
        say!(
            "  scan    {} {} {} — {}",
            finding.level.label(),
            finding.rule,
            visible_inline(&at),
            finding.message
        );
    }
    if prepared.report.findings.len() > 20 {
        say!("  scan    … {} more", prepared.report.findings.len() - 20);
    }
    out
}

/// Lint failures and dangerous findings stop an install (the latter unless
/// forced); scripts need a yes.
fn decide(prepared: &Prepared, force: bool, yes: bool, verb: &str) -> Result<()> {
    if !prepared.failures().is_empty() {
        bail!(
            "not {verb}: {} fails the lint (above); fix the skill at its source",
            prepared.name
        );
    }
    if prepared.report.dangerous() && !force {
        bail!(
            "not {verb}: the scan found dangerous content in {} (above). Read the files; \
             --force {} it anyway",
            prepared.name,
            if verb == "installed" {
                "installs"
            } else {
                "updates"
            }
        );
    }
    let needs_yes = prepared.report.has_scripts() || prepared.report.dangerous();
    if !needs_yes || yes {
        return Ok(());
    }
    let why = if prepared.report.dangerous() {
        "dangerous findings".to_string()
    } else {
        match prepared.report.scripts.len() {
            1 => "1 script".to_string(),
            n => format!("{n} scripts"),
        }
    };
    if setup::terminal() {
        let question = format!("{} {} with {why}?", capitalized(verb), prepared.name);
        if setup::confirm(&question, false)? {
            return Ok(());
        }
        bail!("not {verb}");
    }
    bail!(
        "not {verb}: {} ships {why}; confirm on a terminal, or pass --yes after reading it",
        prepared.name
    )
}

fn capitalized(verb: &str) -> &'static str {
    if verb == "installed" {
        "Install"
    } else {
        "Update"
    }
}

async fn install(
    home: &Path,
    lib: &Library,
    raw: &str,
    name: Option<&str>,
    force: bool,
    yes: bool,
) -> Result<()> {
    let source = Source::parse(raw).map_err(|e| anyhow!(e))?;
    eprintln!("fetching {} …", visible_inline(&source.canonical()));
    let fetched = client(home)?.fetch(&source).await.map_err(|e| anyhow!(e))?;
    let prepared = hub::prepare(fetched, name).map_err(|e| anyhow!(e))?;
    describe(&prepared);
    decide(&prepared, force, yes, "installed")?;
    let dir = hub::install(lib, &prepared, force).map_err(|e| anyhow!(e))?;
    println!("installed {} → {}", prepared.name, dir.display());
    if prepared.skill.description.chars().count() > oscar_skills::DESCRIPTION_MAX {
        println!(
            "note: the skill index shows the first {} characters of its description",
            oscar_skills::DESCRIPTION_MAX
        );
    }
    Ok(())
}

async fn search(home: &Path, query: &str, limit: usize, site: Option<String>) -> Result<()> {
    let client = client(home)?;
    let (hits, errors) = match site {
        Some(site) => match client.search_site(&site, query).await {
            Ok(hits) => (hits, Vec::new()),
            Err(e) => (Vec::new(), vec![e]),
        },
        None => client.search(query, limit).await,
    };
    for error in &errors {
        eprintln!("note: {}", visible_inline(error));
    }
    if hits.is_empty() {
        if errors.is_empty() {
            println!("no skills found for \"{}\"", visible_inline(query));
            return Ok(());
        }
        bail!("search failed");
    }
    let width = hits
        .iter()
        .map(|h| h.identifier.chars().count())
        .max()
        .unwrap_or(0)
        .min(60);
    for hit in &hits {
        let installs = hit
            .installs
            .map(|n| format!(" ({n} installs)"))
            .unwrap_or_default();
        let about = if hit.description.is_empty() {
            hit.name.clone()
        } else {
            format!("{} — {}", hit.name, hit.description)
        };
        println!(
            "{:<width$}  {}{installs}  [{}]",
            visible_inline(&hit.identifier),
            visible_inline(&about),
            hit.hub
        );
    }
    println!(
        "Install one with `oscar skills install <id>`; nothing is installed without your say."
    );
    Ok(())
}

fn uninstall(lib: &Library, name: &str, yes: bool) -> Result<()> {
    let lock = Lock::load(lib.root()).map_err(|e| anyhow!(e))?;
    if let Some(entry) = lock.skills.get(name)
        && !yes
        && setup::terminal()
        && !setup::confirm(
            &format!("Remove {name} (from {})?", visible_inline(&entry.source)),
            false,
        )?
    {
        bail!("not removed");
    }
    let dir = hub::uninstall(lib, name).map_err(|e| anyhow!(e))?;
    println!("removed {name} ({})", dir.display());
    Ok(())
}

async fn update(
    home: &Path,
    lib: &Library,
    only: Option<&str>,
    check: bool,
    force: bool,
    yes: bool,
) -> Result<()> {
    let lock = Lock::load(lib.root()).map_err(|e| anyhow!(e))?;
    let names: Vec<String> = match only {
        Some(name) if lock.skills.contains_key(name) => vec![name.to_string()],
        Some(name) => bail!("`{name}` was not installed by `oscar skills install`"),
        None => lock.skills.keys().cloned().collect(),
    };
    if names.is_empty() {
        println!("no installed skills (see `oscar skills install`)");
        return Ok(());
    }
    let client = client(home)?;
    let mut failed = 0usize;
    for name in names {
        let entry = &lock.skills[&name];
        if entry.kind == "import" {
            println!("{name}: brought over by `oscar import`; there is no source to update from");
            continue;
        }
        let outcome = update_one(&client, lib, &name, entry, check, force, yes).await;
        match outcome {
            Ok(line) => println!("{name}: {line}"),
            Err(e) => {
                failed += 1;
                println!("{name}: {}", visible_inline(&e.to_string()));
            }
        }
    }
    if failed > 0 {
        bail!("{failed} skill(s) not updated");
    }
    Ok(())
}

async fn update_one(
    client: &Client,
    lib: &Library,
    name: &str,
    entry: &hub::Installed,
    check: bool,
    force: bool,
    yes: bool,
) -> Result<String> {
    let source = Source::parse(&entry.source).map_err(|e| anyhow!(e))?;
    let dir = lib.root().join(name);
    let edited = match hub::disk_hash(&dir, &entry.files) {
        Ok(hash) => hash != entry.hash,
        Err(_) => true,
    };
    if let Some(revision) = client.revision(&source).await.map_err(|e| anyhow!(e))?
        && entry.revision.as_deref() == Some(revision.as_str())
    {
        return Ok(format!("up to date ({})", short(&revision)));
    }
    let fetched = client.fetch(&source).await.map_err(|e| anyhow!(e))?;
    let prepared = hub::prepare(fetched, Some(name)).map_err(|e| anyhow!(e))?;
    if prepared.hash == entry.hash {
        return Ok("up to date (same content)".into());
    }
    let new_files: Vec<&str> = prepared
        .files
        .iter()
        .map(|f| f.path.as_str())
        .filter(|p| !entry.files.iter().any(|old| old == p))
        .collect();
    let gone: Vec<&str> = entry
        .files
        .iter()
        .map(String::as_str)
        .filter(|p| !prepared.files.iter().any(|f| f.path == *p))
        .collect();
    let mut change = format!(
        "update available ({} → {})",
        entry.revision.as_deref().map(short).unwrap_or("?"),
        prepared
            .fetched
            .revision
            .as_deref()
            .map(short)
            .unwrap_or("new content")
    );
    if !new_files.is_empty() {
        change.push_str(&format!("; new: {}", new_files.join(", ")));
    }
    if !gone.is_empty() {
        change.push_str(&format!("; removed: {}", gone.join(", ")));
    }
    if check {
        return Ok(change);
    }
    if edited && !force {
        bail!("{change}, but your copy was edited; --force replaces your edits");
    }
    println!("{name}: {change}");
    describe(&prepared);
    decide(&prepared, force, yes, "updated")?;
    hub::install(lib, &prepared, true).map_err(|e| anyhow!(e))?;
    Ok(format!(
        "updated to {}",
        prepared
            .fetched
            .revision
            .as_deref()
            .map(short)
            .unwrap_or("the new content")
    ))
}
