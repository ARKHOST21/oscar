//! Where a line stands, command by command, for the files it reads there.
//!
//! A relative path is read in the folder the line stands in, and a line
//! is followed there from its first command to its last, as the shell
//! runs it: `( … )` is a shell of its own, a `cd` that `&&` follows
//! leaves what is behind it in one folder, `cd ..` leads back up. Lines
//! that go through the folders of a project one after the other (`(cd
//! svc1 && make) && (cd svc2 && make) …`) once counted as standing in
//! every combination of those folders: slow at twelve, and then refused
//! as more folders than are followed.
//!
//! Both sides are here: such lines are asked about like any other
//! command, and quickly; and a key file read behind a `cd` is found as
//! before, also where the line may stand in more than one folder (a `cd`
//! that may have failed, one in a pipeline, one the line hides). Every
//! path is a made-up one.

use oscar_approval::{Gate, PathGuard, gate_with};
use serde_json::json;
use std::time::{Duration, Instant};

/// No line here may take longer than this in a debug build on a loaded
/// machine (a few thousandths of a second in a release build).
const PER_LINE: Duration = Duration::from_secs(3);

/// A guard that knows the workspace, as a running Oscar's does.
fn in_a_project() -> PathGuard {
    PathGuard::for_home("/home/yuri").with_workspace("/home/yuri/project")
}

/// One whose workspace is the home folder: a line that has not moved
/// stands where `.ssh` is a folder of keys.
fn in_the_home() -> PathGuard {
    PathGuard::for_home("/home/yuri").with_workspace("/home/yuri")
}

/// What the gate makes of a shell command, as the agent loop asks it.
#[derive(Debug, PartialEq, Eq)]
enum Got {
    Allowed,
    /// A person is asked, and an approval mode may answer for them.
    Asked,
    /// A person must answer, every time: refused where nobody can.
    Dangerous(String),
    Refused(String),
}

fn gate(guard: &PathGuard, command: &str) -> Got {
    match gate_with("bash", &json!({ "command": command }), true, guard) {
        Gate::Allow => Got::Allowed,
        Gate::Ask(prompt) if prompt.dangerous => Got::Dangerous(prompt.phrase),
        Gate::Ask(_) => Got::Asked,
        Gate::Deny(reason) => Got::Refused(reason.0),
    }
}

/// The verdict and how long it took: the shortest of up to three runs.
fn timed(guard: &PathGuard, command: &str) -> (Got, Duration) {
    let mut best = Duration::MAX;
    let mut runs = 0;
    loop {
        let start = Instant::now();
        let got = gate(guard, command);
        best = best.min(start.elapsed());
        runs += 1;
        if best <= PER_LINE || runs == 3 {
            return (got, best);
        }
    }
}

fn shown(command: &str) -> String {
    command
        .chars()
        .take(70)
        .collect::<String>()
        .replace('\n', "⏎")
}

/// Every one of `rows` is asked about, like any command that changes
/// something: not dangerous, not refused, and judged in time.
#[track_caller]
fn asked(guard: &PathGuard, rows: &[String]) {
    let mut wrong = Vec::new();
    for command in rows {
        let (got, took) = timed(guard, command);
        if got != Got::Asked {
            wrong.push(format!("{}: {got:?}, expected Asked", shown(command)));
        }
        if took > PER_LINE {
            wrong.push(format!("{}: judged in {took:?}", shown(command)));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// Every one of `rows` reads a key file: dangerous, with the reason
/// naming a read of a credential file, and judged in time.
#[track_caller]
fn read_a_key(guard: &PathGuard, rows: &[String]) {
    let mut wrong = Vec::new();
    for command in rows {
        let (got, took) = timed(guard, command);
        match &got {
            Got::Dangerous(why) if why.contains("reads a credential file") => {}
            _ => wrong.push(format!(
                "{}: {got:?}, expected a read of a credential file",
                shown(command)
            )),
        }
        if took > PER_LINE {
            wrong.push(format!("{}: judged in {took:?}", shown(command)));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

fn rows(rows: &[&str]) -> Vec<String> {
    rows.iter().map(|row| row.to_string()).collect()
}

/// `mkdir -p svc1 … && (cd svc1 && true) && … && touch done`: each folder
/// in a shell of its own.
fn each_in_its_own_shell(count: usize, between: &str, inside: &str) -> String {
    let names: Vec<String> = (1..=count).map(|i| format!("svc{i}")).collect();
    let visits: Vec<String> = names
        .iter()
        .map(|name| format!("(cd {name}{inside}true)"))
        .collect();
    format!(
        "mkdir -p {}{between}{}{between}touch done",
        names.join(" "),
        visits.join(between)
    )
}

/// `mkdir -p b1 … && cd b1 && true && cd .. && … && touch done`: into
/// each folder and back.
fn there_and_back(count: usize, between: &str) -> String {
    let names: Vec<String> = (1..=count).map(|i| format!("b{i}")).collect();
    let visits: Vec<String> = names
        .iter()
        .map(|name| format!("cd {name}{between}true{between}cd .."))
        .collect();
    format!(
        "mkdir -p {}{between}{}{between}touch done",
        names.join(" "),
        visits.join(between)
    )
}

#[test]
fn a_line_that_goes_through_the_folders_of_a_project_is_asked_about() {
    let guard = in_a_project();
    asked(
        &guard,
        &[
            // The two that were refused at twelve folders.
            each_in_its_own_shell(12, " && ", " && "),
            there_and_back(12, " && "),
            // Fifty of each, and four hundred.
            each_in_its_own_shell(50, " && ", " && "),
            there_and_back(50, " && "),
            each_in_its_own_shell(400, " && ", " && "),
            there_and_back(400, " && "),
            // Written with `;` and on lines of their own: a `cd` that may
            // have failed leaves the line in either folder, and the
            // folders of a project hold no key file wherever it stands.
            each_in_its_own_shell(12, "; ", " && "),
            each_in_its_own_shell(12, "\n", " && "),
            each_in_its_own_shell(12, " && ", "; "),
            each_in_its_own_shell(50, "\n", "; "),
            there_and_back(12, "; "),
            there_and_back(12, "\n"),
            there_and_back(30, "; "),
            there_and_back(30, "\n"),
            // The loops an agent writes.
            "for d in api web worker; do (cd $d && npm test); done".to_string(),
            "cd api && npm ci && npm test && cd ../web && npm ci && npm test && cd ../worker \
             && npm ci && npm test && cd .."
                .to_string(),
            "cd frontend\nnpm install\ncd ../backend\nnpm install\ncd ../shared\nnpm install\ncd .."
                .to_string(),
            (1..=20)
                .map(|i| format!("(cd packages/p{i} && npm run build 2>&1 | tail -3)"))
                .collect::<Vec<_>>()
                .join(" && "),
            (1..=20)
                .map(|i| format!("pushd crates/c{i} >/dev/null && cargo check && popd >/dev/null"))
                .collect::<Vec<_>>()
                .join(" && "),
            // What runs in the folders is the line's own business: a
            // program it works out, the lines of a here-document, a
            // function with no `cd` in it.
            (1..=20)
                .map(|i| format!("(cd svc{i} && \"$MAKE\" -j4)"))
                .collect::<Vec<_>>()
                .join(" && "),
            (1..=20)
                .map(|i| format!("(cd svc{i} && python3 - <<'EOF'\nprint({i})\nEOF\n)"))
                .collect::<Vec<_>>()
                .join(" && "),
            format!(
                "build() {{ make -j4; }}; {}",
                (1..=20)
                    .map(|i| format!("(cd svc{i} && build)"))
                    .collect::<Vec<_>>()
                    .join(" && ")
            ),
            format!(
                "source .venv/bin/activate && {}",
                (1..=20)
                    .map(|i| format!("(cd svc{i} && pytest -q)"))
                    .collect::<Vec<_>>()
                    .join(" && ")
            ),
            // With what they print sent somewhere: the `)` stands behind
            // the target of a redirect, or behind a quoted text with
            // parentheses of its own.
            (1..=50)
                .map(|i| format!("(cd svc{i} && make > build.log 2>&1)"))
                .collect::<Vec<_>>()
                .join(" && "),
            (1..=50)
                .map(|i| format!("(cd svc{i} && make &> build.log)"))
                .collect::<Vec<_>>()
                .join("; "),
            (1..=50)
                .map(|i| format!("(cd svc{i} && npm test 2>/dev/null)"))
                .collect::<Vec<_>>()
                .join("\n"),
            (1..=50)
                .map(|i| format!("(cd svc{i} && echo \"(built {i})\")"))
                .collect::<Vec<_>>()
                .join(" && "),
            (1..=50)
                .map(|i| format!("(cd svc{i} && echo \"{i})\" && make)"))
                .collect::<Vec<_>>()
                .join(" && "),
        ],
    );
}

#[test]
fn a_key_file_read_behind_a_cd_is_found() {
    let guard = in_a_project();
    let many = each_in_its_own_shell(50, " && ", " && ");
    let back = there_and_back(50, " && ");
    // The shells alone, with nothing written behind them.
    let shells = (1..=50)
        .map(|i| format!("(cd svc{i} && true)"))
        .collect::<Vec<_>>()
        .join(" && ");
    read_a_key(
        &guard,
        &[
            "(cd ~ && cat .ssh/id_ed25519)".to_string(),
            "cd ~/.aws && cat credentials".to_string(),
            "cd ~ && cd .ssh && cat id_ed25519".to_string(),
            "(cd svc1 && make) && cd ~/.ssh && cat id_rsa".to_string(),
            // Behind many harmless shells of their own, and in one of
            // them.
            format!("{many} && cd ~/.ssh && cat id_rsa"),
            format!("{many} && (cd ~/.ssh && cat id_rsa)"),
            format!("{many}; cd ~; cd .ssh; cat id_rsa"),
            format!("{many} && cd ~ && (cd .ssh && cat id_rsa)"),
            format!("(cd ~/.ssh && cat id_rsa) && {shells}"),
            shells.replace("(cd svc25 && true)", "(cd ~/.ssh && cat id_rsa)"),
            each_in_its_own_shell(50, " && ", " && ")
                .replace("(cd svc25 && true)", "(cd ~ && cat .aws/credentials)"),
            each_in_its_own_shell(50, " && ", " && ")
                .replace("(cd svc25 && true)", "(cd svc25 && cat ../../.ssh/id_rsa)"),
            // Behind many folders gone into and left again.
            format!("{back} && cd ~ && cd .ssh && cat id_rsa"),
            format!("{back} && cat ../.ssh/id_rsa"),
            there_and_back(50, " && ").replace("cd b25 && true", "cd ~/.ssh && cat id_rsa"),
            format!("{} && cat ../.ssh/id_rsa", there_and_back(30, "; ")),
            format!("{}\ncd ~/.ssh\ncat id_rsa", there_and_back(30, "\n")),
            // The same written other ways.
            "cd ~ &&\ncd .ssh &&\ncat id_rsa".to_string(),
            "cd ~\ncd .ssh\ncat id_rsa".to_string(),
            "(cd ~\ncd .ssh\ncat id_rsa)".to_string(),
            "cd ~ && { cd .ssh && cat id_rsa; }".to_string(),
            "{ cd ~; } && cd .ssh && cat id_rsa".to_string(),
            "if cd ~/.ssh; then cat id_rsa; fi".to_string(),
            "cd ~ && for key in id_rsa; do cd .ssh && cat $key; done".to_string(),
            "cd ~ && echo \")\" && cd .ssh && cat id_rsa".to_string(),
            "(cd ~ && echo \")\" && cd .ssh && cat id_rsa)".to_string(),
            "cd ~ && x=(a b) && cd .ssh && cat id_rsa".to_string(),
            "cd ~ &>/dev/null && cd .ssh 2>&1 && cat id_rsa".to_string(),
            "cd /; cd home; cd yuri; cd .ssh; cat id_rsa".to_string(),
            "pushd ~/.ssh && cd /tmp && popd && cat id_rsa".to_string(),
            "cd ~ && cd /tmp && cd - && cd .ssh && cat id_rsa".to_string(),
        ],
    );
}

/// A `cd` that may not have moved the shell that reads: the line stands
/// where the `cd` leads, or where it stood. Here it stood in the home
/// folder, where `.ssh` is the folder of keys.
#[test]
fn a_cd_that_may_not_have_run_leaves_the_line_in_either_folder() {
    let guard = in_the_home();
    read_a_key(
        &guard,
        &rows(&[
            // It may have failed, and the line goes on.
            "cd /nowhere; cd .ssh; cat id_rsa",
            "cd /tmp && true; cd .ssh && cat id_rsa",
            "cd /tmp || true && cd .ssh && cat id_rsa",
            "cd /tmp\ncd .ssh && cat id_rsa",
            // It is passed over, or its outcome is turned round.
            "true || cd /tmp && cd .ssh && cat id_rsa",
            "! cd /tmp && cd .ssh && cat id_rsa",
            // It moves another shell.
            "(cd /tmp) ; cd .ssh && cat id_rsa",
            "(cd /tmp && true) && cd .ssh && cat id_rsa",
            "cd /tmp && (cd ~) ; cd .ssh && cat id_rsa",
            "cd /tmp | true && cd .ssh && cat id_rsa",
            "true | cd /tmp && cd .ssh && cat id_rsa",
            "true |& cd /tmp && cd .ssh && cat id_rsa",
            "cd /tmp & cd .ssh && cat id_rsa",
            "coproc cd /tmp && cd .ssh && cat id_rsa",
            "x=$(cd /tmp && pwd) && cd .ssh && cat id_rsa",
            "bash <<EOF\ncd /tmp\nEOF\ncd .ssh && cat id_rsa",
            // It is no `cd` at all: the words of a test, of arithmetic,
            // of a list.
            "[[ a && cd /tmp && b ]] && cd .ssh && cat id_rsa",
            "[[ -n $x && cd /tmp ]] ; cd .ssh && cat id_rsa",
            "(( 1 && cd /tmp )) && cd .ssh && cat id_rsa",
            "(( 1 && cd /tmp && 2 )) ; cd .ssh && cat id_rsa",
            "echo $(( 1 && cd /tmp )) && cd .ssh && cat id_rsa",
            "echo $[ 1 && cd /tmp ] && cd .ssh && cat id_rsa",
            "f() [[ a && cd /tmp && b ]] && cd .ssh && cat id_rsa",
            "x=(cd /tmp) && cd .ssh && cat id_rsa",
            "x=(\ncd /tmp\n) && cd .ssh && cat id_rsa",
            // What closes what is not what the parentheses say.
            "(cd /tmp; case x in $y) cd ~ ;; esac; cd .ssh && cat id_rsa)",
            "( cd /tmp && cat <<EOF\n(\nEOF\n) ; cd .ssh && cat id_rsa",
            "(cd /tmp && bash <<EOF\n(\nEOF\n) ; cd .ssh && cat id_rsa",
            "cd /tmp && echo \"(\" ; cd .ssh && cat id_rsa",
            // The `)` stands behind the target of a redirect, and what
            // looks like arithmetic is two shells.
            "(cd /tmp && echo x &> /dev/null) && cd .ssh && cat id_rsa",
            "(cd /tmp && make &>> build.log) && cd .ssh && cat id_rsa",
            "(cd /tmp && ls > /dev/null) && cd .ssh && cat id_rsa",
            "(cd /tmp && ls 2>&1) && cd .ssh && cat id_rsa",
            "((cd /tmp); cd /var) ; cd .ssh && cat id_rsa",
            "((cd /tmp); cd /var) && (cd /srv && true) && cd .ssh && cat id_rsa",
            // `cd` is given another meaning, or the shell is moved by
            // what this does not read.
            "cd() { builtin cd \"$1\" || true; }; cd /nowhere && cd .ssh && cat id_rsa",
            "alias cd=true; cd /tmp && cd .ssh && cat id_rsa",
            "BASH_ALIASES[cd]=true; cd /tmp && builtin cd .ssh && cat id_rsa",
            "\\alias cd=true\ncd /tmp && builtin cd .ssh && cat id_rsa",
            "eval 'cd() { :; }'; cd /tmp && builtin cd .ssh && cat id_rsa",
            "f() { cd ~; }; cd /tmp && f && cd .ssh && cat id_rsa",
            "(f() { cd ~; }; cd /tmp && f && cd .ssh && cat id_rsa)",
            "f() { eval \"$1\"; }; cd /tmp && f 'cd ~' && cd .ssh && cat id_rsa",
            "cd /tmp && eval \"$x\" && cd .ssh && cat id_rsa",
            "cd /tmp && . ./lib.sh && cd .ssh && cat id_rsa",
            "source ./lib.sh; cd /tmp && back && cd .ssh && cat id_rsa",
            "cd /tmp && $go ~ && cd .ssh && cat id_rsa",
            "cd /tmp && \"$@\" && cd .ssh && cat id_rsa",
            "trap 'cd ~' DEBUG; cd /tmp && cd .ssh && cat id_rsa",
            "enable -n cd; cd /tmp && builtin cd .ssh && cat id_rsa",
            // It leads back to where the line stood.
            "cd /tmp && cd - && cd .ssh && cat id_rsa",
            "pushd /tmp && popd && cd .ssh && cat id_rsa",
            "pushd /tmp && pushd && cd .ssh && cat id_rsa",
            "cd /tmp && cd ~- && cd .ssh && cat id_rsa",
            // Its folder is one the shell works out.
            "cd /tmp; cd $X && cd .ssh && cat id_rsa; X=/var",
            "cd /tmp/$X && cd .ssh && cat id_rsa; X=../home/yuri",
            "HOME=/tmp; cd ~ && cd .ssh && cat id_rsa",
            "cd /tmp /var && cd .ssh && cat id_rsa",
        ]),
    );
}

/// `cd`s this did not take for one: behind the pattern of a `case` on the
/// line of the `case`, behind `builtin`, `command` and `time`, in the
/// text of an `eval`, and where `CDPATH` says the folder lies.
#[test]
fn a_cd_behind_another_word_is_one() {
    let guard = in_a_project();
    read_a_key(
        &guard,
        &rows(&[
            "case $1 in a) cat ~/.ssh/id_rsa;; esac",
            "case $1 in a) cd ~/.ssh; cat id_rsa;; esac",
            "case $1 in\na) cd ~/.ssh; cat id_rsa;;\nesac",
            "(cd ~; case $1 in a) cd .ssh && cat id_rsa;; esac)",
            "builtin cd ~/.ssh && cat id_rsa",
            "command cd ~/.ssh && cat id_rsa",
            "time cd ~/.ssh && cat id_rsa",
            "cd ~ && builtin cd .ssh && cat id_rsa",
            "function f { cd ~/.ssh; }; f; cat id_rsa",
            "cd ~ && f() { cd .ssh && cat id_rsa; } && f",
            "(f() { cd ~/.ssh; }; f; cat id_rsa)",
            "eval \"cd ~/.ssh\"; cat id_rsa",
            "eval cd ~/.ssh; cat id_rsa",
            "CDPATH=~ ; cd .ssh; cat id_rsa",
            "export CDPATH=$HOME && cd .ssh && cat id_rsa",
            "shopt -s cdable_vars; keys=~/.ssh; cd keys && cat id_rsa",
        ]),
    );
}

/// A variable set behind a parenthesis or one of the shell's own words is
/// set all the same: only one set at the start of a command was known, so
/// `{ K=~/.ssh; cat $K/id_rsa; }` read a key file without a question.
#[test]
fn a_variable_set_behind_the_shells_own_words_is_known() {
    let guard = in_a_project();
    read_a_key(
        &guard,
        &rows(&[
            "K=~/.ssh; cat $K/id_rsa",
            "(K=~/.ssh; cat $K/id_rsa)",
            "{ K=~/.ssh; cat $K/id_rsa; }",
            "if true; then K=~/.ssh; fi; cat $K/id_rsa",
            "for i in 1; do K=~/.ssh; done; cat \"$K/id_rsa\"",
            "f() { K=~/.ssh; cat \"$K/id_rsa\"; }; f",
            "(K=~/.ssh && cd $K && cat id_rsa)",
            "( export K=~/.aws; cat $K/credentials )",
            "case $1 in a) K=~/.ssh;; esac; cat $K/id_rsa",
            // Set there, and maybe not where the line uses it: `cd` with
            // nothing behind it goes home.
            "(K=src); cd $K && cat .ssh/id_rsa",
            "if false; then K=src; fi; cd $K && cat .ssh/id_rsa",
            "f() { K=src; }; cd \"${K}\" ; cat .aws/credentials",
            "(true; K=src); cd $K && cat .ssh/id_rsa",
            "(true; K=src; true) & { cd $K; }; cat .ssh/id_rsa",
            "if false; then true; K=src; fi; cd $K && cat .ssh/id_rsa",
            "while false; do K=src; done; cd $K; cat .ssh/id_rsa",
            "case $1 in a) true; K=src;; esac; cd $K && cat .ssh/id_rsa",
            "false && K=src; cd $K && cat .ssh/id_rsa",
            "true | K=src; cd $K && cat .ssh/id_rsa",
            // Set more than once: it leads to each folder it is set to.
            "K=src; make; K=~/.ssh; cd $K && cat id_rsa",
            "K=~/.ssh; cd $K && cat id_rsa; K=src",
            // Set only further on: not set yet where `cd` uses it.
            "cd $K && cat .ssh/id_rsa; K=src",
            "K=src cd $K; cat .ssh/id_rsa",
            "for k in 1 2; do cd $K && cat .aws/credentials; K=/tmp; done",
        ]),
    );
    asked(
        &guard,
        &rows(&[
            "K=src; cd $K && cat .npmrc",
            "export K=build && cd \"$K\" && make && cat .npmrc",
            "for d in api web; do (cd $d && cat .npmrc); done",
        ]),
    );
    // A folder of the project is what it was, behind them as in front.
    for (behind, plain) in [
        ("(K=src; cat $K/main.rs)", "K=src; cat $K/main.rs"),
        ("{ K=build; cd $K && make; }", "K=build; cd $K && make"),
        (
            "if true; then K=docs; fi; cat $K/index.md",
            "K=docs; cat $K/index.md",
        ),
    ] {
        assert_eq!(gate(&guard, behind), gate(&guard, plain), "{behind}");
    }
}

/// The other side: a line that goes elsewhere and reads a name of its own
/// there reads no key file. Each of these was taken for a read of one,
/// from the folders the line had stood in put together in every way.
#[test]
fn a_cd_that_moved_another_shell_reads_nothing_here() {
    asked(
        &in_a_project(),
        &rows(&[
            // The subshell went home; the line did not.
            "(cd ~ && ls) && cd .ssh && cat id_rsa",
            "(cd ~; true); cd .ssh; cat id_rsa",
            "(echo \"(\" ; cd ~) ; cd .ssh; cat id_rsa",
            // `cd ..` leads back to the project, not to its home.
            "cd src && make && cd .. && cat .npmrc",
        ]),
    );
    asked(
        &in_the_home(),
        &rows(&[
            // Had the `cd` failed, nothing behind it would have run.
            "cd /tmp && cd .ssh && cat id_rsa",
            "cd /srv/app && { cd .ssh && cat id_rsa; }",
            "cd project && cd .ssh && cat id_rsa",
            "(cd project && cd .ssh && cat id_rsa)",
            "pushd /tmp && cd .ssh && cat id_rsa",
        ]),
    );
}

/// A loop runs again from where its last turn left the line: what it
/// reads in the second turn it reads there. One turn was followed, so
/// `for k in 1 2; do cd .ssh && cat id_rsa; cd ~; done` read a key
/// without a question.
#[test]
fn a_loop_runs_again_from_where_it_left_the_line() {
    let guard = in_a_project();
    read_a_key(
        &guard,
        &rows(&[
            "for k in 1 2; do cd .ssh && cat id_rsa; cd ~; done",
            "for k in 1 2; do cd .ssh 2>/dev/null && cat id_rsa\ncd ~\ndone",
            "while true; do cd .aws && cat credentials && break; cd; done",
            "until cd .ssh && cat id_rsa; do cd \"$HOME\"; done",
            // Up one folder a turn: the home is the folder above the
            // project.
            "for k in 1 2 3; do cat .ssh/id_rsa; cd ..; done",
            "for k in 1 2 3; do cat .ssh/id_rsa 2>/dev/null; cd ..; done; true",
            // Found in one turn already.
            "for k in a b; do cat id_rsa; cd ~/.ssh; done",
            "while read name; do cat \"$name\"; cd ~/.ssh; done < names.txt",
        ]),
    );
    // The loops of a project are what they were.
    asked(
        &guard,
        &rows(&[
            "for d in api web worker; do cd $d && npm test && cd ..; done",
            "for k in 1 2 3; do cd build && make && cd ..; done",
            "for d in api web; do (cd $d && npm ci); done && cat .npmrc",
            "for d in a b c; do cd sub; make; done; cat notes.txt",
            "while read d; do cd \"$d\" && make; cd -; done < dirs.txt",
            "for k in 1 2 3 4 5 6 7 8; do cd deeper; done; cat .npmrc",
        ]),
    );
}

/// A name under a folder the shell works out may lie in a home when it
/// starts with a hidden one: `cd "$dir" && cd .ssh && cat id_rsa` read a
/// key without a question, where `cd "$dir" && cat .ssh/id_rsa` asked.
#[test]
fn a_folder_under_one_the_shell_works_out_is_followed() {
    let guard = in_a_project();
    read_a_key(
        &guard,
        &rows(&[
            "cd \"$dir\" && cat .ssh/id_rsa",
            "cd \"$dir\" && cd .ssh && cat id_rsa",
            "cd $dir; cd .ssh; cat id_rsa",
            "cd \"$dir\" && cd .config && cat gh/hosts.yml",
            "cd \"$dir\" && cd .config/gh && cat hosts.yml",
            "cd \"$dir\" && cd .ssh && cd .. && cd .aws && cat credentials",
            "cd \"$(dirname \"$0\")\" && cd .ssh && cat id_rsa",
        ]),
    );
    asked(
        &guard,
        &rows(&[
            "cd \"$dir\" && cd src && make",
            "cd \"$dir\" && cd src && cat id_rsa",
            "cd \"$dir\" && cd .github && cat workflows/ci.yml",
        ]),
    );
}
