"""High-level cua operations for a Python cell."""
from __future__ import annotations

import os
import time
from typing import Any

from .client import CuaError, HostClient

_client: HostClient | None = None
_last: dict[str, Any] | None = None
_events: list[dict[str, Any]] = []


def _reset_events() -> None:
    global _events
    _events = []


def events() -> list[dict[str, Any]]:
    return list(_events)


def clear_events() -> None:
    _reset_events()


def images() -> list[str]:
    seen: set[str] = set()
    out: list[str] = []
    for event in _events:
        for path in event.get("images", []):
            if path not in seen:
                seen.add(path)
                out.append(path)
    return out


def _host() -> HostClient:
    global _client
    if _client is None:
        _client = HostClient()
    return _client


def _default_width() -> int:
    try:
        return int(os.environ.get("CUA_PYTHON_MAX_WIDTH", "1280"))
    except ValueError:
        return 1280


def _target(window: str | None, hwnd: int | None, observation: dict | None = None) -> dict:
    if hwnd:
        return {"hwnd": int(hwnd)}
    if window:
        return {"window": str(window)}
    if observation:
        win = observation.get("window") or {}
        if win.get("hwnd"):
            return {"hwnd": int(win["hwnd"])}
        return {"observation_id": observation.get("observation_id")}
    return {}


def _record(op: str, detail: dict, response: dict, started: float) -> None:
    images = []
    shot = response.get("screenshot")
    if isinstance(shot, dict) and shot.get("path"):
        images.append(shot["path"])
    entry = {
        "op": op,
        "ok": bool(response.get("ok")),
        "elapsed_ms": round((time.perf_counter() - started) * 1000, 2),
        **detail,
        "images": images,
    }
    _events.append(entry)


def observe(
    window: str | None = None,
    hwnd: int | None = None,
    scope: str = "window",
    depth: int = 12,
    max_nodes: int = 2000,
    patterns: bool = False,
    screenshot: bool = True,
    max_width: int | None = None,
    **kwargs: Any,
) -> dict:
    req = {
        "scope": scope,
        "depth": int(depth),
        "max_nodes": int(max_nodes),
        "patterns": bool(patterns),
        "screenshot": bool(screenshot),
        "max_width": int(max_width or _default_width()),
        **_target(window, hwnd),
        **kwargs,
    }
    started = time.perf_counter()
    response = _host().call("observe", **req)
    global _last
    _last = response
    _record("observe", {"node_count": response.get("node_count"), "window": response.get("window")}, response, started)
    return response


def screenshot(
    window: str | None = None,
    hwnd: int | None = None,
    scope: str = "window",
    max_width: int | None = None,
    **kwargs: Any,
) -> dict:
    req = {
        "scope": scope,
        "max_width": int(max_width or _default_width()),
        **_target(window, hwnd),
        **kwargs,
    }
    started = time.perf_counter()
    response = _host().call("screenshot", **req)
    _record("screenshot", {}, response, started)
    return response


def last_observation() -> dict | None:
    return _last


def click(
    index: int | None = None,
    x: int | None = None,
    y: int | None = None,
    x_pct: int | None = None,
    y_pct: int | None = None,
    window: str | None = None,
    hwnd: int | None = None,
    right: bool = False,
    double: bool = False,
    background: bool = False,
    observation_id: str | None = None,
    shot_id: str | None = None,
    consume_shot: bool = False,
    **kwargs: Any,
) -> dict:
    obs = None
    if observation_id:
        obs = {"observation_id": observation_id}
    elif _last:
        obs = _last
    req: dict[str, Any] = {
        **_target(window, hwnd, obs),
        "right": bool(right),
        "double": bool(double),
        "background": bool(background),
        "consume_shot": bool(consume_shot),
        **kwargs,
    }
    if index is not None:
        req["index"] = int(index)
        req["observation_id"] = observation_id or (_last or {}).get("observation_id")
    else:
        if x is not None:
            req["x"] = int(x)
        if y is not None:
            req["y"] = int(y)
        if x_pct is not None:
            req["x_pct"] = int(x_pct)
        if y_pct is not None:
            req["y_pct"] = int(y_pct)
        req["shot_id"] = shot_id or (_last or {}).get("shot_id")
        if req["shot_id"] is None:
            raise CuaError("coordinate click needs shot_id; call observe()/screenshot() first")
    started = time.perf_counter()
    response = _host().call("click", **req)
    _record("click", {"index": index, "x": x, "y": y, "x_pct": x_pct, "y_pct": y_pct}, response, started)
    return response


def type(
    text: str,
    window: str | None = None,
    hwnd: int | None = None,
    index: int | None = None,
    background: bool = False,
    observation_id: str | None = None,
    **kwargs: Any,
) -> dict:
    req: dict[str, Any] = {
        "text": str(text),
        "background": bool(background),
        **_target(window, hwnd, _last if observation_id is None else {"observation_id": observation_id}),
        **kwargs,
    }
    if index is not None:
        req["index"] = int(index)
        req["observation_id"] = observation_id or (_last or {}).get("observation_id")
    started = time.perf_counter()
    response = _host().call("type", **req)
    _record("type", {"chars": len(str(text)), "index": index}, response, started)
    return response


def set_value(
    value: str,
    index: int,
    window: str | None = None,
    hwnd: int | None = None,
    observation_id: str | None = None,
    **kwargs: Any,
) -> dict:
    req: dict[str, Any] = {
        "value": str(value),
        "index": int(index),
        "observation_id": observation_id or (_last or {}).get("observation_id"),
        **_target(window, hwnd, _last),
        **kwargs,
    }
    started = time.perf_counter()
    response = _host().call("set_value", **req)
    _record("set_value", {"index": index}, response, started)
    return response


def key(
    keys: str,
    window: str | None = None,
    hwnd: int | None = None,
    background: bool = False,
    **kwargs: Any,
) -> dict:
    req: dict[str, Any] = {
        "keys": str(keys),
        "background": bool(background),
        **_target(window, hwnd, _last),
        **kwargs,
    }
    started = time.perf_counter()
    response = _host().call("key", **req)
    _record("key", {"keys": str(keys)}, response, started)
    return response


def activate(window: str | None = None, hwnd: int | None = None, **kwargs: Any) -> dict:
    req = {**_target(window, hwnd, _last), **kwargs}
    started = time.perf_counter()
    response = _host().call("activate", **req)
    _record("activate", {}, response, started)
    return response


def scroll(
    dx: int = 0,
    dy: int = 0,
    x: int | None = None,
    y: int | None = None,
    window: str | None = None,
    hwnd: int | None = None,
    background: bool = False,
    **kwargs: Any,
) -> dict:
    req: dict[str, Any] = {
        "dx": int(dx),
        "dy": int(dy),
        "background": bool(background),
        **_target(window, hwnd, _last),
        **kwargs,
    }
    if x is not None:
        req["x"] = int(x)
    if y is not None:
        req["y"] = int(y)
    started = time.perf_counter()
    response = _host().call("scroll", **req)
    _record("scroll", {"dx": int(dx), "dy": int(dy)}, response, started)
    return response


def drag(
    x1: int,
    y1: int,
    x2: int,
    y2: int,
    window: str | None = None,
    hwnd: int | None = None,
    background: bool = False,
    **kwargs: Any,
) -> dict:
    req: dict[str, Any] = {
        "x1": int(x1),
        "y1": int(y1),
        "x2": int(x2),
        "y2": int(y2),
        "background": bool(background),
        **_target(window, hwnd, _last),
        **kwargs,
    }
    started = time.perf_counter()
    response = _host().call("drag", **req)
    _record("drag", {"from": [x1, y1], "to": [x2, y2]}, response, started)
    return response


def windows() -> list[dict]:
    started = time.perf_counter()
    response = _host().call("windows")
    _record("windows", {"count": len(response.get("windows", []))}, response, started)
    return response.get("windows", [])


def apps() -> list[dict]:
    return windows()


def foreground() -> dict:
    started = time.perf_counter()
    response = _host().call("foreground")
    _record("foreground", {}, response, started)
    return response.get("window", {})


def browser(method: str, params: dict | None = None, **kwargs: Any) -> Any:
    payload = dict(params or {})
    payload.update(kwargs)
    started = time.perf_counter()
    response = _host().call("browser", method=str(method), params=payload)
    _record("browser", {"method": str(method)}, response, started)
    return response.get("result")


def sleep(seconds: float) -> None:
    time.sleep(max(0.0, float(seconds)))
