//! Where a line stands when it deletes "all there is here": `cd ~ && rm
//! -rf *` is `rm -rf ~/*` and is refused (`policy_table.rs` has the forms
//! of that). This file holds the other side: a `cd` that does not move
//! the shell that runs the delete leaves the delete what it was, a
//! recursive delete a person is asked about.
//!
//! A `cd` moves one shell. A subshell, a substitution, a command of a
//! pipeline and a job in the background are shells of their own; the
//! lines of a here-document run wherever they are fed to; the body of a
//! function runs where it is called. Each row below was once refused as
//! a delete of the home folder (or of `/`) that it is not.

use oscar_approval::{PathGuard, Policy, Tier, Verdict};

fn judge(command: &str) -> Verdict {
    Policy::default()
        .with_guard(PathGuard::for_home("/home/yuri").with_workspace("/home/yuri/project"))
        .evaluate(command)
}

/// Every one of `rows` is dangerous and asked about, not refused.
#[track_caller]
fn asked(rows: &[&str]) {
    let wrong: Vec<String> = rows
        .iter()
        .filter_map(|command| {
            let got = judge(command);
            (got.tier != Tier::Confirm).then(|| {
                format!(
                    "{command:?}: {:?} ({}), expected Confirm",
                    got.tier, got.reason
                )
            })
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// Every one of `rows` is refused, and for where it runs.
#[track_caller]
fn refused(rows: &[&str]) {
    let wrong: Vec<String> = rows
        .iter()
        .filter_map(|command| {
            let got = judge(command);
            (got.tier != Tier::Deny || !got.reason.contains("the command runs after cd")).then(
                || {
                    format!(
                        "{command:?}: {:?} ({}), expected Deny",
                        got.tier, got.reason
                    )
                },
            )
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// `esac)`, `fi)` and `done)` end a compound command and the subshell
/// around it: they are no pattern of a `case`, and the `cd` in that
/// subshell is over where they stand.
#[test]
fn a_word_that_ends_a_compound_command_and_a_subshell_ends_both() {
    asked(&[
        "(cd ~ && case \"$1\" in start) ./run;; esac)\nrm -rf *",
        "out=$(cd ~ && case $1 in a) echo x;; esac); find . -delete",
        "(cd /; case $x in a) ls;; esac); rm -rf *",
        "(cd ~; if true; then ls; fi); rm -rf *",
        "(cd ~; for f in a b; do ls; done); rm -rf *",
        "(cd ~; { ls; }); rm -rf *",
        "(cd ~; case $x in a) ls;; b) pwd;; esac); find . -delete",
        "x=$(cd / && case $1 in (a) echo x;; esac); rm -rf *",
    ]);
    // Inside that subshell the line stands where its `cd` took it, also
    // behind the `case`, and in an arm of one.
    refused(&[
        "(cd ~; case $x in a) ls;; esac; rm -rf *)",
        "(cd ~ && case \"$1\" in start) ./run;; esac; rm -rf *)\necho done",
        "case $x in a) cd ~; rm -rf *;; esac",
        "case $x in a|b) cd ~; rm -rf *;; esac",
        "case $x in (a) cd ~; rm -rf *;; esac",
        "case $x in done) cd ~; rm -rf *;; esac",
        "cd ~; case $x in a) ls;; esac; rm -rf *",
        "cd ~; (case $x in a) ls;; esac); rm -rf *",
        "cd ~; x=$(case $1 in a) echo x;; esac); rm -rf *",
    ]);
    // A `cd` in an arm holds for that arm only.
    asked(&[
        "case $x in a) cd ~;; esac; rm -rf *",
        "case $x in a) cd ~;; b) rm -rf *;; esac",
    ]);
}

/// The lines of a here-document run wherever they are fed to: a `cd` in
/// them does not move the line, and where the line stands says nothing
/// of a delete in them.
#[test]
fn the_lines_of_a_here_document_stand_where_they_are_run() {
    asked(&[
        "ssh deploy@host <<'EOF'\ncd ~\nls\nEOF\nrm -rf *",
        "ssh deploy@host <<'EOF'\ncd /etc\nEOF\nrm -rf *",
        "docker exec -i app sh <<'EOF'\ncd /\nEOF\nfind . -type f -delete",
        "bash <<EOF\ncd ~\nEOF\nrm -rf *",
        "ssh host <<'EOF' && rm -rf *\ncd ~\nEOF",
        // The delete runs in the container, not in the home folder the
        // line stands in.
        "cd ~\ndocker exec -i app sh <<'EOF'\nrm -rf *\nEOF",
        "cd ~ && ssh host <<'EOF'\nfind . -delete\nEOF",
        // One document in the lines of another.
        "ssh host <<'EOF'\ncd ~\ndocker exec -i app sh <<'IN'\nrm -rf *\nIN\nEOF",
    ]);
    // The same delete with no `cd` anywhere is what it was.
    asked(&["docker exec -i app sh <<'EOF'\nrm -rf *\nEOF"]);
    // In its own lines a document stands where its own `cd` took it, and
    // the line stands where it stood, behind a document as in front of
    // it.
    refused(&[
        "bash <<'EOF'\ncd ~\nrm -rf *\nEOF",
        "ssh host <<'EOF'\ncd /\nfind . -delete\nEOF",
        "cd ~\ncat > notes.txt <<'EOF'\nsome text\nEOF\nrm -rf *",
        "cd ~\nssh host <<'EOF'\ncd /srv/app\nls\nEOF\nrm -rf *",
    ]);
}

/// A parenthesis inside quotes is a character: it opens and closes no
/// shell.
#[test]
fn a_parenthesis_in_quotes_opens_and_closes_nothing() {
    asked(&[
        "(echo \"1) start\"; cd ~; ls); rm -rf *",
        "cd /tmp/x; (cd ~; grep -E '(a|b' f); rm -rf *",
        "(cd /tmp/x; echo \")\"; cd ~); rm -rf *",
        "(cd ~; echo \\)); rm -rf *",
        "(cd ~; echo $'a)'); rm -rf *",
        "(cd ~; echo \"$(echo \")\")\"); find . -delete",
        "(cd ~; echo `echo ')'`); rm -rf *",
    ]);
    refused(&[
        "(cd ~; echo \"(\"; rm -rf *)",
        "cd ~; echo \")\"; rm -rf *",
        "cd ~ && echo \"cleaning (all)\" && rm -rf *",
        "cd ~; grep -E '(a|b)' f; rm -rf *",
        "cd ~; echo $(date); rm -rf *",
        "cd ~; echo $((1+2)); rm -rf *",
        "cd ~; echo ${x:-)}; rm -rf *",
        "cd ~; arr=(a b c); rm -rf *",
        "cd ~; [[ $x =~ ^(a|b)$ ]] && rm -rf *",
        "cd ~; f() { ls; }; rm -rf *",
    ]);
}

/// A command of a pipeline and a job in the background run in a shell of
/// their own.
#[test]
fn a_cd_in_a_pipeline_or_in_the_background_moves_no_line() {
    asked(&[
        "cd ~ | rm -rf *",
        "echo hi | cd ~; rm -rf *",
        "cd ~ & rm -rf *",
        "cd ~ |& cat; rm -rf *",
        "true && cd ~ | cat; rm -rf *",
        "{ cd ~; ls; } | cat; rm -rf *",
        "{ cd ~; ls; } & rm -rf *",
        "echo | { cd ~; ls; }; rm -rf *",
        "echo | while read x; do cd ~; done; rm -rf *",
        "(cd /tmp/x | cat; cd ~); rm -rf *",
        "cd ~ && ls & rm -rf *",
        "cd / | cat\nfind . -delete",
    ]);
    // In that shell, and behind `&&`, `||` and `;`, the line stands
    // where its `cd` took it; a redirect is no pipe and no `&`.
    refused(&[
        "cd ~ && rm -rf * &",
        "cd ~ && rm -rf * | cat",
        "cd ~ && yes | rm -rf *",
        "yes | (cd ~ && rm -rf *)",
        "echo | { cd ~; rm -rf *; }",
        "{ cd ~; ls; }; rm -rf *",
        "cd ~ 2>&1 && rm -rf *",
        "cd ~ &>/dev/null && rm -rf *",
        "cd ~ >/dev/null 2>&1; rm -rf *",
        "cd ~ || exit 1; rm -rf *",
        "sleep 1 & cd ~; rm -rf *",
        "cd ~; sleep 1 & rm -rf *",
        "cd ~; ls | wc -l; rm -rf *",
        "cd ~; { ls; } | cat; rm -rf *",
        "cd /tmp/x && (cd ~ && ls | wc -l && rm -rf *)",
    ]);
}

/// `pushd -n` moves nothing, and `~-`, `~+` and `~2` are folders the
/// shell keeps, not ones the line names.
#[test]
fn a_folder_the_shell_keeps_is_not_one_the_line_names() {
    asked(&[
        "pushd -n ~ && rm -rf *",
        "cd ~- && rm -rf *",
        "cd ~+ && rm -rf *",
        "cd ~-/x && rm -rf *",
        "cd ~2 && rm -rf *",
        "cd - && rm -rf *",
        "pushd +1 && rm -rf *",
        "pushd && rm -rf *",
        "popd && rm -rf *",
        "cd \"$dir\" && rm -rf *",
        "cd ~ && cd \"$dir\" && rm -rf *",
        "cd ~ && popd && rm -rf *",
    ]);
    refused(&[
        "pushd ~ && rm -rf *",
        "cd ~ && pushd -n /tmp/x && rm -rf *",
        "cd -P ~ && rm -rf *",
        "cd -- ~ && rm -rf *",
        "cd ~bob && rm -rf *",
        "cd ~/ && rm -rf *",
    ]);
}

/// The body of a function runs where the function is called, not where
/// it is written.
#[test]
fn the_body_of_a_function_stands_where_it_is_called() {
    asked(&[
        "cd ~; clean() { rm -rf *; }; cd /tmp/x; clean",
        "cd ~; clean() { rm -rf *; }",
        "cd ~; clean() { rm -rf *; }; (cd /tmp/x && clean)",
        "cd ~; function clean { find . -delete; }; cd /tmp/x && clean",
        "cd /; clean() ( rm -rf * ); cd /tmp/x; clean",
        // A function that moves by itself: where the line stands behind
        // a call of it is the function's to say.
        "go() { cd /tmp/x; }; cd ~; go; rm -rf *",
    ]);
    let called = [
        "cd ~; f() { rm -rf *; }; f",
        "clean() { rm -rf *; }; cd ~; clean",
        "clean() { rm -rf *; }; cd ~ && clean && echo done",
        "function clean { find . -delete; }; cd /; clean",
        "clean() { echo cleaning; rm -rf *; }; cd ~; clean",
        "cd ~; clean() { rm -rf *; }; cd /tmp/x; clean; cd ~; clean",
    ];
    refused(&called);
    for command in called {
        let got = judge(command);
        assert!(
            got.reason.contains("where the line calls"),
            "{command}: {}",
            got.reason
        );
    }
    // Behind the function the line stands where it stood.
    refused(&[
        "cd ~; f() { ls; }; rm -rf *",
        "cd ~; f() { ls; }; f; rm -rf *",
    ]);
}

/// `if`, a loop and `case` are branches wherever they start: behind
/// `{`, `(`, `!`, `then`, `do` and `else` as at the start of a command.
#[test]
fn a_branch_is_one_wherever_it_starts() {
    asked(&[
        "if [ -d x ]; then cd ~; fi; rm -rf *",
        "{ if [ -d x ]; then cd ~; fi; }; rm -rf *",
        "{ if [ -d x ]; then cd ~; fi; rm -rf *; }",
        "( if [ -d x ]; then cd ~; fi; rm -rf * )",
        "(if true; then cd ~; fi; rm -rf *)",
        "if a; then if b; then cd ~; fi; rm -rf *; fi",
        "if a; then :; else if b; then cd ~; fi; fi; rm -rf *",
        "while read d; do if [ -d \"$d\" ]; then cd ~; fi; done; rm -rf *",
        "for d in a b; do cd ~; done; rm -rf *",
        "{ for d in a b; do cd ~; done; }; rm -rf *",
        "{ case $x in a) cd ~;; esac; }; rm -rf *",
        "if a; then cd ~; else rm -rf *; fi",
        "if a; then cd ~; elif b; then rm -rf *; fi",
        "f() { if a; then cd ~; fi; }; rm -rf *",
    ]);
    refused(&[
        "if [ -d x ]; then cd ~; rm -rf *; fi",
        "{ if [ -d x ]; then cd ~; rm -rf *; fi; }",
        "if a; then if b; then cd ~; rm -rf *; fi; fi",
        "while true; do cd ~; rm -rf *; done",
        "{ cd ~; if a; then ls; fi; rm -rf *; }",
        "cd ~; if true; then ls; fi; rm -rf *",
        "cd ~; { if true; then ls; fi; }; rm -rf *",
        "cd ~; if a; then rm -rf *; fi",
        "! cd ~ || rm -rf *",
        "if cd ~; then rm -rf *; fi",
    ]);
}

/// What is refused says which folder, and what kind of folder it is.
#[test]
fn the_reason_names_the_folder_and_what_it_is() {
    for (command, says) in [
        (
            "cd / && find . -delete",
            "find deletes all there is in /, the filesystem root: the command runs after cd /",
        ),
        (
            "find / -delete",
            "find deletes all there is in /, the filesystem root",
        ),
        (
            "cd ~ && find . -delete",
            "find deletes all there is in ~, a home directory: the command runs after cd ~",
        ),
        (
            "cd /home/bob && find . -type f -delete",
            "find deletes all there is in /home/bob, a home directory",
        ),
        (
            "cd /home && find . -delete",
            "find deletes all there is in /home, a folder that holds home directories",
        ),
        (
            "cd ~ && find ./ -delete",
            "find deletes all there is in ~, a home directory",
        ),
        (
            "cd / && rm -rf .",
            "recursive delete of the filesystem root: the command runs after cd /",
        ),
        (
            "cd ~ && rm -rf ./*",
            "recursive delete of a home directory: the command runs after cd ~",
        ),
    ] {
        let got = judge(command);
        assert_eq!(got.tier, Tier::Deny, "{command}: {}", got.reason);
        assert!(got.reason.contains(says), "{command}: {}", got.reason);
        assert!(!got.reason.contains("/."), "{command}: {}", got.reason);
    }
}

/// What a person may allow for a session is still that: the plain
/// deletes in a folder that is no home, with the `cd` in front or
/// without.
#[test]
fn a_delete_in_another_folder_is_what_it_was() {
    for command in [
        "cd ~ && rm -rf projects/old",
        "cd ~/project && rm -rf build",
        "cd /tmp/x && rm -rf *",
        "rm -rf ../*",
        "cd ~ && cd /tmp/x && rm -rf *",
        "(cd ~; ls); rm -rf *",
        "cd build && rm -rf *",
        "cd ~ | rm -rf *",
        "pushd -n ~ && rm -rf *",
    ] {
        let got = judge(command);
        assert_eq!(got.tier, Tier::Confirm, "{command}: {}", got.reason);
        assert!(got.session, "{command}: not for a session ({})", got.reason);
    }
}
