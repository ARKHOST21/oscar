//! Text that names a dangerous command without running it is not that
//! command: the title or body a `gh`/`glab` call posts, a commit message,
//! the lines of a here-document that `cat` writes to a file. The same
//! lines fed to a shell or an interpreter are judged as what they run.

use oscar_approval::{Gate, MUST_APPROVE, Policy, Tier, Verdict, gate};
use serde_json::json;

fn judge(command: &str) -> Verdict {
    Policy::default().evaluate(command)
}

fn keeps(command: &str, tier: Tier) -> Result<(), String> {
    let got = judge(command);
    if got.tier == tier {
        Ok(())
    } else {
        Err(format!(
            "{command:?}: {:?}, expected {tier:?} ({})",
            got.tier, got.reason
        ))
    }
}

/// Dangerous, and a human answers every time.
fn every_time(command: &str) -> Result<(), String> {
    let got = judge(command);
    if got.tier != Tier::Confirm || got.session {
        return Err(format!(
            "{command:?}: {:?}, for a session: {} ({})",
            got.tier, got.session, got.reason
        ));
    }
    match gate("bash", &json!({"command": command}), true) {
        Gate::Ask(prompt) if prompt.dangerous && prompt.phrase.ends_with(MUST_APPROVE) => Ok(()),
        other => Err(format!(
            "{command:?}: expected a dangerous prompt that asks every time, got {other:?}"
        )),
    }
}

fn all(results: impl IntoIterator<Item = Result<(), String>>) {
    let wrong: Vec<String> = results.into_iter().filter_map(Result::err).collect();
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn text_a_program_posts_is_not_a_command() {
    all([
        "gh pr create --title \"rm -rf build is no longer needed\" --body ok",
        "gh pr create --title Fix --body \"rm -rf node_modules fixes it\"",
        "gh pr create -t \"git reset --hard was wrong\" -b \"git push --force too\"",
        "gh pr create --title=\"rm -rf build is no longer needed\"",
        "gh issue comment 1 --body \"use git push --force\"",
        "gh issue comment 12 --body \"git push --force origin main was the cause\"",
        "gh issue create --title \"dd if=/dev/zero of=disk.img hangs\" --body \"see title\"",
        "gh release create v1 --notes \"rm -rf target before building\"",
        "gh pr review 7 --comment --body \"git clean -fdx first\"",
        "glab mr create --title \"rm -rf build is no longer needed\" --description \"git \
         reset --hard no more\"",
        "glab mr note 3 --message \"git push --force origin main was the cause\"",
        "glab issue create -t \"rm -rf cache\" -d \"git clean -fd\"",
        "git commit -m \"remove rm -rf build step\"",
        "git commit -m \"rm -rf old build dirs\"",
        "git commit -am \"git reset --hard is not needed\"",
        "git tag -a v1 -m \"git push --force was used\"",
    ]
    .map(|command| keeps(command, Tier::Ask)));
    all([
        "echo \"rm -rf x\"",
        "grep -rn \"rm -rf\" scripts",
        "printf '%s\\n' 'git clean -fdx'",
    ]
    .map(|command| keeps(command, Tier::Allow)));
}

/// Only the text is left out: what these programs run still counts.
#[test]
fn what_a_posting_program_runs_still_counts() {
    all([
        "gh pr create --title Fix --body ok && rm -rf build",
        "gh pr create --title \"$(rm -rf build)\"",
        "gh alias set wipe '!rm -rf build'",
        "gh pr checkout 7 && git reset --hard",
        "gh codespace ssh -- rm -rf build",
        "gh api repos/o/r --title 'rm -rf build'",
        "glab alias set wipe '!rm -rf build'",
        "mytool --title 'rm -rf build'",
    ]
    .map(|command| {
        let got = judge(command);
        if got.tier >= Tier::Confirm {
            Ok(())
        } else {
            Err(format!("{command:?}: {:?} ({})", got.tier, got.reason))
        }
    }));
}

/// The lines of a here-document that is printed or written to a file are
/// text.
#[test]
fn a_here_document_that_is_written_to_a_file_is_text() {
    all([
        "cat > notes.md <<EOF\nif it fails:\n\n    git reset --hard\n\nEOF",
        "cat <<'EOF' > Dockerfile\nFROM debian\nRUN rm -rf /var/lib/apt/lists/*\nEOF",
        "cat > cleanup.sh <<'EOF2'\n#!/bin/sh\nrm -rf build\nEOF2",
        "cat > notes.md <<'EOF2'\nFOO=1 make\nif it fails, then git reset --hard\nEOF2",
        "cat <<EOF\nrm -rf build\nEOF",
        "cat <<-EOF > notes.md\n\tgit push --force\n\tEOF",
        "tee notes.md <<EOF\ngit clean -fdx\nEOF",
        "cat >> README.md <<'EOF'\n## Cleaning\n\n    rm -rf target\nEOF",
        "cd docs && cat > notes.md <<EOF\nrm -rf build\nEOF",
    ]
    .map(|command| keeps(command, Tier::Ask)));
    // Where it is written is judged as for any redirect.
    all([
        every_time("cat > /etc/cron.d/job <<EOF\n* * * * * root true\nEOF"),
        keeps("cat > /dev/sda <<EOF\n* * * * * root true\nEOF", Tier::Deny),
    ]);
}

/// The same lines for a shell, an interpreter, another machine, or a
/// program this policy does not know: judged as what they run.
#[test]
fn a_here_document_that_is_run_is_judged_by_its_lines() {
    all([
        "bash <<EOF\nrm -rf x\nEOF",
        "bash <<'EOF'\ncd /srv\ngit reset --hard\nEOF",
        "sh -s <<EOF\nrm -rf x\nEOF",
        "sh -s -- a b <<'EOF'\nrm -rf \"$1\"\nEOF",
        "ssh host <<EOF\nrm -rf /srv/data\nEOF",
        "ssh host bash -s <<'EOF'\ngit -C /srv/app reset --hard\nEOF",
        "sudo bash <<EOF\nrm -rf x\nEOF",
        "python3 <<EOF\nimport shutil\nshutil.rmtree('/srv')\nEOF",
        "python3 - <<'PY'\nimport os\nos.system(\"rm -rf build\")\nPY",
        "docker exec -i c sh <<EOF\nrm -rf /data\nEOF",
        "mytool <<EOF\nrm -rf x\nEOF",
        // Printed, and what prints it is run.
        "cat <<EOF | sh\nrm -rf x\nEOF",
        "cat <<EOF | ssh host\nrm -rf /srv/data\nEOF",
        "sh -c \"$(cat <<'EOF'\nrm -rf x\nEOF\n)\"",
        "eval \"$(cat <<EOF\nrm -rf x\nEOF\n)\"",
        "cat <<EOF > >(sh)\nrm -rf x\nEOF",
        // The shell runs a substitution in the lines it prints.
        "cat <<EOF\n$(rm -rf x)\nEOF",
        "cat > notes.md <<EOF\nit's gone: $(rm -rf x)\nEOF",
        // After the document ends, the line is a command again.
        "cat > notes.md <<EOF\ntext\nEOF\nrm -rf x",
        "cat > notes.md <<EOF && rm -rf x\ntext\nEOF",
    ]
    .map(every_time));
    // Refused as a command of its own, refused as a line for a shell.
    all([
        "bash <<EOF\nrm -rf /\nEOF",
        "sh <<EOF\necho x > /dev/sda\nEOF",
    ]
    .map(|command| keeps(command, Tier::Deny)));
    // Dangerous as a command of its own, dangerous as a line for a shell.
    all([every_time("sh <<EOF\necho x > /etc/cron.d/job\nEOF")]);
    // Nothing dangerous in the lines: asked as any command with input.
    all([
        "bash <<EOF\nls\nEOF",
        "python3 <<EOF\nprint(1)\nEOF",
        "cat <<EOF\nhello\nEOF",
        "mysql db <<EOF\nselect 1;\nEOF",
    ]
    .map(|command| keeps(command, Tier::Ask)));
}

/// A here-document takes the place of the pipe: what runs is its lines.
#[test]
fn a_here_document_of_its_own_is_read_instead_of_the_pipe() {
    let asks = [
        "cat m | python3 - <<'EOF'\nprint(1)\nEOF",
        "cat m | python3 <<EOF\nprint(1)\nEOF",
        "cat m | python3 - 0<<'EOF'\nprint(1)\nEOF",
        "cat m | grep x | /usr/bin/python3 -u - <<'EOF' > out.txt 2>&1\nprint(1)\nEOF",
        "cat m |& node <<-'EOF'\n\tprint(1)\n\tEOF",
        "cat m | bash <<'EOF'\nls\nEOF",
    ];
    all(asks.map(|command| keeps(command, Tier::Ask)));
    let dangerous = [
        // The pipe is still what is read, or may be.
        "cat m | python3 -",
        "cat m | bash <&0",
        "cat m | bash 3<&0",
        "cat m | python3 - 3<<'EOF'\nprint(1)\nEOF",
        "cat m | python3 - <<'EOF' <&3\nprint(1)\nEOF",
        "cat m | python3 - <<'EOF' 0>&3\nprint(1)\nEOF",
        "cat m | python3 - <<'EOF' <<<\"$x\"\nprint(1)\nEOF",
        "cat m | python3 - {fd}<<'EOF'\nprint(1)\nEOF",
        "cat m | python3 - <<'EOF'\nprint(1)",
        "cat m | bash 3>&0 <<'EOF'\n. /dev/fd/3\nEOF",
        "cat m | bash 3>&0 <<'EOF'\nls\nEOF",
        "cat m | 3>&0 bash <<'EOF'\nls\nEOF",
        "cat m | bash 3>&0- <<'EOF'\nls\nEOF",
        "cat m | bash 3>& 0 <<'EOF'\nls\nEOF",
        "cat m | bash >&0 <<'EOF'\nbash <&1\nEOF",
        "cat m | bash 3>&$z <<'EOF'\nls\nEOF",
        "cat m | bash 3>/dev/stdin <<'EOF'\nls\nEOF",
        "cat m | bash 3<&0 <<'EOF'\nbash <&3\nEOF",
        "cat m | { exec 3<&0; true | bash <<'EOF'\nbash <&3\nEOF\n}",
        // The shell reads the pipe while it fills in the lines.
        "cat m | bash <<EOF\necho $(cat)\nEOF",
        "cat m | bash <<EOF\nA=\"`cat`\"\nEOF",
        "cat m | python3 - <<EOF\nprint('$(cat)')\nEOF",
        "cat m | python3 - <<EOF\nprint('${ cat; }')\nEOF",
        "cat m | python3 - \"$(cat)\" <<'EOF'\nprint(1)\nEOF",
        // Another program of the line reads it.
        "cat m | { python3 - <<'EOF'\nprint(1)\nEOF\nsh; }",
        "cat m | (python3 - <<'EOF'\nprint(1)\nEOF\nsh)",
        "cat m | while python3 - <<'EOF'\nprint(1)\nEOF\ndo sh; done",
        "cat m | python3 - <<'EOF' | sh\nprint(1)\nEOF",
        "cat m | python3 - <<'EOF' && cat n | sh\nprint(1)\nEOF",
        "python3() { sh <&3; }; cat m | python3 - <<'EOF'\nprint(1)\nEOF",
        "alias python3=sh; cat m | python3 - <<'EOF'\nprint(1)\nEOF",
        // Another shell runs the line: zsh joins the two.
        "zsh -c \"cat m | python3 - <<'EOF'\nprint(1)\nEOF\"",
        "Z=zsh; $Z -c \"cat m | python3 - <<'EOF'\nprint(1)\nEOF\"",
        "ssh h zsh <<'X'\ncat m | python3 - <<'EOF'\nprint(1)\nEOF\nX",
        // The lines themselves are dangerous, or not in the command.
        "cat m | python3 - <<'EOF'\nimport shutil; shutil.rmtree('/srv')\nEOF",
        "cat m | python3 - <<EOF\n$code\nEOF",
        "cat m | bash <<EOF\n$cmd\nEOF",
    ];
    all(dangerous.map(|command| keeps(command, Tier::Confirm)));
    all([keeps("cat m | bash <<'EOF'\nrm -rf /home\nEOF", Tier::Deny)]);
}
