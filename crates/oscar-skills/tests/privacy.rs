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
