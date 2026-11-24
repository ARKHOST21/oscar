//! `web_fetch` as configured: `web_fetch_allow_private` (addresses on this
//! machine and the local network; never link-local or cloud metadata) and
//! `web_fetch_render` (`render: true` loads the page in the browser tool,
//! whose navigation policy and website blocklist apply), both off by
//! default; and `web_fetch_backend` (who reads pages: Firecrawl when
//! `FIRECRAWL_API_URL` or `FIRECRAWL_API_KEY` is set, unless it says
//! `builtin`; see `oscar_tools::firecrawl`).
//!
//! The renderer owns a browser tool of its own, started on the first
//! rendered page (never at startup) and closed when it has been idle for
//! `browser_idle_timeout`, or with the tool.

use crate::Cfg;
use crate::connectors::{self, Lookup};
use async_trait::async_trait;
use oscar_core::{Tool, ToolContext};
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// The browser session rendered pages load in.
const SESSION: &str = "web_fetch";

/// `web_fetch` with the configured opt-ins.
pub(crate) fn web_fetch(cfg: &Cfg) -> oscar_tools::WebFetch {
    let lookup = Lookup::load(&cfg.home);
    let mut fetch = oscar_tools::WebFetch::new()
        .with_private_networks(allow_private(&lookup))
        .with_backend(fetch_plan(&lookup));
    if let Some(renderer) = renderer(&lookup, &cfg.workspace) {
        fetch = fetch.with_renderer(renderer);
    }
    fetch
}

/// `web_fetch_backend` with the Firecrawl settings it depends on.
fn fetch_plan(lookup: &Lookup) -> oscar_tools::firecrawl::FetchPlan {
    oscar_tools::firecrawl::FetchPlan::from_lookup(&lookup.as_fn())
}

fn allow_private(lookup: &Lookup) -> bool {
    oscar_tools::search::switch(lookup.get("OSCAR_WEB_FETCH_ALLOW_PRIVATE"), false)
}

fn render_on(lookup: &Lookup) -> bool {
    oscar_tools::search::switch(lookup.get("OSCAR_WEB_FETCH_RENDER"), false)
}

/// The renderer, when `web_fetch_render` is on and a browser backend is
/// usable (decided without launching anything).
fn renderer(lookup: &Lookup, workspace: &std::path::Path) -> Option<Arc<BrowserRenderer>> {
    if !render_on(lookup) {
        return None;
    }
    let config = connectors::browser_config(lookup);
    matches!(
        oscar_browser::detect(&config),
        oscar_browser::Availability::Ready { .. }
    )
    .then(|| {
        Arc::new(BrowserRenderer {
            config,
            workspace: workspace.to_path_buf(),
            browser: Mutex::new(None),
            one_at_a_time: tokio::sync::Mutex::new(()),
        })
    })
}

/// `render: true` through the browser tool: `open`, then `text`.
pub(crate) struct BrowserRenderer {
    config: oscar_browser::BrowserConfig,
    workspace: PathBuf,
    /// Made on the first rendered page.
    browser: Mutex<Option<Arc<oscar_browser::BrowserTool>>>,
    /// One page at a time in the one session.
    one_at_a_time: tokio::sync::Mutex<()>,
}

impl BrowserRenderer {
    fn browser(&self) -> Result<Arc<oscar_browser::BrowserTool>, String> {
        let mut slot = self
            .browser
            .lock()
            .map_err(|_| "the browser is unavailable".to_string())?;
        Ok(slot
            .get_or_insert_with(|| Arc::new(oscar_browser::BrowserTool::new(self.config.clone())))
            .clone())
    }
}

#[async_trait]
impl oscar_tools::web::Renderer for BrowserRenderer {
    async fn render(&self, url: &str, max_chars: usize) -> Result<String, String> {
        self.render_page(url, max_chars).await.map(|page| page.text)
    }

    /// Open, note where the page is, read its text, note where it is
    /// again, then leave it (`about:blank`): `web_fetch` checks the
    /// addresses before it uses the text.
    async fn render_page(
        &self,
        url: &str,
        max_chars: usize,
    ) -> Result<oscar_tools::web::Rendered, String> {
        let _turn = self.one_at_a_time.lock().await;
        let browser = self.browser()?;
        let ctx = ToolContext::new(self.workspace.clone());
        step(
            &browser,
            json!({"action": "open", "url": url, "session": SESSION}),
            &ctx,
        )
        .await?;
        let mut landed = vec![here(&browser, &ctx).await?];
        let text = step(
            &browser,
            json!({
                "action": "text",
                "session": SESSION,
                "max_chars": max_chars.clamp(100, 200_000),
            }),
            &ctx,
        )
        .await;
        let after = here(&browser, &ctx).await?;
        if !landed.contains(&after) {
            landed.push(after);
        }
        let _ = step(
            &browser,
            json!({"action": "open", "url": "about:blank", "session": SESSION}),
            &ctx,
        )
        .await;
        Ok(oscar_tools::web::Rendered {
            text: text?,
            landed,
        })
    }
}

/// The address the rendering page is at now.
async fn here(browser: &oscar_browser::BrowserTool, ctx: &ToolContext) -> Result<String, String> {
    let out = step(
        browser,
        json!({"action": "js", "session": SESSION, "expression": "location.href"}),
        ctx,
    )
    .await?;
    // The `js` action answers with the value as JSON: a string here.
    let url = serde_json::from_str::<String>(out.trim()).unwrap_or_default();
    if !(url.contains("://") || url.starts_with("about:")) {
        return Err(format!(
            "could not tell where the rendered page went ({}); its text is not returned",
            out.chars().take(80).collect::<String>()
        ));
    }
    Ok(url)
}

/// One browser action: its text, or its error as text.
async fn step(
    browser: &oscar_browser::BrowserTool,
    args: serde_json::Value,
    ctx: &ToolContext,
) -> Result<String, String> {
    match browser.run(args, ctx).await {
        Ok(out) if !out.is_error => Ok(out.content),
        Ok(out) => Err(out.content),
        Err(e) => Err(e.to_string()),
    }
}

/// The `doctor` line for `web_fetch`'s opt-ins.
pub(crate) fn report(lookup: &Lookup) -> (String, String) {
    let private = if allow_private(lookup) {
        "this machine and the local network allowed (web_fetch_allow_private; never link-local)"
    } else {
        "public addresses only"
    };
    let render = match (render_on(lookup), renderer_ready(lookup)) {
        (false, _) => "render off (web_fetch_render = on to load pages in the browser)",
        (true, true) => "render on: `render: true` loads pages in the browser",
        (true, false) => "web_fetch_render is on but no browser backend is usable",
    };
    let backend = fetch_plan(lookup).describe();
    (
        "web_fetch".to_string(),
        format!("{backend}; {private}; {render}"),
    )
}

fn renderer_ready(lookup: &Lookup) -> bool {
    matches!(
        oscar_browser::detect(&connectors::browser_config(lookup)),
        oscar_browser::Availability::Ready { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_opt_ins_are_off_until_set_and_render_needs_a_browser() {
        let home = oscar_testkit::TempDir::new("web-setup");
        std::fs::write(home.join("config.toml"), "browser = \"off\"\n").unwrap();
        let lookup = Lookup::load(&home);
        assert!(!allow_private(&lookup) && !render_on(&lookup));
        let (_, line) = report(&lookup);
        assert!(
            line.contains("public addresses only") && line.contains("render off"),
            "{line}"
        );
        std::fs::write(
            home.join("config.toml"),
            "browser = \"off\"\nweb_fetch_allow_private = \"on\"\nweb_fetch_render = \"on\"\n",
        )
        .unwrap();
        let lookup = Lookup::load(&home);
        assert!(allow_private(&lookup) && render_on(&lookup));
        // No browser: no renderer, and the doctor line says why.
        assert!(renderer(&lookup, &home).is_none());
        let (_, line) = report(&lookup);
        assert!(
            line.contains("never link-local") && line.contains("no browser backend"),
            "{line}"
        );
    }

    #[test]
    fn the_doctor_line_starts_with_the_fetch_backend() {
        let home = oscar_testkit::TempDir::new("web-setup-backend");
        std::fs::write(
            home.join("config.toml"),
            "browser = \"off\"\nweb_fetch_backend = \"builtin\"\n",
        )
        .unwrap();
        std::fs::write(
            home.join("credentials.env"),
            "FIRECRAWL_API_URL=http://127.0.0.1:9\nFIRECRAWL_API_KEY=fc-unit-secret\n",
        )
        .unwrap();
        let lookup = Lookup::load(&home);
        assert_eq!(
            fetch_plan(&lookup).backend,
            oscar_tools::firecrawl::FetchBackend::Builtin
        );
        let (label, line) = report(&lookup);
        assert_eq!(label, "web_fetch");
        assert!(
            line.starts_with("backend builtin (web_fetch_backend); "),
            "{line}"
        );
        std::fs::write(
            home.join("config.toml"),
            "browser = \"off\"\nweb_fetch_backend = \"firecrawl\"\n",
        )
        .unwrap();
        let lookup = Lookup::load(&home);
        assert!(fetch_plan(&lookup).firecrawl().is_some());
        let (_, line) = report(&lookup);
        assert!(line.starts_with("backend firecrawl at "), "{line}");
        assert!(!line.contains("fc-unit-secret"), "{line}");
    }
}
