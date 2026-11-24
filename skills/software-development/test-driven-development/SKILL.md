---
name: test-driven-development
description: Red-green-refactor: write a failing test before the code.
version: 1.1.0
author: Oscar
license: MIT
metadata:
  tags: [testing, tdd, quality, red-green-refactor]
  related_skills: [systematic-debugging, requesting-code-review]
---

# Test-Driven Development (TDD)

Write the test first. Watch it fail. Write the minimum code to make it pass.

**Core principle:** if you didn't watch the test fail, you don't know whether it tests the right thing.

## When to Use

Always for new features, bug fixes, refactoring and behavior changes.

Exceptions need the user's agreement: throwaway prototypes (see `spike`), generated code, configuration files.

Thinking "skip TDD just this once"? That's a rationalization.

## The Iron Law

```
NO PRODUCTION CODE WITHOUT A FAILING TEST FIRST
```

Wrote code before the test? Discard it and start over. Don't keep it as a "reference", and don't adapt it while writing the tests. Implement fresh from the tests.

In Oscar, create a `checkpoint` (for example `tdd-start`) before you begin. Discarding then means restoring it. A restore puts back the snapshot's file contents, but files created since remain, so remove those explicitly. Each removal asks for approval. In host mode, in a git repository where the only uncommitted changes are yours, `git restore <files>` does the same job for tracked files.

## Red-Green-Refactor

### RED: write one failing test

Write one minimal test showing what should happen.

Good:
```python
def test_retries_failed_operation_three_times():
    attempts = 0
    def operation():
        nonlocal attempts
        attempts += 1
        if attempts < 3:
            raise RuntimeError("fail")
        return "success"

    assert retry_operation(operation) == "success"
    assert attempts == 3
```
It has a clear name, exercises real behavior, and tests one thing.

Bad:
```python
def test_retry_works():
    mock = MagicMock(side_effect=[Exception(), Exception(), "success"])
    assert retry_operation(mock) == "success"   # retry count? timing?
```
The name is vague, and it tests the mock rather than the code.

Requirements:
- One behavior per test. If the name contains "and", split it.
- A name that describes behavior, not implementation.
- Real code, not mocks, unless a mock is truly unavoidable.

### Verify RED: watch it fail

**Mandatory.** Run only the new test:

```bash
python3 -m pytest tests/test_feature.py::test_specific_behavior -q   # Python
cargo test specific_behavior                                         # Rust
go test ./pkg/... -run TestSpecificBehavior                          # Go
npx jest -t "specific behavior"                                      # JS (if installed)
```

Confirm three things: the test **fails** (rather than erroring on a typo), the failure message is the one you expected, and it fails because the feature is missing.
- **Passes immediately?** You're testing existing behavior. Fix the test.
- **Errors?** Fix the error and re-run until it fails for the right reason.

If the test runner isn't available, say so. Don't pretend a test ran. In host mode, tests run with the user's own toolchain; installing a missing runner asks for approval, so get the user's agreement first. In the workspace sandbox there is no network: the runner and dependencies must already be in the workspace or under the host's `/usr`.

### GREEN: minimal code

Write the simplest code that passes the test, and nothing more.

```python
def add(a, b):
    return a + b          # good: nothing extra

def add(a, b):
    result = a + b
    logging.info(f"Adding {a} + {b} = {result}")   # bad: unrequested extras
    return result
```

Don't add features, refactor other code, or "improve" beyond the test. In GREEN it's fine to hardcode, copy-paste or skip edge cases; REFACTOR and later tests will fix that.

### Verify GREEN: watch it pass

**Mandatory.** Run the new test, then the whole suite:

```bash
python3 -m pytest tests/test_feature.py::test_specific_behavior -q
python3 -m pytest -q
```

Confirm the test passes, the other tests still pass, and the output is clean, with no new warnings.
- **The test fails?** Fix the code, not the test.
- **Other tests fail?** Fix the regressions now.

### REFACTOR: clean up

Only after green: remove duplication, improve names, extract helpers, simplify expressions. Keep the tests green throughout and add no behavior. If a test fails during refactoring, undo the last step and take a smaller one.

### Repeat

Write the next failing test for the next behavior, one cycle at a time.

## Avoid horizontal slices

Don't write all the tests first and then all the implementation. Tests designed before the implementation has taught you anything about the interface come out brittle.

```text
WRONG:  RED: test1, test2, test3   ->  GREEN: impl1, impl2, impl3
RIGHT:  test1 -> impl1,  test2 -> impl2,  test3 -> impl3
```

Each cycle is a tracer bullet: one end-to-end slice of behavior that proves the path works and grounds the next test in what you just learned.

## Why order matters

- **"I'll write tests after to verify it works."** Tests written afterwards pass immediately, which proves nothing. They may test the wrong thing or the implementation, and you never saw them catch a bug.
- **"I already tested the edge cases by hand."** Manual testing leaves no record, can't be re-run, and is easy to skip under pressure.
- **"Deleting hours of work is wasteful."** That's the sunk-cost fallacy. The waste is keeping code you can't trust.
- **"Tests after achieve the same goals."** Tests written afterwards answer "what does this do?" Tests written first answer "what should this do?" Tests written afterwards are biased by the implementation.

## Common rationalizations

| Excuse | Reality |
|---|---|
| "Too simple to test" | Simple code breaks, and the test takes 30 seconds. |
| "I'll test after" | A test that passes immediately proves nothing. |
| "Already tested manually" | Ad hoc isn't systematic, and it can't be re-run. |
| "Keep it as reference" | You'll adapt it, which is testing afterwards. Discard it. |
| "Need to explore first" | Fine: spike, throw the spike away, then start with TDD. |
| "Hard to test" | Listen to the test. Hard to test means hard to use. |
| "TDD slows me down" | Debugging untested code is slower. |
| "Existing code has no tests" | Add tests for the code you touch. |

## Red flags: discard and restart

- Code before the test, or tests added "later".
- A test that passes on its first run.
- You can't explain why the test failed.
- "Just this once", "this case is different", "I'm being pragmatic".
- "I already spent hours on it."

## Verification checklist

Before calling the work done:
- [ ] Every new function or method has a test.
- [ ] You watched each test fail before implementing.
- [ ] Each failed for the expected reason (feature missing, not a typo).
- [ ] You wrote only enough code to pass each test.
- [ ] All tests pass and the output is clean.
- [ ] Tests use real code; mocks only where unavoidable.
- [ ] Edge cases and error paths are covered.

If you can't tick every box, TDD was skipped. Say so, or start over.

## When stuck

| Problem | Do this |
|---|---|
| Don't know how to test it | Write the API you wish existed, starting with the assertion. Ask the user. |
| The test is too complicated | The design is too complicated. Simplify the interface. |
| Everything needs mocking | The code is too coupled. Inject dependencies. |
| Setup is huge | Extract helpers. Still huge? Simplify the design. |

## In Oscar

- Run tests with `bash` at every step (RED, GREEN, full suite) and quote the relevant output lines in your report.
- To delegate an implementation with `task`, put the discipline into the brief, because the helper sees none of this conversation:
  ```text
  Implement <feature> with strict TDD:
  1. Write one failing test. 2. Run it and confirm it fails for the expected reason.
  3. Write the minimum code to pass. 4. Run it, then the full suite. 5. Refactor while green.
  Repeat per behavior. Report each test with its red and green output.
  Test command: <command>. Relevant files: <paths>.
  ```
- For bugs, combine this with `systematic-debugging`: write a failing test that reproduces the bug, find the root cause, fix it, and keep the test as the regression guard. Never fix a bug without a test.

## Testing anti-patterns
- **Testing the mock.** Mocks may verify interactions. They must not replace the code under test.
- **Testing implementation details.** Assert results and behavior, not internal calls.
- **Testing only the happy path.** Cover edge cases, errors and boundaries.
- **Brittle tests.** Tests should survive refactoring that keeps behavior.

## Final rule

```
Production code -> a test exists and was seen failing first
Otherwise       -> not TDD
```

No exceptions without the user's explicit permission.
