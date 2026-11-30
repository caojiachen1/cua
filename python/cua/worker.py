"""Persistent Python cell worker for `cua python`.

One worker process keeps a single interpreter namespace alive between cells, so
an agent can explore and act across several `cua python` calls without paying
interpreter startup or losing variables. It speaks the same message-mode named
pipe protocol as the Rust control host: one JSON request, one JSON response.

A cell always closes its control-host connection when it ends, which releases
the desktop input lease and leaves the host's single pipe instance free. A cell
timeout is enforced by the CLI, which kills this whole process tree: the next
cell then starts from a clean namespace (the same "poisoned" semantics a REPL
would have after an interrupted eval).
"""
from __future__ import annotations

import argparse
import contextlib
import ctypes
import io
import json
import os
import sys
import threading
import time
import traceback
from ctypes import wintypes
from pathlib import Path

MAX_MESSAGE = 32 * 1024 * 1024
MAX_TEXT = 65536

PIPE_ACCESS_DUPLEX = 0x00000003
PIPE_TYPE_MESSAGE = 0x00000004
PIPE_READMODE_MESSAGE = 0x00000002
PIPE_WAIT = 0x00000000
ERROR_PIPE_CONNECTED = 535
INVALID_HANDLE = ctypes.c_void_p(-1).value

_kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
_kernel32.CreateNamedPipeW.argtypes = [
    wintypes.LPCWSTR,
    wintypes.DWORD,
    wintypes.DWORD,
    wintypes.DWORD,
    wintypes.DWORD,
    wintypes.DWORD,
    wintypes.DWORD,
    ctypes.c_void_p,
]
_kernel32.CreateNamedPipeW.restype = wintypes.HANDLE
_kernel32.ConnectNamedPipe.argtypes = [wintypes.HANDLE, ctypes.c_void_p]
_kernel32.ConnectNamedPipe.restype = wintypes.BOOL
_kernel32.DisconnectNamedPipe.argtypes = [wintypes.HANDLE]
_kernel32.DisconnectNamedPipe.restype = wintypes.BOOL
_kernel32.PeekNamedPipe.argtypes = [
    wintypes.HANDLE,
    ctypes.c_void_p,
    wintypes.DWORD,
    ctypes.POINTER(wintypes.DWORD),
    ctypes.POINTER(wintypes.DWORD),
    ctypes.POINTER(wintypes.DWORD),
]
_kernel32.PeekNamedPipe.restype = wintypes.BOOL
_kernel32.ReadFile.argtypes = [
    wintypes.HANDLE,
    ctypes.c_void_p,
    wintypes.DWORD,
    ctypes.POINTER(wintypes.DWORD),
    ctypes.c_void_p,
]
_kernel32.ReadFile.restype = wintypes.BOOL
_kernel32.WriteFile.argtypes = [
    wintypes.HANDLE,
    ctypes.c_void_p,
    wintypes.DWORD,
    ctypes.POINTER(wintypes.DWORD),
    ctypes.c_void_p,
]
_kernel32.WriteFile.restype = wintypes.BOOL
_kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
_kernel32.CloseHandle.restype = wintypes.BOOL


def _data_dir() -> Path:
    raw = os.environ.get("CUA_DATA_DIR")
    if raw:
        return Path(raw)
    root = os.environ.get("LOCALAPPDATA") or str(Path.home())
    return Path(root) / "cua"


def _meta_path() -> Path:
    raw = os.environ.get("CUA_PYTHON_META")
    if raw:
        return Path(raw)
    return _data_dir() / "python-session.json"


def _write_meta(info: dict) -> None:
    path = _meta_path()
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        tmp = path.with_suffix(".json.tmp")
        tmp.write_text(json.dumps(info, ensure_ascii=False), encoding="utf-8")
        os.replace(tmp, path)
    except OSError:
        pass


def _read_request(handle, buffer) -> bytes | None:
    """One message; None when the client went away."""
    available = wintypes.DWORD(0)
    while True:
        ok = _kernel32.PeekNamedPipe(handle, None, 0, None, ctypes.byref(available), None)
        if not ok:
            return None
        if available.value:
            break
        time.sleep(0.01)
    read = wintypes.DWORD(0)
    if not _kernel32.ReadFile(handle, buffer, MAX_MESSAGE, ctypes.byref(read), None):
        return None
    if read.value == 0:
        return None
    return buffer.raw[: read.value]


def _write_message(handle, payload: dict) -> bool:
    raw = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    written = wintypes.DWORD(0)
    return bool(
        _kernel32.WriteFile(handle, ctypes.c_char_p(raw), len(raw), ctypes.byref(written), None)
    )


def _truncate(value: str) -> str:
    if len(value) <= MAX_TEXT:
        return value
    return value[:MAX_TEXT] + "\n...[truncated]"


class Kernel:
    """The persistent namespace and the per-cell plumbing."""

    def __init__(self, max_width: int):
        self.max_width = max_width
        self.cells = 0
        self.paths: list[str] = []
        self.ns: dict = {}
        self.reset()

    def reset(self) -> None:
        self.cells = 0
        self.ns = {
            "__name__": "__main__",
            "__builtins__": __builtins__,
        }

    def run(self, request: dict) -> dict:
        import cua.api as api  # local: worker boot must not pay the SDK import

        source = str(request.get("code") or "")
        filename = str(request.get("filename") or "").strip()
        if not filename:
            filename = f"<cua-cell-{self.cells + 1}>"
        max_width = int(request.get("max_width") or self.max_width or 1280)
        os.environ["CUA_PYTHON_MAX_WIDTH"] = str(max_width)
        self.cells += 1

        # Only this cell's roots are on sys.path: a long session must not
        # accumulate shadowing entries from earlier working directories.
        for old in self.paths:
            try:
                sys.path.remove(old)
            except ValueError:
                pass
        roots: list[str] = []
        if not filename.startswith("<"):
            roots.append(str(Path(filename).resolve().parent))
        cwd = str(request.get("cwd") or "").strip()
        if cwd:
            roots.append(cwd)
        self.paths = []
        for entry in reversed(roots):
            if entry not in self.paths:
                self.paths.append(entry)
        for entry in self.paths:
            if entry not in sys.path:
                sys.path.insert(0, entry)
        sys.argv = [filename]
        self.ns["__file__"] = filename

        # Fresh host connection for this cell: the previous cell's connection
        # (and its desktop lease) is already closed by _end_cell.
        api._begin_cell()
        out = io.StringIO()
        err = io.StringIO()
        started = time.perf_counter()
        ok = True
        error = None
        tb = None
        try:
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                exec(compile(source, filename, "exec"), self.ns, self.ns)
        except SystemExit as exc:
            code = exc.code
            if code not in (None, 0):
                ok = False
                error = f"SystemExit: {code}"
        except BaseException as exc:  # noqa: BLE001 - a cell must never kill the worker
            ok = False
            error = f"{type(exc).__name__}: {exc}"
            tb = traceback.format_exc()
        finally:
            try:
                api._end_cell()
            except Exception:  # noqa: BLE001
                pass

        return {
            "ok": ok,
            "stdout": _truncate(out.getvalue()),
            "stderr": _truncate(err.getvalue()),
            "error": error,
            "traceback": tb,
            "events": api.events(),
            "images": api.images(),
            "duration_ms": int((time.perf_counter() - started) * 1000),
            "cell": self.cells,
            "persistent": True,
        }


def main() -> int:
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--pipe", required=True)
    parser.add_argument("--token", default=os.environ.get("CUA_PYTHON_TOKEN", ""))
    parser.add_argument("--max-width", type=int, default=1280)
    args, _ = parser.parse_known_args()
    if not args.token:
        return 2

    pipe_name = f"\\\\.\\pipe\\{args.pipe}"
    handle = _kernel32.CreateNamedPipeW(
        pipe_name,
        PIPE_ACCESS_DUPLEX,
        PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
        1,
        MAX_MESSAGE,
        MAX_MESSAGE,
        0,
        None,
    )
    if not handle or int(handle) == INVALID_HANDLE:
        # Another worker already owns this pipe; the CLI will use that one.
        return 1

    kernel = Kernel(args.max_width)
    info = {
        "pipe": args.pipe,
        "token": args.token,
        "pid": os.getpid(),
        "started": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "cells": 0,
        "idle_minutes": float(os.environ.get("CUA_PYTHON_IDLE_MIN", "30") or 0),
    }
    _write_meta(info)

    state = {"busy": False, "last": time.monotonic(), "stop": False}

    def reaper() -> None:
        idle = float(info["idle_minutes"]) * 60.0
        if idle <= 0:
            return
        while not state["stop"]:
            time.sleep(5)
            if state["busy"]:
                continue
            if time.monotonic() - state["last"] > idle:
                try:
                    _meta_path().unlink()
                except OSError:
                    pass
                os._exit(0)

    threading.Thread(target=reaper, name="cua-python-reaper", daemon=True).start()

    buffer = ctypes.create_string_buffer(MAX_MESSAGE)
    try:
        while not state["stop"]:
            connected = _kernel32.ConnectNamedPipe(handle, None)
            if not connected:
                err = ctypes.get_last_error()
                if err != ERROR_PIPE_CONNECTED:
                    break
            while True:
                raw = _read_request(handle, buffer)
                if raw is None:
                    break
                try:
                    request = json.loads(raw.decode("utf-8"))
                except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                    _write_message(handle, {"ok": False, "code": 1, "error": f"bad JSON: {exc}"})
                    continue
                if request.get("token") != args.token:
                    _write_message(handle, {"ok": False, "code": 2, "error": "unauthorized"})
                    continue
                op = str(request.get("op") or "ping")
                previous = state["last"]
                state["busy"] = True
                state["last"] = time.monotonic()
                try:
                    if op == "ping":
                        response = {
                            "ok": True,
                            "pid": os.getpid(),
                            "cells": kernel.cells,
                            "persistent": True,
                        }
                    elif op == "status":
                        response = {
                            "ok": True,
                            "pid": os.getpid(),
                            "cells": kernel.cells,
                            "idle_seconds": int(time.monotonic() - previous),
                        }
                    elif op == "reset":
                        kernel.reset()
                        response = {"ok": True, "cells": 0, "reset": True}
                    elif op == "exec":
                        response = kernel.run(request)
                        info["cells"] = kernel.cells
                        info["last_cell_at"] = time.strftime(
                            "%Y-%m-%dT%H:%M:%SZ", time.gmtime()
                        )
                        _write_meta(info)
                    elif op == "shutdown":
                        state["stop"] = True
                        response = {"ok": True, "stopping": True}
                    else:
                        response = {"ok": False, "code": 1, "error": f"unknown op: {op}"}
                except BaseException as exc:  # noqa: BLE001
                    response = {
                        "ok": False,
                        "code": 1,
                        "error": f"{type(exc).__name__}: {exc}",
                        "traceback": traceback.format_exc(),
                    }
                finally:
                    state["busy"] = False
                    state["last"] = time.monotonic()
                if not _write_message(handle, response):
                    if os.environ.get("CUA_PYTHON_DEBUG"):
                        print(
                            f"cua.worker: WriteFile failed (error {ctypes.get_last_error()})",
                            file=sys.stderr,
                            flush=True,
                        )
                    break
                if state["stop"]:
                    break
            try:
                _kernel32.DisconnectNamedPipe(handle)
            except OSError:
                pass
            if state["stop"]:
                break
    finally:
        try:
            _meta_path().unlink()
        except OSError:
            pass
        _kernel32.CloseHandle(handle)
    return 0


if __name__ == "__main__":
    sys.exit(main())
