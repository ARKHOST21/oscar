---
name: blocked-page-recovery
description: Get a copy of a page that won't fetch: 403, 429, paywall.
version: 1.2.0
author: Oscar
license: MIT
metadata:
  tags: [research, archives, wayback, paywall, fallback]
---

# Blocked-Page Recovery

When `web_fetch` can't get a page, don't give up and don't loop on the same URL. Failures include HTTP 403 or 429, a "Just a moment..." bot check, a paywall, a consent or login wall, or text that is nearly empty. Third parties often hold a **copy** of the page. Work down the ladder below, cheapest first.

## When to Use
- `web_fetch` returned `HTTP 403`, `HTTP 429` or `HTTP 503` for a public page.
- The text came back but is an interstitial, a paywall teaser, or almost empty.
- A page has been deleted or changed and the user wants an earlier version.

## How web_fetch behaves (plan around it)
- It sends a plain GET with fixed headers (`User-Agent: Oscar-Agent/...`), no cookies and no login. A block aimed at the client won't change on retry, so retry a URL at most once.
- Every fetch asks the user for approval. Work the ladder deliberately; don't spray URLs.
- It follows at most 3 redirects. If a chain is longer, fetch the final URL directly, such as a timestamped snapshot.
- HTML comes back as text with `<script>` contents removed. Data that single-page apps embed in script tags is invisible, so look for the data endpoint instead (step 3).
- Pages are cut off at 60,000 characters, and private or link-local addresses are refused.
- `web_search` (on unless the user turned it off; asks for approval) finds other URLs, including other copies of the same text (step 4).
- The optional `browser` tool, when it is available, renders JavaScript in a real Chromium. It helps with pages that are empty without scripts (below). It is not a way past a block.

## Two ways to run the ladder

**Host mode** (the shell has network): run the bundled script, which tries steps 1 and 2 in one go, validates every body against the fake successes listed below, and prints readable text with its provenance. `skill_view name=blocked-page-recovery` ends with `Skill folder: <path>`; that path is SKILL_DIR. Run the script in place, and keep its output in the workspace (never write into the skill folder):

```bash
python3 SKILL_DIR/scripts/recover_page.py "https://example.com/article" --chars 6000
python3 SKILL_DIR/scripts/recover_page.py "https://example.com/article" --json --out recovered/page.html   # metadata + saved HTML
```

The exit code is 0 when a copy was recovered and 1 when nothing was found (the JSON lists every attempt and why it was rejected). It uses only the standard library. If it finds nothing, continue at step 3, using `curl -sL` or `web_fetch`.

**Workspace sandbox** (no network in the shell): walk the steps by hand with `web_fetch`. The script needs network, so there is no point copying it into the workspace.

## JavaScript-only pages (the browser)

If the fetch succeeded but the text is nearly empty, with no block signs, the page is probably built by scripts. When the `browser` tool is available: `open` the URL, then `text` (or `snapshot` to find a "load more" button to click). Its provenance is live. If it is not available, try the API pivot (step 3), which often finds the JSON the page renders from.

The browser is not for getting past blocks. If it shows a bot challenge ("Just a moment", "Verify you are human", a CAPTCHA), an access-denied page, or a login or paywall, stop there: don't click through it, solve it or retry it. Report it and go to the archives (steps 1 and 2) or to the user. For an HTTP 403 or 429 from `web_fetch`, also start with the archives rather than the browser.

## The ladder

```
1. Wayback Machine  : dated snapshot, best provenance
2. archive.today    : archive.ph, then .md, .li, .is
3. API-first pivot  : JSON endpoints, RSS or Atom, sitemap on the same host
4. Another copy     : web_search for the exact title (syndication, author's post)
5. The user         : they open it in their browser and paste or save it
```

### 1. Wayback Machine (try first)

Ask for the closest snapshot:
```
https://archive.org/wayback/available?url={URL}
```
The JSON reply has `archived_snapshots.closest.url` and `.timestamp` (YYYYMMDDhhmmss). Fetch that URL, switching `http://` to `https://`. For the original page without the archive's toolbar text, insert `id_` after the timestamp:
```
https://web.archive.org/web/{timestamp}id_/{URL}
```

If the availability reply is empty, try the redirect form, which jumps to the newest snapshot if there is one:
```
https://web.archive.org/web/2/{URL}
```

To list several snapshots, for example to find one from before a change or deletion, use the CDX index:
```
https://web.archive.org/cdx/search/cdx?url={URL}&output=json&limit=10&fl=timestamp,original,statuscode
```
The CDX index sometimes returns 503 under load. If it does, go back to the availability API rather than retrying.

This works for publicly crawled URLs. It fails for sites that block crawling, URLs that were never crawled, and JavaScript-only pages (the snapshot has no content).

### 2. archive.today (paywalls, deleted content)

Its archives are submitted by users and often include paywalled news articles that Wayback lacks. Try the domains in order and stop at the first real page:
```
https://archive.ph/newest/{URL}
https://archive.md/newest/{URL}
https://archive.li/newest/{URL}
https://archive.is/newest/{URL}
```
It rate-limits aggressively and often shows a challenge page to non-browser clients. If the first two domains return 429 or a challenge, stop. Its snapshot date appears in the page text; record it.

### 3. API-first pivot

Sites protect their HTML much more aggressively than the data behind it. After 2 or 3 blocked attempts, stop fighting the HTML and look for the following, with `web_fetch`, or with `curl -sL` in host mode:
- `/api/...`, `/graphql` (GET only), or a `.json` variant of the page URL;
- an RSS or Atom feed (`/feed`, `/rss`, `/atom.xml`, `/index.xml`), or a `rel="alternate"` link in any copy you did recover;
- `/sitemap.xml` or `/robots.txt` (which lists sitemaps), to find canonical URLs that may not be gated;
- an official public API documented by the site.

### 4. Another copy (web_search)

The same text often lives elsewhere: a wire story on several news sites, a press release, the author's own blog or newsletter, a preprint, the official PDF. Search for the exact title in quotes, or a distinctive sentence, with `web_search`, then read the best hit with `web_fetch`. Check that it really is the same text (title, author, a phrase you expected) and cite that URL, not the blocked one. If `web_search` is off, skip this step, or ask the user whether they know another copy.

### 5. Hand it to the user

When nothing works, say so plainly and ask the user to open the page in their own browser. They can paste the relevant text, or save the page into the workspace so you can read it with `read_file`. Mark that material as provided by the user. Don't try to defeat a paywall or bot check: no impersonation, no borrowed logins, no solving or clicking through challenges in the `browser` tool.

## Provenance (non-negotiable)

Every recovered copy has a provenance that you must keep when citing it:

| Source | Provenance | How to cite |
|---|---|---|
| Wayback, archive.today | snapshot | With its date: "as archived on 2026-08-06". Never present a snapshot as the live page, because it may be stale. |
| Live `web_fetch`, `browser` render, official API or feed | live | Cite normally, with the URL actually fetched. |
| The same text on another site (step 4) | copy elsewhere | Cite the URL you read and say it republishes the original. |
| Text the user pasted or saved | provided by user | Say so. You can't verify that it matches the live page. |

If the user needs **current** data (prices, availability, breaking news), a snapshot is context, not an answer. Say so and give its age.

## Fake successes: copies that aren't the page

Some responses are 200 with plausible text that is **not** the page. Check every candidate before using it:
- **Look for the expected content.** Check that the title words, author, or a phrase you expected actually appear. Size alone proves nothing.
- **Interstitial text**: "Just a moment", "Attention Required", "Access denied", "Are you a robot", "Enable JavaScript and cookies", "Redirecting", "One more step". Reject these.
- **Near-empty text** after the site navigation means a JavaScript-only page or a redirect stub. Try the browser (above), an archive snapshot, or the API pivot.
- **Archive "not archived" pages**: a Wayback or archive.today page that says it has no capture of the URL is a miss, not content.
- **Google's cache is gone.** `webcache.googleusercontent.com` no longer serves cached pages, so don't use it.
- **AMP caches** (`*.cdn.ampproject.org`) mostly return a tiny "Redirecting" stub pointing back at the blocked original. Following it creates a loop.
- **Rate-limit pages** from archive.today can be several KB of HTML. Judge by content, not size.

## Don't use proxy relays

Generic web proxies and "unblocker" sites are man-in-the-middle by construction. Their provenance can't be verified, and they can alter content. Don't use them for anything the user will rely on. Prefer archives, which at least timestamp their copies.

## Report
- Which route worked: the URL actually fetched and its provenance, with the snapshot date if any.
- Which routes failed and how (status code or interstitial), so the user doesn't retry them.
- Whether the content may be stale or incomplete: truncated at the cap, paywall teaser only, or partial thread.
