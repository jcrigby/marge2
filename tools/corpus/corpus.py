"""How many real automations Marge loads, and what the others need.

Takes the automations from Home Assistant configurations and from its
documentation, leaves out those Home Assistant's own schema refuses, and
gives the rest to Marge. Nothing of theirs is kept in this repository.

    oracle/.cache/ha-<version>/venv/bin/python -I tools/corpus/corpus.py \\
        [--markdown] NAME=DIRECTORY ...

Marge gives one reason for each automation it leaves out. To find them all,
each trigger, condition, action and option is also tried alone.
"""
import asyncio
import collections
import copy
import json
import logging
import os
import re
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

import yaml
from homeassistant.components.automation.config import PLATFORM_SCHEMA
from homeassistant.core import HomeAssistant

ROOT = Path(__file__).resolve().parents[2]
KEYS = {"id", "alias", "description", "initial_state", "mode", "max", "max_exceeded", "trigger", "triggers",
        "condition", "conditions", "action", "actions", "variables", "trigger_variables", "trace", "hide_entity"}


class Loader(yaml.SafeLoader):
    """`!secret`, `!include` and the like are read as text."""


Loader.add_multi_constructor("!", lambda loader, tag, node: f"{tag} {getattr(node, 'value', '')}"[:60])


def automations(value):
    """The automations anywhere in a document."""
    if isinstance(value, dict):
        if value.keys() & {"trigger", "triggers"} and value.keys() & {"action", "actions"} and value.keys() <= KEYS:
            yield value
        elif "blueprint" not in value:
            for v in value.values():
                yield from automations(v)
    elif isinstance(value, list):
        for v in value:
            yield from automations(v)


def blueprint_uses(value):
    if isinstance(value, dict):
        return ("use_blueprint" in value) + sum(map(blueprint_uses, value.values()))
    return sum(map(blueprint_uses, value)) if isinstance(value, list) else 0


def documents(directory, markdown):
    """The YAML texts under a directory; for documentation, its examples."""
    for path in sorted(directory.rglob("*.markdown" if markdown else "*.y*ml")):
        if ".git" in path.parts or not path.is_file():
            continue
        text = path.read_text(errors="replace")
        if not markdown:
            yield text
            continue
        text = re.sub(r"\{% (end)?raw %\}", "", text)
        yield from re.findall(r"^```yaml[^\n]*\n(.*?)^```", text, re.S | re.M)
        for example in re.findall(r"\{% example %\}\n(.*?)\{% endexample %\}", text, re.S):
            for body in re.findall(r"^automation: \|\n((?:  .*\n|\n)*)", example, re.M):
                yield body


async def gather(directory, markdown):
    # The schema takes templates only in an event loop with a Home Assistant.
    HomeAssistant(tempfile.gettempdir())
    found, seen, blueprints, refused = [], set(), 0, 0
    for text in documents(directory, markdown):
        try:
            values = list(yaml.load_all(text, Loader))
        except (yaml.YAMLError, ValueError, TypeError):
            continue
        blueprints += sum(map(blueprint_uses, values))
        for value in automations(values):
            text = json.dumps(value, default=str)
            if text in seen:
                continue
            seen.add(text)
            try:
                PLATFORM_SCHEMA(copy.deepcopy(value))
            except Exception:  # noqa: BLE001  whatever the schema raises, it refuses
                refused += 1
                continue
            found.append(json.loads(text))
    return found, blueprints, refused


# How older configurations spell things, which Home Assistant still takes.
RENAMED = {"trigger": "triggers", "condition": "conditions", "action": "actions"}
NESTED = {"sequence": "action", "then": "action", "else": "action", "default": "action", "parallel": "action",
          "if": "condition", "while": "condition", "until": "condition", "conditions": "condition"}


def as_list(v):
    return v if isinstance(v, list) else [] if v is None else [v]


def respelled(kind, piece):
    """A piece in today's spelling, by which the rest looks at it."""
    piece = dict(piece)
    for before, after, of in (("platform", "trigger", "trigger"), ("service", "action", "action"),
                              ("data_template", "data", "action")):
        if kind == of and before in piece and after not in piece:
            piece[after] = piece.pop(before)
    if kind == "action" and "entity_id" in piece and "action" in piece:
        piece["target"] = {**(piece.get("target") or {}), "entity_id": piece.pop("entity_id")}
    return piece


def templated(value):
    if isinstance(value, dict):
        return any(map(templated, value.values()))
    if isinstance(value, list):
        return any(map(templated, value))
    return isinstance(value, str) and ("{{" in value or "{%" in value)


def pieces(automation):
    """Reasons read off the shape, and entries to try alone."""
    reasons, tries = [], []
    held = {}
    for key, value in automation.items():
        key = RENAMED.get(key, key)
        if key in RENAMED.values():
            held[key] = as_list(value)
        elif key != "alias":
            tries.append({"alias": "x", key: value})
    if "alias" not in automation:
        reasons.append("no alias")

    def visit(kind, piece):
        if isinstance(piece, str):
            reasons.append(f"a template as the whole {kind}")
            return
        if not isinstance(piece, dict):
            tries.append({"alias": "x", kind + "s": [piece]})
            return
        if kind == "action" and "condition" in piece:
            reasons.append("a condition among the actions")
            return visit("condition", piece)
        piece = respelled(kind, piece)
        if kind == "action" and templated([piece.get("data"), piece.get("target")]):
            reasons.append("templates in an action's data or target")
        inner = False
        for word in ("choose", "if", "repeat", "parallel", "sequence"):
            if kind == "action" and word in piece:
                inner = True
                reasons.append(f"`{word}`")
                parts = as_list(piece[word]) if word in ("choose", "repeat") else []
                for part in [piece, *parts]:
                    if isinstance(part, dict):
                        for key, of in NESTED.items():
                            for one in as_list(part.get(key)):
                                visit(of, one)
                break
        if kind == "condition" and piece.get("condition") in ("and", "or", "not"):
            inner = True
            reasons.append(f"condition `{piece['condition']}`")
            for one in as_list(piece.get("conditions")):
                visit("condition", one)
        if not inner:
            tries.append({"alias": "x", kind + "s": [piece]})

    for key, kind in (("triggers", "trigger"), ("conditions", "condition"), ("actions", "action")):
        for piece in held.get(key, []):
            visit(kind, piece)
    return reasons, tries


def short(reason):
    """One reason for all that lack the same thing."""
    if re.match(r"action `(data|data_template|target|entity_id)` with a template", reason) or "templates in an action" in reason:
        return "templates in an action's data or target"
    if reason.startswith(("a template as the whole condition", "condition `template`")):
        return "template conditions"
    if m := re.match(r"action (\w+)\.(\w+): no such service", reason):
        return f"actions of `{m[1]}.*`"
    if "has a template" in reason or "template" in reason or "{{" in reason or "{%" in reason:
        return "a template: " + re.sub(r'["\'{].*', "…", reason)
    reason = re.sub(r"^trigger `(\w+)\.\w+`", r"trigger `\1.*`", reason)
    reason = re.sub(r"^condition `(\w+)\.\w+`", r"condition `\1.*`", reason)
    reason = re.sub(r"\"[^\"]*\"|\{.*\}|\[.*\]|\b\d[\d.:]*", "…", reason)
    return re.sub(r"\s+", " ", reason)


def ask_marge(entries):
    """What Marge says of each entry: None, or why it is left out."""
    with tempfile.TemporaryDirectory(prefix="marge-corpus-") as work:
        said = [None] * len(entries)
        begin = 0
        while begin < len(entries):
            # The file may be 4 MiB; JSON is YAML.
            end, size = begin, 0
            while end < len(entries) and size < 3_000_000:
                size += len(json.dumps(entries[end])) + 4
                end += 1
            Path(work, "automations.yaml").write_text(
                "".join(f"- {json.dumps(e, ensure_ascii=False)}\n" for e in entries[begin:end]))
            with socket.socket() as s:
                s.bind(("127.0.0.1", 0))
                port = s.getsockname()[1]
            with open(Path(work, "log"), "w+") as log:
                marge = subprocess.Popen(
                    [ROOT / "target/release/marge"], stderr=log, stdout=log,
                    env={"MARGE_TOKEN": "t", "MARGE_HTTP_PORT": str(port), "MARGE_CONFIG_DIR": work,
                         "MARGE_LOG": "warn", "MARGE_LOG_FORMAT": "json"})
                while marge.poll() is None:
                    try:
                        request = urllib.request.Request(f"http://127.0.0.1:{port}/api/", headers={"Authorization": "Bearer t"})
                        urllib.request.urlopen(request).close()
                        break
                    except OSError:
                        time.sleep(0.02)
                if marge.poll() is not None:
                    log.seek(0)
                    sys.exit(f"Marge ended: {log.read()[-2000:]}")
                marge.terminate()
                marge.wait()
                log.seek(0)
                for line in log:
                    fields = json.loads(line)
                    fields = fields.get("fields", fields)
                    if fields.get("message") == "automation not loaded":
                        said[begin + fields["entry"] - 1] = fields["error"]
            begin = end
        return said


def main():
    logging.disable()
    markdown = False
    sources = {}
    for arg in sys.argv[1:]:
        if arg == "--markdown":
            markdown = True
            continue
        name, directory = arg.split("=", 1)
        sources[name] = asyncio.run(gather(Path(directory), markdown))
        markdown = False
    rows = []  # source, reasons
    for name, (found, blueprints, refused) in sources.items():
        looked = [pieces(a) for a in found]
        answers = iter(ask_marge([*found, *(t for _, tries in looked for t in tries)]))
        whole = [next(answers) for _ in found]
        for automation, said, (reasons, tries) in zip(found, whole, looked):
            needs = set(map(short, reasons)) | {short(r) for r in [next(answers) for _ in tries] if r}
            if said and not needs:
                needs = {short(said)}
            if not said and needs:
                sys.exit(f"loads, but its parts do not: {needs} {json.dumps(automation)}")
            rows.append((name, frozenset(needs)))
        loads = sum(not w for w in whole)
        print(f"{name}: {loads} of {len(found)} load; {refused} more refused by Home Assistant's schema, "
              f"{blueprints} made from blueprints")
    for title, chosen in (("configurations", [r for n, r in rows if n != "documentation"]),
                          ("documentation", [r for n, r in rows if n == "documentation"])):
        if chosen:
            rank(title, chosen)


def rank(title, rows):
    blocked = [set(r) for r in rows if r]
    count = collections.Counter(n for r in blocked for n in r)
    print(f"\n{title}: {len(rows) - len(blocked)} of {len(rows)} load. Each row is the next thing most worth having:")
    print("the automations that need it, and how many of all load once it and those above it are there.\n")
    done = len(rows) - len(blocked)
    for _ in range(int(os.environ.get("ROWS", 40))):
        # An automation counts for more the less else it needs.
        worth = collections.Counter()
        for r in blocked:
            for n in r:
                worth[n] += 1 / len(r)
        if not worth:
            break
        best = max(worth, key=lambda n: (worth[n], n))
        for r in blocked:
            r.discard(best)
        done += sum(not r for r in blocked)
        blocked = [r for r in blocked if r]
        print(f"{count[best]:5}  {100 * done / len(rows):5.1f}%  {best[:150]}")


main()
