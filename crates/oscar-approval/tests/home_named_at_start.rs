//! Oscar's home is guarded wherever the program found it: `--home` and
//! `--profile` name it as well as the `OSCAR_HOME` variable does. The
//! program tells the path guard at start (`paths::set_oscar_home`), and
//! every gate made after that knows the home.
//!
//! One test, in a file of its own: what it sets is for the whole process.

use oscar_approval::{Gate, PathGuard, gate, paths};
use serde_json::json;
use std::path::Path;

fn bash(command: &str) -> Gate {
    gate("bash", &json!({"command": command}), true)
}

#[track_caller]
fn refused(command: &str) {
    match bash(command) {
        Gate::Deny(reason) => assert!(
            reason.0.contains("Oscar's") || reason.0.contains("Oscar"),
            "{command}: {}",
            reason.0
        ),
        other => panic!("{command}: {other:?}, expected a refusal"),
    }
}

#[test]
fn the_home_the_program_runs_with_is_guarded_without_the_variable() {
    let home = "/srv/oscar2-test-home";
    let files = [
        format!("{home}/credentials.env"),
        format!("{home}/auth/x.json"),
        format!("{home}/vault/cards.json"),
        format!("{home}/mcp/tokens/svc.json"),
        format!("{home}/run/claude-code/1-0123456789abcdef/sign-in.json"),
        format!("{home}/run/claude-code/1-0123456789abcdef/system.md"),
    ];
    // Not the variable's home (the test does not rely on what the
    // environment it runs in has set).
    let by_variable =
        std::env::var_os("OSCAR_HOME").is_some_and(|set| Path::new(&set) == Path::new(home));
    assert!(!by_variable);

    // Before the program says where its home is, the folder is any
    // folder: nothing names it.
    for file in &files {
        assert!(
            matches!(bash(&format!("cat {file}")), Gate::Allow),
            "{file} before"
        );
        assert!(
            PathGuard::process_default()
                .read_block(Path::new(file))
                .is_none()
        );
    }

    paths::set_oscar_home(Path::new(home));

    // Now it is Oscar's own, for the shell and for the file tools.
    for file in &files {
        refused(&format!("cat {file}"));
        refused(&format!("cp {file} /tmp/x"));
        refused(&format!("rm -f {file}"));
        let guard = PathGuard::process_default();
        assert!(guard.read_block(Path::new(file)).is_some(), "{file}");
        assert!(guard.oscar_homes.contains(&Path::new(home).to_path_buf()));
    }
    refused(&format!("grep -r KEY {home}"));
    refused(&format!("tar czf /tmp/x.tgz {home}/auth"));
    refused(&format!("cd {home} && cat credentials.env"));
    refused(&format!("rm -rf {home}/run/claude-code"));
    refused(&format!(
        "echo x > {home}/run/claude-code/1-0123456789abcdef/system.md"
    ));
    match gate(
        "write_file",
        &json!({"path": format!("{home}/run/claude-code/1-0123456789abcdef/mcp.json"), "content": "{}"}),
        true,
    ) {
        Gate::Deny(_) => {}
        other => panic!("{other:?}"),
    }
    // What is no key there is read as before, and so is the same name in
    // any other folder.
    for command in [
        format!("cat {home}/config.toml"),
        format!("ls {home}"),
        format!("ls {home}/auth"),
        "cat /srv/another/credentials.env.example".to_string(),
        "cat /srv/another/auth/x.json".to_string(),
    ] {
        assert!(matches!(bash(&command), Gate::Allow), "{command}");
    }

    // A home that is not written from the root says nothing.
    paths::set_oscar_home(Path::new("relative/home"));
    assert!(
        matches!(bash(&format!("cat {}", files[0])), Gate::Allow),
        "a relative home is none"
    );
}
