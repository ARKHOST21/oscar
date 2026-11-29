//! A platform's websocket through its proxy setting (`DISCORD_PROXY`,
//! `SLACK_PROXY`): a TCP tunnel opened by an HTTP proxy (`CONNECT`) or a
//! SOCKS5 proxy, over which TLS and the websocket run as usual. REST calls
//! use reqwest's own proxy support. Errors name the setting, never the
//! proxy URL (it may hold a password).

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// A proxy URL, taken apart.
#[derive(Debug, PartialEq, Eq)]
pub struct ProxyUrl {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub user: Option<(String, String)>,
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = bytes.get(i + 1..i + 3)
            && let Ok(hex) = std::str::from_utf8(hex)
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// `host[:port]`, with `[v6]` hosts; `default` when there is no port.
fn host_port(text: &str, default: u16) -> Option<(String, u16)> {
    if let Some(rest) = text.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None => default,
        };
        return Some((host.to_string(), port));
    }
    match text.rsplit_once(':') {
        Some((host, port)) => Some((host.to_string(), port.parse().ok()?)),
        None => Some((text.to_string(), default)),
    }
}

pub fn parse_proxy(url: &str) -> Result<ProxyUrl, String> {
    crate::check_proxy_url(url)?;
    let (scheme, rest) = url.trim().split_once("://").unwrap_or(("", url));
    let scheme = scheme.to_ascii_lowercase();
    let rest = rest.split('/').next().unwrap_or("");
    let (user, place) = match rest.rsplit_once('@') {
        Some((user, place)) => {
            let (name, pass) = user.split_once(':').unwrap_or((user, ""));
            (Some((decode(name), decode(pass))), place)
        }
        None => (None, rest),
    };
    let default = if scheme.starts_with("socks") {
        1080
    } else {
        8080
    };
    let (host, port) = host_port(place, default).ok_or("the proxy URL has a bad port")?;
    Ok(ProxyUrl {
        scheme,
        host,
        port,
        user,
    })
}

/// The host and port a `ws://` or `wss://` URL connects to.
fn target_of(url: &str) -> Result<(String, u16), String> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| "the websocket URL is not a URL".to_string())?;
    let default = if scheme.eq_ignore_ascii_case("ws") {
        80
    } else {
        443
    };
    let place = rest.split(['/', '?']).next().unwrap_or("");
    host_port(place, default).ok_or_else(|| "the websocket URL has a bad port".into())
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A TCP connection to the host of `target` (a websocket URL), through the
/// proxy at `proxy`; `var` names the setting in errors (`DISCORD_PROXY`).
pub async fn tunnel(proxy: &str, var: &str, target: &str) -> Result<TcpStream, String> {
    let proxy = parse_proxy(proxy).map_err(|why| format!("{var}: {why}"))?;
    let (host, port) = target_of(target)?;
    match proxy.scheme.as_str() {
        "socks5" | "socks5h" => {
            let at = (proxy.host.as_str(), proxy.port);
            let stream = match &proxy.user {
                Some((name, pass)) => {
                    tokio_socks::tcp::Socks5Stream::connect_with_password(
                        at,
                        (host.as_str(), port),
                        name,
                        pass,
                    )
                    .await
                }
                None => tokio_socks::tcp::Socks5Stream::connect(at, (host.as_str(), port)).await,
            }
            .map_err(|e| format!("the SOCKS5 proxy ({var}) refused the tunnel: {e}"))?;
            Ok(stream.into_inner())
        }
        "http" => {
            let mut stream = TcpStream::connect((proxy.host.as_str(), proxy.port))
                .await
                .map_err(|e| format!("cannot reach the proxy ({var}): {e}"))?;
            let authority = if host.contains(':') {
                format!("[{host}]:{port}")
            } else {
                format!("{host}:{port}")
            };
            let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
            if let Some((name, pass)) = &proxy.user {
                request.push_str(&format!(
                    "Proxy-Authorization: Basic {}\r\n",
                    base64(format!("{name}:{pass}").as_bytes())
                ));
            }
            request.push_str("\r\n");
            stream
                .write_all(request.as_bytes())
                .await
                .map_err(|e| format!("the proxy ({var}) closed the tunnel: {e}"))?;
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            // Byte by byte, so nothing of the tunnel's own traffic is read.
            while !head.ends_with(b"\r\n\r\n") {
                if head.len() > 8192 {
                    return Err(format!("the proxy ({var}) sent a bad answer"));
                }
                let n = stream
                    .read(&mut byte)
                    .await
                    .map_err(|e| format!("the proxy ({var}) closed the tunnel: {e}"))?;
                if n == 0 {
                    return Err(format!("the proxy ({var}) closed the tunnel"));
                }
                head.push(byte[0]);
            }
            let status = String::from_utf8_lossy(&head)
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1).map(str::to_string))
                .unwrap_or_default();
            if status != "200" {
                return Err(format!(
                    "the proxy ({var}) refused the tunnel (HTTP {status})"
                ));
            }
            Ok(stream)
        }
        _ => Err(format!(
            "{var}: the websocket goes through http:// or socks5:// proxies (an https:// \
             proxy works for REST calls only)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_urls_and_targets_are_taken_apart() {
        assert_eq!(
            parse_proxy("socks5://u%40x:p%3Aw@127.0.0.1:1081").unwrap(),
            ProxyUrl {
                scheme: "socks5".into(),
                host: "127.0.0.1".into(),
                port: 1081,
                user: Some(("u@x".into(), "p:w".into())),
            }
        );
        assert_eq!(parse_proxy("http://proxy.lan").unwrap().port, 8080);
        assert_eq!(parse_proxy("socks5h://[::1]").unwrap().host, "::1");
        assert!(parse_proxy("ftp://x").is_err());
        assert_eq!(
            target_of("wss://gateway.discord.gg/?v=10").unwrap(),
            ("gateway.discord.gg".into(), 443)
        );
        assert_eq!(
            target_of("ws://127.0.0.1:9000/").unwrap(),
            ("127.0.0.1".into(), 9000)
        );
        assert_eq!(base64(b"user:pass"), "dXNlcjpwYXNz");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"a"), "YQ==");
    }

    #[tokio::test]
    async fn an_http_proxy_opens_the_tunnel_with_connect() {
        // A proxy that answers CONNECT and then echoes what it receives.
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = proxy.local_addr().unwrap();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            let (mut s, _) = proxy.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let n = s.read(&mut buf).await.unwrap();
            *log.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).to_string();
            s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .await
                .unwrap();
            let n = s.read(&mut buf).await.unwrap();
            s.write_all(&buf[..n]).await.unwrap();
        });
        let mut tcp = tunnel(
            &format!("http://me:secret@{addr}"),
            "DISCORD_PROXY",
            "wss://gateway.example:443/?v=10",
        )
        .await
        .unwrap();
        tcp.write_all(b"ping").await.unwrap();
        let mut back = [0u8; 4];
        tcp.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"ping");
        let request = seen.lock().unwrap().clone();
        assert!(
            request.starts_with("CONNECT gateway.example:443 HTTP/1.1"),
            "{request}"
        );
        assert!(request.contains("Proxy-Authorization: Basic bWU6c2VjcmV0"));
    }

    #[tokio::test]
    async fn a_refused_tunnel_says_so_without_the_url() {
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = proxy.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = proxy.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let _ = s
                .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                .await;
        });
        let err = tunnel(
            &format!("http://me:hunter2@{addr}"),
            "SLACK_PROXY",
            "wss://x.example/",
        )
        .await
        .unwrap_err();
        assert!(err.contains("407") && err.contains("SLACK_PROXY"), "{err}");
        assert!(!err.contains("hunter2"), "{err}");
        let err = tunnel("https://p.example", "DISCORD_PROXY", "wss://x.example/")
            .await
            .unwrap_err();
        assert!(err.contains("REST calls only"), "{err}");
    }
}
