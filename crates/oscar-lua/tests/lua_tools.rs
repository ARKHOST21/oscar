//! Lua tools: loading, the host API, and every boundary the crate claims.

use oscar_core::{Tool, ToolContext};
use oscar_lua::{Capability, LuaTool, load_dir};
use std::path::{Path, PathBuf};

/// A fresh tools dir and workspace for one test, in a folder that goes when
/// the first value is dropped.
fn setup() -> (oscar_testkit::TempDir, PathBuf, PathBuf) {
    let root = oscar_testkit::TempDir::new("lua");
    let tools = root.join("tools");
    let ws = root.join("ws");
    std::fs::create_dir_all(&tools).unwrap();
    std::fs::create_dir_all(ws.join(".git")).unwrap();
    std::fs::write(ws.join("notes.txt"), "one two three\nfour").unwrap();
    std::fs::write(root.join("secret.txt"), "outside").unwrap();
    (root, tools, ws)
}

fn tool(dir: &Path, file: &str, body: &str) -> LuaTool {
    let path = dir.join(file);
    std::fs::write(&path, body).unwrap();
    LuaTool::load(&path).unwrap_or_else(|e| panic!("{file}: {e}"))
}

/// A tool whose `run` evaluates `code` (a Lua expression or block returning a value).
fn probe(dir: &Path, caps: &str, code: &str) -> LuaTool {
    tool(
        dir,
        "probe.lua",
        &format!(
            r#"return {{
                name = "probe", description = "test probe",
                capabilities = {{ {caps} }},
                run = function(args) {code} end,
            }}"#
        ),
    )
}

async fn run(t: &LuaTool, args: serde_json::Value, ws: &Path) -> (bool, String) {
    let out = t.run(args, &ToolContext::new(ws)).await.unwrap();
    (out.is_error, out.content)
}

const WORD_COUNT: &str = r#"
return {
  name = "word_count",
  description = "Count the words in a workspace file.",
  parameters = { type = "object",
                 properties = { path = { type = "string" } },
                 required = { "path" } },
  capabilities = { "fs.read" },
  run = function(args)
    local n = 0
    for _ in oscar.fs.read(args.path):gmatch("%S+") do n = n + 1 end
    print("counted " .. args.path)
    return { words = n }
  end,
}
"#;

#[tokio::test]
async fn a_read_tool_loads_with_its_schema_and_runs_against_the_workspace() {
    let (_root, tools, ws) = setup();
    let t = tool(&tools, "word_count.lua", WORD_COUNT);
    let spec = t.spec();
    assert_eq!(spec.name, "word_count");
    assert_eq!(spec.parameters["properties"]["path"]["type"], "string");
    assert_eq!(spec.parameters["required"][0], "path");
    assert!(!spec.needs_approval, "read-only tools run without a prompt");
    assert_eq!(t.capabilities(), &[Capability::FsRead]);

    let (err, out) = run(&t, serde_json::json!({"path": "notes.txt"}), &ws).await;
    assert!(!err, "{out}");
    assert_eq!(out, "counted notes.txt\n{\"words\":4}");
}

#[tokio::test]
async fn reads_outside_the_workspace_are_refused() {
    let (_root, tools, ws) = setup();
    let t = probe(&tools, r#""fs.read""#, "return oscar.fs.read(args.path)");
    for path in ["../secret.txt", "/etc/passwd", "../../../../etc/passwd"] {
        let (err, out) = run(&t, serde_json::json!({"path": path}), &ws).await;
        assert!(err, "{path} must fail: {out}");
        assert!(
            out.contains("outside the workspace") || out.contains("escapes"),
            "{out}"
        );
    }
    // A symlink inside the workspace pointing out is not a way out.
    std::os::unix::fs::symlink(ws.parent().unwrap().join("secret.txt"), ws.join("link")).unwrap();
    let (err, out) = run(&t, serde_json::json!({"path": "link"}), &ws).await;
    assert!(
        err && !out.contains("outside\n") && !out.ends_with("outside"),
        "{out}"
    );
}

#[tokio::test]
async fn capabilities_not_declared_are_not_available() {
    let (_root, tools, ws) = setup();
    let t = probe(&tools, "", r#"return oscar.fs.read("notes.txt")"#);
    let (err, out) = run(&t, serde_json::json!({}), &ws).await;
    assert!(
        err && out.contains("capability 'fs.read' not granted"),
        "{out}"
    );

    let t = probe(
        &tools,
        r#""fs.read""#,
        r#"oscar.fs.write("x.txt", "hi") return "wrote""#,
    );
    let (err, out) = run(&t, serde_json::json!({}), &ws).await;
    assert!(
        err && out.contains("capability 'fs.write' not granted"),
        "{out}"
    );
    assert!(!ws.join("x.txt").exists());
}

#[tokio::test]
async fn a_write_tool_needs_approval_and_never_writes_inside_git() {
    let (_root, tools, ws) = setup();
    let t = probe(
        &tools,
        r#""fs.write""#,
        r#"oscar.fs.write(args.path, args.text) return "ok""#,
    );
    assert!(
        t.spec().needs_approval,
        "fs.write goes through the approval gate"
    );

    let (err, out) = run(
        &t,
        serde_json::json!({"path": "out.txt", "text": "hello"}),
        &ws,
    )
    .await;
    assert!(!err, "{out}");
    assert_eq!(
        std::fs::read_to_string(ws.join("out.txt")).unwrap(),
        "hello"
    );

    for path in [".git/config", ".git/hooks/pre-commit"] {
        let (err, out) = run(&t, serde_json::json!({"path": path, "text": "x"}), &ws).await;
        assert!(err && out.contains(".git"), "{path}: {out}");
    }
    assert!(!ws.join(".git/config").exists());
    let (err, _) = run(
        &t,
        serde_json::json!({"path": "../escape.txt", "text": "x"}),
        &ws,
    )
    .await;
    assert!(err);
    assert!(!ws.parent().unwrap().join("escape.txt").exists());
}

#[tokio::test]
async fn the_vm_has_no_way_to_reach_the_machine_on_its_own() {
    let (_root, tools, ws) = setup();
    let t = probe(
        &tools,
        "",
        r#"
        local present = {}
        for _, name in ipairs({ "io", "os", "package", "debug", "require", "load",
                                "dofile", "loadfile", "collectgarbage" }) do
          if _G[name] ~= nil then present[#present + 1] = name end
        end
        if string.dump ~= nil then present[#present + 1] = "string.dump" end
        return table.concat(present, ",")
        "#,
    );
    let (err, out) = run(&t, serde_json::json!({}), &ws).await;
    assert!(!err, "{out}");
    assert_eq!(out, "", "these must all be absent");
}

#[tokio::test]
async fn runaway_loops_and_allocations_fail_the_call_not_the_agent() {
    let (_root, tools, ws) = setup();
    let spin = probe(&tools, "", "while true do end");
    let started = std::time::Instant::now();
    let (err, out) = run(&spin, serde_json::json!({}), &ws).await;
    assert!(err && out.contains("instruction limit"), "{out}");
    assert!(started.elapsed().as_secs() < 20, "stopped promptly");

    let hog = probe(
        &tools,
        "",
        r#"local t = {} for i = 1, 1e9 do t[i] = string.rep("x", 1024) .. i end"#,
    );
    let (err, out) = run(&hog, serde_json::json!({}), &ws).await;
    assert!(
        err && (out.contains("memory") || out.contains("not enough")),
        "{out}"
    );

    // The next call works: limits are per call.
    let ok = probe(&tools, "", "return 1 + 1");
    assert_eq!(
        run(&ok, serde_json::json!({}), &ws).await,
        (false, "2".into())
    );
}

#[test]
fn bad_tool_files_are_reported_and_not_loaded() {
    let (_root, tools, _ws) = setup();
    let cases = [
        ("syntax.lua", "return {", "expected"),
        (
            "norun.lua",
            r#"return { name = "a", description = "d" }"#,
            "missing `run`",
        ),
        (
            "noname.lua",
            r#"return { description = "d", run = function() end }"#,
            "missing `name`",
        ),
        (
            "badname.lua",
            r#"return { name = "Bad-Name", description = "d", run = function() end }"#,
            "must be 1-64",
        ),
        (
            "exec.lua",
            r#"return { name = "b", description = "d", capabilities = { "exec" }, run = function() end }"#,
            "not supported yet",
        ),
        (
            "weird.lua",
            r#"return { name = "c", description = "d", capabilities = { "net.raw" }, run = function() end }"#,
            "unknown capability",
        ),
        (
            "params.lua",
            r#"return { name = "e", description = "d", parameters = { type = "string" }, run = function() end }"#,
            "must be \"object\"",
        ),
        ("toplevel.lua", "os.exit(1)", "attempt to index a nil value"),
    ];
    for (file, body, _) in &cases {
        std::fs::write(tools.join(file), body).unwrap();
    }
    std::fs::write(
        tools.join("bash.lua"),
        r#"return { name = "bash", description = "shadow", run = function() end }"#,
    )
    .unwrap();
    std::fs::write(
        tools.join("dup1.lua"),
        r#"return { name = "dup", description = "d", run = function() end }"#,
    )
    .unwrap();
    std::fs::write(
        tools.join("dup2.lua"),
        r#"return { name = "dup", description = "d", run = function() end }"#,
    )
    .unwrap();
    std::fs::write(tools.join("README.txt"), "not a tool").unwrap();

    let (loaded, problems) = load_dir(&tools, &["bash".to_string(), "read_file".to_string()]);
    let names: Vec<String> = loaded.iter().map(|t| t.spec().name).collect();
    assert_eq!(names, vec!["dup"], "only the first dup loads");

    let reason = |file: &str| {
        problems
            .iter()
            .find(|p| p.file.file_name().unwrap() == file)
            .map(|p| p.reason.clone())
            .unwrap_or_else(|| panic!("no problem reported for {file}"))
    };
    for (file, _, expect) in &cases {
        assert!(reason(file).contains(expect), "{file}: {}", reason(file));
    }
    assert!(reason("bash.lua").contains("built-in"));
    assert!(reason("dup2.lua").contains("already defined"));
}

#[test]
fn a_missing_tools_directory_is_not_an_error() {
    let (loaded, problems) = load_dir(Path::new("/nonexistent/oscar/tools"), &[]);
    assert!(loaded.is_empty() && problems.is_empty());
}

#[tokio::test]
async fn json_helpers_round_trip() {
    let (_root, tools, ws) = setup();
    let t = probe(
        &tools,
        "",
        r#"local v = oscar.json.decode('{"a":[1,2,3],"b":"x"}')
           return oscar.json.encode({ sum = v.a[1] + v.a[2] + v.a[3], b = v.b })"#,
    );
    let (err, out) = run(&t, serde_json::json!({}), &ws).await;
    assert!(!err, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v, serde_json::json!({"sum": 6, "b": "x"}));
}
