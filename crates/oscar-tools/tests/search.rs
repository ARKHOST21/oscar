//! `web_search` backend selection, wire formats and failover, against a local
//! fake HTTP server. No real network.

use oscar_core::Tool;
use oscar_tools::search::{Backend, Plan, SearchConfig, WebSearch, mcp_text, parse_exa_text, plan};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// One recorded request: method + path (with query), headers (lower-case), body.
#[derive(Debug, Clone)]
struct Seen {
    line: String,
    headers: HashMap<String, String>,
    body: String,
}

/// Serve canned responses keyed by path prefix; record every request.
async fn fake(routes: Vec<(&'static str, u16, String)>) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let routes = routes.clone();
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                // Read headers, then the body by Content-Length.
                let (head, mut body) = loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                        break (head, buf[pos + 4..].to_vec());
                    }
                };
                let mut lines = head.lines();
                let line = lines.next().unwrap_or("").to_string();
                let headers: HashMap<String, String> = lines
                    .filter_map(|l| l.split_once(':'))
                    .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                    .collect();
                let len: usize = headers
                    .get("content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                while body.len() < len {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..n]);
                }
                let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                log.lock().unwrap().push(Seen {
                    line: line.clone(),
                    headers,
                    body: String::from_utf8_lossy(&body).to_string(),
                });
                let (status, payload) = routes
                    .iter()
                    .find(|(prefix, _, _)| path.starts_with(prefix))
                    .map(|(_, s, b)| (*s, b.clone()))
                    .unwrap_or((404, "{}".into()));
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}"), seen)
}

fn cfg(vars: &[(&str, &str)]) -> SearchConfig {
    let map: HashMap<String, String> = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    SearchConfig::from_lookup(&|name| map.get(name).cloned())
}

#[test]
fn keyless_is_the_default_and_keyed_backends_take_precedence() {
    assert_eq!(plan(&cfg(&[])), Plan::Use(Backend::Keyless));
    assert_eq!(
        plan(&cfg(&[("BRAVE_SEARCH_API_KEY", "b")])),
        Plan::Use(Backend::Brave)
    );
    // Auto order: tavily before brave.
    assert_eq!(
        plan(&cfg(&[
            ("BRAVE_SEARCH_API_KEY", "b"),
            ("TAVILY_API_KEY", "t")
        ])),
        Plan::Use(Backend::Tavily)
    );
    // An explicit choice wins over auto-detection.
    assert_eq!(
        plan(&cfg(&[
            ("TAVILY_API_KEY", "t"),
            ("SEARXNG_URL", "http://localhost:8080"),
            ("OSCAR_WEB_BACKEND", "searxng"),
        ])),
        Plan::Use(Backend::Searxng)
    );
    assert_eq!(
        plan(&cfg(&[
            ("OSCAR_WEB_BACKEND", "keyless"),
            ("TAVILY_API_KEY", "t")
        ])),
        Plan::Use(Backend::Keyless)
    );
}

#[test]
fn unusable_choices_are_reported_not_replaced() {
    let Plan::Unavailable { reason, hint } = plan(&cfg(&[("OSCAR_WEB_BACKEND", "tavily")])) else {
        panic!("an unconfigured explicit backend must not fall back");
    };
    assert!(reason.contains("tavily") && hint.contains("TAVILY_API_KEY"));

    let Plan::Unavailable { reason, .. } = plan(&cfg(&[("OSCAR_WEB_BACKEND", "bing")])) else {
        panic!("unknown backend accepted");
    };
    assert!(reason.contains("bing"));

    // Keyless off and nothing keyed: search is simply not available.
    let Plan::Unavailable { reason, .. } = plan(&cfg(&[("OSCAR_WEB_KEYLESS", "off")])) else {
        panic!("keyless off must leave search unavailable");
    };
    assert!(reason.contains("keyless"));
}

#[test]
fn debug_output_never_contains_keys() {
    let c = cfg(&[
        ("TAVILY_API_KEY", "tvly-SECRET-123"),
        ("EXA_API_KEY", "exa-SECRET"),
    ]);
    let shown = format!("{c:?}");
    assert!(!shown.contains("SECRET"), "{shown}");
    assert!(shown.contains("set"));
}

#[test]
fn mcp_replies_parse_as_json_or_sse() {
    let json = r#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"hello"}]}}"#;
    assert_eq!(mcp_text(json).unwrap(), "hello");
    let sse = format!("event: message\ndata: {json}\n\n");
    assert_eq!(mcp_text(&sse).unwrap(), "hello");
    let tool_error =
        r#"{"result":{"isError":true,"content":[{"type":"text","text":"rate limit"}]}}"#;
    assert!(mcp_text(tool_error).unwrap_err().contains("rate limit"));
    let rpc_error = r#"{"error":{"code":-32000,"message":"nope"}}"#;
    assert!(mcp_text(rpc_error).unwrap_err().contains("nope"));
    assert!(mcp_text("<html>").is_err());
}

#[test]
fn exa_text_blocks_parse() {
    let text = "Title: Rust\nURL: https://rust-lang.org/\nPublished: N/A\nHighlights:\nFast and\nsafe.\n---\nTitle: Book\nURL: https://doc.rust-lang.org/book/\nHighlights:\nLearn Rust.";
    let hits = parse_exa_text(text, 5);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].url, "https://rust-lang.org/");
    assert_eq!(hits[0].snippet, "Fast and safe.");
    assert_eq!(parse_exa_text(text, 1).len(), 1);
}

type Case = (
    Vec<(&'static str, String)>,
    &'static str,
    &'static str,
    &'static str,
);

#[tokio::test]
async fn keyed_backends_send_their_auth_and_parse_results() {
    let tavily =
        r#"{"results":[{"title":"T1","url":"https://a.example/","content":"tavily snippet"}]}"#;
    let brave = r#"{"web":{"results":[{"title":"B1","url":"https://b.example/","description":"brave snippet"}]}}"#;
    let searx =
        r#"{"results":[{"title":"S1","url":"https://s.example/","content":"searx snippet"}]}"#;
    let exa =
        r#"{"results":[{"title":"E1","url":"https://e.example/","highlights":["exa","snippet"]}]}"#;
    let parallel =
        r#"{"results":[{"title":"P1","url":"https://p.example/","excerpts":["par snippet"]}]}"#;
    let firecrawl = r#"{"success":true,"data":{"web":[{"title":"F1","url":"https://f.example/","description":"fc snippet"}]}}"#;
    let (base, seen) = fake(vec![
        ("/tavily/search", 200, tavily.into()),
        ("/brave", 200, brave.into()),
        ("/searx/search", 200, searx.into()),
        ("/exa/search", 200, exa.into()),
        ("/parallel/v1beta/search", 200, parallel.into()),
        ("/fc/v2/search", 200, firecrawl.into()),
    ])
    .await;

    // (variables, expected snippet, auth header, header value)
    let cases: Vec<Case> = vec![
        (
            vec![
                ("TAVILY_API_KEY", "tv-key".into()),
                ("TAVILY_BASE_URL", format!("{base}/tavily")),
            ],
            "tavily snippet",
            "authorization",
            "Bearer tv-key",
        ),
        (
            vec![
                ("BRAVE_SEARCH_API_KEY", "br-key".into()),
                ("BRAVE_SEARCH_BASE_URL", format!("{base}/brave")),
            ],
            "brave snippet",
            "x-subscription-token",
            "br-key",
        ),
        (
            vec![("SEARXNG_URL", format!("{base}/searx"))],
            "searx snippet",
            "accept",
            "application/json",
        ),
        (
            vec![
                ("EXA_API_KEY", "ex-key".into()),
                ("EXA_BASE_URL", format!("{base}/exa")),
            ],
            "exa snippet",
            "x-api-key",
            "ex-key",
        ),
        (
            vec![
                ("PARALLEL_API_KEY", "pa-key".into()),
                ("PARALLEL_BASE_URL", format!("{base}/parallel")),
            ],
            "par snippet",
            "x-api-key",
            "pa-key",
        ),
        (
            vec![
                ("FIRECRAWL_API_KEY", "fc-key".into()),
                ("FIRECRAWL_API_URL", format!("{base}/fc")),
            ],
            "fc snippet",
            "authorization",
            "Bearer fc-key",
        ),
    ];

    let ctx = oscar_core::ToolContext::new("/tmp");
    for (vars, snippet, header, value) in cases {
        let vars: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let tool = WebSearch::new(cfg(&vars));
        let out = tool
            .run(serde_json::json!({"query": "rust lang", "limit": 3}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error, "{vars:?}: {}", out.content);
        assert!(out.content.contains(snippet), "{}", out.content);
        let last = seen.lock().unwrap().last().cloned().unwrap();
        assert_eq!(
            last.headers.get(header).map(String::as_str),
            Some(value),
            "{}: header {header}",
            last.line
        );
        assert!(
            last.line.contains("rust") || last.body.contains("rust lang"),
            "query not sent: {last:?}"
        );
    }
}

#[tokio::test]
async fn keyed_failure_is_reported_without_the_key_and_not_resent_elsewhere() {
    let (base, seen) = fake(vec![(
        "/tavily/search",
        401,
        r#"{"detail":"bad key"}"#.into(),
    )])
    .await;
    let tool = WebSearch::new(cfg(&[
        ("TAVILY_API_KEY", "tv-SECRET"),
        ("TAVILY_BASE_URL", &format!("{base}/tavily")),
        ("OSCAR_KEYLESS_EXA_URL", &format!("{base}/keyless-exa")),
    ]));
    let out = tool
        .run(
            serde_json::json!({"query": "q"}),
            &oscar_core::ToolContext::new("/tmp"),
        )
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(
        out.content.contains("tavily") && out.content.contains("refused"),
        "{}",
        out.content
    );
    assert!(!out.content.contains("SECRET"));
    let paths: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.line.clone())
        .collect();
    assert!(
        paths.iter().all(|p| !p.contains("keyless")),
        "a keyed failure must not re-send the query: {paths:?}"
    );
}

#[tokio::test]
async fn keyless_tier_fails_over_from_exa_to_parallel() {
    let parallel_text = serde_json::json!({
        "results": [{"url": "https://rust-lang.org/", "title": "Rust", "excerpts": ["A language"]}]
    })
    .to_string();
    let parallel_reply = serde_json::json!({
        "jsonrpc": "2.0", "id": 1,
        "result": {"content": [{"type": "text", "text": parallel_text}]}
    })
    .to_string();
    let (base, seen) = fake(vec![
        ("/exa-mcp", 429, r#"{"error":"too many requests"}"#.into()),
        ("/parallel-mcp", 200, parallel_reply),
    ])
    .await;
    let tool = WebSearch::new(cfg(&[
        ("OSCAR_KEYLESS_EXA_URL", &format!("{base}/exa-mcp")),
        (
            "OSCAR_KEYLESS_PARALLEL_URL",
            &format!("{base}/parallel-mcp"),
        ),
    ]));
    let (backend, hits) = tool.search("rust", 5).await.unwrap();
    assert_eq!(backend, "parallel (keyless)");
    assert_eq!(hits[0].url, "https://rust-lang.org/");

    let log = seen.lock().unwrap();
    assert_eq!(log.len(), 2);
    let parallel = &log[1];
    let body: serde_json::Value = serde_json::from_str(&parallel.body).unwrap();
    assert_eq!(body["method"], "tools/call");
    assert_eq!(body["params"]["name"], "web_search");
    let session = body["params"]["arguments"]["session_id"].as_str().unwrap();
    assert_eq!(session.len(), 16, "random per-process id only");
    assert!(
        parallel
            .headers
            .get("user-agent")
            .is_some_and(|ua| ua.starts_with("Oscar-Agent/")),
        "generic client name only"
    );
}

#[tokio::test]
async fn keyless_off_with_nothing_configured_is_an_honest_error() {
    let tool = WebSearch::new(cfg(&[("OSCAR_WEB_KEYLESS", "off")]));
    let out = tool
        .run(
            serde_json::json!({"query": "q"}),
            &oscar_core::ToolContext::new("/tmp"),
        )
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(out.content.contains("keyless"), "{}", out.content);
}

#[test]
fn the_tool_is_gated_like_web_fetch() {
    let spec = WebSearch::new(cfg(&[])).spec();
    assert_eq!(spec.name, "web_search");
    assert!(spec.needs_approval, "the query leaves the machine");
}

#[test]
fn perplexity_is_detected_by_its_key_and_duckduckgo_only_when_chosen() {
    assert_eq!(
        plan(&cfg(&[("PERPLEXITY_API_KEY", "p")])),
        Plan::Use(Backend::Perplexity)
    );
    // Earlier keyed backends keep their place in the order.
    assert_eq!(
        plan(&cfg(&[
            ("PERPLEXITY_API_KEY", "p"),
            ("TAVILY_API_KEY", "t")
        ])),
        Plan::Use(Backend::Tavily)
    );
    // DuckDuckGo is never picked on its own, not even with keyless off.
    assert_eq!(plan(&cfg(&[])), Plan::Use(Backend::Keyless));
    assert!(matches!(
        plan(&cfg(&[("OSCAR_WEB_KEYLESS", "off")])),
        Plan::Unavailable { .. }
    ));
    assert_eq!(
        plan(&cfg(&[("OSCAR_WEB_BACKEND", "duckduckgo")])),
        Plan::Use(Backend::DuckDuckGo)
    );
    assert_eq!(Backend::parse("ddg"), Some(Backend::DuckDuckGo));
    assert!(Backend::ids().contains("perplexity") && Backend::ids().contains("duckduckgo"));
    let shown = format!("{:?}", cfg(&[("PERPLEXITY_API_KEY", "pplx-SECRET")]));
    assert!(!shown.contains("SECRET"), "{shown}");
}

#[tokio::test]
async fn perplexity_sends_its_key_and_reads_snippets() {
    let reply = r#"{"id":"x","results":[{"title":"P1","url":"https://px.example/","snippet":"perplexity snippet","date":"2026-01-01"}]}"#;
    let (base, seen) = fake(vec![("/pplx/search", 200, reply.into())]).await;
    let tool = WebSearch::new(cfg(&[
        ("PERPLEXITY_API_KEY", "pplx-key"),
        ("PERPLEXITY_BASE_URL", &format!("{base}/pplx")),
    ]));
    let out = tool
        .run(
            serde_json::json!({"query": "rust lang", "limit": 2}),
            &oscar_core::ToolContext::new("/tmp"),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("perplexity snippet"),
        "{}",
        out.content
    );
    assert!(out.content.contains("via perplexity"), "{}", out.content);
    let last = seen.lock().unwrap().last().cloned().unwrap();
    assert!(last.line.starts_with("POST /pplx/search"), "{}", last.line);
    assert_eq!(
        last.headers.get("authorization").map(String::as_str),
        Some("Bearer pplx-key")
    );
    let body: serde_json::Value = serde_json::from_str(&last.body).unwrap();
    assert_eq!(body["query"], "rust lang");
    assert_eq!(body["max_results"], 2);
}

const DDG_PAGE: &str = r##"<html><body>
<div class="result results_links results_links_deep result--ad">
  <h2 class="result__title"><a rel="nofollow" class="result__a" href="https://duckduckgo.com/y.js?ad_domain=shop.example&amp;u3=x">Buy now</a></h2>
  <a class="result__snippet" href="#">An advert.</a>
</div>
<div class="result results_links results_links_deep web-result ">
  <h2 class="result__title"><a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2Flearn%3Fa%3D1%26b%3D2&amp;rut=abc">Rust &amp; <b>friends</b></a></h2>
  <a class="result__snippet" href="//duckduckgo.com/l/?uddg=x">A language empowering <b>everyone</b>.</a>
</div>
<div class="result results_links results_links_deep web-result ">
  <h2 class="result__title"><a rel="nofollow" class="result__a" href="https://doc.rust-lang.org/book/">The Book</a></h2>
  <a class="result__snippet" href="https://doc.rust-lang.org/book/">Learn Rust.</a>
</div>
</body></html>"##;

#[test]
fn duckduckgo_pages_parse_without_ads_and_with_real_targets() {
    let hits = oscar_tools::search::parse_duckduckgo(DDG_PAGE, 5).unwrap();
    assert_eq!(hits.len(), 2, "{hits:?}");
    assert_eq!(hits[0].url, "https://www.rust-lang.org/learn?a=1&b=2");
    assert_eq!(hits[0].title, "Rust & friends");
    assert_eq!(hits[0].snippet, "A language empowering everyone.");
    assert_eq!(hits[1].url, "https://doc.rust-lang.org/book/");
    assert_eq!(
        oscar_tools::search::parse_duckduckgo(DDG_PAGE, 1)
            .unwrap()
            .len(),
        1
    );
    // A page saying there is nothing: no hits, no error.
    let none = r#"<html><div class="no-results">No results.</div></html>"#;
    assert!(
        oscar_tools::search::parse_duckduckgo(none, 5)
            .unwrap()
            .is_empty()
    );
    // Anything else (a challenge) is reported, not worked around.
    let challenge = r#"<html><form id="challenge-form">Please verify</form></html>"#;
    let err = oscar_tools::search::parse_duckduckgo(challenge, 5).unwrap_err();
    assert!(err.contains("results page"), "{err}");
}

#[tokio::test]
async fn duckduckgo_is_asked_plainly_when_chosen() {
    let (base, seen) = fake(vec![("/html", 200, DDG_PAGE.into())]).await;
    let tool = WebSearch::new(cfg(&[
        ("OSCAR_WEB_BACKEND", "duckduckgo"),
        ("DUCKDUCKGO_BASE_URL", &base),
    ]));
    let (backend, hits) = tool.search("rust lang", 5).await.unwrap();
    assert_eq!(backend, "duckduckgo");
    assert_eq!(hits.len(), 2);
    let last = seen.lock().unwrap().last().cloned().unwrap();
    assert!(
        last.line.starts_with("GET /html/?q=rust"),
        "query in the URL: {}",
        last.line
    );
    assert!(
        last.headers
            .get("user-agent")
            .is_some_and(|ua| ua.starts_with("Oscar-Agent/")),
        "generic client name only"
    );
    // A challenge page is an honest error naming the backend.
    let (base, _) = fake(vec![("/html", 200, "<html>verify</html>".into())]).await;
    let tool = WebSearch::new(cfg(&[
        ("OSCAR_WEB_BACKEND", "duckduckgo"),
        ("DUCKDUCKGO_BASE_URL", &base),
    ]));
    let err = tool.search("q", 5).await.unwrap_err();
    assert!(err.starts_with("duckduckgo:"), "{err}");
}
