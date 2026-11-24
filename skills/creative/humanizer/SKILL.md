---
name: humanizer
description: Rewrite prose to remove AI writing tells and add voice.
version: 1.1.0
author: Oscar
license: MIT
metadata:
  tags: [writing, editing, prose, voice, style]
  related_skills: [songwriting-and-ai-music]
---

# Humanizer

Finds the patterns that make text read as machine-written and rewrites them so the result sounds like a specific person wrote it. The catalog grew out of the community list "Signs of AI writing" kept by Wikipedia editors. It edits text; it does not detect authorship, and it never invents facts to make prose sound concrete.

Why the tells exist: a language model leans toward the most probable next phrase, so it keeps reaching for the same safe words, rhythms and structures. Removing them is half the job; the other half is putting a point of view back in.

## When to Use
- "Humanize this", "make it sound less like ChatGPT", "de-slop", "rewrite so it doesn't read as AI".
- Editing a blog post, essay, README, PR description, release notes, email, cover letter or bio.
- "Match my voice" with a writing sample.
- A pre-publish review for AI tells.
- Oscar's own user-facing prose (release notes, summaries, docs): a quick pass before handing it over.

## Files in This Skill
- `references/patterns.md`: all 34 patterns with a before/after for each, plus a full worked example. Load with `skill_view` file=`references/patterns.md` for a thorough edit or when unsure how to fix a pattern.

## How the Text Arrives
1. **Inline:** rewrite in the reply.
2. **A file:** `read_file`, then `edit_file` per section for targeted changes or `write_file` for a full rewrite (writes ask approval). In host mode the file can be anywhere the user points; in workspace mode only inside the workspace. Show the changed passages; never overwrite silently.
3. **Voice sample:** read it first, then rewrite to match.

## Procedure
1. Read the whole text before changing anything.
2. Mark every instance of the patterns (checklist below).
3. Rewrite the marked passages, keeping meaning, facts and register.
4. Add voice (below); clean but lifeless prose is its own tell.
5. Audit the draft: "what still makes this read as AI-written?" Answer in a few bullets.
6. Revise once more against that list.
7. Deliver the final text, then (if useful) the audit bullets and a short list of changes. For files, apply the edit and show the diff.

If a rewrite needs a fact the source lacks (a date, a name, a number), leave a bracketed placeholder like `[year]` and say so. Never make one up.

## Voice Calibration
From a sample, note sentence length and variation, vocabulary level, how paragraphs open, punctuation habits (dashes, parentheses, semicolons), recurring phrases, and how transitions work. Then write like that: short sentences stay short, "stuff" does not become "elements". Without a sample, use the default voice below.

## Voice and Rhythm
Voiceless writing: every sentence the same length, no opinion, no uncertainty, no first person where it fits, no humor, an encyclopedia or press-release tone.
- **Take a position.** Report the fact, then react. Mixed feelings are allowed.
- **Vary rhythm.** A short sentence. Then a longer one that takes its time and lands somewhere specific.
- **Use "I"** when the piece is personal.
- **Be specific about reactions:** what exactly worries you, and when.
- **Allow some looseness:** an aside reads as human; perfect symmetry reads as generated.

Flat: "The launch went well. Many users signed up. Some reported bugs." With a pulse: "We got 900 signups on day one, which nobody predicted, and roughly forty bug reports by dinner. Most were the same login loop."

## Pattern Checklist
Content:
1. Inflated significance: "testament", "pivotal moment", "marks a shift", "evolving landscape".
2. Notability name-dropping: outlets and follower counts instead of what was said.
3. Tacked-on -ing clauses: "highlighting...", "reflecting...", "ensuring...".
4. Promotional tone: "boasts", "vibrant", "nestled", "breathtaking", "renowned", "must-visit".
5. Vague authorities: "experts say", "observers note", "industry reports suggest".
6. Formulaic "challenges and outlook" paragraphs.

Language and grammar:
7. AI vocabulary and business cliches: additionally, crucial, delve, foster, intricate, tapestry, underscore; "game-changer", "deep dive", "lean into", "navigate".
8. Copula avoidance: "serves as", "stands as", "features" instead of "is" or "has".
9. Negative parallelism ("It's not just X, it's Y") and clipped tailing negations ("..., no setup.").
10. Forced triplets.
11. Synonym cycling for one referent.
12. False ranges: "from X to Y" with no real scale.
13. Hidden actors and subjectless fragments: "Mistakes were made." "No account required."

Style:
14. Em dash overuse.
15. Mechanical boldface in running text.
16. Inline-header lists ("- **Speed:** Speed is improved").
17. Title Case Headings.
18. Emoji decoration on headings and bullets.
19. Curly quotes where the context uses straight ones.

Communication residue:
20. Chatbot artifacts: "Great question!", "I hope this helps", "Let me know if...".
21. Knowledge-cutoff hedges: "as of my last update", "while details are limited".
22. Sycophancy: "You're absolutely right".

Filler and hedging:
23. Filler phrases: "in order to", "due to the fact that", "it is important to note that".
24. Stacked hedges: "could potentially perhaps".
25. Generic upbeat endings: "The future looks bright."
26. Uniform hyphenated pairs: data-driven, cross-functional, end-to-end, all at once.
27. Fake-depth framing: "the real question is", "at its core".
28. Signposting: "Let's dive in", "here's what you need to know".
29. Echo sentences restating the heading.

Rhythm and rhetoric:
30. Forced or mixed metaphors, or a metaphor followed by "in other words".
31. Dramatic fragments and kicker lines: "Fast. Simple. Yours."
32. Self-answered rhetorical questions.
33. Opener tics: "So,", "Look,", "Interestingly,", "Ultimately,", "I think" before a plain fact.
34. Unrequested reassurance: "And that's okay."

## Pitfalls
- Do not flatten a deliberate style: a poet's dashes or a required tagline may be intentional; ask when unsure.
- Do not swap one tell for another (every em dash into a semicolon, every "crucial" into "vital").
- Keep technical terms: "real-time" in a systems spec is a term, not a tell.
- Keep quotes, citations, numbers and names exactly as given.
- The goal is clear, specific text, not zero matches: one honest em dash beats a mangled sentence.
