# Browser Recipes for QA

Expressions for the `browser` tool's `js` action (one expression per call;
promises are awaited and the result comes back as JSON) and its `cdp`
action. They read the page; none of them changes the app's data.

## Error hook (register before the first `open`)

`cdp`, method `Page.addScriptToEvaluateOnNewDocument`, params
`{"source": "<the script below as one JSON string>"}`. It runs before the
page's own scripts on every document the session loads.

```js
window.__qa=[];const _q=(k,m)=>__qa.push(k+': '+String(m).slice(0,300));const _e=console.error,_w=console.warn;console.error=(...a)=>{_q('console.error',a.map(String).join(' '));_e(...a)};console.warn=(...a)=>{_q('console.warn',a.map(String).join(' '));_w(...a)};addEventListener('error',e=>_q(e.message?'uncaught':'failed load',e.message||(e.target&&(e.target.src||e.target.href))),true);addEventListener('unhandledrejection',e=>_q('rejection',(e.reason&&e.reason.stack)||e.reason));
```

- Read: `js` `window.__qa`.
- Clear before a step whose errors you want on their own: `js` `window.__qa.length = 0`.
- A full page load starts a fresh list; client-side route changes keep adding to it.

## Network and timing

- Page status (spots a soft 404 that still renders):
  `performance.getEntriesByType('navigation')[0]?.responseStatus`
- Failed requests (Chromium fills `responseStatus` for most of them):
  `performance.getEntriesByType('resource').filter(r => r.responseStatus >= 400).map(r => [r.responseStatus, r.name])`
- Mixed content on an https page:
  `performance.getEntriesByType('resource').map(r => r.name).filter(n => n.startsWith('http:'))`
- Load time in milliseconds (over about 3000 is worth a finding):
  `(() => { const n = performance.getEntriesByType('navigation')[0]; return n && {domContentLoaded: Math.round(n.domContentLoadedEventEnd), load: Math.round(n.loadEventEnd)}; })()`
- Slowest resources:
  `performance.getEntriesByType('resource').sort((a, b) => b.duration - a.duration).slice(0, 5).map(r => [Math.round(r.duration), r.name])`

## Elements the snapshot does not list

`snapshot` covers visible links, buttons and fields. For custom widgets
(clickable `div`s, canvas controls), list candidates with their viewport
centres and `click` by `x` and `y`:

```js
[...document.querySelectorAll('[onclick],[role],[tabindex],summary,label')].filter(e => e.offsetParent).slice(0, 60).map(e => { const r = e.getBoundingClientRect(); return {tag: e.tagName, role: e.getAttribute('role'), text: (e.innerText || e.getAttribute('aria-label') || '').trim().slice(0, 50), x: Math.round(r.x + r.width / 2), y: Math.round(r.y + r.height / 2)}; })
```

A clickable element with no role and no `tabindex` cannot be reached by
keyboard: an accessibility finding.

## Keyboard focus

After each `press` `Tab`:

```js
(() => { const e = document.activeElement, s = getComputedStyle(e); return {tag: e.tagName, name: (e.getAttribute('aria-label') || e.innerText || e.value || e.name || '').trim().slice(0, 60), outline: s.outlineStyle + ' ' + s.outlineWidth, shadow: s.boxShadow}; })()
```

Focus that lands on `BODY`, jumps around the page, or has no outline and no
shadow (no visible indicator) is a finding. `press` `Escape` should close an
open dialog or menu.

## Accessibility probes

```js
({
  lang: document.documentElement.lang || null,
  imagesWithoutAlt: [...document.images].filter(i => !i.hasAttribute('alt')).map(i => i.src).slice(0, 10),
  unlabeledFields: [...document.querySelectorAll('input:not([type=hidden]),select,textarea')].filter(f => !f.labels?.length && !f.getAttribute('aria-label') && !f.getAttribute('aria-labelledby')).map(f => f.name || f.id || f.type).slice(0, 10),
  unnamedControls: [...document.querySelectorAll('a[href],button')].filter(b => !(b.innerText.trim() || b.getAttribute('aria-label') || b.title || b.querySelector('img[alt]:not([alt=""])'))).length,
  headings: [...document.querySelectorAll('h1,h2,h3,h4,h5,h6')].map(h => h.tagName).join(' '),
  duplicateIds: [...document.querySelectorAll('[id]')].map(e => e.id).filter((id, i, a) => a.indexOf(id) !== i).slice(0, 10)
})
```

No `lang`, more than one `H1`, or skipped heading levels are low-severity
findings; unlabeled fields and unnamed buttons are medium.

## Content and layout probes

- Leaked placeholders and template tokens:
  `(document.body.innerText.match(/lorem ipsum|\bundefined\b|\bNaN\b|\[object Object\]|\{\{|\}\}|\bTODO\b/gi) || []).slice(0, 10)`
- Broken images: `[...document.images].filter(i => i.complete && !i.naturalWidth).map(i => i.src)`
- Horizontal overflow: `document.documentElement.scrollWidth > innerWidth`
- Elements wider than the viewport:
  `[...document.querySelectorAll('body *')].filter(e => e.getBoundingClientRect().right > innerWidth + 1).slice(0, 5).map(e => e.tagName + (e.id ? '#' + e.id : '') + (e.classList.length ? '.' + [...e.classList].join('.') : ''))`

## Same-site link check

Checks up to 40 links of the current page with HEAD requests from inside
the page (it uses the page's cookies and the server sees the requests, so
keep it to one run per page type):

```js
Promise.all([...new Set([...document.links].map(a => a.href.split('#')[0]).filter(h => h.startsWith(location.origin) && !/log-?out|sign-?out|delete|remove|unsubscribe/i.test(h)))].slice(0, 40).map(h => fetch(h, {method: 'HEAD'}).then(r => [r.status, h]).catch(() => ['error', h]))).then(rs => rs.filter(([s]) => s === 'error' || s >= 400))
```

A `405` can mean the server refuses HEAD; `open` that URL before reporting
it. It skips URLs that look like logout or delete links; still, never run it
on a page whose plain links change data. Its requests show up in the
failed-request check afterwards, so run that check first.

## Dialogs, new tabs, uploads

- **JavaScript dialogs.** If a call times out right after a click, an
  `alert` or `confirm` may be open: `cdp` `Page.handleJavaScriptDialog`
  with `{"accept": false}` (cancel) or `{"accept": true}`. A destructive
  action with no confirmation step is a UX finding; one with a dialog is
  fine.
- **New tabs.** When a click opens a new tab, the tool follows it (the
  result says "Opened in a new tab"). The error hook belongs to the old tab:
  register it again, then `cdp` `Page.reload`, if you need errors from the
  new one.
- **File uploads.** `fill` cannot set a file input. Record upload flows as
  not tested unless the user wants them done by hand.

## Phone and tablet widths

`cdp` `Emulation.setDeviceMetricsOverride`, then `cdp` `Page.reload`:

| Device | params |
|---|---|
| Phone | `{"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": true}` |
| Tablet | `{"width": 820, "height": 1180, "deviceScaleFactor": 2, "mobile": true}` |

`Emulation.clearDeviceMetricsOverride` (no params) goes back to desktop. Name
the width in every finding found this way.
