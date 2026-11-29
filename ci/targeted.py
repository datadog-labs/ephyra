#!/usr/bin/env python3
# Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
# This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.
"""A targeted search for a pull request (CONTRIBUTING.md, "A targeted search on every pull
request").

    python3 ci/targeted.py --base BASE_SHA --head HEAD_SHA [--seed N] [--scale N] [--summary FILE]

1. Map the files the pull request changes to the class properties that guard them.
2. Run those properties on the head under a seed of this pull request (EPHYRA_CONTRACT_SEED)
   and a larger budget (EPHYRA_CONTRACT_SCALE): the gate runs fixed seeds, this looks further.
3. Run every property that fails on the base too, in a worktree: failing on both, the bug was
   already there; failing on the head only, the pull request introduced it. A property the
   base does not have is undecided.

Exits 1 only when the pull request introduced a failure.
"""

import argparse
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
TESTS = "crates/ephyra/tests"
ALL = ["gen_contract", "gen_contract_derived", "replay_contract", "verdict_contract", "report_contract"]

# The class properties that guard each part of the library, most specific first. A changed
# file takes the properties of the first rule whose prefix it starts with.
RULES = [
    ("crates/ephyra/src/gens/", ["gen_contract", "gen_contract_derived"]),
    ("crates/ephyra/src/arbitrary.rs", ["gen_contract", "gen_contract_derived"]),
    ("crates/ephyra/src/hooks.rs", ["gen_contract", "gen_contract_derived", "report_contract"]),
    ("crates/ephyra/src/shrink.rs", ["gen_contract", "report_contract"]),
    ("crates/ephyra-macros/", ["gen_contract_derived", "verdict_contract"]),
    ("crates/ephyra/src/regressions.rs", ["replay_contract"]),
    ("crates/ephyra/src/runner/remember.rs", ["replay_contract", "report_contract"]),
    ("crates/ephyra/src/runner/panic.rs", ["report_contract"]),
    ("crates/ephyra/src/runner/", ["verdict_contract", "report_contract"]),
    ("crates/ephyra/src/verify/", ["report_contract", "gen_contract"]),
    ("crates/ephyra/src/report/", ["report_contract"]),
    ("crates/ephyra/src/loops.rs", ["verdict_contract"]),
    ("crates/ephyra/tests/common/", ALL),
    ("crates/ephyra/src/", ALL),  # config, source, the rest: everything
    ("Cargo.lock", ALL),
    ("Cargo.toml", ALL),
]


def changed_files(base, head):
    out = subprocess.run(["git", "diff", "--name-only", f"{base}...{head}"], cwd=ROOT,
                         capture_output=True, text=True, check=True).stdout
    return [line for line in out.splitlines() if line]


def selected(files):
    """{property: [the changed files that select it]}."""
    picked = {}
    for f in files:
        m = re.fullmatch(rf"{TESTS}/([a-z_]+_contract[a-z_]*)\.rs", f)
        if m and m.group(1) in ALL:
            picked.setdefault(m.group(1), []).append(f)
            continue
        for prefix, props in RULES:
            if f.startswith(prefix):
                for p in props:
                    picked.setdefault(p, []).append(f)
                break
    return picked


def searches(tree):
    """Whether the class properties in `tree` read EPHYRA_CONTRACT_SEED: a base without it runs
    its fixed seeds whatever the variable says, and cannot be compared."""
    common = pathlib.Path(tree) / TESTS / "common" / "mod.rs"
    return common.exists() and "EPHYRA_CONTRACT_SEED" in common.read_text()


def run(tree, prop, env):
    """Run one property in `tree`: ("pass" | "fail" | "missing", seconds, output tail)."""
    if not (pathlib.Path(tree) / TESTS / f"{prop}.rs").exists():
        return "missing", 0.0, ""
    t0 = time.time()
    r = subprocess.run(["cargo", "test", "-q", "-p", "ephyra", "--release", "--test", prop],
                       cwd=tree, env=env, capture_output=True, text=True)
    out = r.stdout + r.stderr
    tail = "\n".join(line for line in out.splitlines()
                     if re.search(r"property failed|^case |counterexample:|panicked at|rerun with|: .*(shrank|gave|outside)", line))
    return ("pass" if r.returncode == 0 else "fail"), time.time() - t0, tail[-3000:]


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--base", required=True)
    ap.add_argument("--head", required=True)
    ap.add_argument("--seed", type=int)
    ap.add_argument("--scale", type=int, default=50)
    ap.add_argument("--summary")
    args = ap.parse_args()
    seed = args.seed if args.seed is not None else int(
        subprocess.run(["git", "rev-parse", args.head], cwd=ROOT, capture_output=True, text=True, check=True).stdout[:12], 16)
    env = dict(os.environ, EPHYRA_CONTRACT_SEED=str(seed), EPHYRA_CONTRACT_SCALE=str(args.scale))
    files = changed_files(args.base, args.head)
    picked = selected(files)
    lines = [f"## Targeted search", "",
             f"`EPHYRA_CONTRACT_SEED={seed} EPHYRA_CONTRACT_SCALE={args.scale}`, {len(files)} changed files.", ""]
    if not picked:
        lines.append("No class property guards the changed files.")
        return finish(lines, args.summary, 0)
    results, introduced = {}, []
    base_tree = None
    try:
        for prop in sorted(picked):
            status, secs, tail = run(ROOT, prop, env)
            verdict = "passed"
            if status == "fail":
                if base_tree is None:
                    base_tree = pathlib.Path(tempfile.mkdtemp(prefix="ephyra-base-")) / "tree"
                    subprocess.run(["git", "worktree", "add", "--detach", str(base_tree), args.base],
                                   cwd=ROOT, capture_output=True, check=True)
                if not searches(base_tree):
                    verdict = "undecided (the base has no search seeds)"
                else:
                    on_base, _, _ = run(base_tree, prop, env)
                    verdict = {"fail": "already there", "pass": "introduced",
                               "missing": "undecided (new property)"}[on_base]
                if verdict == "introduced":
                    introduced.append(prop)
            results[prop] = (verdict, secs, tail)
    finally:
        if base_tree is not None:
            subprocess.run(["git", "worktree", "remove", "--force", str(base_tree)], cwd=ROOT, capture_output=True)
            shutil.rmtree(base_tree.parent, ignore_errors=True)
    lines += ["| property | selected by | result | time |", "|---|---|---|---|"]
    for prop, (verdict, secs, _) in sorted(results.items()):
        by = ", ".join(f"`{f}`" for f in picked[prop][:3]) + (" …" if len(picked[prop]) > 3 else "")
        mark = {"passed": "✅ passed", "introduced": "❌ introduced", "already there": "⚠️ already there"}.get(verdict, f"❔ {verdict}")
        lines.append(f"| `{prop}` | {by} | {mark} | {secs:.0f}s |")
    for prop, (verdict, _, tail) in sorted(results.items()):
        if verdict != "passed":
            lines += ["", f"### `{prop}`: {verdict}", "", "```", tail or "(see the job log)", "```", "",
                      f"Rerun: `EPHYRA_CONTRACT_SEED={seed} EPHYRA_CONTRACT_SCALE={args.scale} "
                      f"cargo test -p ephyra --release --test {prop}`"]
    return finish(lines, args.summary, 1 if introduced else 0)


def finish(lines, summary, code):
    text = "\n".join(lines) + "\n"
    print(text)
    if summary:
        with open(summary, "a") as f:
            f.write(text)
    return code


if __name__ == "__main__":
    sys.exit(main())
