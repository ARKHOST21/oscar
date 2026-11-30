//! What Oscar says about how Claude Code signs in (the `claude-code`
//! provider): which of Claude Code's own methods the environment or the
//! user's Claude Code settings select, and, where nobody watches the run
//! (a gateway, scheduled jobs, `oscar run` without a terminal), that an
//! API key suits such use better than a Claude subscription, whose limits
//! assume ordinary individual use.
//!
//! Only names are ever said (`ANTHROPIC_API_KEY`, `apiKeyHelper`), never a
//! value.

use crate::config::Settings;
use oscar_providers::claude_code::{self, Origin, SignIn};

/// Whether `settings` can reach Claude Code: as the model, or as a
/// fallback behind it.
pub(crate) fn in_play(settings: &Settings) -> bool {
    let is = |s: &Settings| s.provider_id().is_some_and(|p| p.id() == claude_code::ID);
    is(settings)
        || settings
            .fallbacks
            .iter()
            .any(|f| f.resolved.as_ref().is_ok_and(is))
}

/// Where a run is unattended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unattended {
    /// A chat gateway (and the scheduled jobs it runs).
    Gateway,
    /// `oscar run` without a terminal (a script, cron, CI).
    Run,
}

/// `oscar doctor`'s sign-in line for `claude-code`: how Claude Code signs
/// in when started from the environment `oscar doctor` itself runs in
/// (said, since a gateway or a service has an environment of its own).
pub(crate) fn doctor_line(sign_in: SignIn) -> String {
    let said = match (sign_in, sign_in.undo()) {
        (SignIn::Subscription, _) | (_, None) => "your own, inside Claude Code (run `claude` \
             once to sign in); Oscar never sees it. For unattended use (gateways, scheduled \
             jobs, scripts) set ANTHROPIC_API_KEY in the environment Oscar runs in: plan limits \
             assume ordinary individual use"
            .to_string(),
        (other, Some(undo)) => format!(
            "{}; Claude Code reads it itself, Oscar only leaves it in place{}",
            other.words(),
            if other.is_subscription() {
                String::new()
            } else {
                format!(" (not your Claude subscription: {undo} to use that)")
            }
        ),
    };
    format!("{said}. {HERE}")
}

/// What `oscar doctor` adds to what it says of the sign-in and the price:
/// both are read from the environment it runs in.
const HERE: &str = "This is how Claude Code signs in when Oscar is started from \
     here; a gateway or service started elsewhere goes by its own environment, and `oscar \
     usage` says what paid for a session";

/// What to say once when a surface starts on Claude Code: that a variable
/// in the environment or a setting of Claude Code's (not the subscription)
/// signs it in, so nobody is billed by surprise, or, for unattended use on
/// the subscription, that an API key is the better fit. `unattended`:
/// `None` with someone at the terminal (a chat, `oscar run` on a
/// terminal). `None` back: nothing worth saying.
pub(crate) fn note(sign_in: SignIn, unattended: Option<Unattended>) -> Option<String> {
    let other = (!sign_in.is_subscription())
        .then(|| Some((sign_in.variable()?, sign_in.origin()?, sign_in.undo()?)))
        .flatten();
    match (other, unattended) {
        (Some((name, origin, _)), Some(Unattended::Gateway)) => Some(format!(
            "claude-code: Claude Code signs in with {} here, not your Claude subscription \
             ({name} is set in {})",
            sign_in.words(),
            match origin {
                Origin::Environment => "the environment the gateway runs in",
                Origin::Settings => "Claude Code's settings.json",
            }
        )),
        // A script given a key was given it on purpose: nothing to say.
        (Some(_), Some(Unattended::Run)) => None,
        (Some((_, _, undo)), None) => Some(format!(
            "claude-code: Claude Code signs in with {} here, not your Claude subscription \
             ({undo} to use the subscription)",
            sign_in.words()
        )),
        (None, Some(Unattended::Gateway)) => Some(
            "claude-code: this gateway runs on your Claude subscription, whose limits assume \
             ordinary individual use. For a gateway or scheduled jobs that run unattended, an \
             API key is the better fit: set ANTHROPIC_API_KEY in the environment the gateway \
             runs in (not credentials.env) and Claude Code uses it"
                .to_string(),
        ),
        (None, Some(Unattended::Run)) => Some(
            "claude-code: no terminal here, so this looks like a script or a scheduled run. \
             Your Claude subscription's limits assume ordinary individual use; for unattended \
             runs set ANTHROPIC_API_KEY in the environment (not credentials.env) and Claude \
             Code uses it"
                .to_string(),
        ),
        (None, None) => None,
    }
}

/// [`note`] for the environment Oscar runs in, when `settings` can reach
/// Claude Code.
pub(crate) fn note_for(settings: &Settings, unattended: Unattended) -> Option<String> {
    in_play(settings)
        .then(|| note(SignIn::detect(), Some(unattended)))
        .flatten()
}

/// [`note`] for a surface with someone at the terminal.
pub(crate) fn attended_note(settings: &Settings) -> Option<String> {
    in_play(settings)
        .then(|| note(SignIn::detect(), None))
        .flatten()
}

/// [`attended_note`] for a chat whose model was switched (`/model`): said
/// when the switch brings Claude Code in (`to` can reach it, `from` could
/// not), since the chat's start had nothing to say of it then.
pub(crate) fn switch_note(from: &Settings, to: &Settings) -> Option<String> {
    switch_note_as(in_play(from), in_play(to), None, SignIn::detect)
}

/// [`switch_note`] for a chat gateway's conversation (`!model`): what the
/// gateway says as it starts on Claude Code, said in the chat when a
/// switch brings Claude Code in. The gateway itself runs the turns, so its
/// environment is the one that counts.
pub(crate) fn gateway_switch_note(from: &Settings, to: &Settings) -> Option<String> {
    switch_note_as(
        in_play(from),
        in_play(to),
        Some(Unattended::Gateway),
        SignIn::detect,
    )
}

/// [`switch_note`]: `before` and `now` say whether Claude Code could be
/// reached before the switch and can be after it.
fn switch_note_as(
    before: bool,
    now: bool,
    unattended: Option<Unattended>,
    sign_in: impl FnOnce() -> SignIn,
) -> Option<String> {
    (now && !before)
        .then(|| note(sign_in(), unattended))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENV: Origin = Origin::Environment;
    const SET: Origin = Origin::Settings;

    #[test]
    fn unattended_use_on_a_subscription_is_pointed_to_an_api_key() {
        for sign_in in [SignIn::Subscription, SignIn::SubscriptionToken(ENV)] {
            for place in [Unattended::Gateway, Unattended::Run] {
                let said = note(sign_in, Some(place)).unwrap();
                assert!(said.contains("ANTHROPIC_API_KEY"), "{said}");
                assert!(said.contains("ordinary individual use"), "{said}");
                assert!(
                    said.contains("not credentials.env"),
                    "says where the key goes: {said}"
                );
            }
            // Someone at the terminal: nothing to say.
            assert_eq!(note(sign_in, None), None);
        }
    }

    #[test]
    fn a_key_from_the_environment_is_said_at_a_gateway_and_never_shown() {
        let said = note(SignIn::ApiKey(ENV), Some(Unattended::Gateway)).unwrap();
        assert!(
            said.contains("ANTHROPIC_API_KEY is set in the environment the gateway runs in")
                && said.contains("not your Claude subscription"),
            "{said}"
        );
        // With a key, a script is what the key is for: no hint.
        assert_eq!(note(SignIn::ApiKey(ENV), Some(Unattended::Run)), None);
        assert_eq!(note(SignIn::Bedrock(ENV), Some(Unattended::Run)), None);
        assert_eq!(note(SignIn::KeyHelper, Some(Unattended::Run)), None);
        // Someone at the terminal is told once, with how to go back: a
        // key exported for other tools must not bill them by surprise.
        let said = note(SignIn::ApiKey(ENV), None).unwrap();
        assert!(
            said.contains("not your Claude subscription")
                && said.contains("unset ANTHROPIC_API_KEY for Oscar"),
            "{said}"
        );
        assert!(
            note(SignIn::Vertex(ENV), None)
                .unwrap()
                .contains("CLAUDE_CODE_USE_VERTEX")
        );
    }

    #[test]
    fn a_sign_in_from_claude_codes_own_settings_is_said_to_be_there() {
        let helper = note(SignIn::KeyHelper, None).unwrap();
        assert!(
            helper.contains("the key the apiKeyHelper in Claude Code's settings.json gives")
                && helper.contains("remove apiKeyHelper from Claude Code's settings.json"),
            "{helper}"
        );
        let gateway = note(SignIn::Bedrock(SET), Some(Unattended::Gateway)).unwrap();
        assert!(
            gateway.contains("CLAUDE_CODE_USE_BEDROCK is set in Claude Code's settings.json"),
            "{gateway}"
        );
        let doctor = doctor_line(SignIn::KeyHelper);
        assert!(
            doctor.contains("apiKeyHelper in Claude Code's settings.json")
                && doctor.contains("not your Claude subscription"),
            "{doctor}"
        );
        assert!(
            doctor_line(SignIn::ApiKey(SET))
                .contains("ANTHROPIC_API_KEY from Claude Code's settings.json")
        );
    }

    /// A chat that starts on another model and is switched to Claude Code
    /// is told what its start would have said; a switch within Claude
    /// Code, or away from it, says nothing again.
    #[test]
    fn a_switch_to_claude_code_says_what_the_start_would_have() {
        let key = || SignIn::ApiKey(ENV);
        let said = switch_note_as(false, true, None, key).unwrap();
        assert_eq!(Some(said.clone()), note(key(), None));
        assert!(
            said.contains("not your Claude subscription")
                && said.contains("unset ANTHROPIC_API_KEY for Oscar"),
            "{said}"
        );
        assert_eq!(
            switch_note_as(true, true, None, key),
            None,
            "said at the start"
        );
        assert_eq!(switch_note_as(true, false, None, key), None);
        assert_eq!(switch_note_as(false, false, None, key), None);
        // On the subscription with someone at the terminal: nothing.
        assert_eq!(
            switch_note_as(false, true, None, || SignIn::Subscription),
            None
        );
        // Not even looked up when Claude Code is not what was switched to.
        assert_eq!(switch_note_as(false, false, None, || unreachable!()), None);
        // In a gateway's chat: what the gateway says at its start, a key
        // by its name and place, the subscription with the hint that
        // unattended use suits an API key.
        let gateway = Some(Unattended::Gateway);
        let said = switch_note_as(false, true, gateway, key).unwrap();
        assert!(
            said.contains("ANTHROPIC_API_KEY is set in the environment the gateway runs in")
                && said.contains("not your Claude subscription"),
            "{said}"
        );
        let said = switch_note_as(false, true, gateway, || SignIn::Subscription).unwrap();
        assert!(said.contains("ordinary individual use"), "{said}");
        assert_eq!(switch_note_as(true, true, gateway, key), None);
        // The providers added later are named like the others.
        let said = switch_note_as(false, true, None, || SignIn::AnthropicAws(ENV)).unwrap();
        assert!(
            said.contains("Claude Platform on AWS")
                && said.contains("unset CLAUDE_CODE_USE_ANTHROPIC_AWS for Oscar"),
            "{said}"
        );
    }

    #[test]
    fn the_doctor_says_which_sign_in_is_in_play() {
        let own = doctor_line(SignIn::Subscription);
        assert!(own.contains("run `claude` once") && own.contains("ANTHROPIC_API_KEY"));
        let key = doctor_line(SignIn::ApiKey(ENV));
        assert!(
            key.contains("ANTHROPIC_API_KEY from the environment")
                && key.contains("not your Claude subscription: unset ANTHROPIC_API_KEY for Oscar"),
            "{key}"
        );
        // Always with whose environment that is.
        for line in [&own, &key] {
            assert!(
                line.contains("when Oscar is started from here")
                    && line.contains("`oscar usage` says what paid for a session"),
                "{line}"
            );
        }
        let token = doctor_line(SignIn::SubscriptionToken(ENV));
        assert!(
            token.contains("CLAUDE_CODE_OAUTH_TOKEN") && !token.contains("not your Claude"),
            "{token}"
        );
    }
}
