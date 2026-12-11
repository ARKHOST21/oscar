//! Terminal chat commands that only show or change settings, shared by the
//! full-screen chat and the line chat: `/history [n]`, `/version`,
//! `/debug`, `/plugins`, `/toolsets`, `/config [key [value]]`, and the two
//! that reach the network, `/skills …` and `/update …`.
//!
//! Nothing here acts silently. `/skills install <id>` fetches and scans the
//! skill through the skill hub and shows the report; only `/skills install
//! confirm` installs it, exactly the files that were shown. `/update`
//! checks (through `oscar update --check`, the signed update flow) and says
//! what would happen; only `/update confirm` installs. `/config` checks a
//! value like `oscar config set` and writes a secret to credentials.env,
//! never showing it; `/debug` masks what it prints.

use crate::{Cfg, visible};
use oscar_state::Store;
use oscar_tui::Tone;
use std::path::Path;
use std::sync::{Arc, Mutex};

fn split(line: &str) -> (&str, &str) {
    let line = line.trim();
    line.split_once(char::is_whitespace)
        .map(|(a, b)| (a, b.trim()))
        .unwrap_or((line, ""))
}

/// The commands answered at once (no network). `None`: not one of them.
pub fn command(
    line: &str,
    cfg: &Cfg,
    store: &Arc<Mutex<Store>>,
    session: &str,
    surface: crate::toolsets::Surface,
) -> Option<String> {
    let (name, rest) = split(line);
    Some(match name {
        "/history" => history(store, session, rest),
        "/version" => version(),
        "/debug" => debug(cfg),
        "/plugins" => plugins(&cfg.home),
        "/toolsets" => visible(&crate::toolsets::surface_text(cfg, surface)),
        "/config" => config(&cfg.home, rest),
        _ => return None,
    })
}

/// The commands that may reach the network (`/skills`, `/update`), run
/// beside the chat. `None`: not one of them.
pub async fn command_async(
    line: &str,
    cfg: &Cfg,
    surface: crate::toolsets::Surface,
) -> Option<String> {
    let (name, rest) = split(line);
    Some(match name {
        "/skills" => skills(cfg, rest, surface).await,
        "/update" => update(&cfg.home, rest).await,
        _ => return None,
    })
}

/// Whether `line` is one of the network commands.
pub fn is_async(line: &str) -> bool {
    matches!(split(line).0, "/skills" | "/update")
}

// ---- /focus and /statusbar (the full-screen chat) ----

/// `/focus [on|off]` (alone: toggles): the dock and the status line hidden.
pub fn focus(app: &mut oscar_tui::App, args: &str) -> String {
    let on = match args.trim().to_ascii_lowercase().as_str() {
        "" => !app.focus,
        "on" => true,
        "off" => false,
        _ => return "usage: /focus [on|off]".into(),
    };
    app.focus = on;
    if on {
        "Focus on: only the conversation and the prompt (/focus again brings the dock and the \
         status line back)."
            .into()
    } else {
        "Focus off: the dock and the status line are back.".into()
    }
}

/// `/statusbar [on|off|reset|field,field…]`: the status line for this chat
/// (`status_fields` in config.toml sets the default).
pub fn statusbar(app: &mut oscar_tui::App, args: &str) -> String {
    let all = oscar_tui::view::STATUS_FIELDS.join(", ");
    let words: Vec<String> = args
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    match words.first().map(String::as_str) {
        None => format!(
            "Status line {}: {}.\nFields: {all}. /statusbar model,context,tokens picks some; \
             /statusbar off hides it, reset shows them all.",
            if app.status_hidden { "hidden" } else { "shown" },
            if app.status.fields.is_empty() {
                "every field".to_string()
            } else {
                app.status.fields.join(", ")
            }
        ),
        Some("on") if words.len() == 1 => {
            app.status_hidden = false;
            "Status line shown.".into()
        }
        Some("off") if words.len() == 1 => {
            app.status_hidden = true;
            "Status line hidden (/statusbar on brings it back).".into()
        }
        Some("reset") if words.len() == 1 => {
            app.status_hidden = false;
            app.status.fields.clear();
            "Status line: every field, in the usual order.".into()
        }
        Some(_) => {
            let unknown: Vec<&String> = words
                .iter()
                .filter(|w| !oscar_tui::view::STATUS_FIELDS.contains(&w.as_str()))
                .collect();
            if !unknown.is_empty() {
                let names: Vec<&str> = unknown.iter().map(|w| w.as_str()).collect();
                return format!(
                    "no status field {} (fields: {all})",
                    visible(&names.join(", "))
                );
            }
            app.status_hidden = false;
            app.status.fields = words.clone();
            format!(
                "Status line: {} (for this chat; `status_fields` in config.toml sets the default).",
                words.join(", ")
            )
        }
    }
}

// ---- one turn on another model ----

/// `/model --once <model>`: the model for the next turn only.
pub fn parse_once(rest: &str) -> Result<String, String> {
    let model = rest.trim().trim_start_matches("--once").trim();
    if model.is_empty() || model.contains(char::is_whitespace) {
        return Err("usage: /model --once <model> (the next turn only)".into());
    }
    if model.starts_with('-') {
        return Err("/model --once takes a model only (no --global: it is for one turn)".into());
    }
    Ok(model.to_string())
}

/// `/moa <preset> <prompt>`: (the model spec `moa:<preset>`, the prompt).
pub fn parse_moa(rest: &str) -> Result<(String, String), String> {
    let usage = "usage: /moa <preset> <prompt> (one turn through [moa.<preset>] in config.toml)";
    let (preset, prompt) = rest
        .trim()
        .split_once(char::is_whitespace)
        .map(|(a, b)| (a.trim(), b.trim()))
        .ok_or(usage)?;
    let preset = preset.trim_start_matches("moa:");
    if preset.is_empty() || prompt.is_empty() || preset.starts_with('-') {
        return Err(usage.into());
    }
    Ok((format!("moa:{preset}"), prompt.to_string()))
}

// ---- /history ----

/// `/history [n]`: the last n exchanges of this session (10 by default):
/// what you sent and the start of each reply.
pub fn history(store: &Arc<Mutex<Store>>, session: &str, args: &str) -> String {
    let n = match args {
        "" => 10,
        n => match n.parse::<usize>() {
            Ok(n) if (1..=200).contains(&n) => n,
            _ => return "usage: /history [n] (the last n exchanges, 1 to 200)".into(),
        },
    };
    let prompts = match store.lock() {
        Ok(s) => s.prompt_index(session).unwrap_or_default(),
        Err(_) => return "the session store is unavailable".into(),
    };
    if prompts.is_empty() {
        return "Nothing in this session yet.".into();
    }
    let skip = prompts.len().saturating_sub(n);
    let mut out = format!(
        "The last {} of {} exchange(s) in this session:\n",
        prompts.len() - skip,
        prompts.len()
    );
    for (i, p) in prompts.iter().enumerate().skip(skip) {
        let at = p.at.get(..16).unwrap_or(&p.at).replace('T', " ");
        out.push_str(&format!(
            "{:>3}. {at}  you: {}\n",
            i + 1,
            crate::live::preview(&p.text, 100)
        ));
        if let Some(reply) = &p.reply {
            out.push_str(&format!(
                "                       oscar: {}\n",
                crate::live::preview(reply, 100)
            ));
        }
    }
    out.push_str("/rewind goes back to an earlier message; /save writes the whole session.");
    visible(&out)
}

// ---- /version ----

pub fn version() -> String {
    format!(
        "Oscar Agent {} ({} {}). /update --check looks for a newer release.",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

// ---- /debug ----

/// Variables `/debug` names; secret ones by name only.
const DEBUG_VARS: [&str; 12] = [
    "OSCAR_HOME",
    "OSCAR_WORKSPACE",
    "OSCAR_PROVIDER",
    "OSCAR_MODEL",
    "OSCAR_APPROVE",
    "OSCAR_SANDBOX",
    "OSCAR_PROFILE",
    "OPENAI_BASE_URL",
    "TERM",
    "COLORTERM",
    "LANG",
    "SHELL",
];

/// `/debug`: versions, paths, the settings in use, which keys are set (by
/// name), and the last lines of the error log, everything masked.
pub fn debug(cfg: &Cfg) -> String {
    crate::ops::register_home_secrets(&cfg.home);
    let mut out = String::new();
    out.push_str(&format!("{}\n", version()));
    out.push_str(&format!("home       {}\n", cfg.home.display()));
    out.push_str(&format!("workspace  {}\n", cfg.workspace.display()));
    out.push_str(&format!("database   {}\n", cfg.db.display()));
    out.push_str(&format!(
        "config     {}\n",
        crate::config::FileConfig::path(&cfg.home).display()
    ));
    out.push_str(&format!("logs       {}\n", cfg.home.join("logs").display()));
    out.push_str(&format!(
        "provider   {} · {}\n",
        cfg.settings.provider_label().unwrap_or_else(|| "?".into()),
        cfg.settings.model_id().unwrap_or("?")
    ));
    out.push_str(&format!(
        "approvals  {} · sandbox {}\n",
        crate::live::mode_name(cfg.approve),
        format!("{:?}", cfg.sandbox).to_lowercase()
    ));
    if let Ok(store) = Store::open(&cfg.db)
        && let Ok(v) = store.schema_version()
    {
        out.push_str(&format!("schema     {v}\n"));
    }
    out.push_str("environment:\n");
    for name in DEBUG_VARS {
        if let Ok(value) = std::env::var(name) {
            out.push_str(&format!("  {name}={}\n", crate::ops::mask_text(&value)));
        }
    }
    let mut keys: Vec<String> = std::env::vars()
        .map(|(k, _)| k)
        .filter(|k| crate::ops::is_secret_name(k))
        .collect();
    if let Ok(creds) = crate::config::Credentials::load(&cfg.home) {
        keys.extend(
            creds
                .names()
                .into_iter()
                .map(|n| format!("{n} (credentials.env)")),
        );
    }
    keys.sort();
    keys.dedup();
    if !keys.is_empty() {
        out.push_str(&format!(
            "keys set (values never shown): {}\n",
            keys.join(", ")
        ));
    }
    match crate::logs_cmd::tail(&cfg.home, "errors", 10) {
        Ok(lines) if !lines.is_empty() => {
            out.push_str("last errors:\n");
            for line in lines {
                out.push_str(&format!("  {line}\n"));
            }
        }
        _ => out.push_str("last errors: none logged\n"),
    }
    out.push_str("`oscar logs` shows more; `oscar doctor` checks the setup.");
    visible(&out)
}

// ---- /plugins ----

pub fn plugins(home: &Path) -> String {
    let mut out = String::new();
    for (label, text) in crate::plugins::report(home) {
        if label.is_empty() {
            out.push_str(&format!("  {text}\n"));
        } else {
            out.push_str(&format!("{label}: {text}\n"));
        }
    }
    out.push_str("`oscar plugins list|enable|disable|install` manages them.");
    visible(&out)
}

// ---- /config ----

/// What `/config` shows or did.
pub fn config(home: &Path, args: &str) -> String {
    let (key, value) = split(args);
    if key.is_empty() {
        return match crate::config_cmd::show_text(home) {
            Ok(text) => visible(&format!(
                "{}\n/config <key> <value> sets one (checked first; secrets go to credentials.env).",
                text.trim_end()
            )),
            Err(e) => format!("could not read config.toml: {e}"),
        };
    }
    if value.is_empty() {
        return show_key(home, key);
    }
    let result = if crate::config_cmd::credential_name(key) {
        crate::config_cmd::set_credential(home, key, value)
    } else {
        crate::config_cmd::set_key(home, key, value)
    };
    match result {
        Ok(text) => visible(&format!(
            "{}\nSome settings apply to the next chat; /reload reads config.toml again.",
            crate::ops::mask_text(&text)
        )),
        // An error may quote the value: masked.
        Err(e) => format!("not set: {}", crate::ops::mask_text(&e.to_string())),
    }
}

/// A secret `/config` asks for in a masked prompt (the full-screen chat):
/// `/config NAME` alone, for a credentials.env name.
pub fn wants_secret(args: &str) -> Option<String> {
    let (key, value) = split(args);
    (value.is_empty() && crate::config_cmd::credential_name(key)).then(|| key.to_string())
}

fn show_key(home: &Path, key: &str) -> String {
    if crate::config_cmd::credential_name(key) {
        let set = crate::config::Credentials::load(home)
            .map(|c| c.names().iter().any(|n| n == key))
            .unwrap_or(false);
        let env = std::env::var(key).is_ok_and(|v| !v.trim().is_empty());
        return format!(
            "{key} is a secret (credentials.env); its value is never shown. {}{}",
            if set {
                "It is set in credentials.env."
            } else {
                "It is not set in credentials.env."
            },
            if env {
                " It is set in the environment."
            } else {
                ""
            }
        );
    }
    let Some(canon) = crate::config_cmd::canonical(key) else {
        return format!(
            "unknown key `{}` (/config lists the settings)",
            visible(key)
        );
    };
    let current = crate::config_cmd::current(home).unwrap_or_default();
    let shown = match current.get(canon) {
        Some(_) if crate::ops::is_secret_name(canon) => format!("{canon} = ********"),
        Some(v) => format!("{canon} = {}", crate::ops::mask_text(v)),
        None => format!("{canon} is not set in config.toml (the default applies)"),
    };
    let over = crate::config_cmd::variable(canon)
        .filter(|var| std::env::var(var).is_ok_and(|v| !v.trim().is_empty()))
        .map(|var| format!("\n{var} is set in the environment and overrides it."))
        .unwrap_or_default();
    visible(&format!("{shown}{over}"))
}

// ---- /skills ----

/// The skill fetched and scanned by the last `/skills install <id>`,
/// waiting for `/skills install confirm` (one at a time, for this process).
static PENDING: Mutex<Option<oscar_skills::hub::Prepared>> = Mutex::new(None);

pub async fn skills(cfg: &Cfg, args: &str, surface: crate::toolsets::Surface) -> String {
    // The proposals: `pending`, `approve <id…|all>`, `reject …`, `diff <id>`,
    // `approval [on|off]`.
    if let Some(text) = crate::learning::skills_review(
        &crate::proposals_store(cfg),
        &crate::library(cfg),
        &cfg.home,
        args,
        "/",
    ) {
        return visible(&text);
    }
    if let Some(lines) = skills_listing(cfg, args, surface) {
        return plain(&lines);
    }
    if let Some(text) = skills_switch(cfg, args) {
        return text;
    }
    let (word, rest) = split(args);
    match word {
        "categories" => {
            let on = match rest.split_whitespace().collect::<Vec<_>>()[..] {
                [] => None,
                ["--on", surface] => Some(surface),
                _ => return "usage: /skills categories [--on <surface>]".into(),
            };
            crate::skills_cmd::categories_report(&crate::library(cfg), on, "/skills")
                .map_or_else(|e| visible(&e.to_string()), |text| visible(&text))
        }
        "show" | "view" if !rest.is_empty() => show_skill(cfg, rest),
        "search" if !rest.is_empty() => search(cfg, rest).await,
        "install" if rest == "confirm" => install_pending(cfg),
        "install" if !rest.is_empty() && !rest.contains(char::is_whitespace) => {
            prepare(cfg, rest).await
        }
        _ => "usage: /skills [list] [bundled | custom | plugin | installed | user | agent | \
              project | extra] [off] | show <name> | disable|enable <names…> [--bundled] [--on \
              <surface>] | categories | search <words> | install <hub-id> | install confirm | \
              pending | approve <id…|all> | reject <id…|all> | diff <id> | approval [on|off] | \
              notes [<name> [checked|clear]]"
            .into(),
    }
}

/// `/skills`, `/skills list` and the filters (`/skills custom`, `/skills
/// list bundled off`): every skill with where it comes from and where it is
/// turned off, the full-screen chat showing the parts in their colours.
/// A skill turned off everywhere or on `surface` is listed without its
/// slash: it is not a command there. `None`: `args` is another `/skills`
/// command.
pub fn skills_listing(
    cfg: &Cfg,
    args: &str,
    surface: crate::toolsets::Surface,
) -> Option<Vec<Vec<(Tone, String)>>> {
    use crate::skills_cmd::{self, Source};
    let mut words = args.split_whitespace().peekable();
    if words.peek() == Some(&"list") {
        words.next();
    }
    let (mut sources, mut off) = (Vec::new(), false);
    for word in words {
        match (word, Source::parse(word)) {
            ("off", _) => off = true,
            (_, Some(source)) => sources.push(source),
            // `list` with a word it does not know: the usage, not a list.
            _ if args.split_whitespace().next() == Some("list") => {
                return Some(vec![vec![(
                    Tone::Muted,
                    "usage: /skills list [bundled | custom | plugin | installed | user | agent \
                     | project | extra] [off]"
                        .into(),
                )]]);
            }
            _ => return None,
        }
    }
    let lib = crate::library(cfg);
    let skills = lib.list().unwrap_or_default();
    if skills.is_empty() {
        return Some(vec![vec![(
            Tone::Muted,
            "No skills yet. /skills search <words> finds some.".into(),
        )]]);
    }
    let installed = skills_cmd::installed(&lib);
    let all: Vec<_> = skills
        .iter()
        .map(|skill| {
            (
                skill,
                skills_cmd::listed(&cfg.home, &lib, &installed, skill),
            )
        })
        .collect();
    let bundled = all
        .iter()
        .filter(|(_, l)| l.from == Source::Bundled)
        .count();
    let turned_off = all.iter().filter(|(_, l)| l.off.is_some()).count();
    let picked: Vec<_> = all
        .iter()
        .filter(|(_, l)| skills_cmd::picked(&sources, off, l))
        .collect();
    let filtered = !sources.is_empty() || off;
    let head = if filtered {
        format!(
            "{} of {} skills ({}):",
            picked.len(),
            all.len(),
            skills_cmd::filter_words(&sources, off)
        )
    } else {
        format!(
            "{} skills: {bundled} bundled, {} custom{}:",
            all.len(),
            all.len() - bundled,
            match turned_off {
                0 => String::new(),
                n => format!("; {n} off"),
            }
        )
    };
    let mut lines = vec![vec![(Tone::Muted, head)]];
    for (skill, listed) in picked {
        // Turned off here: not a command any more.
        let name = if listed.off_everywhere || listed.off_on.iter().any(|s| s == surface.id()) {
            skill.name.clone()
        } else {
            format!("/{}", skill.name)
        };
        let mut line = vec![
            (Tone::Muted, "  ".to_string()),
            (Tone::Strong, name),
            (
                Tone::Muted,
                format!("  {}", crate::live::preview(&skill.description, 90)),
            ),
        ];
        if !listed.origin.is_empty() {
            let tone = if listed.from == Source::Bundled {
                Tone::Muted
            } else {
                Tone::Accent
            };
            line.push((tone, listed.origin.clone()));
        }
        if let Some((notes, stale)) = &listed.notes {
            line.push((if *stale { Tone::Warn } else { Tone::Muted }, notes.clone()));
        }
        if let Some(where_off) = &listed.off {
            line.push((Tone::Bad, where_off.clone()));
        }
        lines.push(line);
    }
    lines.push(vec![(
        Tone::Muted,
        "/skills bundled|custom|off · /skills show <name> · /skills disable|enable <names> · \
         /skills search <words>"
            .into(),
    )]);
    Some(lines)
}

/// A styled notice as plain text (the line chat; what is shown on screen).
pub fn plain(lines: &[Vec<(Tone, String)>]) -> String {
    let text: Vec<String> = lines
        .iter()
        .map(|line| line.iter().map(|(_, part)| part.as_str()).collect())
        .collect();
    visible(&text.join("\n"))
}

/// `/skills disable | enable …`, as `oscar skills disable | enable`; `None`
/// for another `/skills` command. The chats refresh their skill commands
/// after it.
pub fn skills_switch(cfg: &Cfg, args: &str) -> Option<String> {
    let (word, rest) = split(args);
    matches!(word, "disable" | "enable").then(|| switch(cfg, rest, word == "disable"))
}

/// `/skills disable | enable <names or categories…> [--bundled] [--on
/// <surface>]`.
fn switch(cfg: &Cfg, rest: &str, off: bool) -> String {
    let (mut names, mut bundled, mut on) = (Vec::new(), false, None);
    let mut words = rest.split_whitespace();
    while let Some(word) = words.next() {
        match word {
            "--bundled" => bundled = true,
            "--on" => match words.next() {
                Some(surface) => on = Some(surface),
                None => return "--on takes a surface: cli, tui, matrix, telegram, …".into(),
            },
            _ => names.push(word.to_string()),
        }
    }
    let lib = crate::library(cfg);
    crate::skills_cmd::switch(&cfg.home, &lib, &names, bundled, on, off, "/skills")
        .map_or_else(|e| visible(&e.to_string()), |text| visible(&text))
}

fn show_skill(cfg: &Cfg, name: &str) -> String {
    let lib = crate::skills_hub::library_at(&cfg.home);
    match lib.get(name) {
        Ok(skill) => {
            // Its notes, after its start, so they always show.
            let notes = lib
                .notes_section(&skill)
                .map(|n| format!("\n\n{}", n.trim()))
                .unwrap_or_default();
            let body: String = skill.body.lines().take(15).collect::<Vec<_>>().join("\n");
            visible(&format!(
                "{} {} ({}) — {}\n{}\n\n{}{}{notes}",
                skill.name,
                skill.version,
                skill.origin.label(),
                skill.description,
                skill.path.display(),
                body,
                if skill.body.lines().count() > 15 {
                    "\n…"
                } else {
                    ""
                }
            ))
        }
        Err(e) => format!("no skill `{}`: {e}", visible(name)),
    }
}

async fn search(cfg: &Cfg, query: &str) -> String {
    let client = match crate::skills_hub::client(&cfg.home) {
        Ok(c) => c,
        Err(e) => return format!("search failed: {e}"),
    };
    let (hits, errors) = client.search(query, 15).await;
    let mut out = String::new();
    for e in &errors {
        out.push_str(&format!("note: {e}\n"));
    }
    if hits.is_empty() {
        out.push_str(&format!("No skills found for \"{query}\"."));
        return visible(&out);
    }
    for hit in &hits {
        let about = if hit.description.is_empty() {
            hit.name.clone()
        } else {
            format!("{} — {}", hit.name, hit.description)
        };
        out.push_str(&format!(
            "{}  {}  [{}]\n",
            hit.identifier,
            crate::live::preview(&about, 90),
            hit.hub
        ));
    }
    out.push_str("/skills install <id> fetches one and shows its scan; nothing is installed without your say.");
    visible(&out)
}

/// Fetch and scan a skill; it waits for `/skills install confirm`.
async fn prepare(cfg: &Cfg, raw: &str) -> String {
    use oscar_skills::hub;
    let source = match hub::Source::parse(raw) {
        Ok(s) => s,
        Err(e) => return format!("not installed: {e}"),
    };
    let fetched = match crate::skills_hub::client(&cfg.home) {
        Ok(client) => client.fetch(&source).await,
        Err(e) => return format!("not installed: {e}"),
    };
    let prepared = match fetched.and_then(|f| hub::prepare(f, None)) {
        Ok(p) => p,
        Err(e) => return format!("not installed: {e}"),
    };
    let mut out = crate::skills_hub::describe_text(&prepared);
    if !prepared.failures().is_empty() {
        out.push_str("Not installed: it fails the lint (above).");
        return visible(&out);
    }
    if prepared.report.dangerous() {
        out.push_str(
            "Not installed: the scan found dangerous content (above). Read the files; `oscar \
             skills install <id> --force` in a terminal installs it anyway.",
        );
        return visible(&out);
    }
    let lib = crate::skills_hub::library_at(&cfg.home);
    if lib.get(&prepared.name).is_ok() {
        out.push_str(&format!(
            "Not installed: a skill named {} exists already (`oscar skills install <id> --force` \
             replaces it).",
            prepared.name
        ));
        return visible(&out);
    }
    out.push_str(&format!(
        "Nothing is installed yet. /skills install confirm installs {} exactly as shown{}.",
        prepared.name,
        if prepared.report.has_scripts() {
            " (its scripts are not run, and stay without the executable bit)"
        } else {
            ""
        }
    ));
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(prepared);
    visible(&out)
}

fn install_pending(cfg: &Cfg) -> String {
    let Some(prepared) = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return "Nothing waits to be installed: /skills install <id> fetches and scans one first."
            .into();
    };
    let lib = crate::skills_hub::library_at(&cfg.home);
    match oscar_skills::hub::install(&lib, &prepared, false) {
        Ok(dir) => visible(&format!(
            "Installed {} → {}. /reload offers it in this chat.",
            prepared.name,
            dir.display()
        )),
        Err(e) => format!("not installed: {e}"),
    }
}

// ---- /update ----

/// `/update [--check | confirm]`: a check first (what would happen), the
/// install only after `confirm`. Both run `oscar update` (the signed flow)
/// beside the chat, with its output shown here.
pub async fn update(home: &Path, args: &str) -> String {
    let (args, intro): (&[&str], &str) = match args {
        "" | "--check" | "check" => (&["update", "--check"], ""),
        "confirm" => (&["update", "--yes"], ""),
        _ => {
            return "usage: /update [--check] (what a new release would change), then /update \
                     confirm installs it"
                .into();
        }
    };
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => return format!("could not find the oscar binary: {e}"),
    };
    let output = tokio::process::Command::new(exe)
        .args(args)
        .env("OSCAR_HOME", home)
        .stdin(std::process::Stdio::null())
        .output()
        .await;
    let output = match output {
        Ok(o) => o,
        Err(e) => return format!("could not run the update: {e}"),
    };
    let text = format!(
        "{intro}{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let text = crate::ops::mask_text(text.trim());
    let next = if args.contains(&"--check") {
        if output.status.success() && update_offered(&text) {
            "\nNothing was installed. /update confirm installs it (the chat keeps running on the \
             current binary until you restart it)."
        } else {
            ""
        }
    } else if output.status.success() {
        "\nRestart Oscar (and `oscar gateway restart` for the gateway) to run the new version."
    } else {
        "\nNothing was installed."
    };
    visible(&format!("{text}{next}"))
}

/// Whether `oscar update --check` reported a release to install.
fn update_offered(text: &str) -> bool {
    let lower = text.to_lowercase();
    !(lower.contains("up to date") || lower.contains("already") || lower.contains("no newer"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_reads_secrets_by_name_only() {
        assert_eq!(
            wants_secret("OPENAI_API_KEY"),
            Some("OPENAI_API_KEY".into())
        );
        assert_eq!(wants_secret("OPENAI_API_KEY sk-x"), None);
        assert_eq!(wants_secret("theme"), None);
        assert_eq!(wants_secret(""), None);
        assert!(is_async("/skills search x"));
        assert!(is_async("/update"));
        assert!(!is_async("/config"));
        assert!(update_offered("v0.2.0 is available"));
        assert!(!update_offered("Oscar 0.0.1 is up to date"));
    }

    #[test]
    fn config_sets_checks_and_keeps_secrets_out_of_sight() {
        let home = oscar_testkit::TempDir::new("term-config");
        let shown = config(&home, "theme gruvbox");
        assert!(shown.contains("theme = \"gruvbox\""), "{shown}");
        assert!(config(&home, "theme").contains("theme = gruvbox"));
        let bad = config(&home, "theme no-such-theme");
        assert!(bad.starts_with("not set"), "{bad}");
        let saved = config(&home, "SOME_SERVICE_API_KEY sk-very-secret-value-123");
        assert!(saved.contains("saved to"), "{saved}");
        assert!(!saved.contains("sk-very-secret"), "{saved}");
        let all = config(&home, "");
        assert!(all.contains("SOME_SERVICE_API_KEY = ********"), "{all}");
        assert!(!all.contains("sk-very-secret"), "{all}");
        let one = config(&home, "SOME_SERVICE_API_KEY");
        assert!(
            one.contains("never shown") && one.contains("It is set"),
            "{one}"
        );
        assert!(config(&home, "nope").contains("unknown key"));
    }
}
