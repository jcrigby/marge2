"""Adversarial regression suite for hardened forth/marge-forth-asan and tools/forth-cc.

Reproduces every exploit & bug caught by the fresh-context adversarial review
and asserts 0 ASan/UBSan crashes, 0 hangs, strict auth/clock gating, and exact
`for:` hold-timer behavior.
"""
from __future__ import annotations

import base64
import hashlib
import json
import os
import pathlib
import socket
import struct
import subprocess
import sys
import tempfile
import time

REPO = pathlib.Path(__file__).resolve().parents[2]
FORTH_ASAN = REPO / "forth" / "marge-forth-asan"
FORTH_CC = REPO / "tools" / "forth-cc" / "target" / "release" / "marge-forth-cc"


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def build_raw_rom(strings: list[bytes], autos: list[bytes], trigs: list[bytes], code: bytes) -> bytes:
    spool = b"".join(strings)
    hdr = struct.pack(
        "<4sHHHHI II",
        b"MFB1",
        len(strings),
        len(autos),
        len(trigs),
        len(code),
        len(spool),
        0,
        0,
    )
    return hdr + spool + b"".join(autos) + b"".join(trigs) + code


def wait_port(port: int, proc: subprocess.Popen, timeout: float = 5.0) -> None:
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if proc.poll() is not None:
            raise RuntimeError(f"process exited early with rc={proc.returncode}")
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                return
        except OSError:
            time.sleep(0.03)
    raise TimeoutError(f"port {port} never opened")


def http_raw(port: int, payload: bytes) -> bytes:
    with socket.create_connection(("127.0.0.1", port), timeout=2.0) as s:
        s.sendall(payload)
        s.settimeout(0.6)
        chunks = []
        try:
            while True:
                b = s.recv(4096)
                if not b:
                    break
                chunks.append(b)
                if b"\r\n\r\n" in b"".join(chunks):
                    break
        except socket.timeout:
            pass
        return b"".join(chunks)


def check_no_sanitizer(log_path: pathlib.Path, label: str) -> None:
    txt = log_path.read_text(errors="replace")
    for bad in ("AddressSanitizer", "UndefinedBehaviorSanitizer", "runtime error:", "SEGV"):
        if bad in txt:
            raise AssertionError(f"{label}: sanitizer error found!\n{txt[-1500:]}")


def run_rom_loader_tests(td: pathlib.Path) -> None:
    # 1. Missing NUL terminator in string pool -> MUST be rejected at boot (rc != 0)
    bad_str = struct.pack("<H", 3) + b"abcX"  # missing \0!
    rom = build_raw_rom([bad_str], [], [], b"")
    p = td / "non_nul.mfb"
    p.write_bytes(rom)
    r = subprocess.run([str(FORTH_ASAN)], env={**os.environ, "MARGE_FORTH_IMAGE": str(p), "MARGE_HTTP_PORT": str(free_port())}, capture_output=True, text=True, timeout=5)
    assert r.returncode != 0, "non-NUL string pool ROM should be rejected!"

    # 2. Oversized ROM (>16384 B) -> MUST be rejected at boot (rc != 0)
    big = td / "big.mfb"
    big.write_bytes(b"MFB1" + b"\x00" * 20000)
    r2 = subprocess.run([str(FORTH_ASAN)], env={**os.environ, "MARGE_FORTH_IMAGE": str(big), "MARGE_HTTP_PORT": str(free_port())}, capture_output=True, text=True, timeout=5)
    assert r2.returncode != 0, "oversized ROM should be rejected!"

    # 3. OP_DEC_JNZ with INT32_MIN -> MUST NOT trigger UBSan signed integer overflow
    s0 = struct.pack("<H", 12) + b"automation.t\x00"
    s1 = struct.pack("<H", 1) + b"t\x00"
    s2 = struct.pack("<H", 3) + b"ev1\x00"
    # OP_LIT_I32 (-2147483648), OP_DEC_JNZ (+0), OP_EXIT
    code = struct.pack("<BiBhB", 0x01, -2147483648, 0x16, 0, 0x00)
    auto = struct.pack("<HHHBBHHH", 0xFFFF, 1, 0, 0, 1, 10, 0xFFFF, 0)
    trig = struct.pack("<HBBHHHI dd", 0, 1, 0, 2, 0xFFFF, 0xFFFF, 0, float("nan"), float("nan"))
    ub_rom = td / "ub_dec.mfb"
    ub_rom.write_bytes(build_raw_rom([s0, s1, s2], [auto], [trig], code))
    port = free_port()
    log = td / "ub.log"
    with open(log, "wb") as lf:
        proc = subprocess.Popen(
            [str(FORTH_ASAN)],
            env={
                **os.environ,
                "MARGE_TOKEN": "dev",
                "MARGE_HTTP_PORT": str(port),
                "MARGE_FORTH_IMAGE": str(ub_rom),
                "ASAN_OPTIONS": "detect_leaks=0:halt_on_error=1",
                "UBSAN_OPTIONS": "halt_on_error=1:print_stacktrace=1",
            },
            stdout=lf,
            stderr=lf,
        )
        try:
            wait_port(port, proc)
            resp = http_raw(port, b"POST /api/events/ev1 HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer dev\r\nContent-Length: 2\r\n\r\n{}")
            assert b"200 OK" in resp, f"unexpected resp: {resp!r}"
            assert proc.poll() is None, "process crashed on OP_DEC_JNZ INT32_MIN!"
        finally:
            proc.terminate()
            proc.wait(timeout=5)
    check_no_sanitizer(log, "OP_DEC_JNZ INT32_MIN")
    print("PASS: ROM loader (non-NUL, oversized) & OP_DEC_JNZ INT32_MIN")


def run_network_and_loop_tests(td: pathlib.Path) -> None:
    # Compile a self-triggering mode:restart loop + a `for:` hold automation
    y = td / "hard.yaml"
    y.write_text("""
- alias: loop_a
  mode: restart
  trigger:
    - platform: state
      entity_id: switch.a
      to: "on"
  action:
    - service: switch.turn_off
      target:
        entity_id: switch.a
- alias: loop_b
  mode: restart
  trigger:
    - platform: state
      entity_id: switch.a
      to: "off"
  action:
    - service: switch.turn_on
      target:
        entity_id: switch.a
- alias: hold_door
  trigger:
    - platform: state
      entity_id: binary_sensor.door
      to: "on"
      for: "00:05:00"
  action:
    - service: switch.turn_on
      target:
        entity_id: switch.alarm
""")
    rom = td / "hard.mfb"
    r = subprocess.run([str(FORTH_CC), str(y), str(rom)], capture_output=True, text=True)
    assert r.returncode == 0, f"compile failed: {r.stderr}"

    # Boot WITHOUT MARGE_TEST_CLOCK first to verify clock gate
    port = free_port()
    log = td / "net1.log"
    with open(log, "wb") as lf:
        proc = subprocess.Popen(
            [str(FORTH_ASAN)],
            env={
                **os.environ,
                "MARGE_TOKEN": "secret123",
                "MARGE_HTTP_PORT": str(port),
                "MARGE_FORTH_IMAGE": str(rom),
                "ASAN_OPTIONS": "detect_leaks=0:halt_on_error=1",
                "UBSAN_OPTIONS": "halt_on_error=1:print_stacktrace=1",
            },
            stdout=lf,
            stderr=lf,
        )
        try:
            wait_port(port, proc)

            # 1. HTTP Content-Length: -1 -> MUST return 400 and NOT crash
            resp = http_raw(port, b"POST /api/states/sensor.x HTTP/1.1\r\nHost: x\r\nContent-Length: -1\r\n\r\nA")
            assert b"400" in resp, f"expected 400 on Content-Length -1, got {resp!r}"
            assert proc.poll() is None

            # 2. HTTP Content-Length: 18446744073709551615 -> MUST return 413 and NOT crash
            resp = http_raw(port, b"POST /api/states/sensor.x HTTP/1.1\r\nHost: x\r\nContent-Length: 18446744073709551615\r\n\r\nA")
            assert b"413" in resp, f"expected 413 on huge Content-Length, got {resp!r}"
            assert proc.poll() is None

            # 3. WebSocket 64-bit plen = 0xFFFFFFFFFFFFFFFF before auth -> MUST close, NOT crash
            key = base64.b64encode(b"0123456789abcdef").decode()
            with socket.create_connection(("127.0.0.1", port), timeout=2.0) as ws:
                ws.sendall(
                    f"GET /api/websocket HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\n"
                    f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n".encode()
                )
                ws.recv(4096)
                # 14-byte malicious masked frame with 64-bit plen = 0xFFFFFFFFFFFFFFFF
                bad_frame = bytes([0x81, 0xFF]) + b"\xff" * 8 + b"\x11\x22\x33\x44"
                ws.sendall(bad_frame)
                time.sleep(0.1)
            assert proc.poll() is None, "process crashed on malicious 64-bit WS frame!"

            # 4. Unauthenticated /api/forth/stats & /api/forth/listing -> MUST return 401
            for ep in (b"/api/forth/stats", b"/api/forth/listing"):
                r401 = http_raw(port, b"GET " + ep + b" HTTP/1.1\r\nHost: x\r\n\r\n")
                assert b"401" in r401, f"expected 401 on unauth {ep!r}, got {r401!r}"

            # 5. Ungated /api/oracle_clock/advance -> MUST return 404 when MARGE_TEST_CLOCK unset
            r404 = http_raw(
                port,
                b"POST /api/oracle_clock/advance HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer secret123\r\nContent-Length: 15\r\n\r\n{\"seconds\":600}",
            )
            assert b"404" in r404, f"expected 404 on disabled oracle_clock, got {r404!r}"

            # 6. JSON injection in /api/events/<etype> -> MUST be escaped valid JSON with single "message" key
            inj = http_raw(
                port,
                b'POST /api/events/foo","injected":true,"x":" HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer secret123\r\nContent-Length: 2\r\n\r\n{}',
            )
            body = inj.split(b"\r\n\r\n", 1)[1]
            parsed = json.loads(body)
            assert list(parsed.keys()) == ["message"], f"JSON injection succeeded: {parsed}"

            # 7. Deeply nested JSON (depth 200) -> MUST be rejected cleanly, no stack overflow
            deep = b"{" * 200 + b"}" * 200
            rdeep = http_raw(
                port,
                f"POST /api/states/sensor.deep HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer secret123\r\nContent-Length: {len(deep)}\r\n\r\n".encode()
                + deep,
            )
            assert b"400" in rdeep, f"expected 400 on depth-200 JSON, got {rdeep!r}"

            # 8. Self-triggering mode:restart loop -> MUST survive without stack overflow
            rloop = http_raw(
                port,
                b'POST /api/states/switch.a HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer secret123\r\nContent-Length: 14\r\n\r\n{"state":"on"}',
            )
            assert b"201" in rloop or b"200" in rloop, f"unexpected loop resp: {rloop!r}"
            assert proc.poll() is None, "process crashed on self-triggering mode:restart loop!"

            # 9. 35 Slowloris idle sockets -> 36th legitimate request MUST still succeed (200 OK)
            slow = []
            try:
                for _ in range(35):
                    s = socket.create_connection(("127.0.0.1", port), timeout=1.0)
                    s.sendall(b"GET /api/ HTTP/1.1\r\nHost: slow")
                    slow.append(s)
                ok_resp = http_raw(port, b"GET /api/ HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer secret123\r\n\r\n")
                assert b"200 OK" in ok_resp, f"Slowloris locked out legitimate client: {ok_resp!r}"
            finally:
                for s in slow:
                    s.close()
        finally:
            proc.terminate()
            proc.wait(timeout=5)
    check_no_sanitizer(log, "network/loop probes")
    print("PASS: HTTP Content-Length, WS 64-bit plen, auth, clock gate, JSON escape, deep JSON, loop, Slowloris")

    # 10. Verify `for: "00:05:00"` hold timer with MARGE_TEST_CLOCK=advanceable
    port2 = free_port()
    log2 = td / "hold.log"
    with open(log2, "wb") as lf:
        proc = subprocess.Popen(
            [str(FORTH_ASAN)],
            env={
                **os.environ,
                "MARGE_TOKEN": "dev",
                "MARGE_HTTP_PORT": str(port2),
                "MARGE_FORTH_IMAGE": str(rom),
                "MARGE_TEST_CLOCK": "advanceable",
                "ASAN_OPTIONS": "detect_leaks=0:halt_on_error=1",
                "UBSAN_OPTIONS": "halt_on_error=1:print_stacktrace=1",
            },
            stdout=lf,
            stderr=lf,
        )
        try:
            wait_port(port2, proc)
            hdr = b"Host: x\r\nAuthorization: Bearer dev\r\n"
            def hold_triggered():
                resp = http_raw(port2, b"GET /api/states/automation.hold_door HTTP/1.1\r\n" + hdr + b"\r\n")
                st = json.loads(resp.split(b"\r\n\r\n", 1)[1])
                return st.get("attributes", {}).get("last_triggered")

            http_raw(port2, b"POST /api/states/binary_sensor.door HTTP/1.1\r\n" + hdr + b'Content-Length: 14\r\n\r\n{"state":"on"}')
            # Immediately after opening door, hold_door MUST NOT have triggered!
            assert hold_triggered() is None, f"`for: 5m` fired immediately!"
            # Advance 290s (still < 300s) -> MUST still be None!
            http_raw(port2, b"POST /api/oracle_clock/advance HTTP/1.1\r\n" + hdr + b'Content-Length: 15\r\n\r\n{"seconds":290}')
            assert hold_triggered() is None, f"`for: 5m` fired early at 290s!"
            # Close door at 290s -> cancels hold! Advance another 60s -> MUST stay None!
            http_raw(port2, b"POST /api/states/binary_sensor.door HTTP/1.1\r\n" + hdr + b'Content-Length: 15\r\n\r\n{"state":"off"}')
            http_raw(port2, b"POST /api/oracle_clock/advance HTTP/1.1\r\n" + hdr + b'Content-Length: 14\r\n\r\n{"seconds":60}')
            assert hold_triggered() is None, f"cancelled hold still fired!"
            # Re-open door and advance full 301s -> NOW hold_door MUST trigger!
            http_raw(port2, b"POST /api/states/binary_sensor.door HTTP/1.1\r\n" + hdr + b'Content-Length: 14\r\n\r\n{"state":"on"}')
            http_raw(port2, b"POST /api/oracle_clock/advance HTTP/1.1\r\n" + hdr + b'Content-Length: 15\r\n\r\n{"seconds":301}')
            assert hold_triggered() is not None, f"`for: 5m` did not fire after 301s!"
        finally:
            proc.terminate()
            proc.wait(timeout=5)
    check_no_sanitizer(log2, "for: hold timer")
    print("PASS: `for: 00:05:00` hold timer (wait, cancel, fire)")


def main() -> int:
    with tempfile.TemporaryDirectory(prefix="oracle-hardening-") as td:
        p = pathlib.Path(td)
        run_rom_loader_tests(p)
        run_network_and_loop_tests(p)
    print("ALL ADVERSARIAL HARDENING REGRESSION TESTS PASSED (0 ASan/UBSan errors)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
