//! Text out of documents: PDF, Word (DOCX), PowerPoint (PPTX), Excel (XLSX)
//! and OpenDocument (ODT, ODP, ODS) files, in pure Rust.
//!
//! Used by `web_fetch` and `read_file`. Documents come from untrusted places,
//! so every read is bounded (the size of each XML part, the number of slides
//! and sheets, the characters returned) and the parsing can run in a process
//! of its own ([`Subprocess`]): a malformed file then costs one failed
//! extraction, never the Oscar process (release builds abort on a panic).
//! The CLI installs that as the [`default_extractor`]; library users and
//! tests get [`InProcess`].

use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Largest document accepted.
pub const MAX_DOCUMENT_BYTES: usize = 32 * 1024 * 1024;
/// Largest XML part read from inside a zip-based document.
const MAX_PART_BYTES: u64 = 24 * 1024 * 1024;
/// Characters returned at most (callers usually cut further).
pub const MAX_TEXT_CHARS: usize = 400_000;
const MAX_SLIDES: usize = 500;
const MAX_SHEETS: usize = 50;
const MAX_PDF_PAGES: usize = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocKind {
    Pdf,
    Docx,
    Pptx,
    Xlsx,
    Odt,
    Odp,
    Ods,
}

impl DocKind {
    pub fn name(self) -> &'static str {
        match self {
            DocKind::Pdf => "pdf",
            DocKind::Docx => "docx",
            DocKind::Pptx => "pptx",
            DocKind::Xlsx => "xlsx",
            DocKind::Odt => "odt",
            DocKind::Odp => "odp",
            DocKind::Ods => "ods",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "pdf" => DocKind::Pdf,
            "docx" => DocKind::Docx,
            "pptx" => DocKind::Pptx,
            "xlsx" => DocKind::Xlsx,
            "odt" => DocKind::Odt,
            "odp" => DocKind::Odp,
            "ods" => DocKind::Ods,
            _ => return None,
        })
    }

    /// From a MIME type (`Content-Type`, parameters ignored).
    pub fn from_mime(mime: &str) -> Option<Self> {
        let mime = mime
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        Some(match mime.as_str() {
            "application/pdf" | "application/x-pdf" => DocKind::Pdf,
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
                DocKind::Docx
            }
            "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
                DocKind::Pptx
            }
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => DocKind::Xlsx,
            "application/vnd.oasis.opendocument.text" => DocKind::Odt,
            "application/vnd.oasis.opendocument.presentation" => DocKind::Odp,
            "application/vnd.oasis.opendocument.spreadsheet" => DocKind::Ods,
            _ => return None,
        })
    }

    /// From a file name or URL path ending.
    pub fn from_name(name: &str) -> Option<Self> {
        let path = name.split(['?', '#']).next().unwrap_or("");
        let ext = path.rsplit_once('.')?.1;
        if ext.contains('/') {
            return None;
        }
        Self::parse(ext)
    }

    /// What a body is: by its MIME type, then its name, confirmed by its
    /// first bytes (a PDF starts with `%PDF-`, the rest are zip files).
    pub fn detect(mime: &str, name: &str, bytes: &[u8]) -> Option<Self> {
        let pdf = bytes.starts_with(b"%PDF-");
        let zip = bytes.starts_with(b"PK\x03\x04");
        let claimed = Self::from_mime(mime).or_else(|| Self::from_name(name));
        match claimed {
            Some(DocKind::Pdf) if pdf => Some(DocKind::Pdf),
            Some(kind) if kind != DocKind::Pdf && zip => Some(kind),
            // A PDF served as octet-stream or with a wrong name.
            _ if pdf => Some(DocKind::Pdf),
            _ => None,
        }
    }
}

/// Extract the text of a document (blocking; call from a worker thread).
pub fn extract(kind: DocKind, bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > MAX_DOCUMENT_BYTES {
        return Err(format!(
            "the document is {} bytes; the cap is {} MiB",
            bytes.len(),
            MAX_DOCUMENT_BYTES / 1024 / 1024
        ));
    }
    let text = match kind {
        DocKind::Pdf => pdf_text(bytes)?,
        DocKind::Docx => docx_text(bytes)?,
        DocKind::Pptx => pptx_text(bytes)?,
        DocKind::Xlsx => xlsx_text(bytes)?,
        DocKind::Odt | DocKind::Odp | DocKind::Ods => odf_text(bytes)?,
    };
    Ok(tidy(&text))
}

/// Collapse runs of blank lines and trailing spaces; cap the length.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_TEXT_CHARS));
    let mut blank = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
        if out.len() > MAX_TEXT_CHARS * 4 {
            break;
        }
    }
    let out = out.trim().to_string();
    if out.chars().count() > MAX_TEXT_CHARS {
        let cut: String = out.chars().take(MAX_TEXT_CHARS).collect();
        return format!("{cut}\n… [document text cut at {MAX_TEXT_CHARS} characters]");
    }
    out
}

fn pdf_text(bytes: &[u8]) -> Result<String, String> {
    let doc = lopdf::Document::load_mem(bytes).map_err(|e| format!("not a readable PDF: {e}"))?;
    if doc.is_encrypted() {
        return Err("the PDF is encrypted".into());
    }
    let pages: Vec<u32> = doc.get_pages().keys().copied().collect();
    if pages.is_empty() {
        return Err("the PDF has no pages".into());
    }
    let mut out = String::new();
    let total = pages.len();
    let mut any_text = false;
    for (i, page) in pages.iter().take(MAX_PDF_PAGES).enumerate() {
        // Page by page, so one bad page does not lose the rest.
        let text = doc
            .extract_text_with_limit(&[*page], MAX_PART_BYTES as usize)
            .unwrap_or_default();
        any_text |= !text.trim().is_empty();
        if total > 1 {
            out.push_str(&format!("\n--- page {} ---\n", i + 1));
        }
        out.push_str(text.trim_end());
        out.push('\n');
        if out.len() > MAX_TEXT_CHARS * 4 {
            out.push_str("\n… [stopped: the text is too long]\n");
            break;
        }
    }
    if total > MAX_PDF_PAGES {
        out.push_str(&format!(
            "\n… [only the first {MAX_PDF_PAGES} of {total} pages]\n"
        ));
    }
    if !any_text {
        return Err(
            "the PDF has no extractable text (it may be scanned: render a page to PNG with pdftoppm and look at it with vision_analyze if that is offered, or OCR it)"
                .into(),
        );
    }
    Ok(out)
}

type Archive<'a> = zip::ZipArchive<std::io::Cursor<&'a [u8]>>;

fn open_zip(bytes: &[u8]) -> Result<Archive<'_>, String> {
    zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("not a readable document: {e}"))
}

/// One part of a zip-based document, bounded.
fn part(archive: &mut Archive<'_>, name: &str) -> Result<Option<String>, String> {
    let file = match archive.by_name(name) {
        Ok(f) => f,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(format!("{name}: {e}")),
    };
    let mut buf = Vec::new();
    file.take(MAX_PART_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("{name}: {e}"))?;
    if buf.len() as u64 > MAX_PART_BYTES {
        return Err(format!(
            "{name} is larger than {} MiB uncompressed",
            MAX_PART_BYTES / 1024 / 1024
        ));
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

/// Names of parts matching `prefix<number>.xml`, in numeric order.
fn numbered(archive: &Archive<'_>, prefix: &str) -> Vec<String> {
    let mut found: Vec<(u32, String)> = archive
        .file_names()
        .filter_map(|n| n.ok())
        .filter_map(|n| {
            let number = n.strip_prefix(prefix)?.strip_suffix(".xml")?.parse().ok()?;
            Some((number, n.into_owned()))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, n)| n).collect()
}

/// How an element affects the text: where line breaks and tabs go.
#[derive(Clone, Copy)]
enum Mark {
    /// Text inside it is kept.
    Text,
    /// A line break after it ends.
    Block,
    /// A tab after it ends (a table cell).
    Cell,
    /// A line break where it stands (`<w:br/>`).
    Break,
    /// A tab where it stands.
    Tab,
}

/// Walk an XML part: text in `text` elements, breaks and tabs per `mark`.
/// Element names are matched without their namespace prefix.
fn xml_text(xml: &str, mark: &dyn Fn(&str) -> Option<Mark>, all_text: bool) -> String {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut out = String::new();
    let mut depth_in_text = 0usize;
    // Inside a table cell a paragraph ends with a space, not a line break,
    // so a row stays on one line.
    let mut depth_in_cell = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match mark(&name) {
                    Some(Mark::Text) => depth_in_text += 1,
                    Some(Mark::Cell) => depth_in_cell += 1,
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match mark(&name) {
                    Some(Mark::Break) | Some(Mark::Block) => out.push('\n'),
                    Some(Mark::Tab) | Some(Mark::Cell) => out.push('\t'),
                    _ => {}
                }
                // ODF: `<text:s text:c="3"/>` is three spaces.
                if name == "s" {
                    let count = e
                        .try_get_attribute("text:c")
                        .ok()
                        .flatten()
                        .and_then(|a| a.unescape_value().ok()?.parse::<usize>().ok())
                        .unwrap_or(1)
                        .min(100);
                    out.push_str(&" ".repeat(count));
                }
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match mark(&name) {
                    Some(Mark::Text) => depth_in_text = depth_in_text.saturating_sub(1),
                    Some(Mark::Block) if depth_in_cell > 0 => out.push(' '),
                    Some(Mark::Block) => out.push('\n'),
                    Some(Mark::Cell) => {
                        depth_in_cell = depth_in_cell.saturating_sub(1);
                        out.push('\t');
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(t)) if all_text || depth_in_text > 0 => {
                if let Ok(text) = t.xml_content() {
                    out.push_str(&text);
                }
            }
            Ok(Event::CData(t)) if all_text || depth_in_text > 0 => {
                out.push_str(&String::from_utf8_lossy(&t));
            }
            Ok(Event::GeneralRef(r)) if all_text || depth_in_text > 0 => {
                if let Ok(name) = r.decode()
                    && let Ok(text) = quick_xml::escape::unescape(&format!("&{name};"))
                {
                    out.push_str(&text);
                }
            }
            Ok(Event::Eof) => break,
            // A malformed part keeps what was read so far.
            Err(_) => break,
            _ => {}
        }
        if out.len() > MAX_TEXT_CHARS * 4 {
            break;
        }
    }
    out
}

fn docx_text(bytes: &[u8]) -> Result<String, String> {
    let mut archive = open_zip(bytes)?;
    let body = part(&mut archive, "word/document.xml")?
        .ok_or("not a Word document (no word/document.xml)")?;
    let mark = |name: &str| match name {
        "t" | "delText" | "instrText" => Some(Mark::Text),
        "p" | "tr" => Some(Mark::Block),
        "tc" => Some(Mark::Cell),
        "br" | "cr" => Some(Mark::Break),
        "tab" => Some(Mark::Tab),
        _ => None,
    };
    // instrText is field code (`PAGE`, `HYPERLINK …`): leave it out.
    let mark_without_fields = |name: &str| match name {
        "instrText" => None,
        other => mark(other),
    };
    let mut out = xml_text(&body, &mark_without_fields, false);
    for extra in ["word/footnotes.xml", "word/endnotes.xml"] {
        if let Some(xml) = part(&mut archive, extra)? {
            let notes = xml_text(&xml, &mark_without_fields, false);
            if !notes.trim().is_empty() {
                out.push_str("\n\n--- notes ---\n");
                out.push_str(&notes);
            }
        }
    }
    Ok(out)
}

fn pptx_text(bytes: &[u8]) -> Result<String, String> {
    let mut archive = open_zip(bytes)?;
    let slides = numbered(&archive, "ppt/slides/slide");
    if slides.is_empty() {
        return Err("not a PowerPoint document (no slides)".into());
    }
    let mark = |name: &str| match name {
        "t" => Some(Mark::Text),
        "p" => Some(Mark::Block),
        "br" => Some(Mark::Break),
        "tc" => Some(Mark::Cell),
        "tr" => Some(Mark::Block),
        _ => None,
    };
    let mut out = String::new();
    let total = slides.len();
    for (i, name) in slides.iter().take(MAX_SLIDES).enumerate() {
        out.push_str(&format!("\n--- slide {} ---\n", i + 1));
        if let Some(xml) = part(&mut archive, name)? {
            out.push_str(&xml_text(&xml, &mark, false));
        }
    }
    if total > MAX_SLIDES {
        out.push_str(&format!(
            "\n… [only the first {MAX_SLIDES} of {total} slides]\n"
        ));
    }
    Ok(out)
}

fn xlsx_text(bytes: &[u8]) -> Result<String, String> {
    let mut archive = open_zip(bytes)?;
    let shared: Vec<String> = match part(&mut archive, "xl/sharedStrings.xml")? {
        Some(xml) => shared_strings(&xml),
        None => Vec::new(),
    };
    let names: Vec<String> = part(&mut archive, "xl/workbook.xml")?
        .map(|xml| sheet_names(&xml))
        .unwrap_or_default();
    let sheets = numbered(&archive, "xl/worksheets/sheet");
    if sheets.is_empty() {
        return Err("not an Excel workbook (no sheets)".into());
    }
    let mut out = String::new();
    for (i, name) in sheets.iter().take(MAX_SHEETS).enumerate() {
        let title = names
            .get(i)
            .cloned()
            .unwrap_or_else(|| format!("sheet {}", i + 1));
        out.push_str(&format!("\n--- {title} ---\n"));
        if let Some(xml) = part(&mut archive, name)? {
            out.push_str(&sheet_rows(&xml, &shared));
        }
        if out.len() > MAX_TEXT_CHARS * 4 {
            break;
        }
    }
    if sheets.len() > MAX_SHEETS {
        out.push_str(&format!(
            "\n… [only the first {MAX_SHEETS} of {} sheets]\n",
            sheets.len()
        ));
    }
    Ok(out)
}

fn shared_strings(xml: &str) -> Vec<String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut strings = Vec::new();
    let mut current: Option<String> = None;
    let mut in_text = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                b"si" => current = Some(String::new()),
                b"t" => in_text = true,
                _ => {}
            },
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                b"si" => strings.push(current.take().unwrap_or_default()),
                b"t" => in_text = false,
                _ => {}
            },
            Ok(Event::Text(t)) if in_text => {
                if let (Some(s), Ok(text)) = (current.as_mut(), t.xml_content()) {
                    s.push_str(&text);
                }
            }
            Ok(Event::GeneralRef(r)) if in_text => {
                if let (Some(s), Ok(name)) = (current.as_mut(), r.decode())
                    && let Ok(text) = quick_xml::escape::unescape(&format!("&{name};"))
                {
                    s.push_str(&text);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        if strings.len() > 1_000_000 {
            break;
        }
    }
    strings
}

fn sheet_names(xml: &str) -> Vec<String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut names = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Empty(e)) | Ok(Event::Start(e)) if e.local_name().as_ref() == b"sheet" => {
                if let Ok(Some(name)) = e.try_get_attribute("name")
                    && let Ok(value) = name.unescape_value()
                {
                    names.push(value.into_owned());
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    names
}

/// Rows as tab-separated lines; shared strings looked up.
fn sheet_rows(xml: &str, shared: &[String]) -> String {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut out = String::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell_type = String::new();
    let mut value: Option<String> = None;
    let mut in_value = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                b"c" => {
                    cell_type = e
                        .try_get_attribute("t")
                        .ok()
                        .flatten()
                        .and_then(|a| a.unescape_value().ok().map(|v| v.into_owned()))
                        .unwrap_or_default();
                    value = Some(String::new());
                }
                b"v" | b"t" => in_value = true,
                _ => {}
            },
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                b"v" | b"t" => in_value = false,
                b"c" => {
                    let raw = value.take().unwrap_or_default();
                    let shown = if cell_type == "s" {
                        raw.trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|i| shared.get(i).cloned())
                            .unwrap_or_default()
                    } else {
                        raw
                    };
                    row.push(shown.replace(['\t', '\n'], " "));
                }
                b"row" => {
                    while row.last().is_some_and(|c| c.is_empty()) {
                        row.pop();
                    }
                    if !row.is_empty() {
                        out.push_str(&row.join("\t"));
                        out.push('\n');
                    }
                    row.clear();
                }
                _ => {}
            },
            Ok(Event::Text(t)) if in_value => {
                if let (Some(v), Ok(text)) = (value.as_mut(), t.xml_content()) {
                    v.push_str(&text);
                }
            }
            Ok(Event::GeneralRef(r)) if in_value => {
                if let (Some(v), Ok(name)) = (value.as_mut(), r.decode())
                    && let Ok(text) = quick_xml::escape::unescape(&format!("&{name};"))
                {
                    v.push_str(&text);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        if out.len() > MAX_TEXT_CHARS * 4 {
            break;
        }
    }
    out
}

fn odf_text(bytes: &[u8]) -> Result<String, String> {
    let mut archive = open_zip(bytes)?;
    let content =
        part(&mut archive, "content.xml")?.ok_or("not an OpenDocument file (no content.xml)")?;
    let mark = |name: &str| match name {
        "p" | "h" | "table-row" => Some(Mark::Block),
        "table-cell" => Some(Mark::Cell),
        "line-break" => Some(Mark::Break),
        "tab" => Some(Mark::Tab),
        "page" => Some(Mark::Block),
        _ => None,
    };
    // Text sits directly in <text:p>; only the body matters, and styles
    // carry no text, so every text node counts.
    let body = match (
        content.find("<office:body"),
        content.rfind("</office:body>"),
    ) {
        (Some(start), Some(end)) if start < end => &content[start..end],
        _ => content.as_str(),
    };
    Ok(xml_text(body, &mark, true))
}

/// Runs extractions: in this process, or in a child process.
#[async_trait::async_trait]
pub trait Extractor: Send + Sync {
    async fn extract(&self, kind: DocKind, bytes: Vec<u8>) -> Result<String, String>;
}

/// In this process, on a worker thread, with a time limit. A panic in the
/// parser is caught where unwinding is available (debug builds, tests).
pub struct InProcess;

#[async_trait::async_trait]
impl Extractor for InProcess {
    async fn extract(&self, kind: DocKind, bytes: Vec<u8>) -> Result<String, String> {
        let work = tokio::task::spawn_blocking(move || {
            std::panic::catch_unwind(|| extract(kind, &bytes))
                .unwrap_or_else(|_| Err(format!("the {} parser failed on this file", kind.name())))
        });
        match tokio::time::timeout(Duration::from_secs(60), work).await {
            Ok(Ok(result)) => result,
            Ok(Err(e)) => Err(format!("extraction stopped: {e}")),
            Err(_) => Err("extraction took longer than 60s; gave up".into()),
        }
    }
}

/// In a child process: `program args… <kind>` reads the document on stdin
/// and writes the text on stdout (the CLI's hidden `extract-document`).
/// Killed after `timeout`.
pub struct Subprocess {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub timeout: Duration,
}

#[async_trait::async_trait]
impl Extractor for Subprocess {
    async fn extract(&self, kind: DocKind, bytes: Vec<u8>) -> Result<String, String> {
        use tokio::io::AsyncWriteExt;
        let mut cmd = tokio::process::Command::new(&self.program);
        cmd.args(&self.args)
            .arg(kind.name())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        // Nothing secret is needed to parse a file.
        for (name, _) in std::env::vars_os() {
            let upper = name.to_string_lossy().to_ascii_uppercase();
            if upper.contains("KEY")
                || upper.contains("TOKEN")
                || upper.contains("SECRET")
                || upper.contains("PASS")
            {
                cmd.env_remove(&name);
            }
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot start the document reader: {e}"))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or("no stdin for the document reader")?;
        let feed = tokio::spawn(async move {
            let _ = stdin.write_all(&bytes).await;
            let _ = stdin.shutdown().await;
        });
        let output = tokio::time::timeout(self.timeout, child.wait_with_output()).await;
        feed.abort();
        match output {
            Err(_) => Err(format!(
                "reading the {} took longer than {}s; gave up",
                kind.name(),
                self.timeout.as_secs()
            )),
            Ok(Err(e)) => Err(format!("the document reader failed: {e}")),
            Ok(Ok(out)) if out.status.success() => {
                Ok(String::from_utf8_lossy(&out.stdout).into_owned())
            }
            Ok(Ok(out)) => {
                let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
                Err(if why.is_empty() {
                    format!(
                        "the {} could not be read (reader exited with {})",
                        kind.name(),
                        out.status
                    )
                } else {
                    why.lines().last().unwrap_or_default().to_string()
                })
            }
        }
    }
}

static DEFAULT: OnceLock<Arc<dyn Extractor>> = OnceLock::new();

/// Set the process-wide extractor once (the CLI uses [`Subprocess`]).
/// Later calls are ignored.
pub fn set_default_extractor(extractor: Arc<dyn Extractor>) {
    let _ = DEFAULT.set(extractor);
}

/// The process-wide extractor: as set, or [`InProcess`].
pub fn default_extractor() -> Arc<dyn Extractor> {
    DEFAULT
        .get()
        .cloned()
        .unwrap_or_else(|| Arc::new(InProcess))
}

/// The body of the hidden `extract-document` command: read a document from
/// `input` (bounded), write its text to `output`.
pub fn extract_stream(
    kind: &str,
    input: &mut dyn Read,
    output: &mut dyn std::io::Write,
) -> Result<(), String> {
    let kind = DocKind::parse(kind).ok_or_else(|| format!("unknown document kind '{kind}'"))?;
    let mut bytes = Vec::new();
    input
        .take(MAX_DOCUMENT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("read: {e}"))?;
    let text = extract(kind, &bytes)?;
    output
        .write_all(text.as_bytes())
        .map_err(|e| format!("write: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_are_detected_and_confirmed_by_their_bytes() {
        assert_eq!(
            DocKind::detect("application/pdf", "x", b"%PDF-1.7 ..."),
            Some(DocKind::Pdf)
        );
        assert_eq!(
            DocKind::detect("application/octet-stream", "/a/report.PDF?x=1", b"%PDF-1.4"),
            Some(DocKind::Pdf)
        );
        assert_eq!(
            DocKind::detect("application/octet-stream", "/f.docx", b"PK\x03\x04rest"),
            Some(DocKind::Docx)
        );
        // Claims are not enough: an HTML error page named .pdf is not a PDF.
        assert_eq!(DocKind::detect("application/pdf", "f.pdf", b"<html>"), None);
        assert_eq!(DocKind::detect("text/html", "/page", b"PK\x03\x04"), None);
        assert_eq!(DocKind::from_name("/dir.d/file"), None);
    }

    #[test]
    fn xml_text_keeps_breaks_cells_and_entities() {
        let xml = r#"<w:document><w:body><w:p><w:r><w:t>Fish &amp; chips</w:t></w:r><w:r><w:tab/><w:t xml:space="preserve"> £5</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc></w:tr></w:tbl><w:p><w:r><w:instrText>PAGE</w:instrText></w:r></w:p></w:body></w:document>"#;
        let mark = |name: &str| match name {
            "t" => Some(Mark::Text),
            "p" | "tr" => Some(Mark::Block),
            "tc" => Some(Mark::Cell),
            "tab" => Some(Mark::Tab),
            _ => None,
        };
        let text = tidy(&xml_text(xml, &mark, false));
        assert_eq!(text, "Fish & chips\t £5\na \tb");
    }

    #[test]
    fn spreadsheet_rows_use_shared_strings() {
        let shared = shared_strings(
            r#"<sst><si><t>Name</t></si><si><r><t>Bob</t></r><r><t> &lt;B&gt;</t></r></si></sst>"#,
        );
        assert_eq!(shared, vec!["Name".to_string(), "Bob <B>".to_string()]);
        let rows = sheet_rows(
            r#"<worksheet><sheetData><row><c t="s"><v>0</v></c><c><v>42</v></c></row><row><c t="s"><v>1</v></c><c t="inlineStr"><is><t>x</t></is></c></row></sheetData></worksheet>"#,
            &shared,
        );
        assert_eq!(rows, "Name\t42\nBob <B>\tx\n");
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        assert!(extract(DocKind::Pdf, b"%PDF-1.4 garbage").is_err());
        assert!(extract(DocKind::Docx, b"PK\x03\x04garbage").is_err());
        assert!(extract(DocKind::Xlsx, b"not a zip").is_err());
    }
}
