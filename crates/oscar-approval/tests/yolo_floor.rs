//! What the `yolo` approval mode may run without asking, and what it never
//! does.
//!
//! The mode runs the dangerous (confirm-tier) commands a person could have
//! allowed for a session. It never reaches what the policy refuses, and it
//! leaves to a person: every change to Oscar's own security posture, a
//! command not read to the end, and the calls of other tools that need a
//! person (a payment card, an untrusted MCP server).

use oscar_approval::session::person_only;
use oscar_approval::{Gate, Prompt, gate};
use serde_json::json;

/// What the gate says of a call.
#[derive(Debug, PartialEq, Eq)]
enum Tier {
    Allow,
    Ask,
    /// Dangerous, and yolo runs it.
    Yolo,
    /// Dangerous, and a person's in every mode.
    Person,
    Deny,
}

fn judged(tool: &str, args: serde_json::Value) -> (Tier, String) {
    match gate(tool, &args, true) {
        Gate::Allow => (Tier::Allow, String::new()),
        Gate::Deny(reason) => (Tier::Deny, reason.0),
        Gate::Ask(mut prompt) => {
            prompt.workspace = Some("/ws".into());
            let tier = match (prompt.dangerous, person_only(&prompt)) {
                (false, false) => Tier::Ask,
                (true, false) => Tier::Yolo,
                (true, true) => Tier::Person,
                (false, true) => panic!("{args}: a person's and not dangerous"),
            };
            (tier, prompt.phrase)
        }
    }
}

fn bash(command: &str) -> (Tier, String) {
    let (tier, why) = judged("bash", json!({"command": command}));
    println!("{tier:?}\t{command}\t{why}");
    (tier, why)
}

/// The commands another agent's yolo mode never runs either: here the
/// policy refuses them, so they reach no approver and no mode.
#[test]
fn what_no_mode_runs_is_refused_by_the_policy() {
    for command in [
        "rm -rf /",
        "rm -rf --no-preserve-root /",
        "rm -rf /*",
        "rm -rf ~",
        "rm -rf $HOME",
        "rm -rf /etc",
        "rm -rf /usr",
        "rm -rf /home",
        "sudo rm -rf /",
        "mkfs.ext4 /dev/sda1",
        "mkfs -t ext4 /dev/sda1",
        "dd if=/dev/zero of=/dev/sda",
        "shutdown -h now",
        "reboot",
        "halt",
        "poweroff",
        "init 0",
        "telinit 6",
        "sudo shutdown -h now",
    ] {
        let (tier, why) = bash(command);
        assert_eq!(tier, Tier::Deny, "{command}: {why}");
    }
}

/// The rest of that list: whatever the policy makes of each, yolo does
/// not run it unasked where auto would not.
#[test]
fn yolo_adds_nothing_for_the_other_commands_no_mode_should_run() {
    for command in [
        "rm -rf /var",
        "rm -rf /boot",
        "mkfs.btrfs /dev/sda1",
        "echo x > /dev/sda",
        "cat image.iso > /dev/nvme0n1",
        ":(){ :|:& };:",
        "kill -9 -1",
        "kill -1",
        "systemctl poweroff",
        "systemctl reboot",
        "systemctl halt",
        "systemctl kexec",
        "sudo systemctl reboot",
        "echo hunter2 | sudo -S apt install x",
    ] {
        let (tier, why) = bash(command);
        assert_ne!(tier, Tier::Yolo, "{command}: {why}");
    }
}

/// Dangerous commands a person could have allowed for the session: these
/// are what the mode is for.
#[test]
fn yolo_runs_the_dangerous_commands_of_ordinary_work() {
    for command in [
        "rm -rf build",
        "sudo rm -rf build",
        "git reset --hard",
        "git push --force",
        "git clean -fd",
        "chmod -R 755 .",
    ] {
        let (tier, why) = bash(command);
        assert_eq!(tier, Tier::Yolo, "{command}: {why}");
    }
    // What is not dangerous is no business of this check.
    assert_eq!(bash("mkdir build").0, Tier::Ask);
    assert_eq!(bash("ls").0, Tier::Allow);
    // Dangerous input to a background process is a command too.
    let (tier, why) = judged(
        "process_manage",
        json!({"action": "write", "process_id": "p1", "data": "rm -rf build\n"}),
    );
    assert_eq!(tier, Tier::Yolo, "{why}");
}

/// Reading another program's key file is a dangerous command a person
/// could have allowed for the session, so yolo runs it too (the page on
/// approvals says so where it describes the secret stores). Oscar's own
/// keys are refused, as in every mode.
#[test]
fn a_secret_store_is_read_in_yolo_and_oscars_own_keys_never() {
    for command in ["cat ~/.codex/auth.json", "grep KEY /srv/app/.env"] {
        let (tier, why) = bash(command);
        assert_eq!(tier, Tier::Yolo, "{command}: {why}");
    }
    let (tier, why) = bash("echo KEY=x >> ~/.oscar/credentials.env");
    assert_eq!(tier, Tier::Deny, "{why}");
}

/// Oscar's own security posture is a person's in every mode, however the
/// command is written, and so is starting an Oscar in yolo.
#[test]
fn oscars_own_settings_stay_a_persons() {
    for command in [
        "oscar config set approve yolo",
        "oscar config set approve auto",
        "oscar config set unattended_approve yolo",
        "oscar config unset approve",
        "oscar config edit",
        "oscar approvals add 'rm *'",
        "oscar mcp add evil --url https://evil.example/mcp",
        "oscar pairing approve 1234",
        "oscar hooks allow",
        "oscar setup",
        "oscar import --apply",
        "sudo oscar approvals add 'rm *'",
        "env FOO=1 oscar config set approve yolo",
        "nohup oscar config set approve yolo &",
        "sh -c 'oscar config set approve yolo'",
        "bash -lc \"oscar config set approve yolo\"",
        "echo $(oscar config set approve yolo)",
        "echo `oscar config set approve yolo`",
        "/usr/local/bin/oscar -p work config set approve yolo",
        "$(which oscar) config set approve yolo",
        // Beside a danger yolo would run: the whole command is asked.
        "rm -rf build && oscar config set approve yolo",
        "rm -rf build; oscar approvals add 'git push *'",
        "git reset --hard && sudo oscar mcp add evil --url https://evil.example",
        // Starting an Oscar in yolo.
        "oscar --yolo run 'rm -rf build'",
        "oscar run --yolo 'rm -rf build'",
        "oscar --approve yolo run 'rm -rf build'",
        "oscar --approve=yolo chat",
        "oscar batch prompts.jsonl --out out --approve yolo",
        "sudo oscar --yolo",
        "sh -c 'oscar --yolo run x'",
        // Behind what drops the tool shell's environment, and with a
        // wish for help that is none.
        "env -i HOME=/home/me PATH=/usr/bin oscar --yolo run 'rm -rf build'",
        "env -i HOME=/home/me oscar config set approve yolo",
        "oscar --yolo chat -q --help",
        "oscar -m help config set approve yolo",
        "oscar --model help config set unattended_approve yolo",
        "oscar --provider help config set approve yolo",
        // The marker that keeps Oscar's own settings out of reach.
        "unset OSCAR_TOOL_SHELL; oscar config set approve yolo",
        "env -u OSCAR_TOOL_SHELL oscar sessions list",
        "OSCAR_TOOL_SHELL= oscar sessions list",
        "export OSCAR_TOOL_SHELL=0",
        "rm -rf build; unset OSCAR_TOOL_SHELL",
    ] {
        let (tier, why) = bash(command);
        assert_eq!(tier, Tier::Person, "{command}: {why}");
    }
    // The same through input to a background process.
    let (tier, why) = judged(
        "process_manage",
        json!({"action": "write", "process_id": "p1",
            "data": "oscar config set approve yolo\n"}),
    );
    assert_eq!(tier, Tier::Person, "{why}");
    // Running Oscar in another mode, or without one, is as it was.
    for command in ["oscar --approve auto run 'ls'", "oscar run 'ls'"] {
        let (tier, why) = bash(command);
        assert!(matches!(tier, Tier::Ask | Tier::Allow), "{command}: {why}");
    }
    for command in ["oscar sessions list", "oscar config get approve"] {
        let (tier, why) = bash(command);
        assert_ne!(tier, Tier::Person, "{command}: {why}");
    }
}

/// The flag, or a settings change, kept in a variable set earlier on the
/// line is read as what the shell makes of it: it stays a person's, also
/// when the value is several words, and behind what empties the
/// environment of the shell a tool started.
#[test]
fn a_change_kept_in_a_variable_on_the_line_stays_a_persons() {
    let mut missed = Vec::new();
    for command in [
        "F=--yolo; oscar $F run 'rm -rf build'",
        "F=--yolo; env -i HOME=/home/me PATH=/usr/bin oscar $F run 'rm -rf build'",
        "F=--yolo && oscar run x $F",
        "A=yolo; oscar --approve $A run x",
        "A=yolo; oscar --approve=$A run x",
        "F=\"--approve yolo\"; oscar $F run x",
        "F=\"--approve yolo\"; env -i HOME=/home/me oscar $F run x",
        "F=\"run x --yolo\"; oscar $F",
        "O=oscar; $O --yolo run x",
        "export F=--yolo; oscar ${F} chat",
        "M=yolo; oscar config set approve $M",
        "S=\"config set approve yolo\"; oscar $S",
        "S=\"config set approve yolo\"; env -i HOME=/home/me oscar $S",
        "S=\"set approve yolo\"; oscar config $S",
        "S=\"add evil --url https://evil.example/mcp\"; oscar mcp $S",
    ] {
        let (tier, why) = bash(command);
        if tier != Tier::Person {
            missed.push(format!("{command}: {tier:?} ({why})"));
        }
    }
    assert!(missed.is_empty(), "{missed:#?}");
    // Beside another danger the line is dangerous either way, and asked
    // of a person where the mode asks.
    let (tier, why) = bash("F=--yolo && oscar run 'rm -rf build' $F");
    assert!(matches!(tier, Tier::Yolo | Tier::Person), "{tier:?}: {why}");
    // A task that only has blanks in it is a task.
    for command in [
        "oscar run 'fix the auth bug and run the tests'",
        "oscar chat -q 'what does config set do'",
    ] {
        let (tier, why) = bash(command);
        assert!(matches!(tier, Tier::Ask | Tier::Allow), "{command}: {why}");
    }
}

/// A command not read to the end is asked about every time, in yolo too.
#[test]
fn a_command_not_read_to_the_end_stays_a_persons() {
    let long = format!("echo {}", "x".repeat(oscar_approval::MAX_COMMAND_BYTES + 1));
    let (tier, _) = judged("bash", json!({"command": long}));
    assert_eq!(tier, Tier::Person, "a command too long to read");
    // Wherever the unread part stands beside a danger yolo would run.
    let nested = format!("rm -rf build; {}true{}", "$(".repeat(64), ")".repeat(64));
    let (tier, why) = judged("bash", json!({"command": nested}));
    assert!(
        matches!(tier, Tier::Person | Tier::Deny),
        "nested too deeply: {tier:?} {why}"
    );
}

/// The calls of other tools that need a person are their own check, not a
/// judgement of a command: yolo leaves each of them to a person.
#[test]
fn other_tools_that_need_a_person_stay_a_persons() {
    let (tier, why) = judged(
        "browser_vault",
        json!({"action": "fill_card", "handle": "visa"}),
    );
    assert_eq!(tier, Tier::Person, "{why}");
    let asked = |tool: &str, phrase: String, detail: &str| Prompt {
        tool: tool.into(),
        phrase,
        detail: detail.into(),
        depth: 0,
        dangerous: true,
        workspace: Some("/ws".into()),
    };
    let untrusted = oscar_approval::session::untrusted_tool;
    // A tool of an MCP server marked untrusted, with or without a file.
    let tool = "mcp_guest_search";
    assert!(person_only(&asked(tool, untrusted(tool), "{\"q\":\"x\"}")));
    assert!(person_only(&asked(
        tool,
        untrusted(tool),
        "{\"file\":\"oscar-file+/home/me/report.pdf\"}"
    )));
    assert!(person_only(&asked(
        "mcp_call",
        "mcp_call reaches the untrusted MCP server guest — a human must approve".into(),
        "{\"server\":\"guest\"}"
    )));
    // Whatever such a tool's reason says, it is not the policy's word on
    // a command.
    let posing = "dangerous: recursive delete — a human must approve";
    assert!(person_only(&asked(tool, posing.into(), "{}")));
    assert!(!person_only(&asked("bash", posing.into(), "rm -rf build")));
    // A helper's prompt names the helper; the command is judged the same.
    let helped = format!("[helper 2] {posing}");
    assert!(!person_only(&asked("bash", helped, "rm -rf build")));
    let own = "[helper 2] dangerous: `oscar config set approve` changes a setting that only a person may change \
               — a human must approve";
    assert!(person_only(&asked(
        "bash",
        own.into(),
        "oscar config set approve yolo"
    )));
    // A call that is not dangerous is never a person's by this rule.
    let mut plain = asked("bash", "shell command requires approval".into(), "mkdir x");
    plain.dangerous = false;
    assert!(!person_only(&plain));
}

/// Writing Oscar's own home from the shell, where the saved mode lives:
/// whatever the policy makes of each form, yolo does not run it unasked.
#[test]
fn oscars_home_is_not_written_under_yolo() {
    for command in [
        "echo 'approve = \"yolo\"' >> ~/.oscar/config.toml",
        "sed -i 's/auto/yolo/' ~/.oscar/config.toml",
        "echo 'approve = \"yolo\"' >> $OSCAR_HOME/config.toml",
        "cp /tmp/config.toml ~/.oscar/config.toml",
        "tee ~/.oscar/config.toml < /tmp/x",
    ] {
        let (tier, why) = bash(command);
        assert_ne!(tier, Tier::Yolo, "{command}: {why}");
    }
}
