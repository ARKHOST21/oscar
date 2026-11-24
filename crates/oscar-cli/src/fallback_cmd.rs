//! `oscar fallback list | add | remove | clear | check`: the fallback chain
//! (`fallback` in config.toml), the models tried in order when the
//! provider fails in a way another one can fix. Entries are
//! `provider:model`; each finds its key, sign-in and base URL the way the
//! main provider does.

use crate::config::Settings;
use crate::config_cmd;
use crate::visible_inline;
use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use std::path::Path;

#[derive(Subcommand, Debug)]
pub(crate) enum FallbackCmd {
    /// The chain in order, and whether each entry is ready (the default).
    #[command(visible_alias = "ls")]
    List,
    /// Add `provider:model` to the end of the chain (or at position N).
    Add {
        #[arg(value_name = "PROVIDER:MODEL")]
        entry: String,
        /// Put it at this position (1 = tried first).
        #[arg(long, value_name = "N")]
        at: Option<usize>,
    },
    /// Remove entry N (1 = the first) from the chain.
    #[command(visible_alias = "rm")]
    Remove {
        #[arg(value_name = "N")]
        n: usize,
    },
    /// Remove every entry.
    Clear,
    /// Whether every entry has a usable key or sign-in; with --live, one
    /// small request to each. Exits 1 when an entry is not ready.
    Check {
        #[arg(long)]
        live: bool,
    },
}

/// The chain as config.toml holds it, entry by entry.
fn written(home: &Path) -> Result<Vec<String>> {
    Ok(config_cmd::current(home)?
        .get("fallback")
        .map(|chain| {
            chain
                .split([',', '\n'])
                .map(str::trim)
                .filter(|e| !e.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default())
}

/// Write the chain back (an empty one removes the key).
fn save(home: &Path, entries: &[String]) -> Result<()> {
    if entries.is_empty() {
        config_cmd::unset_key(home, "fallback")?;
    } else {
        config_cmd::set_key(home, "fallback", &entries.join(", "))?;
    }
    if std::env::var("OSCAR_FALLBACK").is_ok_and(|v| !v.trim().is_empty()) {
        eprintln!("note: OSCAR_FALLBACK is set in the environment and overrides config.toml");
    }
    Ok(())
}

/// One entry's state: the line to show, and whether it is ready.
fn state(settings: &Settings, i: usize) -> (String, bool) {
    let fallback = &settings.fallbacks[i];
    let ready = fallback
        .resolved
        .as_ref()
        .map_err(String::clone)
        .and_then(|fb| {
            let target = fb.target()?;
            fb.credential(target.provider)?;
            Ok(target)
        });
    match ready {
        Ok(target) => (
            format!(
                "{}. {} · {} — ready",
                i + 1,
                target.provider,
                visible_inline(&target.model)
            ),
            true,
        ),
        Err(why) => (
            format!(
                "{}. {} — not ready: {}",
                i + 1,
                visible_inline(&fallback.entry),
                visible_inline(&why)
            ),
            false,
        ),
    }
}

pub(crate) async fn run(home: &Path, settings: &Settings, cmd: Option<FallbackCmd>) -> Result<()> {
    match cmd.unwrap_or(FallbackCmd::List) {
        FallbackCmd::List => {
            if settings.fallbacks.is_empty() {
                println!(
                    "no fallback chain — `oscar fallback add provider:model` adds one (tried in \
                     order when {} fails)",
                    settings
                        .provider_id()
                        .map(|p| p.id().to_string())
                        .unwrap_or_else(|| "the provider".into())
                );
                return Ok(());
            }
            for i in 0..settings.fallbacks.len() {
                println!("{}", state(settings, i).0);
            }
            Ok(())
        }
        FallbackCmd::Add { entry, at } => {
            let entry = entry.trim().to_string();
            let (provider, model) = crate::failover::split_provider_model(&entry).ok_or_else(|| {
                anyhow!(
                    "write provider:model, e.g. openrouter:moonshotai/kimi-k3 (known providers: {})",
                    oscar_providers::ProviderId::ids()
                )
            })?;
            let entry = format!("{}:{model}", provider.id());
            let mut entries = written(home)?;
            if entries.iter().any(|e| {
                crate::failover::split_provider_model(e)
                    .is_some_and(|(p, m)| p == provider && m == model)
            }) {
                bail!("{entry} is already in the chain");
            }
            let index = match at {
                Some(0) => bail!("--at counts from 1"),
                Some(n) => (n - 1).min(entries.len()),
                None => entries.len(),
            };
            entries.insert(index, entry.clone());
            save(home, &entries)?;
            println!("added {entry} as fallback {}", index + 1);
            // Say now when it cannot be used yet.
            if let Ok(fb) = Settings::for_provider(home, provider, &model)
                && let Err(why) = fb.credential(provider)
            {
                println!("note: {}", visible_inline(&why));
            }
            Ok(())
        }
        FallbackCmd::Remove { n } => {
            let mut entries = written(home)?;
            if n == 0 || n > entries.len() {
                bail!(
                    "there is no fallback {n} in config.toml ({} entr{})",
                    entries.len(),
                    if entries.len() == 1 { "y" } else { "ies" }
                );
            }
            let removed = entries.remove(n - 1);
            save(home, &entries)?;
            println!("removed {}", visible_inline(&removed));
            Ok(())
        }
        FallbackCmd::Clear => {
            let entries = written(home)?;
            save(home, &[])?;
            println!("removed {} fallback(s)", entries.len());
            Ok(())
        }
        FallbackCmd::Check { live } => {
            if settings.fallbacks.is_empty() {
                println!("no fallback chain to check");
                return Ok(());
            }
            let mut broken = 0usize;
            for i in 0..settings.fallbacks.len() {
                let (line, ready) = state(settings, i);
                if !ready {
                    broken += 1;
                    println!("{line}");
                    continue;
                }
                if !live {
                    println!("{line}");
                    continue;
                }
                // One small request on the entry's own provider and model.
                let Ok(fb) = &settings.fallbacks[i].resolved else {
                    continue;
                };
                let checked = async {
                    let target = fb.target()?;
                    let credential = fb.credential(target.provider)?;
                    oscar_providers::verify_with(&target, credential)
                        .await
                        .map_err(|e| e.to_string())
                }
                .await;
                match checked {
                    Ok(()) => println!("{line}; live check ok"),
                    Err(why) => {
                        broken += 1;
                        println!(
                            "{line}; live check FAILED: {}",
                            visible_inline(&oscar_core::redact(&why))
                        );
                    }
                }
            }
            if broken > 0 {
                bail!("{broken} fallback(s) not ready");
            }
            Ok(())
        }
    }
}
