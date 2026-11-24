# Conventional Commits

Format: `type(scope): description`, in the imperative mood, lowercase, with no trailing period and about 72 characters at most.

## Types

| Type | When | Example |
|---|---|---|
| `feat` | New feature or capability | `feat(auth): add OAuth2 login flow` |
| `fix` | Bug fix | `fix(api): handle null response from /users` |
| `refactor` | Restructuring with no behavior change | `refactor(db): extract query builder` |
| `docs` | Documentation only | `docs: update API usage examples` |
| `test` | Adding or updating tests | `test(auth): cover token refresh` |
| `ci` | CI configuration | `ci: add Python 3.13 to the matrix` |
| `chore` | Maintenance, dependencies, tooling | `chore: bump pytest to 8.x` |
| `perf` | Performance improvement | `perf(search): index users.email` |
| `style` | Formatting only | `style: apply formatter to src/` |
| `build` | Build system or external dependencies | `build: switch to hatch` |
| `revert` | Reverts a previous commit | `revert: "feat(auth): add OAuth2 login flow"` |

The scope is optional: the area of the codebase (`auth`, `api`, `cli`, `parser`). If the repository's history uses a different convention, follow the history (`git log --oneline -20`).

## Breaking changes

Add `!` after the type or scope, and/or a `BREAKING CHANGE:` footer:

```
feat(api)!: require bearer tokens

BREAKING CHANGE: endpoints now require a Bearer token instead of the X-API-Key header.
```

## Body and footers

Leave a blank line after the subject, and wrap the body at 72 columns. Explain what changed and why, not how.

```
fix(auth): keep the ?next= target after login

The login handler always redirected to /dashboard and dropped the
query string. Validate ?next= against the allowed-hosts list and
redirect there when it is safe.

Closes #42
```

Footers:
- `Closes #42` or `Fixes #42` closes the issue when the commit or PR lands on the default branch;
- `Refs #42` links without closing;
- `Co-authored-by: Name <email>`.

## Quick decision

| Change | Type |
|---|---|
| Added something new | `feat` |
| Something was broken and now works | `fix` |
| Code reorganized, same behavior | `refactor` |
| Only tests touched | `test` |
| Only docs touched | `docs` |
| Pipelines changed | `ci` |
| Dependencies or tooling | `chore` (or `build`) |
| Made it faster | `perf` |
