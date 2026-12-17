//! `send_message`: post a text (and a file from the workspace) into a chat.
//!
//! In the gateway it goes through the outbox, so it uses the running
//! platform (encrypted Matrix rooms included). In a terminal it calls the
//! platform's API with the configured token; an encrypted Matrix room is
//! refused there (only the gateway holds the room keys).
//!
//! It reaches people: posting anywhere but the conversation's own chat asks
//! first, and a session grant covers one chat (see `oscar_approval::gate`).
//! Only chats [`ChatTargets`] allows can be named. Text is redacted on the
//! way out like every reply.

use crate::connectors::Lookup;
use crate::gateway_cmd::matrix_client;
use crate::media;
use crate::targets::ChatTargets;
use async_trait::async_trait;
use oscar_core::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use oscar_cron::{Target, Targets};
use oscar_gateway::outbox::Outbox;
use oscar_gateway::{RedactingTransport, Transport};
use serde_json::{Value, json};
use std::sync::Arc;

/// How messages leave.
pub(crate) enum Via {
    /// The gateway's running platforms.
    Outbox(Outbox),
    /// The platform's API, with the configured token (terminals).
    Direct(Box<Lookup>),
}

pub(crate) struct SendMessage {
    targets: Arc<ChatTargets>,
    /// The chat this conversation is in, if any.
    here: Option<Target>,
    via: Via,
}

/// Longest text one call sends (it is cut into the platform's pieces).
const MAX_TEXT: usize = 16_000;

/// Why `message` is too long to send, if it is.
fn too_long(message: &str) -> Option<String> {
    (message.chars().count() > MAX_TEXT)
        .then(|| format!("the message is longer than {MAX_TEXT} characters; send a file instead"))
}

impl SendMessage {
    pub fn new(targets: Arc<ChatTargets>, here: Option<Target>, via: Via) -> Self {
        Self { targets, here, via }
    }

    /// The chat `wanted` names (`here`, `origin` or nothing: this one),
    /// if Oscar may post to it; why not otherwise.
    fn target(&self, wanted: &str) -> Result<Target, String> {
        if matches!(wanted.to_ascii_lowercase().as_str(), "" | "here" | "origin") {
            return self.here.clone().ok_or_else(|| {
                "this conversation is not in a chat: name a target (action list shows them)"
                    .to_string()
            });
        }
        self.targets.resolve(wanted)
    }

    /// The platform's transport, built from the settings (terminals only).
    pub(crate) fn direct(
        lookup: &Lookup,
        platform: &str,
    ) -> Result<(Arc<dyn Transport>, usize), String> {
        let get = lookup.as_fn();
        Ok(match platform {
            "telegram" => {
                let client = oscar_telegram::TelegramClient::from_lookup(&get)
                    .map_err(|e| format!("telegram: {e}"))?;
                (
                    Arc::new(oscar_telegram::TelegramTransport::new(Arc::new(client))),
                    oscar_telegram::CHUNK,
                )
            }
            "discord" => {
                let rest = oscar_discord::DiscordRest::from_lookup(&get)
                    .map_err(|e| format!("discord: {e}"))?;
                (
                    Arc::new(oscar_discord::DiscordTransport::new(Arc::new(rest))),
                    oscar_discord::CHUNK,
                )
            }
            "slack" => {
                let api =
                    oscar_slack::SlackApi::from_lookup(&get).map_err(|e| format!("slack: {e}"))?;
                (
                    Arc::new(oscar_slack::SlackTransport::new(Arc::new(api))),
                    oscar_slack::CHUNK,
                )
            }
            "matrix" => (
                Arc::new(oscar_matrix::MatrixTransport::new(
                    matrix_client(lookup).map_err(|e| e.to_string())?,
                )),
                4000,
            ),
            other => return Err(format!("`{other}` is not a chat platform")),
        })
    }

    async fn send(
        &self,
        target: &Target,
        text: &str,
        files: &[oscar_core::Attachment],
    ) -> Result<(usize, Vec<String>), String> {
        let sender = match &self.via {
            Via::Outbox(outbox) => outbox
                .sender(&target.platform, &target.room)
                .ok_or_else(|| format!("{} is not running right now", target.platform))?,
            Via::Direct(lookup) => {
                let (transport, chunk) = Self::direct(lookup, &target.platform)?;
                let outbox = Outbox::new();
                outbox.register(
                    &target.platform,
                    Arc::new(RedactingTransport::new(transport)),
                    chunk,
                );
                outbox
                    .sender(&target.platform, &target.room)
                    .ok_or_else(|| "could not reach the platform".to_string())?
            }
        };
        let transport = sender.transport();
        let notes = media::deliver_attachments(transport.as_ref(), &target.room, files).await;
        let mut sent = 0;
        if !text.trim().is_empty() {
            sent = sender
                .send(text)
                .await
                .map_err(|e| match e {
                    oscar_gateway::GatewayError::Refused(why) => format!(
                        "{target}: {why} (outside the gateway, encrypted Matrix rooms cannot be \
                         posted to)"
                    ),
                    other => format!("{target}: {other}"),
                })?
                .len();
        }
        Ok((sent, notes))
    }
}

/// `oscar send <platform> <target> <text> [--file path]`: post into a chat
/// from the command line, without the model. `target` is a chat id or
/// `home` (the platform's home channel); the same chats `send_message` may
/// reach are allowed, and a file passes the same checks as `send_file`
/// (inside the workspace, nothing that holds keys).
pub(crate) async fn send_command(
    cfg: &crate::Cfg,
    platform: &str,
    target: &str,
    text: &str,
    file: Option<&std::path::Path>,
) -> anyhow::Result<()> {
    use anyhow::anyhow;
    let lookup = Lookup::load(&cfg.home);
    let store = Arc::new(std::sync::Mutex::new(oscar_state::Store::open(&cfg.db)?));
    let targets = Arc::new(ChatTargets::new(&lookup, store));
    let platform = platform.trim().to_ascii_lowercase();
    let spec = if target.eq_ignore_ascii_case("home") {
        platform.clone()
    } else {
        format!("{platform}:{target}")
    };
    let target = targets.resolve(&spec).map_err(|why| anyhow!(why))?;
    if text.chars().count() > MAX_TEXT {
        anyhow::bail!("the message is longer than {MAX_TEXT} characters; send a file instead");
    }
    let mut files = Vec::new();
    if let Some(path) = file {
        // Relative to the workspace, as for the tool; an absolute path must
        // be inside it.
        let path = match path.strip_prefix(&cfg.workspace) {
            Ok(inside) => inside.to_path_buf(),
            Err(_) => path.to_path_buf(),
        };
        let ctx = ToolContext::new(cfg.workspace.clone()).with_reach(cfg.reach());
        let checked = oscar_tools::SendFile
            .run(json!({ "path": path.to_string_lossy() }), &ctx)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        if checked.is_error {
            anyhow::bail!("{}", checked.content);
        }
        files = checked.attachments;
    }
    if text.trim().is_empty() && files.is_empty() {
        anyhow::bail!("nothing to send: give a message or --file");
    }
    let sender = SendMessage::new(targets, None, Via::Direct(Box::new(lookup)));
    let (pieces, notes) = sender
        .send(&target, text, &files)
        .await
        .map_err(|why| anyhow!(why))?;
    for note in &notes {
        eprintln!("{note}");
    }
    println!(
        "sent to {target}: {pieces} message(s), {} file(s)",
        files.len() - notes.len().min(files.len())
    );
    if !notes.is_empty() {
        anyhow::bail!("not everything was sent");
    }
    Ok(())
}

#[async_trait]
impl Tool for SendMessage {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "send_message".into(),
            description: "Send a message (and optionally a file from the workspace) to a chat: \
                `here` (the chat this conversation is in), a platform's home channel \
                (`telegram`), or `platform:chat_id`. Only chats where an allowed user has \
                talked to Oscar, home channels and (Telegram) allowed users' private chats can \
                be reached; action `list` shows them. Sending anywhere but here asks the user \
                first. Use it to notify someone or post into another chat; your normal reply \
                already goes to the current chat."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["send", "list"], "description": "send (default) or list the chats Oscar may post to"},
                    "target": {"type": "string", "description": "here, a platform (its home channel), or platform:chat_id"},
                    "message": {"type": "string", "description": "The text to send"},
                    "file": {"type": "string", "description": "Optional workspace-relative path of a file to send with it"}
                },
                "additionalProperties": false
            }),
            needs_approval: true,
        }
    }

    /// What `run` refuses before it sends, on the same arguments (see
    /// [`Tool::refuses`]): no chat to send to, a chat Oscar may not post
    /// to, a message that is too long. A file is checked by `run`.
    fn refuses(&self, args: &Value, _ctx: &ToolContext) -> Option<String> {
        let text = |k: &str| args.get(k).and_then(Value::as_str).map(str::trim);
        if text("action") == Some("list") {
            return None;
        }
        self.target(text("target").unwrap_or("")).err().or_else(|| {
            let message = args.get("message").and_then(Value::as_str).unwrap_or("");
            too_long(message)
        })
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let text = |k: &str| args.get(k).and_then(Value::as_str).map(str::trim);
        let fail = |m: String| Ok(ToolOutput::error(json!({ "error": m }).to_string()));
        if text("action") == Some("list") {
            let chats: Vec<Value> = self
                .targets
                .list()
                .into_iter()
                .map(|(t, why)| json!({"target": t.to_string(), "why": why}))
                .collect();
            return Ok(ToolOutput::ok(
                json!({
                    "here": self.here.as_ref().map(|t| t.to_string()),
                    "chats": chats,
                })
                .to_string(),
            ));
        }
        let target = match self.target(text("target").unwrap_or("")) {
            Ok(t) => t,
            Err(why) => return fail(why),
        };
        let message = args.get("message").and_then(Value::as_str).unwrap_or("");
        if let Some(why) = too_long(message) {
            return fail(why);
        }
        let mut files = Vec::new();
        if let Some(path) = text("file").filter(|p| !p.is_empty()) {
            // The same checks as `send_file`: inside the workspace, nothing
            // that looks like a key.
            let checked = oscar_tools::SendFile
                .run(json!({ "path": path }), ctx)
                .await?;
            if checked.is_error {
                return Ok(checked);
            }
            files = checked.attachments;
        }
        if message.trim().is_empty() && files.is_empty() {
            return fail("nothing to send: give a message or a file".into());
        }
        match self.send(&target, message, &files).await {
            Ok((pieces, notes)) => {
                let mut out = json!({
                    "sent_to": target.to_string(),
                    "messages": pieces,
                    "files": files.len(),
                });
                if !notes.is_empty() {
                    out["notes"] = json!(notes);
                }
                Ok(ToolOutput::ok(out.to_string()))
            }
            Err(why) => fail(why),
        }
    }
}
