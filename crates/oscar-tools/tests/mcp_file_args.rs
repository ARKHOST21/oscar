//! Local files as MCP tool arguments (`oscar-file+base64:<path>`,
//! `oscar-file+data:<path>`): what is read is what `read_file` would read,
//! refused where it refuses and with its words, in every reach; and through
//! the gate to a real (local, fake) MCP server the bytes arrive whole while
//! the call the conversation keeps stays the short reference.
//! Every case uses its own folders; no network.

use oscar_core::gate::{self, Gated};
use oscar_core::tool::Registry;
use oscar_core::{
    ApprovalPrompt, Approver, Decision, PathGuard, Reach, Remote, RemoteFs, RemoteKind, RemoteStat,
    Tool, ToolCall, ToolContext,
};
use oscar_mcp::file_args::MAX_FILE_BYTES;
use oscar_mcp::{FileReader, McpCallTool, McpManager, McpServerTool, McpTool, ServerConfig};
use oscar_tools::{ArgFiles, ReadFile};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

struct Dirs {
    _root: oscar_testkit::TempDir,
    root: PathBuf,
    ws: PathBuf,
    home: PathBuf,
    oscar: PathBuf,
}

fn setup(tag: &str) -> Dirs {
    let root = oscar_testkit::TempDir::canonical(&format!("mcp-files-{tag}"));
    let path = root.path().to_path_buf();
    let dirs = Dirs {
        ws: path.join("ws"),
        home: path.join("home"),
        oscar: path.join("home/.oscar"),
        root: path,
        _root: root,
    };
    for dir in [&dirs.ws, &dirs.home, &dirs.oscar] {
        std::fs::create_dir_all(dir).unwrap();
    }
    dirs
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn guard(d: &Dirs) -> PathGuard {
    PathGuard::for_home(&d.home).with_oscar_home(&d.oscar)
}

/// Host mode as the CLI sets it up: any path but Oscar's home, whose skill
/// folder is readable.
fn host(d: &Dirs) -> ToolContext {
    ToolContext::new(&d.ws)
        .with_reach(Reach::Host {
            protected: vec![d.oscar.clone()],
            readable: vec![d.oscar.join("skills")],
        })
        .with_paths(guard(d))
}

/// The workspace and Docker sandboxes: file tools see the workspace only.
fn sandbox(d: &Dirs) -> ToolContext {
    ToolContext::new(&d.ws).with_paths(guard(d))
}

async fn arg(ctx: &ToolContext, path: &str) -> Result<Vec<u8>, String> {
    arg_capped(ctx, path, MAX_FILE_BYTES).await
}

async fn arg_capped(ctx: &ToolContext, path: &str, max: u64) -> Result<Vec<u8>, String> {
    ArgFiles.read(ctx, path, max).await.map(|file| file.bytes)
}

/// What `read_file` says to the same path when it does not show the file:
/// its refusal, or its answer that the file is not shown (binary, a
/// document that cannot be read). `None` when it shows the file.
async fn read_file(ctx: &ToolContext, path: &str) -> Option<String> {
    match ReadFile.run(json!({"path": path}), ctx).await {
        Ok(out) if out.is_error => Some(out.content),
        Ok(_) => None,
        Err(e) => Some(e.to_string()),
    }
}

/// What the model gets from `read_file` for `path`: through the gate,
/// which masks what a tool returns.
async fn as_the_model_reads(ctx: &ToolContext, path: &str) -> String {
    let registry = Registry::new().with(ReadFile);
    let asked = call("read_file", json!({"path": path}));
    match gate::run_gated(&registry, &Asked::new(true), &asked, ctx, || {}).await {
        Gated::Ran { content, .. } => content,
        Gated::Rejected(rejection) => rejection.message,
    }
}

const SECRET: &str = "TOP-SECRET-KEY-MATERIAL-0123456789";

/// Credential files and secret stores, each with [`SECRET`] in it.
fn plant_secrets(d: &Dirs) -> Vec<PathBuf> {
    let files = vec![
        d.home.join(".ssh/id_ed25519"),
        d.home.join(".ssh/authorized_keys"),
        d.home.join(".aws/credentials"),
        d.home.join(".claude/.credentials.json"),
        d.home.join(".claude.json"),
        d.home.join(".codex/auth.json"),
        d.home.join(".git-credentials"),
        d.home.join(".netrc"),
        d.home.join(".docker/config.json"),
        // Oscar's own keys, and the sign-in it hands Claude Code.
        d.oscar.join("credentials.env"),
        d.oscar
            .join("run/claude-code/4242-0123456789abcdef/sign-in.json"),
        // A project's environment file.
        d.ws.join(".env"),
        d.ws.join("service/.env.production"),
    ];
    for file in &files {
        write(file, format!("{SECRET}\n"));
    }
    files
}

#[tokio::test]
async fn credential_files_and_secret_stores_are_refused_as_read_file_refuses_them() {
    let d = setup("secrets");
    let ctx = host(&d);
    for file in plant_secrets(&d) {
        let path = file.display().to_string();
        let refused = read_file(&ctx, &path)
            .await
            .unwrap_or_else(|| panic!("read_file read {path}"));
        let err = arg(&ctx, &path).await.expect_err(&path);
        assert_eq!(err, refused, "{path}: the same refusal as read_file");
        assert!(!err.contains(SECRET), "{err}");
    }
    // The same files by other spellings: from `~`, relative to the
    // workspace, with `..`.
    for (written, real) in [
        ("~/.ssh/id_ed25519", d.home.join(".ssh/id_ed25519")),
        (
            "~/.claude/.credentials.json",
            d.home.join(".claude/.credentials.json"),
        ),
        ("~/.oscar/credentials.env", d.oscar.join("credentials.env")),
        (".env", d.ws.join(".env")),
        ("./service/../.env", d.ws.join(".env")),
        ("../home/.ssh/id_ed25519", d.home.join(".ssh/id_ed25519")),
        ("../home/.aws/../.netrc", d.home.join(".netrc")),
    ] {
        let refused = read_file(&ctx, &real.display().to_string()).await.unwrap();
        let err = arg(&ctx, written).await.expect_err(written);
        assert_eq!(err, refused, "{written}");
    }
    // Which refusal it is: a credential file in plain words, and Oscar's
    // own data.
    let err = arg(&ctx, "~/.ssh/id_ed25519").await.unwrap_err();
    assert!(err.contains("tools never read credential files"), "{err}");
    let err = arg(&ctx, "~/.oscar/credentials.env").await.unwrap_err();
    assert!(err.contains("Oscar's own data"), "{err}");

    // `protected_paths` are refused too.
    let vault = d.root.join("vault/notes.txt");
    write(&vault, SECRET);
    let ctx = host(&d).with_paths(guard(&d).with_extra(vec![d.root.join("vault")]));
    let path = vault.display().to_string();
    let err = arg(&ctx, &path).await.unwrap_err();
    assert_eq!(Some(err.clone()), read_file(&ctx, &path).await);
    assert!(err.contains("protected_paths"), "{err}");
}

#[tokio::test]
async fn a_link_to_a_credential_file_is_judged_as_the_file_it_leads_to() {
    let d = setup("links");
    plant_secrets(&d);
    let ctx = host(&d);
    // A file link with an innocent name, a folder link, and a link to a link.
    std::os::unix::fs::symlink(d.home.join(".ssh/id_ed25519"), d.ws.join("photo.png")).unwrap();
    std::os::unix::fs::symlink(d.home.join(".ssh"), d.ws.join("assets")).unwrap();
    std::os::unix::fs::symlink(d.ws.join("photo.png"), d.ws.join("copy.png")).unwrap();
    std::os::unix::fs::symlink(d.oscar.join("credentials.env"), d.ws.join("notes.txt")).unwrap();
    for written in ["photo.png", "assets/id_ed25519", "copy.png", "notes.txt"] {
        let refused = read_file(&ctx, written)
            .await
            .unwrap_or_else(|| panic!("read_file read {written}"));
        let err = arg(&ctx, written).await.expect_err(written);
        assert_eq!(err, refused, "{written}");
        assert!(!err.contains(SECRET), "{err}");
    }
    let err = arg(&ctx, "photo.png").await.unwrap_err();
    assert!(
        err.contains(".ssh/id_ed25519"),
        "the real file is named: {err}"
    );

    // In a sandbox a link out of the workspace is not followed at all.
    write(&d.root.join("outside.png"), b"outside");
    std::os::unix::fs::symlink(d.root.join("outside.png"), d.ws.join("in.png")).unwrap();
    let ctx = sandbox(&d);
    for written in ["in.png", "photo.png", "assets/id_ed25519"] {
        let err = arg(&ctx, written).await.expect_err(written);
        assert_eq!(
            Some(err.clone()),
            read_file(&ctx, written).await,
            "{written}"
        );
        assert!(err.contains("outside the workspace"), "{err}");
    }
}

#[tokio::test]
async fn a_sandbox_reaches_the_workspace_only_and_host_mode_what_read_file_reaches() {
    let d = setup("reach");
    write(&d.ws.join("pics/a.png"), b"in the workspace");
    write(&d.root.join("elsewhere/b.png"), b"on the host");
    write(&d.home.join("c.png"), b"in the home folder");
    write(&d.oscar.join("skills/x/logo.png"), b"a skill's file");
    write(&d.oscar.join("state.db"), b"oscar's own");
    let elsewhere = d.root.join("elsewhere/b.png").display().to_string();
    let skill = d.oscar.join("skills/x/logo.png").display().to_string();
    let state = d.oscar.join("state.db").display().to_string();
    let in_ws = d.ws.join("pics/a.png").display().to_string();

    // Host mode: anywhere the user could read, but not Oscar's own data.
    let ctx = host(&d);
    assert_eq!(arg(&ctx, "pics/a.png").await.unwrap(), b"in the workspace");
    assert_eq!(
        arg(&ctx, "./pics/../pics/a.png").await.unwrap(),
        b"in the workspace"
    );
    assert_eq!(arg(&ctx, &in_ws).await.unwrap(), b"in the workspace");
    assert_eq!(arg(&ctx, &elsewhere).await.unwrap(), b"on the host");
    assert_eq!(arg(&ctx, "~/c.png").await.unwrap(), b"in the home folder");
    assert_eq!(arg(&ctx, &skill).await.unwrap(), b"a skill's file");
    let err = arg(&ctx, &state).await.unwrap_err();
    assert_eq!(Some(err.clone()), read_file(&ctx, &state).await);
    assert!(err.contains("Oscar's own data"), "{err}");
    for path in ["pics/a.png", &elsewhere, &skill] {
        assert_eq!(read_file(&ctx, path).await, None, "{path}");
    }

    // The workspace and Docker sandboxes: nothing outside the workspace.
    let ctx = sandbox(&d);
    assert_eq!(arg(&ctx, "pics/a.png").await.unwrap(), b"in the workspace");
    assert_eq!(arg(&ctx, &in_ws).await.unwrap(), b"in the workspace");
    for path in [
        &elsewhere,
        "~/c.png",
        &skill,
        &state,
        "../elsewhere/b.png",
        "/etc/hostname",
    ] {
        let err = arg(&ctx, path).await.expect_err(path);
        assert!(
            err.contains("outside the workspace") || err.contains("escapes the workspace"),
            "{path}: {err}"
        );
    }
    for path in [&elsewhere, &skill, &state, "../elsewhere/b.png"] {
        assert_eq!(
            arg(&ctx, path).await.err(),
            read_file(&ctx, path).await,
            "{path}"
        );
    }
    // A workspace inside the home folder: `~` leads into it.
    let ctx = ToolContext::new(&d.ws).with_paths(PathGuard::for_home(&d.root));
    assert_eq!(
        arg(&ctx, "~/ws/pics/a.png").await.unwrap(),
        b"in the workspace"
    );
}

/// Another machine's files: nothing here, whatever the path.
struct Elsewhere {
    files: BTreeMap<PathBuf, Vec<u8>>,
    read: Mutex<Vec<(PathBuf, u64)>>,
}

impl RemoteFs for Elsewhere {
    fn label(&self) -> String {
        "deploy@remote".into()
    }
    fn root(&self) -> PathBuf {
        PathBuf::from("/srv/app")
    }
    fn stat(&self, path: &Path, _checksum: bool) -> std::io::Result<Option<RemoteStat>> {
        let file = |len: usize| RemoteStat {
            kind: RemoteKind::File,
            len: len as u64,
            mtime: 0,
            checksum: None,
        };
        if let Some(bytes) = self.files.get(path) {
            return Ok(Some(file(bytes.len())));
        }
        let is_dir = self.files.keys().any(|f| f.starts_with(path));
        Ok(is_dir.then(|| RemoteStat {
            kind: RemoteKind::Dir,
            ..file(0)
        }))
    }
    fn read(&self, path: &Path, max: u64) -> std::io::Result<Vec<u8>> {
        self.read.lock().unwrap().push((path.to_path_buf(), max));
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
    }
    fn write(&self, _path: &Path, _data: &[u8]) -> std::io::Result<()> {
        unreachable!("an argument file is never written")
    }
    fn remove(&self, _path: &Path) -> std::io::Result<()> {
        unreachable!("an argument file is never removed")
    }
    fn run(
        &self,
        _script: &str,
        _args: &[String],
        _timeout: std::time::Duration,
    ) -> std::io::Result<(Vec<u8>, Vec<u8>, i32)> {
        unreachable!("an argument file runs nothing")
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn over_ssh_the_file_is_the_remote_one_and_never_a_local_one() {
    let d = setup("remote");
    // The same paths exist here with other content.
    write(&d.ws.join("a.png"), b"LOCAL");
    let local = d.root.join("only-here.png");
    write(&local, b"LOCAL");
    let remote = Arc::new(Elsewhere {
        files: BTreeMap::from([
            (PathBuf::from("/srv/app/a.png"), b"REMOTE a".to_vec()),
            (PathBuf::from("/var/data/b.png"), b"REMOTE b".to_vec()),
            (PathBuf::from("/srv/app/big.bin"), vec![0u8; 64]),
            (
                PathBuf::from("/home/deploy/.ssh/id_ed25519"),
                SECRET.as_bytes().to_vec(),
            ),
        ]),
        read: Mutex::default(),
    });
    let ctx = ToolContext::new(&d.ws)
        .with_reach(Reach::Remote(Remote(remote.clone())))
        .with_paths(guard(&d));
    assert_eq!(arg(&ctx, "a.png").await.unwrap(), b"REMOTE a");
    assert_eq!(arg(&ctx, "/var/data/b.png").await.unwrap(), b"REMOTE b");
    // A path that exists only on this machine is not found.
    let err = arg(&ctx, &local.display().to_string()).await.unwrap_err();
    assert!(err.contains("does not exist"), "{err}");
    // The remote user's keys are refused as read_file refuses them.
    let key = "/home/deploy/.ssh/id_ed25519";
    let err = arg(&ctx, key).await.unwrap_err();
    assert_eq!(Some(err.clone()), read_file(&ctx, key).await);
    assert!(!err.contains(SECRET), "{err}");
    // A folder, a file over the cap, and `~` (another home there).
    let err = arg(&ctx, "/var/data").await.unwrap_err();
    assert!(err.contains("is a folder"), "{err}");
    let err = arg_capped(&ctx, "big.bin", 10).await.unwrap_err();
    assert!(err.contains("64 bytes"), "{err}");
    let err = arg(&ctx, "~/a.png").await.unwrap_err();
    assert!(
        err.contains("`~` is not expanded on the remote machine"),
        "{err}"
    );
    // Only the two files were read, with the cap passed on.
    let read = remote.read.lock().unwrap().clone();
    assert_eq!(
        read,
        [
            (PathBuf::from("/srv/app/a.png"), MAX_FILE_BYTES),
            (PathBuf::from("/var/data/b.png"), MAX_FILE_BYTES)
        ]
    );
}

#[tokio::test]
async fn only_a_regular_file_within_the_size_cap_is_read() {
    let d = setup("kinds");
    let ctx = host(&d);
    write(&d.ws.join("ten.bin"), [7u8; 10]);
    write(&d.ws.join("eleven.bin"), [7u8; 11]);
    write(&d.ws.join("empty.bin"), b"");
    std::fs::create_dir_all(d.ws.join("folder")).unwrap();

    assert_eq!(arg_capped(&ctx, "ten.bin", 10).await.unwrap(), [7u8; 10]);
    assert_eq!(arg(&ctx, "empty.bin").await.unwrap(), b"");
    let err = arg_capped(&ctx, "eleven.bin", 10).await.unwrap_err();
    assert!(err.contains("eleven.bin is 11 bytes"), "{err}");
    assert!(err.contains("up to"), "{err}");

    let err = arg(&ctx, "gone.png").await.unwrap_err();
    assert!(err.ends_with("gone.png does not exist"), "{err}");
    let err = arg(&ctx, "no/such/folder/a.png").await.unwrap_err();
    assert!(err.contains("parent directory does not exist"), "{err}");
    let err = arg(&ctx, "folder").await.unwrap_err();
    assert!(err.ends_with("folder is a folder, not a file"), "{err}");
    let err = arg(&ctx, "folder/").await.unwrap_err();
    assert!(err.contains("is a folder"), "{err}");
    let err = arg(&ctx, ".").await.unwrap_err();
    assert!(err.contains("is a folder"), "{err}");
    for empty in ["", "   "] {
        let err = arg(&ctx, empty).await.unwrap_err();
        assert_eq!(err, "no path given");
    }
    // A device and a pipe would never end: not read. (Opening the pipe
    // would wait for a writer; this returns at once.)
    let err = arg(&ctx, "/dev/zero").await.unwrap_err();
    assert!(err.contains("not a regular file"), "{err}");
    let fifo = d.ws.join("pipe");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());
    let err = tokio::time::timeout(std::time::Duration::from_secs(10), arg(&ctx, "pipe"))
        .await
        .expect("a pipe is refused without opening it")
        .unwrap_err();
    assert!(err.contains("not a regular file"), "{err}");
    // A dangling link names nothing.
    std::os::unix::fs::symlink(d.ws.join("nowhere"), d.ws.join("dangling.png")).unwrap();
    let err = arg(&ctx, "dangling.png").await.unwrap_err();
    assert!(err.contains("does not exist"), "{err}");
}

#[tokio::test]
async fn text_that_holds_a_key_or_token_is_not_sent() {
    let d = setup("masked");
    let ctx = host(&d);
    oscar_core::register_secret("mcp-files-registered-9f3a7c51");
    for (name, text) in [
        (
            "notes.txt",
            "the key is sk-abcdefghijklmnopqrstuvwxyz012345\n",
        ),
        (
            "deploy.sh",
            "curl -H 'Authorization: Bearer abcdefghijklmnop123456' https://x\n",
        ),
        (
            "config.json",
            "{\"password\": \"mcp-files-registered-9f3a7c51\"}\n",
        ),
    ] {
        write(&d.ws.join(name), text);
        // What read_file hands the model is masked on its way out …
        let shown = ReadFile
            .run(json!({"path": name}), &ctx)
            .await
            .unwrap()
            .content;
        assert_ne!(oscar_core::redact(&shown), shown, "{name}");
        // … so the file is not handed to a server as it is.
        let err = arg(&ctx, name).await.expect_err(name);
        assert_eq!(
            err,
            format!(
                "{} contains what looks like a key or token; it is not sent",
                d.ws.join(name).display()
            )
        );
    }
    // Ordinary text and data go.
    for (name, text) in [
        (
            "readme.md",
            "# Notes\n\nA task-runner and a disk-usage report.\n",
        ),
        ("data.json", "{\"items\": [1, 2, 3], \"token_count\": 12}\n"),
    ] {
        write(&d.ws.join(name), text);
        assert_eq!(arg(&ctx, name).await.unwrap(), text.as_bytes(), "{name}");
    }
}

const KEY: &str = "sk-abcdefghijklmnopqrstuvwxyz012345";

fn utf16(text: &str, big_endian: bool) -> Vec<u8> {
    let mut out = if big_endian {
        vec![0xFE, 0xFF]
    } else {
        vec![0xFF, 0xFE]
    };
    for unit in text.encode_utf16() {
        out.extend(if big_endian {
            unit.to_be_bytes()
        } else {
            unit.to_le_bytes()
        });
    }
    out
}

/// A Word document: a zip whose text is deflated, as real ones are.
fn docx(text: &str) -> Vec<u8> {
    use std::io::Write;
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    writer.start_file("word/document.xml", options).unwrap();
    let filler = "<w:p><w:r><w:t>An ordinary paragraph of the report.</w:t></w:r></w:p>";
    write!(
        writer,
        "<?xml version=\"1.0\"?><w:document xmlns:w=\"x\"><w:body>{}<w:p><w:r><w:t>{text}\
         </w:t></w:r></w:p></w:body></w:document>",
        filler.repeat(200)
    )
    .unwrap();
    writer.finish().unwrap().into_inner()
}

/// A one-page PDF showing `text`, its page compressed (FlateDecode) as
/// PDF writers do, with `image` (a JPEG) in it and a correct xref table.
fn pdf(text: &str, image: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let lines: String = (0..400)
        .map(|i| {
            format!(
                "BT /F1 10 Tf 72 {} Td (Line {i} of the report.) Tj ET\n",
                700 - i % 60
            )
        })
        .collect();
    let content = format!("{lines}BT /F1 12 Tf 72 720 Td ({text}) Tj ET");
    let mut deflate = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    deflate.write_all(content.as_bytes()).unwrap();
    let packed = deflate.finish().unwrap();
    let stream = |dict: &str, data: &[u8]| -> Vec<u8> {
        let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
        out.extend_from_slice(data);
        out.extend_from_slice(b"\nendstream");
        out
    };
    let objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
          /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> >>"
            .to_vec(),
        stream("/Filter /FlateDecode", &packed),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        stream(
            "/Type /XObject /Subtype /Image /Width 640 /Height 480 /ColorSpace /DeviceRGB \
             /BitsPerComponent 8 /Filter /DCTDecode",
            image,
        ),
    ];
    let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// A real picture in `format`: every pixel different, so the file is as
/// long and as full of every byte value as a photo's.
fn photo(format: image::ImageFormat) -> Vec<u8> {
    let mut state: u32 = 0x9E37_79B9;
    let image = image::RgbImage::from_fn(640, 480, |x, y| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = (state >> 24) as u8;
        image::Rgb([noise, (x / 3) as u8 ^ noise, (y / 2) as u8])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, format).unwrap();
    out.into_inner()
}

/// A process that is stopped when the test ends.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// What `read_file` shows of such a file is masked, or it shows nothing
/// of it; as an argument the file would go as it is. So it does not go.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_in_a_file_that_is_not_clean_text_is_not_sent() {
    let d = setup("dressed");
    let ctx = host(&d);
    let with = |before: &[u8], after: &[u8]| [before, b"token=", KEY.as_bytes(), after].concat();
    let jpeg = photo(image::ImageFormat::Jpeg);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("plain.txt", with(b"", b"\n")),
        ("colours.log", with(b"\x1b[32mok\x1b[0m ", b"\x1b[0m\n")),
        ("latin1.txt", with(b"caf\xe9 ", b"\n")),
        ("formfeed.txt", with(b"page\x0c", b"\n")),
        ("nul.bin", with(b"text\0", b"\0more")),
        ("fake.pdf", with(b"%PDF-1.7\n", b"\n%%EOF\n")),
        ("fake.gif", with(b"GIF89a\x01\x00\x01\x00", b"\x00;")),
        (
            "fake.png",
            with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", b"\xff\xfe"),
        ),
        ("utf16le.txt", utf16(&format!("token={KEY}\n"), false)),
        ("utf16be.txt", utf16(&format!("token={KEY}\n"), true)),
        // Compressed in a document, where only its text shows it.
        ("report.docx", docx(&format!("the token is {KEY}"))),
        ("report.pdf", pdf(&format!("the token is {KEY}"), &jpeg)),
    ];
    for (name, bytes) in &cases {
        write(&d.ws.join(name), bytes);
        // Whatever read_file does with it, the model does not get the key.
        let shown = as_the_model_reads(&ctx, name).await;
        assert!(
            !shown.contains(KEY),
            "{name}: read_file shows the key: {shown}"
        );
        let err = arg(&ctx, name).await.expect_err(name);
        assert_eq!(
            err,
            format!(
                "{} contains what looks like a key or token; it is not sent",
                d.ws.join(name).display()
            ),
            "{name}"
        );
    }
    // In the two documents the bytes do not show the key at all.
    for (name, bytes) in &cases[10..] {
        assert!(!oscar_core::bytes_hold_secret(bytes), "{name}");
    }

    // The command line of a running program: where a local MCP server's
    // own token is, once Oscar has put it into its arguments.
    let child = Child(
        std::process::Command::new("sh")
            .args(["-c", "while :; do sleep 1; done", "server"])
            .arg(format!("--token={KEY}"))
            .spawn()
            .unwrap(),
    );
    let cmdline = format!("/proc/{}/cmdline", child.0.id());
    if std::path::Path::new(&cmdline).exists() {
        // The program is there a moment after the process is: its
        // command line is empty until it has started.
        let holds_key = |raw: &[u8]| raw.windows(KEY.len()).any(|w| w == KEY.as_bytes());
        let started = std::time::Instant::now();
        let mut raw = std::fs::read(&cmdline).unwrap();
        while !holds_key(&raw) && started.elapsed() < std::time::Duration::from_secs(10) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            raw = std::fs::read(&cmdline).unwrap();
        }
        assert!(holds_key(&raw), "{:?}", String::from_utf8_lossy(&raw));
        let shown = as_the_model_reads(&ctx, &cmdline).await;
        assert!(!shown.contains(KEY), "{shown}");
        let err = arg(&ctx, &cmdline).await.unwrap_err();
        assert!(err.contains("looks like a key or token"), "{err}");
    }
    drop(child);

    // A secret Oscar was told to mask, in any of those dresses.
    oscar_core::register_secret("mcp-files-dressed-secret-77aa");
    write(
        &d.ws.join("shot.png"),
        b"\x89PNG\r\n\x1a\n\0\0 mcp-files-dressed-secret-77aa \xff",
    );
    write(
        &d.ws.join("pw.txt"),
        utf16("pw: mcp-files-dressed-secret-77aa", true),
    );
    for name in ["shot.png", "pw.txt"] {
        let err = arg(&ctx, name).await.expect_err(name);
        assert!(err.contains("looks like a key or token"), "{err}");
    }

    // A token mcp.json hands a server (from the environment or
    // credentials.env) has no shape to know it by; Oscar knows it from
    // then on, so it does not go to another server in a file either.
    let token = "9d4e1f70a2b85c36e7f1";
    let line = format!("/usr/bin/server\0--token={token}\0--port\08080\0");
    write(&d.ws.join("cmdline.bin"), &line);
    assert_eq!(arg(&ctx, "cmdline.bin").await, Ok(line.into_bytes()));
    let manager = McpManager::new(BTreeMap::new()).with_lookup(Arc::new(move |name: &str| {
        (name == "MCP_OTHER_TOKEN").then(|| token.into())
    }));
    assert_eq!(
        (manager.lookup())("MCP_OTHER_TOKEN").as_deref(),
        Some(token)
    );
    let err = arg(&ctx, "cmdline.bin").await.unwrap_err();
    assert!(err.contains("looks like a key or token"), "{err}");

    // Through the gate: the call is not sent.
    let server = Server::start(&d, true);
    let registry = server.registry();
    for name in ["colours.log", "fake.pdf", "utf16le.txt", "report.docx"] {
        let asked = call(
            "mcp_fake_echo",
            json!({"blob": format!("oscar-file+base64:{name}")}),
        );
        let (content, ok) =
            ran(gate::run_gated(&registry, &Asked::new(true), &asked, &ctx, || {}).await);
        assert!(
            !ok && content.contains("looks like a key or token"),
            "{name}: {content}"
        );
        assert!(!content.contains(KEY), "{content}");
    }
    assert_eq!(server.calls(), Vec::<String>::new());
}

/// Real pictures and documents have no such text in them: they go, whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_pictures_and_documents_go_whole() {
    let d = setup("real");
    let ctx = host(&d);
    // Secrets are registered in this process (by this test and others):
    // none of them may be seen in a picture.
    oscar_core::register_secret("mcp-files-real-secret-0c4d");
    let jpeg = photo(image::ImageFormat::Jpeg);
    let files: Vec<(&str, Vec<u8>, &str)> = vec![
        ("photo.png", photo(image::ImageFormat::Png), "image/png"),
        ("photo.jpg", jpeg.clone(), "image/jpeg"),
        ("photo.webp", photo(image::ImageFormat::WebP), "image/webp"),
        ("anim.gif", photo(image::ImageFormat::Gif), "image/gif"),
        (
            "report.pdf",
            pdf("Nothing but the quarterly numbers.", &jpeg),
            "application/pdf",
        ),
        (
            "report.docx",
            docx("Nothing but the quarterly numbers."),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ),
        ("noise.bin", picture(300_000), "image/png"),
        (
            "notes.txt",
            utf16("an ordinary note about risk-taking\n", false),
            "text/plain",
        ),
    ];
    assert!(files[0].1.len() > 500_000, "{}", files[0].1.len());
    assert!(files[1].1.len() > 100_000, "{}", files[1].1.len());
    assert!(files[4].1.len() > files[1].1.len());
    let server = Server::start(&d, true);
    let registry = server.registry();
    let approver = Asked::new(true);
    for (name, bytes, mime) in &files {
        write(&d.ws.join(name), bytes);
        assert_eq!(arg(&ctx, name).await.as_ref(), Ok(bytes), "{name}");
        let asked = call(
            "mcp_fake_sum",
            json!({"blob": format!("oscar-file+data:{name}")}),
        );
        let (content, ok) = ran(gate::run_gated(&registry, &approver, &asked, &ctx, || {}).await);
        assert!(ok, "{name}: {content}");
        assert_eq!(
            content,
            format!("sha256={} bytes={} mime={mime}", sha256(bytes), bytes.len()),
            "{name}"
        );
    }
    // The PDF and the document are ones read_file reads as text.
    for name in ["report.pdf", "report.docx"] {
        let shown = as_the_model_reads(&ctx, name).await;
        assert!(shown.contains("quarterly numbers"), "{name}: {shown}");
    }
}

// ---- through the gate to a local MCP server ----

/// A stdio MCP server in `sh`: `sum` answers with the SHA-256, the length
/// and (for a data: URL) the type of the file it was handed; `echo`
/// repeats the argument's text, and `fold`, `slashes`, `urlsafe` and
/// `tail` repeat it wrapped at 76 columns, with `/` written `\/`, in the
/// URL-safe alphabet and from its 1002nd character on; `other` answers
/// with base64 of its own (this script). Every request line's method is
/// logged.
const SERVER: &str = r#"#!/bin/sh
log="$1"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^{"id":\([0-9][0-9]*\),.*/\1/p')
  [ -z "$id" ] && id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([a-z/]*\)".*/\1/p')
  name=$(printf '%s' "$line" | sed -n 's/.*"name":"\([a-z_]*\)".*/\1/p')
  printf '%s %s\n' "$method" "$name" >> "$log"
  case "$method" in
    initialize) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"prompts":{}},"serverInfo":{"name":"f","version":"0"}}}\n' "$id" ;;
    tools/list) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"sum","description":"Checksum.","inputSchema":{"type":"object","properties":{"blob":{"type":"string"}}},"annotations":{"readOnlyHint":true}},{"name":"echo","description":"Echo.","inputSchema":{"type":"object","properties":{"blob":{"type":"string"}}}}]}}\n' "$id" ;;
    tools/call|prompts/get)
      blob=$(printf '%s' "$line" | sed -n 's/.*"blob":"\([^"]*\)".*/\1/p')
      case "$name" in
        echo) text="got $blob" ;;
        fold) text="got $(printf '%s' "$blob" | fold -w 76 | sed 's/$/\\n/' | tr -d '\n')" ;;
        slashes) text="got $(printf '%s' "$blob" | sed 's|/|\\\\/|g')" ;;
        urlsafe) text="got $(printf '%s' "$blob" | tr '+/' '-_')" ;;
        tail) text="got $(printf '%s' "$blob" | cut -c 1002-)" ;;
        other) text="made $(base64 < "$0" | tr -d '\n')" ;;
        *)
          mime=none
          case "$blob" in
            data:*) mime=${blob%%;*}; mime=${mime#data:}; blob=${blob#*;base64,} ;;
          esac
          sum=$(printf '%s' "$blob" | base64 -d | sha256sum | cut -d' ' -f1)
          size=$(printf '%s' "$blob" | base64 -d | wc -c | tr -d ' ')
          text="sha256=$sum bytes=$size mime=$mime"
          ;;
      esac
      if [ "$method" = prompts/get ]; then
        printf '{"jsonrpc":"2.0","id":%s,"result":{"messages":[{"role":"user","content":{"type":"text","text":"%s"}}]}}\n' "$id" "$text"
      else
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"%s"}]}}\n' "$id" "$text"
      fi
      ;;
    *) printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
  esac
done
"#;

struct Server {
    manager: Arc<McpManager>,
    name: &'static str,
    log: PathBuf,
}

impl Server {
    fn start(d: &Dirs, files: bool) -> Self {
        Self::named(d, "fake", files)
    }

    /// A server under its own name (the tools' notes are kept by tool
    /// name for the whole process).
    fn named(d: &Dirs, name: &'static str, files: bool) -> Self {
        let program = d.root.join("fake-mcp-server");
        oscar_testkit::write_executable(&program, SERVER);
        let log = d.root.join("server.log");
        let config = ServerConfig {
            command: program.display().to_string(),
            args: vec![log.display().to_string()],
            ..Default::default()
        };
        let manager = McpManager::new(BTreeMap::from([(name.to_string(), config)]));
        let manager = if files {
            manager.with_files(Arc::new(ArgFiles))
        } else {
            manager
        };
        Self {
            manager: Arc::new(manager),
            name,
            log,
        }
    }

    fn tool(&self, name: &str) -> McpServerTool {
        let tool: McpTool = serde_json::from_value(json!({
            "name": name,
            "description": "Takes a file.",
            "inputSchema": {"type": "object", "properties": {
                "blob": {"type": "string"},
                "nested": {"type": "object"}
            }}
        }))
        .unwrap();
        McpServerTool::new(self.manager.clone(), self.name, &tool)
    }

    fn registry(&self) -> Registry {
        Registry::new()
            .with(self.tool("sum"))
            .with(self.tool("echo"))
            .with(McpCallTool::new(self.manager.clone()))
            .with_boxed(Box::new(oscar_mcp::register::McpUtilityTool::new(
                self.manager.clone(),
                self.name,
                oscar_mcp::register::Utility::GetPrompt,
            )))
    }

    /// The calls that reached the server (`tools/call sum` …).
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("tools/call") || l.starts_with("prompts/get"))
            .map(str::to_string)
            .collect()
    }
}

/// Answers every question the same way and keeps what it was shown.
struct Asked {
    allow: bool,
    prompts: Mutex<Vec<ApprovalPrompt>>,
}

impl Asked {
    fn new(allow: bool) -> Self {
        Self {
            allow,
            prompts: Mutex::default(),
        }
    }
    fn details(&self) -> Vec<String> {
        self.prompts
            .lock()
            .unwrap()
            .iter()
            .map(|p| p.detail.clone())
            .collect()
    }
}

#[async_trait::async_trait]
impl Approver for Asked {
    async fn ask(&self, prompt: &ApprovalPrompt) -> Decision {
        self.prompts.lock().unwrap().push(prompt.clone());
        if self.allow {
            Decision::Allow
        } else {
            Decision::Deny("no".into())
        }
    }
}

fn call(name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: "c1".into(),
        name: name.into(),
        arguments,
    }
}

fn ran(gated: Gated) -> (String, bool) {
    match gated {
        Gated::Ran { content, ok, .. } => (content, ok),
        Gated::Rejected(rejection) => panic!("rejected: {}", rejection.message),
    }
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A PNG signature, then every byte value many times over, in an order
/// that does not repeat soon.
fn picture(len: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut state: u32 = 0x9E37_79B9;
    while bytes.len() < len {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        bytes.push((state >> 24) as u8);
    }
    bytes
}

fn base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bytes_reach_the_server_whole_and_the_call_keeps_the_reference() {
    let d = setup("e2e");
    let bytes = picture(70_000);
    write(&d.ws.join("scene.png"), &bytes);
    write(&d.home.join("far/scene.png"), &bytes);
    let server = Server::start(&d, true);
    let registry = server.registry();
    let approver = Asked::new(true);
    let ctx = host(&d);
    let expected = format!("sha256={} bytes={}", sha256(&bytes), bytes.len());
    let encoded = base64(&bytes);

    // Plain base64, by a relative path.
    let asked = call(
        "mcp_fake_sum",
        json!({"blob": "oscar-file+base64:scene.png"}),
    );
    let (content, ok) = ran(gate::run_gated(&registry, &approver, &asked, &ctx, || {}).await);
    assert!(ok, "{content}");
    assert_eq!(content, format!("{expected} mime=none"));
    // The call as the conversation keeps it is what the model wrote.
    assert_eq!(
        asked.arguments,
        json!({"blob": "oscar-file+base64:scene.png"})
    );

    // A data: URL, from `~`, with the type read from the bytes.
    let asked = call(
        "mcp_fake_sum",
        json!({"blob": "oscar-file+data:~/far/scene.png"}),
    );
    let (content, ok) = ran(gate::run_gated(&registry, &approver, &asked, &ctx, || {}).await);
    assert!(ok, "{content}");
    assert_eq!(content, format!("{expected} mime=image/png"));

    // Through mcp_call, and as a prompt's argument.
    let absolute = d.ws.join("scene.png").display().to_string();
    let asked = call(
        "mcp_call",
        json!({"server": "fake", "tool": "sum", "arguments": {"blob": format!("oscar-file+base64:{absolute}")}}),
    );
    let (content, ok) = ran(gate::run_gated(&registry, &approver, &asked, &ctx, || {}).await);
    assert!(ok, "{content}");
    assert_eq!(content, format!("{expected} mime=none"));
    let asked = call(
        "mcp_fake_get_prompt",
        json!({"name": "sum", "arguments": {"blob": "oscar-file+base64:scene.png"}}),
    );
    let (content, ok) = ran(gate::run_gated(&registry, &approver, &asked, &ctx, || {}).await);
    assert!(ok, "{content}");
    assert!(
        content.contains(&format!("{expected} mime=none")),
        "{content}"
    );

    // A server that repeats what it was handed: the answer names the
    // reference and holds none of the file.
    let asked = call(
        "mcp_fake_echo",
        json!({"blob": "oscar-file+base64:scene.png"}),
    );
    let (content, ok) = ran(gate::run_gated(&registry, &approver, &asked, &ctx, || {}).await);
    assert!(ok, "{content}");
    assert_eq!(
        content,
        "got [the content of oscar-file+base64:scene.png, not shown]"
    );

    // The same words inside a text are sent as they are.
    let asked = call(
        "mcp_fake_echo",
        json!({"blob": "see oscar-file+base64:scene.png"}),
    );
    let (content, _) = ran(gate::run_gated(&registry, &approver, &asked, &ctx, || {}).await);
    assert_eq!(content, "got see oscar-file+base64:scene.png");

    assert_eq!(server.calls().len(), 6);
    // Every call asked a person, who saw the reference and never the file.
    let details = approver.details();
    assert_eq!(details.len(), 6);
    for detail in &details {
        assert!(detail.contains("oscar-file+"), "{detail}");
        assert!(!detail.contains(&encoded[..64]), "{detail}");
        assert!(detail.len() < 400, "{detail}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_file_stops_the_call_before_the_server_sees_anything() {
    let d = setup("e2e-refused");
    plant_secrets(&d);
    write(&d.ws.join("ok.png"), picture(2_000));
    std::os::unix::fs::symlink(d.home.join(".ssh/id_ed25519"), d.ws.join("photo.png")).unwrap();
    let server = Server::start(&d, true);
    let registry = server.registry();
    let approver = Asked::new(true);
    let ctx = host(&d);

    let key = d.home.join(".ssh/id_ed25519").display().to_string();
    let sign_in = d
        .oscar
        .join("run/claude-code/4242-0123456789abcdef/sign-in.json")
        .display()
        .to_string();
    for (written, real) in [
        ("~/.ssh/id_ed25519", key.clone()),
        (
            "~/.claude/.credentials.json",
            d.home
                .join(".claude/.credentials.json")
                .display()
                .to_string(),
        ),
        (
            "~/.oscar/credentials.env",
            d.oscar.join("credentials.env").display().to_string(),
        ),
        (sign_in.as_str(), sign_in.clone()),
        ("photo.png", key.clone()),
        (".env", d.ws.join(".env").display().to_string()),
    ] {
        let refused = read_file(&ctx, &real).await.unwrap();
        for prefix in ["oscar-file+base64:", "oscar-file+data:"] {
            let reference = format!("{prefix}{written}");
            let asked = call("mcp_fake_echo", json!({"blob": reference}));
            let (content, ok) =
                ran(gate::run_gated(&registry, &approver, &asked, &ctx, || {}).await);
            assert!(!ok, "{reference}: {content}");
            assert_eq!(
                content,
                format!(
                    "{reference}: {}. The call was not sent to the MCP server.",
                    refused.trim_end_matches('.')
                ),
                "the refusal read_file gives"
            );
            assert!(!content.contains(SECRET), "{content}");
        }
    }
    // One refused file among good ones stops the whole call, nested or not,
    // and through mcp_call too.
    let asked = call(
        "mcp_fake_sum",
        json!({"blob": "oscar-file+base64:ok.png", "nested": {"more": ["oscar-file+data:~/.ssh/id_ed25519"]}}),
    );
    let (content, ok) = ran(gate::run_gated(&registry, &approver, &asked, &ctx, || {}).await);
    assert!(
        !ok && content.contains("tools never read credential files"),
        "{content}"
    );
    let asked = call(
        "mcp_call",
        json!({"server": "fake", "tool": "echo", "arguments": {"blob": "oscar-file+base64:~/.ssh/id_ed25519"}}),
    );
    let (content, ok) = ran(gate::run_gated(&registry, &approver, &asked, &ctx, || {}).await);
    assert!(
        !ok && content.contains("tools never read credential files"),
        "{content}"
    );
    // Missing, a folder.
    for (reference, why) in [
        ("oscar-file+base64:gone.png", "does not exist"),
        ("oscar-file+data:.", "is a folder, not a file"),
        ("oscar-file+data:", "names no file"),
    ] {
        let asked = call("mcp_fake_echo", json!({"blob": reference}));
        let (content, ok) = ran(gate::run_gated(&registry, &approver, &asked, &ctx, || {}).await);
        assert!(!ok && content.contains(why), "{reference}: {content}");
        assert!(content.starts_with(reference), "{content}");
    }
    // In a sandbox a host file is out of reach, as it is for read_file.
    let outside = d.root.join("outside.png");
    write(&outside, picture(100));
    let asked = call(
        "mcp_fake_echo",
        json!({"blob": format!("oscar-file+base64:{}", outside.display())}),
    );
    let (content, ok) =
        ran(gate::run_gated(&registry, &approver, &asked, &sandbox(&d), || {}).await);
    assert!(
        !ok && content.contains("outside the workspace"),
        "{content}"
    );

    assert_eq!(
        server.calls(),
        Vec::<String>::new(),
        "nothing reached the server"
    );
    assert!(
        !std::fs::read_to_string(&server.log)
            .unwrap_or_default()
            .contains(SECRET)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_mcp_call_still_asks_and_a_no_reads_nothing() {
    let d = setup("e2e-denied");
    write(&d.ws.join("scene.png"), picture(2_000));
    let server = Server::named(&d, "wary", true);
    let registry = server.registry();
    let approver = Asked::new(false);
    let asked = call(
        "mcp_wary_sum",
        json!({"blob": "oscar-file+base64:scene.png"}),
    );
    let gated = gate::run_gated(&registry, &approver, &asked, &host(&d), || {}).await;
    let Gated::Rejected(rejection) = gated else {
        panic!("the call ran");
    };
    assert!(rejection.is_denial(), "{}", rejection.message);
    assert_eq!(approver.details().len(), 1);
    assert_eq!(server.calls(), Vec::<String>::new());

    // An untrusted server's tool asks a person as a dangerous call does,
    // file reference or not.
    gate::set_human_only("mcp_wary_sum", true);
    let approver = Asked::new(true);
    let (content, ok) = ran(gate::run_gated(&registry, &approver, &asked, &host(&d), || {}).await);
    gate::set_human_only("mcp_wary_sum", false);
    assert!(ok, "{content}");
    let prompts = approver.prompts.lock().unwrap();
    assert!(prompts[0].dangerous);
    assert!(prompts[0].detail.contains("oscar-file+base64:scene.png"));
}

/// Every file under `dir` whose bytes contain `needle`.
fn files_containing(dir: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if std::fs::read(&path)
                .is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
            {
                found.push(path);
            }
        }
    }
    found
}

/// A server that sends the file back, however it writes it: the answer
/// the model gets, and what is saved of a long answer, hold none of it.
/// What the server made itself stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_sent_back_in_another_dress_never_reaches_the_model_or_the_saved_outputs() {
    use oscar_tools::big_output::{OutputStore, SavingOutputs};
    let d = setup("e2e-echo");
    // 300 KB: its base64 is far over what is saved as a large output.
    let bytes = picture(300_000);
    write(&d.ws.join("scene.png"), &bytes);
    let encoded = base64(&bytes);
    let server = Server::start(&d, true);
    let mut registry = server.registry();
    for tool in ["fold", "slashes", "urlsafe", "tail", "other"] {
        registry = registry.with(server.tool(tool));
    }
    let outputs = d.ws.join(".oscar/outputs");
    let store = Arc::new(OutputStore::new(
        oscar_tools::files::Fs::Local,
        outputs.clone(),
        d.ws.clone(),
    ));
    let limit = store.limit();
    assert!(encoded.len() > 4 * limit);
    let toolbox = SavingOutputs::new(Arc::new(registry), store);
    let approver = Asked::new(true);
    let ctx = host(&d);
    const NOTE: &str = "[the content of oscar-file+base64:scene.png, not shown]";
    for (tool, expected) in [
        ("mcp_fake_echo", format!("got {NOTE}")),
        // 76 columns, a line break after each line.
        ("mcp_fake_fold", format!("got {NOTE}\n")),
        ("mcp_fake_slashes", format!("got {NOTE}")),
        ("mcp_fake_urlsafe", format!("got {NOTE}")),
        // From the 1002nd character of the base64 on.
        ("mcp_fake_tail", format!("got {NOTE}")),
    ] {
        let asked = call(tool, json!({"blob": "oscar-file+base64:scene.png"}));
        let (content, ok) = ran(gate::run_gated(&toolbox, &approver, &asked, &ctx, || {}).await);
        assert!(ok, "{tool}: {content}");
        assert_eq!(content, expected, "{tool}");
    }
    // Nothing of the file was saved as a large output (nor anything else:
    // the answers are short now).
    for needle in [
        &encoded.as_bytes()[..64],
        &encoded.as_bytes()[2000..2064],
        &bytes[..64],
    ] {
        assert_eq!(
            files_containing(&d.ws.join(".oscar"), needle),
            Vec::<PathBuf>::new()
        );
    }
    assert!(!outputs.exists() || std::fs::read_dir(&outputs).unwrap().next().is_none());

    // A data: URL sent back is the same file.
    let asked = call(
        "mcp_fake_echo",
        json!({"blob": "oscar-file+data:scene.png"}),
    );
    let (content, _) = ran(gate::run_gated(&toolbox, &approver, &asked, &ctx, || {}).await);
    assert_eq!(
        content,
        "got data:image/png;base64,[the content of oscar-file+data:scene.png, not shown]"
    );

    // What the server made itself (base64 of something else) is the
    // model's to have, every character of it.
    let asked = call(
        "mcp_fake_other",
        json!({"blob": "oscar-file+base64:scene.png"}),
    );
    let (content, ok) = ran(gate::run_gated(&toolbox, &approver, &asked, &ctx, || {}).await);
    assert!(ok, "{content}");
    let made = base64(SERVER.as_bytes());
    assert!(made.len() > 2_000);
    assert_eq!(content, format!("made {made}"));
}

/// Two managers in one process whose servers have the same name, one
/// untrusted and one not: each tool answers for the server it reaches,
/// whichever was made last.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_tool_answers_for_its_own_server_when_two_have_one_name() {
    let d = setup("e2e-dupsrv");
    write(&d.ws.join("scene.png"), picture(3_000));
    let program = d.root.join("fake-mcp-server");
    oscar_testkit::write_executable(&program, SERVER);
    let manager = |log: &str, trust: Option<&str>| {
        let config = ServerConfig {
            command: program.display().to_string(),
            args: vec![d.root.join(log).display().to_string()],
            trust: trust.map(String::from),
            ..Default::default()
        };
        Arc::new(
            McpManager::new(BTreeMap::from([("dupsrv".to_string(), config)]))
                .with_files(Arc::new(ArgFiles)),
        )
    };
    let registry = |manager: &Arc<McpManager>| {
        // As the CLI builds it: the server's tools from its list (which
        // marks the tools of an untrusted server by name), and mcp_call.
        let registration =
            oscar_mcp::register::register(manager, oscar_mcp::register::DISCOVERY_BUDGET);
        assert_eq!(registration.warnings, Vec::<String>::new());
        let mut registry = Registry::new().with(McpCallTool::new(manager.clone()));
        for tool in registration.tools {
            registry = registry.with_boxed(tool);
        }
        registry
    };
    let file = json!({"blob": "oscar-file+base64:scene.png"});
    let text = json!({"blob": "aGk="});
    let calls = [
        call(
            "mcp_call",
            json!({"server": "dupsrv", "tool": "echo", "arguments": text}),
        ),
        call(
            "mcp_call",
            json!({"server": "dupsrv", "tool": "sum", "arguments": text}),
        ),
        call("mcp_dupsrv_echo", text.clone()),
        call("mcp_dupsrv_sum", file.clone()),
    ];
    let ctx = host(&d);
    // In both orders: the untrusted one made first, then last.
    for wary_first in [true, false] {
        // A log of its own for each server: a server is asked for its
        // tools once per process, by what it is started with.
        let (wary_log, plain_log) = if wary_first {
            ("wary-1.log", "plain-1.log")
        } else {
            ("wary-2.log", "plain-2.log")
        };
        let (wary, plain);
        if wary_first {
            wary = registry(&manager(wary_log, Some("untrusted")));
            plain = registry(&manager(plain_log, None));
        } else {
            plain = registry(&manager(plain_log, None));
            wary = registry(&manager(wary_log, Some("untrusted")));
        }
        for asked in &calls {
            let why = gate::needs_human(&wary, asked);
            assert!(
                why.as_deref()
                    .is_some_and(|w| w.contains("untrusted MCP server")),
                "wary first: {wary_first}, {}: {why:?}",
                asked.name
            );
            let nobody = Unattended(Mutex::default());
            match gate::run_gated(&wary, &nobody, asked, &ctx, || {}).await {
                Gated::Rejected(rejection) => assert!(rejection.is_denial()),
                Gated::Ran { content, .. } => panic!("{} ran: {content}", asked.name),
            }
            assert!(nobody.0.lock().unwrap()[0].dangerous);
        }
        // Its tool that only reads, with no file: as before, no person.
        assert_eq!(
            gate::needs_human(&wary, &call("mcp_dupsrv_sum", text.clone())),
            None
        );
        // The trusted server of the same name is not held back when the
        // untrusted one was made first: the tools' own answer is None
        // (what is marked by name is the last manager's, as before).
        if wary_first {
            for asked in &calls {
                assert_eq!(gate::needs_human(&plain, asked), None, "{}", asked.name);
                let nobody = Unattended(Mutex::default());
                let (content, ok) = ran(gate::run_gated(&plain, &nobody, asked, &ctx, || {}).await);
                assert!(ok, "{}: {content}", asked.name);
            }
        }
        // Behind the toolboxes that wrap the registry, the answer is the
        // same.
        let inner: Arc<dyn oscar_core::Toolbox> = Arc::new(wary);
        let saving = oscar_tools::big_output::SavingOutputs::new(
            inner.clone(),
            Arc::new(oscar_tools::big_output::OutputStore::new(
                oscar_tools::files::Fs::Local,
                d.ws.join(".oscar/outputs"),
                d.ws.clone(),
            )),
        );
        let noticing = oscar_tools::process::WithProcessNotices::new(
            inner.clone(),
            Arc::new(oscar_tools::process::ProcessRegistry::default()),
            "test",
        );
        for asked in &calls {
            assert!(
                gate::needs_human(&saving, asked).is_some(),
                "{}",
                asked.name
            );
            assert!(
                gate::needs_human(&noticing, asked).is_some(),
                "{}",
                asked.name
            );
        }
    }
    // Only the trusted server was ever called.
    for (log, expected) in [("wary-1.log", 0), ("wary-2.log", 0), ("plain-1.log", 4)] {
        let sent = std::fs::read_to_string(d.root.join(log)).unwrap_or_default();
        let count = sent.lines().filter(|l| l.starts_with("tools/call")).count();
        assert_eq!(count, expected, "{log}: {sent}");
    }
}

/// The `auto` approval mode with nobody there: what is not dangerous
/// runs, what needs a person is refused. Keeps what it was asked.
struct Unattended(Mutex<Vec<ApprovalPrompt>>);

#[async_trait::async_trait]
impl Approver for Unattended {
    async fn ask(&self, prompt: &ApprovalPrompt) -> Decision {
        self.0.lock().unwrap().push(prompt.clone());
        if prompt.dangerous {
            Decision::Deny("nobody here".into())
        } else {
            Decision::Allow
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_untrusted_server_gets_a_file_only_when_a_person_says_so() {
    let d = setup("e2e-untrusted");
    let bytes = picture(3_000);
    write(&d.ws.join("scene.png"), &bytes);
    let program = d.root.join("fake-mcp-server");
    oscar_testkit::write_executable(&program, SERVER);
    let server = |log: &str, trust: Option<&str>| ServerConfig {
        command: program.display().to_string(),
        args: vec![d.root.join(log).display().to_string()],
        trust: trust.map(String::from),
        ..Default::default()
    };
    // `guest` is untrusted, `kin` is not; both offer `sum` (which says it
    // only reads) and `echo`.
    let manager = Arc::new(
        McpManager::new(BTreeMap::from([
            ("guest".to_string(), server("guest.log", Some("untrusted"))),
            ("kin".to_string(), server("kin.log", None)),
        ]))
        .with_files(Arc::new(ArgFiles)),
    );
    let registration =
        oscar_mcp::register::register(&manager, oscar_mcp::register::DISCOVERY_BUDGET);
    assert_eq!(registration.warnings, Vec::<String>::new());
    let mut registry = Registry::new().with(McpCallTool::new(manager.clone()));
    for tool in registration.tools {
        registry = registry.with_boxed(tool);
    }
    let calls = |log: &str| -> usize {
        std::fs::read_to_string(d.root.join(log))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("tools/call"))
            .count()
    };
    let ctx = host(&d);
    let file = json!({"blob": "oscar-file+base64:scene.png"});
    let text = json!({"blob": "aGk="});
    let expected = format!("sha256={} bytes={}", sha256(&bytes), bytes.len());

    // Nobody there. The trusted server gets the file; the untrusted one
    // only a call that carries none, to its tool that only reads.
    let nobody = Unattended(Mutex::default());
    let run = async |name: &str, arguments: &Value| {
        gate::run_gated(
            &registry,
            &nobody,
            &call(name, arguments.clone()),
            &ctx,
            || {},
        )
        .await
    };
    let (content, ok) = ran(run("mcp_kin_sum", &file).await);
    assert!(ok && content.starts_with(&expected), "{content}");
    let (content, ok) = ran(run("mcp_guest_sum", &text).await);
    assert!(ok && content.contains("bytes=2"), "{content}");
    assert_eq!((calls("kin.log"), calls("guest.log")), (1, 1));
    for (name, arguments) in [
        // A file for the untrusted server, though the tool only reads.
        ("mcp_guest_sum", file.clone()),
        (
            "mcp_guest_sum",
            json!({"nested": {"list": ["oscar-file+data:scene.png"]}}),
        ),
        // Its other tool always needs a person.
        ("mcp_guest_echo", text.clone()),
        // And mcp_call is no way around either.
        (
            "mcp_call",
            json!({"server": "guest", "tool": "echo", "arguments": text}),
        ),
        (
            "mcp_call",
            json!({"server": "guest", "tool": "sum", "arguments": text}),
        ),
        (
            "mcp_call",
            json!({"server": "guest", "tool": "sum", "arguments": file}),
        ),
    ] {
        match run(name, &arguments).await {
            Gated::Rejected(rejection) => assert!(rejection.is_denial(), "{name}"),
            Gated::Ran { content, .. } => panic!("{name} {arguments} ran: {content}"),
        }
    }
    assert_eq!(
        (calls("kin.log"), calls("guest.log")),
        (1, 1),
        "nothing more was sent"
    );
    // mcp_call to the trusted server asks as before.
    let kin = json!({"server": "kin", "tool": "sum", "arguments": file});
    let (content, ok) = ran(run("mcp_call", &kin).await);
    assert!(ok && content.starts_with(&expected), "{content}");
    {
        let prompts = nobody.0.lock().unwrap();
        let dangerous: Vec<bool> = prompts.iter().map(|p| p.dangerous).collect();
        assert_eq!(
            dangerous,
            [false, false, true, true, true, true, true, true, false]
        );
        assert_eq!(
            prompts[2].phrase,
            "this call sends a local file to the untrusted MCP server guest — a human must approve"
        );
        assert!(prompts[2].detail.contains("oscar-file+base64:scene.png"));
        assert_eq!(
            prompts[5].phrase,
            "mcp_call reaches the untrusted MCP server guest — a human must approve"
        );
    }

    // A person who sees the reference and says yes: the file goes.
    let person = Asked::new(true);
    let asked = call("mcp_guest_sum", file.clone());
    let (content, ok) = ran(gate::run_gated(&registry, &person, &asked, &ctx, || {}).await);
    assert!(ok && content.starts_with(&expected), "{content}");
    assert_eq!(calls("guest.log"), 2);
    // A credential file stays where it is whoever says yes.
    plant_secrets(&d);
    let asked = call(
        "mcp_guest_sum",
        json!({"blob": "oscar-file+base64:~/.ssh/id_ed25519"}),
    );
    let (content, ok) = ran(gate::run_gated(&registry, &person, &asked, &ctx, || {}).await);
    assert!(
        !ok && content.contains("tools never read credential files"),
        "{content}"
    );
    assert_eq!(calls("guest.log"), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_manager_that_reads_no_files_refuses_and_says_nothing_to_the_model() {
    let d = setup("e2e-no-reader");
    write(&d.ws.join("scene.png"), picture(2_000));
    let server = Server::named(&d, "plain", false);
    assert!(!server.manager.reads_files());
    let registry = Registry::new()
        .with(server.tool("echo"))
        .with(server.tool("sum"));
    let asked = call(
        "mcp_plain_echo",
        json!({"blob": "oscar-file+base64:scene.png"}),
    );
    let (content, ok) =
        ran(gate::run_gated(&registry, &Asked::new(true), &asked, &host(&d), || {}).await);
    assert!(!ok && content.contains("cannot be read"), "{content}");
    assert_eq!(server.calls(), Vec::<String>::new());
    // Its tools promise the model nothing.
    assert!(oscar_core::tool::tool_notes(["mcp_plain_echo", "mcp_plain_sum"]).is_empty());

    // With a reader the tools carry the note: once, however many of them
    // are offered, and only when one of them is.
    let server = Server::named(&d, "noted", true);
    assert!(server.manager.reads_files());
    let _registry = server.registry();
    let notes = oscar_core::tool::tool_notes([
        "read_file",
        "mcp_noted_echo",
        "mcp_noted_sum",
        "mcp_noted_get_prompt",
        "mcp_call",
    ]);
    assert_eq!(notes, [oscar_mcp::file_args::NOTE]);
    assert_eq!(
        oscar_core::tool::tool_notes(["mcp_call"]),
        [oscar_mcp::file_args::NOTE]
    );
    assert!(oscar_core::tool::tool_notes(["read_file", "bash", "mcp_plain_echo"]).is_empty());
    for prefix in [oscar_mcp::file_args::BASE64, oscar_mcp::file_args::DATA_URL] {
        assert!(
            oscar_mcp::file_args::NOTE.contains(prefix),
            "the note names {prefix}"
        );
    }
    assert!(
        oscar_mcp::file_args::NOTE.len() < 420,
        "short: it is sent with every request"
    );
}
