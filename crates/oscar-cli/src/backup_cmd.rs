//! `oscar backup` and `oscar restore`: Oscar's home as one `.tar.gz`.
//!
//! The archive holds `OSCAR-BACKUP.json` (format, Oscar's version, the
//! date, the profile, whether secrets are inside) and the home's files
//! under `home/`. Left out: caches and what Oscar rebuilds by itself
//! (`cache/`, `skills-bundled/`, `logs/`, `mcp/cache/`, SQLite's `-wal` /
//! `-shm` files — each database is copied through SQLite as one consistent
//! snapshot), the other profiles (`profiles/`, each backed up on its own),
//! and, unless `--include-secrets`, everything secret: `credentials.env`
//! and the other `*.env` files, `auth/` (sign-ins), `matrix-crypto/` (the
//! Matrix device keys), `vault/`, `mcp/tokens/`, memory providers'
//! `config.json` and `*.key` / `*.pem` files. Archives are written 0600.
//!
//! `oscar backup --all-profiles` writes one archive holding a backup of
//! every profile (`OSCAR-BACKUP-ALL.json` and `profiles/<name>.tar.gz`, each
//! an archive as above); `oscar restore` of such an archive restores each
//! profile into its own home, the default profile first.
//!
//! Restore checks every entry before writing anything: only files,
//! folders and links that stay inside the home; no `..`, no absolute paths,
//! no device files. It unpacks into a new folder beside the home and swaps
//! it in, moving an existing home aside (only with `--force`). Secret files
//! come back 0600 and secret folders 0700. It never stops or restarts
//! anything; it says when the gateway should be restarted.

use anyhow::{Context, Result, anyhow, bail};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

const MANIFEST: &str = "OSCAR-BACKUP.json";
/// The manifest of an archive of every profile.
const ALL_MANIFEST: &str = "OSCAR-BACKUP-ALL.json";
const FORMAT: u64 = 1;
/// The most a restore unpacks, against archives that expand without end.
const MAX_TOTAL: u64 = 32 * 1024 * 1024 * 1024;

#[derive(clap::Args, Debug)]
pub(crate) struct BackupArgs {
    /// The archive to write (default: oscar-backup-PROFILE-DATE.tar.gz in
    /// the current folder).
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// Also include credentials.env and the other secrets (sign-ins, the
    /// Matrix device keys, the vault). Keep such an archive private.
    #[arg(long)]
    include_secrets: bool,
    /// Every profile in one archive (default name:
    /// oscar-backup-all-profiles-DATE.tar.gz); `oscar restore` puts each
    /// back into its own home.
    #[arg(long)]
    all_profiles: bool,
}

#[derive(clap::Args, Debug)]
pub(crate) struct RestoreArgs {
    /// An archive written by `oscar backup` (or `oscar profile export`).
    file: PathBuf,
    /// Check the archive and show what would be restored; write nothing.
    #[arg(long)]
    dry_run: bool,
    /// Restore over an existing home: it is moved aside first (to
    /// HOME.before-restore-DATE), never deleted.
    #[arg(long)]
    force: bool,
}

/// What `OSCAR-BACKUP.json` says.
#[derive(Debug, Clone, Default)]
pub(crate) struct Manifest {
    pub format: u64,
    pub version: String,
    pub created: String,
    pub profile: Option<String>,
    pub include_secrets: bool,
    pub files: u64,
}

impl Manifest {
    fn from_json(bytes: &[u8]) -> Result<Self> {
        let v: serde_json::Value =
            serde_json::from_slice(bytes).context("OSCAR-BACKUP.json is not valid JSON")?;
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
        Ok(Self {
            format: v.get("format").and_then(|x| x.as_u64()).unwrap_or(0),
            version: s("oscar_version").unwrap_or_default(),
            created: s("created").unwrap_or_default(),
            profile: s("profile"),
            include_secrets: v
                .get("include_secrets")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
            files: v.get("files").and_then(|x| x.as_u64()).unwrap_or(0),
        })
    }
}

/// How a path in the home is treated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Class {
    Keep,
    Secret,
    Skip(&'static str),
}

/// The memory providers whose folders may hold an API key in config.json.
fn memory_dir(name: &str) -> bool {
    crate::connectors::MEMORY_PROVIDERS.contains(&name)
}

/// Whether `rel` (relative to the home) is kept, secret, or left out.
/// `default_root`: the home is `~/.oscar`, where other profiles live.
pub(crate) fn classify(rel: &Path, default_root: bool) -> Class {
    let parts: Vec<&str> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();
    let Some(first) = parts.first().copied() else {
        return Class::Keep;
    };
    let name = parts.last().copied().unwrap_or("");
    match first {
        "cache" => return Class::Skip("cache"),
        "skills-bundled" => return Class::Skip("rebuilt from the binary"),
        "logs" => return Class::Skip("logs"),
        // What running processes keep there: the SSH connection sockets,
        // and the private files of Claude Code conversations (the
        // sign-in settings handed on among them, until they are read).
        "run" => return Class::Skip("files of running processes"),
        "profiles" if default_root => return Class::Skip("other profiles"),
        "auth" | "matrix-crypto" | "vault" => return Class::Secret,
        "mcp" if parts.get(1) == Some(&"cache") => return Class::Skip("cache"),
        "mcp" if parts.get(1) == Some(&"tokens") => return Class::Secret,
        _ => {}
    }
    if parts.contains(&"__pycache__") {
        return Class::Skip("cache");
    }
    if name.ends_with(".db-wal") || name.ends_with(".db-shm") || name.ends_with(".db-journal") {
        return Class::Skip("database journal (the database is copied whole)");
    }
    if name.contains(".tmp-") || name.ends_with(".partial") {
        return Class::Skip("temporary file");
    }
    if name.ends_with(".env")
        || name.ends_with(".key")
        || name.ends_with(".pem")
        || (parts.len() == 2 && memory_dir(first) && name == "config.json")
    {
        return Class::Secret;
    }
    Class::Keep
}

/// The home-relative path a symlink at `rel` points to, if it stays inside.
fn link_inside(rel: &Path, target: &Path) -> Option<PathBuf> {
    if target.is_absolute() {
        return None;
    }
    let mut out: Vec<std::ffi::OsString> = rel
        .parent()
        .map(|p| {
            p.components()
                .map(|c| c.as_os_str().to_os_string())
                .collect()
        })
        .unwrap_or_default();
    for c in target.components() {
        match c {
            Component::Normal(s) => out.push(s.to_os_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop()?;
            }
            _ => return None,
        }
    }
    Some(out.iter().collect())
}

fn is_sqlite(path: &Path) -> bool {
    let mut head = [0u8; 16];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok()
        && &head == b"SQLite format 3\0"
}

/// A consistent copy of a live SQLite database, made by SQLite itself.
fn snapshot(db: &Path, into: &Path) -> Result<()> {
    let conn = rusqlite::Connection::open_with_flags(
        db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("open {}", db.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    let target = into
        .to_str()
        .ok_or_else(|| anyhow!("{} is not UTF-8", into.display()))?;
    conn.execute("VACUUM INTO ?1", [target])
        .with_context(|| format!("snapshot {}", db.display()))?;
    Ok(())
}

/// What the walk found.
#[derive(Default)]
struct Walk {
    /// (home-relative path, absolute path, secret)
    entries: Vec<(PathBuf, PathBuf, bool)>,
    left_out: std::collections::BTreeMap<String, Vec<String>>,
}

fn walk(home: &Path, rel: &Path, default_root: bool, secrets: bool, out: &mut Walk) -> Result<()> {
    let dir = home.join(rel);
    let mut children: Vec<std::fs::DirEntry> = std::fs::read_dir(&dir)
        .with_context(|| format!("read {}", dir.display()))?
        .flatten()
        .collect();
    children.sort_by_key(|e| e.file_name());
    for child in children {
        let child_rel = rel.join(child.file_name());
        let shown = child_rel.display().to_string();
        let meta = std::fs::symlink_metadata(child.path())?;
        let class = classify(&child_rel, default_root);
        let secret = match class {
            Class::Skip(why) => {
                out.left_out.entry(why.to_string()).or_default().push(shown);
                continue;
            }
            Class::Secret if !secrets => {
                out.left_out
                    .entry("secret (use --include-secrets)".to_string())
                    .or_default()
                    .push(shown);
                continue;
            }
            Class::Secret => true,
            Class::Keep => false,
        };
        let kind = meta.file_type();
        if kind.is_symlink() {
            let target = std::fs::read_link(child.path())?;
            if link_inside(&child_rel, &target).is_none() {
                out.left_out
                    .entry("link to outside the home".to_string())
                    .or_default()
                    .push(shown);
                continue;
            }
            out.entries.push((child_rel, child.path(), secret));
        } else if kind.is_dir() {
            out.entries.push((child_rel.clone(), child.path(), secret));
            walk(home, &child_rel, default_root, secrets, out)?;
        } else if kind.is_file() {
            out.entries.push((child_rel, child.path(), secret));
        } else {
            out.left_out
                .entry("not a file".to_string())
                .or_default()
                .push(shown);
        }
    }
    Ok(())
}

fn mode_of(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o777
}

fn header(kind: tar::EntryType, mode: u32, size: u64, mtime: u64) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(kind);
    h.set_mode(mode);
    h.set_size(size);
    h.set_mtime(mtime);
    h.set_uid(0);
    h.set_gid(0);
    h
}

fn mtime(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Write `home` to the archive `out`.
pub(crate) fn backup(
    home: &Path,
    profile: Option<&str>,
    out: &Path,
    include_secrets: bool,
) -> Result<()> {
    backup_as(home, profile, out, include_secrets, None)
}

/// [`backup`]; `default_root` says whether `home` is the default profile
/// (whose `profiles/` folder holds the others and is left out), when the
/// caller knows better than `$HOME` does.
fn backup_as(
    home: &Path,
    profile: Option<&str>,
    out: &Path,
    include_secrets: bool,
    default_root: Option<bool>,
) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if !home.is_dir() {
        bail!("{} does not exist: nothing to back up", home.display());
    }
    let real_home = home.canonicalize()?;
    let out_dir = match out.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir()?,
    };
    let real_out_dir = out_dir
        .canonicalize()
        .with_context(|| format!("{} does not exist", out_dir.display()))?;
    if real_out_dir.starts_with(&real_home) {
        bail!(
            "write the backup outside Oscar's home ({}), e.g. --out ~/oscar-backup.tar.gz",
            home.display()
        );
    }
    if out.exists() {
        bail!("{} exists; choose another file", out.display());
    }
    let default_root = default_root.unwrap_or_else(|| {
        crate::profile_cmd::profile_of(home).as_deref() == Some(crate::profile_cmd::DEFAULT)
    });
    let mut found = Walk::default();
    walk(
        home,
        Path::new(""),
        default_root,
        include_secrets,
        &mut found,
    )?;

    let file_name = out
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("{} is not a file name", out.display()))?;
    let partial = real_out_dir.join(format!(".{file_name}.{}.partial", std::process::id()));
    let scratch = real_out_dir.join(format!(".{file_name}.{}.snapshots", std::process::id()));
    let result = (|| -> Result<u64> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&partial)
            .with_context(|| format!("create {}", partial.display()))?;
        let gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut tar = tar::Builder::new(gz);
        let files = found
            .entries
            .iter()
            .filter(|(_, p, _)| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))
            .count() as u64;
        let left_out: Vec<String> = found.left_out.keys().cloned().collect();
        let manifest = serde_json::json!({
            "format": FORMAT,
            "oscar_version": env!("CARGO_PKG_VERSION"),
            "created": chrono::Utc::now().to_rfc3339(),
            "profile": profile,
            "include_secrets": include_secrets,
            "files": files,
            "left_out": left_out,
        });
        let bytes = serde_json::to_vec_pretty(&manifest)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut h = header(tar::EntryType::Regular, 0o600, bytes.len() as u64, now);
        tar.append_data(&mut h, MANIFEST, bytes.as_slice())?;
        let mut h = header(tar::EntryType::Directory, 0o700, 0, now);
        tar.append_data(&mut h, "home/", std::io::empty())?;
        for (rel, abs, secret) in &found.entries {
            let name = Path::new("home").join(rel);
            let meta = std::fs::symlink_metadata(abs)?;
            let kind = meta.file_type();
            if kind.is_symlink() {
                let target = std::fs::read_link(abs)?;
                let mut h = header(tar::EntryType::Symlink, 0o777, 0, mtime(&meta));
                tar.append_link(&mut h, &name, &target)?;
            } else if kind.is_dir() {
                let mode = if *secret {
                    0o700
                } else {
                    mode_of(&meta) | 0o700
                };
                let mut h = header(tar::EntryType::Directory, mode, 0, mtime(&meta));
                tar.append_data(&mut h, &name, std::io::empty())?;
            } else {
                let mode = if *secret {
                    0o600
                } else {
                    mode_of(&meta) | 0o600
                };
                let snap;
                let source: &Path = if abs.extension().is_some_and(|e| e == "db") && is_sqlite(abs)
                {
                    if !scratch.exists() {
                        crate::profile_cmd::create_private_dir(&scratch)?;
                    }
                    snap = scratch.join(format!("{}.db", found.entries.len()));
                    let _ = std::fs::remove_file(&snap);
                    snapshot(abs, &snap)?;
                    &snap
                } else {
                    abs
                };
                let data = std::fs::File::open(source)
                    .with_context(|| format!("read {}", source.display()))?;
                let size = data.metadata()?.len();
                let mut h = header(tar::EntryType::Regular, mode, size, mtime(&meta));
                tar.append_data(&mut h, &name, data.take(size))?;
                if source != abs.as_path() {
                    let _ = std::fs::remove_file(source);
                }
            }
        }
        let gz = tar.into_inner()?;
        let file = gz.finish()?;
        file.sync_all()?;
        Ok(files)
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    let files = match result {
        Ok(n) => n,
        Err(e) => {
            let _ = std::fs::remove_file(&partial);
            return Err(e);
        }
    };
    std::fs::rename(&partial, out).with_context(|| format!("write {}", out.display()))?;
    let size = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    println!(
        "wrote {} ({files} files, {:.1} MB, mode 600)",
        out.display(),
        size as f64 / 1_048_576.0
    );
    if include_secrets {
        println!(
            "this archive CONTAINS SECRETS (API keys, sign-ins, Matrix device keys): keep it \
             private, and delete copies you no longer need"
        );
    }
    for (why, paths) in &found.left_out {
        let mut shown: Vec<&str> = paths.iter().map(String::as_str).take(6).collect();
        if paths.len() > 6 {
            shown.push("…");
        }
        println!("left out ({why}): {}", shown.join(", "));
    }
    Ok(())
}

pub(crate) fn backup_command(home: &Path, args: BackupArgs) -> Result<()> {
    if args.all_profiles {
        let user = crate::profile_cmd::user_home()
            .ok_or_else(|| anyhow!("HOME is not set, so there are no profiles to find"))?;
        let out = args.out.unwrap_or_else(|| {
            PathBuf::from(format!(
                "oscar-backup-all-profiles-{}.tar.gz",
                chrono::Utc::now().format("%Y%m%d-%H%M%S")
            ))
        });
        return backup_all(&user, &out, args.include_secrets);
    }
    let profile = crate::profile_cmd::profile_of(home);
    let out = args.out.unwrap_or_else(|| {
        PathBuf::from(format!(
            "oscar-backup-{}-{}.tar.gz",
            profile.as_deref().unwrap_or("home"),
            chrono::Utc::now().format("%Y%m%d-%H%M%S")
        ))
    });
    backup(home, profile.as_deref(), &out, args.include_secrets)
}

/// Every profile under `user_home` that exists, in one archive: a backup of
/// each (as [`backup`] writes it) under `profiles/<name>.tar.gz`, and
/// `OSCAR-BACKUP-ALL.json` listing them.
pub(crate) fn backup_all(user_home: &Path, out: &Path, include_secrets: bool) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let profiles: Vec<(String, PathBuf)> = crate::profile_cmd::all(user_home)
        .into_iter()
        .filter(|(_, home)| home.is_dir())
        .collect();
    if profiles.is_empty() {
        bail!(
            "no profiles in {}: nothing to back up",
            crate::profile_cmd::root(user_home).display()
        );
    }
    let out_dir = match out.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir()?,
    };
    let real_out_dir = out_dir
        .canonicalize()
        .with_context(|| format!("{} does not exist", out_dir.display()))?;
    let root = crate::profile_cmd::root(user_home);
    if root
        .canonicalize()
        .is_ok_and(|r| real_out_dir.starts_with(r))
    {
        bail!(
            "write the backup outside Oscar's homes ({}), e.g. --out ~/oscar-backup.tar.gz",
            root.display()
        );
    }
    if out.exists() {
        bail!("{} exists; choose another file", out.display());
    }
    let file_name = out
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("{} is not a file name", out.display()))?;
    let scratch = real_out_dir.join(format!(".{file_name}.{}.profiles", std::process::id()));
    let partial = real_out_dir.join(format!(".{file_name}.{}.partial", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    crate::profile_cmd::create_private_dir(&scratch)?;
    let result = (|| -> Result<Vec<String>> {
        let mut names = Vec::new();
        for (name, home) in &profiles {
            println!("profile {name}:");
            backup_as(
                home,
                Some(name),
                &scratch.join(format!("{name}.tar.gz")),
                include_secrets,
                Some(name == crate::profile_cmd::DEFAULT),
            )?;
            names.push(name.clone());
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&partial)
            .with_context(|| format!("create {}", partial.display()))?;
        let gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let manifest = serde_json::json!({
            "format": FORMAT,
            "kind": "all-profiles",
            "oscar_version": env!("CARGO_PKG_VERSION"),
            "created": chrono::Utc::now().to_rfc3339(),
            "include_secrets": include_secrets,
            "profiles": names,
        });
        let bytes = serde_json::to_vec_pretty(&manifest)?;
        let mut h = header(tar::EntryType::Regular, 0o600, bytes.len() as u64, now);
        tar.append_data(&mut h, ALL_MANIFEST, bytes.as_slice())?;
        for name in &names {
            let inner = scratch.join(format!("{name}.tar.gz"));
            let data = std::fs::File::open(&inner)?;
            let size = data.metadata()?.len();
            let mut h = header(tar::EntryType::Regular, 0o600, size, now);
            tar.append_data(&mut h, format!("profiles/{name}.tar.gz"), data.take(size))?;
        }
        let gz = tar.into_inner()?;
        let file = gz.finish()?;
        file.sync_all()?;
        Ok(names)
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    let names = match result {
        Ok(names) => names,
        Err(e) => {
            let _ = std::fs::remove_file(&partial);
            return Err(e);
        }
    };
    std::fs::rename(&partial, out).with_context(|| format!("write {}", out.display()))?;
    println!(
        "wrote {} ({} profile(s): {}; mode 600)",
        out.display(),
        names.len(),
        names.join(", ")
    );
    if include_secrets {
        println!("this archive CONTAINS SECRETS of every profile: keep it private");
    }
    Ok(())
}

/// The profiles an archive of every profile holds, or `None` for an
/// ordinary backup.
fn all_profiles_manifest(file: &Path) -> Result<Option<Vec<String>>> {
    let mut archive = open_archive(file)?;
    let mut entries = archive
        .entries()
        .with_context(|| format!("{} is not a .tar.gz archive", file.display()))?;
    let Some(first) = entries.next() else {
        return Ok(None);
    };
    let mut first = first.with_context(|| format!("{} is damaged", file.display()))?;
    if first.path()?.as_ref() != Path::new(ALL_MANIFEST) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    first.by_ref().take(1024 * 1024).read_to_end(&mut bytes)?;
    let v: serde_json::Value =
        serde_json::from_slice(&bytes).context("OSCAR-BACKUP-ALL.json is not valid JSON")?;
    if v.get("format").and_then(|f| f.as_u64()) != Some(FORMAT) {
        bail!(
            "{} is a backup format this Oscar does not read",
            file.display()
        );
    }
    let names: Vec<String> = v
        .get("profiles")
        .and_then(|p| p.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|n| n.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    for name in &names {
        crate::profile_cmd::check_name(name)
            .map_err(|e| anyhow!("refusing to restore {}: {e}", file.display()))?;
    }
    Ok(Some(names))
}

/// Restore an archive of every profile: each profile's archive is checked
/// and restored into its own home (the default profile first), as
/// [`restore`] does for one.
pub(crate) fn restore_all(
    file: &Path,
    user_home: &Path,
    names: &[String],
    dry_run: bool,
    force: bool,
) -> Result<()> {
    let root = crate::profile_cmd::root(user_home);
    let parent = root
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent folder", root.display()))?;
    std::fs::create_dir_all(parent)?;
    let scratch = parent.join(format!(".oscar-restore-all-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    crate::profile_cmd::create_private_dir(&scratch)?;
    let result = (|| -> Result<()> {
        // Unpack only the archives the manifest names, nothing else.
        let mut archive = open_archive(file)?;
        let mut found: Vec<String> = Vec::new();
        for entry in archive.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            if path == Path::new(ALL_MANIFEST) {
                continue;
            }
            let name = path
                .strip_prefix("profiles")
                .ok()
                .and_then(|rest| rest.to_str())
                .and_then(|rest| rest.strip_suffix(".tar.gz"))
                .filter(|n| !n.contains('/') && names.iter().any(|m| m == n))
                .map(str::to_string)
                .ok_or_else(|| {
                    anyhow!(
                        "refusing to restore {}: unexpected entry {}",
                        file.display(),
                        path.display()
                    )
                })?;
            if entry.header().entry_type() != tar::EntryType::Regular {
                bail!(
                    "refusing to restore {}: {} is not a file",
                    file.display(),
                    path.display()
                );
            }
            let target = scratch.join(format!("{name}.tar.gz"));
            let mut out = std::fs::File::create(&target)?;
            std::io::copy(&mut entry.by_ref().take(MAX_TOTAL), &mut out)?;
            found.push(name);
        }
        let mut order: Vec<&String> = names.iter().filter(|n| found.contains(n)).collect();
        order.sort_by_key(|n| (n.as_str() != crate::profile_cmd::DEFAULT, n.to_string()));
        if order.is_empty() {
            bail!("{} holds no profile archives", file.display());
        }
        // Every profile's archive is checked before any home is touched.
        for name in &order {
            check_archive(&scratch.join(format!("{name}.tar.gz")))
                .with_context(|| format!("profile {name}"))?;
        }
        for name in order {
            let home = crate::profile_cmd::home_for(user_home, name)?;
            println!("profile {name} → {}", home.display());
            restore(
                &scratch.join(format!("{name}.tar.gz")),
                &home,
                dry_run,
                force,
            )?;
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

/// An entry's path inside `home/`, refused unless it is plain and inside.
fn entry_rel(path: &Path) -> Result<Option<PathBuf>> {
    let mut parts = path.components();
    match parts.next() {
        Some(Component::Normal(first)) if first == "home" => {}
        Some(Component::Normal(first)) if first == MANIFEST && parts.clone().next().is_none() => {
            return Ok(None);
        }
        _ => bail!("{} is outside home/", path.display()),
    }
    let mut rel = PathBuf::new();
    for c in parts {
        match c {
            Component::Normal(s) => rel.push(s),
            Component::CurDir => {}
            _ => bail!("{} leaves the home", path.display()),
        }
    }
    Ok(Some(rel))
}

fn open_archive(file: &Path) -> Result<tar::Archive<flate2::read::GzDecoder<std::fs::File>>> {
    let f = std::fs::File::open(file).with_context(|| format!("open {}", file.display()))?;
    Ok(tar::Archive::new(flate2::read::GzDecoder::new(f)))
}

/// The manifest of an archive.
pub(crate) fn read_manifest(file: &Path) -> Result<Manifest> {
    let mut archive = open_archive(file)?;
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.path()?.as_ref() == Path::new(MANIFEST) {
            let mut bytes = Vec::new();
            entry.by_ref().take(1024 * 1024).read_to_end(&mut bytes)?;
            return Manifest::from_json(&bytes);
        }
    }
    bail!("{} is not an Oscar backup (no {MANIFEST})", file.display())
}

/// What a checked archive holds.
#[derive(Debug, Default)]
struct Plan {
    manifest: Manifest,
    files: u64,
    dirs: u64,
    links: u64,
    bytes: u64,
    secrets: Vec<String>,
}

/// Read the whole archive once and refuse it if any entry is unsafe.
fn check_archive(file: &Path) -> Result<Plan> {
    let mut archive = open_archive(file)?;
    let mut plan = Plan::default();
    let mut manifest = None;
    for entry in archive
        .entries()
        .with_context(|| format!("{} is not a .tar.gz archive", file.display()))?
    {
        let mut entry = entry.with_context(|| format!("{} is damaged", file.display()))?;
        let path = entry.path()?.into_owned();
        let refuse = |why: String| anyhow!("refusing to restore {}: {why}", file.display());
        let rel = match entry_rel(&path).map_err(|e| refuse(e.to_string()))? {
            None => {
                let mut bytes = Vec::new();
                entry.by_ref().take(1024 * 1024).read_to_end(&mut bytes)?;
                manifest = Some(Manifest::from_json(&bytes)?);
                continue;
            }
            Some(rel) => rel,
        };
        let kind = entry.header().entry_type();
        match kind {
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                plan.files += 1;
                plan.bytes = plan.bytes.saturating_add(entry.header().size()?);
                if plan.bytes > MAX_TOTAL {
                    return Err(refuse("it unpacks to more than 32 GB".into()));
                }
            }
            tar::EntryType::Directory => plan.dirs += 1,
            tar::EntryType::Symlink => {
                let target = entry
                    .link_name()?
                    .ok_or_else(|| refuse(format!("{} is a link to nothing", path.display())))?;
                if link_inside(&rel, &target).is_none() {
                    return Err(refuse(format!(
                        "{} links outside the home ({})",
                        path.display(),
                        target.display()
                    )));
                }
                plan.links += 1;
            }
            other => {
                return Err(refuse(format!(
                    "{} is a {other:?} entry; only files, folders and links are restored",
                    path.display()
                )));
            }
        }
        if !rel.as_os_str().is_empty() && classify(&rel, false) == Class::Secret {
            let top = rel
                .components()
                .next()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .unwrap_or_default();
            if !plan.secrets.contains(&top) {
                plan.secrets.push(top);
            }
        }
    }
    plan.manifest = manifest
        .ok_or_else(|| anyhow!("{} is not an Oscar backup (no {MANIFEST})", file.display()))?;
    if plan.manifest.format != FORMAT {
        bail!(
            "{} is backup format {}; this Oscar reads format {FORMAT}",
            file.display(),
            plan.manifest.format
        );
    }
    Ok(plan)
}

/// No folder on the way to `path` (below `root`) is a link.
fn no_links_below(root: &Path, rel: &Path) -> Result<()> {
    let mut at = root.to_path_buf();
    for c in rel.parent().map(|p| p.components()).into_iter().flatten() {
        at.push(c);
        if std::fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink()) {
            bail!("{} would be written through a link", rel.display());
        }
    }
    Ok(())
}

/// Unpack the checked archive into `dest` (a new, empty folder).
fn unpack(file: &Path, dest: &Path) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut archive = open_archive(file)?;
    let mut dir_modes: Vec<(PathBuf, u32)> = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let Some(rel) = entry_rel(&path)? else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let secret = classify(&rel, false) == Class::Secret;
        let target = dest.join(&rel);
        no_links_below(dest, &rel)?;
        let mode = entry.header().mode().unwrap_or(0o600) & 0o777;
        match entry.header().entry_type() {
            tar::EntryType::Directory => {
                std::fs::create_dir_all(&target)
                    .with_context(|| format!("create {}", target.display()))?;
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700))?;
                let mode = if secret { 0o700 } else { mode | 0o700 };
                dir_modes.push((target, mode));
            }
            tar::EntryType::Symlink => {
                let link = entry
                    .link_name()?
                    .ok_or_else(|| anyhow!("{} is a link to nothing", path.display()))?
                    .into_owned();
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::os::unix::fs::symlink(&link, &target)
                    .with_context(|| format!("link {}", target.display()))?;
            }
            _ => {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mode = if secret { 0o600 } else { mode | 0o600 };
                let mut out = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(mode)
                    .open(&target)
                    .with_context(|| format!("create {}", target.display()))?;
                std::io::copy(&mut entry, &mut out)
                    .with_context(|| format!("write {}", target.display()))?;
                out.flush()?;
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode))?;
            }
        }
    }
    // Folder modes last, so a read-only folder did not block its files.
    for (dir, mode) in dir_modes.into_iter().rev() {
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode));
    }
    std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn is_empty_dir(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut e| e.next().is_none())
}

/// Restore the archive `file` into `home`.
pub(crate) fn restore(file: &Path, home: &Path, dry_run: bool, force: bool) -> Result<()> {
    let plan = check_archive(file)?;
    let m = &plan.manifest;
    println!(
        "{}: Oscar {} backup from {}{}",
        file.display(),
        if m.version.is_empty() {
            "?"
        } else {
            &m.version
        },
        if m.created.is_empty() {
            "?"
        } else {
            &m.created
        },
        m.profile
            .as_deref()
            .map(|p| format!(", profile {p}"))
            .unwrap_or_default()
    );
    println!(
        "  {} files, {} folders, {} links, {:.1} MB",
        plan.files,
        plan.dirs,
        plan.links,
        plan.bytes as f64 / 1_048_576.0
    );
    if plan.secrets.is_empty() {
        println!("  no secrets inside (keys and sign-ins must be set up again)");
    } else {
        println!(
            "  secrets inside{}: {}",
            if m.include_secrets {
                " (made with --include-secrets)"
            } else {
                ""
            },
            plan.secrets.join(", ")
        );
    }
    if m.files != plan.files {
        println!(
            "  note: the archive lists {} files but holds {}; it may be incomplete",
            m.files, plan.files
        );
    }
    let occupied = home.exists() && !is_empty_dir(home);
    let aside = PathBuf::from(format!(
        "{}.before-restore-{}",
        home.display(),
        chrono::Utc::now().format("%Y%m%d-%H%M%S")
    ));
    if dry_run {
        if occupied {
            println!(
                "would move {} aside to {} (needs --force) and restore into {}",
                home.display(),
                aside.display(),
                home.display()
            );
        } else {
            println!("would restore into {}", home.display());
        }
        println!("dry run: nothing was written");
        return Ok(());
    }
    if occupied && !force {
        bail!(
            "{} already has files. Pass --force to move it aside (to {}) and restore, or restore \
             into another profile with `oscar profile import`.",
            home.display(),
            aside.display()
        );
    }
    let name = home
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("{} has no folder name", home.display()))?;
    let parent = home
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent folder", home.display()))?;
    std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let staging = parent.join(format!(".{name}.restore-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    crate::profile_cmd::create_private_dir(&staging)?;
    if let Err(e) = unpack(file, &staging) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    if occupied {
        std::fs::rename(home, &aside).with_context(|| format!("move {} aside", home.display()))?;
    } else if home.exists() {
        let _ = std::fs::remove_dir(home);
    }
    if let Err(e) = std::fs::rename(&staging, home) {
        if occupied {
            let _ = std::fs::rename(&aside, home);
        }
        let _ = std::fs::remove_dir_all(&staging);
        return Err(anyhow!("put the restored home in place: {e}"));
    }
    println!("restored {} files into {}", plan.files, home.display());
    if occupied {
        println!("the previous home is at {}", aside.display());
    }
    if plan.secrets.is_empty() {
        println!("set up keys again with `oscar setup` (or copy credentials.env back yourself)");
    }
    let restart = match crate::profile_cmd::profile_of(home) {
        Some(p) if p != crate::profile_cmd::DEFAULT => format!("oscar -p {p} gateway restart"),
        _ => "oscar gateway restart".to_string(),
    };
    println!(
        "if the gateway is running, restart it so it uses the restored home: `{restart}` (Oscar \
         did not stop or restart anything)"
    );
    Ok(())
}

pub(crate) fn restore_command(home: &Path, args: RestoreArgs) -> Result<()> {
    if let Some(names) = all_profiles_manifest(&args.file)? {
        let user = crate::profile_cmd::user_home()
            .ok_or_else(|| anyhow!("HOME is not set, so the profiles have no folders"))?;
        println!(
            "{}: a backup of {} profile(s): {}",
            args.file.display(),
            names.len(),
            names.join(", ")
        );
        return restore_all(&args.file, &user, &names, args.dry_run, args.force);
    }
    restore(&args.file, home, args.dry_run, args.force)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_kept_secret_or_left_out() {
        let c = |p: &str| classify(Path::new(p), true);
        assert_eq!(c("config.toml"), Class::Keep);
        assert_eq!(c("oscar.db"), Class::Keep);
        assert_eq!(c("skills/mine/SKILL.md"), Class::Keep);
        assert_eq!(c("audit/approvals.jsonl"), Class::Keep);
        assert_eq!(c("credentials.env"), Class::Secret);
        assert_eq!(c("matrix.env"), Class::Secret);
        assert_eq!(c("auth/openai-codex.json"), Class::Secret);
        assert_eq!(c("matrix-crypto/store"), Class::Secret);
        assert_eq!(c("vault/vault.json.enc"), Class::Secret);
        assert_eq!(c("mcp/tokens/x.json"), Class::Secret);
        assert_eq!(c("honcho/config.json"), Class::Secret);
        assert!(matches!(c("cache/models.json"), Class::Skip(_)));
        assert!(matches!(c("skills-bundled/x"), Class::Skip(_)));
        assert!(matches!(c("logs/gateway.log"), Class::Skip(_)));
        assert!(matches!(c("run"), Class::Skip(_)));
        assert!(matches!(
            c("run/claude-code/4242-0123456789abcdef/sign-in.json"),
            Class::Skip(_)
        ));
        assert!(matches!(
            classify(Path::new("run/claude-code/1-ab/mcp.json"), false),
            Class::Skip(_)
        ));
        assert_eq!(c("runbooks/deploy.md"), Class::Keep);
        assert!(matches!(c("mcp/cache/svc.json"), Class::Skip(_)));
        assert!(matches!(c("oscar.db-wal"), Class::Skip(_)));
        assert!(matches!(c("profiles/work/config.toml"), Class::Skip(_)));
        assert_eq!(classify(Path::new("profiles/x"), false), Class::Keep);
    }

    #[test]
    fn links_must_stay_inside() {
        assert_eq!(
            link_inside(Path::new("skills/a"), Path::new("../shared/a")),
            Some(PathBuf::from("shared/a"))
        );
        assert_eq!(
            link_inside(Path::new("skills/a"), Path::new("../../x")),
            None
        );
        assert_eq!(link_inside(Path::new("a"), Path::new("/etc/passwd")), None);
        assert_eq!(link_inside(Path::new("a"), Path::new("..")), None);
    }

    #[test]
    fn every_profile_goes_into_one_archive_and_back() {
        let root = oscar_testkit::TempDir::new("backup-all");
        let user = root.join("user");
        let main = crate::profile_cmd::root(&user);
        let work = main.join("profiles").join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(main.join("config.toml"), "model = \"a\"\n").unwrap();
        std::fs::write(main.join("credentials.env"), "OPENAI_API_KEY=sk-x\n").unwrap();
        std::fs::write(work.join("config.toml"), "model = \"b\"\n").unwrap();
        std::fs::create_dir_all(work.join("skills/mine")).unwrap();
        std::fs::write(work.join("skills/mine/SKILL.md"), "---\nname: mine\n---\n").unwrap();
        let out = root.join("all.tar.gz");
        backup_all(&user, &out, false).unwrap();
        assert_eq!(
            all_profiles_manifest(&out).unwrap(),
            Some(vec!["default".to_string(), "work".to_string()])
        );
        assert!(backup_all(&user, &out, false).is_err(), "never overwrites");

        // Into a fresh machine: both come back, secrets stay out.
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let names = vec!["default".to_string(), "work".to_string()];
        restore_all(&out, &other, &names, true, false).unwrap();
        assert!(
            !crate::profile_cmd::root(&other).exists(),
            "dry run writes nothing"
        );
        restore_all(&out, &other, &names, false, false).unwrap();
        let back = crate::profile_cmd::root(&other);
        assert_eq!(
            std::fs::read_to_string(back.join("config.toml")).unwrap(),
            "model = \"a\"\n"
        );
        assert!(!back.join("credentials.env").exists());
        let work_back = back.join("profiles").join("work");
        assert!(work_back.join("skills/mine/SKILL.md").is_file());
        // Over existing homes only with --force (moved aside, never deleted).
        assert!(restore_all(&out, &other, &names, false, false).is_err());
        restore_all(&out, &other, &names, false, true).unwrap();
        // An ordinary backup is not mistaken for one of every profile.
        let single = root.join("single.tar.gz");
        backup(&work, Some("work"), &single, false).unwrap();
        assert_eq!(all_profiles_manifest(&single).unwrap(), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn entry_paths_are_checked() {
        assert_eq!(entry_rel(Path::new(MANIFEST)).unwrap(), None);
        assert_eq!(
            entry_rel(Path::new("home/skills/x")).unwrap(),
            Some(PathBuf::from("skills/x"))
        );
        assert!(entry_rel(Path::new("home/../etc/passwd")).is_err());
        assert!(entry_rel(Path::new("/etc/passwd")).is_err());
        assert!(entry_rel(Path::new("other/x")).is_err());
    }
}
