---
name: codex
description: Delegate one-shot coding tasks to OpenAI's terminal agent.
version: 1.0.0
author: Oscar
license: MIT
metadata:
  tags: [coding-agent, delegation, openai, code-review, refactoring, cli]
  related_skills: [claude-code]
---

# Codex CLI (one-shot delegation)

Runs OpenAI's Codex CLI non-interactively from Oscar's `bash` with `codex exec "..."`: Codex works on the task inside a project directory under its own sandbox and exits with a final message. Oscar writes the prompt, runs the command, then verifies the result itself (diff, tests) before reporting. One-shot runs only; no interactive session or tmux.

## Requirements (check first)
1. **Oscar in host mode.** The system prompt states the mode. **This skill does not work in workspace mode:** the CLI and its credentials live outside the workspace and it needs network. In workspace mode, say so and use Oscar's own `task` tool or do the work directly.
2. **CLI installed:** `command -v codex && codex --version`.
3. **Logged in:** `codex login status` (recent versions), or an `OPENAI_API_KEY` in the environment (check with `test -n "$OPENAI_API_KEY" && echo set`, never print it), or an existing `~/.codex/auth.json` from the CLI's own login (check that it exists; do not read it). A missing API key alone does not mean Codex is logged out. If not logged in, the user runs `codex login` themselves.
4. **Flags for this version:** `codex exec --help`. Option names have changed across releases; trust the help output over this page.
5. **The user agrees to the cost** of runs on their OpenAI account or plan.
6. **A git repository:** Codex refuses to run outside one unless given `--skip-git-repo-check`. A clean or known `git status` makes review possible.

## When to Use
- The user asks to "use Codex", "let Codex fix this", or wants a second agent on a repo.
- An independent coding task (feature, refactor, tests, review) the user wants delegated to that tool.

Prefer doing the work directly, or Oscar's `task` tool, when the user has not asked for Codex.

## Procedure
1. Run the checks; record `git status --short`.
2. **Write the prompt** as a brief: goal, relevant files, constraints (no new dependencies, do not commit unless asked), and what "done" means.
3. **Pick the sandbox:**
   - review or analysis: `--sandbox read-only`;
   - changes inside the project: `--sandbox workspace-write` (the usual choice for building);
   - `--sandbox danger-full-access` only with the user's explicit consent, for example when Codex's Linux sandbox cannot start under Oscar (errors mentioning `bwrap`, user namespaces, `uid map` or `RTM_NEWADDR`). Use it only in a clean git tree and review the diff afterwards.
   Approving Oscar's `bash` command delegates every change Codex makes inside that scope; say so when asking.
4. **Run** with a generous `bash` `timeout_ms` (for example 900000 for 15 minutes; on timeout Oscar stops the whole process group):
   ```bash
   codex exec --sandbox workspace-write -C path/to/repo \
     --output-last-message "${TMPDIR:-/tmp}/codex-last.md" \
     "Add input validation to src/api/users.ts and extend its tests. Run the tests. Do not commit." < /dev/null
   ```
   `< /dev/null` keeps it from waiting on input. Add `--json` for machine-readable events (one JSON object per line) and `-m <model>` to choose a model.
5. **Read the final message** from the `--output-last-message` file.
6. **Verify yourself:** `git -C path/to/repo status --short`, `git diff --stat`, read the important hunks, run the tests. Do not report success from Codex's summary alone.
7. **Report** what changed, test results, and anything Codex said it could not do.
8. **Follow-up** in the same conversation: `codex exec resume --last "Also handle empty emails" < /dev/null` (check `codex exec --help` for the resume syntax in this version).

## Quick Reference
- Review a branch without changes: `codex exec --sandbox read-only "Review the changes in git diff main...HEAD for bugs and risky changes" < /dev/null`.
- Scratch work outside any repo: `mkdir -p scratch && cd scratch && git init -q && codex exec --sandbox workspace-write "..." < /dev/null`, or pass `--skip-git-repo-check`.
- Work in another directory without `cd`: `-C <dir>`.
- Machine-readable progress: `--json`; final answer to a file: `--output-last-message <file>`.

## Pitfalls
- `--full-auto` is an older shortcut; newer versions prefer an explicit `--sandbox workspace-write`.
- Sandbox start-up failures under a service or non-login context are about Codex's sandbox, not the task; report them and ask before switching to full access.
- Tasks larger than the timeout get killed midway; split them.
- Never put secrets in the prompt; prompt and repository content go to the provider.
- Several Codex runs in the same checkout collide; use separate `git worktree` directories for parallel tasks.
