# Issue to pull request

Turn a GitHub issue into a tested, verified PR. This file covers the discipline: premise validation, the duplicate search, fixing the whole bug class, and honest CI reporting. The mechanics live in `pr-workflow.md`.

Use it for "Fix issue #123 and open a PR", "implement this feature request", or "take this bug to green CI". Don't use it to review an existing PR or to answer a question that needs no change.

## 1. Read the live issue: body and full thread

`gh issue view N --comments`, or fetch the issue page or `.../issues/N/comments` (`rest-api.md`). The body is a snapshot from when the issue was filed. The newest comments carry the live state: partial fixes already merged, new root-cause analyses, maintainer decisions, questions aimed at you. Also read the repository's instructions (`AGENTS.md`, `CONTRIBUTING.md`) with `read_file`.

Done when you know the requested behavior, the non-goals and any unanswered questions.

## 2. Search for existing and duplicate work

```bash
gh pr list --search "#N" --state all
gh pr list --search "<subsystem> <symptom>" --state open      # at least two keyword variants
git log --oneline -20 -- path/to/file
```

Without `gh`, use the search API or the PR search page with the same terms. Popular issues attract several independent fixes, and a duplicate wastes the work. If an open PR already exists, tell the user before writing code.

Done when you know every open PR and recent commit touching this issue, or that there are none.

## 3. Validate the premise, including design intent

Reproduce the bug, or demonstrate the missing behavior, on the current default branch with a failing test or fixture. Trace the reported path with `rg` and `read_file`.

Then ask whether the "bug" is deliberate: `git log -p -S '<symbol>' -- <path>`, and read the commit that introduced the code. A missing link or a restriction is often the feature. Push back on stale or wrong issue text instead of implementing it blindly.

Done when the root cause or gap is demonstrated in current code, and the change doesn't fight an intentional design.

## 4. Define acceptance and risk

List the acceptance criteria, interfaces, migrations or state changes, compatibility, security and privacy concerns, rollout and rollback. Map every criterion to a test or an explicit verification step.

Done when the review has a finite contract.

## 5. Make the smallest complete change, and fix the class

Work on a branch (host mode) or in the workspace with a `checkpoint` (sandbox). Load `test-driven-development` or `systematic-debugging` as the bug calls for. Write the regression test first, then implement.

When the fix is done, search for the same bug shape at sibling call sites (`rg`) and fix the whole class in this PR. An incomplete fix that leaves known siblings broken is worse than none. Every changed line must trace back to the issue: no drive-by cleanup.

Done when the targeted tests pass, the original failure no longer reproduces, and sibling sites are fixed or explicitly ruled out.

## 6. Prove the regression test bites

Temporarily restore the old behavior of the function under test, run the new test, and confirm it **fails**. Then restore the fix and confirm it passes. A regression test that passes with and without the fix proves nothing.

## 7. Run the quality gates, then open the PR promptly

Run the formatter, linter, type checker and the repository's canonical test command on the affected area. Then run `requesting-code-review` on the diff.

Then push and open the PR right away (`pr-workflow.md`). The PR is what starts CI, and CI latency is the long pole. The body links the issue and covers the problem, approach, tests, risk and exclusions. Read the PR back and check the head sha, base, title and files.

In the workspace sandbox, hand off instead: commit message, PR body and commands for the user.

## 8. Shepherd CI honestly and close the loop

Inspect the live checks and failure logs (`gh pr checks`, `gh run view --log-failed`). Separate failures your diff introduced from ones already present on the default branch or caused by infrastructure. When unsure, reproduce on the default branch. Rerun only once, and only for a real flake.

Never say "green", "merged" or "released" without live evidence of that exact state. When the PR lands, comment on the issue with the PR link and a one-line explanation (with the user's agreement), so the reporter gets a traceable resolution.

## Pitfalls
- Coding before reading the issue comments, searching for duplicates, or reading the current code.
- "Fixing" behavior that the original commit shows is intentional.
- Fixing a symptom at one call site while siblings keep the bug.
- Shipping a regression test that also passes without the fix.
- Opening a PR with unrun tests or unrelated formatting churn.
- Treating "a PR exists" as "the issue is delivered".

## Checklist
- [ ] Full thread read. The plan reflects the newest comments.
- [ ] Duplicate search done: issue number plus two keyword variants.
- [ ] Premise reproduced on current code. Design intent checked in history.
- [ ] Regression test seen failing without the fix.
- [ ] Sibling call sites fixed or explicitly ruled out.
- [ ] Every changed line traces to the issue.
- [ ] CI reported from live evidence only. Issue updated with the PR link.
