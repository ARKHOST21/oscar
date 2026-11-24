//! Requests a web page could make. A page in the user's browser can POST to
//! a loopback server without a preflight (a `text/plain` body, a form), and
//! a page whose name was rebound to 127.0.0.1 (DNS rebinding) can even read
//! the replies. So, before anything else:
//! - on a loopback address the `Host` header must name this machine (a
//!   rebound page sends its own name);
//! - a request with an `Origin` (or, without one, a `Referer`) from anywhere
//!   but this server is refused: no web page uses this API;
//! - a request with a body must say it is JSON (`Content-Type:
//!   application/json`), and one without a body may not say it is anything
//!   else, which takes away the simple (preflight-free) requests.

use hyper::header::HeaderMap;
use std::net::SocketAddr;

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// The `Host` values that name this loopback server.
fn loopback_hosts(local: &SocketAddr) -> Vec<String> {
    let port = local.port();
    let mut allowed = vec![
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
        local.to_string(),
    ];
    if port == 80 {
        allowed.extend(["127.0.0.1".into(), "localhost".into(), "[::1]".into()]);
    }
    allowed
}

/// `scheme://authority/...` → `authority`; `None` for anything else
/// (`null`, a bare word).
fn authority(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    Some(rest.split(['/', '?', '#']).next().unwrap_or(rest))
}

/// Why the request is refused (HTTP status, message), or `None`.
pub(crate) fn refusal(
    local: &SocketAddr,
    method: &hyper::Method,
    headers: &HeaderMap,
    has_body: bool,
) -> Option<(hyper::StatusCode, String)> {
    use hyper::StatusCode;
    let host = header(headers, "host").map(str::trim);
    if local.ip().is_loopback() {
        let named = host.is_some_and(|h| {
            loopback_hosts(local)
                .iter()
                .any(|a| a.eq_ignore_ascii_case(h))
        });
        if !named {
            return Some((
                StatusCode::FORBIDDEN,
                "this server listens on loopback and answers only requests for 127.0.0.1, \
                 localhost or [::1] (the Host header names another site)"
                    .into(),
            ));
        }
    }
    if let Some(source) = header(headers, "origin").or_else(|| header(headers, "referer")) {
        let same = match (authority(source.trim()), host) {
            (Some(a), Some(h)) => a.eq_ignore_ascii_case(h),
            _ => false,
        };
        if !same {
            return Some((
                StatusCode::FORBIDDEN,
                "requests from web pages are refused (the Origin is another site)".into(),
            ));
        }
    }
    if matches!(
        *method,
        hyper::Method::POST | hyper::Method::PUT | hyper::Method::PATCH | hyper::Method::DELETE
    ) {
        let declared = header(headers, "content-type").map(|v| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        });
        let json = declared.as_deref() == Some("application/json");
        if (has_body && !json) || (!has_body && declared.is_some() && !json) {
            return Some((
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "send the body as JSON with Content-Type: application/json".into(),
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::{Method, StatusCode};

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (k, v) in pairs {
            map.insert(*k, v.parse().unwrap());
        }
        map
    }

    #[test]
    fn rebound_names_foreign_origins_and_simple_posts_are_refused() {
        let local: SocketAddr = "127.0.0.1:8642".parse().unwrap();
        let ok = headers(&[
            ("host", "127.0.0.1:8642"),
            ("content-type", "application/json"),
        ]);
        assert!(refusal(&local, &Method::POST, &ok, true).is_none());
        let rebound = headers(&[("host", "evil.example:8642")]);
        assert_eq!(
            refusal(&local, &Method::GET, &rebound, false).map(|r| r.0),
            Some(StatusCode::FORBIDDEN)
        );
        let foreign = headers(&[
            ("host", "localhost:8642"),
            ("origin", "https://evil.example"),
            ("content-type", "application/json"),
        ]);
        assert_eq!(
            refusal(&local, &Method::POST, &foreign, true).map(|r| r.0),
            Some(StatusCode::FORBIDDEN)
        );
        let null = headers(&[("host", "localhost:8642"), ("origin", "null")]);
        assert!(refusal(&local, &Method::GET, &null, false).is_some());
        let plain = headers(&[("host", "localhost:8642"), ("content-type", "text/plain")]);
        assert_eq!(
            refusal(&local, &Method::POST, &plain, true).map(|r| r.0),
            Some(StatusCode::UNSUPPORTED_MEDIA_TYPE)
        );
        assert!(refusal(&local, &Method::POST, &plain, false).is_some());
        let none = headers(&[("host", "localhost:8642")]);
        assert!(refusal(&local, &Method::POST, &none, true).is_some());
        // No body and no type (`curl -X DELETE`, `POST …/stop`): fine.
        assert!(refusal(&local, &Method::DELETE, &none, false).is_none());
        let charset = headers(&[
            ("host", "[::1]:8642"),
            ("content-type", "application/json; charset=utf-8"),
        ]);
        assert!(refusal(&local, &Method::POST, &charset, true).is_none());
    }

    #[test]
    fn a_public_server_checks_the_origin_but_not_the_host() {
        let local: SocketAddr = "0.0.0.0:8642".parse().unwrap();
        let proxied = headers(&[("host", "api.example.org")]);
        assert!(refusal(&local, &Method::GET, &proxied, false).is_none());
        let foreign = headers(&[
            ("host", "api.example.org"),
            ("origin", "https://evil.example"),
        ]);
        assert!(refusal(&local, &Method::GET, &foreign, false).is_some());
    }
}
