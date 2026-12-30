//! `oscar import claude-code|codex|grok-build` against fake agent folders made
//! here (never the real ones): instruction files become a note, MCP servers
//! arrive untrusted and off without their secrets, skills and commands
//! become proposals, and credential files are never opened.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const CRED_CANARY: &str = "CREDENTIALS-CANARY-never-read-0001";
const GH_TOKEN: &str = "ghp_IMPORTAGENTS000000000000000000000001";
const LINEAR_KEY: &str = "lin_api_IMPORTAGENTS0000000000000000002";
const NOTE_KEY: &str = "sk-ant-api03-IMPORTAGENTSNOTE000000000000003";

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

struct Env {
    _dir: oscar_testkit::TempDir,
    root: PathBuf,
    user: PathBuf,
    home: PathBuf,
    workspace: PathBuf,
}

impl Env {
    fn new(tag: &str) -> Self {
        let dir = oscar_testkit::TempDir::new(&format!("import-agents-{tag}"));
        let root = dir.path().to_path_buf();
        let env = Self {
            _dir: dir,
            user: root.join("user"),
            home: root.join("oscar-home"),
            workspace: root.join("project"),
            root,
        };
        std::fs::create_dir_all(&env.workspace).unwrap();
        std::fs::create_dir_all(env.root.join("bundled")).unwrap();
        env
    }

    fn oscar(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_oscar"))
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &self.user)
            .env("OSCAR_HOME", &self.home)
            .env("OSCAR_BUNDLED_SKILLS", self.root.join("bundled"))
            .current_dir(&self.workspace)
            .stdin(Stdio::null())
            .args(args)
            .output()
            .unwrap()
    }

    /// Every file Oscar wrote, as one string.
    fn written(&self) -> String {
        let mut out = String::new();
        let mut stack = vec![self.home.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if let Ok(text) = std::fs::read_to_string(&path) {
                    out.push_str(&text);
                }
            }
        }
        out
    }

    fn proposals(&self) -> Vec<serde_json::Value> {
        let dir = self.home.join("skills").join(".proposals");
        let mut out: Vec<serde_json::Value> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .map(|e| serde_json::from_str(&std::fs::read_to_string(e.path()).unwrap()).unwrap())
            .collect();
        out.sort_by_key(|p| p["name"].as_str().unwrap_or_default().to_string());
        out
    }

    fn mcp(&self) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(self.home.join("mcp.json")).unwrap()).unwrap()
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn claude(env: &Env) {
    let c = env.user.join(".claude");
    write(
        &c.join("CLAUDE.md"),
        &format!("Always answer in British English.\nMy key is {NOTE_KEY} (oops).\n"),
    );
    write(
        &c.join(".credentials.json"),
        &format!("{{\"claudeAiOauth\": {{\"accessToken\": \"{CRED_CANARY}\"}}}}"),
    );
    write(
        &c.join("settings.json"),
        r#"{"permissions": {"allow": ["Bash(npm test:*)"]}, "hooks": {}}"#,
    );
    write(
        &env.user.join(".claude.json"),
        &format!(
            r#"{{"mcpServers": {{
                "github": {{"command": "npx", "args": ["-y", "gh-mcp"],
                            "env": {{"GITHUB_TOKEN": "{GH_TOKEN}", "MODE": "read"}}}},
                "linear": {{"type": "http", "url": "https://mcp.linear.app/mcp",
                            "headers": {{"Authorization": "Bearer {LINEAR_KEY}"}}}}
            }}}}"#
        ),
    );
    write(
        &c.join("commands").join("review.md"),
        "---\ndescription: Review the staged changes\n---\nReview the diff for $ARGUMENTS.\n",
    );
    write(
        &c.join("skills").join("deploy").join("SKILL.md"),
        "---\nname: deploy\ndescription: Deploy the site to staging and check it\n---\n# Deploy\n\nRun the deploy, then check the health page.\n",
    );
    write(
        &c.join("skills/deploy/references/hosts.md"),
        "Staging is staging.example.org.\n",
    );
    write(
        &c.join("skills/deploy/scripts/run.sh"),
        "#!/bin/sh\necho deploy\n",
    );
    write(&c.join("agents").join("helper.md"), "a subagent\n");
    write(&env.workspace.join("CLAUDE.md"), "Project rules.\n");
}

#[test]
fn claude_code_comes_over_without_its_secrets() {
    let env = Env::new("claude");
    claude(&env);

    // A dry run shows everything and writes nothing.
    let out = env.oscar(&["import", "claude-code", "--dry-run"]);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    for want in [
        "~/.claude/CLAUDE.md",
        "+ github",
        "+ linear",
        "+ deploy",
        "+ review",
        "GITHUB_TOKEN not copied",
        "${MCP_LINEAR_AUTHORIZATION}",
        "scripts/run.sh",
        "subagents",
        "permissions",
        "read by Oscar already",
    ] {
        assert!(shown.contains(want), "missing {want}: {shown}");
    }
    assert!(!env.home.join("mcp.json").exists());
    assert!(env.proposals().is_empty());

    // Without --apply and without a terminal, nothing is written either.
    let out = env.oscar(&["import", "claude-code"]);
    assert!(text(&out).contains("run again with --apply"));
    assert!(!env.home.join("mcp.json").exists());

    let out = env.oscar(&["import", "claude-code", "--apply"]);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    let mcp = env.mcp();
    let github = &mcp["servers"]["github"];
    assert_eq!(github["trust"], "untrusted");
    assert_eq!(github["enabled"], false);
    assert_eq!(github["env"]["MODE"], "read");
    assert!(github["env"].get("GITHUB_TOKEN").is_none());
    assert_eq!(
        mcp["servers"]["linear"]["headers"]["Authorization"],
        "${MCP_LINEAR_AUTHORIZATION}"
    );
    let proposals = env.proposals();
    let names: Vec<&str> = proposals
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["deploy", "review"]);
    for p in &proposals {
        assert_eq!(p["source"], "import:claude-code");
        let description = p["description"].as_str().unwrap();
        assert!(
            description.ends_with('.') && description.len() <= 60,
            "{description}"
        );
    }
    assert_eq!(proposals[0]["files"][0]["path"], "references/hosts.md");
    assert!(
        proposals[1]["body"]
            .as_str()
            .unwrap()
            .contains("$ARGUMENTS")
    );
    // Nothing became a skill on its own.
    assert!(!env.home.join("skills").join("deploy").exists());
    // The instructions wait as a note, the key in them masked.
    let note = std::fs::read_to_string(
        env.home
            .join("import-leftovers")
            .join("claude-code-instructions.md"),
    )
    .unwrap();
    assert!(note.contains("British English"));
    assert!(!note.contains(NOTE_KEY));
    // No secret anywhere: not printed, not written.
    let everything = format!("{shown}{}", env.written());
    for secret in [CRED_CANARY, GH_TOKEN, LINEAR_KEY, NOTE_KEY] {
        assert!(!everything.contains(secret), "{secret} leaked");
    }

    // Importing again: what is there already is skipped.
    let out = env.oscar(&["import", "claude-code", "--dry-run"]);
    let shown = text(&out);
    assert!(
        shown.contains("Oscar already has a server with this name"),
        "{shown}"
    );
    assert!(
        shown.contains("a proposal with this name is waiting already"),
        "{shown}"
    );

    // Switched on by hand, still untrusted.
    let out = env.oscar(&["mcp", "enable", "github"]);
    assert!(text(&out).contains("untrusted"), "{}", text(&out));
    assert!(env.mcp()["servers"]["github"].get("enabled").is_none());
}

#[test]
fn codex_and_cursor_map_their_own_files() {
    let env = Env::new("codex-cursor");
    let x = env.user.join(".codex");
    write(
        &x.join("auth.json"),
        &format!("{{\"token\": \"{CRED_CANARY}\"}}"),
    );
    write(&x.join("AGENTS.md"), "Prefer small commits.\n");
    write(
        &x.join("config.toml"),
        "model = \"o3\"\n\n[mcp_servers.docs]\ncommand = \"docs-mcp\"\nargs = [\"--stdio\"]\n\n[mcp_servers.docs.env]\nLEVEL = \"2\"\n",
    );
    write(
        &x.join("prompts").join("fix-tests.md"),
        "Fix the failing tests.\n",
    );
    let out = env.oscar(&["import", "codex", "--apply"]);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert!(shown.contains("model and provider settings"), "{shown}");
    let docs = &env.mcp()["servers"]["docs"];
    assert_eq!(docs["command"], "docs-mcp");
    assert_eq!(docs["env"]["LEVEL"], "2");
    assert_eq!(docs["trust"], "untrusted");
    assert_eq!(env.proposals()[0]["name"], "fix-tests");
    assert!(
        env.home
            .join("import-leftovers/codex-instructions.md")
            .exists()
    );

    let c = env.user.join(".cursor");
    write(
        &c.join("cli-config.json"),
        &format!("{{\"token\": \"{CRED_CANARY}\"}}"),
    );
    write(
        &c.join("mcp.json"),
        r#"{"mcpServers": {"browser": {"url": "https://mcp.example.org/mcp"}}}"#,
    );
    write(
        &c.join("rules").join("style.mdc"),
        "---\nalwaysApply: true\nglobs: \"*.rs\"\n---\nUse early returns.\n",
    );
    // Cursor is Grok Build now: both names read the same folder.
    let plan = env.oscar(&["import", "cursor", "--dry-run"]);
    assert!(text(&plan).contains("Grok Build"), "{}", text(&plan));
    let out = env.oscar(&["import", "grok-build", "--apply"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        env.mcp()["servers"]["browser"]["url"],
        "https://mcp.example.org/mcp"
    );
    let note =
        std::fs::read_to_string(env.home.join("import-leftovers/cursor-instructions.md")).unwrap();
    assert!(note.contains("Use early returns.") && !note.contains("alwaysApply"));
    assert!(!env.written().contains(CRED_CANARY));

    // Keys never come from another agent.
    let out = env.oscar(&["import", "codex", "--keys"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("never imported"), "{}", text(&out));
    // An unknown agent, or a missing folder, says so.
    assert!(text(&env.oscar(&["import", "windsurf"])).contains("not an agent"));
}
