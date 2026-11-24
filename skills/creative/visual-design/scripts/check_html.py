"""Offline structure check for a standalone HTML file.

Usage: python3 check_html.py page.html
Reports unbalanced tags and, if node is installed, syntax errors in inline scripts.
Standard library only; works without network.
"""
import sys, subprocess, shutil
from html.parser import HTMLParser

SKIP = {"area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source",
        "track", "wbr", "p", "li", "td", "th", "tr", "option", "dt", "dd"}


class P(HTMLParser):
    def __init__(s):
        super().__init__(); s.stack = []; s.errs = []; s.js = []; s.injs = False

    def handle_starttag(s, t, a):
        s.injs = t == "script" and not dict(a).get("src")
        if s.injs: s.js.append("")
        if t not in SKIP: s.stack.append(t)

    def handle_endtag(s, t):
        s.injs = False
        if t in SKIP: return
        if t not in s.stack: s.errs.append("stray </%s>" % t); return
        while s.stack[-1] != t: s.errs.append("unclosed <%s>" % s.stack.pop())
        s.stack.pop()

    def handle_data(s, d):
        if s.injs: s.js[-1] += d


p = P(); p.feed(open(sys.argv[1], encoding="utf-8").read()); p.close()
print("\n".join(p.errs + ["unclosed <%s>" % t for t in p.stack]) or "tags balanced")
for i, src in enumerate(p.js):
    if not shutil.which("node"): print("node not installed; JS not checked"); break
    r = subprocess.run(["node", "--check"], input=src, text=True, capture_output=True)
    err = [l for l in r.stderr.splitlines() if "Error" in l]
    print("script %d: %s" % (i, "ok" if r.returncode == 0 else (err or ["syntax error"])[0]))
