"""Write test vectors for Marge's slugify by running the oracle's own.

Run with the oracle's Python, which has Home Assistant installed:

    oracle/.cache/ha-<version>/venv/bin/python -I oracle/src/oracle/slug_vectors.py OUT.json

Home Assistant turns names and default_entity_id into entity ids with
homeassistant.util.slugify. The inputs are ASCII, which Marge handles;
text outside ASCII is transliterated by the oracle and refused by Marge.
"""

import json
import random
import sys

from homeassistant.const import __version__
from homeassistant.util import slugify

EDGES = ["", " ", "-", "_", "---", "a", "A", "Living Room", "living_room", "a-b", "a_-_b", "_x_", "x__y", "a.b",
         "1,000", "1,2,3", "a,1", "1,a", "1, 2", ",1,", "it's", "it''s", "'quoted'", "'", "a'b'c", "\"q\"",
         "Hello World!", "0x1A_DeviceBind", "0xb43a31fffe2f1f6a_deviceBindNumber", "gl-s-007zs", "GL-S-007ZS",
         "qs-zigbee-d02-triac-2c-ln_l1", "mks-cm-w5_linkquality", "1.5", "-1", "a\tb", "a\nb", "\x00x\x7f",
         "Tom & Jerry", "a & b", "&", "&;", "&amp;", "a&amp;b", "&#65;", "&#x41;", "&lt;tag&gt;", "&copy; 2024",
         "&nosuch;", "100%", "°C", "x" * 300, "UPPER lower 123"]
ALPHABET = "abcXYZ019 -_',.!&;:#/()\"\t" + "".join(map(chr, range(0x20, 0x7f)))


def main(out: str) -> None:
    rng = random.Random(4)
    inputs = EDGES + ["".join(rng.choice(ALPHABET) for _ in range(rng.randint(0, 14))) for _ in range(4000)]
    vectors = [[s, slugify(s)] for s in dict.fromkeys(inputs)]
    with open(out, "w") as f:
        json.dump({"home_assistant": __version__, "slugify": vectors}, f, indent=0)
    print(len(vectors), "vectors")


main(sys.argv[1])
