"""Which topics Home Assistant publishes to and which it listens on.

    oracle/.cache/ha-VERSION/venv/bin/python -I oracle/src/oracle/topic_vectors.py OUTPUT

Every text of up to four of the characters that matter, each edge of the
characters it refuses, and the length around its limit.
"""
import itertools
import json
import sys

import probatio
from homeassistant.components.mqtt import util


def allowed(check, topic):
    try:
        check(topic)
        return True
    except probatio.Invalid:
        return False


def main():
    topics = {"".join(t) for n in range(5) for t in itertools.product("a/+#$ ", repeat=n)}
    edges = [0, 1, 0x1F, 0x20, 0x7E, 0x7F, 0x80, 0x9F, 0xA0, 0xD7FF, 0xE000, 0xFDCF, 0xFDD0, 0xFDEF, 0xFDF0]
    edges += [plane << 16 | last for plane in range(17) for last in (0xFFFD, 0xFFFE, 0xFFFF)]
    topics |= {at.format(chr(c)) for c in edges for at in ("{}", "a/{}", "{}/#", "+/{}b")}
    rows = [[t, 1, allowed(util.valid_publish_topic, t), allowed(util.valid_subscribe_topic, t)] for t in sorted(topics)]
    # The text and how often it is repeated.
    for text, times in (("a", 65534), ("a", 65535), ("a", 65536), ("\u00e9", 32767), ("\u00e9", 32768), ("/", 65535)):
        rows.append([text, times, allowed(util.valid_publish_topic, text * times), allowed(util.valid_subscribe_topic, text * times)])
    with open(sys.argv[1], "w") as f:
        f.write("[\n" + ",\n".join(map(json.dumps, rows)) + "\n]\n")
    print(f"{len(rows)} topics; {sum(r[2] for r in rows)} to publish to, {sum(r[3] for r in rows)} to listen on")


main()
