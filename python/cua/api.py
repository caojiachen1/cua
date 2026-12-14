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


def _begin_cell() -> None:
    # A cell owns one host connection. Closing the previous one releases the
    # desktop input lease and the host's single pipe instance, so a new cell
    # (or another agent) can take over.
    global _client, _last
    if _client is not None:
        try:
            _client.close()
        finally:
            _client = None
    _last = None
    _reset_events()


def _end_cell() -> None:
    global _client
    if _client is not None:
        try:
            _client.close()
        finally:
            _client = None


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


def _obs_id(window: str | None, hwnd: int | None, observation_id: str | None = None) -> str | None:
    if observation_id:
        return observation_id
    if window or hwnd:
        # Let the host use its per-window last observation; a global `_last`
        # may point at another window after a selector switch.
        return None
    return (_last or {}).get("observation_id")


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
    obs_id = _obs_id(window, hwnd, observation_id)
    obs = {"observation_id": obs_id} if obs_id else None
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
        if obs_id:
            req["observation_id"] = obs_id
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
    paste: bool = False,
    verify: bool = False,
    no_clipboard_restore: bool = False,
    **kwargs: Any,
) -> dict:
    obs_id = _obs_id(window, hwnd, observation_id)
    obs = {"observation_id": obs_id} if obs_id else None
    req: dict[str, Any] = {
        "text": str(text),
        "background": bool(background),
        **_target(window, hwnd, obs),
        **kwargs,
    }
    if paste:
        req["paste"] = True
        if verify:
            req["verify"] = True
        if no_clipboard_restore:
            req["no_clipboard_restore"] = True
    if index is not None:
        req["index"] = int(index)
        if obs_id:
            req["observation_id"] = obs_id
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
    obs_id = _obs_id(window, hwnd, observation_id)
    req: dict[str, Any] = {
        "value": str(value),
        "index": int(index),
        **_target(window, hwnd, {"observation_id": obs_id} if obs_id else None),
        **kwargs,
    }
    if obs_id:
        req["observation_id"] = obs_id
    started = time.perf_counter()
    response = _host().call("set_value", **req)
    _record("set_value", {"index": index}, response, started)
    return response


def actions(
    index: int,
    window: str | None = None,
    hwnd: int | None = None,
    observation_id: str | None = None,
    **kwargs: Any,
) -> list[str]:
    """Return the exact UIA pattern actions this element advertises."""
    response = _index_action("actions", index, window, hwnd, observation_id, **kwargs)
    return list(response.get("actions") or [])


def action_schema(name: str) -> dict:
    """Return the JSON Schema for one generic UIA action."""
    response = _host().call("action_schema", name=str(name))
    return response.get("schema") or {}


def action(
    name: str,
    index: int,
    argument: Any = None,
    confirm: bool = False,
    window: str | None = None,
    hwnd: int | None = None,
    observation_id: str | None = None,
    **kwargs: Any,
) -> dict:
    """Perform one exact UIA action, optionally with a direct JSON argument."""
    obs_id = _obs_id(window, hwnd, observation_id)
    req: dict[str, Any] = {
        "name": str(name),
        "index": int(index),
        **_target(window, hwnd, {"observation_id": obs_id} if obs_id else None),
        **kwargs,
    }
    if argument is not None:
        req["argument"] = argument
    if confirm:
        req["confirm"] = True
    if obs_id:
        req["observation_id"] = obs_id
    started = time.perf_counter()
    response = _host().call("action", **req)
    _record("action", {"index": index, "name": str(name)}, response, started)
    return response


def select_text(
    text: str,
    index: int,
    prefix: str | None = None,
    suffix: str | None = None,
    selection_type: str = "text",
    window: str | None = None,
    hwnd: int | None = None,
    observation_id: str | None = None,
    **kwargs: Any,
) -> dict:
    """Select one literal occurrence, optionally placing the caret beside it."""
    obs_id = _obs_id(window, hwnd, observation_id)
    req: dict[str, Any] = {
        "text": str(text),
        "index": int(index),
        "selection_type": str(selection_type),
        **_target(window, hwnd, {"observation_id": obs_id} if obs_id else None),
        **kwargs,
    }
    if prefix is not None:
        req["prefix"] = str(prefix)
    if suffix is not None:
        req["suffix"] = str(suffix)
    if obs_id:
        req["observation_id"] = obs_id
    started = time.perf_counter()
    response = _host().call("select_text", **req)
    _record("select_text", {"index": index, "chars": len(str(text))}, response, started)
    return response


def _index_action(
    op: str,
    index: int,
    window: str | None = None,
    hwnd: int | None = None,
    observation_id: str | None = None,
    **kwargs: Any,
) -> dict:
    obs_id = _obs_id(window, hwnd, observation_id)
    req: dict[str, Any] = {
        "index": int(index),
        **_target(window, hwnd, {"observation_id": obs_id} if obs_id else None),
        **kwargs,
    }
    if obs_id:
        req["observation_id"] = obs_id
    started = time.perf_counter()
    response = _host().call(op, **req)
    _record(op, {"index": index}, response, started)
    return response


def get_value(
    index: int,
    window: str | None = None,
    hwnd: int | None = None,
    observation_id: str | None = None,
    **kwargs: Any,
) -> Any:
    response = _index_action("get_value", index, window, hwnd, observation_id, **kwargs)
    return response.get("value")


def get_range(
    index: int,
    window: str | None = None,
    hwnd: int | None = None,
    observation_id: str | None = None,
    **kwargs: Any,
) -> dict:
    response = _index_action("get_range", index, window, hwnd, observation_id, **kwargs)
    return response.get("range", {})


def toggle(
    index: int,
    window: str | None = None,
    hwnd: int | None = None,
    observation_id: str | None = None,
    **kwargs: Any,
) -> dict:
    return _index_action("toggle", index, window, hwnd, observation_id, **kwargs)


def select(
    index: int,
    window: str | None = None,
    hwnd: int | None = None,
    observation_id: str | None = None,
    **kwargs: Any,
) -> dict:
    return _index_action("select", index, window, hwnd, observation_id, **kwargs)


def select_add(
    index: int,
    window: str | None = None,
    hwnd: int | None = None,
    observation_id: str | None = None,
    **kwargs: Any,
) -> dict:
    return _index_action("select_add", index, window, hwnd, observation_id, **kwargs)


def select_remove(
    index: int,
    window: str | None = None,
    hwnd: int | None = None,
    observation_id: str | None = None,
    **kwargs: Any,
) -> dict:
    return _index_action("select_remove", index, window, hwnd, observation_id, **kwargs)


def expand(
    index: int,
    window: str | None = None,
    hwnd: int | None = None,
    observation_id: str | None = None,
    **kwargs: Any,
) -> dict:
    return _index_action("expand", index, window, hwnd, observation_id, **kwargs)


def collapse(
    index: int,
    window: str | None = None,
    hwnd: int | None = None,
    observation_id: str | None = None,
    **kwargs: Any,
) -> dict:
    return _index_action("collapse", index, window, hwnd, observation_id, **kwargs)


def set_range(
    index: int,
    value: float,
    window: str | None = None,
    hwnd: int | None = None,
    observation_id: str | None = None,
    **kwargs: Any,
) -> dict:
    return _index_action(
        "set_range",
        index,
        window,
        hwnd,
        observation_id,
        value=float(value),
        **kwargs,
    )


def hover(
    index: int | None = None,
    x: int | None = None,
    y: int | None = None,
    window: str | None = None,
    hwnd: int | None = None,
    background: bool = False,
    observation_id: str | None = None,
    shot_id: str | None = None,
    **kwargs: Any,
) -> dict:
    obs_id = _obs_id(window, hwnd, observation_id)
    req: dict[str, Any] = {
        "background": bool(background),
        **_target(window, hwnd, {"observation_id": obs_id} if obs_id else None),
        **kwargs,
    }
    if index is not None:
        req["index"] = int(index)
        if obs_id:
            req["observation_id"] = obs_id
    else:
        if x is None or y is None:
            raise CuaError("hover needs index=... or both x and y")
        req["x"] = int(x)
        req["y"] = int(y)
        req["shot_id"] = shot_id or (_last or {}).get("shot_id")
        if req["shot_id"] is None:
            raise CuaError("coordinate hover needs shot_id; call observe()/screenshot() first")
    started = time.perf_counter()
    response = _host().call("hover", **req)
    _record("hover", {"index": index, "x": x, "y": y}, response, started)
    return response


def _window_op(
    op: str,
    window: str | None = None,
    hwnd: int | None = None,
    **kwargs: Any,
) -> dict:
    req: dict[str, Any] = {**_target(window, hwnd), **kwargs}
    started = time.perf_counter()
    response = _host().call(op, **req)
    _record(op, {}, response, started)
    return response


def minimize(window: str | None = None, hwnd: int | None = None, **kwargs: Any) -> dict:
    return _window_op("minimize", window, hwnd, **kwargs)


def maximize(window: str | None = None, hwnd: int | None = None, **kwargs: Any) -> dict:
    return _window_op("maximize", window, hwnd, **kwargs)


def restore(window: str | None = None, hwnd: int | None = None, **kwargs: Any) -> dict:
    return _window_op("restore", window, hwnd, **kwargs)


def resize(
    window: str | None = None,
    hwnd: int | None = None,
    width: int | None = None,
    height: int | None = None,
    x: int | None = None,
    y: int | None = None,
    **kwargs: Any,
) -> dict:
    req: dict[str, Any] = dict(kwargs)
    for key, value in (("width", width), ("height", height), ("x", x), ("y", y)):
        if value is not None:
            req[key] = int(value)
    return _window_op("resize", window, hwnd, **req)


def close(
    window: str | None = None,
    hwnd: int | None = None,
    confirm: bool = False,
    **kwargs: Any,
) -> dict:
    if not confirm:
        raise CuaError("close requires confirm=True (Always-Confirm policy)")
    req: dict[str, Any] = {"confirm": True, **_target(window, hwnd), **kwargs}
    started = time.perf_counter()
    response = _host().call("close", **req)
    _record("close", {}, response, started)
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


def drag_path(
    points: list[tuple[int, int]] | list[list[int]],
    window: str | None = None,
    hwnd: int | None = None,
    start_delay: int = 40,
    press_delay: int = 25,
    step_delay: int = 8,
    release_delay: int = 60,
    shot_id: str | None = None,
    **kwargs: Any,
) -> dict:
    """Drag through explicit screen points (2-1024), bypassing pointer coalescing."""
    pts = [[int(x), int(y)] for x, y in points]
    if len(pts) < 2 or len(pts) > 1024:
        raise ValueError("drag_path needs 2-1024 points")
    sid = shot_id or (_last or {}).get("shot_id")
    if sid is None:
        raise CuaError("drag_path needs shot_id; call observe()/screenshot() first")
    req: dict[str, Any] = {
        "points": pts,
        "start_delay": int(start_delay),
        "press_delay": int(press_delay),
        "step_delay": int(step_delay),
        "release_delay": int(release_delay),
        "shot_id": sid,
        **_target(window, hwnd, _last),
        **kwargs,
    }
    started = time.perf_counter()
    response = _host().call("drag_path", **req)
    _record("drag_path", {"points": len(pts)}, response, started)
    return response


def windows() -> list[dict]:
    started = time.perf_counter()
    response = _host().call("windows")
    _record("windows", {"count": len(response.get("windows", []))}, response, started)
    return response.get("windows", [])


def apps() -> list[dict]:
    return windows()


def app_get(window: str | None = None, **kwargs: Any) -> dict:
    """Mint/reuse an app handle; the host keeps it across CLI calls."""
    started = time.perf_counter()
    response = _host().call("app_get", window=str(window or ""), **kwargs)
    _record(
        "app_get",
        {"app_handle": response.get("app_handle"), "window_handle": (response.get("main_window") or {}).get("window_handle")},
        response,
        started,
    )
    return response


def app_window(window: str, **kwargs: Any) -> dict:
    """Mint/reuse a window handle for one selector."""
    started = time.perf_counter()
    response = _host().call("app_window", window=str(window), **kwargs)
    _record("app_window", {"window_handle": response.get("window_handle")}, response, started)
    return response


def app_windows(app_handle: str, **kwargs: Any) -> list[dict]:
    """List current windows for an app handle."""
    started = time.perf_counter()
    response = _host().call("app_windows", app=str(app_handle), **kwargs)
    _record("app_windows", {"app_handle": app_handle}, response, started)
    return response.get("windows", [])


def handles(release: str | None = None, clear: bool = False) -> dict:
    """List, release, or clear persistent app/window handles."""
    started = time.perf_counter()
    if clear:
        response = _host().call("handles", clear=True)
    elif release:
        response = _host().call("handles", release=str(release))
    else:
        response = _host().call("handles")
    _record("handles", {"count": len(response.get("handles", []))}, response, started)
    return response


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
