//! The activity message on Matrix, through the real transport and the fake
//! homeserver: each call with a short preview (a command as a code block in
//! the HTML), tool lines that follow the model's text in a new activity
//! message under it, and with `cleanup_progress` every activity message of
//! the turn redacted.

mod fake_homeserver;

use async_trait::async_trait;
use fake_homeserver::FakeHomeserver;
use oscar_gateway::{Access, Gateway, GatewayError, Handler, Inbound, Ledger, Progress};
use oscar_matrix::{MatrixClient, MatrixTransport};
use serde_json::{Value, json};

const ROOM: &str = "!ops:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

/// "Let me check the nginx config:", two commands, more text, a read.
struct Nginx;

#[async_trait]
impl Handler for Nginx {
    async fn respond(&self, _: &Inbound, progress: &Progress) -> Result<String, GatewayError> {
        let calls: [(&str, Value, Option<&str>); 3] = [
            (
                "bash",
                json!({"command": "nginx -t"}),
                Some("Let me check the nginx config:"),
            ),
            (
                "bash",
                json!({"command": "cat /etc/nginx/sites-enabled/default"}),
                None,
            ),
            (
                "read_file",
                json!({"path": "/etc/nginx/nginx.conf"}),
                Some("And the main file:"),
            ),
        ];
        for (name, arguments, said) in calls {
            if let Some(text) = said {
                progress.stream_delta(text).await;
            }
            progress.deliver_preamble().await;
            progress.stream_reset(false).await;
            progress.step_started_with(name, name, &arguments).await;
            progress.step_finished(name, true).await;
        }
        Ok("The config is fine.".into())
    }
}

async fn run(cleanup: bool) -> FakeHomeserver {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let token = hs.login(OSCAR, "OSCARDEV");
    let transport = MatrixTransport::new(MatrixClient::new(&hs.url, &token));
    let dir = oscar_testkit::TempDir::new(&format!("matrix-activity-{cleanup}"));
    let gw = Gateway::new(transport, Ledger::open(dir.join("g.db")).unwrap(), 4000)
        .with_reactions(false)
        .with_typing(false)
        .with_cleanup_progress(cleanup);
    let mut access = Access::default();
    access.allowed_users.insert(YURI.into());
    let inbound = Inbound {
        platform: "matrix".into(),
        room: ROOM.into(),
        sender: YURI.into(),
        text: "is nginx ok?".into(),
        thread: None,
        mentioned: true,
        event_id: Some("$ask".into()),
        media: None,
        meta: Default::default(),
    };
    gw.handle(&access, &inbound, &Nginx).await.unwrap();
    hs
}

/// Oscar's messages in order (edits left out), and each one's content as
/// last edited.
fn messages(hs: &FakeHomeserver) -> Vec<(String, Value)> {
    let timeline = hs.timeline(ROOM);
    let ours = |e: &&Value| e["sender"] == OSCAR && e["type"] == "m.room.message";
    timeline
        .iter()
        .filter(ours)
        .filter(|e| e["content"]["m.relates_to"]["rel_type"] != "m.replace")
        .map(|e| {
            let id = e["event_id"].as_str().unwrap().to_string();
            let last = timeline
                .iter()
                .rev()
                .filter(ours)
                .find(|r| {
                    r["content"]["m.relates_to"]["rel_type"] == "m.replace"
                        && r["content"]["m.relates_to"]["event_id"] == id.as_str()
                })
                .map(|r| r["content"]["m.new_content"].clone())
                .unwrap_or_else(|| e["content"].clone());
            (id, last)
        })
        .collect()
}

fn body(content: &Value) -> &str {
    content["body"].as_str().unwrap_or("")
}

#[tokio::test]
async fn the_models_text_is_followed_by_the_commands_it_introduces() {
    let hs = run(false).await;
    let shown = messages(&hs);
    let bodies: Vec<&str> = shown.iter().map(|(_, c)| body(c)).collect();
    assert_eq!(bodies.len(), 5, "{bodies:#?}");
    assert_eq!(bodies[0], "Let me check the nginx config:");
    assert!(
        bodies[1].starts_with("💻 bash\n`nginx -t` ✓ ")
            && bodies[1].contains("\n`cat /etc/nginx/sites-enabled/default` ✓ "),
        "the commands under it, one header: {bodies:#?}"
    );
    assert_eq!(bodies[2], "And the main file:");
    assert!(
        bodies[3].starts_with("📖 read_file: \"/etc/nginx/nginx.conf\" ✓ "),
        "{bodies:#?}"
    );
    assert!(!bodies[1].contains("read_file") && !bodies[3].contains("bash"));
    assert_eq!(bodies[4], "The config is fine.");
    // Activity messages are notices; the commands are code in the HTML.
    let activity = &shown[1].1;
    assert_eq!(activity["msgtype"], "m.notice");
    let html = activity["formatted_body"].as_str().unwrap_or("");
    assert!(html.contains("<code>nginx -t</code>"), "{html}");
    assert!(
        html.contains("<code>cat /etc/nginx/sites-enabled/default</code>"),
        "{html}"
    );
    assert!(!html.contains("<pre>"), "previews are inline code: {html}");
    assert_eq!(shown[3].1["msgtype"], "m.notice");
    assert!(hs.redacted(ROOM).is_empty());
}

#[tokio::test]
async fn cleanup_redacts_every_activity_message_of_the_turn() {
    let hs = run(true).await;
    let shown = messages(&hs);
    assert_eq!(shown.len(), 5, "{shown:#?}");
    let activity = vec![shown[1].0.clone(), shown[3].0.clone()];
    assert_eq!(hs.redacted(ROOM), activity, "both, and nothing else");
}
