//! Mail that is sent, or deleted for good, asks a person: whichever
//! program does it and wherever it runs. Reading, listing, drafts, help and
//! what goes to the trash first do not. The rest of a command is judged as
//! it was.

use oscar_approval::rules::{Rules, apply};
use oscar_approval::session::person_only;
use oscar_approval::{Gate, Prompt, SessionAllows, gate, mail};
use serde_json::json;

fn gated(command: &str) -> Gate {
    gate("bash", &json!({"command": command}), true)
}

fn prompt(command: &str) -> Prompt {
    match gated(command) {
        Gate::Ask(mut prompt) => {
            prompt.workspace = Some("/ws".into());
            prompt
        }
        other => panic!("{command}: expected a prompt, got {other:?}"),
    }
}

fn asks(what: &str, commands: &[&str]) {
    for command in commands {
        let prompt = prompt(command);
        assert!(prompt.dangerous, "{command}");
        assert_eq!(
            prompt.phrase,
            format!("dangerous: {what} — a human must approve"),
            "{command}"
        );
        assert!(mail::only(&prompt), "{command}");
        assert!(!person_only(&prompt), "{command}: yolo runs it");
    }
}

fn no_mail(commands: &[&str]) {
    for command in commands {
        if let Gate::Ask(prompt) = gated(command) {
            assert!(!prompt.dangerous, "{command}: {}", prompt.phrase);
        }
    }
}

#[test]
fn sending_asks() {
    asks(
        "sending mail",
        &[
            "himalaya message send < draft.eml",
            "cat draft.eml | himalaya message send",
            "himalaya -a work message send < draft.eml",
            "himalaya --account work msg send \"$RAW\"",
            "himalaya template send < draft.txt",
            "himalaya message reply 42 --body hi --send",
            "himalaya smtp send < draft.eml",
            "himalaya gmail messages send < draft.eml",
            "himalaya jmap submission create X",
            "/usr/sbin/sendmail -t < draft.eml",
            "sendmail -oi -f me@example.com you@example.com < draft.eml",
            "exim -t < draft.eml",
            "exim4 you@example.com < draft.eml",
            "msmtp -a work you@example.com < draft.eml",
            "msmtp --account=work -t < draft.eml",
            "echo hi | mail -s Hello you@example.com",
            "mail -r me@example.com -s Hello you@example.com < body.txt",
            "mailx -vs Hello you@example.com < body.txt",
            "s-nail -A work -s Hello you@example.com < body.txt",
            "mail you@example.com < body.txt",
            "mutt -s Hello -a report.pdf -- you@example.com < body.txt",
            "neomutt you@example.com < body.txt",
            "mutt -H draft.eml < /dev/null",
            "swaks --to you@example.com --server mail.example.com",
            "curl --url smtps://mail.example.com --mail-from a@example.com --mail-rcpt b@example.com -T m.eml",
            "git send-email --to dev@example.com 0001.patch",
            "gws gmail +send --to a@example.com --subject Hi --body Hello",
            "gws gmail users messages send --json '{\"raw\": \"x\"}'",
            "gog gmail send --to a@example.com --subject Hi",
            "aws ses send-email --from a@example.com --to b@example.com",
            "aws --region eu-west-1 sesv2 send-email --cli-input-json file://m.json",
            "sendemail -f a@example.com -t b@example.com -u Hi -m Hello",
            "mpack -s Report report.pdf you@example.com",
            "python3 -c 'import smtplib; s=smtplib.SMTP(\"h\"); s.send_message(m)'",
            "python3 <<'EOF'\nimport smtplib\ns = smtplib.SMTP('h')\ns.sendmail(a, b, m)\nEOF",
            "mail root < body.txt",
            "mail $TO < body.txt",
            "php -r 'mail(\"you@example.com\", \"Hi\", \"Hello\");'",
            "python3 -c 'import os; os.system(\"mail -s Hi you@example.com\")'",
            "python3 -c 'import subprocess; subprocess.run([\"himalaya\", \"message\", \"send\"])'",
        ],
    );
}

#[test]
fn deleting_for_good_asks() {
    asks(
        "deleting mail for good",
        &[
            "doveadm expunge -u me@example.com mailbox INBOX all",
            "doveadm -v expunge -A mailbox Trash all",
            "doveadm mailbox delete -u me@example.com Old",
            "himalaya folder purge Old",
            "himalaya folder expunge INBOX",
            "himalaya imap expunge INBOX",
            "himalaya message delete -m Trash 12 13",
            "himalaya message delete --folder=Trash 12",
            "himalaya gmail messages delete X",
            "gws gmail users messages delete --params '{\"id\": \"X\"}'",
            "gws gmail users messages batchDelete --json '{}'",
            "postsuper -d ALL",
            "exim -Mrm 1abc-000-00",
            "curl imaps://mail.example.com/INBOX -X EXPUNGE",
            "python3 -c 'import imaplib; m=imaplib.IMAP4_SSL(\"h\"); m.expunge()'",
        ],
    );
}

#[test]
fn wherever_it_runs() {
    for (what, command) in [
        ("sending mail", "himalaya message send < /tmp/m.eml"),
        ("sending mail", "mail -s Hi you@example.com"),
        (
            "deleting mail for good",
            "doveadm expunge -u me mailbox INBOX all",
        ),
    ] {
        for line in [
            format!("ssh web1 '{command}'"),
            format!("ssh web1 'sudo -n bash -s' <<'E'\ncd /tmp\n{command}\nE"),
            format!("ssh web1 bash -s <<'E'\nsend() {{ {command}; }}\nsend\nE"),
            format!("S='ssh -o BatchMode=yes web1'; $S '{command}'"),
            format!("sudo {command}"),
            format!("timeout 30 {command}"),
            format!("bash -c '{command}'"),
            format!("docker exec box sh -c '{command}'"),
            format!("cd /tmp && {command}"),
            format!("for i in 1 2; do {command}; done"),
            format!("if true; then {command}; fi"),
            format!("out=$({command} 2>&1); echo \"$out\""),
        ] {
            let prompt = prompt(&line);
            assert!(prompt.dangerous, "{line}");
            assert!(prompt.phrase.contains(what), "{line}: {}", prompt.phrase);
            assert!(mail::only(&prompt), "{line}: {}", prompt.phrase);
        }
    }
    let both = prompt("docker exec box doveadm expunge -u me all; mail -s Done me@example.com < x");
    assert_eq!(
        both.phrase,
        "dangerous: sending mail; deleting mail for good — a human must approve"
    );
    assert!(mail::only(&both));
}

#[test]
fn what_sends_and_deletes_nothing_does_not_ask() {
    no_mail(&[
        "himalaya envelope list",
        "himalaya envelope list -a work from send",
        "himalaya message read 42",
        "himalaya message send --help",
        "himalaya message compose --to a@example.com --subject Hi --body Hello",
        "himalaya message add -m Drafts < draft.eml",
        "himalaya template save < draft.txt",
        "himalaya message delete 42",
        "himalaya message move 42 -m Archive",
        "himalaya flag add 42 seen",
        "doveadm search -u me mailbox INBOX all",
        "doveadm mailbox list -u me",
        "doveadm fetch -u me 'hdr.subject' all",
        "exim -bp",
        "exim -bt you@example.com",
        "exim -Mvh 1abc-000-00",
        "exim -qff",
        "sendmail -bv you@example.com",
        "sendmail -q",
        "msmtp --version",
        "msmtp --serverinfo --host=mail.example.com",
        "mail -f /var/mail/bob",
        "mail -u bob -H",
        "mail",
        "mail < commands.txt",
        "mutt -f =archive",
        "mutt -v",
        "swaks --to you@example.com --quit-after RCPT",
        "gws gmail users messages list --params '{\"q\": \"send\"}'",
        "gws gmail +send --to a@example.com --body x --dry-run",
        "gws gmail +triage",
        "aws ses get-send-quota",
        "git send-email --dry-run 0001.patch",
        "git log --grep mail",
        "postsuper -r ALL",
        "postqueue -p",
        "grep -rn 'mail -s' /etc",
        "command -v mail sendmail himalaya",
        "which mutt himalaya",
        "systemctl status exim4",
        "journalctl -u exim -n 50",
        "apt-get install swaks mutt",
        "ls /var/mail; cat /etc/exim4/exim4.conf.template",
        "git commit -m 'himalaya message send asks now'",
        "echo 'mail -s Hi you@example.com' > notes.txt",
        "cat > report.sh <<'E'\nmail -s Report you@example.com < r.txt\nE",
        "python3 -c 'import smtplib; print(smtplib.__file__)'",
        "python3 -c 'def mail(a): pass'",
        "php -r 'var_dump($user->mail(1), send_mail(2));'",
        "cat > zone.txt <<E\nmail    A   192.0.2.51\nmail goes to $(hostname)\nE",
        "python3 - <<'E'\nz = '''\nmail    A   192.0.2.51\n'''\nE",
        "openssl s_client -connect mail.example.com:993",
        "dig +short mx example.com",
    ]);
}

#[test]
fn another_danger_is_named_and_stays() {
    let line = prompt("rm -rf build && himalaya message send < m.eml");
    assert_eq!(
        line.phrase,
        "dangerous: recursive delete; sending mail — a human must approve"
    );
    assert!(!mail::only(&line));
    assert!(mail::without(&line).is_none());
    // In whichever order, and inside the same words.
    for command in [
        "himalaya message send < m.eml; rm -rf build",
        "ssh web1 'himalaya message send < m.eml; rm -rf build'",
        "mytool himalaya message send x rm -rf build",
    ] {
        assert!(!mail::only(&prompt(command)), "{command}");
    }
    // What is refused stays refused.
    assert!(matches!(
        gated("himalaya message send < m.eml; rm -rf /"),
        Gate::Deny(_)
    ));
}

#[test]
fn a_grant_for_the_session() {
    let send = prompt("himalaya message send < a.eml");
    let allows = SessionAllows::default();
    assert_eq!(allows.offer(&send).unwrap().covers, "sending mail");
    allows.remember(&prompt("rm -rf build"));
    let both = prompt("rm -rf build; mail -s Hi you@example.com < x");
    assert!(!allows.covers(&send));
    assert!(!allows.covers(&both), "a delete is no mail");
    assert_eq!(
        allows.offer(&both).unwrap().covers,
        "recursive delete and sending mail"
    );
    allows.remember(&send);
    assert!(allows.covers(&both));
    assert!(allows.covers(&prompt("ssh web1 'sendmail -t < b.eml'")));
    assert!(!allows.covers(&prompt("doveadm expunge -u me all")));
}

#[test]
fn a_rule_the_user_wrote_still_covers_it() {
    let rules = Rules::from_patterns(
        &["himalaya message send *".to_string()],
        &["mutt *".to_string()],
    )
    .0;
    let ruled = |command: &str| apply(gated(command), "bash", &json!({"command": command}), &rules);
    assert!(matches!(ruled("himalaya message send m.eml"), Gate::Allow));
    assert!(matches!(
        ruled("himalaya message send < m.eml"),
        Gate::Allow
    ));
    assert!(matches!(ruled("mail -s Hi you@example.com"), Gate::Ask(p) if p.dangerous));
    assert!(matches!(ruled("himalaya message send m.eml; rm -rf x"), Gate::Ask(p) if p.dangerous));
    assert!(matches!(ruled("mutt -s Hi you@example.com"), Gate::Deny(_)));
}

#[test]
fn where_nobody_can_be_asked_it_is_an_ordinary_command() {
    let send = prompt("mail -s Report you@example.com < r.txt");
    let routine = mail::without(&send).unwrap();
    assert!(!routine.dangerous);
    assert_eq!(routine.phrase, "shell command requires approval");
    assert_eq!(routine.detail, send.detail);
    let input = match gate(
        "process_manage",
        &json!({"action": "submit", "process_id": "p1", "data": "mail -s Hi you@example.com"}),
        true,
    ) {
        Gate::Ask(prompt) => prompt,
        other => panic!("{other:?}"),
    };
    assert!(input.dangerous && mail::only(&input), "{}", input.phrase);
    assert!(!mail::without(&input).unwrap().dangerous);
}

#[test]
fn a_port_check_is_no_unseen_program() {
    no_mail(&[
        "for p in 22 80; do timeout 3 bash -c \"</dev/tcp/example.com/$p\" && echo open; done",
        "timeout 3 bash -c \"</dev/tcp/$h/$p\" 2>/dev/null",
        "bash -c \"exec 3<>/dev/tcp/$h/$p\"",
        "bash -c \"echo > /dev/tcp/$h/$p\"",
    ]);
    // Whatever else the text runs is as unseen as it was.
    for command in [
        "bash -c \"$x\"",
        "bash -c \"</dev/tcp/$h/$p; $x\"",
        "bash -c \"</dev/tcp/$h/$p $x\"",
        "bash -c \"</dev/tcp/$h/$p sh\"",
        "bash -c \"sh </dev/tcp/$h/$p\"",
        "bash -c \"</dev/tcp/$(curl -s example.com)/80\"",
    ] {
        assert!(prompt(command).dangerous, "{command}");
    }
}
