# Word (.docx) with python-docx

Check the library first (see SKILL.md, Setup by Sandbox Mode). Always save
to a new path and re-read the result with `ooxml_read.py`.

## Create

```python
from docx import Document
from docx.shared import Mm, Pt
doc = Document()                      # or Document("template.docx")
sec = doc.sections[0]
sec.page_width, sec.page_height = Mm(210), Mm(297)
sec.left_margin = sec.right_margin = Mm(20)
sec.header.paragraphs[0].text = "Confidential"
doc.add_heading("Quarterly report", level=0)
doc.add_heading("Summary", level=1)
p = doc.add_paragraph("Revenue grew ")
run = p.add_run("12%")
run.bold = True
run.font.size = Pt(12)
doc.add_paragraph("First point", style="List Bullet")
doc.add_paragraph("Step one", style="List Number")
table = doc.add_table(rows=1, cols=2)
table.style = "Table Grid"
table.rows[0].cells[0].text, table.rows[0].cells[1].text = "Item", "Qty"
cells = table.add_row().cells
cells[0].text, cells[1].text = "Widgets", "3"
doc.add_picture("chart.png", width=Mm(150))
doc.add_page_break()
doc.save("report.docx")
```

Custom styles: `doc.styles.add_style("Note", WD_STYLE_TYPE.PARAGRAPH)` (from
`docx.enum.style`), then set `style.font`. A style must exist before
`style="..."` uses it.

## Find, Replace, and Templates

```python
def paragraphs(doc):
    def walk(container):
        yield from container.paragraphs
        for t in getattr(container, "tables", []):
            for row in t.rows:
                for cell in row.cells:
                    yield from walk(cell)
    yield from walk(doc)
    for s in doc.sections:
        for part in (s.header, s.footer):
            yield from walk(part)

def replace(p, old, new):
    if old not in p.text:
        return 0
    for r in p.runs:
        if old in r.text:
            r.text = r.text.replace(old, new)      # formatting kept
            return 1
    text = p.text.replace(old, new)                # match spans runs:
    for r in p.runs[1:]:                           # collapse into the first run,
        r.text = ""                                # which keeps its formatting
    p.runs[0].text = text
    return 1
```

Templates: put `{{client}}`-style tokens in the document, then
`for p in paragraphs(doc): replace(p, "{{client}}", "Acme")` for each value,
save, and check that no `{{` remains in the read-back. Word often splits a
token across runs when it was typed with corrections; the collapse branch
handles that but takes the first run's formatting.

## Reading with the Library

- Body paragraphs: `[p.text for p in doc.paragraphs]`; headings have
  `p.style.name` like `Heading 1`.
- Tables: `[[c.text for c in row.cells] for row in table.rows]` for each
  `doc.tables`; merged cells repeat in `row.cells`.
- Images: the files under `word/media/` in the zip
  (`python3 -m zipfile -l report.docx`).

## Fields

A table of contents and "Page X of Y" are field codes; Word or LibreOffice
fills them when the file opens (Word may ask to update fields).
python-docx writes no field results, so placeholder text shows until then.

## Pitfalls

- `cell.text = ...` resets that cell's formatting.
- Built-in styles that exist in the default template: `Heading 1`-`9`,
  `Title`, `List Bullet`, `List Number`, `Table Grid`. A template from the
  user may lack some; applying a missing style raises `KeyError`.
- Separate `List Number` lists in one document may continue numbering
  instead of restarting; warn users who need exact multi-list numbering.
- Legacy `.doc` files must be converted first (see SKILL.md, Converting).
- Write any JSON or text inputs as UTF-8 explicitly.
