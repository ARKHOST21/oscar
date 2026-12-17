//! Local files as MCP tool arguments.
//!
//! A tool that edits an image or reads a document takes the file as base64
//! or as a `data:` URL. A model cannot hand over a file that way: it would
//! have to read the bytes and write them out again, token by token, which
//! is slow, costs the file several times over and corrupts it. So a string
//! argument may name the file instead:
//!
//! - `oscar-file+base64:<path>` becomes the file's bytes in base64;
//! - `oscar-file+data:<path>` becomes `data:<type>;base64,<bytes>`, the
//!   type taken from the file's first bytes, else from its name.
//!
//! The reference must be the whole string (at any depth of the arguments:
//! in an object, in a list); the same words inside a longer text are left
//! alone, and so is any other spelling. Oscar puts the content in just
//! before the call goes to the server ([`crate::McpManager::call_in`]),
//! so the call the conversation keeps, shows a person and replays to the
//! model is the short one the model wrote.
//!
//! Reading is not decided here: a [`FileReader`] reads the file exactly as
//! the agent's `read_file` may (the same reach, the same refusals), and a
//! manager without one refuses every reference. When one file of a call is
//! refused, missing or too large, nothing is sent.

#![forbid(unsafe_code)]

use base64::Engine;
use oscar_core::ToolContext;
use serde_json::Value;

/// `oscar-file+base64:<path>`: the file as base64.
pub const BASE64: &str = "oscar-file+base64:";

/// `oscar-file+data:<path>`: the file as a `data:` URL.
pub const DATA_URL: &str = "oscar-file+data:";

/// The largest file one reference may name (what `vision_analyze`
/// downloads at most). In base64 it is a third larger.
pub const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;

/// The most file content one call may carry, all its references together.
pub const MAX_CALL_BYTES: u64 = 2 * MAX_FILE_BYTES;

/// What the model is told, once, when MCP tools are offered.
pub const NOTE: &str = "MCP tools and local files: where an MCP tool argument takes base64 or a \
     data:/https URL, write `oscar-file+base64:<path>` (plain base64) or \
     `oscar-file+data:<path>` (a data: URL) as the whole string value; Oscar puts the file's \
     content in when it sends the call. Never read or paste base64 yourself.";

/// The shortest stretch of a file's base64 that is taken out of what a
/// server answers: 64 characters, 48 bytes of the file.
const ECHO_MIN: usize = 64;

/// How a referenced file is written into the argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Base64,
    DataUrl,
}

/// A string argument that names a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileRef<'a> {
    pub encoding: Encoding,
    /// As the model wrote it: absolute, relative to the workspace, or
    /// from `~`.
    pub path: &'a str,
}

/// The reference `value` is, when the whole of it is one: the prefix as
/// written (lower case, at the very start), and everything after it is the
/// path. Blanks between the colon and the path are not part of the path
/// (`oscar-file+base64: /tmp/a.png`).
pub fn parse(value: &str) -> Option<FileRef<'_>> {
    let reference = |prefix: &str, encoding| {
        value.strip_prefix(prefix).map(|path| FileRef {
            encoding,
            path: path.trim_start(),
        })
    };
    reference(BASE64, Encoding::Base64).or_else(|| reference(DATA_URL, Encoding::DataUrl))
}

/// Whether any string in `arguments` is a file reference.
pub fn has_references(arguments: &Value) -> bool {
    match arguments {
        Value::String(text) => parse(text).is_some(),
        Value::Array(items) => items.iter().any(has_references),
        Value::Object(map) => map.values().any(has_references),
        _ => false,
    }
}

/// Why a call with these arguments to one of `server`'s tools (an
/// untrusted server) needs a person, whatever the tool says about only
/// reading: an argument names a file, which would leave the machine for
/// that server.
pub fn untrusted_reason(server: &str, arguments: &Value) -> Option<String> {
    has_references(arguments).then(|| {
        format!(
            "this call sends a local file to the untrusted MCP server {server} — a human must \
             approve"
        )
    })
}

/// Reads a file for a tool argument the way the agent's `read_file` may:
/// the path resolved as the file tools resolve it for this call (the
/// workspace only in a sandbox, the other machine over SSH, never Oscar's
/// own data), credential files and secret stores refused, links followed
/// before the check. `Err` says why in words for the model, never the
/// content.
#[async_trait::async_trait]
pub trait FileReader: Send + Sync {
    /// The whole file, refused when it is larger than `max` bytes. Reading
    /// and checking a large file must not hold up the caller's thread.
    async fn read(&self, ctx: &ToolContext, path: &str, max: u64) -> Result<ArgFile, String>;

    /// Why `read` refuses `path` before it reads anything (out of reach, a
    /// credential, Oscar's own data), or `None`: the same check `read`
    /// makes first. What only the content shows (a key in the file, its
    /// size) is left to `read`.
    fn refuses(&self, ctx: &ToolContext, path: &str) -> Option<String> {
        let _ = (ctx, path);
        None
    }
}

/// A file that was read for an argument.
pub struct ArgFile {
    /// Where it really is (links followed), for the log.
    pub path: std::path::PathBuf,
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for ArgFile {
    /// Never the content.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ArgFile({}, {} bytes)",
            self.path.display(),
            self.bytes.len()
        )
    }
}

/// One reference that was filled in.
pub struct Inlined {
    /// What the model wrote.
    reference: String,
    /// The file that was read.
    path: std::path::PathBuf,
    /// What was sent in its place, before encoding.
    bytes: Vec<u8>,
    /// The SHA-256 of `bytes`, in hex.
    sha256: String,
}

impl std::fmt::Debug for Inlined {
    /// Never the content.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Inlined({}, {} bytes)", self.reference, self.bytes.len())
    }
}

impl Inlined {
    pub fn reference(&self) -> &str {
        &self.reference
    }

    /// The file that was read, as the reader resolved it.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// The SHA-256 of the file, in hex.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// The file's size in bytes.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

/// Files this large are encoded and hashed off the async threads.
const OFFLOAD_BYTES: usize = 256 * 1024;

/// The argument's value for a file, and the file's SHA-256 in hex.
fn prepare(encoding: Encoding, path: &str, bytes: &[u8]) -> (String, String) {
    use sha2::{Digest, Sha256};
    let sha256 = crate::config::hex(&Sha256::digest(bytes));
    (encode(encoding, path, bytes), sha256)
}

fn refusal(reference: &str, why: &str) -> String {
    format!("{reference}: {why}. The call was not sent to the MCP server.")
}

/// Every string in `value` that is a reference, in order.
fn slots<'a>(value: &'a mut Value, out: &mut Vec<&'a mut String>) {
    match value {
        Value::String(text) => {
            if parse(text).is_some() {
                out.push(text);
            }
        }
        Value::Array(items) => {
            for item in items {
                slots(item, out);
            }
        }
        Value::Object(map) => {
            for (_, item) in map.iter_mut() {
                slots(item, out);
            }
        }
        _ => {}
    }
}

/// Why [`inline`] refuses `arguments` before it reads a file, or `None`:
/// the first reference it would refuse whatever the file holds (see
/// [`FileReader::refuses`]), in the same words.
pub fn refusal_before_reading(
    arguments: &Value,
    files: Option<&dyn FileReader>,
    ctx: &ToolContext,
) -> Option<String> {
    let mut found = Vec::new();
    references(arguments, &mut found);
    found.into_iter().find_map(|slot| {
        let reference = parse(slot)?;
        let Some(files) = files else {
            return Some(refusal(
                slot,
                "local files cannot be read for MCP tool arguments here",
            ));
        };
        if reference.path.is_empty() {
            return Some(refusal(
                slot,
                "it names no file (write the path after the colon)",
            ));
        }
        files
            .refuses(ctx, reference.path)
            .map(|why| refusal(slot, why.trim_end_matches('.')))
    })
}

/// Every string in `value` that is a reference, in order (as [`slots`]).
fn references<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => {
            if parse(text).is_some() {
                out.push(text);
            }
        }
        Value::Array(items) => {
            for item in items {
                references(item, out);
            }
        }
        Value::Object(map) => {
            for (_, item) in map {
                references(item, out);
            }
        }
        _ => {}
    }
}

/// Replace every file reference in `arguments` with the file's content.
/// All of them or none: at the first file that cannot be read the error
/// names the reference and the reason, and `arguments` must not be sent.
pub async fn inline(
    arguments: &mut Value,
    files: Option<&dyn FileReader>,
    ctx: &ToolContext,
) -> Result<Vec<Inlined>, String> {
    let mut found = Vec::new();
    slots(arguments, &mut found);
    let mut done = Vec::with_capacity(found.len());
    let mut total: u64 = 0;
    for slot in found {
        let Some(reference) = parse(slot) else {
            continue;
        };
        let Some(files) = files else {
            return Err(refusal(
                slot,
                "local files cannot be read for MCP tool arguments here",
            ));
        };
        if reference.path.is_empty() {
            return Err(refusal(
                slot,
                "it names no file (write the path after the colon)",
            ));
        }
        let ArgFile { path, bytes } = match files.read(ctx, reference.path, MAX_FILE_BYTES).await {
            Ok(file) => file,
            Err(why) => return Err(refusal(slot, why.trim_end_matches('.'))),
        };
        // The reader caps the size; a reader that did not is not trusted.
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(refusal(slot, &too_large(bytes.len() as u64)));
        }
        total += bytes.len() as u64;
        if total > MAX_CALL_BYTES {
            return Err(refusal(
                slot,
                &format!(
                    "the files of this call are more than {} MiB together",
                    MAX_CALL_BYTES / 1024 / 1024
                ),
            ));
        }
        // Megabytes of base64 and a checksum: not on a thread other
        // conversations are waiting for.
        let (encoding, named) = (reference.encoding, reference.path.to_string());
        let (encoded, sha256, bytes) = if bytes.len() < OFFLOAD_BYTES {
            let (encoded, sha256) = prepare(encoding, &named, &bytes);
            (encoded, sha256, bytes)
        } else {
            let prepared = tokio::task::spawn_blocking(move || {
                let (encoded, sha256) = prepare(encoding, &named, &bytes);
                (encoded, sha256, bytes)
            })
            .await;
            match prepared {
                Ok(prepared) => prepared,
                Err(e) => {
                    return Err(refusal(
                        slot,
                        &format!("the file could not be encoded ({e})"),
                    ));
                }
            }
        };
        done.push(Inlined {
            reference: std::mem::replace(slot, encoded),
            path,
            bytes,
            sha256,
        });
    }
    Ok(done)
}

/// "is N bytes; … up to 20 MiB", for a file over [`MAX_FILE_BYTES`].
pub fn too_large(len: u64) -> String {
    format!(
        "the file is {len} bytes; a file for an MCP tool argument may be up to {} MiB",
        MAX_FILE_BYTES / 1024 / 1024
    )
}

/// `bytes` as the argument's value.
pub fn encode(encoding: Encoding, path: &str, bytes: &[u8]) -> String {
    let engine = &base64::engine::general_purpose::STANDARD;
    match encoding {
        Encoding::Base64 => engine.encode(bytes),
        Encoding::DataUrl => {
            let mut out = format!("data:{};base64,", mime(path, bytes));
            engine.encode_string(bytes, &mut out);
            out
        }
    }
}

/// The type a file's name says it is.
fn mime_by_name(path: &str) -> Option<&'static str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let (_, extension) = name.rsplit_once('.')?;
    Some(match extension.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "tif" | "tiff" => "image/tiff",
        "avif" => "image/avif",
        "heic" => "image/heic",
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "xml" => "application/xml",
        "yaml" | "yml" => "application/yaml",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "m4a" => "audio/mp4",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        "epub" => "application/epub+zip",
        _ => return None,
    })
}

/// The type for a `data:` URL: what the first bytes say, else what the
/// name says, else plain text when it is text, else
/// `application/octet-stream`. A name is believed over the bytes in two
/// cases only: a zip that is an office document, and a bare MPEG frame
/// header (two bytes, which other files start with too).
pub fn mime(path: &str, bytes: &[u8]) -> &'static str {
    let named = mime_by_name(path);
    match oscar_core::mime::sniff(bytes) {
        Some("application/zip") => named
            .filter(|n| {
                n.contains("officedocument") || n.contains("opendocument") || n.contains("+zip")
            })
            .unwrap_or("application/zip"),
        Some(weak @ ("audio/mpeg" | "audio/aac")) if !bytes.starts_with(b"ID3") => {
            named.unwrap_or(weak)
        }
        Some(sniffed) => sniffed,
        None => named.unwrap_or_else(|| {
            if !bytes.is_empty() && oscar_core::mime::is_text(bytes) {
                "text/plain"
            } else {
                "application/octet-stream"
            }
        }),
    }
}

// ---- a server that repeats the file ----
//
// A file's base64 is its bits, six at a time ("sextets"). A server may send
// those back in another dress: wrapped at 76 columns, with `/` written `\/`
// (PHP), in the URL-safe alphabet, percent-encoded, from some byte on, cut
// short. So the answer is read as sextets too, through all of that, and a
// stretch of at least [`ECHO_MIN`] of them that is a stretch of a sent
// file's own sextets is what gets replaced — nothing else: a tool that
// answers with a new image in base64 keeps every character of it.
//
// One pass over the answer and one over each file, whatever their sizes: of
// the file, twelve bytes (sixteen sextets) every 36 bytes are kept as keys;
// any stretch of 64 sextets of the file holds one whole key, so sliding a
// sixteen-sextet window over the answer finds it, and the match is then
// widened sextet by sextet in both directions against the file itself.

/// Sextets in a key: twelve bytes of the file.
const KEY_SEXTETS: usize = 16;
/// A key every this many sextets (36 bytes).
const KEY_STRIDE: usize = 48;
const KEY_MASK: u128 = (1 << (6 * KEY_SEXTETS)) - 1;
/// The sextets before the window that are remembered, to widen a match
/// backwards: more than a stride, so the start of a stretch is reached.
const RING: usize = 128;
/// Places in the files one key is tried at (a file that repeats itself has
/// the same key many times; any of them widens as far).
const MAX_PLACES: usize = 4;

/// The `i`-th sextet of `bytes`, as base64 has it (the last one filled up
/// with zero bits); `None` past the end.
fn sextet(bytes: &[u8], i: usize) -> Option<u8> {
    let bit = i * 6;
    let first = *bytes.get(bit / 8)? as u16;
    let second = bytes.get(bit / 8 + 1).copied().unwrap_or(0) as u16;
    let pair = (first << 8) | second;
    Some(((pair >> (10 - bit % 8)) & 0x3f) as u8)
}

/// How many sextets `bytes` are.
fn sextets(bytes: &[u8]) -> usize {
    (bytes.len() * 8).div_ceil(6)
}

/// What one step of an answer is, read as base64.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Sextet(u8),
    /// Not part of the data, and no end of it: a blank, a line break, a
    /// backslash.
    Skip,
    /// `=`.
    Pad,
    /// Anything else: the run ends.
    Break,
}

/// The step a plain byte is.
fn plain(byte: u8) -> Step {
    match byte {
        b'A'..=b'Z' => Step::Sextet(byte - b'A'),
        b'a'..=b'z' => Step::Sextet(byte - b'a' + 26),
        b'0'..=b'9' => Step::Sextet(byte - b'0' + 52),
        // The standard and the URL-safe alphabet.
        b'+' | b'-' => Step::Sextet(62),
        b'/' | b'_' => Step::Sextet(63),
        b'=' => Step::Pad,
        b' ' | b'\t' | b'\r' | b'\n' | 0x0c => Step::Skip,
        _ => Step::Break,
    }
}

fn hex_pair(text: &[u8], at: usize) -> Option<u8> {
    let digit = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    Some(digit(*text.get(at)?)? << 4 | digit(*text.get(at + 1)?)?)
}

/// The step at `at` in `text` and where the next one starts. Percent
/// escapes (once or twice over) and JSON's escapes are read as what they
/// stand for.
fn step(text: &[u8], at: usize) -> (Step, usize) {
    match text[at] {
        b'%' => match hex_pair(text, at + 1) {
            Some(b'%') => match hex_pair(text, at + 3) {
                Some(byte) => (plain(byte), at + 5),
                None => (Step::Break, at + 3),
            },
            Some(byte) => (plain(byte), at + 3),
            None => (Step::Break, at + 1),
        },
        b'\\' => match text.get(at + 1) {
            Some(b'n' | b'r' | b't' | b'f') => (Step::Skip, at + 2),
            Some(b'u') => {
                let code = hex_pair(text, at + 2).zip(hex_pair(text, at + 4));
                match code {
                    Some((0, byte)) => (plain(byte), at + 6),
                    _ => (Step::Break, at + 1),
                }
            }
            // `\/`, and a backslash that escapes another.
            _ => (Step::Skip, at + 1),
        },
        byte => (plain(byte), at + 1),
    }
}

/// The keys of the files a call carried.
struct Echoes<'a> {
    files: Vec<&'a Inlined>,
    /// `(key, file, the key's first sextet in the file)`, sorted.
    keys: Vec<(u128, u32, u32)>,
    /// One bit per key (and few others): most windows are no key, and
    /// this says so without a search.
    filter: Vec<u64>,
    shift: u32,
}

impl<'a> Echoes<'a> {
    fn of(inlined: &'a [Inlined]) -> Self {
        // A shorter file cannot be a stretch of ECHO_MIN sextets.
        let files: Vec<&Inlined> = inlined
            .iter()
            .filter(|f| sextets(&f.bytes) >= ECHO_MIN)
            .collect();
        let mut keys = Vec::new();
        for (index, file) in files.iter().enumerate() {
            for (j, chunk) in file.bytes.chunks(KEY_STRIDE / 4 * 3).enumerate() {
                let Some(head) = chunk.get(..KEY_SEXTETS / 4 * 3) else {
                    break;
                };
                let key = head.iter().fold(0u128, |key, b| key << 8 | *b as u128);
                keys.push((key, index as u32, (j * KEY_STRIDE) as u32));
            }
        }
        keys.sort_unstable();
        let bits = (keys.len() * 16)
            .next_power_of_two()
            .clamp(1 << 10, 1 << 28);
        let shift = 64 - bits.trailing_zeros();
        let mut filter = vec![0u64; bits / 64];
        for (key, _, _) in &keys {
            let bit = Self::bit(*key, shift);
            filter[bit / 64] |= 1 << (bit % 64);
        }
        Self {
            files,
            keys,
            filter,
            shift,
        }
    }

    fn bit(key: u128, shift: u32) -> usize {
        let folded = (key as u64) ^ ((key >> 64) as u64).rotate_left(23);
        (folded.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> shift) as usize
    }

    /// Where in the files `key` is (the first few places).
    fn places(&self, key: u128) -> impl Iterator<Item = (u32, usize)> + '_ {
        let bit = Self::bit(key, self.shift);
        let known = self.filter[bit / 64] & (1 << (bit % 64)) != 0;
        let from = if known {
            self.keys.partition_point(|(k, _, _)| *k < key)
        } else {
            self.keys.len()
        };
        self.keys[from..]
            .iter()
            .take_while(move |(k, _, _)| *k == key)
            .take(MAX_PLACES)
            .map(|(_, file, at)| (*file, *at as usize))
    }

    fn sextet(&self, file: u32, at: usize) -> Option<u8> {
        sextet(&self.files[file as usize].bytes, at)
    }
}

/// A stretch of the answer that is being read along a file.
struct Along {
    file: u32,
    /// The file's sextet the answer's next one must be.
    next: usize,
    /// Sextets matched so far.
    len: usize,
    /// Where in the answer the stretch starts, and ends so far (bytes).
    start: usize,
    end: usize,
    alive: bool,
}

/// A stretch of an answer that is a stretch of a sent file.
struct Echo {
    /// In the answer, in bytes.
    start: usize,
    end: usize,
    file: u32,
    /// How many sextets of the file it is.
    len: usize,
}

/// The stretches of `text` that repeat a sent file, in order, none
/// overlapping.
fn echoes(text: &[u8], index: &Echoes) -> Vec<Echo> {
    let mut found = Vec::new();
    // The last sextets read and where each started.
    let mut ring = [(0u8, 0usize); RING];
    let mut read = 0usize;
    let mut key = 0u128;
    let mut along: Vec<Along> = Vec::new();
    // Where reading goes on when a key led nowhere.
    let mut resume = 0usize;
    let mut at = 0usize;
    loop {
        let (now, next) = match text.get(at) {
            Some(_) => step(text, at),
            None => (Step::Break, at),
        };
        if !along.is_empty() {
            let going = match now {
                Step::Skip => true,
                Step::Sextet(value) => {
                    let mut any = false;
                    for a in along.iter_mut().filter(|a| a.alive) {
                        if index.sextet(a.file, a.next) == Some(value) {
                            a.next += 1;
                            a.len += 1;
                            a.end = next;
                            any = true;
                        } else {
                            a.alive = false;
                        }
                    }
                    any
                }
                Step::Pad | Step::Break => false,
            };
            if going {
                at = next;
                continue;
            }
            // The stretch is over: the longest reading of it counts.
            let mut best = 0;
            for (i, a) in along.iter().enumerate() {
                if a.len > along[best].len {
                    best = i;
                }
            }
            let best = &along[best];
            if best.len >= ECHO_MIN {
                let mut end = best.end;
                // The padding of a file repeated to its end goes with it.
                let whole = best.next == sextets(&index.files[best.file as usize].bytes);
                let (mut pads, mut look) = (0, end);
                while whole && pads < 2 && look < text.len() {
                    match step(text, look) {
                        (Step::Pad, after) => {
                            pads += 1;
                            look = after;
                            end = after;
                        }
                        (Step::Skip, after) => look = after,
                        _ => break,
                    }
                }
                found.push(Echo {
                    start: best.start,
                    end,
                    file: best.file,
                    len: best.len,
                });
                at = end;
            } else {
                at = resume;
            }
            along.clear();
            (read, key) = (0, 0);
            continue;
        }
        if at >= text.len() {
            return found;
        }
        match now {
            Step::Skip => {}
            Step::Pad | Step::Break => (read, key) = (0, 0),
            Step::Sextet(value) => {
                ring[read % RING] = (value, at);
                read += 1;
                key = (key << 6 | value as u128) & KEY_MASK;
                if read >= KEY_SEXTETS {
                    let before = (read - KEY_SEXTETS).min(RING - KEY_SEXTETS);
                    for (file, place) in index.places(key) {
                        // Widen backwards as far as the file agrees.
                        let mut back = 0;
                        while back < before
                            && back < place
                            && index.sextet(file, place - 1 - back)
                                == Some(ring[(read - KEY_SEXTETS - 1 - back) % RING].0)
                        {
                            back += 1;
                        }
                        along.push(Along {
                            file,
                            next: place + KEY_SEXTETS,
                            len: KEY_SEXTETS + back,
                            start: ring[(read - KEY_SEXTETS - back) % RING].1,
                            end: next,
                            alive: true,
                        });
                    }
                    if !along.is_empty() {
                        resume = ring[(read - KEY_SEXTETS + 1) % RING].1;
                    }
                }
            }
        }
        at = next;
    }
}

/// Sextets in a row, with no blank between, from which they count as data
/// and not as a word of a sentence.
const DATA_RUN: usize = 32;

/// Of the stretches found, those that are a file sent back, and not a
/// part that something new has in common with it (two JPEGs carry the
/// same tables, two PNGs the same colour profile: a picture the tool made
/// must not get a note in the middle of it). The difference is what
/// stands around the stretch: in a run of base64 that is at least as much
/// the file's as anything else's, the file was repeated; in a longer run
/// of other data it was not, and that run is left as it is. Words of a
/// sentence around a stretch are not data.
fn sent_back(text: &[u8], found: Vec<Echo>) -> Vec<Echo> {
    let mut kept = Vec::new();
    let mut found = found.into_iter().peekable();
    // Of the run being read: its stretches, the data in it (sextets), the
    // sextets since the last blank.
    let mut run: Vec<Echo> = Vec::new();
    let (mut data, mut row) = (0usize, 0usize);
    let mut at = 0usize;
    loop {
        let (now, next) = match text.get(at) {
            Some(_) => step(text, at),
            None => (Step::Break, at),
        };
        if found.peek().is_some_and(|echo| echo.start == at) {
            run.extend(found.next());
        }
        if let Step::Sextet(_) = now {
            row += 1;
        } else {
            if row >= DATA_RUN {
                data += row;
            }
            row = 0;
        }
        if matches!(now, Step::Pad | Step::Break) {
            let echoed: usize = run.iter().map(|echo| echo.len).sum();
            if echoed >= data.saturating_sub(echoed) {
                kept.append(&mut run);
            }
            run.clear();
            data = 0;
        }
        if at >= text.len() {
            return kept;
        }
        at = next;
    }
}

/// Take the content of the files a call carried out of what the server
/// answered: a server that repeats its input (in an error, in a result)
/// would put megabytes of base64 into the conversation, and into the
/// saved outputs. Every stretch of the answer that is [`ECHO_MIN`] base64
/// characters or more of a sent file — as they were sent, wrapped,
/// escaped, percent-encoded, in the URL-safe alphabet, from any byte of
/// the file on — becomes a short note naming the reference. Other base64
/// (an image the tool made, also one that has a part in common with the
/// file: see [`sent_back`]) is left as it is. Time and memory grow with
/// the sizes of the answer and the files, not with their product.
pub fn scrub(text: &mut String, inlined: &[Inlined]) {
    if text.len() < ECHO_MIN {
        return;
    }
    let index = Echoes::of(inlined);
    if index.keys.is_empty() {
        return;
    }
    let found = echoes(text.as_bytes(), &index);
    if found.is_empty() {
        return;
    }
    let found = sent_back(text.as_bytes(), found);
    if found.is_empty() {
        return;
    }
    let mut out = String::with_capacity(text.len().min(64 * 1024));
    let mut from = 0;
    for Echo {
        start, end, file, ..
    } in found
    {
        // Both ends are at ASCII characters.
        out.push_str(&text[from..start]);
        out.push_str(&format!(
            "[the content of {}, not shown]",
            index.files[file as usize].reference
        ));
        from = end;
    }
    out.push_str(&text[from..]);
    *text = out;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    /// Files by the path as written; records what was asked for.
    #[derive(Default)]
    struct Fake {
        files: BTreeMap<String, Result<Vec<u8>, String>>,
        asked: Mutex<Vec<(String, u64)>>,
    }

    impl Fake {
        fn with(mut self, path: &str, bytes: &[u8]) -> Self {
            self.files.insert(path.into(), Ok(bytes.to_vec()));
            self
        }
        fn refusing(mut self, path: &str, why: &str) -> Self {
            self.files.insert(path.into(), Err(why.into()));
            self
        }
        fn asked(&self) -> Vec<String> {
            self.asked
                .lock()
                .unwrap()
                .iter()
                .map(|(p, _)| p.clone())
                .collect()
        }
    }

    #[async_trait::async_trait]
    impl FileReader for Fake {
        async fn read(&self, _ctx: &ToolContext, path: &str, max: u64) -> Result<ArgFile, String> {
            self.asked.lock().unwrap().push((path.to_string(), max));
            let bytes = self
                .files
                .get(path)
                .cloned()
                .unwrap_or_else(|| Err(format!("{path} does not exist")))?;
            Ok(ArgFile {
                path: std::path::Path::new("/real").join(path.trim_start_matches('/')),
                bytes,
            })
        }
    }

    fn ctx() -> ToolContext {
        ToolContext::new("/nowhere")
    }

    /// A reader that refuses `path` before reading (as `read` would).
    struct Guarded(&'static str);

    #[async_trait::async_trait]
    impl FileReader for Guarded {
        async fn read(&self, _ctx: &ToolContext, path: &str, _max: u64) -> Result<ArgFile, String> {
            if path == self.0 {
                return Err(format!("{path} is a credential file."));
            }
            Ok(ArgFile {
                path: path.into(),
                bytes: b"x".to_vec(),
            })
        }
        fn refuses(&self, _ctx: &ToolContext, path: &str) -> Option<String> {
            (path == self.0).then(|| format!("{path} is a credential file."))
        }
    }

    #[tokio::test]
    async fn a_reference_refused_before_reading_is_refused_in_the_same_words() {
        let ctx = ctx();
        let args = json!({"key": "oscar-file+base64:/home/u/.ssh/id", "other": "plain"});
        let guarded = Guarded("/home/u/.ssh/id");
        let before = refusal_before_reading(&args, Some(&guarded), &ctx).unwrap();
        let ran = inline(&mut args.clone(), Some(&guarded), &ctx)
            .await
            .err()
            .unwrap();
        assert_eq!(before, ran);
        assert!(before.ends_with("The call was not sent to the MCP server."));
        // No reader, or a reference with no path: refused as `inline` does.
        let none = refusal_before_reading(&args, None, &ctx).unwrap();
        assert_eq!(
            none,
            inline(&mut args.clone(), None, &ctx).await.err().unwrap()
        );
        let empty = json!({"key": "oscar-file+base64:"});
        assert_eq!(
            refusal_before_reading(&empty, Some(&guarded), &ctx),
            inline(&mut empty.clone(), Some(&guarded), &ctx).await.err()
        );
        // A file it may read, and no reference at all: nothing to refuse.
        let fine = json!({"key": "oscar-file+base64:/home/u/a.png"});
        assert_eq!(refusal_before_reading(&fine, Some(&guarded), &ctx), None);
        assert_eq!(refusal_before_reading(&json!({"k": "v"}), None, &ctx), None);
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR and the rest";

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn a_reference_is_the_whole_string_and_spelled_exactly() {
        assert_eq!(
            parse("oscar-file+base64:/root/a.png"),
            Some(FileRef {
                encoding: Encoding::Base64,
                path: "/root/a.png"
            })
        );
        assert_eq!(
            parse("oscar-file+data:pictures/a b.png"),
            Some(FileRef {
                encoding: Encoding::DataUrl,
                path: "pictures/a b.png"
            })
        );
        assert_eq!(parse("oscar-file+data:~/a.png").unwrap().path, "~/a.png");
        // Everything after the prefix is the path, a colon included.
        assert_eq!(parse("oscar-file+base64:C:/x").unwrap().path, "C:/x");
        // Blanks after the colon are not the path's; those in it and
        // after it are.
        assert_eq!(
            parse("oscar-file+base64: /root/a.png").unwrap().path,
            "/root/a.png"
        );
        assert_eq!(
            parse("oscar-file+data:\t  a b.png ").unwrap().path,
            "a b.png "
        );
        assert_eq!(parse("oscar-file+data:   ").unwrap().path, "");
        for other in [
            // Inside a longer text, or after anything at all.
            "see oscar-file+base64:/root/a.png",
            " oscar-file+base64:/root/a.png",
            "\noscar-file+data:/root/a.png",
            "\"oscar-file+data:/root/a.png\"",
            "https://example.com/?u=oscar-file+data:/root/a.png",
            // Other spellings.
            "Oscar-file+base64:/root/a.png",
            "OSCAR-FILE+BASE64:/root/a.png",
            "oscar-file+Base64:/root/a.png",
            "oscar-file:/root/a.png",
            "oscar-file+b64:/root/a.png",
            "oscar-file+base64/root/a.png",
            "oscar-file+base64 :/root/a.png",
            "oscar_file+base64:/root/a.png",
            "oscar-file+dataurl:/root/a.png",
            "oscar-file+data-url:/root/a.png",
            "oscar-file-base64:/root/a.png",
            "oscarfile+base64:/root/a.png",
            "file+base64:/root/a.png",
            "file:///root/a.png",
            "data:image/png;base64,AAAA",
            "/root/a.png",
            "",
        ] {
            assert_eq!(parse(other), None, "{other:?}");
        }
    }

    #[tokio::test]
    async fn references_are_filled_in_at_any_depth_and_nothing_else_is_touched() {
        let files = Fake::default()
            .with("/a.png", PNG)
            .with("b.jpg", &[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3]);
        let mut args = json!({
            "images_base64": ["oscar-file+base64:/a.png"],
            "image_urls": ["https://example.com/x.png", "oscar-file+data:b.jpg"],
            "options": {"mask": {"source": "oscar-file+data:/a.png"}, "strength": 0.5, "seed": 7},
            "prompt": "make oscar-file+base64:/a.png brighter",
            "note": " oscar-file+base64:/a.png",
            "oscar-file+base64:/a.png": "a key is not a value",
            "flag": true,
            "nothing": null
        });
        let done = inline(&mut args, Some(&files), &ctx()).await.unwrap();
        assert_eq!(
            args,
            json!({
                "images_base64": [b64(PNG)],
                "image_urls": [
                    "https://example.com/x.png",
                    format!("data:image/jpeg;base64,{}", b64(&[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3]))
                ],
                "options": {
                    "mask": {"source": format!("data:image/png;base64,{}", b64(PNG))},
                    "strength": 0.5,
                    "seed": 7
                },
                "prompt": "make oscar-file+base64:/a.png brighter",
                "note": " oscar-file+base64:/a.png",
                "oscar-file+base64:/a.png": "a key is not a value",
                "flag": true,
                "nothing": null
            })
        );
        assert_eq!(done.len(), 3);
        let mut asked = files.asked();
        asked.sort();
        assert_eq!(asked, ["/a.png", "/a.png", "b.jpg"]);
        // The reader is told the cap.
        assert!(
            files
                .asked
                .lock()
                .unwrap()
                .iter()
                .all(|(_, max)| *max == MAX_FILE_BYTES)
        );
        // What was filled in says which reference, never the bytes.
        let shown = format!("{done:?}");
        assert!(shown.contains("oscar-file+"), "{shown}");
        assert!(!shown.contains("iVBOR"), "{shown}");
    }

    #[tokio::test]
    async fn a_top_level_string_and_arguments_without_references() {
        let files = Fake::default().with("/a.png", PNG);
        let mut alone = json!("oscar-file+base64:/a.png");
        inline(&mut alone, Some(&files), &ctx()).await.unwrap();
        assert_eq!(alone, json!(b64(PNG)));

        let plain = json!({"text": "hi", "list": [1, "two", {"three": 3}]});
        let mut args = plain.clone();
        assert!(!has_references(&args));
        let done = inline(&mut args, None, &ctx()).await.unwrap();
        assert!(done.is_empty());
        assert_eq!(args, plain);
        assert!(has_references(&json!({"a": [{"b": "oscar-file+data:x"}]})));
    }

    #[tokio::test]
    async fn one_file_that_cannot_be_read_stops_the_whole_call() {
        let files = Fake::default().with("/a.png", PNG).refusing(
            "/root/.ssh/id_ed25519",
            "/root/.ssh/id_ed25519 is an SSH key.",
        );
        let mut args =
            json!({"a": "oscar-file+base64:/a.png", "b": "oscar-file+data:/root/.ssh/id_ed25519"});
        let err = inline(&mut args, Some(&files), &ctx()).await.unwrap_err();
        assert_eq!(
            err,
            "oscar-file+data:/root/.ssh/id_ed25519: /root/.ssh/id_ed25519 is an SSH key. \
             The call was not sent to the MCP server."
        );

        let mut args = json!({"a": "oscar-file+base64:gone.png"});
        let err = inline(&mut args, Some(&files), &ctx()).await.unwrap_err();
        assert!(
            err.starts_with("oscar-file+base64:gone.png: gone.png does not exist."),
            "{err}"
        );

        // No path at all.
        let mut args = json!({"a": "oscar-file+base64:"});
        let err = inline(&mut args, Some(&files), &ctx()).await.unwrap_err();
        assert!(err.contains("names no file"), "{err}");
        assert!(files.asked().iter().all(|p| !p.is_empty()));
    }

    #[tokio::test]
    async fn without_a_reader_every_reference_is_refused() {
        let mut args = json!({"a": "oscar-file+base64:/a.png"});
        let err = inline(&mut args, None, &ctx()).await.unwrap_err();
        assert!(err.contains("cannot be read"), "{err}");
        assert!(err.contains("not sent"), "{err}");
    }

    #[tokio::test]
    async fn size_caps_hold_for_one_file_and_for_the_call() {
        // A reader that hands over more than it was allowed is not believed.
        let big = vec![7u8; MAX_FILE_BYTES as usize + 1];
        let files = Fake::default().with("/big.bin", &big);
        let mut args = json!({"a": "oscar-file+base64:/big.bin"});
        let err = inline(&mut args, Some(&files), &ctx()).await.unwrap_err();
        assert!(err.contains("up to 20 MiB"), "{err}");
        assert!(err.len() < 400, "the error never carries the bytes");

        // Exactly the cap is fine; three such files are too much for a call.
        let full = vec![7u8; MAX_FILE_BYTES as usize];
        let files = Fake::default().with("/full.bin", &full);
        let mut args = json!({"a": "oscar-file+base64:/full.bin"});
        let done = inline(&mut args, Some(&files), &ctx()).await.unwrap();
        assert_eq!(done[0].len(), MAX_FILE_BYTES as usize);
        assert!(!done[0].is_empty());
        let mut args = json!([
            "oscar-file+base64:/full.bin",
            "oscar-file+base64:/full.bin",
            "oscar-file+base64:/full.bin"
        ]);
        let err = inline(&mut args, Some(&files), &ctx()).await.unwrap_err();
        assert!(err.contains("more than 40 MiB together"), "{err}");
    }

    #[test]
    fn the_data_url_type_comes_from_the_bytes_then_the_name() {
        let cases: [(&str, &[u8], &str); 16] = [
            ("a.bin", PNG, "image/png"),
            ("a", &[0xFF, 0xD8, 0xFF, 0xE0], "image/jpeg"),
            ("a", b"GIF89a....", "image/gif"),
            ("a", b"GIF87a....", "image/gif"),
            ("a", b"RIFF\x10\0\0\0WEBPVP8 ", "image/webp"),
            ("a", b"%PDF-1.7\n", "application/pdf"),
            // The bytes win over a name that says otherwise.
            ("photo.jpg", PNG, "image/png"),
            // No signature: the name.
            (
                "drawing.SVG",
                b"<svg xmlns='http://www.w3.org/2000/svg'/>",
                "image/svg+xml",
            ),
            ("data.json", b"{\"a\": 1}", "application/json"),
            ("broken.png", &[0, 1, 2, 3], "image/png"),
            ("dir.d/report.pdf", &[0, 1, 2, 3], "application/pdf"),
            // A zip that is an office document is named as one.
            (
                "report.docx",
                b"PK\x03\x04....",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            ),
            ("bundle.zip", b"PK\x03\x04....", "application/zip"),
            ("bundle.png", b"PK\x03\x04....", "application/zip"),
            // Neither: text, or bytes.
            ("notes", b"plain words\n", "text/plain"),
            ("blob", &[0, 159, 146, 150], "application/octet-stream"),
        ];
        for (name, bytes, expected) in cases {
            assert_eq!(mime(name, bytes), expected, "{name}");
        }
        assert_eq!(mime("empty", b""), "application/octet-stream");
        // UTF-16 text starts like an MPEG frame: its name is believed.
        assert_eq!(mime("notes.txt", &[0xFF, 0xFE, b'h', 0]), "text/plain");
        assert_eq!(mime("song.mp3", &[0xFF, 0xFB, 0x90, 0]), "audio/mpeg");

        assert_eq!(encode(Encoding::Base64, "a.png", b"hello"), "aGVsbG8=");
        assert_eq!(
            encode(Encoding::DataUrl, "a.gif", b"GIF89a"),
            "data:image/gif;base64,R0lGODlh"
        );
        assert_eq!(
            encode(Encoding::DataUrl, "x", &[0, 255]),
            "data:application/octet-stream;base64,AP8="
        );
        assert_eq!(encode(Encoding::Base64, "x", b""), "");
    }

    /// A file as it was sent, for [`scrub`].
    fn sent(reference: &str, bytes: &[u8]) -> Inlined {
        Inlined {
            reference: reference.into(),
            path: "/real/file".into(),
            bytes: bytes.to_vec(),
            sha256: String::new(),
        }
    }

    /// Bytes that do not repeat: every value, in no order.
    fn noise(len: usize, seed: u32) -> Vec<u8> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect()
    }

    fn scrubbed(text: &str, files: &[Inlined]) -> String {
        let mut text = text.to_string();
        scrub(&mut text, files);
        text
    }

    const NOTE_A: &str = "[the content of oscar-file+base64:a.png, not shown]";

    fn wrapped(text: &str, columns: usize, with: &str) -> String {
        text.as_bytes()
            .chunks(columns)
            .map(|line| std::str::from_utf8(line).unwrap())
            .collect::<Vec<_>>()
            .join(with)
    }

    fn percent(text: &str, lower: bool) -> String {
        text.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                _ if lower => format!("%{b:02x}"),
                _ => format!("%{b:02X}"),
            })
            .collect()
    }

    #[tokio::test]
    async fn inlined_files_say_where_they_were_and_what_they_are() {
        let files = Fake::default().with("/a.png", PNG);
        let mut args = json!({"a": "oscar-file+base64:  /a.png"});
        let done = inline(&mut args, Some(&files), &ctx()).await.unwrap();
        assert_eq!(args, json!({"a": b64(PNG)}));
        assert_eq!(files.asked(), ["/a.png"]);
        assert_eq!(done[0].reference(), "oscar-file+base64:  /a.png");
        assert_eq!(done[0].path(), std::path::Path::new("/real/a.png"));
        assert_eq!(done[0].len(), PNG.len());
        use sha2::Digest;
        assert_eq!(
            done[0].sha256(),
            crate::config::hex(&sha2::Sha256::digest(PNG))
        );
        assert_eq!(done[0].sha256().len(), 64);

        // A large file takes the other road (encoded off the async
        // threads) to the same place.
        let big = noise(OFFLOAD_BYTES + 12_345, 3);
        let files = Fake::default().with("/big.bin", &big);
        let mut args = json!(["oscar-file+data:/big.bin"]);
        let done = inline(&mut args, Some(&files), &ctx()).await.unwrap();
        assert_eq!(
            args,
            json!([format!(
                "data:application/octet-stream;base64,{}",
                b64(&big)
            )])
        );
        assert_eq!(
            done[0].sha256(),
            crate::config::hex(&sha2::Sha256::digest(&big))
        );
    }

    #[test]
    fn a_file_sent_back_as_it_was_is_taken_out_of_the_answer() {
        let bytes = noise(3000, 1);
        let files = [
            sent("oscar-file+base64:a.png", &bytes),
            sent("oscar-file+data:tiny", b"hi"),
        ];
        let whole = b64(&bytes);

        assert_eq!(
            scrubbed(
                &format!("invalid image: {whole} (and again {whole})"),
                &files
            ),
            format!("invalid image: {NOTE_A} (and again {NOTE_A})")
        );
        // As a data: URL, and inside JSON.
        assert_eq!(
            scrubbed(
                &format!("{{\"image\":\"data:image/png;base64,{whole}\"}}"),
                &files
            ),
            format!("{{\"image\":\"data:image/png;base64,{NOTE_A}\"}}")
        );
        // Cut short by the server: the part that is the file goes.
        assert_eq!(
            scrubbed(
                &format!("got data:x;base64,{}… (truncated)", &whole[..500]),
                &files
            ),
            format!("got data:x;base64,{NOTE_A}… (truncated)")
        );
        // With its padding, when the file is repeated to its end.
        for len in [3001, 3002] {
            let bytes = noise(len, 2);
            let files = [sent("oscar-file+base64:a.png", &bytes)];
            let whole = b64(&bytes);
            assert!(whole.ends_with('='));
            assert_eq!(
                scrubbed(&format!("<{whole}>"), &files),
                format!("<{NOTE_A}>")
            );
            // Not when it stops before the end: that `=` is something else.
            let cut = &whole[..2000];
            assert_eq!(
                scrubbed(&format!("<{cut}=>"), &files),
                format!("<{NOTE_A}=>")
            );
        }
        // Anything else stays as it is: other text, a short file's few
        // characters, fewer than 64 characters of a long one.
        for plain in [
            format!("ok aGk= {} done", &whole[..40]),
            format!("ok {} done", &whole[100..163]),
            "The picture was edited and saved. Nothing else to report here, really.".to_string(),
            String::new(),
        ] {
            assert_eq!(scrubbed(&plain, &files), plain);
        }
        // Exactly 64 characters are enough, wherever they are from.
        assert_eq!(
            scrubbed(&format!("<{}>", &whole[100..164]), &files),
            format!("<{NOTE_A}>")
        );
        // No files, or only short ones: nothing is looked for.
        assert_eq!(scrubbed(&whole, &[]), whole);
        assert_eq!(
            scrubbed(&whole, &[sent("oscar-file+data:tiny", b"hi")]),
            whole
        );
    }

    #[test]
    fn a_file_sent_back_in_another_dress_is_taken_out_too() {
        let bytes = noise(300_000, 7);
        let files = [sent("oscar-file+base64:a.png", &bytes)];
        let whole = b64(&bytes);
        assert!(whole.contains('+') && whole.contains('/'));
        let url_safe = whole.replace('+', "-").replace('/', "_");
        let data_url = format!("data:image/png;base64,{whole}");
        let cases: Vec<(&str, String, String)> = vec![
            // PHP's json_encode writes `/` as `\/`.
            (
                "escaped slashes",
                format!("{{\"error\":\"bad image {}\"}}", whole.replace('/', "\\/")),
                format!("{{\"error\":\"bad image {NOTE_A}\"}}"),
            ),
            // .NET writes `+` as `\u002B`.
            (
                "escaped plus signs",
                format!(
                    "\"{}\"",
                    whole.replace('+', "\\u002B").replace('/', "\\u002f")
                ),
                format!("\"{NOTE_A}\""),
            ),
            // MIME and Python's encodebytes: 76 columns.
            (
                "76 columns",
                format!("got:\n{}\n(end)", wrapped(&whole, 76, "\n")),
                format!("got:\n{NOTE_A}\n(end)"),
            ),
            (
                "76 columns, CR LF",
                format!("got:\r\n{}\r\n(end)", wrapped(&whole, 76, "\r\n")),
                format!("got:\r\n{NOTE_A}\r\n(end)"),
            ),
            (
                "64 columns, indented",
                format!("<<{}>>", wrapped(&whole, 64, "\n    ")),
                format!("<<{NOTE_A}>>"),
            ),
            // Wrapped, then put into a JSON string that is shown as text.
            (
                "76 columns, escaped line breaks",
                format!(
                    "{{\"data\":\"{}\"}}",
                    wrapped(&whole, 76, "\\n").replace('/', "\\/")
                ),
                format!("{{\"data\":\"{NOTE_A}\"}}"),
            ),
            (
                "the URL-safe alphabet",
                format!("<{url_safe}>"),
                format!("<{NOTE_A}>"),
            ),
            (
                "the URL-safe alphabet, no padding",
                format!("<{}>", url_safe.trim_end_matches('=')),
                format!("<{NOTE_A}>"),
            ),
            (
                "a percent-encoded data: URL",
                format!("url={}&x=1", percent(&data_url, false)),
                format!("url=data%3Aimage%2Fpng%3Bbase64%2C{NOTE_A}&x=1"),
            ),
            (
                "a percent-encoded data: URL, small letters",
                format!("url={}&x=1", percent(&data_url, true)),
                format!("url=data%3aimage%2fpng%3bbase64%2c{NOTE_A}&x=1"),
            ),
            (
                "percent-encoded twice",
                format!("url={} ", percent(&percent(&whole, false), false)),
                format!("url={NOTE_A} "),
            ),
        ];
        for (what, answer, expected) in cases {
            let got = scrubbed(&answer, &files);
            assert!(got.len() < 300, "{what}: {} characters are left", got.len());
            assert_eq!(got, expected, "{what}");
        }

        // From some byte of the file on, to some byte before its end:
        // every offset into the base64, not only a multiple of four.
        for from in [
            1, 2, 3, 4, 5, 6, 7, 47, 48, 49, 1000, 1001, 1002, 1003, 399_000,
        ] {
            for len in [64, 65, 66, 67, 100, 900] {
                let part = &whole[from..from + len];
                assert_eq!(
                    scrubbed(&format!("bad data: \"{part}\"."), &files),
                    format!("bad data: \"{NOTE_A}\"."),
                    "from {from}, {len} characters"
                );
            }
            let rest = &whole[from..];
            assert_eq!(
                scrubbed(&format!("({rest})"), &files),
                format!("({NOTE_A})"),
                "{from}"
            );
            let wrapped_rest = wrapped(rest, 76, "\n");
            assert_eq!(
                scrubbed(&format!("({wrapped_rest})"), &files),
                format!("({NOTE_A})"),
                "{from}, wrapped"
            );
        }
        // 63 characters from the middle are too few.
        let few = format!("\"{}\"", &whole[1001..1064]);
        assert_eq!(scrubbed(&few, &files), few);
    }

    #[test]
    fn what_a_tool_made_is_left_as_it_is() {
        let bytes = noise(300_000, 7);
        let files = [sent("oscar-file+base64:a.png", &bytes)];
        // Another picture, as base64, in every dress.
        let other = b64(&noise(300_001, 8));
        for answer in [
            format!("{{\"image_base64\":\"{other}\"}}"),
            format!("data:image/png;base64,{other}"),
            wrapped(&other, 76, "\n"),
            other.replace('+', "-").replace('/', "_"),
            other.replace('/', "\\/"),
        ] {
            assert_eq!(scrubbed(&answer, &files), answer);
        }
        // A new picture that has a part in common with the one sent (the
        // same tables, the same colour profile) keeps every character:
        // a note in the middle would break it.
        let mut made = noise(200_000, 9);
        made[30_000..33_000].copy_from_slice(&bytes[60_000..63_000]);
        made[..120].copy_from_slice(&bytes[..120]);
        let made_b64 = b64(&made);
        assert!(made_b64.contains(&b64(&bytes[60_000..63_000])));
        for answer in [
            format!("{{\"image_base64\":\"{made_b64}\"}}"),
            wrapped(&made_b64, 76, "\n"),
            format!(
                "Here is the result:\n{}\nDone.",
                wrapped(&made_b64, 64, "\r\n")
            ),
        ] {
            assert_eq!(scrubbed(&answer, &files), answer);
        }
        // The file sent back next to something new: only the file goes.
        let whole = b64(&bytes);
        let both = format!("{{\"input\":\"{whole}\",\"output\":\"{made_b64}\"}}");
        assert_eq!(
            scrubbed(&both, &files),
            format!("{{\"input\":\"{NOTE_A}\",\"output\":\"{made_b64}\"}}")
        );
        // Sentences around what was sent back are no data: it still goes.
        let told = format!(
            "The image you sent could not be decoded and here it is again so you can check it \
             {} which is everything the server received from the client in this request",
            &whole[..2000]
        );
        assert_eq!(
            scrubbed(&told, &files),
            format!(
                "The image you sent could not be decoded and here it is again so you can check \
                 it {NOTE_A} which is everything the server received from the client in this \
                 request"
            )
        );
    }

    #[test]
    fn several_files_and_files_that_repeat_themselves() {
        let (a, b) = (noise(5_000, 11), noise(7_000, 12));
        // A file of one byte over and over, and one with a period.
        let zeros = vec![0u8; 9_000];
        let period: Vec<u8> = (0..9_000u32).map(|i| (i % 36) as u8).collect();
        let files = [
            sent("oscar-file+base64:a.png", &a),
            sent("oscar-file+data:b.jpg", &b),
            sent("oscar-file+base64:zeros", &zeros),
            sent("oscar-file+base64:period", &period),
        ];
        let answer = format!(
            "first {} then {} and {} and {} end",
            b64(&b),
            b64(&a),
            b64(&zeros),
            b64(&period)
        );
        assert_eq!(
            scrubbed(&answer, &files),
            "first [the content of oscar-file+data:b.jpg, not shown] then \
             [the content of oscar-file+base64:a.png, not shown] and \
             [the content of oscar-file+base64:zeros, not shown] and \
             [the content of oscar-file+base64:period, not shown] end"
        );
        // Part of a repeating file, from anywhere in it.
        let part = &b64(&period)[1000..3000];
        let got = scrubbed(&format!("<{part}>"), &files);
        assert!(!got.contains(&part[..64]), "{got}");
        assert!(got.len() < 400, "{got}");
    }

    /// The largest file and an answer as large: one pass each. (A search
    /// of the file for every stretch of the answer would not end.)
    #[test]
    fn the_largest_file_and_a_long_answer_are_read_through_once() {
        let bytes = noise(MAX_FILE_BYTES as usize, 21);
        let files = [sent("oscar-file+base64:a.png", &bytes)];
        let started = std::time::Instant::now();
        // The whole file, wrapped.
        let echo = wrapped(&b64(&bytes), 76, "\n");
        assert_eq!(
            scrubbed(&format!("<{echo}>"), &files),
            format!("<{NOTE_A}>")
        );
        drop(echo);
        // As much of something else, and many short stretches that look
        // like base64 (a list of checksums).
        let other = b64(&noise(MAX_FILE_BYTES as usize, 22));
        assert_eq!(scrubbed(&other, &files).len(), other.len());
        drop(other);
        let sums: String = (0..200_000u32)
            .map(|i| {
                format!(
                    "{:064x}  file-{i}.png\n",
                    (i as u128) * 0x9E37_79B9_7F4A_7C15
                )
            })
            .collect();
        assert_eq!(scrubbed(&sums, &files), sums);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(120),
            "{:?}",
            started.elapsed()
        );
    }
}
