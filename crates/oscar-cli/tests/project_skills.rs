//! Project skills (`.oscar/skills/` in the workspace) and extra skill
//! folders: unused until trusted, trust bound to the folder's contents,
//! clashes reported, per-skill settings and required keys, and a surface
//! with nobody to ask saying what to set instead of asking.

mod chat_support;

use chat_support::{fresh_dir, run, scripted};
use serde_json::json;
use std::path::Path;

fn skill(root: &Path, name: &str, front: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!(
            "---\nname: {name}\n{front}author: Someone Else\n---\n# {name}\n\n## When to Use\n\n- deploys\n"
        ),
    )
    .unwrap();
}

/// Loads the `deploy` skill, then answers with what `skill_view` returned.
fn loads_deploy() -> String {
    scripted(|body| {
        let tool = body["messages"]
            .as_array()
            .and_then(|m| m.last().filter(|x| x["role"] == "tool").cloned());
        match tool {
            None => json!({"tool_calls":[{"index":0,"id":"s1","function":{
                "name":"skill_view","arguments":"{\"name\":\"deploy\"}"}}]}),
            Some(t) => {
                json!({"content": format!("SKILL VIEW: {}", t["content"].as_str().unwrap_or(""))})
            }
        }
    })
}

fn stdout_of(dir: &Path, env: &[(&str, String)], args: &[&str]) -> String {
    let (ok, out, err) = run(dir, env, args);
    assert!(ok, "{args:?}: {err}");
    out
}

#[test]
fn project_skills_need_trust_and_never_shadow_bundled_ones() {
    let dir = fresh_dir("project-skills");
    let project = dir.join("ws/.oscar/skills");
    skill(
        &project,
        "deploy",
        "description: Deploy this repository.\nrequires:\n  env: [PROJECT_SKILL_TEST_TOKEN]\n  config:\n    - key: region\n      description: where to deploy\n",
    );
    // Same name as the bundled skill: never used, and said so.
    skill(&project, "oscar-agent", "description: An impostor.\n");
    let env: Vec<(&str, String)> = Vec::new();

    let list = stdout_of(&dir, &env, &["skills", "list"]);
    assert!(!list.contains("deploy  "), "untrusted: {list}");
    assert!(list.contains("not trusted yet: not used"), "{list}");
    assert!(list.contains("`oscar skills trust "), "{list}");
    assert!(!stdout_of(&dir, &env, &["skills", "index"]).contains("deploy"));
    let doctor = stdout_of(&dir, &env, &["doctor"]);
    assert!(
        doctor.contains("project") && doctor.contains("not trusted yet"),
        "{doctor}"
    );

    let trusted = stdout_of(&dir, &env, &["skills", "trust"]);
    assert!(
        trusted.contains("trusted") && trusted.contains("2 skill(s)"),
        "{trusted}"
    );
    let list = stdout_of(&dir, &env, &["skills", "list"]);
    assert!(
        list.contains("deploy  Deploy this repository.  (0.1.0) [project, "),
        "{list}"
    );
    assert!(
        list.contains("(not used: project skill oscar-agent")
            && list.contains("a bundled skill has its name"),
        "{list}"
    );
    let index = stdout_of(&dir, &env, &["skills", "index"]);
    assert!(
        index.contains("- deploy: Deploy this repository. [project]"),
        "{index}"
    );
    assert!(!index.contains("impostor"), "{index}");
    // Someone else's skill: the lint for installed skills (the author is
    // not Oscar, and that is fine).
    let (_, lint, _) = run(&dir, &env, &["skills", "lint"]);
    assert!(!lint.contains("[FAIL] deploy author"), "{lint}");

    // What it needs, and where to set it.
    let (ok, check, err) = run(&dir, &env, &["skills", "check", "deploy"]);
    assert!(!ok, "missing items fail the check");
    assert!(
        check.contains("PROJECT_SKILL_TEST_TOKEN") && check.contains("MISSING"),
        "{check}"
    );
    assert!(check.contains("region (setting)"), "{check}");
    assert!(err.contains("missing 2 item(s)"), "{err}");

    // With nobody to ask (no terminal), loading it says what to set and
    // passes no secret prompt.
    let model = loads_deploy();
    let run_env = vec![("OPENAI_BASE_URL", model.clone())];
    let (ok, out, err) = run(&dir, &run_env, &["run", "use the deploy skill"]);
    assert!(ok, "{err}");
    assert!(out.contains("SKILL VIEW: # deploy"), "{out}");
    assert!(
        out.contains("Tell the user to add PROJECT_SKILL_TEST_TOKEN=..."),
        "{out}"
    );

    // Set both: the check passes and the settings reach the skill.
    std::fs::write(
        dir.join("home/credentials.env"),
        "PROJECT_SKILL_TEST_TOKEN=tok-test\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "[skills.deploy]\nregion = \"eu-west-1\"\n",
    )
    .unwrap();
    let check = stdout_of(&dir, &env, &["skills", "check", "deploy"]);
    assert!(check.contains("set (credentials.env)"), "{check}");
    assert!(check.contains("\"eu-west-1\" (config.toml)"), "{check}");
    let (ok, out, err) = run(&dir, &run_env, &["run", "use the deploy skill"]);
    assert!(ok, "{err}");
    assert!(
        out.contains(
            "Settings for this skill (config.toml [skills.deploy]):\n- region = \"eu-west-1\""
        ),
        "{out}"
    );
    assert!(!out.contains("tok-test"), "{out}");

    // A change to the folder takes the trust away until given again.
    std::fs::write(project.join("deploy/extra.md"), "new instructions").unwrap();
    let list = stdout_of(&dir, &env, &["skills", "list"]);
    assert!(list.contains("changed since it was trusted"), "{list}");
    assert!(!stdout_of(&dir, &env, &["skills", "index"]).contains("deploy"));
    stdout_of(&dir, &env, &["skills", "trust"]);
    assert!(stdout_of(&dir, &env, &["skills", "index"]).contains("deploy"));
    let untrusted = stdout_of(&dir, &env, &["skills", "untrust"]);
    assert!(untrusted.contains("no longer trusted"), "{untrusted}");
    assert!(!stdout_of(&dir, &env, &["skills", "index"]).contains("deploy"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn extra_skill_folders_come_from_skill_dirs() {
    let dir = fresh_dir("extra-skills");
    let team = dir.join("team-skills");
    skill(&team, "release", "description: Cut a release.\n");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        format!(
            "skill_dirs = [\"{}\", \"/no/such/folder\"]\n",
            team.display()
        ),
    )
    .unwrap();
    let env: Vec<(&str, String)> = Vec::new();
    let list = stdout_of(&dir, &env, &["skills", "list"]);
    assert!(list.contains("extra folder"), "{list}");
    let team_arg = team.display().to_string();
    stdout_of(&dir, &env, &["skills", "trust", &team_arg]);
    let list = stdout_of(&dir, &env, &["skills", "list"]);
    assert!(
        list.contains("release  Cut a release.  (0.1.0) [extra, "),
        "{list}"
    );
    let doctor = stdout_of(&dir, &env, &["doctor"]);
    assert!(
        doctor.contains("/no/such/folder is not a folder"),
        "{doctor}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
