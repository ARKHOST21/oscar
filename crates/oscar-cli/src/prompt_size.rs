//! `oscar prompt-size`: what every model request carries before the
//! conversation itself — the system prompt, part by part, and the tool
//! definitions — in characters and estimated tokens (about four
//! characters a token). Nothing is sent anywhere; no key is needed.

use crate::{Cfg, toolsets};
use anyhow::{Result, anyhow};
use oscar_core::{Completion, CompletionRequest, DeltaSink, Provider, ProviderError};
use serde_json::json;
use std::sync::Arc;

#[derive(clap::Args, Debug)]
pub(crate) struct PromptSizeArgs {
    /// The surface whose tools count: cli, tui, matrix, telegram, discord, slack,
    /// api, acp or cron.
    #[arg(long, default_value = "tui", value_name = "SURFACE")]
    surface: String,
    /// One JSON object on stdout.
    #[arg(long)]
    json: bool,
    /// List every tool with its size, not only the largest.
    #[arg(long)]
    all_tools: bool,
}

/// Stands in for the provider when none is configured: the tools are
/// built, never run, and no request is made.
struct Offline;

#[async_trait::async_trait]
impl Provider for Offline {
    fn name(&self) -> &str {
        "offline"
    }

    async fn complete(
        &self,
        _request: CompletionRequest,
        _sink: DeltaSink,
    ) -> Result<Completion, ProviderError> {
        Err(ProviderError::Transport {
            provider: "offline".into(),
            message: "prompt-size does not call a model".into(),
        })
    }
}

/// Estimated tokens for `chars` characters of prompt text.
pub(crate) fn tokens(chars: usize) -> u64 {
    (chars as u64).div_ceil(4)
}

/// One part of what is sent.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Part {
    pub name: String,
    pub chars: usize,
}

impl Part {
    fn new(name: impl Into<String>, text: &str) -> Self {
        Self {
            name: name.into(),
            chars: text.chars().count(),
        }
    }
}

/// The system prompt's parts and the remainder (guidance, where tools
/// reach, the clock), the rendered total last.
/// `surface`: the skills index and the always-loaded skills as that
/// surface has them (its own `skills_disabled_<surface>`); `None`: the
/// lists for everywhere only.
pub(crate) fn prompt_parts(cfg: &Cfg, surface: Option<toolsets::Surface>) -> (Vec<Part>, usize) {
    let total = crate::system_prompt(cfg).chars().count();
    let mut parts = vec![Part::new(
        "identity (SOUL.md)",
        &oscar_core::Soul::load(&cfg.home).text,
    )];
    for file in crate::context_files(cfg) {
        parts.push(Part::new(
            format!("context file {}", file.path.display()),
            &file.text,
        ));
    }
    // The same snapshot the prompt takes (budgets and switches as set).
    let memory = crate::memory_cmd::for_prompt(&cfg.home);
    parts.push(Part::new("memory (MEMORY.md, USER.md)", &memory));
    let library = crate::library(cfg);
    let index = match surface {
        Some(surface) => library.index_in(&oscar_skills::View::here().on(surface.id())),
        None => library.index(),
    };
    parts.push(Part::new("skills index", &index.unwrap_or_default()));
    let always = crate::live::auto_skills(cfg, surface.map(|s| s.id()));
    if !always.trim().is_empty() {
        parts.push(Part::new(
            "skills always loaded (skills_auto_load)",
            &always,
        ));
    }
    if let Some(provider) = crate::memory_provider(cfg) {
        parts.push(Part::new(
            format!("memory provider {}", provider.name()),
            &provider.system_prompt_block(),
        ));
    }
    let counted: usize = parts.iter().map(|p| p.chars).sum();
    parts.push(Part {
        name: "guidance, where tools reach, the clock".into(),
        chars: total.saturating_sub(counted),
    });
    (parts, total)
}

/// Each offered tool's definition size, largest first, and the size of
/// what the system prompt says about the tools as offered (that not all
/// of them are listed; how a file is passed to an MCP tool), as the
/// agent adds it.
fn tool_sizes(cfg: &Cfg, surface: toolsets::Surface) -> Result<(Vec<Part>, usize)> {
    let provider: Arc<dyn Provider> = match cfg.provider() {
        Ok((provider, _)) => provider,
        Err(_) => Arc::new(Offline),
    };
    let store = Arc::new(std::sync::Mutex::new(crate::Store::open(&cfg.db)?));
    let (toolbox, _jail) = crate::toolbox(
        cfg,
        provider,
        Arc::new(crate::DenyAll),
        crate::surface_tools(cfg, crate::Ask::line(cfg)),
        Some((&store, "prompt-size")),
        surface,
    );
    let specs = toolbox.specs();
    let notes: usize = toolbox
        .system_note()
        .iter()
        .map(|note| note.trim())
        .chain(oscar_core::tool::tool_notes(
            specs.iter().map(|s| s.name.as_str()),
        ))
        .map(|note| "\n\n".len() + note.trim().chars().count())
        .sum();
    let mut sizes: Vec<Part> = specs
        .into_iter()
        .map(|spec| {
            let text = serde_json::to_string(&json!({
                "name": spec.name,
                "description": spec.description,
                "parameters": spec.parameters,
            }))
            .unwrap_or_default();
            Part::new(spec.name, &text)
        })
        .collect();
    sizes.sort_by(|a, b| b.chars.cmp(&a.chars).then(a.name.cmp(&b.name)));
    Ok((sizes, notes))
}

pub(crate) fn run(cfg: &Cfg, args: PromptSizeArgs) -> Result<()> {
    let surface = toolsets::Surface::parse(&args.surface).ok_or_else(|| {
        anyhow!(
            "--surface takes cli, tui, matrix, telegram, discord, slack, api, acp or cron (got `{}`)",
            args.surface
        )
    })?;
    let (mut parts, mut total) = prompt_parts(cfg, Some(surface));
    let (tools, notes) = tool_sizes(cfg, surface)?;
    if notes > 0 {
        parts.push(Part {
            name: "notes on the offered tools (tool search, MCP file arguments)".into(),
            chars: notes,
        });
        total += notes;
    }
    let tools_chars: usize = tools.iter().map(|t| t.chars).sum();
    let model = cfg.settings.model_id().unwrap_or_default().to_string();
    let window = crate::tuning::Tuning::load(cfg, &model).context_window;
    let fixed = tokens(total) + tokens(tools_chars);

    if args.json {
        let list = |items: &[Part]| -> Vec<serde_json::Value> {
            items
                .iter()
                .map(|p| json!({"name": p.name, "chars": p.chars, "tokens": tokens(p.chars)}))
                .collect()
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "surface": surface.id(),
                "model": model,
                "context_window": window,
                "system_prompt": {"chars": total, "tokens": tokens(total), "parts": list(&parts)},
                "tools": {"count": tools.len(), "chars": tools_chars, "tokens": tokens(tools_chars), "each": list(&tools)},
                "total_tokens": fixed,
                "ignore_rules": crate::overrides::ignore_rules(),
                "safe_mode": crate::overrides::safe_mode(),
            }))?
        );
        return Ok(());
    }

    let row = |name: &str, chars: usize| {
        println!(
            "  {:<52} {:>8} chars  ~{:>6} tokens",
            name,
            chars,
            tokens(chars)
        );
    };
    println!("System prompt");
    for part in &parts {
        row(&crate::visible_inline(&part.name), part.chars);
    }
    row("total", total);
    println!(
        "\nTool definitions ({} tools, surface {})",
        tools.len(),
        surface.id()
    );
    let shown = if args.all_tools {
        tools.len()
    } else {
        tools.len().min(8)
    };
    for tool in &tools[..shown] {
        row(&tool.name, tool.chars);
    }
    if shown < tools.len() {
        println!(
            "  … and {} more (--all-tools lists them)",
            tools.len() - shown
        );
    }
    row("total", tools_chars);
    println!(
        "\nEvery request starts with ~{fixed} tokens before the conversation{}.",
        if window > 0 {
            format!(
                " ({:.1}% of {model}'s {window}-token window)",
                fixed as f64 * 100.0 / window as f64
            )
        } else {
            String::new()
        }
    );
    for note in crate::overrides::active() {
        println!("note: {note}");
    }
    println!(
        "Smaller: fewer tools (`--tools`, `tools_<surface>` in config.toml), fewer skills, a \
         shorter context file, or `--ignore-rules`."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_about_four_characters() {
        assert_eq!(tokens(0), 0);
        assert_eq!(tokens(1), 1);
        assert_eq!(tokens(8), 2);
        assert_eq!(tokens(9), 3);
    }
}
