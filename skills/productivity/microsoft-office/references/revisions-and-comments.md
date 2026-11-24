# Tracked Changes and Comments

Background for `docx_revisions.py` and `docx_comments.py`, and for reading
unusual documents. Everyday use only needs the commands in SKILL.md.

SKILL_DIR is the skill folder, as set up under Helper Scripts in SKILL.md.

## Commands

```bash
python3 -B SKILL_DIR/scripts/docx_revisions.py list report.docx              # JSON: id, author, date, type, text
python3 -B SKILL_DIR/scripts/docx_revisions.py accept-all report.docx -o accepted.docx
python3 -B SKILL_DIR/scripts/docx_revisions.py reject report.docx --id 3 -o out.docx
python3 -B SKILL_DIR/scripts/docx_comments.py list report.docx               # id, author, date, text, anchored_text
python3 -B SKILL_DIR/scripts/docx_comments.py add report.docx --target "phrase" --text "note" --author "Name" -o out.docx
python3 -B SKILL_DIR/scripts/docx_comments.py delete report.docx --id 0 -o out.docx
python3 -B SKILL_DIR/scripts/docx_validate.py out.docx
```

Without `-o` the scripts edit in place; always pass `-o`. Both docx scripts
need `docx_common.py` saved in the same folder.

## Tracked changes (w:ins / w:del)

Word records run-level tracked changes as wrapper elements inside a
paragraph, in the namespace
`http://schemas.openxmlformats.org/wordprocessingml/2006/main`:

```xml
<w:p>
  <w:r><w:t>Base </w:t></w:r>
  <w:ins w:id="1" w:author="Editor" w:date="2026-01-02T03:04:05Z">
    <w:r><w:t>inserted text</w:t></w:r>
  </w:ins>
  <w:del w:id="2" w:author="Editor" w:date="2026-01-02T03:04:05Z">
    <w:r><w:delText>deleted text</w:delText></w:r>
  </w:del>
</w:p>
```

- Deleted text lives in `w:delText`, not `w:t`, which is why plain text
  extraction (including `ooxml_read.py`) shows the "accepted" view.
- Resolution:
  - accept `w:ins`: unwrap (keep the inserted runs)
  - reject `w:ins`: remove the wrapper and its contents
  - accept `w:del`: remove the wrapper and its contents
  - reject `w:del`: rename each `w:delText` to `w:t`, then unwrap
- Revisions can sit in the body, table cells (nested too), headers, and
  footers; the script covers all of them.
- `w:id` is unique per revision element; one editing session can produce
  several. `accept`/`reject --id` acts on exactly the element with that id.

Not resolved by the script and left in place: paragraph-mark revisions,
table-row insertions and deletions, format changes (`w:rPrChange`,
`w:pPrChange`), and moves (`w:moveFrom`/`w:moveTo`). Hand documents with
those to Word or LibreOffice rather than guessing.

## Comments

Three cooperating pieces:

1. `word/comments.xml`: one `w:comment` per comment with `w:id`,
   `w:author`, `w:initials`, `w:date`, and body paragraphs.
2. Range markers in the text: `w:commentRangeStart w:id="N"` before the
   anchored runs and `w:commentRangeEnd w:id="N"` after them.
3. A reference run with `w:commentReference w:id="N"` right after the
   range end.

`docx_comments.py`:

- `list` and `delete` work at the XML level, so they handle files from any
  producer. Deleting removes the comment and all three marker kinds; the
  document text is untouched.
- `add` anchors to the first occurrence of `--target`, splitting runs at
  the boundaries (formatting is copied). With python-docx 1.2 or newer it
  uses the library's comment API; with older versions (or `--xml`) it
  builds the comments part itself.

Modern Word also writes `commentsExtended.xml` for replies and "resolved"
state. The script neither reads nor writes it: replies and resolved flags
are invisible here, and added comments are plain top-level comments.

## Health Check

`docx_validate.py` checks that the zip opens, required parts exist, every
relationship target resolves, embedded images have valid signatures, and
referenced styles exist. It is not full schema validation: a file can pass
and still contain XML Word dislikes. Exit code 1 means errors.
