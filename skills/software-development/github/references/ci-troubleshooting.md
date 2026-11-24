# CI troubleshooting

How to find out why a check failed, the common failure patterns, and what to do about each.

## Getting the failure

With `gh` (host mode, logged in):
```bash
gh pr checks N                                       # which checks failed
gh run list --branch "$(git branch --show-current)" --limit 5
gh run view RUN_ID                                 # jobs and steps
gh run view RUN_ID --log-failed | tail -150        # only the failed steps' logs
gh run view RUN_ID --job JOB_ID --log | rg -n -i 'error|failed|panic' | head -50
```

Without a login (public repositories):
- `https://api.github.com/repos/{o}/{r}/commits/{sha}/check-runs` gives each check and its conclusion;
- `https://api.github.com/repos/{o}/{r}/actions/runs/{id}/jobs` gives jobs and **steps** with their conclusions, so you know which step failed;
- `https://api.github.com/repos/{o}/{r}/check-runs/{check_run_id}/annotations` gives error annotations with file and line;
- `https://github.com/{o}/{r}/actions/runs/{id}` is the run page as text: status, jobs, durations, annotations.

Full logs require authentication. Ask the user to paste the failing step's output if the annotations aren't enough.

Read the log from the **first** error, not the last line. Later errors are often consequences.

## Failure patterns

**Tests**
```
FAILED tests/test_foo.py::test_bar - AssertionError
E       assert 42 == 43
thread 'parser::tests::empty' panicked at src/parser.rs:88
```
Read the failing test and the code it covers. Decide whether the assertion is stale (the behavior changed on purpose, so update the test) or the logic is wrong (fix the code). A `ModuleNotFoundError` or missing crate usually means a dependency missing in CI, not a logic bug.

**Lint and formatting**
```
src/auth.py:45:1: E302 expected 2 blank lines, got 1
error: would reformat src/utils.py
Diff in src/main.rs at line 12
```
Run the same tool locally with the CI's arguments (`ruff check`, `black --check`, `cargo fmt --check`, `eslint`), fix it, and re-run. Match the tool version from the CI config if output differs.

**Type checking**
```
src/api.py:23: error: Argument 1 to "process" has incompatible type "str"; expected "int"
error[E0308]: mismatched types
```
Read the line and the function signature. Fix the types or the call. Use `# type: ignore` only as a last resort, with a reason.

**Build and dependencies**
```
ERROR: Could not find a version that satisfies the requirement foo==1.2.3
npm ERR! Could not resolve dependency
error: failed to select a version for the requirement
```
Check the manifest and lockfile. Compare the CI toolchain version (from the workflow file) with the local one.

**Permissions and secrets**
```
Error: Resource not accessible by integration
fatal: could not read Username for 'https://github.com'
403 Forbidden
```
The workflow may need a `permissions:` block, or a secret is missing. Secrets are withheld from PRs coming from forks by design. These need the repository owner, so report them to the user rather than working around them.

**Timeouts**
```
The job running on runner ... has exceeded the maximum execution time
Error: The operation was canceled.
```
Find the step that hung: an infinite loop, a test waiting on the network, a deadlock. Fix the cause. Raise `timeout-minutes` only if the work is legitimately longer.

**Containers**
```
COPY failed: file not found in build context
failed to solve: ... not found
```
Check the Dockerfile paths against the repository and `.dockerignore`, and the base image tag.

## Decision tree

```
CI failed
├── test       -> stale assertion: update the test | logic bug: fix the code | import error: dependency
├── lint       -> run the formatter or linter locally, fix
├── types      -> fix the types or the call
├── build      -> missing dependency or version conflict: fix the manifest or lockfile
├── permission -> workflow permissions or secrets: needs the user
└── timeout    -> find the hung step: may need the user
```

## Is it ours?

Before fixing, check whether the same check fails on the default branch: `gh run list --branch main --limit 5`, or the base commit's check runs. A failure that already exists there is not caused by this branch. Say so, and don't silently fix unrelated breakage inside the PR without agreement.

## After the fix

```bash
git add FILES && git commit -m "fix(ci): <what>" && git push
timeout 110 gh pr checks --watch --interval 15 || gh pr checks
gh run rerun RUN_ID --failed       # only for a genuine flake, once
```

In the workspace sandbox, hand the commit and push to the user (`pr-workflow.md`, Hand-off).
