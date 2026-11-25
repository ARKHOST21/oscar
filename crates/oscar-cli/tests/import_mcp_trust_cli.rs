//! `oscar import` from the previous agent's home adds its MCP servers
//! untrusted (their writes ask a person), shows what each runs or where it
//! connects before anything is written, and renames the variables their
//! headers read to `MCP_<SERVER>_*`, the only ones an untrusted server may
//! read. A fake previous home in a temp dir only.

use std::path::Path;
use std::process::{Command, Output, Stdio};

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn import(root: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", root.join("user"))
        .env("OSCAR_HOME", root.join("oscar-home"))
        .env("OSCAR_BUNDLED_SKILLS", root.join("bundled"))
        .current_dir(root)
        .stdin(Stdio::null())
        .arg("import")
        .arg("--from")
        .arg(root.join("previous"))
        .args(extra)
        .output()
        .unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn imported_servers_are_untrusted_shown_and_read_only_their_own_variables() {
    let dir = oscar_testkit::TempDir::new("import-mcp-trust");
    let root = dir.path();
    std::fs::create_dir_all(root.join("user")).unwrap();
    std::fs::create_dir_all(root.join("bundled")).unwrap();
    write(
        &root.join("previous/config.yaml"),
        r#"
mcp_servers:
  time:
    command: uvx
    args: ["mcp-server-time", "--local-timezone", "UTC"]
  linear:
    url: https://mcp.linear.example/mcp
    headers:
      Authorization: "Bearer ${OPENAI_API_KEY}"
      X-Team: "${MCP_LINEAR_TEAM}"
"#,
    );

    let out = import(root, &["--dry-run"]);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    for want in [
        "+ time (command uvx)",
        "untrusted: its writes ask a person",
        "runs: uvx mcp-server-time --local-timezone UTC",
        "+ linear (url https://mcp.linear.example/mcp)",
        "connects to: https://mcp.linear.example/mcp",
        "header Authorization: Bearer ${MCP_LINEAR_OPENAI_API_KEY}",
        "now reads ${MCP_LINEAR_OPENAI_API_KEY}",
    ] {
        assert!(shown.contains(want), "missing {want}:\n{shown}");
    }
    assert!(!root.join("oscar-home/mcp.json").exists());

    let out = import(root, &["--apply"]);
    assert!(out.status.success(), "{}", text(&out));
    let mcp: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("oscar-home/mcp.json")).unwrap())
            .unwrap();
    for name in ["time", "linear"] {
        assert_eq!(mcp["servers"][name]["trust"], "untrusted", "{name}: {mcp}");
    }
    let headers = &mcp["servers"]["linear"]["headers"];
    assert_eq!(
        headers["Authorization"],
        "Bearer ${MCP_LINEAR_OPENAI_API_KEY}"
    );
    // Already its own: kept as written.
    assert_eq!(headers["X-Team"], "${MCP_LINEAR_TEAM}");
    assert!(!mcp.to_string().contains("${OPENAI_API_KEY}"), "{mcp}");

    // Vouching for one later: `oscar mcp trust`, and back with `untrust`.
    let mcp_cmd = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_oscar"))
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", root.join("user"))
            .env("OSCAR_HOME", root.join("oscar-home"))
            .current_dir(root)
            .stdin(Stdio::null())
            .arg("mcp")
            .args(args)
            .output()
            .unwrap()
    };
    let read = || -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(root.join("oscar-home/mcp.json")).unwrap())
            .unwrap()
    };
    let out = mcp_cmd(&["trust", "linear"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("linear is trusted"), "{}", text(&out));
    let after = read();
    assert!(after["servers"]["linear"].get("trust").is_none(), "{after}");
    assert_eq!(after["servers"]["time"]["trust"], "untrusted", "{after}");
    assert_eq!(after["servers"]["linear"]["headers"], *headers);
    let out = mcp_cmd(&["untrust", "linear"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(read()["servers"]["linear"]["trust"], "untrusted");
    let out = mcp_cmd(&["trust", "nothing-here"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("not in mcp.json"), "{}", text(&out));
}
