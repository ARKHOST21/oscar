# Why Numbered Ledger Ids

Design notes for anyone changing the citation instructions or the ledger
helper. The wording in SKILL.md is deliberate.

## The structural trick

Invented citations happen when a model reconstructs a URL from memory. If
the only thing the model writes is a small integer it was handed at
retrieval time, there is nothing to reconstruct: a wrong id is detectable
(it is not in the ledger) and a wrong URL is impossible (the model never
types one; `render` does).

Consequence: register at retrieval, render mechanically. Any workflow that
lets the model type a URL into the Sources block gives the guarantee back.

## Cite while writing, not after

ALCE (arXiv:2305.14627) evaluates attribution in model-written answers and
finds that citing during composition, from numbered retrieved passages,
gives materially better attribution than inserting citations afterwards.
Post-hoc citation invites finding a source that plausibly matches a
sentence already written, which is exactly how a citation ends up
"supporting" something the page does not say.

Hence: cite per supported sentence, inline, as the sentence is written.
Never a citation dump at the end of a paragraph or document.

## Verbatim quotes ground claims

WebGPT (arXiv:2112.09332) collects verbatim quotes while browsing and
composes answers from them. The practical rule here: when a claim carries a
figure, date, name, or quantity, take it from the source's own words rather
than from a summary of a summary. Each summarization hop is a chance for a
number to drift. The `quote` check enforces this mechanically: the words
must appear in the saved page.

In host mode the saved page comes from `curl`, so the evidence file is a
mechanical copy. In workspace mode the model writes the file from
`web_fetch` output, which is weaker; that is why the instructions insist on
copying whole paragraphs rather than retyping.

## Formatting conventions

These follow the conventions answer engines have trained readers to expect:

- Marker directly after the terminal punctuation, no space: `water.[1]`
- Each id in its own brackets: `[1][2]`, not `[1, 2]`
- At most three ids per sentence; beyond that the citation stops
  identifying which source carries the claim
- Never cite a source that was not actually consulted
- Translation, creative writing, and casual chat are not cited

Oscar's chat and files have no source-card interface, so the id-to-URL list
is rendered explicitly at the end instead of being hidden behind the
markers.

## Why the ledger lives on disk

A file in the workspace survives across turns, files, and helper agents, so
multi-step work keeps stable ids, and anyone can re-run `verify` later
against the same ledger.
