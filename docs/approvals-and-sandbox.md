# Approvals and the sandbox

Two separate things protect the user's machine:
- **Approval** decides *whether* a command runs.
- **The sandbox** decides *what a command can touch* once it runs.

## Sandbox modes (`sandbox` in config.toml, `--sandbox`, `OSCAR_SANDBOX`)
Four modes: `host` (default), `workspace`, `docker`, `ssh`.

**host** (default) — commands run on the machine as the user running Oscar,
starting in the workspace, with network; file tools accept any path. You can
edit system files, run ansible, ssh, git push. Guards that stay on:
- the approval gate (below);
- Oscar's own folder (`$OSCAR_HOME`) is refused to file tools and to commands
  that name it, except the two skill folders (`skills/`, `skills-bundled/`),
  which can be read and whose scripts run in place, as a skill expects; file
  tools never write there, and a path with `..` or a symlink out of them is
  refused;
- secrets (variables ending in `_API_KEY`, `_TOKEN`, `_SECRET`, `_PASSWORD`,
  `_PASSPHRASE`) are removed from the environment commands see, except those
  passed on purpose (below);
- credential files (SSH keys, cloud and cluster credentials, sudo rules) are
  never written, and not read through the file tools (below);
- every command is logged to `$OSCAR_HOME/audit/commands.jsonl`.
Prefer the workspace; say what you are about to touch outside it.

**workspace** — `bash` runs inside a private Linux namespace: only `/usr`,
`/bin`, `/lib*` (read-only), a private `/tmp` and the workspace (at `/work`)
exist, and there is no network. `.git` is read-only. File tools accept only
workspace paths. If the kernel cannot provide the sandbox, `bash` refuses to
run. `web_fetch` is the only network access (public http(s), no private
addresses) — in every mode it is the tool for reading web pages. The
sandbox's root is built in a scratch folder, `oscar-jail-<pid>` in the
temp folder (`TMPDIR`), holding only empty mount points: it is removed when
Oscar exits (a normal end, an early exit, a gateway stopped with SIGTERM).
One left by a process that was killed is removed at a later start, once it
is an hour old and its process is gone (only folders of that name, owned by
you, in the temp folder).

### What the workspace sandbox needs
The sandbox is built with `unshare` (util-linux), `chroot` and
`/usr/sbin/capsh` (libcap2-bin), inside a user namespace that an ordinary
user may create; it does not use bubblewrap or Docker, so installing those
changes nothing. `oscar doctor` checks it on every run: the `confinement`
line says whether it can start, and when it cannot, `reason:` says why and
what fixes it (the same text `bash` answers with in the workspace sandbox).
Host mode does not need it.

- **Ubuntu 23.10 and later (24.04 included)** keep unprivileged programs
  from using user namespaces through AppArmor
  (`kernel.apparmor_restrict_unprivileged_userns = 1`), so for any user
  but root the sandbox cannot start. Root is not restricted. To allow
  them for every program on the machine:
  ```bash
  sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0
  echo 'kernel.apparmor_restrict_unprivileged_userns = 0' | sudo tee /etc/sysctl.d/60-userns.conf
  ```
  This turns off a hardening Ubuntu added on purpose (it narrows what an
  attacker who already runs code as a user can reach in the kernel);
  decide for the machine, not for Oscar. The alternatives keep it on: host
  mode with the approval gate, `sandbox = "docker"`, or Oscar itself in a
  container ([docker.md](docker.md)).
- **Older Debian** kernels switch unprivileged user namespaces off with
  `kernel.unprivileged_userns_clone = 0` (`sudo sysctl -w
  kernel.unprivileged_userns_clone=1`); some hardened systems set
  `user.max_user_namespaces = 0`.
- **Inside a container** user namespaces are usually forbidden; the
  container is the boundary there, so use host mode.

### Docker
**docker** — `bash` runs in a long-lived container made for the workspace,
through the `docker` program (install Docker; Oscar links no Docker client,
and `OSCAR_DOCKER_PROGRAM=podman` uses Podman instead). If `docker` is
missing or the daemon does not answer, commands are refused — never run on
the host instead.
- **One container per workspace and Oscar process**, made on the first
  command (the image is pulled then), reused for every command after, and
  removed when Oscar exits or after `docker_idle_minutes` (default 30)
  without a command and with no background process in it; the next command
  makes a new one. A container left behind by an Oscar process that died is
  removed by `oscar docker clean` (`--all`: every Oscar container). The chat
  gateways keep theirs while they run and the idle timer removes it.
- **What commands reach:** the workspace, mounted at the same path (the
  starting directory), a private `/tmp` (also the home folder), the image's
  own files, and `docker_mounts` you add (`host:container[:ro]`,
  comma-separated). Nothing else on this machine. Oscar's own home is never
  mounted (a mount that is, holds or is inside it is refused), nor the
  Docker socket. Every `.git` in the workspace is mounted read-only, as in
  the workspace sandbox; a `.git` a command creates is disarmed afterwards
  and the call fails; a `.git` that appears between commands makes Oscar
  recreate the container so it is read-only too.
- **What file tools reach:** the workspace (the same files the container
  sees), as in the workspace sandbox; extra mounts are for commands only.
- **Hardening:** every capability dropped except `CHOWN`, `DAC_OVERRIDE` and
  `FOWNER` (plus `SETUID`/`SETGID` as root), `no-new-privileges`, at most
  1024 processes, `docker_cpus` (default 2) and `docker_memory` (default
  `4g`; `"0"` for no limit), network on (`docker_network = "off"`: none).
- **Who runs:** you (`--user uid:gid`, so files written in the workspace stay
  yours; packages cannot be installed), or `docker_user = "root"` inside the
  container. Packages and files outside the workspace last until the
  container is removed. Default image `debian:stable-slim`
  (`docker_image`).
- Background processes run in the container; stopping one stops it there.
- Like the workspace sandbox, a workspace that is or contains your home
  directory needs `--allow-home-workspace`.

### SSH
**ssh** — commands *and* file tools work on another machine, through the
OpenSSH client (`ssh`; `OSCAR_SSH_PROGRAM` names another). Settings:
`ssh_host` (a host name or an alias from `~/.ssh/config`), `ssh_user`,
`ssh_port`, `ssh_key`, `ssh_workspace` (the remote folder commands start in
and relative paths are taken from; default: the login folder).
- **One connection:** every call goes through a ControlMaster socket in
  Oscar's runtime folder (`$XDG_RUNTIME_DIR/oscar`, else `$OSCAR_HOME/run`,
  mode 0700), kept ten minutes after the last call and closed when Oscar
  exits. `BatchMode=yes`: keys or an agent, never a password prompt.
- **Host keys stay checked:** `ssh_host_key_check = "accept-new"` (default:
  a new host is remembered, a changed key is refused) or `"yes"` (only hosts
  already in `known_hosts`). Turning checking off is not possible.
- **File tools on the remote host:** `read_file`, `write_file`, `edit_file`,
  `patch` and `search_files` act on the remote files through the same
  connection (`cat` to read, a temporary file and `mv` to write — an
  existing file keeps its mode — `stat`/`cksum` for the stale-file guard,
  `rg` when installed there, else `grep`/`find`, to search; `.gitignore` is
  honoured only with `rg`), with the same caps as locally. Any remote path the
  remote user can reach is reachable; `.git` is still never written by file
  tools. Large outputs are saved in the remote workspace.
- **What stays local:** automatic checkpoints and `/rollback` (they copy
  local files, so they are off over SSH), diagnostics from language servers,
  workspace context files (`AGENTS.md` …) and `@path` references, which are
  read from the folder Oscar started in. The commands Oscar itself runs on
  this machine are only `ssh`.
- Each command runs in its own session on the remote host, so a timeout or
  `process_manage kill` stops everything it started there; background
  processes run there too, their input and output carried by their own
  `ssh`.

**In every mode** the approval gate, the audit log
(`$OSCAR_HOME/audit/commands.jsonl`, with `docker_command` / `ssh_command`
entries), redaction of what the model sees and the removal of secrets from
the environment work the same way: `docker` and `ssh` never get your API
keys, so nothing can pass them into a container or forward them to a host.
`oscar doctor` shows the backend and whether it answers, and the model is
told where its commands run.

## Credential files and protected paths
Some files give whoever writes them a way into your machine or accounts:
SSH keys and `authorized_keys` (`~/.ssh/`; its `config` and `known_hosts`
are ordinary files), `~/.aws/`, `~/.kube/config`, `~/.netrc`, `~/.gnupg/`,
`/etc/sudoers` (with `/etc/sudoers.d/`), Claude Code's own settings
(`~/.claude/settings.json` and `settings.local.json`, and the same two in
`CLAUDE_CONFIG_DIR`), its sign-in file beside them (`.credentials.json`)
and the Anthropic profiles in `~/.config/anthropic/credentials/` — in
your home folder and any other (`/root`,
`/home/<user>`). Claude Code's settings are on the list because of the
`claude-code` provider: Oscar hands their sign-in part to Claude Code, and
an `apiKeyHelper` there is a command Claude Code runs when it starts, an
`env` entry there can send its traffic elsewhere. They are guarded in a
user's home folder (yours, root's, and the homes of the people in the
machine's user list: accounts with a shell to sign in to and a number
from `UID_MIN` on, 1000 where `/etc/login.defs` does not say; the
accounts of services, with homes like `/var/www`, are none), not under
any `/home/<name>`: a project kept at `/home/work` has a
`.claude/settings.json` of its own. The sign-in settings Oscar hands to
Claude Code as a provider
(`/tmp/oscar-claude-code-<pid>-<random>/sign-in.json`, or under `TMPDIR`)
are on the list too while they are there. A project's own
`.claude/settings.json` in the workspace is an ordinary file; the rest of
`~/.claude` (`CLAUDE.md`, skills) is too. In every mode and approval mode,
whatever the rules:
- **No tool writes them.** `write_file`, `edit_file` and `patch` refuse them
  by their real path (a link leading there is refused too), before anyone is
  asked; `bash` refuses a command that writes one by name — a redirect (`>>
  ~/.ssh/authorized_keys`), `tee`, `cp`/`mv`/`install`/`rsync`/`scp`/`ln` to
  one, into the folder it stands in under its name (`cp .netrc ~/`), or
  into a folder that is kept for them under any name (`cp notes.txt
  ~/.kube/`, `ln -sfn /tmp/c ~/.aws`: `~/.ssh`, `~/.aws`, `~/.gnupg`,
  `~/.kube`, `~/.config/anthropic/credentials`), an archive unpacked
  there (`tar -C ~/.ssh -xf`, `unzip -d`), `dd of=`, `rm`, `chmod`, `mkdir`, `sed -i`,
  `ssh-keygen -f`, the same after `cd` into the folder on the same line
  (`cd ~/.kube && echo … > config`), also behind `sudo`, `env` or `sh -c`
  — and a command run in one of those folders (`workdir`). `~/.claude`
  in a user's home (and a `CLAUDE_CONFIG_DIR`) holds ordinary files
  beside its settings and sign-in, so a file copied into it is judged by
  the name it gets there: `cp CLAUDE.md ~/.claude/` asks like any copy,
  `cp settings.json ~/.claude/` is refused; a move, a copy of a whole
  folder, an archive, a name the command does not show (`cp "$f"
  ~/.claude/`, `cd ~/.claude && tee "$name"`) and anything put in the
  folder's place (`ln -sfn x ~/.claude`) are refused. Deleting counts
  as writing: `rm`, `rmdir`, `unlink`, `truncate` and `find … -delete`
  are refused for these files and folders (`rm -rf ~/.kube`, `find ~/.ssh
  -delete`), and for every [secret store](#secret-stores-reading-keys-always-asks)
  named by its path (`rm ~/.claude.json`, `rm -rf ~/.codex`), by `~` as
  by the whole path. That shell check reads the command's words; it is
  a guard, not a sandbox.
- **The file tools do not read them**, nor a project's environment files
  (`.env`, `.env.<name>`, `.envrc`; templates like `.env.example` stay
  readable): `read_file` and `@` references refuse, `search_files` skips
  their contents, `@diff` and `@git:N` leave `.env` files out. `.env` files
  can still be written — Oscar can set one up for you without reading the
  values back.

`protected_paths` adds more paths (absolute or `~/…`, comma-separated): no
tool reads or writes anything under them. `allow_credential_paths = "on"`
turns the built-in list off (never your `protected_paths`, never Oscar's own
folder or `.git`): **dangerous** — a prompt injection could then plant an SSH
key or read your cloud credentials; use it only for a run you watch.

## Secret stores: reading keys always asks
Some files are nothing but keys. A shell command that reads one is
dangerous (confirm tier): a human answers every time, in every approval
mode — auto and smart included — whatever your allow rules, it is never
remembered for the session (no "allow for this session" is offered for
it), and with nobody to ask it is refused. A key
read into the conversation is a key the model, the provider and the
transcript have seen, and it takes one line (`echo ${KEY:0:4}`) to start
leaking it. The prompt names the file and what it holds — `reads a
credential file: ~/.codex/auth.json (another agent's keys)` — never its
contents.

The secret stores, in your home folder and any other (`/root`,
`/home/<user>`, `/Users/<user>`):
- **Other agents' key files**: the `.env`, `auth.json` and credential files
  in another agent's home folder (for the agents Oscar can import from),
  `~/.claude/.credentials.json` and `~/.claude.json` (in
  `CLAUDE_CONFIG_DIR` too, when that is set), `~/.codex/auth.json`,
  OpenClaw's (`~/.openclaw/credentials/`, `.env`, `openclaw.json`,
  `auth-profiles.json`), the GitHub CLI's `~/.config/gh/hosts.yml`, and
  Anthropic profiles' saved sign-ins (`~/.config/anthropic/credentials/`).
- **Claude Code's settings**: `~/.claude/settings.json` and
  `settings.local.json` (and the same in `CLAUDE_CONFIG_DIR`), which can
  hold a key or a token in their `env` block and the command that prints
  one. The file tools do not read them either, and no tool writes them
  (see above). A project's `.claude/settings.json` in the workspace is not
  one of them. The same for the copy of their sign-in part that Oscar
  hands to Claude Code when it runs it as a provider: it lies in a
  private folder among the temporary files
  (`/tmp/oscar-claude-code-<pid>-<random>/sign-in.json`, or under
  `TMPDIR`, also written as `$TMPDIR/…`) until Claude Code has read it:
  the seconds it takes Claude Code to start. A search of all of `/tmp`
  (`grep -r … /tmp`) is not asked about for it.
- **Your own credentials**: SSH private keys (every file in `~/.ssh` but
  public keys, client configuration — `config`, `config.d/`, `*.conf` —
  `known_hosts` and `authorized_keys`),
  `~/.aws/credentials`, `~/.netrc`, `~/.docker/config.json`,
  `~/.kube/config`, `~/.git-credentials`, `~/.pgpass`, `~/.npmrc`,
  `~/.pypirc`, GnuPG private keys (`~/.gnupg/private-keys-v1.d/`,
  `secring.gpg`).
- **Oscar's own keys**, in any of its homes (`OSCAR_HOME`, `~/.oscar` and
  its profiles): `credentials.env`, `matrix.env` and every other `*.env`,
  `*-secret` files, `dashboard.token`, `auth/`, `mcp/tokens/`, `vault/`.
  These are not asked about but refused, in every mode: Oscar's home is out
  of reach for tools (in host mode a command naming it does not run either).
- **`.env` files outside the workspace** (`.env`, `.env.<name>`, `.envrc`;
  templates like `.env.example` excepted). Inside the workspace they are
  your project's, and reading one through the shell is judged as before.
- **What a process was given**: `/proc/<pid>/environ` (the variables a
  process was started with, its keys among them), and a file named by way
  of a process instead of by its own path (`/proc/<pid>/cwd/…`,
  `/proc/<pid>/fd/<n>`: which file that is, is not in the command).
  `/proc/<pid>/root/…` is judged as the path behind it. The rest of
  `/proc` (`cpuinfo`, a process's `status` or `cmdline`) is read as
  before.
- Your `protected_paths`.

What counts as reading: any program that names such a file (`cat`, `less`,
`head`, `grep`, `awk`, `sed`, `cut`, `strings`, `xxd`, `base64`, `jq`, `cp`,
`scp`, `rsync`, `tar`, `zip`, `source` or `.`, a path in `python -c`,
`node -e` or `ssh host '…'` code …); input redirection (`< file`,
`$(< file)`); a folder that holds one, given to a program that copies,
archives or searches folders (`cp -r ~/.ssh …`, `tar czf x.tgz ~`, `grep -r
KEY ~`, `rg KEY ~/.codex`); and names handed to a reader by `xargs` or
`find -exec`. The path is found however it is written — `~`, `$HOME`,
`$OSCAR_HOME`, `/root/…`, a variable set earlier in the command, after `cd`,
a glob that could match (`~/.ssh/*`, `~/.codex/*`), braces — and wherever it
sits: inside `sh -c`, `$( … )`, backticks or `eval`, behind `env`, `sudo`,
`timeout` or `nice`. Sending one away (`curl -d @file`, `-F f=@file`, `-T`,
`wget --post-file`) is refused outright, like any credential file.

What does not count: listing names or looking at metadata (`ls`, `stat`,
`test -f`, `du`, `find` without `-exec`, `echo` of the path) — `ls
~/.codex` is judged as before, since names are not keys; using a key
without showing it (`ssh -i ~/.ssh/id_ed25519`, `ssh-add`, `ssh-keygen
-y`); public keys, `known_hosts` and `config`. The file tools (`read_file`,
`search_files`, `@` references) do not read secret stores at all, as with
the credential files above. `allow_credential_paths = "on"` turns this list
off too (never your `protected_paths`). Like the rest of the classifier,
this reads the command's words: a script that opens a key file by a path it
computes is not seen, which is why the workspace sandbox or a container is
what keeps a key out of reach.

To give Oscar a key, use `oscar setup` (or write `credentials.env`
yourself). The model is told never to print a secret or any part of one,
and not to take keys from other programs' files.

## What commands may carry
Two checks read what a command carries, beyond which programs it runs, and
refuse it outright (deny tier: no mode, rule or person lets it run):
- **Invisible or direction-changing characters** — zero-width spaces and
  joiners, right-to-left overrides and isolates, tag characters, stray
  variation selectors: what you would approve is not what would run. Emoji
  sequences (`👩‍💻`, `ℹ️`) are fine. Input sent to background processes is
  checked the same way.
- **Secrets sent away by `curl` or `wget`**: a key shape (`sk-…`, `ghp_…`,
  `AKIA…`, a private key …) or a secret variable (`$OPENAI_API_KEY`,
  `${DB_PASSWORD}`) in a request body (`-d`, `--data*`, `-F`, `--json`,
  `--post-data` …) or in the URL, or a credential or `.env` file uploaded
  (`-F file=@.env`, `-T ~/.ssh/id_rsa`, `--post-file`). An `Authorization`
  header is ordinary API use and is not refused.

## Persistence and poisoning
A web page, a search result, an email or someone else's chat message can
carry instructions meant for the model. Within one conversation the
approval gate and the sandbox limit what they can do; the risk that
outlives it is that they get **kept** — in memory or a skill — and steer
every later session. What Oscar keeps is screened on the way in:

- **Built-in memory** (`memory` tool, `MEMORY.md`, `USER.md`): an entry
  that looks like a credential, has invisible or direction-changing
  characters, steers the model, deceives you, sends data away, runs remote
  code or is obfuscated is refused, and entries are at most 2,000
  characters. `memory_write_approval = "ask"` makes every change wait for
  you (`/memory pending`).
- **A memory provider's write tools** (`hindsight_retain`, `mem0_add`,
  `honcho_conclude`, `supermemory_store`, `mnemosyne_remember` … see
  [connectors](connectors.md#memory-providers)): the same content screen (not
  its size limit), before anything is sent. Everything sent to a provider is
  redacted and loses invisible characters; recalled memories lose them too
  and come fenced as recalled data.
- **Skills**: every write (the model's `skill_manage`, the background
  review, `/learn`, accepting a proposal, installs) goes through the skill
  scan; a locked skill is never changed; every change is in the ledger
  (`oscar skills rollback`).
- **The background reviews after untrusted content**: when a conversation
  read web pages, search results, browser pages, an untrusted MCP server,
  mail or other people's messages since its last review, what the reviews
  would change waits for you — the skill as a proposal, memory in `memory
  pending` — with a notice saying why and how to decide (✅ / ❌ on it in a
  chat gateway, `!accept` / `/accept` typed)
  (`review_untrusted = "propose"`, the default; see [skills and
  learning](skills-and-learning.md#learning) for the full list and how to
  change it).

Not scanned by Oscar: what a memory provider stores or extracts on its own
side from the exchanges it is sent (its own model reading the
conversation), and files you or a command write into the workspace (a
project's instruction files are checked when they are read: see [persona
and project files](skills-and-learning.md#persona-and-project-files)). Not
counted as untrusted content by the reviews: `session_search` results,
configured `source_query` sources, trusted MCP servers and recalled
memories. `/learn` from a web address you name is your choice of source:
it is written like a file, and the ledger entry names the address.

## Secret variables for skills (`terminal_env_passthrough`)
Commands never inherit Oscar's secrets. Two things pass some back to one
conversation's commands (the workspace sandbox and the host; containers and
SSH hosts get none):
- **A loaded skill's variables**: while a skill that declares
  `requires.env` (or `required_environment_variables`) is loaded in a
  conversation — by `skill_view` or a `/skill` command — those variables are
  passed to the commands that conversation runs, with their values from the
  environment or `credentials.env`. A skill never gets Oscar's own secrets
  this way: provider keys (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY` …),
  `OSCAR_*`, the chat gateways' `MATRIX_*`, `TELEGRAM_*`, `DISCORD_*`, `SLACK_*`, the
  vault's `BW_SESSION` and `OP_SESSION_*`.
- **`terminal_env_passthrough`**: names you list (comma-separated) are
  always passed — Oscar's own secrets too, if you name them.

The trade-off: whatever runs in those commands can read a passed variable
and send it anywhere the command can reach (the shell check above refuses
the obvious `curl -d "$TOKEN"`, not every way out). Install skills you trust,
and keep the list short.

## Policy tiers for shell commands
| Tier | Examples | What happens |
|---|---|---|
| allow | `ls`, `cat`, `grep`, `head` | runs |
| ask | writing files, `git commit`, `cargo build`, unknown programs, pipelines | asks (auto mode approves, smart mode lets the reviewer decide first, an allow rule runs it) |
| confirm | `rm -r`, `git reset --hard`, `git clean -f`, force push, `chmod -R`, `find -delete`, `rsync --delete`, `dd of=`, `truncate -s`, `curl … \| sh`, `eval "$x"`, `kubectl delete`, `psql -c 'DROP TABLE …'`, reading a [secret store](#secret-stores-reading-keys-always-asks) (`cat ~/.codex/auth.json`, `grep KEY /srv/app/.env`) | asks a human, even in auto or smart mode and with an allow rule — every time, unless a person allowed that exact command in that folder [for the session](#answers) (only some kinds can be); refused when nobody can answer |
| deny | `rm -rf /`, `rm -rf ~` (a home folder or all in it, however it is spelled), writing to block devices, `mkfs`, `shred`, writing or deleting a credential file, invisible characters, a secret sent by `curl`/`wget` | refused in every mode, whatever the rules |

A command's verdict includes what runs inside it: `sh -c '…'`, `$( … )`,
backticks, `<( … )`, `eval` and a here-string that feeds a shell (`sh
<<<"…"`) are judged by their contents, so a dangerous or refused command
in one makes the whole line dangerous or refused. So is what stands
behind an assignment (`FOO=1 rm -rf x`), in a subshell or a group, inside
`if`, `while`, `for` or `case`, after `time`, `command`, `exec`, `nohup`,
`nice` and the like, behind `sudo` with its options or `su -c`, under an
escaped or quoted name (`r\m`, `'rm'`), and git with `-C` or `-c` before
its subcommand.

**What the command does not show.** A shell runs whatever it is given, so
a string for one that the line does not spell out is dangerous like a
shell at the end of a pipe, and asks a person every time: `eval "$x"`,
`eval "$(curl …)"`, `sh -c "$cmd"`, `bash -c "$(curl …)"`, `bash <<<
"$cmd"`, `python3 <<< "$code"`, and a here-document with no quoted word
after `<<` that has such a line in it (`sh <<EOF` or `ssh host <<EOF` with
`$cmd` or `$(cat script)` on a line, `python3 <<EOF` with `$code`, `psql
<<EOF` with `$sql`). What is spelled out is judged as the command it is,
and a variable only as an argument changes nothing (`sh -c "cd $dir &&
ls"`, `eval "export FOO=$bar"`, `psql <<EOF` with `WHERE id = $ID`).

An interpreter that is given no script takes its program from its input,
so one at the end of a pipe is the same as a shell there: `curl … |
python3`, `… | perl -`, `… | node`, also `ruby`, `php`, `lua`, `Rscript`
and `pwsh`, behind `sudo`, `ssh host` or `docker exec -i`, and with the
input taken from a command or the network (`python3 < <(curl …)`, `sh <
/dev/tcp/…`). With a script, code or a module on its command line the
input is data, and nothing changes: `cat data | python3 script.py`,
`python3 -c '…'`, `python3 -m json.tool`, `perl -ne '…'`.

A script that a command brings from the network is the same again: `bash
<(curl …)`, `sh <(wget -qO- …)`, `source <(curl …)`, `. <(ssh host cat
x.sh)` ask a person, and so does one from a command that is not shown
(`source <($cmd)`). What a program of this machine prints for the shell
is judged by that program alone: `source <(kubectl completion bash)`
asks no more than `kubectl` does. A database client fed from the network
or from what is not shown asks too (`curl … | psql`, `psql < <(curl …)`,
`echo "$sql" | mysql`); a dump does not, from this machine or made on
another (`pg_dump … | psql`, `zcat x.sql.gz | psql`, `psql < dump.sql`,
`ssh host pg_dump shop | psql`), and neither does a client that has its
statements on its command line or in a file, for which the input is
data (`curl … | psql -c '\copy t from stdin'`). And after `set --` on
the line, `"$@"` or `$1` run as a command ask: what they hold then is
what the line put there, which is not followed.

A variable the line itself sets is its value where that is certain: set
once, in a command of its own at the start of the line, to a value that
is written out, and named nowhere else but where it is used (`CMD='cargo
test'; echo "$CMD"; eval "$CMD"` is `eval 'cargo test'`). One that
something else on the line may change is not: `read CMD`, a loop,
`CMD+=…`, an assignment behind `&&` or in a function, anything after
another `eval`, `source`, `trap`, `read` or `printf -v`, after a command
whose program the shell works out (`$r CMD`), after `${!name}`, and
anywhere on a line that names `IFS`.

`eval` of what a few tools print for the shell they are started from stays
ask-tier, in exactly these forms and no others: `eval "$(ssh-agent -s)"`
(also without `-s`, without the quotes, or in backticks), `$(direnv hook
bash)`, `$(starship init bash)`, `$(zoxide init bash)`, `$(mise activate
bash)` (each also for `zsh`), `$(pyenv init -)`, `$(pyenv init --path)`,
`$(pyenv virtualenv-init -)`, `$(brew shellenv)` (also as
`/opt/homebrew/bin/brew`, `/usr/local/bin/brew` or
`/home/linuxbrew/.linuxbrew/bin/brew`), `$(fnm env)` (also with
`--use-on-cd`), `$(rbenv init -)` (also `- bash`, `- zsh`), `$(nodenv init
-)`, `$(goenv init -)`, `$(jenv init -)`, `$(plenv init -)`, `$(direnv
export bash)` (also `zsh`), `$(conda shell.bash hook)` (also `shell.zsh`,
`shell.fish`), `$(opam env)` and `$(opam env --switch=<name>)`,
`$(minikube docker-env)` and `$(minikube -p <name> docker-env)`; a
`<name>` is letters, digits, `.`, `_` and `-`, written out. Anything more
in the substitution (`eval $(ssh-agent -s; …)`), another path
(`$(/opt/conda/bin/conda shell.bash hook)`), or a name the shell works out
(`-p "$profile"`) asks. So does a line that may make the tool's name mean
something else: one that sets `PATH` (`export PATH="$HOME/.pyenv/bin:$PATH";
eval "$(pyenv init -)"`), defines a function or an alias, or uses `hash -p`
or `enable -f`.

A function or an alias the line defines is what its name runs from there
on, `ls` and `cat` included: `f() { sh; }; curl … | f` is a shell fed by a
pipe, `f() { eval "$1"; }; f "$x"` runs what is not in the command, and
`run() { "$@"; }; run rm -rf build` is `rm -rf build`. A function that
only uses what it is given (`log() { echo "$1" >> log.txt; }`) changes
nothing.

**Commands in options.** Some ordinary programs run a command that one of
their options names: `ssh -o ProxyCommand=…` and `LocalCommand`, `rsync
-e` and `--rsh`, `tar --to-command`, `--checkpoint-action=exec=…` and
`-I`, `git rebase -x`, `git submodule foreach`, `git bisect run`, the
filters of `git filter-branch`, `git -c core.sshCommand=…` and
`alias.x=!…`, `sort --compress-program`, `find -exec`, `xargs`, the
program `awk` is given (`system("…")`, `print | "…"`, `"…" | getline`),
`vim -c '!…'`. That command is judged like any other: `rsync -e ssh` is
`ssh` and `git rebase -x 'cargo test'` is `cargo test`; a dangerous one
asks a person every time, and so does one that is not in the command
(`rsync -e "$RSH"`, `awk '{system($0)}'`), and what `awk` prints into a
shell (`print … | "sh"`).

The same for a variable whose value a program runs as a command, set in
front of the command, with `env` or `sudo`, or with `export` for the rest
of the line: `GIT_SSH_COMMAND`, `GIT_SSH`, `GIT_PROXY_COMMAND`,
`GIT_EXTERNAL_DIFF`, `GIT_PAGER`, `PAGER`, `MANPAGER`, `GIT_EDITOR`,
`GIT_SEQUENCE_EDITOR`, `EDITOR`, `VISUAL`, `GIT_ASKPASS`, `SSH_ASKPASS`,
`SUDO_ASKPASS`, `LESSOPEN`, `LESSCLOSE`, `RSYNC_RSH`, `BROWSER` and
`PROMPT_COMMAND`. `GIT_SSH_COMMAND='ssh -i key' git fetch`, `EDITOR=vim`
and `PAGER=cat` are what they were; `EDITOR='rm -rf x' crontab -e` and
`GIT_SSH_COMMAND="$x" git fetch` ask a person. `BASH_ENV` and `ENV` ask
when the file they name is made on the spot (`BASH_ENV='$(…)'`).

**Text is not a command** where the line only keeps or sends it: the
lines of a here-document that `cat` or `tee` writes to a file, the message
of `git commit -m "$(cat <<'EOF' … EOF)"`, the title or body `gh` and
`glab` post, the body `curl -d "$(cat <<'EOF' … EOF)"` sends, and a
variable set to one (`BODY=$(cat <<'EOF' … EOF)`), each with a quoted word
after `<<`. Megabytes of it are read in a fraction of a second. Where the
line then runs the variable (`eval "$BODY"`, `sh -c "$BODY"`, `$BODY`,
`echo "$BODY" | sh`), its text is the command that is judged.

A command that runs somewhere else is judged by what it runs there:
`ssh host '…'`, `ansible … -a "…"` (the `shell`, `command` and `raw`
modules; `file` with `state=absent` too), `docker`, `podman` and `kubectl
exec`, `nsenter`, `chroot`, `systemd-run`, `watch`, `flock`. A dangerous
command on the other side is dangerous here and asks a person every time
(no grant for the session); one that would be refused on this machine
(writing under `/etc`, `rm -rf /`) is asked about rather than refused,
since on a server you administer that is your decision. What is harmless
there runs as before: `ansible web -m shell -a "apt-get install -y nginx"`
does not ask more than it did. A program whose name the shell computes is
dangerous when it is used like a destructive one (`$RM -rf x`, `a=rm; $a
-rf x`, `{rm,-rf,x}`), and so is an interpreter one-liner that deletes a
tree or runs a dangerous command (`python3 -c "shutil.rmtree(…)"`,
`perl -e 'system("rm -rf …")'`). Dangerous as well, here and on the other
side: a shell fed by a pipe (`… | sh`, `… | bash -s`, `… | ssh host`), an
interpreter with no script fed by one (`… | python3`),
`docker` and `podman` `system prune`, `volume rm` and `prune`, `container
prune`, `image prune -a`, `rm -f` or `-v`, `rmi -f`, `compose down -v` or
`--rmi` and `compose rm -f` or `-v`, `kubectl delete`, `drain` and
`replace --force`, `helm uninstall`, `terraform destroy`, `state rm` and
`workspace delete` (`tofu` too), `crontab -r`, and:

- `rsync` with `--delete` (in any of its forms) or `--remove-source-files`,
  unless `-n` or `--dry-run` only asks what would go (as an option of
  its own: after `--exclude` it is a pattern);
- cloud storage: `aws s3 rm --recursive`, `s3 rb` and `s3 sync --delete`,
  `gsutil rm -r` or `-m rm`, `rb` and `rsync -d`, `gcloud storage rm -r`,
  `az storage … delete-batch`, `rclone delete`, `purge` and `sync`, `mc rm
  -r` and `rb`;
- cloud resources: any `aws` call named `delete-…`, `terminate-…` or
  `purge-…` (`aws ec2 terminate-instances`, `aws rds delete-db-instance`),
  `gcloud … delete` (instances, databases, clusters, projects), `az …
  delete` and `purge` (`az group delete`);
- databases: `dropdb`, `mysqladmin drop`, `redis-cli flushall` and
  `flushdb`, SQL with `DROP DATABASE`, `DROP SCHEMA`, `DROP TABLE` or
  `TRUNCATE` given to `psql -c`, `mysql -e`, `mariadb -e`, `sqlite3` or
  `clickhouse-client -q`, or fed to one of them by a here-document or a
  here-string (in any case of letters), and `mongosh --eval` with
  `dropDatabase()` or `.drop()`.

Stopping and restarting things (`docker stop`, `kubectl scale` or
`rollout`, `systemctl restart`) asks like any change, and so do the
everyday calls of the same tools (`aws s3 cp`, `aws s3 rm` of one object,
`rclone copy`, `psql -c 'select …'`, `crontab -l`).

**What is not looked into.** The check reads the command line, not what
runs behind it: a script file or a playbook, a script written in one call
and run in the next, a program Oscar does not know, a file of SQL (`psql
-f`) and a `DELETE` or `UPDATE` whose `WHERE` decides what goes, the calls
of cloud command lines that change things without deleting them (`aws ec2
stop-instances`, `gcloud … update`), a command named in a configuration
file (`~/.ssh/config`, `.gitconfig`), a script a program of this machine
prints on the spot (`source <(tool completion bash)`, `bash <(./gen.sh)`:
the program is judged, what it prints is not), a program whose name is
in a variable (`$TOOL build`) when its arguments do not read like a
destructive command. For work you do not watch,
`approve = "ask"` or the workspace sandbox is the safer setting.

Other tools: `write_file`, `edit_file`, `patch`, `skill_manage`, `web_fetch`
and Lua tools that write ask; reading (`read_file`, `search_files`,
`skills_list`) does not. `vision_analyze` asks for an `http(s)` image (the
request goes wherever the model points, and the address itself can carry
data away), like `web_fetch`; a local file or a `data:` URL runs freely. Restoring a checkpoint (`/rollback <n>`, `!rollback
<n>`, `oscar rollback <n>`) is a write and asks the same way. Calls under
another agent's tool names (`terminal`, `delegate_task`, `web_extract`,
`cronjob_manage`, `mcp__<server>__<tool>`) are judged as the Oscar tool they
name.

## Oscar's own settings
The agent cannot loosen Oscar's safety settings for itself. Writing Oscar's
home folder is refused (above), and Oscar's own command line is held to the
same line in two layers:
- **The classifier** puts every `oscar` command that changes the security
  posture in the confirm tier — a human answers every time, in every mode,
  and with nobody to ask it is refused: `oscar config set|unset` of anything
  but display settings (`theme`, `model`, `personality`, `timestamps`, the
  `*_typing`/`*_progress` switches …) and `oscar config edit`; `oscar
  approvals add|remove|suggest`; `oscar mcp add|enable|login`; `oscar
  profile install|update|use|import`; `oscar hooks allow`; `oscar plugins
  install|enable|update`; `oscar skills install|update|tap|trust`; `oscar
  auth` (but `status`); `oscar dashboard user …`; `oscar gateway install`;
  `oscar pairing approve`; `oscar telegram|discord|slack owner`; `oscar proposals
  accept`; `oscar setup`; `oscar restore`; `oscar import --apply`. It finds
  them however they are written: a path to the binary, behind `env`,
  `sudo`, `nohup`, `command`, inside `sh -c`, `$( … )`, backticks, `eval`
  or a quoted command string, after global flags (`-p work`), and a program
  the shell computes (`$(which oscar) config set …`). A command that
  mentions `OSCAR_TOOL_SHELL` is confirm-tier too.
- **The binary**: every shell a tool starts (the host, the workspace
  sandbox, a container) has `OSCAR_TOOL_SHELL=1`, and there the same
  subcommands refuse to run — so a call the classifier did not catch (a
  script that runs `oscar config set …`) still fails. There is no "type yes"
  way past it, since a tool can get a terminal of its own and type the
  answer: such a change is made from your own terminal, even when you
  approved the command in a chat. (If a shell of your own ever carries the
  variable, `unset OSCAR_TOOL_SHELL` there.)

Neither layer is a sandbox: with `sandbox = "host"` and auto approvals the
agent runs code as you, and the workspace sandbox or a container is what
keeps it away from Oscar's home.

## Approval modes
- `auto` (default): ask-tier calls (writes, most commands, web and MCP
  calls, builds) run without asking, each after an audit line in
  `$OSCAR_HOME/audit/approvals.jsonl`. Dangerous (confirm-tier) commands
  still ask a human, and are refused when nobody can answer; deny-tier
  commands stay refused.
- `ask`: ask the human before every call that needs approval; with no
  terminal, refuse.
- `smart`: a cheap model (the *reviewer*) judges each ask-tier call first
  (see below); what it neither approves nor refuses is asked as in `ask`.
- `never`: refuse everything that needs approval.

Two other names are accepted wherever a mode is read (`approve` in
config.toml, `--approve`, `OSCAR_APPROVE`, `/approvals`, `!approvals`):
`manual` is `ask`, and `off` is `auto` — never more than `auto`, so
dangerous commands still ask a person even with approvals "off".
(`unattended_approve` keeps its own words: there `off` is `never`.)

`oscar setup` offers the choice, with `auto` selected; a mode already in
`config.toml` is kept. Before this default, it was `ask`: set
`approve = "ask"` to keep being asked about everything.

Set it with `approve = "smart"` in `config.toml`, `OSCAR_APPROVE=smart` or
`--approve smart`. The mode applies to every surface with a person: the
terminal chats, `oscar run`, the Matrix, Telegram, Discord and Slack gateways and
editors over ACP (asked in the editor). Surfaces with nobody to ask follow
`unattended_approve` instead (below). [Hooks](hooks.md) can refuse calls the
gate allowed, never allow what it refuses. In a gateway, auto mode means only
dangerous (confirm-tier) commands are asked in the room; restart the gateway
after changing it.

`send_message` asks before posting into any chat other than the one the
conversation is in, and "allow for this session" covers that one chat;
`cronjob` asks before creating, changing, running or removing a job.

## Smart approvals
With `approve = "smart"`, an ask-tier call goes to the reviewer before a
person sees it. The reviewer gets the exact command or arguments, the tool,
the workspace and what the user asked this turn (a helper's calls are judged
against the user's request, not the helper's instructions), all with secrets
redacted, and answers one of:
- **approve**: the call runs, and `approvals.jsonl` gets a `smart_approved`
  line naming the reviewer (`provider:model`) and its reason;
- **deny**: the call is refused, and the model is told the reviewer's reason
  (`smart_denied` in the audit log);
- **ask**: a person is asked, exactly as in `ask` mode.

A reviewer that fails, times out (45 s) or answers anything unclear counts as
"ask". Dangerous (confirm-tier) commands never go to the reviewer, nor does
filling or saving a login (`browser_vault`): a person always decides them.
Deny-tier commands are refused before anyone is asked.
The terminal shows each decision as an `[approve:smart]` line.

The reviewer is `approval_model` (config key, or `OSCAR_APPROVAL_MODEL`) on
the same provider and key as the main model, without the fallback chain;
unset, the provider's cheap model where Oscar knows one, else the main
model. `oscar doctor` names it. What the reviewer is shown is data, and it is
told so, but it is still a model reading text the agent chose: keep `smart`
for work where an occasional wrong "approve" of an ask-tier command is
acceptable, and use rules for what must never run.

## Allow and deny rules
Standing rules in `config.toml`:
```toml
allow = ["git status", "cargo test *", "web_fetch", "mcp_github_*"]
deny  = ["git push", "curl *"]
```
A pattern with a space is a **shell command pattern**, matched word by word
from the start of the command: `git status` covers `git status --short` but
not `git statusx` or `git -c x status`; a word may contain `*`, a lone `*`
stands for one word and a trailing `*` for whatever follows (`make *` covers
plain `make` too). A single word is a **tool name**, `*` allowed
(`mcp_github_*`). Patterns are plain words: quotes, `$`, `;`, `|`, `&`,
redirects and parentheses are refused.
- **Deny rules beat everything**: a call that matches one is refused, whatever
  its tier, mode or allow rules ("matches your deny rule `…`"). For commands
  they match the words anywhere, including inside quotes, `sh -c` strings,
  `$(…)` and after `sudo` or `env`, so they can refuse more than you expect,
  never less. They also apply to input sent to background processes.
- **Allow rules** let an ask-tier call run without asking, in every mode and
  on every surface (also `never` and unattended runs). They never apply to
  confirm-tier (dangerous) commands, and nothing turns a deny-tier refusal
  into a run. A compound command runs only when every part of it is covered
  (each program by a rule or by being read-only, output only to `/dev/null`);
  a command an allow rule cannot read completely (`$`, backticks, `<(…)`,
  `eval`) still asks. `bash`, `process_manage` and `browser_vault` cannot be
  allowed by name; `*` alone is refused (use `auto` mode for that).
- Tool names from other agents mean Oscar's tool: `deny = ["terminal"]`
  refuses `bash`, `allow = ["web_extract"]` allows `web_fetch`,
  `mcp__github__*` matches `mcp_github_*`.

Manage them with `oscar approvals list`, `oscar approvals add "cargo test *"`
(`--deny` for the deny list) and `oscar approvals remove "…"`, or edit
`config.toml`. Rules added anywhere apply at once to running chats and
gateways. `oscar approvals suggest` reads the audit log and proposes allow
rules for commands and tools approved often (by you, auto mode or the
reviewer; three times by default, `--min N`), never for dangerous ones; you
pick which to add (on a terminal, or with `--add 1,3`). `oscar doctor` counts
the rules and reports patterns it could not use.

## sudo
In host mode a command may use `sudo`. The approval gate decides on the
command as written, like any other (sudo keeps its tier); then:

- every `sudo` the shell runs as a command becomes `sudo -n`, so it never
  asks on the terminal (where it would fight the full-screen chat) and never
  reads the command's input;
- when sudo is set up not to ask (NOPASSWD), that is all;
- when it needs your password, the terminal chats (`oscar chat`, the line
  chat) ask for it with a hidden prompt. It is written to the command's
  standard input only, read there by a short preamble that hands it to
  `sudo -S -v` through a pipe, and the command's own `sudo -n` calls use
  that sign-in (dropped again when the command ends). It never appears in a
  command line, the environment, a file, a log, the audit log, the session
  or the model's context, and it is masked if it ever shows in output;
- it is kept in memory for the chat's session (`sudo_password_cache =
  session`, the default) or asked for every command (`never`); a password
  sudo refuses is forgotten and asked again;
- `SUDO_PASSWORD` in `credentials.env` (or the environment), if you choose
  to put it there, is used without asking — in the terminal chats only,
  where a person is present;
- chat gateways, scheduled jobs, `oscar run`, `oscar batch`, API runs and
  `oscar mcp serve` never ask and never use a password: such a command is
  refused with a note saying so. A `pty: true` command that needs the
  password is refused too (the terminal would show it).

`sudo_unattended = "on"` (`OSCAR_SUDO_UNATTENDED`, off by default) lets
those unattended runs use `SUDO_PASSWORD`. **Warning:** sudo is an ask-tier
command, and with approvals on `auto` (the default) or `unattended_approve =
"auto"` nobody answers that question: a gateway message, a scheduled job or
a webhook could then run commands as root after only the automatic approval
check. Turn it on only for a machine and a set of chats you fully trust.

A `sudo` inside quotes or a subshell is left as written and may not get the
sign-in; `oscar doctor` says where a password would come from.

## Answers
Allow once; **allow for this session** (the exact shell command, or the whole
tool for other tools, until the conversation changes; the prompt says
which — for dangerous commands see below); **allow always** (saves an
allow rule, shown in the prompt before you choose: the command with its
subcommand, such as `cargo test`, or the exact command, or the tool's name;
never offered for dangerous commands, compound or wrapped commands, input to
processes, the vault, `send_message`, `cronjob` or the file-writing tools
`write_file`, `edit_file` and `patch`, where a rule would cover every file);
deny.
In the chat gateways `!deny <reason>` refuses and passes the reason (or
what to do instead) to the model.
Line chat and `oscar run`: `y` / `s` / `a` / `n`; after `a` the exact rule is
shown again and written only when you confirm with `y` (otherwise the call
is allowed just this once). Full-screen chat: `y` / `s` / `a` / `n` in the
approval box, which shows the rule before you choose. Matrix: ✅ / 🔁 / 📌 /
❌ pills or `!approve`, `!approve session`, `!approve always`, `!deny`.
Telegram, Discord and Slack: buttons, or `/approve` (Telegram) / `!approve`
(Discord, Slack) and the rest. In a chat, a plain message sent while an approval
waits redirects the turn (with the default `busy_input_mode`) and refuses
the approval; the approve commands never count as a redirect. Only users on
the allowed list can answer.

**A dangerous command for this session.** A dangerous (confirm-tier) shell
command still always goes to a person the first time, in every mode. For
the kinds a task repeats — a recursive delete or permission change,
`find … -delete`, `truncate`, `rsync --delete` between two folders of this
machine, and git's `reset --hard`, `clean -f`, a force push, `branch -D`,
`stash drop`, `checkout .` — the prompt also offers
"allow for this session", and says what that is: **this exact command in
this folder** ("this exact dangerous command in /srv/app for the rest of
the session: it then runs again without asking") runs again without asking
until the conversation ends. Nothing like it is covered: another path,
another flag or one more step asks again, and so do the same words in
another folder — a helper working in its own worktree, the checkout after
a grant given in a worktree, the workspace after `/worktree` (which also
drops the grants). Inside the folder, what the words reach is what the
folder holds when they run: a glob or a symlink is read then. The grant is
kept in memory only, per conversation: a new conversation (`/new`, `!new`),
another chat or room, a restart, a scheduled job or a helper of another
session start without it; it does not count while approvals are `never`
(the mode comes first); and every run under it is written to the audit
log (`session_approved`, with the folder, like the person's own
`approved`) and told to the `approval_decided` hooks
(`"why": "session grant"`); a granted command refused because approvals
are `never` is told to them too (`"decision": "deny"`, `"why": "approval
mode is 'never'"`). "Allow always" is never offered for a dangerous
command. Everything else that is dangerous asks **every time**, and its
reason says so ("… a human must approve, every time"): reading a secret
store, Oscar's own settings, `dd`, a danger behind `sudo`, `su`, `eval` or
a `$( )`, a command whose target is decided elsewhere (it names a `$`
variable, a backtick or `<( )`, or it stands behind `xargs`, whose
targets come from a list: the same words could then delete something
else), a command on another machine or in a container (an `rsync
--delete` with a remote side among them), a here-document or a
here-string fed to a shell, a string for a shell that is not in the
command (`eval "$x"`, `sh -c "$cmd"`), a command an option names (`git
rebase -x`, `ssh -o ProxyCommand=…`), deleting containers, images, cluster
or cloud resources, buckets and databases, `crontab -r`, dangerous input
to a background process, tools of an untrusted MCP server, the vault's
`fill_card`. Editors (ACP) are never offered it for a dangerous command:
their only kind for it is "always", which an editor may keep.

**No answer in time is a deny, and every prompt says so.** Chats wait five
minutes, the terminal chats (full-screen and line chat) half an hour:
someone at a keyboard may step away without losing the turn, and a session
nobody comes back to does not keep a prompt open all night.
`approval_timeout` (seconds, 5 to 86400; `OSCAR_APPROVAL_TIMEOUT`) sets
both. The prompt carries the limit ("⏳ 5 min to answer, then it counts as
denied"), and when it runs out the chat or terminal says "⌛ No answer
within 5 min: bash was not run." In the chats the prompt itself changes
too: on Telegram, Discord and Slack its buttons go and it reads "⌛ Expired: no
answer within 5 min, so it was denied." under its text, on Matrix the
same line is added to it (the reaction pills stay, and a pill pressed
later answers nothing). In the full-screen chat the time runs from when
the box is on the screen: a question asked while another box is open
waits its turn and then has all of its time. The API and editors (ACP)
keep their clients' own limits. `oscar run` and `oscar rollback` wait
until you answer, unless `approval_timeout` is set; with it set, a prompt
that ran out is over: the run goes on, the next line you type goes to the
next prompt, and the program ends without anyone pressing Enter. What you
had typed at that prompt without pressing Enter is thrown away with it
(and said: "What you had typed without Enter was discarded."), so half an
answer cannot become the start of the next one.

**Changing the mode in a conversation.** `/approvals [ask|auto|smart|never]
[save]` (`!approvals` in chats) switches this session's mode at once: the
rules, the reviewer and the questions all follow it; `save` makes it the
default in `config.toml`. `/yolo [save]` (`!yolo` in chats, for the
gateway's admins, like `!approvals`) is the same as `/approvals auto`. It does
**not** approve dangerous commands: those still ask a person (and are
refused when nobody can answer), and refused commands stay refused; it says
so every time.

## Unattended runs
[Scheduled jobs](scheduling.md#what-a-run-can-do), the
[board worker](kanban.md#the-board-worker), the
[API server](api-and-editors.md) and prompts sent through `oscar mcp serve`
have nobody to ask, so
`unattended_approve` (`OSCAR_UNATTENDED_APPROVE`) decides there:
- `never`: calls that need approval are refused at once (the default);
- `auto`: ask-tier calls run with an audit line;
- `smart`: what the reviewer approves runs; what it refuses or leaves open is
  refused.

**When `unattended_approve` is not set** it is `never` — with one exception
kept for configurations from before this setting existed: if `approve =
"auto"`, unattended runs are `auto` too (`oscar doctor` then says "auto
(from approve = auto)"). Set `unattended_approve = "never"` to keep auto in
the chats but refuse in unattended runs, or `"auto"`/`"smart"` to let
unattended runs decide while the chats ask. Allow and deny rules apply as
everywhere. Confirm-tier (dangerous) commands are always refused in an
unattended run, and what the policy or the reviewer refused is listed in a
job's result (a call a deny rule refused is reported to the model, like any
refusal). Nothing waits for an answer that cannot come. `oscar doctor` shows
the policy and where it came from.
