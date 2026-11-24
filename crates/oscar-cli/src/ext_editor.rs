//! Writing a message in your own editor (Ctrl+G, Ctrl+X Ctrl+E, `/prompt`).
//!
//! The draft goes to a private temporary file (0600, in
//! `$OSCAR_HOME/tmp`), `$VISUAL` or `$EDITOR` (else `vi`, else `nano`)
//! opens it with the terminal handed over, and what is saved comes back as
//! the draft; the file is removed afterwards. The editor runs without
//! Oscar's secrets in its environment, like shell-mode commands.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The editor to run, as program and arguments: `$VISUAL`, then
/// `$EDITOR` (split on blanks, so `code --wait` works), then `vi` or
/// `nano`, whichever is on `path`.
pub fn command(env: impl Fn(&str) -> Option<String>, path: Option<OsString>) -> Vec<String> {
    for name in ["VISUAL", "EDITOR"] {
        if let Some(value) = env(name) {
            let words: Vec<String> = value.split_whitespace().map(str::to_string).collect();
            if !words.is_empty() {
                return words;
            }
        }
    }
    for fallback in ["vi", "nano"] {
        if on_path(fallback, path.as_deref()).is_some() {
            return vec![fallback.to_string()];
        }
    }
    vec!["vi".to_string()]
}

/// The editor for this process's environment.
pub fn from_env() -> Vec<String> {
    command(|name| std::env::var(name).ok(), std::env::var_os("PATH"))
}

/// Where `program` is on `path`, if it is there and runnable.
pub fn on_path(program: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .map(|dir| dir.join(program))
        .find(|candidate| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                candidate
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            }
            #[cfg(not(unix))]
            {
                candidate.is_file()
            }
        })
}

/// Edit `initial` with `editor` in a private file under `dir`; the saved
/// text (one trailing newline removed), or why not. Blocks while the
/// editor runs; the caller hands it the terminal first.
pub fn edit(initial: &str, dir: &Path, editor: &[String]) -> Result<String, String> {
    let Some((program, args)) = editor.split_first() else {
        return Err("no editor is set ($VISUAL or $EDITOR)".into());
    };
    create_private_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let file = dir.join(format!(
        "draft-{}-{}.md",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    write_private(&file, initial).map_err(|e| format!("{}: {e}", file.display()))?;
    let result = run(program, args, &file).and_then(|()| {
        std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))
    });
    let _ = std::fs::remove_file(&file);
    let text = result?;
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(&text);
    Ok(text.to_string())
}

fn run(program: &str, args: &[String], file: &Path) -> Result<(), String> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args).arg(file);
    // The user's own editor, without Oscar's secrets.
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(oscar_tools::host::is_secret) {
            cmd.env_remove(name);
        }
    }
    let status = cmd
        .status()
        .map_err(|e| format!("could not start the editor `{program}`: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "the editor `{program}` exited with {status}; the draft is unchanged"
        ))
    }
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(text.as_bytes())?;
    if !text.is_empty() && !text.ends_with('\n') {
        file.write_all(b"\n")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> oscar_testkit::TempDir {
        oscar_testkit::TempDir::new(&format!("editor-{name}"))
    }

    /// A fake `$EDITOR`: a shell script.
    fn script(dir: &Path, body: &str) -> String {
        let path = dir.join("fake-editor");
        oscar_testkit::write_executable(&path, format!("#!/bin/sh\n{body}\n"));
        path.display().to_string()
    }

    #[test]
    fn the_editor_edits_a_private_file_and_the_text_comes_back() {
        let root = temp("edit");
        let editor = script(
            &root,
            r#"printf 'mode %s\n' "$(stat -c %a "$1")" >> "$1"; printf 'second line\n' >> "$1""#,
        );
        let tmp = root.join("home").join("tmp");
        let text = edit("my draft", &tmp, std::slice::from_ref(&editor)).unwrap();
        assert_eq!(text, "my draft\nmode 600\nsecond line");
        assert_eq!(
            std::fs::read_dir(&tmp).unwrap().count(),
            0,
            "the temporary file is gone"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&tmp).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // Arguments from $EDITOR come before the file.
        let echo = script(&root, r#"printf '%s|' "$@" > "$2""#);
        let text = edit("", &tmp, &[echo, "--wait".into()]).unwrap();
        assert!(text.starts_with("--wait|"), "{text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failing_editor_keeps_the_draft_and_removes_the_file() {
        let root = temp("fail");
        let editor = script(&root, "exit 1");
        let tmp = root.join("tmp");
        let err = edit("keep me", &tmp, &[editor]).unwrap_err();
        assert!(err.contains("the draft is unchanged"), "{err}");
        assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);
        let err = edit("x", &tmp, &["/nonexistent/oscar-editor".into()]).unwrap_err();
        assert!(err.contains("could not start"), "{err}");
        assert!(edit("x", &tmp, &[]).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn visual_wins_over_editor_and_vi_or_nano_are_the_fallbacks() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(
            command(env(&[("VISUAL", "code --wait"), ("EDITOR", "vim")]), None),
            vec!["code", "--wait"]
        );
        assert_eq!(command(env(&[("EDITOR", "nvim")]), None), vec!["nvim"]);
        assert_eq!(command(env(&[("EDITOR", "  ")]), None), vec!["vi"]);
        // Only nano on PATH: nano.
        let root = temp("path");
        script(&root, "true");
        std::fs::rename(root.join("fake-editor"), root.join("nano")).unwrap();
        assert_eq!(
            command(env(&[]), Some(root.to_path_buf().into_os_string())),
            vec!["nano"]
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
