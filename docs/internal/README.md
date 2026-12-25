# The project's working records

These files are how Strand was built, kept as they were written. They
are not documentation for using Strand (that is the
[site](https://strand.jacobgrant.dev)) or for working on it
([`docs/development.md`](../development.md)). They are here because the
code cites them: a comment that says `decisions.md audit-polkit-answer`
points at a paragraph in this directory that says why the code is the
way it is.

| File | What it is |
| --- | --- |
| `decisions.md` | One dated paragraph per decision, grouped in tracks. `scripts/decisions-index.sh` lists the tracks with their dates and first lines, and a citation in the code names a track |
| `features.md` | The feature checklist the milestones were measured against, each box with the test that proves it |
| `benchmarks.md` | Measured numbers, updated by hand, so they go stale. The gates themselves are tests |
| `design-review.md` | How the first design was chosen, moved out of design.md |
| `eval-triage.md` | What each round of the evaluation's rules was held against, moved out of eval.md |
| `target-checklist.md` | The checklist the guide's "newcomer" test builds a config against |
| `public-release.md` | The checklist for making the repository a public project (December 2026) |

Three things to know when reading them:

- "The owner" is the maintainer, and "the laptop" is the maintainer's
  development machine. M0 to M6 are the milestones in `features.md`, and
  a "wave" is one round of the work on them.
- A paragraph says what was true when it was written. A later one in
  the same track may reverse it, and the code and
  [`docs/design.md`](../design.md) are what hold now.
- "Bug N" and "gap N" cite a testing log that was retired once
  everything in it was settled: `git show 3c11916b:docs/owner-testing.md`.

A new decision still goes here: one dated paragraph in `decisions.md`,
in the track it belongs to or a new one.
