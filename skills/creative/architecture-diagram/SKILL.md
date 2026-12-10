---
name: architecture-diagram
description: Dark-themed system and cloud diagrams as HTML with SVG.
version: 1.2.1
author: Oscar
license: MIT
metadata:
  tags: [architecture, diagrams, svg, html, infrastructure, cloud]
  related_skills: [infographic, visual-design]
---

# Architecture Diagram

Draws software and infrastructure architecture as one self-contained HTML file with an inline SVG, on a dark grid background with a fixed color code per component type. The user opens it in a browser. No library or build step is needed; in host mode Oscar can also export a PNG with a locally installed headless browser.

## When to Use
- "Draw the architecture of ...", "diagram our AWS / GCP / k8s setup", "make a system diagram".
- Service maps, microservice topology, VPC / region / subnet layouts, deployment diagrams, data flow between API, queue and database.
- A general SVG diagram is needed and no better-suited skill applies (it keeps the dark technical look).

Use something else for scientific figures, physical objects, floor plans or hand-drawn sketches; for a content summary graphic use `infographic`.

## Files in This Skill
- `templates/skeleton.html`: complete page with header, diagram card, every component type, arrows, a security group, a region boundary, legend, summary cards and footer. Load with `skill_view` file=`templates/skeleton.html` and adapt it.
- HTML check script: `scripts/check_html.py` of `visual-design`. DESIGN_DIR below is that skill's folder: in host mode the `Skill folder:` path that `skill_view name=visual-design` prints (run the script in place); in workspace mode the copy its Files section describes.

## Procedure
1. **Collect the system:** components (name, type, technology, port), connections (from, to, protocol), boundaries (region, VPC, security group, cluster). Ask only if components or main flows are unknown. In a repo, read compose files, k8s manifests or Terraform to get them right.
2. **Lay it out first:** pick a flow direction (left to right for request paths, top to bottom for layers) and assign x/y on a 40 px grid, 40 px or more between boxes.
3. **Write the file** from the skeleton to `./<project>-architecture.html`, or wherever the user asks (outside the workspace only in host mode).
4. **Check it** (Verification).
5. **Report** the path; the user opens it with `xdg-open` (Linux) or `open` (macOS). JetBrains Mono loads from Google Fonts in the browser and falls back to the system monospace offline.

## Design System

| Type | Fill | Stroke |
|---|---|---|
| Frontend / client | `rgba(8, 51, 68, 0.4)` | `#22d3ee` cyan |
| Backend / service | `rgba(6, 78, 59, 0.4)` | `#34d399` emerald |
| Database / storage | `rgba(76, 29, 149, 0.4)` | `#a78bfa` violet |
| Cloud / managed service | `rgba(120, 53, 15, 0.3)` | `#fbbf24` amber |
| Security / auth | `rgba(136, 19, 55, 0.4)` | `#fb7185` rose |
| Message bus / queue | `rgba(251, 146, 60, 0.3)` | `#fb923c` orange |
| External / generic | `rgba(30, 41, 59, 0.5)` | `#94a3b8` slate |

- **Type:** JetBrains Mono, 12 px names, 9 px sublabels, 8 px annotations, 7 px tiny labels.
- **Background:** page `#020617`; SVG grid of 40 px cells with `#1e293b` lines at 0.5 px.
- **Components:** `rx="6"`, stroke 1.5, height 60 px (80-120 px for large ones).
- **Masking:** draw an opaque `#0f172a` rect first, then the translucent colored rect on top, or grid lines and arrows bleed through.
- **Z-order:** arrows right after the grid, before boxes, so boxes cover arrow ends; arrowheads via one `<marker>`, ending 2 px before the target.
- **Auth flows:** dashed rose (`stroke-dasharray="5,5"`). **Security groups:** dashed `4,4` rose, no fill, `rx="8"`. **Regions/clusters:** dashed `8,4` amber, `rx="12"`, fill `rgba(251, 191, 36, 0.05)`.
- **Message buses** sit in the gap between services, never on top of them.
- **Legend outside every boundary:** at least 20 px below the lowest boundary (or a free corner); grow the viewBox if needed.
- **Page:** header with a pulsing dot (pure CSS, disabled under `prefers-reduced-motion`), the diagram card (`min-width: 900px`, horizontal scroll), three summary cards (for example request path, data, security), footer.
- One file, inline CSS, no JavaScript; the font stylesheet is the only external request.

## Verification
1. Run `python3 DESIGN_DIR/scripts/check_html.py <file>`: tags must balance.
2. Read the coordinates back: every arrow starts and ends on a box edge, no label overlaps another, the legend is outside all boundaries.
3. Host mode with a Chromium-based browser installed: export a PNG for the user and catch rendering errors:
   ```bash
   chromium --headless --disable-gpu --enable-logging=stderr --v=0 --virtual-time-budget=2000 \
     --window-size=1280,1000 --screenshot="$PWD/architecture.png" "file://$PWD/project-architecture.html" 2>&1 | grep -E 'CONSOLE|Uncaught'
   ```
   Add `--no-sandbox` only if it refuses to run as root. The PNG is a deliverable; when `vision_analyze` is offered, look at it as a check too, otherwise do not call it visually checked.
4. If the `browser` tool is available and the page has an http(s) address (it cannot open `file:`), measure step 2 instead of estimating it: after `open`, `js` lists SVG labels that overlap or leave the drawing, and a `screenshot` to a workspace path gives the user an image. Snippets and how to serve the file: `skill_view name=visual-design file=references/render-checks.md`.

In workspace mode stop after steps 1-2 and say the layout was checked by coordinates, not visually.

## Pitfalls
- Arrows drawn after boxes appear on top of them.
- Missing mask rect: the grid shows through the fills.
- A legend inside a region box reads as part of that region.
- Long labels overflow 100 px boxes at 11 px; widen the box or move detail into a sublabel.
- More than about 15 components gets unreadable; split into an overview and detail diagrams.
