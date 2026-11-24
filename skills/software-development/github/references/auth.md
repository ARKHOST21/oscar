# GitHub authentication

How to get from "not logged in" to working `gh` and `git push`. This only applies in host mode. The workspace sandbox has no network, so authentication doesn't matter there.

## Detect what is available

```bash
git --version
gh --version 2>/dev/null || echo "gh not installed"
gh auth status 2>&1 | head -20
git config --global credential.helper || echo "no git credential helper"
ls ~/.ssh/*.pub 2>/dev/null
```

Decision:
1. `gh auth status` says logged in: use `gh` for everything. Run `gh auth setup-git` once so `git push` over HTTPS uses the same login.
2. `gh` is installed but not logged in: ask the user to log in (below).
3. `gh` is not installed: `git` with an SSH key or an HTTPS credential helper still pushes. Reads use the public API (`rest-api.md`). Writes such as PRs and comments need `gh`, or the user posts them in the browser.

## Ground rules in Oscar
- Oscar removes `GH_TOKEN`, `GITHUB_TOKEN` and other `*_TOKEN` or `*_API_KEY` variables from the commands it runs. A token exported in Oscar's environment never reaches `gh`, `git` or `curl`. Rely on stored logins (gh's config or keyring, git's credential helper, SSH keys).
- Never ask the user to paste a token into the chat, and never print, `cat` or `echo` one. If a token is needed, the user enters it in their own terminal.
- `gh auth login` is interactive, and Oscar's commands have no terminal input. The user runs it themselves.

## Logging in (the user runs these in their own terminal)

```bash
gh auth login                       # interactive: GitHub.com -> HTTPS -> browser or token
gh auth login --web                 # opens the browser device flow directly
gh auth login --with-token < token.txt   # headless: token read from a file
gh auth setup-git                   # make git use gh's credentials for HTTPS
```

Scopes: `repo` covers private repositories, PRs and issues. Add `workflow` to edit `.github/workflows/*` files, and `read:org` for organization data. To add a scope later: `gh auth refresh -s workflow`.

Afterwards, verify with `gh auth status` and `gh api user --jq .login`.

## git without gh

**SSH key**, which the user creates if none exists:
```bash
ssh-keygen -t ed25519 -C "user@example.com"     # user runs it, sets a passphrase
cat ~/.ssh/id_ed25519.pub                        # user adds it at github.com/settings/keys
ssh -T git@github.com                            # expect "Hi <user>! You've successfully authenticated"
git remote set-url origin git@github.com:OWNER/REPO.git
```

**HTTPS with a personal access token**: the user configures a credential helper, `git config --global credential.helper store` (plain text on disk) or `cache --timeout=28800` (memory). The first push prompts for a username, and the token as the password. That push must happen in the user's terminal, because Oscar can't answer prompts.

Commits also need an identity: `git config user.name` and `git config user.email`. Check before committing. Don't invent values; ask the user.

## Troubleshooting

| Problem | Fix |
|---|---|
| `git push` asks for a password | GitHub disabled password auth. Use a token as the password, `gh auth setup-git`, or SSH |
| `remote: Permission to X denied` | Wrong account, or the token lacks `repo` scope. Check `gh auth status` |
| `fatal: Authentication failed` | Stale cached credentials: `printf 'protocol=https\nhost=github.com\n' \| git credential reject`, then log in again |
| `refusing to allow ... to create or update workflow` | The token lacks `workflow` scope: `gh auth refresh -s workflow` |
| `ssh: connect to host github.com port 22: Connection refused` | Use SSH over 443: in `~/.ssh/config` set `Host github.com`, `Hostname ssh.github.com`, `Port 443` |
| Several accounts | Separate SSH keys with host aliases in `~/.ssh/config`, or `gh auth switch` |
| A command hangs | It is waiting for input Oscar can't give. Hand the command to the user |
