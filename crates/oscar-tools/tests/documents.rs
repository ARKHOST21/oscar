//! Document text (PDF, DOCX, PPTX, XLSX, ODT) for `web_fetch` and
//! `read_file`; several URLs per `web_fetch` call; the child-process reader.

use oscar_core::{Tool, ToolContext};
use oscar_tools::documents::{self, DocKind, Extractor, Subprocess};
use oscar_tools::web::WebFetch;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A one-page PDF showing `text` in Helvetica, with a correct xref table.
fn tiny_pdf(text: &str) -> Vec<u8> {
    let content = format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_string(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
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

/// A zip with the given parts, deflated like real office files.
fn zip_of(parts: &[(&str, &str)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, body) in parts {
        writer.start_file(*name, options).unwrap();
        writer.write_all(body.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn docx(paragraphs: &[&str]) -> Vec<u8> {
    let body: String = paragraphs
        .iter()
        .map(|p| format!("<w:p><w:r><w:t>{p}</w:t></w:r></w:p>"))
        .collect();
    zip_of(&[
        ("[Content_Types].xml", "<Types/>"),
        (
            "word/document.xml",
            &format!(
                "<?xml version=\"1.0\"?><w:document xmlns:w=\"x\"><w:body>{body}</w:body></w:document>"
            ),
        ),
    ])
}

#[test]
fn extracts_pdf_and_office_documents() {
    let text = documents::extract(DocKind::Pdf, &tiny_pdf("Hello from a PDF")).unwrap();
    assert!(text.contains("Hello from a PDF"), "{text:?}");

    let text = documents::extract(
        DocKind::Docx,
        &docx(&["First paragraph", "Second &amp; last"]),
    )
    .unwrap();
    assert_eq!(text, "First paragraph\nSecond & last");

    let pptx = zip_of(&[
        (
            "ppt/slides/slide2.xml",
            "<p:sld><a:p><a:r><a:t>Second slide</a:t></a:r></a:p></p:sld>",
        ),
        (
            "ppt/slides/slide10.xml",
            "<p:sld><a:p><a:r><a:t>Tenth slide</a:t></a:r></a:p></p:sld>",
        ),
        (
            "ppt/slides/slide1.xml",
            "<p:sld><a:p><a:r><a:t>Title slide</a:t></a:r></a:p></p:sld>",
        ),
    ]);
    let text = documents::extract(DocKind::Pptx, &pptx).unwrap();
    let order: Vec<usize> = ["Title slide", "Second slide", "Tenth slide"]
        .iter()
        .map(|t| text.find(t).unwrap())
        .collect();
    assert!(
        order.windows(2).all(|w| w[0] < w[1]),
        "numeric order: {text}"
    );

    let xlsx = zip_of(&[
        (
            "xl/workbook.xml",
            r#"<workbook><sheets><sheet name="Budget" sheetId="1"/></sheets></workbook>"#,
        ),
        (
            "xl/sharedStrings.xml",
            "<sst><si><t>Item</t></si><si><t>Rent</t></si></sst>",
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<worksheet><sheetData><row><c t="s"><v>0</v></c><c t="str"><v>Cost</v></c></row><row><c t="s"><v>1</v></c><c><v>950</v></c></row></sheetData></worksheet>"#,
        ),
    ]);
    let text = documents::extract(DocKind::Xlsx, &xlsx).unwrap();
    assert!(text.contains("--- Budget ---"), "{text}");
    assert!(text.contains("Item\tCost\nRent\t950"), "{text}");

    let odt = zip_of(&[(
        "content.xml",
        r#"<office:document-content><office:body><office:text><text:h>Heading</text:h><text:p>Some<text:s text:c="2"/>spaced <text:span>text</text:span></text:p></office:text></office:body></office:document-content>"#,
    )]);
    let text = documents::extract(DocKind::Odt, &odt).unwrap();
    assert_eq!(text, "Heading\nSome  spaced text");
}

#[test]
fn hostile_documents_fail_cleanly() {
    // A zip bomb's part is refused past the cap rather than inflated.
    let huge = "<w:t>".to_string() + &"a".repeat(25 * 1024 * 1024) + "</w:t>";
    let bomb = zip_of(&[("word/document.xml", &huge)]);
    let err = documents::extract(DocKind::Docx, &bomb).unwrap_err();
    assert!(err.contains("larger than"), "{err}");
    // A zip that is not a Word file.
    let err = documents::extract(DocKind::Docx, &zip_of(&[("a.txt", "x")])).unwrap_err();
    assert!(err.contains("not a Word document"), "{err}");
    // A truncated PDF.
    let pdf = tiny_pdf("cut");
    assert!(documents::extract(DocKind::Pdf, &pdf[..pdf.len() / 3]).is_err());
}

async fn serve(responses: Vec<(&'static str, Vec<u8>)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        for (content_type, body) in responses {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await;
            let status = if content_type.is_empty() {
                "404 Not Found"
            } else {
                "200 OK"
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(&body).await;
            let _ = socket.flush().await;
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn web_fetch_reads_a_pdf_and_a_docx() {
    let ctx = ToolContext::new(std::env::temp_dir());
    let tool = WebFetch::new().allow_private(true);
    let url = serve(vec![("application/pdf", tiny_pdf("Quarterly numbers"))]).await;
    let out = tool
        .run(serde_json::json!({"url": format!("{url}/report")}), &ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.starts_with("[PDF document"), "{}", out.content);
    assert!(out.content.contains("Quarterly numbers"), "{}", out.content);

    // Served as a generic download: recognised by its name and bytes.
    let url = serve(vec![(
        "application/octet-stream",
        docx(&["Minutes of the meeting"]),
    )])
    .await;
    let out = tool
        .run(
            serde_json::json!({"url": format!("{url}/files/minutes.docx")}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(
        out.content.contains("Minutes of the meeting"),
        "{}",
        out.content
    );

    // Other binary bodies are refused, not dumped as mojibake.
    let url = serve(vec![(
        "application/octet-stream",
        b"\0\x01\x02\x03".to_vec(),
    )])
    .await;
    let out = tool
        .run(serde_json::json!({"url": format!("{url}/blob")}), &ctx)
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(out.content.contains("binary"), "{}", out.content);
}

#[tokio::test]
async fn web_fetch_takes_several_urls_in_order() {
    let ctx = ToolContext::new(std::env::temp_dir());
    let tool = WebFetch::new().allow_private(true);
    let a = serve(vec![("text/html", b"<p>Page A</p>".to_vec())]).await;
    let b = serve(vec![("", b"gone".to_vec())]).await;
    let c = serve(vec![("text/plain", b"Page C".to_vec())]).await;
    let out = tool
        .run(
            serde_json::json!({"urls": [format!("{a}/a"), format!("{b}/b"), format!("{c}/c")]}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(
        !out.is_error,
        "one failure is not a failed call: {}",
        out.content
    );
    let pa = out.content.find("Page A").unwrap();
    let pb = out.content.find("[failed: HTTP 404").unwrap();
    let pc = out.content.find("Page C").unwrap();
    assert!(pa < pb && pb < pc, "{}", out.content);
    assert!(out.content.contains(&format!("=== {a}/a ===")));

    // Every URL still goes through the address guard.
    let tool = WebFetch::new();
    let out = tool
        .run(
            serde_json::json!({"urls": ["http://127.0.0.1:9/x", "http://10.0.0.1/y"]}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error, "{}", out.content);
    assert_eq!(
        out.content.matches("refusing").count(),
        2,
        "{}",
        out.content
    );

    let too_many: Vec<String> = (0..9).map(|i| format!("https://example.com/{i}")).collect();
    let err = tool
        .run(serde_json::json!({ "urls": too_many }), &ctx)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("at most 8"), "{err}");
    let err = tool.run(serde_json::json!({}), &ctx).await.unwrap_err();
    assert!(err.to_string().contains("'url' or 'urls'"), "{err}");
}

#[tokio::test]
async fn read_file_reads_documents_as_text() {
    let dir = oscar_testkit::TempDir::new("docs-read");
    std::fs::write(dir.join("notes.docx"), docx(&["line one", "line two"])).unwrap();
    std::fs::write(dir.join("paper.pdf"), tiny_pdf("Abstract text")).unwrap();
    let ctx = ToolContext::new(&dir);
    let out = oscar_tools::ReadFile
        .run(serde_json::json!({"path": "notes.docx"}), &ctx)
        .await
        .unwrap();
    assert!(out.content.starts_with("[DOCX document"), "{}", out.content);
    assert!(
        out.content.contains("     1\tline one\n     2\tline two"),
        "{}",
        out.content
    );
    let out = oscar_tools::ReadFile
        .run(serde_json::json!({"path": "paper.pdf"}), &ctx)
        .await
        .unwrap();
    assert!(out.content.contains("Abstract text"), "{}", out.content);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_child_process_reader_is_bounded_and_reports_failures() {
    let sh = |script: &str, timeout_ms: u64| Subprocess {
        program: PathBuf::from("sh"),
        args: vec!["-c".into(), script.into(), "reader".into()],
        timeout: Duration::from_millis(timeout_ms),
    };
    // The document goes in on stdin, the kind as the last argument.
    let out = sh("printf '%s:' \"$1\"; cat", 5_000)
        .extract(DocKind::Pdf, b"bytes in".to_vec())
        .await
        .unwrap();
    assert_eq!(out, "pdf:bytes in");
    let err = sh("echo 'cannot parse' >&2; exit 3", 5_000)
        .extract(DocKind::Docx, b"x".to_vec())
        .await
        .unwrap_err();
    assert_eq!(err, "cannot parse");
    let err = sh("sleep 5", 200)
        .extract(DocKind::Pdf, b"x".to_vec())
        .await
        .unwrap_err();
    assert!(err.contains("took longer"), "{err}");
}

#[test]
fn the_reader_command_streams_text() {
    let mut out = Vec::new();
    documents::extract_stream("docx", &mut &docx(&["streamed"])[..], &mut out).unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), "streamed");
    let mut out = Vec::new();
    assert!(documents::extract_stream("exe", &mut &b""[..], &mut out).is_err());
}
