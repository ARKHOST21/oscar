//! A key to sign in with says nothing about where a line stands.
//!
//! Where a line goes into a folder the shell works out (`cd "$(mktemp
//! -d)"`, `. ./env.sh; cd $D`), it may stand in any folder the line
//! names. The files an `ssh` is told to use by an option are files, and
//! are none of those: `ssh -i ~/.ssh/key` behind such a `cd` had what
//! the line wrote refused as written to `~/.ssh/key/out.txt`.
//!
//! Every path and host is a made-up one.

use oscar_approval::{PathGuard, Policy, Tier};

/// What `command` gets, from a project in the home of `yuri`.
fn tier(command: &str) -> (Tier, String) {
    let verdict = Policy::default()
        .with_guard(PathGuard::for_home("/home/yuri").with_workspace("/home/yuri/project"))
        .evaluate(command);
    (verdict.tier, verdict.reason)
}

#[track_caller]
fn all(rows: &[&str], expected: Tier) {
    let wrong: Vec<String> = rows
        .iter()
        .filter_map(|command| {
            let (got, reason) = tier(command);
            (got != expected).then(|| format!("{command:?}: {got:?} ({reason})"))
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "expected {expected:?}:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn a_key_an_ssh_uses_is_no_folder_the_line_stands_in() {
    all(
        &[
            ". /srv/env.sh; D=/srv/rel; cd $D; echo a > out.txt; ssh -i /home/yuri/.ssh/deploy root@host ls",
            "D=/srv/rel; cd $D; echo a > out.txt; . /srv/env.sh; ssh -i /home/yuri/.ssh/deploy root@host ls",
            "T=$(mktemp -d); cd $T; echo a > out.txt; ssh -i /home/yuri/.ssh/deploy root@host ls",
            "T=$(mktemp -d); cd \"$T\"; echo a > out.txt; ssh -o BatchMode=yes -o UserKnownHostsFile=/home/yuri/.ssh/hosts_x -i ~/.ssh/deploy root@host ls",
            "T=$(mktemp -d); cd \"$T\"; echo a > out.txt; scp -q -i ~/.ssh/deploy out.txt root@host:/srv/",
            "T=$(mktemp -d); cd \"$T\"; echo a > out.txt; scp -p -i ~/.ssh/deploy out.txt root@host:/srv/",
            "T=$(mktemp -d); cd \"$T\"; echo a > out.txt; rsync -a -e \"ssh -i ~/.ssh/deploy\" out.txt root@host:/srv/",
            "T=$(mktemp -d); cd $T; ssh -oIdentityFile=~/.ssh/deploy root@host ls > out.txt",
            "T=$(mktemp -d); cd $T; x=$(ssh -i ~/.ssh/deploy root@host ls); echo \"$x\" > out.txt",
        ],
        Tier::Ask,
    );
}

#[test]
fn also_where_the_options_or_the_key_are_kept_in_a_variable() {
    all(
        &[
            "K=\"-i /home/yuri/.ssh/deploy -o BatchMode=yes -o UserKnownHostsFile=/home/yuri/.ssh/hosts_x\"; T=$(mktemp -d); cd $T; echo a > out.txt; ssh $K root@host ls",
            "K=\"-o BatchMode=yes -i /home/yuri/.ssh/deploy\"; T=$(mktemp -d); cd $T; echo a > out.txt; ssh $K root@host ls",
            "KEY=/home/yuri/.ssh/deploy; T=$(mktemp -d); cd $T; echo a > out.txt; ssh -i $KEY root@host ls",
            "KEY=~/.ssh/deploy; T=$(mktemp -d); cd $T; echo a > out.txt; ssh -i \"${KEY}\" root@host ls",
            "D=/srv/rel; mkdir -p $D; cd $D\ncat > env.sh <<'EOF'\nS=\"ssh -i /home/yuri/.ssh/deploy -o UserKnownHostsFile=/home/yuri/.ssh/hosts_x root@host\"\nEOF\n. ./env.sh\ncat > setup.txt <<'EOF'\nx\nEOF",
            "set -e; cd /srv/w; . ./env.sh; run it\ncp -n $R/a.zip /srv/builds/; (cd $R; sha256sum a.zip > SUMS.sha256)\nK=\"-i /home/yuri/.ssh/deploy -o BatchMode=yes -o UserKnownHostsFile=/home/yuri/.ssh/hosts_x\"; H=root@host",
        ],
        Tier::Ask,
    );
}

/// The same folder named any other way still counts, with an `ssh -i` in
/// the line as well.
#[test]
fn a_folder_of_keys_named_otherwise_still_counts() {
    all(
        &[
            "K=/home/yuri/.ssh; cd $K; echo a > authorized_keys",
            ". /srv/env.sh; cd $K; echo a > out.txt; ls /home/yuri/.ssh",
            ". /srv/env.sh; cd $K; echo a > authorized_keys; ssh -i ~/.ssh/deploy root@host; ls ~/.ssh",
            "D=$(dirname ~/.ssh/deploy); cd $D; echo a > authorized_keys; ssh -i ~/.ssh/deploy root@host",
            "K=~/.ssh/deploy; D=$(dirname $K); cd $D; echo a > authorized_keys; ssh -i $K root@host",
            "D=$(echo ~/.ssh); cd $D; echo a > out; ssh -i ~/.ssh/deploy root@host",
            "T=$(mktemp -d); T=~/.ssh; cd $T; echo a > out; ssh -i ~/.ssh/deploy root@host",
            "T=$(mktemp -d); cd $T; echo a > ~/.ssh/authorized_keys; ssh -i ~/.ssh/deploy root@host",
            "read d <<< ~/.ssh; cd $d; echo a > out; ssh -i ~/.ssh/deploy root@host",
            "d=~/.ssh; ssh -i ~/.ssh/deploy host; eval \"cd $d\"; echo a > out",
        ],
        Tier::Deny,
    );
}

/// `-i` means a key to `ssh`, `scp` and `sftp` alone, and only up to the
/// end of their options.
#[test]
fn the_same_letter_of_another_program_is_no_key() {
    all(
        &[
            ". ./x; cd $D; echo a > out; ls -i ~/.ssh",
            ". ./x; cd $D; echo a > out; ssh root@host true; ls -i ~/.ssh",
            ". ./x; cd $D; echo a > out; ssh -i ~/.ssh/deploy root@host; ls -i ~/.ssh",
            ". ./x; cd $D; echo a > out; ssh -i ~/.ssh/deploy;ls -i ~/.ssh",
            ". ./x; cd $D; echo a > out; ssh -V\nls -i ~/.ssh",
            ". ./x; cd $D; echo a > out; scp -i ~/.ssh/deploy ~/.ssh/config root@host:",
        ],
        Tier::Deny,
    );
}

/// `${key%/*}` is the folder the file `$key` lies in.
#[test]
fn the_folder_a_file_lies_in_is_worked_out() {
    all(
        &[
            "K=~/.ssh/deploy; cd ${K%/*}; echo a > out",
            "K=/home/yuri/.ssh/deploy; cd \"${K%/*}\" && echo a > authorized_keys",
            "K=~/.ssh/deploy; cd ${K%/*}; echo a > out; ssh -i $K root@host",
            "K=~/.ssh/deploy; D=${K%/*}; cd $D; echo a > out",
        ],
        Tier::Deny,
    );
    all(
        &[
            "F=/srv/rel/a.zip; cd ${F%/*}; echo a > out.txt; ssh -i ~/.ssh/deploy root@host ls",
            "F=/srv/rel/a.zip; cd \"${F%/*}\" && sha256sum a.zip > SUMS",
            "F=a.zip; cd ${F%/*}; echo a > out.txt",
        ],
        Tier::Ask,
    );
}

/// `${key##*/}` is the name of the file `$key`: a key is found by it in
/// its folder.
#[test]
fn a_key_is_found_by_its_name_without_its_folder() {
    all(
        &[
            "K=~/.ssh/id_rsa; cd ~/.ssh; cat ${K##*/}",
            "K=/srv/id_rsa; cat ~/.ssh/${K##*/}",
        ],
        Tier::Confirm,
    );
    // What is written or deleted by that name is judged by the whole
    // value: the folder the line stands in may be that of the key.
    all(
        &[
            "K=~/.ssh/deploy; cd ~/.ssh; echo a > ${K##*/}",
            "K=/srv/authorized_keys; cd ~/.ssh; echo a >> ${K##*/}",
            "K=~/.ssh/authorized_keys; cd \"$(dirname $K)\"; echo a >> ${K##*/}",
            "K=~/.ssh/authorized_keys; cd ${K%/auth*}; echo a > ${K##*/}",
            "K=/etc/sudoers; cd $(dirname $K); echo a >> ${K##*/}",
            "D=/etc; cd /; rm -rf ${D##*/}",
        ],
        Tier::Deny,
    );
}
