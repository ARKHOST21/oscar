# Matrix gateway

Matrix is one of Oscar's chat platforms, beside Telegram, Discord and Slack;
all four share the same commands, approvals and media handling
([chat-gateways.md](chat-gateways.md)).

## Run it
```bash
export MATRIX_HOMESERVER=https://matrix.example.org
export MATRIX_ACCESS_TOKEN=...            # Oscar's own account
export MATRIX_ALLOWED_USERS=@you:example.org
oscar matrix serve                        # add MATRIX_E2EE=on for encrypted rooms
```
The homeserver and token can also live in `$OSCAR_HOME/credentials.env` (or
a `matrix.env` next to it, loaded by the service); the allowed users also in
`config.toml` as `matrix_allowed_users`. `oscar matrix serve` runs Matrix
alone; `oscar gateway serve` runs it together with Telegram, Discord and Slack when
their tokens are set, and `oscar gateway install` makes that a system service
([chat-gateways.md](chat-gateways.md)).

Oscar answers only allowed users, joins a room only when an allowed user
invites it, answers several rooms at once but each room one message at a
time (with a delivery ledger so a restart never answers twice). Strangers
are told no in a two-person room and ignored in rooms the homeserver
reports as bigger.

## Group rooms
In a room with more than two members Oscar answers only when it is
addressed: its user id mentioned (a client's mention pill, `m.mentions`, a
link to it, or its id in the text), a reply to one of its messages, a
message that starts with its name (`oscar: …`), or a command. Private
chats never need a mention. The model sees who wrote each group message
(`[Yuri K|@yuri:example.org] …`, from the room's member names) and the
room's name, and may stay silent there (see
[chat-gateways.md](chat-gateways.md#in-a-chat)). Edits (`m.replace`) are
never answered as new messages. A reply brings the message it answers
along: Oscar fetches it from the homeserver (and decrypts it), since
most clients no longer copy it into the reply. A copy a client still puts
in front of the reply is left out of its words, so a command sent as a
reply works (see [replies](chat-gateways.md#in-a-chat)).

| Variable (config key) | Meaning |
|---|---|
| `MATRIX_REQUIRE_MENTION` (`matrix_require_mention`) | `false`: answer every message in group rooms (default `true`); `!mention on\|off\|default` changes one room |
| `MATRIX_FREE_RESPONSE_ROOMS` (`matrix_free_response_rooms`) | rooms where every message is answered without a mention |
| `MATRIX_ALLOWED_ROOMS` (`matrix_allowed_rooms`) | when set, the only group rooms answered in (private chats are not affected) |
| `MATRIX_IGNORE_USER_PATTERNS` (`matrix_ignore_user_patterns`) | senders never answered, as patterns with `*` and `?` — bridge ghosts such as `@telegram_*:example.org`, `@discord_*:example.org` |
| `MATRIX_MAX_MEDIA_MB` (`matrix_max_media_mb`) | the largest file taken from a room (default 100) |

## Room commands
Type `!name` (Matrix clients keep `/` for themselves): `!new` (fresh
conversation; the old one is kept), `!status`, `!model [id]` (this room),
`!undo`, `!retry`, `!stop` (stop what Oscar is doing), `!approve`,
`!approve session`, `!deny`, `!usage`, `!whoami`, `!proposals` (skills Oscar
proposed from your work), `!accept <id>`, `!reject <id>` (several ids, or `all`), `!rollback`
(the files Oscar changed per turn; `!rollback <n>` puts a turn's files back,
asking in the room first), `!verbose`, `!mention`, `!sethome`, `!help` (the
full list is in [chat-gateways.md](chat-gateways.md#in-a-chat)). Unknown
`!words` are ordinary chat. When a background review saves to memory,
Oscar posts a short notice in the room; when it proposes a skill or leaves
a memory change waiting for your yes, the notice has ✅ (add or save it),
❌ (drop it) and 📄 (show it first) under it: react, or type `!accept <id>`
([deciding in the chat](chat-gateways.md#deciding-in-the-chat)). Admins also have
`!pair`, `!voice`, `!platform`, `!restart` and `!update` (see
[chat-gateways.md](chat-gateways.md#in-a-chat)).

## Threads and shared rooms
A reply in a thread starts (or continues) a conversation of its own, and
Oscar answers in the thread (with a reply fallback for clients without
threads). A room counts as a group when more than two are in it: there each
person has a conversation of their own unless `matrix_group_sessions =
"shared"` (see
[rooms shared by several people](chat-gateways.md#rooms-shared-by-several-people)).
A room's own settings go in `[rooms."matrix:!abc123:example.org"]`; a thread
uses its room's table. With `matrix_pairing = "on"`, Oscar accepts an invite
to a private chat (an invite marked as direct) from someone not on the list
and gives them a [pairing code](chat-gateways.md#pairing) there; other
invites from strangers stay ignored. `MATRIX_ADMINS` and `MATRIX_APPROVERS`
(`matrix_admins`, `matrix_approvers`) name the
[admins and approvers](chat-gateways.md#admins-and-approvers).

With `matrix_auto_thread = "on"` (`MATRIX_AUTO_THREAD`; off by default) a
mention at the top level of a group room starts a thread on that message,
and the conversation continues there — the way Discord's `auto_thread` opens
one. Private chats, messages already in a thread, replies, commands and
free-response rooms stay where they are, and so do the rooms in
`matrix_no_thread_rooms`.

## While Oscar works
When Oscar takes a message it marks it read, reacts with 👀 and shows
"Oscar is typing…" until the reply is out; then it adds ✅ (or ❌ when the
turn failed; nothing when you stopped it) and takes the 👀 back a few seconds
later. Reactions are sent unencrypted, even in encrypted rooms (as the usual
Matrix clients do: only the emoji is visible to the server, which sees what
they react to anyway), so a reaction taken back simply disappears instead of
leaving a "message deleted" line. `MATRIX_REACTIONS=false`
turns the reactions off, `MATRIX_TYPING=false` the typing. A message you
send while it works gets ⚡ (it redirected the turn), ⏳ (it waits) or ⏩ (it
joins the turn). Discord does the same; Telegram keeps reactions off by
default.

## When the homeserver does not answer
Every request to the homeserver has a time limit: 30 seconds
(`MATRIX_REQUEST_TIMEOUT`, or `matrix_request_timeout`, 1-600), and 15 to
connect. Some get a multiple of it:

| Request | Limit (with the default 30 s) |
|---|---|
| `/sync` | twice the limit (1 min); the first one after a start, which carries every room's state, ten times (5 min) |
| a download | none on the whole file: it has to start, and every further piece of it has to come, within six times the limit (3 min), so a large file on a slow link takes what it takes and one that stands still is given up |
| an upload | six times the limit (3 min), and a second more for every 8 KiB of the file (64 kbit/s: 100 MB may take three and a half hours more) |

A homeserver that takes a request and never answers (a restart at the
wrong moment, a connection that died without a word) costs that one
request: a tool line is given up and the turn goes on, a reply is sent
again when the homeserver is back, an approval prompt that cannot be
posted refuses its command. Receiving goes on meanwhile, for every room:
it does not wait for a message that is on its way out, also not in an
encrypted room while the room key is being shared. It waits five seconds
at most for the devices behind new room keys; when the homeserver takes
longer over them, or a message of Oscar's own is in the way, a message
from a session Oscar has not seen yet is kept until its device is known
(two minutes at most) and then read, or refused if the session is not
verified.

## Approvals and activity
When a tool needs approval Oscar posts the exact command in a code block with
pre-seeded pills ✅ allow once, 🔁 allow for this session, ❌ deny. For a
shell command that is not dangerous 🔁 covers that exact command. A
dangerous one has the same three pills, and its 🔁 line says what it
covers: "🔁 allow recursive delete for the rest of the session" or "…
reading credentials …"; a command not read to the end is asked about
every time. Press 🔁 or type `!approve session`, and calls with that
danger run without a question until the conversation ends; each leaves a
line in the room ("🔁 bash: allowed by your session approval"). Another
danger asks again, with all three pills ([what covers
what](approvals-and-sandbox.md#answers)). Every prompt says how long there is to answer ("⏳ 5 min to answer,
then it counts as denied"), and when nobody does the room reads "⌛ No
answer within 5 min: bash was not run." and the prompt is edited to end
with "⌛ Expired: no answer within 5 min, so it was denied." (its pills
stay, as reactions cannot be taken back, and answer nothing). With `approve = "auto"` ([approval modes](approvals-and-sandbox.md#approval-modes))
only dangerous commands are asked; the rest run and are written to the audit
log. A bare "yes" or "no" in the room answers the waiting approval too.
While working, an activity message lists each tool call with a short
preview (`📖 read_file: "src/main.rs" ✓ 0.2s`, a command in a code block)
and is edited in place; when Oscar writes something before its next call,
the next calls go into a new activity message under that text.
`MATRIX_PROGRESS` (`off`, `new`, `all`, `verbose`) or `!verbose` sets how
much it shows ([tool activity](chat-gateways.md#tool-activity)). Replies use
Matrix formatting for Markdown.

When Oscar needs a decision it posts the question with numbered choices and
1️⃣ 2️⃣ … pills: tap one, or reply with a number or your own answer (`!skip`
skips). That reply answers the question rather than starting a new message.
Questions wait up to 10 minutes.

## Pictures, voice and files
Send a picture and the model sees it (it is also saved under `inbox/` in the
workspace); send a voice message and Oscar answers its transcript (with
speech-to-text set up). Spoken replies (`text_to_speech`) and files the model
sends with `send_file` arrive as `m.audio`, `m.image`, `m.video` or `m.file`,
encrypted in encrypted rooms (where the homeserver gets the ciphertext
without the file's name, which travels inside the encrypted event). Files (`m.file`) and videos (`m.video`) you
send are saved under `inbox/` and the model is told where; a small text
file (up to 100 KiB) is also put into the message itself. See
[voice-and-images.md](voice-and-images.md).

## End-to-end encryption
- Keys live in `$OSCAR_HOME/matrix-crypto/` — keep this folder; losing it
  means the device needs a new login (a new access token).
- First start publishes device keys and a cross-signing identity.
- An account whose cross-signing identity another client made (you set up
  secure backup in Element) keeps it: set `MATRIX_RECOVERY_KEY` (the
  recovery key, or the passphrase it was made from; in `credentials.env`,
  never `config.toml`) and on the next start Oscar opens the account's
  secret storage, imports the cross-signing keys and signs its own device
  with them, so clients that trust you trust Oscar's session. Without it the
  log says the identity is someone else's, and the session stays unsigned
  until you verify it from another client. The key is never stored or
  logged by Oscar.
- `MATRIX_E2EE=on` serves encrypted rooms; otherwise they are refused.
  Messages and files are never sent unencrypted into an encrypted room
  (reactions travel in the clear, as most Matrix clients send them).
- Default trust: decrypt only from, and share keys only with, devices their
  owner cross-signed. `MATRIX_E2EE_TRUST=any` relaxes both.
- "I couldn't decrypt your last message" notices name the reason: the key
  never arrived (resend; check the client shares keys with Oscar's session) or
  the sending session is not verified by its owner.
