---
name: spike
description: Throwaway experiments that test an idea before building it.
version: 1.2.0
author: Oscar
license: MIT
metadata:
  tags: [spike, prototype, experiment, feasibility, proof-of-concept]
  related_skills: [test-driven-development, systematic-debugging]
---

# Spike

A spike is a small, disposable experiment that answers a feasibility question that reading alone can't settle. Build just enough to get a verdict, write the verdict down, and throw the code away.

## When to Use
- "Let me try this", "I want to see if X works", "spike this out", "quick prototype of Z", "is this even possible?", "compare A vs B", "before I commit to Y".
- An idea has unknowns that only running code will expose: performance, library behavior, data format quirks, integration fit.

Not for:
- Questions answerable from docs or by reading code. Research instead of building.
- Production work. Plan and build it properly, with tests.
- Ideas that are already validated. Go straight to implementation.

## The loop

```
decompose -> align -> research -> build -> verdict
    ^__________________________________________|
               iterate on findings
```

### 1. Decompose

Break the idea into 2 to 5 independent feasibility questions, one spike each. Frame them as Given/When/Then:

| # | Spike | Validates (Given/When/Then) | Risk |
|---|---|---|---|
| 001 | stream-parse | Given a 2 GB log, when parsed line by line, then memory stays under 200 MB | High |
| 002a | pdf-text-pypdf | Given a multi-page PDF, when parsed with pypdf, then headings and paragraphs come out in order | Medium |
| 002b | pdf-text-pdftotext | Same question, using the `pdftotext` command | Medium |

- **standard**: one approach to one question.
- **comparison**: the same question with different approaches (shared number, suffix a/b/c).

A good spike question is specific and has observable output. Bad ones are too broad, produce no observable output, or amount to "read the docs about X".

**Order by risk.** Run the spike most likely to kill the idea first; there is no point proving the easy parts if the hard part fails.

Skip decomposition only when the user already knows exactly what to spike.

### 2. Align

For multi-spike ideas, show the table and ask: "Build all of these in this order, or adjust?" Let the user drop, reorder or reframe before you write code.

### 3. Research (per spike, before building)

1. **Brief it** in 2 to 3 sentences: what it tests, why it matters, the key risk.
2. **List competing approaches** when there is a real choice:

   | Approach | Library or tool | Pros | Cons | Status |
   |---|---|---|---|---|

3. **Pick one** and say why. If two are credible, make it a comparison spike.
4. **Skip research** for pure logic with no outside dependencies.

Research tools in Oscar:
- `web_search` to find candidate libraries, docs and known issues, then `web_fetch` to read the page (project docs, a README on `raw.githubusercontent.com`, a package page). Both ask for approval. If search is off, use URLs you know or ask the user for one.
- Check what is already installed:
  ```bash
  python3 -c "import pypdf, sys; print(pypdf.__version__)"
  python3 -m pip list 2>/dev/null | grep -i pdf
  command -v pdftotext jq sqlite3 node cargo go
  ls node_modules 2>/dev/null | head
  ```
- Read vendored sources or examples in the workspace with `read_file`.

Dependencies:
- **Host mode:** dependencies can be installed, but keep them inside the spike, never system-wide: `python3 -m venv spikes/002a-x/.venv && spikes/002a-x/.venv/bin/pip install pypdf`, or `npm install` inside the spike directory. Each install asks for approval, so say what you're installing and why. Cloning an example repository into the spike directory is fine too.
- **Workspace sandbox:** there is no network, so nothing can be downloaded. Use what is present, or ask the user to install the package. Say which you did.

### 4. Build

One directory per spike, standalone, inside the workspace:

```
spikes/
├── 001-stream-parse/
│   ├── README.md
│   └── main.py
├── 002a-pdf-text-pypdf/
│   ├── README.md
│   └── parse.py
└── 002b-pdf-text-pdftotext/
    ├── README.md
    └── parse.sh
```

Typical sequence: write `README.md` and the code with `write_file` (each write asks for approval), then run it with `bash`, for example `cd spikes/001-stream-parse && python3 main.py sample.log`. Read the output and iterate.

**Make the result tangible.** A spike fails when its only output is "it works". In order of preference:
1. A CLI that takes input and prints observable output.
2. A minimal HTML page that demonstrates the behavior, which the user opens in their browser.
3. A small server with one endpoint.
4. A test with recognizable assertions.

**Running servers and long jobs.**
- **Host mode:** start the server so the command can return, check it, and stop it when done:
  ```bash
  (cd spikes/003-api; nohup python3 server.py >server.log 2>&1 & echo $! >server.pid)
  sleep 1; curl -s localhost:8000/health; tail -5 spikes/003-api/server.log
  kill "$(cat spikes/003-api/server.pid)"          # when finished
  ```
  A plain `&` without `nohup` and redirected output keeps the command from returning until it times out. Oscar does not track background processes, so stop every one you start.
- **Workspace sandbox:** there is no network, not even `127.0.0.1`. Background processes end with the command, and `/tmp` is emptied between calls. Exercise servers through in-process test clients, or write the server and give the user the run command. Keep all data inside the spike directory.
- Commands time out after two minutes by default. Pass a larger `timeout_ms` for long benchmarks, or shrink the input.

**Depth over speed.** Never declare success after one happy-path run. Try edge cases (empty input, huge input, malformed input) and follow surprises. The verdict is only as good as the investigation.

**Avoid**, unless the spike is about them: package managers, bundlers, containers, config systems, env files. Hardcode everything. It's a spike.

**Comparison spikes with real engineering on each side** can be delegated, one `task` per variant, each with a self-contained brief: the question, the approach, the directory, and what the README verdict must contain. The helpers run one after another. Write the head-to-head comparison yourself.

### 5. Verdict

Each spike's `README.md` ends with:

```markdown
## Verdict: VALIDATED | PARTIAL | INVALIDATED

### What worked
### What didn't
### Surprises
### Recommendation for the real build
```

- **VALIDATED**: the core question was answered yes, with evidence.
- **PARTIAL**: it works under constraints X and Y. Document them.
- **INVALIDATED**: it doesn't work, for this reason. That is a successful spike: it saved a build.

## Comparison spikes

Build the variants back to back, then compare head to head:

```markdown
## Head-to-head: pypdf vs pdftotext

| Dimension | pypdf (002a) | pdftotext (002b) |
|---|---|---|
| Reading order on 2-column pages | wrong | correct |
| Setup | pure Python, already installed | system binary, already installed |
| Time on 100 pages | 4.1 s | 0.6 s |

**Winner:** pdftotext for this use case. Revisit pypdf if we need form fields.
```

Report only numbers you actually measured.

## Picking the next spike

If spikes already exist and the user asks what to try next, read the existing READMEs and look for:
- **Integration risks**: two validated spikes that touch the same resource but were tested separately.
- **Data handoffs**: spike A's output was assumed to fit spike B's input, but never tested.
- **Gaps**: capabilities the idea assumes that no spike has tested.
- **Alternatives**: new angles on PARTIAL or INVALIDATED spikes.

Propose 2 to 4 candidates in Given/When/Then form and let the user pick.

## Output
- `spikes/` at the repository root (or wherever the user prefers), one `NNN-descriptive-name/` per spike.
- A `README.md` per spike with the question, approach, results and verdict.
- The code stays throwaway. A spike that needs two days of cleanup to ship was a bad spike. The real build starts fresh, test-first.
