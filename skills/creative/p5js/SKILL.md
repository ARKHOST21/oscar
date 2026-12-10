---
name: p5js
description: Generative art and interactive sketches as p5.js HTML files.
version: 1.2.1
author: Oscar
license: MIT
metadata:
  tags: [creative-coding, generative-art, p5js, canvas, webgl, shaders, animation, interactive]
  related_skills: [visual-design, ascii-video, manim-video]
---

# p5.js Sketches

Writes p5.js sketches as single self-contained HTML files: generative art, interactive pieces, data sketches, kinetic type, WebGL scenes and shaders. The user opens the file in a browser, where p5.js loads from a CDN. In host mode Oscar can also run the sketch in a locally installed headless Chrome or Chromium to catch runtime errors and export exact PNG frames or an MP4. In workspace mode (no network in the shell) it checks syntax only, and exports happen in the user's browser. If the `browser` tool is available, it can also run a sketch that has an http(s) address (Verification).

## When to Use
- "Make a p5.js sketch", "generative art", "creative coding", "flow field", "particle system".
- Interactive or animated canvas pieces, audio-reactive visuals (user-supplied audio or mic), shaders, WebGL 3D.
- Kinetic typography, generative posters, seed-explorable art with sliders.
- Custom data sketches where a chart library is too rigid.

## Files in This Skill
Load with `skill_view` file=`<path>`:
- `templates/sketch.html`: skeleton (CONFIG and PALETTE objects, seeded flow-field particles on a fading trail buffer, fbm noise, save/GIF/reseed/pause keys, capture hook).
- `templates/viewer.html`: the same sketch plus a seed viewer panel (prev/next/random/jump, sliders generated from a `PARAMS` list, PNG button) for explorable generative art.
- `references/techniques.md`: color, noise, layers, particles, shapes, type, motion, composition, performance budgets, WebGL and shader notes.
- `references/export.md`: in-browser PNG/GIF/frames/WebM/SVG export, ffmpeg conversion, headless capture details.
- `scripts/capture.mjs`: host-mode headless capture (Node 22+, an installed Chrome/Chromium, no npm packages). `skill_view name=p5js` ends with `Skill folder: <path>` in host mode; that path is SKILL_DIR, and the script runs in place from there (outputs go to the workspace; never write into the skill folder). It needs network for the CDN, so it has no use in workspace mode.

## Creative Standard
- **Concept before code:** mood, color world, motion, and what makes this piece more than a tutorial example.
- **First load must impress:** default gray, raw primaries and a single effect read as an exercise.
- **Layered:** background treatment, a primary system, secondary detail, micro-detail. Never a bare `background(0)`.
- **Cohesion over feature count:** shared color temperature, a stroke-weight vocabulary (0.5 accents, 1-2 structure, 3-5 emphasis), related speeds (1x, 0.3x, 0.1x).
- **One thing they did not ask for:** a particle behavior, an interaction, a palette shift, depth fog.
- **Parameters that change how the algorithm thinks:** quantities, scales, rates, thresholds, ratios; not cosmetic sliders.

## Stack
p5.js 1.11.x from jsDelivr by default (widest add-on support); 2.x only when a feature needs it (`async setup()`, OKLCH color, `splineVertex()`, variable fonts). Optional: p5.sound, p5.js-svg (1.x only), CCapture.js. CDN files load wherever the page is opened. For an offline copy, download `p5.min.js` next to the HTML (host mode, with approval) and change the `src`; in workspace mode the user has to supply it.

## Procedure
1. **Concept:** mood, story over time (build, decay, transform, oscillate), color world, shape language, motion, the one distinctive idea.
2. **Technical design:** mode (generative, interactive, animation, data, 3D/shader, image processing, audio-reactive); canvas (1920x1080, 1080x1920, 1080x1080 or responsive); renderer (P2D or WEBGL); frame rate (60 interactive, 30 ambient, `noLoop()` for stills); export target.
3. **Write the file** from `templates/sketch.html` or `templates/viewer.html` (for example `sketches/<name>.html`). Keep the structure: CONFIG and PALETTE, state, `setup()`, `draw()`, helpers, classes, events. Keep the capture hook (`?capture=1` switches to `noLoop()` and sets `window._p5Ready`).
4. **Check** (Verification).
5. **Hand over:** path, how to open it (`xdg-open` / `open`), key bindings (`s` PNG, `g` GIF, `r` reseed, space pause), which parameters are worth tweaking. Sketches that load local images, fonts or data need a local server: `python3 -m http.server 8000` in that folder, then `http://localhost:8000/<name>.html`.
6. **Export** if asked (below). **Iterate** with `edit_file`; the user refreshes.

## Rules That Matter Most
- Seed everything: `randomSeed()` and `noiseSeed()` in setup, p5 `random()` for anything visible.
- `p5.disableFriendlyErrors = true` and `pixelDensity(1)` for heavy sketches.
- Never call p5 functions at the top level of the script (outside `setup`/`draw`): they throw before the sketch starts.
- Palettes of 3-7 designed colors (HSB makes harmonies easy); no scattered raw RGB literals.
- Layer with `createGraphics()` buffers; fade trails with a translucent rect.
- Hot loops: `Math.*` instead of p5 wrappers, squared distances, `beginShape(POINTS)` or `pixels[]` for thousands of points; nothing allocated or logged per frame.
- WEBGL origin is the center; wrap transforms in `push()`/`pop()`.

## Export
**Host mode with Chrome or Chromium installed** (`command -v chromium chromium-browser google-chrome`, Node 22+):
```bash
node SKILL_DIR/scripts/capture.mjs sketches/name.html --frames 1 --width 3840 --height 2160 --out still
node SKILL_DIR/scripts/capture.mjs sketches/name.html --frames 300 --fps 30 --out frames --mp4 name.mp4  # needs ffmpeg
```
The first is a high-res PNG, the second a 10 s MP4. Frames are exact for sketches with the capture hook; others are sampled while running. Long captures may need a larger `bash` `timeout_ms`. Without a browser, offer Puppeteer (`npm i puppeteer` downloads its own Chromium) and ask before installing.

**Any mode, in the user's browser:** `saveCanvas()`, `saveGif()`, `saveFrames()`, or the MediaRecorder WebM snippet in `references/export.md`. Oscar converts the downloads with `ffmpeg` if installed.

## Verification
1. `python3 DESIGN_DIR/scripts/check_html.py sketches/name.html`: balanced tags and `node --check` on inline scripts. DESIGN_DIR is the `visual-design` skill's folder, set up as its Files section says (in host mode, the `Skill folder:` path from `skill_view name=visual-design`).
2. Re-read for runtime traps a syntax check misses: p5 calls at top level, WEBGL-only calls in P2D, `loadImage()` from `file://` without a server, misspelled p5 globals.
3. Host mode with Chrome installed: `node SKILL_DIR/scripts/capture.mjs sketches/name.html --frames 1 --out check` actually runs the sketch; it prints page errors and console errors or warnings, and exits with an error if no canvas appears.
4. If the `browser` tool is available and the sketch has an http(s) address (it cannot open `file:`; serving it locally needs the user's `BROWSER_ALLOW_PRIVATE=true`): `open` it, then `js` checks such as `document.querySelector('canvas')?.width` and `frameCount` read twice (it grows unless the sketch uses `noLoop()`); `press` `Space` (pause in the template) and read `frameCount` again; `screenshot` to a workspace path for the user. Serving, console capture and more checks: `skill_view name=visual-design file=references/render-checks.md`.

When `vision_analyze` is offered, look at the frame step 3 saved (`check/frame-00000.png`); otherwise tell the user what was checked and ask what they see.

## Pitfalls
- `Math.random()` for visuals breaks seed reproducibility.
- Forgetting `pixelDensity(1)` quadruples work on high-DPI screens.
- Recreating buffers or arrays every frame causes stutter and memory growth.
- P2D code pasted into WEBGL draws off-center.
- Local assets fail from `file://`; use a local server.

## Creative Divergence (only when asked for something experimental)
- **Conceptual blending:** map two systems onto each other (particles as ink, forces as pen pressure) and build one unified system.
- **SCAMPER on a known pattern:** substitute (circles to glyphs), combine (flow field + Voronoi), adapt (2D to 3D), modify (warp the space), repurpose (physics for typography), eliminate (no grid, no color), reverse.
- **Distance association:** for one word, list close, medium and far associations; build from the medium ones.
