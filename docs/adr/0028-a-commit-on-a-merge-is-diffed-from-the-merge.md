# 0028 — A commit on top of a merge is diffed from the merge

**Status:** accepted, amends [0024](0024-the-default-diff-is-the-last-commit.md)
and [0027](0027-a-merge-is-diffed-from-its-incoming-side.md)

## Decision

Under the `last-commit` scope, when `HEAD` is a merge commit and a tracked file
differs from it, the working tree is diffed from `HEAD` — not from `HEAD~1`.
The report names the base `HEAD`. A merge in progress still wins
(`MERGE_HEAD`, 0027). A merge commit with no tracked change on top of it is
diffed from `HEAD~1` as before. The `branch` scope and an explicit `--base` are
unchanged.

## Why

`HEAD~1` of a merge commit is this side from before the merge. On the first
commit after merging `main` into a branch, the diff from it holds everything
`main` brought in plus the change being committed — always some non-Python
file, so the answer is `run_all` once per merge. 0027 fixed the merge commit
itself and left the commit after it with the same diff.

0024 chose `HEAD~1` over `HEAD` so the previous commit is re-checked. Here the
previous commit is the merge, and its hook checked it from `MERGE_HEAD`: this
side's work and the conflict resolution. Re-checking it from `HEAD~1` checks
something else — the incoming side, which was checked where it was made. So
the re-check is dropped rather than done against the wrong parent.

Only with a tracked change, because 0024's other argument still holds: on a
clean tree a diff from `HEAD` is empty, and an empty diff selects nothing and
exits `0`. Pre-push, CI and a run by hand on a merge commit keep `HEAD~1` and
still see the incoming side. Untracked files do not count as a change: a
commit being made always has a tracked one, and a stray artifact in a CI
checkout must not shrink the diff to itself.

It also makes the hook agree with `gerenuk replay <COMMIT>`, which diffs that
commit from its parent — the merge.

## Cost

The merge commit is not re-checked by the commit after it. A merge committed
with `--no-verify` is therefore never checked by a hook; before this it was
caught one commit late, at the price of a full run.

`commit --amend` on a merge commit sees only the amend's delta.

A CI job that edits a tracked file (a version stamp, a generated lockfile)
before running gerenuk on a merge commit gets a diff of that edit alone. CI
should pass `--scope branch` or `--base`, as 0024 already says.

`HEAD^2` was considered as the base, mirroring 0027. It is wrong after a merge
*into* `main`, where the second parent is the short side and the diff from it
is everything `main` did since the fork.
