#!/usr/bin/env python3
"""Citation ledger: add URLs, attach quotes, render and verify Sources blocks.

Run from the workspace root. State lives in citations/ledger.tsv and citations/quotes.tsv.
  add URL [URL ...] [--title T]        register sources, print their ids
  quote ID "exact words" PAGE_FILE     attach a quote found verbatim in a saved page (text or HTML)
  render [DRAFT] [--evidence] [--replace]
  verify DRAFT [--min-coverage 0.6] [--evidence]
"""
import datetime, html, os, re, sys

LEDGER, QUOTES = "citations/ledger.tsv", "citations/quotes.tsv"
CITE = re.compile(r"\[(\d{1,4})\](?![(:])")
HEADER = re.compile(r"^\s*(#{1,6}\s*)?(\*\*)?sources:?(\*\*)?\s*$", re.I)

def rows(path):
    if not os.path.exists(path):
        return []
    return [l.split("\t") for l in open(path, encoding="utf-8").read().splitlines() if l]

def norm_url(u):
    u = u.strip().split("#", 1)[0]
    return u.rstrip("/") or u

def squash(t):  # whitespace-, case-, HTML- and markdown-insensitive matching key
    t = re.sub(r"(?is)<(script|style)\b.*?</\1\s*>", " ", t)
    t = re.sub(r"(?i)<(br|/?(p|div|li|h[1-6]|tr|td|th|section|article))\b[^>]*>", " ", t)
    t = html.unescape(re.sub(r"<[^>]+>", "", t))
    t = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", t)
    t = re.sub(r"[*_`~]|\\(?=[^\w\s])", "", t)
    return " ".join(t.lower().split())

def split_draft(text):
    lines = text.splitlines()
    for i, l in enumerate(lines):
        if HEADER.match(l):
            return lines[:i], lines[i + 1:]
    return lines, []

def add(args):
    title = ""
    if "--title" in args:
        i = args.index("--title"); title = args[i + 1]; del args[i:i + 2]
    led = rows(LEDGER); os.makedirs("citations", exist_ok=True)
    for raw in args:
        url = norm_url(raw)
        hit = next((r for r in led if r[1] == url), None)
        if hit is None:
            hit = [str(len(led) + 1), url, title.replace("\t", " "), str(datetime.date.today())]
            led.append(hit)
            with open(LEDGER, "a", encoding="utf-8") as f:
                f.write("\t".join(hit) + "\n")
        print(f"[{hit[0]}] {hit[1]}")

def quote(args):
    sid, text, page = args[0], args[1], args[2]
    if sid not in {r[0] for r in rows(LEDGER)}:
        sys.exit(f"error: [{sid}] is not in the ledger")
    if squash(text) not in squash(open(page, encoding="utf-8").read()):
        sys.exit(f"error: quote not found verbatim in {page}; copy it, do not retype")
    with open(QUOTES, "a", encoding="utf-8") as f:
        f.write(f"{sid}\t{' '.join(text.split())}\n")
    print(f"quote attached to [{sid}]")

def cited(draft):
    body, _ = split_draft(open(draft, encoding="utf-8").read())
    return sorted({int(n) for n in CITE.findall("\n".join(body))})

def render(args):
    draft = next((a for a in args if not a.startswith("--")), None)
    led = {int(r[0]): r for r in rows(LEDGER)}
    ids = cited(draft) if draft else sorted(led)
    quotes = rows(QUOTES)
    out = ["## Sources", ""]
    for n in ids:
        if n in led:
            r = led[n]
            out.append(f"[{n}] {r[1]}" + (f" - {r[2]}" if len(r) > 2 and r[2] else ""))
            if "--evidence" in args:
                out += [f'    > "{q[1]}"' for q in quotes if q[0] == str(n)]
    if draft and "--replace" in args:
        body, _ = split_draft(open(draft, encoding="utf-8").read())
        with open(draft, "w", encoding="utf-8") as f:
            f.write("\n".join(body).rstrip() + "\n\n" + "\n".join(out) + "\n")
        print(f"Sources block written to {draft}")
    else:
        print("\n".join(out))

def verify(args):
    draft, errors = args[0], []
    led = {int(r[0]): r[1] for r in rows(LEDGER)}
    body, block = split_draft(open(draft, encoding="utf-8").read())
    ids = cited(draft)
    errors += [f"[{n}] is cited but not in the ledger" for n in ids if n not in led]
    listed = {}
    for l in block:
        m = re.match(r"^\s*\[(\d{1,4})\]\s*(\S+)", l)
        if m:
            listed[int(m.group(1))] = m.group(2)
    if not block:
        errors.append("no Sources block")
    for n, url in listed.items():
        if led.get(n) != norm_url(url):
            errors.append(f"Sources line [{n}] does not match the ledger")
    errors += [f"[{n}] is cited but missing from Sources" for n in ids if block and n not in listed]
    errors += [f"[{n}] is listed in Sources but never cited" for n in listed if n not in ids]
    if "--evidence" in args:
        have = {q[0] for q in rows(QUOTES)}
        errors += [f"[{n}] has no attached quote" for n in ids if str(n) not in have]
    prose, covered, fence = 0, 0, False
    for l in body:
        if l.lstrip().startswith(("`" * 3, "~" * 3)):
            fence = not fence; continue
        if fence or l.lstrip().startswith(("#", "|")):
            continue
        for s in re.split(r"(?<=[.!?])\s+(?=[A-Z0-9\"(])", l.lstrip("> ").strip()):
            if len(s.split()) >= 4:
                prose += 1
                covered += bool(CITE.search(s) or "[unverified]" in s.lower())
    share = covered / prose if prose else 1.0
    print(f"info: stats: {covered}/{prose} prose sentences declare provenance ({share:.0%})")
    if "--min-coverage" in args:
        need = float(args[args.index("--min-coverage") + 1])
        if share < need:
            errors.append(f"coverage {share:.0%} is below {need:.0%}")
    for e in errors:
        print("error:", e)
    sys.exit(1 if errors else 0)

if __name__ == "__main__":
    commands = {"add": add, "quote": quote, "render": render, "verify": verify}
    if len(sys.argv) < 2 or sys.argv[1] not in commands:
        sys.exit(__doc__)
    commands[sys.argv[1]](sys.argv[2:])
