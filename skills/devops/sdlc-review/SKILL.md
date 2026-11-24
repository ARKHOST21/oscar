---
name: sdlc-review
description: Verify handed-off work against its spec; give a verdict.
version: 1.2.0
author: Oscar
license: MIT
metadata:
  tags: [review, quality, verification, acceptance]
  related_skills: [requesting-code-review, github, systematic-debugging]
---

# SDLC Review

Independently verify work that has been handed over for review against its original specification. The handover may come from a `task` helper, a teammate, or an earlier session. Give exactly one verdict: approve, request changes, or escalate. You review the deliverable and its evidence; you don't take over the implementation.

## When to Use
- The user asks you to verify, QA or sign off on work against a ticket, spec or acceptance criteria ("is this done?", "check this against the issue", "review the helper's result").
- You delegated an implementation with `task` and need an independent verdict before reporting it done.
- Re-review after the implementer addressed earlier findings.

Not for:
- your own fresh changes before a commit (use `requesting-code-review`);
- a cleanup pass (`simplify-code`);
- a GitHub PR with no separate spec (the review workflow in `github`).

## Inputs

Collect these before inspecting anything:
- **The spec**: the original task text and acceptance criteria, taken from the user, an issue (fetch it as described in `github`), or a file in the workspace.
- **The handoff**: the implementer's summary, the changed files or commits, and any claimed test evidence.
- **The history**: findings from earlier review rounds and whether they were addressed. Take them from this conversation or the review log the user keeps.

If the spec or acceptance criteria are missing, ask for them. Don't invent criteria and then approve against them.

## Verdicts

| Verdict | When | What you deliver |
|---|---|---|
| Approve | Every acceptance criterion is met and the evidence is sufficient | "Approved", the exact checks performed, and any caveat that doesn't block |
| Request changes | Specific, correctable defects remain | Numbered findings, each with location, reproduction, why it violates the spec, and the minimum fix |
| Escalate | Progress needs a human decision or an outside prerequisite | The decision required, and the smallest piece of information needed to continue |

The verdict goes in your reply. If the user keeps a review log (for example `REVIEW.md`) or a tracker, also write it in the format below for them to record. Oscar has no tracker integration.

When the implementer is a `task` helper, requesting changes means delegating a new `task` with the findings and the original spec. The reviewer doesn't make the fix.

## Review lenses by round

Change how you look at the work each round instead of repeating the same inspection. Different lenses catch different classes of defect:
- a cold read of the artifact surfaces design and correctness problems that the implementer's narrative would have framed away;
- running the work surfaces claims that don't reproduce;
- a strict contract audit surfaces quiet scope drift.

The round number is the number of earlier "request changes" verdicts on this work, plus one.

| Round | Lens | How to apply it |
|---|---|---|
| 1 | Artifact | Read the diff or deliverable cold, **before** the implementer's summary. Form your own judgment, then compare it with the handoff and investigate every mismatch. |
| 2 | Execution | Run it: build, test, and exercise the reported behavior yourself with `bash`. Check each claim in the handoff empirically instead of re-reading the code. |
| 3+ | Contract | Re-read the **original** spec and acceptance criteria and audit strictly against them. Confirm that every finding from every earlier round actually landed. |

The baseline duties in the procedure apply every round. The lens decides what you lead with and weigh most heavily.

The same idea applies when you use several reviewers at once: give each `task` reviewer a different lens (one sees only the diff, one gets full context, one checks out and runs the work) rather than identical briefs. Identical briefs produce correlated verdicts and duplicate findings.

## Procedure

### 1. Orient
Gather the spec, the handoff and the earlier findings. Treat the handoff as a claim to verify, not as proof.

### 2. Compare what was requested with what was delivered
Map every acceptance criterion to concrete evidence before deciding how deep to go:

| Criterion | Evidence (file:line, command output, artifact) | Status |
|---|---|---|

Note omissions, changed semantics and unrelated scope.

For code:
1. Read the changed paths and their callers (`read_file`, `rg`).
2. Inspect the diff (`git diff`, `git log -p`, or `git diff main...<branch>` for a handed-over branch) and run the project's focused tests, linter, type checker or build.
3. Exercise the reported failure path and at least one ordinary path.
4. Check error handling, edge cases, concurrency, data preservation, security boundaries, and platform differences that matter to the change.
5. Confirm the tests assert behavior, not snapshots of source text or constants.

For non-code work (documents, data, configs):
1. Inspect the whole deliverable, not its summary.
2. Check correctness, completeness, formatting and provenance.
3. Where a URL or external fact affects the verdict, verify it: `web_fetch` the URL, or find a source with `web_search` first (both need approval; if search is off, ask the user for a source).

**Execution limits.**
- **Host mode:** you can check out the work (`git switch`, `gh pr checkout` if `gh` is logged in), start a dev server with `nohup ... >log 2>&1 &` and hit it with `curl`. Stop what you start. Don't switch branches over the user's uncommitted work; use `git worktree add` instead.
- **Workspace sandbox:** the shell is offline, sees only the workspace plus the host's system directories, and can't reach servers, not even on localhost.

In either mode, a check you couldn't run is a gap, not a pass. Record it, ask the user to run it, or escalate if the verdict depends on it.

### 3. Give one verdict

Approve:
```text
Approved. Verified: <criteria -> evidence>. Checks run: <commands and results>.
Caveats (non-blocking): <...>
```

Request changes:
```text
Changes requested (round N):
1. <file or artifact:location>: <defect>. Reproduce: <steps>. Violates: <criterion>.
   Minimum fix: <outcome that resolves it>.
2. ...
Still passing, to preserve: <behavior verified this round>
```

Escalate:
```text
Escalation: <decision or prerequisite needed>.
Why the review can't proceed: <...>. Smallest input needed: <...>.
```

### 4. Keep the roles separate
Don't edit the implementation while acting as reviewer. Editing hides ownership and weakens the next review. Request changes, let the implementer produce the next candidate, then verify it independently in the next round.

## Pitfalls
- **Rubber-stamping.** A confident handoff summary is not independent evidence.
- **Fixing as the reviewer.** It blurs who owns the change and removes the independent check.
- **Vague findings.** "Needs work" gives the implementer nothing to reproduce or fix.
- **Blocking on style.** Don't request changes over preferences when behavior and the repo's standards are met.
- **Forgetting earlier rounds.** A re-review must confirm the requested fixes and that previously passing behavior still passes.
- **Escalating ordinary rework.** Correctable defects are "request changes". Escalate only for decisions or outside blockers.
- **Approving without evidence.** Every approval names the checks and artifacts actually inspected.

## Verification

Before giving the verdict:
- [ ] The spec and acceptance criteria were in hand, not reconstructed from the handoff.
- [ ] Every criterion was mapped to evidence.
- [ ] The actual deliverable was inspected, not just its summary.
- [ ] Focused checks were run, or the reason they couldn't be is stated.
- [ ] On re-review, earlier findings were re-tested.
- [ ] Unrelated regressions and scope changes were considered.
- [ ] Exactly one verdict was given.
- [ ] The evidence is concrete and contains no secrets.
- [ ] No implementation files were edited by the reviewer.
