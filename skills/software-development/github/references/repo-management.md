# Repository management

Clone, create, fork, sync, inspect and configure repositories; releases; workflow runs; secrets; gists. Everything here needs host mode (network). Commands marked "gh" also need a login. Creating, deleting or changing repository settings affects others, so confirm with the user first.

## Clone

```bash
git clone https://github.com/OWNER/REPO.git [dir]
git clone --depth 1 https://github.com/OWNER/REPO.git        # shallow, faster
git clone --branch develop https://github.com/OWNER/REPO.git
git clone git@github.com:OWNER/REPO.git                       # SSH
gh repo clone OWNER/REPO -- --depth 1                         # gh
```

Clone into or under the workspace unless the user names another place.

## Create (gh)

```bash
gh repo create my-project --private --description "..." --license MIT --clone
gh repo create my-org/my-project --public --clone
gh repo create my-project --source . --private --push         # from an existing local directory
gh repo create my-app --template OWNER/template-repo --private --clone
```

Without `gh`, the user creates the empty repository in the browser. Then add the remote: `git remote add origin git@github.com:USER/my-project.git && git push -u origin main`.

## Fork and keep in sync

```bash
gh repo fork OWNER/REPO --clone             # creates the fork, clones it, and adds 'upstream'
git fetch upstream
git switch main && git merge --ff-only upstream/main && git push origin main
gh repo sync USER/REPO                      # the same, done on GitHub
```

## Inspect

```bash
gh repo view OWNER/REPO
gh repo view --json name,defaultBranchRef,visibility,stargazerCount
gh repo list OWNER --limit 20
gh search repos "language:rust tui" --sort stars --limit 10
```

Read-only, without a login: `https://api.github.com/repos/{o}/{r}` and `https://api.github.com/search/repositories?q=...` (see `rest-api.md`).

## Settings (gh, admin rights)

```bash
gh repo edit --description "..." --homepage https://example.org
gh repo edit --add-topic cli,rust
gh repo edit --enable-issues=true --enable-wiki=false
gh repo edit --default-branch main
gh repo edit --enable-auto-merge
gh api repos/{owner}/{repo}/branches/main/protection        # view branch protection
```

Changing branch protection or visibility is a policy decision. Prepare the exact command and let the user decide.

## Releases (gh)

```bash
gh release list --limit 10
gh release view v1.2.0
gh release create v1.3.0 --title "v1.3.0" --notes-file notes.md          # tag created from the default branch
gh release create v1.3.0 --generate-notes --draft                         # draft with generated notes
gh release upload v1.3.0 dist/app-linux-x86_64.tar.gz
gh release download v1.2.0 --pattern '*.tar.gz' --dir /tmp/rel
```

Draft the notes from `git log --oneline <prev-tag>..HEAD`, grouped by commit type. Prefer `--draft` and let the user publish.

## Workflow runs (gh)

```bash
gh workflow list
gh run list --workflow ci.yml --limit 10
gh run view RUN_ID --log-failed
gh run rerun RUN_ID --failed
gh workflow run deploy.yml --ref main -f environment=staging     # workflow_dispatch: confirm first
timeout 110 gh run watch RUN_ID || gh run view RUN_ID
```

## Secrets (gh)

```bash
gh secret list
gh secret set NAME < value.txt            # value read from a file the user prepared
gh secret delete NAME
```

Never put a secret value on the command line, in chat, or in a file Oscar writes. The user supplies the value (`gh secret set NAME` prompts in their own terminal). Listing shows names only.

## Gists (gh)

```bash
gh gist create notes.md --desc "..."        # secret by default; --public to publish
gh gist list
gh gist view GIST_ID
```

## Quick reference

| Action | Command |
|---|---|
| Clone | `git clone URL` or `gh repo clone OWNER/REPO` |
| Create | `gh repo create NAME --private --clone` |
| Fork | `gh repo fork OWNER/REPO --clone` |
| Sync a fork | `gh repo sync` or `git fetch upstream && git merge --ff-only upstream/main` |
| Repo info | `gh repo view` |
| Release | `gh release create TAG --notes-file notes.md` |
| Runs | `gh run list`, `gh run view ID --log-failed` |
| Secrets | `gh secret list`, `gh secret set NAME < file` |
