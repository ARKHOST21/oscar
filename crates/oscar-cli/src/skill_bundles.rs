//! Skill bundles: several skills loaded together with one command
//! (`/bundle <name> [prompt]` in the terminal chats, `!bundle` in chat
//! gateways).
//!
//! A bundle is a `[bundles.<name>]` table in config.toml or a file
//! `$OSCAR_HOME/bundles/<name>.toml`, both with the same keys:
//!
//! ```toml
//! skills = ["code-review", "release-notes"]
//! description = "Get a change ready to ship."
//! instruction = "Review first, then write the notes."
//! ```
//!
//! Loading a bundle is the same as typing its skills as commands
//! (`/code-review /release-notes <prompt>`): their text goes with that one
//! message. A skill that is not there is left out and said so.

use crate::config::{FileConfig, SettingValue, parse_list, parse_string};
use std::path::Path;

/// One bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle {
    pub name: String,
    pub description: String,
    pub skills: Vec<String>,
    pub instruction: String,
    /// `config.toml` or the bundle file's path.
    pub from: String,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// A bundle file: `key = value` lines (`skills`, `description`,
/// `instruction`), comments and blank lines.
pub fn parse_file(name: &str, text: &str, from: &str) -> Result<Bundle, String> {
    let mut bundle = Bundle {
        name: name.to_string(),
        description: String::new(),
        skills: Vec::new(),
        instruction: String::new(),
        from: from.to_string(),
    };
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let at = |e: String| format!("{from} line {}: {e}", n + 1);
        let (key, rest) = line
            .split_once('=')
            .ok_or_else(|| at(format!("expected `key = value`, got `{line}`")))?;
        match key.trim() {
            "skills" => bundle.skills = parse_list(rest.trim()).map_err(at)?,
            "description" => bundle.description = parse_string(rest.trim()).map_err(at)?,
            "instruction" => bundle.instruction = parse_string(rest.trim()).map_err(at)?,
            other => {
                return Err(at(format!(
                    "unknown key `{other}` (known: skills, description, instruction)"
                )));
            }
        }
    }
    if bundle.skills.is_empty() {
        return Err(format!("{from}: a bundle needs `skills = [\"a\", \"b\"]`"));
    }
    Ok(bundle)
}

fn from_table(name: &str, table: &std::collections::BTreeMap<String, SettingValue>) -> Bundle {
    let text = |key: &str| match table.get(key) {
        Some(SettingValue::Text(t)) => t.clone(),
        _ => String::new(),
    };
    Bundle {
        name: name.to_string(),
        description: text("description"),
        skills: match table.get("skills") {
            Some(SettingValue::List(items)) => items.clone(),
            _ => Vec::new(),
        },
        instruction: text("instruction"),
        from: "config.toml".into(),
    }
}

/// Every bundle (config.toml first; a file of the same name loses), and
/// the problems found reading them.
pub fn load(home: &Path) -> (Vec<Bundle>, Vec<String>) {
    let mut bundles = Vec::new();
    let mut problems = Vec::new();
    if let Ok(Some(file)) = FileConfig::load(home) {
        for (name, table) in &file.bundles {
            let bundle = from_table(name, table);
            if bundle.skills.is_empty() {
                problems.push(format!("[bundles.{name}] in config.toml lists no skills"));
            } else {
                bundles.push(bundle);
            }
        }
    }
    let dir = home.join("bundles");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .map(|e| e.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    for path in files {
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if !valid_name(&name) {
            problems.push(format!(
                "{}: a bundle's file name is its name: lowercase letters, digits, - and _",
                path.display()
            ));
            continue;
        }
        if bundles.iter().any(|b: &Bundle| b.name == name) {
            problems.push(format!(
                "{}: config.toml has a bundle of that name already",
                path.display()
            ));
            continue;
        }
        match std::fs::read_to_string(&path)
            .map_err(|e| format!("{}: {e}", path.display()))
            .and_then(|text| parse_file(&name, &text, &path.display().to_string()))
        {
            Ok(bundle) => bundles.push(bundle),
            Err(e) => problems.push(e),
        }
    }
    (bundles, problems)
}

pub fn find(home: &Path, name: &str) -> Option<Bundle> {
    load(home).0.into_iter().find(|b| b.name == name)
}

/// What `/bundle <name> [prompt]` stands for: the skill-command line
/// (`/a /b prompt`) and notes about skills left out. `None` when `line`
/// is not a bundle command; `Some(Err)` when it names no usable bundle.
pub fn expand(
    home: &Path,
    library: &oscar_skills::Library,
    line: &str,
    prefix: char,
) -> Option<Result<(String, Vec<String>), String>> {
    let rest = line.trim_start().strip_prefix(prefix)?;
    let (word, tail) = rest
        .split_once(char::is_whitespace)
        .map(|(w, t)| (w, t.trim()))
        .unwrap_or((rest, ""));
    if word != "bundle" {
        return None;
    }
    let (name, prompt) = tail
        .split_once(char::is_whitespace)
        .map(|(n, p)| (n, p.trim()))
        .unwrap_or((tail, ""));
    if name.is_empty() {
        return Some(Err(listing(home, prefix)));
    }
    Some(resolve(home, library, name, prompt, prefix))
}

fn resolve(
    home: &Path,
    library: &oscar_skills::Library,
    name: &str,
    prompt: &str,
    prefix: char,
) -> Result<(String, Vec<String>), String> {
    let bundle = find(home, name).ok_or_else(|| {
        format!(
            "no bundle `{name}`. {}",
            listing(home, prefix).trim_end_matches('.')
        )
    })?;
    let mut notes = Vec::new();
    let mut names = Vec::new();
    for skill in &bundle.skills {
        match library.get(skill) {
            Ok(found) => {
                if !names.contains(&found.name) {
                    names.push(found.name);
                }
            }
            Err(_) => notes.push(format!("skill `{skill}` is not there; left out")),
        }
    }
    if names.is_empty() {
        return Err(format!(
            "none of the skills of bundle `{name}` is there ({})",
            bundle.skills.join(", ")
        ));
    }
    let mut ask = bundle.instruction.trim().to_string();
    if !prompt.is_empty() {
        if !ask.is_empty() {
            ask.push_str("\n\n");
        }
        ask.push_str(prompt);
    }
    let commands: Vec<String> = names.iter().map(|n| format!("{prefix}{n}")).collect();
    let line = format!("{} {ask}", commands.join(" ")).trim().to_string();
    Ok((line, notes))
}

/// The bundles, one line each.
pub fn listing(home: &Path, prefix: char) -> String {
    let (bundles, problems) = load(home);
    let mut out = String::new();
    if bundles.is_empty() {
        out.push_str(
            "No skill bundles. Add one as [bundles.<name>] with skills = [\"a\", \"b\"] in \
             config.toml, or as $OSCAR_HOME/bundles/<name>.toml.",
        );
    } else {
        out.push_str(&format!(
            "Skill bundles ({prefix}bundle <name> [prompt] loads one):\n"
        ));
        for b in &bundles {
            out.push_str(&format!(
                "- {}: {}{}\n",
                b.name,
                b.skills.join(", "),
                if b.description.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", b.description)
                }
            ));
        }
        out = out.trim_end().to_string();
    }
    for p in problems {
        out.push_str(&format!("\n(not used: {p})"));
    }
    out
}

/// One bundle in full (`oscar skills bundle show`).
pub fn show(home: &Path, library: &oscar_skills::Library, name: &str) -> Result<String, String> {
    let bundle = find(home, name).ok_or_else(|| format!("no bundle `{name}`"))?;
    let mut out = format!("bundle {} (from {})\n", bundle.name, bundle.from);
    if !bundle.description.is_empty() {
        out.push_str(&format!("description  {}\n", bundle.description));
    }
    for skill in &bundle.skills {
        match library.get(skill) {
            Ok(s) => out.push_str(&format!("skill        {} — {}\n", s.name, s.description)),
            Err(_) => out.push_str(&format!("skill        {skill} (not there; left out)\n")),
        }
    }
    if !bundle.instruction.is_empty() {
        out.push_str(&format!("instruction  {}\n", bundle.instruction));
    }
    Ok(out.trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_files_parse_and_expand_to_skill_commands() {
        let home = oscar_testkit::TempDir::new("bundles");
        let skills = home.join("skills");
        for name in ["review-code", "notes"] {
            std::fs::create_dir_all(skills.join(name)).unwrap();
            std::fs::write(
                skills.join(name).join("SKILL.md"),
                format!("---\nname: {name}\ndescription: Does a thing.\nauthor: Oscar\n---\n## When to Use\nx\n"),
            )
            .unwrap();
        }
        std::fs::create_dir_all(home.join("bundles")).unwrap();
        std::fs::write(
            home.join("bundles/ship.toml"),
            "# ship it\nskills = [\"review-code\", \"notes\", \"gone\"]\ndescription = \"Ship a change.\"\ninstruction = \"Review first.\"\n",
        )
        .unwrap();
        std::fs::write(home.join("bundles/broken.toml"), "skills = []\n").unwrap();
        std::fs::write(
            home.join("config.toml"),
            "[bundles.docs]\nskills = [\"notes\"]\n",
        )
        .unwrap();
        let library = oscar_skills::Library::new(&skills);
        let (bundles, problems) = load(&home);
        assert_eq!(
            bundles.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
            ["docs", "ship"]
        );
        assert!(
            problems.iter().any(|p| p.contains("broken.toml")),
            "{problems:?}"
        );
        let (line, notes) = expand(&home, &library, "/bundle ship fix the bug", '/')
            .unwrap()
            .unwrap();
        assert_eq!(line, "/review-code /notes Review first.\n\nfix the bug");
        assert_eq!(notes, ["skill `gone` is not there; left out"]);
        assert!(
            expand(&home, &library, "/bundle nope", '/')
                .unwrap()
                .is_err()
        );
        assert!(expand(&home, &library, "/bundles", '/').is_none());
        assert!(expand(&home, &library, "hello", '!').is_none());
        let listed = expand(&home, &library, "!bundle", '!')
            .unwrap()
            .unwrap_err();
        assert!(
            listed.contains("- ship: review-code, notes, gone — Ship a change."),
            "{listed}"
        );
        assert!(
            show(&home, &library, "ship")
                .unwrap()
                .contains("gone (not there")
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}
