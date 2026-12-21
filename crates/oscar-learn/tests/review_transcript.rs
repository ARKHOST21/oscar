//! What the skill review is shown: the conversation with the tool calls
//! that were made, and the skills in play.

use oscar_core::{Message, ToolCall};
use oscar_learn::review::{
    TRANSCRIPT_CHARS, prompt_with, render_transcript_within, render_with_calls_within, shown_within,
};

fn call(id: &str, name: &str, arguments: serde_json::Value) -> Message {
    said("", id, name, arguments)
}

fn said(text: &str, id: &str, name: &str, arguments: serde_json::Value) -> Message {
    Message::assistant(
        text,
        vec![ToolCall {
            id: id.into(),
            name: name.into(),
            arguments,
        }],
    )
}

#[test]
fn the_skill_review_reads_the_command_that_was_run() {
    let messages = vec![
        Message::user("are the tests green?"),
        call(
            "c1",
            "terminal",
            serde_json::json!({"command": "cargo test -q"}),
        ),
        Message::tool_result("c1", "test result: ok. 12 passed"),
        said(
            "One more look.",
            "c2",
            "read_file",
            serde_json::json!({"path": "src/lib.rs"}),
        ),
        Message::tool_result("c2", "pub fn answer() {}"),
        Message::assistant("They are green.", Vec::new()),
    ];
    let transcript = render_with_calls_within(&messages, TRANSCRIPT_CHARS);
    // A step that only calls a tool is one line: the tool and its arguments.
    assert!(
        transcript.contains("assistant: called terminal({\"command\":\"cargo test -q\"})\n\n"),
        "{transcript}"
    );
    // One that also says something: its words, then the call.
    assert!(
        transcript
            .contains("assistant: One more look.\ncalled read_file({\"path\":\"src/lib.rs\"})\n\n"),
        "{transcript}"
    );
    // The call stands before what came back.
    let at = |needle: &str| transcript.find(needle).unwrap_or(usize::MAX);
    assert!(at("cargo test -q") < at("tool: test result: ok. 12 passed"));
    assert!(at("src/lib.rs") < at("tool: pub fn answer() {}"));
    assert!(transcript.ends_with("assistant: They are green.\n\n"));

    // The transcript without the calls (the memory review's) is as it was.
    assert_eq!(
        render_transcript_within(&messages, TRANSCRIPT_CHARS),
        "user: are the tests green?\n\ntool: test result: ok. 12 passed\n\n\
         assistant: One more look.\n\ntool: pub fn answer() {}\n\n\
         assistant: They are green.\n\n"
    );
}

#[test]
fn a_secret_in_a_call_is_redacted() {
    // A key by its shape (put together here, so nothing in the source has
    // that shape), a bearer token, and a password known to Oscar (with a
    // quote in it: the arguments are shown as JSON).
    let key = format!("sk-{}", "k9".repeat(20));
    let bearer = "Zm9vYmFyYmF6cXV4MDEyMzQ1Njc4OQ";
    let password = "p4ss\"word-of-the-review-test";
    oscar_core::register_secret(password);
    let messages = vec![
        Message::user("upload it"),
        call(
            "c1",
            "terminal",
            serde_json::json!({
                "command": format!(
                    "curl -H 'Authorization: Bearer {bearer}' -d key={key} https://x.example/up"
                ),
            }),
        ),
        Message::tool_result("c1", "201"),
        call(
            "c2",
            "browser_type",
            serde_json::json!({"selector": "#password", "text": password}),
        ),
        Message::tool_result("c2", "typed"),
    ];
    let transcript = render_with_calls_within(&messages, TRANSCRIPT_CHARS);
    assert!(
        transcript.contains("called terminal(") && transcript.contains("called browser_type("),
        "{transcript}"
    );
    assert!(transcript.contains("https://x.example/up"), "{transcript}");
    assert!(transcript.contains("#password"), "{transcript}");
    assert!(!transcript.contains(&key), "{transcript}");
    assert!(!transcript.contains(bearer), "{transcript}");
    assert!(
        !transcript.contains("word-of-the-review-test"),
        "{transcript}"
    );
    assert!(transcript.contains("<redacted:"), "{transcript}");

    // A long call is cut, and the cut never leaves part of a secret: it is
    // redacted before it is cut.
    for pad in 150..260 {
        let messages = vec![call(
            "c1",
            "terminal",
            serde_json::json!({
                "command": format!("{} {key} {}", "a".repeat(pad), "b".repeat(400)),
            }),
        )];
        let transcript = render_with_calls_within(&messages, TRANSCRIPT_CHARS);
        assert!(transcript.contains("characters left out"), "{transcript}");
        assert!(!transcript.contains("sk-k9"), "{pad}: {transcript}");
    }
}

#[test]
fn a_secret_in_a_call_is_redacted_wherever_it_stands_in_an_argument() {
    // The arguments are shown as JSON, where a line break is written `\n`
    // and a tab `\t`: a key that starts a line of a command is redacted as
    // it is in a tool's result, where it stands after the line break itself.
    let key = format!("sk-{}", "k9".repeat(20));
    let token = format!("ghp_{}", "t7".repeat(20));
    // A password known to Oscar with a quote in it, inside JSON that is
    // itself inside an argument (escaped twice in what is shown), and a
    // one-time code passed as a number.
    let password = "p4ss\"word-of-the-review-test";
    oscar_core::register_secret(password);
    oscar_core::register_secret("730164");
    let form = serde_json::json!({ "pw": password }).to_string();
    let messages = vec![
        Message::user("store the key and log in"),
        call(
            "c1",
            "terminal",
            serde_json::json!({"command": format!("cat > key.txt <<EOF\n{key}\nEOF")}),
        ),
        Message::tool_result("c1", "stored"),
        call(
            "c2",
            "write_file",
            serde_json::json!({
                "path": "notes/keys.tsv",
                "content": format!("name\t{token}\r\n{key}"),
            }),
        ),
        Message::tool_result("c2", "written"),
        call(
            "c3",
            "terminal",
            serde_json::json!({
                "command": format!("curl -d '{form}' https://x.example/login"),
                "env": { format!("NOTE\n{token}"): "1" },
            }),
        ),
        Message::tool_result("c3", "200"),
        call(
            "c4",
            "browser_type",
            serde_json::json!({"selector": "#code", "code": 730164}),
        ),
        Message::tool_result("c4", "typed"),
    ];
    let transcript = render_with_calls_within(&messages, TRANSCRIPT_CHARS);
    // What is around the secret stays, so the review still reads the call.
    assert!(
        transcript.contains("called terminal({\"command\":\"cat > key.txt <<EOF\\nsk-<redacted:"),
        "{transcript}"
    );
    assert!(transcript.contains("\\nEOF\"})"), "{transcript}");
    assert!(transcript.contains("notes/keys.tsv"), "{transcript}");
    assert!(
        transcript.contains("https://x.example/login"),
        "{transcript}"
    );
    assert!(transcript.contains("#code"), "{transcript}");
    assert!(!transcript.contains("sk-k9"), "{transcript}");
    assert!(!transcript.contains("ghp_t7"), "{transcript}");
    assert!(
        !transcript.contains("word-of-the-review-test"),
        "{transcript}"
    );
    assert!(!transcript.contains("730164"), "{transcript}");
    assert!(transcript.contains("<redacted:secret>"), "{transcript}");
}

#[test]
fn a_long_call_is_cut_to_its_start_and_end_and_the_window_holds() {
    // One call with a long argument: a few hundred characters of it, on one
    // line, the start and the end kept.
    let long = vec![
        Message::user("write the page"),
        call(
            "c1",
            "write_file",
            serde_json::json!({"content": "x".repeat(50_000), "path": "site/index.html"}),
        ),
        Message::tool_result("c1", "written"),
    ];
    let transcript = render_with_calls_within(&long, TRANSCRIPT_CHARS);
    let line = transcript
        .lines()
        .find(|l| l.contains("called write_file("))
        .unwrap_or_else(|| panic!("{transcript}"));
    assert!(line.chars().count() < 400, "{}", line.chars().count());
    assert!(line.contains("characters left out"), "{line}");
    assert!(line.ends_with("\"path\":\"site/index.html\"})"), "{line}");
    assert!(transcript.ends_with("tool: written\n\n"), "{transcript}");

    // Many calls: the transcript keeps to its window, the most recent part.
    let mut many = vec![Message::user("build all of them")];
    for n in 0..400 {
        let id = format!("c{n}");
        many.push(call(
            &id,
            "terminal",
            serde_json::json!({"command": format!("make target-{n:03} && echo done")}),
        ));
        many.push(Message::tool_result(&id, format!("built target-{n:03}")));
    }
    many.push(Message::assistant("All built.", Vec::new()));
    let marker = "[… earlier part of the transcript left out]\n";
    for limit in [TRANSCRIPT_CHARS, 2_000] {
        let transcript = render_with_calls_within(&many, limit);
        assert!(transcript.starts_with(marker), "{transcript}");
        assert_eq!(
            transcript.chars().count(),
            marker.chars().count() + limit,
            "{limit}"
        );
        assert!(
            transcript.contains("called terminal({\"command\":\"make target-399 && echo done\"})"),
            "{transcript}"
        );
        assert!(transcript.ends_with("assistant: All built.\n\n"));
        assert!(!transcript.contains("target-000"), "{limit}");
        // The calls share the window: without them it reaches further back.
        let without = render_transcript_within(&many, limit);
        assert!(!without.contains("called terminal("));
        let results = |text: &str| text.matches("tool: built target-").count();
        assert!(results(&without) > results(&transcript), "{limit}");
    }
    // A short conversation is shown whole, unmarked.
    let short = render_with_calls_within(&long[..1], TRANSCRIPT_CHARS);
    assert_eq!(short, "user: write the page\n\n");
}

#[test]
fn the_reviewer_is_told_a_long_skill_is_shown_cut() {
    // A skill within the limit is shown whole, with no mark.
    assert_eq!(
        shown_within("# Rollout\n\n- step\n\n", 4_000),
        "# Rollout\n\n- step"
    );
    let exact = "é".repeat(4_000);
    assert_eq!(shown_within(&exact, 4_000), exact);
    // The line break a skill's text ends with is not shown and does not
    // count: nothing of this one is left out, so no line says so.
    assert_eq!(shown_within(&format!("{exact}\n"), 4_000), exact);
    assert_eq!(
        shown_within(&format!("{exact}é\n\n"), 4_000),
        format!("{exact}\n[… cut here: the first 4000 of 4001 characters shown]")
    );

    // A longer one: its start, and a line saying how much of it that is.
    let long = format!("{}END", "é".repeat(4_500));
    let shown = shown_within(&long, 4_000);
    assert_eq!(
        shown,
        format!(
            "{}\n[… cut here: the first 4000 of 4503 characters shown]",
            "é".repeat(4_000)
        )
    );
    assert!(!shown.contains("END"));

    // The prompt says so, and no longer claims the whole text is there.
    let in_play = format!("### web-rollout (Roll out the web tier.)\n{shown}\n\n");
    let messages = prompt_with(
        "user: hi\n\n",
        "- web-rollout: Roll out the web tier.",
        &in_play,
    );
    let system = &messages[0].content;
    assert!(
        system.contains(
            "You see its current text (a long one only up to the line that says where it is \
             cut) and what waits for the user's yes to be added to it, which counts as said; \
             \"body\" is only the section both lack, never a copy."
        ),
        "{system}"
    );
    assert!(!system.contains("You see its current text;"), "{system}");
    assert!(
        system.ends_with("[… cut here: the first 4000 of 4503 characters shown]"),
        "{system}"
    );
}

/// A reviewer that spends the whole cap thinking: its reply is empty, cut
/// off.
struct ThinksTooLong;

#[async_trait::async_trait]
impl oscar_core::Provider for ThinksTooLong {
    fn name(&self) -> &str {
        "thinks"
    }

    async fn complete(
        &self,
        _request: oscar_core::CompletionRequest,
        _sink: oscar_core::DeltaSink,
    ) -> Result<oscar_core::Completion, oscar_core::ProviderError> {
        Ok(oscar_core::Completion {
            message: Message::assistant("", Vec::new()),
            usage: Default::default(),
            stop: oscar_core::StopReason::MaxTokens,
        })
    }
}

#[tokio::test]
async fn a_review_cut_off_says_so() {
    let err = oscar_learn::review::run_review(&ThinksTooLong, "m", "user: hi", "", "", 6_000)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        "the review was cut off at 6000 tokens before it finished"
    );
}
