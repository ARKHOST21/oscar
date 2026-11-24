# Pi-side adapter

One file: `oscar.ts`. It registers a Pi tool named `oscar` that delegates a
self-contained task to the Oscar runtime.

This is the only place where Pi's protocol and Oscar's protocol meet. It
contains no planning, no retries, and no approvals of its own — see the
harness protocol in `docs/harness.md`.

## Run it

```bash
# from a directory where `oscar` is on PATH
pi -e /path/to/OscarAgent/contrib/pi-adapter/oscar.ts \
   --no-builtin-tools --tools oscar \
   -p "Use the oscar tool with the task: read demo.txt and say what it contains."
```

Environment:

| Variable | Purpose |
|---|---|
| `OSCAR_BIN` | Path to the `oscar` binary (default: `oscar` on PATH) |
| `OSCAR_TIMEOUT_MS` | Hard cap for one task (default 600000) |

Approvals: Oscar raises `approval.request`; the adapter calls
`ctx.ui.confirm`. If Pi has no UI (`ctx.hasUI` false), the adapter answers
`deny` — fail closed, same as Oscar's own timeout behaviour.

## Install permanently

```bash
cp contrib/pi-adapter/oscar.ts ~/.pi/agent/extensions/oscar.ts
```

or add its path to `extensions` in Pi's `settings.json`.

## What the adapter does *not* do

- It does not read Oscar's files, database, or skills.
- It does not relay Pi's conversation to Oscar; the `task` string is all Oscar sees.
- It does not widen confinement, approve escalation, or bypass policy.
