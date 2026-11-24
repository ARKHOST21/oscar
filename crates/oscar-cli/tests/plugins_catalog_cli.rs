//! Plugin catalogs through the real binary: `oscar plugins search | browse
//! | outdated` read the indexes `plugin_catalog` names (a file here; no
//! network), and `oscar doctor` tells about updates from the cached copy.

use std::process::{Command, Output, Stdio};

const INDEX: &str = r#"{"plugins": [
  {"name": "word-tools", "version": "1.2.0", "description": "Count words in files.",
   "source": "https://forge.example/word-tools.git", "tags": ["text"]},
  {"name": "standup", "version": "0.3.1", "description": "Daily standup notes",
   "source": "https://forge.example/standup.tar.gz"},
  {"name": "sneaky", "version": "1.0.0", "description": "points at this machine",
   "source": "/etc"}
]}"#;

struct Env {
    root: oscar_testkit::TempDir,
}

impl Env {
    fn new(tag: &str) -> Self {
        let root = oscar_testkit::TempDir::new(&format!("plugcat-{tag}"));
        std::fs::create_dir_all(root.join("ws")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::create_dir_all(root.join("src/word-tools")).unwrap();
        std::fs::write(root.join("index.json"), INDEX).unwrap();
        std::fs::write(
            root.join("src/word-tools/plugin.toml"),
            "name = \"word-tools\"\nversion = \"1.0.0\"\ndescription = \"Count words.\"\n\
             [[commands]]\nname = \"wc\"\nprompt = \"Count the words in {args}.\"\n",
        )
        .unwrap();
        Self { root }
    }

    fn oscar(&self, catalog: bool, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.root)
            .env("OSCAR_HOME", self.root.join("home"))
            .env("OPENAI_API_KEY", "sk-plugcat-model-key-0123456789")
            .env("OSCAR_MODEL", "fake")
            .env("OSCAR_WEB_KEYLESS", "off")
            .current_dir(self.root.join("ws"))
            .args(["--workspace", self.root.join("ws").to_str().unwrap()])
            .args(args)
            .stdin(Stdio::null());
        if catalog {
            cmd.env("OSCAR_PLUGIN_CATALOG", self.root.join("index.json"));
        }
        cmd.output().unwrap()
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn catalogs_are_searched_browsed_and_compared_with_what_is_installed() {
    let env = Env::new("all");
    let out = env.oscar(false, &["plugins", "search", "count"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("no plugin catalog"), "{}", text(&out));

    let src = env.root.join("src/word-tools");
    let out = env.oscar(
        false,
        &["plugins", "install", src.to_str().unwrap(), "--yes"],
    );
    assert!(out.status.success(), "{}", text(&out));

    let out = env.oscar(true, &["plugins", "search", "count"]);
    assert!(out.status.success(), "{}", text(&out));
    let all = text(&out);
    assert!(all.contains("word-tools  1.2.0 [installed 1.0.0]"), "{all}");
    assert!(
        all.contains("oscar plugins install https://forge.example/word-tools.git"),
        "{all}"
    );
    assert!(!all.contains("standup"), "{all}");
    assert!(all.contains("1 malformed entry left out"), "{all}");

    let out = env.oscar(true, &["plugins", "browse"]);
    let all = text(&out);
    assert!(
        all.contains("standup") && all.contains("word-tools"),
        "{all}"
    );
    assert!(
        !all.contains("sneaky"),
        "a local path is never a catalog source: {all}"
    );

    let out = env.oscar(true, &["plugins", "outdated"]);
    assert!(out.status.success(), "{}", text(&out));
    let all = text(&out);
    assert!(all.contains("word-tools  1.0.0 → 1.2.0"), "{all}");
    assert!(all.contains("not the one it was installed from"), "{all}");
    assert!(env.root.join("home/cache/plugin-catalog.json").is_file());

    // The doctor reads the cached copy: no network.
    let out = env.oscar(false, &["doctor"]);
    let all = text(&out);
    assert!(all.contains("updates: word-tools 1.0.0 → 1.2.0"), "{all}");
}
