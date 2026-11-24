# Infographic Layouts

Pick one layout per graphic. Each row: structure, then what it suits.

| Layout | Structure | Best for |
|---|---|---|
| `linear-progression` | Nodes on a horizontal or vertical line, numbered or dated, arrows between; timeline or process variant | Timelines, tutorials, milestones |
| `binary-comparison` | Two mirrored halves with a divider (VS badge or transformation arrow); before/after, A vs B, pro/con | Two options or states |
| `comparison-matrix` | Items as rows, criteria as columns, checks/scores in cells, recommended row highlighted, legend | Multi-criteria choices |
| `hierarchical-layers` | Pyramid (top = most important) or concentric rings (center = core), 3-7 levels, one color per level | Priorities, spheres of influence |
| `tree-branching` | Root at top or left, branches to leaves, weight decreasing outward, color per branch | Taxonomies, decision trees, org charts |
| `hub-spoke` | Central hub, spokes to evenly spaced nodes, optional cross-links | Core concept with parts, ecosystems |
| `structural-breakdown` | Central subject with callout lines to labels; exploded or cross-section variant | Parts of a product or system |
| `bento-grid` | Grid of mixed cell sizes (1x1, 2x1, 2x2), one hero cell, the rest supporting (default) | Overviews, feature summaries |
| `iceberg` | Waterline; small visible tip above, larger hidden mass below, darker with depth | Surface vs root causes |
| `bridge` | Left bank (problem/current), right bank (solution/future), planks = steps, gap = obstacle | Gap analysis, transformation |
| `funnel` | 3-6 stages narrowing top to bottom, width = volume, numbers per stage | Conversion, filtering |
| `isometric-map` | 30-degree isometric blocks as places, paths between, labels floating above | Spatial or journey maps |
| `dashboard` | Widgets: big KPI numbers with units and period, trend arrows, small bar/line/gauge charts | Metrics, status reports |
| `periodic-table` | Uniform cells (symbol, name, one fact) colored by category, legend | Catalogs, collections |
| `comic-strip` | Panels left to right, top to bottom; characters, speech bubbles, captions | Narratives, scenarios |
| `story-mountain` | Rising slope, peak (climax), falling slope, points labeled along the path | Plot or project arcs |
| `jigsaw` | Interlocking pieces, one per component, optional missing piece | How parts fit, gaps |
| `venn-diagram` | 2-3 translucent overlapping circles; items placed in exclusive and shared regions | Overlaps, common ground |
| `winding-roadmap` | S-curve road with milestone flags from start to destination | Roadmaps, learning paths |
| `circular-flow` | Steps evenly spaced on a ring with directional arrows, optional center concept | Cycles, feedback loops |
| `dense-modules` | 6-7 typed modules packed with concrete data, coordinate labels (A-01, SEC-B), minimal whitespace | Buying guides, cheat sheets |

**Dense-modules archetypes** (pick 6-7): selection array (4-8 options with a "best pick"), specification scale (3-5 levels with exact values), deep dive (zoomed breakdown of one item), scenario comparison (3-6 use cases with a recommendation each), identification tips (look/test/check/ask), pitfall zone (3-5 mistakes with consequences, high contrast), quick reference (dense table or decision flow). Variants: coordinate-labeled with rulers, strict grid cells divided by thick lines, or free magazine flow with dotted frames. Every corner carries information; text may be small but every module has specific data.

SVG geometry tips: circular layouts place node *i* of *n* at angle `2πi/n - π/2`; Venn circles of radius r overlap well at centers `r` apart; funnels are stacked trapezoids (`<polygon>`); isometric blocks use a 30-degree projection (x' = (x - y)·cos30, y' = (x + y)·sin30 - z); roads are a cubic `<path>` with a thick stroke plus a dashed center line.
