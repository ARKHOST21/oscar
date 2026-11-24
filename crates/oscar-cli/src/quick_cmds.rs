//! Quick commands: chat commands of your own, in config.toml.
//!
//! ```toml
//! [[quick_commands]]
//! name = "gpu"
//! type = "exec"
//! command = "nvidia-smi --query-gpu=utilization.gpu --format=csv"
//! description = "how busy the GPU is"
//! ```
//!
//! `/gpu` in the full-screen or line chat runs the command and shows its
//! output, with no model turn and nothing added to the conversation. The
//! command is a `bash` call sent through the approval gate with the chat's
//! own approver (asked like any command in `ask` mode, approved and audited
//! in `auto`), in the sandbox the chat's commands use. Built-in commands
//! and skills of the same name win.

use crate::Cfg;
use crate::config::{FileConfig, QuickCommandEntry};
use oscar_core::{Approver, ToolContext};

/// The quick commands in config.toml (none when it cannot be read).
pub fn load(cfg: &Cfg) -> Vec<QuickCommandEntry> {
    FileConfig::load(&cfg.home)
        .ok()
        .flatten()
        .map(|f| f.quick_commands)
        .unwrap_or_default()
}

/// Name and description, for completion and the palette.
pub fn listing(cfg: &Cfg) -> Vec<(String, String)> {
    load(cfg)
        .into_iter()
        .map(|q| {
            let help = q.description.clone().unwrap_or_else(|| q.command.clone());
            (q.name, help)
        })
        .collect()
}

/// The quick command `line` calls (`/name`, nothing after it), unless a
/// built-in command has that name.
pub fn find(cfg: &Cfg, line: &str) -> Option<QuickCommandEntry> {
    let name = line.trim().strip_prefix('/')?;
    if name.is_empty()
        || name.contains(char::is_whitespace)
        || oscar_tui::complete::is_command(&format!("/{name}"))
    {
        return None;
    }
    load(cfg).into_iter().find(|q| q.name == name)
}

/// Longest output shown, in characters (the end is kept).
const SHOWN_CHARS: usize = 12_000;

/// Run `quick` through the gate: its output (redacted, the end of a long
/// one), and whether it succeeded.
pub async fn run(cfg: &Cfg, approver: &dyn Approver, quick: &QuickCommandEntry) -> (String, bool) {
    let jail = crate::Jail::detect(&cfg.workspace);
    let toolbox = oscar_core::tool::Registry::new().with(crate::bash_tool(cfg, &jail));
    let call = oscar_core::ToolCall {
        id: format!("quick-{}", quick.name),
        name: "bash".into(),
        arguments: serde_json::json!({ "command": quick.command }),
    };
    let ctx = ToolContext::new(cfg.workspace.clone()).with_reach(cfg.reach());
    match oscar_core::gate::run_gated(&toolbox, approver, &call, &ctx, || {}).await {
        oscar_core::Gated::Rejected(rejection) => (
            format!("/{} did not run ({}).", quick.name, rejection.message),
            false,
        ),
        oscar_core::Gated::Ran { content, ok, .. } => {
            let count = content.chars().count();
            let shown = if count > SHOWN_CHARS {
                let tail: String = content.chars().skip(count - SHOWN_CHARS).collect();
                format!(
                    "… [{} characters before this left out]\n{tail}",
                    count - SHOWN_CHARS
                )
            } else {
                content
            };
            (shown, ok)
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::config::FileConfig;

    #[test]
    fn quick_command_tables_parse_render_and_refuse_mistakes() {
        let text = "approve = \"ask\"\n\n[[quick_commands]]\nname = \"gpu\"\ntype = \"exec\"\n\
                    command = \"nvidia-smi\"\ndescription = \"how busy the GPU is\"\n\n\
                    [[quick_commands]]\nname = \"disk\"\ntype = \"exec\"\ncommand = \"df -h .\"\n";
        let f = FileConfig::parse(text).unwrap();
        assert_eq!(f.quick_commands.len(), 2);
        assert_eq!(f.quick_commands[0].name, "gpu");
        assert_eq!(
            f.quick_commands[0].description.as_deref(),
            Some("how busy the GPU is")
        );
        assert_eq!(f.quick_commands[1].command, "df -h .");
        // A save from another command keeps them.
        let again = FileConfig::parse(&f.render()).unwrap();
        assert_eq!(again.quick_commands, f.quick_commands);
        let bad = |text: &str| FileConfig::parse(text).unwrap_err();
        assert!(
            bad("[[quick_commands]]\nname = \"x y\"\ntype = \"exec\"\ncommand = \"ls\"")
                .contains("name")
        );
        assert!(
            bad("[[quick_commands]]\nname = \"x\"\ntype = \"alias\"\ncommand = \"ls\"")
                .contains("exec")
        );
        assert!(bad("[[quick_commands]]\nname = \"x\"\ntype = \"exec\"").contains("command"));
        assert!(bad("[[quick_commands]]\nname = \"x\"\ntype = \"exec\"\ncommand = \"ls\"\nshell = \"zsh\"").contains("unknown key"));
        assert!(
            bad("[[quick_commands]]\nname = \"x\"\ntype = \"exec\"\ncommand = \"a\"\n[[quick_commands]]\nname = \"x\"\ntype = \"exec\"\ncommand = \"b\"")
                .contains("already defined")
        );
    }
}
