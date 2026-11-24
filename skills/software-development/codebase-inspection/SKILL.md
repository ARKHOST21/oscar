---
name: codebase-inspection
description: Count lines of code and languages in a repository.
version: 1.1.0
author: Oscar
license: MIT
metadata:
  tags: [loc, code-analysis, metrics, repository]
  related_skills: [github]
---

# Codebase Inspection

Measure a repository: lines of code, language breakdown, file counts, comment and blank lines, and the largest files. Everything runs through `bash` from the workspace root, and the fallback needs only Python's standard library.

## When to Use
- The user asks how big a repository is, or wants a lines-of-code count.
- A language breakdown or a code-to-comment ratio is wanted.
- Getting oriented in an unfamiliar codebase: where the bulk of the code lives, which files are huge.

## 1. Use a dedicated counter if one is installed

Check what is already installed:

```bash
for t in tokei scc cloc pygount; do command -v "$t"; done
```

If none is present:
- **Host mode:** with the user's agreement, install one without touching system packages, for example into a throwaway venv: `python3 -m venv /tmp/loc-venv && /tmp/loc-venv/bin/pip install -q pygount`, then run `/tmp/loc-venv/bin/pygount`. Never use `pip install --break-system-packages`.
- **Workspace sandbox:** there is no network, so nothing can be installed. Use the fallback in section 2.

| Tool | Command (from the workspace root) |
|---|---|
| tokei | `tokei --exclude target --exclude node_modules --exclude vendor .` |
| scc | `scc --exclude-dir .git,node_modules,target,vendor,dist,build .` |
| cloc | `cloc --vcs=git .` (tracked files only), or `cloc --exclude-dir=.git,node_modules,target,venv,.venv,dist,build .` |
| pygount | `pygount --format=summary --folders-to-skip=".git,node_modules,venv,.venv,__pycache__,dist,build,target" .` |

If a flag errors, check `--help`, since versions differ.

Always exclude dependency and build directories (`.git`, `node_modules`, `venv`/`.venv`, `target`, `dist`, `build`, `vendor`, `__pycache__`, `.next`, `.tox`). Otherwise you are measuring the dependencies, and a big tree can hit the shell's two-minute default timeout.

## 2. Fallback: Python standard library

Good enough for an overview, and it works in both modes. Run it as one `bash` command from the workspace root. In a git repository it counts tracked files, which skips ignored ones. Otherwise it walks the tree. Either way it skips the excluded directories.

```bash
python3 -I - <<'EOF'
import collections, os, subprocess
SKIP = {'.git', 'node_modules', 'venv', '.venv', '__pycache__', '.cache', 'dist', 'build',
        'target', 'vendor', 'third_party', '.next', '.tox', 'coverage'}
LANGS = {  # extension -> (language, line-comment marker or None)
    '.py': ('Python', '#'), '.rs': ('Rust', '//'), '.go': ('Go', '//'),
    '.js': ('JavaScript', '//'), '.jsx': ('JavaScript', '//'), '.mjs': ('JavaScript', '//'),
    '.ts': ('TypeScript', '//'), '.tsx': ('TypeScript', '//'), '.java': ('Java', '//'),
    '.kt': ('Kotlin', '//'), '.swift': ('Swift', '//'), '.c': ('C', '//'),
    '.h': ('C/C++ header', '//'), '.cc': ('C++', '//'), '.cpp': ('C++', '//'),
    '.hpp': ('C++', '//'), '.cs': ('C#', '//'), '.php': ('PHP', '//'),
    '.scala': ('Scala', '//'), '.rb': ('Ruby', '#'), '.sh': ('Shell', '#'),
    '.bash': ('Shell', '#'), '.pl': ('Perl', '#'), '.r': ('R', '#'), '.lua': ('Lua', '--'),
    '.sql': ('SQL', '--'), '.hs': ('Haskell', '--'), '.ex': ('Elixir', '#'),
    '.exs': ('Elixir', '#'), '.toml': ('TOML', '#'), '.yaml': ('YAML', '#'),
    '.yml': ('YAML', '#'), '.json': ('JSON', None), '.md': ('Markdown', None),
    '.html': ('HTML', None), '.css': ('CSS', None), '.scss': ('SCSS', '//'),
}
try:
    out = subprocess.run(['git', 'ls-files', '-z'], capture_output=True, check=True).stdout
    files = [f for f in out.decode('utf-8', 'replace').split('\0') if f]
except Exception:
    files = []
    for root, dirs, names in os.walk('.'):
        dirs[:] = [d for d in dirs if d not in SKIP and not d.endswith('.egg-info')]
        files += [os.path.join(root, n) for n in names]
files = [f for f in files if not SKIP.intersection(f.split(os.sep))]
stats = collections.defaultdict(lambda: [0, 0, 0, 0])  # files, code, comment, blank
for path in files:
    lang = LANGS.get(os.path.splitext(path)[1].lower())
    if not lang or not os.path.isfile(path):
        continue
    name, marker = lang
    try:
        with open(path, encoding='utf-8', errors='replace') as fh:
            lines = fh.read().splitlines()
    except OSError:
        continue
    row = stats[name]
    row[0] += 1
    for line in lines:
        s = line.strip()
        if not s:
            row[3] += 1
        elif marker and s.startswith(marker):
            row[2] += 1
        else:
            row[1] += 1
total = [sum(r[i] for r in stats.values()) for i in range(4)]
print(f"{'Language':<14}{'Files':>7}{'Code':>10}{'Comment':>9}{'Blank':>8}{'Code%':>7}")
for name, r in sorted(stats.items(), key=lambda kv: -kv[1][1]):
    print(f"{name:<14}{r[0]:>7}{r[1]:>10}{r[2]:>9}{r[3]:>8}{100 * r[1] / max(total[1], 1):>6.1f}%")
print(f"{'Total':<14}{total[0]:>7}{total[1]:>10}{total[2]:>9}{total[3]:>8}")
EOF
```

To scope it, `cd` into a subdirectory first, or edit `LANGS` to keep only the languages wanted.

Reading the output:
- **Code**: non-blank lines that are not line comments.
- **Comment**: lines that start with the language's line-comment marker. Block comments and docstrings count as code, so treat the ratio as approximate.
- **Markdown, JSON, HTML, CSS** have no marker in the table, so every non-blank line counts as code. Report them apart from programming languages.
- Files with extensions missing from the table are not counted. Add any the repository uses.

## 3. Other quick measurements

```bash
# Files per extension
git ls-files | sed -n 's/.*\.\([A-Za-z0-9]*\)$/\1/p' | sort | uniq -c | sort -rn | head -20

# Largest source files by line count
git ls-files -z '*.rs' '*.py' '*.ts' '*.go' | xargs -0 wc -l | sort -rn | head -20

# Non-blank lines in one language
git ls-files -z '*.py' | xargs -0 cat | grep -cv '^[[:space:]]*$'

# Activity and contributors
git shortlog -sn --no-merges HEAD | head
git log --since='1 year ago' --oneline | wc -l
```

Without git, swap `git ls-files` for `find`, for example `find . \( -name node_modules -o -name target -o -name .git \) -prune -o -name '*.py' -print0 | xargs -0 wc -l`.

## Pitfalls
- **Counting dependencies.** Exclude vendored and build directories. `git ls-files` already skips ignored files, but vendored code that is committed still counts unless its directory is excluded.
- **Generated files inflate counts.** Lockfiles, minified bundles and generated protobuf code (`Cargo.lock`, `package-lock.json`, `*.min.js`, `*_pb2.py`) should be excluded or reported separately.
- **Markdown and JSON are not code** in the usual sense. Separate them when the user asks how big the code is.
- **Huge monorepos.** Count one top-level directory or one language at a time so each command finishes within its timeout, or pass a larger `timeout_ms` to `bash`.
- **State which method you used.** Say whether the numbers came from a dedicated tool or the heuristic fallback, so the user knows how exact they are.
