# Infographic Styles

Palettes are starting points; keep 3-5 colors plus neutrals.

| Style | Palette | Type (Google Fonts) | Vector techniques |
|---|---|---|---|
| `craft-handmade` (default) | cream `#FFF8F0`/`#F5F0E6`, warm pastels, one bold accent | Patrick Hand, Kalam | Wobbly strokes via SVG `feTurbulence` + `feDisplacementMap` (scale 2-3), paper grain overlay, offset drop shadows for cut-paper |
| `hand-drawn-edu` | cream `#F5F0E8`, ink `#2D2D2D`, blue `#A8D8EA`, mint `#B5E5CF`, lavender `#D5C6E0`, peach `#FFD5C2`, coral `#E8655A`, gray `#6B6B6B` | Caveat (titles), Patrick Hand | Max 4 pastel zones, fills not quite filling outlines, wavy arrows, dashed secondary borders, one stick figure, bold takeaway at the bottom |
| `morandi-journal` | cream `#F5F0E6`, sage `#7BA3A8`, badge teal `#6B9080`, terracotta `#D4956A` (numbers), ink `#4A4540`, pale yellow `#F5E6C8` | Caveat, Kalam | Washi-tape strips (striped rects at an angle), dotted frames, wavy dividers, hand-drawn scales with face markers, white text on teal badges |
| `chalkboard` | board `#1A1A1A` or `#1C2B1C`, chalk white `#F5F5F5`, yellow `#FFE566`, pink `#FF9999`, blue `#66B3FF`, green `#90EE90`, orange `#FFB366` | Gochi Hand, Caveat | Rough strokes via displacement filter, noise texture for dust, doodled stars/underlines/circles; no gradients or perfect shapes |
| `pop-laboratory` | gray-white `#F2F2F2` + fine grid, sage `#B8D8BE`, fluorescent pink `#E91E63` (alerts only), yellow `#FFF200` (highlighter), ink `#2D2926` | Archivo Black (heads), IBM Plex Mono | Coordinate labels on every module, rulers with tick marks, crosshairs, tiny corner metadata, big bold headers next to tiny annotations; no doodles |
| `retro-pop-grid` | cream `#F5F0E6`, salmon `#F4A28C`, sky `#8EC5E8`, mustard `#E8B84A`, mint `#9ED9B9`, black, white | Archivo Black, Bungee, Inter | Strict grid of cells divided by thick black lines, inverted black cells for warnings, checker/stripe/dot pattern fills; no gradients, shadows or 3D |
| `technical-schematic` | blueprint `#1E3A5F` with grid, white lines, blue `#2563EB`, amber `#F59E0B`, cyan callouts | IBM Plex Mono, all-caps labels | Dimension lines with arrowheads, consistent stroke widths, isometric variant at 30 degrees |
| `aged-academia` | parchment `#F4E4BC`, sepia `#704214`, faded red notes `#9E3B2F` | EB Garamond, IM Fell English, small caps | Cross-hatching via line patterns, numbered figure plates, italic Latin-style labels, noise for age |
| `assembly-manual` | white or cream, black line art, red `#D62828` warnings, blue `#1D4ED8` highlights | Inter or Noto Sans, minimal text | Thin uniform outlines, large step numbers, arrows, exploded parts, stick figures for scale |
| `corporate-memphis` | white or pale pastels, purple `#7C3AED`, orange `#F97316`, teal `#14B8A6`, yellow `#FACC15` | Poppins, DM Sans | Flat fills without outlines, floating geometric confetti (circles, squiggles, triangles), simple figures |
| `bold-graphic` | white, red `#E63946`, yellow `#FFD60A`, blue `#1D4ED8`, black | Bangers, Anton | Thick black outlines, halftone dot `<pattern>`, action lines, speech bubbles; pop-art variant repeats motifs |
| `cyberpunk-neon` | black `#0A0A0A` to deep purple, magenta `#FF00FF`, cyan `#00FFFF`, electric blue `#3B82F6` | Orbitron, Share Tech Mono | Glow via `feGaussianBlur` merged under strokes, circuit-trace lines, scanline pattern, slight glitch offsets |
| `kawaii` | pink `#FFB6C1`, mint `#98D8C8`, lavender `#E6E6FA`, cream background | Mochiy Pop One, M PLUS Rounded 1c | Rounded shapes, simple faces with blush circles, sparkles and hearts |
| `pixel-art` | dark blue or black, a limited 8-16 color retro palette | Press Start 2P, VT323 | Build shapes from square `<rect>` cells on an 8 px grid, `shape-rendering="crispEdges"`, dithering patterns |
| `ui-wireframe` | white, grays `#E5E5E5`/`#9CA3AF`/`#374151`, blue `#3B82F6` interactive, red for notes | system-ui | Gray boxes with X image placeholders, redline annotations, simple line icons |
| `subway-map` | white or light gray, line colors red/blue/green/yellow/orange | Inter, DIN-like sans | Only 0/45/90-degree segments, station circles, interchange rings, line badges |
| `origami` | white or soft gray, solid paper red/blue/green/gold | Josefin Sans, Montserrat | Faceted polygons with a lighter and darker half for folds, crisp shadows, low-poly feel |

Raster-only looks, offered as vector approximations or as an image-generator prompt:
- `claymation` (soft 3D clay): approximate with rounded blobs, radial gradients and soft shadows.
- `storybook-watercolor` (painted washes): approximate with blurred translucent blobs (`feGaussianBlur`), paper texture and fine ink lines.
- `knolling` (top-down flat-lay of objects): approximate with flat object icons on a strict 90-degree grid with even gaps.
- `toy-brick` (plastic building bricks): approximate with flat rectangles with stud circles.
