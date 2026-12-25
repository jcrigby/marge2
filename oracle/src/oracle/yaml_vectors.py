"""Write test vectors for Marge's YAML reader by running the oracle's own.

Run with the oracle's Python, which has Home Assistant installed:

    oracle/.cache/ha-<version>/venv/bin/python -I oracle/src/oracle/yaml_vectors.py OUT.json

which writes OUT_sample.json beside it, a few hundred of the same.

Each vector is a text and what homeassistant.util.yaml makes of it: null if
it refuses it, "empty", "other", or a list whose entries are {"value": v},
or {} for a value that JSON does not hold. A third item, "second loader",
marks a text that PyYAML's loader on libyaml refuses and its own reads.
"""

import json
import logging
import math
import random
import sys
from io import StringIO

import yaml
from homeassistant.const import __version__
from homeassistant.util.yaml import parse_yaml

SCALARS = """
~ null Null NULL nULL y Y n N yes Yes YES yEs no No NO true True TRUE tRUE false False FALSE on On ON oN off Off OFF
0 00 0_ 07 08 010 -010 +010 0o10 0x1F 0X1F 0x_f 0x_ 0xg 0b101 0b_1 0b2 0b_ -0b11 -0 +0 -5 +5 --5 1_000 _1 1__0 1_ 12e3
9223372036854775807 9223372036854775808 18446744073709551615 18446744073709551616 -9223372036854775808
-9223372036854775809 0xffffffffffffffff 01777777777777777777777 1:59 1:60 0:30 00:30 05:30 10:30 10:30:00 05:30:00
1:2:3 1:02:03 23:59:59 24:00 190:20:30 -1:30 +1:30 1_0:30 10:3_0 1:30: :30 10:300 10:30.5 1:30:15.25 0:30.5 05:30.
99999999999999999999:30 1.5 1. .5 -.5 +.5 -1.5 +1.5 1.5e3 1.5e+3 1.5e-3 1.5E+3 1e3 1e+3 1.e+3 .5e+3 .5e3 1_0.5_0 1._5
._5 1.2.3 1.5e+ 1.5e+400 1.5e-400 0.1 -0.0 100.0 123456789.123456789 .inf -.inf +.INF .Inf .iNF .nan .NaN .NAN -.nan
2026-12-24 2026-12-4 2026-1-1 2026-13-45 2026-12-24T10:30:00 2026-12-24t10:30:00Z 2026-12-24T10:30 2026-1-1T1:30:00
2026-12-24T10:30:00.5+01:00 2026-12-24T10:30:00-5 2026-12-24T10:30:00+0100 2026-12-24T10:30:00. 26-12-24
<< = == - -- --- ... a a-b a:b a#b @a `a %a !a !!str !!str&a !!int !!str:x a,b [a] {a} | > ? ?a :a & * &a *a
""".split() + ["2026-12-24 10:30:00", "2026-12-24  10:30:00 Z", "2026-12-24 10:30:00 +1", "2026-12-24 10:30:00 1",
               "10:30 # note", "10:30# note", "on # note", "!!str 10:30", "!!str on", "! on", "! 10:30", "! 'on'", "! '='", '! "10:30"', "!", "!!int '1:75'", "!!int '5'",
               "!!float 5", "!!bool on", "!!null x", "!!binary aGk=", "!!timestamp 2026-12-24", "!!set {a, b}",
               "!!omap [a: 1]", "!secret x", "!include x.yaml", "!input x", "!other x",
               "!!seq [1]", "!!map {a: 1}", "!!map [1]", "!!str [1]", "!!python/none x", "a b  c", "it's", "{{ x }}",
               "'{{ x }}'", "\"{{ x }}\"", "{{ states('a.b') }}", "'it''s'", '"a\\tb\\u00e9\\x41\\n"', "'a\\tb'", '"a\\qb"',
               "°C", "21 °C", "é", "日本", "a: b", "a :b", "a : b", "{a: 1, b}", "{a, a: 2}", "[1, [2, 3], {a: [4]}]", "[1,, 2]",
               "[1, 2,]", "{a: 1,}", "[a, b", "'a", '"a', "a]", "a}", "[a: 1, b: 2]", "{a:1}", "{a:1, b: 2}", "[a:1]",
               '{"a":1}', "{'a':1}", "[10:30, 05:30, on]", "{on: off}", "{1: 2}", "{a: on, a: off}"]
DOCUMENTS = [
    "", "\n", "# only a note\n", "---\n", "---\n...\n", "...\n", "~", "null\n", "a: 1\n", "text\n", "5\n", "on\n", "[]", "{}",
    "[1, 2]\n", "--- [1]\n", "---\n- 1\n---\n- 2\n", "---\n- 1\n...\n", "- 1\n...\n- 2\n", "- 1\n---\n", "%YAML 1.1\n---\n- on\n",
    "%YAML 1.2\n---\n- on\n", "%TAG !e! tag:e,2000:\n---\n- !e!x y\n", "%FOO bar\n---\n- 1\n", "\ufeff- 1\n",
    "\ufeff- 1\n- 2\n", "\ufeffa: 1\nb: 2\n", "- 1\n\ufeff- 2\n", "\ufeff# note\n- a: 1\n  b: 2\n- c\n", "\ufeff", "\ufeff---\n- 1\n- 2\n",
    "- |\n  a", "- a: >-\n    b\n    c", "- |+\n  a", "- a: |\n    b\n  c: >\n    d", "- [!a, 1]\n", "- \"abc\\",
    "- [a:, b]\n", "- {entity_id:[light.a]}\n", "- >-\n  \t\n  b\n", "- [?]\n", "%OTHER 1\n---\n- on\n", "- \"\\ud83d\"\n",
    "- 1\n- 2", "- 1\r\n- a: 2\r\n  b: 3\r\n", "- a: 1\n  b: 2\n- c:\n    - 3\n    - 4\n", "- a:\n  - 1\n  - 2\n  b: 3\n",
    "- a: 1\n b: 2\n", "- a: 1\n   b: 2\n", "-1\n", "-\n", "-\n-\n", "- \n- a:\n- b:\n  c:\n", "- - 1\n  - 2\n- - - 3\n",
    "- a: 1\n\tb: 2\n", "-\ta\n", "- a:\t1\n", "- a: 1 \t# note\n", "- |\n  a\n   b\n\n  c\n\n", "- |-\n  a\n  b\n\n", "- |+\n  a\n\n",
    "- >\n  a\n  b\n\n  c\n   d\n  e\n", "- >-\n  a\n  b\n", "- >+\n  a\n\n", "- |2\n    a\n   b\n", "- |\n  on\n", "- |\n", "- >\n\n",
    "- |\n  {{ a }}\n  {% if b %}\n    c\n  {% endif %}\n- d\n", "- a: >-\n    {{ x\n    + 1 }}\n  b: 2\n", "- |\n a\n b\n",
    "- a\n  b\n  c\n", "- a\n\n  b\n", "- 10\n  :30\n", "- 'a\n  b\n\n  c'\n", '- "a\n  b \\\n  c"\n', "- a: b\n    c\n  d: e\n",
    "- &a 10:30\n- *a\n", "- &a {b: 1, c: 2}\n- *a\n- {<<: *a, c: 3, d: 4}\n- {c: 3, <<: *a}\n",
    "- &a {b: 1}\n- &c {b: 2, d: 3}\n- <<: [*a, *c]\n  e: 4\n- {<<: *a, <<: *c}\n- {'<<': *a}\n",
    "- &a {b: 1}\n- &c {<<: *a, b: 2, d: 3}\n- {<<: *c}\n", "- {<<: 1}\n", "- {<<: [1]}\n", "- {<<: {a: 1}, b: 2}\n", "- {<<: }\n",
    "- {<<: []}\n", "- *nope\n", "- &a 1\n- &a 2\n- *a\n", "- &a\n- *a\n", "- a: &x 1\n  b: *x\n", "- {=: 1}\n", "- {a: =}\n",
    "- ? a\n  : 1\n", "- ? [a]\n  : 1\n", "- ? a\n", "- {? a : 1}\n", "- {[a]: 1}\n", "- 'a': 1\n  \"b\": 2\n", "- on: 1\n", "- 'on': 1\n",
    "- a: 1\n  a: 2\n  b: 3\n  a: 4\n", "- a: {1: 2}\n  a: 3\n", "- ~: 1\n", "- : 1\n", "- 1.5: a\n", "- 10:30: a\n", "- a: - 1\n", "- a: b: c\n", "- {a: b: c}\n",
    "- a: 'b' c\n", "- [a, b]: c\n", "- a:b: c\n", "- a: b:\n", "- a #b\n", "- a: #b\n", "- a: '#b'\n", "a:\n- 1\n", "- 1\na: 2\n",
    "- [a,\n  b,\n  c]\n", "- [a,\nb]\n", "- {a: 1,\n  b: 2\n  }\n", "- {\n  a: 1\n}\n", "- [\n  a # n\n  , b]\n", "- a: [\n  ]\n",
    "- \x01\n", "- \"\\x01\"\n", "- a\x85b\n", "- a\u2028b\n", "- a\x7fb\n", "- 'a\x00b'\n", "- a\xa0b\n", "- \"\\ud83d\\ude00\"\n", "- \U0001f600\n",
    "- - a: 1\n    b: 2\n  - c\n", "- !!str\n- !!str\n  a\n", "- !!map\n  a: 1\n", "- !!seq\n  - 1\n", "- !x\n  a: 1\n", "- !!str &a on\n- *a\n",
    "- id: '1'\n  alias: A\n  triggers:\n  - trigger: time\n    at: 10:30:00\n  actions:\n  - delay: 10:30\n  - action: light.turn_on\n"
    "    target: {entity_id: light.a}\n    data:\n      brightness: 0x10\n",
]
NUMBERISH = "0123456789+-._:eExXbf"
WORDS = ["on", "off", "yes", "no", "null", "~", "10:30", "05:30:00", "1.5", "007", "x y", "it's", 'say "hi"', "a: b", "#a", "- a", "",
         " a ", "a\nb", "a\n\nb\n", "{{ x }}", "°C", "=", "<<", "2026-12-24", "!x", "&x", "*x", "[a", "a,b", "%", "@a", "tab\tbed", 5, -3, 1.5, 0,
         True, False, None, 1e300, 2.5e-7, 2 ** 63, 2 ** 64]


def held(value):
    """`value` as JSON holds it; a ValueError if it does not."""
    if value is None or isinstance(value, bool):
        return value
    if isinstance(value, str):
        value.encode()  # half a character, "\\ud83d", is a ValueError
        return str(value)
    if isinstance(value, int):
        if -(2 ** 63) <= value < 2 ** 64:
            return value
    elif isinstance(value, float):
        if math.isfinite(value):
            return value
    elif isinstance(value, list):
        return [held(v) for v in value]
    elif isinstance(value, dict) and all(isinstance(k, str) for k in value):
        return {str(k): held(v) for k, v in value.items()}
    raise ValueError(type(value))


def entry(value):
    try:
        return {"value": held(value)}
    except ValueError:
        return {}


def read(text):
    try:
        loaded = parse_yaml(StringIO(text))
    except Exception:  # not only its own errors: `0x_`, say, is a ValueError
        return None
    if loaded is None:
        return "empty"
    return [entry(v) for v in loaded] if isinstance(loaded, list) else "other"


def by_second_loader(text):
    """Whether PyYAML on libyaml, the loader the oracle tries first, refuses
    the text's grammar."""
    try:
        for _ in yaml.parse(text, Loader=yaml.CSafeLoader):
            pass
    except yaml.YAMLError:
        return True
    return False


def automations(rng) -> str:
    """A file like the ones people write: whole automations, with the
    layouts, notes, block texts and anchors that turn up together."""
    step = rng.choice([2, 2, 4])
    end = rng.choice(["\n", "\n", "\n", "\r\n"])
    lines = rng.choice([[], [], ["# Automations"], ["---"], ["", "# Hall", ""]])
    pad = lambda n: " " * n
    note = lambda: rng.choice(["", "", "", "  # note", " # it's: a note"])
    entity = lambda: rng.choice(["light", "switch", "sensor"]) + "." + rng.choice(["hall", "porch_2", "bed_room"])
    text = lambda: rng.choice(["'Hall: on at dusk'", "'it''s'", '"tab\\t\\u00e9"', "Lights on", "\"on\"", "on", "21 °C", "'10:30'", "10:30", "a #b", "é"])
    anchors = []

    def value(n, depth):
        kind = rng.randrange(9)
        if kind == 0:
            mark = rng.choice(["|", ">", "|-", ">-", "|+", ">+"])
            body = rng.choice([["{{ states('sensor.x')", "   | float > 20 }}"], ["{% if a %}", "  b: c", "", "{% endif %}"], ["One line."], ["# not a note", "", "", "end"]])
            return " " + mark + note(), [(pad(n + step) + b) if b else rng.choice(["", pad(n)]) for b in body]
        if kind == 1:
            return " [" + ", ".join(rng.choice([entity(), "1", "on", "'x, y'"]) for _ in range(rng.randint(0, 3))) + "]" + note(), []
        if kind == 2:
            return " {entity_id: " + entity() + rng.choice(["", ", for: 10:30", ", to: on", ", to: 'on'"]) + "}" + note(), []
        if kind == 3:
            return " [" + entity() + ",", [pad(n + rng.choice([0, step])) + entity() + rng.choice(["", ","]), pad(n + rng.choice([0, step])) + "]"]
        if kind == 4 and depth:
            return note(), mapping(n + step, depth - 1)
        if kind == 5 and depth:
            return note(), sequence(n + rng.choice([0, step]), depth - 1)
        if kind == 6 and anchors:
            return " *" + rng.choice(anchors), []
        return " " + rng.choice([text(), text(), "00:05:00", "5", "1.5", "0x10", "010", "true", "off", "", "~"]) + note(), []

    def mapping(n, depth):
        out = []
        for key in rng.sample(["entity_id", "to", "for", "at", "data", "target", "value_template", "message", "above", "'on'", "on"], rng.randint(1, 4)):
            first, rest = value(n, depth)
            out += [pad(n) + key + ":" + first, *rest]
            if rng.random() < 0.1:
                out.append(rng.choice(["", pad(n) + "# note", "# note"]))
        return out

    def sequence(n, depth):
        out = []
        for _ in range(rng.randint(1, 3)):
            if depth and rng.random() < 0.7:
                gap = rng.choice([1, 1, 1, 3])
                inside = mapping(n + 1 + gap, depth - 1)
                out += [pad(n) + "-" + inside[0][n + 1:], *inside[1:]]
            else:
                out.append(pad(n) + "- " + text() + note())
        return out

    if rng.random() < 0.05:
        lines.append(rng.choice(["- alias: Hall: on at dusk", "- alias: {{ x }}", "-  a: 1\n  b: 2", "- a:\n\tb: 1"]))
    for i in range(rng.randint(1, 3)):
        lines += [f"- id: '{rng.randrange(10 ** 12)}'", f"  alias: {text()}"]
        if rng.random() < 0.5:
            lines.append("  description:" + rng.choice(["", " ''", " " + text(), " a long one", " >"]))
            if lines[-1].endswith("one"):
                lines.append(rng.choice(["    that goes on", "   : and on", "    # with a note"]))
            elif lines[-1].endswith(">"):
                lines += ["    folded", "    text"]
        for key in ("triggers", "conditions", "actions"):
            if rng.random() < 0.2:
                lines.append(f"  {key}: []" + note())
                continue
            anchor = f" &a{i}{key[0]}" if rng.random() < 0.3 else ""
            lines += [f"  {key}:{anchor}" + note(), *sequence(rng.choice([2, 2 + step]), 3)]
            if anchor:
                anchors.append(anchor[2:])
        lines.append("  mode: " + rng.choice(["single", "restart"]))
        lines += rng.choice([[], [], [""], ["", "# next"]])
    return rng.choice(["", "", "", "\ufeff"]) + end.join(lines) + rng.choice([end, end, ""])


def damaged(rng, texts) -> str:
    """One or two of the texts, with one to six random edits."""
    text = list(rng.choice(texts) + (rng.choice(texts) if rng.random() < 0.5 else ""))
    for _ in range(rng.randint(1, 6)):
        at, what = rng.randint(0, len(text)), rng.randrange(3)
        text[at:at + (what > 0)] = "" if what == 1 else rng.choice("!!&*[]{},:-?|>#%@`'\"\\ \n\n\t<=~ab01.é")
    return "".join(text)


def main(out: str) -> None:
    logging.disable()
    rng = random.Random(6)

    def grown(depth: int):
        kind = rng.random()
        if depth == 0 or kind < 0.4:
            return rng.choice(WORDS)
        if kind < 0.6:
            return [grown(depth - 1) for _ in range(rng.randint(0, 3))]
        return {f"{rng.choice('abcxyz')}{rng.choice(['', '_1', ' b', '-c'])}": grown(depth - 1) for _ in range(rng.randint(0, 4))}

    texts = list(DOCUMENTS)
    for s in SCALARS:
        texts += [f"- {s}\n", f"- a: {s}\n  b: 1\n", f"- [{s}, 1]\n", f"- '{s}'\n"]
    for _ in range(9000):
        texts.append("- " + "".join(rng.choice(NUMBERISH) for _ in range(rng.randint(1, 7))) + "\n")
    for _ in range(3000):
        n = [str(rng.choice([0, 1, 5, 9, 10, 23, 59, 60, 99, "05", "00"])) for _ in range(rng.randint(2, 4))]
        texts.append(f"- {rng.choice(['', '', '-', '+'])}{':'.join(n)}{rng.choice(['', '', '', '.', '.5', '.25_'])}\n")
    for _ in range(3000):
        texts.append(yaml.safe_dump([grown(4) for _ in range(rng.randint(1, 3))], sort_keys=False, allow_unicode=rng.random() < 0.5,
                                    default_flow_style=rng.choice([None, True, False]), width=rng.choice([20, 80]),
                                    default_style=rng.choice([None, None, None, "'", '"', "|", ">"])))
    whole = [automations(rng) for _ in range(400)]
    texts += whole
    # Pieces of whole files, so that the damage falls on small texts too.
    small = [t for t in dict.fromkeys(texts) if len(t) < 200]
    texts += [damaged(rng, small) for _ in range(6000)] + [damaged(rng, whole) for _ in range(400)]
    vectors = []
    for t in dict.fromkeys(texts):
        value = read(t)
        vectors.append([t, value] + (["second loader"] if value is not None and by_second_loader(t) else []))
    # A few to read under Miri, which is thousands of times slower.
    chosen = set(DOCUMENTS) | set(rng.sample(small, 150)) | set(rng.sample(whole, 6))
    sample = [v for v in vectors if v[0] in chosen]
    broken = [v for v in vectors if v[0] not in chosen and len(v[0]) < 300]
    sample += rng.sample(broken[-5000:], 150)
    for name, rows in ((out, vectors), (out.replace(".json", "_sample.json"), sample)):
        with open(name, "w") as f:
            json.dump({"home_assistant": __version__, "yaml": rows}, f, indent=0, separators=(",", ":"))
    print(len(vectors), "vectors,", sum(v[1] is None for v in vectors), "refused,",
          sum(len(v) == 3 for v in vectors), "read by the second loader alone")


main(sys.argv[1])
