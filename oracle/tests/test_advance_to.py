"""`advance` to a time of day: the next one, whatever the time now."""
from datetime import UTC, datetime, timedelta
from zoneinfo import ZoneInfo

import pytest

from oracle.driver import seconds_to_advance

FRIDAY = datetime(2026, 12, 25, 12, 0, 0, 500_000, tzinfo=UTC)


@pytest.mark.parametrize("to, arrives", [
    ("12:00:01", datetime(2026, 12, 25, 12, 0, 1, tzinfo=UTC)),
    ("12:00:00", datetime(2026, 12, 26, 12, 0, 0, tzinfo=UTC)),
    ("mon 09:30:00", datetime(2026, 12, 28, 9, 30, 0, tzinfo=UTC)),
    ("fri 13:00:00", datetime(2026, 12, 25, 13, 0, 0, tzinfo=UTC)),
    ("fri 11:00:00", datetime(2027, 1, 1, 11, 0, 0, tzinfo=UTC)),
])
def test_the_next_such_time(to, arrives):
    assert FRIDAY + timedelta(seconds=seconds_to_advance("s", {"to": to}, FRIDAY)) == arrives


def test_seconds_are_taken_as_they_are():
    assert seconds_to_advance("s", 90, FRIDAY) == 90


@pytest.mark.parametrize("bad", [0, -1, True, "12:00:00", {"to": "12:00"}, {"to": "noon"}, {"to": "xyz 12:00:00"},
                                 {"to": "mon tue 12:00:00"}, {"to": "12:00:00", "by": 1}, {}])
def test_anything_else_is_refused(bad):
    with pytest.raises(ValueError):
        seconds_to_advance("s", bad, FRIDAY)


BERLIN = datetime(2026, 12, 25, 12, 0, 0, tzinfo=ZoneInfo("Europe/Berlin"))


@pytest.mark.parametrize("to, arrives", [
    ("13:00:00", datetime(2026, 12, 25, 12, 0, 0, tzinfo=UTC)),
    ("clocks_forward 01:30:00", datetime(2027, 3, 28, 0, 30, 0, tzinfo=UTC)),
    ("clocks_forward 03:30:00", datetime(2027, 3, 28, 1, 30, 0, tzinfo=UTC)),
    ("clocks_back 12:00:00", datetime(2027, 10, 31, 11, 0, 0, tzinfo=UTC)),
])
def test_in_the_scenarios_time_zone(to, arrives):
    assert BERLIN.astimezone(UTC) + timedelta(seconds=seconds_to_advance("s", {"to": to}, BERLIN)) == arrives


def test_a_zone_without_changes_has_no_such_day():
    with pytest.raises(ValueError):
        seconds_to_advance("s", {"to": "clocks_back 12:00:00"}, FRIDAY)
