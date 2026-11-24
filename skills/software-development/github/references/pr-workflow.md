# Pull request workflow

Branch, commit, push, open the PR, watch CI, fix failures, merge. Each step shows the host-mode way with `gh`, then the fallback. In the workspace sandbox `.git` is read-only and there is no network: prepare everything, then hand off (last section).

## 0. Context

```bash
git status --short && git branch --show-current
git remote get-url origin | sed -E 's#.*github\.com[:/]##; s#\.git$##'    # owner/repo
gh repo view --json defaultBranchRef --jq .defaultBranchRef.name          # default branch
```

Uncommitted changes that aren't yours belong to the user. Ask before moving, stashing or committing them.

## 1. Branch

```bash
git fetch origin
git switch -c fix/login-redirect origin/main      # new branch from the latest default branch
```

Name branches `feat/...`, `fix/...`, `refactor/...`, `docs/...` or `ci/...`, or follow the repository's own convention (check `CONTRIBUTING.md`).

## 2. Commit

Stage specific files, not `git add -A`, unless the user wants everything:

```bash
git add src/auth/login.py tests/test_login.py
git diff --cached --stat                           # confirm what goes in
git commit -F commit-msg.txt                       # message written with write_file
```

Use Conventional Commits (`conventional-commits.md`). Check `git config user.name` and `user.email` first. If they're unset, ask the user rather than inventing an identity. Run `requesting-code-review` before the commit when the change is non-trivial.

## 3. Push and open the PR

```bash
git push -u origin HEAD
gh pr create --title "fix(auth): keep ?next= after login" --body-file pr-body.md --base main
# options: --draft, --reviewer user1,user2, --label bug, --assignee @me
gh pr view --json number,url,headRefOid,baseRefName,files --jq '{number,url,headRefOid,baseRefName,files:[.files[].path]}'
```

Build the body from `templates/pr-body-feature.md` or `templates/pr-body-bugfix.md`, link the issue (`Closes #42`), and read the PR back to confirm the base, head and file list.

**Without a `gh` login** (push still works through git credentials or SSH): push, then give the user the compare URL to open the PR in their browser, with the body ready in `pr-body.md`:
`https://github.com/{o}/{r}/compare/{base}...{branch}?expand=1`

## 4. Watch CI

```bash
gh pr checks                                  # one-shot
timeout 110 gh pr checks --watch --interval 15 || gh pr checks   # watch, within the 2-minute limit
gh run list --branch "$(git branch --show-current)" --limit 5
```

For longer waits, poll with separate calls, or pass a larger `timeout_ms` to `bash`. Unauthenticated, for public repositories: `https://api.github.com/repos/{o}/{r}/commits/{sha}/check-runs` (see `rest-api.md`).

Report the state you saw: name each failed check, and say "still running" if it is.

## 5. Fix CI failures

1. Find the failure: `gh run view <run-id> --log-failed | tail -100`. See `ci-troubleshooting.md` for the patterns.
2. Reproduce it locally if you can, fix it with the file tools, and run the same check locally.
3. `git add <files> && git commit -m "fix(ci): ..." && git push`.
4. Watch again. Make at most 3 attempts, then stop and report what you found.

Tell apart failures caused by this branch and failures that also happen on the default branch (`gh run list --branch main --limit 5`). Rerun a failure once only if it is clearly a flake: `gh run rerun <run-id> --failed`.

## 6. Merge

Merge only when the user asks or agrees, and when the required checks and reviews are satisfied:

```bash
gh pr view --json mergeable,mergeStateStatus,reviewDecision,statusCheckRollup --jq '{mergeable,mergeStateStatus,reviewDecision}'
gh pr merge --squash --delete-branch          # or --merge / --rebase, per repo convention
gh pr merge --auto --squash                   # merge when checks pass (if the repo enables it)
gh pr view --json state,mergedAt,mergeCommit --jq '{state,mergedAt,sha:.mergeCommit.oid}'
git switch main && git pull --ff-only
```

Never say "merged" until `state` reads `MERGED`.

## 7. Other PR commands

| Action | gh |
|---|---|
| My open PRs | `gh pr list --author @me` |
| Diff | `gh pr diff N` (`--name-only` for files) |
| Comment | `gh pr comment N --body-file note.md` |
| Request review | `gh pr edit N --add-reviewer user` |
| Mark ready | `gh pr ready N` |
| Close | `gh pr close N --comment "why"` |
| Check out someone's PR | `gh pr checkout N`, or `git fetch origin pull/N/head:pr-N && git switch pr-N` |

## Hand-off (workspace sandbox, or no push access)

Finish the code, the tests and `requesting-code-review`, then give the user:
- the branch name, with `commit-msg.txt` and `pr-body.md` written in the workspace;
- the commands: `git switch -c fix/<slug> && git add <files> && git commit -F commit-msg.txt && git push -u origin HEAD && gh pr create --body-file pr-body.md`.

After they push, read the PR and its checks before saying anything about CI.
