//! Secrets and redaction.
//!
//! A key that is a plain `String` ends up in a log line, an error body, or a
//! `{:?}` of a config struct exactly once, and that is enough. `Secret` makes
//! exposure explicit and wipes the bytes on drop.
//!
//! `redact` is the second line of defence: it is applied to anything that might
//! originate from a provider (error bodies) before it is logged or returned.
//! Besides token shapes it masks literal secrets registered at runtime with
//! [`register_secret`]: a password Oscar typed into a page, a one-time code.

#![forbid(unsafe_code)]

use std::fmt;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use zeroize::Zeroize;

/// A credential. `Debug` is `***`, there is no `Display`, and the buffer is
/// zeroed on drop. Reading it requires the conspicuously named `expose()`.
pub struct Secret {
    value: String,
}

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
        }
    }

    /// Deliberately verbose at the call site: every use is a decision.
    pub fn expose(&self) -> &str {
        &self.value
    }

    pub fn is_empty(&self) -> bool {
        self.value.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.value.zeroize();
    }
}

impl Clone for Secret {
    fn clone(&self) -> Self {
        Self::new(self.value.clone())
    }
}

/// What a registered literal secret is replaced with. Fixed: not even a hash
/// of a password leaves the process.
pub const LITERAL_MARKER: &str = "<redacted:secret>";

/// Shorter literals are not registered: masking every "abc" would garble
/// ordinary text without protecting anything worth the name.
const MIN_LITERAL_CHARS: usize = 4;
/// Upper bound on registered literals; the oldest go first (codes expire long
/// before a process registers this many).
const MAX_LITERALS: usize = 4096;

/// A registered literal, wiped on drop.
struct Literal {
    value: String,
    seq: u64,
}

impl Drop for Literal {
    fn drop(&mut self) {
        self.value.zeroize();
    }
}

/// Longest first, so a secret that contains another is masked whole.
static LITERALS: RwLock<Vec<Literal>> = RwLock::new(Vec::new());
/// Fast path: `redact` takes no lock until something was registered.
static HAS_LITERALS: AtomicBool = AtomicBool::new(false);
static NEXT_SEQ: AtomicU64 = AtomicU64::new(0);

/// Mask `value` in everything [`redact`] cleans from now on (tool results
/// and what is persisted or logged through it). Its JSON-escaped form is
/// registered too (how a page read through `js` carries it back), and its
/// whitespace-collapsed form (how page text summaries carry it). Values
/// shorter than four characters are ignored.
pub fn register_secret(value: &str) {
    if value.chars().count() < MIN_LITERAL_CHARS {
        return;
    }
    let mut forms = vec![value.to_string()];
    if let Ok(mut json) = serde_json::to_string(value) {
        let inner = json[1..json.len() - 1].to_string();
        json.zeroize();
        if inner != value {
            forms.push(inner);
        }
    }
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed != value && collapsed.chars().count() >= MIN_LITERAL_CHARS {
        forms.push(collapsed);
    }
    let mut list = LITERALS.write().unwrap_or_else(|e| e.into_inner());
    for form in forms {
        if list.iter().any(|l| l.value == form) {
            continue;
        }
        let seq = NEXT_SEQ.fetch_add(1, Ordering::Relaxed);
        list.push(Literal { value: form, seq });
    }
    while list.len() > MAX_LITERALS {
        if let Some(oldest) = list
            .iter()
            .enumerate()
            .min_by_key(|(_, l)| l.seq)
            .map(|(i, _)| i)
        {
            list.remove(oldest);
        }
    }
    list.sort_by_key(|l| std::cmp::Reverse(l.value.len()));
    HAS_LITERALS.store(true, Ordering::Release);
}

/// Whether `text` contains a registered literal secret.
pub fn contains_registered_secret(text: &str) -> bool {
    if !HAS_LITERALS.load(Ordering::Acquire) {
        return false;
    }
    let list = LITERALS.read().unwrap_or_else(|e| e.into_inner());
    list.iter().any(|l| text.contains(l.value.as_str()))
}

/// `input` with every registered literal replaced, or `None` when none occurs.
fn mask_literals(input: &str) -> Option<String> {
    if !HAS_LITERALS.load(Ordering::Acquire) {
        return None;
    }
    let list = LITERALS.read().unwrap_or_else(|e| e.into_inner());
    let mut out: Option<String> = None;
    for literal in list.iter() {
        let hay = out.as_deref().unwrap_or(input);
        if hay.contains(literal.value.as_str()) {
            out = Some(hay.replace(literal.value.as_str(), LITERAL_MARKER));
        }
    }
    out
}

/// Token-shaped secret detection shared by memory, skills and logging.
/// Substring matching produced false positives ("task-runner" contains "sk-"),
/// so shapes are anchored on the token that follows the prefix. Registered
/// literal secrets count too.
pub fn looks_like_secret(text: &str) -> Option<&'static str> {
    if contains_registered_secret(text) {
        return Some("registered secret");
    }
    const TOKENS: [(&str, usize); 10] = [
        ("sk-", 16),
        ("ghp_", 16),
        ("github_pat_", 20),
        ("xoxp-", 16),
        ("xoxb-", 16),
        ("xoxa-", 16),
        ("xoxe-", 16),
        ("xapp-", 16),
        ("glpat-", 16),
        ("AKIA", 16),
    ];
    for marker in [
        "BEGIN PRIVATE KEY",
        "BEGIN RSA PRIVATE KEY",
        "BEGIN EC PRIVATE KEY",
        "BEGIN OPENSSH PRIVATE KEY",
    ] {
        if text.contains(marker) {
            return Some("PRIVATE KEY");
        }
    }
    for (prefix, min_len) in TOKENS {
        let mut from = 0;
        while let Some(pos) = text[from..].find(prefix) {
            let start = from + pos;
            if prefix == "BEGIN PRIVATE KEY"
                || text[start..].contains("BEGIN RSA PRIVATE KEY")
                || text[start..].contains("BEGIN OPENSSH PRIVATE KEY")
            {
                return Some(prefix);
            }
            // A token starts at a boundary: "disk-usage" must not look like
            // "sk-". The prefix must be preceded by a non-token character.
            let boundary = start == 0
                || !text[..start]
                    .chars()
                    .next_back()
                    .map(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                    .unwrap_or(false);
            let tail = &text[start + prefix.len()..];
            let token: String = tail
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
                .collect();
            if boundary && token.len() >= min_len {
                return Some(prefix);
            }
            from = start + prefix.len();
        }
        if let Some(start) = text
            .find("BEGIN RSA PRIVATE KEY")
            .or_else(|| text.find("BEGIN OPENSSH PRIVATE KEY"))
        {
            let _ = start;
            return Some("PRIVATE KEY");
        }
    }
    None
}

/// Anchored token shapes. The replacement consumes only the token, never
/// trailing shell metacharacters: a mask that eats `;rm` hides the dangerous
/// part of a command from the human approving it.
const SHAPES: [(&str, usize); 12] = [
    ("sk-", 16),
    ("ghp_", 16),
    ("github_pat_", 20),
    ("xoxp-", 16),
    ("xoxb-", 16),
    // Slack: legacy workspace, refresh (also `xoxe.xoxp-…`) and app-level
    // tokens.
    ("xoxa-", 16),
    ("xoxe-", 16),
    ("xapp-", 16),
    ("glpat-", 16),
    ("AKIA", 16),
    ("Bearer ", 8),
    ("Authorization: ", 8),
];

pub fn redact(input: &str) -> String {
    let masked = mask_literals(input);
    let input = masked.as_deref().unwrap_or(input);
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    'outer: while i < bytes.len() {
        for (prefix, min) in SHAPES {
            let boundary = i == 0
                || !input[..i]
                    .chars()
                    .next_back()
                    .map(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                    .unwrap_or(false);
            if boundary && input[i..].starts_with(prefix) {
                let tail = &input[i + prefix.len()..];
                let token: String = tail
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '='))
                    .collect();
                if token.chars().count() >= min {
                    // A stable, non-secret marker: the model can refer to it
                    // without anyone mistaking it for a real key.
                    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
                    for byte in token.as_bytes() {
                        hash ^= *byte as u64;
                        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                    }
                    out.push_str(prefix);
                    out.push_str(&format!("<redacted:{:06x}>", hash & 0xffffff));
                    i += prefix.len() + token.len();
                    continue 'outer;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Whether [`redact`] would change `text`: it holds a registered secret or
/// a token by its shape. The same answer as `redact(text) != text`, without
/// building the masked text (megabytes are read through in one pass per
/// shape and per registered secret).
pub fn holds_secret(text: &str) -> bool {
    if contains_registered_secret(text) {
        return true;
    }
    SHAPES.iter().any(|(prefix, min)| {
        let mut from = 0;
        while let Some(found) = text[from..].find(prefix) {
            let start = from + found;
            let boundary = !text[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            let token = text[start + prefix.len()..]
                .chars()
                .take_while(|c| token_char(*c))
                .take(*min)
                .count();
            if boundary && token >= *min {
                return true;
            }
            // Prefixes are ASCII: the next byte starts a character.
            from = start + 1;
        }
        false
    })
}

/// Whether a file's `bytes` hold a secret [`redact`] would mask, however
/// the file is dressed: read as text whatever else is in it (escape
/// codes, bytes that are no UTF-8, a signature in front, the NULs between
/// a process's arguments), as UTF-16 when it starts with a byte-order
/// mark, and with its NUL bytes left out (UTF-16 without a mark). What
/// goes out of the machine as a file is checked with this; a picture or
/// an archive has no such text in it.
pub fn bytes_hold_secret(bytes: &[u8]) -> bool {
    if holds_secret(&String::from_utf8_lossy(bytes)) {
        return true;
    }
    let units = |big_endian: bool| -> String {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                if big_endian {
                    u16::from_be_bytes(*pair)
                } else {
                    u16::from_le_bytes(*pair)
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    let marked = match bytes {
        [0xFF, 0xFE, ..] => Some(units(false)),
        [0xFE, 0xFF, ..] => Some(units(true)),
        _ => None,
    };
    if marked.is_some_and(|text| holds_secret(&text)) {
        return true;
    }
    if bytes.contains(&0) {
        let dense: Vec<u8> = bytes.iter().copied().filter(|b| *b != 0).collect();
        return holds_secret(&String::from_utf8_lossy(&dense));
    }
    false
}

/// Text longer than this is let through even when its end could still be
/// the start of a secret: a stream is never held back without bound.
const MAX_HOLD_BYTES: usize = 16 * 1024;

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '=')
}

/// How much of `text` (a stream's text so far) [`redact`] may clean and
/// send now: everything but an ending that could still grow into a secret —
/// a word that is (or may become) a token shape (`sk-abc…`, `gh`), a shape's
/// prefix and its value (`Bearer abc`, `Authorization:`), or the start of a
/// registered literal. Ordinary words go out as they come.
pub fn stream_split(text: &str) -> usize {
    let run_start = text.trim_end_matches(token_char).len();
    let run = &text[run_start..];
    let mut cut = text.len();
    let shape_like = !run.is_empty()
        && SHAPES.iter().any(|(prefix, _)| {
            let word = prefix.trim_end_matches(|c: char| !token_char(c));
            run.starts_with(word) || word.starts_with(run)
        });
    if shape_like {
        cut = run_start;
    }
    // A shape's prefix that takes a value (`Bearer `, `Authorization: `), or
    // the start of one, right before the last word: held with it.
    let mut end = run_start;
    loop {
        let head = &text[..end];
        let found = SHAPES.iter().find_map(|(prefix, _)| {
            (1..=prefix.len()).rev().find(|&k| {
                prefix.is_char_boundary(k)
                    && prefix[..k].ends_with(|c: char| !token_char(c))
                    && head.ends_with(&prefix[..k])
            })
        });
        match found {
            // `Authorization: Bearer x`: the next round finds the one
            // before it.
            Some(k) => {
                end -= k;
                cut = cut.min(end);
            }
            None => break,
        }
    }
    // A registered literal that starts before the cut and goes on after it.
    if HAS_LITERALS.load(Ordering::Acquire) {
        let list = LITERALS.read().unwrap_or_else(|e| e.into_inner());
        let mut start = cut;
        for literal in list.iter() {
            let value = literal.value.as_str();
            let from = cut.saturating_sub(value.len().saturating_sub(1));
            for s in from..cut {
                if text.is_char_boundary(s) && value.starts_with(&text[s..cut]) {
                    start = start.min(s);
                    break;
                }
            }
        }
        cut = start;
    }
    if cut == 0 && text.len() > MAX_HOLD_BYTES {
        return text.len();
    }
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    cut
}

/// [`redact`] for text that arrives in pieces (a streamed reply): a secret
/// split across two pieces is still masked. [`StreamRedactor::push`] returns
/// what may be sent now and holds back an ending that could still be the
/// start of one; [`StreamRedactor::finish`] returns the rest.
#[derive(Default)]
pub struct StreamRedactor {
    pending: String,
}

impl StreamRedactor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add `piece`; the redacted text that may be sent now (maybe empty).
    pub fn push(&mut self, piece: &str) -> String {
        self.pending.push_str(piece);
        let cut = stream_split(&self.pending);
        if cut == 0 {
            return String::new();
        }
        let ready: String = self.pending.drain(..cut).collect();
        redact(&ready)
    }

    /// The rest, redacted: the stream ended.
    pub fn finish(&mut self) -> String {
        let rest = std::mem::take(&mut self.pending);
        redact(&rest)
    }
}

impl Drop for StreamRedactor {
    fn drop(&mut self) {
        self.pending.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_split_across_stream_pieces_is_still_masked() {
        register_secret("streamed-literal-secret-0042");
        let key = "sk-abcdefghijklmnopqrstuvwxyz012345";
        for size in [1usize, 2, 3, 5, 7, 11] {
            let text = format!(
                "key {key} and the password streamed-literal-secret-0042, \
                 then Authorization: Bearer abcdefghijklmnop1234 done"
            );
            let chars: Vec<char> = text.chars().collect();
            let mut redactor = StreamRedactor::new();
            let mut out = String::new();
            for piece in chars.chunks(size) {
                out.push_str(&redactor.push(&piece.iter().collect::<String>()));
            }
            out.push_str(&redactor.finish());
            assert!(!out.contains("abcdefghijklmnopqrstuvwxyz"), "{size}: {out}");
            assert!(!out.contains("streamed-literal-secret"), "{size}: {out}");
            assert!(!out.contains("abcdefghijklmnop1234"), "{size}: {out}");
            assert!(out.starts_with("key sk-<redacted:"), "{size}: {out}");
            assert!(out.ends_with(" done"), "{size}: {out}");
        }
        // Ordinary words go out as they come; only what may still become a
        // secret waits.
        // (Other tests register literals too, so only what is certain is
        // checked piece by piece.)
        let mut redactor = StreamRedactor::new();
        let mut out = redactor.push("Hello wor");
        assert_eq!(out, "Hello wor");
        let piece = redactor.push("ld.....");
        assert_eq!(piece, "ld.....");
        out.push_str(&piece);
        let piece = redactor.push(" use sk");
        assert!(
            piece.starts_with(" use") && !piece.contains("sk"),
            "{piece}"
        );
        out.push_str(&piece);
        let piece = redactor.push("ip it, Bear");
        assert!(
            piece.contains("skip it,") && !piece.contains("Bear"),
            "{piece}"
        );
        out.push_str(&piece);
        for piece in ["er ", "token"] {
            let piece = redactor.push(piece);
            assert!(!piece.contains("Bearer"), "{piece}");
            out.push_str(&piece);
        }
        out.push_str(&redactor.push(" end"));
        out.push_str(&redactor.finish());
        assert_eq!(out, "Hello world..... use skip it, Bearer token end");
    }

    #[test]
    fn debug_never_prints_the_value() {
        let secret = Secret::new("sk-live-abcdef123456");
        assert_eq!(format!("{secret:?}"), "Secret(***)");
        assert!(!format!("{secret:?}").contains("abcdef"));
    }

    #[test]
    fn expose_is_the_only_way_out() {
        let secret = Secret::new("hunter2");
        assert_eq!(secret.expose(), "hunter2");
    }

    #[test]
    fn redacts_common_key_shapes() {
        let body = r#"{"error":"invalid key sk-live-abcdef123456","auth":"Bearer abc.def.ghi"}"#;
        let clean = redact(body);
        assert!(!clean.contains("sk-live-abcdef123456"), "{clean}");
        assert!(!clean.contains("abc.def.ghi"), "{clean}");
        assert!(clean.contains("<redacted"), "{clean}");
        // Still valid-ish JSON, because the parser may still want it.
        assert!(clean.starts_with('{'));
    }

    #[test]
    fn redacts_aws_and_github_tokens() {
        let text = "AKIAIOSFODNN7EXAMPLE ghp_abcdefghijklmnop";
        let clean = redact(text);
        assert!(!clean.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(!clean.contains("ghp_abcdefghijklmnop"));
    }

    #[test]
    fn redacts_every_slack_token_shape() {
        // The samples are split so code scanners don't take the fake for a real token.
        for token in [
            concat!("xox", "b-1111111111-2222222222-AbCdEfGhIjKl"),
            concat!("xox", "p-1111111111-2222222222-3333-abcdef0123"),
            concat!("xox", "a-2-1111111111-2222222222-abcdef0123"),
            concat!("xox", "e-1-My0xLTI1NjQ0MzQ0LTQ5NzM0"),
            concat!("xox", "e.xox", "p-1-Mi0yLTExMTExMTExLTIyMjIy"),
            concat!("xap", "p-1-A0123ABCDEF-4444444444-abcdef0123456789"),
        ] {
            let clean = redact(&format!("token: {token} end"));
            assert!(
                !clean.contains(&token[token.len() - 10..]),
                "{token}: {clean}"
            );
            assert!(clean.ends_with(" end"), "{clean}");
            assert!(looks_like_secret(token).is_some(), "{token}");
        }
        // Too short to be a token.
        assert_eq!(looks_like_secret("xapp-1"), None);
    }

    #[test]
    fn token_boundaries_prevent_false_positives() {
        for text in ["disk-usage-reporter", "task-runner", "risk-free"] {
            assert_eq!(redact(text), text, "{text} was masked");
            assert_eq!(looks_like_secret(text), None);
        }
    }

    #[test]
    fn leaves_ordinary_text_alone() {
        let text = "tool failed: path outside workspace";
        assert_eq!(redact(text), text);
    }

    #[test]
    fn registered_literals_are_masked_everywhere() {
        let password = "Qu0kka\"Pa55-unique-a1";
        register_secret(password);
        let page = format!("You typed: {password} (twice: {password})");
        let clean = redact(&page);
        assert!(!clean.contains(password), "{clean}");
        assert_eq!(clean.matches(LITERAL_MARKER).count(), 2, "{clean}");
        // The JSON-escaped form a `js` read returns is masked as well.
        let json = serde_json::to_string(password).unwrap();
        let clean = redact(&json);
        assert!(!clean.contains("Qu0kka"), "{clean}");
        assert!(looks_like_secret(&page).is_some());
        assert!(contains_registered_secret(&page));
        // Token shapes still apply after literal masking.
        let mixed = format!("{password} sk-live-abcdef1234567890");
        let clean = redact(&mixed);
        assert!(!clean.contains("abcdef1234567890") && !clean.contains("Qu0kka"));
    }

    #[test]
    fn collapsed_whitespace_does_not_unmask_a_secret() {
        register_secret("  spaced   out\tpass  ");
        let clean = redact("page text: spaced out pass (summary)");
        assert!(!clean.contains("spaced out pass"), "{clean}");
    }

    #[test]
    fn short_literals_are_not_registered() {
        register_secret("ab1");
        assert_eq!(redact("ab1 cab12"), "ab1 cab12");
    }

    #[test]
    fn a_longer_secret_containing_a_shorter_one_is_masked_whole() {
        register_secret("wombat-77");
        register_secret("wombat-77-extended");
        let clean = redact("x wombat-77-extended y wombat-77 z");
        assert_eq!(clean, format!("x {LITERAL_MARKER} y {LITERAL_MARKER} z"));
    }

    #[test]
    fn registration_is_thread_safe() {
        let handles: Vec<_> = (0..8)
            .map(|i| {
                std::thread::spawn(move || {
                    let value = format!("thread-secret-{i}-zz");
                    register_secret(&value);
                    let clean = redact(&format!("[{value}]"));
                    assert!(!clean.contains(&value), "{clean}");
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn holds_secret_says_what_redact_would_change() {
        register_secret("holds-secret-literal-7c1e");
        let texts = [
            "",
            "nothing to see",
            "a task-runner and disk-usage, sk-short, AKIA, Bearer x",
            "sk-abcdefghijklmnopqrstuvwxyz012345",
            "key=sk-abcdefghijklmnopqrstuvwxyz012345;rm -rf x",
            "risk-abcdefghijklmnopqrstuvwxyz012345",
            "a_sk-abcdefghijklmnopqrstuvwxyz012345",
            "sk-sk-sk-abcdefghijklmnop",
            "ghp_0123456789abcdefghij and more",
            "github_pat_0123456789abcdefghijklmn",
            concat!("xox", "b-0123456789-abcdefghij"),
            "AKIA0123456789ABCDEF",
            "AKIA0123456789ABCDE",
            "Authorization: Bearer abcdefghijklmnop",
            "Bearer short",
            "Bearer abcdefgh",
            "the password is holds-secret-literal-7c1e.",
            "é sk-abcdefghijklmnopqrstuvwxyz012345 é",
            "ésk-abcdefghijklmnopqrstuvwxyz012345",
            "\u{1b}[32msk-abcdefghijklmnopqrstuvwxyz012345\u{1b}[0m",
            "glpat-abcdefghijklmnop.qr=",
            concat!("xap", "p-1-A0-b"),
        ];
        for text in texts {
            assert_eq!(holds_secret(text), redact(text) != text, "{text:?}");
        }
        assert!(holds_secret("sk-abcdefghijklmnopqrstuvwxyz012345"));
        assert!(!holds_secret("a task-runner"));
    }

    #[test]
    fn a_secret_is_found_in_bytes_that_are_not_clean_text() {
        const KEY: &str = "sk-abcdefghijklmnopqrstuvwxyz012345";
        let with = |before: &[u8], after: &[u8]| -> Vec<u8> {
            [before, b"token=", KEY.as_bytes(), after].concat()
        };
        let utf16 = |text: &str, big_endian: bool, mark: bool| -> Vec<u8> {
            let mut out = Vec::new();
            if mark {
                out.extend(if big_endian {
                    [0xFE, 0xFF]
                } else {
                    [0xFF, 0xFE]
                });
            }
            for unit in text.encode_utf16() {
                out.extend(if big_endian {
                    unit.to_be_bytes()
                } else {
                    unit.to_le_bytes()
                });
            }
            out
        };
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("plain", with(b"", b"\n")),
            ("escape codes", with(b"\x1b[32mok\x1b[0m ", b"\x1b[0m\n")),
            ("a Latin-1 byte", with(b"caf\xe9 ", b"\n")),
            ("a form feed", with(b"page\x0c", b"\x0c")),
            ("a NUL", with(b"text\0", b"\0more")),
            ("a PDF signature", with(b"%PDF-1.7\n", b"\n%%EOF\n")),
            ("a GIF signature", with(b"GIF89a\x01\x00\x01\x00", b"\x00;")),
            (
                "a PNG signature",
                with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", b"\xff\xfe"),
            ),
            (
                "a command line",
                b"/usr/bin/server\0--token=sk-abcdefghijklmnopqrstuvwxyz012345\0--port\08080\0"
                    .to_vec(),
            ),
            ("UTF-16 LE", utf16(&format!("token={KEY}\n"), false, true)),
            ("UTF-16 BE", utf16(&format!("token={KEY}\n"), true, true)),
            (
                "UTF-16 LE, no mark",
                utf16(&format!("token={KEY}\n"), false, false),
            ),
            (
                "UTF-16 BE, no mark",
                utf16(&format!("token={KEY}\n"), true, false),
            ),
            (
                "UTF-16 with other letters",
                utf16(&format!("clé={KEY} ☃\n"), false, true),
            ),
        ];
        for (what, bytes) in &cases {
            assert!(bytes_hold_secret(bytes), "{what}");
        }
        // A registered secret, in any of those.
        register_secret("bytes-secret-literal-51d0");
        assert!(bytes_hold_secret(
            b"\x00\x01\xffbytes-secret-literal-51d0\xfe"
        ));
        assert!(bytes_hold_secret(&utf16(
            "pw: bytes-secret-literal-51d0",
            false,
            true
        )));
        assert!(bytes_hold_secret(&utf16(
            "pw: bytes-secret-literal-51d0",
            true,
            false
        )));

        // Nothing of the kind: text, UTF-16 text, bytes.
        for (what, bytes) in [
            ("text", b"a task-runner and a disk-usage report\n".to_vec()),
            ("empty", Vec::new()),
            (
                "UTF-16",
                utf16("an ordinary note about risk-taking\n", false, true),
            ),
            ("a lone mark", vec![0xFF, 0xFE]),
            ("an odd length", vec![0xFE, 0xFF, 0x00]),
            ("bytes", (0..=255u8).cycle().take(4096).collect()),
            ("sk- with too little after it", b"\0sk-abc\0\xff".to_vec()),
        ] {
            assert!(!bytes_hold_secret(&bytes), "{what}");
        }
    }
}
