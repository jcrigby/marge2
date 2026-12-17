"""Structural diff of two canonical traces, reported as readable paths."""
from __future__ import annotations

import json


def _short(v, limit: int = 200) -> str:
    s = json.dumps(v, sort_keys=True, default=str)
    return s if len(s) <= limit else s[: limit - 3] + "..."


def _label(item, i: int) -> str:
    if isinstance(item, dict):
        for k in ("id", "entity_id", "topic", "event_type"):
            if isinstance(item.get(k), str):
                return f"{i}:{item[k]}"
    return str(i)


def diff(expected, actual, path: str = "") -> list[dict]:
    """Return [{path, expected, actual}], empty when the traces match."""
    if type(expected) is not type(actual):
        return [{"path": path or "/", "expected": _short(expected), "actual": _short(actual)}]
    if isinstance(expected, dict):
        out = []
        for k in sorted(set(expected) | set(actual)):
            p = f"{path}.{k}" if path else k
            if k not in actual:
                out.append({"path": p, "expected": _short(expected[k]), "actual": "<missing>"})
            elif k not in expected:
                out.append({"path": p, "expected": "<absent>", "actual": _short(actual[k])})
            else:
                out += diff(expected[k], actual[k], p)
        return out
    if isinstance(expected, list):
        out = []
        for i in range(max(len(expected), len(actual))):
            if i >= len(actual):
                out.append({"path": f"{path}[{_label(expected[i], i)}]", "expected": _short(expected[i]),
                            "actual": "<missing>"})
            elif i >= len(expected):
                out.append({"path": f"{path}[{_label(actual[i], i)}]", "expected": "<absent>",
                            "actual": _short(actual[i])})
            else:
                out += diff(expected[i], actual[i], f"{path}[{_label(expected[i], i)}]")
        return out
    if expected != actual:
        return [{"path": path, "expected": _short(expected), "actual": _short(actual)}]
    return []
