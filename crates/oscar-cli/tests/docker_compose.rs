//! The shipped `compose.yaml` and `Dockerfile`, read as text: every
//! service runs as the image's unprivileged user with a read-only root and
//! no capabilities, keys come only from an env file (never the compose
//! file), the API is opt-in and published on loopback, and each service
//! has a health check. Nothing is built or started.

use std::path::PathBuf;

fn repo_file(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The lines of `text` without comments (whole-line or trailing).
fn code_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| match line.find(" #") {
            Some(at) if !line[..at].contains('"') => line[..at].to_string(),
            _ => line.to_string(),
        })
        .filter(|line| !line.trim_start().starts_with('#') && !line.trim().is_empty())
        .collect()
}

/// The block of a top-level-in-`services` key: its lines up to the next
/// key at the same indentation.
fn service(text: &str, name: &str) -> Vec<String> {
    let lines = code_lines(text);
    let start = lines
        .iter()
        .position(|l| l == &format!("  {name}:"))
        .unwrap_or_else(|| panic!("no service {name}"));
    lines[start + 1..]
        .iter()
        .take_while(|l| l.starts_with("    "))
        .cloned()
        .collect()
}

#[test]
fn compose_runs_unprivileged_with_keys_from_an_env_file_only() {
    let compose = repo_file("compose.yaml");
    let dockerfile = repo_file("Dockerfile");
    let code = code_lines(&compose);
    let joined = code.join("\n");

    // The image's user is the compose file's user, and never root.
    assert!(
        dockerfile.contains("adduser -S -D -u 10001"),
        "{dockerfile}"
    );
    assert!(dockerfile.contains("\nUSER oscar\n"), "{dockerfile}");
    assert!(joined.contains("user: \"10001:10001\""), "{joined}");
    assert!(!joined.contains("user: \"0") && !joined.contains("user: root"));
    assert!(!joined.contains("privileged: true"));

    // Hardening shared by every service (the `x-oscar` anchor).
    for needle in [
        "read_only: true",
        "cap_drop: [ALL]",
        "no-new-privileges:true",
        "init: true",
        "restart: unless-stopped",
        "- /tmp:",
    ] {
        assert!(joined.contains(needle), "missing {needle}:\n{joined}");
    }
    for name in ["gateway", "api"] {
        let block = service(&compose, name);
        assert!(
            block.iter().any(|l| l.trim() == "<<: *oscar"),
            "{name} does not take the shared settings: {block:?}"
        );
        assert!(
            block.iter().any(|l| l.trim() == "healthcheck:"),
            "{name} has no health check: {block:?}"
        );
    }

    // Keys: an env file named here, its values nowhere in this file.
    assert!(joined.contains("env_file:") && joined.contains("./oscar.env"));
    assert!(
        !joined.contains("environment:"),
        "variables belong in oscar.env, not compose.yaml"
    );
    for line in &code {
        let upper = line.to_ascii_uppercase();
        for word in ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSPHRASE"] {
            assert!(
                !(upper.contains(word) && line.contains('=')),
                "looks like a secret value: {line}"
            );
        }
        assert!(
            oscar_core::secret::looks_like_secret(line).is_none(),
            "looks like a secret: {line}"
        );
    }
    // The env file never enters git or the image's build context.
    for ignore in [".gitignore", ".dockerignore"] {
        assert!(
            repo_file(ignore).lines().any(|l| l.trim() == "oscar.env"),
            "{ignore} must list oscar.env"
        );
    }

    // The gateway drains on stop and is checked without network calls.
    let gateway = service(&compose, "gateway").join("\n");
    assert!(gateway.contains("[\"gateway\", \"serve\"]"), "{gateway}");
    assert!(gateway.contains("stop_grace_period: 90s"), "{gateway}");
    assert!(
        gateway.contains("[\"CMD\", \"oscar\", \"-q\", \"doctor\"]"),
        "{gateway}"
    );
    assert!(!gateway.contains("--probe"), "{gateway}");

    // The API: only with its profile, on loopback, health without a key.
    let api = service(&compose, "api").join("\n");
    assert!(api.contains("profiles: [\"api\"]"), "{api}");
    assert!(api.contains("\"--public\""), "{api}");
    assert!(api.contains("\"127.0.0.1:8642:8642\""), "{api}");
    assert!(api.contains("http://127.0.0.1:8642/health"), "{api}");
    for line in code.iter().filter(|l| l.trim_start().starts_with("- \"")) {
        if line.contains(":8642") {
            assert!(
                line.contains("127.0.0.1:"),
                "published beyond loopback: {line}"
            );
        }
    }
}
