#!/usr/bin/env python3
"""Validate a form-spec layout BEFORE building the PDF.

Input is the same JSON spec pdf_make_form.py consumes: each field has
"page", "label_box" and "entry_box" as [x0, y0, x1, y1] in PDF points
(origin bottom-left). Checks per field:
  - boxes lie within the page bounds
  - boxes are well-formed (x0 < x1, y0 < y1)
  - entry boxes meet minimum sizes (default 8x8 pt; 12 pt height for text)
  - no two entry boxes on the same page overlap
  - the label sits near its entry box (default within 150 pt gap)

Prints a JSON report {"ok": bool, "fields": [...], "errors": N};
exit 0 when clean, 1 when any check fails.

Standard library only.
"""
from __future__ import annotations

import argparse
import json
import sys

MIN_W = 8.0
MIN_H = 8.0
MIN_TEXT_H = 12.0
MAX_LABEL_GAP = 150.0


def _boxes_overlap(a, b) -> bool:
    return not (a[2] <= b[0] or b[2] <= a[0] or a[3] <= b[1] or b[3] <= a[1])


def _box_gap(a, b) -> float:
    dx = max(b[0] - a[2], a[0] - b[2], 0.0)
    dy = max(b[1] - a[3], a[1] - b[3], 0.0)
    return (dx ** 2 + dy ** 2) ** 0.5


def _page_size(spec: dict) -> tuple[float, float]:
    sizes = {"a4": (595.27, 841.89), "letter": (612.0, 792.0)}
    ps = spec.get("page_size", "A4")
    if isinstance(ps, (list, tuple)) and len(ps) == 2:
        return float(ps[0]), float(ps[1])
    return sizes.get(str(ps).lower(), sizes["a4"])


def _check_box(box, width, height, min_w, min_h, kind) -> list[str]:
    problems = []
    if box is None:
        return [f"{kind}_box missing"]
    x0, y0, x1, y1 = (float(v) for v in box)
    if x0 >= x1 or y0 >= y1:
        problems.append(f"{kind}_box malformed (need x0<x1 and y0<y1): {box}")
        return problems
    if x0 < 0 or y0 < 0 or x1 > width or y1 > height:
        problems.append(f"{kind}_box outside page bounds {width}x{height}: {box}")
    if x1 - x0 < min_w or y1 - y0 < min_h:
        problems.append(f"{kind}_box below minimum size {min_w}x{min_h}: {box}")
    return problems


def validate(spec: dict) -> dict:
    width, height = _page_size(spec)
    fields = spec.get("fields", [])
    report = []
    entry_boxes: dict[int, list[tuple[str, list[float]]]] = {}
    for f in fields:
        name = f.get("name", "?")
        page = int(f.get("page", 1))
        problems = []
        min_h = MIN_TEXT_H if f.get("type", "text") in ("text", "dropdown") else MIN_H
        entry = f.get("entry_box")
        problems += _check_box(entry, width, height, MIN_W, min_h, "entry")
        label = f.get("label_box")
        if f.get("label"):
            problems += _check_box(label, width, height, 4, 4, "label")
            if entry and label and len(problems) == 0:
                gap = _box_gap([float(v) for v in label], [float(v) for v in entry])
                if gap > MAX_LABEL_GAP:
                    problems.append(f"label is {gap:.0f}pt from its entry box (max {MAX_LABEL_GAP:.0f})")
                if _boxes_overlap([float(v) for v in label], [float(v) for v in entry]):
                    problems.append("label_box overlaps its own entry_box")
        if entry and not any("malformed" in p or "missing" in p for p in problems):
            ebox = [float(v) for v in entry]
            for other_name, other_box in entry_boxes.get(page, []):
                if _boxes_overlap(ebox, other_box):
                    problems.append(f"entry_box overlaps field {other_name!r}")
            entry_boxes.setdefault(page, []).append((name, ebox))
        report.append({"name": name, "page": page, "ok": not problems, "problems": problems})
    errors = sum(1 for r in report if not r["ok"])
    return {"ok": errors == 0, "page_size": [width, height],
            "field_count": len(report), "errors": errors, "fields": report}


def main() -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    parser = argparse.ArgumentParser(
        description="Validate form-spec layout (boxes, overlaps, label pairing).")
    parser.add_argument("spec", help="Form spec JSON (same format as pdf_make_form.py)")
    args = parser.parse_args()

    with open(args.spec, encoding="utf-8") as fh:
        spec = json.load(fh)
    result = validate(spec)
    json.dump(result, sys.stdout, ensure_ascii=False, indent=2)
    print()
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
