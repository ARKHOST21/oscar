//! Automatic checkpoints and rolling back to one: `/rollback` in the chats,
//! `!rollback` in the chat gateways, `oscar rollback` on the command line.
//!
//! Listing reads the checkpoint store. Restoring is a write, so it is the
//! `checkpoint` tool's `restore` call sent through the approval gate with
//! the surface's own approver: it asks exactly as it would if the model made
//! it, and the restore resolves every path under the configured reach.

use crate::{Cfg, connectors};
use oscar_core::{Approver, ToolContext};
use oscar_tools::auto_checkpoint::AUTO_KEEP;
use oscar_tools::{AutoCheckpoints, CheckpointStore, CheckpointTool};
use std::sync::Arc;

/// Checkpoints shown by a listing.
const LISTED: usize = 10;

pub fn store(cfg: &Cfg) -> CheckpointStore {
    CheckpointStore::new(cfg.home.join("checkpoints"))
}

/// The snapshotter shared by the file-changing tools, or `None` when
/// automatic checkpoints are off (`auto_checkpoints = "off"` in config.toml,
/// or `OSCAR_AUTO_CHECKPOINTS=off`). `checkpoint_keep` sets how many are kept.
pub fn auto_checkpoints(cfg: &Cfg) -> Option<Arc<AutoCheckpoints>> {
    let lookup = connectors::Lookup::load(&cfg.home);
    let on = lookup
        .get("OSCAR_AUTO_CHECKPOINTS")
        .and_then(|v| oscar_browser::parse_bool(&v))
        .unwrap_or(true);
    if !on {
        return None;
    }
    let keep = lookup
        .get("OSCAR_CHECKPOINT_KEEP")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(AUTO_KEEP);
    Some(Arc::new(
        AutoCheckpoints::new(store(cfg), cfg.workspace.clone()).with_keep(keep),
    ))
}

/// The recent checkpoints, numbered, newest first, with how to restore one.
/// `prefix` is how the surface writes commands (`/`, `!`, or `oscar `).
pub fn list_text(cfg: &Cfg, prefix: &str) -> String {
    let recent = match store(cfg).recent(LISTED) {
        Ok(r) => r,
        Err(e) => return format!("Cannot read checkpoints: {e}"),
    };
    if recent.is_empty() {
        return "No checkpoints yet. Oscar saves one automatically before it first changes \
                a file in a turn."
            .to_string();
    }
    let mut out = String::from("Recent checkpoints (newest first):\n");
    for (i, info) in recent.iter().enumerate() {
        out.push_str(&format!("{}. {}\n", i + 1, info.line(&cfg.workspace)));
    }
    out.push_str(&format!(
        "{prefix}rollback <number or id> puts those files back as they were before that turn \
         (it asks first, like any write)."
    ));
    out
}

/// A listing number (`1` = newest) or a checkpoint id, as an id.
pub fn resolve(cfg: &Cfg, which: &str) -> Result<String, String> {
    let which = which.trim();
    let store = store(cfg);
    if let Ok(n) = which.parse::<usize>() {
        let recent = store
            .recent(LISTED.max(n))
            .map_err(|e| format!("cannot read checkpoints: {e}"))?;
        return recent
            .get(n.wrapping_sub(1))
            .map(|i| i.id.clone())
            .ok_or_else(|| format!("there is no checkpoint number {which}"));
    }
    match store.info(which) {
        Ok(info) => Ok(info.id),
        Err(_) => Err(format!("no checkpoint '{which}'")),
    }
}

/// Restore one checkpoint through the approval gate: what was restored,
/// or (as the error) why nothing was.
pub async fn restore(cfg: &Cfg, approver: &dyn Approver, which: &str) -> Result<String, String> {
    let id = resolve(cfg, which).map_err(|why| format!("Nothing restored: {why}."))?;
    restore_with(
        cfg,
        approver,
        serde_json::json!({"action": "restore", "id": id}),
    )
    .await
}

/// The `checkpoint` tool's restore call with `arguments` (some files of
/// one checkpoint, or several checkpoints: `/rollback N file…`,
/// `/rollback --all`), through the approval gate like [`restore`].
pub async fn restore_with(
    cfg: &Cfg,
    approver: &dyn Approver,
    arguments: serde_json::Value,
) -> Result<String, String> {
    let toolbox = oscar_core::tool::Registry::new().with(CheckpointTool::new(store(cfg)));
    let call = oscar_core::ToolCall {
        id: "rollback".into(),
        name: "checkpoint".into(),
        arguments,
    };
    let ctx = ToolContext::new(cfg.workspace.clone()).with_reach(cfg.reach());
    match oscar_core::gate::run_gated(&toolbox, approver, &call, &ctx, || {}).await {
        oscar_core::Gated::Rejected(rejection) => {
            Err(format!("Nothing restored ({}).", rejection.message))
        }
        oscar_core::Gated::Ran { content, ok, .. } if ok => {
            let mut text = content;
            if let Some(first) = text.get(..1) {
                text = format!("{}{}", first.to_uppercase(), &text[1..]);
            }
            Ok(format!("{text}."))
        }
        oscar_core::Gated::Ran { content, .. } => Err(format!("Restore failed: {content}")),
    }
}

/// `/rollback` and `!rollback`: no argument lists, one restores. The text
/// to show either way.
pub async fn command(
    cfg: &Cfg,
    approver: &dyn Approver,
    arg: Option<&str>,
    prefix: &str,
) -> String {
    match outcome(cfg, approver, arg, prefix).await {
        Ok(text) | Err(text) => text,
    }
}

/// [`command`], keeping whether a restore failed (for the exit status of
/// `oscar rollback`).
pub async fn outcome(
    cfg: &Cfg,
    approver: &dyn Approver,
    arg: Option<&str>,
    prefix: &str,
) -> Result<String, String> {
    match arg.map(str::trim).filter(|a| !a.is_empty()) {
        None | Some("list") => Ok(list_text(cfg, prefix)),
        Some(which) => restore(cfg, approver, which).await,
    }
}
