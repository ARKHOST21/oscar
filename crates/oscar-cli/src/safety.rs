//! Settings that guard what tools may touch, applied once at start:
//! `protected_paths` and `allow_credential_paths` (credential locations,
//! see `oscar_approval::paths`), `website_blocklist` (see
//! `oscar_core::website`), and the secret variables commands still get
//! (`terminal_env_passthrough` and loaded skills, see
//! `oscar_tools::env_pass`).

use crate::connectors::Lookup;
use std::path::{Path, PathBuf};

/// Items of a list setting: commas or new lines.
fn items(raw: &str) -> Vec<String> {
    raw.split([',', '\n'])
        .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// `~/x` in the home folder, or an absolute path; a relative path is left
/// out (it would mean something else in every workspace).
fn absolute(item: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path = match (item.strip_prefix("~/"), &home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ if item == "~" => home?,
        _ => PathBuf::from(item),
    };
    path.is_absolute().then_some(path)
}

/// `protected_paths`, as absolute paths.
pub fn protected_paths(lookup: &Lookup) -> Vec<PathBuf> {
    lookup
        .get("OSCAR_PROTECTED_PATHS")
        .map(|raw| items(&raw).iter().filter_map(|i| absolute(i)).collect())
        .unwrap_or_default()
}

/// `website_blocklist`: domains and patterns; an absolute path (or `~/…`)
/// names a file with more rules, one per line (`#` comments).
pub fn website_blocklist(lookup: &Lookup) -> oscar_core::website::Blocklist {
    let Some(raw) = lookup.get("OSCAR_WEBSITE_BLOCKLIST") else {
        return oscar_core::website::Blocklist::default();
    };
    let mut text = String::new();
    for item in items(&raw) {
        if item.starts_with('/') || item.starts_with("~/") {
            match absolute(&item).map(std::fs::read_to_string) {
                Some(Ok(rules)) => text.push_str(&rules),
                _ => tracing::warn!("website_blocklist: cannot read {item}"),
            }
        } else {
            text.push_str(&item);
        }
        text.push('\n');
    }
    oscar_core::website::Blocklist::parse(&text)
}

/// Apply the guards configured in `home` to everything this process runs.
pub fn configure(home: &Path) {
    let lookup = Lookup::load(home);
    let allow = crate::tool_setup::switch(&lookup, "OSCAR_ALLOW_CREDENTIAL_PATHS", false);
    if allow {
        tracing::warn!(
            "allow_credential_paths is on: tools may read and write SSH keys, cloud \
             credentials and .env files"
        );
    }
    oscar_approval::paths::configure(protected_paths(&lookup), allow);
    // How long a dangerous call allowed "for this session" stays allowed.
    oscar_approval::session::configure(crate::approvals::dangerous_grant(home));
    oscar_core::website::configure(website_blocklist(&lookup));
}

/// Oscar's own secrets: provider keys, vault and chat gateway credentials.
/// A skill never gets them passed; `terminal_env_passthrough` can name one.
pub fn reserved(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.starts_with("OSCAR_")
        || upper.starts_with("MATRIX_")
        || upper.starts_with("TELEGRAM_")
        || upper.starts_with("DISCORD_")
        || upper.starts_with("SLACK_")
        || upper.starts_with("OP_SESSION_")
        || upper == "BW_SESSION"
        // Bitwarden Secrets Manager's machine-account token (vault_bws):
        // it reads every secret the account may.
        || upper == "BWS_ACCESS_TOKEN"
        || oscar_providers::profiles::PROFILES
            .iter()
            .any(|p| p.key_envs().any(|k| k == upper))
}

/// What a conversation's commands get back of the secret variables: the
/// configured list, and (with a conversation) what its loaded skills
/// declare.
pub fn env_pass(home: &Path, session: Option<&str>) -> oscar_tools::env_pass::EnvPass {
    let lookup = Lookup::load(home);
    let configured = lookup
        .get("OSCAR_TERMINAL_ENV_PASSTHROUGH")
        .map(|raw| items(&raw))
        .unwrap_or_default();
    let home = home.to_path_buf();
    let pass = oscar_tools::env_pass::EnvPass::new(
        configured,
        move |name| Lookup::load(&home).get(name),
        reserved,
    );
    match session {
        Some(id) => pass.with_skills(oscar_tools::env_pass::skills_for(id)),
        None => pass,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oscars_own_secrets_are_reserved() {
        for name in [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "OSCAR_VAULT_PASSPHRASE",
            "TELEGRAM_BOT_TOKEN",
            "MATRIX_ACCESS_TOKEN",
            "BW_SESSION",
            "BWS_ACCESS_TOKEN",
        ] {
            assert!(reserved(name), "{name}");
        }
        for name in ["GITHUB_TOKEN", "LINEAR_API_KEY", "MY_SERVICE_TOKEN"] {
            assert!(!reserved(name), "{name}");
        }
    }

    fn home(tag: &str) -> oscar_testkit::TempDir {
        oscar_testkit::TempDir::new(&format!("safety-{tag}"))
    }

    #[test]
    fn passthrough_reads_the_list_the_skills_and_credentials() {
        let dir = home("pass");
        std::fs::write(
            dir.join("config.toml"),
            "terminal_env_passthrough = \"SAFETY_LISTED_TOKEN, TELEGRAM_SAFETY_TEST_TOKEN\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("credentials.env"),
            "SAFETY_LISTED_TOKEN=one\nTELEGRAM_SAFETY_TEST_TOKEN=two\nSAFETY_SKILL_TOKEN=three\nTELEGRAM_SAFETY_OTHER_TOKEN=four\n",
        )
        .unwrap();
        let session = format!("safety-conv-{}", std::process::id());
        let pass = env_pass(&dir, Some(&session));
        let vars = pass.vars();
        assert!(
            vars.contains(&("SAFETY_LISTED_TOKEN".into(), "one".into())),
            "{vars:?}"
        );
        // Oscar's own secrets pass only when listed by name.
        assert!(vars.contains(&("TELEGRAM_SAFETY_TEST_TOKEN".into(), "two".into())));
        assert!(!vars.iter().any(|(n, _)| n == "SAFETY_SKILL_TOKEN"));
        oscar_tools::env_pass::skills_for(&session).add([
            "SAFETY_SKILL_TOKEN".to_string(),
            "TELEGRAM_SAFETY_OTHER_TOKEN".to_string(),
        ]);
        let vars = pass.vars();
        assert!(vars.contains(&("SAFETY_SKILL_TOKEN".into(), "three".into())));
        assert!(!vars.iter().any(|(n, _)| n == "TELEGRAM_SAFETY_OTHER_TOKEN"));
        // Without a conversation: the list only.
        assert!(
            !env_pass(&dir, None)
                .names()
                .contains(&"SAFETY_SKILL_TOKEN".to_string())
        );
    }

    #[test]
    fn blocklist_and_protected_paths_from_the_configuration() {
        let dir = home("guards");
        std::fs::write(dir.join("extra-sites.txt"), "# more\ntracker.example\n").unwrap();
        std::fs::write(
            dir.join("config.toml"),
            format!(
                "website_blocklist = [\"*.internal.example\", \"{}\"]\nprotected_paths = \"/srv/vault, relative/ignored\"\n",
                dir.join("extra-sites.txt").display()
            ),
        )
        .unwrap();
        let lookup = Lookup::load(&dir);
        let list = website_blocklist(&lookup);
        assert!(list.blocking("git.internal.example").is_some());
        assert!(list.blocking("tracker.example").is_some());
        assert!(list.blocking("example.org").is_none());
        assert_eq!(protected_paths(&lookup), [PathBuf::from("/srv/vault")]);
    }

    #[test]
    fn list_items_and_paths() {
        assert_eq!(items("a, b\nc,,"), ["a", "b", "c"]);
        assert_eq!(absolute("/srv/x"), Some(PathBuf::from("/srv/x")));
        assert_eq!(absolute("relative/x"), None);
    }
}
