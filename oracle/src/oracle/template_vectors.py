"""Write test vectors for Marge's MQTT templates by rendering them on the oracle.

Run with the oracle's Python, which has Home Assistant installed:

    oracle/.cache/ha-<version>/venv/bin/python -I oracle/src/oracle/template_vectors.py OUT.json

Each case is rendered the way the MQTT integration renders it: value
templates through MqttValueTemplate with the payload and a default, as
sensors and lights do, command templates
through MqttCommandTemplate with a value and extra variables. Neither is
tied to an entity, so `this`, `entity_id` and `name` are not set; Marge
refuses templates that use them. The output is the rendered text, or null
where rendering fails and the message would be ignored. (Availability
templates have no default: a failure there passes the payload through.)

Where the oracle prints a Python object such as a bound method, whose text
holds a memory address, the output is written as PYTHON_OBJECT: Marge must
refuse to render those.
"""

import asyncio
import json
import random
import re
import sys
import tempfile

from homeassistant.components.mqtt.models import MqttCommandTemplate, MqttValueTemplate, PayloadSentinel
from homeassistant.core import HomeAssistant
from homeassistant.helpers import template

NUMBERS = ["0", "1", "-1", "7", "41.5", "2.5", "3.5", "-2.5", "0.125", "1e3", "1E-2", "12.345678", "100", "255",
           "1.0", "-0.0", "inf", "nan", "  42  ", "4_2", "0x1A", "007", "+5", "5.", ".5", "1,5", "abc", "", "true",
           "None", "1/2", "99999999999999999999", "2.675", "0.5", "1.5", "-1.5"]
JSONS = ['{"a": 1}', '{"a": 2.5, "b": "x"}', '{"a": "7"}', '{"a": null}', '{"a": true}', '{"a": [1, 2, 3]}',
         '{"a": {"b": 1}}', '{"a": "on", "level": 50}', '{"level": 0.5}', '{"level": "12"}', '[1, 2]', '"text"',
         '3', '{"a": -0.5}', '{"a": 1e2}', '{}', 'not json',
         '{"a": [1, 2.5, true, null, "x", 1e-7]}', '{"a": "abc"}', '{"a": {"k": 1, "j": [2]}}',
         '{"a": [[1, 2], {"b": "c"}]}', '{"a": 10, "b": 4}', '{"a": 10, "b": 0}', '{"a": 1, "b": 0.0}',
         r'{"b": "caf\u00e9 <&> \u2603 \ud83d\ude00 \u007f tab\t", "z": 1, "a": 2}',
         '{"a": "0x1f"}', '{"a": 2.675}', '{"a": 0.125}', '{"a": -2.5}', '{"a": 1e16}', '{"a": 123456789012}',
         '{"a": false}', '{"a": ""}', '{"a": 9007199254740993}', '{"level": 7.5, "a": 3}',
         '{"a": {"b": [1, 2]}}', '{"real": 5, "a": 1}', '{"items": 3}', '{"count": 2, "a": [3, 4]}',
         '{"a": "a long text with several words in it"}', '{"a": "caf\\u00e9 \\ud83d\\ude00"}',
         '{"a": [1, 2, 3, 4, 5, 6]}', '{"b": 2}', '[]', '["a", "b"]', '{"": 1, "a": 0}',
         '{"color_options": {"execute_if_off": true}}', '{"a": "text with \'quote\'"}',
         '{"a": [1, 2], "b": [3]}']
NUMBERS += ["0x1f", "0X1F", "0x_1f", "1f", "-0x10", "0b101", "0o17", "101", "1_000", "_1", "1__0", "  -7  ",
            "1e400", "-inf", "Infinity", "NaN", "2.5e1", "0.0004999", "1.0005", "116.6665", "-0.5", "1.45",
            "\u0661\u0662", "\u00bd", "\U0001F600", "\x1c42\x1f", "\u300042\u3000", "\x854.5", "4\u00a02", "\x0b7\x0c", "\x1c\u0664\u0662", "\u0664\u0662\x1f"]

VALUE = [
    # constructs Marge already allows
    "{{ value }}", "{{ value_json }}", "{{ value_json.a }}", "{{ value_json.a.b }}", "{{ value_json.level }}",
    "{{ value | int }}", "{{ value | int + 1 }}", "{{ value_json.a | int }}", "{{ value_json.level | int }}",
    "{{ value_json.level * 2 }}", "{{ value_json.level / 2 }}", "{{ value_json.level - 1 }}",
    "{{ value_json.a + 1 }}", "{{ value_json.a / 0 }}", "{{ (value_json.level / 3) | int }}",
    "{{ 'ON' if value_json.a else 'OFF' }}", "{{ value_json.a | tojson }}", "{{ value_json | tojson }}",
    "{{ value_json.a | join(',') }}", "{{ value + 'x' }}", "{{ value * 2 }}", "K{{ value }}x",
    "{{ value_json.missing }}", "{{ value_json.a.missing }}",
    # candidates to allow
    "{{ value | float }}", "{{ value | float(0) }}", "{{ value | float + 1 }}", "{{ value_json.a | float }}",
    "{{ value | round }}", "{{ value | round(1) }}", "{{ value | round(2) }}", "{{ value | float | round(1) }}",
    "{{ value_json.a | round(1) }}", "{{ value_json.level | round }}", "{{ value | int(0) }}",
    "{{ value | int(-1) }}", "{{ value_json.a | int(0) }}", "{{ value | int(base=16) }}",
    "{{ value | default('d') }}", "{{ value_json.missing | default('d') }}", "{{ value_json.a | default(5) }}",
    "{{ value | upper }}", "{{ value | lower }}", "{{ value | trim }}", "{{ value | string }}",
    "{{ value_json.a | string }}", "{{ value | length }}", "{{ value_json.a | abs }}",
    "{{ value ~ 'x' }}", "{{ value_json.a ~ 'x' }}", "{{ value_json.a == 1 }}", "{{ value == '1' }}",
    "{{ value_json.a > 1 }}", "{{ 'on' if value_json.a == 1 else 'off' }}", "{{ value_json.a is defined }}",
    "{{ value_json['a'] }}", "{{ value_json.a and 'y' }}", "{{ not value_json.a }}", "{{ -value_json.a }}",
    "{{ value_json.a // 2 }}", "{{ value_json.a % 2 }}", "{{ value_json.a ** 2 }}",
    "{{ value | is_number }}", "{{ value_json.a in [1, 2] }}",
    # the Python ports: defaults, bases, methods, undefined input
    "{{ value | float(-1) }}", "{{ value | float('bad') }}", "{{ value_json.missing | float(0) }}",
    "{{ value_json.missing | int(0) }}", "{{ value_json.missing | round(1, 'common', 0) }}",
    "{{ value | int(0, 16) }}", "{{ value | int(-1, 2) }}", "{{ value | int(-1, 8) }}", "{{ value | int(none) }}",
    "{{ value | round(0) }}", "{{ value | round(3) }}", "{{ value | round(0, 'floor') }}",
    "{{ value | round(1, 'floor') }}", "{{ value | round(0, 'ceil') }}", "{{ value | round(2, 'ceil') }}",
    "{{ value | round(0, 'half') }}", "{{ value | round(1, 'half') }}", "{{ value | round(1, 'common', 'x') }}",
    "{{ value | round(0, 'common', -1) }}", "{{ value_json.a | round(2, 'half', 'd') }}",
    "{{ value | float | round(2) }}", "{{ (value | float(0)) * 1.8 + 32 }}", "{{ value | int(0) / 4 }}",
    "{{ value_json.a / 3 }}", "{{ value_json.a / value_json.b }}", "{{ 10 / value | int(1) }}",
    "{{ value_json.level / 0.5 }}", "{{ value_json.a / 1.0 }}", "{{ value_json.a / -2 }}",
    "{{ value_json.a | join }}", "{{ value_json.a | join(', ') }}", "{{ value | join('-') }}",
    "{{ value_json | join(';') }}", "{{ value_json.a | join(1) }}",
    "{{ value_json.a | tojson }}", "{{ value_json.b | tojson }}",
    "{{ 'it\\'s \"q\" \\\\ \\n' }}{{ value }}", "{{ 1e-7 }} {{ 2.50 }} {{ 1e300 }} {{ 007 }}",
    "a { b } {{ value }} {", "{{- value -}}  x  ", "{{ none }} {{ true }} {{ false }}",
    "{{ 'x' if value_json.a }}", "{{ value_json.a if value_json.a else value }}",
    # Zigbee2MQTT's forms and their parts: if statements, `in`, [] lookup,
    # default, string and truncate
    '{% if "a" in value_json %}{{ value_json["a"] }}{% endif %}',
    '{% if "level" in value_json %}{{ value_json["level"] }}{% endif %}',
    "{% if 'a' in value_json %}{{ value_json['a'] }}{% endif %}",
    '{% if "a" in value_json %}{{ value_json.a }}{% endif %}',
    '{% if "a" in value_json %}{{ value_json["a"]["b"] }}{% endif %}',
    '{% if "b" in value_json %}{{ value_json["a"] }}{% endif %}',
    '{%- if "a" in value_json -%} {{- value_json["a"] -}} {%- endif -%}',
    '{% if "a" in value_json %}\n  {{ value_json["a"] }}\n{% endif %}',
    'x{% if "a" in value_json %}[{{ value_json["a"] }}]{% else %}none{% endif %}y',
    '{% if "a" in value_json %}{% if value_json["a"] %}true{% else %}false{% endif %}{% endif %}',
    "{% if value_json.a %}a{% elif value_json.level %}l{% else %}n{% endif %}",
    "{% if value %}v{% endif %}", "{% if value_json %}j{% else %}e{% endif %}",
    '{% if "color_options" in value_json %}{{ value_json["color_options"] | default(\'\',True) | string'
    " | truncate(254, True, '', 0) }}{% endif %}",
    '{{ "a" in value_json }}', '{{ "x" in value_json.a }}', "{{ '' in value }}", "{{ '1' in value }}",
    "{{ 'b' in value_json.a }}",
    '{{ value_json["a"] }}', '{{ value_json["missing"] }}', '{{ value_json["missing"]["x"] }}',
    "{{ value_json.missing.x }}", '{{ value_json["a"]["missing"] }}', '{{ value_json["a"].b }}',
    "{{ value_json[0] }}", "{{ value_json[-1] }}", "{{ value_json[5] }}", '{{ value_json["0"] }}',
    "{{ value_json.a[1] }}", "{{ value_json.a[-2] }}", "{{ value[0] }}", "{{ value[-1] }}",
    '{{ value_json["real"] }}', '{{ value_json["items"] }}', '{{ value_json["count"] }}',
    '{{ value_json["a"]["real"] }}', "{{ value_json.real }}", "{{ value_json.items }}",
    "{{ value_json.count }}", "{{ value_json.a.real }}", "{{ value_json.a.imag }}", "{{ value_json.a.numerator }}",
    "{{ value_json.a.denominator }}", '{{ value_json["a"]["imag"] }}', "{{ value_json.a.count }}", '{{ value["x"] }}',
    "{{ value_json.a | default('d', true) }}", "{{ value_json.missing | default('d', true) }}",
    "{{ value | default(5) }}", "{{ value_json.a | default(none) }}", "{{ value_json.a | string }}",
    "{{ value_json | string }}", "{{ value_json.missing | string }}", "{{ (value_json.a | string) ~ '!' }}",
    "{{ value | truncate(3, True, '', 0) }}", "{{ value | truncate(5) }}", "{{ value | truncate(4, False, '..', 0) }}",
    "{{ value_json.a | truncate(10) }}", "{{ value_json.a | truncate(12, False, '', 0) }}",
    "{{ value_json.a | truncate(2, True, '', 0) }}", "{{ value_json.missing | truncate(2) }}",
    "{{ value_json.a | string | truncate(6, True, '...', 1) }}",
    # arithmetic on every pair of types, written as Python's operators
    "{{ value * 2.0 }}", "{{ value * (0 - 1) }}", "{{ 2 * value }}", "{{ value - 1 }}", "{{ value + value }}",
    "{{ value_json.a + value_json.b }}", "{{ value_json.b + value_json.a }}", "{{ value_json.a * 2 }}",
    "{{ 3 * value_json.a }}", "{{ value_json.a - value_json.b }}", "{{ value_json.a * value_json.b }}",
    "{{ true + 1 }}", "{{ (true * 'ab') }}", "{{ value_json.a + 'x' }}", "{{ value_json + value_json }}",
    "{{ value_json.a + 0.5 }}", "{{ value_json.a * 1.0 }}", "{{ (value_json.a * 2) | tojson }}",
]
COMMAND = [
    ("{{ value }}", [0, 1, 255, 2.5, 128.0, "on", True, None, [1, 2], 0.1 + 0.2]),
    ("{{ value | int }}", [2.5, 2.7, -2.5, "12", "x"]),
    ("{{ (value / 2) | int }}", [0, 1, 3, 255, 254]),
    ("{{ value / 2 }}", [0, 1, 3, 255]),
    ("{{ value / 0 }}", [0, 1]),
    ("{{ value * 100 / 255 }}", [0, 1, 128, 255]),
    ("{{ value | round }}", [2.5, 3.5, 1.4999, -0.5]),
    ("{{ (value * 100 / 255) | round }}", [1, 128, 254]),
    ("{{ (value * 100 / 255) | round(1) }}", [1, 128, 254]),
    ("{{ value | float }}", [0, 1, "2"]),
    ("{{ value | tojson }}", [1, 2.5, "x", None, True]),
    ("{{ value ~ '%' }}", [1, 2.5]),
]
VARS = {"hue": 30.5, "sat": 100.0, "red": 255, "green": 0, "blue": 128, "x": 0.123, "y": 0.456}
COMMAND += [
    ("{{ value | round(0, 'half') }}", [0.25, 0.75, 1.25, 2.5]),
    ("  {{ value }}\n", ["x", "\x1cx\x1f", " \u3000y ", "\tz\x0b"]),
    ("{{ value | int(0, 16) }}", ["ff", "0x10", 3.9]),
    ("{{ value / 3 }}", [1, 2.5, True, "x", None]),
    ("{{ value | join(',') }}", [[1, 2.5, True, None], "ab", {"k": 1}, 5]),
    ("{{ value | tojson }}", [[1, 2.5], {"b": 1, "a": [None, False]}, "\u00e9'<", 1e16]),
]
COMMAND_VARS = ["{{ hue }},{{ sat }}", "{{ red }},{{ green }},{{ blue }}", "{{ x }}/{{ y }}",
                "{{ hue | int }}", "{{ (x * 1000) | int }}", "{{ hue | round }}", '{"h": {{ hue }}}']


# Templates generated from the grammar Marge's `vet` accepts, with a fixed
# seed so the file is reproducible: every construct and filter, nested, on
# payloads chosen to reach each type and the edges of the number types.
GEN_SEED = 20261218
GEN_VALUE_COUNT = 1500
GEN_COMMAND_COUNT = 300
GEN_CONSTANTS = ["0", "1", "2", "3", "7", "255", "1.5", "0.1", "2.0", "100000000000000000000", "'a'", "''",
                 "'ON'", "'x'", "' b '", "none", "true", "false"]
GEN_ATTRS = ["a", "b", "level", "missing", "real", "imag", "count", "items", "numerator"]
GEN_KEYS = ["'a'", "'b'", "'level'", "0", "1", "-1", "'missing'"]
GEN_DEFAULTS = ["0", "-1", "'d'", "none", "1.5"]
GEN_PAYLOADS = ["0", "1", "-7", "2.5", "-0.0", "1e308", "nan", "inf", "99999999999999999999", "abc", "",
                "ON", " 12 ", "0x1A", '{"a": 1, "b": 2.5, "level": 3}', '{"a": "7", "b": "x"}',
                '{"a": [1, 2], "b": [3]}', '{"a": true, "b": null}', '{"a": {"b": 1}, "level": -2}',
                '{"a": 9007199254740993, "b": 1e308}', '{"a": 99999999999999999999}', '[1, "a", 2.5]',
                '"text"', '{"a": "a long text with several words", "b": 0}']
# Integers beyond 64 bits are left to the scenario mqtt_extreme_values: JSON
# readers without arbitrary precision would turn them into floats here.
GEN_COMMAND_VALUES = [0, 1, 2.5, -3, "ab", True, None, [1, 2], 18446744073709551615, 1e300, -0.5]


def gen_filter(r):
    d = lambda: r.choice(GEN_DEFAULTS)
    return r.choice([
        lambda: "int", lambda: f"int({d()})", lambda: f"int({d()}, {r.choice([2, 8, 16, 36])})",
        lambda: "float", lambda: f"float({d()})", lambda: "round", lambda: f"round({r.choice([0, 1, 2, 15])})",
        lambda: f"round({r.choice([0, 1, 3])}, '{r.choice(['common', 'ceil', 'floor', 'half'])}', {d()})",
        lambda: "join", lambda: "join(', ')", lambda: "tojson", lambda: f"default({d()})",
        lambda: f"default({d()}, {r.choice(['true', 'false'])})", lambda: "string",
        lambda: f"truncate({r.choice([3, 5, 10, 255])})",
        lambda: f"truncate({r.choice([3, 8, 20])}, {r.choice(['True', 'False'])}, '{r.choice(['', '..'])}', {r.choice([0, 1, 5])})",
    ])()


def gen_expr(r, names, depth):
    if depth == 0 or r.random() < 0.3:
        return r.choice(names) if r.random() < 0.6 else r.choice(GEN_CONSTANTS)
    e = lambda: gen_expr(r, names, depth - 1)
    return r.choice([
        lambda: f"{e()}.{r.choice(GEN_ATTRS)}", lambda: f"{e()}[{r.choice(GEN_KEYS)}]",
        lambda: f"({e()} {r.choice(['+', '-', '*', '/'])} {e()})",
        lambda: f"({r.choice(['\'a\'', '\'1\'', '\'x\''])} in {e()})",
        lambda: f"({e()} if {e()} else {e()})", lambda: f"({e()} if {e()})",
        lambda: f"({e()} | {gen_filter(r)})",
    ])()


def gen_template(r, names):
    e = lambda: gen_expr(r, names, 3)
    return r.choice([
        lambda: f"{{{{ {e()} }}}}", lambda: f"x{{{{ {e()} }}}}-{{{{ {e()} }}}}",
        lambda: f"{{% if {e()} %}}{{{{ {e()} }}}}{{% elif {e()} %}}e{{% else %}}n{{% endif %}}",
    ])()


def generated(count, names):
    r = random.Random(GEN_SEED + len(names))
    out = []
    while len(out) < count:
        t = gen_template(r, names)
        if t not in out:
            out.append(t)
    return out


PYTHON_OBJECT = "PYTHON_OBJECT"
PYTHON_OBJECT_TEXT = re.compile(r" at 0x[0-9a-f]+>")
# Public attributes of the types a JSON value becomes, which Jinja's `.name`
# finds before a key and `["name"]` after one.
PYTHON_ATTRIBUTES = {t.__name__: sorted(a for a in dir(t) if not a.startswith("_"))
                     for t in (dict, list, str, int, float, bool)}


async def main(out: str) -> None:
    with tempfile.TemporaryDirectory() as config:
        hass = HomeAssistant(config)

        def value(src: str, payload: str):
            # As sensors and lights render: a failure gives the default,
            # and the message is ignored.
            try:
                out = MqttValueTemplate(template.Template(src, hass)).async_render_with_possible_json_value(
                    payload, PayloadSentinel.DEFAULT)
            except Exception:
                return None
            if out is PayloadSentinel.DEFAULT:
                return None
            return PYTHON_OBJECT if PYTHON_OBJECT_TEXT.search(out) else out

        def command(src: str, value, variables=None):
            try:
                out = MqttCommandTemplate(template.Template(src, hass)).async_render(value, variables)
            except Exception:
                return None
            out = out.decode() if isinstance(out, bytes) else str(out)
            return PYTHON_OBJECT if PYTHON_OBJECT_TEXT.search(out) else out

        vectors = {
            "value": [[src, p, value(src, p)] for src in VALUE for p in NUMBERS + JSONS],
            "command": [[src, v, {}, command(src, v)] for src, vs in COMMAND for v in vs]
            + [[src, 0, VARS, command(src, 0, VARS)] for src in COMMAND_VARS],
            "generated_value": [[src, p, value(src, p)] for src in generated(GEN_VALUE_COUNT, ["value", "value_json"])
                                for p in GEN_PAYLOADS],
            "generated_command": [[src, v, {}, command(src, v)] for src in generated(GEN_COMMAND_COUNT, ["value"])
                                  for v in GEN_COMMAND_VALUES],
        }
        await hass.async_stop(force=True)
    with open(out, "w") as f:
        json.dump({"home_assistant": __import__("homeassistant.const").const.__version__,
                   "python_attributes": PYTHON_ATTRIBUTES, **vectors}, f, indent=0)
    print({k: len(v) for k, v in vectors.items()})


asyncio.run(main(sys.argv[1]))
