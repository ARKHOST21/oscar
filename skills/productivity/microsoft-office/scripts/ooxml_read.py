#!/usr/bin/env python3
"""Read .docx, .xlsx and .pptx files with the standard library only.

Usage:
  python3 ooxml_read.py FILE.docx            text; headings as '#', tables as '|' rows
  python3 ooxml_read.py FILE.docx --review   tracked-change counts and comments
  python3 ooxml_read.py FILE.xlsx            every sheet, cell=value (formulas as =F -> cached)
  python3 ooxml_read.py FILE.pptx            slides in presentation order, with speaker notes

Word text includes tracked insertions and leaves out tracked deletions.
Excel dates appear as serial numbers (days since 1899-12-30).
"""
import posixpath, sys, zipfile, xml.etree.ElementTree as ET

W = "{http://schemas.openxmlformats.org/wordprocessingml/2006/main}"
M = "{http://schemas.openxmlformats.org/spreadsheetml/2006/main}"
A = "{http://schemas.openxmlformats.org/drawingml/2006/main}"
P = "{http://schemas.openxmlformats.org/presentationml/2006/main}"
R = "{http://schemas.openxmlformats.org/officeDocument/2006/relationships}"


def word_text(el):
    out = []
    for n in el.iter():
        if n.tag == W + "t": out.append(n.text or "")
        elif n.tag == W + "tab": out.append("\t")
        elif n.tag in (W + "br", W + "cr"): out.append("\n")
    return "".join(out)


def docx(z):
    body = ET.fromstring(z.read("word/document.xml")).find(W + "body")
    for child in body:
        if child.tag == W + "p":
            style = child.find(f"{W}pPr/{W}pStyle")
            style = style.get(W + "val") if style is not None else ""
            level = style[7:] if style.startswith("Heading") and style[7:].isdigit() else ""
            print(("#" * int(level) + " " if level else "") + word_text(child))
        elif child.tag == W + "tbl":
            for tr in child.iter(W + "tr"):
                print("| " + " | ".join(word_text(tc).replace("\n", " ") for tc in tr.findall(W + "tc")) + " |")


def docx_review(z):
    doc = ET.fromstring(z.read("word/document.xml"))
    for kind in ("ins", "del"):
        found = list(doc.iter(W + kind))
        authors = sorted({e.get(W + "author", "?") for e in found})
        print(f"tracked {kind}: {len(found)}" + (f" by {', '.join(authors)}" if found else ""))
    if "word/comments.xml" in z.namelist():
        for c in ET.fromstring(z.read("word/comments.xml")).iter(W + "comment"):
            print(f"comment {c.get(W + 'id')} {c.get(W + 'author', '?')} {c.get(W + 'date', '')}: {word_text(c)}")
    else:
        print("comments: none")


def xlsx(z):
    shared = []
    if "xl/sharedStrings.xml" in z.namelist():
        shared = ["".join(t.text or "" for t in si.iter(M + "t"))
                  for si in ET.fromstring(z.read("xl/sharedStrings.xml")).findall(M + "si")]
    rels = {r.get("Id"): r.get("Target") for r in ET.fromstring(z.read("xl/_rels/workbook.xml.rels"))}
    for sheet in ET.fromstring(z.read("xl/workbook.xml")).iter(M + "sheet"):
        target = rels[sheet.get(R + "id")].lstrip("/")
        path = target if target.startswith("xl/") else "xl/" + target
        print(f"== sheet: {sheet.get('name')}")
        for row in ET.fromstring(z.read(path)).iter(M + "row"):
            cells = []
            for c in row.findall(M + "c"):
                t, v, f = c.get("t"), c.find(M + "v"), c.find(M + "f")
                val = v.text if v is not None else ""
                if t == "s": val = shared[int(val)]
                elif t == "inlineStr": val = "".join(x.text or "" for x in c.iter(M + "t"))
                if f is not None: val = f"={f.text}" + (f" -> {val}" if val else "")
                cells.append(f"{c.get('r')}={val}")
            print("  ".join(cells))


def pptx(z):
    def rels(part):
        d, f = posixpath.split(part)
        name = f"{d}/_rels/{f}.rels"
        if name not in z.namelist(): return {}
        return {r.get("Id"): (r.get("Type").rsplit("/", 1)[-1], posixpath.normpath(posixpath.join(d, r.get("Target"))))
                for r in ET.fromstring(z.read(name))}

    def paras(part):
        return ["".join(t.text or "" for t in p.iter(A + "t")) for p in ET.fromstring(z.read(part)).iter(A + "p")]

    pres = rels("ppt/presentation.xml")
    for n, sid in enumerate(ET.fromstring(z.read("ppt/presentation.xml")).iter(P + "sldId"), 1):
        slide = pres[sid.get(R + "id")][1]
        print(f"== slide {n} ({slide})")
        print("\n".join(t for t in paras(slide) if t))
        for kind, target in rels(slide).values():
            if kind == "notesSlide":
                notes = [t for t in paras(target) if t]
                if notes: print("notes:", " / ".join(notes))


if __name__ == "__main__":
    if len(sys.argv) < 2 or sys.argv[1] in ("-h", "--help"):
        sys.exit(__doc__)
    path = sys.argv[1]
    z = zipfile.ZipFile(path)
    ext = path.lower().rsplit(".", 1)[-1]
    if ext in ("docx", "docm", "dotx"):
        (docx_review if "--review" in sys.argv else docx)(z)
    elif ext in ("xlsx", "xlsm"):
        xlsx(z)
    elif ext in ("pptx", "pptm"):
        pptx(z)
    else:
        sys.exit(f"unsupported extension: .{ext}")
