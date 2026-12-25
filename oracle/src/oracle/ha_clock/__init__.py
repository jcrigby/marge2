"""Move the oracle's clocks forward on request, for the harness only.

Loaded only into the oracle's own configuration (`oracle_clock:`), never
into a real install. `POST /api/oracle_clock/advance {"seconds": s}` adds
s to an offset that both of Home Assistant's clocks carry from then on:

- the event loop's clock (`loop.time`), which delays, `for:` and every
  `call_later` are scheduled on, so timers that fall due fire at once;
- the wall clock (`time.time`, `dt_util.utcnow`, `dt_util.now` and the
  module attributes bound to them), which timestamps, point-in-time
  trackers and templates read.

A restart ends the process and the offset with it, so the harness starts the
next one with ORACLE_CLOCK_OFFSET, by which the wall clock is ahead from
this integration's setup on. The loop's clock is left alone then: where it
starts means nothing, and moving it would end the waits of the startup.

The answer comes once the loop has run the callbacks that fell due, so
the harness's barrier that follows sees what they did. An HTTP view, not
a service, so that nothing about the clock appears on the event bus.
"""
from __future__ import annotations

import asyncio
import datetime as dt
import os
import sys
import time
from functools import partial

from aiohttp import web

from homeassistant.components.http import HomeAssistantView
from homeassistant.core import HomeAssistant
from homeassistant.helpers.typing import ConfigType
import homeassistant.util.dt as dt_util

DOMAIN = "oracle_clock"


class _Clock:
    def __init__(self, hass: HomeAssistant) -> None:
        self.offset = float(os.environ.get("ORACLE_CLOCK_OFFSET", "0"))  # the wall clock's
        self.loop_offset = 0.0
        self.loop = hass.loop
        self.real_loop_time = hass.loop.time
        self.real_time = time.time
        self.real_utcnow = dt_util.utcnow
        self.real_now = dt_util.now
        self.loop.time = lambda: self.real_loop_time() + self.loop_offset
        self.time = lambda: self.real_time() + self.offset
        self.utcnow = lambda: dt.datetime.fromtimestamp(self.time(), dt.UTC)
        self.now = lambda time_zone=None: dt.datetime.fromtimestamp(self.time(), time_zone or dt_util.get_default_time_zone())
        self.rebind()

    def rebind(self) -> None:
        """Point every module attribute bound to a real clock at ours,
        including in modules imported since the last call."""
        swap = {id(self.real_time): self.time, id(self.real_utcnow): self.utcnow, id(self.real_now): self.now}
        for module in list(sys.modules.values()):
            names = getattr(module, "__dict__", None)
            if not names or module is sys.modules[__name__]:
                continue
            for name, value in list(names.items()):
                if id(value) in swap and value in (self.real_time, self.real_utcnow, self.real_now):
                    names[name] = swap[id(value)]

    async def advance(self, seconds: float) -> None:
        self.rebind()
        self.offset += seconds
        self.loop_offset += seconds
        # Let the loop run what fell due, and what that started, before
        # answering: a few turns of the loop, as `call_soon` callbacks run
        # after the timers that are due.
        for _ in range(8):
            await asyncio.sleep(0)


class AdvanceView(HomeAssistantView):
    url = "/api/oracle_clock/advance"
    name = "api:oracle_clock:advance"

    def __init__(self, clock: _Clock) -> None:
        self.clock = clock

    async def post(self, request: web.Request) -> web.Response:
        body = await request.json()
        seconds = body.get("seconds")
        if not isinstance(seconds, (int, float)) or isinstance(seconds, bool) or seconds <= 0:
            return self.json_message("seconds must be a positive number", 400)
        await self.clock.advance(float(seconds))
        return self.json({"offset": self.clock.offset})


async def async_setup(hass: HomeAssistant, config: ConfigType) -> bool:
    hass.http.register_view(AdvanceView(_Clock(hass)))
    return True
