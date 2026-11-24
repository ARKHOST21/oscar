//! Navigation policy, mirroring `web_fetch`: only http(s) (plus
//! `about:blank`), and no private, loopback or link-local hosts unless the
//! configuration allows them.
//!
//! What this does NOT cover. The check runs once, on the URL handed to `open`
//! (and to raw `Page.navigate` / `Target.createTarget` through `cdp`), before
//! the browser is told to go there. The browser then does its own DNS lookup,
//! so a rebinding host can answer differently. HTTP redirects, subresources
//! (images, scripts, fetch/XHR, iframes), links the model clicks, form
//! submissions, script-initiated navigations and anything run through `js`
//! are not checked at all. Closing those gaps would need request interception
//! (CDP `Fetch` domain) with our own resolver; this tool does not attempt it.
//! The browser tool is approval-gated for that reason, like `web_fetch`.

use oscar_tools::web::is_public;
use std::net::{IpAddr, SocketAddr};

/// Check a navigation target. Returns the URL to navigate to, or a message
/// the model can act on.
pub async fn check_url(raw: &str, allow_private: bool) -> Result<String, String> {
    check_url_with(
        raw,
        allow_private,
        &oscar_core::website::Blocklist::process_default(),
    )
    .await
}

/// [`check_url`] with this website blocklist instead of the process's
/// `website_blocklist`.
pub async fn check_url_with(
    raw: &str,
    allow_private: bool,
    blocklist: &oscar_core::website::Blocklist,
) -> Result<String, String> {
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("about:blank") {
        return Ok("about:blank".to_string());
    }
    let url = url::Url::parse(raw).map_err(|e| match e {
        url::ParseError::RelativeUrlWithoutBase => {
            format!("invalid URL '{raw}': include the scheme, e.g. https://{raw}")
        }
        other => format!("invalid URL '{raw}': {other}"),
    })?;
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "scheme '{other}:' is not allowed; only http, https and about:blank"
            ));
        }
    }
    if let Some(host) = url.host_str()
        && let Some(rule) = blocklist.blocking(host)
    {
        return Err(format!(
            "navigation refused: {}",
            oscar_core::website::blocked_message(host, rule)
        ));
    }
    let port = url.port_or_known_default().unwrap_or(80);
    let addrs: Vec<IpAddr> = match url.host() {
        None => return Err("URL has no host".to_string()),
        Some(url::Host::Ipv4(ip)) => vec![IpAddr::V4(ip)],
        Some(url::Host::Ipv6(ip)) => vec![IpAddr::V6(ip)],
        Some(url::Host::Domain(domain)) => {
            if allow_private {
                // Nothing to enforce; let the browser resolve (and report) it.
                return Ok(url.to_string());
            }
            tokio::net::lookup_host((domain, port))
                .await
                .map_err(|e| format!("cannot resolve {domain}: {e}"))?
                .map(|a: SocketAddr| a.ip())
                .collect()
        }
    };
    if addrs.is_empty() {
        return Err(format!(
            "no addresses for {}",
            url.host_str().unwrap_or_default()
        ));
    }
    if !allow_private && let Some(bad) = addrs.iter().find(|ip| !is_public(**ip)) {
        return Err(format!(
            "refusing to open {}: {bad} is not a public address \
             (private, loopback and link-local hosts are blocked)",
            url.host_str().unwrap_or_default()
        ));
    }
    Ok(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn schemes_and_hosts() {
        assert_eq!(
            check_url("about:blank", false).await.unwrap(),
            "about:blank"
        );
        assert_eq!(
            check_url("http://93.184.215.14/x", false).await.unwrap(),
            "http://93.184.215.14/x"
        );
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,hi",
            "chrome://settings",
            "about:config",
            "ftp://93.184.215.14/",
            "view-source:http://93.184.215.14/",
        ] {
            let err = check_url(bad, true).await.unwrap_err();
            assert!(err.contains("not allowed"), "{bad}: {err}");
        }
        for private in [
            "http://127.0.0.1:8080/",
            "http://10.1.2.3/",
            "http://169.254.169.254/latest/meta-data",
            "http://[::1]/",
            "http://[::ffff:192.168.0.1]/",
            "http://localhost/",
        ] {
            let err = check_url(private, false).await.unwrap_err();
            assert!(err.contains("not a public address"), "{private}: {err}");
            assert!(check_url(private, true).await.is_ok(), "{private}");
        }
        assert!(
            check_url("example.com", false)
                .await
                .unwrap_err()
                .contains("include the scheme")
        );
    }

    #[tokio::test]
    async fn blocked_sites_are_refused_before_navigation() {
        let list = oscar_core::website::Blocklist::parse("blocked.example, *.internal.test");
        for url in [
            "https://blocked.example/login",
            "http://www.blocked.example",
            "https://git.internal.test/",
        ] {
            let err = check_url_with(url, true, &list).await.unwrap_err();
            assert!(
                err.starts_with("navigation refused") && err.contains("website blocklist"),
                "{url}: {err}"
            );
        }
        assert!(
            check_url_with("http://93.184.215.14/", false, &list)
                .await
                .is_ok()
        );
        assert_eq!(
            check_url_with("about:blank", false, &list).await.unwrap(),
            "about:blank"
        );
    }
}
