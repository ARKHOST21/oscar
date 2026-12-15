# Batch runs

`oscar batch` runs many prompts with nobody watching: one session each, in
a temporary workspace of its own, results as JSON lines. For evaluations,
bulk edits of many small inputs, or collecting answers.

```bash
oscar batch prompts.jsonl --out results/            # one at a time
oscar batch prompts.jsonl --out results/ --workers 4
oscar batch prompts.jsonl --out results/ --approve auto --toolsets files,shell
oscar -m openrouter:openai/gpt-5.1 batch prompts.jsonl --out results/
```

## The prompts
One prompt per line, a JSON object or a JSON string:

```json
{"id": "q1", "prompt": "Summarise the attached changelog in three bullets."}
{"id": "q2", "task": "Write a haiku about rust."}
"What is the capital of Australia?"
```

`task`, `input` and `text` work as `prompt`. A line without an `id` gets its
line number. Ids must be unique; empty lines and lines starting with `//`
are skipped.

## Checking the work
A line may carry two shell commands of yours, so that a batch says whether
each task was solved and not only how the turn ended:

```json
{"id": "add", "prompt": "Fix add() in calc.py.", "setup": "printf 'def add(a, b):\\n    return a - b\\n' > calc.py", "check": "python3 -c 'import calc; assert calc.add(2, 3) == 5'"}
```

- `setup` runs in the prompt's workspace before the turn and makes the
  task's files. When it fails or runs out of time the turn does not run:
  the result is an `error`, and its `setup` says what happened.
- `check` runs in the same workspace after the turn. Exit status 0 is a
  pass (`"passed": true`); any other status, running out of time, or a
  check that could not be started is a fail (`"passed": false`).
- The check runs however the turn ended (`done`, `refused` or `error`), so
  a task the agent did not finish counts as failed instead of going
  missing. A prompt with a check has a result without `passed` only when
  its turn never ran (a failed setup, say).
- A command is over when it exits, and its exit status is what counts.
  Whatever it started and left running is stopped then: a check may start
  a server it needs, and a setup cannot leave one running for the turn.
- Each command is stopped after 120 seconds, with everything it started.
  `setup_timeout` and `check_timeout` set another limit for the line, in
  whole seconds (1 to 86400). A limit without its command is an error, as
  is an empty command: the batch does not start.

A task that changes files or runs commands needs `--approve auto`: with the
default `never` those calls are refused, the turn ends `refused` and the
check fails.

They are your commands, not the model's, and run on this machine: read
[safety](#safety) before running a prompts file you did not write. With
`--workspace` they run in that folder for every prompt, so a setup has to
cope with what earlier prompts left there.

## The results
`<out>/results.jsonl` gets one line per prompt as it finishes:

| Field | |
|---|---|
| `id`, `line`, `prompt` | which prompt |
| `outcome` | `done`; `refused` (a call needed an approval nobody could give); `error` |
| `text` | the final answer |
| `conversation` | the turn's messages: your prompt, the model's replies, tool calls and results |
| `tool_calls` | each call's name, arguments and whether it worked |
| `refused_calls` | what was refused, and why |
| `usage`, `cost_usd`, `turns` | tokens, cost and model calls |
| `session`, `workspace`, `model`, `provider` | where it ran |
| `started_at`, `finished_at`, `duration_ms`, `error` | |
| `passed` | with a `check`: whether it passed |
| `check` | how the check went: `exit_status` (none when it was stopped at its limit), `timed_out`, `duration_ms`, `output` (the last 4,000 characters of what it printed), and `error` when it could not be started |
| `setup` | the same for a setup that failed |

A line without `setup` and `check` gives the result it always did. Every
text is redacted like any reply. `<out>/summary.json` counts the outcomes
and adds up tokens and cost; when a prompt has a check, `checks` there
counts the results of this run as `passed`, `failed` and `unchecked` (a
result without `passed`). Each prompt is also an ordinary session titled
`batch <id>` (`oscar sessions`, `oscar -r <session>`).

**Resuming.** Run the same command again and the prompts that already have
a result are skipped; a batch stopped with Ctrl-C (or a crash) carries on
where it was. A prompt stopped half-way has no result and runs again; a
`setup` or `check` running at that moment is stopped with the batch.
`--retry-failed` runs the errors again too. A failed check is a result, not
an error: that prompt is not run again.

## Safety
Nobody is there to approve anything, so:
- **Approvals are `never`** by default: every call that needs approval is
  refused (reading files, searching and the like still work).
  `--approve auto` lets calls that are not dangerous run, each written to
  the audit log. The approval mode in `config.toml` does not count; only the
  flag does. `ask` and `smart` are refused for a batch.
- **Dangerous commands are refused** under `never` and `auto`.
  `--approve yolo` (or `--yolo`) on the command line runs them too, each
  written to the audit log as `yolo_approved`; a `yolo` in `config.toml`
  does not count either. What the policy refuses outright stays refused,
  and so does what still asks a person in that mode (changes to Oscar's own
  settings and the like, see [yolo](approvals-and-sandbox.md#yolo)).
- **Each prompt has its own empty temporary workspace**, removed afterwards
  (`--keep-workspaces` keeps them in `<out>/workspaces/<id>`). Your real
  workspace is used only when you name it with `--workspace` yourself, and
  then every prompt shares it. In host mode commands can still reach the
  machine, as always: the workspace is where they start, not a wall (use
  `--sandbox workspace` for that).
- Tools that need a person (`clarify`) are not offered, and **memory is
  left out** unless `--toolsets` names what to offer, so a batch does not
  write to what Oscar remembers about you. `--no-tools` takes more away.
- **`setup` and `check` are yours, not the model's.** They come from the
  prompts file, are not given to the model and cannot be changed by it.
  They run like a [`!` command](chat-and-tui.md#shell-mode) in the chats: on
  this machine, in the workspace folder, with `bash -c`, with no approval
  and outside the sandbox, whatever `--approve` and `--sandbox` say (without
  bash on this machine such a batch does not start). Secrets in Oscar's
  environment are not passed to them (variables ending in `_API_KEY`,
  `_TOKEN`, `_SECRET`, `_PASSWORD`, `_PASSPHRASE`), so a check cannot use
  one. A command naming Oscar's own data is refused, and each is written to
  the audit log as `user_command`. So run only a prompts file you would run
  as a script. A check that runs what the agent wrote (its tests, its
  program) runs that on this machine too, outside the sandbox. Such a
  program is stopped when the check ends, at the time limit or with the
  batch, unless it has put itself in a session of its own, as a daemon
  does.
- `setup` and `check` see the workspace folder, which is the agent's own in
  the `host`, `workspace` and `docker` modes (not what a command installed
  inside a container). In the `ssh` mode the agent works on another
  machine, so a batch with a `setup` or a `check` does not start there.

## Options
| | |
|---|---|
| `--out <dir>` | where results go (created; the same folder resumes) |
| `--workers N` | prompts at the same time, 1-16 (default 1) |
| `--approve never\|auto` | see [safety](#safety) |
| `--toolsets LIST` / `--no-tools LIST` | which tools or groups are offered ([toolsets](tools.md#toolsets)) |
| `--keep-workspaces` | keep each prompt's folder |
| `--retry-failed` | run the errors again |
| `--max-turns N` | model calls per prompt (default 50) |
| `-m provider:model` | the model, as for any command (a `moa:` preset works) |

The exit code is 0 when the batch ran (whatever each prompt's outcome),
130 when it was interrupted, 1 when it could not start.
