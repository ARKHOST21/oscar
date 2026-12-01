//! A long line is judged in a time, and with a memory, that grows with
//! its length and no faster.
//!
//! Each line here once kept the gate busy for seconds, minutes or without
//! end, or took gigabytes, at a length an agent can send (a few kilobytes
//! to a hundred): a folder kept once for every parenthesis that was open,
//! a function that never closes read to the end of the line once for each
//! one before it, every `cd` of a line tried from every folder the line
//! had been in, every rest of a text of substitutions that never close
//! read as a text of its own, and each of those again.
//!
//! Under all of that, what judging a line takes is counted in steps of
//! work, and a line that takes more than a line may is dangerous as it
//! stands: no clock is asked, so the same line is judged the same on
//! every machine. What is written takes a small part of that number.
//!
//! What the lines are judged to be is pinned as well: the long line is
//! what its short form is, or it is dangerous as it stands and says why.

use oscar_approval::{MAX_COMMAND_BYTES, PathGuard, Policy, Tier, Verdict};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// No line here may take longer than this in a debug build on a loaded
/// machine (hundredths of a second in a release build on an idle one).
/// Before, the fastest of them took seconds in a release build.
const PER_LINE: Duration = Duration::from_secs(6);

/// Counts what is allocated, to see what judging a line takes.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(live, Ordering::Relaxed);
        // SAFETY: the caller's contract is the system allocator's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: `ptr` came from `alloc` above with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// One test at a time: the times and the memory are measured.
fn alone() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A guard that knows the workspace, as the one of a running Oscar does:
/// a folder that is not written from the root is one under it.
fn policy() -> Policy {
    Policy::default()
        .with_guard(PathGuard::for_home("/home/yuri").with_workspace("/home/yuri/project"))
}

/// The verdict for `command`, and how long judging it took: the shortest
/// of up to three runs, as a loaded machine makes one run slow, not all
/// three. One run when that is within [`PER_LINE`].
fn timed(policy: &Policy, command: &str) -> (Verdict, Duration) {
    timed_within(policy, command, PER_LINE)
}

/// [`timed`], with one run when that is within `bound`.
fn timed_within(policy: &Policy, command: &str, bound: Duration) -> (Verdict, Duration) {
    let mut best = Duration::MAX;
    let mut runs = 0;
    loop {
        let start = Instant::now();
        let got = policy.evaluate(command);
        best = best.min(start.elapsed());
        runs += 1;
        if best <= bound || runs == 3 {
            return (got, best);
        }
    }
}

fn shown(command: &str) -> String {
    command.chars().take(48).collect()
}

/// Judge each of `lines`; what is wrong with any of them: the tier, or
/// the time.
#[track_caller]
fn judged_in_time(lines: &[(String, Tier)]) {
    let policy = policy();
    let mut wrong = Vec::new();
    for (line, tier) in lines {
        let (got, took) = timed(&policy, line);
        // Shown with `--nocapture`: what each line takes on this machine.
        println!("{took:>12.3?}  {:>7} bytes  {:?}…", line.len(), shown(line));
        if got.tier != *tier {
            wrong.push(format!(
                "{:?}… ({} bytes): {:?} ({}), expected {tier:?}",
                shown(line),
                line.len(),
                got.tier,
                got.reason.chars().take(160).collect::<String>()
            ));
        }
        if took > PER_LINE {
            wrong.push(format!(
                "{:?}… ({} bytes): judged in {took:?}, more than {PER_LINE:?}",
                shown(line),
                line.len()
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

fn repeated(count: usize, between: &str, unit: impl Fn(usize) -> String) -> String {
    (0..count).map(unit).collect::<Vec<_>>().join(between)
}

/// The folder a line has moved to is kept once, however many parentheses
/// open behind it: a hundred kilobytes of `echo ((((…` behind a `cd` to a
/// long path took two gigabytes, a copy of the path for each parenthesis.
#[test]
fn a_folder_is_kept_once_however_many_parentheses_are_open() {
    let _alone = alone();
    let folder = "A".repeat(50_000);
    let line = format!(
        "cd /{folder}; {}",
        repeated(700, "", |_| format!("echo {}; ", "(".repeat(64)))
    );
    assert!(line.len() < 110_000, "{}", line.len());
    let policy = policy();
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let (got, took) = timed(&policy, &line);
    let taken = PEAK.load(Ordering::Relaxed).saturating_sub(before);
    assert_eq!(
        got.tier,
        Tier::Ask,
        "{}",
        got.reason.chars().take(200).collect::<String>()
    );
    assert!(took <= PER_LINE, "judged in {took:?}");
    // A few times the line, for the readings of it. It was 2 GB.
    assert!(
        taken < 64 << 20,
        "judging {} bytes took {} MB",
        line.len(),
        taken >> 20
    );
    // The same with a folder that is followed, and with subshells that
    // open in thousands: nothing is kept for one that never moves.
    let nested = format!(
        "cd /srv/app; {} ls {}",
        "(".repeat(20_000),
        ")".repeat(20_000)
    );
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let (_, took) = timed(&policy, &nested);
    let taken = PEAK.load(Ordering::Relaxed).saturating_sub(before);
    assert!(took <= PER_LINE, "judged in {took:?}");
    assert!(taken < 64 << 20, "{} MB", taken >> 20);
}

/// Where a line stands is followed through any number of commands, each
/// in the time it takes to read it.
#[test]
fn where_a_line_stands_is_followed_in_one_pass() {
    let _alone = alone();
    judged_in_time(&[
        // A delete in each of two thousand folders of the home: each is
        // that folder's, none the home's.
        (
            repeated(2000, "; ", |i| format!("cd ~/d{i} && rm -rf *")),
            Tier::Confirm,
        ),
        // Subshells and branches, opened and closed.
        (
            repeated(1500, "; ", |i| format!("(cd /tmp/a{} && ls)", i % 50)),
            Tier::Ask,
        ),
        (
            repeated(1500, "; ", |i| {
                format!("if true; then cd /tmp/x{}; fi", i % 50)
            }),
            Tier::Ask,
        ),
        (
            repeated(1500, "; ", |i| {
                format!("{{ cd /tmp/x{}; ls; }} | cat", i % 50)
            }),
            Tier::Ask,
        ),
        // Five thousand of them open, with a `cd` in each.
        (
            repeated(5000, "", |i| format!("(cd /tmp/a{}; ", i % 50)),
            Tier::Ask,
        ),
        // And at the end of it all the line still stands in the home.
        (
            format!(
                "cd ~; {}; rm -rf *",
                repeated(1500, "; ", |i| format!("(cd /tmp/a{} && ls)", i % 50))
            ),
            Tier::Deny,
        ),
    ]);
}

/// A function that never closes takes the rest of the line. Four
/// thousand of them took the line four thousand times over.
#[test]
fn functions_that_never_close_are_read_once() {
    let _alone = alone();
    judged_in_time(&[
        (repeated(4000, "", |i| format!("f{i}(){{ :; ")), Tier::Ask),
        (
            repeated(3000, "", |i| format!("function f{i} {{ echo; ")),
            Tier::Ask,
        ),
        (
            format!(
                "bash <<'EOF'\n{}EOF",
                repeated(3000, "", |i| format!("f{i}(){{ :;\n"))
            ),
            Tier::Ask,
        ),
        // With a `cd` and a delete behind them all.
        (
            format!(
                "{}cd /tmp/x; rm -rf *",
                repeated(3000, "", |i| format!("f{i}(){{ :; "))
            ),
            Tier::Confirm,
        ),
        // Functions that run what they are given, each called once.
        (
            repeated(1000, "; ", |i| format!("f{i}() {{ \"$@\"; }}; f{i} ls")),
            Tier::Ask,
        ),
    ]);
}

/// Every folder a command may stand in is one a name in it may be read
/// from. A `cd` that may have failed leaves the line in two folders, and
/// a row of those in twice as many each time: eighteen of them were a
/// quarter of a million folders and half a minute, twenty-five never
/// ended. Now a line is followed from command to command: folders no key
/// file lies under are followed as one where there are many, and a line
/// that goes into a folder and comes back stands in few. A command with
/// more folders than are followed is dangerous as it stands.
#[test]
fn the_folders_a_command_moves_to_are_followed_up_to_a_number() {
    let _alone = alone();
    let chain = |count: usize| {
        format!(
            "cd /w; {}; cat notes.txt",
            repeated(count, "; ", |i| format!("cd a{i}"))
        )
    };
    // A row of them, into folders no key file lies under, is what a
    // short one is, however long.
    for count in [1, 4, 8, 18, 40, 400] {
        let (got, took) = timed(&policy(), &chain(count));
        assert_eq!(got.tier, Tier::Ask, "{count}: {}", got.reason);
        assert!(took <= PER_LINE, "{count}: judged in {took:?}");
    }
    // Folders whose names the shell works out may be any, and each is
    // followed by itself: a few of them, and the command is what it was.
    let worked_out = |count: usize| {
        format!(
            "cd /w; {}; cat notes.txt",
            repeated(count, "; ", |i| format!("cd a{i}*"))
        )
    };
    for count in [1, 4, 8] {
        let got = policy().evaluate(&worked_out(count));
        assert_eq!(got.tier, Tier::Ask, "{count}: {}", got.reason);
    }
    // More than are followed: a person decides, and is told why.
    for count in [18, 40, 400] {
        let (got, took) = timed(&policy(), &worked_out(count));
        assert_eq!(got.tier, Tier::Confirm, "{count}: {}", got.reason);
        assert!(
            got.reason
                .contains("changes folder more often than this policy follows"),
            "{count}: {}",
            got.reason
        );
        assert!(!got.session, "{count}");
        assert!(took <= PER_LINE, "{count}: judged in {took:?}");
    }
    // A key file is found in whichever of them it lies, behind a few
    // folders and behind many.
    for count in [8, 40, 400] {
        let hidden = format!(
            "{}; cd ~/.ssh; cat id_ed25519",
            repeated(count, "; ", |i| format!("cd b{i}"))
        );
        let got = policy().evaluate(&hidden);
        assert_eq!(got.tier, Tier::Confirm, "{count}: {}", got.reason);
        assert!(
            got.reason.contains("an SSH private key"),
            "{count}: {}",
            got.reason
        );
    }
    for count in [6, 40, 400] {
        let hidden = format!(
            "{}; cd ~/.ssh; cat ../.aws/credentials",
            repeated(count, "; ", |i| format!("cd c{i}"))
        );
        let got = policy().evaluate(&hidden);
        assert_eq!(got.tier, Tier::Confirm, "{count}: {}", got.reason);
        assert!(
            got.reason.contains("cloud credentials"),
            "{count}: {}",
            got.reason
        );
    }
    // One that a name leads to out of the folders that are followed as
    // one: the folder above the workspace is the home.
    let hidden = format!(
        "{}; cat ../.ssh/id_ed25519",
        repeated(40, "; ", |i| format!("cd d{i}"))
    );
    let got = policy().evaluate(&hidden);
    assert_eq!(got.tier, Tier::Confirm, "{}", got.reason);
    assert!(got.reason.contains("an SSH private key"), "{}", got.reason);
    judged_in_time(&[
        // The same folder, written a thousand ways or visited a thousand
        // times, is one folder.
        (
            repeated(2000, "\n", |i| format!("cd /tmp/d{} && ls -la", i % 7)),
            Tier::Ask,
        ),
        (
            repeated(1000, "; ", |i| {
                format!("cd /srv/app/./x/../y{} && cat notes.txt", i % 5)
            }),
            Tier::Ask,
        ),
        // A thousand folders, each written from the root, and a name
        // read in each.
        (
            repeated(1000, "\n", |i| format!("cd /tmp/d{i} && cat notes{i}.txt")),
            Tier::Ask,
        ),
        // Into a folder and back, twenty times and three thousand: each
        // `cd build` may have been made from the folder the one before
        // it led to, had `make` failed there.
        (
            repeated(20, "; ", |_| "cd build && make && cd ..".to_string()),
            Tier::Ask,
        ),
        (
            repeated(3000, "; ", |_| "cd build && make && cd ..".to_string()),
            Tier::Ask,
        ),
        // The same in one row of `&&`: the line stands in the folder,
        // and then where it stood.
        (
            repeated(3000, " && ", |_| "cd build && make && cd ..".to_string()),
            Tier::Ask,
        ),
        // Each in a shell of its own, which leaves the line where it
        // stood.
        (
            repeated(3000, " && ", |i| format!("(cd svc{} && make)", i % 300)),
            Tier::Ask,
        ),
        // Four thousand folders, and two thousand a shell of its own
        // each goes to: more than are followed.
        (
            repeated(4000, "\n", |i| format!("cd /tmp/d{i} && ls -la")),
            Tier::Confirm,
        ),
        (
            repeated(2000, " && ", |i| format!("(cd svc{i} && make)")),
            Tier::Confirm,
        ),
    ]);
}

/// A text of substitutions that never close has every rest of itself as a
/// text inside it. Fifteen hundred bytes of `$((1<<` kept the gate busy
/// for longer than anyone waited.
#[test]
fn substitutions_that_never_close_are_not_read_once_for_every_rest() {
    let _alone = alone();
    judged_in_time(&[
        ("$((1<<".repeat(250), Tier::Confirm),
        ("$((1<<".repeat(1000), Tier::Confirm),
        ("${x:-".repeat(8000), Tier::Ask),
        ("`".repeat(4001), Tier::Ask),
        ("(".repeat(30_000), Tier::Ask),
        (")".repeat(15_000), Tier::Ask),
        // Each line is the first of a here-document in the one before.
        ("<<EOF\n".repeat(2000), Tier::Confirm),
        // One command of thousands of words of one kind.
        ("case x in a) ".repeat(4000), Tier::Confirm),
        ("x() ".repeat(6000), Tier::Confirm),
        ("rm ".repeat(15_000), Tier::Ask),
        ("(rm ".repeat(10_000), Tier::Ask),
    ]);
    let got = Policy::default().evaluate(&"$((1<<".repeat(250));
    assert!(
        got.reason.contains("nested deeper than this policy reads"),
        "{}",
        got.reason.chars().take(200).collect::<String>()
    );
    // Substitutions that never close, one in the other, are what they
    // were: read as deep as is read, and dangerous beyond.
    for line in ["$(".repeat(200), "echo \"$(".repeat(100)] {
        let got = Policy::default().evaluate(&line);
        assert_eq!(got.tier, Tier::Confirm, "{}", shown(&line));
    }
    // A few of them are read to the end, as they were.
    let got = Policy::default().evaluate("echo $(( 1 << 4 ))");
    assert_eq!(got.tier, Tier::Ask, "{}", got.reason);
    let got = Policy::default().evaluate("echo $(rm -rf /");
    assert_eq!(got.tier, Tier::Deny, "{}", got.reason);
    let got = Policy::default().evaluate("x=$((1<<$((1<<$(rm -rf /");
    assert_eq!(got.tier, Tier::Deny, "{}", got.reason);
}

/// What is noted of each command of a line is looked up, not looked for
/// among all that is noted: a line of thousands of commands of one kind.
#[test]
fn a_line_of_thousands_of_commands_is_read_once() {
    let _alone = alone();
    judged_in_time(&[
        (
            repeated(4000, "; ", |i| format!("echo line {i}")),
            Tier::Allow,
        ),
        (
            repeated(4000, "; ", |i| format!("export A{i}=1")),
            Tier::Ask,
        ),
        (repeated(4000, "; ", |i| format!("a{i}=b{i}")), Tier::Ask),
        (
            repeated(1500, "; ", |i| format!("echo $((1+{i}))")),
            Tier::Ask,
        ),
        (
            repeated(1500, "; ", |i| format!("echo $(date +%s{i})")),
            Tier::Ask,
        ),
        (repeated(4000, "; ", |i| format!("l\\s {i}")), Tier::Ask),
        (
            repeated(1500, "; ", |i| {
                format!("git commit -m \"$(cat <<'EOF'\nmsg {i}\nEOF\n)\"")
            }),
            Tier::Ask,
        ),
        (
            repeated(1500, "\n", |i| {
                format!("ssh h{i} <<'EOF'\ncd /srv/{i}\nls\nEOF")
            }),
            Tier::Confirm,
        ),
        (
            repeated(2000, "; ", |i| format!("alias a{i}='ls -l'")) + "; eval \"$(pyenv init -)\"",
            Tier::Ask,
        ),
        (
            repeated(2000, "; ", |i| format!("cat \"${{D:-.}}/f{i}\"")),
            Tier::Allow,
        ),
    ]);
}

/// A line four times as long takes about four times as long, and never
/// twelve.
#[test]
fn a_longer_line_takes_longer_by_its_length() {
    let _alone = alone();
    type Shape = (&'static str, fn(usize) -> String);
    let shapes: [Shape; 6] = [
        ("cd and delete", |n| {
            repeated(n, "; ", |i| format!("cd ~/d{} && rm -rf *", i % 500))
        }),
        ("unclosed functions", |n| {
            repeated(n, "", |i| format!("f{i}(){{ :; "))
        }),
        ("subshells", |n| {
            repeated(n, "; ", |i| format!("(cd /tmp/a{} && ls)", i % 50))
        }),
        ("assignments", |n| {
            repeated(n, "; ", |i| format!("a{i}=b{i}"))
        }),
        ("substitutions", |n| {
            repeated(n, "; ", |i| format!("echo $(date +%s{i})"))
        }),
        ("heredocs", |n| {
            repeated(n, "\n", |i| {
                format!("cat > f{i}.txt <<'EOF'\nline {i}\nEOF")
            })
        }),
    ];
    let mut wrong = Vec::new();
    for (name, shape) in shapes {
        let policy = policy();
        let best = |line: &str| {
            (0..3)
                .map(|_| {
                    let start = Instant::now();
                    policy.evaluate(line);
                    start.elapsed()
                })
                .min()
                .unwrap_or_default()
        };
        let (one, four) = (best(&shape(750)), best(&shape(3000)));
        if four > one * 12 + Duration::from_millis(250) {
            wrong.push(format!(
                "{name}: 750 in {one:?}, 3000 in {four:?}: more than its length accounts for"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A command longer than the policy reads is dangerous as it stands, and
/// says so; one of a length that is written (a file of a few hundred
/// kilobytes in a here-document) is read to its end, as it was.
#[test]
fn a_command_longer_than_is_read_is_for_a_person() {
    let _alone = alone();
    let long = format!("echo {}", "a".repeat(MAX_COMMAND_BYTES));
    let start = Instant::now();
    let got = Policy::default().evaluate(&long);
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(got.tier, Tier::Confirm);
    assert!(!got.session);
    assert!(
        got.reason
            .contains("too long to judge, so a person decides"),
        "{}",
        got.reason
    );
    // Through the gate, as a tool call comes.
    let gate = oscar_approval::gate("bash", &serde_json::json!({"command": long}), true);
    match gate {
        oscar_approval::Gate::Ask(prompt) => {
            assert!(prompt.dangerous);
            assert!(
                prompt.phrase.contains("too long to judge"),
                "{}",
                prompt.phrase
            );
        }
        other => panic!("{other:?}"),
    }
    // What is written: a file of 300 kB, and a line of 100 kB.
    let body = repeated(6000, "\n", |i| {
        format!("line {i} of a file that is written, with 'a quote")
    });
    let file = format!("cat > notes.txt <<'EOF'\n{body}\nEOF");
    assert!(file.len() > 300_000);
    let (got, took) = timed(&Policy::default(), &file);
    assert_eq!(got.tier, Tier::Ask, "{}", got.reason);
    assert!(took <= PER_LINE, "{took:?}");
    let got = Policy::default().evaluate(&format!("echo {}", "a".repeat(100_000)));
    assert_eq!(got.tier, Tier::Allow, "{}", got.reason);
}

/// What a line is told that takes more work to judge than a line may.
const TOO_MUCH: &str = "the command takes more work to read than this policy does: too much to \
     judge, so a person decides";

/// No megabyte here may take longer than this in a debug build on a
/// loaded machine (two seconds on an idle one, and half a second to a
/// second in a release build).
const PER_MEGABYTE: Duration = Duration::from_secs(15);

/// A guard whose workspace is the home folder: every name a line reads
/// there is held against the stores of that home.
fn at_home() -> Policy {
    Policy::default().with_guard(PathGuard::for_home("/home/yuri").with_workspace("/home/yuri"))
}

/// The lines a review found slow, each about `bytes` long, and whether it
/// was found with the home folder as the workspace. The first took a time
/// that grew with the square of its length (seven seconds for 25 kB in a
/// release build, more than forty-five for a hundred); the others took
/// ten to thirty-four seconds for a hundred kilobytes.
fn slow_shapes(bytes: usize) -> Vec<(String, bool)> {
    let of = |unit: &str| unit.repeat(bytes / unit.len());
    vec![
        (of("case x in a) <({1..9}"), false),
        (format!("cat {}", of("cd a; echo $(cd a; cd a && ")), true),
        (of("{1..9}> echo $(cd a; "), true),
        (of("$(<  @ "), false),
        (of("do $(  "), false),
        (format!("kubectl describe p*******{}", of("$(")), true),
    ]
}

/// Each of [`slow_shapes`] at `bytes`: dangerous as it stands, because
/// judging it takes more work than a line may, and told so within
/// `bound`.
#[track_caller]
fn slow_shapes_are_for_a_person(bytes: usize, bound: Duration) {
    let mut wrong = Vec::new();
    for (line, home) in slow_shapes(bytes) {
        let policy = if home { at_home() } else { policy() };
        let (got, took) = timed_within(&policy, &line, bound);
        println!(
            "{took:>12.3?}  {:>7} bytes  {:?}…",
            line.len(),
            shown(&line)
        );
        if got.tier != Tier::Confirm || got.reason != TOO_MUCH || got.session {
            wrong.push(format!(
                "{:?}… ({} bytes): {:?} ({}), expected to be dangerous for the work it takes",
                shown(&line),
                line.len(),
                got.tier,
                got.reason.chars().take(160).collect::<String>()
            ));
        }
        if took > bound {
            wrong.push(format!(
                "{:?}… ({} bytes): judged in {took:?}, more than {bound:?}",
                shown(&line),
                line.len()
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// The lines a review found slow are judged in the time any line is, at
/// the lengths they were found at: what they take is counted in steps of
/// work, and a line that takes more than a line may is not read to its
/// end.
#[test]
fn the_lines_a_review_found_slow_are_judged_in_time() {
    let _alone = alone();
    slow_shapes_are_for_a_person(25_000, PER_LINE);
    slow_shapes_are_for_a_person(100_000, PER_LINE);
}

/// And a megabyte of each in the time a megabyte may take.
#[test]
fn a_megabyte_of_a_slow_line_is_judged_in_time() {
    let _alone = alone();
    slow_shapes_are_for_a_person(1_000_000, PER_MEGABYTE);
}

/// `case x in a) <({1..9}` over and over took four times as long for
/// twice the length: each substitution with `case` in it was read once
/// more up to the end of its line. Twice the length now takes about
/// twice as long, and never four times.
#[test]
fn twice_the_case_line_takes_about_twice_as_long() {
    let _alone = alone();
    let policy = policy();
    let best = |line: &str| {
        (0..3)
            .map(|_| {
                let start = Instant::now();
                policy.evaluate(line);
                start.elapsed()
            })
            .min()
            .unwrap_or_default()
    };
    let line = |bytes: usize| "case x in a) <({1..9}".repeat(bytes / 21);
    let times: Vec<Duration> = [12_500, 25_000, 50_000, 100_000, 200_000]
        .into_iter()
        .map(|bytes| best(&line(bytes)))
        .collect();
    println!("{times:?}");
    for pair in times.windows(2) {
        assert!(
            pair[1] <= pair[0] * 3 + Duration::from_millis(250),
            "twice the length took {:?} after {:?}: {times:?}",
            pair[1],
            pair[0]
        );
    }
    assert!(times.iter().all(|took| *took <= PER_LINE), "{times:?}");
}

/// What a line takes is counted, not timed: the same line is judged the
/// same every time, on a busy machine as on an idle one, by a policy made
/// anew and on another thread. Also for lines near the number of steps a
/// line may take, where a clock would say one thing now and another
/// later.
#[test]
fn the_work_a_line_takes_is_counted_not_timed() {
    let _alone = alone();
    let unit = "cd a; echo $(cd a; cd a && ";
    let mut lines: Vec<String> = (1..=4).map(|n| unit.repeat(n * 48)).collect();
    lines.extend(slow_shapes(4000).into_iter().take(2).map(|(line, _)| line));
    lines.push("git status && echo done".to_string());
    lines.push(format!(
        "cat ~/.oscar/credentials.env; {}",
        unit.repeat(400)
    ));
    let mut answered = 0;
    for line in &lines {
        let first = at_home().evaluate(line);
        answered += usize::from(first.reason == TOO_MUCH);
        // Others keep the machine busy meanwhile.
        let busy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let spinning: Vec<_> = (0..4)
            .map(|_| {
                let busy = busy.clone();
                std::thread::spawn(move || {
                    while busy.load(Ordering::Relaxed) {
                        std::hint::spin_loop();
                    }
                })
            })
            .collect();
        let again = at_home().evaluate(line);
        let elsewhere = {
            let line = line.clone();
            std::thread::spawn(move || at_home().evaluate(&line))
                .join()
                .expect("judged on another thread")
        };
        busy.store(false, Ordering::Relaxed);
        for spinning in spinning {
            spinning.join().expect("spun");
        }
        for other in [again, elsewhere] {
            assert_eq!(
                (first.tier, &first.reason, first.session),
                (other.tier, &other.reason, other.session),
                "{}",
                shown(line)
            );
        }
    }
    // Some of these take more work than a line may, and some do not.
    assert!(
        (2..=lines.len() - 2).contains(&answered),
        "{answered} of {}",
        lines.len()
    );
}

/// What a person or an agent writes takes a small part of the work a
/// line may take: each of these is judged as it always was, and so is
/// one ten times as long.
#[test]
fn what_is_written_takes_a_small_part_of_the_work_a_line_may_take() {
    let _alone = alone();
    let script = |lines: usize| {
        repeated(lines / 8, "\n", |i| {
            format!(
                "set -euo pipefail\n\
                 name{i}=$(basename \"$PWD\")\n\
                 mkdir -p build/out{i} && cp src/file{i}.rs build/out{i}/ || exit 1\n\
                 if [ -f \"build/out{i}/file{i}.rs\" ]; then echo \"copied $name{i}\"; fi\n\
                 for f in src/*.rs; do wc -l \"$f\" | sort -n | tail -1; done\n\
                 grep -rn 'TODO {i}' src/ | head -5 > todo{i}.txt\n\
                 git add todo{i}.txt && git commit -m \"note the TODOs of {i}\"\n\
                 echo \"step {i} done at $(date +%s)\""
            )
        })
    };
    let heredoc = |bytes: usize| {
        let body = repeated(bytes / 50, "\n", |i| {
            format!("line {i:>6} of a file, with 'a quote and $(no command)")
        });
        format!("cat > notes.txt <<'EOF'\n{body}\nEOF")
    };
    let message = |bytes: usize| {
        let body = repeated(bytes / 50, "\n", |i| {
            format!("- fix number {i:>6} in the parser (again), see #{i}")
        });
        format!("git commit -m '{body}'")
    };
    let subshells = |count: usize| repeated(count, " && ", |i| format!("(cd svc{i} && make)"));
    let lines = [
        (script(200), Tier::Ask),
        (heredoc(50_000), Tier::Ask),
        (message(100_000), Tier::Ask),
        (subshells(400), Tier::Ask),
        // Ten times each: still far from what a line may take.
        (script(2000), Tier::Ask),
        (heredoc(500_000), Tier::Ask),
        (message(1_000_000), Tier::Ask),
        // More folders than are followed, as it was: no more work than
        // may be.
        (subshells(4000), Tier::Confirm),
    ];
    let policy = policy();
    for (line, tier) in &lines {
        let (got, took) = timed_within(&policy, line, PER_MEGABYTE);
        println!("{took:>12.3?}  {:>7} bytes  {:?}…", line.len(), shown(line));
        assert_eq!(got.tier, *tier, "{}: {}", shown(line), got.reason);
        assert!(
            !got.reason.contains("more work to read"),
            "{}: {}",
            shown(line),
            got.reason
        );
        assert!(took <= PER_MEGABYTE, "{}: {took:?}", shown(line));
    }
    let got = policy.evaluate(&subshells(4000));
    assert!(
        got.reason.contains("changes folder more often"),
        "{}",
        got.reason
    );
}

/// A line that takes more work than a line may is dangerous, never for a
/// session, and says why, through the gate as well. It is never given
/// Oscar's own keys: a line that names one is refused, whatever stands
/// around the name and however much work that takes. Nothing else is
/// refused for the work alone.
#[test]
fn a_line_that_takes_too_much_work_is_never_given_oscars_own_keys() {
    let _alone = alone();
    let tails: Vec<String> = slow_shapes(25_000)
        .into_iter()
        .map(|(line, _)| line)
        .collect();
    // In a project and in the home folder, around three of the lines.
    for (policy, tail) in [
        (policy(), &tails[0]),
        (at_home(), &tails[1]),
        (policy(), &tails[3]),
    ] {
        {
            // Named in front of it, behind it, and in its middle.
            let half = tail.len() / 2;
            let named = [
                format!("cat ~/.oscar/credentials.env; {tail}"),
                format!("{tail}; cat ~/.oscar/credentials.env"),
                format!(
                    "{} cat ~/.oscar/credentials.env {}",
                    &tail[..half],
                    &tail[half..]
                ),
                format!("cat /home/yuri/.oscar/auth/openai.json; {tail}"),
                format!("cat \"$HOME/.oscar/credentials.env\"; {tail}"),
                format!("cat ~/.osc*/cred*; {tail}"),
                format!("echo KEY=1 >> ~/.oscar/credentials.env; {tail}"),
                format!("grep -r KEY ~/.oscar; {tail}"),
            ];
            for line in &named {
                let (got, took) = timed(&policy, line);
                assert_eq!(got.tier, Tier::Deny, "{}: {}", shown(line), got.reason);
                assert!(
                    got.reason.contains("Oscar's own data is out of reach"),
                    "{}: {}",
                    shown(line),
                    got.reason
                );
                assert!(took <= PER_LINE, "{}: {took:?}", shown(line));
            }
            // Other keys, and no keys: a person decides, as for the line
            // alone.
            let others = [
                format!("cat ~/.ssh/id_rsa; {tail}"),
                format!("ls ~; {tail}"),
                format!("echo oscar credentials.env; {tail}"),
            ];
            for line in &others {
                let (got, took) = timed(&policy, line);
                assert_eq!(got.tier, Tier::Confirm, "{}: {}", shown(line), got.reason);
                assert_eq!(got.reason, TOO_MUCH, "{}", shown(line));
                assert!(!got.session, "{}", shown(line));
                assert!(took <= PER_LINE, "{}: {took:?}", shown(line));
            }
        }
    }
    // A name in the folder the line starts in is looked up there: one of
    // Oscar's own where that is the home folder, as it is for the line
    // read to its end, and the project's own file in a project.
    let short = "cat .oscar/credentials.env";
    let line = format!("{short}; {}", tails[1]);
    assert_eq!(at_home().evaluate(short).tier, Tier::Deny);
    assert_eq!(at_home().evaluate(&line).tier, Tier::Deny);
    assert_eq!(policy().evaluate(short).tier, Tier::Allow);
    let got = policy().evaluate(&line);
    assert_eq!(got.tier, Tier::Confirm, "{}", got.reason);
    assert_eq!(got.reason, TOO_MUCH);
    // A megabyte around the name.
    let long = format!(
        "cat ~/.oscar/credentials.env; {}",
        "cd a; echo $(cd a; cd a && ".repeat(37_000)
    );
    let (got, took) = timed_within(&at_home(), &long, PER_MEGABYTE);
    assert_eq!(got.tier, Tier::Deny, "{}", got.reason);
    assert!(took <= PER_MEGABYTE, "{took:?}");
    // The key is refused where the line is read to its end, as it was.
    let got = policy().evaluate("cat ~/.oscar/credentials.env; echo done");
    assert_eq!(got.tier, Tier::Deny, "{}", got.reason);
    // Through the gate, as a tool call comes.
    let gate = oscar_approval::gate("bash", &serde_json::json!({"command": tails[0]}), true);
    match gate {
        oscar_approval::Gate::Ask(prompt) => {
            assert!(prompt.dangerous);
            assert!(
                prompt.phrase.contains("too much to judge"),
                "{}",
                prompt.phrase
            );
        }
        other => panic!("{other:?}"),
    }
}

/// What the words of such a line spell out as they stand is refused as it
/// is alone: `rm -rf /` and a write into `~/.ssh` in front of a text that
/// takes more work than a line may were refused before, when that text
/// was read for minutes, and still are. Nothing is refused that the line
/// does not say: the same words given to `echo` are for a person.
#[test]
fn a_line_that_takes_too_much_work_is_refused_where_its_words_say_so() {
    let _alone = alone();
    let shapes = slow_shapes(25_000);
    let tails = [
        (policy(), shapes[0].0.clone()),
        (at_home(), shapes[1].0.clone()),
        (policy(), format!("echo {}", "$((1<<".repeat(3000))),
    ];
    for (policy, tail) in &tails {
        for line in [
            format!("rm -rf /; {tail}"),
            format!("echo x > ~/.ssh/authorized_keys; {tail}"),
            format!("sudo rm -rf --no-preserve-root /; {tail}"),
        ] {
            let (got, took) = timed(policy, &line);
            assert_eq!(got.tier, Tier::Deny, "{}: {}", shown(&line), got.reason);
            assert!(took <= PER_LINE, "{}: {took:?}", shown(&line));
        }
        // Behind it too, where the line is read as far as that.
        let line = format!("{tail}; rm -rf /");
        let (got, took) = timed(policy, &line);
        assert!(
            got.tier >= Tier::Confirm,
            "{}: {}",
            shown(&line),
            got.reason
        );
        assert!(took <= PER_LINE, "{}: {took:?}", shown(&line));
        for line in [
            format!("echo rm -rf /; {tail}"),
            format!("git status; {tail}"),
        ] {
            let (got, took) = timed(policy, &line);
            assert_eq!(got.tier, Tier::Confirm, "{}: {}", shown(&line), got.reason);
            assert_eq!(got.reason, TOO_MUCH, "{}", shown(&line));
            assert!(took <= PER_LINE, "{}: {took:?}", shown(&line));
        }
    }
    // In front of a megabyte, with the home folder as the workspace.
    let long = format!("rm -rf /; {}", slow_shapes(1_000_000)[1].0);
    let (got, took) = timed_within(&at_home(), &long, PER_MEGABYTE);
    assert_eq!(got.tier, Tier::Deny, "{}", got.reason);
    assert!(took <= PER_MEGABYTE, "{took:?}");
}
