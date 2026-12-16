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
        "recursive delete for the rest of the session"
    );
    assert!(allows.remember(&first));
    for later in [
        "rm -rf /tmp/other",
        "cd /var/www && rm -rf old",
        // Over ssh it is the same danger.
        "ssh web1 'rm -rf /var/www/old-site && mkdir -p /var/www/new'",
    ] {
        assert!(allows.covers(&prompt(later)), "{later}");
    }
    assert!(!allows.covers(&prompt("git push --force origin main")));
    assert!(!allows.covers(&prompt("ssh web1 'chown -R root:root /var/www/html'")));
}

/// A script that changes system files on other machines (`… > /etc/…`
/// over ssh: dangerous here and there), run over a loop of servers.
fn on_servers(hosts: &str, script: &str) -> String {
    format!(
        "for h in {hosts}; do echo \"== $h\"; timeout 60 ssh -o BatchMode=yes $h '{script}' 2>&1 \
         | tail -2; done"
    )
}

#[test]
fn a_system_file_written_elsewhere_is_one_danger_among_ordinary_steps() {
    let first = on_servers(
        "a.example.invalid b.example.invalid",
        "set -e\nsystemctl unmask x.timer >/dev/null\nmkdir -p /etc/systemd/system/x.timer.d\n\
         printf \"[Timer]\\nOnCalendar=hourly\\n\" > /etc/systemd/system/x.timer.d/y.conf\n\
         systemctl daemon-reload\necho \"$(hostname)\"",
    );
    let danger = "a redirect writes system configuration in /etc";
    // Told by its danger alone, not the `set`, `mkdir` and `systemctl`
    // around it, and granted as that danger.
    assert_eq!(
        told(&first),
        format!(
            "timeout wraps a dangerous command: ssh runs a dangerous command on the other \
             side: {danger}"
        )
    );
    assert_eq!(Policy::default().evaluate(&first).kinds, [danger]);
    let allows = SessionAllows::default();
    let prompt_first = prompt(&first);
    assert_eq!(
        allows.offer(&prompt_first).unwrap().to_string(),
        format!("{danger} for the rest of the session")
    );
    assert!(allows.remember(&prompt_first));
    // The next step on other servers, with other work around the same
    // danger: covered.
    for later in [
        on_servers(
            "c.example.invalid d.example.invalid",
            "set -e\nprintf \"%s\\n\" \"a\" > /etc/apt/apt.conf.d/99-x.conf\n\
             systemctl start x.service\necho \"$(hostname)\"",
        ),
        "timeout 60 ssh -o BatchMode=yes e.example.invalid 'printf x > /etc/x.conf; \
         systemctl daemon-reload'"
            .to_string(),
    ] {
        assert!(allows.covers(&prompt(&later)), "{later}");
    }
    // Another danger after it is told too; the grant is for the first
    // danger, as upstream, so it covers the line.
    let more = on_servers(
        "c.example.invalid",
        "printf x > /etc/x.conf; rm -rf /srv/old; mkdir /srv/new",
    );
    assert_eq!(
        told(&more),
        format!(
            "timeout wraps a dangerous command: ssh runs a dangerous command on the other \
             side: {danger}; recursive delete"
        )
    );
    assert_eq!(
        Policy::default().evaluate(&more).kinds,
        [danger, "recursive delete"]
    );
    assert!(allows.covers(&prompt(&more)));
    // Here it is the same danger, and the same grant covers it.
    let here = "printf x > /etc/x.conf; rm -rf /srv/old";
    assert_eq!(told(here), format!("{danger}; recursive delete"));
    assert!(allows.covers(&prompt(here)));
}

/// What is refused here (a write to a disk) is one danger where it runs
/// on another machine, told with the dangers after it.
#[test]
fn a_part_refused_here_is_one_danger_where_it_runs_elsewhere() {
    let danger = "a redirect writes directly to a block device or raw memory (/dev/sdb)";
    let there = "ssh web1 'mkdir -p /srv/new; cat image > /dev/sdb; rm -rf /srv/old'";
    assert_eq!(
        told(there),
        format!("ssh runs a dangerous command on the other side: {danger}; recursive delete")
    );
    assert_eq!(
        Policy::default().evaluate(there).kinds,
        [danger, "recursive delete"]
    );
    // Here it stays refused, for that reason.
    let here = Policy::default().evaluate("cat image > /dev/sdb; rm -rf /srv/old");
    assert_eq!(here.tier, Tier::Deny);
    assert_eq!(here.reason, danger);
}

/// The same danger more than once in a line is told once.
#[test]
fn each_danger_is_told_once() {
    assert_eq!(
        told(
            "rsync -a --delete a/ host:/a/ && rsync -a --delete b/ host:/b/ && rsync -a --delete c/ host:/c/"
        ),
        "rsync deletes files on another machine"
    );
    assert_eq!(
        told("ssh root@203.0.113.7 'echo a > /etc/a.conf; echo b > /etc/b.conf'"),
        "ssh runs a dangerous command on the other side: a redirect writes system configuration in /etc"
    );
}
