# PDF Forms (AcroForm)

Scripts: `pdf_read.py --fields`, `pdf_fill_form.py`, `pdf_form_layout.py`,
`pdf_make_form.py`, run as `python3 SKILL_DIR/scripts/NAME` (SKILL_DIR: see
Helper Scripts in SKILL.md).

## Filling an Existing Form

1. List fields to learn exact names, types, and allowed values:
   `python3 SKILL_DIR/scripts/pdf_read.py form.pdf --fields`
2. Write a UTF-8 JSON object of values with `write_file`:
   `{"surname": "Muller", "agree": true, "color": "/red", "size": "small"}`
3. Fill: `python3 SKILL_DIR/scripts/pdf_fill_form.py form.pdf --fields-json values.json -o filled.pdf`
   (add `--flatten` to bake values into the page).
4. Re-read with `--fields` and compare every value exactly.

Value formats:

| Field type | `/FT` | Write | Reads back as |
|---|---|---|---|
| text | `/Tx` | a string | the string |
| checkbox | `/Btn` | `true` / `false` (or the on-state name, e.g. `"/Yes"`) | `/Yes` (or its on-state) or `/Off` |
| radio | `/Btn` | the export value with a leading slash, e.g. `"/red"` | `/red` |
| dropdown or list | `/Ch` | the option string | the option string |

Without the scripts, the same with pypdf directly:

```python
from pypdf import PdfReader, PdfWriter
writer = PdfWriter()
writer.append(PdfReader("form.pdf"))
for page in writer.pages:
    writer.update_page_form_field_values(page, {"surname": "Muller"}, auto_regenerate=False)
writer.set_need_appearances_writer(True)
writer.write("filled.pdf")
```

Display notes:

- Viewers show values only if appearance streams exist; the fill sets the
  NeedAppearances flag so conforming viewers regenerate them. Some minimal
  viewers ignore it: flatten when display must be fixed, with `--flatten` or
  `qpdf --generate-appearances --flatten-annotations=all filled.pdf flat.pdf`.
- Flattening is reliable for text fields and checkboxes and weakest for
  radio groups and unusual widgets; check the result with `pdftotext`.
- Non-Latin values are stored correctly, but the field's font may lack the
  glyphs, so a viewer can show blanks. Trust the `--fields` read-back.

## Building a New Fillable Form

One JSON spec drives both the lint and the build. Coordinates are PDF
points from the bottom-left corner (1 pt = 1/72 inch; A4 is 595.27 x 841.89,
Letter 612 x 792).

```json
{
  "title": "Example Intake Form",
  "page_size": "A4",
  "page_count": 1,
  "fields": [
    {"name": "surname", "type": "text", "page": 1,
     "label": "Surname", "label_box": [72, 700, 150, 714],
     "entry_box": [160, 696, 400, 716], "value": "", "tooltip": "Family name"},
    {"name": "agree", "type": "checkbox", "page": 1,
     "label": "I agree", "label_box": [72, 660, 150, 674],
     "entry_box": [160, 658, 176, 674], "checked": false},
    {"name": "color", "type": "radio", "page": 1,
     "label": "Color", "label_box": [72, 620, 150, 634],
     "entry_box": [160, 616, 400, 636], "options": ["red", "blue"], "value": "blue"},
    {"name": "size", "type": "dropdown", "page": 1,
     "label": "Size", "label_box": [72, 580, 150, 594],
     "entry_box": [160, 576, 300, 596], "options": ["small", "large"], "value": "small"}
  ]
}
```

- `page_size`: `"A4"`, `"letter"`, or `[width, height]`; `page_count` grows
  to the highest field page automatically.
- Boxes are `[x0, y0, x1, y1]` with `x0 < x1` and `y0 < y1`.
- `label` is drawn as static text at `label_box`; omit both for unlabeled
  fields.
- Radio buttons are laid out left to right inside `entry_box`, one per
  option, each with a small caption; `value` preselects one. A radio group
  needs at least two options.

Loop until clean (the checks do not need to see the page):

1. `python3 SKILL_DIR/scripts/pdf_form_layout.py spec.json` (exit 0 = clean)
   checks that boxes are well formed and inside the page, entry boxes are at
   least 8 x 8 pt (12 pt tall for text and dropdowns), no two entry boxes on
   a page overlap, and each label is within 150 pt of its field without
   overlapping it. Fix the numbers in the JSON and re-run.
2. `python3 SKILL_DIR/scripts/pdf_make_form.py spec.json -o form.pdf`
3. `python3 SKILL_DIR/scripts/pdf_read.py form.pdf --fields` lists every spec
   field with the right type and options.

With `vision_analyze` offered, render a page (`pdftoppm -r 100 -png -f 1 -l 1
form.pdf check`) and look at it. Either way, offer the user a quick look in
their own viewer before sending the form on.
