//! A dangerous command stays dangerous however it is written: behind a
//! variable assignment, in a subshell or a compound statement, behind a
//! prefix (`time`, `command`, `nice` …), with its name quoted or escaped,
//! behind `sudo` or `su` with options, as a `git` call with global options,
//! or run by `find -exec`. Each was only ask-tier once, so `--approve auto`
//! ran it without asking. The harmless neighbour of each form keeps its tier.

use oscar_approval::{Gate, MUST_APPROVE, Policy, Tier, Verdict, gate};
use serde_json::json;

fn judge(command: &str) -> Verdict {
    Policy::default().evaluate(command)
}

/// Dangerous, and judged like the plain command it wraps: the exact command
/// may be allowed for a session.
fn dangerous(command: &str) {
    let got = judge(command);
    assert_eq!(got.tier, Tier::Confirm, "{command:?}: {}", got.reason);
    assert!(
        got.session,
        "{command:?} is a plain danger, yet asks every time: {}",
        got.reason
    );
}

/// Dangerous, and a human answers every time.
fn every_time(command: &str) {
    let got = judge(command);
    assert_eq!(got.tier, Tier::Confirm, "{command:?}: {}", got.reason);
    assert!(
        !got.session,
        "{command:?} may be allowed for a session: {}",
        got.reason
    );
    match gate("bash", &json!({"command": command}), true) {
        Gate::Ask(prompt) => {
            assert!(prompt.dangerous, "{command:?}");
            assert!(
                prompt.phrase.ends_with(MUST_APPROVE),
                "{command:?}: {}",
                prompt.phrase
            );
        }
        other => panic!("{command:?}: expected a dangerous prompt, got {other:?}"),
    }
}

/// Dangerous or refused; when dangerous, a human answers every time.
fn never_for_a_session(command: &str) {
    let got = judge(command);
    assert!(
        got.tier >= Tier::Confirm,
        "{command:?}: {:?} ({})",
        got.tier,
        got.reason
    );
    assert!(!got.session, "{command:?}: {}", got.reason);
}

fn keeps(command: &str, tier: Tier) {
    let got = judge(command);
    assert_eq!(got.tier, tier, "{command:?}: {}", got.reason);
}

#[test]
fn a_variable_assignment_before_the_command() {
    dangerous("FOO=1 rm -rf x");
    dangerous("A=1 B=2 rm -rf x");
    dangerous("GIT_TRACE=1 git reset --hard");
    every_time("FOO=$X rm -rf x");
    every_time("FOO=1 sudo rm -rf x");
    keeps("FOO=1 rm -rf /", Tier::Deny);
    // As before.
    keeps("FOO=1 ls", Tier::Ask);
    keeps("A=1 B=2 ls", Tier::Ask);
    keeps("FOO=1", Tier::Ask);
    keeps("FOO=1 rm notes.txt", Tier::Ask);
}

#[test]
fn subshells_and_groups() {
    dangerous("( rm -rf x )");
    dangerous("(rm -rf x)");
    dangerous("{ rm -rf x; }");
    dangerous("(cd web && rm -rf node_modules)");
    dangerous("( ( git clean -fd ) )");
    every_time("( sudo rm -rf x )");
    keeps("(rm -rf /)", Tier::Deny);
    keeps("( rm -rf / )", Tier::Deny);
    keeps("{ rm -rf /; }", Tier::Deny);
    keeps("(cd x && rm -rf /)", Tier::Deny);
    // As before.
    keeps("( ls )", Tier::Ask);
    keeps("(ls)", Tier::Ask);
    keeps("{ ls; }", Tier::Ask);
    keeps("(cd x && ls)", Tier::Ask);
    keeps("echo \"a (b)\"", Tier::Allow);
}

#[test]
fn compound_statements() {
    dangerous("if true; then rm -rf x; fi");
    dangerous("if [ -d x ]; then ls; else rm -rf x; fi");
    dangerous("if rm -rf x; then echo gone; fi");
    dangerous("while true; do rm -rf x; done");
    dangerous("until false; do git clean -fd; done");
    dangerous("for f in a b; do rm -rf build; done");
    dangerous("case x in x) rm -rf y;; esac");
    dangerous("case x in a) echo 1;; b) rm -rf 2;; esac");
    dangerous("case x in a|b) rm -rf y;; esac");
    dangerous("! rm -rf x");
    dangerous("f() { rm -rf x; }");
    dangerous("if true\nthen\n  rm -rf x\nfi");
    // A target the loop decides: every time.
    every_time("for d in a b; do rm -rf \"$d\"; done");
    every_time("while read f; do rm -rf \"$f\"; done");
    every_time("if true; then sudo rm -rf x; fi");
    keeps("if true; then rm -rf /; fi", Tier::Deny);
    keeps("for d in a b; do rm -rf /; done", Tier::Deny);
    keeps("case x in x) rm -rf /;; esac", Tier::Deny);
    // As before.
    keeps("if true; then echo hi; fi", Tier::Ask);
    keeps("while true; do echo hi; done", Tier::Ask);
    keeps("for d in a b; do echo \"$d\"; done", Tier::Ask);
    keeps("for d in a b; do echo hi; done", Tier::Ask);
    keeps("case x in x) echo y;; esac", Tier::Ask);
    keeps("! ls", Tier::Ask);
    keeps("f() { ls; }", Tier::Ask);
}

#[test]
fn prefixes_that_run_what_follows() {
    for prefix in [
        "time",
        "time -p",
        "command",
        "builtin",
        "exec",
        "nohup",
        "nice",
        "nice -n 5",
        "stdbuf -oL",
        "ionice",
        "ionice -c 3",
        "setsid",
        "timeout 5",
        "env",
        "env CI=1",
    ] {
        dangerous(&format!("{prefix} rm -rf x"));
        dangerous(&format!("{prefix} git reset --hard"));
        every_time(&format!("{prefix} sudo rm -rf x"));
        every_time(&format!("{prefix} rm -rf \"$X\""));
        keeps(&format!("{prefix} rm -rf /"), Tier::Deny);
        // As before.
        keeps(&format!("{prefix} ls"), Tier::Ask);
        keeps(&format!("{prefix} rm notes.txt"), Tier::Ask);
    }
    dangerous("time nice -n 5 env A=1 rm -rf x");
    keeps("command -v rm", Tier::Ask);
    keeps("exec 3>&1", Tier::Ask);
}

#[test]
fn an_escaped_or_quoted_program_name() {
    dangerous("r\\m -rf x");
    dangerous("'rm' -rf x");
    dangerous("\"rm\" -rf x");
    dangerous("\\rm -rf x");
    dangerous("r''m -rf x");
    dangerous("/bin/r\\m -rf x");
    dangerous("rm \\-rf x");
    dangerous("g\\it re\\set --hard");
    // `$'…'`: a quoted word whose escapes the shell decodes. Every time,
    // as for any text with a `$` in it.
    every_time("$'rm' -rf x");
    every_time("$'\\x72\\x6d' -rf x");
    every_time("$'\\162m' -rf x");
    every_time("$'\\u0072m' -r x");
    every_time("$'rm\\0ls' -rf x");
    every_time("$'rm\\c@ls' -rf x");
    every_time("r$'\\x6d' $'-\\x72f' x");
    every_time("$\"rm\" -rf x");
    keeps("$'\\x72m' -rf /", Tier::Deny);
    keeps("r\\m -rf /", Tier::Deny);
    keeps("'rm' -rf /", Tier::Deny);
    keeps("echo $'a\\nb'", Tier::Allow);
    keeps("echo $'\\e[31mred\\e[0m'", Tier::Allow);
    keeps("grep $'\\t' file", Tier::Allow);
    // As before.
    keeps("\\ls", Tier::Allow);
    keeps("'ls'", Tier::Allow);
    keeps("\"ls\" -la", Tier::Allow);
    keeps("l\\s", Tier::Ask);
    keeps("grep 'a\\.b' file", Tier::Allow);
    keeps("grep 'foo\\|bar' file", Tier::Allow);
    keeps("cat a\\ b", Tier::Allow);
    keeps("r\\m notes.txt", Tier::Ask);
    // A line continuation is not a target, and not a missing one.
    keeps("rm -rf a \\\n b", Tier::Confirm);
}

#[test]
fn sudo_with_variables_or_options() {
    for command in [
        "sudo rm -rf x",
        "sudo FOO=1 rm -rf /srv/data",
        "sudo A=1 B=2 rm -rf /srv/data",
        "sudo -D /tmp rm -rf x",
        "sudo -u www rm -rf x",
        "sudo -E rm -rf x",
        "sudo -- rm -rf x",
        "sudo -u www -- rm -rf x",
        "sudo -g www rm -rf x",
        "sudo -h host rm -rf x",
        "sudo -p prompt rm -rf x",
        "sudo -C 3 rm -rf x",
        "sudo -R /mnt rm -rf x",
        "sudo -T 5 rm -rf x",
        "sudo -r role rm -rf x",
        "sudo -t type rm -rf x",
        "sudo -U user rm -rf x",
        "sudo --user=www rm -rf x",
        "sudo --chdir /tmp rm -rf x",
        "sudo -nu www rm -rf x",
        "sudo -u www FOO=1 git reset --hard",
        "sudo -E env A=1 rm -rf x",
        "sudo -D /tmp sh -c 'rm -rf x'",
        "doas -u www rm -rf x",
    ] {
        every_time(command);
    }
    keeps("sudo FOO=1 rm -rf /", Tier::Deny);
    keeps("sudo -D /tmp rm -rf /", Tier::Deny);
    keeps("sudo -T 5 rm -rf /", Tier::Deny);
    keeps("sudo -- rm -rf /", Tier::Deny);
    // Refused before, however sudo itself would read it: still refused.
    keeps("sudo rm -rf /", Tier::Deny);
    keeps("sudo -u www rm -rf /", Tier::Deny);
    keeps("sudo -uroot rm -rf /", Tier::Deny);
    keeps("sudo -D rm -rf /", Tier::Deny);
    // As before.
    for command in [
        "sudo ls",
        "sudo -u www ls",
        "sudo FOO=1 ls",
        "sudo -D /tmp ls",
        "sudo -E ls",
        "sudo -- ls",
        "sudo",
        "sudo -l",
        "sudo -i",
        "sudo tee /tmp/motd",
        "sudo rm notes.txt",
    ] {
        keeps(command, Tier::Ask);
    }
}

#[test]
fn su_with_a_command() {
    for command in [
        "su -c 'rm -rf /srv/x'",
        "su root -c 'rm -rf /srv/x'",
        "su - -c 'rm -rf /srv/x'",
        "su - root -c 'rm -rf /srv/x'",
        "su -lc 'rm -rf /srv/x'",
        "su --command='rm -rf /srv/x'",
        "su --command 'git reset --hard'",
        "su www -s /bin/sh -c 'rm -rf /srv/x'",
    ] {
        every_time(command);
    }
    keeps("su -c 'rm -rf /'", Tier::Deny);
    keeps("su root -c 'rm -rf /'", Tier::Deny);
    keeps("su - -c 'rm -rf /'", Tier::Deny);
    keeps("su rm -rf /", Tier::Deny);
    // As before.
    for command in [
        "su",
        "su -",
        "su root",
        "su -c 'ls'",
        "su root -c 'ls'",
        "su - -c 'ls'",
    ] {
        keeps(command, Tier::Ask);
    }
}

#[test]
fn git_with_global_options() {
    for (command, why) in [
        (
            "git -C /other/repo reset --hard",
            "git reset --hard discards uncommitted work",
        ),
        (
            "git -c k=v reset --hard",
            "git reset --hard discards uncommitted work",
        ),
        (
            "git --git-dir=x --work-tree=y clean -fd",
            "git clean deletes untracked files",
        ),
        (
            "git --git-dir x --work-tree y clean -fd",
            "git clean deletes untracked files",
        ),
        (
            "git -C a -c k=v push --force",
            "force push rewrites remote history",
        ),
        (
            "git -C a push origin +main",
            "force push rewrites remote history",
        ),
        (
            "git --no-pager -C a branch -D old",
            "git branch -D deletes an unmerged branch",
        ),
        ("git -C a stash drop", "git stash drop/clear discards work"),
        (
            "git -C a checkout .",
            "discards local changes to every file",
        ),
        (
            "git reset --hard",
            "git reset --hard discards uncommitted work",
        ),
    ] {
        dangerous(command);
        assert_eq!(judge(command).reason, why, "{command}");
    }
    every_time("git -C \"$REPO\" reset --hard");
    every_time("sudo git -C /srv/repo clean -fd");
    // As before.
    for command in [
        "git -C /x status",
        "git -c k=v status",
        "git --git-dir=x --work-tree=y status",
        "git -C a -c k=v push",
        "git -C . status",
        "git -C . checkout main",
        "git -C drop stash list",
        "git clean -n",
    ] {
        keeps(command, Tier::Ask);
    }
}

#[test]
fn find_and_fd_running_a_command_on_every_result() {
    every_time("find . -exec sudo rm -rf {} +");
    every_time("find . -execdir sudo rm -rf {} +");
    every_time("find . -exec sh -c 'rm -rf \"$1\"' _ {} \\;");
    every_time("find . -exec env sudo rm -rf {} \\;");
    every_time("find . -exec dd if=/dev/zero of={} \\;");
    every_time("fd -x sudo rm -rf");
    every_time("fd -e o -X sudo rm -r");
    dangerous("find . -name '*.orig' -exec git clean -fd {} \\;");
    dangerous("find . -exec chmod -R 755 {} +");
    keeps("find . -exec shred {} \\;", Tier::Deny);
    // As before: deleting what was found is a plain danger.
    dangerous("find . -exec rm -rf {} +");
    dangerous("find . -name '*.o' -exec rm {} \\;");
    dangerous("find . -type f -execdir rm {} +");
    dangerous("find . -name '*.o' -delete");
    dangerous("fd -x rm");
    dangerous("fd -e o -x rm -rf");
    keeps("find . -exec ls {} +", Tier::Ask);
    keeps("find . -exec sh -c 'echo \"$1\"' _ {} \\;", Tier::Ask);
    keeps("find . -name x", Tier::Ask);
    keeps("fd pattern", Tier::Ask);
    keeps("fd -x wc -l", Tier::Ask);
}

/// When the command cannot be read for sure, it is asked; when what follows
/// an unknown program reads like a dangerous command, a human answers every
/// time.
#[test]
fn an_unknown_program_in_front_of_a_dangerous_command() {
    for command in [
        "mytool rm -rf x",
        "$SUDO rm -rf x",
        "pkexec rm -rf x",
        "runuser -u www -- rm -rf x",
        "chroot /mnt rm -rf x",
        "busybox rm -rf x",
        "flock /tmp/lock git reset --hard",
        "strace -f rm -rf x",
        "function f { rm -rf x; }",
        // An option the wrapper list does not know the value of.
        "timeout -s KILL 5 rm -rf x",
        "stdbuf -o L rm -rf x",
        "env -u FOO rm -rf x",
        "ionice -c idle rm -rf x",
        // A whole command as one argument.
        "tmux new -d 'rm -rf x'",
        "watch 'git clean -fd'",
        "env -S 'rm -rf x'",
        "script -c 'rm -rf x' /dev/null",
    ] {
        every_time(command);
    }
    // Words about a command are not that command.
    keeps("mytool --flag value", Tier::Ask);
    keeps(
        "gh pr create --body \"removed the rm -rf build step\"",
        Tier::Ask,
    );
    keeps("echo rm -rf x", Tier::Allow);
    keeps("grep -r \"rm -rf\" .", Tier::Allow);
    keeps("which rm", Tier::Ask);
    keeps("type rm", Tier::Ask);
}

/// What was read-only before is read-only still.
#[test]
fn harmless_commands_keep_their_tier() {
    for command in [
        "ls",
        "ls -la",
        "echo hi",
        "cat file",
        "echo \"$HOME\"",
        "ls; echo hi",
        "ls && pwd",
        "true",
        "test -f x",
        "ls > /dev/null",
        "ls 2>&1",
        "echo a)",
    ] {
        keeps(command, Tier::Allow);
    }
    for command in [
        "cat a | grep b",
        "rm notes.txt",
        "git status",
        "nice ls",
        "docker ps",
    ] {
        keeps(command, Tier::Ask);
    }
}

/// `never_for_a_session` for the forms the task named, whatever tier above
/// ask they end at.
#[test]
fn sudo_su_and_eval_never_get_a_session_grant() {
    for command in [
        "sudo rm -rf x",
        "sudo -u www rm -rf x",
        "sudo FOO=1 rm -rf x",
        "su -c 'rm -rf x'",
        "eval rm -rf x",
        "eval 'rm -rf x'",
        "FOO=1 eval 'rm -rf x'",
        "( eval 'rm -rf x' )",
        "time sudo rm -rf x",
        "echo $(rm -rf x)",
        "rm -rf `cat list`",
    ] {
        never_for_a_session(command);
    }
}

/// A redirect into one of the system's folders gets the answer `tee` gets
/// for the same file: into `/etc` a person is asked every time, a disk or
/// the machine's memory is refused, `/proc/sysrq-trigger` is refused as
/// `reboot` is, and anywhere else it asks like any write outside the
/// project.
#[test]
fn a_redirect_into_a_system_folder_is_judged_like_tee_to_the_same_file() {
    use oscar_approval::{Policy, Tier};
    let judge = |command: &str| Policy::default().evaluate(command);
    // System configuration: one danger, whatever the operator.
    for command in [
        "echo x > /etc/motd",
        "echo x >> /etc/hosts",
        "echo x >| /etc/motd",
        "make config 2> /etc/app/errors.log",
        "make config &> /etc/app/build.log",
        "echo x > //etc/motd",
        "echo x > /etc/passwd",
        "cat > /etc/cron.d/job <<EOF\n0 3 * * * root true\nEOF",
    ] {
        let v = judge(command);
        assert_eq!(v.tier, Tier::Confirm, "{command}: {}", v.reason);
        assert_eq!(
            v.kinds,
            ["a redirect writes system configuration in /etc"],
            "{command}"
        );
    }
    assert_eq!(judge("echo x | tee /etc/motd").tier, Tier::Confirm);
    // The secrets kept there stay out of reach.
    for command in [
        "echo 'me ALL=(ALL) NOPASSWD: ALL' >> /etc/sudoers",
        "echo x > /etc/sudoers.d/me",
        "echo x | tee /etc/sudoers.d/me",
    ] {
        let v = judge(command);
        assert_eq!(v.tier, Tier::Deny, "{command}: {}", v.reason);
    }
    // A disk or the machine's memory: refused, however it is written.
    for device in [
        "/dev/sda",
        "/dev/sdb1",
        "/dev/hda",
        "/dev/vda1",
        "/dev/xvda",
        "/dev/nvme0n1",
        "/dev/mmcblk0p1",
        "/dev/loop0",
        "/dev/dm-0",
        "/dev/md0",
        "/dev/sr0",
        "/dev/nbd0",
        "/dev/mapper/vg-root",
        "/dev/disk/by-id/ata-disk",
        "/dev/mem",
        "/dev/kmem",
        "/dev/port",
        "//dev/sda",
    ] {
        for command in [
            format!("cat image > {device}"),
            format!("cat image >> {device}"),
            format!("cat image | tee {device}"),
            format!("cat image | tee -a notes.txt {device}"),
            format!("cat image | sudo tee {device}"),
            format!("cp image {device}"),
        ] {
            let v = judge(&command);
            assert_eq!(v.tier, Tier::Deny, "{command}: {}", v.reason);
        }
    }
    // What restarts or halts the machine at once: refused, as `reboot`.
    for command in [
        "echo b > /proc/sysrq-trigger",
        "echo b | tee /proc/sysrq-trigger",
        "echo b | sudo tee /proc/sysrq-trigger",
        "reboot",
    ] {
        let v = judge(command);
        assert_eq!(v.tier, Tier::Deny, "{command}: {}", v.reason);
    }
    // Anywhere else in those folders: asked about like any write outside
    // the project, by a redirect as by `tee`.
    for path in [
        "/var/log/app.log",
        "/var/www/site/index.html",
        "/var/tmp/x",
        "/usr/local/bin/tool",
        "/boot/note.txt",
        "/bin/tool",
        "/sbin/tool",
        "/lib/tool.so",
        "/dev/shm/x",
        "/dev/pts/3",
        "/dev/stderrx",
        "/proc/sys/vm/drop_caches",
    ] {
        for command in [
            format!("echo x > {path}"),
            format!("echo x >> {path}"),
            format!("echo x | tee {path}"),
        ] {
            let v = judge(&command);
            assert_eq!(v.tier, Tier::Ask, "{command}: {}", v.reason);
        }
    }
    // No file is written: as before.
    for command in [
        "ls 2> /dev/null",
        "echo x > /dev/stderr",
        "echo x > /dev/tty",
    ] {
        assert_eq!(judge(command).tier, Tier::Allow, "{command}");
    }
    assert_eq!(judge("echo > /dev/tcp/192.0.2.1/22").tier, Tier::Ask);
}

/// A program that writes system configuration asks, as a redirect into
/// `/etc` does (upstream asks for these too); reading from there does
/// not.
#[test]
fn a_program_that_writes_system_configuration_asks() {
    use oscar_approval::{Policy, Tier};
    let tier = |command: &str| Policy::default().evaluate(command).tier;
    for command in [
        "echo '0 3 * * * root /srv/backup' | tee /etc/cron.d/backup",
        "echo x | tee -a /etc/hosts",
        "echo x | sudo tee /etc/hosts",
        "cp app.conf /etc/nginx/sites-enabled/app.conf",
        "install -m 644 app.conf /etc/app/app.conf",
        "cp -t /etc/app a.conf b.conf",
        "mv /etc/app/app.conf /tmp/old.conf",
        "sed -i 's/^PermitRootLogin yes/PermitRootLogin no/' /etc/ssh/sshd_config",
        "sed -i -e 's/a/b/' /etc/app/app.conf",
    ] {
        assert_eq!(tier(command), Tier::Confirm, "{command}");
    }
    for command in [
        "cp /etc/hosts hosts.copy",
        "sed -n '/etc/p' notes.txt",
        "sed 's/a/b/' /etc/app/app.conf",
        "tee notes.txt < /etc/hosts",
    ] {
        assert!(tier(command) < Tier::Confirm, "{command}");
    }
}
