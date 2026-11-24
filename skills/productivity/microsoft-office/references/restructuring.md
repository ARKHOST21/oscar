# Reference-Aware Restructuring (xlsx_restructure.py)

`xlsx_restructure.py` performs one row or column insert or delete and
rewrites everything that refers to the moved cells. Plain openpyxl
`insert_rows`/`delete_cols` move cells but leave formulas pointing at the
old addresses.

SKILL_DIR is the skill folder, as set up under Helper Scripts in SKILL.md.

```bash
python3 -B SKILL_DIR/scripts/xlsx_restructure.py book.xlsx --sheet Data --insert-rows 3:2 --out new.xlsx
python3 -B SKILL_DIR/scripts/xlsx_restructure.py book.xlsx --sheet Data --delete-rows 5 --out new.xlsx
python3 -B SKILL_DIR/scripts/xlsx_restructure.py book.xlsx --sheet Data --insert-cols B:1 --out new.xlsx
python3 -B SKILL_DIR/scripts/xlsx_restructure.py book.xlsx --sheet Data --delete-cols 4:2 --out new.xlsx
```

`IDX[:N]` means at index IDX, N rows or columns (default 1); columns accept
letters. Without `--out` it edits in place; always pass `--out`.

## What gets rewritten

| Artifact | Scope | Behavior |
|---|---|---|
| Formula references | all sheets | A1 references into the edited sheet shift; references into a deleted region become `#REF!` |
| Merged cells | edited sheet | shifted; expanded when they span the insertion point; dropped when fully deleted |
| Autofilter | edited sheet | shifted or expanded like a range |
| Freeze panes | edited sheet | anchor cell shifted |
| Data validations | edited sheet | each range shifted; deleted ranges removed |
| Conditional formats | edited sheet | applied range shifted |
| Native tables | edited sheet | table range shifted or expanded |
| Defined names | workbook scope | references into the edited sheet rewritten |
| Row heights, column widths | edited sheet | re-indexed |

References handled: relative and absolute in any mix (`B2`, `$B2`, `B$2`,
`$B$2`, with `$` preserved), ranges, cross-sheet references (`Data!B2`,
`'My Sheet'!$A$1:$C$9`), and whole rows or columns (`B:B`, `2:2`). String
literals inside formulas and function names that look like cells
(`LOG10(...)`) are never touched.

## Shift rules

- Insert N at index i: every coordinate at or after i moves by +N; a range
  spanning i grows by N.
- Delete N at index i: coordinates after the block move by -N; a single
  cell inside the block becomes `#REF!`; a range partly covering the block
  is clamped (as Excel does); a range entirely inside it becomes `#REF!` in
  formulas or is removed for merges and validations.

## What it cannot shift

- Chart anchors and plotted ranges, and images: openpyxl does not
  round-trip them reliably. Re-create charts whose data moved.
- Formulas inside conditional-format rules (for example `$B1>100`); only
  the applied range moves. Review them.
- Sheet-local names and names using R1C1 or union and intersection
  operators, unless they parse as plain A1 references.
- Structured table references (`Table1[Sales]`) need no shifting and are
  left alone.

Every run prints a JSON report of the changed formulas, merges, tables,
names, and ranges, plus a fixed `not_shifted` list of the limits above.
Read it after each operation. For several operations, run the script once
per operation; ordering compound shifts in one pass is where spreadsheet
tools historically corrupt references.
