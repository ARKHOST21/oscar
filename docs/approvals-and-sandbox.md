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
`.claude/settings.json` of its own. What Oscar keeps for a Claude Code
conversation when it runs Claude Code as a provider is on the list too:
every file in `run/claude-code/` in Oscar's home (the sign-in settings
handed on, `run/claude-code/<pid>-<random>/sign-in.json`, while they are
there; the system prompt, the MCP settings and the lock beside them), and
the sign-in file where 0.1.33 kept it
(`/tmp/oscar-claude-code-<pid>-<random>/sign-in.json`, or under `TMPDIR`).
A project's own
`.claude/settings.json` in the workspace is an ordinary file; the rest of
`~/.claude` (`CLAUDE.md`, skills) is too. In every mode and approval mode,
whatever the rules:
- **No tool writes them.** `write_file`, `edit_file` and `patch` refuse them
  by their real path (a link leading there is refused too), before anyone is
  asked; `bash` refuses a command that writes one by name — a redirect (`>>
  ~/.ssh/authorized_keys`, however it is written: `>`, `>|`, `2>`, `&>`,
  `>&file`), `tee`, `cp`/`mv`/`install`/`rsync`/`scp`/`ln` to
  one, into the folder it stands in under its name (`cp .netrc ~/`), or
  into a folder that is kept for them under any name (`cp notes.txt
  ~/.kube/`, `ln -sfn /tmp/c ~/.aws`: `~/.ssh`, `~/.aws`, `~/.gnupg`,
  `~/.kube`, `~/.config/anthropic/credentials`), an archive unpacked
  there (`tar -C ~/.ssh -xf`, `unzip -d`), `dd of=`, `rm`, `chmod`, `mkdir`, `sed -i`,
  `ssh-keygen -f`, the same after `cd` into the folder on the same line
  (`cd ~/.kube && echo … > config`; the line is followed to where it
  stands at each write, see ["Where a line
  stands"](#policy-tiers-for-shell-commands), so `(cd ~/.ssh && ls) &&
  mkdir build` makes its folder where the line started), also behind
  `sudo`, `env` or `sh -c`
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
- **Nor is one sent to an MCP server as a file argument.** A tool argument
  may name a local file (`oscar-file+base64:<path>`, `oscar-file+data:<path>`,
  see [connectors](connectors.md#mcp-servers)) and Oscar sends its content.
  That read is `read_file`'s: the same reach in each sandbox mode (the
  workspace only in `workspace` and `docker`, the remote machine with
  `ssh`, never Oscar's own folder), the same refusals for these files, the
  secret stores below, `.env` files and `protected_paths`, in every
  approval mode. On this machine that is the real path behind any link;
  over ssh a path is judged as written, as for `read_file` there. A file
  holding what looks like a key or token, which `read_file` would show
  masked or not at all, is refused as well — any file, whatever it looks
  like, and the text of a PDF or office document
  ([connectors](connectors.md#mcp-servers)). The call is then not sent at
  all.

`protected_paths` adds more paths (absolute or `~/…`, comma-separated): no
tool reads or writes anything under them. `allow_credential_paths = "on"`
turns the built-in list off (never your `protected_paths`, never Oscar's own
folder or `.git`): **dangerous** — a prompt injection could then plant an SSH
key or read your cloud credentials; use it only for a run you watch.

## Secret stores: reading keys always asks
Some files are nothing but keys. A shell command that reads one is
dangerous (confirm tier): a human answers — in auto and smart too —
whatever your allow rules, and with nobody to ask it
is refused. The one exception is the [yolo mode](#yolo), which you choose
yourself: there such a read runs without asking, like every other
dangerous command, with a `yolo_approved` line in the audit log. You can
allow reading credentials [for the
session](#answers) ("reading credentials for the rest of the session"):
every read of a secret store in that session then runs without asking. A key
read into the conversation is a key the model, the provider and the
transcript have seen, and it takes one line (`echo ${KEY:0:4}`) to start
leaking it. The prompt names the file and what it holds — `reads a
credential file: ~/.codex/auth.json (another agent's keys)` — never its
contents.

The secret stores, in your home folder and any other (`/root`,
`/home/<user>`, `/Users/<user>`):
- **Other agents' key files**: `~/.claude/.credentials.json` and
  `~/.claude.json` (in
  `CLAUDE_CONFIG_DIR` too, when that is set), `~/.codex/auth.json`,
  OpenClaw's (`~/.openclaw/credentials/`, `.env`, `openclaw.json`,
  `auth-profiles.json`), the GitHub CLI's `~/.config/gh/hosts.yml`, and
  Anthropic profiles' saved sign-ins (`~/.config/anthropic/credentials/`).
- **Any program's key files in its hidden folder** of a home folder
  (`~/.<program>/`, as agents keep theirs): `.env`, `auth.json`,
  everything in `credentials/`, the sign-in files some agents keep beside
  them, and `.env` and `auth.json` in `profiles/<name>/`. The prompt calls
  them "a program's keys". A glob there (`cat ~/.<program>/*`, or what an
  unpacking writes into it) counts where it can match such a file on this
  machine, and the whole folder (`grep -r`, `tar`, `cp -r`, `rm -rf`)
  where it holds one, or where Oscar may not look into it: a cache or a
  tool's `~/.local` that holds none is an ordinary folder, and so is a
  workspace in a hidden folder (`~/.dotfiles`) for its own files. A path
  relative to a folder that may be your home (`cat .docker/auth.json`) is
  such a file where your home holds it, and the project's own otherwise.
  With a sandbox that runs commands elsewhere (`ssh`, `docker`) the
  folders are looked at on this machine, not where the command runs:
  there, a key file named in the command is still one, but a whole folder
  is not known to hold keys.
- **Claude Code's settings**: `~/.claude/settings.json` and
  `settings.local.json` (and the same in `CLAUDE_CONFIG_DIR`), which can
  hold a key or a token in their `env` block and the command that prints
  one. The file tools do not read them either, and no tool writes them
  (see above). A project's `.claude/settings.json` in the workspace is not
  one of them. The copy of their sign-in part that Oscar hands to Claude
  Code when it runs it as a provider is kept in Oscar's home until
  Claude Code has read it, the seconds it takes Claude Code to start
  (`run/claude-code/<pid>-<random>/sign-in.json`: Oscar's own, like all
  that is in `run/claude-code/`, below). Up to 0.1.33 it lay in a private folder among the
  temporary files (`/tmp/oscar-claude-code-<pid>-<random>/sign-in.json`,
  or under `TMPDIR`), where a search of all of `/tmp` (`grep -r … /tmp`)
  read it without a question in those seconds. A file of that name there,
  left by an Oscar of that release that was killed, is still a secret
  store, also written as `$TMPDIR/…`.
- **Your own credentials**: SSH private keys (every file in `~/.ssh` but
  public keys, client configuration — `config`, `config.d/`, `*.conf` —
  `known_hosts` and `authorized_keys`),
  `~/.aws/credentials`, `~/.netrc`, `~/.docker/config.json`,
  `~/.kube/config`, `~/.git-credentials`, `~/.pgpass`, `~/.npmrc`,
  `~/.pypirc`, GnuPG private keys (`~/.gnupg/private-keys-v1.d/`,
  `secring.gpg`).
- **Oscar's own keys**, in any of its homes (the home Oscar runs with,
  whether `--home`, `--profile` or `OSCAR_HOME` names it; `~/.oscar` and
  its profiles): `credentials.env`, `matrix.env` and every other `*.env`,
  `*-secret` files, `dashboard.token`, `auth/`, `mcp/tokens/`, `vault/`,
  and what a Claude Code conversation is run from: every file in
  `run/claude-code/` (the sign-in settings handed on, the system prompt,
  the MCP settings, the lock).
  A read of these is not asked about but refused, in every mode (in host
  mode a command naming Oscar's home does not run either), and so is a
  command that writes or deletes one of them ([below](#writing-a-secret-store)),
  or anything in `run/claude-code/`. Listing names there (`ls`) reads no
  file, and is judged as anywhere else.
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
`$OSCAR_HOME`, `/root/…`, a variable set earlier in the command, a
variable with a word to use in its place (`"${OSCAR_HOME:-$HOME/.oscar}"/…`,
`${XDG_CONFIG_HOME:-$HOME/.config}/gh/hosts.yml`: judged with the word
and with the variable), after `cd`,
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
the credential files above, and a file argument of an MCP tool
(`oscar-file+base64:<path>`) does not send one. `allow_credential_paths = "on"` turns this list
off too (never your `protected_paths`). Like the rest of the classifier,
this reads the command's words: a script that opens a key file by a path it
computes is not seen, which is why the workspace sandbox or a container is
what keeps a key out of reach.

### Writing a secret store
A command that writes one of these files is judged like one that reads
it. Writing is a redirect to the file, however it is written (`>`, `>>`,
`>|`, `2>`, `&>`, `>&file`), `tee`, and a copy or a move there (`cp`,
`mv`, `install`, `ln`, `rsync`, `scp`, `dd of=`), by the file's name or
into its folder under that name (`cp credentials.env ~/.oscar/`):
- **Oscar's own keys are refused**, in every approval mode: `echo
  OPENAI_API_KEY=… >> ~/.oscar/credentials.env`, `printf … >
  "$OSCAR_HOME/credentials.env"`, `cp new.env ~/.oscar/credentials.env`,
  a sign-in in `auth/`, a token in `mcp/tokens/`, the vault. (Before
  0.1.34 only `tee` and `sed -i` were; a redirect and a copy asked like
  any write, which auto mode approves.)
- **Another program's credential file asks a human every time**: `echo
  //registry.example/:_authToken=… >> ~/.npmrc`, `cp hosts.yml
  ~/.config/gh/`, another agent's `.env`. A line there can send that
  program's traffic or its logins elsewhere.
- The [credential files](#credential-files-and-protected-paths) above are
  refused as before (`>> ~/.ssh/authorized_keys`).

The other ways a command writes a file are judged like `tee` into it,
and none is milder than `tee` there:
- **The file a program is told to write**: `curl -o` and `--output` (and
  what `-D`, `-c`, `--trace` and `--stderr` write), `wget -O` (and its
  log, `-o` and `-a`), `sort -o`, `sponge`, `git archive -o`. `curl -o
  ~/.ssh/authorized_keys https://…` is refused, `sort -o ~/.npmrc …`
  asks a human every time.
- **A download saved under the last name of its URL**: `wget -P ~
  https://…/.netrc`, `curl --output-dir ~/.oscar -O
  https://…/credentials.env`, and `curl -O` or `wget` after `cd` into the
  folder or with a `workdir` there.
- **Files put into a folder under names the command does not show**: `tar
  -x -C`, `unzip -d`, `7z x -o<folder>`, `cpio -i -D`, `git clone …
  <folder>`, `git worktree add <folder>`, `wget -r -P`, and `tar -x`,
  `unzip` or `git clone … .` after `cd` there. A folder kept for
  credentials (`~/.ssh`, `~/.aws`, `~/.kube`, `~/.claude`) is refused, as
  a copy into it is. Oscar's home and its key folders (`auth/`, `vault/`,
  `mcp/tokens/`) are refused too. A folder another program keeps its
  credential file in (`~/.docker`, `~/.config/gh`, `~/.codex`) asks a
  human every time, and so does your home folder itself where the
  command says that is the place: `tar -xf backup.tar -C ~`, `unzip … -d
  ~`, `git clone … ~` and `cd ~ && tar -xf …` may put a `.npmrc` or a
  `.netrc` in place of yours, since what an archive holds may have any
  name. Unpacked into a folder of a project they ask like any write, and
  so does an archive unpacked where the command starts, with no folder
  named, also where the workspace is your home folder (`tar -xzf a.tgz`,
  `unzip a.zip`). Every `-C` of a `tar` counts: it goes into one after
  the other (`tar -xzf a.tgz -C build -C ~/.ssh` is refused).
- **A command started in a folder** (`workdir`) writes there as behind
  `cd folder &&`: `tee config` started in `~/.kube` is refused like `cd
  ~/.kube && tee config`, and `rm -rf *` started in your home folder
  like `cd ~ && rm -rf *`.
- **`touch`, `chmod`, `chown` and `chgrp`** of the file (with `-R`, of a
  folder of them).
- **`rm` and `unlink` by a path that is not written from its start**: `rm
  ../.oscar/credentials.env`, `cd .. && rm .npmrc`. It is read from the
  folder the line stands in. Oscar's own keys are refused, as `rm
  ~/.oscar/credentials.env` is; another program's credential file asks
  a human every time (`rm ~/.npmrc`, with the whole path, is refused).
- **A file a variable of the command holds**: `f=~/.ssh/authorized_keys;
  echo … >> "$f"`, `d=$HOME/.aws; … > $d/credentials`.
- **A glob that may match a credential file**: `> ~/.netr?`, `tee
  ~/.kube/conf*`. The shell puts the name of the file in its place.

What a program writes from its own code is **not followed as a write**:
`python3 -c "open('…', 'w')"`, `perl -e`, `node -e`. A path in such code
is judged as a read of that file. So Oscar's keys are refused there as
well, and another program's credential file asks a human every time; but
a credential file that is no secret store (`~/.ssh/authorized_keys`,
`~/.aws/config`) is asked about like any command, where `tee` into it is
refused. The approval gate reads the words of a command; it does not run
them. Only the `workspace` and `docker` sandboxes keep a program's own
code from those files.

**A text in quotes** (`sh -c '…'`, `ssh host '…'`, `docker exec app sh
-c '…'`, `python3 -c "…"`, a query for `mysql -e`) is looked through for
paths, and each is judged as a read of that file. So is a path in what
another machine is told to run: `ssh host
'cat ~/.ssh/id_ed25519'` asks a human every time, since the other side
may be this machine (`ssh localhost`) and what a key file there holds
comes back into the conversation. A piece of such a text with no letter
and no digit in it is no path: the `.*` in `grep -oP "(?<=password =
).*(?=;)" config.php` is a piece of a pattern, here and in the text of an
`ssh`. (Up to 0.1.33 it was taken for every hidden file of your home
folder, and a query on another machine that took its password from a
file there asked a human every time.) A pattern from a home is one all
the same (`glob('~/.*')`), and so is a word of the line itself (`cat
~/.*`).

**What `grep`, `rg`, `sed` and `awk` are told to look for or to do** is
no name of a file: the pattern of `grep` and `rg`, the script of `sed`,
the program of `awk`, as the first word that is no option or as the
value of `-e`. `sed -i 's/^PORT=.*/PORT=8080/' app.conf` and `grep -rn
'href=.*/' src/` are judged like the same commands with any other
pattern. A pattern reads no file. A `sed` script reads and writes the
files its `r`, `R`, `w` and `W` commands name (`sed 'r ~/.ssh/id_ed25519'
notes.txt` asks a human every time), and an `awk` program the paths
written in it. The files such a command is given are judged as before
(`grep KEY ~/.ssh/id_ed25519`, `sed -n p ~/.ssh/id_ed25519`), and so are
the files its options name (`grep -f`, `sed -f`). Where an option is not
one the program is known to have, every word is judged as the name of a
file it may be.

The same holds for a program that is **not among those above** and
writes a file an option of its own names: `git init ~/.ssh`, `git config
--file ~/.ssh/config …`, `openssl … -out`, `gpg -o`, `zstd -o`, `patch`,
`ed`, `vim -c 'w …'`. A path such a command names is judged as a read of
that file, as before 0.1.34: a secret store asks a human every time, and
a credential file that is none is asked about like any command. And for
a text the shell of the line runs that is made when the line runs:
`source <(echo cd ~/.ssh); touch x` is asked about like any command
(`eval "$(…)"` asks a human every time).

The file is found however it is written, as for reading (`~`, `$HOME`,
`$OSCAR_HOME`, `"${OSCAR_HOME:-$HOME/.oscar}"/…`, a variable set in the
command, inside `sh -c`), and a name alone is written in the folder the
line stands in when the command runs (`cd ~/.oscar && echo … >
credentials.env`; a command given a `workdir` there). What is no key file
is what it was: a redirect or a copy into the workspace, `/tmp` or your
home asks like any write, `> /dev/null`, `2>&1` and the command's own
output by name (`> /dev/stderr`, `/dev/stdout`, `/dev/tty`) write nothing,
a redirect to the shell's network paths (`> /dev/tcp/HOST/PORT`) is a
network connection, asked about like `nc`, and a
`.env` file you make somewhere (`echo PORT=3000 > /srv/app/.env`) is
asked about like any file, since it is a store only by its name. Oscar's
settings (`config.toml`), `mcp.json`, skills and memory are no key files
either: a redirect there asks, as `tee` and `cp` there do; what may
change them is in [Oscar's own settings](#oscars-own-settings).

**A write into a system folder** is judged by where it lands, the same
for a redirect (`>`, `>>`, `2>`, `&>`) as for `tee` or a copy to that
file:

- **A file in `/etc`** asks a person every time: `echo … > /etc/hosts`,
  `… | tee /etc/hosts`, `cp app.conf /etc/nginx/…`. Allowed for the
  session, the next redirect into `/etc` runs without asking, whichever
  file and operator it has. `/etc/sudoers` and `/etc/sudoers.d/` are
  refused, as above.
- **A disk or the machine's memory**, by its name in `/dev`, is refused:
  `/dev/sda`, `/dev/nvme0n1`, `/dev/vda`, `/dev/mmcblk0`, `/dev/loop0`,
  `/dev/md0`, `/dev/dm-0`, `/dev/mapper/…`, `/dev/disk/…`, `/dev/mem`,
  `/dev/kmem`, `/dev/port`. A write there goes past every file system.
- **`/proc/sysrq-trigger`**, which restarts or halts the machine at once,
  is refused, as `reboot` is.
- **Anywhere else** in `/var`, `/usr`, `/boot`, `/bin`, `/sbin`, `/lib`,
  `/dev` and `/proc` (`/var/log/app.log`, `/usr/local/bin/tool`,
  `/dev/shm/x`) it asks like any write outside the project.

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
| confirm | `rm -r`, `git reset --hard`, `git clean -f`, force push, `chmod -R`, `find -delete`, `rsync --delete`, `dd of=`, `truncate -s`, writing system configuration (`echo … > /etc/hosts`, `tee /etc/hosts`, `cp app.conf /etc/nginx/…`, `sed -i … /etc/ssh/sshd_config`), `curl … \| sh`, `eval "$x"`, `kubectl delete`, `psql -c 'DROP TABLE …'`, reading a [secret store](#secret-stores-reading-keys-always-asks) (`cat ~/.codex/auth.json`, `grep KEY /srv/app/.env`) or [writing](#writing-a-secret-store) another program's (`echo … >> ~/.npmrc`), [sending mail](#mail) or deleting it for good (`himalaya message send`, `mail -s …`, `doveadm expunge`) | asks a human, even in auto or smart mode and with an allow rule — every time, unless a person allowed it [for the session](#answers) (what that covers is in the prompt; until the session ends, unless `dangerous_session_minutes` sets a limit); refused when nobody can answer. Only the [yolo mode](#yolo) runs it without asking |
| deny | `rm -rf /`, `rm -rf ~` (a home folder or all in it, however it is spelled, `cd ~ && rm -rf *` included), writing to a disk or the machine's memory (`> /dev/sda`, `tee /dev/nvme0n1`, `dd of=/dev/sda`), `reboot` (also `systemctl reboot` or `poweroff`), a write to `/proc/sysrq-trigger`, `mkfs` (every `mkfs.*`), `shred`, a signal to every process (`kill -9 -1`), the classic fork bomb (`:(){ :|:& };:`), writing or deleting a credential file or one of Oscar's own keys (`echo … >> ~/.oscar/credentials.env`), invisible characters, a secret sent by `curl`/`wget` | refused in every mode, whatever the rules |

Where this page says a command "asks a person every time", it is in the
confirm tier: it asks whenever nothing you allowed [for the
session](#answers) covers it. The [yolo mode](#yolo) is the exception
throughout: it runs these without asking, apart from the few calls listed
there.

### Mail
A mail that is sent cannot be called back, and one that is deleted for good
is in no trash. A command that does either asks a person, in `auto` and
`smart` too, whichever model you use and wherever the command runs (over
`ssh`, in a container, inside `bash -c`). The question names it:
"sending mail" or "deleting mail for good".

- Known are the usual programs: `himalaya`, `mail`, `mailx`, `mutt`,
  `sendmail`, `exim`, `msmtp`, `swaks`, `git send-email`, `curl --mail-rcpt`,
  `gws gmail`, `gog gmail`, `aws ses`, `doveadm`, `postsuper`, and Python, PHP
  or Node code in the command that uses their mail libraries. A script in a
  file, or a web service's own API, is not recognized.
- Reading, searching, drafts, moving and flags do not count, and neither does
  a delete that goes to the trash first.
- An [allow rule](#allow-and-deny-rules) of yours that covers the command
  lets it run without a question (`himalaya message send *`).
- [Where nobody can be asked](#unattended-runs) (scheduled jobs, the board
  worker, the API server) a command that only sends or deletes mail is an
  ask-tier command: `unattended_approve` decides, so a job that mails its
  report keeps working.

A command's verdict includes what runs inside it: `sh -c '…'`, `$( … )`,
backticks, `<( … )`, `eval` and a here-string that feeds a shell (`sh
<<<"…"`) are judged by their contents, so a dangerous or refused command
in one makes the whole line dangerous or refused. So is what stands
behind an assignment (`FOO=1 rm -rf x`), in a subshell or a group, inside
`if`, `while`, `for` or `case`, after `time`, `command`, `exec`, `nohup`,
`nice` and the like, behind `sudo` with its options or `su -c`, under an
escaped or quoted name (`r\m`, `'rm'`), and git with `-C` or `-c` before
its subcommand.

**What is not read to its end.** A command is judged in a time that grows
with its length, and four kinds of command are not read through: they
are dangerous as they stand and ask a person every time, with the reason
saying which. Commands nested in each other deeper, or in more ways, than
a person writes them (`eval eval …` forty deep, a text of substitutions
that never close: "commands nested deeper than this policy reads"). A
command that may stand in more folders than are followed, where a file it
names may lie in any of them: more than 1024 ("the command changes folder
more often than this policy follows"). A line is followed from command to
command ("Where a line stands", below), so one that goes into a folder
and comes back, or through the folders of a project one after the other,
stands in few however long it is; the limit is reached by more than a
thousand different folders, and by a row of some ten `cd`s that may each
have failed, into folders whose names the shell works out (`cd a*; cd b*;
…`), each of which may be made from every folder before it. A command
longer than 8 MiB, which no shell on this machine is started with ("too
long to judge"): Linux takes 128 KiB for one argument. And, under all of
these, a command that takes more work to judge than a command may ("the
command takes more work to read than this policy does: too much to judge,
so a person decides"). The work is counted in steps, never timed, so the
same command is judged the same on every machine: a character read
outside quotes is four steps, four characters read through or copied are
one, a command a hundred, a path held against the key files forty to two
hundred and forty; a command may take sixteen million steps, and six
more for each of its bytes. What is written stays far from that: the
costliest of 150,000 recorded commands took about a fifth of it, and a script
of two thousand lines, a file of half a megabyte in a here-document and
a commit message of a megabyte are judged as they always were. A megabyte
that uses it all up is judged in about a second (1.5 s for the slowest
one known, where a hundred kilobytes had taken half a minute). A command
that names one of Oscar's own key files is refused whatever stands around
the name: where the work runs out, every word of the command is still
held against Oscar's own files, as a path from the root or the home and
as a name in the folder the command starts in. In a command of any of
these four kinds the name is then looked for once more, with no trust in
how it is written: every quote and backslash is taken out (`~/.osc''ar`,
`"$HOME"/.oscar`, `~/$'.oscar'`); `OSCAR_HOME`, or the name of Oscar's
home as a name of a path, anywhere in the command refuses it (`cd; cd
.oscar; cat credentials.env`), with or without what the shell puts into
the word (`~/.oscar/cred$(:)entials.env`, `~/.osc$(:)ar`). What the
line sets its variables to is put in their place first (`a=.os; b=car; cd
~; cd $a$b; cat credentials.env`, `for d in .oscar x; do …`), and a
pattern or a list in braces that may come to a path under Oscar's home is
one (`~/.osc*`, `~/.{oscar,x}/credentials.env`). A variable the line does
not set says nothing about where a path leads: `cat $ROOT/README.md` or
`echo ok > "$LOGDIR/ok"` at the end of a script that is not read to its
end names nothing of Oscar's, and the script asks a person like any such
command. And what the words of
such a command spell out as they stand is refused as it is alone (`rm -rf
/; …`, `echo x > ~/.ssh/authorized_keys; …`): the command is read once
more for its words only, its commands judged from the first on with an
eighth of the work again, and a refusal found that way stands.

**After `cd`.** A recursive delete is judged by the folder the line has
moved to: `cd ~ && rm -rf *` is `rm -rf ~/*`, and is refused like it. So
are `cd && rm -rf *`, `cd "$HOME"; rm -rf ./*`, `pushd ~ && rm -rf *`,
`cd ~ && find . -delete`, `cd / && rm -rf *`, `cd /etc && rm -rf *` and
`cd /home && rm -rf bob`, also behind `sudo` and in `sh -c '…'`. What is
named in that folder is judged as the same path written out (`cd ~ && rm
-rf projects/old` is `rm -rf ~/projects/old`: a recursive delete, which
asks a person), and a delete in any other folder is what it was (`cd
~/project && rm -rf build`, `cd /tmp/x && rm -rf *`).

A `cd` moves the shell that runs it, and that shell only. So the line's
`cd` is followed where the folder is written out and the delete runs in
the same shell, and nowhere else. The delete is judged as it is written,
a recursive delete that asks a person, behind:
- a folder the shell works out: `cd "$dir"`, `cd -`, `cd ~-`, `cd ~+`,
  `pushd +1`, `popd` (and `pushd -n`, which moves nothing);
- a program the shell works out, which may be `cd`: `{cd,} ~ && rm -rf
  *`, `$go ~ && rm -rf *`;
- a `cd` in a shell of its own that has ended: inside `( … )` or `$( … )`,
  in a command of a pipeline (`cd ~ | …`, `… | cd ~`), or in the
  background (`cd ~ &`). Parentheses inside quotes are characters
  (`echo ")"` closes nothing);
- a `cd` in the lines of a here-document, which run wherever they are fed
  to (`ssh host <<EOF`, `docker exec -i app sh <<EOF`): it does not move
  the line, and where the line stands says nothing of a delete in those
  lines;
- a `cd` in an `if`, a loop or an arm of a `case` that has ended;
- a `cd` in a function of the line: where the line stands after a call of
  it is not followed.

A function of the line that deletes runs where it is called: `clean() { rm
-rf *; }; cd ~; clean` is refused, and the same function called in
`/tmp/x` is not, wherever it is written. The folder the command starts in
is not known either way: `rm -rf *` with no `cd`, and `rm -rf ../*`, which
deletes what lies beside that folder, ask a person.

**Where a line stands.** A name that is not written from the root (`cat
id_ed25519`, `> credentials.env`, `mkdir x`) is a file of the folder the
line stands in, so a line is followed from its first command to its last
for the [secret stores](#secret-stores-reading-keys-always-asks) it reads
or writes there (`cd ~/.ssh && cat id_ed25519`, `(cd ~ && cat
.aws/credentials)`) and for what it writes in a [folder of
credentials](#credential-files-and-protected-paths) (`cd ~/.ssh && mkdir
x`, `cd ~/.kube; echo … > config`):
- a `cd` that `&&` follows leaves what stands behind it in the folder it
  names and in no other: had it failed, that would not run. From the next
  `;`, new line, `||`, `|` or `&` on the line may stand in either folder,
  since there the `cd` may have failed;
- `( … )` is a shell of its own: behind its `)` the line stands where it
  stood in front of its `(`. So `(cd api && npm test) && (cd web && npm
  test) && …` stands in one folder at a time, and `cd api && make && cd ..
  && cd web && make && cd ..` is back where it started;
- `cd ..` leads to the folder above by its name (`a/b/..` is `a`);
- `popd` leads back to where the line stood at one of its `pushd`s, and
  `cd -` to where it stood before the last `cd` that moved it (`pushd
  ~/.ssh && ls && popd && touch x` writes where the line started; `cd
  ~/.ssh && pushd /tmp && popd && touch x` writes in `~/.ssh`);
- a `cd` that may not have moved the shell that reads leaves the line in
  either folder: one in a pipeline or behind `||` or `!`. `cd ""` moves
  nowhere, and `pushd -n dir` only keeps the folder for a later `popd`;
- the lines of a here-document move the shell of the line only where
  that shell runs them: fed to `.`, `source` or `eval` (`. /dev/stdin
  <<EOF`), to a program the shell works out (`$sh <<EOF`), or to a loop
  of the shell's own around other commands. Fed to any other program
  (`ssh host <<EOF`, `sh <<EOF`, `docker exec -i app sh <<EOF`, `python3
  <<EOF`, `cat <<EOF`) they are that program's: a `cd` in them moves
  nothing of the line, so `ssh host <<EOF … cd ~ … EOF` followed by `rm
  -rf *` is the recursive delete where the line stands. What stands in
  the lines is judged as commands, from the folder the program that is
  fed them starts in;
- a folder the shell works out may be any the line stood in before, so
  every folder so far is one it may stand in, as behind `cd -`: `cd
  "$OLDPWD"`, `cd "$dir"` (`dir` may be `$PWD` of a moment ago), `cd
  "$(…)"`, `cd "${DIRSTACK[1]}"`, `cd ~-/x`, and `cd -P` or any `cd`
  behind `set -P` (where `..` is the folder above the one a link leads
  to). A name behind it is looked for under each of those folders (`cd
  ~/.config && cd /tmp && cd "$OLDPWD"/gh && cat hosts.yml`, `cat
  ~-/gh/hosts.yml`);
- a variable holds what the line sets it to where that is written out
  and still holds when it is used (`d=src; cd $d`, `for d in api web; do
  cd "$d" && make && cd ..; done`). One the line changes in a way that is
  not followed is not trusted: `unset d`, `d=`, `d+=…`, `read d`, `printf
  -v d`, `d=$(…)`, one set in the text of an `eval` or a `trap`, in a
  part of a pipeline or between `{` and `}` beside one, or anywhere in a
  line with a job in the background. `cd $d` then leads to what `d` was
  set to, to the home folder (an empty `$d` leaves `cd` alone), and to
  any folder the line names; a variable behind the start of a path may
  be empty too (`cd ~/.ssh/$sub` may be `cd ~/.ssh`);
- where the line does not say which shell a `cd` moves, or what closes
  what, every folder so far is one it may stand in: a function of the
  line with a `cd` in it, `cd` given another meaning (`cd() { …`, however
  it is spaced, an alias, a `trap` that runs one), `eval` and `source`
  (which may do either), a program the shell works out (`$tool` may be
  `cd -`; to a folder the line has not stood in it leads only where the
  line shows that it is `cd`, see below), a `popd` with no `pushd` of the line in front of
  it or behind a `pushd` that is not followed (`pushd +1`), a `cd -` that
  is not behind a `cd` followed by `&&`, `CDPATH`.

A name is the name the shell reads: `c''d`, `c\d`, `c"d"`, `c$""d`,
`$"cd"`, `$'c\x64'` and `CDPA\TH` are `cd` and `CDPATH`.

**A name the shell works out** is `cd`, `pushd` or `popd` (and a variable
`CDPATH`, `HOME` or `OLDPWD`) where the line shows that it may be, and
is then followed as that `cd` with the words behind it:
- letters of the name written around what the shell puts in: `c${x}d
  ~/.ssh`, `{cd,} ~/.ssh`, `c? ~/.ssh`, `[c]d ~/.ssh`, `export CD$x=…`,
  `"$(echo cd)" ~/.ssh`;
- a variable the line sets, to the name or to a whole command: `go=cd;
  $go ~/.ssh`, `x=c; ${x}d ~/.ssh`, `x="cd ~/.ssh"; $x`, `o=cdable_vars;
  shopt -s $o`, `n=CDPATH; declare -n r=$n; r=…` (another name for a
  variable is that variable: `declare -n r=CDPATH`);
- a text the line reads into a variable and runs: `read -r x <<EOF`, `cd
  ~/.ssh`, `EOF`, `$x`; `read x <<< "cd ~/.ssh"`; `mapfile -t l <<EOF …
  ${l[0]}`; `while read -r l; do $l; done <<EOF`; `x=$(cat <<EOF … EOF)`;
- what the line calls a function with: `run() { "$@"; }; run cd ~/.ssh`,
  `go() { cd "$1"; }; go ~/.ssh`. A function called with a folder of the
  project goes there (`go src`);
- a word behind `:-` (`${Z:-cd} ~/.ssh`).

A word the line shows nothing of is none of them, and moves the line no
more than any program does: `$CMD`, `"$@"` and `$1` where no call of the
function is in the line (or outside a function), `"${RUNNER[@]}"`,
`${PRE_HOOK:-true}`, a function called with `"$dir"`, a variable named
by `read "$1"`, `printf -v "$name"` or `local -n ref=$1`. `$CMD; cat
.env`, `run() { "$@"; }; run npm ci; cat .npmrc` and `$X; rm .npmrc` read
and write the project's files, and are asked about like any command.

A text the shell reads once more is read as that shell reads it: `eval
"$'c\x64' ~/.ssh"` and `eval "{cd,} ~/.ssh"`
may move the line to `~/.ssh` like `eval 'cd ~/.ssh'`. The lines of a
here-document that are code for an interpreter the command names, or
text for `cat` or `tee` (`python3 - <<EOF`, `node <<EOF`, `cat > file
<<EOF`), are no lines of a shell: a `*` or a `$` at the start of one of
them is no program a shell works out.

For what a line writes it is followed from the workspace, where Oscar
knows it, and from the folder the command is started in (`workdir`): `cd
../../.. && cd home/<you>/.ssh`, `cd "$PWD/../.ssh"`, `cd "$(dirname
"$PWD")/.ssh"`, `cd "$(pwd)/../.ssh"` and `cd ~+/../.ssh` from a project
in your home folder lead to `~/.ssh`, and a write behind them is refused.
A here-string is a text like a here-document: `source /dev/stdin <<< 'cd
~/.ssh'` moves the line, `bash <<< 'cd ~/.ssh'` does not.

A write in a folder of credentials is refused wherever the line may
stand in one when it writes. `cd ~/.ssh; cd /tmp; touch x` is refused,
since `cd /tmp` may have failed and the line gone on in `~/.ssh`; `cd
~/.ssh && cd /tmp && touch x` is asked about like any `touch`. Before
0.1.34 the last `cd` in front of a command counted, wherever it stood:
`(cd ~/.ssh && ls) && mkdir build` was refused, and `cd ~/.ssh && pushd
/tmp && popd && touch x` was not. Each write is judged in each folder it
may be made in. A line with more of that than is followed (4096 in all,
which takes hundreds of folders and of writes) is judged by the last
`cd` in front of each write as before, and in the folders of credentials
and home folders among those it may stand in at that write. A line that
may stand in more folders than are followed at all (more than 1024, or
a loop that scatters over hundreds) is judged by the last `cd` in front
of each write and in every folder of credentials and home folder one of
its `cd`s names in front of that write; anywhere in the line, where it
has a loop, a function or a `trap`, which run later than they are
written.

A loop runs again from where its last turn left the line, so its
commands are followed again from there, five turns in all (`for k in 1 2;
do cd .ssh && cat id_ed25519; cd ~; done` reads the key in its second
turn; a loop that needs more turns than that to reach a key file, `cd
~/.config/a/b/c/d/e/f && for i in 1 2 3 4 5 6; do cd ..; done; cat
gh/hosts.yml`, is not followed there, and neither is a path put together
piece by piece, `d=~/.ss; d+=h; cd $d`). A folder under one the shell
works out is kept by its path where that starts with a hidden name (`cd
"$dir" && cd .ssh`): were `$dir` a home, a key file may lie there. A
loop over the folders of a project (`for svc in api web …; do cd "$svc"
&& npm test && cd ..; done`) is asked about like any command, however
many folders it names.

Oscar's own keys are refused wherever a line names them, whatever else
the line reads first (`cat ~/.ssh/id_ed25519; cat
~/.oscar/credentials.env` is refused, not asked) and whatever the line
is not read to its end for: a line that changes folder more often than
is followed, or is nested deeper than is read, asks a person, and one
that names `~/.oscar/credentials.env`, `$OSCAR_HOME/auth/…` or another
of Oscar's own stores from the root or a home is refused all the same.

A name is then looked up in every folder the line has been found to
stand in, whichever command reads it (the body of a function or a loop
runs later than it is written); what a command writes is looked up where
the line stands when that command runs. Where the line may stand in many
folders at once (dozens of `cd`s in a row that may each have failed), the
ones no key file lies in or under are followed as one: a project's own
folders hold none, wherever the line stands among them. Before 0.1.34
every `cd` of a line counted from every folder the line had been in, so
twelve folders visited one after the other kept the gate busy for
minutes.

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
(`-p "$profile"`) asks. So does a line that gives the tool's name another
meaning: a function or an alias of that name (`pyenv() { …; }`, `function
ssh-agent { …; }`, `alias pyenv=…`), or of `eval`, `command` or `builtin`,
and `hash -p` or `enable -f` for it, anywhere on the line and in a text
the line runs (`sh -c '…'`, `eval '…'`) or keeps in a variable
(`a='pyenv() { …; }'`). The same for a function named
`command_not_found_handle` (zsh: `command_not_found_handler`), which is
what the shell runs for a tool it does not find; for a name the shell
works out when the line runs, which may be any name (`eval "$a() { …;
}"`, `hash -p /bin/cat $a`, `alias {pyenv,x}=…`, a variable for a new
shell that is not written out: `env "$n=…" bash -c '…'`); and for an
`eval` beside the form of what is not in the line (`eval "$x"; eval
"$(pyenv init -)"`). A function or an alias of another
name beside the form changes nothing (`f() { …; }; eval "$(ssh-agent
-s)"`), and a `()` in the code of another language is no function
(`python3 -c 'print()'`). Setting `PATH` changes nothing either (`export
PATH="$HOME/.pyenv/bin:$PATH"; eval "$(pyenv init -)"`, as pyenv's own
instructions have it): a program found through a changed `PATH` could do
the harm itself when it runs, and running a program is judged as that.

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
command on the other side is dangerous here and asks a person (allowed
for the session, it is that danger, wherever it runs); one that
would be refused on this machine
(`rm -rf /`, a write to a disk) is asked about rather than refused,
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
  posture in the confirm tier — a human answers, in every mode (allowed
  for the session, it is that change), and with nobody to ask
  it is refused: `oscar config set|unset` of anything
  but display settings (`theme`, `personality`, `timestamps`, the
  `*_typing`/`*_progress` switches …) and the models Oscar works with
  (`model`, `fallback`, `aux_model`, `compression_model`, `title_model`,
  `review_model`, `vision_model`, `helper_model`; not `approval_model`,
  the judge of smart approvals), and `oscar config edit`; `oscar
  approvals add|remove|suggest`; `oscar mcp add|enable|login`; `oscar
  profile install|update|use|import`; `oscar hooks allow`; `oscar plugins
  install|enable|update`; `oscar skills install|update|tap|trust`; `oscar
  auth` (but `status`); `oscar dashboard user …`; `oscar gateway install`;
  `oscar pairing approve`; `oscar telegram|discord|slack owner`; `oscar proposals
  accept`; `oscar setup`; `oscar restore`; `oscar import --apply`. It finds
  them however they are written: a path to the binary, behind `env`,
  `sudo`, `nohup`, `command`, inside `sh -c`, `$( … )`, backticks, `eval`
  or a quoted command string, after global flags (`-p work`), a program
  the shell computes (`$(which oscar) config set …`), and words kept in a
  variable set on the same line (`S="config set approve auto"; oscar $S`).
  A command that
  mentions `OSCAR_TOOL_SHELL` is confirm-tier too, and so is starting an
  Oscar in the yolo mode (`oscar --yolo …`, `oscar --approve yolo …`),
  also in a text that only quotes such a command (`grep 'oscar --yolo'
  docs`).
  These stay a person's in the [yolo mode](#yolo) as well. Asking for help
  changes nothing and needs no one: `oscar setup --help`,
  `oscar config set --help`, `oscar help mcp`. (`help` behind a flag that
  may take it as its value, as in `oscar -m help config set …`, is no wish
  for help, and neither is `--help` beside `--yolo`.)
- **The binary**: every shell a tool starts (the host, the workspace
  sandbox, a container) has `OSCAR_TOOL_SHELL=1`, and there the same
  subcommands refuse to run — so a call the classifier did not catch (a
  script that runs `oscar config set …`) still fails. There is no "type yes"
  way past it, since a tool can get a terminal of its own and type the
  answer: such a change is made from your own terminal (or, for a
  setting, on the Config page of `oscar dashboard`). So you are not asked
  to approve a command on this machine that certainly makes such a change:
  it is refused at once, as a whole, and Oscar says where you make the
  change. The rest of the command can be run without it. A
  command that Oscar runs cannot add a
  [variable](configuration.md#variables-in-configtoml) (`${NAME}`) to
  `config.toml` either, because the setting could then show a saved key. A
  command you type yourself in a chat
  (`!oscar config set …`, [shell mode](chat-and-tui.md#shell-mode)) is
  yours, not a tool's, and works there. (If a shell of your own ever
  carries the variable, `unset OSCAR_TOOL_SHELL` there.) An Oscar started
  there never runs in the [yolo mode](#yolo): `--yolo`, `--approve yolo`
  and a configured `yolo` count as `auto` (`oscar doctor` says so), and a
  chat or an editor session there cannot be switched to it.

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
- `yolo`: as `auto`, and dangerous commands run too, without asking, each
  after an audit line of its own. Deny-tier commands stay refused, and a
  few calls still ask (see [yolo](#yolo) below).

Two other names are accepted wherever a mode is read (`approve` in
config.toml, `--approve`, `OSCAR_APPROVE`, `/approvals`, `!approvals`):
`manual` is `ask`, and `off` is `auto` — never more than `auto`, so
dangerous commands still ask a person even with approvals "off". Only
`yolo` runs them without asking, and `yolo` is the one mode the
environment cannot choose: `OSCAR_APPROVE=yolo` counts as `auto`.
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

Nobody is asked to approve a call that would be refused anyway. Before a
person is asked, the tool makes the checks it makes when it runs, on the
same arguments: for example a command that names Oscar's own data, a
change to Oscar's own settings its binary refuses, a file the file tools
may not write (`.git`, a credential, a masked secret), a skill that is
locked or not yours, a chat `send_message` may not post to, a login nobody
here can type, a file an MCP argument may not read. Such a call is refused
at once, with the tool's reason, instead of the question. Where nobody
would be asked, everything is decided as before: an ask-tier call in auto
mode, a dangerous one in yolo, a grant for the session and the reviewer's
approval let it run into the tool's refusal; `never`, scheduled jobs and
other runs nobody watches refuse it as they always did. A harness client
is asked as before. What only running can tell (a sudo password, an
address a host name resolves to) is found out when it runs; so are the
checks of files with `sandbox = "ssh"`, which would ask the other machine,
every call of a tool a `before_tool` hook may change, and Oscar's own
settings commands in the workspace sandbox or a container, where `oscar`
may be another program or none.

`send_message` asks before posting into any chat other than the one the
conversation is in, and "allow for this session" covers that one chat;
`cronjob` asks before creating, changing, running or removing a job.

### Yolo
`yolo` is `auto` with one difference: dangerous (confirm-tier) commands run
too, without asking. Nothing waits for you.

- **What it runs.** Everything `auto` runs, and every dangerous command
  you could have allowed "for this session" ([answers](#answers)):
  recursive deletes, hard resets, force pushes, a danger behind `sudo` or
  `ssh`, reading or writing another program's credential files, dangerous
  input to a background process. Helpers and background prompts of the
  session run under it too.
- **On record.** Each dangerous command it lets run is written to
  `audit/approvals.jsonl` before it runs, as an event of its own:
  `yolo_approved` (a person's yes is `approved`, auto's is
  `auto_approved`). If that line cannot be written, the command does not
  run. The chat or terminal says it in one line ("⚡ bash: recursive
  delete, not asked (approvals yolo)"), and the `approval_decided` hooks
  hear it with `"why": "yolo mode"`. `oscar approvals suggest` proposes
  no rule from it.
- **Still refused.** What the policy refuses outright is refused in every
  mode: `rm -rf /` or `~`, `dd` onto a disk, `shutdown`, Oscar's own keys
  and data, and what your `deny` rules name. It is never asked about, so
  no mode can allow it.
- **Still asked**, and refused when nobody can answer:
  - a change to [Oscar's own settings](#oscars-own-settings) (`oscar
    config set approve …`, `oscar approvals add`, `oscar mcp add` and the
    others listed there, and any command that mentions
    `OSCAR_TOOL_SHELL`): the mode you chose for the work does not hand
    over Oscar itself;
  - the vault's `fill_card` (a saved payment card);
  - the tools of an MCP server marked `untrusted` (those that do not say
    they only read), and a local file handed to one (`oscar-file+…`):
    trust the server, or allow the tool for the session, to stop the
    question;
  - a command that cannot be read to the end (too long, nested too
    deeply, a quote or here-document that does not end).
- **Who chooses it.** A person: `--approve yolo` or `--yolo`,
  `approve = "yolo"` in `config.toml`, `/yolo` (or `/approvals yolo`) in a
  terminal chat, `!yolo` in a chat gateway (an admin who may also answer
  approvals there), the mode picker of an editor. `/yolo off` or
  `/approvals auto` goes back to `auto`. It is kept out of the model's
  reach in these ways:
  - `oscar config set approve yolo`, and starting an Oscar with `--yolo`
    or `--approve yolo`, are commands that always ask a person
    ([Oscar's own settings](#oscars-own-settings));
  - an Oscar started from one of Oscar's tool shells never runs in yolo:
    the setting is refused there, the flags and a configured `yolo` count
    as `auto`, and a chat or an editor session there cannot be switched
    to it;
  - it is not taken from the environment: `OSCAR_APPROVE=yolo` and
    `OSCAR_UNATTENDED_APPROVE=yolo` count as `auto` (`oscar doctor` says
    why), because a variable is set by whatever starts the program;
  - `/yolo` is typed by a person: a line chat fed from a pipe or a file,
    with nobody at a terminal, refuses the switch (start such a run with
    `--yolo`).

  As for every other setting, this is no sandbox: with `sandbox = "host"`
  the agent runs programs as you, and only the workspace sandbox or a
  container keeps it away from Oscar's home and from starting an Oscar of
  its own outside these checks.
- **Where it holds.** The terminal chats and `oscar run` (without a
  terminal too: that is what the mode is for), the chat gateways (per
  conversation; in a room several people use it holds for everyone who
  may talk to Oscar there, and a gateway whose own mode is yolo starts
  every conversation in it), the dashboard, editors, API runs whose caller
  answers approvals, and `oscar batch --approve yolo`. A session
  [handed over](chat-and-tui.md#handing-a-session-to-a-chat) between the
  terminal and a chat does not take it along: it goes on in `auto` until
  someone chooses yolo there. A harness client is asked as before.
- **Where nobody watches** (scheduled jobs, the board worker, the API
  without a caller to ask, `oscar mcp serve`), `approve = "yolo"` counts
  as `auto`: dangerous commands stay refused there. `unattended_approve =
  "yolo"` is the separate choice that runs them there too
  ([unattended runs](#unattended-runs)). Webhooks never run in yolo.

**`--yolo`, `/yolo` and `!yolo` used to mean `auto`.** They were other
names for `--approve auto` and `/approvals auto`, and dangerous commands
kept asking. They now select this mode. To keep being asked before
dangerous commands, use `--approve auto` and `/approvals auto`.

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
unset, the provider's cheap model where Oscar knows one (and the provider
still lists it), else the main model. `oscar doctor` names it. What the reviewer is shown is data, and it is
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
  confirm-tier (dangerous) commands, except those that only [send or delete
  mail](#mail), and nothing turns a deny-tier refusal into a run. A compound command runs only when every part of it is covered
  (each program by a rule or by being read-only, output only to `/dev/null`
  or the command's own output);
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

**A dangerous call for this session.** A dangerous (confirm-tier) call
goes to a person the first time, in every mode but [yolo](#yolo) (which
runs it), and its prompt has three
answers: allow once, **allow for this session**, deny. As upstream, the
session answer allows that danger for the rest of the conversation, for
example "🔁 allow recursive delete for the rest of the session". With
approvals on `auto` these are the only prompts you see, so one answer
spares you the same question for the rest of a task.

What it covers:

| The call | What "for this session" covers |
|---|---|
| a shell command, or input to a background process | **its danger**, as the policy names it ("recursive delete", "force push rewrites remote history", "reading credentials"): every later command with that danger runs without asking, wherever it works: another folder, outside the workspace, behind `sudo` or `xargs`, in a script, over `ssh`, in a container |
| a tool of an untrusted MCP server | that tool, whatever the arguments |
| any other call a person must approve | that tool, for the same reason |
| a command not read to the end (too long, nested too deeply, a quote or here-document that does not end) | nothing: it asks every time |

The danger is the first one the policy names, without what runs it: `ssh
web1 'rm -rf /srv/old'` and `sudo rm -rf build` are both "recursive
delete". Reading a secret store is one danger, "reading credentials",
whichever store it is; writing one is "writing credentials". A command that
also [sends mail or deletes it for good](#mail) needs that allowed as well:
"recursive delete" alone does not let a mail go out. What the
policy refuses stays refused whatever you allowed (`rm -rf ~`, `rm -rf /`,
`dd of=/dev/sda`, Oscar's own keys): it is never asked about.

If a task works somewhere you do not trust, answer "allow once".

- **How long.** Until the conversation ends. `dangerous_session_minutes`
  (`OSCAR_DANGEROUS_SESSION_MINUTES`) can set a limit in minutes, counted
  from your answer by the clock on the wall. `oscar doctor` shows it.
- **You are told when it is used.** Each dangerous call that runs under
  your grant leaves a line in the chat or terminal: "🔁 bash: allowed by
  your session approval". It is also written to the audit log
  (`session_approved`, with the folder, like the person's own `approved`)
  and told to the `approval_decided` hooks (`"why": "session grant"`).
- **Where it holds.** Per conversation: a new conversation (`/new`,
  `!new`), another chat or room, a scheduled job or a helper of another
  session start without it. In the chat gateways, where a conversation goes
  on after a restart, so does what you allowed in it, until the
  conversation ends; what is kept is a digest, never the command. The
  terminal chats, the API and editors keep it in memory only.
- **What it never does.** It does not count while approvals are `never`
  (the mode comes first; the refusal is told to the hooks with `"why":
  "approval mode is 'never'"`). It never reaches a command the check
  refuses: those are not asked about, so there is nothing to allow. Where
  nobody can answer (`oscar run` without a terminal, scheduled jobs, the
  API without a key) a dangerous call is refused as before, and no grant
  is ever given there. "Allow always" is never offered for a dangerous
  call.
- **Still every time.** The vault's `fill_card`, and a call that hands a
  local file to an untrusted MCP server (`oscar-file+…`): the same
  arguments may name other content the next time. These ask in the
  [yolo mode](#yolo) too. A tool's own check for
  "this needs a person" runs on every call before any grant is looked at;
  a grant covers a later call only when the check gives the same reason
  again.
- **Editors (ACP)** get the same third answer, named with what it covers.
  It is sent as an "allow once" kind of option, so an editor does not keep
  the answer on its side: the grant is Oscar's to hold and to end.

**Without an answer in time nothing runs, and every prompt says how long
that is.** Chats wait five minutes, the terminal chats (full-screen and line
chat) half an hour: someone at a keyboard may step away without losing the
turn, and a session nobody comes back to does not keep a prompt open all
night. `approval_timeout` (seconds, 5 to 86400; `OSCAR_APPROVAL_TIMEOUT`)
sets both. The prompt carries the limit, and when it runs out the chat or
terminal says "⌛ No answer within 5 min: bash was not run." In the terminal
that is a deny; in a chat you can still [answer later](#answering-later). In
the full-screen chat the time runs from when the box is on the screen: a
question asked while another box is open waits its turn and then has all of
its time. The API and editors (ACP) keep their clients' own limits. `oscar
run` and `oscar rollback` wait until you answer, unless `approval_timeout`
is set; with it set, a prompt that ran out is over: the run goes on, the
next line you type goes to the next prompt, and the program ends without
anyone pressing Enter. What you had typed at that prompt without pressing
Enter is thrown away with it (and said: "What you had typed without Enter
was discarded."), so half an answer cannot become the start of the next one.

**Changing the mode in a conversation.** `/approvals
[ask|auto|smart|never|yolo] [save]` (`!approvals` in chats) switches this
session's mode at once: the rules, the reviewer and the questions all
follow it; `save` makes it the default in `config.toml`. `/yolo [off] [save]`
(`!yolo` in chats) is the same as `/approvals yolo`: dangerous commands run
without asking from then on (see [yolo](#yolo) for what is still refused
and what still asks; the reply says it every time), and `/yolo off` goes
back to `auto`. In a chat gateway `!approvals` is for the admins, and
choosing yolo there is for an admin who may also answer approvals. A line
chat that reads its input from a pipe or a file refuses the switch to yolo
(nobody is at a terminal to make it): start it with `--yolo` instead.

## Answering later

In the chats, a question nobody answered in time stays open for 24 hours,
also over a restart of the gateway. Oscar does not run the command, goes on
with what does not need it, and the chat shows the question again with ✅ run
it, 🔁 allow for this session and ❌ leave it (or type `!approve`, `!approve
session` or `!deny`; `/approve` and `/deny` on Telegram). A yes tells Oscar
to make that call now. ✅ covers exactly that call, with the same arguments
in the same folder, once, and only within the next hour: anything else is
asked about as always. 🔁 also allows for the session what the question says,
like an answer in time. Only approvers can answer, and the question ends
with the conversation (`!new`) or when Oscar asks for the same call again.
While approvals are `never` it runs nothing. What is asked
about every time (a payment card, a local file for an untrusted MCP server,
a command that could not be read to the end) is not kept open: there, no
answer in time is a deny, and the prompt says so.

## Unattended runs
[Scheduled jobs](scheduling.md#what-a-run-can-do), the
[board worker](kanban.md#the-board-worker), the
[API server](api-and-editors.md) and prompts sent through `oscar mcp serve`
have nobody to ask, so
`unattended_approve` (`OSCAR_UNATTENDED_APPROVE`) decides there:
- `never`: calls that need approval are refused at once (the default);
- `auto`: ask-tier calls run with an audit line (commands that only [send or
  delete mail](#mail) among them);
- `smart`: what the reviewer approves runs; what it refuses or leaves open is
  refused;
- `yolo`: as `auto`, and dangerous commands run too, each with a
  `yolo_approved` audit line. Nobody sees a command before it runs. It
  holds for every job and board card there is, whoever made it: Oscar
  itself can schedule a job in any session (in `auto` without asking
  you), and that job then runs dangerous commands here although the
  session would have asked. Choose it only for a machine where that is
  acceptable. It is set in `config.toml` (`unattended_approve = "yolo"`);
  from the environment it counts as `auto`. What the policy refuses stays
  refused, and what [still asks in yolo](#yolo) is refused here.

**When `unattended_approve` is not set** it is `never` — with one exception
kept for configurations from before this setting existed: if `approve =
"auto"`, unattended runs are `auto` too (`oscar doctor` then says "auto
(from approve = auto)"). `approve = "yolo"` counts as `auto` here: the yolo
of your own sessions never reaches a run nobody watches. Set
`unattended_approve = "never"` to keep auto in the chats but refuse in
unattended runs, or `"auto"`/`"smart"` to let unattended runs decide while
the chats ask. Allow and deny rules apply as everywhere. Confirm-tier
(dangerous) commands are always refused in an unattended run unless
`unattended_approve` is `yolo`, and what the policy or the reviewer refused
is listed in a job's result (a call a deny rule refused is reported to the
model, like any refusal). Nothing waits for an answer that cannot come.
`oscar doctor` shows the policy and where it came from. A
[webhook](chat-gateways.md#webhook-triggers) never runs in yolo: under that
policy it runs in `auto`.
