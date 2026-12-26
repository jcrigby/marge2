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

import jinja2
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
        if not isinstance(piece, dict):
            tries.append({"alias": "x", kind + "s": [piece]})
            return
        if kind == "action" and "condition" in piece:
            reasons.append("a condition among the actions")
            return visit("condition", piece)
        piece = respelled(kind, piece)
        if kind == "action" and templated([piece.get("data"), piece.get("target")]):
            # A template Marge refuses hides whether it has the service.
            tries.append({"alias": "x", "actions": [{"action": piece.get("action"), "data": {}}]})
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


def texts(value):
    """Every text in a value but those under a trigger, whose templates are
    rendered again whenever something they read changes."""
    if isinstance(value, dict):
        for key, v in value.items():
            if key not in ("trigger", "triggers", "wait_template", "wait_for_trigger"):
                yield from texts(v)
    elif isinstance(value, list):
        for v in value:
            yield from texts(v)
    elif isinstance(value, str):
        yield value


JINJA = jinja2.Environment(extensions=["jinja2.ext.loopcontrols", "jinja2.ext.do"])


def path(node):
    """`trigger.to_state.state` as text; None for anything but names."""
    if isinstance(node, jinja2.nodes.Name):
        return node.name
    if isinstance(node, jinja2.nodes.Getattr) and (base := path(node.node)):
        return f"{base}.{node.attr}"
    return None


def template_needs(source):
    """The functions, filters, tests, statements and variables of a template."""
    n = jinja2.nodes
    try:
        tree = JINJA.parse(source)
    except jinja2.TemplateError:
        return {"does not parse alone"}
    needs, inner = set(), set()
    own = {x.name for x in tree.find_all(n.Name) if x.ctx in ("store", "param")}
    for node in tree.find_all(n.Node):
        if id(node) in inner:
            continue
        match node:
            case n.Call(node=n.Name(name=name)) if name not in own:
                inner.add(id(node.node))
                needs.add(f"{name}()")
            case n.Call(node=n.Getattr(attr=attr)):
                needs.add(f"method .{attr}()")
            case n.Filter():
                needs.add(f"filter {node.name}")
            case n.Test() if node.name not in ("true", "false", "none", "defined"):
                needs.add(f"test {node.name}")
            case n.For():
                needs.add("{% for %}")
            case n.Macro() | n.Import() | n.FromImport():
                needs.add("{% macro %} or {% import %}")
            case n.Getattr() | n.Name(ctx="load"):
                whole = path(node)
                if whole is None or whole.split(".")[0] in own | {"loop"}:
                    continue
                inner.update(id(x) for x in node.find_all((n.Getattr, n.Name)))
                first, *rest = whole.split(".")
                if first == "states":
                    needs.add("states.domain.name" if len(rest) > 1 else "states.domain")
                elif first in ("trigger", "this", "wait", "repeat"):
                    needs.add(".".join([first, *rest[:2]]))
                else:
                    needs.add("a variable given to it (`variables:`, `response_variable:`, a name not set)")
    return needs


ENTITY = re.compile(r"\b([a-z_]+)\.[a-z0-9_]+\b")


def entity_domains(value, under=None):
    """The domains of the entities named outside templates, once for each entity."""
    if isinstance(value, dict):
        return set().union(*(entity_domains(v, k) for k, v in value.items()))
    if isinstance(value, list):
        return set().union(*(entity_domains(v, under) for v in value))
    if under == "entity_id" and isinstance(value, str) and not templated(value):
        return {e.strip().lower() for e in value.split(",") if ENTITY.fullmatch(e.strip().lower())}
    return set()


# What Marge has over MQTT, and what Home Assistant's MQTT integration can
# make besides.
HAS = {"binary_sensor", "sensor", "switch", "light", "number", "select", "automation"}
COULD = {"alarm_control_panel", "button", "camera", "climate", "cover", "device_tracker", "event", "fan", "humidifier",
         "image", "lawn_mower", "lock", "scene", "siren", "text", "update", "vacuum", "valve", "water_heater"}


def short(reason):
    """One reason for all that lack the same thing."""
    if "@ data[" in reason and "required key" in reason:
        return None  # of an action tried without its data
    if m := re.match(r"(?:action \S+: (?:data|data_template|target)|template condition): (.*)", reason, re.S):
        return "a template: " + re.sub(r"[\"'{].*| \(in .*", "…", m[1], flags=re.S)
    if m := re.match(r"action (\w+)\.(\w+): no such service", reason):
        return f"actions of `{m[1]}.*`"
    if "{{" in reason or "{%" in reason:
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
            needs.discard(None)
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
            look_inside(title, [a for n, (found, *_) in sources.items()
                                if (n == "documentation") == (title == "documentation") for a in found])


def look_inside(title, found):
    """What the templates use, and what entities are named."""
    rows, count, held = [], 0, []
    for automation in found:
        sources = [t for t in texts(automation) if "{{" in t or "{%" in t]
        count += len(sources)
        if sources:
            rows.append(frozenset().union(*map(template_needs, sources)))
            held.append(sources)
    said = iter(ask_marge([{"alias": "x", "conditions": [{"condition": "template", "value_template": t}]} for t in sum(held, [])]))
    taken = [[next(said) is None for _ in sources] for sources in held]
    print(f"\n{title}: {count} templates outside triggers, in {len(rows)} automations; "
          f"Marge takes {sum(map(sum, taken))} of them, and all in {sum(map(all, taken))} automations")
    rank(f"{title}, templates", rows, "have all their templates need")
    kinds = collections.Counter()
    named = collections.Counter()
    for automation in found:
        entities = entity_domains(automation)
        domains = {e.split(".")[0] for e in entities}
        named.update(e.split(".")[0] for e in entities)
        kinds["none named" if not domains else "all in domains Marge has" if domains <= HAS
              else "all in those or others MQTT can make" if domains <= HAS | COULD else "some in no MQTT domain"] += 1
    print(f"\n{title}, entities named in {len(found)} automations: "
          + "; ".join(f"{k}: {v}" for k, v in kinds.most_common()))
    print("  " + ", ".join(f"{d} {n}" for d, n in named.most_common(25)))


def rank(title, rows, verb="load"):
    blocked = [set(r) for r in rows if r]
    count = collections.Counter(n for r in blocked for n in r)
    print(f"\n{title}: {len(rows) - len(blocked)} of {len(rows)} {verb}. Each row is the next thing most worth having:")
    print(f"the automations that need it, and how many of all {verb} once it and those above it are there.\n")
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
