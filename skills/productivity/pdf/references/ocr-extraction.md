# Scanned PDFs and OCR

A page has no text layer when `pdffonts` lists no fonts for it, when
`pdftotext` returns nothing or garbage for it, or when
`pdf_read.py --meta` lists it under `likely_scanned_pages`. Do not report
such pages as empty; OCR them, look at them (`vision_analyze`, when
offered), or say they could not be read.

## Choosing a Route

| Route | Needs | Good for |
|---|---|---|
| `ocrmypdf` | ocrmypdf, tesseract | whole documents; adds a searchable text layer and writes plain text |
| `pdftoppm` + `tesseract` | poppler, tesseract | a few pages; per-word confidence |
| `pdftoppm` + `vision_analyze` | poppler, a model that sees images (`vision_analyze` offered) | a few pages, handwriting, stamps, charts; nothing else to install |
| PyMuPDF | `pymupdf` | fast text, blocks, and tables from PDFs that do have text |
| marker-pdf | `marker-pdf` (PyTorch and models, several GB) | difficult layouts, equations, tables in scans |

Check languages first: `tesseract --list-langs`. Combine with `-l deu+eng`.

## ocrmypdf

```bash
ocrmypdf -l eng --skip-text --sidecar out.txt in.pdf searchable.pdf
```

`--skip-text` leaves pages that already have text alone; `--force-ocr`
redoes every page; `--deskew` and `--rotate-pages` help with crooked or
sideways scans. Read `out.txt` afterwards (pages are separated by form
feeds).

## Page by Page with tesseract

```bash
mkdir -p pages
pdftoppm -r 300 -png -f 4 -l 4 in.pdf pages/p
ls pages/                                   # names are zero-padded, e.g. p-04.png
tesseract pages/p-04.png pages/p-04 -l eng          # writes pages/p-04.txt
tesseract pages/p-04.png pages/p-04 -l eng tsv      # writes pages/p-04.tsv
```

The TSV has a `conf` column (0-100) per word. Report low-confidence fields
(names, figures, dates) as uncertain rather than presenting OCR output as
exact. 300 dpi suits most scans; small print may need 400.

## PyMuPDF

```python
import pymupdf                      # older releases: import fitz
doc = pymupdf.open("in.pdf")
for i, page in enumerate(doc, 1):
    print(f"--- page {i}")
    print(page.get_text())          # "blocks" or "words" give positions
    for table in page.find_tables():
        print(table.extract())
```

It also splits, merges, and searches (`doc.insert_pdf(other)`,
`page.search_for("revenue")`). It does not OCR without tesseract support
compiled in.

## marker-pdf (heavy)

Converts difficult documents, including scans, to Markdown with tables and
equations. It installs PyTorch and downloads several GB of models on first
use, so it is a host-mode option only, and only with the user's agreement
on disk space and time:

```bash
python3 -m venv .venv-marker && .venv-marker/bin/pip install marker-pdf
.venv-marker/bin/marker_single in.pdf --output_dir marker-out/
```

Check free space first (`df -h .`). On a CPU expect seconds per page.

## Office Files

For Word and PowerPoint, parse the document structure instead of OCR (see
the `microsoft-office` skill); OCR is for images of text.
