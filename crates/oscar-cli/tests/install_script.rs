//! `install.sh` against fake servers on 127.0.0.1: the signed release
//! manifest (latest.json on a fake website, archives in a fake public
//! repository that redirects to a CDN), and the old forge route
//! (`OSCAR_INSTALL_SOURCE=forge`). Signatures come from throwaway keys
//! (minisign format) and are checked with minisign when it is installed and
//! with OpenSSL (minisign hidden from PATH), sums with sha256sum; the
//! binary lands in a temporary folder. The script is copied out of the
//! checkout first, so it never falls back to building from source. Nothing
//! here touches the network or real paths.

use base64::Engine as _;
use ed25519_dalek::Signer;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

const TAG: &str = "v9.9.9";
const KEY_ID: [u8; 8] = [8, 7, 6, 5, 4, 3, 2, 1];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// OpenSSL 3 (for the script's own check) and the other tools it uses.
fn tools_present() -> bool {
    let ok = |cmd: &str, args: &[&str]| {
        Command::new(cmd)
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    let openssl3 = Command::new("openssl")
        .arg("version")
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).starts_with("OpenSSL 3"));
    openssl3
        && ok("curl", &["--version"])
        && ok("sha256sum", &["--version"])
        && ok("tar", &["--version"])
}

fn fresh(tag: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("install-{tag}"));
    // The script, outside any checkout.
    std::fs::copy(repo_root().join("install.sh"), dir.join("install.sh")).unwrap();
    dir
}

fn signer(seed: u8) -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
}

/// The base64 line of a minisign public key.
fn public_line(key: &ed25519_dalek::SigningKey) -> String {
    let mut bytes = b"Ed".to_vec();
    bytes.extend_from_slice(&KEY_ID);
    bytes.extend_from_slice(key.verifying_key().as_bytes());
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A minisign signature of `data`: legacy (`Ed`) or prehashed (`ED`,
/// BLAKE2b-512 of the data, computed with OpenSSL).
fn signature(
    key: &ed25519_dalek::SigningKey,
    data: &[u8],
    comment: &str,
    prehashed: bool,
) -> String {
    let message = if prehashed {
        let dir = oscar_testkit::TempDir::new("install-hash");
        let file = dir.join("data");
        std::fs::write(&file, data).unwrap();
        let out = Command::new("openssl")
            .args(["dgst", "-blake2b512", "-binary"])
            .arg(&file)
            .output()
            .unwrap();
        assert!(out.status.success());
        out.stdout
    } else {
        data.to_vec()
    };
    let sig = key.sign(&message).to_bytes();
    let mut first = if prehashed {
        b"ED".to_vec()
    } else {
        b"Ed".to_vec()
    };
    first.extend_from_slice(&KEY_ID);
    first.extend_from_slice(&sig);
    let mut global = sig.to_vec();
    global.extend_from_slice(comment.as_bytes());
    let global = key.sign(&global).to_bytes();
    let b64 = base64::engine::general_purpose::STANDARD;
    format!(
        "untrusted comment: signature from a test key\n{}\ntrusted comment: {comment}\n{}\n",
        b64.encode(first),
        b64.encode(global)
    )
}

/// A release archive as the workflow packs it: a folder with `oscar` (a
/// script reporting `version`) and the notices.
fn archive(target: &str, version: &str) -> Vec<u8> {
    tagged_archive(TAG, target, version)
}

/// The same for release `tag`.
fn tagged_archive(tag: &str, target: &str, version: &str) -> Vec<u8> {
    let dir = format!("oscar-{tag}-{target}");
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in --version) echo \"oscar {version}\" ;; *) exit 1 ;; esac\n"
    );
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(gz);
    for (name, body, mode) in [
        ("oscar", script.as_str(), 0o755),
        ("LICENSE", "MIT\n", 0o644),
    ] {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(mode);
        h.set_entry_type(tar::EntryType::Regular);
        tar.append_data(&mut h, format!("{dir}/{name}"), body.as_bytes())
            .unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;
type Routes = BTreeMap<String, (u16, Vec<(String, String)>, Vec<u8>)>;

/// A tiny HTTP server; `routes(base)` gives path → (status, headers, body).
fn serve(routes: impl FnOnce(&str) -> Routes) -> (String, Seen) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let routes = routes(&base);
    let seen: Seen = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let head = String::from_utf8_lossy(&buf).to_string();
            let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
            let auth = head.lines().find_map(|l| {
                l.to_ascii_lowercase()
                    .starts_with("authorization:")
                    .then(|| l[14..].trim().to_string())
            });
            log.lock().unwrap().push((path.clone(), auth));
            let (status, headers, body) = routes.get(&path).cloned().unwrap_or((
                404,
                Vec::new(),
                b"{\"message\":\"not found\"}".to_vec(),
            ));
            let mut out = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                body.len()
            );
            for (k, v) in headers {
                out.push_str(&format!("{k}: {v}\r\n"));
            }
            out.push_str("\r\n");
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    (base, seen)
}

struct Release {
    /// The binary inside reports this version.
    version: &'static str,
    /// Swap the archive after signing.
    tamper: bool,
    /// The signed comment.
    comment: String,
    prehashed: bool,
    /// The key that signs.
    seed: u8,
}

impl Default for Release {
    fn default() -> Self {
        Self {
            version: "9.9.9",
            tamper: false,
            comment: format!("oscar {TAG}"),
            prehashed: false,
            seed: 1,
        }
    }
}

/// The forge (API and downloads); archives are redirected to a second
/// server, as a forge with object storage does. (forge, its log, cdn log)
fn forge(release: Release) -> (String, Seen, Seen) {
    let targets = ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"];
    let mut archives = BTreeMap::new();
    let mut sums = String::new();
    for t in targets {
        let a = archive(t, release.version);
        sums.push_str(&format!("{}  oscar-{TAG}-{t}.tar.gz\n", sha256(&a)));
        let served = if release.tamper {
            archive(t, "6.6.6")
        } else {
            a
        };
        archives.insert(format!("oscar-{TAG}-{t}.tar.gz"), served);
    }
    let sig = signature(
        &signer(release.seed),
        sums.as_bytes(),
        &release.comment,
        release.prehashed,
    );
    let files = archives.clone();
    let (cdn, cdn_seen) = serve(move |_| {
        files
            .into_iter()
            .map(|(name, body)| (format!("/blobs/{name}"), (200, Vec::new(), body)))
            .collect()
    });
    let (base, seen) = serve(move |_| {
        let mut routes: Routes = BTreeMap::new();
        routes.insert(
            "/api/v1/repos/o/r/releases/latest".into(),
            (
                200,
                Vec::new(),
                format!(
                    "{{\"id\": 3, \"tag_name\": \"{TAG}\", \"name\": \"Oscar\", \"assets\": [{{\"name\": \"SHA256SUMS\"}}]}}"
                )
                .into_bytes(),
            ),
        );
        let dl = format!("/o/r/releases/download/{TAG}");
        routes.insert(
            format!("{dl}/SHA256SUMS"),
            (200, Vec::new(), sums.into_bytes()),
        );
        routes.insert(
            format!("{dl}/SHA256SUMS.minisig"),
            (200, Vec::new(), sig.into_bytes()),
        );
        for name in archives.keys() {
            routes.insert(
                format!("{dl}/{name}"),
                (
                    302,
                    vec![("Location".into(), format!("{cdn}/blobs/{name}"))],
                    Vec::new(),
                ),
            );
        }
        routes
    });
    (base, seen, cdn_seen)
}

/// Run the copied install.sh: (success, stdout + stderr).
fn install(
    dir: &Path,
    base: &str,
    key: Option<&str>,
    extra: &[(&str, &str)],
    args: &[&str],
) -> (bool, String) {
    let mut command = Command::new("sh");
    command
        .arg(dir.join("install.sh"))
        .args(["--dir"])
        .arg(dir.join("bin"))
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_INSTALL_URL", base)
        .env("OSCAR_INSTALL_REPO", "o/r")
        // The forge route is opt-in (the default is the signed manifest).
        .env("OSCAR_INSTALL_SOURCE", "forge")
        .current_dir(dir);
    if let Some(key) = key {
        command.env("OSCAR_INSTALL_PUBKEY", key);
    }
    for (k, v) in extra {
        command.env(k, v);
    }
    let out = command.output().unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

fn installed_version(dir: &Path) -> Option<String> {
    let out = Command::new(dir.join("bin/oscar"))
        .arg("--version")
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[test]
fn a_signed_release_is_verified_and_installed_and_the_old_binary_kept() {
    if !tools_present() {
        eprintln!("skipped: needs OpenSSL 3, curl, sha256sum and tar");
        return;
    }
    let dir = fresh("ok");
    let (base, seen, cdn_seen) = forge(Release::default());
    let key = public_line(&signer(1));
    let (ok, out) = install(
        &dir,
        &base,
        Some(&key),
        &[("OSCAR_UPDATE_TOKEN", "forge-only-token")],
        &[],
    );
    assert!(ok, "{out}");
    assert!(out.contains("verified: signature of SHA256SUMS"), "{out}");
    assert!(
        !out.contains("forge-only-token"),
        "the token was printed: {out}"
    );
    assert_eq!(installed_version(&dir).as_deref(), Some("oscar 9.9.9"));
    // The token went to the forge only.
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|(_, a)| a.as_deref() == Some("token forge-only-token"))
    );
    let cdn = cdn_seen.lock().unwrap().clone();
    assert!(!cdn.is_empty(), "the archive came through the redirect");
    assert!(cdn.iter().all(|(_, a)| a.is_none()), "{cdn:?}");

    // Again, by tag: the first binary is kept as .oscar.previous.
    let (ok, out) = install(&dir, &base, Some(&key), &[], &["--version", TAG]);
    assert!(ok, "{out}");
    assert!(dir.join("bin/.oscar.previous").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_prehashed_signature_verifies_too() {
    if !tools_present() {
        return;
    }
    let dir = fresh("prehashed");
    let (base, _, _) = forge(Release {
        prehashed: true,
        ..Default::default()
    });
    let (ok, out) = install(&dir, &base, Some(&public_line(&signer(1))), &[], &[]);
    assert!(ok, "{out}");
    assert_eq!(installed_version(&dir).as_deref(), Some("oscar 9.9.9"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tampered_wrongly_signed_or_replayed_releases_are_refused() {
    if !tools_present() {
        return;
    }
    let key = public_line(&signer(1));
    for (name, release, expect) in [
        (
            "tampered",
            Release {
                tamper: true,
                ..Default::default()
            },
            "does not match",
        ),
        (
            "wrong-key",
            Release {
                seed: 2,
                ..Default::default()
            },
            "does not verify",
        ),
        (
            "replayed",
            Release {
                comment: "oscar v1.0.0".into(),
                ..Default::default()
            },
            "another release",
        ),
    ] {
        let dir = fresh(name);
        let (base, _, _) = forge(release);
        let (ok, out) = install(&dir, &base, Some(&key), &[], &[]);
        assert!(!ok, "{name}: installed anyway:\n{out}");
        assert!(out.contains(expect), "{name}: {out}");
        assert!(
            !dir.join("bin/oscar").exists(),
            "{name}: something was installed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn without_a_release_key_nothing_is_downloaded() {
    let dir = fresh("placeholder");
    let (base, seen, _) = forge(Release::default());
    // The script's own key is still the placeholder in this repository.
    let script = std::fs::read_to_string(dir.join("install.sh")).unwrap();
    if !script.contains("OSCAR_PUBKEY=\"PLACEHOLDER\"") {
        return;
    }
    let (ok, out) = install(&dir, &base, None, &[], &[]);
    assert!(!ok, "{out}");
    assert!(out.contains("no release signing key"), "{out}");
    assert!(seen.lock().unwrap().is_empty(), "nothing is fetched");
    assert!(!dir.join("bin/oscar").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// install.sh carries the same key as release/oscar-release.pub (which
/// `oscar update` builds in).
#[test]
fn the_script_and_the_binary_trust_the_same_key() {
    let root = repo_root();
    let public = std::fs::read_to_string(root.join("release/oscar-release.pub")).unwrap();
    let line = public.lines().nth(1).unwrap().trim();
    let script = std::fs::read_to_string(root.join("install.sh")).unwrap();
    assert!(
        script.contains(&format!("OSCAR_PUBKEY=\"{line}\"")),
        "install.sh's OSCAR_PUBKEY must be the second line of release/oscar-release.pub ({line})"
    );
    // Never a secret key in the repository.
    for dir in ["release", ".gitea"] {
        for entry in std::fs::read_dir(root.join(dir))
            .into_iter()
            .flatten()
            .flatten()
        {
            if entry.path().is_file() {
                let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
                assert!(
                    !text.contains("secret key") || dir == ".gitea",
                    "{} looks like a secret key",
                    entry.path().display()
                );
            }
        }
    }
}

// ---- the signed manifest (the default route) ----

const DATE: &str = "2026-11-20T10:00:00Z";
const TARGETS: [&str; 2] = ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"];

/// What the fake website, repository and CDN serve.
struct Announce {
    /// (tag, the version its binary reports) per channel.
    stable: Option<(&'static str, &'static str)>,
    beta: Option<(&'static str, &'static str)>,
    /// A release only in the repository (with a signed SHA256SUMS).
    older: Option<(&'static str, &'static str)>,
    /// The manifest's signed comment.
    comment: String,
    /// The key that signs.
    seed: u8,
    prehashed: bool,
    /// Change a byte of each archive after signing.
    flip_byte: bool,
    /// The manifest gives sizes one byte too large.
    size_off_by_one: bool,
    /// Where the manifest says the archives are.
    asset_base: Option<String>,
    /// Serve (and sign) these bytes as the manifest.
    manifest_bytes: Option<Vec<u8>>,
}

impl Default for Announce {
    fn default() -> Self {
        Self {
            stable: Some((TAG, "9.9.9")),
            beta: None,
            older: None,
            comment: format!("oscar latest.json {DATE} stable={TAG}"),
            seed: 1,
            prehashed: false,
            flip_byte: false,
            size_off_by_one: false,
            asset_base: None,
            manifest_bytes: None,
        }
    }
}

struct Website {
    manifest: String,
    releases: String,
    /// The website's, the repository's and the CDN's logs.
    seen: [Seen; 3],
}

fn website(a: Announce) -> Website {
    let releases: Vec<(&str, &str)> = [a.stable, a.beta, a.older].into_iter().flatten().collect();
    let mut signed = BTreeMap::new();
    let mut served = BTreeMap::new();
    for (tag, version) in &releases {
        for t in TARGETS {
            let name = format!("oscar-{tag}-{t}.tar.gz");
            let bytes = tagged_archive(tag, t, version);
            let mut changed = bytes.clone();
            if a.flip_byte {
                let mid = changed.len() / 2;
                changed[mid] ^= 1;
            }
            signed.insert(name.clone(), bytes);
            served.insert(name, changed);
        }
    }
    let (cdn, cdn_seen) = serve(move |_| {
        served
            .into_iter()
            .map(|(name, body)| (format!("/blobs/{name}"), (200, Vec::new(), body)))
            .collect()
    });
    let older = a.older.map(|(tag, _)| {
        let mut sums = String::new();
        for t in TARGETS {
            let name = format!("oscar-{tag}-{t}.tar.gz");
            sums.push_str(&format!("{}  {name}\n", sha256(&signed[&name])));
        }
        let sig = signature(
            &signer(a.seed),
            sums.as_bytes(),
            &format!("oscar {tag}"),
            a.prehashed,
        );
        (tag.to_string(), sums, sig)
    });
    let names: Vec<(String, String)> = releases
        .iter()
        .flat_map(|(tag, _)| {
            TARGETS
                .iter()
                .map(move |t| (tag.to_string(), format!("oscar-{tag}-{t}.tar.gz")))
        })
        .collect();
    let (repo, repo_seen) = serve(move |_| {
        let mut routes = Routes::new();
        for (tag, name) in names {
            routes.insert(
                format!("/o/r/-/releases/{tag}/downloads/{name}"),
                (
                    302,
                    vec![("Location".into(), format!("{cdn}/blobs/{name}"))],
                    Vec::new(),
                ),
            );
        }
        if let Some((tag, sums, sig)) = older {
            let at = format!("/o/r/-/releases/{tag}/downloads");
            routes.insert(
                format!("{at}/SHA256SUMS"),
                (200, Vec::new(), sums.into_bytes()),
            );
            routes.insert(
                format!("{at}/SHA256SUMS.minisig"),
                (200, Vec::new(), sig.into_bytes()),
            );
        }
        routes
    });
    let releases_url = format!("{repo}/o/r");
    let asset_base = a.asset_base.clone().unwrap_or_else(|| releases_url.clone());
    let entry = |tag: &str| {
        let mut assets = serde_json::Map::new();
        for t in TARGETS {
            let name = format!("oscar-{tag}-{t}.tar.gz");
            let bytes = &signed[&name];
            assets.insert(
                t.to_string(),
                serde_json::json!({
                    "url": format!("{asset_base}/-/releases/{tag}/downloads/{name}"),
                    "sha256": sha256(bytes),
                    "size": bytes.len() + usize::from(a.size_off_by_one),
                }),
            );
        }
        serde_json::json!({
            "version": tag.trim_start_matches('v'), "tag": tag, "date": DATE,
            "notes_url": format!("{releases_url}/-/releases/{tag}"), "assets": assets,
        })
    };
    let manifest = a.manifest_bytes.clone().unwrap_or_else(|| {
        let mut channels = serde_json::Map::new();
        if let Some((tag, _)) = a.stable {
            channels.insert("stable".into(), entry(tag));
        }
        if let Some((tag, _)) = a.beta {
            channels.insert("beta".into(), entry(tag));
        }
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": 1, "name": "oscar", "date": DATE, "channels": channels,
        }))
        .unwrap()
    });
    let sig = signature(&signer(a.seed), &manifest, &a.comment, a.prehashed);
    let (site, site_seen) = serve(move |_| {
        Routes::from([
            ("/latest.json".to_string(), (200, Vec::new(), manifest)),
            (
                "/latest.json.minisig".to_string(),
                (200, Vec::new(), sig.into_bytes()),
            ),
        ])
    });
    Website {
        manifest: format!("{site}/latest.json"),
        releases: releases_url,
        seen: [site_seen, repo_seen, cdn_seen],
    }
}

/// Run the copied install.sh against `w` with PATH `path`: (success,
/// stdout + stderr).
fn install_manifest(
    dir: &Path,
    w: &Website,
    path: &str,
    extra: &[(&str, &str)],
    args: &[&str],
) -> (bool, String) {
    let mut command = Command::new("sh");
    command
        .arg(dir.join("install.sh"))
        .arg("--dir")
        .arg(dir.join("bin"))
        .args(args)
        .env_clear()
        .env("PATH", path)
        .env("HOME", dir)
        .env("OSCAR_INSTALL_MANIFEST", &w.manifest)
        .env("OSCAR_INSTALL_RELEASES", &w.releases)
        .env("OSCAR_INSTALL_PUBKEY", public_line(&signer(1)))
        .current_dir(dir);
    for (k, v) in extra {
        command.env(k, v);
    }
    let out = command.output().unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

const PATH: &str = "/usr/bin:/bin";

fn has_minisign() -> bool {
    ["/usr/bin/minisign", "/bin/minisign"]
        .iter()
        .any(|p| Path::new(p).exists())
}

/// A folder standing in for /usr/bin:/bin without minisign, so the script
/// checks signatures with OpenSSL.
fn path_without_minisign(dir: &Path) -> String {
    let bin = dir.join("no-minisign");
    std::fs::create_dir_all(&bin).unwrap();
    for from in ["/usr/bin", "/bin"] {
        for entry in std::fs::read_dir(from).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let to = bin.join(&name);
            if name != "minisign" && to.symlink_metadata().is_err() {
                let _ = std::os::unix::fs::symlink(entry.path(), to);
            }
        }
    }
    bin.display().to_string()
}

#[test]
fn a_signed_manifest_is_verified_with_minisign_or_openssl_and_installed() {
    if !tools_present() {
        eprintln!("skipped: needs OpenSSL 3, curl, sha256sum and tar");
        return;
    }
    let dir = fresh("manifest");
    let no_minisign = path_without_minisign(&dir);
    let default_tool = if has_minisign() {
        "minisign"
    } else {
        "OpenSSL"
    };
    for prehashed in [false, true] {
        let w = website(Announce {
            prehashed,
            ..Default::default()
        });
        for (path, how) in [(PATH, default_tool), (no_minisign.as_str(), "OpenSSL")] {
            let _ = std::fs::remove_dir_all(dir.join("bin"));
            let (ok, out) = install_manifest(
                &dir,
                &w,
                path,
                &[("OSCAR_UPDATE_TOKEN", "forge-only-token")],
                &[],
            );
            assert!(ok, "{how}, prehashed {prehashed}: {out}");
            assert!(
                out.contains(&format!(
                    "verified: signature of latest.json ({how}) and size and SHA-256 of oscar-{TAG}-"
                )),
                "{out}"
            );
            assert!(!out.contains("forge-only-token"), "{out}");
            assert_eq!(installed_version(&dir).as_deref(), Some("oscar 9.9.9"));
        }
        // No token to the website, the repository or the CDN; the archive
        // came through the redirect.
        for seen in &w.seen {
            let seen = seen.lock().unwrap();
            assert!(!seen.is_empty());
            assert!(seen.iter().all(|(_, a)| a.is_none()), "{seen:?}");
        }
    }
    // Again: the first binary is kept as .oscar.previous.
    let w = website(Announce::default());
    let (ok, out) = install_manifest(&dir, &w, PATH, &[], &[]);
    assert!(ok, "{out}");
    assert!(dir.join("bin/.oscar.previous").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

/// After installing, a newcomer is told the next step: setup on a fresh
/// home (where `oscar doctor` passes, nothing set up being no problem),
/// doctor when a configured home has problems, and how to put the folder
/// on PATH.
#[test]
fn the_installer_names_the_next_step_and_the_path_line() {
    if !tools_present() {
        return;
    }
    let dir = fresh("next-step");
    let w = website(Announce::default());
    let (ok, out) = install_manifest(&dir, &w, PATH, &[], &[]);
    assert!(ok, "{out}");
    let bin = dir.join("bin").display().to_string();
    assert!(
        out.contains(&format!("next: run '{bin}/oscar setup'")),
        "{out}"
    );
    assert!(
        out.contains(&format!("export PATH=\"{bin}:$PATH\"")),
        "{out}"
    );
    assert!(!out.contains("oscar doctor: ok"), "{out}");

    // A configured home whose doctor fails (the test binary fails every
    // command but --version): doctor is the next step.
    std::fs::create_dir_all(dir.join(".oscar")).unwrap();
    std::fs::write(dir.join(".oscar/config.toml"), "provider = \"custom\"\n").unwrap();
    let path = format!("{bin}:{PATH}");
    let (ok, out) = install_manifest(&dir, &w, &path, &[], &[]);
    assert!(ok, "{out}");
    assert!(
        out.contains("next: 'oscar doctor' shows what is missing"),
        "{out}"
    );
    assert!(!out.contains("not on your PATH"), "{out}");

    // A folder that cannot be installed to stops the script before anything
    // is downloaded (or built).
    let w = website(Announce::default());
    std::fs::write(dir.join("a-file"), "x").unwrap();
    let blocked = dir.join("a-file/bin").display().to_string();
    let (ok, out) = install_manifest(&dir, &w, PATH, &[], &["--dir", &blocked]);
    assert!(!ok, "{out}");
    assert!(out.contains("is not a folder"), "{out}");
    assert!(w.seen.iter().all(|s| s.lock().unwrap().is_empty()), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_beta_channel_and_an_older_release_by_version() {
    if !tools_present() {
        return;
    }
    let dir = fresh("manifest-beta");
    let w = website(Announce {
        beta: Some(("v10.0.0-beta.1", "10.0.0-beta.1")),
        older: Some(("v9.9.8", "9.9.8")),
        ..Default::default()
    });
    let (ok, out) = install_manifest(&dir, &w, PATH, &[], &[]);
    assert!(ok, "{out}");
    assert_eq!(installed_version(&dir).as_deref(), Some("oscar 9.9.9"));
    let (ok, out) = install_manifest(&dir, &w, PATH, &[], &["--channel", "beta"]);
    assert!(ok, "{out}");
    assert_eq!(
        installed_version(&dir).as_deref(),
        Some("oscar 10.0.0-beta.1")
    );
    // A release the manifest no longer names: its signed SHA256SUMS.
    let (ok, out) = install_manifest(&dir, &w, PATH, &[], &["--version", "v9.9.8"]);
    assert!(ok, "{out}");
    assert!(out.contains("verified: signature of SHA256SUMS"), "{out}");
    assert_eq!(installed_version(&dir).as_deref(), Some("oscar 9.9.8"));
    // One it names comes from the manifest, with or without the v.
    let (ok, out) = install_manifest(&dir, &w, PATH, &[], &["--version", "9.9.9"]);
    assert!(ok, "{out}");
    assert!(out.contains("signature of latest.json"), "{out}");
    let (ok, out) = install_manifest(&dir, &w, PATH, &[], &["--version", "v1.0.0"]);
    assert!(!ok, "{out}");
    assert!(out.contains("not in the release manifest"), "{out}");

    // A stable release newer than the beta: the beta channel takes it.
    let w = website(Announce {
        stable: Some(("v10.0.0", "10.0.0")),
        beta: Some(("v10.0.0-beta.1", "10.0.0-beta.1")),
        ..Default::default()
    });
    let (ok, out) = install_manifest(&dir, &w, PATH, &[], &["--channel", "beta"]);
    assert!(ok, "{out}");
    assert_eq!(installed_version(&dir).as_deref(), Some("oscar 10.0.0"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tampered_wrongly_signed_or_misdirected_manifests_are_refused() {
    if !tools_present() {
        return;
    }
    let base = fresh("manifest-bad");
    let no_minisign = path_without_minisign(&base);
    let cases = [
        (
            "tampered",
            Announce {
                flip_byte: true,
                ..Default::default()
            },
            "does not match the signed manifest",
        ),
        (
            "resized",
            Announce {
                size_off_by_one: true,
                ..Default::default()
            },
            "bytes, not the",
        ),
        (
            "wrong-key",
            Announce {
                seed: 2,
                ..Default::default()
            },
            "does not verify",
        ),
        // Another key over bytes that are not even JSON: the signature is
        // what fails, before anything reads them.
        (
            "wrong-key-garbage",
            Announce {
                seed: 2,
                manifest_bytes: Some(b"not JSON {".to_vec()),
                ..Default::default()
            },
            "does not verify",
        ),
        (
            "garbage",
            Announce {
                manifest_bytes: Some(b"not JSON {".to_vec()),
                ..Default::default()
            },
            "is not JSON",
        ),
        (
            "not-a-manifest",
            Announce {
                comment: format!("oscar {TAG}"),
                ..Default::default()
            },
            "signed for something else",
        ),
        (
            "plain-http",
            Announce {
                asset_base: Some("http://downloads.example/o/r".into()),
                ..Default::default()
            },
            "not https",
        ),
    ];
    for (name, announce, expect) in cases {
        let w = website(announce);
        for (path, tool) in [(PATH, "default"), (no_minisign.as_str(), "openssl")] {
            let dir = fresh(&format!("manifest-{name}-{tool}"));
            let (ok, out) = install_manifest(&dir, &w, path, &[], &[]);
            assert!(!ok, "{name} ({tool}): installed anyway:\n{out}");
            assert!(out.contains(expect), "{name} ({tool}): {out}");
            assert!(!dir.join("bin/oscar").exists(), "{name}: installed");
            let _ = std::fs::remove_dir_all(&dir);
        }
        if name.starts_with("wrong-key") || name == "not-a-manifest" {
            assert!(w.seen[1].lock().unwrap().is_empty(), "{name}: downloaded");
        }
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// No minisign secret key is ever committed with the release tooling.
#[test]
fn no_secret_key_is_committed_with_the_release_tooling() {
    let root = repo_root();
    let mut files = vec![root.join(".gitlab-ci.yml"), root.join("install.sh")];
    for dir in ["release", "scripts", ".gitea/workflows"] {
        files.extend(
            std::fs::read_dir(root.join(dir))
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path()),
        );
    }
    for file in files.iter().filter(|f| f.is_file()) {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        // A minisign secret key file: its comment, and the base64 of its
        // first bytes ("Ed", the KDF, "B2"), encrypted or not.
        assert!(
            !text.contains("encrypted secret key"),
            "{} holds a secret key",
            file.display()
        );
        for line in text.lines() {
            let line = line.trim();
            assert!(
                !line.starts_with("RWRTY0Iy") && !line.starts_with("RWQAAEIy"),
                "{} holds a secret key",
                file.display()
            );
        }
    }
}

// ---- the release scripts, end to end ----

fn tool(name: &str) -> bool {
    ["/usr/bin", "/bin"]
        .iter()
        .any(|d| Path::new(d).join(name).exists())
}

/// A server for the files under `root`, read at each request (the
/// website and the repository in one).
fn serve_dir(root: PathBuf) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let head = String::from_utf8_lossy(&buf).to_string();
            let path = head.split_whitespace().nth(1).unwrap_or("/");
            let rel = path.trim_start_matches('/');
            let safe = !rel.is_empty()
                && rel
                    .split('/')
                    .all(|s| !s.is_empty() && s != "." && s != "..");
            let body = if safe {
                std::fs::read(root.join(rel)).ok()
            } else {
                None
            };
            let (status, body) = match body {
                Some(b) => (200, b),
                None => (404, b"not found".to_vec()),
            };
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            );
            let _ = stream.write_all(&body);
        }
    });
    base
}

/// `sh scripts/<name> <args>` from the checkout, in `dir`, with a clean
/// environment: (success, stdout + stderr).
fn release_script(dir: &Path, name: &str, args: &[&str]) -> (bool, String) {
    let out = Command::new("sh")
        .arg(repo_root().join("scripts").join(name))
        .args(args)
        .env_clear()
        .env("PATH", PATH)
        .env("HOME", dir)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// Release `tag` (its binaries report `version`) into `dir/<dist>`: the
/// archives and SHA256SUMS, as the CI's build job leaves them.
fn build_release(dir: &Path, dist: &str, tag: &str, version: &str) {
    let dist = dir.join(dist);
    std::fs::create_dir_all(&dist).unwrap();
    let mut sums = String::new();
    for t in TARGETS {
        let name = format!("oscar-{tag}-{t}.tar.gz");
        let bytes = tagged_archive(tag, t, version);
        sums.push_str(&format!("{}  {name}\n", sha256(&bytes)));
        std::fs::write(dist.join(name), bytes).unwrap();
    }
    std::fs::write(dist.join("SHA256SUMS"), sums).unwrap();
}

/// What the CI's release job and the owner do with a built release: write
/// the manifest (keeping the published one's other channel), sign it,
/// attach the files to the release in the "repository", publish the
/// manifest on the "website".
fn cut_release(dir: &Path, base: &str, dist: &str, tag: &str) {
    let downloads = format!("o/r/-/releases/{tag}/downloads");
    let published = dir.join("www/latest.json");
    let mut args = vec![
        "--tag".to_string(),
        tag.to_string(),
        "--dist".into(),
        dist.into(),
        "--base-url".into(),
        format!("{base}/{downloads}"),
        "--notes-url".into(),
        format!("{base}/o/r/-/releases/{tag}"),
        "--pubkey".into(),
        "test.pub".into(),
    ];
    if published.exists() {
        args.extend(["--previous".into(), "www/latest.json".into()]);
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (ok, out) = release_script(dir, "make-manifest.sh", &args);
    assert!(ok, "make-manifest {tag}: {out}");
    let (ok, out) = release_script(
        dir,
        "sign-release.sh",
        &["--key", "test.key", "--pubkey", "test.pub", dist],
    );
    assert!(ok, "sign-release {tag}: {out}");
    assert!(
        out.contains(&format!("SHA256SUMS: oscar {tag}"))
            && out.contains("latest.json: oscar latest.json "),
        "{out}"
    );
    let attached = dir.join("www").join(&downloads);
    std::fs::create_dir_all(&attached).unwrap();
    for entry in std::fs::read_dir(dir.join(dist)).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("latest.json") {
            std::fs::copy(entry.path(), attached.join(name)).unwrap();
        }
    }
    let (ok, out) = release_script(
        dir,
        "publish-manifest.sh",
        &["--pubkey", "test.pub", dist, "www"],
    );
    assert!(ok, "publish-manifest {tag}: {out}");
}

#[test]
fn the_release_scripts_make_sign_and_publish_what_install_sh_installs() {
    if !tools_present() || !tool("minisign") || !tool("jq") {
        eprintln!("skipped: needs minisign and jq besides OpenSSL 3, curl, sha256sum and tar");
        return;
    }
    let dir = fresh("pipeline");
    let no_minisign = path_without_minisign(&dir);
    // A throwaway release key pair, made for this test (no password).
    for (public, secret) in [("test.pub", "test.key"), ("other.pub", "other.key")] {
        let made = Command::new("minisign")
            .args(["-G", "-W", "-p", public, "-s", secret])
            .env("HOME", &dir)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(made.status.success());
    }
    let public = std::fs::read_to_string(dir.join("test.pub")).unwrap();
    let key = public.lines().nth(1).unwrap().trim().to_string();
    std::fs::create_dir_all(dir.join("www")).unwrap();
    let base = serve_dir(dir.join("www"));
    let w = Website {
        manifest: format!("{base}/latest.json"),
        releases: format!("{base}/o/r"),
        seen: Default::default(),
    };
    let install = |path: &str, args: &[&str]| {
        let mut command = Command::new("sh");
        command
            .arg(dir.join("install.sh"))
            .arg("--dir")
            .arg(dir.join("bin"))
            .args(args)
            .env_clear()
            .env("PATH", path)
            .env("HOME", &dir)
            .env("OSCAR_INSTALL_MANIFEST", &w.manifest)
            .env("OSCAR_INSTALL_RELEASES", &w.releases)
            .env("OSCAR_INSTALL_PUBKEY", &key)
            .current_dir(&dir);
        let out = command.output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "install {args:?}: {text}");
        (installed_version(&dir).unwrap_or_default(), text)
    };

    // The first release, stable; minisign signs prehashed by default, and
    // both of install.sh's checkers take it.
    build_release(&dir, "dist1", "v9.9.9", "9.9.9");
    cut_release(&dir, &base, "dist1", "v9.9.9");
    for path in [PATH, no_minisign.as_str()] {
        let (version, out) = install(path, &[]);
        assert_eq!(version, "oscar 9.9.9", "{out}");
        assert!(out.contains("verified: signature of latest.json"), "{out}");
    }

    // A beta on top: stable stays.
    build_release(&dir, "dist2", "v10.0.0-beta.1", "10.0.0-beta.1");
    cut_release(&dir, &base, "dist2", "v10.0.0-beta.1");
    assert_eq!(install(PATH, &[]).0, "oscar 9.9.9");
    assert_eq!(
        install(PATH, &["--channel", "beta"]).0,
        "oscar 10.0.0-beta.1"
    );

    // The next stable: both channels take it, and the first release is
    // still there through its signed SHA256SUMS.
    build_release(&dir, "dist3", "v10.0.0", "10.0.0");
    cut_release(&dir, &base, "dist3", "v10.0.0");
    assert_eq!(install(PATH, &["--channel", "beta"]).0, "oscar 10.0.0");
    let (version, out) = install(no_minisign.as_str(), &["--version", "v9.9.9"]);
    assert_eq!(version, "oscar 9.9.9", "{out}");
    assert!(out.contains("verified: signature of SHA256SUMS"), "{out}");

    // Going back is refused while a newer stable is published.
    build_release(&dir, "dist0", "v9.9.8", "9.9.8");
    let (ok, out) = release_script(
        &dir,
        "make-manifest.sh",
        &[
            "--tag",
            "v9.9.8",
            "--dist",
            "dist0",
            "--base-url",
            "https://example.org/x",
            "--previous",
            "www/latest.json",
            "--pubkey",
            "test.pub",
        ],
    );
    assert!(!ok && out.contains("not going back"), "{out}");
    // Another key than the release key: refused, no signature left.
    let (ok, out) = release_script(
        &dir,
        "make-manifest.sh",
        &[
            "--tag",
            "v9.9.8",
            "--dist",
            "dist0",
            "--base-url",
            "https://example.org/x",
        ],
    );
    assert!(ok, "{out}");
    let (ok, out) = release_script(
        &dir,
        "sign-release.sh",
        &["--key", "other.key", "--pubkey", "test.pub", "dist0"],
    );
    assert!(!ok && out.contains("does not verify"), "{out}");
    assert!(!dir.join("dist0/SHA256SUMS.minisig").exists());
    assert!(!dir.join("dist0/latest.json.minisig").exists());
    // A manifest changed after signing is never published.
    let before = std::fs::read(dir.join("www/latest.json")).unwrap();
    let mut changed = std::fs::read_to_string(dir.join("dist1/latest.json")).unwrap();
    changed.push(' ');
    std::fs::write(dir.join("dist1/latest.json"), changed).unwrap();
    let (ok, out) = release_script(
        &dir,
        "publish-manifest.sh",
        &["--pubkey", "test.pub", "dist1", "www"],
    );
    assert!(!ok && out.contains("does not verify"), "{out}");
    assert_eq!(std::fs::read(dir.join("www/latest.json")).unwrap(), before);
    let _ = std::fs::remove_dir_all(&dir);
}
