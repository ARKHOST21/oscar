//! `web_fetch` through Firecrawl (`web_fetch_backend`), against fake
//! Firecrawl and fake pages on 127.0.0.1. No real network: every target is
//! a local fake or an IP literal that is refused (or checked) without a
//! connection.

use oscar_core::Tool;
use oscar_core::website::Blocklist;
use oscar_testkit::http::{FakeServer, Response};
use oscar_tools::firecrawl::{Choice, FetchBackend, FetchPlan, HOSTED_URL, Scraped};
use oscar_tools::web::{AddressPolicy, WebFetch, check_scraped};
use std::collections::HashMap;

fn plan(vars: &[(&str, &str)]) -> FetchPlan {
    let map: HashMap<String, String> = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    FetchPlan::from_lookup(&|name| map.get(name).cloned())
}

/// A Firecrawl answering every scrape with `markdown` read at `final_url`.
fn scrape_answer(markdown: &str, final_url: Option<&str>, status: u16) -> String {
    let mut metadata = serde_json::json!({"title": "A page", "statusCode": status});
    if let Some(url) = final_url {
        metadata["url"] = url.into();
        metadata["sourceURL"] = url.into();
    }
    serde_json::json!({"success": true, "data": {"markdown": markdown, "metadata": metadata}})
        .to_string()
}

fn firecrawl(answer: String) -> FakeServer {
    FakeServer::start(move |req| {
        if req.method == "POST" && req.path == "/v2/scrape" {
            Response::json(200, answer.clone())
        } else {
            Response::json(404, r#"{"success":false,"error":"no such route"}"#)
        }
    })
}

/// A page on this machine; its `requests()` tell whether anything fetched it.
fn page(text: &'static str) -> FakeServer {
    FakeServer::start(move |_| {
        Response::html(200, format!("<html><body><p>{text}</p></body></html>"))
    })
}

fn ctx() -> oscar_core::ToolContext {
    oscar_core::ToolContext::new("/tmp")
}

async fn fetch(tool: &WebFetch, url: &str) -> oscar_core::ToolOutput {
    tool.run(serde_json::json!({ "url": url }), &ctx())
        .await
        .unwrap()
}

#[test]
fn auto_uses_firecrawl_only_when_it_is_configured() {
    let none = plan(&[]);
    assert_eq!(none.backend, FetchBackend::Builtin);
    assert_eq!(none.describe(), "backend builtin");
    assert!(none.note().is_none());

    let local = plan(&[("FIRECRAWL_API_URL", "http://127.0.0.1:3002/")]);
    let f = local.firecrawl().expect("a self-hosted URL turns it on");
    assert_eq!(f.base(), "http://127.0.0.1:3002");
    assert!(!f.has_key());
    let text = local.describe();
    assert!(
        text.contains("backend firecrawl at http://127.0.0.1:3002")
            && text.contains("FIRECRAWL_API_URL found")
            && text.contains("built-in fetcher when it fails"),
        "{text}"
    );

    let hosted = plan(&[("FIRECRAWL_API_KEY", "fc-secret-key")]);
    let f = hosted.firecrawl().expect("a key turns it on");
    assert_eq!(f.base(), HOSTED_URL);
    assert!(f.has_key());
    let text = hosted.describe();
    assert!(text.contains("the hosted API"), "{text}");
    assert!(!text.contains("fc-secret-key"), "{text}");
    assert!(!format!("{hosted:?}").contains("fc-secret-key"));

    // `builtin` wins over a configured Firecrawl.
    let builtin = plan(&[
        ("OSCAR_WEB_FETCH_BACKEND", "builtin"),
        ("FIRECRAWL_API_URL", "http://127.0.0.1:3002"),
    ]);
    assert_eq!(builtin.backend, FetchBackend::Builtin);
    assert_eq!(builtin.describe(), "backend builtin (web_fetch_backend)");

    // `firecrawl` with nothing to reach it by: built-in, and said.
    let unusable = plan(&[("OSCAR_WEB_FETCH_BACKEND", "firecrawl")]);
    assert_eq!(unusable.backend, FetchBackend::Builtin);
    assert_eq!(unusable.choice, Choice::Firecrawl);
    assert!(
        unusable
            .note()
            .unwrap()
            .contains("read with the built-in fetcher"),
        "{unusable:?}"
    );
    assert!(unusable.describe().contains("neither FIRECRAWL_API_URL"));

    // A URL without a scheme is not one.
    let bad = plan(&[("FIRECRAWL_API_URL", "localhost:3002")]);
    assert_eq!(bad.backend, FetchBackend::Builtin);
    assert!(bad.describe().contains("not an http(s) URL"), "{bad:?}");

    // An unknown value is auto, and doctor says so.
    let odd = plan(&[
        ("OSCAR_WEB_FETCH_BACKEND", "scrapy"),
        ("FIRECRAWL_API_URL", "http://127.0.0.1:3002"),
    ]);
    assert!(odd.firecrawl().is_some());
    assert!(odd.describe().contains("\"scrapy\" is not a backend"));
}

#[tokio::test]
async fn a_scrape_returns_its_markdown_and_the_request_is_as_documented() {
    let target = page("the page itself");
    let target_url = format!("{}/article", target.url());
    let fc = firecrawl(scrape_answer(
        "# Title\n\nMain content of the page.",
        Some(&target_url),
        200,
    ));
    let tool = WebFetch::new()
        .with_private_networks(true)
        .with_backend(plan(&[
            ("FIRECRAWL_API_URL", fc.url()),
            ("FIRECRAWL_API_KEY", "fc-test-key"),
        ]));
    assert!(tool.spec().description.contains("through Firecrawl"));
    let out = fetch(&tool, &target_url).await;
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.starts_with("[read with Firecrawl]\n# Title"),
        "{}",
        out.content
    );
    assert!(out.content.contains("Main content of the page."));
    // Firecrawl read it; Oscar did not fetch it as well.
    assert!(target.requests().is_empty());

    let seen = fc.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].path, "/v2/scrape");
    assert_eq!(seen[0].header("authorization"), Some("Bearer fc-test-key"));
    let body: serde_json::Value = serde_json::from_str(&seen[0].text()).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"url": target_url, "formats": ["markdown"], "onlyMainContent": true})
    );

    // No key: no Authorization header (a self-hosted Firecrawl).
    let tool = WebFetch::new()
        .with_private_networks(true)
        .with_backend(plan(&[("FIRECRAWL_API_URL", fc.url())]));
    let out = fetch(&tool, &target_url).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(fc.requests()[1].header("authorization"), None);
}

#[tokio::test]
async fn long_markdown_is_capped_like_any_page() {
    let target = page("unused");
    let target_url = format!("{}/long", target.url());
    let fc = firecrawl(scrape_answer(
        &"word ".repeat(30_000),
        Some(&target_url),
        200,
    ));
    let tool = WebFetch::new()
        .with_private_networks(true)
        .with_backend(plan(&[("FIRECRAWL_API_URL", fc.url())]));
    let out = fetch(&tool, &target_url).await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.ends_with("… [truncated]"), "too long");
    assert!(out.content.chars().count() < 60_100);
}

#[tokio::test]
async fn a_target_web_fetch_may_not_reach_never_reaches_firecrawl() {
    // Firecrawl itself is on loopback (that is allowed: it is the owner's);
    // the pages it is asked for may not be.
    let fc = firecrawl(scrape_answer("secret", Some("http://93.184.216.34/"), 200));
    let public_only = WebFetch::new().with_backend(plan(&[("FIRECRAWL_API_URL", fc.url())]));
    for url in [
        "http://127.0.0.1:8080/admin",
        "http://10.0.0.1/",
        "http://192.168.1.1/",
        "http://[::1]/",
        "http://169.254.169.254/latest/meta-data/",
        "http://[fd00:ec2::254]/",
        "file:///etc/passwd",
        "gopher://93.184.216.34/",
    ] {
        let out = fetch(&public_only, url).await;
        assert!(out.is_error, "{url} was handed over: {}", out.content);
        assert!(!out.content.contains("secret"), "{url}: {}", out.content);
    }
    // web_fetch_allow_private: this machine yes, cloud metadata never.
    let private = WebFetch::new()
        .with_private_networks(true)
        .with_backend(plan(&[("FIRECRAWL_API_URL", fc.url())]));
    for url in [
        "http://169.254.169.254/latest/meta-data/",
        "http://100.100.100.200/",
        "http://168.63.129.16/",
        "http://[fe80::1]/",
    ] {
        let out = fetch(&private, url).await;
        assert!(out.is_error, "{url} was handed over: {}", out.content);
    }
    // The website blocklist too.
    let blocked = WebFetch::new()
        .with_blocklist(Blocklist::parse("93.184.216.34"))
        .with_backend(plan(&[("FIRECRAWL_API_URL", fc.url())]));
    let out = fetch(&blocked, "http://93.184.216.34/page").await;
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("website blocklist"), "{}", out.content);

    assert!(
        fc.requests().is_empty(),
        "Firecrawl was asked: {:?}",
        fc.requests()
    );
}

#[tokio::test]
async fn where_firecrawl_ended_up_is_checked_and_its_text_dropped() {
    let target = page("the real page");
    let target_url = format!("{}/start", target.url());
    let tool_for = |fc: &FakeServer| {
        WebFetch::new()
            .with_private_networks(true)
            .with_blocklist(Blocklist::parse("blocked.example"))
            .with_backend(plan(&[("FIRECRAWL_API_URL", fc.url())]))
    };
    for (final_url, why) in [
        (
            Some("http://169.254.169.254/latest/meta-data/iam"),
            "metadata",
        ),
        (Some("http://[fd00:ec2::254]/"), "metadata (IPv6)"),
        (Some("http://100.100.100.200/latest"), "metadata (Alibaba)"),
        (Some("http://[fe80::1]/"), "link-local"),
        (Some("file:///etc/passwd"), "not http"),
        (Some("http://blocked.example/"), "blocklist"),
        (Some("not a url"), "garbage"),
        (None, "not reported"),
    ] {
        let fc = firecrawl(scrape_answer("SECRET-INTERNAL-TEXT", final_url, 200));
        let out = fetch(&tool_for(&fc), &target_url).await;
        assert!(out.is_error, "{why}: {}", out.content);
        assert!(
            !out.content.contains("SECRET-INTERNAL-TEXT"),
            "{why}: {}",
            out.content
        );
        assert!(
            out.content.contains("not returned"),
            "{why}: {}",
            out.content
        );
        assert_eq!(fc.requests().len(), 1, "{why}");
    }
    // Refused, not retried with the built-in fetcher.
    assert!(target.requests().is_empty(), "{:?}", target.requests());
}

#[tokio::test]
async fn a_private_final_address_is_refused_for_public_only_fetches() {
    // The check `web_fetch` makes on a scrape, without a fetch: where
    // Firecrawl says it read the page must be public here.
    let list = Blocklist::parse("");
    let scraped = |url: Option<&str>| Scraped {
        markdown: "text".into(),
        final_url: url.map(String::from),
        other_urls: Vec::new(),
        status: Some(200),
    };
    for url in [
        "http://127.0.0.1:8080/admin",
        "http://10.0.0.5/",
        "http://192.168.0.1/",
        "http://[::1]:3002/",
        "http://100.64.0.1/",
        "http://169.254.169.254/",
    ] {
        let refused = check_scraped(&scraped(Some(url)), AddressPolicy::Public, &list).await;
        assert!(refused.is_err(), "{url} passed");
        assert!(refused.unwrap_err().contains("not returned"));
    }
    assert!(
        check_scraped(&scraped(None), AddressPolicy::Public, &list)
            .await
            .is_err()
    );
    assert!(
        check_scraped(
            &scraped(Some("http://93.184.216.34/page")),
            AddressPolicy::Public,
            &list
        )
        .await
        .is_ok()
    );
    // Every address the answer gives is checked, not just the first.
    let mut two = scraped(Some("http://93.184.216.34/page"));
    two.other_urls.push("http://127.0.0.1/".into());
    assert!(
        check_scraped(&two, AddressPolicy::Public, &list)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn when_firecrawl_fails_the_built_in_fetcher_tries_once_and_says_so() {
    let target = page("Read by Oscar itself");
    let target_url = format!("{}/doc", target.url());
    let failing = [
        (
            FakeServer::start(|_| Response::json(500, r#"{"success":false,"error":"boom"}"#)),
            "HTTP 500",
        ),
        (
            FakeServer::start(|_| {
                Response::json(200, r#"{"success":false,"error":"engine down"}"#)
            }),
            "answered that the scrape failed",
        ),
        (
            FakeServer::start(|_| {
                Response::json(401, r#"{"success":false,"error":"Unauthorized"}"#)
            }),
            "wants a key",
        ),
        (
            firecrawl(scrape_answer("   ", Some(&target_url), 200)),
            "no text",
        ),
        (
            FakeServer::start(|_| Response::html(200, "<html>not json</html>")),
            "not JSON",
        ),
    ];
    let mut expected_hits = 0;
    for (fc, why) in &failing {
        let tool = WebFetch::new()
            .with_private_networks(true)
            .with_backend(plan(&[("FIRECRAWL_API_URL", fc.url())]));
        let out = fetch(&tool, &target_url).await;
        expected_hits += 1;
        assert!(!out.is_error, "{why}: {}", out.content);
        let first = out.content.lines().next().unwrap_or_default();
        assert!(
            first.starts_with("[Firecrawl failed (")
                && first.contains(why)
                && first.ends_with("read with the built-in fetcher]"),
            "{why}: {first}"
        );
        // What Firecrawl said about a failed scrape is not repeated: it
        // may describe the page (or where a redirect led).
        assert!(
            !first.contains("boom") && !first.contains("engine down"),
            "{first}"
        );
        assert!(
            out.content.contains("Read by Oscar itself"),
            "{}",
            out.content
        );
        assert_eq!(fc.requests().len(), 1, "{why}: asked once");
        assert_eq!(
            target.requests().len(),
            expected_hits,
            "{why}: fetched once"
        );
    }

    // Firecrawl not there at all.
    let gone = FakeServer::start(|_| Response::json(200, "{}"));
    let gone_url = gone.url().to_string();
    drop(gone);
    let tool = WebFetch::new()
        .with_private_networks(true)
        .with_backend(plan(&[("FIRECRAWL_API_URL", &gone_url)]));
    let out = fetch(&tool, &target_url).await;
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.starts_with("[Firecrawl failed (") && out.content.contains("Read by Oscar"),
        "{}",
        out.content
    );

    // Both fail: one error naming both.
    let fc = FakeServer::start(|_| Response::json(503, r#"{"success":false}"#));
    let missing = FakeServer::start(|_| Response::html(404, "nope"));
    let tool = WebFetch::new()
        .with_private_networks(true)
        .with_backend(plan(&[("FIRECRAWL_API_URL", fc.url())]));
    let out = fetch(&tool, &format!("{}/x", missing.url())).await;
    assert!(out.is_error, "{}", out.content);
    assert!(
        out.content.contains("Firecrawl failed (HTTP 503")
            && out
                .content
                .contains("so did the built-in fetcher: HTTP 404"),
        "{}",
        out.content
    );
}

#[tokio::test]
async fn the_page_answering_an_error_is_reported_not_refetched() {
    let target = page("unused");
    let target_url = format!("{}/gone", target.url());
    let fc = firecrawl(scrape_answer("Not Found", Some(&target_url), 404));
    let tool = WebFetch::new()
        .with_private_networks(true)
        .with_backend(plan(&[("FIRECRAWL_API_URL", fc.url())]));
    let out = fetch(&tool, &target_url).await;
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("HTTP 404"), "{}", out.content);
    assert!(target.requests().is_empty());
}

#[tokio::test]
async fn firecrawl_chosen_but_not_configured_is_said_with_each_result() {
    let target = page("Plain fetch");
    let tool = WebFetch::new()
        .with_private_networks(true)
        .with_backend(plan(&[("OSCAR_WEB_FETCH_BACKEND", "firecrawl")]));
    assert!(!tool.spec().description.contains("Firecrawl"));
    let out = fetch(&tool, &format!("{}/p", target.url())).await;
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content
            .starts_with("[web_fetch_backend = firecrawl, but neither FIRECRAWL_API_URL"),
        "{}",
        out.content
    );
    assert!(out.content.contains("Plain fetch"));
}

#[tokio::test]
async fn several_urls_each_say_how_they_were_read() {
    let a = page("Page A direct");
    let b = page("Page B");
    let b_url = format!("{}/b", b.url());
    // Firecrawl reads B; for A it answers with no text, so A is fetched.
    let b_for_fake = b_url.clone();
    let fc = FakeServer::start(move |req| {
        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
        let asked = body["url"].as_str().unwrap_or_default();
        if asked == b_for_fake {
            Response::json(200, scrape_answer("Page B via Firecrawl", Some(asked), 200))
        } else {
            Response::json(200, scrape_answer("", Some(asked), 200))
        }
    });
    let tool = WebFetch::new()
        .with_private_networks(true)
        .with_backend(plan(&[("FIRECRAWL_API_URL", fc.url())]));
    let a_url = format!("{}/a", a.url());
    let out = tool
        .run(serde_json::json!({ "urls": [a_url, b_url] }), &ctx())
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("[Firecrawl failed (no text in its answer); read with the built-in fetcher]\nPage A direct"),
        "{}",
        out.content
    );
    assert!(
        out.content
            .contains("[read with Firecrawl]\nPage B via Firecrawl"),
        "{}",
        out.content
    );
    assert_eq!(fc.requests().len(), 2);
    assert_eq!(a.requests().len(), 1);
    assert!(b.requests().is_empty());
}
