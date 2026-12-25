"""Process and port helpers shared by every target."""
from __future__ import annotations

import asyncio
import os
import signal
import socket
import subprocess
from pathlib import Path


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


async def wait_port(port: int, proc: subprocess.Popen, log: Path, timeout: float = 30.0) -> None:
    """Wait until `proc` listens on the port. If it ends first, say so at
    once, with what it logged."""
    deadline = asyncio.get_running_loop().time() + timeout
    while True:
        try:
            _, w = await asyncio.open_connection("127.0.0.1", port)
            w.close()
            return
        except OSError:
            if proc.poll() is not None:
                raise RuntimeError(f"process exited early (code {proc.returncode}):\n{log_tail(log)}")
            if asyncio.get_running_loop().time() > deadline:
                raise TimeoutError(f"nothing listening on port {port} after {timeout}s")
            await asyncio.sleep(0.05)


def spawn(cmd: list[str], log: Path, env: dict[str, str] | None = None, append: bool = False) -> subprocess.Popen:
    log.parent.mkdir(parents=True, exist_ok=True)
    return subprocess.Popen(
        cmd,
        stdout=log.open("ab" if append else "wb"),
        stderr=subprocess.STDOUT,
        env={**os.environ, **(env or {})},
        start_new_session=True,
    )


async def stop(proc: subprocess.Popen, timeout: float = 20.0) -> None:
    if proc.poll() is not None:
        return
    proc.send_signal(signal.SIGTERM)
    try:
        await asyncio.to_thread(proc.wait, timeout)
    except subprocess.TimeoutExpired:
        proc.kill()
        await asyncio.to_thread(proc.wait)


async def kill(proc: subprocess.Popen) -> None:
    """End the process with SIGKILL: no chance to save or say goodbye."""
    if proc.poll() is None:
        proc.kill()
    await asyncio.to_thread(proc.wait)


def log_tail(log: Path, lines: int = 25) -> str:
    if not log.exists():
        return "(no log)"
    return "\n".join(log.read_text(errors="replace").splitlines()[-lines:])


async def start_broker(workdir: Path, port: int | None = None) -> tuple[subprocess.Popen, int]:
    """Start a private mosquitto so retained messages never leak between runs.

    With `port`, start it again on the port it had, as after an outage. It
    keeps nothing, so retained messages from before the outage are gone.
    """
    port = port or free_port()
    # set_tcp_nodelay: without it every barrier's round trip waited on a
    # delayed acknowledgement, adding about 40 ms to each step on both sides
    # and hiding the latencies being compared.
    conf = workdir / "mosquitto.conf"
    conf.write_text(f"listener {port} 127.0.0.1\nallow_anonymous true\npersistence false\nset_tcp_nodelay true\n")
    proc = spawn(["mosquitto", "-c", str(conf)], workdir / "mosquitto.log")
    await wait_port(port, proc, workdir / "mosquitto.log")
    return proc, port


_TICK = os.sysconf("SC_CLK_TCK")


def usage(pid: int) -> dict:
    """Memory and CPU of a target: every process in the session `spawn` created.

    rss_mb is resident memory now, peak_rss_mb the high-water mark, cpu_s the
    user+system CPU time consumed so far.
    """
    rss = peak = ticks = 0
    for d in Path("/proc").iterdir():
        if not d.name.isdigit():
            continue
        try:
            stat = (d / "stat").read_text()
            fields = stat[stat.rindex(")") + 2:].split()
            if int(fields[3]) != pid:  # session id
                continue
            ticks += int(fields[11]) + int(fields[12])
            for line in (d / "status").read_text().splitlines():
                if line.startswith("VmRSS:"):
                    rss += int(line.split()[1])
                elif line.startswith("VmHWM:"):
                    peak += int(line.split()[1])
        except (OSError, ValueError, IndexError):
            continue  # the process went away while we were reading it
    return {"rss_mb": round(rss / 1024, 1), "peak_rss_mb": round(peak / 1024, 1), "cpu_s": round(ticks / _TICK, 2)}
