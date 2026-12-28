//! A skill's text by its sections: each heading with what stands below it,
//! up to the next heading of any level. A `#` inside a code block is no
//! heading.

/// How long (in characters) a text of a skill may get: its SKILL.md, the
/// notes kept beside a read-only one, each file under `references/`. What is
/// read is read whole, so a lesson is worked into what is there, or goes to
/// a file of its own.
pub const ROOM: usize = 12_000;

/// Whether a text that was `was` long may become `is`: within [`ROOM`], or
/// no longer than it was.
pub fn fits(was: &str, is: &str) -> bool {
    let count = |text: &str| text.trim_end().chars().count();
    count(is) <= ROOM || count(is) <= count(was)
}

/// One heading and the text below it. `start..end` are bytes of the text it
/// was found in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// 1 for `#`, 2 for `##`, …
    pub level: usize,
    /// The heading's words, without the `#`s.
    pub title: String,
    pub start: usize,
    pub end: usize,
}

/// The sections of `text`, in order. What stands before the first heading
/// belongs to none.
pub fn sections(text: &str) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::new();
    let mut at = 0;
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let start = at;
        at += line.len();
        if !fenced(line, &mut fence)
            && let Some((level, title)) = heading(line)
        {
            if let Some(last) = out.last_mut() {
                last.end = start;
            }
            out.push(Section {
                level,
                title,
                start,
                end: text.len(),
            });
        }
    }
    out
}

/// Whether `line` belongs to a code block (its fences too), `open` being
/// the block it stands in; kept up to date.
fn fenced(line: &str, open: &mut Option<(char, usize)>) -> bool {
    let bare = line.trim_end();
    let text = bare.trim_start();
    let mark = text.chars().next().filter(|c| matches!(c, '`' | '~'));
    let run = mark.map_or(0, |m| text.chars().take_while(|c| *c == m).count());
    match (*open, mark) {
        (Some((m, n)), _) => {
            if mark == Some(m) && run >= n && text.chars().all(|c| c == m) {
                *open = None;
            }
            true
        }
        // A line like ```a``` is code within the text, no block.
        (None, Some(m)) if run >= 3 && !(m == '`' && text[run..].contains('`')) => {
            *open = Some((m, run));
            true
        }
        _ => false,
    }
}

fn heading(line: &str) -> Option<(usize, String)> {
    // A tab counts as four spaces: code.
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let indent = if line[..indent].contains('\t') {
        4
    } else {
        indent
    };
    let text = line.trim();
    let level = text.chars().take_while(|c| *c == '#').count();
    let rest = &text[level..];
    (indent <= 3 && (1..=6).contains(&level) && (rest.is_empty() || rest.starts_with([' ', '\t'])))
        .then(|| (level, rest.trim().trim_end_matches('#').trim().to_string()))
}

/// Two headings that say the same, give or take case.
pub fn same_title(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// A text as a review reads it (see [`numbered`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Numbered {
    /// Every heading behind its number (`[3] ## Rollback`), and the text of
    /// the sections there was room for. What stands before the first
    /// heading is `[0]`.
    pub text: String,
    /// The numbers of the sections shown whole.
    pub whole: Vec<usize>,
}

/// `text` with its sections numbered from 1, at most about `limit`
/// characters of them. Every heading is shown; when the text is longer, the
/// shortest sections are shown whole, as many as fit, and the others say
/// how much is left out. Text without headings is cut at the limit, and
/// says so.
pub fn numbered(text: &str, limit: usize) -> Numbered {
    let text = text.trim_end();
    let found = sections(text);
    let first = found.first().map_or(text.len(), |s| s.start);
    let mut order: Vec<usize> = (0..found.len()).collect();
    let sizes: Vec<usize> = found
        .iter()
        .map(|s| text[s.start..s.end].chars().count())
        .collect();
    order.sort_by_key(|i| sizes[*i]);
    let mut room = limit;
    let mut out = String::new();
    let mut whole = Vec::new();
    let (lead, cut) = cut_at(&text[..first], room);
    if !lead.trim().is_empty() {
        out.push_str("[0] ");
        if !cut {
            whole.push(0);
        }
    }
    out.push_str(lead);
    room = room.saturating_sub(lead.chars().count());
    if cut {
        out.push_str(&format!(
            "\n[… cut here: {} more characters not shown]\n",
            text[lead.len()..first].chars().count()
        ));
    }
    let mut shown = vec![false; found.len()];
    for i in order {
        if sizes[i] <= room {
            room -= sizes[i];
            shown[i] = true;
        }
    }
    for (i, section) in found.iter().enumerate() {
        let part = &text[section.start..section.end];
        out.push_str(&format!("[{}] ", i + 1));
        if shown[i] {
            whole.push(i + 1);
            out.push_str(part.trim_start_matches(' '));
        } else {
            let line = part.lines().next().unwrap_or("").trim();
            out.push_str(&format!(
                "{line}\n[… not shown: {} characters]\n\n",
                sizes[i].saturating_sub(line.chars().count())
            ));
        }
    }
    Numbered {
        text: out.trim_end().to_string(),
        whole,
    }
}

/// `text` as [`numbered`] shows it, without the numbers: for reading only.
pub fn outline(text: &str, limit: usize) -> String {
    unnumbered(&numbered(text, limit).text)
}

/// The first `limit` characters of `text`, and whether that cut it.
fn cut_at(text: &str, limit: usize) -> (&str, bool) {
    match text.char_indices().nth(limit) {
        Some((at, _)) => (&text[..at], true),
        None => (text, false),
    }
}

/// `text` without the numbers a review copied from what it was shown
/// (`[3] ## Rollback`, and `[0] ` before the text above the first heading).
pub fn unnumbered(text: &str) -> String {
    let mut fence = None;
    let text = text.trim_start();
    let text = text.strip_prefix("[0] ").unwrap_or(text);
    text.split_inclusive('\n')
        .map(|line| {
            if fenced(line, &mut fence) {
                return line;
            }
            line.strip_prefix('[')
                .and_then(|rest| rest.split_once("] "))
                .filter(|(n, rest)| {
                    !n.is_empty()
                        && n.chars().all(|c| c.is_ascii_digit())
                        && heading(rest).is_some()
                })
                .map_or(line, |(_, rest)| rest)
        })
        .collect()
}

/// The sections of `text` with what stands before the first heading (which
/// may be nothing) as number 0.
fn with_lead(text: &str) -> Vec<Section> {
    let mut found = sections(text);
    let end = found.first().map_or(text.len(), |s| s.start);
    found.insert(
        0,
        Section {
            level: 0,
            title: String::new(),
            start: 0,
            end,
        },
    );
    found
}

/// `text` with the sections `numbers` (as [`numbered`] gives them) replaced
/// by `new`, which stands where the one with its heading did, else where the
/// first of them did. `None` when one of them is not there, or none is named.
pub fn replace(text: &str, numbers: &[usize], new: &str) -> Option<String> {
    let found = with_lead(text);
    let mut numbers = numbers.to_vec();
    numbers.sort_unstable();
    numbers.dedup();
    if numbers.is_empty()
        || numbers.iter().any(|n| {
            found
                .get(*n)
                .is_none_or(|s| text[s.start..s.end].trim().is_empty())
        })
    {
        return None;
    }
    // A section others were folded into stays where it was: what changed is
    // then what is shown as changed.
    let heading = sections(new.trim()).into_iter().next();
    let stays = numbers
        .iter()
        .copied()
        .find(|n| {
            heading
                .as_ref()
                .is_some_and(|h| *n > 0 && same_title(&h.title, &found[*n].title))
        })
        .unwrap_or(numbers[0]);
    let mut out = String::new();
    let mut at = 0;
    for n in &numbers {
        let section = &found[*n];
        out.push_str(&text[at..section.start]);
        if *n == stays {
            out.push_str(new.trim());
            out.push_str("\n\n");
        }
        at = section.end;
    }
    out.push_str(&text[at..]);
    Some(format!("{}\n", out.trim_end()))
}

/// The numbers of the section `n` and the ones below it.
pub fn family(text: &str, n: usize) -> std::ops::Range<usize> {
    let found = sections(text);
    match n.checked_sub(1).filter(|i| *i < found.len()) {
        Some(i) => n..subtree(&found, i) + 1,
        None => 0..0,
    }
}

/// Whether `added` is a section of its own at the end of `base`: it opens
/// with a heading as high as the sections there, so it goes on with none of
/// them. In a text without headings anything is.
pub fn stands_alone(base: &str, added: &str) -> bool {
    let there = sections(base);
    if there.is_empty() {
        return true;
    }
    let top = there.iter().map(|s| s.level).filter(|l| *l > 1).min();
    sections(added.trim())
        .first()
        .is_some_and(|s| s.start == 0 && s.level <= top.unwrap_or(6))
}

/// A heading `new` has more often than `old`, where `old` has it already:
/// a section said twice. Only `#` and `##`: the same small heading below
/// two sections is fine.
pub fn doubled(old: &str, new: &str) -> Option<String> {
    let count = |text: &str| {
        let mut out = std::collections::BTreeMap::new();
        for s in sections(text).into_iter().filter(|s| s.level <= 2) {
            *out.entry((s.level, s.title.to_lowercase())).or_insert(0) += 1;
        }
        out
    };
    let had = count(old);
    count(new)
        .into_iter()
        .find(|(key, n)| had.get(key).is_some_and(|was| n > was))
        .map(|((level, title), _)| format!("{} {title}", "#".repeat(level)))
}

/// `text` with `added` in it: a section of `added` whose heading `text` has
/// already goes to the end of that section, its subsections with it, without
/// the heading said twice; the rest goes to the end.
pub fn add(text: &str, added: &str) -> String {
    let mut out = text.trim_end().to_string();
    let added = added.trim();
    let parts = sections(added);
    let mut end = added[..parts.first().map_or(added.len(), |s| s.start)]
        .trim()
        .to_string();
    let mut at = 0;
    while at < parts.len() {
        let part = &parts[at];
        // With the subsections below it.
        let below = parts[at + 1..]
            .iter()
            .take_while(|s| s.level > part.level)
            .count();
        let family = &parts[at..=at + below];
        at += below + 1;
        let whole = added[part.start..family[below].end].trim();
        match home(&out, part, None) {
            Some(home) => out = add_below(out, home, added, family),
            None => {
                if !end.is_empty() {
                    end.push_str("\n\n");
                }
                end.push_str(whole);
            }
        }
    }
    if !end.is_empty() {
        out.push_str("\n\n");
        out.push_str(&end);
    }
    out
}

/// The section of `text` that `part` belongs to: the one with its heading,
/// no lower than it, below the section `under` when that is named. Of a
/// main heading that is there twice, the last.
fn home(text: &str, part: &Section, under: Option<usize>) -> Option<usize> {
    let found = sections(text);
    let range = match under {
        Some(n) => n + 1..subtree(&found, n),
        None => 0..found.len(),
    };
    let all: Vec<usize> = range
        .filter(|n| found[*n].level <= part.level && same_title(&found[*n].title, &part.title))
        .collect();
    match all.as_slice() {
        [one] => Some(*one),
        [.., last] if found[*last].level <= 2 => Some(*last),
        _ => None,
    }
}

/// The number of the first section after `n` that is not below it.
fn subtree(found: &[Section], n: usize) -> usize {
    (n + 1..found.len())
        .find(|i| found[*i].level <= found[n].level)
        .unwrap_or(found.len())
}

/// `text` with what `family` (a section of `added` and those below it) says
/// put into its section `n`.
fn add_below(mut text: String, n: usize, added: &str, family: &[Section]) -> String {
    let said = &added[family[0].start..family[0].end];
    let more = said.split_once('\n').map_or("", |(_, rest)| rest).trim();
    let place = &sections(&text)[n];
    let more = unsaid(&text[place.start..place.end], more);
    let end = place.end;
    if !more.is_empty() {
        text = put(&text, end, &more);
    }
    for sub in &family[1..] {
        let block = added[sub.start..sub.end].trim();
        match home(&text, sub, Some(n)) {
            Some(home) => {
                text = add_below(text, home, added, std::slice::from_ref(sub));
            }
            None => {
                let found = sections(&text);
                let end = found[subtree(&found, n) - 1].end;
                text = put(&text, end, block);
            }
        }
    }
    text
}

/// `more` put into `text` at `at`, the end of a section.
fn put(text: &str, at: usize, more: &str) -> String {
    let (head, tail) = (text[..at].trim_end(), text[at..].trim());
    // A list goes on as a list.
    let last = head.lines().last().unwrap_or("");
    let list = |l: &str| l.trim_start().starts_with(['-', '*']);
    let gap = if list(last) && list(more) {
        "\n"
    } else {
        "\n\n"
    };
    let after = match tail {
        "" => String::new(),
        tail => format!("\n\n{tail}"),
    };
    format!("{head}{gap}{more}{after}")
}

/// `more` without what `there` says already: all of it, or single points of
/// a plain list.
fn unsaid(there: &str, more: &str) -> String {
    if crate::notes::holds(there, more) {
        return String::new();
    }
    let point = |l: &str| l.starts_with("- ") || l.starts_with("* ");
    if !more.lines().all(point) {
        return more.to_string();
    }
    more.lines()
        .filter(|l| !crate::notes::holds(there, l))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "intro\n\n# Rollout\n\n## Steps\n\n1. build\n\n```sh\n# not a heading\n\
                        ```\n\n### Canary\n\n- one host\n\n## Rollback\n\n- switch back\n";

    #[test]
    fn headings_are_found_and_code_is_not_one() {
        let found = sections(TEXT);
        let titles: Vec<&str> = found.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Rollout", "Steps", "Canary", "Rollback"]);
        assert!(TEXT[found[1].start..found[1].end].contains("# not a heading"));
        assert_eq!(found[3].end, TEXT.len());
        // A longer fence holds a shorter one; `#tag` and `####### x` are text.
        let odd = "````\n```\n# a\n```\n# b\n````\n#tag\n####### x\n## Real ##\n~~~\n## c\n";
        let titles: Vec<String> = sections(odd).into_iter().map(|s| s.title).collect();
        assert_eq!(titles, ["Real"]);
    }

    #[test]
    fn a_text_that_fits_is_shown_whole_and_its_numbers_come_off_again() {
        let shown = numbered(TEXT, 10_000);
        assert_eq!(shown.whole, [0, 1, 2, 3, 4]);
        assert!(shown.text.contains("[4] ## Rollback\n\n- switch back"));
        assert!(!shown.text.contains("not shown"));
        assert_eq!(unnumbered(&shown.text), TEXT.trim_end());
        // Only a number before a heading comes off.
        assert_eq!(
            unnumbered("[1] see below\n- [2] x"),
            "[1] see below\n- [2] x"
        );
    }

    #[test]
    fn a_long_text_keeps_every_heading_and_says_what_is_left_out() {
        let text = format!(
            "{TEXT}\n## Long\n\n{}\n## Last\n\n- the end\n",
            "- x\n".repeat(500)
        );
        let shown = numbered(&text, 400);
        assert_eq!(shown.whole, [0, 1, 2, 3, 4, 6]);
        assert!(
            shown.text.contains("[5] ## Long\n[… not shown: 20"),
            "{}",
            shown.text
        );
        assert!(shown.text.ends_with("[6] ## Last\n\n- the end"));
        // No headings: cut, and it says so.
        let flat = numbered(&"é ".repeat(100), 50);
        assert!(
            flat.text.starts_with("[0] é")
                && flat.whole.is_empty()
                && flat.text.contains("149 more characters not shown")
        );
    }

    #[test]
    fn sections_are_replaced_and_folded_into_one() {
        let one = replace(TEXT, &[4], "## Rollback\n\n- switch back, then check").unwrap();
        assert!(one.ends_with("- one host\n\n## Rollback\n\n- switch back, then check\n"));
        assert!(one.starts_with(&TEXT[..TEXT.find("## Rollback").unwrap()]));
        let folded = replace(TEXT, &[4, 2], "## Steps\n\n1. build, or switch back").unwrap();
        assert_eq!(
            folded,
            "intro\n\n# Rollout\n\n## Steps\n\n1. build, or switch back\n\n### Canary\n\n- one \
             host\n"
        );
        assert_eq!(replace(TEXT, &[5], "x"), None);
        // What stands before the first heading is number 0.
        assert!(
            replace(TEXT, &[0], "x")
                .unwrap()
                .starts_with("x\n\n# Rollout")
        );
        assert_eq!(replace("# T\n\nx", &[0], "y"), None);
        assert_eq!(replace("- a\n- b\n", &[0], "- b").as_deref(), Some("- b\n"));
        assert_eq!(replace(TEXT, &[], "x"), None);
    }

    #[test]
    fn an_addition_never_doubles_a_heading() {
        let out = add(
            TEXT,
            "## rollback\n\n- and tell the team\n\n## Pitfalls\n\n- dns",
        );
        assert!(out.contains("- switch back\n- and tell the team\n\n## Pitfalls\n\n- dns"));
        assert_eq!(sections(&out).len(), 5);
        // Said already: nothing changes.
        assert_eq!(add(TEXT, "## Rollback\n\n- switch back"), TEXT.trim_end());
        // Plain text, and a new section with a subsection named like
        // another's, go to the end as they are.
        assert!(add(TEXT, "a line").ends_with("- switch back\n\na line"));
        let sub = add(TEXT, "## Mail\n\nx\n\n### Canary\n\n- one box");
        assert!(
            sub.ends_with("## Mail\n\nx\n\n### Canary\n\n- one box"),
            "{sub}"
        );
        // A heading there twice already does not come a third time.
        let twice = format!("{TEXT}\n## Steps\n\n- b\n");
        assert!(add(&twice, "## Steps\n\n- c").ends_with("## Steps\n\n- b\n- c"));
        // Only the points that are new.
        assert!(
            add(TEXT, "## Rollback\n\n- switch back\n- tell the team")
                .ends_with("## Rollback\n\n- switch back\n- tell the team")
        );
        // A main section is not put into a small one of that name.
        assert!(add(TEXT, "## Canary\n\n- two").ends_with("- switch back\n\n## Canary\n\n- two"));
    }

    #[test]
    fn subsections_go_with_the_section_they_belong_to() {
        let text = "# T\n\n## Rollback\n\n- switch back\n\n## Other\n\n- o";
        let added = "## Rollback\n\n- tell the team\n\n### Details\n\n- d";
        let once = "# T\n\n## Rollback\n\n- switch back\n- tell the team\n\n### Details\n\n- d\n\n\
                    ## Other\n\n- o";
        assert_eq!(add(text, added), once);
        assert_eq!(add(once, added), once);
        assert!(
            add(once, "## Rollback\n\n### Details\n\n- e")
                .contains("### Details\n\n- d\n- e\n\n## Other")
        );
    }

    #[test]
    fn what_goes_on_with_the_last_section_does_not_stand_alone() {
        let base = "# T\n\n## A\n\n- a\n\n### B\n\n- b";
        assert!(stands_alone(base, "## C\n\n- c"));
        assert!(!stands_alone(base, "- c"));
        assert!(!stands_alone(base, "### C\n\n- c"));
        assert!(stands_alone("# T\n\ntext", "### C"));
        assert!(stands_alone("text", "more"));
        assert_eq!(
            doubled(base, &format!("{base}\n\n## a\n\nx")).as_deref(),
            Some("## a")
        );
        assert_eq!(doubled(base, &format!("{base}\n\n### B\n\n## C")), None);
        assert!(sections("\t# code\n   # real\n").len() == 1);
    }

    #[test]
    fn a_section_others_go_into_stays_where_it_was() {
        let text = "# T\n\n## A\n\na\n\n## B\n\nb\n\n## C\n\nc\n\n## D\n\nd\n";
        assert_eq!(
            replace(text, &[1 + 1, 3 + 1], "## C\n\nc\na").as_deref(),
            Some("# T\n\n## B\n\nb\n\n## C\n\nc\na\n\n## D\n\nd\n")
        );
        // A new heading: where the first of them was.
        assert_eq!(
            replace(text, &[2, 4], "## E\n\ne").as_deref(),
            Some("# T\n\n## E\n\ne\n\n## B\n\nb\n\n## D\n\nd\n")
        );
    }
}
