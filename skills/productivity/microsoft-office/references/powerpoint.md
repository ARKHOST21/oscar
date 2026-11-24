# PowerPoint (.pptx) with python-pptx

Check the library first (see SKILL.md, Setup by Sandbox Mode). Always save
to a new path and re-read the result with `ooxml_read.py`.

## Start from a Template

Layout indexes differ per template, so list them first:

```python
from pptx import Presentation
prs = Presentation("template.pptx")      # Presentation() is a blank 4:3 deck
for i, layout in enumerate(prs.slide_layouts):
    print(i, layout.name, [p.placeholder_format.idx for p in layout.placeholders])
```

A blank `Presentation()` is 4:3 (10 x 7.5 in). Setting
`prs.slide_width = Inches(13.333)` makes it 16:9 but leaves the layouts'
placeholders sized for 4:3; prefer the user's own 16:9 template.

## Build Slides

```python
from pptx.util import Inches, Pt
s = prs.slides.add_slide(prs.slide_layouts[1])   # usually "Title and Content"
s.shapes.title.text = "Highlights"
body = s.placeholders[1].text_frame
body.text = "Revenue up 12%"
sub = body.add_paragraph()
sub.text, sub.level = "Driven by the North region", 1
s.notes_slide.notes_text_frame.text = "Speaker notes here"

s = prs.slides.add_slide(prs.slide_layouts[5])   # usually "Title Only"
s.shapes.title.text = "Numbers"
table = s.shapes.add_table(3, 2, Inches(1), Inches(1.5), Inches(6), Inches(1.5)).table
table.cell(0, 0).text = "Region"
s.shapes.add_picture("chart.png", Inches(7), Inches(1.5), width=Inches(5))
box = s.shapes.add_textbox(Inches(1), Inches(6.5), Inches(8), Inches(0.5))
box.text_frame.text = "Source: internal data [1]"
box.text_frame.paragraphs[0].runs[0].font.size = Pt(12)
prs.save("deck.pptx")
```

`slide.shapes.title` is `None` on layouts without a title placeholder.

## Native Charts

```python
from pptx.chart.data import CategoryChartData
from pptx.enum.chart import XL_CHART_TYPE
data = CategoryChartData()
data.categories = ["North", "South"]
data.add_series("Q1", (120, 98))
data.add_series("Q2", (135, 110))
s.shapes.add_chart(XL_CHART_TYPE.COLUMN_CLUSTERED, Inches(1), Inches(1.5), Inches(8), Inches(4.5), data)
```

Refresh an existing chart with `chart.replace_data(data)`; the chart type
cannot be changed in place.

## Replace Text

Walk `slide.shapes`: for shapes with `has_text_frame`, go through
`text_frame.paragraphs` and their `runs` as in the Word reference; for
shapes with `has_table`, walk `shape.table` cells. Group shapes
(`shape.shape_type == MSO_SHAPE_TYPE.GROUP`) hold more shapes in
`shape.shapes`.

## Pitfalls

- python-pptx has no API to reorder, duplicate, or copy slides between
  decks; avoid promising it. Reordering means editing the slide list XML,
  which is risky; rebuild the deck in the right order instead.
- Footers and slide numbers come from layout placeholders; on layouts
  without them, add a textbox.
- Hyperlinks apply to whole runs.
- Missing fonts are substituted when the deck is opened or converted.
- Legacy `.ppt` must be converted first (see SKILL.md, Converting).
