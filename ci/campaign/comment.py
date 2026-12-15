#!/usr/bin/env python3
# Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
# This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.
"""The campaign's pull request comment, on standard output: the agent's report, its suggested
patch, and what the run cost. Reads campaign/report.md, campaign/suggested.patch and
campaign/run.json (Claude Code's JSON output)."""

import json
import pathlib

LIMIT = 60_000  # GitHub caps a comment at 65,536 characters
out = ["## Ephyra campaign", ""]
report = pathlib.Path("campaign/report.md")
out.append(report.read_text().strip() if report.exists() else "_The agent wrote no report; see the job log._")
patch = pathlib.Path("campaign/suggested.patch")
text = patch.read_text() if patch.exists() else ""
if text.strip():
    if len(text) > LIMIT // 2:
        text = text[: LIMIT // 2] + "\n… (cut; the full patch is in the job log)\n"
    out += ["", "<details><summary>Suggested property changes</summary>", "", "```diff", text.rstrip(), "```", "", "</details>"]
run = pathlib.Path("campaign/run.json")
try:
    meta = json.loads(run.read_text())
    cost, turns = meta.get("total_cost_usd"), meta.get("num_turns")
    status = "stopped early: " + str(meta.get("subtype")) if meta.get("is_error") else "finished"
    out += ["", f"<sub>Agent {status}; {turns} turns, about ${cost:.2f} (Claude Code's estimate). "
                "Add the `ephyra-campaign` label again to rerun.</sub>"]
except (OSError, ValueError, TypeError):
    out += ["", "<sub>The agent's run summary is missing; see the job log.</sub>"]
body = "\n".join(out)
print(body[:LIMIT])
