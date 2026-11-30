"""Host client for the cua Python runtime.

The control host is a long-lived cua.exe process serving a Windows message-mode
named pipe. A cell opens one connection and sends one JSON request at a time.
"""
from __future__ import annotations

import ctypes
import json
import os
import shutil
import subprocess
import sys
import threading
import time
from ctypes import wintypes
from pathlib import Path
from typing import Any

MAX_MESSAGE = 32 * 1024 * 1024
CREATE_NO_WINDOW = 0x08000000
DEFAULT_CALL_TIMEOUT = 30.0
PING_TIMEOUT = 2.0


class CuaError(RuntimeError):
    def __init__(self, message: str, code: int | str = 1, response: dict | None = None):
        super().__init__(message)
        self.code = code
        self.response = response or {}
        self.interrupted_by_user = False


class _Info:
    def __init__(self, pipe: str, token: str):
        self.pipe = pipe
        self.token = token


def _data_dir() -> Path:
    data = os.environ.get("CUA_DATA_DIR")
    if data:
        return Path(data)
    base = Path(os.environ.get("LOCALAPPDATA") or str(Path.home())) / "cua"
    cfg_dir = Path(os.environ.get("CUA_CONFIG_DIR") or base)
    try:
        cfg = json.loads((cfg_dir / "config.json").read_text(encoding="utf-8"))
        root = cfg.get("data_root")
        if isinstance(root, str) and root.strip():
            return Path(root)
    except (OSError, ValueError):
        pass
    return base


def _host_file() -> Path:
    return _data_dir() / "python-host.json"


def _read_info() -> _Info | None:
    pipe = os.environ.get("CUA_HOST_PIPE")
    token = os.environ.get("CUA_HOST_TOKEN")
    if pipe and token:
        return _Info(pipe, token)
    try:
        data = json.loads(_host_file().read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if not data.get("pipe") or not data.get("token"):
        return None
    return _Info(str(data["pipe"]), str(data["token"]))


_kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
_kernel32.CreateFileW.argtypes = [
    wintypes.LPCWSTR,
    wintypes.DWORD,
    wintypes.DWORD,
    ctypes.c_void_p,
    wintypes.DWORD,
    wintypes.DWORD,
    wintypes.HANDLE,
]
_kernel32.CreateFileW.restype = wintypes.HANDLE
_kernel32.ReadFile.argtypes = [
    wintypes.HANDLE,
    ctypes.c_void_p,
    wintypes.DWORD,
    ctypes.POINTER(wintypes.DWORD),
    ctypes.c_void_p,
]
_kernel32.ReadFile.restype = wintypes.BOOL
_kernel32.PeekNamedPipe.argtypes = [
    wintypes.HANDLE,
    ctypes.c_void_p,
    wintypes.DWORD,
    ctypes.POINTER(wintypes.DWORD),
    ctypes.POINTER(wintypes.DWORD),
    ctypes.POINTER(wintypes.DWORD),
]
_kernel32.PeekNamedPipe.restype = wintypes.BOOL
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

_GENERIC_READ = 0x80000000
_GENERIC_WRITE = 0x40000000
_FILE_SHARE_READ = 0x00000001
_FILE_SHARE_WRITE = 0x00000002
_OPEN_EXISTING = 3
_FILE_ATTRIBUTE_NORMAL = 0x00000080
_INVALID_HANDLE = ctypes.c_void_p(-1).value


def _connect(pipe: str):
    path = f"\\\\.\\pipe\\{pipe}"
    handle = _kernel32.CreateFileW(
        path,
        _GENERIC_READ | _GENERIC_WRITE,
        _FILE_SHARE_READ | _FILE_SHARE_WRITE,
        None,
        _OPEN_EXISTING,
        _FILE_ATTRIBUTE_NORMAL,
        None,
    )
    if not handle or int(handle) == _INVALID_HANDLE:
        raise CuaError(f"cannot connect to cua host pipe {pipe} (error {ctypes.get_last_error()})")
    return handle


def _read(handle, buffer, timeout: float = DEFAULT_CALL_TIMEOUT) -> bytes:
    # ReadFile on a synchronous pipe has no timeout. A stale host metadata
    # entry can accept the connection and never answer; poll availability so
    # ping/ensure_host cannot hang a cell forever.
    deadline = time.monotonic() + max(0.001, float(timeout))
    while True:
        available = wintypes.DWORD(0)
        peek = _kernel32.PeekNamedPipe(
            handle,
            None,
            0,
            None,
            ctypes.byref(available),
            None,
        )
        if not peek:
            raise CuaError(f"cua host PeekNamedPipe failed (error {ctypes.get_last_error()})")
        if available.value:
            break
        if time.monotonic() >= deadline:
            raise CuaError("cua host response timed out")
        time.sleep(0.01)
    read = wintypes.DWORD(0)
    ok = _kernel32.ReadFile(handle, buffer, MAX_MESSAGE, ctypes.byref(read), None)
    if not ok:
        raise CuaError(f"cua host ReadFile failed (error {ctypes.get_last_error()})")
    if read.value == 0:
        raise CuaError("cua host closed the pipe")
    return buffer.raw[: read.value]


def _write(handle, data: bytes) -> None:
    written = wintypes.DWORD(0)
    ok = _kernel32.WriteFile(
        handle,
        ctypes.c_char_p(data),
        len(data),
        ctypes.byref(written),
        None,
    )
    if not ok:
        raise CuaError(f"cua host WriteFile failed (error {ctypes.get_last_error()})")


class HostClient:
    """One connection to the persistent host. Thread-safe for simple cells."""

    def __init__(self, info: _Info | None = None, call_timeout: float = DEFAULT_CALL_TIMEOUT):
        self.info = info or _read_info() or ensure_host()
        self.call_timeout = float(call_timeout)
        self._handle = None
        self._buffer = ctypes.create_string_buffer(MAX_MESSAGE)
        self._lock = threading.Lock()

    def _ensure(self):
        if self._handle is None:
            self._handle = _connect(self.info.pipe)
        return self._handle

    def close(self):
        with self._lock:
            if self._handle is not None:
                _kernel32.CloseHandle(self._handle)
                self._handle = None

    def call(self, op: str, **payload: Any) -> dict:
        with self._lock:
            handle = self._ensure()
            request = {"token": self.info.token, "op": op, **payload}
            raw = json.dumps(request, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
            if len(raw) > MAX_MESSAGE:
                raise CuaError("request exceeds host message limit")
            _write(handle, raw)
            data = json.loads(_read(handle, self._buffer, self.call_timeout).decode("utf-8"))
        if not data.get("ok"):
            raw_code = data.get("code")
            if isinstance(raw_code, str):
                code: int | str = raw_code
            else:
                try:
                    code = int(raw_code or 1)
                except (TypeError, ValueError):
                    code = 1
            error = CuaError(str(data.get("error") or "cua host error"), code, data)
            error.interrupted_by_user = bool(data.get("interrupted_by_user"))
            raise error
        return data

    def ping(self) -> bool:
        try:
            return bool(self.call("ping").get("ok"))
        except CuaError:
            return False


def _find_exe() -> str | None:
    for name in ("cua.exe", "cua"):
        if os.environ.get("CUA_EXE"):
            return os.environ["CUA_EXE"]
        found = shutil.which(name)
        if found:
            return found
    return None


def ensure_host() -> _Info:
    """Return a live host, starting one if the metadata is absent/stale."""
    info = _read_info()
    if info:
        try:
            client = HostClient(info, call_timeout=PING_TIMEOUT)
            if client.ping():
                client.close()
                return info
            client.close()
        except CuaError:
            pass
    exe = _find_exe()
    if not exe:
        raise CuaError("cua host is not running and cua.exe was not found; start `cua host serve`")
    subprocess.Popen(
        [exe, "host", "serve"],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        creationflags=CREATE_NO_WINDOW,
    )
    deadline = time.time() + 4.0
    while time.time() < deadline:
        time.sleep(0.05)
        fresh = _read_info()
        if not fresh:
            continue
        try:
            client = HostClient(fresh, call_timeout=PING_TIMEOUT)
            if client.ping():
                client.close()
                return fresh
            client.close()
        except CuaError:
            continue
    raise CuaError("cua host did not become ready")
