//! The chats Oscar may post to on its own (`send_message`, scheduled job
//! results): never an arbitrary recipient.
//!
//! A chat is allowed when it is
//! - the platform's home channel: the chat an admin chose with `sethome`,
//!   or else `<platform>_home_channel` in config.toml — named on purpose;
//! - a chat where a user who is allowed now (the gateway's
//!   `<PLATFORM>_ALLOWED_USERS`) has talked to Oscar — the gateway records
//!   those as they happen;
//! - on Telegram, an allowed user's private chat (its id is the user's id).
//!
//! People approved by pairing count as allowed users while pairing is on.
//!
//! The platform must be configured (its token set).

use crate::chat_cmd::{discord_users, flag, list, slack_users, telegram_users};
use crate::connectors::Lookup;
use crate::gateway_cmd::Which;
use oscar_cron::Target;
use oscar_state::Store;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

/// Who may talk to Oscar on one platform.
#[derive(Debug, Clone, Default)]
struct Allowed {
    configured: bool,
    users: BTreeSet<String>,
    everyone: bool,
    home: Option<String>,
}

impl Allowed {
    fn admits(&self, sender: &str) -> bool {
        self.everyone || self.users.contains(sender)
    }
}

/// The rules, read once from the settings, and the store of known chats.
pub(crate) struct ChatTargets {
    platforms: Vec<(&'static str, Allowed)>,
    store: Arc<Mutex<Store>>,
}

/// `<platform>_home_channel` / `<PLATFORM>_HOME_CHANNEL`.
pub(crate) fn home_var(platform: &str) -> String {
    format!("{}_HOME_CHANNEL", platform.to_ascii_uppercase())
}

/// The home channel an admin chose in a chat (`sethome`), kept in
/// gateway.db; it wins over `<platform>_home_channel`.
pub(crate) fn chosen_home(home: &std::path::Path, platform: &str) -> Option<String> {
    let db = home.join("gateway.db");
    if !db.is_file() {
        return None;
    }
    oscar_gateway::Ledger::open(db)
        .ok()?
        .pref(platform, oscar_gateway::PLATFORM_WIDE, "home")
}

impl ChatTargets {
    pub fn new(lookup: &Lookup, store: Arc<Mutex<Store>>) -> Self {
        let platforms = Which::ALL
            .iter()
            .map(|which| {
                let name = which.name();
                let prefix = name.to_ascii_uppercase();
                let raw = lookup.get(&format!("{prefix}_ALLOWED_USERS"));
                let mut users = match which {
                    Which::Telegram => telegram_users(raw).0,
                    Which::Discord => discord_users(raw).0,
                    Which::Slack => slack_users(raw),
                    _ => list(raw),
                };
                // People approved by pairing count as allowed while it is on.
                if crate::pairing::enabled(lookup, name) {
                    users.extend(crate::pairing::Pairing::open(lookup.home()).approved_users(name));
                }
                (
                    name,
                    Allowed {
                        configured: which.configured(lookup),
                        users,
                        everyone: flag(lookup, &format!("{prefix}_ALLOW_ALL_USERS"), false),
                        home: chosen_home(lookup.home(), name)
                            .or_else(|| lookup.get(&home_var(name))),
                    },
                )
            })
            .collect();
        Self { platforms, store }
    }

    fn allowed(&self, platform: &str) -> Result<&Allowed, String> {
        let known: Vec<&str> = self.platforms.iter().map(|(n, _)| *n).collect();
        let Some((_, allowed)) = self.platforms.iter().find(|(n, _)| *n == platform) else {
            return Err(format!(
                "`{platform}` is not a chat platform (known: {})",
                known.join(", ")
            ));
        };
        if !allowed.configured {
            return Err(format!(
                "{platform} is not set up (no bot token or homeserver configured)"
            ));
        }
        Ok(allowed)
    }

    /// Why `target` may be posted to, or why not.
    fn check(&self, target: &Target) -> Result<&'static str, String> {
        let allowed = self.allowed(&target.platform)?;
        if allowed.home.as_deref() == Some(target.room.as_str()) {
            return Ok("home channel");
        }
        if target.platform == "telegram"
            && target.room.chars().all(|c| c.is_ascii_digit())
            && allowed.users.contains(&target.room)
        {
            return Ok("an allowed user's private chat");
        }
        let known = self
            .store
            .lock()
            .map_err(|_| "session store poisoned".to_string())?
            .known_chat(&target.platform, &target.room)
            .map_err(|e| e.to_string())?;
        match known {
            Some(chat) if allowed.admits(&chat.sender) => Ok("a chat with an allowed user"),
            Some(_) => Err(format!(
                "{target}: the person who talked to Oscar there is no longer an allowed user"
            )),
            None => Err(format!(
                "{target} is not a chat Oscar may post to: only chats where an allowed user has \
                 talked to Oscar, the platform's home channel ({}), and on Telegram an allowed \
                 user's private chat. `send_message` with action list shows them.",
                home_var(&target.platform).to_ascii_lowercase()
            )),
        }
    }

    /// The home channel of every platform that is set up and has one
    /// (`deliver: all`).
    pub fn home_channels(&self) -> Vec<Target> {
        self.platforms
            .iter()
            .filter(|(_, allowed)| allowed.configured)
            .filter_map(|(name, allowed)| {
                allowed.home.as_ref().map(|room| Target {
                    platform: name.to_string(),
                    room: room.clone(),
                })
            })
            .collect()
    }

    /// Every chat Oscar may post to now, with why.
    pub fn list(&self) -> Vec<(Target, &'static str)> {
        let mut out: Vec<(Target, &'static str)> = Vec::new();
        let mut push = |t: Target, why: &'static str| {
            if !out.iter().any(|(o, _)| *o == t) {
                out.push((t, why));
            }
        };
        for (name, allowed) in &self.platforms {
            if !allowed.configured {
                continue;
            }
            if let Some(home) = &allowed.home {
                push(
                    Target {
                        platform: name.to_string(),
                        room: home.clone(),
                    },
                    "home channel",
                );
            }
        }
        let chats = self
            .store
            .lock()
            .ok()
            .and_then(|s| s.known_chats(None).ok())
            .unwrap_or_default();
        for chat in chats {
            let target = Target {
                platform: chat.platform.clone(),
                room: chat.room.clone(),
            };
            if self.check(&target).is_ok() {
                push(target, "a chat with an allowed user");
            }
        }
        for (name, allowed) in &self.platforms {
            if *name == "telegram" && allowed.configured {
                for user in allowed
                    .users
                    .iter()
                    .filter(|u| u.chars().all(|c| c.is_ascii_digit()))
                {
                    push(
                        Target {
                            platform: "telegram".into(),
                            room: user.clone(),
                        },
                        "an allowed user's private chat",
                    );
                }
            }
        }
        out
    }
}

impl oscar_cron::Targets for ChatTargets {
    fn resolve(&self, spec: &str) -> Result<Target, String> {
        let spec = spec.trim();
        let target = match Target::parse(spec) {
            Some(t) => t,
            None => {
                let platform = spec.to_ascii_lowercase();
                let allowed = self.allowed(&platform)?;
                let room = allowed.home.clone().ok_or_else(|| {
                    format!(
                        "{platform} has no home channel: set {} in config.toml, or name the chat \
                         as {platform}:<chat id>",
                        home_var(&platform).to_ascii_lowercase()
                    )
                })?;
                Target { platform, room }
            }
        };
        self.check(&target)?;
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oscar_cron::Targets;

    fn targets(store: Arc<Mutex<Store>>) -> ChatTargets {
        let allowed = |users: &[&str], home: Option<&str>| Allowed {
            configured: true,
            users: users.iter().map(|u| u.to_string()).collect(),
            everyone: false,
            home: home.map(String::from),
        };
        ChatTargets {
            platforms: vec![
                ("matrix", allowed(&["@yuri:test"], None)),
                ("telegram", allowed(&["5", "@anna"], Some("-100777"))),
                (
                    "discord",
                    Allowed {
                        configured: false,
                        ..Default::default()
                    },
                ),
            ],
            store,
        }
    }

    /// `send_message` refuses a chat it may not post to before anyone is
    /// asked, in the words its run uses.
    #[tokio::test]
    async fn send_message_refuses_before_asking_what_it_would_refuse() {
        use oscar_core::Tool;
        let store = Arc::new(Mutex::new(Store::in_memory().unwrap()));
        store
            .lock()
            .unwrap()
            .note_chat("matrix", "!room:test", "@yuri:test")
            .unwrap();
        let home = oscar_testkit::TempDir::new("send-refuses");
        let tool = crate::messaging::SendMessage::new(
            Arc::new(targets(store)),
            None,
            crate::messaging::Via::Direct(Box::new(crate::connectors::Lookup::load(&home))),
        );
        let ctx = oscar_core::ToolContext::new(home.path());
        let long = "x".repeat(16_001);
        for args in [
            serde_json::json!({"target": "telegram:6", "message": "hi"}),
            serde_json::json!({"target": "discord:1", "message": "hi"}),
            serde_json::json!({"message": "hi"}),
            serde_json::json!({"target": "matrix:!room:test", "message": long}),
        ] {
            let before = tool
                .refuses(&args, &ctx)
                .unwrap_or_else(|| panic!("{args}"));
            let ran = tool.run(args.clone(), &ctx).await.unwrap();
            assert!(ran.is_error);
            let said: serde_json::Value = serde_json::from_str(&ran.content).unwrap();
            assert_eq!(said["error"], before, "{args}");
        }
        let fine = serde_json::json!({"target": "matrix:!room:test", "message": "hi"});
        assert_eq!(tool.refuses(&fine, &ctx), None);
        assert_eq!(
            tool.refuses(&serde_json::json!({"action": "list"}), &ctx),
            None
        );
    }

    #[test]
    fn only_known_allowed_chats_home_channels_and_private_chats() {
        let store = Arc::new(Mutex::new(Store::in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            s.note_chat("matrix", "!room:test", "@yuri:test").unwrap();
            s.note_chat("matrix", "!old:test", "@gone:test").unwrap();
        }
        let t = targets(store);
        assert_eq!(
            t.resolve("matrix:!room:test").unwrap(),
            Target::parse("matrix:!room:test").unwrap()
        );
        assert_eq!(
            t.resolve("telegram").unwrap().room,
            "-100777",
            "home channel"
        );
        assert!(
            t.resolve("telegram:5").is_ok(),
            "an allowed user's private chat"
        );
        let err = t.resolve("telegram:6").unwrap_err();
        assert!(err.contains("not a chat Oscar may post to"), "{err}");
        let err = t.resolve("matrix:!old:test").unwrap_err();
        assert!(err.contains("no longer an allowed user"), "{err}");
        assert!(t.resolve("matrix").unwrap_err().contains("no home channel"));
        assert!(t.resolve("discord:1").unwrap_err().contains("not set up"));
        assert!(
            t.resolve("irc:#x")
                .unwrap_err()
                .contains("not a chat platform")
        );
        let listed: Vec<String> = t.list().iter().map(|(t, _)| t.to_string()).collect();
        assert_eq!(
            listed,
            ["telegram:-100777", "matrix:!room:test", "telegram:5"]
        );
    }
}
