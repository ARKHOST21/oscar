//! Pairing: someone who is not on the allowed list writes to the bot in a
//! private chat and gets a short one-time code; an admin approves it
//! (`oscar pairing approve <code>`, or `!pair <code>` from an admin
//! account), and from then on that person counts as allowed on that
//! platform, alongside the configured allow-list.
//!
//! - Off unless `pairing` (or `<platform>_pairing`) is on: nothing changes
//!   for an existing setup.
//! - Codes expire after an hour; a person has at most one, shown again at
//!   most every ten minutes; never more than ten wait at once (beyond that
//!   strangers are told to try later).
//! - Everything lives in `$OSCAR_HOME/pairing.json` (mode 0600). The
//!   gateway reads it on every check, so an approval or a revocation from
//!   the command line applies at once.
//! - Approved people get admin rights only if an admin list names them;
//!   approvals still need an approver.

use crate::chat_cmd::flag;
use crate::connectors::Lookup;
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// How long a code stays valid.
pub(crate) const CODE_TTL_SECS: i64 = 3600;
/// A person writing again sees their code again at most this often.
pub(crate) const RESHOW_SECS: i64 = 600;
/// Codes waiting at once, at most.
pub(crate) const MAX_PENDING: usize = 10;
/// No 0/O, 1/I: easy to read out and type.
const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// The file's name in Oscar's home.
pub(crate) const FILE: &str = "pairing.json";

/// Whether pairing is on for `platform`.
pub(crate) fn enabled(lookup: &Lookup, platform: &str) -> bool {
    let own = format!("{}_PAIRING", platform.to_ascii_uppercase());
    if lookup.get(&own).is_some() {
        return flag(lookup, &own, false);
    }
    flag(lookup, "OSCAR_PAIRING", false)
}

/// A code waiting for an admin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pending {
    pub code: String,
    pub platform: String,
    pub user: String,
    /// The private chat the code was given in (where the welcome goes).
    pub room: String,
    pub created: i64,
    pub expires: i64,
    pub shown: i64,
}

/// Someone an admin approved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Approved {
    pub platform: String,
    pub user: String,
    pub room: Option<String>,
    pub at: i64,
    pub by: String,
    /// The welcome was sent.
    pub notified: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Book {
    pending: Vec<Pending>,
    approved: Vec<Approved>,
}

fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_string()
}

impl Book {
    fn parse(raw: &str) -> Self {
        let v: Value = serde_json::from_str(raw).unwrap_or_default();
        let list = |key: &str| v[key].as_array().cloned().unwrap_or_default();
        Self {
            pending: list("pending")
                .iter()
                .map(|p| Pending {
                    code: text(p, "code"),
                    platform: text(p, "platform"),
                    user: text(p, "user"),
                    room: text(p, "room"),
                    created: p["created"].as_i64().unwrap_or(0),
                    expires: p["expires"].as_i64().unwrap_or(0),
                    shown: p["shown"].as_i64().unwrap_or(0),
                })
                .filter(|p| !p.code.is_empty() && !p.user.is_empty())
                .collect(),
            approved: list("approved")
                .iter()
                .map(|a| Approved {
                    platform: text(a, "platform"),
                    user: text(a, "user"),
                    room: a["room"].as_str().map(str::to_string),
                    at: a["at"].as_i64().unwrap_or(0),
                    by: text(a, "by"),
                    notified: a["notified"].as_bool().unwrap_or(true),
                })
                .filter(|a| !a.user.is_empty() && !a.platform.is_empty())
                .collect(),
        }
    }

    fn render(&self) -> String {
        let pending: Vec<Value> = self
            .pending
            .iter()
            .map(|p| {
                json!({"code": p.code, "platform": p.platform, "user": p.user, "room": p.room,
                       "created": p.created, "expires": p.expires, "shown": p.shown})
            })
            .collect();
        let approved: Vec<Value> = self
            .approved
            .iter()
            .map(|a| {
                json!({"platform": a.platform, "user": a.user, "room": a.room, "at": a.at,
                       "by": a.by, "notified": a.notified})
            })
            .collect();
        serde_json::to_string_pretty(&json!({"pending": pending, "approved": approved}))
            .unwrap_or_default()
            + "\n"
    }

    fn prune(&mut self, now: i64) {
        self.pending.retain(|p| p.expires > now);
    }
}

/// What a stranger's private message gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Request {
    /// A fresh code.
    New(String),
    /// Their code, shown again.
    Again(String),
    /// Shown recently: say nothing (no flood of replies).
    Quiet,
    /// Too many codes wait: try later.
    Busy,
}

/// A fresh code: 8 characters from [`ALPHABET`] (40 random bits).
fn new_code() -> String {
    let hex = &oscar_gateway::chat::new_token('p')[1..];
    let mut n = u64::from_str_radix(hex, 16).unwrap_or(0);
    let mut code = String::with_capacity(8);
    for _ in 0..8 {
        code.push(ALPHABET[(n % 32) as usize] as char);
        n /= 32;
    }
    code
}

/// `ABCD-EFGH` for people.
pub(crate) fn shown(code: &str) -> String {
    if code.len() == 8 {
        format!("{}-{}", &code[..4], &code[4..])
    } else {
        code.to_string()
    }
}

/// A typed code, as stored: upper case, without the dash or spaces.
fn normalize(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// The pairing book in Oscar's home.
pub(crate) struct Pairing {
    path: PathBuf,
    /// The book as last read, by the file's modification time and size.
    cache: Mutex<Option<(std::time::SystemTime, u64, Book)>>,
}

impl Pairing {
    pub fn open(home: &Path) -> Self {
        Self {
            path: home.join(FILE),
            cache: Mutex::new(None),
        }
    }

    fn read(&self) -> Book {
        let Ok(meta) = std::fs::metadata(&self.path) else {
            return Book::default();
        };
        let stamp = (meta.modified().ok(), meta.len());
        if let Ok(cache) = self.cache.lock()
            && let Some((at, len, book)) = cache.as_ref()
            && Some(*at) == stamp.0
            && *len == stamp.1
        {
            return book.clone();
        }
        let book = std::fs::read_to_string(&self.path)
            .map(|raw| Book::parse(&raw))
            .unwrap_or_default();
        if let (Some(at), Ok(mut cache)) = (stamp.0, self.cache.lock()) {
            *cache = Some((at, stamp.1, book.clone()));
        }
        book
    }

    /// Change the book under a lock, so the gateway and the command line
    /// never overwrite each other.
    fn change<T>(&self, f: impl FnOnce(&mut Book) -> T) -> Result<T> {
        let dir = self.path.parent().ok_or_else(|| anyhow!("no home"))?;
        std::fs::create_dir_all(dir)?;
        let lock_path = dir.join(".pairing.lock");
        let lock = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .mode(0o600)
                .open(&lock_path)?
        };
        lock.lock()?;
        let mut book = std::fs::read_to_string(&self.path)
            .map(|raw| Book::parse(&raw))
            .unwrap_or_default();
        let out = f(&mut book);
        crate::config::write_atomic(&self.path, &book.render(), 0o600).map_err(|e| anyhow!(e))?;
        drop(lock);
        Ok(out)
    }

    /// Whether `user` was approved on `platform`.
    pub fn is_approved(&self, platform: &str, user: &str) -> bool {
        self.read()
            .approved
            .iter()
            .any(|a| a.platform == platform && a.user == user)
    }

    /// A stranger wrote privately: their code (new or again), or why not.
    pub fn request(&self, platform: &str, user: &str, room: &str, now: i64) -> Result<Request> {
        self.change(|book| {
            book.prune(now);
            if let Some(p) = book
                .pending
                .iter_mut()
                .find(|p| p.platform == platform && p.user == user)
            {
                if now - p.shown < RESHOW_SECS {
                    return Request::Quiet;
                }
                p.shown = now;
                p.room = room.to_string();
                return Request::Again(p.code.clone());
            }
            if book.pending.len() >= MAX_PENDING {
                return Request::Busy;
            }
            let mut code = new_code();
            while book.pending.iter().any(|p| p.code == code) {
                code = new_code();
            }
            book.pending.push(Pending {
                code: code.clone(),
                platform: platform.to_string(),
                user: user.to_string(),
                room: room.to_string(),
                created: now,
                expires: now + CODE_TTL_SECS,
                shown: now,
            });
            Request::New(code)
        })
    }

    /// Approve a code (on `platform` only, when given): the person it was
    /// given to is allowed from now on.
    pub fn approve(
        &self,
        code: &str,
        platform: Option<&str>,
        by: &str,
        now: i64,
    ) -> Result<Approved> {
        let code = normalize(code);
        self.change(|book| {
            book.prune(now);
            let at = book
                .pending
                .iter()
                .position(|p| p.code == code && platform.is_none_or(|pl| pl == p.platform))
                .ok_or_else(|| {
                    anyhow!(
                        "no pairing code {} is waiting (codes expire after {} minutes)",
                        shown(&code),
                        CODE_TTL_SECS / 60
                    )
                })?;
            let p = book.pending.remove(at);
            book.approved
                .retain(|a| !(a.platform == p.platform && a.user == p.user));
            let approved = Approved {
                platform: p.platform,
                user: p.user,
                room: Some(p.room),
                at: now,
                by: by.to_string(),
                notified: false,
            };
            book.approved.push(approved.clone());
            Ok(approved)
        })?
    }

    /// Refuse a code.
    pub fn deny(&self, code: &str, platform: Option<&str>, now: i64) -> Result<Pending> {
        let code = normalize(code);
        self.change(|book| {
            book.prune(now);
            let at = book
                .pending
                .iter()
                .position(|p| p.code == code && platform.is_none_or(|pl| pl == p.platform))
                .ok_or_else(|| anyhow!("no pairing code {} is waiting", shown(&code)))?;
            Ok(book.pending.remove(at))
        })?
    }

    /// Take back an approval (on `platform`, or every platform); how many.
    pub fn revoke(&self, user: &str, platform: Option<&str>) -> Result<usize> {
        self.change(|book| {
            let before = book.approved.len();
            book.approved
                .retain(|a| !(a.user == user && platform.is_none_or(|p| p == a.platform)));
            before - book.approved.len()
        })
    }

    /// Codes still waiting and people approved.
    pub fn list(&self, now: i64) -> (Vec<Pending>, Vec<Approved>) {
        let mut book = self.read();
        book.prune(now);
        (book.pending, book.approved)
    }

    /// People approved on `platform` who have not been welcomed yet; they
    /// count as welcomed from now on.
    pub fn take_unwelcomed(&self, platform: &str) -> Vec<Approved> {
        if !self
            .read()
            .approved
            .iter()
            .any(|a| a.platform == platform && !a.notified)
        {
            return Vec::new();
        }
        self.change(|book| {
            let mut out = Vec::new();
            for a in book.approved.iter_mut() {
                if a.platform == platform && !a.notified {
                    a.notified = true;
                    out.push(a.clone());
                }
            }
            out
        })
        .unwrap_or_default()
    }

    /// Everyone approved on `platform`.
    pub fn approved_users(&self, platform: &str) -> Vec<String> {
        self.read()
            .approved
            .into_iter()
            .filter(|a| a.platform == platform)
            .map(|a| a.user)
            .collect()
    }
}

/// What a stranger is told with their code.
pub(crate) fn code_message(code: &str, prefix: &str) -> String {
    let code = shown(code);
    format!(
        "Hello! I only talk with people my owner has approved. To ask for access, give them \
         this pairing code: {code} (valid for {} minutes). They can type {prefix}pair {code} \
         in a chat with me, or run `oscar pairing approve {code}`.",
        CODE_TTL_SECS / 60
    )
}

pub(crate) const BUSY_MESSAGE: &str =
    "I can't take new pairing requests right now; please try again later.";

pub(crate) fn welcome(prefix: &str) -> String {
    format!("You're approved: you can talk to me now. {prefix}help lists what I can do.")
}

/// `oscar pairing …`
#[derive(clap::Subcommand, Debug)]
pub(crate) enum PairingCmd {
    /// Codes waiting for approval, and the people approved so far.
    List,
    /// Approve a pairing code: the person who got it may talk to Oscar.
    Approve {
        code: String,
        /// Only a code from this platform (matrix, telegram, discord, slack).
        #[arg(long)]
        platform: Option<String>,
    },
    /// Refuse a pairing code.
    Deny {
        code: String,
        #[arg(long)]
        platform: Option<String>,
    },
    /// Take back an approval (on every platform unless --platform).
    Revoke {
        user: String,
        #[arg(long)]
        platform: Option<String>,
    },
}

fn ago(now: i64, then: i64) -> String {
    let secs = (now - then).max(0);
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => format!("{} days ago", secs / 86_400),
    }
}

/// The waiting codes and approved people, for the command line and `!pair`.
pub(crate) fn listing(pairing: &Pairing, platform: Option<&str>, now: i64) -> String {
    let (pending, approved) = pairing.list(now);
    let mine = |p: &str| platform.is_none_or(|pl| pl == p);
    let pending: Vec<&Pending> = pending.iter().filter(|p| mine(&p.platform)).collect();
    let approved: Vec<&Approved> = approved.iter().filter(|a| mine(&a.platform)).collect();
    let mut out = String::new();
    if pending.is_empty() {
        out.push_str("No pairing codes are waiting.\n");
    } else {
        out.push_str("Waiting for approval:\n");
        for p in &pending {
            out.push_str(&format!(
                "  {}  {} {} (asked {}, expires in {} min)\n",
                shown(&p.code),
                p.platform,
                p.user,
                ago(now, p.created),
                ((p.expires - now).max(0) + 59) / 60
            ));
        }
    }
    if approved.is_empty() {
        out.push_str("Nobody has been approved by pairing.");
    } else {
        out.push_str("Approved by pairing:\n");
        for a in &approved {
            out.push_str(&format!(
                "  {} {} (by {}, {})\n",
                a.platform,
                a.user,
                a.by,
                ago(now, a.at)
            ));
        }
    }
    out.trim_end().to_string()
}

pub(crate) fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub(crate) fn run(home: &Path, cmd: PairingCmd) -> Result<()> {
    let pairing = Pairing::open(home);
    let lookup = Lookup::load(home);
    match cmd {
        PairingCmd::List => {
            println!("{}", listing(&pairing, None, now()));
            let on: Vec<&str> = ["matrix", "telegram", "discord", "slack"]
                .into_iter()
                .filter(|p| enabled(&lookup, p))
                .collect();
            if on.is_empty() {
                println!(
                    "Pairing is off on every platform (pairing = \"on\", or <platform>_pairing, \
                     turns it on)."
                );
            } else {
                println!("Pairing is on for {}.", on.join(", "));
            }
        }
        PairingCmd::Approve { code, platform } => {
            let a = pairing.approve(&code, platform.as_deref(), "the command line", now())?;
            println!(
                "Approved {} on {}: they may talk to Oscar now (a running gateway welcomes them \
                 within a few seconds).",
                a.user, a.platform
            );
        }
        PairingCmd::Deny { code, platform } => {
            let p = pairing.deny(&code, platform.as_deref(), now())?;
            println!("Refused the code of {} on {}.", p.user, p.platform);
        }
        PairingCmd::Revoke { user, platform } => {
            match pairing.revoke(&user, platform.as_deref())? {
                0 => anyhow::bail!("{user} was not approved by pairing"),
                n => println!("Took back {n} approval(s) of {user}."),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(tag: &str) -> oscar_testkit::TempDir {
        oscar_testkit::TempDir::new(&format!("pairing-{tag}"))
    }

    #[test]
    fn a_code_is_given_once_shown_again_rarely_and_approved_once() {
        let dir = home("flow");
        let p = Pairing::open(&dir);
        let t = 1_000_000;
        let Request::New(code) = p.request("telegram", "6", "6", t).unwrap() else {
            panic!("a fresh code")
        };
        assert_eq!(code.len(), 8);
        assert!(code.bytes().all(|b| ALPHABET.contains(&b)), "{code}");
        assert_eq!(
            p.request("telegram", "6", "6", t + 5).unwrap(),
            Request::Quiet
        );
        assert_eq!(
            p.request("telegram", "6", "6", t + RESHOW_SECS).unwrap(),
            Request::Again(code.clone())
        );
        assert!(!p.is_approved("telegram", "6"));
        // Typed by a person: lower case, with the dash.
        let typed = shown(&code).to_ascii_lowercase();
        assert!(
            p.approve(&typed, Some("discord"), "admin", t + 10).is_err(),
            "other platform"
        );
        let a = p.approve(&typed, None, "admin", t + 10).unwrap();
        assert_eq!((a.platform.as_str(), a.user.as_str()), ("telegram", "6"));
        assert!(p.is_approved("telegram", "6"));
        assert!(!p.is_approved("discord", "6"), "per platform");
        assert!(
            p.approve(&code, None, "admin", t + 11).is_err(),
            "one time only"
        );
        // The welcome goes out once.
        assert_eq!(p.take_unwelcomed("telegram").len(), 1);
        assert!(p.take_unwelcomed("telegram").is_empty());
        assert_eq!(p.revoke("6", None).unwrap(), 1);
        assert!(!p.is_approved("telegram", "6"));
        // The file is the owner's alone.
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codes_expire_and_never_more_than_the_limit_wait() {
        let dir = home("limits");
        let p = Pairing::open(&dir);
        let t = 2_000_000;
        for user in 0..MAX_PENDING {
            assert!(matches!(
                p.request("discord", &user.to_string(), "dm", t).unwrap(),
                Request::New(_)
            ));
        }
        assert_eq!(
            p.request("discord", "late", "dm", t).unwrap(),
            Request::Busy
        );
        // An hour later every code has expired: room again, and old codes
        // no longer approve anything.
        let (pending, _) = p.list(t);
        let old = pending[0].code.clone();
        let later = t + CODE_TTL_SECS + 1;
        assert!(matches!(
            p.request("discord", "late", "dm", later).unwrap(),
            Request::New(_)
        ));
        assert!(p.approve(&old, None, "admin", later).is_err());
        let (pending, _) = p.list(later);
        assert_eq!(pending.len(), 1);
        let denied = p.deny(&pending[0].code, None, later).unwrap();
        assert_eq!(denied.user, "late");
        assert!(listing(&p, None, later).contains("No pairing codes are waiting"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_file_counts_as_empty() {
        assert_eq!(Book::parse("not json"), Book::default());
        let book =
            Book::parse(r#"{"approved":[{"platform":"matrix","user":"@a:x","at":1,"by":"cli"}]}"#);
        assert_eq!(book.approved.len(), 1);
        assert!(
            book.approved[0].notified,
            "old entries are not welcomed again"
        );
        assert_eq!(Book::parse(&book.render()), book);
    }
}
