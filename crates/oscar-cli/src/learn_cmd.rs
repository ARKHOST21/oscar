//! `/learn <url|path|text>` in the terminal chats, `!learn` in chat
//! gateways and `oscar learn` on the command line: a source becomes a
//! skill (see `oscar_learn::learn`).
//!
//! The first word is the source when it is a URL or a path that exists;
//! the rest says what you want from it. Anything else is taken as the text
//! to learn from. A URL is fetched like `web_fetch` (public addresses
//! only, the website blocklist applies); a folder is read file by file
//! (text, docs and code; hidden folders, `target` and `node_modules`
//! left out), within the caps of `oscar_learn::learn`.
//!
//! Where the request comes from matters: from a chat gateway only paths
//! inside the workspace are read (never Oscar's home or credential files);
//! on the terminal any readable path but credential files.
//!
//! The result is the skill itself, written through `skill_manage` and in
//! the skill ledger (`skill_review_apply = direct`, the default), or a
//! proposal (`accept` / `reject`) with `skill_review_apply = propose` or
//! when `skill_manage` refuses the write.

use crate::Cfg;
use oscar_core::Provider;
use oscar_learn::learn::{MAX_MATERIAL_CHARS, Part};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Who asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// The terminal chats and `oscar learn`.
    Terminal,
    /// A chat gateway: paths only inside the workspace.
    Chat,
}

/// What a learn request came to.
pub struct Outcome {
    pub text: String,
    pub usage: oscar_core::Usage,
}

/// Files read from a folder at most, and bytes of one file.
const MAX_FILES: usize = 400;
const MAX_FILE_BYTES: u64 = 512 * 1024;

const TEXT_EXTENSIONS: &[&str] = &[
    "md", "markdown", "txt", "rst", "adoc", "org", "html", "htm", "tex", "rs", "py", "js", "ts",
    "tsx", "jsx", "go", "java", "kt", "c", "h", "cc", "cpp", "hpp", "rb", "sh", "lua", "toml",
    "yaml", "yml", "json", "sql", "swift", "cs", "php", "ex", "exs", "zig",
];

fn resolve(cfg: &Cfg, word: &str) -> Option<PathBuf> {
    let path = match word.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None if Path::new(word).is_absolute() => PathBuf::from(word),
        None => cfg.workspace.join(word),
    };
    path.exists().then_some(path)
}

/// Why `path` may not be read for `place`, if it may not.
fn refused(cfg: &Cfg, path: &Path, place: Place) -> Option<String> {
    let real = path.canonicalize().ok()?;
    if let Some(why) = oscar_approval::PathGuard::process_default().read_block(&real) {
        return Some(why);
    }
    let home = cfg.home.canonicalize().unwrap_or_else(|_| cfg.home.clone());
    if real.starts_with(&home) {
        return Some(format!(
            "{} is inside Oscar's home; copy what you want to learn from elsewhere",
            path.display()
        ));
    }
    if place == Place::Chat {
        let workspace = cfg
            .workspace
            .canonicalize()
            .unwrap_or_else(|_| cfg.workspace.clone());
        if !real.starts_with(&workspace) {
            return Some(format!(
                "from a chat only files inside the workspace ({}) are read",
                cfg.workspace.display()
            ));
        }
    }
    None
}

fn read_text(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.iter().take(4096).any(|b| *b == 0) {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).to_string())
}

/// The text of one file: a document (PDF, Word, …) extracted, else text.
fn read_file(path: &Path) -> Result<String, String> {
    let name = path.to_string_lossy();
    if let Some(kind) = oscar_tools::documents::DocKind::from_name(&name) {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        return oscar_tools::documents::extract(kind, &bytes)
            .map_err(|e| format!("{}: {e}", path.display()));
    }
    read_text(path).ok_or_else(|| {
        format!(
            "{} is not a text file Oscar can read (or larger than {} KiB)",
            path.display(),
            MAX_FILE_BYTES / 1024
        )
    })
}

/// The text files of a folder, in name order, within the caps.
fn read_folder(cfg: &Cfg, dir: &Path, place: Place) -> (Vec<Part>, Vec<String>) {
    let mut parts = Vec::new();
    let mut notes = Vec::new();
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || matches!(name.as_str(), "target" | "node_modules") {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    files.sort();
    let mut total = 0usize;
    let mut skipped = 0usize;
    for path in files {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let document =
            oscar_tools::documents::DocKind::from_name(&path.to_string_lossy()).is_some();
        if !TEXT_EXTENSIONS.contains(&ext.as_str()) && !document {
            continue;
        }
        if parts.len() >= MAX_FILES || total >= MAX_MATERIAL_CHARS {
            skipped += 1;
            continue;
        }
        if refused(cfg, &path, place).is_some() {
            skipped += 1;
            continue;
        }
        let Ok(text) = read_file(&path) else {
            skipped += 1;
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        total += text.chars().count();
        let label = path
            .strip_prefix(dir)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| path.display().to_string());
        parts.push(Part { label, text });
    }
    if skipped > 0 {
        notes.push(format!(
            "{skipped} file(s) of the folder were left out (unreadable, refused, or past the cap \
             of {MAX_FILES} files / {MAX_MATERIAL_CHARS} characters)"
        ));
    }
    (parts, notes)
}

/// The material, a label for it, what the user wants from it, and notes.
async fn gather(
    cfg: &Cfg,
    input: &str,
    place: Place,
) -> Result<(Vec<Part>, String, String, Vec<String>), String> {
    let input = input.trim();
    let (first, rest) = input
        .split_once(char::is_whitespace)
        .map(|(f, r)| (f, r.trim()))
        .unwrap_or((input, ""));
    if first.starts_with("https://") || first.starts_with("http://") {
        use oscar_core::Tool;
        let fetched = oscar_tools::WebFetch::new()
            .run(
                serde_json::json!({ "url": first }),
                &oscar_core::ToolContext::new(cfg.workspace.clone()),
            )
            .await
            .map_err(|e| e.to_string())?;
        if fetched.is_error {
            return Err(format!("{first}: {}", fetched.content));
        }
        return Ok((
            vec![Part {
                label: first.to_string(),
                text: fetched.content,
            }],
            first.to_string(),
            rest.to_string(),
            Vec::new(),
        ));
    }
    if let Some(path) = resolve(cfg, first) {
        if let Some(why) = refused(cfg, &path, place) {
            return Err(why);
        }
        let label = path.display().to_string();
        if path.is_dir() {
            // Reading (and extracting documents) blocks: off the runtime.
            let (owned, dir) = (cfg.clone(), path.clone());
            let (parts, notes) =
                tokio::task::spawn_blocking(move || read_folder(&owned, &dir, place))
                    .await
                    .map_err(|e| e.to_string())?;
            if parts.is_empty() {
                return Err(format!(
                    "{label} has no text files Oscar reads (docs, notes, code)"
                ));
            }
            return Ok((parts, label, rest.to_string(), notes));
        }
        let file = path.clone();
        let text = tokio::task::spawn_blocking(move || read_file(&file))
            .await
            .map_err(|e| e.to_string())??;
        return Ok((
            vec![Part {
                label: label.clone(),
                text,
            }],
            label,
            rest.to_string(),
            Vec::new(),
        ));
    }
    Ok((
        vec![Part {
            label: "text".into(),
            text: input.to_string(),
        }],
        "the text given".into(),
        String::new(),
        Vec::new(),
    ))
}

/// The skill ledger's note for content learned from a web address
/// (`label`, as [`gather`] names the source); empty for files and text.
/// Secrets in the address (a token in the query) are redacted.
fn web_source_note(label: &str) -> String {
    if label.starts_with("https://") || label.starts_with("http://") {
        format!("content from {}", oscar_core::redact(label))
    } else {
        String::new()
    }
}

/// Learn from `input` and say what came of it. `prefix` is how commands
/// are typed where the answer is shown (`/`, `!`, or `oscar ` for the
/// command line). `apply_now`: accept the proposal at once (`oscar learn
/// --apply`).
pub async fn learn(
    cfg: &Cfg,
    provider: Arc<dyn Provider>,
    model: &str,
    input: &str,
    place: Place,
    prefix: &str,
    apply_now: bool,
) -> Outcome {
    let mut usage = oscar_core::Usage::default();
    let text = match run(
        cfg, provider, model, input, place, prefix, apply_now, &mut usage,
    )
    .await
    {
        Ok(text) => text,
        Err(e) => format!("Nothing learned: {e}"),
    };
    Outcome { text, usage }
}

#[allow(clippy::too_many_arguments)]
async fn run(
    cfg: &Cfg,
    provider: Arc<dyn Provider>,
    model: &str,
    input: &str,
    place: Place,
    prefix: &str,
    apply_now: bool,
    usage: &mut oscar_core::Usage,
) -> Result<String, String> {
    if input.trim().is_empty() {
        return Err(format!(
            "say what to learn from: {prefix}learn <url | path | text> [what you want from it]"
        ));
    }
    let (parts, label, focus, mut notes) = gather(cfg, input, place).await?;
    let library = crate::library(cfg);
    let index = library.index().unwrap_or_default();
    let learned = oscar_learn::learn::run(provider.as_ref(), model, &parts, &focus, &index).await?;
    *usage = learned.usage;
    notes.extend(learned.notes.iter().cloned());
    let proposal = oscar_learn::learn::to_proposal(&learned, &library, &label);
    // Refused when written or accepted alike: said now, not offered.
    if let Some(issue) = proposal.privacy_issue() {
        return Err(format!(
            "the skill it gave {issue}, and skills are shared and synced, so they never carry \
             this machine's names, paths or keys (leave them out of the source, or say what to use \
             instead)"
        ));
    }
    if let Some(issue) = proposal.scan_issue() {
        return Err(format!(
            "the skill it gave was not kept: {issue}, so it could not be accepted"
        ));
    }
    let refs = if proposal.files.is_empty() {
        String::new()
    } else {
        format!(", with {} reference file(s)", proposal.files.len())
    };
    let update = matches!(proposal.kind, oscar_learn::Kind::Patch { .. });
    let what = if update {
        format!("an update to `{}`", proposal.name)
    } else {
        format!("a new skill `{}`", proposal.name)
    };
    let mut out = format!(
        "📚 Learned from {}: {what} ({}){refs}.",
        crate::visible_inline(&label),
        crate::visible_inline(&proposal.description)
    );
    let store = crate::proposals_store(cfg);
    // Written at once unless `skill_review_apply = propose`; what
    // skill_manage refuses (the scan, a locked skill) is proposed. A web
    // page is the user's own choice of source here, so it is written like
    // any other, and the ledger says where the content came from.
    let note = web_source_note(&label);
    // Close to a read-only skill: whether it adds to what Oscar ships is
    // the user's to say, so it is proposed, and the note says why.
    if let Some(other) = &proposal.overlaps {
        notes.push(if apply_now {
            format!("it is close to the read-only skill `{other}`; added as you asked")
        } else {
            format!("it is close to the read-only skill `{other}`, so it waits for your yes")
        });
    }
    let written = proposal.overlaps.is_none()
        && crate::learning::applies_directly(&cfg.home)
        && match crate::learning::apply_directly_noted(
            &cfg.home, &library, &proposal, "learn", &note,
        )
        .await
        {
            Ok(_) => true,
            // The reason on the terminal only: it may name local paths.
            Err(why) => {
                notes.push(match place {
                    Place::Terminal => format!("not written at once, proposed instead: {why}"),
                    Place::Chat => "not written at once (refused), proposed instead".into(),
                });
                false
            }
        };
    if written {
        out.push_str(&format!(
            "\nWritten at once; `oscar skills rollback {}` undoes it.",
            proposal.name
        ));
    } else if apply_now {
        store.save(&proposal)?;
        let path = store.accept(&proposal.id, &library)?;
        out.push_str(&format!("\nApplied: {}", path.display()));
    } else {
        // One proposal waits per skill: one already waiting for this one
        // takes what was learned.
        let name = &proposal.name;
        let (id, lead) = match store.offer(&proposal)? {
            oscar_learn::Offered::New => {
                (proposal.id.clone(), format!("Proposed as {}", proposal.id))
            }
            oscar_learn::Offered::Joined { id, lessons } => {
                let lead = format!(
                    "Added to {id}, the proposal already waiting for `{name}` ({lessons} lessons \
                     now)"
                );
                (id, lead)
            }
            oscar_learn::Offered::Already { id } => {
                let lead = format!(
                    "Nothing new: {id}, the proposal already waiting for `{name}`, says all of it"
                );
                (id, lead)
            }
        };
        out.push_str(&if prefix.starts_with("oscar") {
            format!(
                "\n{lead}: `oscar proposals show {id}` shows it; `oscar proposals accept {id}` or \
                 `oscar proposals reject {id}`."
            )
        } else {
            format!(
                "\n{lead}: {prefix}proposals shows it; {prefix}accept {id} or {prefix}reject {id}."
            )
        });
    }
    for note in notes {
        out.push_str(&format!("\n(note: {})", crate::visible_inline(&note)));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_web_source_is_named_in_the_ledger_note_without_its_secrets() {
        assert_eq!(
            web_source_note("https://docs.example/deploy"),
            "content from https://docs.example/deploy"
        );
        let note = web_source_note("https://docs.example/?token=sk-live-abcdef1234567890");
        assert!(
            note.starts_with("content from https://docs.example/"),
            "{note}"
        );
        assert!(!note.contains("sk-live-abcdef1234567890"), "{note}");
        assert_eq!(web_source_note("/home/me/notes.md"), "");
        assert_eq!(web_source_note("the text given"), "");
    }
}
