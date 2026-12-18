//! Writing a secret store through the shell: Oscar's own key files and
//! sign-ins, another agent's keys, registry and database logins.
//!
//! `tee ~/.oscar/credentials.env` was refused, and `echo x >
//! ~/.oscar/credentials.env` was asked about like any redirect: so were
//! `cp new.env ~/.oscar/credentials.env` and `mv`. A redirect and a copy
//! now write a store when `tee` does: Oscar's own is out of reach, any
//! other is dangerous (a human answers every time). Both sides are here:
//! the ways of writing one, and the redirects that are what they were.
//! Every path is a made-up one.

use oscar_approval::{Gate, PathGuard, gate_with};
use serde_json::json;

fn guard() -> PathGuard {
    PathGuard::for_home("/home/yuri")
        .with_workspace("/home/yuri/project")
        .with_oscar_home("/home/yuri/.oscar")
}

/// What the gate makes of a shell command, as the agent loop asks it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Got {
    Allowed,
    /// A person is asked, and an approval mode may answer for them.
    Asked,
    /// A person must answer, every time: refused where nobody can.
    Dangerous(String),
    Refused(String),
}

fn gate_of(args: serde_json::Value) -> Got {
    match gate_with("bash", &args, true, &guard()) {
        Gate::Allow => Got::Allowed,
        Gate::Ask(prompt) if prompt.dangerous => Got::Dangerous(prompt.phrase),
        Gate::Ask(_) => Got::Asked,
        Gate::Deny(reason) => Got::Refused(reason.0),
    }
}

fn gate(command: &str) -> Got {
    gate_of(json!({ "command": command }))
}

/// The same without the words: which of the four it is.
fn kind(got: &Got) -> &'static str {
    match got {
        Got::Allowed => "allowed",
        Got::Asked => "asked",
        Got::Dangerous(_) => "dangerous",
        Got::Refused(_) => "refused",
    }
}

/// Every one of `rows` is refused as a write of Oscar's own data.
#[track_caller]
fn out_of_reach(rows: &[&str]) {
    let wrong: Vec<String> = rows
        .iter()
        .filter_map(|command| match gate(command) {
            Got::Refused(why) if why.contains("Oscar's own data is out of reach") => None,
            got => Some(format!("{command}: {got:?}, expected a refusal")),
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[track_caller]
fn all(rows: &[&str], expected: &str) {
    let wrong: Vec<String> = rows
        .iter()
        .filter_map(|command| {
            let got = gate(command);
            (kind(&got) != expected).then(|| format!("{command}: {got:?}, expected {expected}"))
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// Oscar's own stores: its keys, its sign-ins, its vault, what it hands
/// to Claude Code.
const OSCARS_OWN: [&str; 9] = [
    "~/.oscar/credentials.env",
    "$OSCAR_HOME/credentials.env",
    "/home/yuri/.oscar/credentials.env",
    "~/.oscar/auth/openai.json",
    "~/.oscar/vault/cards",
    "~/.oscar/dashboard.token",
    "~/.oscar/mcp/tokens/github.json",
    "~/.oscar/run/claude-code/1-ab/sign-in.json",
    "~/.oscar/run/claude-code/1-ab/mcp.json",
];

/// Credential files of other programs that are a store to read.
const OTHER_STORES: [&str; 8] = [
    "~/.someapp/.env",
    "~/.codex/auth.json",
    "~/.config/gh/hosts.yml",
    "~/.docker/config.json",
    "~/.npmrc",
    "~/.pgpass",
    "~/.git-credentials",
    "~/.pypirc",
];

#[test]
fn a_redirect_into_oscars_own_keys_is_refused() {
    out_of_reach(&[
        // The three that were asked about.
        "echo x > ~/.oscar/credentials.env",
        "echo x >> \"$OSCAR_HOME/credentials.env\"",
        "printf 'OPENAI_API_KEY=sk-x\\n' >> ~/.oscar/credentials.env",
        // Every way a redirect is written.
        "echo x >~/.oscar/credentials.env",
        "echo x >| ~/.oscar/credentials.env",
        "echo x &> ~/.oscar/credentials.env",
        "echo x &>> ~/.oscar/credentials.env",
        "echo x >& ~/.oscar/credentials.env",
        "echo x >&~/.oscar/credentials.env",
        "echo x 2> ~/.oscar/credentials.env",
        "echo x 2>> ~/.oscar/credentials.env",
        "echo x 1> ~/.oscar/credentials.env",
        "echo x <> ~/.oscar/credentials.env",
        "exec 3> ~/.oscar/credentials.env",
        "> ~/.oscar/credentials.env",
        ": > ~/.oscar/credentials.env",
        "cat new.env > ~/.oscar/credentials.env",
        "echo x > out.txt > ~/.oscar/credentials.env",
        "echo x 2>&1 > ~/.oscar/credentials.env",
        // Every way the file is written.
        "echo x > /home/yuri/.oscar/credentials.env",
        "echo x > $HOME/.oscar/credentials.env",
        "echo x > \"${HOME}/.oscar/credentials.env\"",
        "echo x > $OSCAR_HOME/credentials.env",
        "echo x > \"${OSCAR_HOME}/credentials.env\"",
        "echo x > ${OSCAR_HOME:-~/.oscar}/credentials.env",
        "echo x > \"${OSCAR_HOME:-$HOME/.oscar}/credentials.env\"",
        "echo x > ~/.oscar/./credentials.env",
        "echo x > ~/.oscar/skills/../credentials.env",
        "F=~/.oscar/credentials.env; echo x > $F",
        "F=~/.oscar/credentials.env; echo x > \"$F\"",
        "echo x > ~/.oscar/credentials.{env,bak}",
        // In another shell, and in one it starts.
        "sh -c 'echo x > ~/.oscar/credentials.env'",
        "bash -c \"echo x >> $OSCAR_HOME/credentials.env\"",
        "bash -lc 'cd ~/.oscar && echo x > credentials.env'",
        "(echo x > ~/.oscar/credentials.env)",
        "{ echo x; echo y; } > ~/.oscar/credentials.env",
        "if true; then echo x > ~/.oscar/credentials.env; fi",
        "for k in a b; do echo $k; done >> ~/.oscar/credentials.env",
        "eval 'echo x > ~/.oscar/credentials.env'",
        "echo \"$(echo x > ~/.oscar/credentials.env)\"",
        "true && echo x > ~/.oscar/credentials.env || true",
        "echo x | cat > ~/.oscar/credentials.env",
        // From the folder itself.
        "cd ~/.oscar && echo x > credentials.env",
        "cd ~/.oscar; echo x >> ./credentials.env",
        "(cd ~/.oscar && echo x > credentials.env)",
        "cd ~ && echo x > .oscar/credentials.env",
        "cd $OSCAR_HOME && echo x > credentials.env",
        "cd ~/.oscar/auth && echo x > ../credentials.env",
        "cd ~/.oscar/auth && echo '{}' > openai.json",
        // The other stores of Oscar's.
        "echo x > ~/.oscar/auth/openai.json",
        "echo x > ~/.oscar/vault/cards",
        "echo x > ~/.oscar/dashboard.token",
        "echo x > ~/.oscar/mcp/tokens/github.json",
    ]);
    // In the folder the command is given to run in.
    let got = gate_of(json!({ "command": "echo x > credentials.env", "workdir": "~/.oscar" }));
    assert!(
        matches!(&got, Got::Refused(why) if why.contains("Oscar's own data is out of reach")),
        "{got:?}"
    );
    let got =
        gate_of(json!({ "command": "echo x > auth/openai.json", "workdir": "/home/yuri/.oscar" }));
    assert!(
        matches!(&got, Got::Refused(why) if why.contains("Oscar's own data is out of reach")),
        "{got:?}"
    );
}

/// A redirect, `tee` and a copy that write the same file are the same
/// to the gate, whichever file it is.
#[test]
fn a_redirect_is_what_tee_and_a_copy_are() {
    let ways = |file: &str| {
        vec![
            format!("echo x > {file}"),
            format!("echo x >> {file}"),
            format!("echo x &> {file}"),
            format!("echo x >& {file}"),
            format!("echo x 2>> {file}"),
            format!("tee {file} < /dev/null"),
            format!("tee -a {file} < /dev/null"),
            format!("cp new {file}"),
            format!("cp -f new {file}"),
            format!("mv new {file}"),
            format!("install -m 600 new {file}"),
            format!("ln -sf /tmp/new {file}"),
            format!("dd if=new of={file}"),
            format!("sh -c 'echo x > {file}'"),
            format!("sh -c 'cp new {file}'"),
        ]
    };
    let mut wrong = Vec::new();
    let mut expect = |files: &[&str], expected: &str| {
        for file in files {
            for command in ways(file) {
                let got = gate(&command);
                // `dd` is dangerous whatever it writes.
                let expected = match (expected, command.starts_with("dd ")) {
                    ("asked", true) => "dangerous",
                    _ => expected,
                };
                if kind(&got) != expected {
                    wrong.push(format!("{command}: {got:?}, expected {expected}"));
                }
            }
        }
    };
    // Oscar's own: out of reach, in every approval mode.
    expect(&OSCARS_OWN, "refused");
    // Credential files the guard keeps from being written at all.
    expect(
        &[
            "~/.ssh/id_ed25519",
            "~/.ssh/authorized_keys",
            "~/.aws/credentials",
            "~/.netrc",
            "~/.kube/config",
            "~/.claude/.credentials.json",
            "~/.claude/settings.json",
        ],
        "refused",
    );
    // Another program's credential file: a human answers every time.
    expect(&OTHER_STORES, "dangerous");
    // Oscar's settings and its other files are no key file: asked about,
    // by a redirect as by `tee` and a copy.
    expect(
        &[
            "~/.oscar/config.toml",
            "$OSCAR_HOME/config.toml",
            "~/.oscar/mcp.json",
            "~/.oscar/skills/notes/SKILL.md",
            "~/.oscar/memory/MEMORY.md",
        ],
        "asked",
    );
    // An ordinary file.
    expect(
        &[
            "out.txt",
            "build/log.txt",
            "/tmp/out.txt",
            "~/notes.txt",
            ".env",
            ".npmrc",
        ],
        "asked",
    );
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn a_copy_into_oscars_home_under_the_name_of_a_key_file_is_refused() {
    out_of_reach(&[
        "cp credentials.env ~/.oscar/",
        "cp /tmp/x/credentials.env ~/.oscar",
        "mv credentials.env \"$OSCAR_HOME\"",
        "cp -t ~/.oscar credentials.env",
        "install -t ~/.oscar -m 600 credentials.env",
        "cp --target-directory=$OSCAR_HOME credentials.env",
        "cp openai.json ~/.oscar/auth/",
        "rsync new/credentials.env ~/.oscar/",
        "cd ~/.oscar && cp /tmp/new.env credentials.env",
        "cd ~/.oscar && mv /tmp/dashboard.token .",
    ]);
}

/// A name alone is written in the folder the line stands in when the
/// command runs: the one its last `cd` led to, or either where that may
/// have failed. A function and a loop run again behind the `cd`s that
/// follow them.
#[test]
fn a_name_is_written_where_the_line_stands() {
    out_of_reach(&[
        "cd ~/.oscar && echo x > credentials.env",
        "cd /tmp && cd ~/.oscar && echo x > credentials.env",
        "cd ~/.oscar && true && true && echo x >> credentials.env",
        "cd ~/.oscar; cd /nowhere; echo x > credentials.env",
        "cd ~/.oscar && cd /tmp && true; echo x > credentials.env",
        "cd ~/.oscar && cd /tmp || echo x > credentials.env",
        "cd ~/.oscar && (cd /tmp) && echo x > credentials.env",
        "cd ~/.oscar && echo x &> credentials.env",
        "cd ~/.oscar && echo x &>> credentials.env; cd /tmp",
        // The redirect of a `cd` itself is opened before it moves.
        "cd ~/.oscar && cd /tmp > credentials.env && true",
        "cd ~/.oscar && cd /tmp &> credentials.env && true",
        "cd ~/.oscar && cd /tmp &>> credentials.env && ls",
        "cd ~/.oscar && (cd /tmp; ls) > credentials.env",
        "cd ~/.oscar && (cd /tmp; ls) &> credentials.env && true",
        "cd ~/.oscar && { cd /tmp && ls; } &> credentials.env && true",
        // A redirect behind the `)` of a shell of its own is that
        // shell's, opened where the line stands outside it.
        "cd ~/.oscar && (cd auth && echo x) > credentials.env",
        "cd ~/.oscar && (cd auth && echo x) &> credentials.env",
        "cd ~/.oscar && (cd auth && echo x) >> credentials.env && true",
        "(cd ~/.oscar && > credentials.env echo x)",
        "(cd ~/.oscar && echo x &> credentials.env) && true",
        // A redirect with no command empties the file.
        "cd ~/.oscar && > credentials.env",
        "cd ~/.oscar && > credentials.env; ls",
        "cd ~/.oscar && > credentials.env && cd /tmp && ls",
        "cd ~/.oscar; cd /nowhere && true; >> credentials.env",
        "(cd ~/.oscar && > credentials.env); ls",
        "(cd ~/.oscar >/dev/null && > credentials.env) && cd /tmp && ls",
        "case $1 in a) (cd ~/.oscar && > credentials.env); ls;; esac",
        // A variable set in a shell of its own, or in a branch that did
        // not run, is not set: `cd` goes home.
        "(D=src); cd $D && cp /dev/null .oscar/credentials.env",
        "if false; then D=src; fi; cd $D && echo x > .oscar/credentials.env",
        "(true; D=src; true) & { cd $D; }; echo x > .oscar/credentials.env",
        // One set more than once leads to each folder it is set to.
        "D=src; make; D=~/.oscar; cd $D && echo x > credentials.env",
        "f() { echo x > credentials.env; }; cd ~/.oscar; f",
        "f() { cp /tmp/new.env credentials.env; }; cd ~/.oscar && f",
        "for i in 1 2; do echo x > credentials.env; cd ~/.oscar; done",
        "while read name; do cp /tmp/$name credentials.env; cd ~/.oscar; done",
        // A loop runs again from where its last turn left the line, and
        // a folder under one the shell works out may be Oscar's.
        "for i in 1 2; do cd .oscar 2>/dev/null && echo x > credentials.env; cd ~; done",
        "for i in 1 2; do (cd .oscar && cp /dev/null credentials.env); cd; done",
        "cd \"$dir\" && cd .oscar && echo x > credentials.env",
        "cd $unset; cd .oscar; cp /dev/null credentials.env",
        "cd ~/.oscar && bash <<EOF\necho x > credentials.env\nEOF\n",
        "cd ~/.oscar && sh -c 'echo x > credentials.env'",
        "cd ~/.oscar && cp /tmp/new.env credentials.env",
        "cd ~/.oscar; cd /nowhere; mv /tmp/new.env credentials.env",
        "cd ~/.oscar && dd if=/tmp/new.env of=credentials.env",
        "cd ~/.oscar && sudo cp /tmp/new.env credentials.env",
    ]);
    all(
        &[
            // The line has left the folder, or never went there.
            "cd ~/.oscar && cd ~/project && echo x > credentials.env",
            "cd ~/.oscar && cd .. && cd project && echo x > credentials.env",
            "(cd ~/.oscar && ls) && echo x > credentials.env",
            "(cd ~/.oscar; ls); echo x > credentials.env",
            "echo x > credentials.env; cd ~/.oscar",
            "echo x > credentials.env && cd ~/.oscar && ls",
            "> credentials.env; cd ~/.oscar",
            ": > credentials.env && cd ~/.oscar && ls",
            "cd ~/.oscar && cd ~/project && > credentials.env",
            "echo x &> credentials.env; cd ~/.oscar",
            "cd ~/.oscar | cat; echo x > auth.txt",
            "cd ~/.oscar && cd ~/project && cp /tmp/new.env credentials.env",
            "(cd ~/.oscar && ls) && cp /tmp/new.env credentials.env",
            "cp /tmp/new.env credentials.env; cd ~/.oscar",
            "cd ~/.npm && cd ~/project && echo x > .npmrc",
            "cd ~ && cd project && echo 'registry=https://registry.example' > .npmrc",
        ],
        "asked",
    );
}

/// A folder the shell works out may be the home: a name written there
/// that is a key file in a home is one, as it is when read (`cd "$dir" &&
/// cat .npmrc`). Where only the workspace is not known, a name is the
/// project's own file.
#[test]
fn a_name_written_in_a_folder_the_shell_works_out_may_be_in_a_home() {
    out_of_reach(&[
        "cd \"$dir\" && echo x > .oscar/credentials.env",
        "cd $dir && cp /dev/null .oscar/credentials.env",
        "cd $unset && echo x >> .oscar/credentials.env",
        "echo x > \"$dir/.oscar/credentials.env\"",
        "cp new.env $dir/.oscar/credentials.env",
        "(K=~/.oscar && cd $K && echo x > credentials.env)",
        "{ K=~/.oscar; echo x > $K/credentials.env; }",
    ]);
    // A redirect there is what `tee` and a read there are.
    for file in ["\"$dir/.npmrc\"", "$dir/.git-credentials"] {
        let (redirect, tee, read) = (
            gate(&format!("echo x > {file}")),
            gate(&format!("tee {file} < /dev/null")),
            gate(&format!("cat {file}")),
        );
        assert_eq!(kind(&redirect), "dangerous", "{file}: {redirect:?}");
        assert_eq!(kind(&tee), "dangerous", "{file}: {tee:?}");
        assert_eq!(kind(&read), "dangerous", "{file}: {read:?}");
    }
    for (written, read) in [
        (
            "cd \"$dir\" && echo x > .npmrc",
            "cd \"$dir\" && cat .npmrc",
        ),
        ("cd $dir; echo x >> .pgpass", "cd $dir; cat .pgpass"),
    ] {
        let (written, read) = (gate(written), gate(read));
        assert_eq!(kind(&written), "dangerous", "{written:?}");
        assert_eq!(kind(&read), "dangerous", "{read:?}");
    }
    all(
        &[
            "cd \"$dir\" && echo x > notes.txt",
            "cd \"$dir\" && echo x > credentials.env",
            "echo x > \"$dir/out.txt\"",
            "echo x > \"$dir/credentials.env\"",
        ],
        "asked",
    );
    // A guard that does not know the workspace: the project's own files.
    let unknown = PathGuard::for_home("/home/yuri");
    for command in [
        "echo 'registry=https://registry.example' > .npmrc",
        "echo x >> .pypirc",
        "cp ci/npmrc .npmrc",
        "echo x > .oscar/credentials.env",
        "echo KEY=1 > .env",
    ] {
        let got = gate_with("bash", &json!({ "command": command }), true, &unknown);
        assert!(
            matches!(&got, Gate::Ask(prompt) if !prompt.dangerous),
            "{command}: {got:?}"
        );
    }
}

#[test]
fn a_redirect_into_a_key_file_is_refused_however_the_ampersand_stands() {
    // `>&file` and `>& file` write both outputs to the file: they were
    // read as a descriptor and a word.
    for command in [
        "echo x >& ~/.ssh/authorized_keys",
        "echo x >&~/.ssh/authorized_keys",
        "echo x >& ~/.aws/credentials",
        "echo x >&/home/yuri/.netrc",
    ] {
        let got = gate(command);
        assert!(
            matches!(&got, Got::Refused(why) if why.contains("redirect > writes")),
            "{command}: {got:?}"
        );
    }
    // A descriptor is one: the command is what it is without it.
    for (with, without) in [
        ("ls x 2>&1", "ls x"),
        ("echo oops >&2", "echo oops"),
        ("echo oops 1>&2", "echo oops"),
        ("ls x 2>&-", "ls x"),
        ("ls x >/dev/null 2>&1", "ls x"),
        ("(ls x 2>&1)", "(ls x)"),
        ("(ls x 2>&1); ls", "(ls x); ls"),
        ("x=$(ls x 2>&1)", "x=$(ls x)"),
        ("x=`ls x 2>&1`", "x=`ls x`"),
        ("make 2>&1", "make"),
        ("make 2>&1 | tail -5", "make | tail -5"),
        ("cd ~/.ssh && (ls 2>&1)", "cd ~/.ssh && (ls)"),
    ] {
        let (got, plain) = (gate(with), gate(without));
        assert_eq!(kind(&got), kind(&plain), "{with}: {got:?}");
    }
    all(&["ls x 2>&1", "echo oops >&2", "ls x 2>&-"], "allowed");
    // Both outputs into an ordinary file: a file is written.
    all(
        &[
            "ls >& build.log",
            "ls >&build.log",
            "ls &> build.log",
            "ls >& /tmp/build.log",
        ],
        "asked",
    );
}

#[test]
fn ordinary_redirects_are_what_they_were() {
    // Nothing is written.
    all(
        &[
            "echo x > /dev/null",
            "echo x 2>/dev/null",
            "echo x &> /dev/null",
            "echo x >/dev/null 2>&1",
            "ls ~/.oscar > /dev/null",
            "ls ~/.oscar/auth 2>/dev/null",
        ],
        "allowed",
    );
    // A file is written: asked about, and not dangerous.
    all(
        &[
            // In the workspace.
            "echo x > out.txt",
            "echo x >> build/log.txt",
            "echo x > ./a/b.txt",
            "echo KEY=1 > .env",
            "echo KEY=1 >> .env.local",
            "echo 'registry=https://registry.example' > .npmrc",
            "echo x > credentials.env",
            "echo x > config.toml",
            "cd src && echo x > credentials.env",
            "make > build.log 2>&1",
            "cargo test 2> errors.txt",
            // Among the temporary files, and elsewhere outside it.
            "echo x > /tmp/out.txt",
            "echo x >> /tmp/build/log.txt",
            "echo KEY=1 > /tmp/demo/.env",
            "echo x > /tmp/credentials.env",
            "echo x > ~/notes.txt",
            "echo x >> ~/.bashrc",
            "echo x > /srv/app/credentials.env",
            // Oscar's files that are no key file.
            "printf 'k=v' > ~/.oscar/config.toml",
            "echo x >> ~/.oscar/memory/MEMORY.md",
            "echo x > ~/.oscar/credentials.env.example",
            "echo x > ~/.oscar/skills/credentials.env",
            "echo x > ~/.oscar-old/credentials.env",
            // A copy of an ordinary file.
            "cp a.txt b.txt",
            "cp credentials.env /tmp/",
            "mv build/out.txt ~/notes.txt",
            "cp config.toml ~/.oscar/config.toml",
        ],
        "asked",
    );
}

/// Reading is what it was: listing a store's folder is not reading it,
/// and reading Oscar's settings is no read of a key.
#[test]
fn reading_is_what_it_was() {
    all(
        &[
            "ls -la ~/.oscar",
            "cat ~/.oscar/config.toml",
            "stat ~/.oscar/credentials.env",
        ],
        "allowed",
    );
    all(
        &[
            "cat ~/.oscar/credentials.env",
            "cat ~/.oscar/credentials.env > /tmp/keys.txt",
            "cp ~/.oscar/credentials.env /tmp/",
        ],
        "refused",
    );
    all(&["cat ~/.npmrc", "cp ~/.npmrc /tmp/"], "dangerous");
}
