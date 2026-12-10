# Building and tightening feedback loops

A loop is one command that goes red on the user's exact symptom and green once the bug is fixed. This file covers the catalogue of loop types, how to tighten a loop, flaky bugs, servers, browser checks and bisecting, with notes for host mode and the workspace sandbox.

## Loop types, roughly in order of preference

1. **A failing test** at the seam that reaches the bug: unit, integration or end-to-end. This is the best kind, because it becomes the regression test.
   ```bash
   python3 -m pytest tests/test_module.py::test_name -x -q
   cargo test parser::tests::empty_input -- --nocapture
   go test ./pkg/parse -run TestEmpty -count=1
   ```
2. **A CLI run with fixture input**, diffing the output against what's expected:
   ```bash
   ./target/debug/tool < fixtures/case.txt > /tmp/out.txt 2>&1; diff -u fixtures/expected.txt /tmp/out.txt
   ```
3. **An HTTP request** for web code.
   - *Host mode:* run the dev server (see "Servers" below) and hit it with `curl -sS -i localhost:PORT/path`. Assert on the status code and the specific field, not "it returned something".
   - *Workspace sandbox:* there is no network, not even loopback. Use the framework's in-process test client instead (Flask `app.test_client()`, FastAPI `TestClient`, Django's test `Client`, axum `Router::oneshot`, Go `httptest`). If the bug only appears over a real socket, write a script for the user to run.
4. **A browser-level check**, for bugs that only show in the rendered page. See "Browser checks" below. Without the `browser` tool, in host mode a Playwright or Puppeteer script the project already has can assert on the DOM, console or network and be the loop. Otherwise script exactly what the user should click and what to report.
5. **Replaying a captured input**: request payload, HAR file, event log, queue message, webhook body. Save it as a fixture and feed it to the smallest code path that consumes it.
6. **A throwaway harness** that boots the smallest slice of the system and calls the failing path directly.
7. **A property or fuzz loop** when the output is intermittently wrong over a broad input space (Hypothesis, proptest, `go test -fuzz`).
8. **Bisecting** when the bug appeared between two known states (below).
9. **A differential loop** comparing old and new versions, two configs, two providers or two datasets: run both and diff the results.
10. **A scripted human step**, as a last resort. Write down exactly what to do and what to report back, so the loop stays structured.

## Tightening a loop

- **Faster:** cache setup, narrow the scope (one test, one file, one input), skip unrelated initialization.
- **Sharper:** assert the exact symptom (the wrong value, the specific error message), not generic success or "no crash".
- **Deterministic:** pin time (freeze the clock), seed randomness, use a fresh temp directory per run, stub external services.

## Flaky bugs

The first goal is a higher reproduction rate, not perfection. A 50% flake is debuggable; a 1% flake usually isn't.

```bash
for i in $(seq 100); do python3 -m pytest -q tests/test_flake.py::test_name >/dev/null 2>&1 || { echo "failed on run $i"; break; }; done
```

To raise the rate: run in parallel (`pytest -n 8` if xdist is installed), add CPU or IO stress, shrink timeouts, inject `sleep` at suspected race points, or run under `taskset -c 0` to force interleavings. Commands stop after 2 minutes by default, so pass a larger `timeout_ms` for long repetition loops.

## Servers (host mode)

Start the server so the command can return, check it, and stop it when done:

```bash
(nohup python3 -m myapp --port 8000 >/tmp/myapp.log 2>&1 & echo $! >/tmp/myapp.pid)
sleep 2; curl -sS -i localhost:8000/health | head -5; tail -20 /tmp/myapp.log
kill "$(cat /tmp/myapp.pid)"
```

A plain `&` without `nohup` and redirected output keeps the command from returning until the timeout kills it. Oscar does not track background processes, so stop every one you start. If the user already runs a dev server, use theirs and don't start a second one on the same port.

## Browser checks

The optional `browser` tool (a real Chromium; `oscar doctor` shows whether it is on) reproduces a symptom in the rendered page. Every call asks for approval and each step is a separate call, so it confirms a bug and its fix; it is not a loop to run a hundred times. Once the steps are known, turn them into a test if the project has a browser test setup.

- It opens only `http(s)` URLs, and refuses localhost and private addresses unless the user has set `BROWSER_ALLOW_PRIVATE=true`. A dev server on this machine needs that setting; a server started inside the workspace sandbox is not reachable at all.
- Catch errors from the first load: before `open`, call `cdp` with method `Page.addScriptToEvaluateOnNewDocument` and params `{"source": "window.__errs=[];addEventListener('error',e=>__errs.push(String(e.message)));addEventListener('unhandledrejection',e=>__errs.push('rejection: '+e.reason))"}`. It stays for every later page in that tab.
- Reproduce with `open`, `snapshot` (numbered elements), `click`, `fill`, `press`. Snapshot again after the page changes: the numbers are reassigned.
- Assert with `js`, on the exact symptom: an element's text (`document.querySelector('#total').textContent`), `location.href`, `window.__errs`, a value from the app's state. `text` reads what the user sees.
- Network failures: `js` `performance.getEntriesByType('resource').filter(r => r.responseStatus >= 400).map(r => [r.name, r.responseStatus])` (Chromium fills `responseStatus` for most requests).
- `screenshot` writes an image into the workspace; a model that sees images also gets it back as a picture, otherwise it is for the user.

Run the same steps before and after the fix, and record them in the report so the user can repeat them.

## Bisecting

**Host mode:** `git bisect` works (each git command asks for approval). Write `bisect.sh`, which exits 0 when good, 1 when bad and 125 to skip an untestable commit, then:

```bash
git bisect start BAD_SHA GOOD_SHA
git bisect run ./bisect.sh
git bisect log | tail -5
git bisect reset                 # always: returns to the original branch
```

Make sure the working tree is clean first, or bisect will refuse or carry the changes along. Ask the user before you stash anything.

**Workspace sandbox** (`.git` is read-only): test revisions by exporting each one, all within a single command:

```bash
git rev-list --first-parent --reverse GOOD_SHA..BAD_SHA | head -40           # candidates
R=$(mktemp -d) && git archive MID_SHA | tar -x -C "$R" && cd "$R" \
  && python3 -m pytest -q tests/test_x.py::test_case; echo "exit $?"
```

Pick the middle candidate, test it, and halve the range each time. The export contains only tracked files, so link dependencies that live only in the workspace if needed. Or give the user `bisect.sh` and the `git bisect run` commands to run themselves.

## Temporary instrumentation

Tag every temporary log line with a unique marker, for example `[DEBUG-a4f2]`, so one search finds them all:

```bash
rg -n 'DEBUG-a4f2'             # before finishing: must print nothing
```
