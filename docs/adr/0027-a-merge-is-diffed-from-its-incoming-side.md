# 0027 — A merge is diffed from its incoming side

**Status:** accepted, amends [0024](0024-the-default-diff-is-the-last-commit.md)

## Decision

Under the `last-commit` scope, while a merge is in progress (`MERGE_HEAD`
exists), the working tree is diffed from `MERGE_HEAD` itself — not from
`HEAD~1`, and not from a merge base. The report names the base `MERGE_HEAD`.
The `branch` scope and an explicit `--base` are unchanged.

## Why

A pre-commit hook on a merge sees a working tree that holds the whole incoming
side. Diffed from `HEAD~1`, every change that side made counts as this commit's
— on a merge of a busy `main` that is hundreds of files, always some non-Python
ones, so the answer is `run_all` on every merge. Passing `--base MERGE_HEAD`
does not help: it resolves to `merge-base(HEAD, MERGE_HEAD)`, the old fork
point, which is the same diff.

0024's own argument covers the incoming side: it was checked where it was made,
by its hooks or by CI on the target branch. What the merge adds on top of it is
this side's work and any conflict resolution — the only changes whose tests can
answer differently than they did there. That is exactly the diff from
`MERGE_HEAD` to the working tree.

`MERGE_HEAD` is taken as is, not through a merge base, because the merge base
is the one commit guaranteed to bring the incoming side back.

## Cost

The diff holds all of this side's commits since the fork point, not just the
last one, so a merge on a long branch re-checks the branch's impact. That is
the right question after a merge — each of those commits now meets new code —
and it is still far smaller than the incoming side.

An incoming side that was never checked (pushed with `--no-verify`, no CI) is
not checked by the merge either. Only the first `MERGE_HEAD` of an octopus
merge is the base. Once the merge is committed, `MERGE_HEAD` is gone and the
merge commit is diffed from `HEAD~1` again, so pre-push and CI runs on a merge
commit still see the incoming side. The commit made on top of the merge saw it
too, until [0028](0028-a-commit-on-a-merge-is-diffed-from-the-merge.md).
