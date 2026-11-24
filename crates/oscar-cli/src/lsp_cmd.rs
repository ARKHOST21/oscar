//! `oscar lsp status`: which language servers diagnostics would use, and
//! (with `--probe`) whether each one starts.

use crate::Cfg;
use oscar_tools::lsp::{LANGUAGES, Language, LspSettings, which};

#[derive(clap::Subcommand, Debug)]
pub enum LspCmd {
    /// Per language: the server used (configured or found on PATH), and
    /// the latest failures.
    Status {
        /// Start each server, initialize it and shut it down.
        #[arg(long)]
        probe: bool,
    },
}

/// What a language would use, in words, and the command when there is one.
fn describe(settings: &LspSettings, lang: &Language) -> (String, Option<Vec<String>>) {
    match settings.servers.get(lang.id) {
        Some(None) => (format!("off (lsp_{} = \"off\")", lang.id), None),
        Some(Some(cmd)) => {
            let found = which(&cmd[0]).is_some();
            (
                format!(
                    "{} (configured{})",
                    cmd.join(" "),
                    if found { "" } else { ", NOT FOUND" }
                ),
                found.then(|| cmd.clone()),
            )
        }
        None => match lang.detect() {
            Some(cmd) => (format!("{} (found on PATH)", cmd.join(" ")), Some(cmd)),
            None => (
                format!(
                    "not installed (looks for {})",
                    lang.candidate_names().join(", ")
                ),
                None,
            ),
        },
    }
}

pub async fn run(cfg: &Cfg, cmd: LspCmd) -> anyhow::Result<()> {
    let LspCmd::Status { probe } = cmd;
    let Some(settings) = crate::tool_setup::lsp_settings(cfg) else {
        println!(
            "lsp off — {}",
            if cfg.sandbox == crate::SandboxMode::Ssh {
                "files live on the SSH host; diagnostics run only on local files"
            } else {
                "turn it on with lsp = \"on\" in config.toml"
            }
        );
        return Ok(());
    };
    println!(
        "lsp on — diagnostics after write_file, edit_file and patch; waits up to {} ms",
        settings.wait.as_millis()
    );
    for lang in LANGUAGES {
        let (text, command) = describe(&settings, lang);
        let mut line = format!("  {:<11} {text}", lang.id);
        if probe && let Some(command) = command {
            match oscar_tools::lsp::probe(command, &cfg.workspace).await {
                Ok(name) => line.push_str(&format!(" — starts ({name})")),
                Err(why) => line.push_str(&format!(" — FAILS: {}", crate::visible_inline(&why))),
            }
        }
        println!("{line}");
    }
    let log = cfg.home.join("logs").join("lsp.log");
    if let Ok(text) = std::fs::read_to_string(&log) {
        let lines: Vec<&str> = text.lines().collect();
        if !lines.is_empty() {
            println!("recent failures ({}):", log.display());
            for l in &lines[lines.len().saturating_sub(5)..] {
                println!("  {}", crate::visible_inline(l));
            }
        }
    }
    Ok(())
}

/// One line for `oscar doctor`.
pub fn doctor_line(cfg: &Cfg) -> String {
    let Some(settings) = crate::tool_setup::lsp_settings(cfg) else {
        return "off".into();
    };
    let used: Vec<String> = LANGUAGES
        .iter()
        .filter_map(|lang| {
            let (_, cmd) = describe(&settings, lang);
            cmd.map(|c| format!("{} ({})", lang.id, c[0]))
        })
        .collect();
    if used.is_empty() {
        "on, but no language server is installed (`oscar lsp status`)".into()
    } else {
        format!("on — {}", used.join(", "))
    }
}
