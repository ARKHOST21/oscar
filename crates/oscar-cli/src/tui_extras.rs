//! The full-screen chat's task list, pixel pet and clickable links, wired
//! to the session: the task list read from the session store (only when
//! its revision moves), the `pet`, `pet_kind` and `hyperlinks` settings,
//! and the `/pet` and `/todo` commands.

use oscar_state::Store;
use oscar_tui::{App, Pet, PetMode, TaskItem, TaskList, TaskStatus};
use std::cell::RefCell;
use std::sync::{Arc, Mutex};

thread_local! {
    /// The session and revision last read (a new one, or another session,
    /// reads the list again).
    static LAST: RefCell<(String, i64)> = const { RefCell::new((String::new(), -1)) };
}

/// Bring the chat's task list up to date. Never waits for the store: when
/// a turn holds it, the next frame looks again.
pub fn refresh_tasks(store: &Arc<Mutex<Store>>, session: &str, app: &mut App) {
    let Ok(store) = store.try_lock() else {
        return;
    };
    let Ok((items, revision)) = store.todos(session) else {
        return;
    };
    drop(store);
    let unchanged = LAST.with(|last| {
        let last = last.borrow();
        last.0 == session && last.1 == revision
    });
    if unchanged {
        return;
    }
    LAST.with(|last| *last.borrow_mut() = (session.to_string(), revision));
    let items: Vec<oscar_state::TodoItem> = serde_json::from_value(items).unwrap_or_default();
    app.tasks = TaskList {
        items: items
            .into_iter()
            .map(|t| TaskItem {
                id: t.id,
                content: t.content,
                status: TaskStatus::parse(&t.status),
                parent: t.parent,
            })
            .collect(),
        revision,
    };
}

/// The settings, as config.toml (or the environment) gives them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prefs {
    pub pet: PetMode,
    pub pet_kind: String,
    pub hyperlinks: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            pet: PetMode::Off,
            pet_kind: "blob".into(),
            hyperlinks: true,
        }
    }
}

impl Prefs {
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Self {
        let mut prefs = Self::default();
        let warn = |key: &str, value: &str| {
            tracing::warn!("{key} = `{value}` is not understood; using the default")
        };
        if let Some(v) = get("OSCAR_PET") {
            match PetMode::parse(&v) {
                Some(mode) => prefs.pet = mode,
                None => warn("pet", &v),
            }
        }
        if let Some(v) = get("OSCAR_PET_KIND") {
            let kind = v.trim().to_ascii_lowercase();
            if oscar_tui::pet::KINDS.contains(&kind.as_str()) {
                prefs.pet_kind = kind;
            } else {
                warn("pet_kind", &v);
            }
        }
        if let Some(v) = get("OSCAR_HYPERLINKS") {
            match v.trim().to_ascii_lowercase().as_str() {
                "auto" => prefs.hyperlinks = true,
                other => match oscar_browser::parse_bool(other) {
                    Some(on) => prefs.hyperlinks = on,
                    None => warn("hyperlinks", &v),
                },
            }
        }
        prefs
    }
}

/// Put the settings on the screen.
pub fn apply(prefs: &Prefs, app: &mut App) {
    app.hyperlinks = prefs.hyperlinks;
    app.pet = (prefs.pet != PetMode::Off).then(|| Pet::new(prefs.pet, &prefs.pet_kind));
}

/// `/pet` and `/todo`; `false` when `name` is neither.
pub fn command(app: &mut App, name: &str, rest: &str) -> bool {
    match name {
        "/todo" => {
            app.notice(&app.tasks.listing());
            true
        }
        "/pet" => {
            let word = rest.trim().to_ascii_lowercase();
            let kinds = oscar_tui::pet::KINDS.join("|");
            if word.is_empty() {
                let text = match &app.pet {
                    Some(pet) => format!(
                        "The pet: {} ({}), {}. `/pet off|on|still` or `/pet {kinds}` changes it for this chat; `pet` and `pet_kind` in config.toml set the default.",
                        pet.kind,
                        pet.mode.word(),
                        pet.mood().word()
                    ),
                    None => format!(
                        "No pet. `/pet on` (or `/pet {kinds}`) brings one for this chat; `pet = \"on\"` in config.toml every time."
                    ),
                };
                app.notice(&text);
            } else if let Some(mode) = PetMode::parse(&word) {
                if mode == PetMode::Off {
                    app.pet = None;
                    app.notice("The pet went home (for this chat).");
                } else {
                    let kind = app
                        .pet
                        .as_ref()
                        .map(|p| p.kind.clone())
                        .unwrap_or_else(|| "blob".into());
                    app.pet = Some(Pet::new(mode, &kind));
                    app.notice(&format!("The pet is {} (for this chat).", mode.word()));
                }
            } else if oscar_tui::pet::KINDS.contains(&word.as_str()) {
                let mode = app.pet.as_ref().map(|p| p.mode).unwrap_or(PetMode::On);
                app.pet = Some(Pet::new(mode, &word));
                app.notice(&format!("Say hello to the {word} (for this chat)."));
            } else {
                app.error(&format!("usage: /pet [on|still|off|{kinds}]"));
            }
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_read_and_bad_ones_keep_the_default() {
        let get = |name: &str| match name {
            "OSCAR_PET" => Some("still".to_string()),
            "OSCAR_PET_KIND" => Some("Cat".to_string()),
            "OSCAR_HYPERLINKS" => Some("off".to_string()),
            _ => None,
        };
        let prefs = Prefs::from_lookup(&get);
        assert_eq!(prefs.pet, PetMode::Still);
        assert_eq!(prefs.pet_kind, "cat");
        assert!(!prefs.hyperlinks);
        let bad = |name: &str| match name {
            "OSCAR_PET" => Some("dance".to_string()),
            "OSCAR_PET_KIND" => Some("dragon".to_string()),
            _ => None,
        };
        assert_eq!(Prefs::from_lookup(&bad), Prefs::default());
    }

    #[test]
    fn pet_commands_change_the_chat() {
        let mut app = App::new(Default::default(), Default::default());
        assert!(command(&mut app, "/pet", "cat"));
        assert_eq!(app.pet.as_ref().unwrap().kind, "cat");
        assert!(command(&mut app, "/pet", "still"));
        assert_eq!(app.pet.as_ref().unwrap().mode, PetMode::Still);
        assert_eq!(app.pet.as_ref().unwrap().kind, "cat");
        assert!(command(&mut app, "/pet", "off"));
        assert!(app.pet.is_none());
        assert!(!command(&mut app, "/model", ""));
    }

    #[test]
    fn the_task_list_is_read_from_the_session() {
        let store = Arc::new(Mutex::new(Store::in_memory().unwrap()));
        store
            .lock()
            .unwrap()
            .save_todos(
                "s-1",
                &serde_json::json!([
                    {"id": "1", "content": "Back up", "status": "completed"},
                    {"id": "2", "content": "Restore", "status": "in_progress"}
                ]),
                2,
            )
            .unwrap();
        let mut app = App::new(Default::default(), Default::default());
        refresh_tasks(&store, "s-1", &mut app);
        assert_eq!(app.tasks.progress(), (1, 2));
        assert_eq!(app.tasks.current().unwrap().content, "Restore");
        // Another session: read again.
        refresh_tasks(&store, "s-2", &mut app);
        assert!(app.tasks.items.is_empty());
    }
}
