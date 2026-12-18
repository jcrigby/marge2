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
"""

import asyncio
import json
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
         '{"a": false}', '{"a": ""}', '{"a": 9007199254740993}', '{"level": 7.5, "a": 3}']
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
            return None if out is PayloadSentinel.DEFAULT else out

        def command(src: str, value, variables=None):
            try:
                out = MqttCommandTemplate(template.Template(src, hass)).async_render(value, variables)
            except Exception:
                return None
            return out.decode() if isinstance(out, bytes) else str(out)

        vectors = {
            "value": [[src, p, value(src, p)] for src in VALUE for p in NUMBERS + JSONS],
            "command": [[src, v, {}, command(src, v)] for src, vs in COMMAND for v in vs]
            + [[src, 0, VARS, command(src, 0, VARS)] for src in COMMAND_VARS],
        }
        await hass.async_stop(force=True)
    with open(out, "w") as f:
        json.dump({"home_assistant": __import__("homeassistant.const").const.__version__, **vectors}, f, indent=0)
    print({k: len(v) for k, v in vectors.items()})


asyncio.run(main(sys.argv[1]))
