//! The boot prompt: `boot_prompt = "BOOT.md"` in config.toml makes
//! `oscar gateway serve` run that file's text as one unattended turn when
//! it starts (a morning briefing, a health check, "tell me you are back"),
//! and post the result to a chat: `boot_deliver` (a target as for jobs), or
//! by default the first platform that has a home channel.
//!
//! The turn is a scheduled job's in all but name: nobody watches, nobody
//! can approve, approvals follow the unattended policy
//! (`unattended_approve`), dangerous commands are always refused. An answer
//! of exactly `[SILENT]` posts nothing. A gateway that restarts often does
//! not run it again within ten minutes (`boot.last` in Oscar's home).

use crate::Cfg;
use crate::chat_gateway::Shared;
use crate::connectors::Lookup;
use crate::gateway_cmd::{Service, Which};
use crate::targets::ChatTargets;
use oscar_cron::Targets;
use oscar_gateway::outbox::Outbox;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The largest boot prompt read.
pub const MAX_PROMPT: u64 = 32 * 1024;
/// A restarted gateway does not run the boot prompt again sooner.
pub const MIN_INTERVAL: Duration = Duration::from_secs(600);
/// How long to wait for the chat it posts to to come up.
const WAIT_FOR_CHAT: Duration = Duration::from_secs(180);
const STAMP: &str = "boot.last";

/// Where the boot prompt lives: as written when absolute, else in Oscar's
/// home (a leading `~/` is the user's home).
pub fn prompt_path(home: &Path, raw: &str) -> PathBuf {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(user) = crate::profile_cmd::user_home()
    {
        return user.join(rest);
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        home.join(path)
    }
}

/// The boot prompt's text, or why there is none to run.
pub fn read_prompt(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    if meta.len() > MAX_PROMPT {
        return Err(format!(
            "{} is larger than {} KiB",
            path.display(),
            MAX_PROMPT / 1024
        ));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if text.trim().is_empty() {
        return Err(format!("{} is empty", path.display()));
    }
    Ok(text)
}

/// Whether the boot prompt ran less than [`MIN_INTERVAL`] ago, and if not,
/// mark it as running now.
fn ran_recently(home: &Path, now: chrono::DateTime<chrono::Utc>) -> bool {
    let path = home.join(STAMP);
    let last = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t.trim()).ok())
        .map(|t| t.with_timezone(&chrono::Utc));
    if let Some(last) = last
        && (now - last)
            .to_std()
            .is_ok_and(|since| since < MIN_INTERVAL)
    {
        return true;
    }
    let _ = crate::config::write_atomic(&path, &format!("{}\n", now.to_rfc3339()), 0o600);
    false
}

/// The chat the result goes to: `boot_deliver`, else the first configured
/// platform with a home channel.
pub fn target(lookup: &Lookup) -> Option<String> {
    if let Some(spec) = lookup.get("OSCAR_BOOT_DELIVER") {
        let spec = spec.trim().to_string();
        return (!spec.is_empty() && spec != "none").then_some(spec);
    }
    Which::ALL
        .into_iter()
        .filter(|w| w.configured(lookup))
        .find(|w| {
            crate::targets::chosen_home(lookup.home(), w.name())
                .or_else(|| lookup.get(&crate::targets::home_var(w.name())))
                .is_some()
        })
        .map(|w| w.name().to_string())
}

fn preamble(cfg: &Cfg, text: &str) -> String {
    format!(
        "[Boot prompt: the chat gateway just started. You are running unattended: nobody reads \
         along, nobody can answer questions, and nobody can approve anything. {} Your final \
         answer is posted to the gateway's home channel; write it for the person who reads it \
         there. If there is nothing worth reporting, answer exactly {} and nothing is sent.]\n\n{}",
        crate::cron_cmd::approvals_note(cfg),
        oscar_cron::scheduler::SILENT,
        text
    )
}

/// The boot prompt as a service of `oscar gateway serve`; `None` when
/// `boot_prompt` is not set or cannot be read.
pub(crate) fn service(cfg: &Cfg) -> Option<Service> {
    let lookup = Lookup::load(&cfg.home);
    let raw = lookup.get("OSCAR_BOOT_PROMPT")?;
    let path = prompt_path(&cfg.home, &raw);
    let text = match read_prompt(&path) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("boot prompt: not run: {e}");
            return None;
        }
    };
    if ran_recently(&cfg.home, chrono::Utc::now()) {
        eprintln!(
            "boot prompt: ran less than {} minutes ago; not run again on this start",
            MIN_INTERVAL.as_secs() / 60
        );
        return None;
    }
    let target = target(&lookup);
    Some(Box::new(move |outbox: Outbox, shared: Arc<Shared>| {
        Box::pin(async move { run(shared, outbox, text, target).await })
    }))
}

async fn run(shared: Arc<Shared>, outbox: Outbox, text: String, target: Option<String>) {
    let session = format!("boot-{}", chrono::Utc::now().format("%Y%m%d%H%M%S%3f"));
    eprintln!("boot prompt: running ({session})");
    let (main_provider, main_model) = shared.main();
    let main_cfg = shared.main_cfg();
    let unattended = crate::cron_cmd::Unattended {
        cfg: &main_cfg,
        provider: main_provider,
        model: &main_model,
        store: &shared.store,
        system: &shared.system,
    };
    let out = unattended
        .run(
            &session,
            &preamble(&shared.cfg, &text),
            Some("boot".to_string()),
        )
        .await;
    let mut reply = out.text.clone();
    if !out.refused.is_empty() {
        reply.push_str(&format!(
            "\n\nRefused (nobody could approve): {}",
            out.refused.join("; ")
        ));
    }
    if out.ok && out.text.trim() == oscar_cron::scheduler::SILENT {
        eprintln!("boot prompt: nothing to report ({session})");
        return;
    }
    let Some(spec) = target else {
        eprintln!("boot prompt: done; no home channel to post to, the result is in {session}");
        return;
    };
    let targets = ChatTargets::new(&Lookup::load(&shared.cfg.home), shared.store.clone());
    let resolved = match targets.resolve(&spec) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("boot prompt: not delivered to {spec}: {e}; the result is in {session}");
            return;
        }
    };
    // The platforms start beside this; wait for the one it posts to.
    let deadline = tokio::time::Instant::now() + WAIT_FOR_CHAT;
    let sender = loop {
        if let Some(sender) = outbox.sender(&resolved.platform, &resolved.room) {
            break Some(sender);
        }
        if tokio::time::Instant::now() >= deadline {
            break None;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    };
    let Some(sender) = sender else {
        eprintln!(
            "boot prompt: {} did not come up; the result is in {session}",
            resolved.platform
        );
        return;
    };
    let transport = sender.transport();
    let body = crate::media::send_attachments(
        transport.as_ref(),
        &resolved.room,
        format!("🔔 boot: {reply}"),
        &out.attachments,
    )
    .await;
    match sender.send_keyed(&body, &format!("boot:{session}")).await {
        Ok(_) => eprintln!("boot prompt: delivered to {spec} ({session})"),
        Err(e) => {
            eprintln!("boot prompt: not delivered to {spec}: {e}; the result is in {session}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_read_from_the_home_unless_absolute() {
        let home = Path::new("/srv/oscar");
        assert_eq!(prompt_path(home, "BOOT.md"), home.join("BOOT.md"));
        assert_eq!(
            prompt_path(home, "/etc/boot.md"),
            PathBuf::from("/etc/boot.md")
        );
    }

    #[test]
    fn a_restart_loop_does_not_run_it_again_and_odd_files_are_refused() {
        let home = oscar_testkit::TempDir::new("boot");
        let now = chrono::Utc::now();
        assert!(!ran_recently(&home, now), "first start runs it");
        assert!(ran_recently(&home, now + chrono::Duration::seconds(30)));
        assert!(!ran_recently(&home, now + chrono::Duration::minutes(11)));
        assert!(read_prompt(&home.join("missing.md")).is_err());
        std::fs::write(home.join("empty.md"), "  \n").unwrap();
        assert!(
            read_prompt(&home.join("empty.md"))
                .unwrap_err()
                .contains("empty")
        );
        std::fs::write(home.join("big.md"), "x".repeat(MAX_PROMPT as usize + 1)).unwrap();
        assert!(
            read_prompt(&home.join("big.md"))
                .unwrap_err()
                .contains("larger")
        );
        std::fs::write(home.join("BOOT.md"), "Say hello.").unwrap();
        assert_eq!(read_prompt(&home.join("BOOT.md")).unwrap(), "Say hello.");
        let _ = std::fs::remove_dir_all(&home);
    }
}
