---
name: claude-code
description: Delegate one-shot coding tasks to the Claude Code CLI.
version: 1.0.1
author: Oscar
license: MIT
metadata:
  tags: [coding-agent, delegation, claude-code, code-review, refactoring, cli]
  related_skills: [codex]
---

# Claude Code (one-shot delegation)

Runs Anthropic's Claude Code CLI non-interactively from Oscar's `bash` (`claude -p "..."`): Claude Code works on the task in a project directory, edits files and runs commands under its own permission rules, prints a result, and exits. Oscar prepares the prompt, runs the command, then checks the outcome itself (diff, tests) before reporting. No tmux and no interactive session: one-shot runs only.

## Requirements (check first)
1. **Oscar in host mode.** The system prompt states the mode. **This skill does not work in workspace mode:** the CLI and its login live outside the workspace and it needs network. In workspace mode, say so and use Oscar's own `task` tool or do the work directly.
2. **CLI installed:** `command -v claude && claude --version` (it is often in `~/.local/bin`).
3. **Logged in, and how:** `claude auth status --text` says whether Claude Code uses a Claude plan (Pro, Max, Team, Enterprise) or an API key, and an `ANTHROPIC_API_KEY` in the environment takes precedence over a plan (check that it is set without printing it: `test -n "$ANTHROPIC_API_KEY" && echo set`). Note which it is: it decides what the cost means (step 7). If Claude Code is not logged in at all, the user must run `claude` once interactively; Oscar cannot complete a browser login.
4. **The user agrees to the cost:** with an API key (or Bedrock, Vertex, Foundry) runs are billed per token; on a Claude plan they count against the plan's usage limits instead. Ask before the first run in a session and propose a budget cap.
5. **A project directory,** ideally a git repository with a clean or known state, so changes can be reviewed with `git diff`.

Flags change between versions; confirm with `claude --help` when in doubt.

## When to Use
- The user asks to "have Claude Code do it", "ask Claude Code to review", or wants a second agent on a repo.
- An independent coding task (feature, refactor, test writing, review) the user wants delegated to that tool specifically.
- A structured extraction over a codebase where Claude Code's own file tools help (`--json-schema`).

Prefer doing the work directly, or Oscar's `task` tool, when the user has not asked for Claude Code: no extra cost and no external dependency.

## Procedure
1. Run the checks above; note `git status --short`.
2. **Write the prompt** like a brief for a colleague: the goal, relevant files, constraints (style, no new dependencies, do not commit unless asked), and what "done" means (for example "tests in `tests/api` pass").
3. **Pick permissions.** In `-p` mode nobody can answer a permission prompt, so anything not allowed is refused:
   - review or analysis only: `--permission-mode plan` or `--allowedTools "Read Grep Glob"`;
   - edits: `--permission-mode acceptEdits`, plus the specific commands it may run, for example `--allowedTools "Bash(npm test *)" "Bash(git diff *)"`;
   - avoid `--dangerously-skip-permissions` / `bypassPermissions` unless the user explicitly asks and the directory is disposable.
   Approving Oscar's `bash` command delegates every edit Claude Code then makes inside that scope; say so when asking.
4. **Run** from the project directory with a generous `bash` `timeout_ms` (for example 900000 for 15 minutes; on timeout Oscar stops the whole process group):
   ```bash
   claude -p "Add input validation to src/api/users.ts and extend tests/api/users.test.ts. Do not commit." \
     --output-format json --permission-mode acceptEdits --allowedTools "Bash(npm test *)" \
     --max-budget-usd 3 < /dev/null > "${TMPDIR:-/tmp}/claude-run.json"
   ```
   `< /dev/null` keeps it from waiting on input.
5. **Read the result:**
   ```bash
   python3 -c "import json,os; d=json.load(open(os.path.join(os.environ.get('TMPDIR','/tmp'),'claude-run.json'))); print(d.get('subtype'), d.get('is_error'), d.get('total_cost_usd'), d.get('session_id')); print(d.get('result',''))"
   ```
   `subtype` is `success` or an error kind (for example a budget or turn limit).
6. **Verify yourself:** `git status --short`, `git diff --stat`, read the important hunks, run the tests. Do not report success from Claude Code's own summary alone.
7. **Report** what changed, test results, cost, and the session id for follow-ups. Claude Code fills in `total_cost_usd` on every sign-in: with an API key it is what was billed; on a Claude plan it is only what the tokens would have cost at API prices, and nothing is charged. Say which, for example "≈ $1.20 at API prices, counted against your Claude plan", never just "$1.20 spent" on a plan.
8. **Follow-up** in the same conversation: `claude -p "Now also handle empty emails" --resume <session_id> ...`, or `--continue` for the most recent session in this directory.

## Quick Reference
- Analysis of known content (no tools needed): `git diff main...HEAD | claude -p "Review this diff for bugs and risky changes" --output-format text` (stdin is the diff here, so no `/dev/null`).
- Structured output: `--output-format json --json-schema '{"type":"object","properties":{"files":{"type":"array","items":{"type":"string"}}},"required":["files"]}'`; read the `structured_output` field.
- Live progress: `--output-format stream-json --verbose` (one JSON event per line).
- Model and effort: `--model sonnet|opus|<full name>`, `--effort low|medium|high`, `--fallback-model <model>`.
- Extra instructions: `--append-system-prompt "..."`; extra directories: `--add-dir ../shared`.
- No saved session: `--no-session-persistence`. Minimal startup for scripts: `--bare` (API key only; skips hooks, plugins and CLAUDE.md discovery).
- Tool names for allow/deny lists: `Read`, `Edit`, `Write`, `Glob`, `Grep`, `Bash`, `Bash(git *)`, `WebFetch`, `WebSearch`, `mcp__<server>__<tool>`.

## Pitfalls
- Put the prompt right after `-p`: `--allowedTools` and `--add-dir` take several values and would swallow a prompt placed after them.
- Permission denials show up in the result text as work not done; widen `--allowedTools` narrowly instead of bypassing permissions.
- Very low `--max-budget-usd` values fail immediately because the first request already costs something; start around 1-3 USD for small tasks. On a Claude plan the cap is measured in the same API-price estimate, so it still limits how much of the plan one run uses.
- Slash commands (like `/review`) are interactive-only; describe the task in words.
- `--continue` picks the latest session for the current directory; run follow-ups from the same place.
- A task too large for the timeout gets killed midway; split it into smaller runs.
- Never put secrets into the prompt; the prompt and repository content go to the provider.
- Claude Code reads `CLAUDE.md` and project settings in the directory; they shape its behavior, so mention them when results look odd.
