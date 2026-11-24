# Output Formats

Pick the format the user asked for; default to a summary.

## Chapters

Group by topic shifts, one line per chapter, timestamps from the transcript:

```
00:00 Introduction: the host states the problem
03:45 Background: prior work and why it falls short
12:20 Core method: walkthrough of the approach
24:10 Results: benchmark comparisons
31:55 Q&A: scalability and next steps
```

For YouTube's own chapter feature the first entry must be `00:00` and
chapters must be at least 10 seconds long.

## Summary

5-10 sentences covering the main points, arguments, and conclusions. Third
person, present tense. Name the speaker and the video title once.

## Chapter Summaries

```
## 00:00 Introduction (2 min)
The speaker introduces X and explains why it matters for Y.

## 02:15 Background (3 min)
A review of prior approaches A, B, and C.
```

## Thread

Numbered posts, each under 280 characters. The first states the topic and
why it is worth reading; the last links the video.

```
1/ Notes from a talk on [topic]. The key takeaways:
2/ First: [point], because [reason].
3/ The surprise: [finding], against the common assumption that [belief].
4/ Practical takeaway: [advice].
5/ Full video: [URL]
```

Count characters with `python3 -c "print(len('...'))"` when close to the limit.

## Blog Post

- Title
- Introduction paragraph (what the video is and why it matters)
- An H2 section per major topic, in the video's order
- Key quotes with timestamps
- Conclusion with takeaways
- A link to the video and a line saying the post is based on its transcript

## Quotes

Exact words from the transcript with timestamps:

```
"The most important thing is not the model size, but the data quality." (05:32)
"Scaling past this point gave diminishing returns." (12:18)
```

## Study Notes

Key terms with one-line definitions, the main argument as bullet points, and
three to five review questions, each with the timestamp where the answer
appears.
