#!/usr/bin/env python3
"""ASCII video renderer: python3 stdlib + ffmpeg. Glyphs via Pillow, ImageMagick or ffmpeg drawtext.

Usage: python3 ascii_render.py [--video clip.mp4] [--audio song.mp3] [--seconds 24] [--out ascii.mp4]
       python3 ascii_render.py --still 3      # one PNG at t=3s, prints mean brightness
Set FFMPEG=/path/to/ffmpeg to use an ffmpeg that is not on PATH.
"""
import argparse, array, colorsys, glob, math, os, shutil, subprocess, sys, tempfile

RAMPS = {  # dark -> bright; invent new ones per project
    "classic": " .:-=+*#%@", "dense": " .'`^\",:;Il!i><~+_-?][}{1)(|/tfjrxnuvczXYUJCLQ0OZmwqpdbkhao*#MW&8%B@$",
    "blocks": " ░▒▓█", "dots": " ·•●", "binary": " 01", "arrows": " ←↙↓↘→↗↑↖",
}
BG = (6, 6, 10)  # never pure black
FF = os.environ.get("FFMPEG", "ffmpeg")

def find_font(user=None):
    if user: return user
    for name in ("DejaVuSansMono.ttf", "NotoSansMono-Regular.ttf", "LiberationMono-Regular.ttf",
                 "FreeMono.ttf", "UbuntuMono-R.ttf"):  # these cover block and box glyphs
        hits = glob.glob("/usr/share/fonts/**/" + name, recursive=True)
        if hits: return hits[0]
    if shutil.which("fc-match"):
        f = subprocess.run(["fc-match", "-f", "%{file}", "monospace"], capture_output=True, text=True).stdout
        if f.endswith((".ttf", ".otf")) and os.path.exists(f): return f
    sys.exit("no monospace TTF found; pass --font path/to/font.ttf")

def glyph_masks(chars, font, size):
    """Return (cell_w, cell_h, {char: bytes coverage 0-255, row-major})."""
    cw, ch = max(4, round(size * 0.6)), max(8, round(size * 1.2))
    try:
        from PIL import Image, ImageDraw, ImageFont
        f = ImageFont.truetype(font, size); asc, desc = f.getmetrics()
        cw, ch = max(1, round(f.getlength("M"))), asc + desc
        out = {}
        for c in chars:
            im = Image.new("L", (cw, ch)); ImageDraw.Draw(im).text((0, 0), c, font=f, fill=255)
            out[c] = im.tobytes()
        return cw, ch, out
    except ImportError:
        pass
    im = shutil.which("magick") or shutil.which("convert")
    out = {}
    with tempfile.TemporaryDirectory(dir=".") as tmp:
        for c in chars:
            if im:
                txt = c.replace("\\", "\\\\").replace("%", "%%")
                txt = "\\" + txt if txt.startswith("@") else txt
                cmd = [im, "-size", f"{cw}x{ch}", "xc:black", "-font", font, "-pointsize", str(size),
                       "-fill", "white", "-gravity", "center", "-annotate", "+0+0", txt, "-depth", "8", "gray:-"]
            else:
                p = os.path.join(tmp, "g.txt"); open(p, "w", encoding="utf-8").write(c)
                cmd = [FF, "-v", "error", "-f", "lavfi", "-i", f"color=c=black:s={cw}x{ch}", "-frames:v", "1",
                       "-vf", f"drawtext=fontfile={font}:textfile={p}:fontcolor=white:fontsize={size}"
                              ":x=(w-text_w)/2:y=(h-text_h)/2", "-f", "rawvideo", "-pix_fmt", "gray", "-"]
            data = subprocess.run(cmd, capture_output=True).stdout
            out[c] = data if len(data) == cw * ch else bytes(cw * ch)
    return cw, ch, out

class Renderer:
    def __init__(self, w, h, chars, font, size):
        self.cw, self.ch, masks = glyph_masks(chars, font, size)
        blank = [c for c in chars if c != " " and not any(masks[c])]
        if blank: print("font lacks glyphs, dropped:", "".join(blank), file=sys.stderr)
        self.chars = [c for c in chars if c not in blank] or [" ", "#"]
        self.masks = [masks[c] for c in self.chars]
        self.cols, self.rows = w // self.cw, h // self.ch
        self.w, self.h = self.cols * self.cw, self.rows * self.ch
        self.cache = {}

    def glyph(self, ci, rgb):  # list of per-row byte strings for one colored glyph, cached
        key = (ci, rgb)
        g = self.cache.get(key)
        if g is None:
            m, cw = self.masks[ci], self.cw
            lut = [bytes(int(b + (f - b) * a / 255) for b, f in zip(BG, rgb)) for a in range(256)]
            g = [b"".join(lut[a] for a in m[r * cw:(r + 1) * cw]) for r in range(self.ch)]
            if len(self.cache) > 200000: self.cache.clear()
            self.cache[key] = g
        return g

    def frame(self, cells):  # cells: rows x cols list of (char_index, (r,g,b)); returns rgb24 bytes
        out = []
        for row in cells:
            gs = [self.glyph(ci, rgb) for ci, rgb in row]
            out.extend(b"".join([g[r] for g in gs]) for r in range(self.ch))
        return b"".join(out)

def tonemap(vals, gamma=0.75):  # percentile normalization instead of brightness multipliers
    s = sorted(vals[::3]); lo, hi = s[len(s) // 100], s[int(len(s) * 0.995) - 1]
    if hi - lo < 1e-3: hi = lo + 1e-3
    return [min(1.0, max(0.0, (v - lo) / (hi - lo))) ** gamma for v in vals]

def quant(h, s, v, steps=32):  # quantize so the glyph cache stays small
    h, v = round(h % 1 * steps) / steps, round(v * steps) / steps
    return tuple(int(c * 255) for c in colorsys.hsv_to_rgb(h, s, v))

# ---- scenes: f(x, y, t, feat) -> (value, hue), x/y in -1..1 (y scaled by aspect) ----
def plasma(x, y, t, f):
    v = math.sin(x * 3 + t) + math.sin(y * 4 - t * 1.3) + math.sin((x + y) * 2.5 + t * 0.7) + math.sin(math.hypot(x, y) * 6 - t * 2)
    return v / 8 + 0.5, 0.55 + v * 0.05 + f["bass"] * 0.1
def tunnel(x, y, t, f):
    r, a = math.hypot(x, y) + 1e-3, math.atan2(y, x)
    v = 0.5 + 0.5 * math.sin(1.0 / r * 3 - t * 3) * math.cos(a * 6 + t)
    return v * min(1, r * 1.5) * (0.6 + 0.8 * f["rms"]), 0.85 + r * 0.2
def rings(x, y, t, f):
    d = math.hypot(x, y)
    return 0.5 + 0.5 * math.sin(d * 18 - t * 4 - f["bass"] * 6), 0.08 + d * 0.15

SCENES = [  # (start seconds, scene, ramp, saturation, gamma)
    (0.0, plasma, "classic", 0.7, 0.75), (8.0, tunnel, "blocks", 0.85, 0.7), (16.0, rings, "dots", 0.6, 0.8)]

def band_envelopes(path, fps, n):
    sr, hop, env = 22050, 22050 / fps, {}
    for name, flt in (("bass", "lowpass=f=150"), ("mid", "bandpass=f=1000:width_type=o:w=2"), ("high", "highpass=f=4000"), ("rms", "anull")):
        pcm = subprocess.run([FF, "-v", "error", "-i", path, "-af", flt, "-ac", "1", "-ar", str(sr), "-f", "s16le", "-"],
                             capture_output=True).stdout
        a = array.array("h", pcm[: len(pcm) // 2 * 2]); vals, prev = [], 0.0
        for i in range(n):
            seg = a[int(i * hop): int((i + 1) * hop)]
            x = math.sqrt(sum(s * s for s in seg) / len(seg)) if seg else 0.0
            prev = x if x > prev else prev * 0.85 + x * 0.15  # fast attack, slow release
            vals.append(prev)
        ref = sorted(vals)[int(len(vals) * 0.95)] or 1.0
        env[name] = [min(1.0, v / ref) for v in vals]
    return env

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default="ascii.mp4"); ap.add_argument("--video"); ap.add_argument("--audio")
    ap.add_argument("--seconds", type=float, default=24); ap.add_argument("--fps", type=int, default=24)
    ap.add_argument("--size", default="1280x720"); ap.add_argument("--font"); ap.add_argument("--font-size", type=int, default=16)
    ap.add_argument("--ramp", default="classic"); ap.add_argument("--color", choices=["source", "palette"], default="source")
    ap.add_argument("--still", type=float, help="render one PNG at this time and exit")
    a = ap.parse_args()
    W, H = map(int, a.size.split("x")); font = find_font(a.font)
    allchars = sorted(set("".join(RAMPS.values())))
    R = Renderer(W, H, allchars, font, a.font_size)
    idx = {c: i for i, c in enumerate(R.chars)}
    ramp_ix = {k: [idx[c] for c in r if c in idx] for k, r in RAMPS.items()}
    ramp_ix = {k: v if len(v) >= 3 else ramp_ix["classic"] for k, v in ramp_ix.items()}  # font gaps
    n = int(a.seconds * a.fps); t0 = a.still if a.still is not None else 0.0
    feats = band_envelopes(a.audio, a.fps, n) if a.audio else None
    src = None
    if a.video:
        src = subprocess.Popen([FF, "-v", "error", "-ss", str(t0), "-i", a.video, "-vf", f"fps={a.fps},scale={R.cols}:{R.rows}",
                                "-f", "rawvideo", "-pix_fmt", "rgb24", "-"], stdout=subprocess.PIPE)
    enc = [FF, "-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", f"{R.w}x{R.h}", "-r", str(a.fps), "-i", "-"]
    pad = ["-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2:color=0x06060a"]  # x264 needs even sizes
    if a.still is not None:
        out = os.path.splitext(a.out)[0] + f"_{a.still:g}s.png"; enc += ["-frames:v", "1", out]; n = 1
    else:
        out = a.out
        if a.audio: enc += ["-i", a.audio, "-map", "0:v", "-map", "1:a", "-c:a", "aac", "-shortest"]
        enc += pad + ["-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf", "18", out]
    log = open(os.path.splitext(a.out)[0] + ".ffmpeg.log", "w")
    sink = subprocess.Popen(enc, stdin=subprocess.PIPE, stderr=log)  # stderr to a file: a full pipe deadlocks
    aspect = R.rows * R.ch / (R.cols * R.cw)
    coords = [((2 * c + 1) / R.cols - 1, ((2 * r + 1) / R.rows - 1) * aspect) for r in range(R.rows) for c in range(R.cols)]
    for i in range(n):
        t = t0 + i / a.fps
        fi = min(int(t * a.fps), n - 1) if feats else 0
        f = {k: v[fi] for k, v in feats.items()} if feats else {"bass": 0.0, "mid": 0.0, "high": 0.0, "rms": 0.5}
        if src:
            raw = src.stdout.read(R.cols * R.rows * 3)
            if len(raw) < R.cols * R.rows * 3: break
            px = [raw[j:j + 3] for j in range(0, len(raw), 3)]
            vals = tonemap([(0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2]) / 255 for p in px], 0.8)
            ramp, colors = ramp_ix[a.ramp], []
            for p, v in zip(px, vals):
                h, s, _ = colorsys.rgb_to_hsv(*(c / 255 for c in p))
                colors.append(quant(h, min(1, s * 1.3), v) if a.color == "source" else quant(0.5, 0.6, v))
        else:
            start, scene, rname, sat, gamma = [s for s in SCENES if s[0] <= t][-1]
            vh = [scene(x, y, t, f) for x, y in coords]
            fade = min(1.0, (t - start) / 0.5) if start > 0 else 1.0  # half-second fade-in per scene
            vals = [v * fade for v in tonemap([v for v, _ in vh], gamma)]; ramp = ramp_ix[rname]
            colors = [quant(h, sat, 0.25 + 0.75 * v) for (_, h), v in zip(vh, vals)]
        k = len(ramp) - 1
        cells = [ramp[min(k, int(v * k + 0.5))] for v in vals]
        grid = [list(zip(cells[r * R.cols:(r + 1) * R.cols], colors[r * R.cols:(r + 1) * R.cols])) for r in range(R.rows)]
        buf = R.frame(grid)
        if i == 0 or a.still is not None:
            print(f"frame {i}: mean brightness {sum(buf[::97]) / len(buf[::97]):.1f} (aim > 8)", file=sys.stderr)
        try:
            sink.stdin.write(buf)
        except BrokenPipeError:
            break  # encoder died; the log says why
        if i % (a.fps * 2) == 0: print(f"{i}/{n} frames", file=sys.stderr)
    try:
        sink.stdin.close()
    except BrokenPipeError:
        pass
    sink.wait(); log.close()
    if src: src.kill()
    print("wrote", out, "" if sink.returncode == 0 else "(ffmpeg failed, see .ffmpeg.log)")

if __name__ == "__main__":
    main()
