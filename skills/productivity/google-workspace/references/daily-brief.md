# Daily Brief (Gmail + Calendar)

Produce an action-oriented start-of-day or next-day brief from Gmail and
Google Calendar. Use it when the user asks for a morning brief, "what's on
my calendar and what email needs attention", meeting preparation, or
tomorrow's deadlines and conflicts. SKILL.md and `api-methods.md` own the
commands; this file owns how the brief is composed.

## Procedure

### 1. Resolve day and identity

Confirm the Google account, timezone, and target local day. Use an explicit
half-open window `[day_start, next_day_start)` in the account's timezone
rather than vague "today" filters: the account timezone and the machine
timezone often differ. `gws calendar +agenda` uses the account timezone;
for raw `events list` calls compute `timeMin`/`timeMax` yourself. Done when
the exact UTC and local window are stated.

### 2. Fetch calendar events

Retrieve all calendars in scope (`calendarList list`), including accepted and
tentative meetings, all-day events, travel and holds, locations and video
links, organizers, and attendee status. Use `singleEvents: true` so recurring
meetings appear. Detect overlaps and unrealistic travel gaps between
consecutive events. Done when paging is complete and declined or cancelled
events are excluded on purpose.

### 3. Fetch relevant Gmail threads

Search a bounded recent window plus messages connected to meeting
participants, subjects, projects, and explicit deadlines (operators:
`gmail-search-syntax.md`). Read the relevant threads in full. Do not dump
every unread newsletter into the brief. Done when each included email
changes preparation, priority, or follow-up.

### 4. Link mail to meetings

Match by thread references, participant addresses, company domain, event
title, and project context. Treat fuzzy matches as suggestions, not facts:
one shared keyword is not an association. Extract promised documents,
unanswered questions, pre-read links, and decisions needed. Done when each
meeting has preparation items or an explicit "no preparation found".

### 5. Build the brief

In this order:

1. Schedule at a glance
2. Conflicts and tight transitions
3. Meetings requiring preparation
4. Urgent mail and deadlines
5. Follow-ups owed by the user
6. Waiting on others
7. Data coverage or access failures

Rank by consequence and time, not message count. Done when each item has a
clear preparation, deadline, conflict, or follow-up reason.

### 6. Offer bounded actions

Draft replies, create calendar holds, or add tasks only after presenting
them: a brief request is not permission to change anything. Apply approved
actions, then read them back. Done when every approved change has a Google
object ID or link and the correct time or recipient.

## Pitfalls

- Mixing the account timezone with the machine timezone.
- Hiding all-day commitments below timed meetings.
- Treating tentative meetings as confirmed.
- Associating an email with a meeting from one shared keyword.
- Creating calendar events when the user only asked for a brief.

## Verification

- [ ] The day window and calendars covered are stated, or gaps are named.
- [ ] Every prep item, deadline, and conflict traces to a specific event or thread.
- [ ] Nothing changed without presentation and approval; approved writes were read back.
