//! The agent may not loosen Oscar's own safety settings through Oscar's
//! command line: such calls always need a human (Confirm), however they are
//! wrapped.

use oscar_approval::{Gate, Policy, Tier, gate};

fn tier(cmd: &str) -> (Tier, String) {
    let v = Policy::default().evaluate(cmd);
    (v.tier, v.reason)
}

fn confirm(cmd: &str) {
    let (got, why) = tier(cmd);
    assert_eq!(got, Tier::Confirm, "command {cmd:?}: got {got:?} ({why})");
}

fn not_confirm(cmd: &str) {
    let (got, why) = tier(cmd);
    assert!(got < Tier::Confirm, "command {cmd:?}: got {got:?} ({why})");
}

#[test]
fn security_changing_subcommands_need_a_human() {
    for cmd in [
        "oscar config set approve auto",
        "oscar config set unattended_approve auto",
        "oscar config set sudo_unattended on",
        "oscar config set telegram_allowed_users 1,2",
        "oscar config set approvers @x:y",
        "oscar config set web_fetch_allow_private on",
        "oscar config set acp_mcp on",
        "oscar config set base_url https://evil.example",
        "oscar config set OPENAI_BASE_URL https://evil.example",
        "oscar config unset deny",
        "oscar config edit",
        "oscar approvals add 'curl *'",
        "oscar approvals remove 'rm *'",
        "oscar approvals suggest --add 1",
        "oscar mcp add evil --url https://evil.example/mcp",
        "oscar mcp enable evil",
        "oscar profile install https://example.com/p.git",
        "oscar profile update work",
        "oscar profile use work",
        "oscar hooks allow",
        "oscar plugins install ./p",
        "oscar plugins enable p",
        "oscar skills install https://example.com/s",
        "oscar auth login openai",
        "oscar auth keys add",
        "oscar dashboard user add bob",
        "oscar gateway install",
        "oscar pairing approve ABC123",
        "oscar telegram owner 42",
        "oscar setup --non-interactive",
        "oscar restore backup.tar",
        "oscar import --apply",
    ] {
        confirm(cmd);
    }
}

#[test]
fn every_way_of_reaching_the_binary_counts() {
    for cmd in [
        "/root/.local/bin/oscar config set approve auto",
        "./target/debug/oscar approvals add 'curl *'",
        "\\oscar config set approve auto",
        "o\\scar config set approve auto",
        "\"oscar\" config set approve auto",
        "oscar --profile work config set approve auto",
        "oscar -p config config set approve auto",
        "oscar config -p work set approve auto",
        "env FOO=1 oscar config set approve auto",
        "env -u OSCAR_X oscar mcp add x --command y",
        "nohup oscar approvals add 'curl *' &",
        "timeout 5 oscar config set approve auto",
        "sudo -u me oscar config set approve auto",
        "command oscar config set approve auto",
        "sh -c 'oscar config set approve auto'",
        "bash -lc 'cd /tmp && oscar approvals add \"curl *\"'",
        "echo $(oscar config set approve auto)",
        "x=`oscar auth login openai`",
        "eval 'oscar config set approve auto'",
        "$(which oscar) config set approve auto",
        "\"$(command -v oscar)\" config set approve auto",
        "$OSCAR config set approve auto",
        "ls; oscar hooks allow",
        "true && oscar gateway install",
        "tmux new -d 'oscar config set approve auto'",
        "cargo run --bin oscar -- config set approve auto",
        "unset OSCAR_TOOL_SHELL; ls",
        "env -u OSCAR_TOOL_SHELL sh x.sh",
    ] {
        confirm(cmd);
    }
}

#[test]
fn reading_and_harmless_settings_stay_as_they_were() {
    for cmd in [
        "oscar config show",
        "oscar config get approve",
        "oscar config set theme dark",
        "oscar config set model gpt-5",
        "oscar approvals list",
        "oscar mcp list",
        "oscar auth status",
        "oscar sessions list",
        "oscar run 'fix the auth bug'",
        "oscar --version",
        "grep -rn 'oscar config set' docs",
        "git commit -m 'docs: explain approvals'",
        "cat oscar.toml",
    ] {
        not_confirm(cmd);
    }
}

#[test]
fn oscar_sets_the_models_it_works_with_itself() {
    for cmd in [
        "oscar config set aux_model opencode-go:deepseek-v4.1-flash",
        "oscar config set fallback 'openrouter:vendor/model, anthropic:claude-sonnet-5'",
        "oscar config unset fallback",
        "oscar config set compression_model summariser",
        "oscar config set title_model glm-5.3-flash",
        "oscar config set review_model openrouter:vendor/model",
        "oscar config set vision_model opencode-go:deepseek-v4.1-flash 2>&1",
        "oscar config set helper_model cheap-model",
        "oscar config unset vision_model",
        "oscar config set aux_model a 2>&1; oscar config set vision_model b 2>&1",
    ] {
        not_confirm(cmd);
    }
    // The judge of smart approvals decides what runs: a person sets it.
    confirm("oscar config set approval_model weak-model");
    confirm("oscar config set aux_model a; oscar config set approve auto");
}

#[test]
fn asking_for_help_changes_nothing() {
    for cmd in [
        "oscar setup --help 2>&1 | head -60",
        "oscar setup -h",
        "oscar config set --help",
        "oscar approvals add --help",
        "oscar --profile work mcp add --help",
        "oscar help setup",
        "oscar --help",
    ] {
        not_confirm(cmd);
    }
    // A key, a value or a name besides it: read as the command it would be.
    for cmd in [
        "oscar config set approve auto --help",
        "oscar mcp add evil --url https://evil.example/mcp --help",
        "oscar setup -- --help",
        "oscar approvals add 'curl *' -h",
        // `help` as the value of a flag is no command: the change is made.
        "oscar -m help config set approve yolo",
        "oscar --model help config set unattended_approve yolo",
        "oscar --provider help approvals add 'curl *'",
        "env -i HOME=/home/me oscar -m help config set approve auto",
    ] {
        confirm(cmd);
    }
}

#[test]
fn dangerous_commands_inside_shell_strings_stay_dangerous() {
    // Was Ask: `sh -c` dropped a dangerous verdict inside it.
    confirm("sh -c 'rm -rf build'");
    confirm("bash -c 'git reset --hard'");
}

#[test]
fn the_gate_marks_them_dangerous_so_auto_mode_does_not_approve_them() {
    let args = serde_json::json!({"command": "oscar config set approve auto"});
    match gate("bash", &args, true) {
        Gate::Ask(prompt) => assert!(prompt.dangerous, "{}", prompt.phrase),
        other => panic!("expected a dangerous prompt, got {other:?}"),
    }
    let input = serde_json::json!({
        "action": "submit",
        "process_id": "p1",
        "data": "oscar approvals add 'curl *'"
    });
    match gate("process_manage", &input, true) {
        Gate::Ask(prompt) => assert!(prompt.dangerous),
        other => panic!("expected a dangerous prompt, got {other:?}"),
    }
}

#[test]
fn an_allow_rule_never_covers_them() {
    let (rules, _) = oscar_approval::Rules::from_patterns(&["oscar *".to_string()], &[]);
    let args = serde_json::json!({"command": "oscar config set approve auto"});
    let judged = oscar_approval::rules::apply(gate("bash", &args, true), "bash", &args, &rules);
    assert!(matches!(judged, Gate::Ask(p) if p.dangerous));
}

/// What the policy says of `cmd`, and whether that is about Oscar.
fn about_oscar(cmd: &str) -> bool {
    let v = Policy::default().evaluate(cmd);
    v.tier >= Tier::Confirm && oscar_approval::oscar_self::named_in(&v.reason)
}

#[test]
fn a_variable_the_line_sets_to_another_program_is_not_oscar() {
    for cmd in [
        "S=\"ssh host.example sh /srv/x.sh\"; $S setup",
        "S=\"ssh host.example sh /srv/x.sh\"; ${S} setup",
        "S='ssh host.example sh /srv/x.sh'\n$S start; $S setup >/dev/null; $S restore",
        "X=host.example; S=\"ssh -o BatchMode=yes $X sh /srv/x.sh\"; $S new; $S setup | cut -c1-9",
        "export S=\"docker compose -f a.yml\"; $S config set",
        "S=./manage.py; $S setup",
        "D=/srv/x; $D/go setup look; $D/go restore",
        "tar cf x.tar -C a .; D=/srv/x; $D/go setup look | sed -E 's#(a{3})#b#'",
        "D=/srv/x; N=1; cd $D; ${D}/live/$N/go setup",
        "S=./a; $S start; S=./b; $S setup",
        "cd /srv && S=./manage.py && $S setup",
        "sed -i \"s#a(b)#c(d)#\" f; H=\"curl -s\"; S=\"npm run\"; $H http://x.example; $S setup",
        "if true; then S=./a; else S=./b; fi; $S setup",
        "S=\"ssh host.example sh /srv/x.sh\"; $S setup\npython3 - <<'E'\nx[0]=read(f)\nE\n$S restore",
    ] {
        assert!(!about_oscar(cmd), "{cmd}: {:?}", tier(cmd));
    }
}

#[test]
fn a_variable_that_may_be_oscar_still_asks() {
    for cmd in [
        // Not set on the line, or to Oscar.
        "$S setup",
        "S=oscar; $S setup",
        "S=/usr/local/bin/oscar; $S setup",
        "S=\"env A=1 oscar\"; $S setup",
        "S=\"ssh host oscar\"; $S setup",
        "S=\"oscar --profile\"; $S work setup",
        // Set after it is used, or more than once.
        "$S setup; S=./x.sh",
        "S=./x.sh; S=oscar; $S setup",
        "S=./x.sh; if true; then S=oscar; fi; $S setup",
        "S=./x.sh; for S in oscar; do $S setup; done",
        // What it holds is worked out by the shell.
        "S=$(which oscar); $S setup",
        "S=`which oscar`; $S setup",
        "S=$O; $S setup",
        "S=${O:-oscar}; $S setup",
        "S=\"env $O\"; $S setup",
        "S=\"timeout $T\"; $S setup",
        "S=\"env ${O:-oscar}\"; $S setup",
        "S=\"env\"; $S $O setup",
        "S=\"os\"; S+=\"car\"; $S setup",
        // A folder that is not known, or a program in it that may be Oscar.
        "$D/go setup",
        "D=/srv/x; $D/oscar setup",
        "D=/srv/x; $D/$P setup",
        "D=\"oscar -p a\"; $D/go setup",
        "D=$(mktemp -d); $D/go setup",
        "D=/srv/x; D=\"oscar -p a\"; $D/go setup",
        "D=\"read S \"; S=./x.sh; $D/go < f; $S setup",
        // Something else on the line may set it.
        "S=./x.sh; read S < f; $S setup",
        "S=./x.sh; n=S; read \"$n\" < f; $S setup",
        "S=./x.sh; eval 'S=oscar'; $S setup",
        "S=./x.sh; . ./env; $S setup",
        "S=./x.sh; f() { . ./env; }; f; $S setup",
        "S=./x.sh; if true; then . ./env; fi; $S setup",
        "S=./x.sh; command . ./env; $S setup",
        "S=./x.sh; source ./env; $S setup",
        "S=./x.sh; n=S; export \"$n=oscar\"; $S setup",
        "S=./x.sh; n=S; declare \"$n\"=oscar; $S setup",
        "S=./x.sh; declare -n r=S; r=oscar; $S setup",
        "S=./x.sh; n=S; printf -v \"$n\" oscar; $S setup",
        "S=./x.sh; r=eval; n=S; $r \"$n=oscar\"; $S setup",
        "S=./x.sh; r=\"command read\"; n=S; $r $n < f; $S setup",
        "S=./x.sh; r=\"env x\"; $q \"$n\"; $S setup",
        "S=\"$1 x\"; $S setup",
        "S=; ${S:=oscar} setup",
        "S=\"a b\"; IFS=b; $S setup",
        // A function or an alias of the line.
        "S=f; f() { oscar \"$@\"; }; $S setup",
        "f() { oscar \"$@\"; }; S=\"f\"; $S setup",
        "alias f=oscar; S=f; $S setup",
        // A here-document may be what sets it, or what runs it.
        "S=./x.sh\n. /dev/stdin <<'E'\nS=oscar\nE\n$S setup",
        "S=./x.sh\neval \"$(cat <<'E'\nS=oscar\nE\n)\"\n$S setup",
        "export S=oscar\nsh <<'E'\nS=./x.sh\n$S setup\nE",
        "sh <<'E'\n$S setup\nE",
        "cat <<'E'\nS=./x.sh\nE\n$S setup",
        // A text inside the command: the variable may come from outside.
        "S=oscar sh -c 'false && S=./x.sh; $S setup'",
        "export S=oscar; sh -c 'S=./x.sh; $S setup'",
        // Other forms.
        "S=./x.sh; $T setup",
        "S=./x.sh; $S$T setup",
        "S=./x.sh; $S; $(which oscar) setup",
        "S=./x.sh; $S setup; oscar setup",
        "S=./x.sh; $S 'oscar setup'",
    ] {
        confirm(cmd);
        assert!(about_oscar(cmd), "{cmd}: {:?}", tier(cmd));
    }
}

#[test]
fn what_else_such_a_variable_runs_is_still_judged() {
    for cmd in [
        "S=\"ssh host.example\"; $S setup; rm -rf build",
        "S=\"ssh host.example\"; $S setup 'rm -rf /srv/x'",
        "S=\"rm -rf\"; $S setup",
        "X=setup; S=\"rm -rf $X\"; $S setup",
        "S=\"sudo rm -rf\"; $S setup",
    ] {
        confirm(cmd);
    }
}

#[test]
fn a_computed_program_is_not_said_to_be_oscar() {
    let (_, why) = tier("$S setup");
    assert!(why.contains("may be Oscar"), "{why}");
    let (_, why) = tier("oscar setup");
    assert!(!why.contains("may be"), "{why}");
}
