---
name: systematic-debugging
description: Find the root cause with a tight repro before any fix.
version: 1.2.1
author: Oscar
license: MIT
metadata:
  tags: [debugging, troubleshooting, root-cause, investigation]
  related_skills: [test-driven-development, requesting-code-review, spike]
---

# Systematic Debugging

Random fixes waste time and create new bugs, and quick patches hide the real problem.

**Core principle:** find the root cause before attempting any fix. A fix for the symptom alone is a failure.

## The Iron Law

```
NO FIXES WITHOUT ROOT CAUSE INVESTIGATION FIRST
```

Until Phase 1 is complete, do not propose fixes.

## The Feedback Loop Rule

The feedback loop is the debugging work. Before reading code to build a theory, create or find a **tight** command that goes red on the user's exact symptom and green once the bug is fixed. A tight loop is fast, deterministic, runnable by you, and specific to this bug. "Doesn't crash" is not specific enough.

When a clean repro is hard, spend extra effort on the loop: guessing without one is the failure this skill exists to prevent.

## When to Use

Any technical problem: test failures, production bugs, unexpected behavior, performance problems, build failures, integration issues.

Especially when:
- you're under time pressure (emergencies make guessing tempting);
- "one quick fix" seems obvious;
- you have already tried a fix, or a previous fix didn't work;
- you don't fully understand the issue.

## The Four Phases

Complete each phase before starting the next.

---

## Phase 1: Root Cause Investigation

### 1. Read the error carefully
- Don't skip errors or warnings. They often contain the answer.
- Read stack traces completely. Note files, line numbers and error codes.
- Find the message's source: `rg -n "exact error text"`, then `read_file` around the hit.

### 2. Build a tight feedback loop
- Can one command trigger the user's exact symptom?
- Does it fail for this bug, and only pass once the bug is fixed?
- Is it fast and deterministic? For a flaky bug, raise the reproduction rate first (a 50% flake is debuggable).
- If you can't reproduce it, gather more data rather than guessing.

Ways to build a loop, roughly in this order: a failing test at the seam that reaches the bug; a CLI run on fixture input diffed against expected output; an HTTP request to a dev server (host mode) or the framework's in-process test client (workspace sandbox); replaying a captured payload or log; a throwaway harness; a property or fuzz loop; bisecting between a good and a bad revision; a differential run of two versions or configs. A scripted human step is the last resort. Then tighten the loop: make it faster, assert the exact symptom, and make it deterministic.

The full catalogue, the server recipe, browser checks, flaky-bug tactics and bisecting in both modes: `skill_view name=systematic-debugging file=references/feedback-loops.md`.

```bash
python3 -m pytest tests/test_module.py::test_name -x -q        # one failing test
python3 scripts/repro_bug.py fixtures/case.json                 # scripted repro
```

Commands stop after two minutes by default; pass a larger `timeout_ms` for long loops.

### 3. Check recent changes

```bash
git log --oneline -15
git diff HEAD                                   # uncommitted changes
git log -p --follow -- src/problem_file.py | head -150
git log -S 'suspicious_symbol' --oneline        # when a symbol appeared or vanished
```
Also check new dependencies, lockfile changes and config changes.

### 4. Gather evidence in multi-component systems

When the system has several parts (API, service, database; or CI, build, deploy), instrument each boundary **before** proposing fixes:
- log what enters and leaves each component;
- verify that environment and config propagate;
- check the state at each layer.

Run once to see **where** it breaks, then investigate that component.

### 5. Trace the data flow

When the error is deep in a call stack:
- Where does the bad value originate, and what called this function with it?
- Keep tracing upstream to the source. Fix it there, not where it surfaced.

```bash
rg -n "function_name\(" src/                  # callers
rg -n "variable_name\s*=" src/                # assignments
rg -n --type py "def function_name" .         # definition
```

### Phase 1 checklist
- [ ] Error messages fully read and understood
- [ ] A tight loop exists and has been run at least once
- [ ] The loop asserts the user's exact symptom, not a nearby failure
- [ ] The loop is deterministic, or reproduces a flaky bug often enough
- [ ] Recent changes reviewed
- [ ] Evidence gathered (logs, state, data flow)
- [ ] Problem isolated to a specific component
- [ ] Root-cause hypotheses can be stated and tested

**STOP:** don't start Phase 2 until you understand **why** it happens.

---

## Phase 2: Pattern Analysis

### 0. Minimize the reproduction
Once the loop is red, shrink the scenario. Cut inputs, callers, config, data and steps **one at a time**, re-running after each cut. You're done when removing anything else turns the loop green. A minimal repro narrows the hypotheses and often becomes the regression test.

### 1. Find working examples
Find similar code in the same codebase that works (`rg` for the pattern). What does it do that the broken code doesn't?

### 2. Compare against references
If you're implementing a known pattern, read the reference implementation completely, every line. If it lives online, find it with `web_search` and read it with `web_fetch`, or ask the user where it is.

### 3. List every difference
Between the working and broken versions, list each difference, however small. Don't assume "that can't matter".

### 4. Understand the dependencies
Which components, settings, environment variables and assumptions does this code rely on?

---

## Phase 3: Hypothesis and Testing

### 1. Form ranked, falsifiable hypotheses
- Write 3 to 5 plausible hypotheses before testing any one of them.
- Rank them by likelihood and by how cheap they are to falsify.
- State each prediction: "If X is the cause, then changing Y should make Z happen."
- Drop or sharpen any hypothesis without a testable prediction.

If the user is around, show the ranked list first. Their domain knowledge may re-rank it instantly.

### 2. Test minimally
- Probe the top hypothesis with the smallest possible change, one variable at a time.
- Prefer a REPL or debugger to scattered prints.
- Tag every temporary log line with a unique marker such as `[DEBUG-a4f2]`, so `rg -n 'DEBUG-a4f2'` finds them all for cleanup.

### 3. Verify before continuing
- If it's confirmed, go to Phase 4.
- If not, form a new hypothesis. Don't stack fixes.

### 4. When you don't know
Say "I don't understand X." Don't pretend. Ask the user, or research further.

---

## Phase 4: Implementation

### 1. Create a failing test case
Use the simplest automated reproduction possible, and have it **before** fixing. Follow `test-driven-development`. Take a `checkpoint` first so experiments are easy to undo.

### 2. Implement a single fix
Address the root cause with one change at a time. No "while I'm here" improvements, no bundled refactoring.

### 3. Verify the fix
```bash
python3 -m pytest tests/test_module.py::test_regression -q    # the regression test
python3 -m pytest -q                                          # the whole suite
```
Remove every `[DEBUG-...]` line afterwards.

### 4. If the fix doesn't work: the rule of three
- **Stop** and count the fixes you have tried.
- Fewer than three: return to Phase 1 with the new information.
- **Three or more: stop and question the architecture.** Don't attempt a fourth fix without discussing it with the user.

### 5. When three or more fixes have failed
Signs of an architectural problem: each fix reveals new shared state or coupling, needs a large refactor, or creates symptoms elsewhere.

Ask whether the pattern is sound or you are continuing out of inertia, and discuss it with the user: this is a wrong design, not a failed hypothesis.

---

## Red flags: stop and return to Phase 1

- "Quick fix for now, investigate later."
- "Just try changing X and see."
- "Change several things, then run the tests."
- "Skip the test, I'll check by hand."
- "It's probably X, let me fix that."
- "I don't fully understand, but this might work."
- Listing fixes before tracing the data flow.
- **"One more fix attempt" after two or more failures.**
- **Each fix reveals a new problem in a different place.**

## Common rationalizations

| Excuse | Reality |
|---|---|
| "Issue is simple, no process needed" | Simple bugs have root causes too, and the process is quick for them. |
| "Emergency, no time" | Systematic work is faster than thrashing. |
| "I'll write the test after the fix works" | Untested fixes don't stick. |
| "The reference is long, I'll adapt it" | Partial understanding guarantees bugs. |
| "I see the problem" | Seeing the symptom is not understanding the cause. |

## Tools in Oscar
- `rg` through `bash` for error strings, callers and patterns; `read_file` for code with line numbers.
- `bash` to run the loop, tests and git history. In host mode it also has network, dev servers and `git bisect`. In the workspace sandbox it is offline and `.git` is read-only. `references/feedback-loops.md` covers both.
- `web_search` to find docs, issues or an exact error message, `web_fetch` to read them (both need approval; if search is off, ask for URLs).
- `browser`, if available, for bugs that only show in a rendered page (`references/feedback-loops.md`).
- `checkpoint`: use `create` before experiments and `restore` to undo them. Files created after the snapshot stay.
- `task` to delegate an investigation to a helper with a self-contained brief, for example: "Follow systematic debugging: reproduce `<exact command>`, trace the data flow to the root cause, and report findings with file:line evidence. Do NOT fix anything. Error: <full error>." The helper sees none of this conversation.
- `memory` to record a hard-won root cause that will matter again (an environment quirk, a misleading error message).
