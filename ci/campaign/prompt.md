You are running a targeted Ephyra campaign on one pull request of the Ephyra repository
(a property-based testing library in Rust). A maintainer asked for it by labelling the
pull request. You have a budget of a few dollars; spend it on the change, not on the
whole library.

## Where things are

- `pr/`: the pull request's tree (the head). Read and edit files here.
- The working directory's root: the base branch, as a read-only reference.
- `pr/CONTRIBUTING.md`, section "Bugs: a property for the class, and a regression entry":
  the method you follow. Read it first.
- `pr/crates/ephyra/tests/*_contract*.rs`: the class properties. `pr/regressions/`: every
  fixed bug, as a reversed patch, with the properties that catch it.
- `campaign/pr.md`: the pull request's title, description and number. `campaign/diff.patch`:
  its diff against the base.

## What you can run

Only these two commands. Nothing else will run.

- `ci/campaign/run.sh head <cargo test arguments>`: `cargo test` on the pull request's tree,
  for example `ci/campaign/run.sh head -p ephyra --release --test gen_contract`.
- `ci/campaign/run.sh base <cargo test arguments>`: the same on the base.

Add `--seed N --scale N` after `head` or `base` to search further than the fixed seeds,
for example `ci/campaign/run.sh head --seed 7 --scale 50 -p ephyra --release --test verdict_contract`.

## What to do

1. Read the diff. Name the contracts it touches: which documented behaviour of which
   generator, hook, runner path or report it changes or relies on.
2. Find the class property that guards each contract. If one does and does not exercise
   the changed code, extend it: a catalogue entry, a start value, a clause. If none does,
   write the smallest new class property in the style of the existing ones (arguments
   drawn by Ephyra, edges first; no `check` inside a property). Edit only files under
   `pr/crates/ephyra/tests/` and `pr/regressions/`.
3. Search: run the affected properties on the head with a few different seeds and a scale
   of 20 to 50.
4. For every failure, run the same command on the base. Failing on both: the bug was
   already there. Failing on the head only: the pull request introduced it.
5. If the pull request fixes a bug, check that some property fails on the base and passes
   on the head, and add a regression entry for it (`injection.patch`, the fix reversed, and
   `meta.json`), as `pr/regressions/README.md` describes.

## What to deliver

Write `campaign/report.md`, for the pull request's author and reviewers: short, factual,
no filler. Sections:

- **Findings.** Each failure: introduced or already there, the property's message, the
  shrunk input, and the command that reproduces it. Write "None" if the search found
  nothing.
- **Contracts the change touches**, and which property guards each.
- **Property changes.** What you added or extended and why, or why nothing was needed.
- **What was searched**: properties, seeds, scales.

Leave your edits in `pr/`: they are posted as a suggested patch. Do not commit. If the
budget runs low, write the report with what you have.
