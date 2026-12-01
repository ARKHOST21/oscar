//! The full-screen chat's task list, pixel pet and clickable links, wired
//! to the session: the task list read from the session store (only when
//! its revision moves), the `pet`, `pet_kind` and `hyperlinks` settings,
//! the user's pets in `pets/` under Oscar's home, the `/pet` and `/todo`
//! commands, and `/pet new`, which has the chat's model draw a pet from a
//! description.

use oscar_core::{CompletionRequest, Delta, Message, Provider};
use oscar_state::Store;
use oscar_tui::pet::{DRAFT_PURPOSE, PICK_PURPOSE};
use oscar_tui::{
    App, Pet, PetDef, PetMode, PickerItem, PickerView, TaskItem, TaskList, TaskStatus,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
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
        // Any pet's name: one of yours is only known once its folder is
        // read, and an unknown name draws the blob.
        if let Some(v) = get("OSCAR_PET_KIND") {
            let kind = v.trim().to_ascii_lowercase();
            if oscar_tui::pet_def::valid_name(&kind) {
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

/// The folder of the user's pets.
pub fn pets_dir(home: &Path) -> PathBuf {
    home.join("pets")
}

/// Read the user's pets (`pets/<name>.toml` under Oscar's home) again: the
/// names taken, and what was wrong with the others.
pub fn load_pets(home: &Path) -> (Vec<String>, Vec<String>) {
    oscar_tui::pet_def::clear_user_pets();
    let mut names = Vec::new();
    let mut problems = Vec::new();
    let Ok(entries) = std::fs::read_dir(pets_dir(home)) else {
        return (names, problems);
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        // `/pet`'s saved choice, not a pet.
        .filter(|p| p.file_name().is_none_or(|n| n != "prefs.toml"))
        .collect();
    paths.sort();
    for path in paths {
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let text = match std::fs::metadata(&path) {
            Ok(meta) if meta.len() > oscar_tui::pet_def::MAX_FILE_BYTES as u64 => {
                problems.push(format!("pet `{name}`: larger than 16 KiB"));
                continue;
            }
            _ => match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(e) => {
                    problems.push(format!("pet `{name}`: {e}"));
                    continue;
                }
            },
        };
        match oscar_tui::pet_def::parse(name, &text, false) {
            Ok(def) => names.push(oscar_tui::pet_def::register(def).name.clone()),
            Err(e) => problems.push(e),
        }
    }
    for problem in &problems {
        tracing::warn!("{problem}");
    }
    (names, problems)
}

/// What `/pet new` needs from the chat.
pub struct Ctx {
    pub provider: Arc<dyn Provider>,
    pub model: String,
    pub home: PathBuf,
}

/// `/pet` and `/todo`; `false` when `name` is neither.
pub fn command(app: &mut App, name: &str, rest: &str, ctx: &Ctx) -> bool {
    match name {
        "/todo" => {
            app.notice(&app.tasks.listing());
            true
        }
        "/pet" => {
            pet_command(app, rest.trim(), ctx);
            true
        }
        _ => false,
    }
}

const USAGE: &str = "usage: /pet [list | on | still | off | <name> | new <description> | again [changes] | save | edit <name> | reload]";

fn pet_command(app: &mut App, rest: &str, ctx: &Ctx) {
    // `--once`: change this chat only; otherwise the choice is saved.
    let once = rest.split_whitespace().any(|w| w == "--once");
    let rest = rest
        .split_whitespace()
        .filter(|w| *w != "--once")
        .collect::<Vec<_>>()
        .join(" ");
    let save = (!once).then_some(ctx.home.as_path());
    let (word, arg) = match rest.split_once(char::is_whitespace) {
        Some((w, a)) => (w.to_ascii_lowercase(), a.trim().to_string()),
        None => (rest.to_ascii_lowercase(), String::new()),
    };
    match word.as_str() {
        "" | "list" | "pick" => open_picker(app),
        "new" | "make" | "create" => {
            if arg.is_empty() {
                app.error(
                    "usage: /pet new <description>, e.g. /pet new a tiny astronaut with a yellow visor",
                );
            } else {
                start(app, ctx, arg, None);
            }
        }
        "again" | "retry" => {
            let last = DRAFT.lock().unwrap_or_else(|e| e.into_inner()).clone();
            match last {
                Some(draft) => {
                    let note = (!arg.is_empty()).then(|| (arg, draft.text.clone()));
                    start(app, ctx, draft.prompt, note);
                }
                None => app.error("No pet drawn yet: /pet new <description> draws one."),
            }
        }
        "save" => save_draft(app, &ctx.home),
        "edit" => edit(app, &ctx.home, &arg),
        "reload" => {
            let (names, problems) = load_pets(&ctx.home);
            let mut text = format!(
                "Read {} again: {}.",
                pets_dir(&ctx.home).display(),
                if names.is_empty() {
                    "no pets of yours".to_string()
                } else {
                    names.join(", ")
                }
            );
            for problem in problems {
                text.push_str(&format!("\n{problem}"));
            }
            if let Some(pet) = &app.pet {
                let (mode, kind) = (pet.mode, pet.kind.clone());
                app.pet = Some(Pet::new(mode, &kind));
            }
            app.notice(&text);
        }
        _ => {
            if let Some(mode) = PetMode::parse(&word) {
                let saved = remember(save, &[("pet", mode.word())]);
                if mode == PetMode::Off {
                    app.pet = None;
                    app.notice(&format!("The pet went home ({saved})."));
                } else {
                    let kind = app
                        .pet
                        .as_ref()
                        .map(|p| p.kind.clone())
                        .unwrap_or_else(|| "blob".into());
                    app.pet = Some(Pet::new(mode, &kind));
                    app.notice(&format!("The pet is {} ({saved}).", mode.word()));
                }
            } else if oscar_tui::pet_def::find(&word).is_some() {
                switch(app, &word, save);
            } else {
                app.error(&format!(
                    "No pet called `{word}`. {USAGE}\nPets: {}",
                    oscar_tui::pet_def::names().join(", ")
                ));
            }
        }
    }
}

/// Show the pet called `name`, saved for later chats when `save` is given.
fn switch(app: &mut App, name: &str, save: Option<&Path>) {
    let mode = app.pet.as_ref().map(|p| p.mode).unwrap_or(PetMode::On);
    let pet = Pet::new(mode, name);
    let saved = remember(save, &[("pet", mode.word()), ("pet_kind", &pet.kind)]);
    app.notice(&format!("Say hello to {} ({saved}).", pet.def.title));
    app.pet = Some(pet);
}

/// Where `/pet` keeps its last choice: `pets/prefs.toml` under Oscar's home
/// (`pet = "…"`, `pet_kind = "…"`). Not config.toml, which an Oscar without
/// pets refuses to start with.
pub fn saved_path(home: &Path) -> PathBuf {
    pets_dir(home).join("prefs.toml")
}

/// The saved choice: `(key, value)` lines of `pets/prefs.toml`.
fn read_saved(home: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(saved_path(home))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            let k = k.trim();
            (!k.starts_with('#')).then(|| (k.to_string(), v.trim().trim_matches('"').to_string()))
        })
        .collect()
}

/// Put what `/pet` saved over `prefs`, unless `OSCAR_PET` / `OSCAR_PET_KIND`
/// is set in the environment (a one-off `OSCAR_PET=on oscar` still wins).
pub fn apply_saved(home: &Path, prefs: &mut Prefs) {
    for (key, value) in read_saved(home) {
        match key.as_str() {
            "pet" if std::env::var_os("OSCAR_PET").is_none() => {
                if let Some(mode) = PetMode::parse(&value) {
                    prefs.pet = mode;
                }
            }
            "pet_kind" if std::env::var_os("OSCAR_PET_KIND").is_none() => {
                let kind = value.to_ascii_lowercase();
                if oscar_tui::pet_def::valid_name(&kind) {
                    prefs.pet_kind = kind;
                }
            }
            _ => {}
        }
    }
}

/// Save the pet settings for later chats when `home` is given (not with
/// `--once`); what to tell the user.
fn remember(home: Option<&Path>, settings: &[(&str, &str)]) -> String {
    let Some(home) = home else {
        return "for this chat only".into();
    };
    let mut all = read_saved(home);
    for (key, value) in settings {
        all.retain(|(k, _)| k != key);
        all.push((key.to_string(), value.to_string()));
    }
    let mut text = String::from("# The last /pet choice (/pet … --once does not change it).\n");
    for (k, v) in &all {
        text.push_str(&format!("{k} = \"{v}\"\n"));
    }
    let written = std::fs::create_dir_all(pets_dir(home))
        .and_then(|()| std::fs::write(saved_path(home), text));
    match written {
        Ok(()) => "saved for later chats; add --once to change this chat only".into(),
        Err(e) => format!("for this chat; not saved: {e}"),
    }
}

/// The picker of every pet, the current one highlighted, previewed as you
/// move.
fn open_picker(app: &mut App) {
    let pets = oscar_tui::pet_def::all();
    let items: Vec<PickerItem> = pets
        .iter()
        .map(|p| PickerItem {
            id: p.name.clone(),
            label: p.title.clone(),
            detail: format!(
                "{}{} · {}×{}",
                if p.builtin { "built-in" } else { "yours" },
                if p.name != p.title.to_ascii_lowercase() {
                    format!(" · {}", p.name)
                } else {
                    String::new()
                },
                p.width,
                p.height
            ),
        })
        .collect();
    let mut view = PickerView::new("Pets: Enter picks one for this chat", PICK_PURPOSE, items);
    if let Some(current) = &app.pet {
        view.selected = pets
            .iter()
            .position(|p| p.name == current.kind)
            .unwrap_or(0);
    }
    app.picker = Some(view);
}

/// Whether a picker's choice is one of the pet's.
pub fn is_pet_purpose(purpose: &str) -> bool {
    purpose == PICK_PURPOSE || purpose == DRAFT_PURPOSE
}

/// A choice in a `/pet` picker.
pub fn picked(app: &mut App, purpose: &str, id: &str, ctx: &Ctx) {
    if purpose == PICK_PURPOSE {
        switch(app, id, Some(&ctx.home));
        return;
    }
    match id {
        "save" => save_draft(app, &ctx.home),
        "again" => {
            app.pet_draft = None;
            let last = DRAFT.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(draft) = last {
                start(app, ctx, draft.prompt, None);
            }
        }
        _ => {
            app.pet_draft = None;
            app.notice(
                "Dropped. `/pet save` still keeps it, `/pet again [changes]` draws another.",
            );
        }
    }
}

// ---- /pet new -------------------------------------------------------------

/// A pet drawn for a description: its file, as read, and what was asked.
#[derive(Debug, Clone)]
struct Draft {
    prompt: String,
    text: String,
    def: Arc<PetDef>,
    /// The name it was saved under (it stays for `/pet again`).
    saved: Option<String>,
}

/// The last pet drawn (kept for `/pet save` and `/pet again`).
static DRAFT: Mutex<Option<Draft>> = Mutex::new(None);
/// A drawing that came back, for the chat to show at its next frame.
static ARRIVED: Mutex<Option<Result<Draft, String>>> = Mutex::new(None);
/// A drawing is under way.
static DRAWING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Have the chat's model draw a pet for `prompt` (with `note`: changes to
/// the file given), in the background.
fn start(app: &mut App, ctx: &Ctx, prompt: String, note: Option<(String, String)>) {
    use std::sync::atomic::Ordering;
    if DRAWING.swap(true, Ordering::SeqCst) {
        app.notice("A pet is being drawn already; it shows when it is done.");
        return;
    }
    app.notice(&format!(
        "Drawing a pet: {prompt}… ({}; it opens here when it is done, usually within a minute)",
        ctx.model
    ));
    let (provider, model) = (ctx.provider.clone(), ctx.model.clone());
    tokio::spawn(async move {
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(180),
            draw(provider.as_ref(), &model, &prompt, note),
        )
        .await
        .unwrap_or_else(|_| Err("the model took longer than 3 minutes".into()));
        *ARRIVED.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
        DRAWING.store(false, Ordering::SeqCst);
    });
}

/// Show a drawing that came back (called before each frame). It waits
/// while another box is open.
pub fn poll(app: &mut App) {
    if app.picker.is_some()
        || app.approval.is_some()
        || app.clarify.is_some()
        || app.secret.is_some()
    {
        return;
    }
    let Some(outcome) = ARRIVED.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    match outcome {
        Ok(draft) => {
            app.pet_draft = Some(draft.def.clone());
            let title = format!("New pet: {} — keep it?", draft.def.title);
            *DRAFT.lock().unwrap_or_else(|e| e.into_inner()) = Some(draft);
            let item = |id: &str, label: &str, detail: &str| PickerItem {
                id: id.into(),
                label: label.into(),
                detail: detail.into(),
            };
            app.picker = Some(PickerView::new(
                title,
                DRAFT_PURPOSE,
                vec![
                    item("save", "Save it", "into your pets, and show it"),
                    item(
                        "again",
                        "Draw another",
                        "/pet again <changes> asks for changes",
                    ),
                    item("drop", "Drop it", "/pet save still keeps it"),
                ],
            ));
        }
        Err(e) => app.error(&format!(
            "No pet this time: {e}. `/pet again` tries once more."
        )),
    }
}

const DRAW_SYSTEM: &str = r##"You design tiny pixel-art pets for a terminal chat app. The pet sits above the input box and shows what the assistant is doing.

Reply with one pet file in one ```toml code block and nothing else. The format:

name = "<Title, 1-3 words>"
about = "<one short line>"

[colors]
<letter> = "#rrggbb"        # your own colours: one ASCII letter each

[frames]
stand = """
<rows>
"""
(and blink, walk_a, walk_b, think, wait, done, error, sleep the same way)

Pixels, one letter each:
- `.` see-through.
- Theme letters: H heading colour, A accent, W warning (the `!` in wait), O ok/green (sparkles in done), B bad/red (error), M muted grey (closed eyes), K the background colour (dark pupils), T text colour (white-ish: eye whites, light parts).
- Any other letter must be defined in [colors]. 2 to 4 colours of your own make the pet recognisable.

Rules:
- Every row of every frame has the SAME width and every frame the SAME height: 10 wide x 6 tall, or 16 wide x 8 tall when the description needs more detail. Count the letters in every row.
- The pet faces right (walking left is mirrored for you) and stands on the bottom row.
- Keep the body in the same place in every frame (only error and sleep sit lower), so the animation does not jump.
- stand: idle. blink: eyes closed (M). walk_a / walk_b: two steps, legs (or flame, tentacles…) moving. think: an A dot or two above the head. wait: a W exclamation mark beside it (W, W, gap, W down the right edge). done: happy, O sparkles. error: slumped one row lower, B eyes or marks. sleep: lying one row lower, eyes closed (M).

Two pets that come with the app, as examples of the format and style:
"##;

/// Ask the model for a pet; read what it drew, and give it one more go
/// with the problem named when the file does not read.
async fn draw(
    provider: &dyn Provider,
    model: &str,
    prompt: &str,
    note: Option<(String, String)>,
) -> Result<Draft, String> {
    let mut system = DRAW_SYSTEM.to_string();
    for example in ["blob", "fox"] {
        if let Some(text) = oscar_tui::pet_def::builtin_text(example) {
            system.push_str(&format!("\n```toml\n{text}```\n"));
        }
    }
    let mut user = format!("Draw this pet: {prompt}");
    if let Some((changes, before)) = &note {
        user.push_str(&format!(
            "\n\nYou drew this before:\n```toml\n{before}\n```\nChange it: {changes}\nSend the whole file again."
        ));
    }
    let name = slug(prompt);
    let mut last_error = String::new();
    for attempt in 0..2 {
        let ask = if attempt == 0 {
            user.clone()
        } else {
            format!(
                "{user}\n\nYour last file had a problem: {last_error}\nSend the whole corrected file."
            )
        };
        let mut request = CompletionRequest::new(
            model.to_string(),
            vec![Message::system(system.clone()), Message::user(ask)],
        );
        // Room for a model that reasons before it writes (the file itself
        // is about 2,000 tokens).
        request.max_tokens = 16_000;
        request.no_tools = true;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<Delta>();
        let completion = provider
            .complete(request, tx)
            .await
            .map_err(|e| format!("the model could not be asked ({e})"))?;
        let text = extract(&completion.message.content);
        if text.trim().is_empty() {
            last_error = if completion.stop == oscar_core::StopReason::MaxTokens {
                "it ran out of room before writing the file".into()
            } else {
                "it sent no file".into()
            };
            continue;
        }
        if completion.stop == oscar_core::StopReason::MaxTokens {
            last_error = "its file was cut off (it ran out of room)".into();
            continue;
        }
        match oscar_tui::pet_def::parse(&name, &text, false) {
            Ok(def) => {
                return Ok(Draft {
                    prompt: prompt.to_string(),
                    text: text.trim().to_string() + "\n",
                    def: Arc::new(def),
                    saved: None,
                });
            }
            Err(e) => last_error = e,
        }
    }
    Err(format!("two tries did not give a pet ({last_error})"))
}

/// The pet file in a reply: the first fenced block, else all of it.
fn extract(reply: &str) -> String {
    if let Some(start) = reply.find("```") {
        let after = &reply[start + 3..];
        let body = after.split_once('\n').map(|(_, b)| b).unwrap_or(after);
        return body.split("```").next().unwrap_or(body).to_string();
    }
    reply.to_string()
}

/// A file name from a description: `a tiny astronaut!` → `astronaut`.
fn slug(text: &str) -> String {
    const SKIP: [&str; 7] = ["a", "an", "the", "little", "small", "tiny", "with"];
    let words: Vec<String> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let kept: Vec<&String> = words
        .iter()
        .filter(|w| !SKIP.contains(&w.as_str()))
        .collect();
    let chosen: Vec<&String> = if kept.is_empty() {
        words.iter().collect()
    } else {
        kept
    };
    let mut out = String::new();
    for word in chosen.into_iter().take(3) {
        if out.len() + word.len() + 1 > 24 {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(word);
    }
    if out.is_empty() { "my-pet".into() } else { out }
}

/// Save the last pet drawn into the user's pets and show it.
fn save_draft(app: &mut App, home: &Path) {
    let draft = DRAFT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(draft) = draft else {
        app.error("No pet drawn yet: /pet new <description> draws one.");
        return;
    };
    app.pet_draft = None;
    if let Some(name) = &draft.saved {
        app.notice(&format!(
            "That one is saved already, as `{name}`. `/pet again <changes>` draws a new version."
        ));
        return;
    }
    let dir = pets_dir(home);
    // A name no other pet has (a built-in one included).
    let base = draft.def.name.clone();
    let mut name = base.clone();
    let mut n = 2;
    while dir.join(format!("{name}.toml")).exists() || oscar_tui::pet_def::find(&name).is_some() {
        name = format!("{base}-{n}");
        n += 1;
    }
    let path = dir.join(format!("{name}.toml"));
    let header = format!(
        "# Drawn by /pet new: {}\n",
        draft.prompt.replace(['\n', '\r'], " ")
    );
    let written = std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(&path, format!("{header}{}", draft.text)));
    if let Err(e) = written {
        app.error(&format!("Could not save {}: {e}", path.display()));
        return;
    }
    match oscar_tui::pet_def::parse(&name, &draft.text, false) {
        Ok(def) => {
            oscar_tui::pet_def::register(def);
            if let Some(kept) = DRAFT.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                kept.saved = Some(name.clone());
            }
            switch(app, &name, Some(home));
            app.notice(&format!(
                "Saved as {}: `/pet {name}` brings it back, and the file is yours to change (then `/pet reload`).",
                path.display()
            ));
        }
        Err(e) => app.error(&e),
    }
}

/// `/pet edit <name>`: where the pet's file is; a built-in one is copied
/// into your pets first (yours then stands in for it).
fn edit(app: &mut App, home: &Path, name: &str) {
    let name = if name.is_empty() {
        app.pet.as_ref().map(|p| p.kind.clone()).unwrap_or_default()
    } else {
        name.to_ascii_lowercase()
    };
    if !oscar_tui::pet_def::valid_name(&name) {
        app.error("usage: /pet edit <name>");
        return;
    }
    let path = pets_dir(home).join(format!("{name}.toml"));
    if !path.exists() {
        let Some(text) = oscar_tui::pet_def::builtin_text(&name) else {
            app.error(&format!("No pet called `{name}`."));
            return;
        };
        let copied =
            std::fs::create_dir_all(pets_dir(home)).and_then(|()| std::fs::write(&path, text));
        if let Err(e) = copied {
            app.error(&format!("Could not copy it to {}: {e}", path.display()));
            return;
        }
    }
    app.notice(&format!(
        "{name}'s file: {}\nChange it in your editor (letters are pixels; see docs/chat-and-tui.md#the-pet), then `/pet reload`. Deleting the copy of a built-in pet brings the original back.",
        path.display()
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A model that answers from a script, one reply per call.
    struct Scripted(Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl Provider for Scripted {
        fn name(&self) -> &str {
            "scripted"
        }

        async fn complete(
            &self,
            _request: CompletionRequest,
            _sink: oscar_core::DeltaSink,
        ) -> Result<oscar_core::Completion, oscar_core::ProviderError> {
            let reply = self.0.lock().unwrap().remove(0);
            Ok(oscar_core::Completion {
                message: Message::assistant(reply, Vec::new()),
                usage: Default::default(),
                stop: oscar_core::StopReason::EndTurn,
            })
        }
    }

    fn ctx(home: &Path) -> Ctx {
        Ctx {
            provider: Arc::new(Scripted(Mutex::new(Vec::new()))),
            model: "test".into(),
            home: home.to_path_buf(),
        }
    }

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
            "OSCAR_PET_KIND" => Some("../etc".to_string()),
            _ => None,
        };
        assert_eq!(Prefs::from_lookup(&bad), Prefs::default());
    }

    #[test]
    fn pet_commands_change_the_chat() {
        let home = oscar_testkit::TempDir::new("pet-commands");
        let ctx = ctx(&home);
        let mut app = App::new(Default::default(), Default::default());
        assert!(command(&mut app, "/pet", "cat", &ctx));
        assert_eq!(app.pet.as_ref().unwrap().kind, "cat");
        assert!(command(&mut app, "/pet", "still", &ctx));
        assert_eq!(app.pet.as_ref().unwrap().mode, PetMode::Still);
        assert_eq!(app.pet.as_ref().unwrap().kind, "cat");
        assert!(command(&mut app, "/pet", "owl", &ctx));
        assert_eq!(app.pet.as_ref().unwrap().kind, "owl");
        assert!(command(&mut app, "/pet", "", &ctx));
        let picker = app.picker.take().unwrap();
        assert_eq!(picker.purpose, PICK_PURPOSE);
        assert!(picker.items.len() >= 12);
        assert_eq!(picker.items[picker.selected].id, "owl");
        picked(&mut app, PICK_PURPOSE, "frog", &ctx);
        assert_eq!(app.pet.as_ref().unwrap().kind, "frog");
        assert!(command(&mut app, "/pet", "off", &ctx));
        assert!(app.pet.is_none());
        assert!(!command(&mut app, "/model", "", &ctx));
    }

    #[test]
    fn pet_choices_are_saved_unless_once() {
        let home = oscar_testkit::TempDir::new("pet-saved");
        let ctx = ctx(&home);
        let config = || std::fs::read_to_string(saved_path(&home)).unwrap_or_default();
        let mut app = App::new(Default::default(), Default::default());
        command(&mut app, "/pet", "fox", &ctx);
        assert!(config().contains("pet = \"on\""), "{}", config());
        assert!(config().contains("pet_kind = \"fox\""), "{}", config());
        command(&mut app, "/pet", "still", &ctx);
        assert!(config().contains("pet = \"still\""), "{}", config());
        command(&mut app, "/pet", "off --once", &ctx);
        assert!(app.pet.is_none());
        assert!(config().contains("pet = \"still\""), "{}", config());
        command(&mut app, "/pet", "off", &ctx);
        assert!(config().contains("pet = \"off\""), "{}", config());
        // config.toml stays untouched, and the saved file is not a pet.
        assert!(!home.join("config.toml").exists());
        let (_, problems) = load_pets(&home);
        assert!(problems.is_empty(), "{problems:?}");
        let mut prefs = Prefs::default();
        apply_saved(&home, &mut prefs);
        assert_eq!(prefs.pet, PetMode::Off);
        assert_eq!(prefs.pet_kind, "fox");
    }

    #[test]
    fn your_pets_are_read_and_a_builtin_is_copied_to_edit() {
        let home = oscar_testkit::TempDir::new("pet-files");
        let ctx = ctx(&home);
        let dir = pets_dir(&home);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("zz-dot.toml"),
            "name = \"Dot\"\n[frames]\nstand = \"HH\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("zz-bad.toml"), "[frames]\nstand = \"Q\"\n").unwrap();
        let (names, problems) = load_pets(&home);
        assert_eq!(names, vec!["zz-dot"]);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(oscar_tui::pet_def::find("zz-dot").is_some());
        let mut app = App::new(Default::default(), Default::default());
        assert!(command(&mut app, "/pet", "edit duck", &ctx));
        assert!(dir.join("duck.toml").exists());
        oscar_tui::pet_def::clear_user_pets();
    }

    #[test]
    fn the_file_is_taken_from_the_reply_and_named_from_the_description() {
        assert_eq!(
            extract("Here:\n```toml\nname = \"X\"\n```\nEnjoy"),
            "name = \"X\"\n"
        );
        assert_eq!(extract("name = \"X\""), "name = \"X\"");
        assert_eq!(
            slug("a tiny astronaut with a yellow visor"),
            "astronaut-yellow-visor"
        );
        assert_eq!(slug("!!!"), "my-pet");
        assert_eq!(slug("A Cat"), "cat");
    }

    #[tokio::test]
    async fn a_drawing_that_does_not_read_is_tried_once_more() {
        let bad = "```toml\n[frames]\nstand = \"QQ\"\n```".to_string();
        let good = "```toml\nname = \"Comet\"\n[colors]\nN = \"#0B1532\"\n[frames]\nstand = \"\"\"\n.NN.\nNKKN\n\"\"\"\n```".to_string();
        let provider = Scripted(Mutex::new(vec![bad, good]));
        let draft = draw(&provider, "test", "a comet", None).await.unwrap();
        assert_eq!(draft.def.title, "Comet");
        assert_eq!(draft.def.name, "comet");
        assert_eq!((draft.def.width, draft.def.height), (4, 2));
        let provider = Scripted(Mutex::new(vec![
            "nope".to_string(),
            "still nope".to_string(),
        ]));
        let failed = draw(&provider, "test", "a comet", None).await.unwrap_err();
        assert!(failed.contains("two tries"), "{failed}");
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
