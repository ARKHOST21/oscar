//! `oscar skills pin | unpin | lock | unlock | history | rollback | adopt |
//! bundle`: the user's say over what happens to skills automatically.
//!
//! - pin: the curator never marks the skill stale or archives it, and
//!   `skill_manage` never deletes it (edits still work);
//! - lock: nothing automatic changes it at all: not the curator, not the
//!   background review or `/learn`, not the agent's skill tools;
//! - history / rollback: the skill ledger, every automatic change with a
//!   backup, undone one change at a time;
//! - adopt: an agent-managed skill becomes the user's (the curator leaves
//!   it alone from then on; lock it to keep the review off it too);
//! - bundle: skills loaded together (`/bundle`, see `skill_bundles`);
//! - disable / enable / toggle / categories: skills turned off (kept on
//!   disk and listed, but out of the model's index and refused when
//!   loaded), everywhere (`skills_disabled`) or on one surface
//!   (`skills_disabled_<surface>`), by name, by category or all bundled
//!   ones at once. `oscar-agent` always stays on.
//!
//! These need only Oscar's home.

use crate::toolsets::Surface;
use crate::visible_inline;
use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use oscar_skills::{Flags, Library, Skill};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Where a skill comes from: what `oscar skills list` and the chat's
/// `/skills` show beside it, and what `--source` picks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Source {
    /// Shipped with Oscar.
    Bundled,
    /// Every skill not shipped with Oscar: all of those below.
    Custom,
    /// Came with a plugin.
    Plugin,
    /// Installed with `oscar skills install`, or imported.
    Installed,
    /// Written by you.
    User,
    /// Written and kept up by Oscar (agent-managed).
    Agent,
    /// In a project's `.oscar/skills/` or `.agents/skills/`.
    Project,
    /// In a folder named in `skill_dirs`.
    Extra,
}

impl Source {
    /// Whether a skill from `from` is one this choice picks.
    pub fn picks(self, from: Source) -> bool {
        self == from || (self == Source::Custom && from != Source::Bundled)
    }

    /// The word for it (`bundled`, `custom`, …).
    pub fn word(self) -> &'static str {
        match self {
            Source::Bundled => "bundled",
            Source::Custom => "custom",
            Source::Plugin => "plugin",
            Source::Installed => "installed",
            Source::User => "user",
            Source::Agent => "agent",
            Source::Project => "project",
            Source::Extra => "extra",
        }
    }

    /// The choice a word names (lower case, as the other words of the
    /// commands).
    pub fn parse(word: &str) -> Option<Source> {
        <Source as clap::ValueEnum>::from_str(word, false).ok()
    }
}

/// One skill as the lists show it: where it comes from and its tags.
pub struct Listed {
    pub from: Source,
    /// Where it comes from (` [bundled, read-only]`, ` [from …]`; none for
    /// your own).
    pub origin: String,
    /// ` [local notes]`, and whether they need a look.
    pub notes: Option<(String, bool)>,
    /// ` [off]` or ` [off on telegram]`.
    pub off: Option<String>,
    pub off_everywhere: bool,
    /// The surfaces it is turned off on by their own lists.
    pub off_on: Vec<String>,
}

impl Listed {
    /// All its tags, as `oscar skills list` prints them.
    pub fn tags(&self) -> String {
        let notes = self.notes.as_ref().map(|(n, _)| n.as_str());
        [Some(self.origin.as_str()), notes, self.off.as_deref()]
            .into_iter()
            .flatten()
            .collect()
    }
}

/// Whether a listed skill is one the filters pick: from one of `sources`
/// (any, when none) and, with `off`, turned off somewhere.
pub fn picked(sources: &[Source], off: bool, listed: &Listed) -> bool {
    (sources.is_empty() || sources.iter().any(|s| s.picks(listed.from)))
        && (!off || listed.off.is_some())
}

/// The filters in words (`custom, off`), for "no skills: …".
pub fn filter_words(sources: &[Source], off: bool) -> String {
    let mut words: Vec<&str> = sources.iter().map(|s| s.word()).collect();
    if off {
        words.push("off");
    }
    words.join(", ")
}

/// The skills installed from elsewhere, by name (their provenance).
pub fn installed(lib: &Library) -> BTreeMap<String, oscar_skills::hub::Installed> {
    oscar_skills::hub::Lock::load(lib.root())
        .map(|lock| lock.skills)
        .unwrap_or_default()
}

/// How `skill` shows in `oscar skills list` and `/skills`.
pub fn listed(
    home: &Path,
    lib: &Library,
    installed: &BTreeMap<String, oscar_skills::hub::Installed>,
    skill: &Skill,
) -> Listed {
    use oscar_skills::Origin;
    let source = installed
        .get(&skill.name)
        .filter(|_| !skill.origin.is_bundled() && !skill.origin.is_external())
        .map(|entry| entry.source.clone());
    let folder = || {
        skill
            .path
            .parent()
            .and_then(Path::parent)
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    };
    let plugin = skill
        .path
        .strip_prefix(home.join("plugins"))
        .ok()
        .and_then(|rest| rest.components().next())
        .map(|c| c.as_os_str().to_string_lossy().to_string());
    let (from, origin) = match (skill.origin, plugin, source) {
        (Origin::Bundled, Some(plugin), _) => (
            Source::Plugin,
            format!(" [plugin {}, read-only]", visible_inline(&plugin)),
        ),
        (Origin::Bundled, None, _) => (Source::Bundled, " [bundled, read-only]".to_string()),
        (_, _, Some(source)) => (
            Source::Installed,
            format!(" [from {}]", visible_inline(&source)),
        ),
        (Origin::User, ..) => (Source::User, String::new()),
        (Origin::Agent, ..) => (Source::Agent, " [agent-managed]".to_string()),
        (Origin::Project, ..) => (
            Source::Project,
            format!(" [project, {}]", visible_inline(&folder())),
        ),
        (Origin::Extra, ..) => (
            Source::Extra,
            format!(" [extra, {}]", visible_inline(&folder())),
        ),
    };
    // Notes kept beside it, and whether they need a look.
    let notes =
        (oscar_skills::notes::takes_notes(skill) && lib.notes(&skill.name).is_some()).then(|| {
            if lib.notes_stale(skill) {
                (
                    " [local notes: written for an earlier version, check them]".to_string(),
                    true,
                )
            } else {
                (" [local notes]".to_string(), false)
            }
        });
    // Where it is turned off.
    let where_off = lib.disabled_where(&skill.name);
    let off = if where_off.everywhere {
        Some(" [off]".to_string())
    } else if !where_off.surfaces.is_empty() {
        Some(format!(" [off on {}]", where_off.surfaces.join(", ")))
    } else {
        None
    };
    Listed {
        from,
        origin,
        notes,
        off,
        off_everywhere: where_off.everywhere,
        off_on: where_off.surfaces,
    }
}

#[derive(Subcommand)]
pub enum MoreCmd {
    /// Keep a skill: never marked stale or archived by the curator, never
    /// deleted by the agent.
    Pin {
        name: String,
    },
    Unpin {
        name: String,
    },
    /// Freeze a skill: nothing automatic changes it (the curator, the
    /// background review, the agent's skill tools); your edits still work.
    Lock {
        name: String,
    },
    Unlock {
        name: String,
    },
    /// The recorded automatic changes of a skill (all skills without a
    /// name), newest last.
    History {
        name: Option<String>,
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// Undo one change of a skill: the one given (`oscar skills history`
    /// lists them), else the newest not undone yet.
    Rollback {
        name: String,
        change: Option<String>,
    },
    /// Make an agent-managed skill yours: the curator leaves it alone from
    /// now on (lock it to keep the background review off it too).
    Adopt {
        name: String,
    },
    /// Skill bundles: several skills loaded together with `/bundle <name>`.
    Bundle {
        #[command(subcommand)]
        cmd: BundleCmd,
    },
    /// Turn skills off: kept on disk and listed, but out of the model's
    /// index and refused when loaded. Skill names, categories (`oscar skills
    /// categories`), or --bundled for every skill Oscar ships. `oscar-agent`
    /// stays on.
    Disable {
        /// Skill names or categories (a skill's name wins).
        names: Vec<String>,
        /// Every bundled skill (shipped with Oscar).
        #[arg(long)]
        bundled: bool,
        /// One surface only: cli, tui, matrix, telegram, discord, slack, api,
        /// acp or cron (`skills_disabled_<surface>`).
        #[arg(long, value_name = "SURFACE")]
        on: Option<String>,
    },
    /// Turn skills on again: names, categories or --bundled (--on SURFACE:
    /// in that surface's own list).
    Enable {
        names: Vec<String>,
        #[arg(long)]
        bundled: bool,
        #[arg(long, value_name = "SURFACE")]
        on: Option<String>,
    },
    /// Tick skills on and off in a list on the terminal (type to narrow,
    /// Space switches, Enter saves).
    Toggle {
        /// Whole categories at once.
        #[arg(long)]
        categories: bool,
        /// That surface's own list (default: the list for everywhere).
        #[arg(long, value_name = "SURFACE")]
        on: Option<String>,
    },
    /// The categories: how many skills each has, and which are off.
    Categories {
        /// As that surface has them.
        #[arg(long, value_name = "SURFACE")]
        on: Option<String>,
    },
    /// Local notes kept beside bundled skills (what Oscar learned here about
    /// a bundled or plugin skill, approved by you; loaded with the skill):
    /// every skill that has some, or one skill's.
    Notes {
        name: Option<String>,
        /// Mark them as checked against the skill's text as it is now (after
        /// an update said to check them).
        #[arg(long, requires = "name", conflicts_with = "clear")]
        checked: bool,
        /// Remove them (`oscar skills rollback <name>` brings them back).
        #[arg(long, requires = "name")]
        clear: bool,
    },
}

#[derive(Subcommand)]
pub enum BundleCmd {
    /// Every bundle and its skills.
    List,
    /// One bundle: its skills (and which are missing) and instruction.
    Show { name: String },
}

/// `--on`: a surface, or a clear refusal.
pub(crate) fn surface_arg(on: Option<&str>) -> Result<Option<Surface>> {
    on.map(|text| {
        Surface::parse(text).ok_or_else(|| {
            anyhow!(
                "--on takes cli, tui, matrix, telegram, discord, slack, api, acp or cron (got \
                 `{}`)",
                visible_inline(text)
            )
        })
    })
    .transpose()
}

/// Where a list applies, for messages: `everywhere` or `on telegram`.
fn where_of(surface: Option<Surface>) -> String {
    match surface {
        Some(surface) => format!("on {}", surface.id()),
        None => "everywhere".into(),
    }
}

/// The skills, each with its category.
fn categorized(lib: &Library) -> Result<Vec<(Skill, String)>> {
    Ok(lib
        .list()
        .map_err(|e| anyhow!(e))?
        .into_iter()
        .map(|skill| {
            let category = lib.category(&skill);
            (skill, category)
        })
        .collect())
}

/// The skills `words` name (a skill's name, else every skill of a
/// category), plus every bundled one with `bundled`. A word that names a
/// skill already in `listed` counts too, so a skill no longer installed
/// can still be taken off a list.
fn resolve(
    skills: &[(Skill, String)],
    words: &[String],
    bundled: bool,
    listed: &[String],
    cmd: &str,
) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let mut unknown = Vec::new();
    for word in words {
        let word = word.trim();
        if skills.iter().any(|(s, _)| s.name == word) || listed.iter().any(|l| l == word) {
            names.insert(word.to_string());
            continue;
        }
        let category = word.to_ascii_lowercase();
        let of: Vec<&str> = skills
            .iter()
            .filter(|(_, c)| *c == category)
            .map(|(s, _)| s.name.as_str())
            .collect();
        if of.is_empty() {
            unknown.push(visible_inline(word));
        } else {
            names.extend(of.into_iter().map(str::to_string));
        }
    }
    if !unknown.is_empty() {
        bail!(
            "no skill or category named {} (`{cmd} list`, `{cmd} categories`)",
            unknown.join(", ")
        );
    }
    if bundled {
        names.extend(
            skills
                .iter()
                .filter(|(s, _)| s.origin.is_bundled() && oscar_skills::bundled::ships(&s.name))
                .map(|(s, _)| s.name.clone()),
        );
    }
    Ok(names)
}

/// Write the list of turned-off skills for `surface` (none: the key goes).
fn save_list(home: &Path, surface: Option<Surface>, names: &BTreeSet<String>) -> Result<()> {
    let key = crate::disabled_key(surface);
    if names.is_empty() {
        crate::config_cmd::unset_key(home, &key)?;
    } else {
        let list: Vec<&str> = names.iter().map(String::as_str).collect();
        crate::config_cmd::set_key(home, &key, &list.join(", "))?;
    }
    Ok(())
}

/// Names for a message: all of them up to a dozen, then a count.
fn some_names<'a>(names: impl IntoIterator<Item = &'a String>) -> String {
    let names: Vec<&String> = names.into_iter().collect();
    let shown: Vec<String> = names.iter().take(12).map(|n| visible_inline(n)).collect();
    match names.len() {
        n if n > 12 => format!("{} and {} more", shown.join(", "), n - 12),
        _ => shown.join(", "),
    }
}

/// `oscar skills disable | enable`, and `/skills disable | enable` in the
/// terminal chats: `cmd` is how the hints name the command (`oscar skills`,
/// `/skills`).
pub fn switch(
    home: &Path,
    lib: &Library,
    words: &[String],
    bundled: bool,
    on: Option<&str>,
    off: bool,
    cmd: &str,
) -> Result<String> {
    if words.is_empty() && !bundled {
        bail!("name the skills or categories (or --bundled for every bundled skill)");
    }
    let surface = surface_arg(on)?;
    let skills = categorized(lib)?;
    let listed = crate::disabled_skills_on(home, surface);
    let mut chosen = resolve(&skills, words, bundled, &listed, cmd)?;
    let mut out = Vec::new();
    let essential: Vec<String> = chosen
        .iter()
        .filter(|n| oscar_skills::bundled::ESSENTIAL.contains(&n.as_str()))
        .cloned()
        .collect();
    if off && !essential.is_empty() {
        for name in &essential {
            chosen.remove(name);
        }
        out.push(format!(
            "{} stays on: it is how Oscar knows itself",
            essential.join(", ")
        ));
    }
    let before: BTreeSet<String> = listed.into_iter().collect();
    let mut after = before.clone();
    let place = where_of(surface);
    let key = crate::disabled_key(surface);
    if off {
        after.extend(chosen.iter().cloned());
        let added: Vec<&String> = after.difference(&before).collect();
        if added.is_empty() {
            if !chosen.is_empty() {
                out.push(format!("already off {place}: {}", some_names(&chosen)));
            }
        } else {
            out.push(format!(
                "turned off {place} ({key}): {}; new conversations go without {}",
                some_names(added.iter().copied()),
                if added.len() == 1 { "it" } else { "them" }
            ));
        }
    } else {
        for name in &chosen {
            after.remove(name);
        }
        let removed: Vec<&String> = before.difference(&after).collect();
        if removed.is_empty() {
            out.push(format!("not off {place}: {}", some_names(&chosen)));
        } else {
            out.push(format!(
                "on again {place}: {}; new conversations have {}",
                some_names(removed.iter().copied()),
                if removed.len() == 1 { "it" } else { "them" }
            ));
        }
        // Still off somewhere else.
        for name in &chosen {
            let still = lib.disabled_where(name);
            match surface {
                Some(_) if still.everywhere => out.push(format!(
                    "{name} is still off everywhere (skills_disabled): `{cmd} enable {name}`"
                )),
                None if !still.surfaces.is_empty() => out.push(format!(
                    "{name} is still off on {} (`{cmd} enable {name} --on {}`)",
                    still.surfaces.join(", "),
                    still.surfaces[0]
                )),
                _ => {}
            }
        }
    }
    if after != before {
        save_list(home, surface, &after)?;
    }
    Ok(out.join("\n"))
}

/// `oscar skills categories` (`/skills categories` in the terminal chats:
/// `cmd` as for [`switch`]).
pub fn categories_report(lib: &Library, on: Option<&str>, cmd: &str) -> Result<String> {
    let surface = surface_arg(on)?;
    let mut by: BTreeMap<String, Vec<(String, bool)>> = BTreeMap::new();
    for (skill, category) in categorized(lib)? {
        let off = lib.is_disabled_on(&skill.name, surface.map(|s| s.id()));
        by.entry(category).or_default().push((skill.name, off));
    }
    let mut lines = vec![format!("Categories ({}):", where_of(surface))];
    for (category, skills) in &by {
        let off: Vec<&String> = skills.iter().filter(|(_, o)| *o).map(|(n, _)| n).collect();
        let note = match off.len() {
            0 => String::new(),
            n if n == skills.len() => ", all off".into(),
            _ => format!(", off: {}", some_names(off)),
        };
        lines.push(format!(
            "  {:<24} {} skill{}{note}",
            visible_inline(category),
            skills.len(),
            if skills.len() == 1 { "" } else { "s" }
        ));
    }
    lines.push(if cmd == "oscar skills" {
        "`oscar skills disable <category>` turns one off; `oscar skills toggle --categories` \
         ticks them in a list"
            .into()
    } else {
        format!("`{cmd} disable <category>` turns one off")
    });
    Ok(lines.join("\n"))
}

/// A skill the user's flags apply to: one of the user's own (or agent-
/// managed) skills.
fn flaggable(lib: &Library, name: &str) -> Result<()> {
    let skill = lib.get(name).map_err(|e| anyhow!(e))?;
    if skill.origin.is_bundled() || skill.origin.is_external() {
        bail!(
            "`{name}` is a {} skill: nothing automatic changes it anyway",
            skill.origin.label()
        );
    }
    Ok(())
}

/// Every skill with notes, one line each; one skill's notes in full.
pub fn notes_report(lib: &Library, name: Option<&str>) -> String {
    let state = |name: &str| match lib.get(name) {
        Ok(skill) if !oscar_skills::notes::takes_notes(&skill) => match skill.origin {
            oscar_skills::Origin::User | oscar_skills::Origin::Agent => {
                " (a skill of yours has this name now: they do not load)"
            }
            _ => " (a project's or another folder's skill has this name now: they do not load)",
        },
        Ok(skill) if lib.notes_stale(&skill) => {
            " (written for an earlier version of the skill: check them)"
        }
        Ok(_) => "",
        Err(_) => " (the skill is no longer installed)",
    };
    match name {
        None => {
            let noted = lib.noted();
            if noted.is_empty() {
                return "No skill has local notes.".into();
            }
            noted
                .iter()
                .map(|n| {
                    let about = lib
                        .notes(n)
                        .map(|notes| oscar_learn::proposal::notes_summary(&notes.text))
                        .unwrap_or_default();
                    format!("{n}: {}{}", visible_inline(&about), state(n))
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        Some(name) => match lib.notes(name) {
            None => format!("{name} has no local notes."),
            Some(notes) => format!(
                "Local notes on {name}{}:\n\n{}",
                state(name),
                crate::visible(notes.text.trim())
            ),
        },
    }
}

pub fn run(home: &Path, cmd: MoreCmd) -> Result<()> {
    // Turning skills on and off sees every bundled skill, in a home that
    // has not started Oscar yet too.
    if matches!(
        cmd,
        MoreCmd::Disable { .. }
            | MoreCmd::Enable { .. }
            | MoreCmd::Toggle { .. }
            | MoreCmd::Categories { .. }
    ) && std::env::var_os("OSCAR_BUNDLED_SKILLS").is_none()
        && let Err(e) = oscar_skills::bundled::sync(&home.join("skills-bundled"))
    {
        tracing::warn!("bundled skills not synced: {e}");
    }
    let lib = crate::with_disabled_lists(crate::skills_hub::library_at(home), home);
    let set = |name: &str, change: &dyn Fn(&mut Flags)| -> Result<Flags> {
        flaggable(&lib, name)?;
        let mut flags = lib.flags_of(name);
        change(&mut flags);
        lib.set_flags(name, flags).map_err(|e| anyhow!(e))?;
        Ok(flags)
    };
    match cmd {
        MoreCmd::Disable { names, bundled, on } => {
            println!(
                "{}",
                switch(
                    home,
                    &lib,
                    &names,
                    bundled,
                    on.as_deref(),
                    true,
                    "oscar skills"
                )?
            );
        }
        MoreCmd::Enable { names, bundled, on } => {
            println!(
                "{}",
                switch(
                    home,
                    &lib,
                    &names,
                    bundled,
                    on.as_deref(),
                    false,
                    "oscar skills"
                )?
            );
        }
        MoreCmd::Categories { on } => println!(
            "{}",
            categories_report(&lib, on.as_deref(), "oscar skills")?
        ),
        MoreCmd::Toggle { categories, on } => {
            let surface = surface_arg(on.as_deref())?;
            let skills = categorized(&lib)?;
            let listed: BTreeSet<String> = crate::disabled_skills_on(home, surface)
                .into_iter()
                .collect();
            let Some(after) =
                crate::skills_toggle::run(&lib, &skills, &listed, surface, categories)?
            else {
                println!("nothing changed");
                return Ok(());
            };
            if after == listed {
                println!("nothing changed");
                return Ok(());
            }
            save_list(home, surface, &after)?;
            let off: Vec<&String> = after.difference(&listed).collect();
            let on_again: Vec<&String> = listed.difference(&after).collect();
            let place = where_of(surface);
            if !off.is_empty() {
                println!("turned off {place}: {}", some_names(off));
            }
            if !on_again.is_empty() {
                println!("on again {place}: {}", some_names(on_again));
            }
            println!("new conversations go by it");
        }
        MoreCmd::Notes {
            name,
            checked,
            clear,
        } => {
            let said = match name.as_deref() {
                Some(name) if clear => match lib.clear_notes(name, "user") {
                    Ok(true) => format!(
                        "cleared the notes on {name} (`oscar skills rollback {name}` brings them \
                         back)"
                    ),
                    Ok(false) => format!("{name} has no local notes."),
                    Err(e) => bail!("{e}"),
                },
                Some(name) if checked => match lib.check_notes(name, "user") {
                    Ok(true) => {
                        format!("the notes on {name} are marked as checked against its text now")
                    }
                    Ok(false) => format!("{name} has no local notes."),
                    Err(e) => bail!("{e}"),
                },
                name => notes_report(&lib, name),
            };
            println!("{said}");
        }
        MoreCmd::Pin { name } => {
            set(&name, &|f| f.pinned = true)?;
            println!(
                "pinned {name}: the curator never marks it stale or archives it, and the agent \
                 does not delete it"
            );
        }
        MoreCmd::Unpin { name } => {
            set(&name, &|f| f.pinned = false)?;
            if lib.get(&name).is_ok_and(|s| s.pinned) {
                println!(
                    "unpinned {name} here; its SKILL.md still says `pinned: true` (remove that \
                     line to unpin it fully)"
                );
            } else {
                println!("unpinned {name}");
            }
        }
        MoreCmd::Lock { name } => {
            set(&name, &|f| f.locked = true)?;
            println!(
                "locked {name}: the curator, the background review and the agent's skill tools \
                 leave it as it is; your own edits still work"
            );
        }
        MoreCmd::Unlock { name } => {
            set(&name, &|f| f.locked = false)?;
            println!("unlocked {name}");
        }
        MoreCmd::History { name, limit } => {
            let ledger = oscar_skills::ledger::Ledger::of(&lib);
            let all = ledger.history(name.as_deref());
            if all.is_empty() {
                println!(
                    "no recorded changes{}",
                    name.map(|n| format!(" of {n}")).unwrap_or_default()
                );
                return Ok(());
            }
            let undone: Vec<String> = ledger
                .history(None)
                .into_iter()
                .filter_map(|c| c.undoes)
                .collect();
            let skip = all.len().saturating_sub(limit.max(1));
            for change in all.into_iter().skip(skip) {
                let mut extra = Vec::new();
                if !change.note.is_empty() {
                    extra.push(visible_inline(&change.note));
                }
                if change.backup.is_some() {
                    extra.push("backed up".into());
                }
                if undone.contains(&change.id) {
                    extra.push("rolled back".into());
                }
                println!(
                    "{}  {}  {:<11} {:<8} {}{}",
                    change.id,
                    change.at.format("%Y-%m-%d %H:%M"),
                    change.action,
                    change.actor,
                    visible_inline(&change.skill),
                    if extra.is_empty() {
                        String::new()
                    } else {
                        format!("  ({})", extra.join("; "))
                    }
                );
            }
            println!("`oscar skills rollback <skill> [change]` undoes one.");
        }
        MoreCmd::Rollback { name, change } => {
            let ledger = oscar_skills::ledger::Ledger::of(&lib);
            let said = ledger
                .rollback(&lib, &name, change.as_deref())
                .map_err(|e| anyhow!(e))?;
            println!("{}", visible_inline(&said));
        }
        MoreCmd::Adopt { name } => {
            let said = oscar_skills::curator::adopt(&lib, &name).map_err(|e| anyhow!(e))?;
            println!("{said}");
        }
        MoreCmd::Bundle { cmd } => match cmd {
            BundleCmd::List => println!("{}", crate::skill_bundles::listing(home, '/')),
            BundleCmd::Show { name } => println!(
                "{}",
                crate::visible(
                    &crate::skill_bundles::show(home, &lib, &name).map_err(|e| anyhow!(e))?
                )
            ),
        },
    }
    Ok(())
}
