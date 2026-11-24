---
name: manim-video
description: Plan and script math and algorithm explainer animations.
version: 1.1.0
author: Oscar
license: MIT
metadata:
  tags: [manim, animation, math, video, explainer, education]
  related_skills: [p5js, ascii-video]
---

# Manim Explainer Videos

Plans, writes and renders explainer animations with Manim Community Edition (the Python library behind many math videos in the 3Blue1Brown tradition): concept explainers, equation derivations, algorithm walkthroughs, data stories, paper explainers, 3D geometry. Oscar always writes `plan.md` and `script.py`. In host mode it can install Manim into a project virtualenv (with the user's approval) and render directly; in workspace mode it renders only if Manim is already installed system-wide, and otherwise hands over exact commands.

## When to Use
- "Animate this proof / concept / algorithm", "make a math explainer video", "Manim scene for...".
- Step-by-step equation derivations, sorting or graph algorithms in motion, animated charts and counters.
- Turning a paper or lecture section into a short animated explanation.
- Debugging an existing Manim script.

## Files in This Skill
Load with `skill_view` file=`references/<name>.md`:
- `references/scene-planning.md`: narrative arcs, the `plan.md` template, duration guide.
- `references/building-blocks.md`: text and LaTeX, derivations, layout, annotations, animation composition, value trackers, graphs, camera and 3D, scene transitions.
- `references/troubleshooting.md`: LaTeX errors, group type errors, transform confusion, updaters, caching, debugging tactics.

## Setup
Check what exists:
```bash
python3 -c "import manim; print('manim', manim.__version__)" 2>&1 | tail -1
command -v latex dvisvgm ffmpeg || true
fc-list :spacing=mono family 2>/dev/null | head -5
```
**Host mode, Manim missing:** offer to install it into the project (ask first; it downloads packages):
```bash
python3 -m venv .venv && .venv/bin/pip install manim && .venv/bin/manim --version
```
Then use `.venv/bin/manim` below. If the build of `pycairo` or `manimpango` fails, the system needs Cairo and Pango development files (Debian/Ubuntu: `libcairo2-dev libpango1.0-dev pkg-config python3-dev`), plus `ffmpeg`, and for `MathTex` a TeX distribution with `latex` and `dvisvgm` (for example `texlive texlive-latex-extra dvisvgm`). Those need `sudo`: give the user the command to run themselves rather than running it.

**Workspace mode:** no network, so nothing can be installed. Render if `import manim` works; otherwise write the files and give the user the setup and render commands for their machine.

**No LaTeX:** avoid `MathTex`/`Tex`; use `Text`/`MarkupText` with Unicode math.

## Creative Standard
- **Narrative first:** which misconception does this fix, where is the moment of insight? Plan the path before code.
- **Geometry before algebra:** show the shape, then the formula.
- **Opacity layering:** primary 1.0, context about 0.4, structure (axes, grids) about 0.15.
- **Breathing room:** `self.wait()` after every reveal; 2 seconds after a key result.
- **One visual language:** shared palette, type sizes and speeds; vary dominant color, layout and entry animation per scene within it.

## Pipeline
```
PLAN -> CODE -> RENDER draft -> REVIEW stills -> RENDER final -> STITCH -> AUDIO (optional)
```
Project: `plan.md`, `script.py` (one class per scene, each renderable alone), `concat.txt`, `final.mp4`, `media/` (created by Manim).

**Plan:** write `plan.md` from the template in `references/scene-planning.md`: hook, insight, audience, arc, palette, then per scene purpose, layout, elements, animation sequence and narration text. At most 5-6 elements on screen at once.

**Code:**
```python
from manim import *

BG, PRIMARY, SECONDARY, ACCENT = "#1C1C1C", "#58C4DD", "#83C167", "#FFFF00"
MONO = "DejaVu Sans Mono"          # an installed monospace font (fc-list); macOS: "Menlo"
TITLE, HEADING, BODY, LABEL, CAPTION = 48, 36, 30, 24, 20
FAST, NORMAL, SLOW = 0.8, 1.5, 2.5

class S1_Hook(Scene):
    def construct(self):
        self.camera.background_color = BG
        title = Text("Why does 1 + ½ + ¼ + … equal 2?", font=MONO, font_size=HEADING, color=PRIMARY)
        self.play(Write(title), run_time=NORMAL, subcaption="Why does this sum equal two?")
        self.wait(1.0)
        self.play(title.animate.scale(0.6).to_edge(UP, buff=0.5))
        bars = VGroup(*[Rectangle(width=4 / 2**i, height=0.5, fill_opacity=0.8,
                                  fill_color=PRIMARY, stroke_width=0) for i in range(6)])
        bars.arrange(RIGHT, buff=0.05).move_to(ORIGIN)
        self.play(LaggedStart(*[GrowFromEdge(b, LEFT) for b in bars], lag_ratio=0.3), run_time=SLOW)
        self.wait(2.0)
        self.play(FadeOut(Group(*self.mobjects)), run_time=0.5)
```
Conventions: constants at the top; `self.camera.background_color` in every scene; a subtitle on every beat (`subcaption=` on `self.play`, or `self.add_subcaption`), which Manim writes to an `.srt`; a clean exit with `FadeOut(Group(*self.mobjects))`; monospace fonts at 18 or more for predictable layout; raw strings for all LaTeX.

| Moment | run_time | wait after |
|---|---|---|
| Title | 1.5 s | 1.0 s |
| Key equation | 2.0 s | 2.0 s |
| Transform | 1.5 s | 1.5 s |
| Supporting label | 0.8 s | 0.5 s |
| Cleanup fade | 0.5 s | 0.3 s |
| Insight reveal | 2.5 s | 3.0 s |

| Palette | Background | Primary | Secondary | Accent |
|---|---|---|---|---|
| Classic dark | `#1C1C1C` | `#58C4DD` | `#83C167` | `#FFFF00` |
| Warm academic | `#2D2B55` | `#FF6B6B` | `#FFD93D` | `#6BCB77` |
| Neon tech | `#0A0A0A` | `#00F5FF` | `#FF00FF` | `#39FF14` |
| Monochrome | `#1A1A2E` | `#EAEAEA` | `#888888` | `#FFFFFF` |

**Render** (prefix `.venv/bin/` when installed in the project):
```bash
manim -ql script.py S1_Hook S2_Intuition        # draft 854x480 15 fps
manim -ql -s script.py S2_Intuition             # last frame as PNG: fastest layout check
manim -qh script.py S1_Hook S2_Intuition        # final 1920x1080 60 fps
manim -ql --format=gif script.py S1_Hook        # short GIF
```
Iterate at `-ql`; render `-qh` once. Output: `media/videos/script/<480p15|1080p60>/<Scene>.mp4`. Skip `-p` (preview) unless the user runs Oscar on a desktop and wants the player to open. Long final renders may need a larger `bash` timeout (`timeout_ms`).

**Stitch:**
```bash
printf "file 'media/videos/script/1080p60/%s.mp4'\n" S1_Hook S2_Intuition > concat.txt
ffmpeg -y -f concat -safe 0 -i concat.txt -c copy final.mp4
```
All clips must share resolution, frame rate and codec.

**Audio:** Oscar has no speech or music generator. With a file the user provides: `ffmpeg -y -i final.mp4 -i narration.mp3 -c:v copy -c:a aac -shortest final-audio.mp4`. Size each scene's waits to its narration (about 150 words per minute).

## Verification
- `python3 -m py_compile script.py` works even without Manim.
- With Manim: render every scene at `-ql -s` and fix errors before a full render (see `references/troubleshooting.md`).
- Every planned beat exists, has a subtitle and a wait.
- Report paths and duration (`ffprobe -v error -show_entries format=duration -of csv=p=0 final.mp4`). Oscar cannot watch video; ask the user to review the draft.

## Pitfalls
- Code before plan: slides with motion instead of an explanation.
- Missing waits after reveals; everything at full opacity; everything centered.
- Rendering `-qh` while iterating.
- Font names from another OS ("Menlo" on Linux); Pango silently substitutes.

## Creative Divergence (only when asked for an unusual take)
- **SCAMPER:** substitute the usual metaphor, combine algebraic and geometric views, reverse (start from the result), push a parameter to an extreme, eliminate notation.
- **Assumption reversal:** list what is standard about how the topic is drawn, flip the most basic assumption, see what that reveals.
