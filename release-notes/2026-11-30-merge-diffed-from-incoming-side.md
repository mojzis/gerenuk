---
kind: fixed
---

A pre-commit hook on a merge now diffs from `MERGE_HEAD`, so it checks only what the merge adds to the incoming side instead of running the full suite on every merge.
