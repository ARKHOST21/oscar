//! A name Oscar's sources do not carry: not in code, tests, docs, skills
//! or the changelog. Only the licence credit for skills adapted from its
//! project does (THIRD_PARTY_NOTICES.md). It is spelled here in parts, so
//! this file does not carry it either.

use std::path::Path;
use std::process::Command;

/// The name, in two parts.
const NAME: [&str; 2] = ["her", "mes"];

/// Where the name must stay: the licence credit.
const CREDITS: &str = "THIRD_PARTY_NOTICES.md";

#[test]
fn no_tracked_file_carries_the_name() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // Only in a checkout (not in a packaged source tree).
    if !root.join(".git").exists() {
        return;
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["ls-files", "-z"])
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git ls-files failed");
    let name = NAME.concat();
    let mut found = Vec::new();
    let files: Vec<&[u8]> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|f| !f.is_empty())
        .collect();
    assert!(files.len() > 100, "{} tracked files", files.len());
    for file in files {
        let path = String::from_utf8_lossy(file).into_owned();
        if path == CREDITS {
            continue;
        }
        if path.to_ascii_lowercase().contains(&name) {
            found.push(format!("{path} (its path)"));
            continue;
        }
        let Ok(bytes) = std::fs::read(root.join(&path)) else {
            continue;
        };
        // Also spelled around a glob's brackets or a backslash (`.[x]yz`).
        let text: String = String::from_utf8_lossy(&bytes)
            .to_ascii_lowercase()
            .chars()
            .filter(|c| !matches!(c, '[' | ']' | '\\'))
            .collect();
        if let Some(line) = text.lines().position(|line| line.contains(&name)) {
            found.push(format!("{path}:{}", line + 1));
        }
    }
    assert!(found.is_empty(), "named in:\n{}", found.join("\n"));
}
