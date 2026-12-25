"""A broker that cannot start is reported at once, with its own words."""
import asyncio
import socket
import tempfile
import time
from pathlib import Path

import pytest

from oracle import procs


def test_a_broker_that_ends_is_reported_with_its_log():
    # Named as the harness names its own: CI lets mosquitto read only those
    # (scripts/ci-allow-mosquitto.sh).
    with tempfile.TemporaryDirectory(prefix="oracle-test-") as work, socket.socket() as taken:
        # Bound but not listening: the broker cannot have the port, and
        # nothing answers on it.
        taken.bind(("127.0.0.1", 0))
        begun = time.monotonic()
        with pytest.raises(RuntimeError, match="(?s)exited early.*in use"):
            asyncio.run(procs.start_broker(Path(work), taken.getsockname()[1]))
        assert time.monotonic() - begun < 10
