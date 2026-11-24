# Issues

Create, search, triage and manage issues. `gh` commands need host mode and a login (`auth.md`). Read-only fallbacks work everywhere through `web_fetch`, or `curl -sL -A 'Oscar-Agent'` in host mode.

## Viewing and searching

```bash
gh issue list                                   # open issues
gh issue list --state open --label bug --limit 50
gh issue list --assignee @me
gh issue list --search "authentication error" --state all
gh issue view 42 --comments
gh issue view 42 --json number,title,state,labels,assignees,body --jq '{number,title,state,labels:[.labels[].name]}'
```

Read-only fallback:
- one issue: `https://github.com/{o}/{r}/issues/42` (page) or `https://api.github.com/repos/{o}/{r}/issues/42`, plus `/comments?per_page=100`;
- list: `https://api.github.com/repos/{o}/{r}/issues?state=open&labels=bug&per_page=50`. Items with a `pull_request` key are PRs, so skip them;
- search: `https://api.github.com/search/issues?q=authentication+error+repo:{o}/{r}+is:issue`.

Example of tabulating API JSON in host mode:
```bash
curl -sL -A 'Oscar-Agent' "https://api.github.com/repos/OWNER/REPO/issues?state=open&per_page=50" \
  | python3 -c 'import json,sys
for i in json.load(sys.stdin):
    if "pull_request" not in i:
        labels = ",".join(l["name"] for l in i["labels"])
        print("#%-6d %-30s %s" % (i["number"], labels, i["title"]))'
```

## Creating

Search first (`gh issue list --search "<key words>" --state all`). If a match exists, comment there instead of filing a duplicate.

Write the body from `templates/bug-report.md` or `templates/feature-request.md` to a file, then:
```bash
gh issue create --title "Login redirect ignores ?next= parameter" --body-file issue.md --label bug --assignee @me
```

A good bug report has numbered steps to reproduce, expected versus actual behavior, the environment (OS, version or commit) and the exact error output. Without `gh`, give the user `issue.md` and the "new issue" link `https://github.com/{o}/{r}/issues/new`.

## Managing (agree with the user first; these are visible to others)

```bash
gh issue edit 42 --add-label "priority:high,bug" --remove-label needs-triage
gh issue edit 42 --add-assignee username          # or @me
gh issue comment 42 --body-file comment.md
gh issue close 42 --reason completed              # or "not planned"
gh issue reopen 42
gh label list                                     # labels that exist in the repo
gh issue develop 42 --checkout                    # branch linked to the issue
```

A PR body with `Closes #42`, `Fixes #42` or `Resolves #42` closes the issue when the PR merges into the default branch.

## Triage

1. List the candidates: `gh issue list --label needs-triage --state open` (or with no labels: `gh issue list --search "no:label"`).
2. Read each one in full, comments included.
3. Classify: bug, feature, question, duplicate (link the original) or can't reproduce. Add a priority if the repository uses priority labels. Use only labels that exist (`gh label list`).
4. Assign if the owner is clear.
5. Comment with triage notes when they help: what is missing for a reproduction, a pointer to the relevant code, or the duplicate link.

Present the plan as a table (issue, proposed labels, action) before applying it in bulk.

## Bulk operations

Preview first, then apply after the user agrees:
```bash
gh issue list --label wontfix --state open --json number,title --jq '.[] | "\(.number)\t\(.title)"'
gh issue list --label wontfix --state open --json number --jq '.[].number' \
  | xargs -I{} gh issue close {} --reason "not planned"
```

## Quick reference

| Action | gh | REST (needs auth for writes: use `gh api`) |
|---|---|---|
| List | `gh issue list` | `GET /repos/{o}/{r}/issues` |
| View | `gh issue view N` | `GET /repos/{o}/{r}/issues/N` |
| Create | `gh issue create` | `POST /repos/{o}/{r}/issues` |
| Labels | `gh issue edit N --add-label` | `POST /repos/{o}/{r}/issues/N/labels` |
| Assign | `gh issue edit N --add-assignee` | `POST /repos/{o}/{r}/issues/N/assignees` |
| Comment | `gh issue comment N` | `POST /repos/{o}/{r}/issues/N/comments` |
| Close | `gh issue close N` | `PATCH /repos/{o}/{r}/issues/N` with `{"state":"closed"}` |
| Search | `gh issue list --search` | `GET /search/issues?q=...` |
