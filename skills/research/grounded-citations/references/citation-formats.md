# Citation Formats per Output Target

The ledger is format-agnostic: `cite.py render` emits the block, and this
file says where it goes and what the inline marker looks like.

## Markdown and chat answers

Inline `[n]` immediately after the sentence. Block at the end:

```
## Sources

[1] https://example.com/a - Page title
[2] https://example.com/b
```

In a short chat reply a plain `Sources:` line instead of a heading is fine;
the lines below it stay exactly as `render` printed them.

## PDF reports

Keep numeric `[n]` markers and a Sources section at the end, generated from
the markdown source of truth. When the report is typeset with LaTeX, either
map each id to `\footnote{}` at first use, or emit `@misc` entries keyed
`source<N>` and cite them with `\cite{source3}`. Do not mix the two: two
numbering systems in one document are worse than none.

## Word (.docx, see the `microsoft-office` skill)

Reviewers of prose documents expect real footnotes rather than inline
brackets. Keep the ledger ids as the footnote numbers so `verify` still works
on the markdown source of truth, and generate the .docx from that markdown.

## Slides (.pptx)

Inline `[n]` in the bullet, one "Sources" slide at the end. Never put a URL
in a body bullet: it wrecks the layout and cannot be clicked in a projected
deck.

## Spreadsheets (.xlsx)

A `source` column holding the id, plus a `Sources` sheet built from the
rendered block. Do not paste URLs into data cells.

## Multi-page notes (an Obsidian vault, a wiki)

One Sources block per page, ids shared across pages from one ledger. Because
ids are ledger identities, `[7]` means the same page everywhere in the set;
that consistency is the reason not to start a new ledger between pages of
one build.

## Academic papers

The ledger's job ends at verified URL entries. For a conference or journal
paper, build proper BibTeX from the publisher or arXiv metadata (see the
`arxiv` skill) and check every `\cite{...}` key against the `.bib` file;
venue formatting is that toolchain's domain.

## Code and config artifacts

No citations inside generated code. If provenance matters, put it in the
commit message, the pull request description, or a doc header, not in
comments scattered through source files.
