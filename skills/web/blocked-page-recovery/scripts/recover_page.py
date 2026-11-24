#!/usr/bin/env python3
"""Recover a blocked, paywalled or deleted page from public archive copies.

Ladder (cheapest first):
  1. Wayback Machine availability API, then the /web/2/ redirect form
  2. archive.today, rotating archive.ph -> .md -> .li -> .is

Every candidate is validated before it counts as a hit: a byte floor,
redirect-stub detection (meta refresh or JS pointing back at the original
host), and interstitial titles. Archives return plausible-looking 200s that
are not the page surprisingly often.

Standard library only; needs network (host mode).

Usage:
    python3 recover_page.py URL [--json] [--out FILE] [--chars N] [--timeout N]

Exit codes: 0 recovered, 1 nothing found, 2 bad invocation.
"""
from __future__ import annotations

import argparse
import gzip
import html
import json
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import zlib

USER_AGENT = "Oscar-Agent page-recovery (python urllib)"
ARCHIVE_TODAY_HOSTS = ["archive.ph", "archive.md", "archive.li", "archive.is"]

# Titles that mean "this is not the page you asked for".
INTERSTITIAL_TITLES = (
    "just a moment",
    "redirecting",
    "google search",
    "attention required",
    "access denied",
    "are you a robot",
    "one more step",
)
MIN_BODY_BYTES = 3072  # below this a body is a stub or an error page
REDIRECT_STUB_RE = re.compile(
    r'http-equiv=["\']?refresh|window\.location|location\.replace', re.IGNORECASE
)
TITLE_RE = re.compile(r"<title[^>]*>(.*?)</title>", re.IGNORECASE | re.DOTALL)


def fetch(url: str, timeout: int, retries_on_429: int = 1) -> tuple[int, bytes, str]:
    """GET a URL, following redirects. Returns (status, body, final_url)."""
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    for attempt in range(retries_on_429 + 1):
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                return resp.status, decode(resp.read(), resp.headers.get("Content-Encoding", "")), resp.geturl()
        except urllib.error.HTTPError as exc:
            if exc.code == 429 and attempt < retries_on_429:
                time.sleep(5 * (attempt + 1))
                continue
            return exc.code, exc.read() if exc.fp else b"", url
        except (urllib.error.URLError, OSError, ValueError):
            return 0, b"", url
    return 0, b"", url


def decode(body: bytes, encoding: str) -> bytes:
    """Undo gzip/deflate; archives sometimes serve stored compressed bytes as-is."""
    try:
        if "gzip" in encoding or body[:2] == b"\x1f\x8b":
            return gzip.decompress(body)
        if "deflate" in encoding:
            return zlib.decompress(body)
    except (OSError, zlib.error, EOFError):
        return b""
    if "br" in encoding:
        return b""  # brotli is not in the standard library
    return body


def page_title(body: bytes) -> str:
    m = TITLE_RE.search(body[:65536].decode("utf-8", "replace"))
    return re.sub(r"\s+", " ", m.group(1)).strip().lower() if m else ""


def rejection(body: bytes, target_url: str) -> str | None:
    """Why this body is not the real page, or None if it looks genuine."""
    if len(body) < MIN_BODY_BYTES:
        return f"body_too_small:{len(body)}"
    title = page_title(body)
    for marker in INTERSTITIAL_TITLES:
        if marker in title:
            return f"interstitial_title:{marker!r}"
    if len(body) < 8192 and REDIRECT_STUB_RE.search(body.decode("utf-8", "replace")):
        host = urllib.parse.urlsplit(target_url).hostname or ""
        if host and host.encode() in body:
            return "redirect_stub_to_origin"
    return None


def try_wayback(url: str, timeout: int, log: list) -> dict | None:
    snap_url, snap_ts = None, None
    api = "https://archive.org/wayback/available?url=" + urllib.parse.quote(url, safe="")
    status, raw, _ = fetch(api, timeout)
    if 200 <= status < 300:
        try:
            closest = json.loads(raw).get("archived_snapshots", {}).get("closest", {})
        except (json.JSONDecodeError, AttributeError):
            closest = {}
        if closest.get("available") and closest.get("url"):
            snap_url = closest["url"].replace("http://web.archive.org", "https://web.archive.org")
            snap_ts = closest.get("timestamp")
    if snap_url is None:
        # The availability API is rate-limited harder than snapshot serving;
        # /web/2/<url> redirects to the newest snapshot when one exists.
        snap_url = "https://web.archive.org/web/2/" + url
    status, body, final = fetch(snap_url, timeout)
    reason = None if 200 <= status < 300 else f"http_{status}"
    reason = reason or rejection(body, url)
    if reason:
        log.append({"route": "wayback", "url": snap_url, "rejected": reason})
        return None
    m = re.search(r"/web/(\d{14})[a-z_]*/(.+)$", final)
    if m:
        snap_ts = snap_ts or m.group(1)
        # The id_ flag serves the original page without the archive's toolbar.
        raw_url = f"https://web.archive.org/web/{m.group(1)}id_/{m.group(2)}"
        status, raw_body, _ = fetch(raw_url, timeout)
        if (200 <= status < 300 and not rejection(raw_body, url)
                and (page_title(raw_body) or not page_title(body))):
            body = raw_body
    return {"route": "wayback", "provenance": "snapshot", "snapshot_timestamp": snap_ts,
            "source_url": final, "body": body}


def try_archive_today(url: str, timeout: int, log: list) -> dict | None:
    for host in ARCHIVE_TODAY_HOSTS:
        candidate = f"https://{host}/newest/{url}"
        status, body, final = fetch(candidate, timeout)
        reason = None if 200 <= status < 300 else f"http_{status}"
        reason = reason or rejection(body, url)
        if reason:
            log.append({"route": f"archive_today:{host}", "url": candidate, "rejected": reason})
            if status == 429:
                break  # rate-limited: the other domains share the limit
            continue
        return {"route": f"archive_today:{host}", "provenance": "snapshot",
                "snapshot_timestamp": None,  # the capture date is shown in the page text
                "source_url": final, "body": body}
    return None


def to_text(body: bytes) -> str:
    text = body.decode("utf-8", "replace")
    text = re.sub(r"(?is)<(script|style|noscript)\b.*?</\1>", " ", text)
    text = re.sub(r"(?i)<br\s*/?>|</(p|div|li|h[1-6]|tr)>", "\n", text)
    text = re.sub(r"(?s)<[^>]+>", " ", text)
    text = html.unescape(text)
    text = re.sub(r"[ \t\r\f\v]+", " ", text)
    return re.sub(r"\n\s*\n+", "\n", text).strip()


def main() -> int:
    ap = argparse.ArgumentParser(description="Recover a blocked page from archive copies.")
    ap.add_argument("url")
    ap.add_argument("--json", action="store_true", help="print metadata as JSON")
    ap.add_argument("--out", help="save the recovered HTML to this file")
    ap.add_argument("--chars", type=int, default=4000, help="readable text to print (0 = none)")
    ap.add_argument("--timeout", type=int, default=25)
    args = ap.parse_args()
    if not args.url.startswith(("http://", "https://")):
        print("error: URL must start with http:// or https://", file=sys.stderr)
        return 2

    log: list = []
    result = try_wayback(args.url, args.timeout, log) or try_archive_today(args.url, args.timeout, log)
    if not result:
        msg = {"recovered": False, "url": args.url, "attempts": log,
               "hint": "No archive copy. Try the API-first pivot, or ask the user for the page."}
        print(json.dumps(msg, indent=2) if args.json else msg["hint"])
        return 1

    body = result.pop("body")
    result.update({"recovered": True, "url": args.url, "body_bytes": len(body),
                   "title": page_title(body), "rejected_attempts": log})
    if args.out:
        with open(args.out, "wb") as fh:
            fh.write(body)
        result["saved_to"] = args.out
    if args.json:
        print(json.dumps(result, indent=2))
    else:
        for key, value in result.items():
            print(f"{key}: {value}")
    if args.chars:
        print("\n--- text ---")
        print(to_text(body)[: args.chars])
    if result["provenance"] == "snapshot":
        print("\nNOTE: archived snapshot, not the live page. Cite it with its date.", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
