---
name: simplify-code
description: Cleanup pass on recent changes with four focused reviewers.
version: 1.1.0
author: Oscar
license: MIT
metadata:
  tags: [code-review, cleanup, refactor, delegation, simplify]
  related_skills: [requesting-code-review, test-driven-development]
---

# Simplify Code

Review recent changes through four narrow lenses (reuse, quality, efficiency, altitude), merge the findings, and apply the ones worth applying.

**This is a cleanup pass, not a bug hunt.** The code already works. The goal is to remove duplication, flatten needless complexity, cut waste, and deepen band-aid fixes. Correctness review belongs to `requesting-code-review`.

**Core principle:** four narrow reviewers beat one broad one. Each searches the codebase for a single class of problem, without spreading its attention across all four.

## When to Use

Only when the user asks, for example "simplify", "simplify my changes", "clean up my changes" or "review my recent changes for cleanup". It costs four helper runs, so don't attach it to unrelated tasks or run it after every edit.

Honor modifiers:
- **Focus**: "simplify, focus on efficiency" means run only that reviewer, or weight it. The focuses are `reuse`, `quality` (or `simplification`), `efficiency` and `altitude`.
- **Dry run**: "just report" or "don't change anything" means present the findings and apply nothing.
- **Scope**: "the last commit", "staged", "src/foo.py" narrow the diff (Phase 1).

## Phase 1: Identify the changes

```bash
git diff HEAD                          # default: all uncommitted changes
git ls-files --others --exclude-standard   # new files: read them in full
git diff HEAD~1 HEAD                    # "the last commit"
git diff --cached                       # "staged" (if the user staged anything)
git diff main...HEAD                    # "this branch"
git diff HEAD -- src/foo.py             # specific files
```

Without a repository or any changes, use the files the user named or the ones edited this session. If there is genuinely nothing changed, say so and stop.

If the diff is very large (over about 2,000 changed lines), warn the user that each reviewer has to carry all of it, and offer to scope it down by directory or commit.

## Phase 2: Run four reviewers

Delegate the lenses to helpers with the `task` tool, all in one call (`tasks`, one entry per lens): the helpers of one call run at the same time and their reports come back in the order given, while separate `task` calls run one after another. The call needs approval, and with four helpers each report is up to about 6,000 characters. Tell each helper to keep findings terse.

**No delegation?** If `task` is denied or unavailable (in a helper, in a non-interactive run, or after the user declines), don't skip lenses. Work through all four yourself, one after another, to the same standard, and say in the summary that this was a single-context review.

Give every reviewer:
- the **whole diff** (pasted, or the exact `git diff ...` command to run) plus the list of new files, because cross-file problems hide between fragments;
- the repository's own rules (`AGENTS.md`, `CONTRIBUTING.md`, linter configs) so suggestions match house style;
- these instructions:
  - Do not edit files. Report only.
  - Search the codebase for evidence (`rg`, `read_file`). Don't reason from the diff alone.
  - Chesterton's fence: before proposing to remove something, run `git blame -L <start>,<end> <file>` and read why it exists. If the purpose is unclear, mark it `confidence: low`.
  - Report each finding as one line:
    `file:line -> problem -> cost (what is duplicated, wasted or harder to maintain) -> fix | confidence: high/medium/low | risk: SAFE/CAREFUL/RISKY`.
    A finding that can't name its cost is probably a nit.
    - **SAFE**: provably no behavior change (unused imports, commented-out code, pass-through wrappers).
    - **CAREFUL**: same semantics, but needs tests to confirm (rename a local, flatten a ternary, extract a helper).
    - **RISKY**: may change behavior or a public contract (N+1 restructuring, public renames, lifecycle or concurrency changes).
  - Skip nits and style-only churn.

Lens briefs (drop the ones the user's focus excludes):

**1. Reuse.** Find code in the diff that duplicates something the codebase already has. Search utility modules, shared helpers and nearby files for existing functions, constants or patterns the new code could call instead. Flag new functions that duplicate existing ones, and hand-rolled logic an existing utility already covers (string or path manipulation, env checks, type guards, parsing). For each, name the existing thing and where it lives.

**2. Quality.** Look for:
- redundant state (values derivable from existing state, caches that needn't exist);
- parameter sprawl;
- near-duplicate blocks that should share one abstraction;
- leaky abstractions that break encapsulation;
- stringly typed code where a constant, enum or registry already exists (check the canonical one first);
- 3+-level conditionals or ternary chains that guard clauses, early returns or a lookup table would flatten;
- generated-code noise: comments restating the code, defensive checks on already-validated values, casts that bypass the type system, patterns inconsistent with the file.

Give the concrete refactor for each.

**3. Efficiency.** Look for:
- unnecessary work (repeated computation, repeated file reads or calls, N+1 access);
- independent operations run serially;
- heavy work on startup or per-request paths;
- check-then-act races (an existence check before an operation, instead of doing it and handling the error);
- unbounded growth, missing cleanup, or handle and listener leaks;
- long-lived closures capturing more than they need;
- whole-file reads where a slice would do;
- silent failures (empty catch blocks, ignored error returns, `except: pass`) that should at least log.

Give the fix and why it is faster or safer.

**4. Altitude.** Find changes made at the wrong depth: band-aids layered on shared infrastructure instead of fixes to it. Signs include:
- a special case for one caller in a generic path;
- a symptom patched at one call site while siblings keep the flaw;
- a workaround on top of a workaround;
- a wrapper that avoids touching the real problem;
- a flag that routes around a broken default.

For each, name the mechanism being dodged and the deeper fix. Say honestly when that fix is big enough to be its own task. Read the surrounding code and `git blame` first. Compatibility shims, staged migrations and isolation around vendored code are deliberate, so don't flag them.

## Phase 3: Merge and apply

1. **Merge.** When two findings hit the same line or mechanism, keep one.
2. **Discard false positives.** You have the most context. Drop weak or wrong suggestions without debate, along with any reuse claim that lacks a `file:line` pointer.
3. **Resolve conflicts** in this order: correctness first, then the user's focus, then readability and reuse, then micro-performance. When two options are both defensible, pick the one that touches less code and mention the other.
4. **Apply by risk tier.** Create a `checkpoint` (say `pre-simplify`) first. Restoring it brings back the snapshot's file contents, but files created afterwards are not removed.
   - **SAFE**: apply, then run tests.
   - **CAREFUL**: apply one file at a time and run the targeted tests after each. Revert any change that breaks something.
   - **RISKY**: do not apply. Present each with its risk and current test coverage. Altitude findings usually land here, so let the user decide whether to do them now or as a follow-up.
   - **Dry run**: present all three tiers and apply nothing.
5. **Verify.** Run the targeted tests for touched files and any linter or type checker the repo uses. If a check can't run (tool not installed, or it needs the network in the workspace sandbox), say so. If a fix breaks a test, revert that fix and report it.
6. **Summarize.** List the applied fixes by lens and tier, the skipped findings with reasons, and whether the review was delegated or single-context.

## Pitfalls
- **Don't add more than four lenses.** More reviewers means more cost and more conflicts, not more coverage.
- **Give every reviewer the whole diff.** Splitting it hides cross-file duplication and N+1 patterns.
- **Reviewers search, they don't guess.** "There's probably a helper for this" is noise without `file:line`.
- **Cleanup, not rewrite.** Stay within what the diff touched, plus the minimum around it. When the right fix is deeper, flag it rather than rebuilding shared code inside a cleanup.
- **Don't drift into bug hunting.** If a real bug turns up, report it prominently as a separate note, not as a cleanup fix.
- **Dead-code tools lie.** Tools such as `knip`, `ts-prune` or `vulture` miss dynamic use (string imports, reflection). Search for the symbol before removing it.
- **Public names are contracts.** Exported symbols, routes, DB columns and config keys are RISKY to rename. Never auto-apply such renames.
- **Empty catch blocks can be deliberate.** Flag them, don't delete them.
- **Not every special case is a band-aid.** Check history and comments. If intent is unclear, mark it low confidence.
