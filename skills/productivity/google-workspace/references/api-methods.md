# gws Methods by Service

All commands print JSON. `--params` carries path and query parameters,
`--json` the request body. `gws schema <service>.<resource>.<method>` shows
every parameter. Changes need the user's approval first (see SKILL.md).

## Gmail

```bash
# Message IDs matching a query (then get each one)
gws gmail users messages list --params '{"userId": "me", "q": "from:boss@example.com newer_than:7d", "maxResults": 20}'
# Headers only, cheaper than full
gws gmail users messages get --params '{"userId": "me", "id": "MSG_ID", "format": "metadata", "metadataHeaders": ["From", "To", "Subject", "Date"]}'
# Labels: list, then add or remove on a message
gws gmail users labels list --params '{"userId": "me"}'
gws gmail users messages modify --params '{"userId": "me", "id": "MSG_ID"}' --json '{"addLabelIds": ["Label_123"], "removeLabelIds": ["UNREAD"]}'
# Move to trash (reversible)
gws gmail users messages trash --params '{"userId": "me", "id": "MSG_ID"}'
# Did it send? Look in Sent
gws gmail users messages list --params '{"userId": "me", "q": "in:sent to:alice@example.com newer_than:1d", "maxResults": 5}'
```

Bodies in `format: full` are base64url-encoded in `payload.parts[].body.data`
(or `payload.body.data`). Decode in Python:
`base64.urlsafe_b64decode(data + "=" * (-len(data) % 4)).decode("utf-8", "replace")`.

Send, reply, reply-all, and forward are simplest with the helpers
(`gws gmail +send`, `+reply`, `+reply-all`, `+forward`; check `--help` for
attachments and cc). For a draft instead of a send, build the message and
create it:

```bash
RAW=$(python3 -c "
import base64, email.message
m = email.message.EmailMessage()
m['To'] = 'alice@example.com'; m['Subject'] = 'Draft subject'
m.set_content('Body text')
print(base64.urlsafe_b64encode(m.as_bytes()).decode())")
gws gmail users drafts create --params '{"userId": "me"}' --json "{\"message\": {\"raw\": \"$RAW\"}}"
```

## Calendar

```bash
gws calendar calendarList list
gws calendar events list --params '{"calendarId": "primary", "timeMin": "2026-03-02T00:00:00Z", "timeMax": "2026-03-03T00:00:00Z", "singleEvents": true, "orderBy": "startTime"}'
gws calendar events insert --params '{"calendarId": "primary"}' --json '{"summary": "Focus block", "start": {"dateTime": "2026-03-03T10:00:00-06:00"}, "end": {"dateTime": "2026-03-03T11:30:00-06:00"}}'
gws calendar events insert --params '{"calendarId": "primary", "sendUpdates": "all"}' --json '{"summary": "Review", "start": {"dateTime": "2026-03-04T14:00:00Z"}, "end": {"dateTime": "2026-03-04T15:00:00Z"}, "attendees": [{"email": "alice@example.com"}]}'
gws calendar events delete --params '{"calendarId": "primary", "eventId": "EVENT_ID"}'
```

`singleEvents: true` expands recurring events. All-day events use
`{"date": "2026-03-03"}` instead of `dateTime`. Inviting attendees sends them
mail when `sendUpdates` is `all`; that is an external effect needing approval.

## Drive

```bash
gws drive files list --params "{\"q\": \"name contains 'budget' and trashed = false\", \"pageSize\": 10, \"fields\": \"files(id,name,mimeType,modifiedTime,webViewLink)\"}"
gws drive files list --params "{\"q\": \"mimeType = 'application/pdf' and modifiedTime > '2026-01-01T00:00:00'\", \"pageSize\": 10}"
gws drive files get --params '{"fileId": "FILE_ID", "fields": "id,name,mimeType,size,webViewLink,owners,parents"}'
gws drive files create --json '{"name": "report.pdf"}' --upload ./report.pdf
gws drive files create --json '{"name": "Reports", "mimeType": "application/vnd.google-apps.folder"}'
gws drive files update --params '{"fileId": "FILE_ID"}' --json '{"trashed": true}'
gws drive permissions create --params '{"fileId": "FILE_ID"}' --json '{"type": "user", "role": "reader", "emailAddress": "alice@example.com"}'
```

Drive query literals take single quotes, so wrap that JSON in double
quotes and escape its inner double quotes, as above. Sharing is an external effect: confirm the
person and role first. For downloading file contents, check
`gws drive files get --help` and `gws drive files export --help`; to read a
Google Doc, use the Docs API below instead.

## Sheets

```bash
gws sheets spreadsheets create --json '{"properties": {"title": "Q1 Budget"}}'
gws sheets spreadsheets values get --params '{"spreadsheetId": "ID", "range": "Sheet1!A1:D20"}'
gws sheets spreadsheets values update --params '{"spreadsheetId": "ID", "range": "Sheet1!A1:B2", "valueInputOption": "USER_ENTERED"}' --json '{"values": [["Name", "Score"], ["Alice", 95]]}'
gws sheets spreadsheets values append --params '{"spreadsheetId": "ID", "range": "Sheet1!A1", "valueInputOption": "USER_ENTERED"}' --json '{"values": [["new", "row"]]}'
```

The spreadsheet ID is the long segment in its URL (`/d/<ID>/edit`).

## Docs

```bash
gws docs documents create --json '{"title": "Meeting Notes"}'
gws docs documents batchUpdate --params '{"documentId": "DOC_ID"}' --json '{"requests": [{"insertText": {"endOfSegmentLocation": {}, "text": "New paragraph\n"}}]}'
gws docs documents get --params '{"documentId": "DOC_ID"}' > doc.json
python3 - doc.json <<'EOF'
import json, sys
doc = json.load(open(sys.argv[1]))
def text(content):
    for el in content:
        for run in el.get("paragraph", {}).get("elements", []):
            yield run.get("textRun", {}).get("content", "")
        for row in el.get("table", {}).get("tableRows", []):
            for cell in row.get("tableCells", []):
                yield from text(cell.get("content", []))
body = doc.get("body") or doc.get("tabs", [{}])[0].get("documentTab", {}).get("body", {})
print("".join(text(body.get("content", []))))
EOF
```

Documents with several tabs keep their content under `tabs[]`; the snippet
reads the first tab when there is no top-level `body`.

## Contacts

```bash
gws people people connections list --params '{"resourceName": "people/me", "personFields": "names,emailAddresses,phoneNumbers", "pageSize": 50}'
```
