//! What the global command-line switches change for the whole process:
//! `--safe-mode`, `--ignore-rules`, `--ignore-user-config`, `--reasoning`
//! and `oscar run -z`. Set once in `main` right after the command line is
//! read, then asked by the places they affect.
//!
//! None of them relaxes anything: safe mode only leaves extensions out
//! (plugins, hooks, MCP servers, Lua tools, project and extra skill
//! folders), never approvals, the sandbox or the workspace guard.

use oscar_core::ReasoningEffort;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

static SAFE_MODE: AtomicBool = AtomicBool::new(false);
static IGNORE_RULES: AtomicBool = AtomicBool::new(false);
static IGNORE_USER_CONFIG: AtomicBool = AtomicBool::new(false);
static BARE: AtomicBool = AtomicBool::new(false);
static REASONING: OnceLock<ReasoningEffort> = OnceLock::new();

/// `--safe-mode`: no plugins, hooks, MCP servers, Lua tools, or skills from
/// project and extra folders, for troubleshooting.
pub fn set_safe_mode(on: bool) {
    SAFE_MODE.store(on, Ordering::Relaxed);
}

pub fn safe_mode() -> bool {
    SAFE_MODE.load(Ordering::Relaxed)
}

/// `--ignore-rules`: the workspace's context files (AGENTS.md, OSCAR.md,
/// CLAUDE.md, .cursorrules, …) stay out of the prompt.
pub fn set_ignore_rules(on: bool) {
    IGNORE_RULES.store(on, Ordering::Relaxed);
}

pub fn ignore_rules() -> bool {
    IGNORE_RULES.load(Ordering::Relaxed)
}

/// `--ignore-user-config`: the built-in defaults instead of config.toml,
/// which is not written either; keys still come from the environment and
/// credentials.env, and the approval and sandbox settings still apply (see
/// `FileConfig::safety_only`), so the flag can never loosen them.
pub fn set_ignore_user_config(on: bool) {
    IGNORE_USER_CONFIG.store(on, Ordering::Relaxed);
}

pub fn ignore_user_config() -> bool {
    IGNORE_USER_CONFIG.load(Ordering::Relaxed)
}

/// `oscar run -z`: only the final answer reaches stdout, nothing reaches
/// stderr, and nobody is asked anything.
pub fn set_bare(on: bool) {
    BARE.store(on, Ordering::Relaxed);
}

pub fn bare() -> bool {
    BARE.load(Ordering::Relaxed)
}

/// `--reasoning <level>` for this process (over `reasoning_effort`).
pub fn set_reasoning(effort: ReasoningEffort) {
    let _ = REASONING.set(effort);
}

pub fn reasoning() -> Option<ReasoningEffort> {
    REASONING.get().copied()
}

/// The switches in force, for `oscar doctor` and the chats' notes.
pub fn active() -> Vec<&'static str> {
    let mut on = Vec::new();
    if safe_mode() {
        on.push("--safe-mode (no plugins, hooks, MCP servers, Lua tools or project skills)");
    }
    if ignore_rules() {
        on.push("--ignore-rules (no project context files)");
    }
    if ignore_user_config() {
        on.push(
            "--ignore-user-config (config.toml ignored except the approval and sandbox settings)",
        );
    }
    on
}
