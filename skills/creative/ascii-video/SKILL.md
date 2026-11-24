---
name: ascii-video
description: Colored character-art video from footage, audio or code.
version: 1.1.0
author: Oscar
license: MIT
metadata:
  tags: [ascii, video, ffmpeg, generative-art, terminal-art, audio-visualizer]
  related_skills: [p5js, manim-video]
---

# ASCII Video

Produces videos where every frame is a grid of colored characters: source footage redrawn as text, audio-reactive visualizers, generative animations. The bundled renderer needs only `python3` (standard library) and `ffmpeg`; glyphs are rasterized once with Pillow, ImageMagick or ffmpeg's `drawtext`, whichever exists. It runs the same in both sandbox modes; host mode additionally lets Oscar install a missing piece into a project virtualenv. Oscar cannot watch the result: it checks test stills numerically and the user judges the look.

## When to Use
- "Turn this video into ASCII art", "matrix-style / terminal-style video", "text-art animation".
- A character-based audio visualizer for a song the user provides.
- Generative ASCII loops for a background, intro or music post.
- Lyrics or captions over an ASCII scene.

## Files in This Skill
- `scripts/ascii_render.py`: the renderer (about 200 lines). Load with `skill_view` file=`scripts/ascii_render.py`, write it into the project with `write_file`, then customize `SCENES`, `RAMPS` and the scene functions.

## Prerequisites
```bash
command -v ffmpeg python3; ffmpeg -hide_banner -filters 2>/dev/null | grep -c drawtext
python3 -c "import PIL" 2>/dev/null && echo pillow; command -v magick convert || true
ls /usr/share/fonts 2>/dev/null | head
```
Needs `ffmpeg`, one glyph source (Pillow, ImageMagick, or ffmpeg with `drawtext`), and a monospace TTF (DejaVu Sans Mono, Noto Sans Mono, Liberation Mono or FreeMono under `/usr/share/fonts`, or any font file passed with `--font`).

- **Host mode, something missing:** with the user's approval, set up a project virtualenv that brings its own ffmpeg binary and Pillow:
  ```bash
  python3 -m venv .venv && .venv/bin/pip install pillow imageio-ffmpeg
  export FFMPEG="$(.venv/bin/python -c 'import imageio_ffmpeg; print(imageio_ffmpeg.get_ffmpeg_exe())')"
  .venv/bin/python ascii_render.py --still 3
  ```
  (A system `ffmpeg` via the package manager needs `sudo`; give the user that command instead of running it.)
- **Workspace mode, something missing:** nothing can be installed (no network). Without ffmpeg, say so and offer the browser route from `p5js`: an HTML canvas animation the user records in their browser.

## Creative Standard
- **Concept first:** mood, what changes over time, color world, character texture (dense data, sparse stars, blocks, dots), the arc across scenes.
- **Never flat:** dark tinted background instead of pure black, layered motion, intentional color.
- **Vary per scene:** field, ramp, hue and gamma change each section, with a shared color temperature.
- **Invent one thing per project:** a custom ramp, a new field function, a palette, a transition.

## Modes
| Mode | Input | Flags |
|---|---|---|
| Generative | none | default; edit `SCENES` |
| Video to ASCII | a video file | `--video clip.mp4` (`--color source` keeps footage colors, `palette` tints) |
| Audio-reactive | an audio file | `--audio song.mp3` (bass/mid/high/rms envelopes drive the scenes; audio is muxed in) |
| Hybrid | both | `--video clip.mp4 --audio song.mp3` |

Media can be anywhere the user points in host mode; in workspace mode it must be copied into the workspace.

## Procedure
1. Check prerequisites; locate the source media.
2. Write the plan in a few lines: sections with timestamps, each with a field, ramp, hue and gamma.
3. Load and write `ascii_render.py`, then customize it for the plan.
4. Test stills at key timestamps: `python3 ascii_render.py --still 3`, `--still 12`. Each prints mean brightness; aim above 8 (of 255). If lower, reduce gamma or raise the value floor in the color mapping.
5. Draft 3 seconds, then render: `python3 ascii_render.py --seconds 30 --out out.mp4` (plus `--video`/`--audio`). Expect about 20-60 ms per frame at 1280x720; pass a larger `timeout_ms` to `bash` for long renders.
6. Optional GIF: `ffmpeg -y -i out.mp4 -vf "fps=15,scale=640:-1:flags=lanczos,split[a][b];[a]palettegen[p];[b][p]paletteuse" out.gif`.
7. Report the output path, duration (`ffprobe -v error -show_entries format=duration -of csv=p=0 out.mp4`), the stills and their brightness, and what to tweak.

## How the Renderer Works
Per frame: input frame or field function → per-cell value and hue → percentile tonemap → character from the ramp → cached colored glyph rows → raw RGB piped to ffmpeg (stderr to `<out>.ffmpeg.log`, padded to even dimensions for x264).

## Customizing
- **Scene functions** take `x, y` in about -1..1 (y scaled by aspect), time `t`, and audio features `f` (`bass`, `mid`, `high`, `rms`, 0..1) and return `(value, hue)`. Building blocks: sums of sines (plasma), polar coordinates (tunnels, spirals, kaleidoscopes with `a % (2π/n)`), distance fields (rings, rounded boxes), hash-based value noise (clouds; fire with an upward scroll), cellular automata or particles kept at module level.
- **Ramps** run dark to bright: `" .:-=+*#%@"`, `" ░▒▓█"`, `" ·•●"`, `" 01"`, box drawing `" ─│┼╋"`, scripts the font covers. Missing glyphs are dropped, falling back to the classic ramp.
- **Color:** hue from the field, a slow drift, or a fixed palette; keep `quant()` so the glyph cache stays small.
- **Audio mapping:** bass to pulses, rms to brightness, high to sparkle density, a bass jump as a beat trigger.
- **Text overlays:** parse an `.srt` with `re` and stamp characters into the cell grid after the ramp lookup.
- **Transitions:** each scene fades in over half a second; crossfade by computing two scenes and mixing values.
- **Size:** `--size 1920x1080 --font-size 20` for full HD; `--size 1080x1920` portrait. Smaller font sizes mean more cells and slower frames.

## Pitfalls
- **Dark output:** use tonemap and gamma, not brightness multipliers that clip highlights.
- **ffmpeg failures** surface in `<out>.ffmpeg.log`; read it first.
- **Missing glyphs** render blank; watch the "dropped" warning and pick another font.
- **Concatenating clips** with `ffmpeg -f concat` requires identical size, fps and codec.
- **State reset inside the frame loop** keeps particles and automata from evolving; keep them at module level.
- **The same look for every section** is the fastest way to bore the viewer.

## Creative Divergence (only when asked for something unusual)
- **Forced connection:** borrow structure from an unrelated domain (erosion as gradual reveal, weaving as interlocking rows) and express it as a field or ramp.
- **Blend two spaces:** ocean waves plus sheet music (crests as high notes, foam as staccato characters).
- **Oblique prompt:** draw one ("emphasize the flaws", "only a part, not the whole", "reverse") and let it change one decision before coding.
