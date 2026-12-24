#!/usr/bin/env python3
"""Ask the human before a change to the files that define what "correct" means.

A change must not be able to rewrite the check that judges it. Golden traces
are produced only by `oracle record`; the allowance files and the HA pin are
the project owner's decisions; the harness, the vectors Marge is tested
against, the core's purity rules, the verify script, CI and this guard are
the check itself.

Edits through Edit, Write and NotebookEdit are matched by path. A Bash
command is matched by what it writes: the target of a redirection, the
destination of `cp`, `install` or `ln`, and every argument of the other
commands that write (`mv`, `rm`, `sed -i`, `tee`, `git checkout` and the
like). A relative path is read from the directory an earlier `cd` in the
same command moved to. Commands that remove or reset a whole tree (`rm`,
`rmdir`, `find -delete` or `-exec`, `git clean`, `git reset --hard`, `git
checkout .`) ask when that tree holds a guarded path. Running or reading a
guarded file does not ask. A command that runs an interpreter (python,
perl, ruby, node) asks whenever it names a guarded path at all, since a
script can write anything it names. A path held in a shell variable is not
followed. That is a tripwire for honest mistakes, not a wall: CI judges a
pull request with the base branch's copy of these files.
"""
import json
import posixpath
import re
import shlex
import sys

GUARDED = (
    "oracle/golden/", "oracle/approved-differences.yaml", "oracle/out-of-scope.yaml", "oracle/budgets.yaml",
    "oracle/HA_VERSION", "oracle/src/", "crates/marge-core/tests/data/", "crates/marge-core/clippy.toml",
    "scripts/verify.sh", ".github/", ".claude/hooks/", ".claude/settings.json",
)

INTERPRETER = re.compile(r"\b(python3?|perl|ruby|node)\b")
# A redirection's target. Redirections to /dev/null and between descriptors
# are not writes to a file.
REDIRECT = re.compile(r"(?<![0-9&<])\d?>>?\|?\s*(?!&)([^\s;&|<>]+)")
# Commands that write to every argument they are given.
WRITE_ALL = {"mv", "rm", "tee", "truncate", "dd", "patch", "chmod", "unlink", "rmdir", "touch"}
# Commands that write only to their last argument.
WRITE_LAST = {"cp", "install", "ln", "rsync"}
GIT_WRITES = {"apply", "checkout", "restore", "am", "stash", "rm", "mv"}
# Commands whose targets are removed or reset with everything under them.
SWEEPING = {"rm", "rmdir"}


def guarded_in(text: str) -> list[str]:
    return [g for g in GUARDED if g in text]


def words(segment: str) -> list[str]:
    try:
        return shlex.split(segment, comments=True)
    except ValueError:
        return segment.split()


def written_by(segment: str) -> tuple[list[str], list[str]]:
    """What one simple command writes to, as far as its words show: the
    paths it writes, and the trees it removes or resets whole."""
    targets = [t for t in REDIRECT.findall(segment) if t != "/dev/null"]
    trees: list[str] = []
    w = [x for x in words(segment) if not re.match(r"^\d?>", x)]
    # Skip leading assignments and wrappers that run the next word.
    while w and (re.match(r"^[A-Za-z_][A-Za-z0-9_]*=", w[0]) or w[0] in {"sudo", "env", "nice", "time", "command"}):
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
        trees.append(":/")  # always the whole tree; an argument names a commit
    elif cmd in WRITE_LAST and args:
        targets.append(args[-1])
    elif cmd == "sed" and any(re.match(r"^-[a-zA-Z]*i", a) or a.startswith("--in-place") for a in args):
        targets += args
    elif cmd == "git" and args and args[0] in GIT_WRITES:
        targets += args
        trees += [a for a in args[1:] if a in {".", "./", ":/"}]
    return targets, trees


def guarded_target(target: str) -> list[str]:
    """The guarded paths a write to `target` touches: a guarded directory
    named without its slash counts, as `rm -r oracle/golden` does."""
    return [g for g in GUARDED if g in target or (g.endswith("/") and (target.rstrip("/") + "/").endswith(g))]


def guarded_under(tree: str) -> list[str]:
    """The guarded paths inside the directory `tree`: relative to the
    repository root, where commands start, or an absolute path ending in
    one of the directories above a guarded path. An absolute path to the
    root itself is not recognised."""
    tree = tree.rstrip("/")
    if tree in {"", ".", ":"}:
        return list(GUARDED)
    hits = guarded_target(tree)
    for g in GUARDED:
        parts = g.rstrip("/").split("/")
        above = ["/".join(parts[:i]) for i in range(1, len(parts) + 1)]
        if any(tree == a or (tree.startswith("/") and tree.endswith("/" + a)) for a in above) and g not in hits:
            hits.append(g)
    return hits


def hits_for_bash(command: str) -> list[str]:
    if INTERPRETER.search(command):
        return guarded_in(command)
    hits: list[str] = []
    here = ""  # where an earlier `cd` moved to, from the repository root
    for segment in re.split(r"&&|\|\||[;|\n]", command):
        w = words(segment)
        if w[:1] == ["cd"]:
            to = w[1] if len(w) > 1 else "/"
            here = to if to.startswith("/") else posixpath.normpath(posixpath.join(here or ".", to))
            continue
        place = lambda p: p if p.startswith(("/", ":/")) or not here else posixpath.normpath(posixpath.join(here, p))
        targets, trees = written_by(segment)
        found = [g for t in targets for g in guarded_target(place(t))]
        found += [g for t in trees for g in guarded_under(place(t))]
        for g in found:
            if g not in hits:
                hits.append(g)
    return hits


event = json.load(sys.stdin)
tool = event.get("tool_name", "")
tool_input = event.get("tool_input") or {}
if tool == "Bash":
    hits = hits_for_bash(tool_input.get("command", ""))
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
