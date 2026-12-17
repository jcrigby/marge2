#!/usr/bin/env python3
"""Ask the human before an edit to the files that define what "correct" means.

A change must not be able to rewrite the check that judges it. Golden traces
are produced only by `oracle record`; the two allowance files are the
project owner's decisions.
"""
import json
import sys

GUARDED = ("oracle/golden/", "oracle/approved-differences.yaml", "oracle/out-of-scope.yaml", "oracle/budgets.yaml",
           "oracle/HA_VERSION")

path = (json.load(sys.stdin).get("tool_input") or {}).get("file_path", "")
if any(g in path for g in GUARDED):
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "ask",
        "permissionDecisionReason": (
            f"{path} is part of the verification layer. Golden traces come only from "
            "`oracle record`; allowances and the HA pin are the owner's call."),
    }}))
