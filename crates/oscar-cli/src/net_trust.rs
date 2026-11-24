//! Which certificates HTTPS connections trust (see `oscar_net`): set once
//! at start from `ca_bundle` (`OSCAR_CA_BUNDLE`), shown by `oscar doctor`.
//!
//! `ca_bundle` only adds roots (a company's or a local CA); the bundled
//! roots, the system store and `SSL_CERT_FILE` / `SSL_CERT_DIR` stay
//! trusted, and certificate checks are never turned off.

use crate::connectors::Lookup;
use std::path::{Path, PathBuf};

/// The variable `ca_bundle` stands for.
pub const VAR: &str = "OSCAR_CA_BUNDLE";

/// `raw` as a path: `~/` is the home folder, a relative path is relative to
/// Oscar's home.
pub fn resolve(home: &Path, raw: &str) -> PathBuf {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(user) = std::env::var_os("HOME")
    {
        return PathBuf::from(user).join(rest);
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        home.join(path)
    }
}

/// The configured `ca_bundle`, resolved.
pub fn configured(home: &Path) -> Option<PathBuf> {
    Lookup::load(home)
        .get(VAR)
        .filter(|v| !v.trim().is_empty())
        .map(|raw| resolve(home, &raw))
}

/// Trust the configured `ca_bundle` in every client this process builds.
pub fn configure(home: &Path) {
    oscar_net::set_ca_bundle(configured(home));
}

/// `oscar doctor`: where trusted roots come from, and what is wrong.
pub fn report(home: &Path) -> Vec<(&'static str, String)> {
    // The report reads the configuration again, in case doctor runs in a
    // process that set nothing yet.
    oscar_net::set_ca_bundle(configured(home));
    let report = oscar_net::report();
    let mut out: Vec<(&'static str, String)> = report
        .lines()
        .into_iter()
        .map(|line| ("tls", line))
        .collect();
    for problem in report.problems.iter().take(5) {
        out.push(("tls", format!("problem: {problem}")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_read_relative_to_the_home() {
        let home = Path::new("/srv/oscar");
        assert_eq!(
            resolve(home, "/etc/ssl/corp.pem"),
            PathBuf::from("/etc/ssl/corp.pem")
        );
        assert_eq!(
            resolve(home, "certs/corp.pem"),
            PathBuf::from("/srv/oscar/certs/corp.pem")
        );
    }

    #[test]
    fn the_configured_bundle_comes_from_config_toml() {
        let dir = oscar_testkit::TempDir::new("oscar-ca-bundle");
        std::fs::write(
            dir.path().join("config.toml"),
            "ca_bundle = \"certs/corp.pem\"\n",
        )
        .unwrap();
        assert_eq!(
            configured(dir.path()),
            Some(dir.path().join("certs/corp.pem"))
        );
        let lines = report(dir.path());
        assert!(
            lines.iter().any(|(_, l)| l.contains("corp.pem")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|(_, l)| l.contains("problem") && l.contains("no such file")),
            "{lines:?}"
        );
        oscar_net::set_ca_bundle(None);
    }
}
