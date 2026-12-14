# cua reference (load on demand)

Read this when you need exact command shapes. The core `SKILL.md` stays the
short operating guide; this file is the lookup layer.

## Window selectors

- `hwnd:12345` (or `hwnd:0x1f2a`) and a bare decimal handle both work.
- `pid:1234`, `process:notepad.exe`, `class:Notepad`, `title:Exact title`
- `path:C:\Apps\App.exe` (full path or `\App.exe` suffix)
- `process:name`, `exe:name`, `app:name` are equivalent; a bare string matches
  a title/process substring.
- `handle:app-…` / `handle:win-…` resolves a persistent handle in the control
  host. Mint with `cua app get`, `cua app window`, or `cua app windows`; list or
  drop them with `cua handles [--release <h> | --clear]`. A host restart
  invalidates all handles.

## Agent ergonomics

```
cua click --window "Notepad" --args-json '{"index":6,"double":true}'
cua click --window "Notepad" --rid 42/267024/4/9
```

`--args-json` takes a JSON object of scalar values and expands each key to a flag;
`--args-json -` reads the object from stdin. It avoids PowerShell quote eating for
Chinese text, brackets and ellipses. `--rid` resolves a UIA runtime id against the
latest observation (or the id in `--observation-id`) into the snapshot index that
indexed actions already use; it is a convenience handle, not a durable identity.
`state` is v1 (`nodes`); `state --perception auto` is v2 (`elements` plus
`uia_nodes`). Both contain `i` and `rid`. `state --max-nodes N` sets the v1
walk budget (default 2000, range 1–10000; `truncated:true` when it stops
early). `--max-nodes` is rejected with `--perception`; use `--depth` there.

## Generic UIA actions

```
cua actions --window <sel> --index N
cua action-schema Invoke
cua action --window <sel> --index N --name Invoke
cua action --window <sel> --index N --name Scroll \
  --argument '{"horizontalAmount":"NoAmount","verticalAmount":"LargeIncrement"}'
cua action --window <sel> --index N --name SetWindowVisualState --argument '"Maximized"'
```

Action names are exact `Pattern.Action` names: `Invoke`, `Toggle`, `Select`,
`AddToSelection`, `RemoveFromSelection`, `Expand`, `Collapse`, `ScrollIntoView`,
`SetValue`, `Scroll`, `ScrollHorizontal`, `ScrollVertical`, `SetScrollPercent`,
`Move`, `Resize`, `Rotate`, `Close`, `SetWindowVisualState`, `SetDockPosition`,
`SetCurrentView`, `Realize`. `actions` returns only the names the element's
patterns actually support. `action-schema` always returns the same outer object:
`{type:"object", properties:{argument:…}, required:[…], additionalProperties:false}`;
no-argument actions use `{"type":"null"}` and `required:[]`.

`SetValue` accepts a string or a finite number: a ValuePattern control takes the
string, a RangeValue control takes the number. `Close` is destructive and needs
`--confirm`. `Move`/`Resize`/`Rotate` use screen pixels/degrees and do not move
the pointer.

## Text selection

```
cua select-text --window <sel> --index N --text "needle"
cua select-text --window <sel> --index N --text "needle" --prefix "before " --suffix " after"
cua select-text --window <sel> --index N --text "needle" --selection-type cursor_before
```

The literal must be non-empty. Without prefix/suffix the first occurrence is
used; with context, exactly one occurrence must remain or the command refuses
as ambiguous. `--selection-type` is `text` (select), `cursor_before` or
`cursor_after` (collapse the range to a caret). The resulting selection is read
back; a provider that changed its text or retained a different range fails with
`SELECTION_CHANGED`. This is TextPattern-only and does not fall back to typing
or pointer input.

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
cua text --window <sel> [--max-chars 4000] [--depth 24]   # document text, else tree tail
cua text --window <sel> --index <i> [--max-chars 4000]    # TextPattern range
```

`text` reports `source` (`document`, `document-descendant` or `tree`) and `node_count`, so a
document read is distinguishable from a control dump.

`batch` parses every static step before running any of them (steps containing
`${...}` are checked at execution), then stops before the next step when a real
(non-injected) mouse movement is seen. The result includes `preflight`,
`user_move_watch` (`armed|unavailable|off`) and, on abort, `interrupted_by_user`.

## Text-first locating

```
cua advise --window <sel>                               # kind, signals, plan; no input
cua find --window <sel> [--name S] [--role R] [--aid S] [--class S] [--text S]
                        [--interactive] [--all] [--offscreen] [--limit 40] [--depth 24]
cua set-text --window <sel> [--index N] --text "..." [--verify] [--record] [--sandbox]
```

`advise` kinds: `accessible_app`, `chromium_app`, `browser`, `sparse_tree`, `no_tree`,
`tk_app`, `game`, `elevated`, `unreadable` (read timed out). `find` emits one line per hit,
`i role "name" @[x,y,w,h] value="…" on selected collapsed disabled`, and caches the hits as
an observation. Role aliases: `btn/button`, `textbox/edit`, `menu item`, `list item`, `tab`,
`check`, `radio`, `combo`, `link`, `img`, `pane`, `group`, `window`, `text`. Unnamed
Pane/Group/Custom/Window nodes are dropped unless `--all` or an explicit filter is given.
`--limit` is 1–500 (default 40), `--depth` 1–48 (default 24).

`set-text` sends `WM_SETTEXT` with `SendMessageTimeoutW` (2 s, abort if hung), reads the
field back and reports `route:"wm_settext"`, `effect:"verified"` and `outcome:"confirmed"`.
Without `--index` it targets the first editable control (`find_input_target`); controls with
no native HWND are refused with a hint to use `set-value`/`type`. `type` is the fallback for
apps that ignore `WM_SETTEXT`. `type --index` works in both modes: background posts
`WM_CHAR` to the element; foreground calls UIA `SetFocus` on it first. `--interval-ms`
(default 2, max 500) paces foreground SendInput for controls that reorder bursts.

`state`, `find` and `advise` include `popups` (windows owned by the target plus same-process
`#32770` dialogs) and `modal` (the blocking one). Actions on a blocked owner are refused with
`MODAL_BLOCKED`; retarget the popup hwnd. UIA walks are deadline-bounded by
`CUA_UIA_READ_TIMEOUT_MS` (default 20000, `0` disables) and fail with `UIA_READ_TIMEOUT`.

### find-text: OCR as the address space

```
cua find-text --window <sel> --query "..." [--nth N] [--click] [--double]
```

For targets whose content exposes no UIA text (Chromium/Electron answer `find` with one
`Document` node). The command OCRs the window, matches the query case-insensitively against
recognized lines, and returns `hits` with `text`, `rect` (screen coordinates), `center`,
`image_rect` (capture pixels) plus `matched`, `frame`, `state_id` and `coordinateSpace:"screen"`.
Boxes are already scaled: `screen_x = window.x + image_x * window.w / frame.w`. `--click`
mints an observation and clicks the chosen hit's center, so a coordinate action costs one
OCR pass instead of a screenshot round trip plus guessed pixels. Exit is 2 when nothing
matches or `--nth` is out of range; both print a `hint`.

### shot TTL

Coordinate actions accept either an exact `--shot-id` or an observation younger than
`CUA_SHOT_TTL_MS` (default 10000, `0` restores one-shot-only, capped at 60000). The
refusal names the age and the TTL. `--consume-shot` still works; it now keeps the
observation's timestamp, so a consumed capture remains usable inside the TTL instead of
expiring the second it is used. Window scope and geometry checks run on both paths.

### Effect verification

```
cua do type|key|click ... --verify-effect        # or CUA_VERIFY_EFFECT=1
```

Captures the client area before dispatch and after `CUA_EFFECT_SETTLE_MS` (default 120,
capped 500), diffs pixel by pixel, and reports `effect: verified | suspected_noop | unverifiable`
with `changed_px`, `changed_ratio`, the changed `region` (screen pixels) and `source`.
Threshold is `max(64 px, area/50000)`, above a blinking caret. `ok` + `verified` maps to
`outcome:"confirmed"`; `ok` + `suspected_noop` maps to `outcome:"suspected_noop"`.

### Driver environment

`--no-activity` (every command) or `CUA_ACTIVITY=0` disables the desktop input observer.
It is not an input switch — only the quiet-window measurement. Detached helpers (activity
serve, resident host) are spawned by `spawn::detached`, which builds the command line and
calls `CreateProcessW` with `bInheritHandles = FALSE`: a helper that inherited the driver's
stdout pipe would keep it open for the session and turn a 100 ms command into a driver-side
hang. `std::process::Command` cannot express that (it always passes TRUE), which is why the
spawn does not go through it.

## Action receipts and stable errors

Mutating commands print `cua-action-receipt-v1` with `status`, `dispatched`,
`verification`, `outcome`, optional `state_id`, `code`, `suggestion`,
`foregroundChanged` (the desktop foreground window changed during dispatch) and
action-specific extras. Every receipt also carries `policy` (`mode`,
`deny_processes_enforced`), and a pre-dispatch `consent` block with `enforced`,
`decision` (`allow|deny|unenforced`) and `recorded_decision`; under `shadow` the decision is
`unenforced`, which is a statement about enforcement, not about the app. `--brief` trims
audit fields. `outcome` is `confirmed` only with evidence (`verification: passed` or
`effect: verified`); `ok` without evidence is `unverifiable`, and `--verify-effect` turns it
into `verified` or `suspected_noop`. Common codes:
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
                            # also permissions, appLevelAccessibility, systemInput,
                            # keyboardScopes, methods, coordinateSpace, browser,
                            # sessionLocked, keyboard quiet policy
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
cua shot --window <sel> --out shot.png --max-size 1568 [--max-pixels 1150000]
cua shot --window <sel> --out shot.png --b64       # + image_b64/encoding/mime in JSON
cua traj start --name run1
# ... actions ...
cua traj report --name run1 --out report.html
cua traj skill --name run1 --out SKILL.md   # draft a reusable skill from the run
```
