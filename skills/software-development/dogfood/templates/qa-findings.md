# QA Report: {site or app name}

- **Target:** {url}
- **Date:** {YYYY-MM-DD}
- **Scope:** {what was in scope}
- **Environment:** {staging / production; browser backend; viewports used}
- **Tested by:** Oscar (exploratory testing with the `browser` tool)

## Summary

| Severity | Count |
|---|---|
| Critical | {n} |
| High | {n} |
| Medium | {n} |
| Low | {n} |
| **Total** | **{n}** |

{One or two sentences: overall state, and the issue to fix first.}

## Issues

<!-- One section per issue, Critical first. Delete this comment. -->

### {NN}. {Short title}

| | |
|---|---|
| Severity | {Critical / High / Medium / Low} |
| Category | {Functional / Visual / Accessibility / Console and network / UX / Content / Performance} |
| URL | {where it happens} |
| Viewport | {1440x900 desktop / 390x844 phone} |
| Reproducible | {always / N of M tries} |

**Steps to reproduce**
1. {step, naming elements by their visible label}
2. {step}

**Expected:** {what should happen}

**Actual:** {what happens}

**Evidence**
- Screenshot: `screenshots/issue-{NN}-{short-name}.png`
- Console or network (verbatim):
  ```
  {lines from window.__qa or the failed-request check}
  ```

**Notes:** {suspected cause, related issues, workaround; optional}

## All Issues

| # | Title | Severity | Category | URL |
|---|---|---|---|---|
| {NN} | {title} | {severity} | {category} | {url} |

## Coverage

**Pages visited:** {list}

**Flows and features exercised:** {list}

**Not tested, and why:** {out of scope, behind a login, uploads, private
address refused, bot challenge, time}

**Blockers:** {anything that stopped a path, with where it happened}

**Test data created:** {accounts, records or orders to clean up, or "none"}

## Notes

{Patterns across issues, recommendations, and checks worth automating.}

Screenshots were taken for the reader; the tester did not view them.
Findings rest on the page text, the DOM and the console and network checks.
