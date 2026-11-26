//! `oscar model` on a terminal: pick the provider (each shown with whether
//! it has a key or a sign-in), sign in or enter a key when it needs one
//! (the same flows as `oscar setup`), then pick a model from its catalogue
//! by typing part of its name. `oscar model <provider:model>` sets one
//! directly; without a terminal `oscar model` only reports, as before.
//!
//! Keys go to credentials.env (0600) and never appear on screen; the
//! choice goes to config.toml.

use crate::config::{Credentials, FileConfig, Settings};
use crate::setup::{self, Obtained, confirm};
use crate::{Cli, ModelCmd, visible_inline};
use anyhow::{Result, anyhow, bail};
use oscar_providers::{Auth, ProviderId, Target, normalize_model};
use std::io::Write;
use std::path::Path;

/// The entries that match `query`: every word of it appears in the id or
/// the note (any case), in list order.
pub(crate) fn matching(items: &[(String, String)], query: &str) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    items
        .iter()
        .enumerate()
        .filter(|(_, (id, note))| {
            let hay = format!("{} {}", id.to_lowercase(), note.to_lowercase());
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .map(|(i, _)| i)
        .collect()
}

/// Pick one of `items` (id, note) by typing: the list narrows to what
/// matches, ↑/↓ move, Enter picks, Esc cancels. Enter with nothing
/// matching takes the typed text itself when `free` (a model id the
/// catalogue does not list). `None`: cancelled.
pub(crate) fn search_pick(
    title: &str,
    items: &[(String, String)],
    current: Option<&str>,
    free: bool,
) -> Result<Option<String>> {
    use oscar_tui::ratatui::crossterm::{
        cursor,
        event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
        queue,
        terminal::{self, Clear, ClearType},
    };
    const SHOWN: usize = 12;
    struct Raw;
    impl Drop for Raw {
        fn drop(&mut self) {
            let _ = terminal::disable_raw_mode();
        }
    }
    terminal::enable_raw_mode().map_err(|e| anyhow!("the terminal cannot be used: {e}"))?;
    let _raw = Raw;
    let mut query = String::new();
    let mut selected = current
        .and_then(|c| items.iter().position(|(id, _)| id == c))
        .unwrap_or(0);
    let mut drawn = 0u16;
    let mut out = std::io::stderr();
    loop {
        let found = matching(items, &query);
        if !found.contains(&selected) {
            selected = found.first().copied().unwrap_or(0);
        }
        let at = found.iter().position(|i| *i == selected).unwrap_or(0);
        let start = at.saturating_sub(SHOWN - 1);
        // Redraw in place.
        if drawn > 0 {
            queue!(out, cursor::MoveUp(drawn))?;
        }
        queue!(
            out,
            cursor::MoveToColumn(0),
            Clear(ClearType::FromCursorDown)
        )?;
        let mut lines = vec![title.to_string(), format!("> {}", visible_inline(&query))];
        for &i in found.iter().skip(start).take(SHOWN) {
            let (id, note) = &items[i];
            let mark = if i == selected { "›" } else { " " };
            let now = if Some(id.as_str()) == current {
                " (current)"
            } else {
                ""
            };
            lines.push(format!(
                "{mark} {:<38} {}{now}",
                visible_inline(id),
                visible_inline(note)
            ));
        }
        if found.is_empty() {
            lines.push(if free && !query.trim().is_empty() {
                format!(
                    "  (nothing listed; Enter uses `{}`)",
                    visible_inline(query.trim())
                )
            } else {
                "  (nothing matches)".to_string()
            });
        } else if found.len() > SHOWN {
            lines.push(format!("  … {} in all; type to narrow", found.len()));
        }
        for line in &lines {
            write!(out, "{line}\r\n")?;
        }
        out.flush()?;
        drawn = lines.len() as u16;
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match key.code {
            KeyCode::Esc => return Ok(None),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Ok(None);
            }
            KeyCode::Enter => {
                if let Some(&i) = found.get(at) {
                    return Ok(Some(items[i].0.clone()));
                }
                if free && !query.trim().is_empty() {
                    return Ok(Some(query.trim().to_string()));
                }
            }
            KeyCode::Up => {
                if at > 0 {
                    selected = found[at - 1];
                }
            }
            KeyCode::Down => {
                if at + 1 < found.len() {
                    selected = found[at + 1];
                }
            }
            KeyCode::Backspace => {
                query.pop();
            }
            KeyCode::Char(c) if !c.is_control() => query.push(c),
            _ => {}
        }
    }
}

/// How a provider stands here: a key, a sign-in, cloud credentials, or
/// what it still needs. Never a key itself.
pub(crate) fn status(home: &Path, provider: ProviderId, credentials: &Credentials) -> String {
    let spec = provider.spec();
    let env_key = spec
        .key_envs()
        .find(|n| setup::env_lookup(n).is_some())
        .map(|n| format!("key in {n}"));
    let saved_key = spec
        .key_envs()
        .any(|n| credentials.get(n).is_some())
        .then(|| "key saved".to_string());
    let key = env_key.or(saved_key);
    match spec.auth {
        Auth::Key => key.unwrap_or_else(|| "needs a key".into()),
        Auth::OptionalKey => key.unwrap_or_else(|| "no key needed".into()),
        Auth::OAuth(_) => {
            use oscar_providers::oauth::LoginState;
            match oscar_providers::oauth::login_state(home, provider) {
                LoginState::SignedIn { .. } => "signed in".into(),
                LoginState::Expired {
                    refreshable: true, ..
                } => "signed in (renews)".into(),
                _ => key.unwrap_or_else(|| "needs sign-in".into()),
            }
        }
        Auth::Aws => key.unwrap_or_else(|| {
            let region = oscar_providers::bedrock::region(&setup::env_lookup);
            match oscar_providers::bedrock::AwsCredentials::resolve(&setup::env_lookup, &region) {
                Ok(_) => "AWS credentials".into(),
                Err(_) => "needs AWS credentials".into(),
            }
        }),
        Auth::Google => match oscar_providers::vertex::GoogleAuth::resolve(&setup::env_lookup) {
            Ok(_) => "Google credentials".into(),
            Err(_) => "needs Google credentials".into(),
        },
        Auth::Program => {
            let program =
                setup::env_lookup(spec.base_env).unwrap_or_else(|| spec.default_base.into());
            match oscar_providers::claude_code::find_program(&program) {
                Some(_) => "your own sign-in (claude)".into(),
                None => "needs Claude Code installed".into(),
            }
        }
    }
}

/// `oscar model` on a terminal with no arguments.
pub(crate) async fn pick(
    cli: &Cli,
    home: &Path,
    file: Option<FileConfig>,
    settings: Settings,
) -> Result<()> {
    let mut credentials = Credentials::load(home).map_err(|e| anyhow!(e))?;
    let current = settings.provider_id();
    for (label, value) in setup::describe(&settings) {
        eprintln!("{label:<9} {}", visible_inline(&value));
    }
    eprintln!();
    // Custom providers from config.toml first, then the table.
    let customs: Vec<crate::model_config::CustomProvider> = file
        .as_ref()
        .map(|f| f.providers.values().cloned().collect())
        .unwrap_or_default();
    let mut providers: Vec<(String, String)> = customs
        .iter()
        .map(|c| {
            (
                c.name.clone(),
                format!(
                    "{:<20} custom: {}",
                    crate::model_switch::custom_status(c, &credentials),
                    c.base_url.as_deref().unwrap_or_default()
                ),
            )
        })
        .collect();
    providers.extend(setup::picker_order().into_iter().map(|p| {
        let spec = p.spec();
        (
            spec.id.to_string(),
            format!("{:<20} {}", status(home, p, &credentials), spec.description),
        )
    }));
    let current_label = settings.provider_label();
    let Some(chosen) = search_pick(
        "Provider — type to search, ↑/↓, Enter picks, Esc leaves",
        &providers,
        current_label.as_deref(),
        false,
    )?
    else {
        eprintln!("nothing changed");
        return Ok(());
    };
    if let Some(custom) = customs.iter().find(|c| c.name == chosen) {
        return pick_custom(home, file, &settings, custom);
    }
    let provider =
        ProviderId::parse(&chosen).ok_or_else(|| anyhow!("unknown provider `{chosen}`"))?;
    let spec = provider.spec();
    eprintln!("\n{} — {}", spec.display, visible_inline(spec.description));
    if !spec.signup_url.is_empty() {
        eprintln!("  {}", spec.signup_url);
    }

    // The key or sign-in, asked the way setup asks.
    let obtained = setup::obtain(provider, home, &credentials, false, true).await?;

    // A base URL when the provider needs one.
    let same = current == Some(provider);
    let existing_base = file
        .as_ref()
        .filter(|_| same)
        .and_then(|f| f.base_url.clone())
        .or_else(|| cli.base_url.clone());
    let implied = setup::env_lookup(spec.base_env);
    let base = match existing_base.or(implied) {
        Some(b) => Some(b),
        None if spec.base_required => {
            let answer = setup::ask(&format!("Base URL ({} needs one): ", spec.display))?;
            if answer.is_empty() {
                bail!("{provider} needs a base URL");
            }
            Some(answer)
        }
        None => None,
    };

    // The model, from the catalogue.
    let listing = obtained.listing_key().await;
    let catalog = oscar_providers::catalog(
        provider,
        base.as_deref(),
        listing.as_deref(),
        Some(&setup::cache_dir(home)),
        true,
    )
    .await;
    let models: Vec<(String, String)> = catalog
        .entries
        .iter()
        .filter(|e| e.usable())
        .map(|e| {
            (
                e.id.clone(),
                crate::catalogue::model_note(home, provider, base.as_deref(), e),
            )
        })
        .collect();
    let current_model = settings.model_id().filter(|_| same);
    let title = format!(
        "Model from {provider} ({}) — type to search, Enter picks{}",
        catalog.source.label(),
        if models.is_empty() {
            "; no list, type an id"
        } else {
            ""
        }
    );
    let Some(model) = search_pick(&title, &models, current_model, true)? else {
        eprintln!("nothing changed");
        return Ok(());
    };
    let model = normalize_model(provider, &model);
    let target = Target::new(provider, &model, base.as_deref());
    setup::check_model(&catalog, &target)?;

    if confirm(
        &format!("Check {provider} with {model} now (one small request)?"),
        true,
    )? {
        match oscar_providers::verify_with(&target, obtained.credential()).await {
            Ok(()) => eprintln!("  ok: the credential works and {model} accepts tools."),
            Err(e) => {
                eprintln!(
                    "  failed: {}",
                    visible_inline(&oscar_core::redact(&e.to_string()))
                );
                if !confirm("Save it anyway?", false)? {
                    bail!("nothing was changed");
                }
            }
        }
    }

    if let Obtained::Key {
        key,
        source: None,
        var,
    } = &obtained
    {
        credentials.set(var, key);
        credentials.save().map_err(|e| anyhow!(e))?;
        eprintln!("saved {var} to {} (mode 600)", credentials.file().display());
    }
    let mut config = file.unwrap_or_default();
    config.provider = Some(provider.id().to_string());
    config.model = Some(target.model.clone());
    config.base_url = base
        .filter(|b| !b.is_empty() && b.trim_end_matches('/') != spec.default_base)
        .filter(|b| setup::env_lookup(spec.base_env).as_deref() != Some(b.as_str()));
    let path = config.save(home).map_err(|e| anyhow!(e))?;
    println!(
        "model set: {provider} {} ({}) — written to {}",
        target.model,
        target.mode().label(),
        path.display()
    );
    Ok(())
}

/// The model step for a custom provider: its `models` list (any id may be
/// typed), then config.toml.
fn pick_custom(
    home: &Path,
    file: Option<FileConfig>,
    settings: &Settings,
    custom: &crate::model_config::CustomProvider,
) -> Result<()> {
    let api = custom
        .mode()
        .map(|m| m.label())
        .unwrap_or("chat-completions");
    let items: Vec<(String, String)> = custom
        .models
        .iter()
        .map(|m| (m.clone(), format!("{} · {api}", custom.name)))
        .collect();
    let current = settings
        .model_id()
        .filter(|_| settings.provider_label().as_deref() == Some(custom.name.as_str()));
    let title = format!(
        "Model on {} — type to search, Enter picks{}",
        custom.name,
        if items.is_empty() {
            "; no `models` list, type an id"
        } else {
            ""
        }
    );
    let Some(model) = search_pick(&title, &items, current, true)? else {
        eprintln!("nothing changed");
        return Ok(());
    };
    let mut config = file.unwrap_or_default();
    config.provider = Some(custom.name.clone());
    config.model = Some(model.clone());
    config.base_url = None;
    let path = config.save(home).map_err(|e| anyhow!(e))?;
    println!(
        "model set: {} {model} ({api}) — written to {}",
        custom.name,
        path.display()
    );
    Ok(())
}

/// `oscar model <provider:model>` (or a model id of the configured
/// provider): validate and save, as `oscar model set` does.
pub(crate) async fn set_direct(
    cli: &Cli,
    home: &Path,
    file: Option<FileConfig>,
    target: &str,
) -> Result<()> {
    // `provider:model`, a custom provider's `<name>:<model>`, or an alias.
    let (settings, id) = match crate::model_config::split_spec(target, file.as_ref()) {
        (Some(_), model) => (
            Settings::for_spec(home, target).map_err(|e| anyhow!(e))?,
            model,
        ),
        (None, model) => (crate::load_settings(cli, home)?.1, model),
    };
    crate::setup::model_command(cli, home, file, settings, Some(ModelCmd::Set { id })).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_narrows_the_list() {
        let items = vec![
            ("claude-sonnet-5".to_string(), "anthropic".to_string()),
            ("gpt-6-mini".to_string(), "chat".to_string()),
            (
                "deepseek-v4.1-flash".to_string(),
                "chat, 128k window".to_string(),
            ),
        ];
        assert_eq!(matching(&items, ""), [0, 1, 2]);
        assert_eq!(matching(&items, "son"), [0]);
        assert_eq!(matching(&items, "CHAT 128k"), [2]);
        assert!(matching(&items, "nothing-like-it").is_empty());
    }
}
