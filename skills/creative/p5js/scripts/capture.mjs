#!/usr/bin/env node
// Frame capture for p5.js sketches using a locally installed Chrome or Chromium.
// No npm packages: speaks the DevTools protocol over Node's built-in WebSocket (Node 22+).
//
// Usage:
//   node capture.mjs sketch.html [--frames 300] [--fps 30] [--out frames] [--width 1920 --height 1080]
//                    [--mp4 out.mp4] [--chrome /path/to/browser] [--timeout 30]
//
// Frame-exact mode: the sketch calls noLoop() in setup() and sets window._p5Ready = true (the skill templates
// do this when the URL has ?capture=1, which this script adds);
// each frame is then produced by calling redraw() and reading the canvas.
// Otherwise the canvas is sampled every 1000/fps ms while the sketch runs (not frame-exact).
// Page errors and console.error output are printed to stderr.
import { spawn, execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, mkdirSync, writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const args = process.argv.slice(2);
const opt = (k, d) => { const i = args.indexOf('--' + k); return i >= 0 ? args[i + 1] : d; };
const page = args[0];
if (!page || page.startsWith('--')) { console.error('usage: node capture.mjs sketch.html [--frames N] ...'); process.exit(2); }
if (typeof WebSocket === 'undefined') { console.error('needs Node 22 or newer (global WebSocket)'); process.exit(2); }
const W = +opt('width', 1920), H = +opt('height', 1080), FRAMES = +opt('frames', 1), FPS = +opt('fps', 30);
const OUT = opt('out', 'frames'), MP4 = opt('mp4'), TIMEOUT = +opt('timeout', 30) * 1000;
const sleep = ms => new Promise(r => setTimeout(r, ms));

function findChrome() {
  const given = opt('chrome', process.env.CHROME);
  if (given) return given;
  for (const n of ['chromium', 'chromium-browser', 'google-chrome', 'google-chrome-stable', 'chrome']) {
    try { return execFileSync('sh', ['-c', `command -v ${n}`]).toString().trim(); } catch {}
  }
  const mac = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
  if (existsSync(mac)) return mac;
  throw new Error('no Chrome/Chromium found; pass --chrome /path/to/browser');
}

const profile = mkdtempSync(join(tmpdir(), 'p5-capture-'));
const flags = ['--headless=new', '--remote-debugging-port=0', `--user-data-dir=${profile}`, '--no-first-run',
  '--no-default-browser-check', '--hide-scrollbars', '--mute-audio', '--use-angle=swiftshader',
  '--enable-unsafe-swiftshader', `--window-size=${W},${H}`, 'about:blank'];
if (process.getuid?.() === 0) flags.push('--no-sandbox');
const chrome = spawn(findChrome(), flags, { stdio: ['ignore', 'ignore', 'pipe'] });
const cleanup = () => { try { chrome.kill('SIGKILL'); } catch {} rmSync(profile, { recursive: true, force: true }); };
process.on('exit', cleanup);

const wsUrl = await new Promise((res, rej) => {
  let buf = '';
  const t = setTimeout(() => rej(new Error('browser did not start: ' + buf.slice(-400))), TIMEOUT);
  chrome.stderr.on('data', d => {
    buf += d; const m = buf.match(/DevTools listening on (ws:\/\/\S+)/);
    if (m) { clearTimeout(t); res(m[1]); }
  });
  chrome.on('exit', c => rej(new Error('browser exited with ' + c + ': ' + buf.slice(-400))));
});

const ws = new WebSocket(wsUrl);
let seq = 0; const pending = new Map(); const listeners = [];
ws.onmessage = e => {
  const m = JSON.parse(e.data);
  if (m.id && pending.has(m.id)) {
    const p = pending.get(m.id); pending.delete(m.id);
    m.error ? p.rej(new Error(m.error.message)) : p.res(m.result);
  } else listeners.forEach(f => f(m));
};
await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });
const send = (method, params = {}, sessionId) => new Promise((res, rej) => {
  const id = ++seq; pending.set(id, { res, rej }); ws.send(JSON.stringify({ id, method, params, sessionId }));
});

const { targetId } = await send('Target.createTarget', { url: 'about:blank' });
const { sessionId } = await send('Target.attachToTarget', { targetId, flatten: true });
const s = (m, p) => send(m, p, sessionId);
listeners.push(m => {
  if (m.sessionId !== sessionId) return;
  if (m.method === 'Runtime.exceptionThrown') {
    const d = m.params.exceptionDetails; console.error('page error:', d.exception?.description || d.text);
  }
  if (m.method === 'Runtime.consoleAPICalled' && ['error', 'warning'].includes(m.params.type))
    console.error('console.' + m.params.type + ':', m.params.args.map(a => a.value ?? a.description).join(' '));
});
await s('Runtime.enable');
await s('Page.enable');
await s('Emulation.setDeviceMetricsOverride', { width: W, height: H, deviceScaleFactor: 1, mobile: false });
const loaded = new Promise(r => listeners.push(m => m.sessionId === sessionId && m.method === 'Page.loadEventFired' && r()));
await s('Page.navigate', { url: pathToFileURL(resolve(page)).href + '?capture=1' });  // templates switch to noLoop()
await loaded;

const evaluate = async expression => {
  const r = await s('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
  return r.result.value;
};

const start = Date.now(); let state = 'none';
while (Date.now() - start < TIMEOUT) {
  state = await evaluate(`window._p5Ready === true ? 'ready' : (document.querySelector('canvas') ? 'canvas' : 'none')`);
  if (state === 'ready') break;
  if (state === 'canvas' && Date.now() - start > 2000) break;  // give setup() a moment to set _p5Ready
  await sleep(100);
}
if (state === 'none') { console.error('no <canvas> appeared within the timeout; check the page errors above'); process.exit(1); }
const exact = state === 'ready';
console.error(exact ? 'frame-exact mode (noLoop + _p5Ready)' : 'sampling mode (sketch runs freely; set window._p5Ready for exact frames)');

mkdirSync(OUT, { recursive: true });
const grab = exact
  ? `(() => { redraw(); return document.querySelector('canvas').toDataURL('image/png'); })()`
  : `document.querySelector('canvas').toDataURL('image/png')`;
for (let i = 1; i <= FRAMES; i++) {
  if (!exact) await sleep(1000 / FPS);
  const url = await evaluate(grab);
  writeFileSync(join(OUT, `frame-${String(i).padStart(5, '0')}.png`), Buffer.from(url.split(',')[1], 'base64'));
  if (i % 50 === 0 || i === FRAMES) console.error(`${i}/${FRAMES} frames`);
}
ws.close();

if (MP4) {
  const ff = process.env.FFMPEG || 'ffmpeg';
  execFileSync(ff, ['-y', '-v', 'error', '-framerate', String(FPS), '-i', join(OUT, 'frame-%05d.png'),
    '-vf', 'pad=ceil(iw/2)*2:ceil(ih/2)*2', '-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-crf', '18', MP4], { stdio: 'inherit' });
  console.error('wrote ' + MP4);
}
console.error(`wrote ${FRAMES} frame(s) to ${OUT}/`);
process.exit(0);
