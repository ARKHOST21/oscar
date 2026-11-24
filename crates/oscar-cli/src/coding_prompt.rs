//! Coding instructions: short guidance for working on code, added to the
//! system prompt when the workspace looks like a code repository.
//!
//! `coding_instructions` says when: `auto` (the default) when the workspace
//! is in a git checkout or has a project file (Cargo.toml, package.json,
//! pyproject.toml, go.mod, a Makefile, …); `on` always; `off` never.
//! `coding_instructions_file` replaces the built-in text with a file's
//! (an absolute path, `~/…`, or a path relative to OSCAR_HOME). The text
//! goes into the stable context part of the prompt, so it is cached with
//! the rest and costs nothing per turn once cached.

use crate::Cfg;
use crate::connectors::Lookup;
use std::path::{Path, PathBuf};

/// The built-in guidance. Short and stable: it is sent with every request.
pub const BUILTIN: &str = "\
# Working on code
This workspace is a code repository. When you change code:
- Read the relevant code first and follow the project's own style, structure and conventions \
(its context files say more).
- Keep changes focused on the task: no unrelated refactoring, renaming or reformatting.
- Prefer editing existing files to adding new ones, and never leave placeholders or half-done \
code behind.
- After a change, run the narrowest tests, build or type check that covers it, and fix what \
you broke; add or update tests when behaviour changes and the project has tests.
- Do not commit, push or rewrite history unless asked; never put secrets in code or commits.
- In your answer, say what you changed, how you checked it, and what is left.";

/// Longest text taken from `coding_instructions_file`.
const MAX_FILE_CHARS: usize = 8_000;

/// Files that mark a project folder.
const PROJECT_FILES: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "requirements.txt",
    "go.mod",
    "Makefile",
    "CMakeLists.txt",
    "meson.build",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "Gemfile",
    "composer.json",
    "mix.exs",
    "deno.json",
    "build.zig",
    "Package.swift",
    "pubspec.yaml",
    "stack.yaml",
    "dune-project",
    "flake.nix",
];

/// When the guidance is added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Auto,
    On,
    Off,
}

impl Mode {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Some(Self::Auto),
            "on" | "true" | "yes" | "1" | "always" => Some(Self::On),
            "off" | "false" | "no" | "0" | "never" => Some(Self::Off),
            _ => None,
        }
    }
}

/// Whether `workspace` looks like a code repository: inside a git checkout
/// (a `.git` here or above), or a project file here.
pub fn looks_like_code(workspace: &Path) -> bool {
    if PROJECT_FILES.iter().any(|f| workspace.join(f).is_file()) {
        return true;
    }
    if std::fs::read_dir(workspace).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.ends_with(".sln") || n.ends_with(".csproj"))
        })
    }) {
        return true;
    }
    workspace.ancestors().any(|dir| dir.join(".git").exists())
}

/// Where `coding_instructions_file` points.
fn file_path(home: &Path, raw: &str) -> PathBuf {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(user) = crate::profile_cmd::user_home()
    {
        return user.join(rest);
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        home.join(path)
    }
}

/// The guidance for this configuration and workspace, or `None` when it is
/// off (or `auto` and the workspace is not code, or on another machine).
pub fn block(cfg: &Cfg) -> Option<String> {
    let lookup = Lookup::load(&cfg.home);
    block_with(cfg, &|name| lookup.get(name))
}

fn block_with(cfg: &Cfg, get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let mode = match get("OSCAR_CODING_INSTRUCTIONS") {
        None => Mode::Auto,
        Some(raw) => Mode::parse(&raw).unwrap_or_else(|| {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                tracing::warn!("coding_instructions `{raw}` is not auto, on or off; using auto")
            });
            Mode::Auto
        }),
    };
    let wanted = match mode {
        Mode::Off => false,
        Mode::On => true,
        // Over SSH the workspace is a path on the other machine.
        Mode::Auto => {
            !matches!(cfg.reach(), oscar_core::Reach::Remote(_)) && looks_like_code(&cfg.workspace)
        }
    };
    if !wanted {
        return None;
    }
    let own = get("OSCAR_CODING_INSTRUCTIONS_FILE")
        .filter(|f| !f.trim().is_empty())
        .and_then(|raw| {
            let path = file_path(&cfg.home, &raw);
            match std::fs::read_to_string(&path) {
                Ok(text) if !text.trim().is_empty() => {
                    Some(text.trim().chars().take(MAX_FILE_CHARS).collect::<String>())
                }
                Ok(_) => None,
                Err(e) => {
                    static WARNED: std::sync::Once = std::sync::Once::new();
                    WARNED.call_once(|| {
                        tracing::warn!(
                            "coding_instructions_file {}: {e}; using the built-in guidance",
                            path.display()
                        )
                    });
                    None
                }
            }
        });
    Some(own.unwrap_or_else(|| BUILTIN.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> oscar_testkit::TempDir {
        oscar_testkit::TempDir::new(&format!("coding-{tag}"))
    }

    #[test]
    fn project_files_and_git_checkouts_look_like_code() {
        let plain = dir("plain");
        assert!(!looks_like_code(&plain) || plain.ancestors().any(|d| d.join(".git").exists()));
        let rust = dir("rust");
        std::fs::write(rust.join("Cargo.toml"), "[package]\n").unwrap();
        assert!(looks_like_code(&rust));
        let repo = dir("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("sub/deeper")).unwrap();
        assert!(
            looks_like_code(&repo.join("sub/deeper")),
            "below the checkout's top"
        );
    }

    #[test]
    fn modes_parse() {
        assert_eq!(Mode::parse("auto"), Some(Mode::Auto));
        assert_eq!(Mode::parse("ON"), Some(Mode::On));
        assert_eq!(Mode::parse("off"), Some(Mode::Off));
        assert_eq!(Mode::parse("sometimes"), None);
    }

    #[test]
    fn the_builtin_text_is_short_and_stable() {
        assert!(BUILTIN.len() < 1_200, "{}", BUILTIN.len());
        assert!(BUILTIN.starts_with("# Working on code"));
    }
}
