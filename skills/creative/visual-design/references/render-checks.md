# Render Checks

Everything here prints errors, measures the page, or saves a screenshot.
Look at a screenshot when you can: the `browser` tool's `screenshot` comes
back as a picture for a model that sees images, and `vision_analyze` (when
offered) looks at a PNG saved from bash. Without either, the screenshot is
for the user, and a page is never reported as visually checked.

## Headless Chromium from bash (host mode)

If a Chromium-based browser is installed (`command -v chromium
chromium-browser google-chrome`), one command loads the page from disk,
prints console errors and uncaught exceptions, and saves a screenshot:

```bash
chromium --headless --disable-gpu --enable-logging=stderr --v=0 --virtual-time-budget=3000 \
  --window-size=1440,900 --screenshot="$PWD/shot.png" "file://$PWD/Landing Page.html" 2>&1 | grep -E 'CONSOLE|Uncaught'
```

No output from the grep means no console messages. Add `--no-sandbox` only
if the browser refuses to start as root. CDN assets load because host mode
has network. Change `--window-size` for other formats (1920,1080 for a deck,
390,844 for a phone). This run cannot click, type or measure anything.

## The `browser` tool (when it is available)

The optional `browser` tool drives a real Chromium step by step, so it adds
what the one-shot run cannot: interaction, layout measurements and phone
widths. It is registered only when a backend works (`oscar doctor` lists it);
if it is missing, use the bash run above. Every call asks for approval.

It opens only `http(s)` addresses, never `file:`, and refuses localhost and
private addresses unless the user has set `BROWSER_ALLOW_PRIVATE=true`. So
the page needs an address:
- a preview or published URL the user gives you; or
- host mode, with local addresses allowed: serve the folder, and stop the
  server when done.
  ```bash
  (nohup python3 -m http.server 8765 --bind 127.0.0.1 --directory "$PWD" >/tmp/serve.log 2>&1 & echo $! >/tmp/serve.pid)
  # browse http://127.0.0.1:8765/Landing%20Page.html (spaces as %20), then:
  kill "$(cat /tmp/serve.pid)"
  ```
- workspace mode: a server inside the sandbox is not reachable from the
  browser. Stay with the static checks unless the user gives a URL.

Steps, one tool call each:

1. Catch errors from the first load: before `open`, call `cdp` with method
   `Page.addScriptToEvaluateOnNewDocument` and params `{"source": HOOK}`,
   once per tab (again if a click opens a new tab):
   ```js
   window.__errs=[];addEventListener('error',e=>__errs.push('error: '+(e.message||(e.target&&(e.target.src||e.target.href)))),true);addEventListener('unhandledrejection',e=>__errs.push('rejection: '+e.reason));const _ce=console.error;console.error=(...a)=>{__errs.push(a.map(String).join(' '));_ce(...a)};
   ```
2. `open` the URL, then `js` `window.__errs` (expect `[]`; failed images,
   scripts and stylesheets show up here too).
3. `snapshot`: the buttons, links and fields you built are listed with
   sensible names (an unnamed button is also an accessibility finding).
4. Interact: `click` through the prototype's primary path, `press`
   `ArrowRight` through a deck, `fill` a form; after each step read the
   state with `js` or `snapshot`, and `window.__errs` again.
5. Measure with `js`:
   - horizontal overflow: `document.documentElement.scrollWidth > innerWidth`
   - broken images: `[...document.images].filter(i => !i.naturalWidth).map(i => i.src)`
   - fonts: `document.fonts.ready.then(() => [...document.fonts].filter(f => f.status === 'loaded').map(f => f.family))`
   - text cut off: `[...document.querySelectorAll('body *')].filter(e => e.scrollWidth > e.clientWidth + 1 && getComputedStyle(e).overflow !== 'visible').length`
   - SVG labels that overlap (diagrams, infographics):
     `(() => { const t = [...document.querySelectorAll('svg text')].map(e => [e.textContent.trim().slice(0, 30), e.getBoundingClientRect()]); const o = []; t.forEach(([n, a], i) => t.slice(i + 1).forEach(([m, b]) => { if (a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom) o.push([n, m]); })); return o; })()`
   - SVG labels outside their drawing:
     `[...document.querySelectorAll('svg text')].filter(e => { const r = e.getBoundingClientRect(), s = e.ownerSVGElement.getBoundingClientRect(); return r.left < s.left || r.right > s.right || r.top < s.top || r.bottom > s.bottom; }).map(e => e.textContent.trim().slice(0, 30))`
6. Phone width: `cdp` `Emulation.setDeviceMetricsOverride` with
   `{"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": true}`,
   then `cdp` `Page.reload`, and repeat steps 2 to 5.
   `Emulation.clearDeviceMetricsOverride` restores the desktop size.
7. `screenshot` with a workspace `path` (for example `shots/desktop.png`,
   `full_page: true`) and give the paths to the user.
8. `close` the browser, and stop the server if you started one.

## Workspace mode

Stop at the static checks: without network the page's remote fonts and
libraries cannot load, so a headless run inside the sandbox would report
false errors. Ask the user to open the file and say what they see.
