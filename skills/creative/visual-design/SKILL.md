---
name: visual-design
description: Design landing pages, prototypes and decks as HTML files.
version: 1.2.1
author: Oscar
license: MIT
metadata:
  tags: [design, html, css, prototype, ui, ux, deck, design-system]
  related_skills: [popular-web-designs, architecture-diagram, infographic, p5js]
---

# Visual Design

A design process for one-off visual artifacts: scope the brief, gather context, commit to a composition, define a small design system, build a self-contained HTML file, then audit it for generic "AI design" tells. Oscar writes the file and checks it with scripts, looks at a screenshot when it can see images, and the final report says what was and was not verified.

For "make it look like Stripe / Linear / Notion", load `popular-web-designs` as well: it supplies the tokens, this skill supplies the process.

## When to Use
- Landing or teaser pages, product mockups, clickable prototypes, onboarding flows.
- Component explorations, design-system boards, option boards with variants.
- HTML slide decks, motion studies, dashboard concepts.
- Settings screens, command palettes, modals, forms, empty states.
- Redesigns from an existing repo, brand docs, or screenshots the user describes.

If the user wants production code in an existing app, build in that repo's stack and components instead of a standalone file.

## Files in This Skill
- `scripts/check_html.py`: offline check (balanced tags, `node --check` on inline scripts); other design skills reuse it. SKILL_DIR is this skill's folder. Host mode: the `Skill folder:` path that `skill_view name=visual-design` prints; run the script in place, never write there. Workspace mode: read it with `skill_view` file=`scripts/check_html.py`, save it as `skill-scripts/visual-design/scripts/check_html.py`, use `skill-scripts/visual-design`.
- `references/render-checks.md`: headless Chromium, and the `browser` tool route.

## Start From Context
Look for, in order: brand docs, screenshots (pictures sent with a message reach a model that sees images; otherwise ask for key colors and fonts as text), repo components and tokens, UI kits, earlier mockups, copy docs, constraints. In a repo, read the theme, tokens, global CSS and core components (button, card, nav, form) before designing. For a public site or repo, `web_fetch` the specific page or raw file.

Ask briefly when the work is new, ambiguous, high-fidelity or public: format, audience, fidelity, sources, brand system, number of variants, conservative or exploratory, which dimension matters most. Skip questions for small tweaks; state key assumptions in one line each.

## Commit to a Surface First
Most generic UI is a composition problem: a centered hero plus three equal cards applied to everything. Before any color or font, name one surface archetype:

1. **Monitor:** watching state change (dashboards, status). Density and glanceable hierarchy.
2. **Operate:** acting on things (consoles, queues, inboxes). Selection state and actions lead.
3. **Compare:** weighing options (pricing, specs, results). Aligned columns, one differentiator emphasized.
4. **Configure:** setting up (settings, forms, wizards). Progressive disclosure, clear validation and save states.
5. **Decide / Learn:** persuasion or teaching (landing pages, docs). One idea per section; the only surface where a hero is usually right.
6. **Explore:** browsing (galleries, maps, catalogs). Filters, result grids, zoom and peek.
7. **Command / Inspect:** keyboard-driven or one-object focus (command bars, inspectors). Speed over breadth.

Write it in one line ("Monitor surface: density beats a hero"). If a screen spans two, name the primary.

## Workflow
1. **Brief:** what, for whom, which file at the end, what is fixed.
2. **Context:** read what exists; extract the vocabulary.
3. **Surface:** commit as above.
4. **System:** colors, type scale, spacing, radii, elevation, motion posture, component treatment, as CSS custom properties.
5. **Format:** side-by-side canvas for comparisons, clickable prototype for flows, fixed-size deck, component lab, timeline or state-based page for motion.
6. **Build:** one self-contained HTML file by default; `Name v2.html` for major revisions instead of overwriting. Save in the workspace unless the user names another place (host mode only).
7. **Verify** (below), run the slop audit, repair what it flags.
8. **Report:** path, contents, verification done, next decision.

## Build Standards
- CSS in `<style>`, JS in `<script>`, opens directly from disk; responsive unless intentionally fixed-size.
- CSS variables for tokens, grid for layout, container queries where useful, `text-wrap: pretty`, visible focus and hover states, `prefers-reduced-motion`, semantic elements.
- Touch targets at least 44 px; print text at least 12 pt; deck text at least 24 px at 1920x1080; body text contrast at least 4.5:1.
- Remote fonts and libraries only when worth it, pinned to exact versions; the page must stay legible if they fail. For offline use (host mode), download them next to the file (with approval) and reference them relatively.
- Plain HTML/CSS/JS by default. React from a CDN only when state or variants need it: pinned versions, no `type="module"` unless needed, unique global style names.

**Decks:** fixed 1920x1080 canvas scaled to the viewport, arrow-key and click navigation, slide counter, current slide in `localStorage`, print-friendly, one or two background colors, sparse slides, no speaker notes unless asked.

**Prototypes:** primary path clickable, the flow rather than one screen, states for default, hover/focus, loading, empty, error and success; variant controls kept out of the final composition; important state in `localStorage`.

**Variants:** default to three: conservative, strong fit, divergent. Vary layout, hierarchy, type, density, color posture, motion or interaction model, never only color unless color is the question. A small collapsible Tweaks panel (theme, density, accent, type scale, motion) is often worth it. When the user picks, consolidate.

**Content:** every element earns its place. No fake metrics, filler icons, placeholder testimonials, or invented claims; mark draft copy as draft and ask before adding sections.

## Slop Audit: Diagnose, Then Repair
Score before polishing; one point per tell:
1. Tech gradient (glossy blue/violet everywhere).
2. Default indigo/violet accent not chosen for the brand.
3. Feature-tile grid: icon + heading + sentence, three across, equal weight.
4. Accent rail: colored left border standing in for structure.
5. Unearned blur: glassmorphism without an elevation system.
6. Monument stat: giant numbers instead of product story.
7. Icon topper over every heading.
8. Center stack: everything centered because no composition was chosen.
9. Default type (Inter or system-ui by habit).
10. Wrong surface for the composition (root cause of most others).

Write the score and which tells fired. Repair in the matching register: 3, 8, 10 need re-composition (revisit the surface, do not recolor); 1, 2, 9 need new palette or type; 4, 5, 6, 7 need decoration removed and replaced with hierarchy. Re-score; not done while 3, 8 or 10 fire. Also avoid stock-photo heroes, rainbow palettes, vague labels ("Insights", "Scale") and fake product illustrations.

## Type, Color, Layout, Motion
- **Type:** existing system first; otherwise by job: editorial (serif headline, quiet sans), product (precise sans, good numerals), technical (mono accents only), deck (large, high contrast). Few families and weights; hierarchy through type before boxes or color.
- **Color:** brand first; otherwise background, surface, ink, muted ink, border, one accent, plus success/danger. `oklch()` helps build ramps.
- **Layout:** scale, whitespace, density, alignment, repetition, contrast, occasional interruption; not every section a card grid.
- **Motion:** clarifies state, covers loading, shows continuity; never loops without purpose or delays the user.
- **Assets:** use supplied images; otherwise clean placeholders or typography. Icons only where they aid scanning.

Extract principles from admired products; do not clone distinctive screens, logos or copy unless the user owns them.

## Verification
Always:
1. The file exists and is complete (read the end back).
2. `python3 SKILL_DIR/scripts/check_html.py page.html` checks tags and script syntax.
3. Re-read CSS for undefined custom properties and JS for element IDs missing from the markup.

Host mode with Chromium installed (`command -v chromium chromium-browser google-chrome`): a headless load prints console errors and saves a screenshot: look at it with `vision_analyze` when that is offered, otherwise it is for the user.
```bash
chromium --headless --disable-gpu --enable-logging=stderr --v=0 --virtual-time-budget=3000 \
  --window-size=1440,900 --screenshot="$PWD/shot.png" "file://$PWD/Landing Page.html" 2>&1 | grep -E 'CONSOLE|Uncaught'
```
No output from the grep means no console messages; `--no-sandbox` only if it refuses to start as root.

If the `browser` tool is available and the page has an http(s) address (it cannot open `file:`), it complements that run: click through states and slides, measure overflow with `js`, try a phone width, screenshot (a model that sees images gets it back as a picture; give the path to the user). Steps: `references/render-checks.md`.

Workspace mode: stop at the static checks (remote fonts and libraries cannot load without network). There is no screenshot to look at there, so never claim visual verification; ask the user to look.

## Final Response
Short: path, what it contains, what was verified and how, the next step. Example: "Created `Command Palette Prototype.html` with three variants and a Tweaks panel. Checked: tags balanced, scripts parse, no console errors on a headless load; screenshot at `shot.png`, not reviewed by me. Next: pick a direction."

## Pitfalls
- Recoloring a layout that was wrong from the start.
- Ten questions for a small tweak, or none for a high-fidelity public page.
- Filler content and fake data; generic SaaS layouts presented as design.
- Saying "done" before the file is written and checked.
