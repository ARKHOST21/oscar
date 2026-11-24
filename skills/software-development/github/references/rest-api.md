# REST API, page URLs and `gh api`

There are three ways to talk to GitHub:
- **Unauthenticated reads**: `web_fetch` works in every mode. `curl -sL -A 'Oscar-Agent'` works in host mode. Public data only, about 60 API requests per hour per IP address.
- **Plain `github.com` URLs** (pages, `.diff`, `.patch`, `raw`, Atom feeds) don't count against the API limit.
- **`gh api`**: authenticated with the user's `gh` login, for private data and every write. It needs host mode.

`curl` with `Authorization: token $GITHUB_TOKEN` doesn't work through Oscar, because token variables are removed from commands. Use `gh api` for anything authenticated.

## github.com URLs (no API quota)

| Need | URL |
|---|---|
| Issue or PR page as text (body, comments, reviews, merge state) | `https://github.com/{o}/{r}/issues/{n}`, `.../pull/{n}` |
| PR diff, or patches with commit messages | `.../pull/{n}.diff`, `.../pull/{n}.patch` |
| Commit diff | `https://github.com/{o}/{r}/commit/{sha}.diff` |
| Diff between refs | `https://github.com/{o}/{r}/compare/{base}...{head}.diff` |
| Issue and PR search pages | `https://github.com/{o}/{r}/issues?q=is%3Aissue+<terms>`, `.../pulls?q=is%3Apr+<terms>` |
| A file at a ref | `https://raw.githubusercontent.com/{o}/{r}/{ref}/{path}` |
| Feeds | `.../commits/{branch}.atom`, `.../releases.atom`, `.../tags.atom` |
| Actions runs and one run | `https://github.com/{o}/{r}/actions?query=branch%3A{b}`, `.../actions/runs/{id}` |

Pages come back as text with site navigation around the content. Long threads collapse their middle ("Load more"), so use the comments API for the full list.

## Read endpoints (base `https://api.github.com`)

| Need | Endpoint |
|---|---|
| Repository | `/repos/{o}/{r}` |
| Issue or PR (PRs are issues) | `/repos/{o}/{r}/issues/{n}` |
| Conversation | `/repos/{o}/{r}/issues/{n}/comments?per_page=100` |
| PR details (head sha, base, mergeable) | `/repos/{o}/{r}/pulls/{n}` |
| PR files with per-file patches | `/repos/{o}/{r}/pulls/{n}/files?per_page=100` |
| Inline review comments, reviews | `/repos/{o}/{r}/pulls/{n}/comments`, `/repos/{o}/{r}/pulls/{n}/reviews` |
| Lists | `/repos/{o}/{r}/issues?state=open&labels=bug&per_page=50`, `/repos/{o}/{r}/pulls?state=open` |
| Search | `/search/issues?q=<terms>+repo:{o}/{r}+is:pr+is:open` |
| Commits touching a path | `/repos/{o}/{r}/commits?path=<file>&per_page=20` |
| Check runs, combined status | `/repos/{o}/{r}/commits/{sha}/check-runs`, `/repos/{o}/{r}/commits/{sha}/status` |
| Check-run annotations | `/repos/{o}/{r}/check-runs/{id}/annotations` |
| Workflow runs, jobs of a run | `/repos/{o}/{r}/actions/runs?branch={b}&per_page=10`, `/repos/{o}/{r}/actions/runs/{id}/jobs` |
| Releases | `/repos/{o}/{r}/releases?per_page=10`, `/repos/{o}/{r}/releases/latest` |
| Labels | `/repos/{o}/{r}/labels` |
| Repository search | `/search/repositories?q=<terms>+language:rust&sort=stars` |
| Rate-limit status | `/rate_limit` |

Notes:
- Lists from `/issues` include PRs. Skip items that have a `pull_request` key.
- Pagination: `per_page` goes up to 100 and `page=2,3,...`. With `gh`, use `gh api --paginate`.
- Job logs (`/actions/jobs/{id}/logs`) need auth even for public repositories.
- A 403 or 429 without a body usually means the rate limit. Check `/rate_limit`, wait, and switch to the `github.com` URLs above rather than retrying in a loop.

Parsing in host mode:
```bash
curl -sL -A 'Oscar-Agent' https://api.github.com/repos/OWNER/REPO/pulls/42 \
  | python3 -c 'import json,sys; p=json.load(sys.stdin); print(p["title"], p["state"], p["head"]["sha"], p["base"]["ref"])'
gh api repos/{owner}/{repo}/pulls/42 --jq '{title,state,sha:.head.sha,base:.base.ref}'
```
In the workspace sandbox, read the JSON that `web_fetch` returns directly, and narrow requests with query parameters.

## Writes with `gh api` (host mode, logged in, agreed with the user)

`gh api` fills in `{owner}` and `{repo}` from the current repository. Prefer the porcelain (`gh pr`, `gh issue`, `gh release`) where it exists.

| Action | Command |
|---|---|
| Comment on an issue or PR | `gh api repos/{owner}/{repo}/issues/N/comments -F body=@comment.md` |
| Add labels | `gh api repos/{owner}/{repo}/issues/N/labels -f 'labels[]=bug'` |
| Close an issue | `gh api repos/{owner}/{repo}/issues/N -X PATCH -f state=closed -f state_reason=completed` |
| Review with inline comments | `gh api repos/{owner}/{repo}/pulls/N/reviews --method POST --input review.json` |
| Request reviewers | `gh api repos/{owner}/{repo}/pulls/N/requested_reviewers -f 'reviewers[]=user'` |
| Merge | `gh api repos/{owner}/{repo}/pulls/N/merge -X PUT -f merge_method=squash` |
| Re-run failed jobs | `gh api repos/{owner}/{repo}/actions/runs/ID/rerun-failed-jobs -X POST` |
| Dispatch a workflow | `gh api repos/{owner}/{repo}/actions/workflows/ci.yml/dispatches -f ref=main` |

`-f key=value` sends a string, `-F` sends typed values (numbers, booleans, `@file`), and `--input file.json` sends a whole JSON body. Merge methods are `merge`, `squash` and `rebase`. Review events are `APPROVE`, `REQUEST_CHANGES` and `COMMENT`.
