//! "Use my real browser profile": a private copy of the user's own
//! Chrome/Chromium profile for one session.
//!
//! The live profile is only read, never launched or written: what a site
//! needs to know the user is signed in (cookies and local storage) is
//! copied into the session's temporary profile, which is deleted when the
//! session closes. Saved passwords (`Login Data`), autofill and payment
//! cards (`Web Data`), history, bookmarks, extensions and caches are never
//! copied. Symbolic links are not followed.
//!
//! Cookies stay encrypted the way the browser stored them; on Linux the
//! key is in the desktop keyring, so they open only where the launched
//! browser can reach the same keyring (the user's own desktop session).

use std::path::{Path, PathBuf};

/// Files and folders copied from the profile folder, relative to it.
const PROFILE_ITEMS: &[&str] = &[
    "Cookies",
    "Cookies-journal",
    "Network/Cookies",
    "Network/Cookies-journal",
    "Local Storage",
    "Preferences",
];
/// Copied from the user data folder itself (the browser's own settings,
/// which on some systems hold the key cookies are encrypted with).
const ROOT_ITEMS: &[&str] = &["Local State"];
/// Never copied, even if a future list named them: the user's secrets.
const NEVER: &[&str] = &[
    "Login Data",
    "Login Data-journal",
    "Login Data For Account",
    "Web Data",
    "Web Data-journal",
    "History",
];
/// The most a copy may take.
const MAX_COPY_BYTES: u64 = 512 * 1024 * 1024;

/// What was copied, for the note the model sees.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Copied {
    /// The profile folder the copy came from.
    pub from: PathBuf,
    pub files: usize,
    pub bytes: u64,
    /// Items that were left out (too large in total, unreadable).
    pub skipped: Vec<String>,
}

/// The usual user data folders of Chromium-family browsers, most likely
/// first, under `home`.
pub fn candidates(home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if cfg!(target_os = "macos") {
        let support = home.join("Library/Application Support");
        for name in [
            "Google/Chrome",
            "Chromium",
            "BraveSoftware/Brave-Browser",
            "Microsoft Edge",
        ] {
            out.push(support.join(name));
        }
    } else {
        let config = home.join(".config");
        for name in [
            "google-chrome",
            "chromium",
            "google-chrome-beta",
            "BraveSoftware/Brave-Browser",
            "microsoft-edge",
        ] {
            out.push(config.join(name));
        }
    }
    out
}

/// The profile folder to copy: `source/profile`, with `source` found among
/// [`candidates`] when not given.
pub fn locate(
    source: Option<&Path>,
    profile: &str,
    home: Option<&Path>,
) -> Result<PathBuf, String> {
    if profile.is_empty()
        || profile.contains('/')
        || profile.contains('\\')
        || profile == "."
        || profile == ".."
    {
        return Err(format!(
            "'{profile}' is not a profile folder name (such as Default)"
        ));
    }
    let roots: Vec<PathBuf> = match source {
        Some(dir) => vec![dir.to_path_buf()],
        None => home.map(candidates).unwrap_or_default(),
    };
    for root in &roots {
        let dir = root.join(profile);
        if dir.is_dir() {
            return Ok(dir);
        }
    }
    Err(match source {
        Some(dir) => format!(
            "no browser profile '{profile}' in {} (BROWSER_PROFILE_PATH should be the browser's \
             user data folder, such as ~/.config/google-chrome)",
            dir.display()
        ),
        None => format!(
            "no Chrome or Chromium profile '{profile}' was found in the usual places; set \
             BROWSER_PROFILE_PATH to the browser's user data folder"
        ),
    })
}

/// Copy the parts a signed-in session needs from `profile_dir` (inside a
/// user data folder) into `target` (a fresh user data folder): the profile
/// items under `target/<profile name>`, the root items under `target`.
pub fn copy(profile_dir: &Path, target: &Path) -> Result<Copied, String> {
    let name = profile_dir
        .file_name()
        .ok_or_else(|| format!("{} is not a profile folder", profile_dir.display()))?;
    let root = profile_dir
        .parent()
        .ok_or_else(|| format!("{} has no user data folder", profile_dir.display()))?;
    let mut copied = Copied {
        from: profile_dir.to_path_buf(),
        ..Default::default()
    };
    let into = target.join(name);
    make_private_dir(&into)?;
    for item in PROFILE_ITEMS {
        copy_item(&profile_dir.join(item), &into.join(item), item, &mut copied)?;
    }
    for item in ROOT_ITEMS {
        copy_item(&root.join(item), &target.join(item), item, &mut copied)?;
    }
    Ok(copied)
}

fn make_private_dir(dir: &Path) -> Result<(), String> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))
}

fn never(name: &str) -> bool {
    NEVER.iter().any(|n| name.eq_ignore_ascii_case(n))
}

fn copy_item(from: &Path, to: &Path, label: &str, copied: &mut Copied) -> Result<(), String> {
    // `symlink_metadata`: a link is not followed (it could point anywhere).
    let Ok(meta) = std::fs::symlink_metadata(from) else {
        return Ok(());
    };
    let name = from
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if never(&name) || meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        make_private_dir(to)?;
        let mut entries: Vec<_> = std::fs::read_dir(from)
            .map_err(|e| format!("cannot read {}: {e}", from.display()))?
            .filter_map(Result::ok)
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let child = entry.file_name();
            let child_label = format!("{label}/{}", child.to_string_lossy());
            copy_item(&entry.path(), &to.join(&child), &child_label, copied)?;
        }
        return Ok(());
    }
    if !meta.is_file() {
        return Ok(());
    }
    if copied.bytes + meta.len() > MAX_COPY_BYTES {
        copied
            .skipped
            .push(format!("{label} (the copy reached 512 MB)"));
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        make_private_dir(parent)?;
    }
    match std::fs::copy(from, to) {
        Ok(bytes) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o600));
            }
            copied.files += 1;
            copied.bytes += bytes;
        }
        Err(e) => copied.skipped.push(format!("{label} ({e})")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> oscar_testkit::TempDir {
        oscar_testkit::TempDir::new(&format!("profile-copy-{tag}"))
    }

    /// A fake user data folder (never a real profile).
    fn fake_user_data(root: &Path) -> PathBuf {
        let profile = root.join("Default");
        std::fs::create_dir_all(profile.join("Network")).unwrap();
        std::fs::create_dir_all(profile.join("Local Storage/leveldb")).unwrap();
        std::fs::create_dir_all(profile.join("Extensions/abc")).unwrap();
        std::fs::write(root.join("Local State"), b"{\"os_crypt\":{}}").unwrap();
        std::fs::write(root.join("SingletonLock"), b"lock").unwrap();
        std::fs::write(profile.join("Network/Cookies"), b"cookie-db").unwrap();
        std::fs::write(profile.join("Local Storage/leveldb/000003.log"), b"storage").unwrap();
        std::fs::write(profile.join("Preferences"), b"{}").unwrap();
        std::fs::write(profile.join("Login Data"), b"PASSWORDS").unwrap();
        std::fs::write(profile.join("Web Data"), b"CARDS").unwrap();
        std::fs::write(profile.join("History"), b"history").unwrap();
        std::fs::write(profile.join("Extensions/abc/x.js"), b"ext").unwrap();
        profile
    }

    #[test]
    fn only_cookies_and_storage_are_copied_privately() {
        let dir = scratch("copy");
        let source = dir.join("chrome");
        let profile = fake_user_data(&source);
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", profile.join("Local Storage/link")).unwrap();
        let target = dir.join("session");
        std::fs::create_dir_all(&target).unwrap();
        let copied = copy(&profile, &target).unwrap();
        assert_eq!(copied.files, 4, "{copied:?}");
        assert!(target.join("Default/Network/Cookies").is_file());
        assert!(
            target
                .join("Default/Local Storage/leveldb/000003.log")
                .is_file()
        );
        assert!(target.join("Default/Preferences").is_file());
        assert!(target.join("Local State").is_file());
        for never in [
            "Default/Login Data",
            "Default/Web Data",
            "Default/History",
            "Default/Extensions",
            "Default/Local Storage/link",
            "SingletonLock",
        ] {
            assert!(!target.join(never).exists(), "{never} was copied");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&target.join("Default")), 0o700);
            assert_eq!(mode(&target.join("Default/Network/Cookies")), 0o600);
        }
        // The source is untouched.
        assert_eq!(
            std::fs::read(profile.join("Login Data")).unwrap(),
            b"PASSWORDS"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn profiles_are_located_and_bad_names_refused() {
        let dir = scratch("locate");
        let home = dir.join("home");
        let chromium = home.join(".config/chromium");
        if cfg!(target_os = "macos") {
            return;
        }
        fake_user_data(&chromium);
        assert_eq!(
            locate(None, "Default", Some(&home)).unwrap(),
            chromium.join("Default")
        );
        assert!(locate(None, "Profile 9", Some(&home)).is_err());
        assert!(locate(Some(&chromium), "../x", None).is_err());
        assert_eq!(
            locate(Some(&chromium), "Default", None).unwrap(),
            chromium.join("Default")
        );
        assert!(
            locate(Some(&dir.join("nowhere")), "Default", None)
                .unwrap_err()
                .contains("BROWSER_PROFILE_PATH")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
