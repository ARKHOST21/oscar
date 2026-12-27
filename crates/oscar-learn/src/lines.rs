//! What two texts have in common, line by line: the difference a person
//! reads before saying yes, and the merge of two changes to one text.

use std::ops::Range;

/// Lines of `old` that lines of `new` stand in place of (either may be
/// none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

/// Above this many cells the middle of two texts is not compared line by
/// line: it counts as changed as a whole.
const CELLS: usize = 16_000_000;

/// The changes that turn `old` into `new`, in order.
pub fn hunks(old: &[&str], new: &[&str]) -> Vec<Hunk> {
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (a, b) = (&old[head..old.len() - tail], &new[head..new.len() - tail]);
    if a.is_empty() && b.is_empty() {
        return Vec::new();
    }
    let whole = Hunk {
        old: head..head + a.len(),
        new: head..head + b.len(),
    };
    if a.is_empty() || b.is_empty() || a.len().saturating_mul(b.len()) > CELLS {
        return vec![whole];
    }
    // Longest common subsequence, from the end.
    let width = b.len() + 1;
    let mut best = vec![0u32; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            best[i * width + j] = if a[i] == b[j] {
                best[(i + 1) * width + j + 1] + 1
            } else {
                best[(i + 1) * width + j].max(best[i * width + j + 1])
            };
        }
    }
    let mut out: Vec<Hunk> = Vec::new();
    let (mut i, mut j) = (0, 0);
    let (mut from_i, mut from_j) = (0, 0);
    let mut push = |i0: usize, i1: usize, j0: usize, j1: usize| {
        if i0 < i1 || j0 < j1 {
            out.push(Hunk {
                old: head + i0..head + i1,
                new: head + j0..head + j1,
            });
        }
    };
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            push(from_i, i, from_j, j);
            (i, j) = (i + 1, j + 1);
            (from_i, from_j) = (i, j);
        } else if best[(i + 1) * width + j] >= best[i * width + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    push(from_i, a.len(), from_j, b.len());
    out
}

/// `base` with the changes of both `ours` (the text as it is now) and
/// `theirs`; `None` when they changed the same lines differently. Lines
/// `theirs` leaves alone stay as they are in `ours`, to the last space.
pub fn merge(base: &str, ours: &str, theirs: &str) -> Option<String> {
    let whole = ours;
    let as_is: Vec<&str> = whole.trim_end().lines().collect();
    let (base, ours, theirs) = (lines(base), lines(ours), lines(theirs));
    let (mine, other) = (hunks(&base, &ours), hunks(&base, &theirs));
    // In the order they stand in `base`; what is put before a line comes
    // before what changes the line.
    let mut all: Vec<(Range<usize>, &[&str])> = Vec::new();
    let mut dropped = vec![false; mine.len()];
    for h in &other {
        let text = &theirs[h.new.clone()];
        let mut same = false;
        for (n, m) in mine.iter().enumerate() {
            let put = &ours[m.new.clone()];
            if m.old == h.old && put == text {
                same = true;
            } else if clash(&m.old, &h.old) {
                return None;
            } else if touch(&m.old, &h.old) {
                // Both put the same there: once is enough.
                if h.old.is_empty() && within(put, text) {
                    same = true;
                } else if m.old.is_empty() && within(text, put) {
                    dropped[n] = true;
                } else if repeats(put, text) {
                    return None;
                }
            }
        }
        if !same {
            all.extend(pieces(&h.old, text));
        }
    }
    let mut kept: Vec<(Range<usize>, &[&str])> = Vec::new();
    for (h, dropped) in mine.iter().zip(&dropped) {
        if !dropped {
            kept.extend(pieces(&h.old, &as_is[h.new.clone()]));
        }
    }
    kept.append(&mut all);
    let mut all = kept;
    // The lines of `base`, as `ours` has those it left alone.
    let mut now: Vec<&str> = base.clone();
    let (mut from, mut to) = (0, 0);
    for h in mine.iter().cloned().chain([Hunk {
        old: base.len()..base.len(),
        new: as_is.len()..as_is.len(),
    }]) {
        now[from..h.old.start].copy_from_slice(&as_is[to..h.new.start]);
        (from, to) = (h.old.end, h.new.end);
    }
    // Of two texts put at the same place, one that opens a new section comes
    // after one that goes on with the section before it, and a higher
    // heading after a lower one.
    let opens = |text: &[&str]| {
        text.iter()
            .find(|l| !l.trim().is_empty())
            .and_then(|l| level(l))
            .map_or(0, |level| 7 - level.min(6))
    };
    all.sort_by_key(|(at, text)| {
        (
            at.start,
            at.end,
            if at.is_empty() { opens(text) } else { 0 },
        )
    });
    let mut out: Vec<&str> = Vec::new();
    let mut at = 0;
    for (range, text) in all {
        out.extend(&now[at..range.start]);
        out.extend(text);
        at = range.end;
    }
    out.extend(&now[at..]);
    let out = out.join("\n");
    // A section both brought, each in its own words.
    if oscar_skills::sections::doubled(&ours.join("\n"), &out).is_some()
        && oscar_skills::sections::doubled(&theirs.join("\n"), &out).is_some()
    {
        return None;
    }
    // Each line either change brought stands under the heading it was
    // written under; else the two do not go together line by line.
    let placed = under(&out);
    [(&mine, &ours), (&other, &theirs)]
        .into_iter()
        .all(|(changes, text)| {
            let place = under_lines(text);
            changes
                .iter()
                .flat_map(|h| h.new.clone())
                .filter(|n| !text[*n].is_empty())
                .all(|n| placed.contains(&(place[n].clone(), text[n].to_string())))
        })
        .then_some(out)
}

/// What a change puts in place of the lines `at`: text it only adds, in what
/// goes on with the section before it and what opens others, a part for each
/// higher heading. So the text of another change can go between them.
fn pieces<'a, 'b>(at: &Range<usize>, text: &'a [&'b str]) -> Vec<(Range<usize>, &'a [&'b str])> {
    if !at.is_empty() {
        return vec![(at.clone(), text)];
    }
    let whole = text.join("\n");
    let headings = oscar_skills::sections::sections(&whole);
    let mut out = Vec::new();
    let (mut from, mut open) = (0, 7);
    for heading in headings.iter().filter(|h| h.start > 0) {
        if from == 0 && headings[0].start == 0 {
            open = open.min(headings[0].level);
        }
        if heading.level >= open {
            continue;
        }
        open = heading.level;
        // With the blank lines before it.
        let line = whole[..heading.start].matches('\n').count();
        let blank = text[..line]
            .iter()
            .rev()
            .take_while(|l| l.trim().is_empty())
            .count();
        let to = line - blank;
        if to > from {
            out.push((at.clone(), &text[from..to]));
            from = to;
        }
    }
    out.push((at.clone(), &text[from..]));
    out
}

/// The level of the heading `line` is, if it is one.
fn level(line: &str) -> Option<usize> {
    oscar_skills::sections::sections(line)
        .first()
        .map(|s| s.level)
}

/// Whether `text` holds the lines of `part`, one after the other (blank
/// lines around them aside).
fn within(text: &[&str], part: &[&str]) -> bool {
    let from = part.iter().position(|l| !l.is_empty());
    let to = part.iter().rposition(|l| !l.is_empty());
    let (Some(from), Some(to)) = (from, to) else {
        return true;
    };
    let part = &part[from..=to];
    text.windows(part.len()).any(|w| w == part)
}

/// Whether both open a section of the same name, or a line of a list stands
/// in both.
fn repeats(a: &[&str], b: &[&str]) -> bool {
    a.iter().filter(|l| !l.is_empty()).any(|l| {
        let item = l.trim_start();
        let list = item.starts_with(['-', '*']) || item.starts_with(|c: char| c.is_ascii_digit());
        (list || level(l).is_some()) && item.len() > 3 && b.contains(l)
    })
}

/// The heading each line stands under (a heading under itself).
fn under_lines(text: &[&str]) -> Vec<String> {
    let whole = text.join("\n");
    let found = oscar_skills::sections::sections(&whole);
    let mut at = 0;
    text.iter()
        .map(|line| {
            let start = at;
            at += line.len() + 1;
            found
                .iter()
                .rev()
                .find(|s| s.start <= start)
                .map_or_else(String::new, |s| s.title.to_lowercase())
        })
        .collect()
}

fn under(text: &str) -> std::collections::HashSet<(String, String)> {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    under_lines(&lines)
        .into_iter()
        .zip(lines.iter().map(|l| l.to_string()))
        .collect()
}

/// Whether nothing stands between two changes.
fn touch(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start <= b.end && b.start <= a.end
}

/// Whether two changes meet: they share a line, or one puts text inside
/// what the other changes.
fn clash(a: &Range<usize>, b: &Range<usize>) -> bool {
    let inside = |p: usize, r: &Range<usize>| r.start < p && p < r.end;
    match (a.is_empty(), b.is_empty()) {
        (true, true) => false,
        (true, false) => inside(a.start, b),
        (false, true) => inside(b.start, a),
        (false, false) => a.start < b.end && b.start < a.end,
    }
}

fn lines(text: &str) -> Vec<&str> {
    text.trim_end().lines().map(str::trim_end).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_in_the_middle_is_only_that_change() {
        let old = ["a", "b", "c", "d", "e"];
        let new = ["a", "B", "c", "d", "x", "e"];
        assert_eq!(
            hunks(&old, &new),
            [
                Hunk {
                    old: 1..2,
                    new: 1..2
                },
                Hunk {
                    old: 4..4,
                    new: 4..5
                }
            ]
        );
        assert!(hunks(&old, &old).is_empty());
        assert_eq!(
            hunks(&[], &["a"]),
            [Hunk {
                old: 0..0,
                new: 0..1
            }]
        );
    }

    #[test]
    fn two_changes_to_one_text_are_both_kept() {
        let base = "# T\n\n## A\n- a1\n- a2\n\n## B\n- b1\n";
        let ours = "# T\n\n## A\n- a1\n- a2 now\n\n## B\n- b1\n\n## C\n- c\n";
        let theirs = "# T\n\n## A\n- a1\n- a2\n\n## B\n- b1\n- b2\n";
        assert_eq!(
            merge(base, ours, theirs).unwrap(),
            "# T\n\n## A\n- a1\n- a2 now\n\n## B\n- b1\n- b2\n\n## C\n- c"
        );
        // Either way round.
        assert_eq!(merge(base, theirs, ours), merge(base, ours, theirs));
        // Two new sections: both, the one that is there first.
        let c = format!("{base}\n## C\n- c\n");
        let d = format!("{base}\n## D\n- d\n");
        assert!(
            merge(base, &c, &d)
                .unwrap()
                .ends_with("- b1\n\n## C\n- c\n\n## D\n- d")
        );
    }

    #[test]
    fn a_line_never_lands_under_another_heading() {
        let base = "## A\n- a1\n\n## B\n- b1\n";
        // Ours reworded the last line and opened a section after it.
        let ours = "## A\n- a1\n\n## B\n- b1 now\n\n## C\n- c\n";
        let theirs = "## A\n- a1\n\n## B\n- b1\n- b2\n";
        assert_eq!(merge(base, ours, theirs), None);
    }

    #[test]
    fn what_both_added_stands_there_once() {
        let base = "## Steps\n\n1. build\n2. restart by hand\n\n## Checks\n\n- c";
        let ours = base.replace("2. restart by hand", "2. run it\n3. wait for health");
        let theirs = base.replace("by hand", "by hand\n3. wait for health");
        assert_eq!(merge(base, &ours, &theirs).as_deref(), Some(ours.as_str()));
        assert_eq!(merge(base, &theirs, &ours).as_deref(), Some(ours.as_str()));
        // The same new section, each in its own words: a person decides.
        let with = |t: &str| {
            base.replace(
                "\n\n## Checks",
                &format!("\n\n### Traps\n\n{t}\n\n## Checks"),
            )
        };
        assert_eq!(merge(base, &with("- a"), &with("- b")), None);
    }

    #[test]
    fn a_smaller_heading_stays_with_its_section() {
        let base = "## A\n\n- a\n";
        let ours = "## A\n\n- a\n\n## B\n\n- b\n";
        let theirs = "## A\n\n- a\n\n### More\n\n- m\n";
        let both = "## A\n\n- a\n\n### More\n\n- m\n\n## B\n\n- b";
        assert_eq!(merge(base, ours, theirs).as_deref(), Some(both));
        assert_eq!(merge(base, theirs, ours).as_deref(), Some(both));
    }

    #[test]
    fn spaces_at_the_end_of_a_line_stay() {
        let base = "a  \nb\n\nc\nd";
        assert_eq!(
            merge(base, "a  \nb\n\nc  \nd", "a\nB\n\nc\nd").as_deref(),
            Some("a  \nB\n\nc  \nd")
        );
    }

    #[test]
    fn the_same_lines_changed_twice_are_no_merge() {
        let base = "a\nb\nc\nd";
        assert_eq!(merge(base, "a\nB\nc\nd", "a\nBB\nc\nd"), None);
        // A line put inside what the other took out.
        assert_eq!(merge(base, "a\nd", "a\nb\nx\nc\nd"), None);
        // The same change twice is one change.
        assert_eq!(
            merge(base, "a\nB\nc\nd", "a\nB\nc\nd").unwrap(),
            "a\nB\nc\nd"
        );
        // Next to each other is fine.
        assert_eq!(
            merge(base, "a\nB\nc\nd", "a\nb\nC\nd").unwrap(),
            "a\nB\nC\nd"
        );
    }
}
