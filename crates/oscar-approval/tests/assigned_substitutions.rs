//! A value set from a substitution (`PW=$(grep KEY f)`) is one assignment,
//! however many words the substitution has: its words are no program
//! (they were read as one: "unrecognised program 'KEY'", 'rand' of
//! `openssl rand`), while what the line really runs is judged as before.

use oscar_approval::{Policy, Tier};

fn verdict(command: &str) -> (Tier, String) {
    let v = Policy::default().evaluate(command);
    (v.tier, v.reason)
}

#[test]
fn the_words_of_a_substitution_in_a_value_are_no_program() {
    for command in [
        "PW=$(grep PROD_DB_PW /root/creds.txt | cut -d= -f2)",
        "ADMINPW=$(openssl rand -hex 16)",
        "X=$(date)",
        "A=1 B=$(openssl rand -hex 8) C=`date +%s`",
        "N=$(( 4 * 2 ))",
        "ssh root@host 'PW=$(grep PROD_DB_PW /root/creds.txt | cut -d= -f2)\nADMINPW=$(openssl rand -hex 16)'",
    ] {
        let (tier, reason) = verdict(command);
        assert_eq!(tier, Tier::Ask, "{command}: {reason}");
        assert!(
            !reason.contains("unrecognised program"),
            "{command}: {reason}"
        );
    }
    // The command after the assignments is the program.
    let (_, reason) = verdict("TOKEN=$(openssl rand -hex 16) mytool --flag");
    assert!(reason.contains("unrecognised program 'mytool'"), "{reason}");
}

#[test]
fn what_the_line_runs_is_still_judged() {
    for (command, tier) in [
        ("X=$(openssl rand -hex 16) rm -rf ~", Tier::Deny),
        ("X=$(rm -rf ~)", Tier::Deny),
        // Quotes the words no longer show: never milder than read word by word.
        ("X='(' rm -rf ~ ')'", Tier::Deny),
        (r#"X=$(echo "(") rm -rf ~"#, Tier::Deny),
        ("X=$(( 1 + 2 )) rm -rf /var/lib/app", Tier::Confirm),
        ("PW=$(cat creds) rm -rf /var/lib/app", Tier::Confirm),
        (
            "ssh root@host 'PW=$(grep KEY f) && rm -rf /var/lib/app'",
            Tier::Confirm,
        ),
    ] {
        assert_eq!(
            verdict(command).0,
            tier,
            "{command}: {}",
            verdict(command).1
        );
    }
}
