---
name: infographic
description: Turn text or data into a styled one-page HTML/SVG graphic.
version: 1.2.1
author: Oscar
license: MIT
metadata:
  tags: [infographic, visual-summary, svg, html, layout, data-visualization]
  related_skills: [visual-design, architecture-diagram]
---

# Infographic

Builds a one-page visual summary from source content by combining two independent choices: a **layout** (how the information is structured) and a **style** (how it looks). Oscar has no image-generation tool, so the graphic is a self-contained HTML file with inline SVG and real text. In host mode Oscar can turn it into a PNG or PDF with a locally installed headless browser; otherwise the user prints or screenshots it from their browser. Painterly and photographic looks (clay, watercolor, toy bricks, photo flat-lays) are offered as vector approximations or as a prompt for the user's own image generator.

## When to Use
- "Make an infographic / visual summary / one-pager / cheat sheet of this".
- "信息图", "可视化", "高密度信息大图" (dense info poster), or a Xiaohongshu-style guide.
- Turning an article, notes, a report or a dataset into a poster-like graphic.
- The user names a layout ("as a funnel", "timeline", "Venn") or a style ("chalkboard", "blueprint", "pixel art").

For system architecture use `architecture-diagram`; for general web pages use `visual-design`.

## Files in This Skill
- `references/layouts.md`: the 21 layouts (structure, best use), dense-module archetypes, SVG geometry tips.
- `references/styles.md`: 17 vector styles with palettes, Google Fonts and SVG techniques, plus the 4 raster-only looks and how to approximate them.
- HTML check script: `scripts/check_html.py` of `visual-design`. DESIGN_DIR below is that skill's folder: in host mode the `Skill folder:` path that `skill_view name=visual-design` prints (run the script in place); in workspace mode the copy its Files section describes.

Load each with `skill_view` file=`references/<name>.md` once the combination is chosen.

Layouts: linear-progression, binary-comparison, comparison-matrix, hierarchical-layers, tree-branching, hub-spoke, structural-breakdown, bento-grid (default), iceberg, bridge, funnel, isometric-map, dashboard, periodic-table, comic-strip, story-mountain, jigsaw, venn-diagram, winding-roadmap, circular-flow, dense-modules.

Styles: craft-handmade (default), hand-drawn-edu, morandi-journal, chalkboard, pop-laboratory, retro-pop-grid, technical-schematic, aged-academia, assembly-manual, corporate-memphis, bold-graphic, cyberpunk-neon, kawaii, pixel-art, ui-wireframe, subway-map, origami; raster-only: claymation, storybook-watercolor, knolling, toy-brick.

## Output
```
infographic/<topic-slug>/
  source.md  analysis.md  structured-content.md  infographic.html
  infographic.png / .pdf   host mode export, optional
  image-prompt.md          optional, for the user's own image generator
```
Slug: 2-4 kebab-case words; if the folder exists append `-YYYYMMDD-HHMMSS`. Never overwrite an earlier file; rename it with a `-backup-<timestamp>` suffix first.

## Principles
- **Data stays verbatim:** "73% increase" never becomes "a big increase". No rounding, no paraphrased quotes, no added facts.
- **Strip secrets:** remove keys, tokens, passwords and personal data before writing anything.
- **One message per section; one style per graphic.**
- **Learning objective first:** decide what the viewer should understand before choosing shapes.

## Procedure
1. **Analyze → `analysis.md`.** Read the whole source (`read_file`, or `web_fetch` for a URL). Record topic and summary; content type (timeline, process, comparison, hierarchy, relationships, metrics, cycle, system, journey, overview, buying guide); 1-3 learning objectives; audience (level, context, expectations); complexity (3-5, 6-8, 9+ points); visual opportunities (numbers → large numerals, comparisons → split panels, processes → arrows, hierarchies → size or layers, categories → color groups, quotes → callouts); all key data points copied exactly; source and user language; design instructions from the request.
2. **Structure → `structured-content.md`** (Markdown, no new information): title, overview, objectives, then per section: key concept, verbatim content, visual (type, subject, treatment), exact text labels; then all data points and the design instructions.
3. **Recommend** three layout + style pairs with one-line rationales (or use a keyword shortcut); mark one as recommended.
4. **Confirm** in one message: combination, aspect ratio (landscape 16:9, portrait 9:16, square 1:1, custom), and the text language if source and user languages differ.
5. **Build `infographic.html`:** load the chosen layout and style from the references. A fixed-size poster element at the ratio (1600x900, 1080x1920, 1200x1200; custom with 1600 px on the long side) scaled to fit the window; CSS grid for structure, inline SVG for shapes, connectors, charts and icons; text stays real text; palette in CSS custom properties; icons as inline SVG or Unicode, no icon CDNs; one display and one text font from Google Fonts with system fallbacks (add Noto Sans SC/JP for CJK); a small source line in the footer.
6. **Verify and export** (below), then report topic, layout, style, ratio, language and files.

**Optional image prompt:** for painted or 3D looks, write `image-prompt.md` (type, layout, style, ratio, language, the layout and style guidance, the structured content and exact labels). Say plainly that Oscar does not run the generator and that generated images often garble text.

## Keyword Shortcuts

| User says | Layout | Styles to offer | Ratio | Notes |
|---|---|---|---|---|
| 高密度信息大图, high-density info, buying guide | dense-modules | morandi-journal, pop-laboratory, retro-pop-grid | portrait | |
| 信息图, infographic (no other hint) | bento-grid | craft-handmade | landscape | minimal: clean canvas, generous whitespace, simple icons |

## Recommended Combinations

| Content | Layout + style |
|---|---|
| Timeline / history | linear-progression + craft-handmade (or aged-academia) |
| Step-by-step | linear-progression + assembly-manual |
| A vs B | binary-comparison + corporate-memphis (or bold-graphic) |
| Hierarchy | hierarchical-layers + craft-handmade |
| Overlap | venn-diagram + craft-handmade |
| Conversion | funnel + corporate-memphis |
| Cycle | circular-flow + craft-handmade |
| Technical | structural-breakdown + technical-schematic |
| Metrics | dashboard + corporate-memphis (or ui-wireframe) |
| Teaching | bento-grid + chalkboard; hub-spoke + hand-drawn-edu |
| Journey | winding-roadmap + craft-handmade |
| Categories | periodic-table + bold-graphic |
| Product / buying guide | dense-modules + morandi-journal, pop-laboratory or retro-pop-grid |
| Network / route | hub-spoke or circular-flow + subway-map |

## Verification and Export
Always:
1. `python3 DESIGN_DIR/scripts/check_html.py infographic/<slug>/infographic.html`: tags balance.
2. Every number and quote in the HTML appears verbatim in `analysis.md` (`grep -o` the figures and compare).
3. SVG `<text>` lines fit their boxes (about 0.55 × font-size per Latin character, 1 × per CJK character); nothing sits outside the poster.

Host mode with a Chromium-based browser installed (`command -v chromium chromium-browser google-chrome`): export at the poster size and catch console errors.
```bash
cd infographic/<slug>
chromium --headless --disable-gpu --enable-logging=stderr --v=0 --virtual-time-budget=3000 \
  --window-size=1600,900 --hide-scrollbars --screenshot="$PWD/infographic.png" "file://$PWD/infographic.html" 2>&1 | grep -E 'CONSOLE|Uncaught'
chromium --headless --disable-gpu --no-pdf-header-footer --print-to-pdf="$PWD/infographic.pdf" "file://$PWD/infographic.html"
```
Match `--window-size` to the poster ratio; add `--no-sandbox` only if it refuses to run as root. Web fonts load because host mode has network. The PNG is the deliverable; when `vision_analyze` is offered, look at it as well (cut-off labels, overlaps, contrast), otherwise do not call it visually checked.

If the `browser` tool is available and the page has an http(s) address (it cannot open `file:`), it measures what step 3 estimates: `js` lists SVG labels that overlap or fall outside the poster, and `cdp` `Emulation.setDeviceMetricsOverride` at the poster size before a `screenshot` gives the user another image. Snippets and how to serve the file: `skill_view name=visual-design file=references/render-checks.md`.

Workspace mode: stop after the static checks; the user prints to PDF or screenshots from their browser. If `rsvg-convert` exists on the host, a standalone `.svg` version (system fonts, no CSS grid) converts offline: `rsvg-convert -w 1600 infographic.svg -o infographic.png`.

## Pitfalls
- Paraphrasing data to make it fit; shrink the type or split the section instead.
- Long SVG `<text>` lines do not wrap: break into `<tspan>` lines or use HTML text in a grid cell.
- Filters (displacement, blur) on large areas make the page slow; apply them to strokes and small groups.
- Hand-drawn styles still need alignment underneath; wobble is a filter over a clean layout.
- Too many sections for the ratio: portrait fits stacked modules, landscape 3-4 columns.
