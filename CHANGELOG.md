# Changelog

What changed in each Oscar release. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/) (before 1.0, a minor release may
change things in ways that need you to act; its entry says how).

## [Unreleased]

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

[Unreleased]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.33...main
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
