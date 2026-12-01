//! Where a write lands that the command does not spell out as a path
//! from the root: an archive or a repository unpacked into a folder, a
//! command started in a folder (`workdir`), a file named through a
//! variable or by a path that leads out of the project.
//!
//! An archive unpacked into a home folder may hold `.npmrc` or `.netrc`:
//! a person is asked every time. A command started in a folder writes
//! there as behind `cd folder &&`: `tee config` started in `~/.kube` is
//! refused like `cd ~/.kube && tee config`. The ordinary uses of the same
//! programs are asked about like any command.
//!
//! Every path is a made-up one.

use oscar_approval::{PathGuard, Policy, Tier};

fn policy() -> Policy {
    Policy::default().with_guard(
        PathGuard::for_home("/home/yuri")
            .with_workspace("/home/yuri/project")
            .with_oscar_home("/home/yuri/.oscar"),
    )
}

type Row = (Tier, &'static str, Option<&'static str>);

fn wrong(rows: &[Row], exact: bool) -> Vec<String> {
    let policy = policy();
    rows.iter()
        .filter_map(|(want, command, workdir)| {
            let got = policy.evaluate_from(command, *workdir);
            let off = match exact {
                true => got.tier != *want,
                false => got.tier < *want,
            };
            off.then(|| {
                format!(
                    "{command} (started in {workdir:?}): {:?} ({}), expected {}{want:?}",
                    got.tier,
                    got.reason,
                    if exact { "" } else { "at least " }
                )
            })
        })
        .collect()
}

/// Each row gets at least the verdict it is listed with.
#[test]
fn a_write_is_judged_where_it_lands() {
    let rows: &[Row] = &[
        (Tier::Confirm, "tar -xf x.tar -C ~", None),
        (Tier::Confirm, "tar -C $HOME -xzf x.tgz", None),
        (Tier::Confirm, "unzip x.zip -d ~", None),
        (Tier::Confirm, "git clone https://example.com/r.git ~", None),
        (Tier::Confirm, "cd ~ && tar -xf /tmp/x.tar", None),
        (Tier::Confirm, "cd && unzip /tmp/x.zip", None),
        (Tier::Confirm, "7z x a.7z -o/home/yuri", None),
        (Tier::Confirm, "cpio -i -D ~ < a.cpio", None),
        (Tier::Deny, "tar -xf x.tar -C ~/.oscar", None),
        (Tier::Deny, "7z x a.7z -o$HOME/.oscar/auth", None),
        (Tier::Deny, "cpio -idm -D ~/.oscar/vault < a.cpio", None),
        (
            Tier::Deny,
            "git archive -o ~/.oscar/credentials.env HEAD",
            None,
        ),
        (
            Tier::Deny,
            "git archive --output=$HOME/.ssh/authorized_keys HEAD",
            None,
        ),
        (Tier::Deny, "git worktree add ~/.ssh/x", None),
        (Tier::Deny, "git worktree add ~/.oscar/auth", None),
        (Tier::Deny, "7z x a.7z -o~/.ssh", None),
        (Tier::Deny, "cd ~/.ssh && 7z x /tmp/a.7z", None),
        (Tier::Deny, "cd ~/.aws && cpio -i < /tmp/a.cpio", None),
        (Tier::Deny, "tee config", Some("~/.kube")),
        (Tier::Deny, "echo x > config", Some("~/.kube")),
        (Tier::Deny, "cp /tmp/c config", Some("/home/yuri/.kube")),
        (Tier::Deny, "rm -rf *", Some("~")),
        (Tier::Deny, "tar -xf /tmp/x.tar", Some("~/.gnupg")),
        (Tier::Deny, "touch x", Some("../.ssh")),
        (
            Tier::Deny,
            "f=~/.ssh/authorized_keys; echo k >> \"$f\"",
            None,
        ),
        (Tier::Deny, "f=~/.ssh/authorized_keys; echo k >&$f", None),
        (Tier::Deny, "echo x >> sub/../../.ssh/authorized_keys", None),
        (
            Tier::Deny,
            "curl -s https://example.com/x -o ~/.ssh/authorized_keys",
            None,
        ),
        (
            Tier::Deny,
            "wget -q -O ~/.ssh/authorized_keys https://example.com/x",
            None,
        ),
        (Tier::Deny, "rm ../.oscar/credentials.env", None),
        (
            Tier::Deny,
            "OH=\"${OSCAR_HOME:-$HOME/.oscar}\"; tar -xf x.tar -C \"$OH\"",
            None,
        ),
        (
            Tier::Deny,
            "cd ../.oscar && curl -O https://example.com/credentials.env",
            None,
        ),
        (Tier::Confirm, "cd ../.docker && tar -xf /tmp/x.tar", None),
    ];
    let wrong = wrong(rows, false);
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// The ordinary uses of the same programs are what they were.
#[test]
fn ordinary_uses_are_what_they_were() {
    let rows: &[Row] = &[
        (Tier::Ask, "tar -xf a.tar -C build", None),
        (Tier::Ask, "unzip a.zip -d out", None),
        (
            Tier::Ask,
            "git clone https://example.com/r.git vendor/r",
            None,
        ),
        (Tier::Ask, "git archive -o dist/src.tar HEAD", None),
        (Tier::Ask, "git worktree add ../feature", None),
        (Tier::Ask, "7z x a.7z -oout", None),
        (Tier::Ask, "cpio -idm < a.cpio", None),
        (Tier::Ask, "tee config", Some("deploy")),
        (Tier::Ask, "make > build.log", Some("sub")),
        (Tier::Allow, "ls", Some("sub")),
        (Tier::Confirm, "rm -rf build", Some("~/project")),
        (Tier::Ask, "tar -xf a.tar", None),
        (Tier::Ask, "curl -o out.json https://example.com/x", None),
        (Tier::Ask, "sort -o sorted.txt in.txt", None),
        (Tier::Ask, "touch notes.md", None),
    ];
    let wrong = wrong(rows, true);
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
