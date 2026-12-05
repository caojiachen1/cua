# cua reference (load on demand)

Read this when you need exact command shapes. The core `SKILL.md` stays the
short operating guide; this file is the lookup layer.

## Window selectors

- `hwnd:12345` (or `hwnd:0x1f2a`) and a bare decimal handle both work.
- `pid:1234`, `process:notepad.exe`, `class:Notepad`, `title:Exact title`
- `path:C:\Apps\App.exe` (full path or `\App.exe` suffix)
- `process:name`, `exe:name`, `app:name` are equivalent; a bare string matches
  a title/process substring.

## Durable desktop locators

`cua state --window <sel>` first, then:

```
cua locator save --window <sel> --index <i> --name <name>
cua locator show <name>          # resolve now; prints rid/rect/center
cua locator click <name> [--double|--right|--middle|--background]
cua locator set-value <name> --value "..." | --clear
cua locator get-value <name>
cua locator toggle <name> --on|--off
cua locator select|expand|collapse <name>
cua locator list | delete <name>
cua click --locator <name> [--double|--right|--middle|--background]
cua set-value --locator <name> --value "..." | --clear
```

Locator files live under `<data root>/locators/<name>-<hash>.json`. Resolution
is deliberately conservative: it needs a name or automation id, and refuses an
ambiguous match instead of clicking the wrong element. Re-run `cua state` before
saving; saving needs the latest observation cache.

## Declarative plans

```
cua plan --file plan.json [--events run.jsonl] [--dry-run] [--timeout-ms N]
```

Step keys: `id`, `cmd`+`args`, `when`, `assert`, `set`, `save`, `retry`
(`attempts`,`delay_ms`), `timeout_ms`, `allow_failure`, `continue_on_error`,
`then`/`else` (control step) or `steps` (nested control step). Builtins: `echo`,
`fail`; top-level `echo`/`fail` are shorthand. `${var}` and `${var.path}` are
interpolated into argv; `last.<path>` reads the previous step value. `plan` and
`batch` cannot recurse.

`--events` appends JSONL: `plan_start`, `step_start`, `step_skipped`, `step_end`,
`plan_end`. A missing `--events` means no event file.

## Batch and whole-window text

```
cua batch --file steps.json [--continue-on-error] [--no-preflight] [--no-abort-on-mouse]
cua text --window <sel> [--max-chars 4000] [--depth 24]   # readable-text tail
cua text --window <sel> --index <i> [--max-chars 4000]    # TextPattern range
```

`batch` parses every static step before running any of them (steps containing
`${...}` are checked at execution), then stops before the next step when a real
(non-injected) mouse movement is seen. The result includes `preflight`,
`user_move_watch` (`armed|unavailable|off`) and, on abort, `interrupted_by_user`.

## Action receipts and stable errors

Mutating commands print `cua-action-receipt-v1` with `status`, `dispatched`,
`verification`, `outcome`, optional `state_id`, `code`, `suggestion` and
action-specific extras. `--brief` trims audit fields. Common codes:
`APP_SINGLETON_RISK`, `ACTION_FAILED`, `stale_revision`, `ambiguous_locator`,
`WINDOW_MINIMIZED`, `CHILD_SESSION_DISABLED`, `HOST_UNREACHABLE`,
`MODAL_BLOCKED` (target disabled by a modal; the receipt carries `modal_hwnd`),
`SELF_TARGET_BLOCKED` (MCP host/protected pid), `uia_invoke_timeout`
(`retry_safe` distinguishes "never invoked" from "may have invoked"), and
`clipboard_unavailable`/`clipboard_preempted` for private paste.

Semantic writes verify their postcondition: `set-value` reads back three times
(25 ms apart) and reports `verified`; password fields skip readback. `toggle
--on/--off` is idempotent and fails if the final state differs.

## Capabilities, aliases, processes, volume

```
cua capabilities            # status + actionable + remedy per capability
cua doctor --json           # canonical checks plus capabilities/actionable
cua aliases                 # user aliases + built-in Start-menu names
cua process list [--filter text]
cua process kill --pid N --confirm
cua volume [--level 0..100] [--mute|--unmute]
cua policy [--input auto|background]
```

`policy --input background` changes the default delivery for actions without an
explicit flag; explicit `--background`/`--foreground` still wins. `process kill`
refuses protected names and cua-owned service pids.

## Perception diagnostics

`perception match-text` accepts `--region x,y,w,h`, `--min-confidence N`,
`--all`, `--debug DIR`. `perception watch-template` accepts `--region` and
`--debug DIR`; both emit `best_score`. Region coordinates are image pixels for
the observation/window capture.

## App-level views and launch metadata

```
cua apps [--all] [--launchable]
cua app-view --app process:msedge --max-windows 4 [--include-minimized] [--out file.png]
```

`apps` includes `exe_path` when Windows permits querying it, plus `cloaked`,
`hung`, `z_order`, `uipi` (`ok|blocked|unknown`), `integrity` and `elevated`;
`mcp_host:true` marks the MCP client process. `app-view` stacks captured windows
into one PNG and returns a `view_id`, per-window `composite_rect` and screenshot
metadata. `launch` returns extra `launch` data:
`pid`, `window_id`, `window`, `waited_ms`, and `focus_guard` (`requested`,
`foreground_before/after`, `focus_unchanged`, `focus_stolen`).

## MCP clients

```
cua mcp [--config|--install|--verify] [--client desktop|agent|claude|codex|cursor|antigravity|windsurf|generic] [--path FILE]
```

`--install` merges only the `cua` entry, backs up the file and re-reads it to
validate. `--verify` checks the entry and speaks `initialize` + `tools/list`
(no tools/call, so no desktop side effects). Mutating tools accept
`operation_id` (replay returns the cached result; a different payload for the
same id is `OPERATION_ID_CONFLICT`). `cua_state` defaults to controls-only;
pass `view:"image"`/`"both"` for a screenshot. Tool calls are hard-capped
(`MCP_TOOL_TIMEOUT`; `CUA_MCP_TOOL_TIMEOUT_MS` overrides).

## Screenshots and reports

```
cua shot --window <sel> --out shot.png [--region x,y,w,h] [--jpeg --quality 85]
cua traj start --name run1
# ... actions ...
cua traj report --name run1 --out report.html
cua traj skill --name run1 --out SKILL.md   # draft a reusable skill from the run
```
