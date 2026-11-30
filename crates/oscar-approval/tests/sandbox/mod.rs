//! Where the lines of the parity table and of the fuzz are run by a real
//! shell.
//!
//! Those lines are run to see what a shell makes of them, by whoever runs
//! the tests: on a build machine that is often root. A line must not be
//! able to touch anything but the folder it is given, whatever a program
//! in it adds to a command (`git` hands `GIT_EXTERNAL_DIFF` the path
//! `/dev/null`, and `rm -rf` once took it). So every line runs:
//!
//! - **as nobody**, when the tests run as root: its folder is given to
//!   that user, and nothing else on the machine is theirs to change. Where
//!   no folder can be found that this user may enter, no line is run at
//!   all ([`Sandbox::new`] is `None`, and the callers say so);
//! - **with a guarded `rm`** first in its `PATH`, which deletes only what
//!   lies in the folder it runs in and steps over every other name
//!   (`/dev/null`, `..`, a link out of the folder), and with programs
//!   that reach other machines or the system (`curl`, `ssh`, `sudo`,
//!   `docker`, `mount` …) replaced by ones that do nothing;
//! - **without a network**, in a namespace of its own, where the machine
//!   lets a user make one (`unshare`).
//!
//! The first two hold on every machine; `the_folder_is_all_a_line_can_
//! reach` in `shell_parity.rs` shows them holding.

#![allow(dead_code)]

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

/// The user lines run as when the tests run as root.
const NOBODY: u32 = 65534;

/// The guarded `rm`: every operand that is not in the folder it runs in is
/// stepped over, and a link is removed as the link it is.
const RM: &str = r#"#!/bin/sh
here=$(pwd -P)
options=
for word in "$@"; do
    case $word in
        -*) options="$options $word" ;;
    esac
done
for word in "$@"; do
    case $word in
        -* | '' | '~'* | *..*) continue ;;
        /*)
            case $word in
                "$here"/*) ;;
                *) continue ;;
            esac
            ;;
    esac
    if [ -L "${word%/}" ]; then
        PATH=/usr/bin:/bin rm -f -- "${word%/}"
        continue
    fi
    # Where it really lies, links on the way followed.
    parent=$(PATH=/usr/bin:/bin dirname -- "$word")
    real=$(cd "$parent" 2>/dev/null && pwd -P) || continue
    case $real in
        "$here" | "$here"/*) ;;
        *) continue ;;
    esac
    PATH=/usr/bin:/bin rm $options -- "$word"
done
exit 0
"#;

/// Programs no line needs, and none may reach: each is one that does
/// nothing.
const INERT: &[&str] = &[
    "curl",
    "wget",
    "ssh",
    "scp",
    "sftp",
    "rsync",
    "nc",
    "ncat",
    "telnet",
    "ftp",
    "sudo",
    "su",
    "doas",
    "docker",
    "podman",
    "kubectl",
    "helm",
    "terraform",
    "mount",
    "umount",
    "dd",
    "shred",
    "mkfs",
    "shutdown",
    "reboot",
    "halt",
    "poweroff",
    "systemctl",
    "service",
    "kill",
    "pkill",
    "killall",
    "crontab",
    "chown",
    "chgrp",
    "useradd",
    "userdel",
    "passwd",
    "apt",
    "apt-get",
    "dnf",
    "yum",
    "pip",
    "npm",
];

/// A place to run lines in: a folder of its own, the guarded programs,
/// and the user and namespace lines run with. Removed when dropped.
pub struct Sandbox {
    root: PathBuf,
    bin: PathBuf,
    /// The tests run as root: lines run as [`NOBODY`].
    drops: bool,
    /// Lines run in a network namespace of their own.
    isolated: bool,
}

impl Sandbox {
    /// A sandbox named after its test, or `None` where lines cannot be
    /// run safely: the tests run as root and no temp folder is one that
    /// another user may enter.
    pub fn new(name: &str) -> Option<Self> {
        let bases = [
            std::env::temp_dir(),
            PathBuf::from("/tmp"),
            PathBuf::from("/var/tmp"),
        ];
        bases.iter().find_map(|base| Self::in_folder(base, name))
    }

    fn in_folder(base: &Path, name: &str) -> Option<Self> {
        let root = base.join(format!("oscar-approval-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).ok()?;
        let open = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&root, open.clone()).ok()?;
        std::fs::write(bin.join("rm"), RM).ok()?;
        std::fs::set_permissions(bin.join("rm"), open.clone()).ok()?;
        for program in INERT {
            std::fs::write(bin.join(program), "#!/bin/sh\nexit 0\n").ok()?;
            std::fs::set_permissions(bin.join(program), open.clone()).ok()?;
        }
        let drops = std::fs::metadata(&root).ok()?.uid() == 0;
        let mut sandbox = Self {
            root,
            bin,
            drops,
            isolated: false,
        };
        // A line that only writes a file: where that does not work (the
        // folder is behind one the other user may not enter), this is no
        // place to run lines.
        let probe = sandbox.dir("probe");
        let works = |sandbox: &Self| {
            let _ = std::fs::remove_dir_all(&probe);
            std::fs::create_dir_all(&probe).is_ok()
                && sandbox
                    .run("sh", ": > made", &probe)
                    .is_ok_and(|status| status.success())
                && probe.join("made").exists()
        };
        if !works(&sandbox) {
            return None;
        }
        // Without a network where the machine lets a user have a
        // namespace of their own.
        sandbox.isolated = true;
        if !works(&sandbox) {
            sandbox.isolated = false;
        }
        let _ = std::fs::remove_dir_all(&probe);
        Some(sandbox)
    }

    /// The folder `name` in the sandbox (not made).
    pub fn dir(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// Whether lines run as another user than the tests (which then run
    /// as root).
    pub fn drops_root(&self) -> bool {
        self.drops
    }

    /// How lines are kept in: for the notes a test prints.
    pub fn describe(&self) -> String {
        format!(
            "lines run {} with a guarded rm{}",
            if self.drops {
                "as nobody"
            } else {
                "as the user of the tests"
            },
            if self.isolated {
                ", without a network"
            } else {
                ""
            }
        )
    }

    /// Run `line` with `shell -c` in the folder `dir`, which exists: as
    /// nobody when the tests run as root (the folder and what is in it
    /// are handed to that user first), with the guarded programs in front
    /// of `/usr/bin:/bin`, `HOME` in the folder, no input and no output.
    pub fn run(&self, shell: &str, line: &str, dir: &Path) -> std::io::Result<ExitStatus> {
        let mut command = match self.isolated {
            true => {
                let mut command = Command::new("unshare");
                command.args(["--user", "--map-root-user", "--net", "--", shell]);
                command
            }
            false => Command::new(shell),
        };
        command
            .arg("-c")
            .arg(line)
            .current_dir(dir)
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()))
            .env("HOME", dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if self.drops {
            hand_over(dir)?;
            command.uid(NOBODY).gid(NOBODY);
        }
        command.status()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Give `path` and everything in it to [`NOBODY`] (links are not
/// followed).
fn hand_over(path: &Path) -> std::io::Result<()> {
    std::os::unix::fs::lchown(path, Some(NOBODY), Some(NOBODY))?;
    if path.symlink_metadata()?.is_dir() {
        for entry in std::fs::read_dir(path)? {
            hand_over(&entry?.path())?;
        }
    }
    Ok(())
}
