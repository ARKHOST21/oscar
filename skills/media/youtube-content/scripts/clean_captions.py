#!/usr/bin/env python3
"""Turn a .vtt or .srt caption file into "[hh:mm:ss] text" lines, dropping repeats.

Usage: python3 clean_captions.py captions.vtt > transcript.txt
"""
import html, re, sys
text = open(sys.argv[1], encoding="utf-8-sig").read().replace("\r", "")
last, out = [], []
for block in re.split(r"\n\s*\n", text):
    lines = block.strip().split("\n")
    stamp = next((i for i, l in enumerate(lines) if "-->" in l), None)
    if stamp is None:
        continue
    h, m, s = re.match(r"(?:(\d+):)?(\d+):(\d+)", lines[stamp].strip()).groups()
    t = int(h or 0) * 3600 + int(m) * 60 + int(s)
    for line in lines[stamp + 1:]:
        line = html.unescape(re.sub(r"<[^>]+>", "", line)).strip()
        if line and line not in last:
            out.append(f"[{t // 3600:02d}:{t % 3600 // 60:02d}:{t % 60:02d}] {line}")
    last = [html.unescape(re.sub(r"<[^>]+>", "", l)).strip() for l in lines[stamp + 1:]]
print("\n".join(out))
