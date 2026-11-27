use oscar_skills::{Library, Severity, Skill, lint, parse, render, split_frontmatter};
use std::path::Path;

fn sample(desc: &str) -> Skill {
    Skill {
        name: "arxiv-search".into(),
        description: desc.into(),
        version: "0.1.0".into(),
        author: "Oscar".into(),
        platforms: vec![],
        origin: oscar_skills::Origin::Agent,
        agent_managed: true,
        pinned: false,
        body: "# arXiv\n\n## When to Use\n\n- find a paper\n".into(),
        path: "SKILL.md".into(),
    }
}

fn fails(skill: &Skill) -> bool {
    lint(skill).iter().any(|l| l.severity == Severity::Fail)
}

#[test]
fn frontmatter_split_requires_delimiters() {
    assert!(split_frontmatter("no frontmatter").is_err());
    assert!(split_frontmatter("---\nname: x\n").is_err(), "unterminated");
    let (front, body) = split_frontmatter("---\nname: x\n---\n# Body\n").unwrap();
    assert!(front.contains("name: x"));
    assert_eq!(body, "# Body\n");
}

#[test]
fn round_trips_through_render_and_parse() {
    let skill = sample("Search arXiv papers by keyword.");
    let text = render(&skill);
    let parsed = parse(&text, Path::new("SKILL.md"), oscar_skills::Origin::Agent).unwrap();
    assert_eq!(parsed.name, "arxiv-search");
    assert_eq!(parsed.description, "Search arXiv papers by keyword.");
    assert!(parsed.agent_managed);
    assert_eq!(parsed.origin, oscar_skills::Origin::Agent);
}

#[test]
fn description_limit_is_enforced_at_60_chars() {
    let ok = sample("Search arXiv papers by keyword.");
    assert!(!fails(&ok));

    let too_long =
        sample("Search arXiv for academic papers using keywords, authors and categories.");
    assert!(too_long.description.chars().count() > 60);
    let issues = lint(&too_long);
    assert!(
        issues
            .iter()
            .any(|l| l.field == "description" && l.severity == Severity::Fail),
        "{issues:?}"
    );
}

#[test]
fn a_description_only_off_in_form_is_fitted_to_pass_the_lint() {
    use oscar_skills::{DESCRIPTION_MAX, fit_description};
    // Already right: unchanged.
    assert_eq!(
        fit_description("Search arXiv papers by keyword."),
        "Search arXiv papers by keyword."
    );
    // No full stop, other punctuation, lines and runs of spaces.
    assert_eq!(
        fit_description("Search arXiv papers"),
        "Search arXiv papers."
    );
    assert_eq!(fit_description("Why is it slow?"), "Why is it slow.");
    assert_eq!(
        fit_description("  Two\nlines,   here; "),
        "Two lines, here."
    );
    // Too long: cut after a whole word, never on "and", with the stop.
    let long = "Search arXiv for academic papers using keywords, authors and categories.";
    let fitted = fit_description(long);
    assert_eq!(
        fitted,
        "Search arXiv for academic papers using keywords, authors."
    );
    assert!(fitted.chars().count() <= DESCRIPTION_MAX);
    assert!(!fails(&sample(&fitted)), "{fitted}");
    let dangling = "Flush stale PHP session files when gc is off and the save_path is custom.";
    assert_eq!(
        fit_description(dangling),
        "Flush stale PHP session files when gc is off."
    );
    // A word that ends right at the limit is kept whole.
    let exact = format!("{} tail words here.", "x".repeat(DESCRIPTION_MAX - 1));
    assert_eq!(
        fit_description(&exact),
        format!("{}.", "x".repeat(DESCRIPTION_MAX - 1))
    );
    // One word longer than the room is cut, still with its stop.
    let word = "y".repeat(90);
    let cut = fit_description(&word);
    assert_eq!(cut.chars().count(), DESCRIPTION_MAX);
    assert!(cut.ends_with('.'));
    // Multi-byte text is cut on characters.
    let armenian = "Բարև ".repeat(20);
    let fitted = fit_description(&armenian);
    assert!(fitted.chars().count() <= DESCRIPTION_MAX && fitted.ends_with("Բարև."));
    // Nothing to fit stays nothing (the lint says it is required).
    assert_eq!(fit_description("  . "), "");
    assert_eq!(fit_description(""), "");
}

#[test]
fn lint_rejects_marketing_names_and_bad_authors() {
    let marketing = sample("A powerful way to find papers.");
    assert!(fails(&marketing));

    let mut no_end = sample("Search papers");
    no_end.description = "Search papers".into();
    assert!(fails(&no_end));

    let mut author = sample("Search arXiv papers by keyword.");
    author.author = "yuri".into();
    assert!(fails(&author), "environment-derived author must fail");

    let mut name = sample("Search arXiv papers by keyword.");
    name.name = "Arxiv_Search".into();
    assert!(fails(&name));
}

#[test]
fn create_refuses_invalid_and_writes_valid() {
    let dir = oscar_testkit::TempDir::new("skills");
    let lib = Library::new(&dir);

    let bad = sample("A comprehensive and seamless search tool.");
    assert!(lib.create(&bad).is_err(), "invalid skill was written");

    let good = sample("Search arXiv papers by keyword.");
    let path = lib.create(&good).unwrap();
    assert!(path.exists());
    assert_eq!(lib.list().unwrap().len(), 1);
    assert!(lib.index().unwrap().contains("arxiv-search"));
    assert!(lib.create(&good).is_err(), "duplicate allowed");
}

#[test]
fn archive_never_deletes_and_restore_reverses_it() {
    let dir = oscar_testkit::TempDir::new("skills-arch");
    let lib = Library::new(&dir);
    lib.create(&sample("Search arXiv papers by keyword."))
        .unwrap();

    let archived = lib.archive("arxiv-search").unwrap();
    assert!(archived.join("SKILL.md").exists(), "file was destroyed");
    assert!(lib.list().unwrap().is_empty());
    assert_eq!(lib.archived().unwrap(), vec!["arxiv-search"]);

    lib.restore("arxiv-search").unwrap();
    assert_eq!(lib.list().unwrap().len(), 1);
    assert!(lib.get("arxiv-search").is_ok());
}

#[test]
fn usage_lives_in_a_sidecar_not_in_frontmatter() {
    let dir = oscar_testkit::TempDir::new("skills-usage");
    let lib = Library::new(&dir);
    lib.create(&sample("Search arXiv papers by keyword."))
        .unwrap();
    lib.record_use("arxiv-search", true);

    let usage = lib.usage().unwrap();
    assert_eq!(usage["arxiv-search"].uses, 1);
    assert!(usage["arxiv-search"].last_used.is_some());

    let raw = std::fs::read_to_string(dir.join("arxiv-search/SKILL.md")).unwrap();
    assert!(!raw.contains("uses"), "telemetry leaked into SKILL.md");
    assert!(!raw.contains("last_used"));
}

#[test]
fn bundled_skills_are_read_only_and_unmanaged() {
    let base = oscar_testkit::TempDir::new("skills-bundled");
    let bundled = base.join("bundled");
    let user = base.join("user");
    std::fs::create_dir_all(bundled.join("helper")).unwrap();
    std::fs::write(
        bundled.join("helper/SKILL.md"),
        "---\nname: helper\ndescription: Built-in helper for common tasks.\nversion: 0.1.0\nauthor: Oscar\n---\n# Helper\n\n## When to Use\n- always\n",
    )
    .unwrap();

    let lib = Library::with_bundled(&bundled, &user);
    let listed = lib.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].origin, oscar_skills::Origin::Bundled);
    assert!(!listed[0].agent_managed);

    // Cannot be shadowed by a new skill with the same name.
    let mut clash = sample("Search arXiv papers by keyword.");
    clash.name = "helper".into();
    let err = lib.create(&clash).unwrap_err();
    assert!(format!("{err}").contains("bundled"), "{err}");

    // Cannot be archived.
    let err = lib.archive("helper").unwrap_err();
    assert!(format!("{err}").contains("bundled"), "{err}");

    // Usage can never promote it to managed.
    lib.record_use("helper", true);
    assert!(!lib.usage().unwrap()["helper"].agent_managed);
}

#[test]
fn create_refuses_credentials_and_absolute_home_paths() {
    let dir = oscar_testkit::TempDir::new("skills-priv");
    let lib = Library::new(&dir);

    let mut secret = sample("Search arXiv papers by keyword.");
    secret.body = "## When to Use\n\n- key sk-live-abcdef123456\n".into();
    let err = lib.create(&secret).unwrap_err();
    assert!(format!("{err}").contains("credential"), "{err}");
    assert!(!dir.join("arxiv-search").exists());

    let home = std::env::var("HOME").unwrap_or_default();
    if home.len() > 1 {
        let mut leaky = sample("Search arXiv papers by keyword.");
        leaky.body = format!("## When to Use\n\n- run {home}/bin/tool\n");
        let err = lib.create(&leaky).unwrap_err();
        assert!(format!("{err}").contains("home path"), "{err}");
    }
}

#[test]
fn rewrite_refuses_credentials() {
    let dir = oscar_testkit::TempDir::new("skills-rw");
    let lib = Library::new(&dir);
    lib.create(&sample("Search arXiv papers by keyword."))
        .unwrap();
    let err = lib
        .rewrite("arxiv-search", "## Keys\n\nghp_abcdefghijklmnop\n")
        .unwrap_err();
    assert!(format!("{err}").contains("credential"), "{err}");
}
