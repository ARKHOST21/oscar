//! An approval prompt the platform cannot take for a moment (it timed out,
//! or answered with a server error) is posted again, as the same message,
//! until the time to answer it is up. One the platform refuses outright is
//! a refusal at once.

use async_trait::async_trait;
use oscar_gateway::{Access, Approval, Approvals, GatewayError, Resolve, Transport};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A room behind a platform that keys its messages the way Matrix does
/// (the same key twice is the same message), and fails the next sends as
/// told.
#[derive(Clone, Default)]
struct Flaky {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    /// What the next sends meet, in order: an error, and whether the
    /// message arrived all the same (an answer lost on the way back).
    trouble: Vec<(GatewayError, bool)>,
    /// Every key a send came with.
    keys: Vec<String>,
    /// The messages in the room, by key.
    posted: HashMap<String, String>,
    /// Plain messages (the notes said beside the turn).
    notes: Vec<String>,
}

impl Flaky {
    fn failing(trouble: Vec<(GatewayError, bool)>) -> Self {
        let room = Self::default();
        room.state.lock().unwrap().trouble = trouble;
        room
    }
    fn keys(&self) -> Vec<String> {
        self.state.lock().unwrap().keys.clone()
    }
    fn posted(&self) -> usize {
        self.state.lock().unwrap().posted.len()
    }
    async fn told(&self, what: &str) -> bool {
        for _ in 0..100 {
            if self
                .state
                .lock()
                .unwrap()
                .notes
                .iter()
                .any(|n| n.contains(what))
            {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }
}

#[async_trait]
impl Transport for Flaky {
    async fn send(&self, _room: &str, text: &str) -> Result<String, GatewayError> {
        self.state.lock().unwrap().notes.push(text.to_string());
        Ok("$note".into())
    }

    async fn send_keyed(&self, _room: &str, text: &str, key: &str) -> Result<String, GatewayError> {
        let mut state = self.state.lock().unwrap();
        state.keys.push(key.to_string());
        let trouble = (!state.trouble.is_empty()).then(|| state.trouble.remove(0));
        if let Some((error, arrived)) = trouble {
            if arrived {
                state.posted.insert(key.to_string(), text.to_string());
            }
            return Err(error);
        }
        state.posted.insert(key.to_string(), text.to_string());
        Ok(format!("${key}"))
    }
}

fn down() -> GatewayError {
    GatewayError::Unavailable("matrix returned HTTP 502: 502 Bad Gateway".into())
}

fn access() -> Access {
    let mut access = Access::default();
    access.allowed_users.insert("@alice:test".into());
    access
}

/// Answer the prompt waiting in `!r` once it is there.
async fn approve(approvals: &Approvals) -> Resolve {
    for _ in 0..400 {
        if let Some(target) = approvals.pending_for_room("!r") {
            return approvals.resolve(&access(), "!r", "@alice:test", &target, true);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no prompt waited for an answer");
}

#[tokio::test]
async fn a_prompt_the_platform_could_not_take_for_a_moment_is_posted_again_and_answered() {
    let room = Flaky::failing(vec![(down(), false)]);
    let approvals = Approvals::new(Arc::new(room.clone()), Duration::from_secs(60));
    let asking = {
        let approvals = approvals.clone();
        tokio::spawn(async move { approvals.request("!r", "bash", "apt-get upgrade -y").await })
    };
    assert_eq!(approve(&approvals).await, Resolve::Applied);
    assert_eq!(asking.await.unwrap(), Approval::Allow);
    let keys = room.keys();
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert_eq!(keys[0], keys[1], "sent again as the same message");
    assert_eq!(room.posted(), 1);
}

#[tokio::test]
async fn a_prompt_that_arrived_although_its_send_failed_is_not_posted_twice() {
    let room = Flaky::failing(vec![(down(), true)]);
    let approvals = Approvals::new(Arc::new(room.clone()), Duration::from_secs(60));
    let asking = {
        let approvals = approvals.clone();
        tokio::spawn(async move { approvals.request("!r", "bash", "apt-get upgrade -y").await })
    };
    assert_eq!(approve(&approvals).await, Resolve::Applied);
    assert_eq!(asking.await.unwrap(), Approval::Allow);
    assert_eq!(room.keys().len(), 2);
    assert_eq!(room.posted(), 1, "one prompt in the room");
}

#[tokio::test]
async fn a_prompt_the_platform_refuses_outright_is_refused_at_once() {
    let refused = GatewayError::Transport("matrix returned HTTP 403: M_FORBIDDEN".into());
    let room = Flaky::failing(vec![(refused, false)]);
    let approvals = Approvals::new(Arc::new(room.clone()), Duration::from_secs(60));
    let started = Instant::now();
    let asked = approvals.request("!r", "bash", "apt-get upgrade -y").await;
    let Approval::Deny(why) = asked else {
        panic!("not refused: {asked:?}");
    };
    assert!(why.contains("could not ask for approval"), "{why}");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "not tried again"
    );
    assert_eq!(room.keys().len(), 1);
    assert!(room.told("did not run").await, "the room was not told");
}

#[tokio::test]
async fn a_platform_down_past_the_time_to_answer_is_a_refusal_said_in_the_room() {
    let room = Flaky::failing((0..20).map(|_| (down(), false)).collect());
    let approvals = Approvals::new(Arc::new(room.clone()), Duration::from_secs(3));
    let started = Instant::now();
    let asked = approvals.request("!r", "bash", "apt-get upgrade -y").await;
    let Approval::Deny(why) = asked else {
        panic!("not refused: {asked:?}");
    };
    assert!(why.contains("could not ask for approval"), "{why}");
    assert!(why.contains("502 Bad Gateway"), "{why}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "given up before the time to answer was up: {:?}",
        started.elapsed()
    );
    assert_eq!(room.keys().len(), 2, "tried again once in three seconds");
    assert_eq!(approvals.pending_for_room("!r"), None, "nothing waits");
    assert!(room.told("did not run").await, "the room was not told");
}

#[tokio::test]
async fn a_prompt_waiting_to_be_posted_again_can_be_called_off_and_is_refused() {
    let room = Flaky::failing((0..20).map(|_| (down(), false)).collect());
    let approvals = Approvals::new(Arc::new(room.clone()), Duration::from_secs(60));
    let asking = {
        let approvals = approvals.clone();
        tokio::spawn(async move { approvals.request("!r", "bash", "apt-get upgrade -y").await })
    };
    for _ in 0..100 {
        if !room.keys().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!approvals.call_off_unposted("!elsewhere"), "another room's");
    assert!(approvals.call_off_unposted("!r"));
    let asked = tokio::time::timeout(Duration::from_secs(1), asking)
        .await
        .expect("the wait did not end when called off")
        .unwrap();
    let Approval::Deny(why) = asked else {
        panic!("not refused: {asked:?}");
    };
    assert!(why.contains("could not ask for approval"), "{why}");
    assert_eq!(room.keys().len(), 1, "not posted again");
    assert_eq!(room.posted(), 0);
    assert!(!approvals.call_off_unposted("!r"), "nothing waits any more");
}
