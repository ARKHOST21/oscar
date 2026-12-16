//! "Allow for this session" for dangerous calls, as upstream: a grant for a
//! shell command is kept under its first danger, and covers every later
//! command with that danger, wherever it works, until the session ends. A
//! command not read to the end asks every time. Any other call is granted
//! as its tool, for the reason it asks.

use oscar_approval::session::Offer;
use oscar_approval::{EVERY_TIME, Gate, MUST_APPROVE, Prompt, SessionAllows, gate};
use serde_json::json;
use std::time::Duration;

/// The folder the calls of these tests run in.
const WORKSPACE: &str = "/ws";

/// What the gate decides for `args` of `tool`, as the caller that
/// authorizes the call sees it: a prompt names the folder the call runs
/// in, and says nothing of asking every time.
fn gated(tool: &str, args: &serde_json::Value) -> Gate {
    match gate(tool, args, true) {
        Gate::Ask(mut prompt) => {
            prompt.workspace = Some(WORKSPACE.into());
            if let Some(shown) = prompt.phrase.strip_suffix(EVERY_TIME) {
                prompt.phrase = shown.to_string();
            }
            Gate::Ask(prompt)
        }
        other => other,
    }
}

/// What the gate asks a human for `args` of `tool`; it must be dangerous.
fn dangerous(tool: &str, args: serde_json::Value) -> Prompt {
    match gated(tool, &args) {
        Gate::Ask(prompt) if prompt.dangerous => prompt,
        other => panic!("{args}: expected a dangerous prompt, got {other:?}"),
    }
}

fn bash(command: &str) -> Prompt {
    dangerous("bash", json!({"command": command}))
}

/// The same prompt, for a call in `folder`.
fn in_folder(prompt: &Prompt, folder: Option<&str>) -> Prompt {
    Prompt {
        workspace: folder.map(str::to_string),
        ..prompt.clone()
    }
}

/// What the session option says it covers.
fn covers(prompt: &Prompt) -> String {
    SessionAllows::default()
        .offer(prompt)
        .unwrap_or_else(|| panic!("{}: no session option", prompt.detail))
        .covers
}

/// A grant for `granted` covers each of `same` and none of `other`.
fn grant(granted: &str, same: &[&str], other: &[&str]) {
    let allows = SessionAllows::default();
    assert!(!allows.covers(&bash(granted)), "{granted}: nothing yet");
    assert!(allows.remember(&bash(granted)), "{granted}");
    assert!(allows.covers(&bash(granted)), "{granted}: the same again");
    for command in same {
        assert!(
            allows.covers(&bash(command)),
            "{granted} must cover {command} ({} / {})",
            covers(&bash(granted)),
            covers(&bash(command))
        );
    }
    for command in other {
        // Dangerous, refused or ordinary: never covered by this grant.
        if let Gate::Ask(prompt) = gated("bash", &json!({"command": command})) {
            assert!(
                !allows.covers(&prompt),
                "{granted} must not cover {command} ({})",
                covers(&bash(granted))
            );
        }
    }
}

#[test]
fn the_session_option_says_what_it_covers() {
    let allows = SessionAllows::default();
    let said = |command: &str| allows.offer(&bash(command)).unwrap().to_string();
    assert_eq!(
        said("rm -rf build"),
        "recursive delete for the rest of the session"
    );
    assert_eq!(
        said("rm -rf /var/lib/app"),
        "recursive delete for the rest of the session"
    );
    assert_eq!(
        said("cat ~/.codex/auth.json"),
        "reading credentials for the rest of the session"
    );
    // The first danger, without what runs it.
    assert_eq!(
        said("rm -rf build && git push --force origin main"),
        "recursive delete for the rest of the session"
    );
    for wrapped in [
        "sudo rm -rf /srv/old",
        "ssh root@203.0.113.7 'rm -rf /srv/old'",
        "timeout 60 ssh web1 'rm -rf /tmp/a' | tail -5",
        "S='ssh web1'; $S 'rm -rf /tmp/a'",
        "ssh -F /etc/ssh/cfg web1 'cd /srv && rm -rf old; chown -R www /srv/app'",
    ] {
        assert_eq!(
            said(wrapped),
            "recursive delete for the rest of the session",
            "{wrapped}"
        );
    }
    // A step beside the danger that is not one itself is passed over.
    assert_eq!(
        said("S='ssh web1'; $S 'cp a /usr/local/bin/a; printf x > /etc/a.conf'"),
        "a redirect writes system configuration in /etc for the rest of the session"
    );
    // A call that is not dangerous keeps its words.
    let Gate::Ask(build) = gated("bash", &json!({"command": "cargo build"})) else {
        panic!("cargo build asks")
    };
    assert_eq!(
        allows.offer(&build).unwrap().to_string(),
        "this exact command for the rest of the session"
    );
    assert_eq!(
        SessionAllows::scope(&build).as_deref(),
        Some("this exact command for the rest of the session")
    );
    // A limit can be set (`dangerous_session_minutes`).
    let half = SessionAllows::with_limit(Some(Duration::from_secs(30 * 60)));
    assert_eq!(
        half.offer(&bash("rm -rf build")),
        Some(Offer {
            covers: "recursive delete".into(),
            minutes: Some(30)
        })
    );
    assert_eq!(half.offer(&build).unwrap().minutes, None);
    // The prompt itself does not say "every time".
    assert!(
        bash("kubectl delete pod web-1")
            .phrase
            .ends_with(MUST_APPROVE)
    );
}

/// A redirect into `/etc` is one danger, whatever its operator and the
/// file it names: granted once, the next one is not asked about again.
#[test]
fn a_redirect_into_etc_is_granted_once_for_all_of_them() {
    assert_eq!(
        covers(&bash("printf 'a\\n' > /etc/app/a.conf")),
        "a redirect writes system configuration in /etc"
    );
    grant(
        "printf 'a\\n' > /etc/app/a.conf",
        &[
            "echo b >> /etc/hosts",
            "cat a b >| /etc/motd",
            "make config 2> /etc/app/errors.log",
            "cat > /etc/cron.d/job <<EOF\n0 3 * * * root true\nEOF",
            "mkdir -p /etc/app && echo b > /etc/app/b.conf",
            "sudo sh -c 'echo b >> /etc/hosts'",
            "ssh web1 'echo b >> /etc/hosts'",
        ],
        &[
            "echo b | tee /etc/hosts",
            "echo b > /proc/sysrq-trigger",
            "echo b >> /etc/sudoers",
            "rm -rf build",
        ],
    );
}

/// One grant for a danger: the same danger anywhere, on this machine, in
/// another folder, behind `sudo`, on a server; never another danger.
#[test]
fn a_danger_is_granted_wherever_it_works() {
    grant(
        "rm -rf build",
        &[
            "rm -rf dist",
            "rm -rf /var/lib/app",
            "rm -rf ../other",
            "sudo rm -rf /srv/old",
            "cd /tmp && rm -rf x",
            "ssh root@203.0.113.7 'rm -rf /srv/old'",
            "ssh -p 2222 admin@198.51.100.9 'rm -rf /srv/old'",
            "timeout 60 ssh web1 'rm -rf /tmp/a' | tail -5",
            "S='ssh web1'; $S 'rm -rf /tmp/a'",
            "docker exec app rm -rf /data",
            "kubectl exec web-1 -- rm -rf /tmp/cache",
        ],
        &[
            "find . -delete",
            "git push --force origin main",
            "dd if=/dev/zero of=disk.img",
            "kubectl delete pod web-1",
            "chmod -R 777 build",
            "xargs rm -rf < list",
        ],
    );
    // In another folder too.
    let allows = SessionAllows::default();
    assert!(allows.remember(&bash("rm -rf build")));
    assert!(allows.covers(&in_folder(&bash("rm -rf x"), Some("/srv/other"))));
    assert!(allows.covers(&in_folder(&bash("rm -rf x"), None)));
}

#[test]
fn a_command_given_to_another_program_is_granted_by_its_dangers_alone() {
    // What else the line does (a `cd`, a redirect, a `mkdir`) is no
    // danger: it is not what a person is told, nor what a grant is for.
    let given = "/tmp/remote.sh 'cd /srv/app; mkdir -p /srv/out; sed 1d /tmp/a > /srv/out/1.txt; rm -rf /tmp/z'";
    let prompt = bash(given);
    assert_eq!(
        prompt.phrase,
        format!("dangerous: remote.sh may run a dangerous command: recursive delete{MUST_APPROVE}")
    );
    assert_eq!(covers(&prompt), "recursive delete");
    grant(
        "rm -rf build",
        &[given, "/tmp/remote.sh 'rm -rf /tmp/z'"],
        &["/tmp/remote.sh 'chmod -R 777 /srv/app'"],
    );
    // A line it is given that is not read to the end is asked every time,
    // as it says.
    for unread in [
        "/tmp/remote.sh 'rm -rf x; echo \"abc'",
        "sudo /tmp/remote.sh 'rm -rf x; echo \"abc'",
    ] {
        let prompt = bash(unread);
        assert!(
            prompt.phrase.contains("not read for sure"),
            "{}",
            prompt.phrase
        );
        assert!(
            SessionAllows::default().offer(&prompt).is_none(),
            "{unread}: {}",
            prompt.phrase
        );
    }
}

/// As upstream, a command is covered by its first danger: what else it
/// does is not asked about again.
#[test]
fn a_command_is_granted_by_its_first_danger() {
    let allows = SessionAllows::default();
    assert!(allows.remember(&bash("rm -rf build")));
    assert!(allows.covers(&bash("rm -rf build && git push --force origin main")));
    assert!(!allows.covers(&bash("git push --force origin main && rm -rf build")));
    assert!(!allows.covers(&bash("git push --force origin main")));
}

/// A grant lasts until the session ends, unless a limit is set.
#[test]
fn a_grant_lasts_until_the_session_ends() {
    let allows = SessionAllows::with_limit(None);
    assert!(allows.remember(&bash("rm -rf build")));
    allows.advance(Duration::from_secs(30 * 24 * 60 * 60));
    assert!(allows.covers(&bash("rm -rf dist")));
    assert_eq!(allows.covered(&bash("rm -rf dist")), Some(None));

    let limited = SessionAllows::with_limit(Some(Duration::from_secs(15 * 60)));
    assert!(limited.remember(&bash("rm -rf build")));
    limited.advance(Duration::from_secs(14 * 60));
    assert!(limited.covers(&bash("rm -rf dist")));
    limited.advance(Duration::from_secs(2 * 60));
    assert!(!limited.covers(&bash("rm -rf dist")), "over after 15 min");
    assert!(limited.remember(&bash("rm -rf build")), "allowed again");
    assert!(limited.covers(&bash("rm -rf dist")));
    limited.set_back(Duration::from_secs(60 * 60));
    assert!(
        !limited.covers(&bash("rm -rf dist")),
        "a clock set back ends it"
    );
}

/// Reading secrets is one danger for the session: whichever store,
/// however many in one line.
#[test]
fn reading_secrets_is_one_danger_for_the_session() {
    assert_eq!(covers(&bash("cat ~/.ssh/id_rsa")), "reading credentials");
    assert_eq!(
        covers(&bash("grep -ril word ~/.config 2>/dev/null | head")),
        "reading credentials"
    );
    grant(
        "cat ~/.ssh/id_rsa",
        &[
            "ls ~/.config/app 2>/dev/null; grep -ril word ~/.config 2>/dev/null | head",
            "cat ~/.ssh/id_rsa ~/.codex/auth.json",
            "wc -c ~/.ssh/id_ed25519",
            "cat /srv/app/.env",
            "cat ~/.ssh/id_rsa && rm -rf build",
        ],
        &["rm -rf build", "ssh root@203.0.113.7 'rm -rf /srv/old'"],
    );
}

/// What is not read to the end is not known: it asks every time.
#[test]
fn a_command_not_read_to_the_end_asks_every_time() {
    let long = format!(
        "rm -rf build {}",
        "x".repeat(oscar_approval::MAX_COMMAND_BYTES)
    );
    let prompt = bash(&long);
    let allows = SessionAllows::default();
    assert_eq!(allows.offer(&prompt), None);
    assert_eq!(SessionAllows::scope(&prompt), None);
    assert!(!allows.remember(&prompt));
    assert!(allows.remember(&bash("rm -rf build")));
    assert!(!allows.covers(&prompt));
}

#[test]
fn a_helpers_question_is_the_same_call_under_its_label() {
    // A helper's prompt names the helper; the call is the same call.
    let labelled = |prompt: &Prompt| Prompt {
        phrase: format!("[helper 2] {}", prompt.phrase),
        ..prompt.clone()
    };
    let allows = SessionAllows::default();
    assert_eq!(covers(&labelled(&bash("rm -rf build"))), "recursive delete");
    assert!(allows.remember(&bash("rm -rf build")));
    assert!(allows.covers(&labelled(&bash("rm -rf dist"))));
    assert!(!allows.covers(&labelled(&bash("git clean -fd"))));
    let elsewhere = in_folder(&labelled(&bash("rm -rf dist")), Some("/ws/.worktrees/h2"));
    assert!(allows.covers(&elsewhere));
}

#[test]
fn dangerous_input_to_a_background_process_is_granted_by_its_danger() {
    let input = |process: &str, data: &str| {
        dangerous(
            "process_manage",
            json!({"action": "submit", "process_id": process, "data": data}),
        )
    };
    let prompt = input("p1", "rm -rf build");
    assert_eq!(covers(&prompt), "recursive delete");
    let allows = SessionAllows::default();
    assert!(allows.remember(&prompt));
    assert!(allows.covers(&input("p1", "rm -rf dist")));
    assert!(allows.covers(&input("p2", "rm -rf build")));
    assert!(allows.covers(&bash("rm -rf build")));
    assert!(!allows.covers(&input("p1", "git push --force origin main")));
}

/// A tool of an untrusted MCP server, as `oscar_core::gate` asks for it.
fn untrusted(tool: &str, detail: &str) -> Prompt {
    Prompt {
        tool: tool.into(),
        phrase: oscar_approval::session::untrusted_tool(tool),
        detail: detail.into(),
        depth: 0,
        dangerous: true,
        workspace: Some(WORKSPACE.into()),
    }
}

#[test]
fn a_tool_of_an_untrusted_server_is_granted_as_that_tool() {
    let prompt = untrusted("mcp_files_delete", r#"{"path":"a.txt"}"#);
    assert_eq!(covers(&prompt), "calls of mcp_files_delete");
    let allows = SessionAllows::default();
    assert!(allows.remember(&prompt));
    assert!(allows.covers(&untrusted("mcp_files_delete", r#"{"path":"b.txt"}"#)));
    assert!(!allows.covers(&untrusted("mcp_files_write", r#"{"path":"a.txt"}"#)));
    // A local file would leave the machine with the call: asked every
    // time, whatever was granted (the file may hold something else then).
    let file = untrusted(
        "mcp_files_delete",
        r#"{"path":"oscar-file+base64:/srv/notes.txt"}"#,
    );
    assert_eq!(allows.offer(&file), None);
    assert!(!allows.covers(&file) && !allows.remember(&file));

    // Any other call a tool says needs a person: that tool, asked for
    // that reason, whatever the arguments.
    let call = Prompt {
        tool: "mcp_call".into(),
        phrase: format!("mcp_call reaches the untrusted MCP server files{MUST_APPROVE}"),
        detail: r#"{"arguments":{"path":"a.txt"},"server":"files","tool":"delete"}"#.into(),
        depth: 0,
        dangerous: true,
        workspace: Some(WORKSPACE.into()),
    };
    assert_eq!(covers(&call), "calls of mcp_call");
    assert!(allows.remember(&call));
    let other = Prompt {
        detail: r#"{"arguments":{"path":"b.txt"},"server":"files","tool":"delete"}"#.into(),
        ..call.clone()
    };
    assert!(allows.covers(&other), "other arguments");
    let other = Prompt {
        phrase: format!("mcp_call reaches the untrusted MCP server other{MUST_APPROVE}"),
        ..call
    };
    assert!(!allows.covers(&other), "asked for another reason");
}

#[test]
fn clusters_containers_databases_and_remotes_are_granted_by_kind() {
    for (granted, same, other) in [
        (
            "kubectl delete pod web-1",
            &["kubectl delete namespace prod", "kubectl delete deploy api"][..],
            &["docker rm -f db", "rm -rf build"][..],
        ),
        (
            "docker rm -f tmp1",
            &["docker rm -f prod-db"],
            &["docker volume rm data"],
        ),
        (
            "psql -c 'DROP TABLE tmp'",
            &["psql prod -c 'DROP TABLE users'"],
            &["rm -rf build"],
        ),
        (
            "git push --force origin feature",
            &["git push -f origin main", "git push --force-with-lease"],
            &["git reset --hard"],
        ),
        (
            "terraform destroy -target=aws_s3_bucket.tmp",
            &["terraform destroy -auto-approve"],
            &[],
        ),
        ("helm uninstall api", &["helm uninstall db"], &[]),
    ] {
        grant(granted, same, other);
    }
}

#[test]
fn a_grant_stays_in_its_session() {
    let prompt = bash("rm -rf build");
    let one = SessionAllows::default();
    let another = SessionAllows::default();
    assert!(one.remember(&prompt));
    assert!(one.covers(&prompt));
    assert!(!another.covers(&prompt), "another conversation asks");
}

#[test]
fn what_the_policy_refuses_is_never_asked_and_so_never_granted() {
    for command in ["rm -rf /", "rm -rf ~/.ssh", "dd if=/dev/zero of=/dev/sda"] {
        assert!(
            matches!(gated("bash", &json!({"command": command})), Gate::Deny(_)),
            "{command}"
        );
    }
    // A grant for the kind of delete does not reach a refused one: there
    // is no prompt to cover.
    let allows = SessionAllows::default();
    assert!(allows.remember(&bash("rm -rf build")));
    assert!(matches!(
        gated("bash", &json!({"command": "rm -rf build ~/.ssh"})),
        Gate::Deny(_)
    ));
}

#[test]
fn a_payment_card_is_asked_for_every_time() {
    let Gate::Ask(card) = gated(
        "browser_vault",
        &json!({"action": "fill_card", "handle": "visa-4242", "origin": "https://shop.example"}),
    ) else {
        panic!("a card fill must ask");
    };
    assert!(card.dangerous && card.workspace.is_some());
    let allows = SessionAllows::default();
    assert_eq!(allows.offer(&card), None);
    assert!(!allows.remember(&card));
    assert!(!allows.covers(&card));
}

/// A command run in another folder is shown as `cd DIR && …`: the same
/// danger.
#[test]
fn a_command_run_in_another_folder_is_the_same_danger() {
    let elsewhere = dangerous(
        "bash",
        json!({"command": "rm -rf old", "workdir": "/srv/app"}),
    );
    assert_eq!(covers(&elsewhere), "recursive delete");
    let allows = SessionAllows::default();
    assert!(allows.remember(&bash("rm -rf build")));
    assert!(allows.covers(&elsewhere));
}
