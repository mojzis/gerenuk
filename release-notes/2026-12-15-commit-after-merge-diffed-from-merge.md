---
kind: fixed
---

The first commit after a merge no longer counts everything the merge brought in as its own change, which usually ran the full suite. With `HEAD` a merge commit and tracked changes on top, the default diff now starts at `HEAD`; a clean merge commit is still diffed from `HEAD~1`.
