#!/usr/bin/env python3
"""Antigravity PreToolUse hook: ask before changing the verification layer.

Mirrors .claude/hooks/guard-oracle.py using Antigravity's camelCase PreToolUse
JSON stdin/stdout contract, and also protects .agents/hooks* itself.
"""
import json
import os
import posixpath
import re
import shlex
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]

GUARDED = (
    "oracle/golden/",
    "oracle/approved-differences.yaml",
    "oracle/out-of-scope.yaml",
    "oracle/budgets.yaml",
    "oracle/HA_VERSION",
    "oracle/src/",
    "crates/marge-core/tests/data/",
    "crates/marge-core/clippy.toml",
    "scripts/verify.sh",
    ".github/",
    ".claude/hooks/",
    ".claude/settings.json",
    ".agents/hooks/",
    ".agents/hooks.json",
)

INTERPRETER = re.compile(r"\b(python3?|perl|ruby|node)\b")
REDIRECT = re.compile(r"(?<![0-9&<])\d?>>?\|?\s*(?!&)([^\s;&|<>]+)")
WRITE_ALL = {"mv", "rm", "tee", "truncate", "dd", "patch", "chmod", "unlink", "rmdir", "touch"}
WRITE_LAST = {"cp", "install", "ln", "rsync"}
GIT_WRITES = {"apply", "checkout", "restore", "am", "stash", "rm", "mv"}
SWEEPING = {"rm", "rmdir"}


def guarded_in(text: str) -> list[str]:
    return [g for g in GUARDED if g in text]


def words(segment: str) -> list[str]:
    try:
        return shlex.split(segment, comments=True)
    except ValueError:
        return segment.split()


def written_by(segment: str) -> tuple[list[str], list[str]]:
    targets = [t for t in REDIRECT.findall(segment) if t != "/dev/null"]
    trees: list[str] = []
    w = [x for x in words(segment) if not re.match(r"^\d?>", x)]
    while w and (
        re.match(r"^[A-Za-z_][A-Za-z0-9_]*=", w[0])
        or w[0] in {"sudo", "env", "nice", "time", "command"}
    ):
        w = w[1:]
    if not w:
        return targets, trees
    cmd, args = w[0].rsplit("/", 1)[-1], [a for a in w[1:] if a not in {">", ">>"}]
    if cmd in WRITE_ALL:
        targets += args
        if cmd in SWEEPING:
            trees += [a for a in args if not a.startswith("-")]
    elif cmd == "find" and {"-delete", "-exec", "-execdir", "-ok"} & set(args):
        roots = []
        for a in args:
            if a.startswith("-") or a in {"(", "!"}:
                break
            roots.append(a)
        trees += roots or ["."]
    elif cmd == "git" and args and args[0] == "clean":
        trees += [a for a in args[1:] if not a.startswith("-")] or ["."]
    elif cmd == "git" and args and args[0] == "reset" and "--hard" in args:
        trees.append(":/")
    elif cmd in WRITE_LAST and args:
        targets.append(args[-1])
    elif cmd == "sed" and any(
        re.match(r"^-[a-zA-Z]*i", a) or a.startswith("--in-place") for a in args
    ):
        targets += args
    elif cmd == "git" and args and args[0] in GIT_WRITES:
        targets += args
        trees += [a for a in args[1:] if a in {".", "./", ":/"}]
    return targets, trees


def guarded_target(target: str) -> list[str]:
    return [
        g
        for g in GUARDED
        if g in target or (g.endswith("/") and (target.rstrip("/") + "/").endswith(g))
    ]


def guarded_under(tree: str) -> list[str]:
    tree = tree.rstrip("/")
    if tree in {"", ".", ":"}:
        return list(GUARDED)
    hits = guarded_target(tree)
    for g in GUARDED:
        parts = g.rstrip("/").split("/")
        above = ["/".join(parts[:i]) for i in range(1, len(parts) + 1)]
        if (
            any(tree == a or (tree.startswith("/") and tree.endswith("/" + a)) for a in above)
            and g not in hits
        ):
            hits.append(g)
    return hits


def relative_cwd(cwd: str) -> str:
    if not cwd:
        return ""
    try:
        rel = os.path.relpath(Path(cwd).resolve(), REPO_ROOT)
    except ValueError:
        return ""
    if rel == "." or rel.startswith(".."):
        return ""
    return rel


def hits_for_bash(command: str, initial_here: str = "") -> list[str]:
    if INTERPRETER.search(command):
        return guarded_in(command)
    hits: list[str] = []
    here = initial_here
    for segment in re.split(r"&&|\|\||[;|\n]", command):
        w = words(segment)
        if w[:1] == ["cd"]:
            to = w[1] if len(w) > 1 else "/"
            here = to if to.startswith("/") else posixpath.normpath(posixpath.join(here or ".", to))
            continue

        def place(p: str) -> str:
            if p.startswith(("/", ":/")) or not here:
                return p
            return posixpath.normpath(posixpath.join(here, p))

        targets, trees = written_by(segment)
        found = [g for t in targets for g in guarded_target(place(t))]
        found += [g for t in trees for g in guarded_under(place(t))]
        for g in found:
            if g not in hits:
                hits.append(g)
    return hits


def main() -> None:
    event = json.load(sys.stdin)
    tool_call = event.get("toolCall") or {}
    name = tool_call.get("name", "")
    args = tool_call.get("args") or {}

    if name == "run_command":
        cmd = args.get("CommandLine") or args.get("command") or ""
        cwd = args.get("Cwd") or event.get("cwd") or ""
        hits = hits_for_bash(cmd, relative_cwd(cwd))
    else:
        path = (
            args.get("TargetFile")
            or args.get("target_file")
            or args.get("file_path")
            or args.get("AbsolutePath")
            or ""
        )
        hits = guarded_in(path)

    if hits:
        print(
            json.dumps(
                {
                    "decision": "ask",
                    "reason": (
                        f"This may change {', '.join(hits)}, part of the verification layer. "
                        "Golden traces come only from `oracle record`; allowances and the HA pin "
                        "are the owner's call; the harness, vectors, purity rules, verify script, "
                        "CI and this guard need the owner's review."
                    ),
                }
            )
        )
    else:
        print(json.dumps({"decision": "allow"}))


if __name__ == "__main__":
    main()
