//! Whether a system package manager installed this Oscar (an Arch package,
//! as Omarchy ships its agents, a .deb, an .rpm, Nix). Then that manager
//! updates and removes it: `oscar update` and `oscar uninstall` would fight
//! it (overwrite or delete a file it owns), so they say how instead.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Who installed the binary: the package manager and its package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    pub manager: &'static str,
    pub package: String,
}

impl Owner {
    /// "the pacman package `oscar`", for messages.
    pub fn describe(&self) -> String {
        match self.manager {
            "nix" => "a Nix package".to_string(),
            manager => format!("the {manager} package `{}`", self.package),
        }
    }

    /// How to update it, in the manager's words.
    pub fn update_hint(&self) -> String {
        match self.manager {
            "pacman" => "`sudo pacman -Syu` (on Omarchy: `omarchy update`)".to_string(),
            "dpkg" => "`sudo apt update && sudo apt upgrade`".to_string(),
            "rpm" => "`sudo dnf upgrade` (or your distribution's updater)".to_string(),
            _ => "your Nix configuration".to_string(),
        }
    }

    /// How to remove it, in the manager's words.
    pub fn remove_hint(&self) -> String {
        match self.manager {
            "pacman" => format!("`sudo pacman -R {}`", self.package),
            "dpkg" => format!("`sudo apt remove {}`", self.package),
            "rpm" => format!("`sudo dnf remove {}`", self.package),
            _ => "your Nix configuration".to_string(),
        }
    }
}

/// The package `binary` belongs to, when a system package manager installed
/// it. Oscar's own installs (in the user's home, in `/usr/local`) are never
/// asked about; elsewhere pacman, dpkg and rpm are asked in turn (one that
/// is not there, or does not own the file, says nothing).
pub fn owner(binary: &Path) -> Option<Owner> {
    if binary.starts_with("/nix/store") {
        return Some(Owner {
            manager: "nix",
            package: "oscar".into(),
        });
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute() && h != Path::new("/"));
    if home.is_some_and(|h| binary.starts_with(h)) || binary.starts_with("/usr/local") {
        return None;
    }
    let ask = |program: &str, args: &[&str]| -> Option<String> {
        let out = Command::new(program)
            .args(args)
            .arg(binary)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !text.is_empty()).then_some(text)
    };
    let first_line = |text: String| text.lines().next().unwrap_or("").trim().to_string();
    if let Some(text) = ask("pacman", &["-Qqo"]) {
        return Some(Owner {
            manager: "pacman",
            package: first_line(text),
        });
    }
    // `dpkg -S` prints "package: /path" (or "a, b: /path").
    if let Some(text) = ask("dpkg", &["-S"]) {
        let package = first_line(text)
            .split(':')
            .next()
            .unwrap_or("")
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if !package.is_empty() {
            return Some(Owner {
                manager: "dpkg",
                package,
            });
        }
    }
    if let Some(text) = ask("rpm", &["-qf", "--queryformat", "%{NAME}\n"]) {
        return Some(Owner {
            manager: "rpm",
            package: first_line(text),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oscars_own_installs_are_never_a_package() {
        assert_eq!(owner(Path::new("/usr/local/bin/oscar")), None);
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
            && home.is_absolute()
            && home != Path::new("/")
        {
            assert_eq!(owner(&home.join(".local/bin/oscar")), None);
        }
        let nix = owner(Path::new("/nix/store/abc-oscar-0.1.28/bin/oscar")).unwrap();
        assert_eq!(nix.manager, "nix");
    }

    #[test]
    fn hints_name_the_package_managers_own_commands() {
        let arch = Owner {
            manager: "pacman",
            package: "oscar-bin".into(),
        };
        assert_eq!(arch.describe(), "the pacman package `oscar-bin`");
        assert!(arch.update_hint().contains("omarchy update"));
        assert_eq!(arch.remove_hint(), "`sudo pacman -R oscar-bin`");
        let deb = Owner {
            manager: "dpkg",
            package: "oscar".into(),
        };
        assert_eq!(deb.remove_hint(), "`sudo apt remove oscar`");
    }
}
