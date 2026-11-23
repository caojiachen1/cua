"""One-shot Python cell runner for `cua python`."""
from __future__ import annotations

import argparse
import contextlib
import io
import json
import os
import sys
import time
import traceback
from pathlib import Path

MAX_TEXT = 65536


def _truncate(value: str) -> str:
    if len(value) <= MAX_TEXT:
        return value
    return value[:MAX_TEXT] + "\n...[truncated]"


def main() -> int:
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--script", required=True)
    parser.add_argument("--result", required=True)
    parser.add_argument("--max-width", type=int, default=1280)
    args, _ = parser.parse_known_args()
    os.environ["CUA_PYTHON_MAX_WIDTH"] = str(args.max_width)
    script = Path(args.script).resolve()
    result = Path(args.result)
    source = script.read_text(encoding="utf-8")
    sys.argv = [str(script)]
    sys.path.insert(0, str(script.parent))
    import cua

    cua.clear_events()
    started = time.perf_counter()
    ok = True
    error = None
    tb = None
    out = io.StringIO()
    err = io.StringIO()
    try:
        namespace = {
            "__name__": "__main__",
            "__file__": str(script),
            "__builtins__": __builtins__,
        }
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            exec(compile(source, str(script), "exec"), namespace, namespace)
    except SystemExit as exc:
        code = exc.code
        if code not in (None, 0):
            ok = False
            error = f"SystemExit: {code}"
    except BaseException as exc:
        ok = False
        error = f"{type(exc).__name__}: {exc}"
        tb = traceback.format_exc()
    payload = {
        "ok": ok,
        "stdout": _truncate(out.getvalue()),
        "stderr": _truncate(err.getvalue()),
        "error": error,
        "traceback": tb,
        "events": cua.events(),
        "images": cua.images(),
        "duration_ms": int((time.perf_counter() - started) * 1000),
    }
    result.write_text(json.dumps(payload, ensure_ascii=False), encoding="utf-8")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
