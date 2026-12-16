//! An interpreter's own code is judged as code, not read as a shell line,
//! and a pattern in quoted text is no path. Both were false "dangerous"
//! verdicts on ordinary commands (a PHP array's `=>` read as a redirect,
//! `.*/\1/` of a `sed` expression read as a folder under the home), while
//! what code really does stays caught.

use oscar_approval::{Policy, Tier};

fn tier(command: &str) -> Tier {
    Policy::default().evaluate(command).tier
}

#[test]
fn an_arrow_in_interpreter_code_is_no_redirect() {
    for command in [
        r#"php -r '$p = ["d"=>"/var/www/x"];'"#,
        r#"perl -e '%p = ("d"=>"/var/www/x");'"#,
        r#"ruby -e 'p = {"d"=>"/var/www/x"}'"#,
        "php -r '\n$key = \"x\";\n$post = http_build_query([\"dir\"=>\"/var/www/x\", \"k\"=>$key]);\necho $post;\n'",
        r#"ssh host "php -r '\$p = [\"dir\"=>\"/var/www/x\"]; echo 1;'""#,
    ] {
        assert_eq!(tier(command), Tier::Ask, "{command}");
    }
}

#[test]
fn a_pattern_in_quoted_text_is_no_folder() {
    for command in [
        r#"sed "s/.*= *'\([^']*\)'.*/\1/" config.php"#,
        r#"ssh host "grep db_name /var/www/x/configuration.php | sed \"s/.*= *'\([^']*\)'.*/\1/\"""#,
        r#"sed -E "s/^.+\(([0-9]+)\).*/\1/" log.txt"#,
    ] {
        assert_eq!(tier(command), Tier::Ask, "{command}");
    }
}

#[test]
fn what_interpreter_code_really_does_is_still_judged() {
    // The code's own commands, through the one-liner check.
    assert_eq!(tier(r#"php -r 'system("rm -rf ~");'"#), Tier::Confirm);
    assert_eq!(
        tier(r#"python3 -c 'import os; os.system("rm -rf ~")'"#),
        Tier::Confirm
    );
    // Words after the code are still read as what may run.
    assert_eq!(tier("perl -e 'exec @ARGV' rm -rf ~"), Tier::Confirm);
    // A redirect of the command itself is still a redirect.
    assert_eq!(tier(r#"perl -e 'print "x"' > /etc/passwd"#), Tier::Confirm);
    // A pattern that starts at the home is still a path.
    assert!(tier(r#"python3 -c 'import glob; print(glob.glob("~/.ssh/*"))'"#) >= Tier::Ask);
}
