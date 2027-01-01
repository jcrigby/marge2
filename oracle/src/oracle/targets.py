"""The two systems under comparison, behind one interface.

A target is given a broker port and a config directory holding HA-format
YAML (automations.yaml, scripts.yaml, scenes.yaml). It must expose the HA
REST and WebSocket API on `base_url`, accept `token` as a bearer token, and
connect to the broker as an MQTT client.
"""
from __future__ import annotations

import asyncio
import json
import os
import shutil
import subprocess
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path

import aiohttp
import yaml

from . import procs

ROOT = Path(__file__).resolve().parents[2]  # oracle/
REPO = ROOT.parent
CACHE = Path(os.environ.get("ORACLE_CACHE", ROOT / ".cache"))
HA_VERSION = (ROOT / "HA_VERSION").read_text().strip()
HA_PYTHON = "3.14"

CONFIG_FILES = {"automations": "automations.yaml", "scripts": "scripts.yaml", "scenes": "scenes.yaml"}
EMPTY = {"automations": [], "scripts": {}, "scenes": []}
HELPER_FILES = {
    "input_boolean": "input_boolean.yaml",
    "input_text": "input_text.yaml",
    "input_number": "input_number.yaml",
    "input_select": "input_select.yaml",
    "input_datetime": "input_datetime.yaml",
}
ALL_CONFIG_FILES = {**CONFIG_FILES, **HELPER_FILES}


@dataclass
class Target:
    name: str
    base_url: str
    token: str
    proc: subprocess.Popen
    log: Path
    boot_s: float = 0.0  # spawn until /api/config reported RUNNING
    cmd: list[str] = field(default_factory=list)
    env: dict[str, str] = field(default_factory=dict)
    ready_timeout: float = 120.0
    config_dir: Path | None = None  # where the scenario's YAML files are

    async def stop(self) -> None:
        await procs.stop(self.proc, 60)

    async def restart(self, kill: bool = False, ahead: float = 0) -> None:
        """Stop the target as a service manager would, with SIGTERM, or end it
        at once with SIGKILL, as a crash or a power cut would; then start it
        again with the same command, configuration and storage, and its wall
        clock `ahead` seconds ahead."""
        if ahead:
            self.env = {**self.env, "ORACLE_CLOCK_OFFSET": repr(ahead), "MARGE_TEST_CLOCK": f"advanceable+{ahead!r}"}
        if kill:
            await procs.kill(self.proc)
        else:
            await self.stop()
        with self.log.open("ab") as f:
            f.write(b"\n==== oracle: restart (killed) ====\n" if kill else b"\n==== oracle: restart ====\n")
        t0 = time.monotonic()
        self.proc = procs.spawn(self.cmd, self.log, env=self.env, append=True)
        await _wait_running(self, self.ready_timeout)
        self.boot_s = round(time.monotonic() - t0, 3)


def as_yaml(value) -> str:
    """What a configuration file holds: text goes in as it is, for scenarios
    about how YAML is read; anything else is written with quotes where text
    could be taken for something else."""
    return value if isinstance(value, str) else yaml.safe_dump(value, sort_keys=False)


def write_scenario_config(cfg_dir: Path, config: dict) -> None:
    for key, fname in CONFIG_FILES.items():
        (cfg_dir / fname).write_text(as_yaml(config.get(key, EMPTY[key])))
    for key, fname in HELPER_FILES.items():
        if key in config:
            (cfg_dir / fname).write_text(as_yaml(config[key]))


def rewrite_config(cfg_dir: Path, changes: dict) -> None:
    """Carry out a `config` step: replace the files it names with the YAML
    given (or the text given, as it is), leaving the others; `remove: [names]` deletes files and
    `empty: [names]` leaves them empty (zero bytes, unlike `null`)."""
    changes = dict(changes)
    remove = changes.pop("remove", [])
    empty = changes.pop("empty", [])
    named = [*changes, *remove, *empty]
    unknown = set(named) - set(ALL_CONFIG_FILES)
    if unknown:
        raise ValueError(f"config step: unknown files {sorted(unknown)}; known: {sorted(ALL_CONFIG_FILES)}")
    if len(named) != len(set(named)):
        raise ValueError(f"config step: a file is named twice in {named}")
    for key, value in changes.items():
        (cfg_dir / ALL_CONFIG_FILES[key]).write_text(as_yaml(value))
    for key in remove:
        (cfg_dir / ALL_CONFIG_FILES[key]).unlink(missing_ok=True)
    for key in empty:
        (cfg_dir / ALL_CONFIG_FILES[key]).write_text("")


# --------------------------------------------------------------------------
# Home Assistant (the oracle)

HA_CONFIG = """\
homeassistant:
  name: Oracle
  latitude: 40.0
  longitude: -105.0
  elevation: 1600
  unit_system: metric
  time_zone: {time_zone}
  country: US
  currency: USD
http:
  server_host: 127.0.0.1
  server_port: {port}
api:
websocket_api:
config:
automation: !include automations.yaml
script: !include scripts.yaml
scene: !include scenes.yaml
"""

CLIENT_ID = "http://127.0.0.1/"


def _ha_dir() -> Path:
    return CACHE / f"ha-{HA_VERSION}"


def _run(cmd: list[str]) -> None:
    env = {k: v for k, v in os.environ.items() if k != "UV_NATIVE_TLS"}
    env.setdefault("UV_SYSTEM_CERTS", "1")
    subprocess.run(cmd, check=True, env=env)


async def _wait_http(url: str, proc: subprocess.Popen, log: Path, timeout: float, headers=None) -> None:
    deadline = asyncio.get_running_loop().time() + timeout
    async with aiohttp.ClientSession() as s:
        while True:
            if proc.poll() is not None:
                raise RuntimeError(f"process exited early (code {proc.returncode}):\n{procs.log_tail(log)}")
            try:
                async with s.get(url, headers=headers) as r:
                    if r.status == 200:
                        return
            except aiohttp.ClientError:
                pass
            if asyncio.get_running_loop().time() > deadline:
                raise TimeoutError(f"{url} not ready after {timeout}s:\n{procs.log_tail(log)}")
            await asyncio.sleep(0.1)


async def _wait_running(t: "Target", timeout: float) -> None:
    """A target is ready when /api/config reports state RUNNING, i.e. startup has finished."""
    deadline = asyncio.get_running_loop().time() + timeout
    last = "no response"
    async with aiohttp.ClientSession(headers={"Authorization": f"Bearer {t.token}"}) as s:
        while True:
            if t.proc.poll() is not None:
                raise RuntimeError(f"{t.name} exited early (code {t.proc.returncode}):\n{procs.log_tail(t.log)}")
            try:
                async with s.get(f"{t.base_url}/api/config") as r:
                    last = f"HTTP {r.status}"
                    if r.status == 200:
                        state = (await r.json()).get("state")
                        last = f"state={state}"
                        if state == "RUNNING":
                            return
            except aiohttp.ClientError as e:
                last = type(e).__name__
            if asyncio.get_running_loop().time() > deadline:
                raise TimeoutError(
                    f"{t.name}: GET /api/config never reported state RUNNING within {timeout}s "
                    f"(last: {last}):\n{procs.log_tail(t.log)}")
            await asyncio.sleep(0.005)


async def ensure_ha_template() -> Path:
    """Install the pinned HA once and prepare an onboarded config directory.

    The template holds an owner account, a long-lived token and an MQTT config
    entry. Every scenario run starts from a fresh copy of it.
    """
    base = _ha_dir()
    meta = base / "meta.json"
    if meta.exists():
        return base
    venv = base / "venv"
    if not (venv / "bin" / "hass").exists():
        base.mkdir(parents=True, exist_ok=True)
        _run(["uv", "venv", "-q", "--python", HA_PYTHON, str(venv)])
        _run(["uv", "pip", "install", "-q", "--python", str(venv / "bin" / "python"), f"homeassistant=={HA_VERSION}"])

    cfg = base / "template"
    shutil.rmtree(cfg, ignore_errors=True)
    cfg.mkdir(parents=True)
    port = procs.free_port()
    (cfg / "configuration.yaml").write_text(HA_CONFIG.format(port=port, time_zone="UTC"))
    write_scenario_config(cfg, {})
    # Named as every broker's directory is: CI allows mosquitto no other
    # (scripts/ci-allow-mosquitto.sh).
    broker_dir = Path(tempfile.mkdtemp(prefix="oracle-setup-"))
    broker, mqtt_port = await procs.start_broker(broker_dir)
    log = base / "template.log"
    proc = procs.spawn([str(venv / "bin" / "hass"), "-c", str(cfg)], log)
    url = f"http://127.0.0.1:{port}"
    try:
        await _wait_http(f"{url}/api/onboarding", proc, log, 180)
        async with aiohttp.ClientSession() as s:
            async with s.post(f"{url}/api/onboarding/users", json={
                "client_id": CLIENT_ID, "name": "Oracle", "username": "oracle",
                "password": "oracle-local-only", "language": "en",
            }) as r:
                r.raise_for_status()
                code = (await r.json())["auth_code"]
            async with s.post(f"{url}/auth/token", data={
                "client_id": CLIENT_ID, "grant_type": "authorization_code", "code": code,
            }) as r:
                r.raise_for_status()
                access = (await r.json())["access_token"]
            hdr = {"Authorization": f"Bearer {access}"}
            async with s.ws_connect(f"{url}/api/websocket") as ws:
                await ws.receive_json()
                await ws.send_json({"type": "auth", "access_token": access})
                await ws.receive_json()
                await ws.send_json({"id": 1, "type": "auth/long_lived_access_token",
                                    "client_name": "oracle-harness", "lifespan": 3650})
                token = (await ws.receive_json())["result"]
            async with s.post(f"{url}/api/config/config_entries/flow", headers=hdr,
                              json={"handler": "mqtt", "show_advanced_options": False}) as r:
                r.raise_for_status()
                flow = await r.json()
            if flow.get("type") != "form" or flow.get("step_id") != "broker":
                raise RuntimeError(f"unexpected MQTT flow step: {flow}")
            async with s.post(f"{url}/api/config/config_entries/flow/{flow['flow_id']}", headers=hdr,
                              json={"broker": "127.0.0.1", "port": mqtt_port, "protocol": "5",
                                    "other_settings": {"set_client_cert": False, "set_ca_cert": "off",
                                                       "transport": "tcp"}}) as r:
                if r.status != 200:
                    raise RuntimeError(f"MQTT flow rejected ({r.status}): {await r.text()}; form was {flow}")
                done = await r.json()
            if done.get("type") != "create_entry":
                raise RuntimeError(f"MQTT flow did not create an entry: {done}")
            await asyncio.sleep(2)  # let the integration finish loading before shutdown
    finally:
        await procs.stop(proc, 60)
        await procs.stop(broker)
        shutil.rmtree(broker_dir, ignore_errors=True)
    for junk in ("home-assistant.log", "home-assistant.log.1", "home-assistant.log.fault"):
        (cfg / junk).unlink(missing_ok=True)
    meta.write_text(json.dumps({"token": token, "version": HA_VERSION}))
    return base


async def start_ha(workdir: Path, mqtt_port: int, config: dict, clock: bool = False) -> Target:
    """`clock` loads the harness's clock control; only a scenario that
    moves the clock asks for it, so every other runs an untouched oracle."""
    base = await ensure_ha_template()
    token = json.loads((base / "meta.json").read_text())["token"]
    cfg = workdir / "ha-config"
    shutil.copytree(base / "template", cfg)
    port = procs.free_port()
    if clock:
        shutil.copytree(Path(__file__).parent / "ha_clock", cfg / "custom_components" / "oracle_clock",
                        ignore=shutil.ignore_patterns("__pycache__"))
    helper_lines = "".join(f"{key}: !include {fname}\n" for key, fname in HELPER_FILES.items() if key in config)
    (cfg / "configuration.yaml").write_text(
        HA_CONFIG.format(port=port, time_zone=config.get("time_zone", "UTC"))
        + helper_lines
        + ("oracle_clock:\n" if clock else "")
    )
    write_scenario_config(cfg, config)
    entries_path = cfg / ".storage" / "core.config_entries"
    entries = json.loads(entries_path.read_text())
    patched = 0
    for e in entries["data"]["entries"]:
        if e["domain"] == "mqtt":
            e["data"]["port"] = mqtt_port
            patched += 1
    if patched != 1:
        raise RuntimeError(f"expected exactly one MQTT config entry in the template, found {patched}")
    entries_path.write_text(json.dumps(entries))
    # Since the 2026 HTTP-settings migration the listen port lives in storage,
    # not YAML; the YAML value only matters on the template's first boot.
    http_path = cfg / ".storage" / "http"
    http = json.loads(http_path.read_text())
    http["data"]["stable"].update(server_port=port, server_host=["127.0.0.1"])
    # The template's first boot leaves the same address pending as well, as
    # an unconfirmed trial. Home Assistant reverts a trial and restarts five
    # minutes on, which a scenario that moves the clock would run into.
    http["data"]["pending"] = None
    http_path.write_text(json.dumps(http))
    log = workdir / "ha.log"
    t0 = time.monotonic()
    cmd = [str(base / "venv" / "bin" / "hass"), "-c", str(cfg)]
    proc = procs.spawn(cmd, log)
    t = Target("ha", f"http://127.0.0.1:{port}", token, proc, log, cmd=cmd, config_dir=cfg)
    try:
        await _wait_running(t, 120)
        t.boot_s = round(time.monotonic() - t0, 3)
    except BaseException:
        await t.stop()
        raise
    return t


# --------------------------------------------------------------------------
# Marge (the system under test)

MARGE_TOKEN = "marge-harness-token"


def marge_binary() -> Path:
    return Path(os.environ.get("MARGE_BIN", REPO / "target" / "debug" / "marge"))


async def start_marge(workdir: Path, mqtt_port: int, config: dict, clock: bool = False) -> Target:
    binary = marge_binary()
    if not binary.exists():
        raise RuntimeError(f"{binary} not found; run `cargo build` first (or set MARGE_BIN)")
    cfg = workdir / "marge-config"
    cfg.mkdir()
    write_scenario_config(cfg, config)
    port = procs.free_port()
    log = workdir / "marge.log"
    t0 = time.monotonic()
    env = {
        "MARGE_CONFIG_DIR": str(cfg),
        "MARGE_HTTP_PORT": str(port),
        "MARGE_MQTT_HOST": "127.0.0.1",
        "MARGE_MQTT_PORT": str(mqtt_port),
        "MARGE_TOKEN": MARGE_TOKEN,
    }
    if "time_zone" in config:
        env["MARGE_TIME_ZONE"] = config["time_zone"]
    if clock:
        env["MARGE_TEST_CLOCK"] = "advanceable"
    proc = procs.spawn([str(binary)], log, env=env)
    t = Target("marge", f"http://127.0.0.1:{port}", MARGE_TOKEN, proc, log, cmd=[str(binary)], env=env,
               ready_timeout=15, config_dir=cfg)
    try:
        await _wait_running(t, 15)
        t.boot_s = round(time.monotonic() - t0, 3)
    except BaseException:
        await t.stop()
        raise
    return t


STARTERS = {"ha": start_ha, "marge": start_marge}
