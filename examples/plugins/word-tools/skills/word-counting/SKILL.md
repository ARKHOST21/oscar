---
name: word-counting
description: Count words, lines and characters in workspace files with words_count.
version: 1.0.0
author: Oscar
---
# Word counting

## When to Use
- The user asks how long a file is, how many words a draft has, or which
  words it repeats most.
- Checking a text against a length limit (an abstract, a post, a form).

## How
1. Call `words_count` with the file's path relative to the workspace.
2. Report words, lines and characters in one line; mention the most
   frequent words only when they matter (repetition, keywords).
3. For a length limit, say how far over or under the text is.

The tool only reads files; it cannot change them.
