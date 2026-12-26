"""Write test vectors for the templates in automations, by rendering them on
the oracle.

Run with the oracle's Python, which has Home Assistant installed:

    oracle/.cache/ha-<version>/venv/bin/python -I oracle/src/oracle/automation_template_vectors.py OUT.json

Each template is rendered with `trigger` set and some entities in the state
machine. The output is the text printed, or null where rendering fails.
`literals` has the value the oracle makes of a printed text, as JSON.
"""

import asyncio
import datetime
import json
import random
import re
import sys
import tempfile
import zoneinfo

from homeassistant.core import Event, HomeAssistant, State
from homeassistant.helpers import template

STATES = {
    "light.lamp": ["on", {"friendly_name": "Lamp", "brightness": 128, "rgb_color": (255, 0, 128), "hs_color": (0.0, 100.0),
                          "effect": None, "xy_color": (0.5, 0.25)}],
    "sensor.temp": ["21.5", {"unit_of_measurement": "C", "friendly_name": ""}],
    "sensor.count": ["7", {"list": [1, "a", 2.5], "map": {"k": "v", "n": 1}, "flag": True}],
    "sensor.gone": ["unavailable", {}],
    "switch.two_words": ["off", {"items": 3}],
}
AT = datetime.datetime(2026, 3, 9, 7, 5, 3, 120000, tzinfo=zoneinfo.ZoneInfo("Europe/Berlin"))
DATA = [
    {"a": 1, "b": 2.5, "s": "on", "n": None, "l": [1, 2, "x"], "m": {"k": "v"}, "t": True},
    {"a": "7", "b": "x,y", "s": "", "n": 0, "l": [], "m": {}, "t": False},
    {"a": -3, "b": 7.0, "s": "Two Words", "n": "5", "l": ["on", "off"], "m": {"a": [1]}, "t": 1},
]


def state(entity_id):
    value, attributes = STATES[entity_id]
    return State(entity_id, value, attributes)


def triggers():
    """The `trigger` of each kind, as the triggers make them."""
    kinds = {
        "state": {"id": "0", "idx": "0", "alias": None, "platform": "state", "entity_id": "light.lamp",
                  "from_state": state("light.lamp"), "to_state": state("sensor.count"), "for": None,
                  "attribute": None, "description": "state of light.lamp"},
        "removed": {"id": "given", "idx": "1", "alias": "Named", "platform": "state", "entity_id": "sensor.temp",
                    "from_state": state("sensor.temp"), "to_state": None,
                    "for": datetime.timedelta(days=1, hours=2, seconds=3, milliseconds=500),
                    "attribute": "flag", "description": "state of sensor.temp"},
        "time": {"id": "0", "idx": "0", "alias": None, "platform": "time", "now": AT, "description": "time",
                 "entity_id": None},
        "called": {"platform": None},
    }
    for i, data in enumerate(DATA):
        kinds[f"event{i}"] = {"id": "0", "idx": "0", "alias": None, "platform": "event", "event": Event("ping", data),
                              "description": "event 'ping'"}
    return kinds


IDS = ["'light.lamp'", "'LIGHT.Lamp'", "'sensor.temp'", "'sensor.gone'", "'sensor.none'", "'nonsense'", "trigger.entity_id",
       "none", "trigger.nothing", "5"]
READS = (
    [f"{{{{ states({i}) }}}}" for i in IDS]
    + [f"{{{{ is_state({i}, {v}) }}}}" for i in IDS for v in ("'on'", "['on', '21.5']", "'unavailable'", "none", "[]")]
    + [f"{{{{ state_attr({i}, {a}) }}}}" for i in IDS
       for a in ("'brightness'", "'rgb_color'", "'friendly_name'", "'missing'", "'effect'")]
    + [f"{{{{ is_state_attr({i}, {a}, {v}) }}}}" for i in IDS
       for a, v in (("'brightness'", "128"), ("'brightness'", "128.0"), ("'brightness'", "'128'"), ("'missing'", "none"),
                    ("'effect'", "none"), ("'rgb_color'", "[255, 0, 128]"))]
    + [f"{{{{ has_value({i}) }}}}" for i in IDS]
    + [f"{{{{ {s}.{f} }}}}" for s in ("states.light.lamp", "states.sensor.temp", "states.switch.two_words", "states.sensor.none",
                                      "trigger.from_state", "trigger.to_state")
       for f in ("state", "name", "entity_id", "domain", "object_id", "attributes", "attributes.brightness",
                 "attributes.missing", "attributes['friendly_name']", "attributes.items", "attributes.list[1]",
                 "attributes.map.k", "attributes.rgb_color[0]", "attributes.rgb_color | list", "attributes | list",
                 "attributes.rgb_color == [255, 0, 128]", "attributes.get('brightness')", "attributes.get('missing', 5)",
                 "last_changed.hour | int < 24")]
    + ["{{ states('sensor.temp') | float(0) > 20 }}", "{{ states('sensor.temp') > 20 }}", "{{ states('sensor.count') | int + 1 }}",
       "{{ states.light.lamp is none }}", "{{ states.sensor.none is none }}", "{{ states.sensor.none is defined }}",
       "{{ states.light.lamp and 'yes' }}", "{{ states.light.lamp == none }}", "{{ states.light.lamp }}",
       "{% if is_state('light.lamp', 'on') and not is_state('sensor.temp', 'x') %}a{% else %}b{% endif %}",
       "{{ states('sensor.none') in ['unknown', 'unavailable'] }}", "{{ states('sensor.gone') not in ['unknown', 'unavailable'] }}",
       "{{ states(trigger.entity_id.replace('light', 'sensor').replace('lamp', 'temp')) }}",
       "{{ [states('sensor.temp'), states('sensor.count')] | join(';') }}", "{{ state_attr('light.lamp', 'hs_color') }}",
       "{{ state_attr('light.lamp', 'hs_color')[1] }}", "{{ 'x' ~ state_attr('light.lamp', 'rgb_color') }}",
       "{{ state_attr('sensor.count', 'list') }}", "{{ state_attr('sensor.count', 'map') }}", "{{ [state_attr('light.lamp', 'rgb_color')] }}"]
)
NAMES = ["id", "idx", "alias", "platform", "entity_id", "description", "for", "attribute", "missing", "event.event_type", "event.data",
         "event.data.a", "event.data.missing", "event.data['s']", "event.data.m.k", "event.data.get('a')", "event.data.get('zz', 'd')",
         "now.hour", "now.minute", "now.second", "now.microsecond", "now.year", "now.month", "now.day", "now.weekday()",
         "now.isoweekday()", "now.timestamp()", "now.strftime('%H:%M:%S %Y-%m-%d')", "now.strftime('%a %A %b %B %I %p %j %y %%')",
         "to_state.state", "from_state.state", "to_state is none", "from_state is none", "to_state.attributes.list",
         "entity_id.split('.')[1]", "entity_id.split('.')", "entity_id == 'light.lamp'", "id in ['given', 'x']", "idx == 0", "idx == '0'",
         "platform is none", "platform is defined", "missing is defined", "missing is not defined", "for is none"]
VARIABLE = ([f"{{{{ trigger.{n} }}}}" for n in NAMES] + [f"v {{{{ [trigger.{n}] }}}}" for n in NAMES]
            + ["{{ trigger | list }}", "{{ trigger is defined }}", "{{ trigger.now.hour < 8 and trigger.now.weekday() == 0 }}",
               "{{ as_timestamp(trigger.now) }}", "{{ as_timestamp(trigger.now) | int }}", "{{ trigger }}"])

D = "trigger.event.data."
CONSTANTS = ["0", "1", "7", "2.5", "'on'", "''", "'x'", "'7'", "none", "true", "false", "[]", "[1, 'x']", "[true, 2.0]"]


def expression(r, depth):
    if depth == 0 or r.random() < 0.25:
        return D + r.choice(["a", "b", "s", "n", "l", "m", "t", "zz"]) if r.random() < 0.6 else r.choice(CONSTANTS)
    e = lambda: expression(r, depth - 1)
    return r.choice([
        lambda: f"{e()} {r.choice(['==', '!=', '<', '<=', '>', '>='])} {e()}",
        lambda: f"({e()} {r.choice(['==', '!=', '<', '<=', '>', '>='])} {e()})",
        lambda: f"{e()} {r.choice(['and', 'or'])} {e()}", lambda: f"({e()} {r.choice(['and', 'or'])} {e()})",
        lambda: f"not {e()}", lambda: f"(not {e()})", lambda: f"{e()} ~ {e()}", lambda: f"({e()} ~ {e()})",
        lambda: f"{e()} {r.choice(['in', 'not in'])} {e()}", lambda: f"({e()} in {e()})",
        lambda: f"{e()} is {r.choice(['defined', 'not defined', 'none', 'not none', 'undefined'])}",
        lambda: f"({e()} {r.choice('+-*/')} {e()})", lambda: f"{e()} {r.choice('+-*/')} {e()}",
        lambda: f"({e()} | {r.choice(['int(0)', 'float(0)', 'lower', 'upper', 'trim', 'length', 'count', 'list', 'string', 'default(3)', 'join(\"-\")'])})",
        lambda: f"{e()} | {r.choice(['int(0)', 'lower', 'length', 'default(\"d\")'])}",
        lambda: f"({e()}).{r.choice(['get(\"k\")', 'get(\"k\", 1)', 'split(\",\")', 'split()', 'lower()', 'upper()', 'strip()', 'startswith(\"o\")', 'endswith(\"n\")', 'replace(\"o\", \"0\")'])}",
        lambda: f"[{e()}, {e()}]", lambda: f"({e()} if {e()} else {e()})", lambda: f"{e()} if {e()} else {e()}",
    ])()


LITERALS = ["", "5", "-5", "+5", "05", "00", "0", "-0", "5.", ".5", "-.5", ".", "+", "-", "5.0", "1e3", "1_000", "0x10", "1.50", "007.5",
            "0.5", "--5", "True", "true", "TRUE", "-True", "None", "none", "null", "(True)", "(None)", "(5)", "('a')", "(1,)", "(1, 2)", "()",
            "[]", "{}", "[1, 2]", "[1, 2,]", "[,]", "[1 2]", "[1", "1]", "[on, off]", "['on', 'off']", '["a", "b"]', "[true]", "[True, None]",
            "[1.5, -2, +3]", "[1e3, 1E-2]", "[01]", "[0.10]", "{'a': 1}", '{"a": 1, "b": [1, {"c": null}]}', '{"a": 1, "b": [1, {"c": None}]}',
            "{'a': 1,}", "{'a': 1 'b': 2}", "{'a'}", "{'a', 'b'}", "{1: 2}", "{'a': 1, 'a': 2}", "{on}", "{a: 1}", "{'a': }", "{}x", "[] []",
            "[1],", "[1], [2]", "[1] + [2]", "'text'", '"text"', "'a' 'b'", "['a' 'b']", "[u'a']", "['it\\'s']", "['a\\nb']", "['\\x41']",
            "['\\u0041']", "['\\d']", "['\\101']", "['''a''']", "['']", "['', '']", "[1, (2, 3)]", "([1])", "((1))", "([1], 2)", "[[[]]]",
            "2026-12-26", "12:30", "12:30:00", "a", "on", "a b", "1, 2", "1,", "a, b", "light.lamp", "light.a, light.b", "...", "[...]",
            "b'a'", "[b'a']", "1+2j", "[1+2j]", "[2j]", "# c", "[1] # c", "[1, # c\n 2]", "[1,\n2]", "[ 1 , 2 ]", "\"it's\"", "'a", "a'",
            "[1.]", "[.5]", "[.]", "[-]", "[- 5]", "[--5]", "[not True]", "[1 if 2 else 3]", "[x for x in y]", "[a.b]", "[1_0]", "[0x10]",
            "['a", "{\"a\": \"b\"}", "{\"on\": true}", "nan", "inf", "[nan]", "[inf]", "1e400", "[1e400]", "99999999999999999999", "9007199254740993",
            "18446744073709551615", "[99999999999999999999]", "0.1", "0.30000000000000004", "123456789.123456789", "1.0e5", "５", "['é']", "é",
            "{'a': (1, 2)}", "[\"a\\\"b\"]", "{\"a\":1}", "{ \"a\" : 1 }", "[1,2,3", "{\"a\": 1", "((", "))", "}{", "[None, none]", "Ellipsis", "__name__", "[r'a']", "[f'a']",
            "[1]2", "(1) (2)", "('a', )", "[\t1]", "{**{}}", "[*[1]]", "[1]\\", "[lambda: 1]", "[1][0]", "[1].x", "[1](2)", "(1)+2j", "(on)", "(a, b)", "1, x", "on, off", "1, 'a', None", "2026-12-26, 12:30", "1-2, 3", "5%, 6%", "Hello, it's", "[1], 2",
            "1,,2", ",1", "21.5, 40", "True, False", "True # c", "1, 2,", "'a', 'b'", "255,0,128", "1e3, 5", "01, 2", "(1, 2), 3", "1 , 2 3"]


def json_value(v):
    """What JSON makes of the value, or None in a list where it has none."""
    try:
        text = json.dumps(v, allow_nan=False)
    except (TypeError, ValueError):
        return ["PYTHON"]
    # Keys other than text, which JSON would turn into text.
    keys = lambda x: all(isinstance(k, str) and keys(i) for k, i in x.items()) if isinstance(x, dict) else all(
        map(keys, x)) if isinstance(x, (list, tuple)) else True
    return [text] if keys(v) else ["PYTHON"]


async def main(out):
    with tempfile.TemporaryDirectory() as config:
        hass = HomeAssistant(config)
        for entity_id, (value, attributes) in STATES.items():
            hass.states.async_set(entity_id, value, attributes)

        def render(source, trigger):
            try:
                text = template.Template(source, hass).async_render({"trigger": trigger}, parse_result=False)
            except Exception:
                return None
            return "PYTHON" if re.search(r"<(template|state|Event|homeassistant|built-in|bound)|datetime\.|zoneinfo", text) else text

        kinds = triggers()
        r = random.Random(20261226)
        random_ones = sorted({f"{{{{ {expression(r, 3)} }}}}" for _ in range(6000)})
        rows = [[s, k, render(s, kinds[k])] for s in READS for k in ("state", "removed")]
        rows += [[s, k, render(s, kinds[k])] for s in VARIABLE for k in kinds]
        rows += [[s, k, render(s, kinds[k])] for s in random_ones for k in ("event0", "event1", "event2")]
        literals = LITERALS + sorted({text for _, _, text in rows if text and text != "PYTHON"})
        parsed = [[t, json_value(template._parse_result(t))[0]] for t in literals]
        await hass.async_stop(force=True)
    with open(out, "w") as f:
        json.dump({"home_assistant": __import__("homeassistant.const").const.__version__, "states": STATES, "data": DATA,
                   "at": AT.timestamp(), "zone": "Europe/Berlin", "templates": rows, "literals": parsed}, f, indent=0)
    print(len(rows), "templates,", len(parsed), "literals;", sum(t is None for _, _, t in rows), "fail")


asyncio.run(main(sys.argv[1]))
