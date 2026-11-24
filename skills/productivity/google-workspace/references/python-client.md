# Python Client Alternative

For users who prefer Google's Python client libraries to the `gws` CLI.
Host mode only. The method names match the gws paths
(`gmail.users.messages.list` is `service.users().messages().list(...)`).

## Requirements

- `google-api-python-client` and `google-auth-oauthlib` importable by the
  `python3` you will use (Debian or Ubuntu: `python3-googleapi`,
  `python3-google-auth-oauthlib`; otherwise a virtual environment the user
  approves).
- A Desktop-app OAuth client JSON from the user's Google Cloud project, with
  the needed APIs enabled and the user added as a test user.
- A token file the user created by signing in once, in their own terminal.

## One-Time Sign-In (the user runs this)

Write this into the workspace for the user if they want it; they run it,
because it opens a browser:

```python
# google_authorize.py CLIENT_SECRET.json [TOKEN_PATH]
import os, sys
from google_auth_oauthlib.flow import InstalledAppFlow
SCOPES = [
    "https://www.googleapis.com/auth/gmail.modify",
    "https://www.googleapis.com/auth/calendar",
    "https://www.googleapis.com/auth/drive",
    "https://www.googleapis.com/auth/spreadsheets",
    "https://www.googleapis.com/auth/documents",
]
token = os.path.expanduser(sys.argv[2] if len(sys.argv) > 2 else "~/.config/google-api/token.json")
creds = InstalledAppFlow.from_client_secrets_file(sys.argv[1], SCOPES).run_local_server(port=0)
os.makedirs(os.path.dirname(token), exist_ok=True)
with open(token, "w") as f:
    f.write(creds.to_json())
os.chmod(token, 0o600)
print("token saved to", token)
```

Trim `SCOPES` to what the user needs. The token file is a credential: never
print it, read it into the conversation, or save it to memory.

## Using the Token

```python
import os
from google.auth.transport.requests import Request
from google.oauth2.credentials import Credentials
from googleapiclient.discovery import build
path = os.path.expanduser("~/.config/google-api/token.json")
creds = Credentials.from_authorized_user_file(path)
if creds.expired and creds.refresh_token:
    creds.refresh(Request())
    with open(path, "w") as f:
        f.write(creds.to_json())
gmail = build("gmail", "v1", credentials=creds)
ids = gmail.users().messages().list(userId="me", q="is:unread", maxResults=10).execute()
cal = build("calendar", "v3", credentials=creds)
events = cal.events().list(calendarId="primary", timeMin="2026-03-02T00:00:00Z",
                           singleEvents=True, orderBy="startTime", maxResults=20).execute()
```

Other services: `build("drive", "v3")`, `build("sheets", "v4")`,
`build("docs", "v1")`, `build("people", "v1")`. A `RefreshError` means the
user must sign in again; an `HttpError 403` names the missing scope or the
disabled API. The same rules apply as with `gws`: approval before any send,
change, share, or delete, and read-back afterwards.
