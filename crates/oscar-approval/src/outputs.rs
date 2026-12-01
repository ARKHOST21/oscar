//! Programs that write a file one of their own options names, or put
//! files into a folder under names of their own: `curl -o FILE`, `wget -O
//! FILE` and `wget -P DIR`, `sort -o FILE`, `sponge FILE`, `tar -x -C
//! DIR`, `unzip -d DIR`, `git clone URL DIR`, and `curl -O` or `wget`
//! where the command stands.
//!
//! What they write is judged like `tee` into it: by the write guard for
//! the credential locations (`Policy::credential_write`) and by the
//! secret stores (`reads::Scan::written_by`). Both ask [`outputs`], which
//! reads the words of one command as that program reads them and looks
//! at no file. A program is looked up by its name; a command of any other
//! program costs that one lookup.

/// What a program writes, as its words say it.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Outputs {
    /// The files it writes under the name it is given (`curl -o FILE`,
    /// `sort -o FILE`, `sponge FILE`).
    pub files: Vec<String>,
    /// The folders it puts files into.
    pub folders: Vec<Into>,
}

/// A folder a program puts files into.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Into {
    /// The folder as it is written; `None` for the one the command
    /// stands in.
    pub folder: Option<String>,
    /// The names of the files, where the command shows them (the last
    /// name of each URL).
    pub names: Vec<String>,
    /// It writes names the command does not show: what an archive or a
    /// repository holds, a name the server chooses, a list of URLs in a
    /// file.
    pub unseen: bool,
}

/// Whether `base` is a program [`outputs`] knows that the write guard
/// did not look at before (`tar` and `unzip` it did, see
/// `Policy::credential_write`).
pub(crate) fn fetches(base: &str) -> bool {
    matches!(
        base,
        "curl" | "wget" | "sort" | "sponge" | "git" | "7z" | "7za" | "7zr" | "7zz" | "cpio"
    )
}

/// What `base args` writes; `None` for a program this does not know and
/// for a command of one that writes nothing it names (`curl URL`, `sort
/// file`, `tar -cf`, `git status`).
pub(crate) fn outputs(base: &str, args: &[String]) -> Option<Outputs> {
    let out = match base {
        "curl" => curl(args),
        "wget" => wget(args),
        "sort" => sort(args),
        "sponge" => Outputs {
            files: args
                .iter()
                .find(|arg| !arg.starts_with('-'))
                .cloned()
                .into_iter()
                .collect(),
            folders: Vec::new(),
        },
        "git" => git(args),
        "tar" | "gtar" | "bsdtar" => tar(args),
        "unzip" => unzip(args),
        "7z" | "7za" | "7zr" | "7zz" => seven_zip(args),
        "cpio" => cpio(args),
        _ => return None,
    };
    (!out.files.is_empty() || !out.folders.is_empty()).then_some(out)
}

/// The short options of the word at `*at` (`-sSLo`), each told to `see`
/// with its value if it is one of `valued`: the rest of the word, or the
/// next word, which `*at` then stands on. `false` for a word that is no
/// group of short options.
fn shorts<'a>(
    args: &'a [String],
    at: &mut usize,
    valued: &str,
    mut see: impl FnMut(char, Option<&'a str>),
) -> bool {
    let Some(group) = args[*at]
        .strip_prefix('-')
        .filter(|group| !group.is_empty() && !group.starts_with('-'))
    else {
        return false;
    };
    for (i, letter) in group.char_indices() {
        if !valued.contains(letter) {
            see(letter, None);
            continue;
        }
        let rest = &group[i + letter.len_utf8()..];
        if rest.is_empty() {
            *at += 1;
            see(letter, args.get(*at).map(String::as_str));
        } else {
            see(letter, Some(rest));
        }
        break;
    }
    true
}

/// A long option (`--output`, `--output=FILE`): its name and the value
/// written in the same word.
fn long(arg: &str) -> Option<(&str, Option<&str>)> {
    if !arg.starts_with("--") || arg.len() == 2 {
        return None;
    }
    Some(match arg.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (arg, None),
    })
}

/// The value of a long option: the one in its word, or the next word,
/// which `*at` then stands on.
fn value<'a>(args: &'a [String], at: &mut usize, inline: Option<&'a str>) -> Option<&'a str> {
    inline.or_else(|| {
        *at += 1;
        args.get(*at).map(String::as_str)
    })
}

/// The last name of a URL, which `curl -O` and `wget` save it under;
/// `None` for one with no name behind its host.
fn url_name(url: &str) -> Option<String> {
    let plain = url.split(['?', '#']).next().unwrap_or(url);
    let path = match plain.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?.1,
        None => plain.split_once('/')?.1,
    };
    let name = path.rsplit('/').next().unwrap_or(path);
    (!name.is_empty() && name != "." && name != "..").then(|| name.to_string())
}

/// `curl`: `-o FILE` and `--output FILE`, the other files it is told to
/// write (`-D`, `-c`, `--trace`, `--stderr`, `--libcurl`, `--etag-save`),
/// and `-O`, which saves each URL under its last name where the command
/// stands or in `--output-dir DIR`.
fn curl(args: &[String]) -> Outputs {
    // Short options that take a value: the word behind them is no URL.
    const VALUED: &str = "AbcCdDeEFHKmoPQrtTuUwxXyYz";
    const FILES: [&str; 8] = [
        "--output",
        "--dump-header",
        "--cookie-jar",
        "--trace",
        "--trace-ascii",
        "--stderr",
        "--libcurl",
        "--etag-save",
    ];
    // Long options with a value that is no file it writes.
    const OTHER: [&str; 40] = [
        "--header",
        "--data",
        "--data-raw",
        "--data-binary",
        "--data-urlencode",
        "--data-ascii",
        "--json",
        "--form",
        "--form-string",
        "--user",
        "--request",
        "--user-agent",
        "--referer",
        "--cookie",
        "--max-time",
        "--connect-timeout",
        "--retry",
        "--retry-delay",
        "--retry-max-time",
        "--proxy",
        "--proxy-user",
        "--cacert",
        "--capath",
        "--cert",
        "--key",
        "--pass",
        "--range",
        "--resolve",
        "--connect-to",
        "--write-out",
        "--config",
        "--upload-file",
        "--interface",
        "--limit-rate",
        "--max-filesize",
        "--max-redirs",
        "--oauth2-bearer",
        "--unix-socket",
        "--netrc-file",
        "--continue-at",
    ];
    let mut files: Vec<&str> = Vec::new();
    let mut urls: Vec<&str> = Vec::new();
    let mut folder: Option<&str> = None;
    let (mut remote, mut unseen) = (false, false);
    let mut at = 0usize;
    while at < args.len() {
        let arg = args[at].as_str();
        if let Some((name, inline)) = long(arg) {
            match name {
                "--remote-name" | "--remote-name-all" => remote = true,
                "--remote-header-name" => unseen = true,
                "--output-dir" => folder = value(args, &mut at, inline),
                "--url" => urls.extend(value(args, &mut at, inline)),
                _ if FILES.contains(&name) => files.extend(value(args, &mut at, inline)),
                _ if OTHER.contains(&name) => {
                    value(args, &mut at, inline);
                }
                _ => {}
            }
        } else if !shorts(args, &mut at, VALUED, |letter, value| match letter {
            'o' | 'D' | 'c' => files.extend(value),
            'O' => remote = true,
            'J' => unseen = true,
            _ => {}
        }) {
            urls.push(arg);
        }
        at += 1;
    }
    let mut out = Outputs::default();
    let named = |files: Vec<&str>| -> Vec<String> {
        files
            .into_iter()
            .filter(|file| *file != "-")
            .map(str::to_string)
            .collect()
    };
    match folder {
        // `--output-dir DIR -o name` writes `DIR/name`.
        Some(folder) => {
            let mut names = named(files);
            if remote {
                names.extend(urls.iter().filter_map(|url| url_name(url)));
            }
            if !names.is_empty() || (remote && unseen) {
                out.folders.push(Into {
                    folder: Some(folder.to_string()),
                    names,
                    unseen: remote && unseen,
                });
            }
        }
        None => {
            out.files = named(files);
            if remote {
                let names: Vec<String> = urls.iter().filter_map(|url| url_name(url)).collect();
                if !names.is_empty() || unseen {
                    out.folders.push(Into {
                        folder: None,
                        names,
                        unseen,
                    });
                }
            }
        }
    }
    out
}

/// `wget`: `-O FILE`, its log (`-o`, `-a`) and `--save-cookies`; without
/// `-O` each URL is saved under its last name where the command stands,
/// or in `-P DIR`. A name the command does not show: one the server
/// chooses (`--content-disposition`), the URLs of a file (`-i`), what a
/// site holds (`-r`, `-m`).
fn wget(args: &[String]) -> Outputs {
    const VALUED: &str = "oaeiBtOTwQPUlARDIX";
    let mut out = Outputs::default();
    let mut urls: Vec<&str> = Vec::new();
    let mut folder: Option<&str> = None;
    let (mut document, mut unseen) = (false, false);
    let mut at = 0usize;
    while at < args.len() {
        let arg = args[at].as_str();
        if let Some((name, inline)) = long(arg) {
            match name {
                "--output-document" => {
                    document = true;
                    out.files
                        .extend(value(args, &mut at, inline).map(str::to_string));
                }
                "--output-file" | "--append-output" | "--save-cookies" => {
                    out.files
                        .extend(value(args, &mut at, inline).map(str::to_string));
                }
                "--directory-prefix" => folder = value(args, &mut at, inline),
                "--input-file" => {
                    unseen = true;
                    value(args, &mut at, inline);
                }
                "--recursive"
                | "--mirror"
                | "--content-disposition"
                | "--trust-server-names"
                | "--force-directories"
                | "--page-requisites" => unseen = true,
                _ => {}
            }
        } else if arg.starts_with("-n") && arg.len() == 3 {
            // `-nc`, `-nd`, `-nH`, `-nv`, `-np`: one option each.
        } else if !shorts(args, &mut at, VALUED, |letter, value| match letter {
            'O' => {
                document = true;
                out.files.extend(value.map(str::to_string));
            }
            'o' | 'a' => out.files.extend(value.map(str::to_string)),
            'P' => folder = value,
            'i' | 'r' | 'm' | 'x' | 'p' => unseen = true,
            _ => {}
        }) {
            urls.push(arg);
        }
        at += 1;
    }
    out.files.retain(|file| file != "-");
    if !document && (!urls.is_empty() || unseen) {
        out.folders.push(Into {
            folder: folder.map(str::to_string),
            names: urls
                .iter()
                .map(|url| url_name(url).unwrap_or_else(|| "index.html".to_string()))
                .collect(),
            unseen,
        });
    }
    out
}

/// `sort -o FILE`, `-oFILE`, `--output=FILE`.
fn sort(args: &[String]) -> Outputs {
    const VALUED: &str = "kStTo";
    let mut out = Outputs::default();
    let mut at = 0usize;
    while at < args.len() {
        let arg = args[at].as_str();
        if arg == "--" {
            break;
        }
        if let Some((name, inline)) = long(arg) {
            if name == "--output" {
                out.files
                    .extend(value(args, &mut at, inline).map(str::to_string));
            }
        } else {
            shorts(args, &mut at, VALUED, |letter, value| {
                if letter == 'o' {
                    out.files.extend(value.map(str::to_string));
                }
            });
        }
        at += 1;
    }
    out
}

/// `git clone URL [DIR]`: the files of the repository go into `DIR`, or
/// into a folder named after the repository where the command stands;
/// `--separate-git-dir DIR` takes its `.git`. `git -C DIR clone …` runs
/// in `DIR`.
fn git(args: &[String]) -> Outputs {
    // Options of `git` itself, in front of the command, that take a word.
    const GLOBAL: [&str; 7] = [
        "-C",
        "-c",
        "--git-dir",
        "--work-tree",
        "--namespace",
        "--super-prefix",
        "--config-env",
    ];
    // Options of `git clone` that take a word.
    const VALUED: [&str; 20] = [
        "-b",
        "--branch",
        "-o",
        "--origin",
        "-u",
        "--upload-pack",
        "--reference",
        "--reference-if-able",
        "--depth",
        "-j",
        "--jobs",
        "--template",
        "-c",
        "--config",
        "--shallow-since",
        "--shallow-exclude",
        "--filter",
        "--server-option",
        "--bundle-uri",
        "--revision",
    ];
    let mut out = Outputs::default();
    let mut from: Option<&str> = None;
    let mut at = 0usize;
    while let Some(arg) = args.get(at).map(String::as_str) {
        if !arg.starts_with('-') {
            break;
        }
        if GLOBAL.contains(&arg) {
            at += 1;
            if arg == "-C" {
                from = args.get(at).map(String::as_str);
            }
        }
        at += 1;
    }
    let below = |folder: &str| match from {
        Some(from) if !folder.starts_with(['/', '~', '$']) => {
            format!("{}/{folder}", from.trim_end_matches('/'))
        }
        _ => folder.to_string(),
    };
    match args.get(at).map(String::as_str) {
        Some("clone") => {}
        // `git archive -o FILE` (`--output FILE`, `--output=FILE`).
        Some("archive") => {
            let mut rest = args[at + 1..].iter().map(String::as_str);
            while let Some(arg) = rest.next() {
                let file = match arg {
                    "--" => break,
                    "-o" | "--output" => rest.next(),
                    _ => arg
                        .strip_prefix("--output=")
                        .or_else(|| arg.strip_prefix("-o").filter(|file| !file.is_empty())),
                };
                if let Some(file) = file {
                    out.files.push(below(file));
                }
            }
            return out;
        }
        // `git worktree add DIR`: a tree of the repository's files.
        Some("worktree") if args.get(at + 1).map(String::as_str) == Some("add") => {
            const VALUED: [&str; 4] = ["-b", "-B", "--reason", "--orphan"];
            let mut rest = args[at + 2..].iter().map(String::as_str);
            while let Some(arg) = rest.next() {
                if VALUED.contains(&arg) {
                    rest.next();
                } else if !arg.starts_with('-') {
                    out.folders.push(Into {
                        folder: Some(below(arg)),
                        names: Vec::new(),
                        unseen: true,
                    });
                    break;
                }
            }
            return out;
        }
        _ => return out,
    }
    at += 1;
    let mut named: Vec<&str> = Vec::new();
    let mut only_names = false;
    while let Some(arg) = args.get(at).map(String::as_str) {
        if only_names || !arg.starts_with('-') || arg == "-" {
            named.push(arg);
        } else if arg == "--" {
            only_names = true;
        } else if let Some(folder) = arg.strip_prefix("--separate-git-dir=") {
            out.folders.push(Into {
                folder: Some(below(folder)),
                names: Vec::new(),
                unseen: true,
            });
        } else if arg == "--separate-git-dir" {
            at += 1;
            if let Some(folder) = args.get(at) {
                out.folders.push(Into {
                    folder: Some(below(folder)),
                    names: Vec::new(),
                    unseen: true,
                });
            }
        } else if VALUED.contains(&arg) {
            at += 1;
        }
        at += 1;
    }
    let folder = match named.as_slice() {
        [] => return out,
        // Named after the repository: `host:team/tool.git` is `tool`.
        [repository] => {
            let name = repository.trim_end_matches('/');
            let name = name.strip_suffix("/.git").unwrap_or(name);
            let name = name.rsplit(['/', ':']).next().unwrap_or(name);
            let name = name.strip_suffix(".git").unwrap_or(name);
            if name.is_empty() {
                return out;
            }
            name.to_string()
        }
        [_, folder, ..] => folder.to_string(),
    };
    out.folders.push(Into {
        folder: Some(below(&folder)),
        names: Vec::new(),
        unseen: true,
    });
    out
}

/// `tar -x`: what the archive holds goes into each `-C DIR`
/// (`--directory`, `--one-top-level=DIR`), or where the command stands.
fn tar(args: &[String]) -> Outputs {
    const VALUED: &str = "bCfFgHIKLNTVX";
    let mut out = Outputs::default();
    let mut folders: Vec<&str> = Vec::new();
    let mut extracts = false;
    let mut at = 0usize;
    // `tar xzfC archive DIR`: the letters first, their values behind
    // them in the same order.
    if let Some(mode) = args
        .first()
        .filter(|mode| !mode.starts_with('-') && mode.chars().all(|c| c.is_ascii_alphanumeric()))
    {
        extracts = mode.contains('x');
        for letter in mode.chars().filter(|letter| VALUED.contains(*letter)) {
            at += 1;
            if letter == 'C' {
                folders.extend(args.get(at).map(String::as_str));
            }
        }
        at += 1;
    }
    while at < args.len() {
        let arg = args[at].as_str();
        if let Some((name, inline)) = long(arg) {
            match name {
                "--extract" | "--get" => extracts = true,
                "--directory" => folders.extend(value(args, &mut at, inline)),
                "--one-top-level" => folders.extend(inline),
                _ => {}
            }
        } else {
            shorts(args, &mut at, VALUED, |letter, value| match letter {
                'x' => extracts = true,
                'C' => folders.extend(value),
                _ => {}
            });
        }
        at += 1;
    }
    if !extracts {
        return out;
    }
    if folders.is_empty() {
        out.folders.push(Into {
            folder: None,
            names: Vec::new(),
            unseen: true,
        });
    }
    out.folders.extend(folders.into_iter().map(|folder| Into {
        folder: Some(folder.to_string()),
        names: Vec::new(),
        unseen: true,
    }));
    out
}

/// `unzip archive [-d DIR]`: what the archive holds goes into `DIR`, or
/// where the command stands. Not where it only lists, tests or prints
/// (`-l`, `-t`, `-p`, `-c`, `-v`, `-z`, `-Z`).
fn unzip(args: &[String]) -> Outputs {
    let mut out = Outputs::default();
    let mut folder: Option<&str> = None;
    let mut only_looks = false;
    let mut at = 0usize;
    while at < args.len() {
        shorts(args, &mut at, "dPx", |letter, value| match letter {
            'd' => folder = value,
            'l' | 't' | 'p' | 'c' | 'v' | 'z' | 'Z' => only_looks = true,
            _ => {}
        });
        at += 1;
    }
    if !only_looks && !args.is_empty() {
        out.folders.push(Into {
            folder: folder.map(str::to_string),
            names: Vec::new(),
            unseen: true,
        });
    }
    out
}

/// `7z x ARCHIVE -oDIR` (and `e`): what the archive holds goes into
/// `DIR`, or where the command stands.
fn seven_zip(args: &[String]) -> Outputs {
    let mut out = Outputs::default();
    if !matches!(args.first().map(String::as_str), Some("x" | "e")) {
        return out;
    }
    let folder = args[1..]
        .iter()
        .find_map(|arg| arg.strip_prefix("-o").filter(|folder| !folder.is_empty()));
    out.folders.push(Into {
        folder: folder.map(str::to_string),
        names: Vec::new(),
        unseen: true,
    });
    out
}

/// `cpio -i` (`--extract`, `-p DIR`): what the archive holds goes into
/// `-D DIR` (`--directory=DIR`), or where the command stands; with `-p`
/// into the folder it names.
fn cpio(args: &[String]) -> Outputs {
    let mut out = Outputs::default();
    let mut extracts = false;
    let mut folder: Option<&str> = None;
    let mut rest = args.iter().map(String::as_str);
    let mut passed: Option<&str> = None;
    let mut passes = false;
    while let Some(arg) = rest.next() {
        if let Some(dir) = arg.strip_prefix("--directory=") {
            folder = Some(dir);
        } else if arg == "--directory" || arg == "-D" {
            folder = rest.next();
        } else if arg == "--extract" {
            extracts = true;
        } else if arg == "--pass-through" {
            passes = true;
        } else if arg.starts_with("--") {
        } else if let Some(letters) = arg.strip_prefix('-') {
            extracts |= letters.contains('i');
            passes |= letters.contains('p');
            if let Some(at) = letters.find('D') {
                let dir = &letters[at + 1..];
                folder = match dir.is_empty() {
                    true => rest.next(),
                    false => Some(dir),
                };
            }
        } else if passes && passed.is_none() {
            passed = Some(arg);
        }
    }
    if passes && let Some(dir) = passed {
        folder = Some(dir);
    }
    if extracts || passes {
        out.folders.push(Into {
            folder: folder.map(str::to_string),
            names: Vec::new(),
            unseen: true,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(line: &str) -> Option<Outputs> {
        let mut words = line.split_whitespace().map(str::to_string);
        let base = words.next().unwrap();
        outputs(&base, &words.collect::<Vec<_>>())
    }

    fn files(line: &str) -> Vec<String> {
        of(line).map(|out| out.files).unwrap_or_default()
    }

    /// Each folder with its names, `*` for names that are not shown and
    /// `.` for where the command stands.
    fn folders(line: &str) -> Vec<String> {
        of(line)
            .map(|out| out.folders)
            .unwrap_or_default()
            .into_iter()
            .map(|into| {
                let mut names = into.names;
                if into.unseen {
                    names.push("*".to_string());
                }
                format!(
                    "{}:{}",
                    into.folder.as_deref().unwrap_or("."),
                    names.join(",")
                )
            })
            .collect()
    }

    #[test]
    fn the_file_an_option_names() {
        for (line, file) in [
            ("curl -s https://e.com/x -o out.json", "out.json"),
            ("curl -sSLo out.json https://e.com/x", "out.json"),
            ("curl -oout.json https://e.com/x", "out.json"),
            ("curl --output out.json https://e.com/x", "out.json"),
            ("curl --output=out.json https://e.com/x", "out.json"),
            ("curl -H Accept:x -D head.txt https://e.com/x", "head.txt"),
            ("curl -c jar.txt https://e.com/x", "jar.txt"),
            ("wget -q -O out.json https://e.com/x", "out.json"),
            ("wget -qO out.json https://e.com/x", "out.json"),
            ("wget -Oout.json https://e.com/x", "out.json"),
            (
                "wget --output-document=out.json https://e.com/x",
                "out.json",
            ),
            ("wget -nc -O out.json https://e.com/x", "out.json"),
            ("sort -o sorted.txt in.txt", "sorted.txt"),
            ("sort -uo sorted.txt in.txt", "sorted.txt"),
            ("sort -k 2 -osorted.txt in.txt", "sorted.txt"),
            ("sort --output=sorted.txt in.txt", "sorted.txt"),
            ("sort in.txt --output sorted.txt", "sorted.txt"),
            ("sponge out.txt", "out.txt"),
            ("sponge -a out.txt", "out.txt"),
        ] {
            assert_eq!(files(line), [file], "{line}");
            assert!(folders(line).is_empty(), "{line}: {:?}", folders(line));
        }
        // To the standard output: no file.
        for line in [
            "curl https://e.com/x",
            "curl -s -o - https://e.com/x",
            "curl -X POST -d o=1 https://e.com/x",
            "curl -XPOST https://e.com/O",
            "wget -qO- https://e.com/x",
            "sort in.txt",
            "sort -k 2 -t , in.txt",
            "sort -- -o",
            "sponge",
            "git status",
            "git commit -m clone",
            "tar -cf a.tar -C src .",
            "tar tf a.tar",
            "unzip -l a.zip",
        ] {
            assert_eq!(of(line), None, "{line}");
        }
    }

    #[test]
    fn the_folder_files_are_put_into() {
        for (line, into) in [
            ("curl -sO https://e.com/a/tool.tgz", ".:tool.tgz"),
            ("curl -O https://e.com/a -O https://e.com/b", ".:a,b"),
            (
                "curl --remote-name https://e.com/a/tool.tgz?x=1",
                ".:tool.tgz",
            ),
            ("curl -OJ https://e.com/get", ".:get,*"),
            ("curl -O --output-dir dl https://e.com/a.tgz", "dl:a.tgz"),
            (
                "curl --output-dir dl -o b.tgz https://e.com/a.tgz",
                "dl:b.tgz",
            ),
            ("wget https://e.com/a/tool.tgz", ".:tool.tgz"),
            ("wget -q https://e.com", ".:index.html"),
            ("wget -q -P dl https://e.com/a.tgz", "dl:a.tgz"),
            ("wget -Pdl https://e.com/a.tgz", "dl:a.tgz"),
            ("wget --directory-prefix=dl https://e.com/a.tgz", "dl:a.tgz"),
            ("wget -r -P dl https://e.com/site/", "dl:index.html,*"),
            ("wget -i urls.txt -P dl", "dl:*"),
            ("git clone https://e.com/team/tool.git", "tool:*"),
            ("git clone git@e.com:team/tool.git", "tool:*"),
            (
                "git clone https://e.com/team/tool.git src/tool",
                "src/tool:*",
            ),
            (
                "git clone --depth 1 -b main https://e.com/t.git dir",
                "dir:*",
            ),
            ("git clone -q -- https://e.com/t.git dir", "dir:*"),
            ("git -C work clone https://e.com/t.git", "work/t:*"),
            (
                "git -c a.b=c -C work clone https://e.com/t.git /srv/t",
                "/srv/t:*",
            ),
            ("tar -xf a.tar", ".:*"),
            ("tar xzf a.tgz", ".:*"),
            ("tar -xf a.tar -C build", "build:*"),
            ("tar -C build -xzf a.tgz", "build:*"),
            ("tar xf a.tar --directory=build", "build:*"),
            ("tar --extract --file a.tar --directory build", "build:*"),
            ("tar xfC a.tar build", "build:*"),
            ("tar -xzfa.tgz -Cbuild", "build:*"),
            ("unzip a.zip", ".:*"),
            ("unzip -o a.zip -d build", "build:*"),
            ("unzip -qq a.zip -dbuild", "build:*"),
        ] {
            assert_eq!(folders(line), [into], "{line}");
            assert!(files(line).is_empty(), "{line}: {:?}", files(line));
        }
        assert_eq!(
            folders("git clone --separate-git-dir=/srv/git https://e.com/t.git dir"),
            ["/srv/git:*", "dir:*"]
        );
        assert_eq!(folders("tar -xf a.tar -C a -C b"), ["a:*", "b:*"]);
    }
}
