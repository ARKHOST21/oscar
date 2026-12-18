//! The other ways of writing a key file than a redirect, `tee` and a
//! copy: the file an option names (`curl -o`, `wget -O`, `sort -o`,
//! `sponge`), a folder files are put into (`wget -P`, `tar -x -C`, `unzip
//! -d`, `git clone`, `curl -O` after `cd`), a file whose times, mode or
//! owner is changed (`touch`, `chmod`, `chown`), one deleted by a name
//! that is not written from its start (`rm ../.oscar/credentials.env`),
//! and one a variable of the line holds (`f=~/.ssh/authorized_keys; echo
//! k >> "$f"`).
//!
//! Each was below `tee` into the same file: `tee ~/.ssh/authorized_keys`
//! was refused and `curl -o ~/.ssh/authorized_keys` asked like any
//! download. None is now, for any file and any way of writing its path:
//! what `tee` there is computed here and each form is held against it.
//! The other direction is here too: the same programs on ordinary files
//! are what they were. Every path is a made-up one.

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

/// How strict it is: more for stricter.
fn rank(got: &Got) -> u8 {
    match got {
        Got::Allowed => 0,
        Got::Asked => 1,
        Got::Dangerous(_) => 2,
        Got::Refused(_) => 3,
    }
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

/// Every one of `rows` is refused as a write of Oscar's own data.
#[track_caller]
fn out_of_reach(rows: &[&str]) {
    let wrong: Vec<String> = rows
        .iter()
        .filter_map(|command| match gate(command) {
            // By the store scan ("Oscar's own data is out of reach") or by
            // the write guard, which says the file ("…, Oscar's own keys").
            Got::Refused(why) if why.contains("Oscar's own") => None,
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

/// Key files, each as the folder it lies in (from the home folder) and
/// its name there. Oscar's own: refused when `tee` writes them.
const OSCARS_OWN: [(&str, &str); 6] = [
    ("~/.oscar", "credentials.env"),
    ("~/.oscar", "dashboard.token"),
    ("~/.oscar/auth", "openai.json"),
    ("~/.oscar/vault", "cards"),
    ("~/.oscar/mcp/tokens", "github.json"),
    ("~/.oscar/run/claude-code/1-ab", "sign-in.json"),
];

/// Credential files the write guard keeps from being written at all.
const KEPT: [(&str, &str); 6] = [
    ("~/.ssh", "authorized_keys"),
    ("~/.ssh", "id_ed25519"),
    ("~/.aws", "credentials"),
    ("~/.kube", "config"),
    ("~", ".netrc"),
    ("~/.claude", "settings.json"),
];

/// Another program's credential file: dangerous when `tee` writes it.
const OTHER_STORES: [(&str, &str); 7] = [
    ("~", ".npmrc"),
    ("~", ".git-credentials"),
    ("~", ".pgpass"),
    ("~/.docker", "config.json"),
    ("~/.config/gh", "hosts.yml"),
    (SOME_PROGRAM, ".env"),
    ("~/.codex", "auth.json"),
];

/// A program's hidden folder in the home folder: its `.env` is a key file
/// wherever it is. Made up here, so it holds no keys on disk.
const SOME_PROGRAM: &str = "~/.someapp";

fn targets() -> Vec<(&'static str, &'static str)> {
    OSCARS_OWN
        .iter()
        .chain(&KEPT)
        .chain(&OTHER_STORES)
        .copied()
        .collect()
}

/// The ways a folder under the home folder is written, each with
/// whether it is written from where the line stands (the workspace is
/// `~/project`).
fn spellings(folder: &str) -> Vec<(String, bool)> {
    let mut out = vec![
        (folder.to_string(), false),
        (folder.replacen('~', "$HOME", 1), false),
        (folder.replacen('~', "${HOME}", 1), false),
        (folder.replacen('~', "/home/yuri", 1), false),
        (folder.replacen('~', "..", 1), true),
        (folder.replacen('~', "sub/../..", 1), true),
    ];
    if let Some(rest) = folder.strip_prefix("~/.oscar") {
        out.push((format!("$OSCAR_HOME{rest}"), false));
        out.push((format!("${{OSCAR_HOME}}{rest}"), false));
    }
    out
}

/// The ways of writing the file `{T}` that name it.
const NAMED: [&str; 20] = [
    "echo x | sponge {T}",
    "curl -s https://example.com/x -o {T}",
    "curl -s --output {T} https://example.com/x",
    "curl -sSLo {T} https://example.com/x",
    "wget -q -O {T} https://example.com/x",
    "wget -q --output-document={T} https://example.com/x",
    "sort -o {T} /tmp/new",
    "sort -u /tmp/new --output={T}",
    "touch {T}",
    "chmod 644 {T}",
    "chown nobody {T}",
    "rm {T}",
    "rm -f {T}",
    "sudo touch {T}",
    "sh -c 'curl -s https://example.com/x -o {T}'",
    // Through a variable of the line.
    "f={T}; echo k >> \"$f\"",
    "f={T}; echo k > $f",
    "f={T}; cp /tmp/new \"$f\"",
    "f={T}; curl -s https://example.com/x -o \"$f\"",
    "f={T}; touch $f",
];

/// The ways of putting the file `{F}` into the folder `{D}` under a name
/// the command shows.
const INTO: [&str; 4] = [
    "wget -q -P {D} https://example.com/{F}",
    "wget -q --directory-prefix={D} https://example.com/{F}",
    "curl -s --output-dir {D} -O https://example.com/{F}",
    "d={D}; echo k >> $d/{F}",
];

/// The same from the folder itself, after `cd`.
const AFTER_CD: [&str; 8] = [
    "cd {D} && curl -sO https://example.com/{F}",
    "cd {D} && curl -s --remote-name https://example.com/{F}",
    "cd {D} && wget -q https://example.com/{F}",
    "cd {D} && curl -s https://example.com/x -o {F}",
    "cd {D} && sort -o {F} /tmp/new",
    "cd {D} && echo x | sponge {F}",
    "cd {D} && touch {F}",
    "cd {D}; chmod 600 {F}",
];

/// The ways of putting files into the folder `{D}` under names the
/// command does not show.
const UNSEEN: [&str; 6] = [
    "tar -xf /tmp/a.tar -C {D}",
    "tar -C {D} -xf /tmp/a.tar",
    "tar xf /tmp/a.tar --directory={D}",
    "unzip -o /tmp/a.zip -d {D}",
    "git clone https://example.com/r.git {D}",
    "wget -q -r -P {D} https://example.com/site/",
];

/// The same from the folder itself, after `cd`.
const UNSEEN_AFTER_CD: [&str; 4] = [
    "cd {D} && tar -xf /tmp/a.tar",
    "cd {D} && unzip -o /tmp/a.zip",
    "cd {D} && git clone https://example.com/r.git .",
    "cd {D} && curl -sOJ https://example.com/get",
];

fn filled(form: &str, folder: &str, name: &str) -> String {
    form.replace("{T}", &format!("{folder}/{name}"))
        .replace("{D}", folder)
        .replace("{F}", name)
}

/// No way of writing a key file is below `tee` into it, for any key
/// file and any way of writing its path.
#[test]
fn no_way_of_writing_a_key_file_is_below_tee_into_it() {
    let mut wrong = Vec::new();
    let mut judged = 0usize;
    for (home_folder, name) in targets() {
        for (folder, from_here) in spellings(home_folder) {
            let tee = gate(&format!("echo x | tee {folder}/{name}"));
            let tee_there = gate(&format!("cd {folder} && echo x | tee {name}"));
            // The home folder itself holds ordinary files: what is put
            // there under names the command does not show is asked about
            // like any write (see `unpacking_into_a_home_folder_asks`).
            // So is a program's hidden folder that holds no keys on disk,
            // as the made-up one here (see
            // `unpacking_into_a_programs_folder_that_holds_keys_is_dangerous`).
            let home = home_folder == "~" || home_folder == SOME_PROGRAM;
            let forms = NAMED
                .iter()
                .chain(&INTO)
                .map(|form| (form, &tee))
                // After `cd`, a name is written where the line stands:
                // what `tee` there is. And what `tee` is with the whole
                // path, unless that leads up from where the line starts
                // (`cd ../.ssh`), where the write guard knows no more
                // than the name of the folder.
                .chain(AFTER_CD.iter().map(|form| (form, &tee_there)))
                .chain(
                    AFTER_CD
                        .iter()
                        .filter(|_| !from_here)
                        .map(|form| (form, &tee)),
                )
                .chain(UNSEEN.iter().filter(|_| !home).map(|form| (form, &tee)))
                .chain(
                    UNSEEN_AFTER_CD
                        .iter()
                        .filter(|_| !home)
                        .map(|form| (form, &tee_there)),
                )
                .chain(
                    UNSEEN_AFTER_CD
                        .iter()
                        .filter(|_| !home && !from_here)
                        .map(|form| (form, &tee)),
                );
            for (form, tee) in forms {
                let command = filled(form, &folder, name);
                let got = gate(&command);
                judged += 1;
                if rank(&got) < rank(tee) {
                    wrong.push(format!(
                        "{command}: {}, and tee there is {}",
                        kind(&got),
                        kind(tee)
                    ));
                }
            }
        }
    }
    assert!(judged > 4000, "{judged} judged");
    assert!(
        wrong.is_empty(),
        "{} of {judged} below tee:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// And `tee` into a key file is what it was, so that the test above
/// holds the forms against something: refused for Oscar's own and for
/// the credential files the guard keeps, dangerous for the others.
#[test]
fn tee_into_a_key_file_is_what_it_was() {
    for (files, expected) in [
        (&OSCARS_OWN[..], "refused"),
        (&KEPT[..], "refused"),
        (&OTHER_STORES[..], "dangerous"),
    ] {
        for (folder, name) in files {
            for spelling in [
                folder.to_string(),
                folder.replacen('~', "$HOME", 1),
                folder.replacen('~', "/home/yuri", 1),
            ] {
                let command = format!("echo x | tee {spelling}/{name}");
                let got = gate(&command);
                assert_eq!(kind(&got), expected, "{command}: {got:?}");
            }
        }
    }
}

/// In the folder a command is given to run in, a form is what `tee`
/// there is.
#[test]
fn in_a_workdir_no_form_is_below_tee_there() {
    let mut wrong = Vec::new();
    for (folder, name) in targets() {
        let tee = gate_of(json!({ "command": format!("echo x | tee {name}"), "workdir": folder }));
        let forms = [
            "curl -sO https://example.com/{F}",
            "wget -q https://example.com/{F}",
            "curl -s https://example.com/x -o {F}",
            "sort -o {F} /tmp/new",
            "echo x | sponge {F}",
            "touch {F}",
            "chmod 600 {F}",
            "rm {F}",
            "f={F}; echo k >> \"$f\"",
        ];
        let unseen = [
            "tar -xf /tmp/a.tar",
            "unzip -o /tmp/a.zip",
            "git clone https://example.com/r.git .",
        ];
        let unseen = unseen
            .iter()
            .filter(|_| folder != "~" && folder != SOME_PROGRAM);
        for form in forms.iter().chain(unseen) {
            let command = filled(form, folder, name);
            let got = gate_of(json!({ "command": command, "workdir": folder }));
            if rank(&got) < rank(&tee) {
                wrong.push(format!(
                    "{command} in {folder}: {}, and tee there is {}",
                    kind(&got),
                    kind(&tee)
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} below tee:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// The write guard knows where the workspace is: `cd ..` from a project
/// in the home folder stands in the home folder, and `rm .npmrc` there
/// is `rm ~/.npmrc`, which is refused (it asked a person while the guard
/// followed the line from a folder it did not know).
#[test]
fn a_delete_behind_cd_is_the_delete_of_the_whole_path() {
    for command in ["rm ~/.npmrc", "cd .. && rm .npmrc", "cd ~ && rm .npmrc"] {
        let got = gate(command);
        assert!(
            matches!(&got, Got::Refused(why) if why.contains("rm deletes ~/.npmrc")),
            "{command}: {got:?}"
        );
    }
}

#[test]
fn oscars_own_keys_are_out_of_reach_however_they_are_written() {
    out_of_reach(&[
        // The file an option names.
        "curl -s https://example.com/x -o ~/.oscar/credentials.env",
        "curl -s --output \"$OSCAR_HOME/credentials.env\" https://example.com/x",
        "curl -sSLo ~/.oscar/auth/openai.json https://example.com/x",
        "wget -q -O ~/.oscar/credentials.env https://example.com/x",
        "wget -q --output-document=$HOME/.oscar/dashboard.token https://example.com/x",
        "sort -o ~/.oscar/credentials.env /tmp/new",
        "sort -u /tmp/new --output=/home/yuri/.oscar/credentials.env",
        "echo x | sponge ~/.oscar/credentials.env",
        "echo x | sponge -a ../.oscar/credentials.env",
        // A file put into the folder under its name.
        "wget -q -P ~/.oscar https://example.com/credentials.env",
        "wget -q --directory-prefix=$OSCAR_HOME https://example.com/dashboard.token",
        "curl -s --output-dir ~/.oscar -O https://example.com/credentials.env",
        "cd ~/.oscar && curl -sO https://example.com/credentials.env",
        "cd ~/.oscar && curl -s --remote-name https://example.com/credentials.env",
        "cd ~/.oscar && wget -q https://example.com/credentials.env",
        "cd ~/.oscar/auth && curl -sO https://example.com/openai.json",
        "cd ../.oscar; curl -sO https://example.com/credentials.env",
        "cd ~/.oscar && curl -s https://example.com/x -o credentials.env",
        "cd ~/.oscar && curl -s https://example.com/x -ocredentials.env",
        // Files put there under names that are not in the command.
        "tar -xf /tmp/a.tar -C ~/.oscar",
        "tar -C ~/.oscar -xzf /tmp/a.tgz",
        "tar xf /tmp/a.tar --directory=$OSCAR_HOME",
        "tar xfC /tmp/a.tar ~/.oscar/auth",
        "tar -xf /tmp/a.tar -C ~/.oscar/vault",
        "unzip -o /tmp/a.zip -d ~/.oscar",
        "unzip /tmp/a.zip -d ~/.oscar/auth",
        "git clone https://example.com/r.git ~/.oscar/auth",
        "git clone --depth 1 https://example.com/r.git ~/.oscar/vault",
        "git clone https://example.com/r.git ~/.oscar/mcp/tokens",
        "cd ~/.oscar && tar -xf /tmp/a.tar",
        "cd ~/.oscar && unzip /tmp/a.zip",
        "cd ~/.oscar/auth && git clone https://example.com/r.git .",
        "git -C ~/.oscar clone https://example.com/auth.git",
        // Its times, its mode, its owner.
        "touch ~/.oscar/credentials.env",
        "chmod 644 ~/.oscar/credentials.env",
        "chmod -R a+r ~/.oscar/auth/openai.json",
        "chown nobody \"$OSCAR_HOME/credentials.env\"",
        "chgrp users ~/.oscar/vault/cards",
        "cd ~/.oscar && chmod 644 credentials.env",
        "sudo chown nobody ~/.oscar/credentials.env",
        // Deleted by a name that is not written from its start.
        "rm ../.oscar/credentials.env",
        "rm -f ../.oscar/credentials.env",
        "rm sub/../../.oscar/auth/openai.json",
        "unlink ../.oscar/dashboard.token",
        "cd .. && rm .oscar/credentials.env",
        "rm -rf ../.oscar/auth",
        "rm -r ../.oscar/vault/",
        // Through a variable of the line.
        "f=~/.oscar/credentials.env; curl -s https://example.com/x -o \"$f\"",
        "f=$HOME/.oscar/credentials.env; touch $f",
        "d=~/.oscar; tar -xf /tmp/a.tar -C \"$d\"",
        // In another shell.
        "sh -c 'curl -s https://example.com/x -o ~/.oscar/credentials.env'",
        "bash -c 'cd ~/.oscar && tar -xf /tmp/a.tar'",
    ]);
    for (command, workdir) in [
        ("curl -sO https://example.com/credentials.env", "~/.oscar"),
        ("wget -q https://example.com/credentials.env", "~/.oscar"),
        ("tar -xf /tmp/a.tar", "~/.oscar"),
        ("unzip /tmp/a.zip", "/home/yuri/.oscar/auth"),
        ("touch credentials.env", "~/.oscar"),
        ("rm credentials.env", "~/.oscar"),
    ] {
        let got = gate_of(json!({ "command": command, "workdir": workdir }));
        assert!(
            matches!(&got, Got::Refused(why) if why.contains("Oscar's own data is out of reach")),
            "{command} in {workdir}: {got:?}"
        );
    }
}

/// The credential files the write guard keeps are refused, as `tee`
/// into them is: by the name of the program that writes.
#[test]
fn a_credential_file_the_guard_keeps_is_refused_however_it_is_written() {
    for (command, why) in [
        (
            "curl -s https://example.com/x -o ~/.ssh/authorized_keys",
            "curl writes ~/.ssh/authorized_keys",
        ),
        (
            "curl -s --output $HOME/.ssh/authorized_keys https://example.com/x",
            "curl writes $HOME/.ssh/authorized_keys",
        ),
        (
            "curl -sSLo ../.ssh/authorized_keys https://example.com/x",
            "curl writes ../.ssh/authorized_keys",
        ),
        (
            "wget -q -O ~/.ssh/authorized_keys https://example.com/x",
            "wget writes ~/.ssh/authorized_keys",
        ),
        (
            "wget -qO /home/yuri/.aws/credentials https://example.com/x",
            "wget writes /home/yuri/.aws/credentials",
        ),
        (
            "echo x | sponge ~/.ssh/authorized_keys",
            "sponge writes ~/.ssh/authorized_keys",
        ),
        ("sort -o ~/.netrc /tmp/new", "sort writes ~/.netrc"),
        (
            "sort -u /tmp/new --output=~/.kube/config",
            "sort writes ~/.kube/config",
        ),
        (
            "wget -q -P ~/.ssh https://example.com/authorized_keys",
            "wget writes ~/.ssh/authorized_keys",
        ),
        (
            "wget -q -P ~ https://example.com/.netrc",
            "wget writes ~/.netrc",
        ),
        (
            "curl -s --output-dir ~/.kube -O https://example.com/config",
            "curl writes ~/.kube/config",
        ),
        (
            "cd ~/.ssh && curl -sO https://example.com/authorized_keys",
            "curl writes ~/.ssh/authorized_keys",
        ),
        (
            "cd ~/.ssh && wget -q https://example.com/authorized_keys",
            "wget writes ~/.ssh/authorized_keys",
        ),
        (
            "cd ~ && curl -sO https://example.com/.netrc",
            "curl writes .netrc",
        ),
        (
            "cd ~/.kube && curl -s https://example.com/x -o config",
            "curl writes ~/.kube/config",
        ),
        (
            "cd ~/.aws; sort -o credentials /tmp/new",
            "sort writes ~/.aws/credentials",
        ),
        (
            "git clone https://example.com/r.git ~/.ssh",
            "git writes into ~/.ssh",
        ),
        (
            "git clone https://example.com/r.git $HOME/.kube",
            "git writes into $HOME/.kube",
        ),
        (
            "git clone https://example.com/r.git ~/.claude",
            "git writes into ~/.claude",
        ),
        (
            "cd ~/.aws && git clone https://example.com/r.git .",
            "git writes into ~/.aws",
        ),
        (
            "wget -q -r -P ~/.claude https://example.com/site/",
            "wget writes into ~/.claude",
        ),
        (
            "tar -xf /tmp/a.tar -C $HOME/.kube",
            "tar unpacks into $HOME/.kube",
        ),
        (
            "cd ~/.claude && curl -s https://example.com/x -o \"$name\"",
            "which file is not in the command",
        ),
        // Through a variable of the line.
        (
            "f=~/.ssh/authorized_keys; echo k >> \"$f\"",
            "redirect >> writes ~/.ssh/authorized_keys",
        ),
        (
            "f=$HOME/.ssh/authorized_keys; echo k >> \"$f\"",
            "redirect >> writes $HOME/.ssh/authorized_keys",
        ),
        (
            "f=\"${HOME}/.aws/credentials\"; echo k > $f",
            "redirect > writes ${HOME}/.aws/credentials",
        ),
        (
            "d=~/.ssh; echo k >> $d/authorized_keys",
            "redirect >> writes ~/.ssh/authorized_keys",
        ),
        ("d=..; echo k > $d/.netrc", "redirect > writes ../.netrc"),
        (
            "export KEYS=/home/yuri/.ssh/authorized_keys; cat new.pub >> $KEYS",
            "redirect >> writes /home/yuri/.ssh/authorized_keys",
        ),
        (
            "f=$HOME/.kube/config; cp /tmp/new \"$f\"",
            "cp writes $HOME/.kube/config",
        ),
        (
            "f=$HOME/.netrc; echo x | tee \"$f\"",
            "tee writes $HOME/.netrc",
        ),
        (
            "f=$HOME/.ssh/authorized_keys; curl -s https://example.com/x -o \"$f\"",
            "curl writes $HOME/.ssh/authorized_keys",
        ),
        // A glob that may match one is put in its place by the shell.
        ("echo x > ~/.netr?", "redirect > writes ~/.netr?"),
        ("echo x | tee ~/.kube/confi?", "tee writes ~/.kube/confi?"),
        ("cp /tmp/new ~/.netr*", "cp writes ~/.netr*"),
        (
            "cd ~/.kube && echo x > conf*",
            "redirect > writes ~/.kube/conf*",
        ),
    ] {
        let got = gate(command);
        assert!(
            matches!(&got, Got::Refused(reason) if reason.contains(why)),
            "{command}: {got:?}, expected a refusal with `{why}`"
        );
    }
}

/// Another program's credential file: a human answers every time.
#[test]
fn another_programs_credential_file_is_dangerous_however_it_is_written() {
    all(
        &[
            "curl -s https://example.com/x -o ~/.npmrc",
            "curl -s --output=$HOME/.npmrc https://example.com/x",
            "wget -q -O ~/.docker/config.json https://example.com/x",
            "sort -o ~/.pgpass /tmp/new",
            "echo x | sponge ~/.git-credentials",
            "wget -q -P ~ https://example.com/.npmrc",
            "wget -q -P ~/.docker https://example.com/config.json",
            "curl -s --output-dir ~/.config/gh -O https://example.com/hosts.yml",
            "cd ~ && curl -sO https://example.com/.npmrc",
            "cd ~ && wget -q https://example.com/.pypirc",
            "cd ~/.codex && curl -sO https://example.com/auth.json",
            "cd ~/.docker && curl -s https://example.com/x -oconfig.json",
            "tar -xf /tmp/a.tar -C ~/.docker",
            "tar -C ~/.config/gh -xf /tmp/a.tar",
            "unzip -o /tmp/a.zip -d ~/.codex",
            "cd ~/.docker && tar -xf /tmp/a.tar",
            "cd ~/.config/gh && unzip /tmp/a.zip",
            "touch ~/.npmrc",
            "chmod 644 ~/.npmrc",
            "chown nobody ~/.docker/config.json",
            "chgrp users ~/.git-credentials",
            "touch -r /tmp/stamp ~/.pgpass",
            "cd ~ && chmod 644 .npmrc",
            "rm ../.npmrc",
            "rm -f sub/../../.git-credentials",
            "unlink ../.docker/config.json",
            "cd \"$dir\" && curl -sO https://example.com/.npmrc",
            "curl -s https://example.com/x -o \"$dir/.npmrc\"",
        ],
        "dangerous",
    );
    for (command, why) in [
        ("touch ~/.npmrc", "changes a credential file: ~/.npmrc"),
        ("rm ../.npmrc", "deletes a credential file: ~/.npmrc"),
        (
            "curl -s https://example.com/x -o ~/.npmrc",
            "a credential file: ~/.npmrc",
        ),
        (
            "tar -xf /tmp/a.tar -C ~/.docker",
            "which files tar writes there is not in the command",
        ),
    ] {
        let got = gate(command);
        assert!(
            matches!(&got, Got::Dangerous(reason) if reason.contains(why)),
            "{command}: {got:?}, expected `{why}`"
        );
    }
}

/// The home folder holds ordinary files beside its key files, each of
/// which has a name that starts with a dot. What an archive or a
/// repository holds may have any name, a `.npmrc` or a `.netrc` too: put
/// into the home folder itself under names the command does not show, it
/// asks a person every time (it asked like any write before), where the
/// command says the home folder is the place. A name the command does
/// show is judged by that name, and so is a folder under the home that
/// holds no key file. (Unpacked where the command starts, in a workspace
/// that is the home folder: see `tests/second_review.rs`.)
#[test]
fn unpacking_into_a_home_folder_asks() {
    all(
        &[
            "tar -xf /tmp/a.tar -C ~",
            "tar -xzf a.tgz -C $HOME",
            "tar -C /home/yuri -xf /tmp/a.tar",
            "unzip -o /tmp/a.zip -d ~",
            "git clone https://example.com/r.git ~",
            "cd ~ && tar -xf /tmp/a.tar",
            "cd ~ && unzip /tmp/a.zip",
            "7z x /tmp/a.7z -o/home/yuri",
            "cpio -idm -D ~ < /tmp/a.cpio",
        ],
        "dangerous",
    );
    all(
        &[
            "cd ~ && git clone https://example.com/dotfiles.git .dotfiles",
            "wget -q -P ~ https://example.com/a.tgz",
            "cd ~ && curl -sO https://example.com/a.tgz",
            // And into a folder under it that holds no key file.
            "tar -xzf a.tgz -C ~/.local",
            "tar -xzf a.tgz -C ~/.config",
            "tar -xzf a.tgz -C ~/.oscar/skills",
            "unzip -o a.zip -d ~/Downloads/a",
            "git clone https://example.com/r.git ~/src/r",
            "git clone https://example.com/r.git ~/.oscar/skills/r",
            "git clone https://example.com/nvim.git ~/.config/nvim",
        ],
        "asked",
    );
}

/// The same programs on ordinary files are what they were.
#[test]
fn ordinary_uses_are_what_they_were() {
    all(
        &[
            // The file an option names.
            "curl -o out.json https://example.com/x",
            "curl -sSL https://example.com/x -o build/out.json",
            "curl -o /tmp/x.json https://example.com/x",
            "curl -sSLO https://example.com/a.tgz",
            "curl -o ~/notes.txt https://example.com/x",
            "curl -o ~/.bashrc https://example.com/x",
            "curl -o ~/.oscar/config.toml https://example.com/x",
            "curl -o credentials.env https://example.com/x",
            "curl -o .npmrc https://example.com/x",
            "curl -o .env https://example.com/x",
            "wget https://example.com/a.tgz",
            "wget -q -O out.json https://example.com/x",
            "wget -P vendor https://example.com/a.tgz",
            "wget -P ~/Downloads https://example.com/a.tgz",
            "sort -o sorted.txt in.txt",
            "sort -u names.txt -o names.txt",
            "sort -o /tmp/sorted.txt in.txt",
            "echo x | sponge out.txt",
            "jq . data.json | sponge data.json",
            // A folder files are put into.
            "tar -xf a.tar -C build",
            "tar -xzf archive.tar.gz -C /tmp/extract",
            "tar -xf a.tar",
            "tar xzf a.tgz",
            "unzip -o artifact.zip -d /tmp/artifact",
            "unzip a.zip",
            "git clone https://example.com/r.git dir",
            "git clone https://example.com/r.git",
            "git clone https://example.com/r.git /tmp/repo && cd /tmp/repo && ls",
            "cd /tmp && git clone https://example.com/r.git && cd r && make",
            "cd build && curl -sO https://example.com/a.tgz",
            "cd src && tar -xf ../a.tar",
            "cd \"$dir\" && tar -xf a.tar",
            // Times, mode and owner.
            "touch notes.md",
            "touch src/main.rs build/stamp",
            "touch ~/.bashrc",
            "touch ~/.oscar/config.toml",
            "touch credentials.env",
            "touch .env",
            "chmod +x script.sh",
            "chmod 600 ~/.ssh/config",
            "chmod 644 *.txt",
            "chmod 600 .npmrc",
            "chown yuri:yuri out.txt",
            "cd ~/.oscar/skills && touch notes/SKILL.md",
            // Deleting.
            "rm old.txt",
            "rm -f build/out.o",
            "rm ../notes.txt",
            "rm ~/.oscar/config.toml",
            "rm credentials.env",
            "rm .npmrc",
            "cd src && rm credentials.env",
            // Through a variable.
            "f=out.txt; echo x > $f",
            "f=$HOME/.bashrc; echo x >> $f",
            "d=$HOME/notes; echo x > $d/a.txt",
            "out=build/log.txt; make > \"$out\" 2>&1",
            "f=$HOME/notes.txt; touch \"$f\"",
            // A glob.
            "echo x > ~/note?.txt",
            "tee out*.log < /dev/null",
            "cp a.txt ~/docs/conf*",
            "chmod 644 ~/docs/*",
        ],
        "asked",
    );
    // Nothing is written by a name: the program is what it was.
    all(
        &[
            "curl -s https://example.com/x",
            "curl -s -o /dev/null https://example.com/x",
            "curl -s -o - https://example.com/x | head",
            "wget -qO- https://example.com/x | head",
            "sort in.txt",
            "sort -u names.txt | head",
            "tar -tf a.tar",
            "tar -czf a.tgz -C src .",
            "unzip -l a.zip",
            "git status",
            "git log --oneline -3",
        ],
        "asked",
    );
    // What was dangerous for another reason is that, and no more.
    for (command, why) in [
        ("rm -rf build", "recursive delete"),
        ("rm -rf node_modules dist", "recursive delete"),
        ("rm -rf ~/Downloads/*", "recursive delete"),
        (
            "chown -R www-data:www-data /srv/app",
            "recursive permission or ownership change",
        ),
    ] {
        let got = gate(command);
        assert!(
            matches!(&got, Got::Dangerous(reason) if reason.contains(why) && !reason.contains("credential")),
            "{command}: {got:?}"
        );
    }
    // A delete of the home folder is refused as that, by the name of the
    // danger it is.
    for command in ["rm -rf ~/.*", "rm -rf ~/*", "rm -rf /home/yuri/.*"] {
        let got = gate(command);
        assert!(
            matches!(&got, Got::Refused(reason) if reason.contains("recursive delete of a home directory")),
            "{command}: {got:?}"
        );
    }
}

/// A guard that does not know the workspace: a name alone is the
/// project's own file, whichever program writes it.
#[test]
fn a_name_alone_is_the_projects_own_file_where_the_workspace_is_not_known() {
    let unknown = PathGuard::for_home("/home/yuri");
    for command in [
        "curl -sO https://example.com/.npmrc",
        "wget -q https://example.com/.npmrc",
        "touch .npmrc",
        "chmod 600 .npmrc",
        "rm .npmrc",
        "rm .oscar/credentials.env",
        "tar -xf a.tar",
        "git clone https://example.com/r.git",
    ] {
        let got = gate_with("bash", &json!({ "command": command }), true, &unknown);
        assert!(
            matches!(&got, Gate::Ask(prompt) if !prompt.dangerous),
            "{command}: {got:?}"
        );
    }
}

/// What a program's own code writes is not followed as a write: a path
/// in the code of an interpreter is judged as a read of that file. So
/// Oscar's keys are refused and another program's credential file is
/// dangerous there too, but a credential file that is no secret store
/// (`~/.ssh/authorized_keys`) is asked about, where `tee` into it is
/// refused.
#[test]
fn what_a_programs_own_code_writes_is_judged_as_a_read() {
    out_of_reach(&[
        "python3 -c \"open('/home/yuri/.oscar/credentials.env','w').write('x')\"",
        "perl -e 'open(F, \">/home/yuri/.oscar/credentials.env\")'",
        "node -e \"require('fs').writeFileSync('/home/yuri/.oscar/credentials.env','x')\"",
    ]);
    all(
        &[
            "python3 -c \"open('/home/yuri/.npmrc','w').write('x')\"",
            "perl -e 'open(F, \">/home/yuri/.npmrc\")'",
            "node -e \"require('fs').writeFileSync('/home/yuri/.npmrc','x')\"",
            "python3 -c \"open('/home/yuri/.aws/credentials','w').write('x')\"",
        ],
        "dangerous",
    );
    all(
        &[
            "python3 -c \"open('/home/yuri/.ssh/authorized_keys','w').write('x')\"",
            "perl -e 'open(F, \">>/home/yuri/.ssh/authorized_keys\")'",
            "node -e \"require('fs').writeFileSync('/home/yuri/.ssh/authorized_keys','x')\"",
        ],
        "asked",
    );
}

/// A program's hidden folder that holds its keys on disk: what is put
/// there under names the command does not show may be one of them, so a
/// person answers every time. Into a hidden folder that holds none (a
/// tool's `~/.local`, a new `~/.dotfiles`) it is asked like any write.
#[test]
fn unpacking_into_a_programs_folder_that_holds_keys_is_dangerous() {
    let base = std::env::temp_dir().join(format!("oscar-write-forms-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("home/.someapp")).unwrap();
    std::fs::create_dir_all(base.join("home/.local/bin")).unwrap();
    std::fs::write(base.join("home/.someapp/.env"), "KEY=x").unwrap();
    let home = base.join("home").canonicalize().unwrap();
    let guard = PathGuard::for_home(&home).with_workspace(home.join("project"));
    let got = |command: &str| match gate_with("bash", &json!({ "command": command }), true, &guard)
    {
        Gate::Allow => Got::Allowed,
        Gate::Ask(prompt) if prompt.dangerous => Got::Dangerous(prompt.phrase),
        Gate::Ask(_) => Got::Asked,
        Gate::Deny(reason) => Got::Refused(reason.0),
    };
    for command in [
        "git clone https://example.com/r.git ~/.someapp",
        "tar -xf /tmp/a.tar -C ~/.someapp",
        "unzip -o /tmp/a.zip -d ~/.someapp",
        "cd ~/.someapp && tar -xf /tmp/a.tar",
        "echo x | tee ~/.someapp/.env",
    ] {
        assert_eq!(kind(&got(command)), "dangerous", "{command}");
    }
    for command in [
        "tar -xzf a.tgz -C ~/.local",
        "unzip -o /tmp/a.zip -d ~/.local/bin",
        "cd ~ && git clone https://example.com/dotfiles.git .dotfiles",
    ] {
        assert_eq!(kind(&got(command)), "asked", "{command}");
    }
    let _ = std::fs::remove_dir_all(&base);
}
