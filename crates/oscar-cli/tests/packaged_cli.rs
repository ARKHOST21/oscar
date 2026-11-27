//! An Oscar a system package manager installed (an Arch package, as
//! Omarchy ships its agents): `oscar update` and `oscar uninstall` leave the
//! binary to that manager and say how, instead of overwriting or deleting a
//! file it owns. A fake `pacman` on PATH claims the binary.

use std::process::Command;

fn oscar(dir: &std::path::Path, path: &str, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", path)
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .args(args)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

#[test]
fn a_package_managers_oscar_is_left_to_that_manager() {
    let dir = oscar_testkit::TempDir::new("packaged");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    let bin = dir.join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let pacman = bin.join("pacman");
    std::fs::write(
        &pacman,
        "#!/bin/sh\nif [ \"$1\" = \"-Qqo\" ]; then echo oscar-bin; exit 0; fi\nexit 1\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&pacman, std::fs::Permissions::from_mode(0o755)).unwrap();
    let with_pacman = format!("{}:/usr/bin:/bin", bin.display());

    // Updating: refused before anything is fetched, with pacman's way.
    let (ok, text) = oscar(&dir, &with_pacman, &["update", "--yes"]);
    assert!(!ok, "{text}");
    assert!(
        text.contains("installed as the pacman package `oscar-bin`")
            && text.contains("`sudo pacman -Syu` (on Omarchy: `omarchy update`)"),
        "{text}"
    );
    // Checking: the same words, and no failure.
    let (ok, text) = oscar(&dir, &with_pacman, &["update", "--check"]);
    assert!(ok, "{text}");
    assert!(
        text.contains("so that package manager updates it"),
        "{text}"
    );
    // Rolling back would swap pacman's file too.
    let (ok, _) = oscar(&dir, &with_pacman, &["update", "--rollback", "--yes"]);
    assert!(!ok);

    // Uninstalling: the binary stays, with pacman's way to remove it.
    let (ok, text) = oscar(&dir, &with_pacman, &["uninstall", "--dry-run"]);
    assert!(ok, "{text}");
    assert!(
        text.contains("stays: it belongs to the pacman package `oscar-bin`; remove it with `sudo pacman -R oscar-bin`"),
        "{text}"
    );
    assert!(!text.contains("the binary       "), "{text}");
    assert!(std::path::Path::new(env!("CARGO_BIN_EXE_oscar")).exists());

    // Without a package manager that owns it (dpkg may be there and say
    // no): Oscar's own binary, as before.
    let (ok, text) = oscar(&dir, "/usr/bin:/bin", &["uninstall", "--dry-run"]);
    assert!(ok, "{text}");
    assert!(text.contains("the binary       "), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}
