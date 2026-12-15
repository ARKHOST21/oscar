//! A provider that goes quiet cannot hold a turn: the reply has to start,
//! a stream has to keep sending bytes, and events (not just keep-alives)
//! have to keep coming, each within its limit. A `Retry-After` is honoured
//! by the retries. Local fake servers with short limits; nothing leaves the
//! machine. Every test here sets the same limits (they are per process).

use oscar_core::{CacheTtl, CompletionRequest, Message, Provider, ProviderError};
use oscar_providers::http::{Timeouts, set_timeouts};
use oscar_providers::{Anthropic, OpenAiCompat, Retrying};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod common;

fn short_limits() {
    set_timeouts(Timeouts {
        request: Some(Duration::from_secs(1)),
        stream_idle: Some(Duration::from_secs(2)),
    });
}

/// Read one request's head and body off `stream`; returns the body.
fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 65536];
    let end = loop {
        let n = stream.read(&mut tmp).unwrap_or(0);
        if n == 0 {
            return buf;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p;
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
    let len: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    while buf.len() < end + 4 + len {
        let n = stream.read(&mut tmp).unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    buf[end + 4..].to_vec()
}

/// A server that handles each connection with `handle` on its own thread.
fn raw(handle: impl Fn(TcpStream) + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = Arc::new(handle);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let handle = handle.clone();
            std::thread::spawn(move || handle(stream));
        }
    });
    url
}

fn request() -> CompletionRequest {
    CompletionRequest::new("m", vec![Message::user("hi")])
}

fn sink() -> oscar_core::DeltaSink {
    tokio::sync::mpsc::unbounded_channel().0
}

fn transport(result: Result<oscar_core::Completion, ProviderError>) -> String {
    match result {
        Err(ProviderError::Transport { message, .. }) => message,
        other => panic!(
            "expected a transport error, got {:?}",
            other.map(|c| c.message)
        ),
    }
}

#[tokio::test]
async fn a_reply_that_never_starts_times_out() {
    short_limits();
    let url = raw(|mut stream| {
        read_request(&mut stream);
        std::thread::sleep(Duration::from_secs(20));
    });
    let started = Instant::now();
    let error = transport(
        OpenAiCompat::new(url, "k")
            .complete(request(), sink())
            .await,
    );
    assert!(error.contains("request_timeout"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_stream_that_stops_sending_times_out() {
    short_limits();
    let url = raw(|mut stream| {
        read_request(&mut stream);
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
        );
        let first = "data: {\"choices\":[{\"delta\":{\"content\":\"hel\"}}]}\n\n";
        let _ = stream.write_all(format!("{:x}\r\n{first}\r\n", first.len()).as_bytes());
        let _ = stream.flush();
        std::thread::sleep(Duration::from_secs(20));
    });
    let started = Instant::now();
    let error = transport(
        OpenAiCompat::new(url, "k")
            .complete(request(), sink())
            .await,
    );
    assert!(
        error.contains("no data") || error.contains("stalled"),
        "{error}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_stream_of_keep_alives_alone_stalls() {
    short_limits();
    let url = raw(|mut stream| {
        read_request(&mut stream);
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
        );
        // A comment every 300 ms: bytes keep coming, no event ever does.
        for _ in 0..100 {
            let ping = ": PROCESSING\n\n";
            if stream
                .write_all(format!("{:x}\r\n{ping}\r\n", ping.len()).as_bytes())
                .is_err()
            {
                return;
            }
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(300));
        }
    });
    let started = Instant::now();
    let error = transport(Anthropic::new(url, "k").complete(request(), sink()).await);
    assert!(
        error.contains("stalled") && error.contains("stream_idle_timeout"),
        "{error}"
    );
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(1900) && took < Duration::from_secs(6),
        "{took:?}"
    );
}

#[tokio::test]
async fn a_stall_is_retried_like_a_dropped_connection() {
    short_limits();
    let attempts = Arc::new(AtomicUsize::new(0));
    let count = attempts.clone();
    let url = raw(move |mut stream| {
        read_request(&mut stream);
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_secs(20));
            return;
        }
        let body =
            "data: {\"choices\":[{\"delta\":{\"content\":\"second try\"}}]}\n\ndata: [DONE]\n\n";
        let _ = stream.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
    });
    let provider = Retrying::new(
        Arc::new(OpenAiCompat::new(url, "k")),
        vec![Duration::from_millis(10)],
    );
    let out = provider.complete(request(), sink()).await.unwrap();
    assert_eq!(out.message.content, "second try");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_rate_limit_without_retry_after_is_retried_after_the_pause() {
    short_limits();
    let seen = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let log = seen.clone();
    let (url, _) = common::serve(move |_| {
        let mut times = log.lock().unwrap();
        times.push(Instant::now());
        if times.len() == 1 {
            common::Reply {
                status: 429,
                content_type: "application/json",
                body: r#"{"error":"slow down"}"#.into(),
            }
        } else {
            common::Reply::sse(&[serde_json::json!({"choices":[{"delta":{"content":"ok"}}]})])
        }
    });
    let provider = Retrying::new(
        Arc::new(OpenAiCompat::new(url, "k")),
        vec![Duration::from_millis(10)],
    );
    let out = provider.complete(request(), sink()).await.unwrap();
    assert_eq!(out.message.content, "ok");
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_retry_after_header_reaches_the_error_and_the_retry() {
    short_limits();
    let attempts = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let log = attempts.clone();
    let url = raw(move |mut stream| {
        read_request(&mut stream);
        let n = {
            let mut times = log.lock().unwrap();
            times.push(Instant::now());
            times.len()
        };
        let reply = if n == 1 {
            let body = r#"{"error":{"type":"overloaded_error"}}"#;
            format!(
                "HTTP/1.1 429 Too Many\r\nRetry-After: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        } else {
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"after the wait\"}}]}\n\ndata: [DONE]\n\n";
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        };
        let _ = stream.write_all(reply.as_bytes());
    });
    // The error carries it.
    match OpenAiCompat::new(url.clone(), "k")
        .complete(request(), sink())
        .await
    {
        Err(e @ ProviderError::Http { status: 429, .. }) => {
            assert_eq!(e.retry_after(), Some(Duration::from_secs(1)));
        }
        other => panic!("{:?}", other.map(|c| c.message)),
    }
    attempts.lock().unwrap().clear();
    // And the retry waits for it, though its own pause is shorter.
    let provider = Retrying::new(
        Arc::new(OpenAiCompat::new(url, "k")),
        vec![Duration::from_millis(10)],
    );
    let out = provider.complete(request(), sink()).await.unwrap();
    assert_eq!(out.message.content, "after the wait");
    let times = attempts.lock().unwrap().clone();
    assert_eq!(times.len(), 2);
    assert!(
        times[1] - times[0] >= Duration::from_millis(950),
        "{:?}",
        times[1] - times[0]
    );
}

#[tokio::test]
async fn anthropic_caches_for_an_hour_when_asked() {
    short_limits();
    let (url, log) = common::serve(|_| {
        common::Reply::sse(&[
            serde_json::json!({"type":"message_start","message":{"usage":{"input_tokens":1}}}),
            serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}),
            serde_json::json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
        ])
    });
    let provider = Anthropic::new(url, "k");
    let mut long = CompletionRequest::new(
        "claude-sonnet-5",
        vec![Message::system("You are Oscar."), Message::user("hi")],
    );
    long.cache_ttl = CacheTtl::Long;
    provider.complete(long, sink()).await.unwrap();
    provider
        .complete(
            CompletionRequest::new(
                "claude-sonnet-5",
                vec![Message::system("You are Oscar."), Message::user("hi")],
            ),
            sink(),
        )
        .await
        .unwrap();
    let seen = log.lock().unwrap().clone();
    let first = seen[0].json().to_string();
    assert!(first.contains(r#""ttl":"1h""#), "{first}");
    assert_eq!(
        first.matches(r#""ttl":"1h""#).count(),
        first.matches("cache_control").count(),
        "every breakpoint the same lifetime"
    );
    let second = seen[1].json().to_string();
    assert!(
        second.contains("cache_control") && !second.contains("ttl"),
        "{second}"
    );
}

/// What a call wrote to the cache is counted as written for an hour when
/// its breakpoints asked for an hour, and only then: the two cost
/// differently. The other counts are the same either way.
#[tokio::test]
async fn anthropic_counts_the_writes_of_an_hour_cache_apart() {
    short_limits();
    let (url, _log) = common::serve(|_| {
        common::Reply::sse(&[
            serde_json::json!({"type":"message_start","message":{"usage":{"input_tokens":10,
                "cache_read_input_tokens":900,"cache_creation_input_tokens":90}}}),
            serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}),
            serde_json::json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}),
        ])
    });
    let provider = Anthropic::new(url, "k");
    let request = |ttl: CacheTtl, cache: bool| {
        let mut request = CompletionRequest::new(
            "claude-sonnet-5",
            vec![Message::system("You are Oscar."), Message::user("hi")],
        );
        request.cache_ttl = ttl;
        request.cache = cache;
        request
    };
    let hour = provider
        .complete(request(CacheTtl::Long, true), sink())
        .await
        .unwrap()
        .usage;
    assert_eq!(hour.cache_write_tokens, 90);
    assert_eq!(hour.cache_write_1h_tokens, 90);
    let five = provider
        .complete(request(CacheTtl::Short, true), sink())
        .await
        .unwrap()
        .usage;
    assert_eq!(five.cache_write_tokens, 90);
    assert_eq!(five.cache_write_1h_tokens, 0);
    // No breakpoints sent: nothing was asked to live an hour.
    let unmarked = provider
        .complete(request(CacheTtl::Long, false), sink())
        .await
        .unwrap()
        .usage;
    assert_eq!(unmarked.cache_write_1h_tokens, 0);
    for usage in [hour, five, unmarked] {
        assert_eq!(usage.prompt_tokens, 1_000, "every input token");
        assert_eq!(usage.cached_tokens, 900);
        assert_eq!(usage.cache_write_tokens, 90);
        assert_eq!(usage.completion_tokens, 4);
    }
    // A turn of both calls costs each call's writes at their own price:
    // Sonnet 5 at $2 input, $0.20 read, $10 output; five minutes' writes
    // $2.50, an hour's $4.
    let mut turn = hour;
    turn.add(five);
    let cost = oscar_core::cost_usd("claude-sonnet-5", turn).unwrap();
    let each = (10.0 * 2.0 + 900.0 * 0.2 + 4.0 * 10.0) / 1e6;
    let expected = 2.0 * each + (90.0 * 2.5 + 90.0 * 4.0) / 1e6;
    assert!((cost - expected).abs() < 1e-12, "{cost} {expected}");
}

/// A reply that says itself how much it wrote for each lifetime is taken at
/// its word, whatever the request asked for: Anthropic's does, in
/// `usage.cache_creation`.
#[tokio::test]
async fn anthropic_reads_the_lifetimes_a_reply_reports() {
    short_limits();
    // The system prompt picks the usage the server reports.
    let (url, _log) = common::serve(|seen| {
        let body = seen.json().to_string();
        let (start, end) = if body.contains("searched") {
            // The provider's own search wrote 30 more, for five minutes,
            // after the split was sent: only the count of writes grows.
            (
                serde_json::json!({"cache_creation_input_tokens":90,"cache_creation":
                    {"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":90}}),
                serde_json::json!({"output_tokens":4,"input_tokens":10,
                    "cache_read_input_tokens":900,"cache_creation_input_tokens":120}),
            )
        } else if body.contains("recounted") {
            // The same, with the final counts split again.
            (
                serde_json::json!({"cache_creation_input_tokens":90,"cache_creation":
                    {"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":90}}),
                serde_json::json!({"output_tokens":4,"cache_creation_input_tokens":120,
                    "cache_creation":
                    {"ephemeral_5m_input_tokens":30,"ephemeral_1h_input_tokens":90}}),
            )
        } else if body.contains("ignored") {
            // An endpoint that wrote for five minutes whatever was asked.
            (
                serde_json::json!({"cache_creation_input_tokens":90,"cache_creation":
                    {"ephemeral_5m_input_tokens":90,"ephemeral_1h_input_tokens":0}}),
                serde_json::json!({"output_tokens":4}),
            )
        } else if body.contains("mixed") {
            (
                serde_json::json!({"cache_creation_input_tokens":90,"cache_creation":
                    {"ephemeral_5m_input_tokens":20,"ephemeral_1h_input_tokens":70}}),
                serde_json::json!({"output_tokens":4}),
            )
        } else {
            // A split that does not add up to the writes says nothing.
            (
                serde_json::json!({"cache_creation_input_tokens":90,"cache_creation":
                    {"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":0}}),
                serde_json::json!({"output_tokens":4}),
            )
        };
        let mut usage = serde_json::json!({"input_tokens":10,"cache_read_input_tokens":900});
        for (key, value) in start.as_object().unwrap() {
            usage[key] = value.clone();
        }
        common::Reply::sse(&[
            serde_json::json!({"type":"message_start","message":{"usage":usage}}),
            serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}),
            serde_json::json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":end}),
        ])
    });
    let provider = Anthropic::new(url, "k");
    let request = |system: &str, ttl: CacheTtl| {
        let mut request = CompletionRequest::new(
            "claude-sonnet-5",
            vec![Message::system(system), Message::user("hi")],
        );
        request.cache_ttl = ttl;
        request
    };
    // (every write, the hour's part of them)
    let mut writes = Vec::new();
    for (system, ttl) in [
        ("searched", CacheTtl::Long),
        ("recounted", CacheTtl::Long),
        ("ignored", CacheTtl::Long),
        ("mixed", CacheTtl::Long),
        ("mixed", CacheTtl::Short),
        ("odd", CacheTtl::Long),
        ("odd", CacheTtl::Short),
    ] {
        let usage = provider
            .complete(request(system, ttl), sink())
            .await
            .unwrap()
            .usage;
        writes.push((usage.cache_write_tokens, usage.cache_write_1h_tokens));
    }
    assert_eq!(writes[0], (120, 90), "a search's writes are not an hour's");
    assert_eq!(writes[1], (120, 90), "the same, said twice");
    assert_eq!(writes[2], (90, 0), "the reply says five minutes");
    assert_eq!(writes[3], (90, 70), "the reply's own split");
    assert_eq!(writes[4], (90, 70), "the reply's own split");
    // Nothing usable said: the lifetime the request asked for decides.
    assert_eq!(writes[5], (90, 90));
    assert_eq!(writes[6], (90, 0));
}

/// The same for an Anthropic model behind a router that passes the
/// markers on; an endpoint that gets no markers has no hour's writes.
#[tokio::test]
async fn a_router_counts_the_writes_of_an_hour_cache_apart() {
    short_limits();
    let (url, _log) = common::serve(|_| common::Reply {
        status: 200,
        content_type: "text/event-stream",
        body: format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            serde_json::json!({"choices":[{"delta":{"content":"hi"}}]}),
            serde_json::json!({"choices":[],"usage":{"prompt_tokens":1000,"completion_tokens":4,
                "prompt_tokens_details":{"cached_tokens":900,"cache_write_tokens":90}}}),
        ),
    });
    let request = |ttl: CacheTtl| {
        let mut request = CompletionRequest::new(
            "anthropic/claude-sonnet-4.5",
            vec![Message::system("You are Oscar."), Message::user("hi")],
        );
        request.cache_ttl = ttl;
        request
    };
    let router = OpenAiCompat::new(url.clone(), "k").with_cache_markers(true);
    let hour = router
        .complete(request(CacheTtl::Long), sink())
        .await
        .unwrap()
        .usage;
    assert_eq!(hour.cache_write_tokens, 90);
    assert_eq!(hour.cache_write_1h_tokens, 90);
    let five = router
        .complete(request(CacheTtl::Short), sink())
        .await
        .unwrap()
        .usage;
    assert_eq!(five.cache_write_tokens, 90);
    assert_eq!(five.cache_write_1h_tokens, 0);
    let plain = OpenAiCompat::new(url, "k")
        .complete(request(CacheTtl::Long), sink())
        .await
        .unwrap()
        .usage;
    assert_eq!(plain.cache_write_1h_tokens, 0);
    // Caching switched off: the router gets no markers either.
    let mut off = request(CacheTtl::Long);
    off.cache = false;
    let off = router.complete(off, sink()).await.unwrap().usage;
    assert_eq!(off.cache_write_1h_tokens, 0);
    for usage in [hour, five, plain, off] {
        assert_eq!(usage.prompt_tokens, 1_000);
        assert_eq!(usage.cached_tokens, 900);
        assert_eq!(usage.cache_write_tokens, 90);
        assert_eq!(usage.completion_tokens, 4);
    }

    // A reply that comes whole, not as a stream, is counted the same way.
    let (url, _log) = common::serve(|_| {
        common::Reply::json(
            200,
            serde_json::json!({"choices":[{"message":{"role":"assistant","content":"hi"},
                "finish_reason":"stop"}],
                "usage":{"prompt_tokens":1000,"completion_tokens":4,
                "prompt_tokens_details":{"cached_tokens":900,"cache_write_tokens":90}}}),
        )
    });
    let whole = OpenAiCompat::new(url, "k")
        .with_cache_markers(true)
        .with_streaming(false);
    let hour = whole
        .complete(request(CacheTtl::Long), sink())
        .await
        .unwrap()
        .usage;
    assert_eq!(
        (hour.cache_write_tokens, hour.cache_write_1h_tokens),
        (90, 90)
    );
    let five = whole
        .complete(request(CacheTtl::Short), sink())
        .await
        .unwrap()
        .usage;
    assert_eq!(
        (five.cache_write_tokens, five.cache_write_1h_tokens),
        (90, 0)
    );
}
