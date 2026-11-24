# Excel (.xlsx, .csv) with openpyxl

Check the library first (see SKILL.md, Setup by Sandbox Mode). Always save
to a new path and re-read the result with `ooxml_read.py`.

## Create

```python
from openpyxl import Workbook
from openpyxl.chart import BarChart, Reference
from openpyxl.styles import Alignment, Font, PatternFill
from openpyxl.utils import get_column_letter
wb = Workbook()
ws = wb.active
ws.title = "Sales"
ws.append(["Region", "Q1", "Q2"])
for row in [["North", 120, 135], ["South", 98, 110]]:
    ws.append(row)
ws.append(["Total", "=SUM(B2:B3)", "=SUM(C2:C3)"])
for c in ws[1]:
    c.font, c.fill = Font(bold=True), PatternFill("solid", fgColor="DDDDDD")
    c.alignment = Alignment(horizontal="center")
for row in ws.iter_rows(min_row=2, min_col=2):
    for c in row:
        c.number_format = "#,##0"
ws.freeze_panes = "A2"
ws.auto_filter.ref = "A1:C3"
for col in range(1, ws.max_column + 1):
    ws.column_dimensions[get_column_letter(col)].width = 14
chart = BarChart()
chart.title = "Sales by region"
chart.add_data(Reference(ws, min_col=2, min_row=1, max_col=3, max_row=3), titles_from_data=True)
chart.set_categories(Reference(ws, min_col=1, min_row=2, max_row=3))
ws.add_chart(chart, "E2")
wb.save("report.xlsx")
```

More sheets: `wb.create_sheet("Notes")`. Merged headers:
`ws.merge_cells("A1:C1")`. Dates: write `datetime.date` objects and set
`number_format = "yyyy-mm-dd"`.

## Read

- `load_workbook(path)` gives formulas as strings (`"=SUM(B2:B3)"`).
- `load_workbook(path, data_only=True)` gives the values cached by the last
  office app that saved the file, or `None` if no office app ever did.
- `ws.iter_rows(values_only=True)` for plain data; dates come back as
  `datetime` objects.

## CSV to Workbook

Read with the `csv` module and an explicit encoding (try `utf-8-sig`
first, which also strips a byte-order mark). Check the delimiter: European
exports often use `;` with decimal commas, so `"12,5"` stays a string until
you convert it deliberately. Convert numbers and dates per column, append
the rows, then style the header row as above.

## Inserting or Deleting Rows and Columns

openpyxl's `insert_rows` / `delete_cols` move cells but do not update
formulas, merged ranges, validations, or tables that point at them. Use
`xlsx_restructure.py` (see `references/restructuring.md`), one operation per
run, and read its JSON report.

## Pitfalls

- openpyxl does not calculate. If the user needs computed values now,
  compute them in Python and write them (alongside or instead of formulas),
  or open the file once in LibreOffice or Excel.
- Saving a workbook loaded with `data_only=True` replaces every formula with
  its cached value.
- Loading and saving drops charts and images; re-create charts after edits
  or avoid re-saving charted files.
- Sheet protection only signals "do not edit"; it is not security.
- Sheet names are at most 31 characters and cannot contain `[ ] : * ? / \`.
- Legacy `.xls` must be converted first (see SKILL.md, Converting).
