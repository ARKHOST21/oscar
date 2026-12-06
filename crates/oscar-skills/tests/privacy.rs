//! What keeps a skill free of this machine's names, paths and keys.

use oscar_skills::privacy_issue_in;

#[test]
fn a_skill_never_carries_this_machines_hostname_but_a_host_named_oscar_is_no_word_to_ban() {
    let hermes = Some("hermes");
    assert_eq!(
        privacy_issue_in("rename hosts with care (e.g. hermes → oscar)", None, hermes).as_deref(),
        Some("contains the machine hostname")
    );
    // Whole words only.
    assert_eq!(privacy_issue_in("the hermeses of old", None, hermes), None);
    // A host named after Oscar: skills that name its commands are fine.
    let oscar = Some("oscar");
    assert_eq!(
        privacy_issue_in("run `oscar skills list` first", None, oscar),
        None
    );
    assert_eq!(
        privacy_issue_in("Oscar reads it", None, Some("Oscar")),
        None
    );
    assert_eq!(
        privacy_issue_in("the oscar-agent skill says so", None, Some("oscar-agent")),
        None
    );
    // A longer name is still this machine's.
    assert_eq!(
        privacy_issue_in("ssh oscar-prod first", None, Some("oscar-prod")).as_deref(),
        Some("contains the machine hostname")
    );
    // Home paths and credentials, whatever the host.
    assert_eq!(
        privacy_issue_in("see /home/yuri/notes", Some("/home/yuri"), None).as_deref(),
        Some("contains the absolute home path")
    );
    assert!(
        privacy_issue_in("token ghp_abcdefghijklmnopqrstuvwx", None, None)
            .is_some_and(|i| i.starts_with("contains what looks like a credential"))
    );
    assert_eq!(
        privacy_issue_in("plain advice", Some("/home/yuri"), hermes),
        None
    );
}

#[test]
fn a_home_path_counts_as_a_path_of_its_own_not_inside_another() {
    let root = Some("/root");
    for named in [
        "cd /root",
        "see `/root/notes.md`",
        "HOME=/root",
        "PATH=/usr/bin:/root/bin",
        "echo x >/root/log",
        "make 2>/root/err",
        "open file:///root/x",
        "the files in /root.",
        "(/root/x)",
        "<code>/root/x</code>",
        "cd ${HOME:-/root}",
    ] {
        assert_eq!(
            privacy_issue_in(named, root, None).as_deref(),
            Some("contains the absolute home path"),
            "{named}"
        );
    }
    for other in [
        "the config under `/proc/<pid>/root/etc/`",
        "readlink /proc/1/root",
        "mount it at /mnt/root",
        "a folder ~/root or $HOME/root",
        "the /rootfs image",
        "the CA in /root-ca.pem",
        "an old /root.old copy",
        "see https://example.com/root",
    ] {
        assert_eq!(privacy_issue_in(other, root, None), None, "{other}");
    }
    // The same for a path into a user's home, and a home given with a slash.
    let sam = Some("/home/sam/");
    assert_eq!(
        privacy_issue_in("see /home/sam", sam, None).as_deref(),
        Some("contains the absolute home path")
    );
    assert_eq!(
        privacy_issue_in("restore /srv/backup/home/sam", sam, None),
        None
    );
    assert_eq!(privacy_issue_in("/home/samuel", sam, None), None);
    assert_eq!(
        privacy_issue_in("see /Users/sam/x", sam, None).as_deref(),
        Some("contains an absolute path into a user's home")
    );
}
