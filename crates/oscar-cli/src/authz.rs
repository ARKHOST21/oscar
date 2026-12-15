//! Who may do what in a chat gateway shared by several people.
//!
//! - Allowed users (`<platform>_allowed_users`, and people approved by
//!   pairing) may talk to Oscar, start a fresh conversation of their own,
//!   queue, steer, ask aside, stop their own turns and see their own jobs.
//! - Admins (`<platform>_admins`; by default the configured allowed users,
//!   so whoever set Oscar up stays one) may also change the approval mode
//!   and the model, manage everyone's jobs and background prompts, approve
//!   pairing codes, decide skill proposals, and control the gateway
//!   (`!restart`, `!update`, `!platform`, `!voice`).
//! - Approvers (`approvers` / `<platform>_approvers`; by default the admins)
//!   are the only ones whose answer to an approval prompt counts.
//!
//! With the defaults and no pairing, every allowed user is an admin and an
//! approver: an existing setup behaves exactly as before.

use crate::chat_cmd::{list, telegram_users};
use crate::connectors::Lookup;
use oscar_gateway::Access;
use oscar_gateway::commands::RoomCommand;
use std::collections::BTreeSet;

/// Whose subscription a model runs on, as far as the gateway can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ownership {
    Owner,
    NotOwner,
    /// Several allowed users and no admins: set `<PLATFORM>_ADMINS`.
    Unknown,
}

/// The admins and approvers of one platform, as configured.
#[derive(Debug, Clone, Default)]
pub(crate) struct Roles {
    /// `None`: the configured allowed users (everyone with allow-all).
    admins: Option<BTreeSet<String>>,
    /// `None`: the admins.
    approvers: Option<BTreeSet<String>>,
}

/// A list of user ids in a platform's own form (Telegram: numeric ids and
/// lower-cased `@names`; Slack: upper-cased member ids).
fn users(platform: &str, raw: Option<String>) -> Option<BTreeSet<String>> {
    raw.filter(|r| !r.trim().is_empty())
        .map(|raw| match platform {
            "telegram" => telegram_users(Some(raw)).0,
            "slack" => crate::chat_cmd::slack_users(Some(raw)),
            _ => list(Some(raw)),
        })
}

impl Roles {
    pub fn load(lookup: &Lookup, platform: &str) -> Self {
        let prefix = platform.to_ascii_uppercase();
        Self {
            admins: users(platform, lookup.get(&format!("{prefix}_ADMINS"))),
            approvers: users(
                platform,
                lookup
                    .get(&format!("{prefix}_APPROVERS"))
                    .or_else(|| lookup.get("OSCAR_APPROVERS")),
            ),
        }
    }

    #[cfg(test)]
    pub fn with(admins: Option<&[&str]>, approvers: Option<&[&str]>) -> Self {
        let set = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        Self {
            admins: admins.map(set),
            approvers: approvers.map(set),
        }
    }

    /// The admins, when they are a fixed list (`None`: everyone allowed).
    fn admin_set(&self, access: &Access) -> Option<BTreeSet<String>> {
        match &self.admins {
            Some(set) => Some(set.clone()),
            None if access.allow_all_users => None,
            None => Some(access.allowed_users.clone()),
        }
    }

    pub fn is_admin(&self, access: &Access, sender: &str) -> bool {
        access.allows(sender)
            && self
                .admin_set(access)
                .is_none_or(|admins| admins.contains(sender))
    }

    /// Whether `sender` owns the subscription a model like Claude Code runs
    /// on: the configured admins, else the only allowed user. With several
    /// allowed users and no admins (or everyone allowed), nobody can tell.
    pub fn subscription_owner(&self, access: &Access, sender: &str) -> Ownership {
        match &self.admins {
            Some(admins) if admins.contains(sender) && access.allows(sender) => Ownership::Owner,
            Some(_) => Ownership::NotOwner,
            None if !access.allow_all_users && access.allowed_users.len() == 1 => {
                if access.allowed_users.contains(sender) {
                    Ownership::Owner
                } else {
                    Ownership::NotOwner
                }
            }
            None => Ownership::Unknown,
        }
    }

    /// Who may answer approval prompts, for [`Access::approvers`].
    pub fn approver_set(&self, access: &Access) -> Option<BTreeSet<String>> {
        match &self.approvers {
            Some(set) => Some(set.clone()),
            None => self.admin_set(access),
        }
    }

    /// `whoami`: what `sender` may do here.
    pub fn describe(&self, access: &Access, sender: &str, paired: bool) -> String {
        let mut parts = vec![if paired && !access.allowed_users.contains(sender) {
            "approved by pairing".to_string()
        } else {
            "on my list of allowed users".to_string()
        }];
        if self.is_admin(access, sender) {
            parts.push("an admin".into());
        }
        if access.may_approve(sender) {
            parts.push("you can answer approvals".into());
        }
        format!("You are {sender}, {}.", parts.join(", "))
    }
}

/// The admin-only room commands, by the name a refusal gives; `None` for
/// what every allowed user may do.
pub(crate) fn admin_only(command: &RoomCommand) -> Option<&'static str> {
    match command {
        RoomCommand::Approvals(_) => Some("approvals"),
        RoomCommand::Model(Some(_)) => Some("model"),
        // Priority processing is billed at higher rates.
        RoomCommand::Fast(Some(_)) => Some("fast"),
        // Skills belong to everyone who talks to Oscar.
        RoomCommand::Accept(_) => Some("accept"),
        RoomCommand::Reject(_) => Some("reject"),
        // Whether skill changes wait for a human.
        RoomCommand::Skills(args) if crate::learning::sets_skills_approval(args) => {
            Some("skills approval")
        }
        // The notes kept beside read-only skills load into every chat.
        RoomCommand::Skills(args) if crate::learning::changes_notes(args) => Some("skills notes"),
        // Memory is shared too: deciding on a waiting change is an admin's.
        RoomCommand::Memory(args) if args.starts_with("approve") || args.starts_with("reject") => {
            Some("memory approve/reject")
        }
        // The platform's home channel, and whether a room needs a mention.
        RoomCommand::SetHome => Some("sethome"),
        RoomCommand::Curator(_) => Some("curator"),
        RoomCommand::Mention(Some(_)) => Some("mention"),
        // Turns that come back on their own cost money: setting one is an
        // admin's (looking at it, pausing or stopping it is anyone's).
        RoomCommand::Loop(args) | RoomCommand::Heartbeat(args) if sets_repeat(args) => {
            Some(if matches!(command, RoomCommand::Loop(_)) {
                "loop"
            } else {
                "heartbeat"
            })
        }
        _ => None,
    }
}

/// Why someone who may not answer approvals may not switch a conversation
/// to the yolo approval mode with `command`; `None` for every other
/// command, and for an approver. Yolo answers each dangerous command with
/// a yes, so it is chosen by someone whose own yes would count: an admin
/// who is no approver sets every other mode, as before.
pub(crate) fn yolo_refusal(
    prefix: &str,
    command: &RoomCommand,
    may_approve: bool,
) -> Option<String> {
    match command {
        RoomCommand::Approvals(args) if !may_approve && crate::live::asks_for_yolo(args) => {
            Some(format!(
                "{prefix}yolo runs dangerous commands without asking, so it is for those who \
                 may answer approvals here; ask one of them."
            ))
        }
        _ => None,
    }
}

/// Whether `!loop` / `!heartbeat` arguments set a prompt (rather than look
/// at, pause, resume or stop the one there is).
fn sets_repeat(args: &str) -> bool {
    let first = args.split_whitespace().next().unwrap_or("");
    !matches!(
        first.to_ascii_lowercase().as_str(),
        "" | "status" | "show" | "stop" | "clear" | "off" | "cancel" | "pause" | "resume"
    )
}

/// What a non-admin is told.
pub(crate) fn refusal(prefix: &str, name: &str) -> String {
    format!("{prefix}{name} is for admins of this bot; ask one of them.")
}

/// `learn` writes the skill at once (`skill_review_apply = direct`, the
/// default): then it is for admins. With `propose` it only proposes a
/// skill, which anyone allowed may do.
pub(crate) fn learn_refusal(prefix: &str, admin: bool, direct: bool) -> Option<String> {
    (direct && !admin).then(|| {
        format!(
            "{prefix}learn writes skills at once here (skill_review_apply = direct), so it is \
             for admins of this bot; ask one of them."
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access(users: &[&str]) -> Access {
        let mut access = Access {
            own_user: Some("bot".into()),
            ..Default::default()
        };
        access.allowed_users = users.iter().map(|s| s.to_string()).collect();
        access
    }

    #[test]
    fn by_default_every_allowed_user_is_admin_and_approver() {
        let mut access = access(&["alice", "bob"]);
        let roles = Roles::default();
        access.approvers = roles.approver_set(&access);
        for who in ["alice", "bob"] {
            assert!(roles.is_admin(&access, who));
            assert!(access.may_approve(who));
        }
        assert!(!roles.is_admin(&access, "mallory"));
        assert!(!access.may_approve("mallory"));
        assert!(!roles.is_admin(&access, "bot"));
        // Everyone, with allow-all: as before.
        let open = Access {
            allow_all_users: true,
            ..Default::default()
        };
        assert!(roles.is_admin(&open, "anyone"));
        assert_eq!(roles.approver_set(&open), None);
    }

    #[test]
    fn paired_users_chat_but_neither_administer_nor_approve() {
        let mut access = access(&["alice"]);
        access.extra_users = oscar_gateway::ExtraUsers::new(|u| u == "carol");
        let roles = Roles::default();
        access.approvers = roles.approver_set(&access);
        assert!(access.allows("carol"));
        assert!(!roles.is_admin(&access, "carol"));
        assert!(!access.may_approve("carol"));
        assert!(roles.describe(&access, "carol", true).contains("pairing"));
        assert!(roles.describe(&access, "alice", false).contains("an admin"));
    }

    #[test]
    fn configured_admins_and_approvers_narrow_the_roles() {
        let mut access = access(&["alice", "bob", "carol"]);
        let roles = Roles::with(Some(&["alice"]), Some(&["alice", "bob"]));
        access.approvers = roles.approver_set(&access);
        assert!(roles.is_admin(&access, "alice"));
        assert!(!roles.is_admin(&access, "bob"));
        assert!(access.may_approve("bob"));
        assert!(!access.may_approve("carol"));
        // Approvers default to the admins.
        let roles = Roles::with(Some(&["alice"]), None);
        access.approvers = roles.approver_set(&access);
        assert!(!access.may_approve("bob"));
        // An admin must still be allowed to talk at all.
        let roles = Roles::with(Some(&["dave"]), None);
        assert!(!roles.is_admin(&access, "dave"));
    }

    /// Yolo is chosen by someone who may answer approvals; the other
    /// modes, and leaving yolo, stay with the admins.
    #[test]
    fn only_an_approver_switches_a_chat_to_yolo() {
        let yolo = |args: &str| RoomCommand::Approvals(args.into());
        for args in [
            "yolo",
            "yolo save",
            "save yolo",
            "YOLO",
            // However `save` is written: what the command would switch to
            // yolo is what is refused.
            "--SAVE yolo",
            "--Save YOLO",
            "yolo --SAVE",
            "SAVE yolo",
        ] {
            assert_eq!(admin_only(&yolo(args)), Some("approvals"), "{args}");
            let no = yolo_refusal("!", &yolo(args), false).unwrap_or_default();
            assert!(no.contains("!yolo") && no.contains("approvals"), "{no}");
            assert_eq!(yolo_refusal("!", &yolo(args), true), None, "{args}");
        }
        for args in [
            "",
            "auto",
            "ask save",
            "never",
            "yolo off",
            "yolo off --SAVE",
        ] {
            assert_eq!(yolo_refusal("!", &yolo(args), false), None, "{args}");
        }
        assert_eq!(yolo_refusal("!", &RoomCommand::New(None), false), None);
    }

    #[test]
    fn admin_commands_are_named() {
        assert_eq!(
            admin_only(&RoomCommand::Approvals("auto".into())),
            Some("approvals")
        );
        assert_eq!(
            admin_only(&RoomCommand::Model(Some("x".into()))),
            Some("model")
        );
        assert_eq!(admin_only(&RoomCommand::Model(None)), None);
        assert_eq!(admin_only(&RoomCommand::New(None)), None);
        assert_eq!(admin_only(&RoomCommand::Stop), None);
        // `model --once` is a model switch too: admins only.
        assert_eq!(
            admin_only(&RoomCommand::Model(Some("--once openrouter:x/y".into()))),
            Some("model")
        );
        // Your own conversation's busy mode and footer are not.
        assert_eq!(admin_only(&RoomCommand::Busy(Some("queue".into()))), None);
        assert_eq!(admin_only(&RoomCommand::Footer(Some(true))), None);
    }

    #[test]
    fn learn_is_for_admins_only_when_it_writes_skills_at_once() {
        assert_eq!(learn_refusal("!", false, false), None);
        assert_eq!(learn_refusal("!", true, false), None);
        assert_eq!(learn_refusal("!", true, true), None);
        let no = learn_refusal("!", false, true).expect("refused");
        assert!(no.starts_with("!learn") && no.contains("admins"), "{no}");
        assert!(refusal("!", "model").starts_with("!model is for admins"));
        // Looking at the skill approval setting is anyone's; changing it an admin's.
        assert_eq!(admin_only(&RoomCommand::Skills("approval".into())), None);
        assert_eq!(
            admin_only(&RoomCommand::Skills("approval off".into())),
            Some("skills approval")
        );
        assert_eq!(admin_only(&RoomCommand::Skills("diff p-1".into())), None);
    }

    #[test]
    fn learn_is_for_admins_by_default_and_for_everyone_allowed_with_propose() {
        let home = oscar_testkit::TempDir::new("authz-learn");
        let direct = || crate::learning::applies_directly(&home);
        // Nothing set: writes are direct, so only admins learn.
        assert!(direct());
        assert!(learn_refusal("!", false, direct()).is_some());
        assert_eq!(learn_refusal("!", true, direct()), None);
        std::fs::write(
            home.join("config.toml"),
            "skill_review_apply = \"propose\"\n",
        )
        .unwrap();
        assert!(!direct());
        assert_eq!(learn_refusal("!", false, direct()), None);
        std::fs::write(
            home.join("config.toml"),
            "skill_review_apply = \"direct\"\n",
        )
        .unwrap();
        assert!(learn_refusal("!", false, direct()).is_some());
    }
}
