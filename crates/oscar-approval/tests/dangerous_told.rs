//! A dangerous command is told by its dangers alone. What else in it needs
//! approval (`mkdir can modify state`, a `cd`, a `sort`) stays in the
//! verdict's reason, which the audit keeps, and is left out of what a
//! person reads in the prompt: it buried the danger. What a grant for the
//! session covers is the verdict's kinds, which this leaves as they were.

use oscar_approval::{Gate, MUST_APPROVE, Policy, Prompt, SessionAllows, Tier, gate};
use serde_json::json;

/// A line a model wrote to check a backup before deleting the original:
/// a `cd`, a recursive delete and ordinary work around it.
const CHECK_A_BACKUP: &str = "cd /home/oscar/code/site && rm -rf /tmp/bk && mkdir -p /tmp/bk \
    && tar xzf old-site-backup.tar.gz -C /tmp/bk && ( cd /tmp/bk/old-site && find . -type f \
    -exec md5sum {} + | sort -k2 ) > /tmp/bk.txt; cat /tmp/bk.txt";

fn prompt(command: &str) -> Prompt {
    match gate("bash", &json!({"command": command}), true) {
        Gate::Ask(mut prompt) if prompt.dangerous => {
            prompt.workspace = Some("/ws".into());
            prompt
        }
        other => panic!("{command}: expected a dangerous prompt, got {other:?}"),
    }
}

fn told(command: &str) -> String {
    let phrase = prompt(command).phrase;
    phrase
        .strip_prefix("dangerous: ")
        .and_then(|rest| rest.split(MUST_APPROVE).next())
        .unwrap_or_else(|| panic!("{phrase}"))
        .to_string()
}

#[test]
fn a_dangerous_line_is_told_by_its_dangers_alone() {
    assert_eq!(told(CHECK_A_BACKUP), "recursive delete");
    assert_eq!(told("cd /var/www && rm -rf old"), "recursive delete");
    assert_eq!(told("pushd ~ && popd && rm -rf *"), "recursive delete");
    assert_eq!(
        told("rm -rf build && git push --force origin main"),
        "recursive delete; force push rewrites remote history"
    );
    // Said again around what runs it: the inner command's dangers.
    assert_eq!(
        told("ssh web1 'rm -rf /var/www/old-site && mkdir -p /var/www/new'"),
        "ssh runs a dangerous command on the other side: recursive delete"
    );
    for command in [
        CHECK_A_BACKUP,
        "ssh web1 'cd /srv && rm -rf old && sort -k2 list'",
        "sudo sh -c 'cd /srv && rm -rf old && mkdir new'",
    ] {
        let said = told(command);
        for noise in [
            "can modify state",
            "unrecognised program",
            "command substitution",
        ] {
            assert!(!said.contains(noise), "{command}: {said}");
        }
    }
}

#[test]
fn the_verdict_keeps_its_reason_and_kinds() {
    let verdict = Policy::default().evaluate(CHECK_A_BACKUP);
    assert_eq!(verdict.tier, Tier::Confirm);
    assert_eq!(verdict.kinds, ["recursive delete"]);
    assert_eq!(verdict.told(), "recursive delete");
    // The audit's reason is the whole of it, as before.
    for part in [
        "recursive delete",
        "mkdir can modify state",
        "sort can modify state",
    ] {
        assert!(verdict.reason.contains(part), "{}", verdict.reason);
    }
    // A command with one danger and nothing else tells its reason.
    let plain = Policy::default().evaluate("rm -rf build");
    assert_eq!(plain.told(), plain.reason);
    // Neither does anything that is not dangerous.
    let ask = Policy::default().evaluate("cd /tmp && mkdir x");
    assert_eq!(ask.tier, Tier::Ask);
    assert_eq!(ask.told(), ask.reason);
}

#[test]
fn a_grant_for_the_session_still_covers_each_kind_of_danger() {
    let allows = SessionAllows::default();
    let first = prompt(CHECK_A_BACKUP);
    assert_eq!(
        allows.offer(&first).unwrap().to_string(),
        "for this session (60 min): recursive delete"
    );
    assert!(allows.remember(&first));
    for later in ["rm -rf /tmp/other", "cd /var/www && rm -rf old"] {
        assert!(allows.covers(&prompt(later)), "{later}");
    }
    assert!(!allows.covers(&prompt("git push --force origin main")));
    // Over ssh, the server is granted as before.
    let allows = SessionAllows::default();
    let ssh = prompt("ssh web1 'rm -rf /var/www/old-site && mkdir -p /var/www/new'");
    assert_eq!(
        allows.offer(&ssh).unwrap().to_string(),
        "for this session (60 min): dangerous commands over ssh to web1"
    );
    assert!(allows.remember(&ssh));
    assert!(allows.covers(&prompt("ssh web1 'chown -R root:root /var/www/html'")));
}
