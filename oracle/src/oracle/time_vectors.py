"""Write test vectors for the next time of day by running the oracle's own.

Run with the oracle's Python, which has Home Assistant installed:

    oracle/.cache/ha-<version>/venv/bin/python -I oracle/src/oracle/time_vectors.py OUT.json

Each vector is a zone, a time in seconds since 1970, a time of day and the
time homeassistant.util.dt.find_next_time_expression_time gives. Half are
near a change of the zone's clocks, and half of those within two hours. The
zones are those of the tzdata package installed with Home Assistant, not of
the machine this runs on.
"""

import json
import random
import sys
import zoneinfo
from datetime import UTC, datetime, timedelta
from zoneinfo import ZoneInfo

from homeassistant.const import __version__
from homeassistant.util.dt import find_next_time_expression_time

# With and without daylight saving, changing at midnight (Havana, Beirut),
# by half an hour (Lord Howe), across the date line (Apia, a day skipped in
# 2011), with odd offsets, and south of the equator.
ZONES = ["UTC", "Europe/Berlin", "Europe/London", "Europe/Dublin", "America/New_York", "America/Los_Angeles", "America/Denver",
         "America/Phoenix", "America/St_Johns", "America/Havana", "America/Santiago", "America/Sao_Paulo", "Asia/Tokyo",
         "Asia/Kolkata", "Asia/Kathmandu", "Asia/Beirut", "Asia/Tehran", "Australia/Sydney", "Australia/Lord_Howe",
         "Pacific/Auckland", "Pacific/Chatham", "Pacific/Apia", "Pacific/Kiritimati", "Africa/Cairo"]


zoneinfo.reset_tzpath(())


def changes(zone: ZoneInfo) -> list[int]:
    """The hours from 2010 to 2031 within which the zone's offset changes."""
    at, end = datetime(2010, 1, 1, tzinfo=UTC), datetime(2031, 1, 1, tzinfo=UTC)
    found = []
    while at < end:
        after = at + timedelta(hours=1)
        if at.astimezone(zone).utcoffset() != after.astimezone(zone).utcoffset():
            found.append(int(at.timestamp()))
        at = after
    return found


def main(out: str) -> None:
    rng = random.Random(8)
    vectors = []
    for name in ZONES:
        zone = ZoneInfo(name)
        near = changes(zone)
        for n in range(500):
            now = rng.choice(near) + (rng.randint(-7200, 10_800) if n % 4 == 1 else rng.randint(-130_000, 130_000)) if near and n % 2 else rng.randint(1_262_304_000, 1_924_905_600)
            shown = datetime.fromtimestamp(now, zone)
            if n % 4 == 1:  # a time of day close to a change
                other = datetime.fromtimestamp(now + rng.randint(-5400, 5400), zone) if near else shown
                h, m, s = other.hour, other.minute, other.second
            else:
                h, m, s = rng.randrange(24), rng.choice([0, 15, 30, 59]), rng.choice([0, 0, 1, 59])
            vectors.append([name, now, h * 3600 + m * 60 + s, int(find_next_time_expression_time(shown, [s], [m], [h]).timestamp())])
    # Clocks that went back at 00:01, to the day before.
    zone, back = ZoneInfo("America/St_Johns"), int(datetime(2010, 11, 7, 2, 31, tzinfo=UTC).timestamp())
    for now in range(back - 90, back + 30, 5):
        for h, m, s in [(23, 0, 59), (23, 1, 0), (23, 30, 0), (0, 0, 0), (0, 0, 30), (0, 1, 0)]:
            after = find_next_time_expression_time(datetime.fromtimestamp(now, zone), [s], [m], [h])
            vectors.append([zone.key, now, h * 3600 + m * 60 + s, int(after.timestamp())])
    with open(out, "w") as f:
        json.dump({"home_assistant": __version__, "next": vectors}, f, separators=(",", ":"))
    print(len(vectors), "vectors")


main(sys.argv[1])
