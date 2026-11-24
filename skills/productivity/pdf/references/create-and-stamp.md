# Creating PDFs, Stamps, Watermarks, Metadata

## Create with reportlab

Paragraph text takes a small HTML-like markup, so escape `&`, `<`, `>`.

```python
from reportlab.lib import colors
from reportlab.lib.pagesizes import A4
from reportlab.lib.styles import getSampleStyleSheet
from reportlab.platypus import PageBreak, Paragraph, SimpleDocTemplate, Spacer, Table, TableStyle
s = getSampleStyleSheet()
def number(canvas, doc):
    canvas.drawRightString(A4[0] - 40, 20, f"Page {doc.page}")
doc = SimpleDocTemplate("report.pdf", pagesize=A4, title="Report", author="Team")
table = Table([["Item", "Qty"], ["Widgets", "3"]])
table.setStyle(TableStyle([("GRID", (0, 0), (-1, -1), 0.5, colors.grey),
                           ("BACKGROUND", (0, 0), (-1, 0), colors.lightgrey)]))
doc.build([Paragraph("Quarterly report", s["Title"]),
           Paragraph("Summary text.", s["BodyText"]),
           Spacer(1, 12), table, PageBreak(),
           Paragraph("Appendix", s["Heading1"])],
          onFirstPage=number, onLaterPages=number)
```

Images: `from reportlab.platypus import Image` then
`Image("chart.png", width=400, height=250)`. Non-Latin text needs a TTF font
registered with `pdfmetrics.registerFont(TTFont("DejaVu", path))`; the
built-in fonts cover Latin-1 only.

Without reportlab, write HTML or a document and convert it with LibreOffice
if installed: `soffice --headless --convert-to pdf --outdir out/ report.html`
(prefix `HOME=/tmp` in workspace mode).

## Stamp or Watermark

Make a one-page stamp PDF (with reportlab's canvas: `drawString`,
`setFillAlpha` for transparency, `rotate` for a diagonal "DRAFT"), then
overlay it on every page:

```python
from pypdf import PdfReader, PdfWriter
stamp = PdfReader("stamp.pdf").pages[0]
writer = PdfWriter(clone_from="in.pdf")
for page in writer.pages:
    page.merge_page(stamp, over=True)   # over=False puts it underneath
writer.write("stamped.pdf")
```

`qpdf` can do the same without Python through `--overlay` / `--underlay`
(see `qpdf --help=overlay-underlay`). Rotated stamp text extracts poorly
with layout-aware tools; check it with `pdftotext` without `-layout`.

## Metadata and Attachments

- Read: `pdfinfo in.pdf`.
- Write the classic info dictionary with pypdf:
  `writer.add_metadata({"/Title": "...", "/Author": "..."})`. Embedded XMP
  metadata is left as is and may show different values in some viewers.
- Attach a file: `writer.add_attachment("data.csv", open("data.csv", "rb").read())`.
- List or extract attachments: `pdfdetach -list in.pdf`,
  `pdfdetach -saveall -o att/ in.pdf`.

## Archival (PDF/A)

These libraries cannot produce or validate PDF/A. Ghostscript can convert
(`gs -dPDFA=2 -dPDFACompatibilityPolicy=1 -sColorConversionStrategy=UseDeviceIndependentColor -sDEVICE=pdfwrite -o out.pdf in.pdf`,
with a suitable ICC profile), and the result still needs a validator such as
veraPDF. Tell the user both steps are needed.
