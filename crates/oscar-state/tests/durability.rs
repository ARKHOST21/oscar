use oscar_core::{Message, Role};
use oscar_state::Store;

/// A new database file per call: two connections creating one new file race
/// on the WAL switch ("database is locked").
fn db() -> oscar_testkit::TempPath {
    oscar_testkit::TempPath::new("state", "t.db")
}

#[test]
fn messages_survive_reopen() {
    let path = db();
    let session;
    {
        let store = Store::open(&path).unwrap();
        session = store.create_session("m", "/tmp").unwrap();
        for i in 0..100 {
            store
                .append(&session, &Message::user(format!("msg-{i}")))
                .unwrap();
        }
        assert_eq!(store.message_count(&session).unwrap(), 100);
    }
    let store = Store::open(&path).unwrap();
    let msgs = store.messages(&session).unwrap();
    assert_eq!(msgs.len(), 100);
    assert_eq!(msgs[0].content, "msg-0");
    assert_eq!(msgs[99].content, "msg-99");
}

#[test]
fn round_trips_tool_calls() {
    let path = db();
    let store = Store::open(&path).unwrap();
    let session = store.create_session("m", "/tmp").unwrap();
    let msg = Message::assistant(
        "thinking",
        vec![oscar_core::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command":"ls"}),
        }],
    );
    store.append(&session, &msg).unwrap();
    store
        .append(&session, &Message::tool_result("c1", "a b c"))
        .unwrap();

    let msgs = store.messages(&session).unwrap();
    assert_eq!(msgs[0].tool_calls.len(), 1);
    assert_eq!(msgs[0].tool_calls[0].name, "bash");
    assert_eq!(msgs[1].role, Role::Tool);
    assert_eq!(msgs[1].tool_call_id.as_deref(), Some("c1"));
}

#[test]
fn explicit_session_ids_are_kept() {
    let path = db();
    let store = Store::open(&path).unwrap();
    store.create_session_with_id("s-fixed", "m", "/w").unwrap();
    assert!(store.session_exists("s-fixed").unwrap());
    assert!(!store.session_exists("nope").unwrap());
}

#[test]
fn usage_totals_and_unknown_cost() {
    let path = db();
    let store = Store::open(&path).unwrap();
    let session = store.create_session("m", "/tmp").unwrap();

    let usage = |p, c| oscar_core::Usage {
        prompt_tokens: p,
        completion_tokens: c,
        cached_tokens: 0,
        cache_write_tokens: 0,
        cache_write_1h_tokens: 0,
    };
    store
        .record_usage(&session, usage(100, 50), Some(0.25))
        .unwrap();
    store.record_usage(&session, usage(40, 10), None).unwrap();

    let (p, c, _cached, cost, unknown) = store.usage_totals(&session).unwrap();
    assert_eq!((p, c), (140, 60));
    assert!((cost - 0.25).abs() < 1e-9);
    assert_eq!(
        unknown, 1,
        "unknown-priced turn must be counted, not treated as free"
    );
}

fn reasoning_items() -> oscar_core::ProviderItems {
    oscar_core::ProviderItems {
        api: "responses".into(),
        issuer: "0123456789abcdef".into(),
        model: "gpt-5.6-luna".into(),
        items: vec![
            serde_json::json!({"type": "reasoning", "encrypted_content": "ENC", "summary": []}),
            serde_json::json!({"ref": "call", "call_id": "c1"}),
        ],
    }
}

#[test]
fn provider_items_survive_save_and_load() {
    let path = db();
    let session;
    let msg = Message::assistant(
        "",
        vec![oscar_core::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command": "ls"}),
        }],
    )
    .with_provider_items(Some(reasoning_items()));
    {
        let store = Store::open(&path).unwrap();
        session = store.create_session("m", "/tmp").unwrap();
        store.append(&session, &Message::user("hi")).unwrap();
        store.append(&session, &msg).unwrap();
        store
            .append(&session, &Message::tool_result("c1", "out"))
            .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let msgs = store.messages(&session).unwrap();
    assert_eq!(msgs[1], msg);
    assert_eq!(msgs[0].provider_items, None);
    assert_eq!(msgs[2].provider_items, None);
    let turn = store.history_for_turn(&session).unwrap();
    assert_eq!(turn.messages[1].provider_items, Some(reasoning_items()));
}

/// A database written before `provider_items` existed opens, keeps its
/// messages, and takes new ones with the field.
#[test]
fn databases_from_before_provider_items_still_load() {
    let path = db();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (version INTEGER NOT NULL);
             INSERT INTO schema_version (version) VALUES (2);
             CREATE TABLE sessions (id TEXT PRIMARY KEY, created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL, model TEXT NOT NULL, workspace TEXT NOT NULL, title TEXT);
             CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT,
                 session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                 seq INTEGER NOT NULL, role TEXT NOT NULL, content TEXT NOT NULL,
                 tool_calls TEXT NOT NULL DEFAULT '[]', tool_call_id TEXT, created_at TEXT NOT NULL);
             INSERT INTO sessions VALUES ('old', 't', 't', 'm', '/w', NULL);
             INSERT INTO messages (session_id, seq, role, content, tool_calls, tool_call_id, created_at)
                 VALUES ('old', 1, 'user', 'from before', '[]', NULL, 't'),
                        ('old', 2, 'assistant', 'answer', '[]', NULL, 't');",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let msgs = store.messages("old").unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].content, "from before");
    assert!(msgs.iter().all(|m| m.provider_items.is_none()));

    let msg = Message::assistant("new", Vec::new()).with_provider_items(Some(reasoning_items()));
    store.append("old", &msg).unwrap();
    drop(store);
    // Reopening an already-migrated database is a no-op.
    let store = Store::open(&path).unwrap();
    assert_eq!(store.messages("old").unwrap()[2], msg);
    let version: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
        .unwrap();
    // 3 added provider_items; the database ends at the current version.
    assert_eq!(version, oscar_state::SCHEMA_VERSION);
    assert!(version >= 3);
}

/// A value Oscar cannot parse is dropped, not fatal to the transcript.
#[test]
fn unreadable_provider_items_are_ignored() {
    let path = db();
    let store = Store::open(&path).unwrap();
    let session = store.create_session("m", "/tmp").unwrap();
    store
        .append(&session, &Message::assistant("kept", Vec::new()))
        .unwrap();
    drop(store);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE messages SET provider_items = 'not json'", [])
        .unwrap();
    let store = Store::open(&path).unwrap();
    let msgs = store.messages(&session).unwrap();
    assert_eq!(msgs[0].content, "kept");
    assert_eq!(msgs[0].provider_items, None);
}

fn screenshot() -> oscar_core::ImagePart {
    oscar_core::ImagePart::new("image/png", "iVBORw0KGgoAAAANSUhEUg==").with_source("shot.png")
}

/// Images on user and tool messages are stored with the message and come
/// back intact, through `messages` and `history_for_turn`.
#[test]
fn images_survive_save_and_load() {
    let path = db();
    let session;
    let user = Message::user("what is this?").with_images(vec![screenshot()]);
    let call = Message::assistant(
        "",
        vec![oscar_core::ToolCall {
            id: "c1".into(),
            name: "browser".into(),
            arguments: serde_json::json!({"action": "screenshot"}),
        }],
    );
    let result = Message::tool_result("c1", "Saved screenshot").with_images(vec![
        oscar_core::ImagePart::new("image/jpeg", "/9j/4AAQ"),
        screenshot(),
    ]);
    {
        let store = Store::open(&path).unwrap();
        session = store.create_session("m", "/tmp").unwrap();
        for m in [&user, &call, &result] {
            store.append(&session, m).unwrap();
        }
    }
    let store = Store::open(&path).unwrap();
    let msgs = store.messages(&session).unwrap();
    assert_eq!(msgs, vec![user.clone(), call, result]);
    let turn = store.history_for_turn(&session).unwrap();
    assert_eq!(turn.messages[0].images, user.images);
    assert_eq!(turn.messages[2].images.len(), 2);
    // Messages without images store NULL, not an empty array.
    let nulls: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE images IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(nulls, 1);
}

/// A version-3 database (provider items, no images column) opens, keeps its
/// messages, and takes new ones with images.
#[test]
fn databases_from_before_images_still_load() {
    let path = db();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (version INTEGER NOT NULL);
             INSERT INTO schema_version (version) VALUES (3);
             CREATE TABLE sessions (id TEXT PRIMARY KEY, created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL, model TEXT NOT NULL, workspace TEXT NOT NULL, title TEXT);
             CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT,
                 session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                 seq INTEGER NOT NULL, role TEXT NOT NULL, content TEXT NOT NULL,
                 tool_calls TEXT NOT NULL DEFAULT '[]', tool_call_id TEXT, created_at TEXT NOT NULL,
                 provider_items TEXT);
             INSERT INTO sessions VALUES ('v3', 't', 't', 'm', '/w', NULL);
             INSERT INTO messages (session_id, seq, role, content, tool_calls, tool_call_id, created_at)
                 VALUES ('v3', 1, 'user', 'from before', '[]', NULL, 't');",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let msgs = store.messages("v3").unwrap();
    assert_eq!(msgs.len(), 1);
    assert!(msgs[0].images.is_empty());
    let msg = Message::user("look").with_images(vec![screenshot()]);
    store.append("v3", &msg).unwrap();
    drop(store);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.messages("v3").unwrap()[1], msg);
    let version: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
        .unwrap();
    // The images column arrived with version 5; it ends at the current one.
    assert_eq!(version, oscar_state::SCHEMA_VERSION);
    assert!(version >= 5);
}

/// Unparseable image data drops the images, never the message.
#[test]
fn unreadable_images_are_ignored() {
    let path = db();
    let store = Store::open(&path).unwrap();
    let session = store.create_session("m", "/tmp").unwrap();
    store
        .append(
            &session,
            &Message::user("kept").with_images(vec![screenshot()]),
        )
        .unwrap();
    drop(store);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE messages SET images = 'not json'", [])
        .unwrap();
    let store = Store::open(&path).unwrap();
    let msgs = store.messages(&session).unwrap();
    assert_eq!(msgs[0].content, "kept");
    assert!(msgs[0].images.is_empty());
}
