---
name: popular-web-designs
description: Color, type and shape tokens of 54 well-known websites.
version: 1.1.0
author: Oscar
license: MIT
metadata:
  tags: [design, css, html, ui, design-systems, design-tokens, web]
  related_skills: [visual-design, infographic]
---

# Popular Web Designs

A compact catalog of the visual language of 54 well-known product websites: background, text, accent and border colors, a free Google Fonts substitute for each proprietary typeface, the radius scale, and the one trait that makes the look recognizable. Use it as the vocabulary for a page "in the style of" a site; use `visual-design` for the process (brief, surface, variants, audit).

## When to Use
- "Make it look like Stripe / Linear / Vercel / Notion", "in the style of...".
- Picking a credible starting look for a landing page, dashboard or docs site.
- "Dark developer-tool aesthetic", "warm editorial", "playful", "terminal-style": see the choosing guide.
- Building a theme (CSS variables) from a known design language.

## Files in This Skill
- `references/catalog.md`: one token line per site, grouped (AI and ML, developer tools, infrastructure, design and productivity, fintech, enterprise and consumer), plus the font substitute notes. Load with `skill_view` file=`references/catalog.md`.

Sites in the catalog: Claude, Cohere, ElevenLabs, MiniMax, Mistral AI, Ollama, OpenCode, Replicate, Runway, Together AI, VoltAgent, xAI; Cursor, Expo, Linear, Lovable, Mintlify, PostHog, Raycast, Resend, Sentry, Supabase, Superhuman, Vercel, Warp, Zapier; ClickHouse, Composio, HashiCorp, MongoDB, Sanity, Stripe; Airtable, Cal.com, Clay, Figma, Framer, Intercom, Miro, Notion, Pinterest, Webflow; Coinbase, Kraken, Revolut, Wise; Airbnb, Apple, BMW, IBM, NVIDIA, SpaceX, Spotify, Uber.

## How to Use
1. Pick a design (or two to compare as variants) from the catalog.
2. Turn its line into CSS custom properties: `--bg`, `--text`, `--text-muted`, `--accent`, `--accent-hover`, `--border`, `--radius-sm/md/lg`.
3. Load the substitute fonts with one Google Fonts `<link>` (they load in the user's browser) and give a system fallback.
4. Reproduce the signature trait (last item of the line). Weight, size and letter-spacing carry more identity than the typeface.
5. Values were collected once and sites redesign. When exactness matters, `web_fetch` the live page (works in both sandbox modes) and compare.
6. Build, then verify as `visual-design` describes (static check always; headless browser load in host mode).

```html
<link href="https://fonts.googleapis.com/css2?family=Source+Sans+3:wght@300;400;600&family=Source+Code+Pro:wght@400;500&display=swap" rel="stylesheet">
<style>
  :root {
    --bg: #ffffff; --text: #061b31; --text-muted: #64748d;
    --accent: #533afd; --accent-hover: #4434d4; --border: #e5edf5;
    --radius-sm: 4px; --radius-md: 6px; --radius-lg: 8px;
    --font: 'Source Sans 3', system-ui, -apple-system, 'Segoe UI', Roboto, sans-serif;
    --mono: 'Source Code Pro', ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  }
  body { margin: 0; background: var(--bg); color: var(--text); font-family: var(--font); }
  h1 { font-weight: 300; font-size: 56px; letter-spacing: -1.4px; line-height: 1.1; }
  .btn { background: var(--accent); color: #fff; border-radius: var(--radius-sm); padding: 8px 16px; border: 0; }
  .btn:hover { background: var(--accent-hover); }
  .card { border: 1px solid var(--border); border-radius: var(--radius-md);
          box-shadow: rgba(50,50,93,.25) 0 30px 45px -30px, rgba(0,0,0,.1) 0 18px 36px -18px; }
</style>
```
(The example is the Stripe line from the catalog.)

For an offline page in host mode, the font files can be downloaded next to the HTML (with approval) and declared with `@font-face`; in workspace mode keep the CDN link plus system fallbacks.

## Ground Rules
- Borrow the language (palette, type posture, radius, density, shadow style), not the brand: no logos, product names, trademarked illustrations or copied marketing text unless the user owns them.
- Real content or clearly marked placeholders; no fake customer logos or metrics.
- Keep the design's own discipline: if a site never uses pills or shadows, do not add them.
- Re-check text contrast (4.5:1 for body text) after changing any color.

## Choosing a Design
- Developer tools and dashboards: Linear, Vercel, Supabase, Raycast, Sentry.
- Docs and content: Mintlify, Notion, Sanity, MongoDB.
- Marketing and launches: Stripe, Framer, Apple, SpaceX.
- Dark interfaces: Linear, Supabase, Raycast, Resend, OpenCode.
- Light and clean: Vercel, Stripe, Notion, Cal.com, Replicate.
- Warm and editorial: Claude, Cursor, Lovable, Intercom, Mistral AI.
- Playful: PostHog, Figma, Clay, Zapier, Miro.
- Data-dense: Sentry, Kraken, ClickHouse, IBM.
- Monospace / terminal: Ollama, OpenCode, xAI, VoltAgent.
- Hard-edged (0-2px radius): IBM, BMW, xAI, NVIDIA.

## Pitfalls
- Copying only the colors: the look lives as much in letter-spacing, weight and radius.
- Mixing two systems in one page produces neither.
- Accent overuse: most of these designs spend the accent on one or two actions per screen.
- Treating the values as permanent: check the live page for anything exact.
