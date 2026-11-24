//! What a file edit changed, as lines for the tool card: a line diff of an
//! edit's old and new text, a patch's own lines, a written file's content.

use crate::app::DiffLine;

/// Largest table the line diff builds (old lines × new lines); bigger
/// changes show as everything removed, then everything added.
const MAX_CELLS: usize = 400_000;

/// Unchanged lines kept on each side of a change; longer unchanged runs
/// are folded into a `…` header.
const CONTEXT: usize = 2;

/// `old` → `new`, line by line.
pub fn line_diff(old: &str, new: &str) -> Vec<DiffLine> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    // The common start and end cost nothing to find.
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (mid_a, mid_b) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
    let mut out: Vec<DiffLine> = a[..prefix]
        .iter()
        .map(|l| DiffLine::Context(l.to_string()))
        .collect();
    if mid_a.len().saturating_mul(mid_b.len()) <= MAX_CELLS {
        out.extend(lcs_diff(mid_a, mid_b));
    } else {
        out.extend(mid_a.iter().map(|l| DiffLine::Removed(l.to_string())));
        out.extend(mid_b.iter().map(|l| DiffLine::Added(l.to_string())));
    }
    out.extend(
        a[a.len() - suffix..]
            .iter()
            .map(|l| DiffLine::Context(l.to_string())),
    );
    fold_context(out)
}

fn lcs_diff(a: &[&str], b: &[&str]) -> Vec<DiffLine> {
    let (n, m) = (a.len(), b.len());
    // table[i][j]: the longest common run of a[i..] and b[j..].
    let mut table = vec![0u32; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[at(i, j)] = if a[i] == b[j] {
                table[at(i + 1, j + 1)] + 1
            } else {
                table[at(i + 1, j)].max(table[at(i, j + 1)])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            out.push(DiffLine::Context(a[i].to_string()));
            i += 1;
            j += 1;
        } else if j < m && (i == n || table[at(i, j + 1)] >= table[at(i + 1, j)]) {
            out.push(DiffLine::Added(b[j].to_string()));
            j += 1;
        } else {
            out.push(DiffLine::Removed(a[i].to_string()));
            i += 1;
        }
    }
    // Removals read better before the additions that replace them.
    let mut ordered = Vec::with_capacity(out.len());
    let mut added = Vec::new();
    for line in out {
        match line {
            DiffLine::Added(_) => added.push(line),
            DiffLine::Removed(_) => ordered.push(line),
            other => {
                ordered.append(&mut added);
                ordered.push(other);
            }
        }
    }
    ordered.append(&mut added);
    ordered
}

/// Long runs of unchanged lines become `…`, keeping [`CONTEXT`] lines next
/// to each change.
fn fold_context(lines: Vec<DiffLine>) -> Vec<DiffLine> {
    let changed: Vec<bool> = lines
        .iter()
        .map(|l| matches!(l, DiffLine::Added(_) | DiffLine::Removed(_)))
        .collect();
    if !changed.contains(&true) {
        return Vec::new();
    }
    let last = lines.len() - 1;
    let near = |i: usize| {
        let lo = i.saturating_sub(CONTEXT);
        let hi = (i + CONTEXT).min(last);
        changed[lo..=hi].contains(&true)
    };
    let mut out = Vec::new();
    let mut folded = false;
    for (i, line) in lines.into_iter().enumerate() {
        if changed[i] || near(i) {
            out.push(line);
            folded = false;
        } else if !folded {
            out.push(DiffLine::Header("…".into()));
            folded = true;
        }
    }
    out
}

/// The lines of a patch (`*** Begin Patch` or unified), classified.
pub fn patch_lines(patch: &str) -> Vec<DiffLine> {
    patch
        .lines()
        .filter(|l| !matches!(l.trim(), "*** Begin Patch" | "*** End Patch"))
        .map(|l| {
            if l.starts_with("+++") || l.starts_with("---") || l.starts_with("@@") {
                DiffLine::Header(l.to_string())
            } else if let Some(rest) = l.strip_prefix("*** ") {
                DiffLine::Header(rest.to_string())
            } else if let Some(rest) = l.strip_prefix('+') {
                DiffLine::Added(rest.to_string())
            } else if let Some(rest) = l.strip_prefix('-') {
                DiffLine::Removed(rest.to_string())
            } else {
                DiffLine::Context(l.strip_prefix(' ').unwrap_or(l).to_string())
            }
        })
        .collect()
}

/// A written file: every line added.
pub fn added_lines(content: &str) -> Vec<DiffLine> {
    content
        .lines()
        .map(|l| DiffLine::Added(l.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use DiffLine::*;

    #[test]
    fn an_edit_shows_what_was_removed_and_added_with_a_little_context() {
        let old = "a\nb\nc\nd\ne\nf\ng\nh\ni\n";
        let new = "a\nb\nc\nd\nE\nf\ng\nh\ni\n";
        assert_eq!(
            line_diff(old, new),
            vec![
                Header("…".into()),
                Context("c".into()),
                Context("d".into()),
                Removed("e".into()),
                Added("E".into()),
                Context("f".into()),
                Context("g".into()),
                Header("…".into()),
            ]
        );
        assert!(line_diff("same\n", "same\n").is_empty());
        assert_eq!(line_diff("", "new line"), vec![Added("new line".into())]);
    }

    #[test]
    fn patches_are_read_as_they_are() {
        let patch = "*** Begin Patch\n*** Update File: src/a.rs\n@@ fn main\n-old\n+new\n keep\n*** End Patch";
        assert_eq!(
            patch_lines(patch),
            vec![
                Header("Update File: src/a.rs".into()),
                Header("@@ fn main".into()),
                Removed("old".into()),
                Added("new".into()),
                Context("keep".into()),
            ]
        );
        assert_eq!(added_lines("x\ny").len(), 2);
    }
}
