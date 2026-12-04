//! Skills in the platforms' command menus: Telegram's `/` button and
//! Discord's slash commands list the built-in commands, then the skills
//! used most (the rest in name order), as many as the platform takes (100
//! commands on both). Typing one runs the skill for that message, like
//! `!<skill>`. When the skills change (`!reload-skills`, an accepted skill,
//! or a look every few minutes for changes made elsewhere) the menus are
//! published again, only where their commands changed and at most once a
//! minute per platform (see [`Menus`]).
//!
//! Telegram command names take only lowercase letters, digits and `_`, so
//! `my-skill` is offered as `/my_skill` (which still finds the skill).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The most commands a menu holds (Telegram and Discord alike).
pub const PLATFORM_LIMIT: usize = 100;

/// How a platform spells command names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spelling {
    /// `[a-z0-9_]{1,32}`.
    Telegram,
    /// `[a-z0-9_-]{1,32}`.
    Discord,
}

impl Spelling {
    /// The surface whose menus are spelled this way.
    pub fn surface(self) -> crate::toolsets::Surface {
        match self {
            Spelling::Telegram => crate::toolsets::Surface::Telegram,
            Spelling::Discord => crate::toolsets::Surface::Discord,
        }
    }

    /// `skill` as a command name here, if it can be one.
    pub fn command(self, skill: &str) -> Option<String> {
        let lower = skill.trim().to_ascii_lowercase();
        let name = match self {
            Spelling::Telegram => lower.replace('-', "_"),
            Spelling::Discord => lower,
        };
        let ok = !name.is_empty()
            && name.len() <= 32
            && name.chars().all(|c| {
                c.is_ascii_lowercase()
                    || c.is_ascii_digit()
                    || c == '_'
                    || (c == '-' && self == Spelling::Discord)
            });
        ok.then_some(name)
    }
}

/// `builtin` (name, description), then skills as commands: by uses (most
/// first), then by name, up to `limit` entries in all. A skill whose
/// command name is taken by a built-in is left out.
pub fn menu(
    builtin: &[(&str, &str)],
    skills: &[(String, String, u64)],
    spelling: Spelling,
    limit: usize,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = builtin
        .iter()
        .take(limit)
        .map(|(n, d)| (n.to_string(), d.to_string()))
        .collect();
    let mut taken: BTreeSet<String> = out.iter().map(|(n, _)| n.replace('-', "_")).collect();
    let mut ranked: Vec<&(String, String, u64)> = skills.iter().collect();
    ranked.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    for (name, description, _) in ranked {
        if out.len() >= limit {
            break;
        }
        let Some(command) = spelling.command(name) else {
            continue;
        };
        if !taken.insert(command.replace('-', "_")) {
            continue;
        }
        let description = description.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut text = format!("Skill: {description}");
        if text.chars().count() > 100 {
            text = text.chars().take(99).collect::<String>() + "…";
        }
        out.push((command, text));
    }
    out
}

/// The skills of this home with how often each was used: not the ones
/// turned off everywhere or on `surface`.
pub fn skills_by_use(
    cfg: &crate::Cfg,
    surface: crate::toolsets::Surface,
) -> Vec<(String, String, u64)> {
    let library = crate::library(cfg);
    let usage = library.usage().unwrap_or_default();
    library
        .list()
        .map(|skills| {
            skills
                .into_iter()
                .filter(|s| !library.is_disabled_on(&s.name, Some(surface.id())))
                .map(|s| {
                    let uses = usage.get(&s.name).map(|u| u.uses).unwrap_or(0);
                    (s.name, s.description, uses)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The menu for `spelling`'s platform: the built-in commands and the
/// skills, within the platform's limit.
pub fn for_platform(cfg: &crate::Cfg, spelling: Spelling) -> Vec<(String, String)> {
    menu(
        &crate::gateway_cmd::menu(),
        &skills_by_use(cfg, spelling.surface()),
        spelling,
        PLATFORM_LIMIT,
    )
}

/// The least time between two menus published to one platform after the
/// first: a burst of skill changes becomes one update, well inside both
/// platforms' rate limits (whose 429s the clients wait out besides).
pub const REPUBLISH_GAP: Duration = Duration::from_secs(60);

/// Makes a platform's menu as the skills are now.
pub type MakeMenu = Arc<dyn Fn(Spelling) -> Vec<(String, String)> + Send + Sync>;

/// The menus the running platforms published, republished when the skills
/// change (`!reload-skills`, an accepted skill, a periodic look): only a
/// menu whose commands changed, at most once per [`REPUBLISH_GAP`] per
/// platform (a change inside it goes out when it ends).
pub struct Menus {
    make: MakeMenu,
    gap: Duration,
    entries: Mutex<Vec<Entry>>,
}

struct Entry {
    platform: Arc<dyn oscar_gateway::chat::Platform>,
    spelling: Spelling,
    /// The menu the platform has.
    published: Vec<(String, String)>,
    /// When it was last republished.
    at: Option<Instant>,
    /// A republish is on its way.
    due: bool,
}

/// The same commands, in whatever order (a new ranking alone is no change).
fn same_commands(a: &[(String, String)], b: &[(String, String)]) -> bool {
    let sorted = |m: &[(String, String)]| {
        let mut m = m.to_vec();
        m.sort();
        m
    };
    sorted(a) == sorted(b)
}

impl Menus {
    pub fn new(make: MakeMenu) -> Self {
        Self::with_gap(make, REPUBLISH_GAP)
    }

    pub fn with_gap(make: MakeMenu, gap: Duration) -> Self {
        Self {
            make,
            gap,
            entries: Mutex::new(Vec::new()),
        }
    }

    /// Keep `platform`'s menu up to date; `published` is what it got at
    /// start.
    pub fn track(
        &self,
        platform: Arc<dyn oscar_gateway::chat::Platform>,
        spelling: Spelling,
        published: Vec<(String, String)>,
    ) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.retain(|e| e.platform.name() != platform.name());
            entries.push(Entry {
                platform,
                spelling,
                published,
                at: None,
                due: false,
            });
        }
    }

    /// The skills may have changed: every menu made again, and those that
    /// changed republished (now, or when the gap since the last one ends).
    /// One line per menu on its way, for a reply.
    pub fn refresh(self: &Arc<Self>) -> Vec<String> {
        let spellings: Vec<Spelling> = match self.entries.lock() {
            Ok(entries) => entries.iter().map(|e| e.spelling).collect(),
            Err(_) => return Vec::new(),
        };
        let fresh: Vec<(Spelling, Vec<(String, String)>)> =
            spellings.into_iter().map(|s| (s, (self.make)(s))).collect();
        let mut notes = Vec::new();
        let Ok(mut entries) = self.entries.lock() else {
            return notes;
        };
        for entry in entries.iter_mut() {
            let Some((_, menu)) = fresh.iter().find(|(s, _)| *s == entry.spelling) else {
                continue;
            };
            if same_commands(menu, &entry.published) {
                continue;
            }
            let label = menu_label(entry.platform.name());
            if entry.due {
                notes.push(format!("The {label} is updated shortly."));
                continue;
            }
            let wait = entry
                .at
                .map(|at| self.gap.saturating_sub(at.elapsed()))
                .unwrap_or_default();
            entry.due = true;
            let name = entry.platform.name();
            let menus = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                menus.publish(name).await;
            });
            notes.push(if wait.is_zero() {
                format!("The {label} is being updated.")
            } else {
                format!("The {label} is updated in {}s.", wait.as_secs().max(1))
            });
        }
        notes
    }

    /// Publish `name`'s menu as the skills are now, unless it is what the
    /// platform has.
    async fn publish(&self, name: &str) {
        let found = self.entries.lock().ok().and_then(|entries| {
            entries
                .iter()
                .find(|e| e.platform.name() == name)
                .map(|e| (e.platform.clone(), e.spelling, e.published.clone()))
        });
        let Some((platform, spelling, published)) = found else {
            return;
        };
        let menu = (self.make)(spelling);
        let outcome = if same_commands(&menu, &published) {
            None
        } else {
            Some(platform.set_commands(&menu).await)
        };
        if let Ok(mut entries) = self.entries.lock()
            && let Some(entry) = entries.iter_mut().find(|e| e.platform.name() == name)
        {
            entry.due = false;
            match outcome {
                None => {}
                Some(Ok(_)) => {
                    entry.published = menu;
                    entry.at = Some(Instant::now());
                }
                Some(Err(e)) => {
                    entry.at = Some(Instant::now());
                    tracing::warn!("{name}: the command menu was not updated: {e}");
                }
            }
        }
    }
}

/// How people call a platform's command menu.
fn menu_label(platform: &str) -> String {
    match platform {
        "telegram" => "Telegram / menu".into(),
        "discord" => "Discord slash command list".into(),
        other => format!("{other} command menu"),
    }
}

/// How `platform` spells its commands, if it has a menu.
pub fn spelling_of(platform: &str) -> Option<Spelling> {
    match platform {
        "telegram" => Some(Spelling::Telegram),
        "discord" => Some(Spelling::Discord),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A platform that only takes menus, and counts them.
    struct FakeMenuPlatform {
        name: &'static str,
        menus: Mutex<Vec<Vec<(String, String)>>>,
    }

    #[async_trait::async_trait]
    impl oscar_gateway::chat::Platform for FakeMenuPlatform {
        fn name(&self) -> &'static str {
            self.name
        }

        async fn next(
            &self,
            _cursor: Option<&str>,
        ) -> Result<oscar_gateway::chat::Incoming, oscar_gateway::chat::NextError> {
            std::future::pending().await
        }

        async fn set_commands(&self, commands: &[(String, String)]) -> Result<bool, String> {
            self.menus.lock().unwrap().push(commands.to_vec());
            Ok(true)
        }
    }

    fn entry(name: &str) -> (String, String) {
        (name.to_string(), format!("about {name}"))
    }

    async fn settle(platform: &FakeMenuPlatform, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while platform.menus.lock().unwrap().len() < count {
            assert!(Instant::now() < deadline, "no menu published");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn menus_are_republished_only_when_their_commands_change_and_spaced_out() {
        let skills: Arc<Mutex<Vec<(String, String)>>> =
            Arc::new(Mutex::new(vec![entry("new"), entry("pdf")]));
        let source = skills.clone();
        let make: MakeMenu = Arc::new(move |_| source.lock().unwrap().clone());
        let menus = Arc::new(Menus::with_gap(make, Duration::from_millis(300)));
        let telegram = Arc::new(FakeMenuPlatform {
            name: "telegram",
            menus: Mutex::default(),
        });
        menus.track(
            telegram.clone(),
            Spelling::Telegram,
            vec![entry("new"), entry("pdf")],
        );
        // Nothing changed: nothing is published.
        assert!(menus.refresh().is_empty());
        // Only the order changed: still nothing.
        *skills.lock().unwrap() = vec![entry("pdf"), entry("new")];
        assert!(menus.refresh().is_empty());
        // A new skill: published at once.
        skills.lock().unwrap().push(entry("maps"));
        let notes = menus.refresh();
        assert_eq!(notes, ["The Telegram / menu is being updated."]);
        settle(&telegram, 1).await;
        assert!(telegram.menus.lock().unwrap()[0].contains(&entry("maps")));
        assert!(menus.refresh().is_empty(), "published: no change left");
        // Another change right after: it waits for the gap, then goes.
        skills.lock().unwrap().push(entry("deploy"));
        let notes = menus.refresh();
        assert!(notes[0].contains("is updated in"), "{notes:?}");
        // Asked again while it waits: still one on its way.
        skills.lock().unwrap().push(entry("weather"));
        assert_eq!(menus.refresh(), ["The Telegram / menu is updated shortly."]);
        assert_eq!(telegram.menus.lock().unwrap().len(), 1, "not yet");
        settle(&telegram, 2).await;
        // The one that went out has both changes.
        let last = telegram.menus.lock().unwrap()[1].clone();
        assert!(last.contains(&entry("deploy")) && last.contains(&entry("weather")));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(telegram.menus.lock().unwrap().len(), 2);
    }

    #[test]
    fn skills_follow_the_commands_most_used_first_within_the_limit() {
        let builtin = [("new", "Start over"), ("status", "Model and usage")];
        let skills = vec![
            ("pdf".to_string(), "Read and fill PDFs".to_string(), 3),
            ("git-review".into(), "Review a branch".into(), 9),
            ("Bad Name".into(), "no".into(), 50),
            ("status".into(), "shadowed by the built-in".into(), 99),
            ("zebra".into(), "never used".into(), 0),
        ];
        let telegram = menu(&builtin, &skills, Spelling::Telegram, 4);
        let names: Vec<&str> = telegram.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["new", "status", "git_review", "pdf"]);
        assert_eq!(telegram[2].1, "Skill: Review a branch");

        let discord = menu(&builtin, &skills, Spelling::Discord, 100);
        let names: Vec<&str> = discord.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["new", "status", "git-review", "pdf", "zebra"]);
    }

    #[test]
    fn a_telegram_menu_entry_finds_its_skill() {
        let skills = vec![("git-review".to_string(), "Review a branch".to_string())];
        let found = crate::live::split_skills("/git_review main", '/', &skills, |_| false);
        assert_eq!(
            found,
            Some((vec!["git-review".to_string()], "main".to_string()))
        );
    }

    #[test]
    fn the_real_menu_leaves_room_for_skills() {
        let builtin = crate::gateway_cmd::menu();
        assert!(builtin.len() < PLATFORM_LIMIT - 20, "{}", builtin.len());
        let long = "word ".repeat(80);
        let skills = vec![("long".to_string(), long, 1)];
        let menu = menu(&builtin, &skills, Spelling::Telegram, PLATFORM_LIMIT);
        let (_, description) = menu.last().unwrap();
        assert!(description.chars().count() <= 100);
    }
}
