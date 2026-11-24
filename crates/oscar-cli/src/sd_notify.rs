//! systemd readiness and liveness for `oscar gateway serve`.
//!
//! Under systemd with `Type=notify` (the unit `oscar gateway install`
//! writes), the gateway says `READY=1` once it is up and, when the unit has
//! `WatchdogSec=` (`$WATCHDOG_USEC`), `WATCHDOG=1` at half that interval
//! from a task on the gateway's own runtime: a gateway whose runtime is
//! stuck stops pinging and systemd restarts it. `STOPPING=1` goes out when
//! it drains. Messages are datagrams to `$NOTIFY_SOCKET` (a path, or `@…`
//! for an abstract socket) sent with the standard library's `UnixDatagram`.
//! Outside systemd (no `$NOTIFY_SOCKET`) nothing happens.

use std::os::unix::net::UnixDatagram;
use std::time::Duration;

/// Where notifications go, from `$NOTIFY_SOCKET`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Socket {
    Path(std::path::PathBuf),
    /// An abstract socket (`@name`).
    Abstract(Vec<u8>),
}

impl Socket {
    /// The socket `$NOTIFY_SOCKET` names, if any.
    pub fn from_env() -> Option<Self> {
        Self::parse(&std::env::var_os("NOTIFY_SOCKET")?.to_string_lossy())
    }

    pub fn parse(value: &str) -> Option<Self> {
        if value.is_empty() {
            return None;
        }
        if let Some(name) = value.strip_prefix('@') {
            return Some(Self::Abstract(name.as_bytes().to_vec()));
        }
        value
            .starts_with('/')
            .then(|| Self::Path(std::path::PathBuf::from(value)))
    }

    /// Send one notification (`READY=1`, `WATCHDOG=1`, …).
    pub fn send(&self, message: &str) -> std::io::Result<()> {
        let socket = UnixDatagram::unbound()?;
        match self {
            Self::Path(path) => socket.send_to(message.as_bytes(), path).map(|_| ()),
            Self::Abstract(name) => {
                #[cfg(target_os = "linux")]
                {
                    use std::os::linux::net::SocketAddrExt;
                    let addr = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
                    socket.send_to_addr(message.as_bytes(), &addr).map(|_| ())
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = name;
                    Err(std::io::Error::other("abstract sockets need Linux"))
                }
            }
        }
    }
}

/// The watchdog interval systemd asks for (`$WATCHDOG_USEC`), when it is
/// meant for this process (`$WATCHDOG_PID` unset or ours).
pub fn watchdog_interval(usec: Option<&str>, pid: Option<&str>) -> Option<Duration> {
    if let Some(pid) = pid
        && pid.trim().parse::<u32>().ok() != Some(std::process::id())
    {
        return None;
    }
    let usec = usec?.trim().parse::<u64>().ok().filter(|n| *n > 0)?;
    Some(Duration::from_micros(usec))
}

/// Tell systemd the gateway is ready and, when it watches, keep telling it
/// the gateway is alive. Nothing outside systemd. Returns the socket, for
/// [`stopping`].
pub fn ready() -> Option<Socket> {
    let socket = Socket::from_env()?;
    if let Err(e) = socket.send("READY=1\nSTATUS=serving chats") {
        tracing::warn!("systemd notification failed: {e}");
        return None;
    }
    let usec = std::env::var("WATCHDOG_USEC").ok();
    let pid = std::env::var("WATCHDOG_PID").ok();
    if let Some(interval) = watchdog_interval(usec.as_deref(), pid.as_deref()) {
        let every = (interval / 2).max(Duration::from_millis(500));
        let pinger = socket.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                if let Err(e) = pinger.send("WATCHDOG=1") {
                    tracing::warn!("systemd watchdog ping failed: {e}");
                }
            }
        });
        tracing::info!(
            "systemd watchdog: pinging every {}s",
            every.as_secs_f32().round()
        );
    }
    Some(socket)
}

/// Tell systemd the gateway is stopping.
pub fn stopping(socket: Option<&Socket>) {
    if let Some(socket) = socket {
        let _ = socket.send("STOPPING=1");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_socket_and_the_interval_are_read_from_the_environment_values() {
        assert_eq!(
            Socket::parse("/run/systemd/notify"),
            Some(Socket::Path("/run/systemd/notify".into()))
        );
        assert_eq!(
            Socket::parse("@/org/freedesktop/systemd1/notify"),
            Some(Socket::Abstract(
                b"/org/freedesktop/systemd1/notify".to_vec()
            ))
        );
        assert_eq!(Socket::parse(""), None);
        assert_eq!(Socket::parse("relative/path"), None);
        let ours = std::process::id().to_string();
        assert_eq!(
            watchdog_interval(Some("120000000"), Some(&ours)),
            Some(Duration::from_secs(120))
        );
        assert_eq!(
            watchdog_interval(Some("120000000"), None),
            Some(Duration::from_secs(120))
        );
        assert_eq!(watchdog_interval(Some("120000000"), Some("1")), None);
        assert_eq!(watchdog_interval(Some("0"), None), None);
        assert_eq!(watchdog_interval(None, None), None);
    }

    #[test]
    fn notifications_reach_a_datagram_socket() {
        let dir = oscar_testkit::TempDir::new("sdnotify");
        let path = dir.join("notify");
        let listener = UnixDatagram::bind(&path).unwrap();
        listener
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let socket = Socket::Path(path);
        socket.send("READY=1").unwrap();
        socket.send("WATCHDOG=1").unwrap();
        let mut buf = [0u8; 64];
        let n = listener.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"READY=1");
        let n = listener.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"WATCHDOG=1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn abstract_sockets_work_too() {
        use std::os::linux::net::SocketAddrExt;
        let name = format!("oscar-sdnotify-test-{}", std::process::id());
        let addr = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
        let listener = UnixDatagram::bind_addr(&addr).unwrap();
        listener
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        Socket::parse(&format!("@{name}"))
            .unwrap()
            .send("READY=1")
            .unwrap();
        let mut buf = [0u8; 16];
        let n = listener.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"READY=1");
    }
}
