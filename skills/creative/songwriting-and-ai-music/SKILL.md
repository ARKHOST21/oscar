---
name: songwriting-and-ai-music
description: Write lyrics, parodies and style prompts for AI music tools.
version: 1.0.0
author: Oscar
license: MIT
metadata:
  tags: [songwriting, lyrics, music, parody, prompts, creative]
  related_skills: [humanizer]
---

# Songwriting and AI Music Prompts

Craft notes for writing songs (structure, rhyme, meter, dynamics, hooks), adapting existing songs into parodies, and preparing the two text inputs that AI music generators such as Suno take: a style description and bracket-tagged lyrics. Oscar writes the text; it cannot generate or play audio. The user pastes the result into the music service of their choice and reports back what came out.

Everything here is a default, not a law. If breaking a rule makes the line hit harder, break it.

## When to Use
- "Write a song about...", "help me with lyrics", "finish this chorus".
- "Parody of [song] about [topic]", "rewrite these lyrics to fit the melody".
- "Write a Suno prompt", "style description for an AI song", "tag these lyrics".
- Fixing lyrics that an AI singer mispronounces or rushes.

## Procedure
1. **Find the core.** One sentence: what is the song about and what should the listener feel? Draft the hook or title line first.
2. **Pick a structure** (below) or invent one that serves the story.
3. **For a parody, map the original first:** syllables per line, rhyme scheme, stressed syllables, held notes. Ask the user to paste the original lyrics; do not reproduce copyrighted lyrics from memory beyond the short fragments needed for discussion.
4. **Brainstorm raw material** before structuring: images, phrases, puns, rhyme pairs. Generate more than you need.
5. **Draft into the structure,** then read every line aloud in your head. Fix any line you would stumble over.
6. **Write the style description** (genre, mood, era, instruments, vocal persona, production, dynamic arc).
7. **Tag the lyrics** with section and performance metatags.
8. **Deliver** in one block the user can copy: title, style description, tagged lyrics, plus a short note on what to try if the first generations miss. Save to a file (for example `songs/<title>.md` via `write_file`) if the user wants to keep versions.

## Structure
Common skeletons:
```
ABABCB  verse/chorus/verse/chorus/bridge/chorus   most pop and rock
AABA    verse/verse/bridge/verse                   standards, ballads
ABAB    verse/chorus alternating                    simple, direct
AAA     verse/verse/verse, no chorus                folk, storytelling
```
Building blocks: **intro** (sets mood), **verse** (story and detail), **pre-chorus** (optional ramp of tension), **chorus** (the emotional center, the part people remember), **bridge** (a turn: new angle, new key, new image), **outro** (closes, echoes or subverts). Use only the blocks the song needs.

## Rhyme, Meter, Sound
Rhyme from tight to loose: perfect (lean/mean), family (crate/braid), assonance (same vowel: had/glass), consonance (same ending consonants: scene/when), slant (just close enough). All-perfect rhyme sounds like a nursery rhyme; all-slant sounds careless. Mix them.

Internal rhyme (echoes inside the line) adds momentum without forcing the line ends.

Meter: stressed syllables matter more than the total count. Parallel lines in verse 1 and verse 2 should land their stresses on the same beats. Breaking the pattern on purpose creates emphasis.

## Dynamics and Arc
Rough energy map (1 to 10): intro 2-3, verse 5-6, pre-chorus 7, chorus 8-9, bridge varies, last chorus 9-10.

Contrast does most of the work: quiet before loud, sparse before dense, low before high. A drop only lands after a build. Silence counts as an instrument. "Whisper, roar, whisper" (intimate open, full climax, stripped ending) suits ballads and anthems alike.

## Lyrics That Work
- **Show, mostly.** "I miss you" is flat; "your mug is still on the drying rack" is alive. Sometimes the plain statement is the strongest line; use it on purpose.
- **The hook** is the line people hum. Usually the title. Put it where it lands hardest, often the first or last line of the chorus, and let melody, words and feeling peak together there.
- **Prosody:** settled feelings pair with resolved melodies, perfect rhymes and stable rhythm; unsettled feelings with wandering lines, slant rhymes and unresolved endings. Verses usually sit lower than choruses.
- **Avoid on autopilot:** stock phrases nobody earned ("heart of gold", "fire in my soul"), word order bent to hit a rhyme, equal energy in every section, treating draft one as final.

## Parody and Adaptation
- Match the original's stressed syllables beat for beat; unstressed syllables can flex by one or two.
- On long held notes, match the vowel of the original (a held "oo" wants another "oo" word).
- One-syllable swaps in key spots keep the rhythm intact.
- Choose a concept strong enough for the whole song; build outward from the title or hook line.
- If a specific punchline must land somewhere, work the rhyme scheme backward from it.
- Keeping a few original lines or the original title shape helps listeners hear the connection.

## Style Description (the "style" field)
Formula, adapted as needed: **genre + mood + era + instruments + vocal persona + production + dynamic arc.**

```
Weak:   sad rock song
Better: slow-burn alternative rock, late-90s, melancholic and restrained,
        clean arpeggiated guitar, brushed drums, warm bass, close-miked
        baritone with a slight rasp, dry intimate production, builds to a
        distorted wall of guitars in the final chorus, ends on solo guitar
```
- Describe the journey, not only the genre: "starts as a whisper over piano, strings enter in the second verse, full band in the last chorus, fades to one voice".
- Build a vocal persona: age, texture, attitude, how it changes over the song.
- No artist names or trademarks (most services reject them, and it is better craft anyway). Describe the sound: "1960s spy-film brass" rather than a franchise name; "early-90s grunge guitars" rather than a band.
- Add tempo (BPM) and key when you care about them.
- Use the service's exclude field, if it has one, for what you do not want.
- Odd genre blends can be great: "bossa nova trap", "Appalachian gothic", "chiptune jazz".
- Field limits change between model versions (roughly 1,000 characters for style and 3,000 for lyrics at the time of writing); ask the user or check the service's help page with `web_fetch` if precision matters.

## Metatags (inside the lyrics)
Put tags on their own line in square brackets.

- **Structure:** `[Intro]` `[Verse 1]` `[Pre-Chorus]` `[Chorus]` `[Post-Chorus]` `[Hook]` `[Bridge]` `[Interlude]` `[Instrumental]` `[Guitar Solo]` `[Breakdown]` `[Build-up]` `[Outro]` `[End]`
- **Vocal delivery:** `[Whispered]` `[Spoken Word]` `[Belted]` `[Falsetto]` `[Raspy]` `[Breathy]` `[Gritty]` `[Harmonies]` `[Choir]`
- **Dynamics:** `[Low Energy]` `[Building Energy]` `[Explosive]` `[Emotional Climax]` `[Quiet arrangement]` `[Slow Down]`
- **Voice:** `[Female Vocals]` `[Male Vocals]` `[Duet]`
- **Atmosphere:** `[Melancholic]` `[Euphoric]` `[Nostalgic]` `[Dreamy]` `[Dark Atmosphere]`
- **Sound effects:** `[Rain]` `[Vinyl Crackle]` `[Applause]` `[Static]`

Rules of thumb: always tag the structure (untagged lyrics tend to come out as a flat verse-chorus loop); about 5 to 8 tags per section at most; never contradictory tags in one section; repeat the key mood and genre words in both the style field and the tags.

## Writing for an AI Singer
AI vocalists pronounce what they see:
- Respell tricky words phonetically ("thru", "gonna"); proper nouns fail most often, so test them early in a short generation.
- Hyphenate to steer syllables: "re-search", "bi-o-tech".
- Spell out numbers and symbols: "24/7" becomes "twenty-four seven"; space out acronyms: "A I", "N Y C".
- CAPITALS push intensity; stretched vowels ("lo-o-ove") ask for a held note; ellipses ("I... can't...") ask for pauses.
- Pronunciation is fixed once generated; correct the lyrics before generating, not after.

## Iterating With the User
- Expect 3 to 5 generations per keeper; suggest the user treat them like takes.
- When extending or continuing a track, restate genre and mood: style tends to drift.
- If a happy accident appears, describe it back in the next prompt so it survives.
- A strong vocal persona in the style field usually matters more than any single tag.

## Pitfalls
- Reproducing full copyrighted lyrics. Work from what the user pastes and write new words.
- Style descriptions that list genres but no arc; the result sounds flat.
- Overstuffed tags in one section; the model ignores or averages them.
- Lines that look fine but cannot be sung: read them aloud at tempo.
