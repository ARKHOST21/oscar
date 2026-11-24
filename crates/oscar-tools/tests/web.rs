use oscar_core::Tool;
use oscar_tools::web::{WebFetch, html_to_text, is_public};
use std::net::IpAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn private_ranges_are_not_public() {
    for ip in [
        "127.0.0.1",
        "10.1.2.3",
        "192.168.1.1",
        "172.16.0.1",
        "169.254.169.254",
        "0.0.0.0",
        "100.64.0.1",
        "198.18.0.1",
        "::1",
        "fd00::1",
        "fe80::1",
    ] {
        let addr: IpAddr = ip.parse().unwrap();
        assert!(!is_public(addr), "{ip} should not be public");
    }
    for ip in ["93.184.216.34", "1.1.1.1", "2606:4700:4700::1111"] {
        let addr: IpAddr = ip.parse().unwrap();
        assert!(is_public(addr), "{ip} should be public");
    }
}

#[tokio::test]
async fn refuses_loopback_and_link_local() {
    let tool = WebFetch::new();
    let ctx = oscar_core::ToolContext::new("/tmp");
    for url in [
        "http://127.0.0.1:8080/x",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.1/",
        "file:///etc/passwd",
        "http://[::1]/",
    ] {
        let out = tool
            .run(serde_json::json!({"url":url}), &ctx)
            .await
            .unwrap();
        assert!(out.is_error, "{url} was fetched");
        assert!(
            out.content.contains("refusing") || out.content.contains("not allowed"),
            "{url}: {}",
            out.content
        );
    }
}

async fn serve_once(response: &'static [u8]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await;
            let _ = socket.write_all(response).await;
            let _ = socket.flush().await;
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn fetches_html_and_returns_readable_text() {
    let url = serve_once(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n\
          <html><head><style>p{color:red}</style><script>alert(1)</script></head>\
          <body><h1>Title</h1><p>Hello &amp; welcome.</p></body></html>",
    )
    .await;

    // Loopback is legitimate in this test; the public-address check is exercised
    // separately above.
    let tool = WebFetch::new().allow_private(true);
    let ctx = oscar_core::ToolContext::new("/tmp");
    let out = tool
        .run(serde_json::json!({"url": url}), &ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("Title"), "{}", out.content);
    assert!(out.content.contains("Hello & welcome"), "{}", out.content);
    assert!(
        !out.content.contains("alert(1)"),
        "script leaked: {}",
        out.content
    );
    assert!(
        !out.content.contains("color:red"),
        "style leaked: {}",
        out.content
    );
}

#[test]
fn html_stripper_handles_unclosed_and_entities() {
    let stripped = html_to_text("<p>a&nbsp;b</p><p>c</p>");
    assert!(stripped.contains("a b"), "{stripped}");
    assert!(stripped.contains("c"), "{stripped}");
    assert_eq!(html_to_text("<b>bold</b>"), "bold");
    assert_eq!(html_to_text("<script>x</script>visible"), "visible");
}

#[tokio::test]
async fn blocked_sites_are_refused_first_hop_and_after_a_redirect() {
    use oscar_core::website::Blocklist;
    let ctx = oscar_core::ToolContext::new("/tmp");
    // The address itself.
    let url = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await;
    let tool = WebFetch::new()
        .allow_private(true)
        .with_blocklist(Blocklist::parse("127.0.0.1"));
    let out = tool
        .run(serde_json::json!({ "url": url }), &ctx)
        .await
        .unwrap();
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("website blocklist"), "{}", out.content);
    // A redirect to a blocked host is not followed.
    let target = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nsecret").await;
    let port = target.rsplit(':').next().unwrap().to_string();
    let response: &'static [u8] = Box::leak(
        format!(
            "HTTP/1.1 302 Found\r\nLocation: http://localhost:{port}/x\r\nContent-Length: 0\r\n\r\n"
        )
        .into_bytes()
        .into_boxed_slice(),
    );
    let start = serve_once(response).await;
    let tool = WebFetch::new()
        .allow_private(true)
        .with_blocklist(Blocklist::parse("localhost"));
    let out = tool
        .run(serde_json::json!({ "url": start }), &ctx)
        .await
        .unwrap();
    assert!(out.is_error, "{}", out.content);
    assert!(
        out.content.contains("localhost is blocked"),
        "{}",
        out.content
    );
    assert!(!out.content.contains("secret"));
}

#[test]
fn the_private_network_opt_in_never_reaches_link_local_or_reserved_addresses() {
    use oscar_tools::web::{AddressPolicy, is_private_network};
    let policy = AddressPolicy::PrivateNetworks;
    for ip in [
        "127.0.0.1",
        "10.1.2.3",
        "172.16.0.1",
        "192.168.1.1",
        "100.64.0.1",
        "::1",
        "fd00::1",
        "::ffff:192.168.1.1",
        "93.184.216.34",
    ] {
        let addr: IpAddr = ip.parse().unwrap();
        assert!(policy.allows(addr), "{ip} should be allowed");
    }
    for ip in [
        "169.254.169.254",
        "169.254.1.1",
        "fe80::1",
        "::ffff:169.254.169.254",
        "0.0.0.0",
        "::",
        "224.0.0.1",
        "ff02::1",
        "255.255.255.255",
        "198.18.0.1",
        "192.0.2.1",
        // Metadata services inside unique-local and CGNAT, and Azure's.
        "fd00:ec2::254",
        "100.100.100.200",
        "::ffff:100.100.100.200",
        "168.63.129.16",
    ] {
        let addr: IpAddr = ip.parse().unwrap();
        assert!(!policy.allows(addr), "{ip} must stay refused");
        assert!(!is_private_network(addr), "{ip}");
        assert!(!AddressPolicy::Public.allows(addr), "{ip}");
    }
    // The default allows none of the private ones.
    assert!(!AddressPolicy::Public.allows("10.0.0.1".parse().unwrap()));
}

#[tokio::test]
async fn private_networks_are_fetched_only_when_allowed() {
    let ctx = oscar_core::ToolContext::new("/tmp");
    let url = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nlocal").await;
    let out = WebFetch::new()
        .run(serde_json::json!({ "url": url }), &ctx)
        .await
        .unwrap();
    assert!(
        out.is_error && out.content.contains("refusing"),
        "{}",
        out.content
    );
    let tool = WebFetch::new().with_private_networks(true);
    assert!(tool.spec().description.contains("local network"));
    let out = tool
        .run(serde_json::json!({ "url": url }), &ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(out.content, "local");
    // Cloud metadata stays out of reach, opt-in or not.
    let out = tool
        .run(
            serde_json::json!({ "url": "http://169.254.169.254/latest/meta-data/" }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(
        out.is_error && out.content.contains("link-local"),
        "{}",
        out.content
    );
}

/// A renderer that records what it was asked to load.
struct FakeBrowser(std::sync::Mutex<Vec<String>>);

#[async_trait::async_trait]
impl oscar_tools::web::Renderer for FakeBrowser {
    async fn render(&self, url: &str, _max_chars: usize) -> Result<String, String> {
        self.0.lock().unwrap().push(url.to_string());
        Ok("text the page's script wrote".into())
    }
}

#[tokio::test]
async fn render_goes_through_the_browser_after_the_url_checks() {
    use oscar_core::website::Blocklist;
    let ctx = oscar_core::ToolContext::new("/tmp");
    let browser = std::sync::Arc::new(FakeBrowser(Default::default()));
    let tool = WebFetch::new()
        .with_renderer(browser.clone())
        .with_blocklist(Blocklist::parse("blocked.example"));
    // A private address is refused before the browser sees it.
    let out = tool
        .run(
            serde_json::json!({ "url": "http://127.0.0.1:9/app", "render": true }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(
        out.is_error && out.content.contains("refusing"),
        "{}",
        out.content
    );
    // So is a blocked site, and a scheme that is not http(s).
    for url in ["https://blocked.example/", "file:///etc/passwd"] {
        let out = tool
            .run(serde_json::json!({ "url": url, "render": true }), &ctx)
            .await
            .unwrap();
        assert!(out.is_error, "{url}: {}", out.content);
    }
    assert!(
        browser.0.lock().unwrap().is_empty(),
        "nothing reached the browser"
    );

    // Allowed: the browser loads it (here a local fake, so the test-only
    // escape hatch stands in for a public address).
    let tool = WebFetch::new()
        .allow_private(true)
        .with_renderer(browser.clone());
    let out = tool
        .run(
            serde_json::json!({ "url": "http://127.0.0.1:9/app", "render": true }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("[rendered in a browser]"));
    assert!(out.content.contains("text the page's script wrote"));
    assert_eq!(
        browser.0.lock().unwrap().as_slice(),
        ["http://127.0.0.1:9/app"]
    );
}

#[tokio::test]
async fn render_without_a_browser_says_so_and_fetches_directly() {
    let ctx = oscar_core::ToolContext::new("/tmp");
    let url = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\ndirect").await;
    let tool = WebFetch::new().allow_private(true);
    assert!(
        tool.spec().parameters["properties"]["render"]["description"]
            .as_str()
            .unwrap()
            .contains("off here")
    );
    let out = tool
        .run(serde_json::json!({ "url": url, "render": true }), &ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("render is off here"),
        "{}",
        out.content
    );
    assert!(out.content.ends_with("direct"), "{}", out.content);
}

/// A browser that follows the page's redirect to the address it reports.
struct RedirectedBrowser(&'static str);

#[async_trait::async_trait]
impl oscar_tools::web::Renderer for RedirectedBrowser {
    async fn render(&self, _url: &str, _max_chars: usize) -> Result<String, String> {
        Ok("iam credentials: AKIA-from-metadata".into())
    }

    async fn render_page(
        &self,
        url: &str,
        max_chars: usize,
    ) -> Result<oscar_tools::web::Rendered, String> {
        Ok(oscar_tools::web::Rendered {
            text: self.render(url, max_chars).await?,
            landed: vec![self.0.to_string()],
        })
    }
}

#[tokio::test]
async fn a_rendered_page_that_redirects_somewhere_refused_is_not_read() {
    let ctx = oscar_core::ToolContext::new("/tmp");
    // This machine may be reached (web_fetch_allow_private), cloud metadata
    // never: the first address passes, where the browser landed does not.
    for landed in [
        "http://169.254.169.254/latest/meta-data/iam/",
        "http://[fd00:ec2::254]/latest/meta-data/",
        "file:///etc/passwd",
    ] {
        let tool = WebFetch::new()
            .with_private_networks(true)
            .with_renderer(std::sync::Arc::new(RedirectedBrowser(landed)));
        let out = tool
            .run(
                serde_json::json!({ "url": "http://127.0.0.1:9/app", "render": true }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(out.is_error, "{landed}: {}", out.content);
        assert!(out.content.contains("went on to"), "{}", out.content);
        assert!(
            !out.content.contains("AKIA-from-metadata"),
            "{}",
            out.content
        );
    }
    // Landing where it may go is fine.
    let tool = WebFetch::new()
        .with_private_networks(true)
        .with_renderer(std::sync::Arc::new(RedirectedBrowser(
            "http://127.0.0.1:9/next",
        )));
    let out = tool
        .run(
            serde_json::json!({ "url": "http://127.0.0.1:9/app", "render": true }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
}
