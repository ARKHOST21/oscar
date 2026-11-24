//! Page scripts run through `Runtime.evaluate`. Each starts with an
//! `/*oscar:<name>*/` marker so it is recognisable in DevTools (and in the
//! fake CDP server used by the tests). They read and tag the DOM; none of
//! them alters how the page sees the browser.

use serde_json::Value;

/// Shared helpers: shadow-DOM-aware lookup, accessible name, role.
const HELPERS: &str = r#"
const clip = (s, n) => { s = String(s ?? '').replace(/\s+/g, ' ').trim(); return s.length > n ? s.slice(0, n - 1) + '…' : s; };
const deepQuery = (root, sel) => {
  const hit = root.querySelector(sel);
  if (hit) return hit;
  for (const host of root.querySelectorAll('*')) {
    if (host.shadowRoot) { const f = deepQuery(host.shadowRoot, sel); if (f) return f; }
  }
  return null;
};
const findTarget = (A) => A.ref != null
  ? deepQuery(document, '[data-oscar-ref="' + Number(A.ref) + '"]')
  : deepQuery(document, A.selector);
const roleOf = (e) => {
  const r = e.getAttribute('role'); if (r) return r;
  const t = e.tagName.toLowerCase();
  if (t === 'a') return 'link';
  if (t === 'button' || t === 'summary') return 'button';
  if (t === 'select') return 'combobox';
  if (t === 'textarea') return 'textbox';
  if (t === 'input') {
    const ty = (e.getAttribute('type') || 'text').toLowerCase();
    if (['submit', 'button', 'reset', 'image'].includes(ty)) return 'button';
    if (ty === 'checkbox' || ty === 'radio') return ty;
    if (ty === 'search') return 'searchbox';
    if (ty === 'range') return 'slider';
    if (ty === 'file') return 'file';
    return 'textbox';
  }
  if (e.isContentEditable) return 'textbox';
  return 'clickable';
};
const nameOf = (e) => {
  const t = e.tagName.toLowerCase();
  let n = e.getAttribute('aria-label');
  if (!n) {
    const ids = e.getAttribute('aria-labelledby');
    if (ids) n = ids.split(/\s+/).map(id => { const l = document.getElementById(id); return l ? l.innerText : ''; }).join(' ');
  }
  if (!n && e.labels && e.labels.length) n = Array.from(e.labels).map(l => l.innerText).join(' ');
  const ty = (e.getAttribute('type') || '').toLowerCase();
  if (!n && t === 'input' && ['submit', 'button', 'reset'].includes(ty)) n = e.value;
  if (!n && t === 'input' && ty === 'image') n = e.alt;
  if (!n && (t === 'input' || t === 'textarea')) n = e.placeholder;
  if (!n && !['input', 'textarea', 'select'].includes(t)) n = e.innerText;
  if (!n) { const img = e.querySelector && e.querySelector('img[alt]'); if (img) n = img.alt; }
  if (!n) n = e.title || e.getAttribute('name') || '';
  return clip(n, 80);
};
const describe = (e) => { const n = nameOf(e); const r = roleOf(e); return r + (n ? ' "' + n + '"' : (r === 'clickable' ? ' <' + e.tagName.toLowerCase() + '>' : '')); };
"#;

fn build(marker: &str, args: &Value, body: &str) -> String {
    format!(
        "/*oscar:{marker}*/(() => {{\nconst A = {args};\n{HELPERS}\n{body}\n}})()",
        args = args
    )
}

/// `{url, title, readyState}`.
pub(crate) fn state() -> String {
    "/*oscar:state*/({url: location.href, title: document.title, readyState: document.readyState})"
        .to_string()
}

/// Tag visible interactive elements with `data-oscar-ref` and describe them.
pub(crate) fn snapshot(max_items: usize, text_chars: usize) -> String {
    let args = serde_json::json!({"max": max_items, "text": text_chars});
    build(
        "snapshot",
        &args,
        r#"
const SEL = 'a[href],button,input,select,textarea,summary,[role=button],[role=link],[role=checkbox],[role=radio],[role=switch],[role=tab],[role=menuitem],[role=option],[role=textbox],[role=searchbox],[role=combobox],[contenteditable],[onclick]';
const found = [];
const seen = new Set();
const walk = (root) => {
  root.querySelectorAll('[data-oscar-ref]').forEach(e => e.removeAttribute('data-oscar-ref'));
  root.querySelectorAll(SEL).forEach(e => { if (!seen.has(e)) { seen.add(e); found.push(e); } });
  root.querySelectorAll('*').forEach(e => { if (e.shadowRoot) walk(e.shadowRoot); });
};
walk(document);
const rects = new Map();
const visible = (e) => {
  if (e.tagName.toLowerCase() === 'input' && (e.getAttribute('type') || '').toLowerCase() === 'hidden') return false;
  if (e.getAttribute('contenteditable') === 'false') return false;
  if (e.checkVisibility && !e.checkVisibility({visibilityProperty: true})) return false;
  const r = e.getBoundingClientRect();
  if (r.width < 1 || r.height < 1) return false;
  const s = getComputedStyle(e);
  if (s.visibility === 'hidden' || s.visibility === 'collapse' || s.display === 'none') return false;
  rects.set(e, r);
  return true;
};
const vis = found.filter(visible);
const inView = (e) => { const r = rects.get(e); return r.bottom > 0 && r.right > 0 && r.top < innerHeight && r.left < innerWidth; };
let chosen = vis.filter(inView).slice(0, A.max);
if (chosen.length < A.max) chosen = chosen.concat(vis.filter(e => !inView(e)).slice(0, A.max - chosen.length));
const order = new Map(vis.map((e, i) => [e, i]));
chosen.sort((a, b) => order.get(a) - order.get(b));
const items = chosen.map((e, i) => {
  const ref = i + 1;
  e.setAttribute('data-oscar-ref', String(ref));
  const t = e.tagName.toLowerCase();
  const role = roleOf(e);
  const it = {ref, role, name: nameOf(e), tag: t};
  if (t === 'a' && e.href) it.href = clip(e.href, 150);
  if ((t === 'input' || t === 'textarea') && !['checkbox', 'radio', 'submit', 'button', 'reset', 'image', 'file'].includes((e.getAttribute('type') || '').toLowerCase())) {
    // Passwords and payment card fields never show their value.
    const ac = (e.getAttribute('autocomplete') || '').toLowerCase();
    const named = [e.name, e.id, e.getAttribute('aria-label'), e.placeholder].filter(Boolean).join(' ').toLowerCase();
    const card = /cc-number|cc-csc/.test(ac) || /card.?num|cc.?num|cvc|cvv|csc|security.?code/.test(named);
    if (e.value) it.value = (e.type === 'password' || card) ? '<hidden>' : clip(e.value, 60);
    if (e.placeholder && e.placeholder !== it.name) it.placeholder = clip(e.placeholder, 60);
  }
  if (t === 'select' && e.selectedOptions && e.selectedOptions.length) it.value = clip(e.selectedOptions[0].text, 60);
  if (role === 'checkbox' || role === 'radio' || role === 'switch') {
    it.checked = (t === 'input') ? !!e.checked : e.getAttribute('aria-checked') === 'true';
  }
  if (e.disabled || e.getAttribute('aria-disabled') === 'true') it.disabled = true;
  if (!inView(e)) it.offscreen = true;
  return it;
});
const body = document.body ? document.body.innerText : '';
return {
  url: location.href,
  title: document.title,
  text: clip(body, A.text),
  total: vis.length,
  items,
  scroll: {y: Math.round(scrollY), height: document.documentElement.scrollHeight, viewport: innerHeight}
};
"#,
    )
}

/// Find the element (ref or selector), scroll it to the centre, return its
/// centre point and whether something else covers that point.
pub(crate) fn locate(args: &Value) -> String {
    build(
        "locate",
        args,
        r#"
let el;
try { el = findTarget(A); } catch (err) { return {error: 'invalid selector: ' + err.message}; }
if (!el) return {found: false};
el.scrollIntoView({block: 'center', inline: 'center', behavior: 'instant'});
const r = el.getBoundingClientRect();
const x = r.left + r.width / 2, y = r.top + r.height / 2;
const out = {found: true, x, y, w: r.width, h: r.height, desc: describe(el)};
if (r.width >= 1 && r.height >= 1) {
  const top = document.elementFromPoint(x, y);
  if (top && top !== el && !el.contains(top) && !top.contains(el)) out.covered_by = describe(top);
}
if (el.disabled) out.disabled = true;
return out;
"#,
    )
}

/// What is at a viewport point.
pub(crate) fn point(x: f64, y: f64) -> String {
    let args = serde_json::json!({"x": x, "y": y});
    build(
        "point",
        &args,
        r#"
const el = document.elementFromPoint(A.x, A.y);
return {found: !!el, desc: el ? describe(el) : null, w: innerWidth, h: innerHeight};
"#,
    )
}

/// Focus and clear the field. `<select>` is set here directly (matching an
/// option's value or text). Returns `{found, kind, desc}`.
pub(crate) fn fill_prepare(args: &Value) -> String {
    build(
        "fill",
        args,
        r#"
let el;
try { el = findTarget(A); } catch (err) { return {error: 'invalid selector: ' + err.message}; }
if (!el) return {found: false};
el.scrollIntoView({block: 'center', inline: 'center', behavior: 'instant'});
const t = el.tagName.toLowerCase();
const desc = describe(el);
if (el.disabled) return {found: true, kind: 'disabled', desc};
if (t === 'select') {
  const want = String(A.text);
  const opt = Array.from(el.options).find(o => o.value === want)
    || Array.from(el.options).find(o => o.text.trim() === want.trim())
    || Array.from(el.options).find(o => o.text.trim().toLowerCase().includes(want.trim().toLowerCase()));
  if (!opt) return {found: true, kind: 'select', ok: false, desc, options: Array.from(el.options).slice(0, 30).map(o => clip(o.text, 40))};
  el.focus();
  el.value = opt.value;
  el.dispatchEvent(new Event('input', {bubbles: true}));
  el.dispatchEvent(new Event('change', {bubbles: true}));
  return {found: true, kind: 'select', ok: true, desc, value: clip(opt.text, 60)};
}
if (t === 'input' || t === 'textarea') {
  const ty = (el.getAttribute('type') || 'text').toLowerCase();
  if (['checkbox', 'radio', 'submit', 'button', 'reset', 'image', 'file', 'range', 'color'].includes(ty)) {
    return {found: true, kind: 'unfillable', type: ty, desc};
  }
  el.focus();
  const proto = t === 'input' ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, 'value').set;
  setter.call(el, '');
  el.dispatchEvent(new Event('input', {bubbles: true}));
  return {found: true, kind: 'text', desc};
}
if (el.isContentEditable) {
  el.focus();
  const range = document.createRange();
  range.selectNodeContents(el);
  const sel = getSelection();
  sel.removeAllRanges();
  sel.addRange(range);
  return {found: true, kind: 'editable', desc};
}
return {found: true, kind: 'unfillable', type: t, desc};
"#,
    )
}

/// After `Input.insertText`: fire input/change and report the value.
pub(crate) fn fill_finish(args: &Value) -> String {
    build(
        "filled",
        args,
        r#"
let el;
try { el = findTarget(A); } catch (err) { el = null; }
el = el || document.activeElement;
if (!el) return {value: null};
el.dispatchEvent(new Event('input', {bubbles: true}));
el.dispatchEvent(new Event('change', {bubbles: true}));
const v = ('value' in el && el.tagName.toLowerCase() !== 'button') ? el.value : el.innerText;
return {value: el.type === 'password' ? null : String(v ?? ''), password: el.type === 'password'};
"#,
    )
}

/// `innerText` of the body or a selector, capped at `max + 1` chars.
pub(crate) fn text(selector: Option<&str>, max: usize) -> String {
    let args = serde_json::json!({"selector": selector, "max": max});
    build(
        "text",
        &args,
        r#"
let el;
try { el = A.selector == null ? document.body : deepQuery(document, A.selector); } catch (err) { return {error: 'invalid selector: ' + err.message}; }
if (!el) return {found: false};
const t = String(el.innerText ?? el.textContent ?? '');
return {found: true, text: t.slice(0, A.max + 1), length: t.length};
"#,
    )
}

/// Scroll the window, or the scrollable element under the viewport centre
/// when the window itself does not move.
pub(crate) fn scroll(delta: i64) -> String {
    let args = serde_json::json!({"d": delta});
    build(
        "scroll",
        &args,
        r#"
const before = scrollY;
window.scrollBy({top: A.d, left: 0, behavior: 'instant'});
let moved = scrollY - before;
let inner = null;
if (moved === 0) {
  let el = document.elementFromPoint(innerWidth / 2, innerHeight / 2);
  while (el && el !== document.body && el !== document.documentElement) {
    const s = getComputedStyle(el);
    if (/(auto|scroll|overlay)/.test(s.overflowY) && el.scrollHeight > el.clientHeight) {
      const b = el.scrollTop;
      el.scrollBy({top: A.d, left: 0, behavior: 'instant'});
      moved = el.scrollTop - b;
      inner = describe(el);
      break;
    }
    el = el.parentElement;
  }
}
return {moved: Math.round(moved), y: Math.round(scrollY), height: document.documentElement.scrollHeight, viewport: innerHeight, inner};
"#,
    )
}
