# Exporting p5.js Sketches

## In the user's browser (any mode)
- **PNG:** `saveCanvas()` (key `s` in the skeleton). High resolution: temporarily `createCanvas(3840, 2160)` with `noLoop()`.
- **GIF:** `saveGif(name, seconds)` (key `g`). Keep it short and small; GIFs get large.
- **Frame sequence:** `saveFrames('frame', 'png', seconds, fps)` downloads numbered PNGs. For exact timing use `noLoop()` and advance with `redraw()`, or CCapture.js.
- **WebM video without libraries:**
  ```js
  function record(seconds = 10, fps = 30) {
    const rec = new MediaRecorder(document.querySelector('canvas').captureStream(fps), { mimeType: 'video/webm' });
    const chunks = []; rec.ondataavailable = e => chunks.push(e.data);
    rec.onstop = () => { const a = document.createElement('a'); a.href = URL.createObjectURL(new Blob(chunks, { type: 'video/webm' })); a.download = 'sketch.webm'; a.click(); };
    rec.start(); setTimeout(() => rec.stop(), seconds * 1000);
  }
  ```
- **SVG:** p5.js-svg add-on with `createCanvas(w, h, SVG)` and `save('out.svg')` (1.x only).

## Converting downloads with ffmpeg
If the downloads are reachable (any path in host mode, the workspace in workspace mode) and `ffmpeg` is installed:
```bash
ffmpeg -y -framerate 30 -i frame-%05d.png -c:v libx264 -pix_fmt yuv420p -crf 18 sketch.mp4
ffmpeg -y -i sketch.webm -c:v libx264 -pix_fmt yuv420p sketch.mp4
ffmpeg -y -i sketch.mp4 -vf "fps=15,scale=640:-1:flags=lanczos,split[a][b];[a]palettegen[p];[b][p]paletteuse" sketch.gif
```
Check the frame file pattern first with `ls`; `saveFrames` numbering varies.

For fxhash-style platforms, replace `random()` with the platform's PRNG (`$fx.rand`) and seed noise from its hash.

## Headless capture (host mode)
`scripts/capture.mjs` (run in place as `node SKILL_DIR/scripts/capture.mjs`, SKILL_DIR being the skill folder that `skill_view name=p5js` prints) drives a locally installed Chrome or Chromium over the DevTools protocol; it needs Node 22+ and no npm packages. With the skill templates, frames are exact: the script opens the page with `?capture=1`, the template switches to `noLoop()` and sets `window._p5Ready`, and the script calls `redraw()` once per frame and saves the canvas.

```bash
node SKILL_DIR/scripts/capture.mjs sketch.html --frames 1 --width 3840 --height 2160 --out still     # high-res PNG
node SKILL_DIR/scripts/capture.mjs sketch.html --frames 300 --fps 30 --out frames --mp4 sketch.mp4  # 10 s video
```
For a sketch not built from the templates, add to `setup()`: `if (new URLSearchParams(location.search).has('capture')) { noLoop(); window._p5Ready = true; }`. Without it the script samples the running sketch at the given fps (not frame-exact). Canvas size comes from the sketch; `--width/--height` set the window, which matters for `windowWidth`-based sketches. Page errors and console errors/warnings are printed. If no browser is installed, Puppeteer (`npm i puppeteer`, which downloads its own Chromium) is the alternative; ask before installing.

Multi-scene videos: one HTML per scene, capture each, then `ffmpeg -f concat` (identical size, fps and codec).
