# p5.js Techniques, Performance and WebGL

## Techniques
- **Seeded randomness always:** `randomSeed(s)` and `noiseSeed(s)` in setup; use p5 `random()` for anything visible. Same seed, same image.
- **HSB color:** `colorMode(HSB, 360, 100, 100, 100)` makes harmonies easy (rotate hue, scale saturation/brightness). Define a palette of 3-7 colors and derive variations; never scatter raw RGB literals. `lerpColor()` for gradients; `blendMode(ADD | SCREEN | MULTIPLY | DIFFERENCE)` for glow and ink effects.
- **Noise vocabulary:** fbm (above); domain warping (feed noise into noise coordinates) for organic flow; curl-like fields from noise angle; time as the third noise dimension for smooth animation.
- **Layers:** `createGraphics()` buffers for background, persistent trails (fade with a translucent rect) and a cleared foreground, composited with `image()`.
- **Particles:** classes with `update()`/`show()`; forces (attraction, separation, flow field); spawn and recycle rather than allocate every frame.
- **Shapes:** `beginShape()`/`curveVertex()`/`bezierVertex()` for organic forms; `p5.Vector` for physics; polar coordinates for radial pieces.
- **Typography:** `textToPoints()` (1.x, with a loaded font) turns letters into particle targets; `textWidth()` for layout.
- **Motion:** easing (`1 - pow(1 - t, 3)`), `lerp()` toward targets, springs (velocity += (target - pos) * k; velocity *= damping), `millis()`-based timing for frame-rate independence.
- **Composition:** rule of thirds, radial symmetry, grids with controlled variation, deliberate negative space.

## Performance
- `p5.disableFriendlyErrors = true` and `pixelDensity(1)` for heavy sketches.
- In hot loops prefer `Math.sin`, `Math.sqrt` and squared distances over p5 wrappers and `dist()`.
- Thousands of points: one `beginShape(POINTS)` instead of thousands of `ellipse()` calls; tens of thousands: write into `pixels[]` with `loadPixels()`/`updatePixels()`.
- No `console.log()` or DOM work inside `draw()`.
- Targets: 60 fps interactive, 30 fps for ambient animation, 5-10k shapes in P2D, 50k+ points via the pixel buffer, HTML under about 100 KB.

## WebGL Notes
- `createCanvas(w, h, WEBGL)`: origin is the center; `translate(-width/2, -height/2)` restores top-left coordinates.
- Wrap every transform in `push()`/`pop()`.
- Call `texture()` before drawing the shape it applies to.
- Shaders: `createShader(vertSrc, fragSrc)` with GLSL in template strings; for post effects in 1.x, `createFilterShader(fragSrc)` and `filter(shader)`. Declare `precision mediump float;` and test uniforms one at a time.
- `orbitControl()` gives quick camera interaction; set lights explicitly (`ambientLight`, `directionalLight`, `pointLight`).
