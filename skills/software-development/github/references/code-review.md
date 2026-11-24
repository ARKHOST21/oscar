# Reviewing a pull request

End-to-end recipe for "review PR #N" or a PR URL. Steps 1-6 work in every mode. Posting (step 7) needs `gh` with a login. Otherwise deliver the review as text.

## 1. Gather context

```bash
gh pr view N --comments                 # description, discussion, reviews
gh pr view N --json title,author,baseRefName,headRefName,headRefOid,additions,deletions,changedFiles,reviewDecision
gh pr diff N --name-only
gh pr checks N
```

Without `gh`, fetch the PR page, `https://github.com/{o}/{r}/pull/N.diff`, the review comments (`.../pulls/N/comments`) and the check runs for the head sha (`rest-api.md`).

Note what the PR promises, what earlier reviewers asked for, and the CI state.

## 2. Check out locally (host mode)

```bash
gh pr checkout N                                   # or:
git fetch origin pull/N/head:pr-N && git switch pr-N
```

Now you can read whole files, search callers and run tests. If the user has uncommitted work, don't switch branches over it. Ask, or use a separate worktree: `git worktree add ../pr-N pr-N`. In the workspace sandbox you can't fetch. Review the fetched diff, plus the base code in the workspace.

## 3. Read the diff, then the surroundings

```bash
git diff main...pr-N --stat
git diff main...pr-N -- path/to/file
```

For each changed file, read the full context with `read_file`. Diffs hide problems that are only visible together with the surrounding code. For a large PR, go file by file in dependency order.

Quick scans of the added lines:
```bash
git diff main...pr-N | grep -nE '^\+.*(print\(|console\.log|debugger|dbg!\(|TODO|FIXME|XXX)'
git diff main...pr-N | grep -niE '^\+.*(password|secret|api_key|token|private_key)[[:space:]]*[:=]'
git diff main...pr-N | grep -nE '^\+(<<<<<<<|>>>>>>>)'
```

## 4. Run automated checks (if you could check out)

Run the project's tests and linters on the touched area, for example `python3 -m pytest -q`, `npm test`, `cargo test`, `go test ./...`, `ruff check`, `cargo clippy`. Report what you ran and the results.

## 5. Apply the checklist

- **Correctness**: does it do what it claims? Empty, null, huge and concurrent inputs? Error paths?
- **Security**: no secrets, inputs validated, no SQL/shell injection, XSS or path traversal, auth checks present.
- **Quality**: clear names, no needless complexity, no reimplementation of existing helpers, focused functions.
- **Tests**: new paths covered, failure cases tested, assertions on behavior, readable tests.
- **Performance**: no N+1, no blocking calls on async paths, sensible caching, no unbounded growth.
- **Docs**: public behavior documented, non-obvious code explains why, README updated if usage changed.

## 6. Write the review

```markdown
## Code Review Summary

**Verdict: Approve | Request changes | Comment** (N issues, N suggestions)
**PR:** #N (title) by @author, N files (+A -D)

### Critical
- **path:line**: problem. Suggestion: fix.
### Warnings
- **path:line**: problem.
### Suggestions
- **path:line**: idea.
### Looks good
- what was done well
```

| Level | Use for | Blocks merge |
|---|---|---|
| Critical | security holes, data loss, crashes, broken core behavior | yes |
| Warning | bugs on secondary paths, swallowed errors, untested new code | usually |
| Suggestion | style, refactors, small performance or docs gaps | no |

The verdict is **Approve** only with no critical or warning items, **Request changes** if any exist, and **Comment** for drafts, uncertain findings or information only.

Prefix inline comments with their level, for example `Critical: user input reaches the SQL string; use parameters.`

## 7. Post it (host mode, `gh` logged in, user agreed)

Summary review:
```bash
gh pr review N --request-changes --body-file review.md     # or --approve / --comment
```

Several inline comments as one review: write `review.json` with `write_file`, then post it:
```json
{
  "commit_id": "<headRefOid from step 1>",
  "event": "COMMENT",
  "body": "Summary: see inline comments.",
  "comments": [
    {"path": "src/auth.py", "line": 45, "side": "RIGHT", "body": "Critical: user input reaches the SQL string; use parameters."},
    {"path": "src/util.py", "line": 8, "side": "RIGHT", "body": "Suggestion: duplicates core/utils.py:34."}
  ]
}
```
```bash
gh api repos/{owner}/{repo}/pulls/N/reviews --method POST --input review.json
```

`line` is the line number in the new version of the file (`side: RIGHT`). Use `side: LEFT` for deleted lines. An inline comment must target a line inside the diff, or GitHub rejects the review. Afterwards, read it back: `gh pr view N --json reviews --jq '.reviews[-1]'`.

Without `gh`, write `review.md` (and the inline comments as `path:line: comment`) and give it to the user to post.

## 8. Clean up

```bash
git switch -          # back to the previous branch
git branch -D pr-N    # only the review branch you created
```

## Reviewing local changes before a push

Use the same checklist and format on `git diff main...HEAD`, present it as a message instead of a PR comment, and skip the PR header. For a full pre-commit gate with independent review, use `requesting-code-review`.
