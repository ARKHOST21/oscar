---
name: weekly-review-planning
description: "Weekly reset: commitments, stalled work, next-week plan."
version: 1.1.0
author: Oscar
license: MIT
metadata:
  tags: [weekly-review, planning, tasks, calendar, productivity]
  related_skills: [obsidian, helixnotes, email-inbox-triage, google-workspace, himalaya, meeting-action-items]
---

# Weekly Review and Planning

Run a bounded weekly reset across the systems the user can make available
to Oscar. This is a concrete recurring task, not a productivity philosophy.
It runs when the user asks; Oscar has no scheduler.

## When to Use

- "Run my weekly review."
- "What did I commit to and what is slipping?"
- "Plan next week from my calendar, tasks, and notes."
- "Find stale projects and waiting items."

Not for triaging a single inbox (use `email-inbox-triage`).

## Procedure

### 1. Set systems and window

Confirm timezone, review period, planning horizon, the authoritative task
store, calendars, inboxes, and which writes are allowed. Check `memory` for
preferences saved from earlier reviews, and offer to save stable ones
(timezone, which tools and folders to read) for next time. Default to
recommendations and drafts, not changes. Done when every source has a known
location and source-of-truth conflicts have a declared winner.

| Source | Host mode (default) | Workspace mode |
|---|---|---|
| Tasks and project notes | files anywhere the user names; `gh` via the `github` skill | files in the workspace |
| Obsidian vault | the `obsidian` skill, vault anywhere | vault inside the workspace |
| HelixNotes vault | the `helixnotes` skill, vault anywhere | vault inside the workspace |
| Calendar | `google-workspace` (`gws calendar +agenda`), another calendar CLI the user configured, or an `.ics` export | an `.ics` export in the workspace |
| Email | `email-inbox-triage` with `himalaya` or `google-workspace` | exported mail |
| Last week's review | `reviews/<year>-W<week>.md` | same |

An operator-configured MCP server works in both modes (`mcp_list`; if the
tool is absent, none is configured). Any source that cannot be reached is a
coverage gap to report, not something to guess.

### 2. Review calendar evidence

Inspect the finished week for meetings and commitments, then the next one or
two weeks for deadlines, travel, preparation, and capacity. Capture
follow-ups implied by past events and conflicts ahead. For an `.ics` export,
this standard-library snippet lists events in a window (it does not expand
recurring events; it lists `RRULE` entries separately):

```bash
python3 - calendar.ics 2026-03-02 2026-03-16 <<'EOF'
import re, sys
text = re.sub(r"\r?\n[ \t]", "", open(sys.argv[1], encoding="utf-8").read())
lo, hi = sys.argv[2].replace("-", ""), sys.argv[3].replace("-", "")
for ev in re.findall(r"BEGIN:VEVENT(.*?)END:VEVENT", text, re.S):
    f = dict((m.group(1), m.group(2)) for m in re.finditer(r"^([A-Z-]+)[^:\n]*:(.*)$", ev, re.M))
    start = f.get("DTSTART", "")
    if lo <= start[:8] < hi or "RRULE" in f:
        print(start, f.get("DTEND", ""), f.get("SUMMARY", ""), "| recurring" if "RRULE" in f else "")
EOF
```

Times ending in `Z` are UTC; others carry a `TZID` parameter or are local.
Done when both the retrospective and the horizon are covered.

### 3. Clear capture inboxes

Review the task inbox, notes, flagged email, and other declared capture
points. Classify each item as next action, project, waiting, scheduled,
someday, reference, archive, or delete proposal. Change nothing until the
scope is approved. Done when the remaining unprocessed items are counted
and stated.

### 4. Reconcile active projects

For each project identify desired outcome, next action, owner, deadline,
blocker, last meaningful activity, and source. Flag projects with no next
action, missed dates, duplicate records, or contradictory status. Done when
every active project is actionable or explicitly paused.

### 5. Review waiting items and commitments

Find promises the user made and items owed by others. Propose follow-ups
with dates and channels. Silence does not mean completion. Done when each
waiting item has an owner and a next follow-up date.

### 6. Build a capacity-aware plan

Estimate fixed calendar load, then pick a small set of weekly outcomes plus
near-term next actions. Rank by consequence, deadline, dependency, and
effort; do not fill every free hour. Done when the plan fits real capacity
and names what was deferred.

### 7. Apply approved updates

Update task files, write the review to `reviews/<year>-W<week>.md`, create
calendar holds, and draft follow-up messages only as approved; every write
asks for approval. Re-read every changed file or record. Done when the
verified changes match the review summary.

## Output Shape

1. Wins and completed commitments
2. Overdue or at risk
3. Waiting and follow-ups
4. Stalled or ambiguous projects
5. Next week's outcomes and calendar constraints
6. Proposed updates awaiting approval
7. Coverage gaps

## Pitfalls

- Planning from tasks without calendar capacity.
- Carrying every unfinished item forward as high priority.
- Marking projects active with no next action.
- Silently deleting or rescheduling personal commitments.
- Treating silence from others as completion.

## Verification

- [ ] Both the finished week and the planning horizon were covered, or gaps are stated.
- [ ] Every stalled or waiting flag traces to a specific record, event, or thread.
- [ ] Nothing was changed without approval; approved writes were read back.
- [ ] The plan names what was deferred, not just what was chosen.
