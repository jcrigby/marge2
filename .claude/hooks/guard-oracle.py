#!/usr/bin/env python3
"""Ask the human before a change to the files that define what "correct" means.

A change must not be able to rewrite the check that judges it. Golden traces
are produced only by `oracle record`; the allowance files and the HA pin are
the project owner's decisions; the harness, the vectors Marge is tested
against, the core's purity rules, the verify script, CI and this guard are
the check itself.

Edits through Edit, Write and NotebookEdit are matched by path. A Bash
command is matched by the guarded paths it names and by whether it looks
like it writes. That is a tripwire for honest mistakes, not a wall: CI
judges a pull request with the base branch's copy of these files.
"""
import json
import re
import sys

GUARDED = (
    "oracle/golden/", "oracle/approved-differences.yaml", "oracle/out-of-scope.yaml", "oracle/budgets.yaml",
    "oracle/HA_VERSION", "oracle/src/", "crates/marge-core/tests/data/", "crates/marge-core/clippy.toml",
    "scripts/verify.sh", ".github/", ".claude/hooks/", ".claude/settings.json",
)

# What makes a shell command a write. Redirections to /dev/null and between
# descriptors are not.
WRITES = re.compile(
    r"(?<![0-9&])>(?!\s*/dev/null)(?!&)|\bsed\s+(-[a-zA-Z]*\s+)*-i|\btee\b|\bcp\b|\bmv\b|\brm\b|\btruncate\b|\bdd\b"
    r"|\binstall\b|\bpatch\b|\bgit\s+(apply|checkout|restore|am|stash)\b|\bln\b|\bpython3?\b|\bperl\b|\bruby\b|\bnode\b"
    r"|\bchmod\b|\bunlink\b")


def guarded_in(text: str) -> list[str]:
    return [g for g in GUARDED if g in text]


event = json.load(sys.stdin)
tool = event.get("tool_name", "")
tool_input = event.get("tool_input") or {}
hits: list[str] = []
if tool == "Bash":
    command = tool_input.get("command", "")
    if WRITES.search(command):
        hits = guarded_in(command)
else:
    hits = guarded_in(tool_input.get("file_path", "") or tool_input.get("notebook_path", ""))

if hits:
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "ask",
        "permissionDecisionReason": (
            f"This may change {', '.join(hits)}, part of the verification layer. Golden traces come only "
            "from `oracle record`; allowances and the HA pin are the owner's call; the harness, vectors, "
            "purity rules, verify script, CI and this guard need the owner's review."),
    }}))
