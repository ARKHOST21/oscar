# Semantic Scholar API

arXiv has no citation data. Semantic Scholar does, through GET endpoints
under `https://api.semanticscholar.org/graph/v1`. Host mode: `curl -s 'URL'`
(pipe through `python3 -m json.tool` to read it). Workspace mode: `web_fetch`.

## Endpoints

| Need | Path and query |
|---|---|
| Paper details | `/paper/arXiv:ID?fields=title,authors,year,abstract,citationCount,referenceCount,influentialCitationCount` |
| By DOI | `/paper/DOI:10.xxxx/yyyy?fields=title,citationCount` |
| Who cited it | `/paper/arXiv:ID/citations?fields=title,authors,year,citationCount&limit=10` |
| What it cites | `/paper/arXiv:ID/references?fields=title,authors,year,citationCount&limit=10` |
| Search | `/paper/search?query=GRPO+reinforcement+learning&limit=5&fields=title,year,citationCount,externalIds` |
| Author lookup | `/author/search?query=Yann+LeCun&fields=name,hIndex,citationCount,paperCount` |

Recommendations:
`https://api.semanticscholar.org/recommendations/v1/papers/forpaper/arXiv:ID?limit=10&fields=title,year`
(it can return an empty list).

Paper IDs can be `arXiv:ID`, `DOI:...`, or Semantic Scholar's own hash ID.

## Useful Fields

`title`, `authors`, `year`, `abstract`, `citationCount`, `referenceCount`,
`influentialCitationCount`, `isOpenAccess`, `openAccessPdf`,
`fieldsOfStudy`, `publicationVenue`, `externalIds` (holds the arXiv ID, DOI,
and others).

## Rate Limits

Without a key all callers share one rate-limited pool, and HTTP 429 is
common. Wait a few seconds, retry once, then tell the user. With a key from
Semantic Scholar the limit is per key; in host mode send it as a header
from an environment variable the user set, never typed into the command:

```bash
curl -s -H "x-api-key: $S2_API_KEY" 'https://api.semanticscholar.org/graph/v1/paper/arXiv:1706.03762?fields=citationCount'
```

`web_fetch` cannot send custom headers, so keyed access is host mode only.

## Reading Results

- `citationCount` counts all citing papers; `influentialCitationCount`
  counts those that build on the work substantially. Report both when
  judging impact.
- Citation counts lag for recent papers; a new preprint with few citations
  is not evidence of low quality.
- Citing and referenced papers come back as `{"citingPaper": {...}}` or
  `{"citedPaper": {...}}` objects; page with `offset` and `limit`.
