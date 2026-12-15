# Ephyra on Ephyra: a search and a campaign for every pull request

Ephyra tests itself the way it asks its users to: the class properties in
`crates/ephyra/tests/*_contract*.rs` guard its contracts, and `regressions/` proves they
catch every bug fixed so far. Two workflows point that machinery at each change.

## The targeted search: every pull request, no model

`.github/workflows/targeted.yml` runs `ci/targeted.py` on every pull request, with no
secrets.

1. It maps the changed files to the class properties that guard them (`RULES` in the
   script). A change to the generators selects `gen_contract` and `gen_contract_derived`,
   a change to the runner `verdict_contract` and `report_contract`, a change to `config.rs`
   or `source.rs` all of them. A change to documentation selects none.
2. It runs those properties under a seed of the pull request's head commit
   (`EPHYRA_CONTRACT_SEED`) and fifty times the gate's budget (`EPHYRA_CONTRACT_SCALE`). The
   gate runs fixed seeds on every pull request, so each one looks somewhere new.
3. It runs every property that fails on the base too, in a worktree. A failure on both
   sides was already there and does not fail the job. A failure on the head only was
   introduced by the pull request, and fails the job. A property the base does not have
   is undecided.

The job summary lists each property, why it was selected, the result, and the command
that reproduces a failure.

## The campaign: when a maintainer labels a pull request

`.github/workflows/campaign.yml` runs when a maintainer adds the `ephyra-campaign` label.
An agent (Claude Code, `claude -p`) reads the diff, names the contracts it touches,
extends the class property for each one or writes a new one, searches, runs every failure
on the base, and writes a report. The report and the agent's property changes are posted
as a comment with a suggested patch. The agent follows `ci/campaign/prompt.md`.

Limits: `--max-budget-usd 5` (Claude Code's own estimate, which can run a little over),
`--max-turns 80`, and a 60-minute job timeout.

### Security

The workflow runs on `pull_request_target`, so it is the base branch's version that runs,
with the repository's secrets, on a pull request that may come from anyone.

- **The label is the gate.** Only maintainers can add it. Any push to the pull request
  removes it, so new code needs a maintainer to look again before it runs.
- **The pull request's code never runs next to the API key.** The agent may run one
  command, `ci/campaign/run.sh`, which comes from the base. It copies the tree and runs
  `cargo test` as the unprivileged user `untrusted`, with an empty environment, so a
  `build.rs`, a proc macro or a test of the pull request cannot read the key, or the
  agent's process, which belongs to another user.
- **One secret per step.** `ANTHROPIC_API_KEY` is set only in the agent's step;
  `GITHUB_TOKEN` (with `pull-requests: write` and nothing else) only in the steps that
  comment and remove the label. Neither checkout keeps credentials.
- **The agent's tools are listed.** `--permission-mode dontAsk` with Read, Glob, Grep,
  Edit, Write and `Bash(ci/campaign/run.sh *)` only; no web access. Claude Code's
  permission rules are not a security boundary around a program, which is why the code
  under test runs as another user.

### Setup

1. An Anthropic API key with a monthly spend limit, as the repository secret
   `ANTHROPIC_API_KEY`.
2. The label `ephyra-campaign`.
3. The workflow takes effect once it is on the default branch: `pull_request_target` runs
   the base's version, so the pull request that adds it cannot run it.

## Running them yourself

```
python3 ci/targeted.py --base origin/main --head HEAD                   # the targeted search
EPHYRA_CONTRACT_SEED=7 EPHYRA_CONTRACT_SCALE=50 \
  cargo test -p ephyra --release --test verdict_contract                 # one property, further
```
