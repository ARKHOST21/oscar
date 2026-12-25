//! How the tools of one agent are put together beyond the plain registry:
//! the file tools with their guards (automatic checkpoints, the stale-file
//! guard), and the wrapper that saves large outputs.

use crate::connectors::Lookup;
use crate::{Cfg, SandboxMode};
use oscar_core::{Tool, Toolbox};
use oscar_tools::ChangesFiles;
use oscar_tools::big_output::{OutputStore, SavingOutputs};
use oscar_tools::file_state::{FileState, Guarded, Tracked};
use oscar_tools::lsp::{Diagnosed, LspSettings};
use oscar_tools::{Checkpointed, EditFile, Patch, ReadFile, WriteFile};
use std::path::PathBuf;
use std::sync::Arc;

/// Output `bash` keeps from one command when large outputs are saved: the
/// toolbox shows the model head and tail and saves the rest.
const SAVED_OUTPUT_CAP: usize = 8 * 1024 * 1024;

/// An on/off setting: `off`, `false`, `no`, `0` (any case) turn it off,
/// `on`, `true`, `yes`, `1` on; anything else (or unset) is `default`.
pub fn switch(lookup: &Lookup, variable: &str, default: bool) -> bool {
    match lookup
        .get(variable)
        .map(|v| v.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("off" | "false" | "no" | "0") => false,
        Some("on" | "true" | "yes" | "1") => true,
        _ => default,
    }
}

/// Where a turn's changes are saved first (`auto_checkpoints`). One for the
/// tools of a conversation, so that a turn has one checkpoint. They copy
/// local files; over SSH the files are elsewhere.
pub fn checkpoints(cfg: &Cfg) -> Option<Arc<oscar_tools::AutoCheckpoints>> {
    match cfg.sandbox {
        SandboxMode::Ssh => None,
        _ => crate::rollback::auto_checkpoints(cfg),
    }
}

/// `read_file`, `write_file`, `edit_file` and `patch`, each wrapped as
/// configured: writes snapshot into the turn's automatic checkpoint, and
/// with `guard` (a conversation's file state) reads are remembered and a
/// write to a file that changed since is refused.
///
/// `auto`: the conversation's [`checkpoints`], which its `bash` shares.
pub fn file_tools(
    cfg: &Cfg,
    guard: Option<Arc<FileState>>,
    auto: Option<Arc<oscar_tools::AutoCheckpoints>>,
) -> Vec<Box<dyn Tool>> {
    let lsp = lsp_settings(cfg);
    // Innermost first: the checkpoint is taken just before the write, the
    // guard refuses before either, diagnostics come after all of it.
    fn diagnosed<U: ChangesFiles + 'static>(
        tool: U,
        lsp: &Option<Arc<LspSettings>>,
    ) -> Box<dyn Tool> {
        match lsp {
            Some(s) => Box::new(Diagnosed::new(tool, s.clone())),
            None => Box::new(tool),
        }
    }
    fn guarded<U: ChangesFiles + 'static>(
        tool: U,
        guard: &Option<Arc<FileState>>,
        lsp: &Option<Arc<LspSettings>>,
    ) -> Box<dyn Tool> {
        match guard {
            Some(g) => diagnosed(Guarded::new(tool, g.clone()), lsp),
            None => diagnosed(tool, lsp),
        }
    }
    fn writer<U: ChangesFiles + 'static>(
        tool: U,
        auto: &Option<Arc<oscar_tools::AutoCheckpoints>>,
        guard: &Option<Arc<FileState>>,
        lsp: &Option<Arc<LspSettings>>,
    ) -> Box<dyn Tool> {
        match auto {
            Some(a) => guarded(Checkpointed::new(tool, a.clone()), guard, lsp),
            None => guarded(tool, guard, lsp),
        }
    }
    let read: Box<dyn Tool> = match &guard {
        Some(g) => Box::new(Tracked::new(ReadFile, g.clone())),
        None => Box::new(ReadFile),
    };
    vec![
        read,
        writer(WriteFile, &auto, &guard, &lsp),
        writer(EditFile, &auto, &guard, &lsp),
        writer(Patch, &auto, &guard, &lsp),
    ]
}

/// Diagnostics after edits (`lsp`, on by default): which servers and how
/// long to wait. `None` when off, and over SSH (the files are elsewhere).
pub fn lsp_settings(cfg: &Cfg) -> Option<Arc<LspSettings>> {
    let lookup = Lookup::load(&cfg.home);
    if cfg.sandbox == SandboxMode::Ssh || !switch(&lookup, "OSCAR_LSP", true) {
        return None;
    }
    let mut settings = LspSettings {
        log: Some(cfg.home.join("logs").join("lsp.log")),
        ..Default::default()
    };
    if let Some(ms) = lookup
        .get("OSCAR_LSP_WAIT_MS")
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        settings.wait = std::time::Duration::from_millis(ms.clamp(100, 60_000));
    }
    for lang in oscar_tools::lsp::LANGUAGES {
        let var = format!("OSCAR_LSP_{}", lang.id.to_ascii_uppercase());
        if let Some(value) = lookup.get(&var) {
            settings
                .servers
                .insert(lang.id.to_string(), oscar_tools::lsp::parse_command(&value));
        }
    }
    Some(Arc::new(settings))
}

/// Whether writes are checked against what the model last saw
/// (`stale_file_guard`, on by default).
pub fn stale_guard_on(cfg: &Cfg) -> bool {
    switch(&Lookup::load(&cfg.home), "OSCAR_STALE_FILE_GUARD", true)
}

/// Where large outputs are saved: the workspace's `.oscar/outputs`, unless
/// that is inside Oscar's own home (host mode started there), where the
/// model may not read; then `$OSCAR_HOME/outputs`, which file tools may
/// read (`true`).
pub fn outputs_dir(cfg: &Cfg) -> (PathBuf, bool) {
    let in_workspace = cfg.workspace.join(".oscar").join("outputs");
    let real = |p: &std::path::Path| {
        // The nearest existing ancestor, resolved, plus the rest.
        let mut current = p.to_path_buf();
        let mut tail = Vec::new();
        loop {
            if let Ok(real) = current.canonicalize() {
                let mut out = real;
                for part in tail.iter().rev() {
                    out.push(part);
                }
                return out;
            }
            match (current.file_name(), current.parent()) {
                (Some(name), Some(parent)) => {
                    tail.push(name.to_os_string());
                    current = parent.to_path_buf();
                }
                _ => return p.to_path_buf(),
            }
        }
    };
    if cfg.sandbox == SandboxMode::Host && real(&in_workspace).starts_with(real(&cfg.home)) {
        (cfg.home.join("outputs"), true)
    } else {
        (in_workspace, false)
    }
}

/// The store for large outputs, unless saving is off (`tool_output_save`).
pub fn output_store(cfg: &Cfg) -> Option<Arc<OutputStore>> {
    let lookup = Lookup::load(&cfg.home);
    if !switch(&lookup, "OSCAR_TOOL_OUTPUT_SAVE", true) {
        return None;
    }
    let mut store = match (cfg.sandbox, cfg.reach()) {
        // Over SSH the file tools read the remote host: the outputs go to
        // the remote workspace.
        (SandboxMode::Ssh, oscar_core::Reach::Remote(remote)) => {
            let root = remote.0.root();
            OutputStore::new(
                oscar_tools::files::Fs::Remote(remote.0.clone()),
                root.join(".oscar").join("outputs"),
                root,
            )
        }
        _ => OutputStore::new(
            oscar_tools::files::Fs::Local,
            outputs_dir(cfg).0,
            cfg.workspace.clone(),
        ),
    };
    if let Some(limit) = lookup
        .get("OSCAR_TOOL_OUTPUT_LIMIT")
        .and_then(|v| v.trim().parse::<usize>().ok())
    {
        store = store.with_limit(limit);
    }
    Some(Arc::new(store))
}

/// `tools` with large results saved and shortened, when saving is on.
pub fn save_outputs(cfg: &Cfg, tools: Arc<dyn Toolbox>) -> Arc<dyn Toolbox> {
    match output_store(cfg) {
        Some(store) => Arc::new(SavingOutputs::new(tools, store)),
        None => tools,
    }
}

/// `bash_auto_background_secs`: a foreground command still running after
/// this many seconds moves to the background and the model gets its
/// process id. Off when unset, `0` or `off`.
pub fn auto_background(cfg: &Cfg) -> Option<std::time::Duration> {
    Lookup::load(&cfg.home)
        .get("OSCAR_BASH_AUTO_BACKGROUND_SECS")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .map(std::time::Duration::from_secs)
}

/// How much output `bash` keeps from one command.
pub fn bash_output_cap(cfg: &Cfg) -> usize {
    if switch(&Lookup::load(&cfg.home), "OSCAR_TOOL_OUTPUT_SAVE", true) {
        SAVED_OUTPUT_CAP
    } else {
        oscar_tools::shell::DEFAULT_OUTPUT_CAP
    }
}

#[cfg(test)]
mod refuses_tests {
    use super::*;
    use oscar_core::ToolContext;

    fn cfg(home: &std::path::Path) -> Cfg {
        std::fs::write(home.join("config.toml"), "").unwrap();
        let file = crate::config::FileConfig::load(home).unwrap();
        let env = |name: &str| match name {
            "OPENAI_API_KEY" => Some("sk-not-used".to_string()),
            "OPENAI_BASE_URL" => Some("http://127.0.0.1:9/v1".to_string()),
            "OSCAR_MODEL" => Some("m".to_string()),
            _ => None,
        };
        let settings = crate::config::Settings::resolve(
            home,
            &crate::config::Flags::default(),
            &env,
            file.as_ref(),
            &crate::config::Credentials::default(),
        )
        .unwrap();
        Cfg {
            home: home.to_path_buf(),
            workspace: home.to_path_buf(),
            db: home.join("state.db"),
            settings,
            main: None,
            approve: crate::ApproveMode::Auto,
            approve_source: crate::config::Source::Default,
            sandbox: crate::SandboxMode::Host,
            sandbox_source: crate::config::Source::Default,
            allow_home_workspace: None,
            tool_flags: Vec::new(),
            max_turns: None,
        }
    }

    /// The file tools as a conversation gets them, each inside its
    /// checkpoint, file-state guard and diagnostics, still say what they
    /// would refuse before anyone is asked.
    #[test]
    fn the_wrapped_file_tools_still_say_what_they_would_refuse() {
        let home = oscar_testkit::TempDir::new("tool-setup-refuses");
        let ws = home.join("ws");
        std::fs::create_dir_all(ws.join(".git/hooks")).unwrap();
        std::fs::write(ws.join("notes.txt"), "old\n").unwrap();
        let cfg = cfg(home.path());
        assert!(lsp_settings(&cfg).is_some() && crate::rollback::auto_checkpoints(&cfg).is_some());
        let tools = file_tools(
            &cfg,
            Some(Arc::new(FileState::default())),
            checkpoints(&cfg),
        );
        let tool = |name: &str| tools.iter().find(|t| t.spec().name == name).unwrap();
        let ctx = ToolContext::new(&ws);
        for (name, args) in [
            (
                "write_file",
                serde_json::json!({"path": ".git/hooks/pre-commit", "content": "x"}),
            ),
            (
                "edit_file",
                serde_json::json!({"path": ".git/config", "old": "a", "new": "b"}),
            ),
            (
                "patch",
                serde_json::json!({"patch": "*** Begin Patch\n*** Add File: .git/hooks/x\n+x\n*** End Patch"}),
            ),
        ] {
            let why = tool(name)
                .refuses(&args, &ctx)
                .unwrap_or_else(|| panic!("{name}"));
            assert!(why.contains("inside .git"), "{name}: {why}");
        }
        let fine = serde_json::json!({"path": "notes.txt", "content": "new"});
        assert_eq!(tool("write_file").refuses(&fine, &ctx), None);
    }
}
