# cua — Windows computer-use CLI

Rust CLI for driving Windows desktop apps: UIA accessibility tree + screenshots, a11y-first
actions, real `SendInput`, message-level background input, a hidden-desktop sandbox for true
background control, a Windows Child Session backend for real input in a second session, browser
control through the user's own logged-in Edge/Chrome, screen recording, and JSON
action receipts with safety guards.

## Install

Needs Windows 10/11 x64, Rust (MSVC), CMake/C++ build tools (for the PaddleOCR native
dependency), PowerShell 5.1+, and the .NET SDK (builds the optional child-session host).
The first perception build downloads the ONNX Runtime native runtime. Browser tasks need the
CUA Browser extension loaded once (`cua browser install`, then `cua browser status` →
`extension: true`); the browser bridge is compiled into the CLI core (`cua-core.exe`), which
the small `cua.exe` launcher starts on demand.

```powershell
git clone https://github.com/caojiachen1/cua.git
cd cua
powershell -ExecutionPolicy Bypass -File install.ps1    # unpack prebuilt -> bin\ -> skills -> smoke test
```

`install.ps1` uses `release\cua-<version>-win64.zip` when present; otherwise it
downloads the matching GitHub release asset (`v<version>`) — **no Rust toolchain
needed** for the prebuilt path. Only pass `-ForceBuild` if you want a source build
(required for `-Cuda`/`-Autotune`, which the prebuilt archive does not include):

```powershell
powershell -ExecutionPolicy Bypass -File install.ps1 -ForceBuild -Cuda
```

Maintainers build with `scripts/release.ps1`. The archive stays in the ignored
`release/` folder and is uploaded to the GitHub release for the generated tag.

The installed CLI is deliberately split into two files:

- `bin\cua.exe` — ~430 KB launcher, first on PATH; forwards ordinary commands to the
  resident executor and starts the core for long-lived/interactive commands.
- `bin\cua-core.exe` — the actual CLI/bridge implementation (~108 MB); never type this
  path unless debugging the binary.

The installer also installs two agent skills: `cua` for desktop/OS control and
`cua-browser` for browser control. Load only the matching skill; load both for a mixed
desktop + browser task.

Start the resident executor once per login to avoid paying the heavy-process startup on
every command:

```powershell
cua daemon status        # 0 = running, 1 = not running
cua daemon start         # idempotent
```

Without it, every command still works through an automatic one-shot fallback.

Uninstall: `powershell -ExecutionPolicy Bypass -File uninstall.ps1`.

## Usage

```powershell
cua apps                                               # windows + foreground window
cua state --window Notepad --patterns                  # UIA tree + screenshot + state_id
cua state --window "VSCode" --depth 22 --max-nodes 6000 --raw  # larger raw walk
cua advise --window App                                # what path fits this window? plan, no actions
cua find --window App --role button --name "Save"      # one line per element, no tree dump
cua find --window App --interactive --limit 12         # first actionable controls
cua find --window App --name "foo" --all               # keep unnamed container noise
cua set-text --window App --index 6 --text "hello"     # WM_SETTEXT, read back, verified
cua set-text --window App --text "hello" --verify      # first editable field, verified
cua element-at --x 500 --y 238                         # which element is at this point? (passive)
cua set-value --window Notepad --index 6 --value hi    # Value > RangeValue > Legacy
cua actions --window App --index 3                     # exact UIA pattern actions for one element
cua action-schema Scroll                               # JSON Schema for one action's argument
cua action --window App --index 3 --name Scroll \
  --argument '{"horizontalAmount":"NoAmount","verticalAmount":"LargeIncrement"}'
cua select-text --window App --index 6 --text "needle" --prefix "before "
cua click --window Notepad --index 4 --right           # right/double always use real events
cua toggle --window App --index 3                      # also: select / expand / collapse / set-range
cua grid --window App --index 3 --row 2 --col 1         # GridPattern: address a table cell
cua transform --window App --index 0 --move-to 400,300  # move a window with no mouse
cua type --window App --text hi --background           # message-level, focus stays put
cua type --window App --text hi --background --index N # aim at one field in a multi-edit window
cua type --window App --text "long text" --paste --verify  # private clipboard paste + UIA readback
cua drag-path --points "[[100,100],[300,120],[300,400]]" --shot-id ID  # multi-point gesture
cua wait --window "title:Report" --gone                # also: hover / cursor / resize / restore
cua wait --window App --index 6 --value "Ready"        # element-level wait (toggle/selected/expanded/enabled)
cua text --window Notepad                              # whole-window readable-text tail
cua text --window Notepad --index 6 --max-chars 80     # TextPattern range (bounded)
cua scroll-item --window App --index 9 --align-top     # ScrollItemPattern into view
cua table --window Explorer --index 28                  # Table column headers
cua find-item --window Explorer --index 28 --property name --value file.txt
cua select-add --window App --index 4                   # multi-select: also select-remove
cua ocr --window Notepad                                # local Windows OCR; also --screen/--file
cua ocr --file "$env:TEMP\shot.png" --max-lines 50
cua sandbox start --exe D:\app.exe                     # run and control on an invisible desktop
cua session setup                                      # child session: one-time admin; sign out/in
cua session start                                      # child session + startup isolation, 无感后台（观察窗默认隐藏）
cua session view                                       # show the hidden read-only viewer on demand
cua session start --keep-startup                       # allow child-session startup apps
cua session start --no-cursor                          # no fake cursor in the viewer
cua session login                                      # optional: save Windows password for PIN/Hello logon
cua session start --hide                               # background; no viewer
cua session view --interactive                         # show and explicitly request control
cua viewer --width 1280 --height 800                  # native Rust viewer, no ActiveX; auto-starts the child agent
cua viewer --interactive                              # start with keyboard/mouse control instead of read-only
cua session takeover                                   # user takes over the mouse/keyboard
cua session release                                    # return to observation
cua session hide                                       # hide without logging off
cua child state --window Notepad                       # any normal command inside the child session
cua child edge https://example.com                      # independent CuaEdge profile in the child session
cua child edge --automation                             # + --force-renderer-accessibility for UIA
cua child edge --status                                 # Edge path, profile, lock holders
cua launch --exe "C:\Windows\System32\msinfo32.exe" --cwd D:\    # env sanitized; opens in the background
cua launch --exe app.exe --foreground                   # opt in to raising the new window
cua launch --exe app.exe --minimized                    # start minimized, still no focus change
cua apps --launchable                                   # Start-menu apps: name + AUMID
cua launch --aumid "Calculator"                         # name or exact AUMID; ambiguity lists candidates
cua perm --window App                                   # integrity/elevation/UIAccess diagnosis
cua daemon elevate                                      # restart the executor through UAC
cua doctor                                             # daemon/host/browser/UIA/capture/skills
cua skill sync                                         # install the bundled skills into agent runtimes
cua self-update --manifest URL --yes                   # SHA-256-verified binary replacement
cua rec start --fps 2 --out session                    # record the screen while you work
cua rec stop                                           # -> mp4 with ffmpeg, else an HTML player
cua rec cancel                                         # force-stop a stuck recorder, keep frames
cua browser tab.create '{"url":"https://example.com"}'  # the user's own Edge
cua browser find '{"query":"Sign in"}'                   # -> @ref
cua browser click '{"ref":"@d1"}'
```

Selectors: title substring, `title:Exact`, `process:name.exe`, `class:X`, `pid:N`,
`hwnd:<decimal|0xhex>` (a bare handle also works).
Coordinate actions need a fresh `--shot-id` from the observed window (screen captures cover
any point); this includes sandbox scroll/drag at explicit coordinates. Every action prints
`cua-action-receipt-v1`; exit 0 ok, 1 failed, 2 refused. Set `CUA_DATA_DIR` to keep a
session's cache, sandbox state and recordings out of `%LOCALAPPDATA%\cua`; a persistent
`data_root` (settings → 本地数据) does the same without an environment variable.
`launch` strips `ELECTRON_*`/`NODE_*`/crashpad variables so Electron apps do not start as bare
Node and exit silently; `--no-clean-env` inherits them. Electron/Chromium UIs need
`--args "--force-renderer-accessibility"` before their DOM shows up in the UIA tree.

UIA parse completeness: `state` flags `truncated` (budget hit) and `errors`/`last_error`
(walker failures that survived one retry); Chromium's "S_OK but null child" answers count as
clean branch ends. Deep container chains (VSCode and other Electron apps) need `--depth 22+`.
When a runtime id goes stale, actions re-locate the element by its cached attributes
(automation id / name / class / type / parent / sibling position) with an ambiguity margin —
ambiguous matches are refused, not guessed — and record an old→new rid override.
Core properties ride a UIA cache request bundled into the walk (~1.6× faster; `CUA_UIA_NO_CACHE=1`
opts out). Every command accepts `--observation-id <id>` to resolve `--index` against that
immutable snapshot — a wrong id fails instead of silently re-observing. Screenshots report a
graded `status` (`captured` / `suspected_black` / `no_pixels` / `capture_failed`).

### Child-session viewer

`cua session start` normally stays hidden. Open it with `cua session view` or
the tray icon. The viewer opens in read-only mode without requesting foreground
focus. The small window shows only the picture, centered at its original aspect
ratio with black bars as needed. Hover to reveal a compact title bar above the
picture. Near the top of the monitor, the bar appears inside the window.
In the small window, **设置** opens a separate, movable settings window.
Opening and closing it leaves the preview in place and at the same size.

Drag anywhere on the picture or its floating bar to move the window. Dragging
a button moves the window without activating it. Drag any edge or corner to
resize. Double-click the picture or a blank part of the title bar to maximize
or restore. Dragging the maximized title bar restores the small window under
the pointer. Returning to the small window releases control of the child.
By default each new viewer starts at the minimum size of 360 × 220 logical
pixels and remembers its previous position. Maximizing and restoring within
the same session preserves manual resizing. Resizing changes the local view only.
`--width` and `--height` set the remote resolution when creating a session.
Reopening `cua viewer` reuses a running native viewer unless you supply a pipe.

When the local desktop is visible, the viewer prefers uncompressed pixels from
the matching child agent. At 1:1 it displays the source pixels directly. Smaller
windows filter fine lines and text before scaling. Hiding or minimizing the
viewer stops this capture. RDP stays connected for input and as a fallback.
In `cua session status`, check `video_source` for `local-bgrx` and `fps` for the
rate of new pictures painted. Static desktops may show zero. The refresh rate
of the child desktop and the rendering workload both affect the result.

Choose **接管** or `cua session takeover` to maximize the preview and control
the child. Input requires a visible, focused foreground window with a usable
frame. Switching away,
minimizing, hiding or losing the connection returns to observation. Check
`viewer_input_enabled` in `cua session status` for actual input availability.
Minimize keeps the taskbar button. Closing parks the viewer in the tray.
The native viewer and `cua-agent.exe` must be installed together. New sessions
require the native viewer because the legacy ActiveX transport can reposition
the host pointer.

`cua settings` runs health checks in the background. You can edit settings
while the checks finish. Refresh runs at most one check suite at a time.

## Agent surface

Everything an external agent needs is on the CLI, including the pieces that used to live in
the caller: an MCP server, revision-aware observation, typed verification, trajectories,
task benchmarks and machine-readable schemas.

```powershell
cua mcp                                  # stdio MCP server (27 tools, each takes full:true)
cua mcp --config --client <name>          # print a client snippet (desktop/agent/claude/codex/cursor/antigravity/windsurf/generic)
cua mcp --install --client <name>         # write the client config (backs up the file, re-reads to validate)
cua mcp --verify --client <name>          # config wiring + initialize/tools-list handshake; no tools are called
cua state --window W --since REV          # status:"no_change" when the tree is unchanged
cua state --window W                      # status/revision; pass revision to actions
cua verify --window W --json PREDICATE    # verified | failed | unknown + reason
cua settle --window W                     # wait for tree + frames to stop changing
cua settle --window W --rect x,y,w,h      # only hash the dirty region
cua doctor --json                         # fixed checks[] for "can I act, and why not"
cua traj start --name run1                # one JSON output per step, screenshots copied
cua traj export --name run1 --format atif --out run1.json  # ATIF-v1.8 or jsonl
cua bench run tests/bench/notepad-type    # setup -> oracle -> evaluate, reward + pass@k
cua schema --out .\schemas                # JSON Schemas for receipts/observations/MCP
cua schema --check --out .\schemas        # drift gate used by CI
cua form-plan --window W --values JSON    # score fact -> field (plan only, no typing)
cua stream --window W                     # watch-only MJPEG in a browser
cua msaa --window W                       # native oleacc/IAccessible diagnostic tree
```

Every mutating MCP tool accepts `operation_id`. Replaying the same id with the same arguments
returns the cached result (`dedup:true`, no second input); reusing it with different arguments
is refused as `OPERATION_ID_CONFLICT` instead of guessing. The cache lives under
`<data>\mcp\ops` (TTL `CUA_OP_TTL_SEC`, default 900s; `CUA_OP_CACHE=0` disables it). Each tool
call also has a hard deadline (`MCP_TOOL_TIMEOUT`, default 20s for actions, 180s for
`state`/`batch`, extended by an explicit `timeout_ms`; `CUA_MCP_TOOL_TIMEOUT_MS` overrides).
`cua_state` defaults to `view:"controls"` (no screenshot, token-lean); pass
`view:"image"`/`"both"` to capture one. MCP tool calls run the CLI inside a small pool
of warm executor workers (`cua-core.exe __exec-worker`, default 4, `CUA_MCP_WORKERS`;
`0` restores one cold child per call) instead of forwarding to the resident executor
(`CUA_CLI_HOST_ACTIVE=1`), so process start, UIA/COM init and module loading are paid
once per worker while a timed-out call can still be killed for real. One worker prewarms
at `initialize`; a call that times out, is cancelled or loses its worker kills that
worker and the next call starts a fresh one, and concurrent calls run on separate
workers. A worker that dies before accepting a request is replaced once; a call whose
request was already accepted is never replayed — it reports `MCP_WORKER_LOST` instead.

Recorded actions (`--record`) also compute a post-action tree fingerprint for replay
verification. That walk is bounded by `CUA_SIG_TIMEOUT_MS` (1500 ms default) and is skipped
entirely for unrecorded actions, so a busy target cannot delay a normal receipt.

Indexed actions accept `--guard off|shadow|guard|on` (env `CUA_GUARD`). `shadow` counts what
would be refused in `<data>\guard\metrics.json`; `guard` refuses before delivery when the
element's name/type/rect moved; `on` adds a two-frame pixel check of the target crop. A
`--revision` pin refuses with `code:"stale_revision"`, and every receipt carries a five-state
`outcome` (`confirmed|partial|unverifiable|suspected_noop|refused`) instead of overloading
`effect`.

With `--verify-effect`, the top-level `effect` remains a string. Pixel counts,
the changed region and local capture, action, wait and recapture durations are
in `effect_evidence` and `effect_evidence.timing_us`. A screen change alone leaves
`outcome` at `unverifiable` until there is independent evidence. A fixed wait
does not measure how long the application took to respond.

Action receipt output, trajectory steps and MCP errors mask common credential
patterns. Keep recordings private. Screenshots, arbitrary text and the active
trajectory's local list of literal redaction rules can still contain secrets.

## Resident executor

`cua.exe` is the small launcher; `cua-core.exe` is the full CLI. When the resident executor
is running, ordinary commands are sent over a per-user named pipe to the already-warm core
instead of starting a ~108 MB process each time. Command syntax, JSON output, exit codes and
safety checks are unchanged.

The host listens on 8 pipe instances and runs commands on its own pool of 4 warm executor
workers (`cua-core.exe __exec-worker`, one command per worker at a time), so a long `wait`
no longer blocks a concurrent read, and several commands can be in flight at once. Workers are
the same binary with the same CLI parser and receipt format; they are separate processes, so a
stuck command is killed and discarded without taking the host or other commands down, and all
input leases, admission gates, consent checks and job objects still apply inside them. The
daemon has no request timeout (unlike MCP); a command runs until it returns or the client
disconnects. Worker state is not shared between commands; each request carries its own `cwd`,
`CUA_*` environment and stdin. A worker that dies while idle is replaced on the next command;
one that dies after accepting a command is not retried (`resident worker lost after dispatch`).

### Compact agent output

Add `--brief` before the subcommand (or set `CUA_BRIEF=1`) to get one compact JSON line
for agent consumption:

```powershell
cua --brief state --window Notepad
cua --brief apps
```

Brief mode omits audit fields (`schema`, `tool`, `ts`, `dispatched`, `elapsed_ms`,
`input_mode`, `delivery`, `route`, `effect`, `sig`, `observation`, normal-case
`verification`/`evidence`/`safety_mode`), empty values and redundant false flags. It keeps
`status`, `detail`, `state_id`, `target`, `nodes`, `screenshot`, `diff`, `code`, `outcome` and
`suggestion`; exit codes and safety behavior are unchanged. Without the flag, output is the
full historical JSON. `cua --brief apps` lists only visible named/foreground windows; add
`--all` to include every HWND. `cua --brief browser list` reduces the catalog to
names/categories. This is a rendering view, not a smaller command set.

### Text-first surface

Screenshots and full trees are the expensive path. A short command set covers the cheap one,
and `advise` tells you which path a window supports before you spend a token on it.

```powershell
cua advise --window App      # kind + signals + a concrete plan; no input, no screenshot
cua find --window App --role button --name "Save" --limit 40
cua text --window App        # document text first (source: document|document-descendant|tree)
cua set-text --window App --index 6 --text "hello" --verify
```

`advise` classifies the target as `accessible_app`, `chromium_app`, `browser`, `sparse_tree`,
`no_tree`, `tk_app`, `game`, `elevated` or `unreadable`, and returns `elements/named/interactive`
counts plus `popups`/`modal`. The plan is deliberately concrete: for an accessible window it
says text+indices; for a game it says pixels; for an elevated target it names the block.

`find` prints one line per hit — `i role "name" @[x,y,w,h] value="…" on selected collapsed
disabled` — and nothing else: 3 hits cost 3 lines, not a 300-node tree. Role
aliases are normalised (`btn`, `textbox`, `menu item`, …), `--interactive` keeps actionable
controls only, unnamed Pane/Group/Custom noise is dropped unless `--all`, and `--limit` caps
output (default 40, max 500). Hits are cached as an observation, so `click --index N` works
straight from the output.

`text` reads the window's document range first (TextPattern on the window, then the first
Document descendant) and only falls back to a tree walk when the app exposes neither; the
receipt names the `source` so an agent can tell real page text from a control dump.

`set-text` replaces a whole field via `WM_SETTEXT` — one message, no focus, no keystrokes,
no clipboard — then reads the value back: `route:"wm_settext"`, `effect:"verified"`,
`outcome:"confirmed"`, or a failure when the text did not stick. Use it for search boxes,
address bars and form fields; use `type` when the app ignores `WM_SETTEXT`, and `set-value`
when the control exposes ValuePattern.

`state` (also `--no-shot`, also `find`/`advise`) reports windows owned by the target and
same-process `#32770` dialogs as `popups`, with the blocking one in `modal`. Indexed actions
on the owner are refused with `MODAL_BLOCKED` and a targeting suggestion, so an unexpected
dialog cannot silently eat a click.

Screenshots keep a token budget: `cua shot --max-size 1568` (long edge) or
`--max-pixels 1150000` downscales in-process and reports `source_width/source_height/scale`
plus a note; `cua_shot` under MCP defaults to `--max-size 1568`.

UIA reads are bounded: walks run on a dedicated thread with a deadline
(`CUA_UIA_READ_TIMEOUT_MS`, default 20000, `0` disables) and a stuck provider fails with
`UIA_READ_TIMEOUT` instead of hanging the CLI; `advise` then recommends the pixel path.

```powershell
cua daemon status        # 0 = running, 1 = not running (it does not start anything)
cua daemon start         # idempotent; returns when the host is ready
cua daemon stop          # stop the CLI host; the Python host is separate: cua host stop
```

Warm `cua mode` is about 10 ms (cold fallback is about 80 ms); `state`/`shot` are still
dominated by UIA walking and capture, so they improve but not by 10×. Long-lived and
interactive commands — `browser`, `preview`, `host`, `session`, `viewer`,
`perception serve`, `python --repl`, browser native-messaging hosts and child-session
commands — are executed by the launcher locally, not forwarded. If the host is absent,
busy or dies, the launcher falls back to a one-shot core process; do not add retries for
that.

The executor has no idle timeout and is not auto-started at login; run `cua daemon start`
once per session or after `cua daemon stop`. `daemon start` reuses a live host; avoid
starting it concurrently from several shells (the single-instance race is not hardened yet).

## Concurrency and user stop

Main-session actions hold a small input lease under the data root while they run. A second
process that tries to act on the same window gets `code: "BUSY"` (exit 2) with the holder's
pid/session/cmd/since instead of interleaving keystrokes and clicks. Leases are per window
(`control/leases/window-<hwnd>.json`), so two sessions may drive two different windows;
desktop-wide actions still take the global lease and wait for window leases. Observation never
takes the lease, a dead holder expires by pid/TTL, and Python cells hold it from their first
mutation until the cell ends. `CUA_NO_INPUT_LEASE=1` disables the lease; child-session and
sandbox actions are exempt because they have their own input desktops.

Holding Esc during a real-input sequence (click, scroll, drag, type, key) stops the remaining
steps, releases any held mouse button and marks the receipt `interrupted_by_user: true` with
`code: "interrupted_by_user"` (exit 1). Message-level `--background` input is not interrupted.

## Admission, consent and held input

Real input now waits for a quiet desktop instead of landing in the middle of the user's
sentence. Keyboard actions need 900 ms of quiet (4 s budget), pointer and scroll 500 ms
(1.5 s); if the desktop never gets quiet the action is refused with `USER_ACTIVE` (exit 2)
and `admission` extras, before the lease is taken — and re-checked after it. The clock comes
from a per-user `cua __activity-serve` observer registered for Raw Input, which ignores
injected events (`hDevice == NULL`). Without that observer the `GetLastInputInfo` fallback
cannot separate cua's own input from the user's, so the gate records `source: "last-input"`
and does not block. `CUA_ADMIT=0`, `CUA_QUIET_MS` and `CUA_ADMIT_WAIT_MS` override the
defaults; `--background` and a11y-only commands skip the gate. Per-application consent
answers what the deny list cannot — did the user agree that an agent may drive this app:
`cua consent status|list|allow|deny|revoke|mode` stores decisions under `control/consent.json`
keyed by executable path (image name for protected processes, never pid or title). `shadow`
(default) only records `consent` in the receipt; `enforce` refuses unknown apps with
`APP_APPROVAL_REQUIRED` and denied ones with `APP_BLOCKED`.

A drag holds the left button for the length of the gesture; a killed process leaves it down.
`control/held.json` records every press before it is sent, each action releases entries whose
owner died (`held_recovered` in the receipt), and `cua held status|release` shows or clears
them by hand. A receipt may also carry `window_activity: {desktop_input_since_last_action}`,
meaning the desktop saw input since cua last touched that window, so the tree it is about to
act on may have moved. Helper and tool children are assigned to a kill-on-close job, so a
killed daemon or MCP server cannot leave a half-finished input sequence behind.

## Action guards

`cua apps` carries the facts an agent needs before choosing a target: `cloaked` (DWM ghost),
`hung`, `z_order`, and per-pid `uipi`/`integrity`/`elevated` (cloaked windows are omitted
unless `--all`). Refreshed observations cannot be fooled by a disabled owner: before delivering
input, cua checks `IsWindowEnabled` + `GW_ENABLEDPOPUP` and refuses with `MODAL_BLOCKED`, naming
the modal hwnd. Under `cua mcp`, the client process that spawned the server is protected: input
aimed at its windows is refused as `SELF_TARGET_BLOCKED` (`CUA_ALLOW_SELF_TARGET=1` or
`CUA_PROTECTED_PIDS` opt out). `CUA_ALLOW_MODAL=1` bypasses the modal gate.

`InvokePattern` runs in a short-lived `__uia-invoke` child process with a hard deadline
(`CUA_UIA_INVOKE_TIMEOUT_MS`, default 8000; `CUA_UIA_ISOLATED_INVOKE=0` disables). A provider
that opens a modal from its click handler therefore cannot wedge the caller; on timeout the
phase file distinguishes "never invoked" (retry safe) from "invoking/invoked" (observe first).
For `cua batch`, all statically-known steps are argv-validated before the first one runs
(`--no-preflight`), and a real user mouse movement aborts the remaining steps
(`--no-abort-on-mouse`, `CUA_BATCH_ABORT_ON_MOUSE=0`); cua's own injected input is ignored.
An MCP batch that exceeds its tool deadline also terminates the step process tree.

## Permissions, health and updates

Windows blocks UIA and synthetic input across integrity levels without a useful error. Failed
actions now carry `permission_context` with the target's, foreground's and cua's integrity
level, elevation and UIAccess; `cua perm --window W` (or `--pid N`) prints the same diagnosisand exits 3 when it is not `ok`. `cua daemon elevate` stops the resident executor, re-launches
it with `ShellExecuteExW("runas")` and waits for its new pipe advertisement; the next command
reconnects. The agent never clicks the UAC dialog — the user approves it on the secure desktop.

`cua doctor` checks the resident executor, Python host, browser bridge, UIA, screen capture,
the isolated capture helper, the current session and skill/core version pairing. `cua skill
sync` installs the embedded `cua` and `cua-browser` skill files into the standard agent skill
directories; `cua skill status` reports drift. `cua self-update` accepts an
HTTPS or local manifest `{version,url,sha256}` (or `--zip` plus `--sha256`), verifies the
archive before touching the install, stops the daemon, replaces `cua-core.exe`/`cua.exe` with
`.old-<version>` backups and restores them if a write fails. Without `--yes` it only verifies.

Window capture runs in a reusable `__capture-helper` child process: a WGC/GPU provider crash
takes down the helper instead of the CLI, and the next capture restarts it once, falling back
to in-process capture if the child cannot start. `CUA_CAPTURE_INPROC=1` forces the old path.
`cua doctor` exposes helper starts and the last capture route.

## Input affordances

`cua type --paste` runs a private clipboard transaction: it snapshots the previous clipboard,
writes the text with the Windows history/cloud exclusion formats and a random ownership token,
sends Ctrl+V, and restores the previous clipboard afterwards (`clipboard_restore` in the
receipt). It refuses (`code:"clipboard_unavailable"`) when the existing clipboard cannot be
snapshotted, and aborts before Ctrl+V if the clipboard changed in the meantime. `--verify`
reads the focused control back through ValuePattern, LegacyIAccessible or TextPattern; a
mismatch is `code: "paste_verify_failed"` and never presses Enter. Pass
`--no-clipboard-restore` for the old behavior (leave the text on the clipboard).
`--replace` sends Ctrl+A first, which is required when the field already has text;
verification compares the whole focused value. The Python cell API
(`cua.type(..., paste=True)`) uses the same private transaction. `cua drag-path --points "[[x,y],...]"` accepts 2–1024 explicit screen points with
`--start-delay/--press-delay/--step-delay/--release-delay` (40/25/8/60 ms default) and sends each
point separately so Windows pointer coalescing cannot straighten the gesture. Esc still stops
the path and releases the button.

Scroll receipts include `scroll_evidence`: a 16×16 block-averaged frame hash compared before and
after the wheel, plus a UIA ScrollPattern offset delta when a scrollable control exists.
`moved` is `true`, `false` or `null` (no signal), with `evidence: frame+uia|frame|uia|none`.

`cua apps --launchable` lists Start-menu apps as `{name, aumid, kind}` (`kind` is `packaged`
or `desktop`). `cua launch --aumid <name or AUMID>` resolves exact AUMIDs first, then exact
names, then a unique substring; anything
ambiguous returns `code: "ambiguous_aumid"` with candidates instead of guessing, and activation
uses `IApplicationActivationManager`. Desktop Start-menu entries are refused with
`not_packaged` and a `--exe` suggestion. Packaged-app activation brings its window up, so
`--background` only records that it could not be honored.

Fresh screenshots carry `shot_id`, `captured_at`, `age_ms: 0` and, when the previous shot is
older than `CUA_SHOT_PLACEHOLDER_MS` (default 120000), a
`previous_screenshot.placeholder` such as `[earlier screenshot omitted: 185.0s old, s-…]`. Clients
should render that placeholder instead of re-reading stale image bytes.

## Python cells

`cua python` runs Python cells against two resident processes: the Rust control host and a
Python worker that keeps one interpreter namespace alive across calls. Variables, imports and
open handles survive between cells, so an agent can explore in one call and act in the next
without paying interpreter startup. `--fresh` keeps the one-shot behavior (a new interpreter
per call); `--reset` stops the worker and discards the namespace; `--status` shows its pid,
cell count and idle time.

```powershell
cua python -c "import cua; o=cua.observe(window='Notepad'); print(o['nodes'][:3])"
cua python .\script.py --timeout-ms 60000
cua python --status
cua python --reset
cua python --fresh -c "print('isolated')"             # one-shot interpreter
cua python --repl                                     # interactive session, same SDK
cua host status                                       # inspect the resident host
cua host stop
```

A cell opens one host connection and closes it when the cell ends: that boundary releases the
desktop input lease and the host's single pipe instance. An exception keeps the partial
bindings for the next cell; a cell timeout kills the Python worker, so the next cell starts
from a clean namespace. The worker exits after 30 idle minutes (`CUA_PYTHON_IDLE_MIN`, `0`
disables).

The SDK is preinstalled on `PYTHONPATH`; a cell does not need to install packages. A Python 3
runtime ships next to the binary (`python\python.exe`) and is the default. `cua settings` →
`Python` → `Python 运行时` can switch to the first `python.exe` on `PATH`, or a directory
containing `python.exe`; `--python` and `CUA_PYTHON` still override the saved choice.
Python is only the orchestration layer: screenshots, UIA, coordinates, input and the browser
bridge still run in the Rust host.

```python
import cua

o = cua.observe(window="Notepad", depth=8, screenshot=True)
cua.activate(window="Notepad")                 # real typing needs the target foreground
cua.click(index=6, observation_id=o["observation_id"])
cua.type("hello")
cua.key("ctrl+s")
cua.type("long text", paste=True, verify=True)  # clipboard paste + UIA readback
cua.drag_path([(100, 100), (300, 120), (300, 400)], shot_id=o["shot_id"])
cua.scroll(dy=-3, window="Notepad", background=True)
print(cua.browser("status"))
```

Coordinates use `x_pct`/`y_pct` in `0..1000` window space or absolute screen `x`/`y`; both
require the latest `shot_id`. Index actions resolve against the immutable observation id. When
`window` or `hwnd` is explicit, they use that window's latest observation unless
`observation_id` pins a snapshot. Screenshots are written to `%LOCALAPPDATA%\cua\cache` and
returned as paths, downscaled to 1280 px wide by default; only one encode happens per capture.
`observe` walks UIA first and `observe(..., screenshot=False)` skips pixels when structure is enough.

The SDK covers the core CLI action set: `set_value`/`get_value`, `toggle`,
`select`/`select_add`/`select_remove`, `expand`/`collapse`, `set_range`/`get_range`, `hover`,
`minimize`/`maximize`/`restore`, `resize`, and `close` (which requires `confirm=True`). The
first cold `cua python` starts the host detached, without inheriting the caller's stdout pipe,
so a shell that captures the cell output returns normally.

A cell runs with the current user's permissions. Treat `cua python` as an opt-in power tool:
review the script before running it, keep the timeout (default 120 s) and the output envelope
(`stdout`/`stderr`/`events`/`images`/`error`). A timeout kills the Python worker (and any
processes it spawned), not the control host; the next cell starts with a fresh namespace.

## Child-session Edge (independent profile)


The user's Edge profile can only be open in one Windows session at a time. For browser work
inside the child session, use `cua child edge`: it launches a real Edge window in the child
desktop with a separate, persistent **CuaEdge** profile
(`<data_root>\browser\CuaEdge`, default root `%LOCALAPPDATA%\cua`), so the user's own Edge,
tabs and focus stay untouched.

Edge is preferred when both browsers are installed. `--browser chrome` forces Chrome and keeps
its state in `CuaChrome`; `--browser auto` (the default) reuses whichever browser created the
recorded profile, so a machine never silently switches browser mid-profile. Discovery order is
`$CUA_EDGE_EXE` / `$CUA_CHROME_EXE` → config `edge_exe` / `chrome_exe` → `App Paths` → Program
Files → `%LOCALAPPDATA%`. `cua edge --status` reports `browser`, `browser_exe`, `profile`,
`profile_kind` and `browser_processes`. Edge and Chrome never share one profile directory.

**First-run import consent.** A brand-new profile makes the browser import the main profile's
saved passwords and history (measured: 462 logins, 1,191 history rows). That is allowed by
default and recorded in `browser-profile.json` (`local_import_consent`). `cua session edge
--sign-in` asks once with a Yes/No dialog when the profile does not exist yet and no decision is
recorded (console only). `--import-passwords` / `--no-import-passwords` set the decision without
a prompt; `--no-import-passwords` on a **new** profile opens it minimized, stops that instance,
deletes what the importer wrote (`Login Data`, `Cookies`, `Web Data`, `History`, `Bookmarks`,
`Top Sites`, `Favicons`, `Shortcuts`, `Sessions`) and then opens the real window. It never
touches an existing profile, and the receipt reports `profile_import.purged`. The import is a
convenience, not isolation: the data stays readable by the same Windows user.

```powershell
cua child edge https://example.com        # launch / open a new window in the child session
cua child edge --automation               # add --force-renderer-accessibility for a UIA-friendly tree
cua child edge --cdp                      # opt-in dedicated CDP on a random 127.0.0.1 port
cua child state --window "Microsoft Edge" # then drive it with the normal UIA commands
cua child edge --status                   # Edge path, profile, lock holders (PID/session)
cua child edge --browser chrome            # force Chrome; separate CuaChrome profile
cua child edge --no-import-passwords       # new profile: wipe the first-run import before the real window
cua session edge --sign-in --no-import-passwords https://example.com  # scripted opt-out, no prompt
cua session edge --sign-in --browser chrome https://example.com  # one-time Chrome login in the main session
cua child edge --fresh-profile            # throwaway profile under %TEMP% (testing)
cua session edge --sign-in https://example.com  # main session: one-time CuaEdge login; waits for every CuaEdge Edge process to exit
cua session edge --status                 # same status, from the main-session command family
cua session edge --delete-profile --confirm     # delete CuaEdge cookies/passwords (must not be in use)
```

The one-time login must run in the user's main session (`cua session edge --sign-in`,
not inside the child). It opens a local sign-in instruction page plus up to 8 URLs and waits
until every Edge process using the profile has exited (default timeout 30 min, `--timeout-min`
up to 180). On timeout it reports the holder PIDs/sessions and never kills them. The profile is
then reused by `cua child edge`.

The profile is one-desktop-only. If Edge in another session already holds it, the command
refuses with the holder PID/session instead of silently doing nothing; cua never kills that
Edge. Repeated launches in the same session open a new window in the existing instance.
`--profile <dir>` selects another profile. The CuaEdge profile is **not data-isolated**: Edge
sync is allowed by default, and a new profile goes through Edge's normal first-run import
(passwords, history, etc.) from the main profile where Edge offers it. CuaEdge may therefore
contain the main Edge's local credentials and Microsoft account data; cua does not purge or
block that data. In the 2026-11-16 test a new profile imported 462 saved logins (including all
8 UJS entries) and 1,191 history rows; Edge did not import bookmarks or extensions, and only
Bing/MSN account cookies, so "all data" means "whatever Edge imports or syncs", not a
byte-for-byte clone. The independent user-data-dir exists only so Edge's single-profile-per-
desktop lock does not block the main browser; use a separate Windows account or VM when real
isolation is required. `--disable-background-mode` is still passed so no windowless browser
holds the profile.

Autofill: Edge's normal password autofill is available from imported or account-synced
credentials. If a password is missing, let Edge save it in the CuaEdge sign-in window or import
browser data via Edge settings. Windows Hello may still ask for verification. `cua browser`
remains the bridge to the user's own browser and is not used for the child Edge.

**Sync note (measured 2026-11-16):** cloud sync does not upload a profile's local passwords by
itself. The main Edge profile had ~453 local passwords while the Microsoft account had 0, and
the main Edge preference `sync.keep_everything_synced` was false. To cloud-sync, open the main
Edge Settings → Profiles → Sync, enable Sync and Passwords (or "keep everything synced"), wait
for the upload, then enable sync in CuaEdge; it will download them. On one machine Edge's
first-run import already copies the main profile's local passwords into CuaEdge, so autofill
works without cloud sync.

The default `CuaEdge` profile is persistent: create it when missing and reuse it on later
`cua edge`/`cua child edge` runs (`cua edge --status` shows the path). Do not delete a profile
just because a test finished; use `--fresh-profile` for a deliberate from-zero run and
`--delete-profile --confirm` only when the user asks to erase it.

`--cdp` is opt-in and adds a dedicated DevTools endpoint on a random `127.0.0.1` port (no
browser-automation dependency). The launch receipt and `cua edge --status` report `cdp.port`,
`cdp.browser_ws`, the Edge version and the `/json/list` targets; the endpoint exists only while
Edge runs and is never exposed to the LAN. CDP has no authentication: while it is open, any
process running as the same Windows user can control this browser. Use it only on the CuaEdge
profile and only when structured automation is actually needed; UIA remains the default.

The child-session viewer integrates the same commands: its top bar has **子会话 Edge** (also in
the tray menu), and **设置 → CuaEdge** shows the profile path, Edge version, lock holders and
CDP endpoint, with buttons to open the child Edge, refresh, back up the profile, or delete it.
The host merges the main-session and child-agent views, so a non-elevated viewer still sees the
child session's holders; backup/delete refuse while any Edge is using the profile. A profile
backup contains cookies and saved passwords and stays under the same user data directory, so
treat it like the profile itself.

## Browser extension (`browser/`)

`browser/extension/` is the unpacked CUA Browser extension — `manifest.json`, `background.js`,
the CDP tool catalog (`lib/`), the content scripts (`content/`) and the popup. The daemon that
routes calls to it lives in `crates/browser-bridge/` and is **linked into the CLI core
`cua-core.exe`**: `cua.exe` is the small launcher, but there is no separate browser helper
binary to install or spawn.

`cua browser install` registers the native-messaging host (`com.cua.browser`) for Edge, Chrome,
Brave, Opera and Vivaldi so the popup auto-pairs without a token ever leaving the machine. It
does **not** copy the extension: the directory cua was installed into is the extension's home,
so editing `browser/extension` takes effect on the next `cua browser reload`. (An existing
`%LOCALAPPDATA%` copy is refreshed in place so profiles paired before this change keep working.)

The extension now also carries the human-in-the-loop layer: a per-host consent gate with
allow/block lists (`site.policy.*`, default `auto` = allow all new hosts; switch to `ask`
for `SITE_APPROVAL_DENIED` if nobody answers), per-request history consent (no always-allow),
page annotations (`annotate.*`) with a side panel and right-click "send to CUA", an optional
tab-group mode (`session.start {"group":…}`), a read-only JS sandbox (`sandbox.eval`,
`SIDE_EFFECT_DENIED` on writes), schema extraction (`extract.schema`), DOM asset discovery,
and an enterprise `browser-policy.json` read by the daemon (`policy.managed`) that can lock
site policy, raw CDP and the tunnel.


### Driving the profile through the extension (`cua edge --pair`)

`--pair` asks the running daemon for a one-shot `browser.pair` nonce, launches the profile with
`--load-extension=<extension dir>` (plus `--disable-features=DisableLoadExtensionCommandLineSwitch`,
which current Chromium needs) and the pair page as its first tab, and the extension registers
that profile as a slot: `cuaedge`, or `cuachrome` for Chrome. The full tool set then works
against it, including the challenge tools:

```powershell
cua edge --pair https://example.com
cua browser --browser cuaedge tab.list '{}'
cua browser --browser cuaedge challenge.detect '{}'
cua browser --browser cuaedge challenge.solve '{"mode":"slider"}'
```

Web pages can no longer message unpacked extensions (`externally_connectable` stopped
delivering in current Chromium), so pairing goes through a content script: it forwards only the
nonce and the background asks the daemon that minted it for the credentials, which keeps a
hostile local page from pointing the extension at a token of its own. The daemon can stay in
the main session — localhost is shared across Windows sessions — and the nonce is single-use
with a 120 s TTL.

## Perception (PaddleOCR + OmniParser visuals)

`state` can add OCR, icon detection and Florence-2 captions on top of the UIA tree. The CLI
is Rust; OCR defaults to the **paddle-ocr-rs / RapidOCR PP-OCRv4** engine
(ONNX Runtime backend), icon detection uses Burn/WGPU YOLOv9-E, and captions
use Florence-2: ONNX Runtime runs the DaViT encoder and a pure-Rust candle decoder with a
KV cache decodes one token per step. Python, OpenCV and LibTorch are not loaded by the CLI. The earlier pure-Rust tract OCR port remains available as
`--ocr-profile ppocr-zh-desktop`; it needs the locally exported graphs and is not part of
`models install`.

```powershell
cua state --window App --perception auto --detail fast       # route by per-region evidence
cua state --window App --perception hybrid --detail full     # captions for unlabeled icons
cua state --window App --perception uia --no-shot            # no capture, no inference
cua state --window App --perception auto --stream            # partial fast snapshot + final revision
cua perception visualize --image shot.png --detail full      # annotated PNG + JSON sidecar
cua perception visualize --observation-id <id> --out obs.png # render what the agent actually saw
cua perception visualize --window App --out parsed.png       # capture, parse, annotate
cua perception models install --accept-license                # core + reference assets
cua perception models install --accept-license --groups core  # OCR + detector + caption only
cua perception models verify --deep
cua perception serve [--idle-minutes 30] [--stop]          # resident OCR/detector/caption
cua perception match-text --observation-id <id> --contains "Save"
cua perception match-template --observation-id <id> --template .\icon.png
cua perception watch-template --window App --template .\icon.png --confirm-frames 2
cua perception click-element --observation-id <id> --element-id "vision:..."
cua perception click-element --observation-id <id> --element-id "vision:..." --background
```

`--perception` runs the v2 pipeline. `--diff`, `--patterns`, `--raw` and `--since` are
v1-UIA-only and are refused when combined with it; run those on a plain `cua state`.

**Backend comparison (optional).** Neither candle nor ggml can load the ONNX graphs, and
neither implements Florence-2/PP-OCR/YOLOv9, so a drop-in swap is not possible. The BART
decoder was re-implemented on candle as a reference (`--features candle`,
`cargo run --release --features candle --bin florence_bench`), validated against the exported
graph's golden logits: candle max |Δlogit| 2.8e-5, ONNX Runtime 1.7e-5, argmax identical.
CPU p50 on the 21-token decoder: ORT 7.9 ms, candle 18.5 ms, candle with KV cache 5.9 ms/step.
That KV path is the default caption backend now: on the fixture the caption stage drops from
6.4s (ORT DirectML, per-step full sequence) to 3.2s with identical captions, and rows run in
parallel. `CUA_FLORENCE_BACKEND=ort|tract` forces the older backends; without the weight files
the runtime falls back automatically. ggml has no matching GGUF
architecture, so no GGUF number exists to report.

A resident service (`cua perception serve`, spawned on first use; disable with
`CUA_PERCEPTION_SERVE=0`, stop with `perception serve --stop`) keeps the OCR, detector and
caption sessions loaded between CLI calls: on the fixture a warm observation drops from
~1.47s to ~0.96s because the ~450ms reload disappears. Frames reach the service as a raw RGBA
file path, never over the socket; any failure falls back to the in-process path.

Icon detection normally letterboxes the whole window into 640x640, which loses small
toolbar controls on a large screen. `balanced` now adds a coarse tiled pass and `full` runs
native-resolution 640px tiles (20% overlap, flat tiles skipped, cross-pass NMS); `CUA_DET_TILES=N`
overrides the pass budget (0 disables). Measured on a 2560x1368 Blender window: 44 icons in
0.95s single-pass, 202 in 2.9s at the balanced cover, 271 in 5.8s at native tiles.

`state --perception ... --redact` masks every recognised string with `***`, mosaics the text
regions in the saved PNG and skips captions, so an observation can be kept or shared without
the screen's content. Stage timings report `load_ms` apart from `elapsed_ms`, and an unchanged
frame (same UIA signature, same sampled pixel hash, same OCR profile) reuses the previous
visual build with `cache_hit` instead of re-running OCR/detection; set `CUA_PERCEPTION_CACHE=0`
to disable that. `perception visualize --observation-id <id>` re-renders a stored observation
without re-parsing, so the picture matches the elements the agent was given. `click-element`
passes the same policy gate as every other action.

`auto` evaluates reading/locating/actionability/coverage/capture per region. A permission
denial stays terminal (vision never bypasses it); a bad capture does not invalidate a usable
UIA tree. UIA elements also carry `container` (their nearest named ancestor) and `relations` (parent /
contains_text), and every element carries a `fingerprint` that stays stable across observations
of the same layout, so a control can be recognised without relying on frame-scoped ids; visual elements carry `rect_px`, provenance and separate confidences; an empty
`target.channels` means unknown, not permission. Visual clicks require a screenshot younger
than 5 s and unchanged window geometry; a foreground click also needs a hit test, while
`--background` posts WM_* mouse messages to the target (no focus change, works while the
window is occluded). Both still report `verified: false`.

Capture is PrintWindow-based, so an occluded or background window parses the same way as a
foreground one. A DPI-unaware window renders at its own DPI inside a physical-size surface,
so its frame is smaller than its window; observations carry `frame.pixel_scale` and every
`rect_px` stays in frame space, which the click and template paths convert back to screen
pixels.

The runtime assets are downloaded from four public ModelScope repos:
`cjc1887415157/yolov9e`, `cjc1887415157/florence2-caption`,
`cjc1887415157/ppocr-v4`, and `cjc1887415157/easyocr-en-reference`, with
`cua perception models install --accept-license` (about 1.9GB; the candle decoder adds a
387MB decoder-only safetensors), and checked by
`cua perception models verify --deep`. `tools\bench-perception.ps1` scores OCR recall and
latency on the built-in fixture (or a `-Manifest` of images + expected strings), so accuracy
claims can be re-run instead of eyeballed. `tools/gen-ui-dataset.ps1` renders a six-case
light/dark, English/Chinese, small/large dataset with known labels and a manifest; no real
screen content is captured. `tools\install-models.ps1`
can instead copy a locally prepared model directory. The model root defaults to
`<data_root>\models`; **cua settings → 模型 → 模型本地地址** can point it at another
local folder, while `CUA_MODEL_DIR` still wins when set. After a model-path change is
saved, cua asks whether to move the existing models; **是** starts a background move
(source is cleared after copying, destination merges and overwrites) and **否** only
keeps the new path. The move log is `%LOCALAPPDATA%\cua\model-move.log`. The offline exporter
`tools/dev/export_omni_onnx.py` is a development tool only; it produces the fixed
ONNX/Burn assets from the official TorchScript/Florence weights. Florence uses a fixed B=8 graph for dense icon sets; set
`CUA_FLORENCE_BATCH=0` to prefer the single-image graph on CPU. Florence prefers
the DirectML GPU session; ONNX Runtime CPU and tract are fallbacks.

**Local data root.** `cua settings → 本地数据 → 本地数据目录` moves the whole writable tree —
cache/observations, recordings, sandbox and session state, `browser.json`/audit logs,
`browser\CuaEdge` and `browser\CuaChrome` profiles, and the default model directory — off
`%LOCALAPPDATA%\cua`. The config key is `data_root`; leave it blank for the bootstrap
directory. `CUA_DATA_DIR` still overrides both the root and the config location for tests
and isolated sessions. Saving a new root shows the same confirmation dialog as the model
setting; accepting starts a background robocopy move (it stops cua daemons first, then
clears the old tree), while declining keeps the new path without moving files. Close
CuaEdge/CuaChrome before accepting: Chromium keeps profile databases locked. The data move
log is `%TEMP%\cua-data-move.log`. `config.json` deliberately stays at
`%LOCALAPPDATA%\cua\config.json` as the small bootstrap pointer, so the CLI can read
`data_root` before it knows where the data lives.

**cua settings → 感知 → 实时控件查看** is an optional click-through overlay for the
foreground window: UIA controls are outlined in green, and when 视觉布局检测 is on,
OCR/detector boxes from the latest perception observation are outlined in orange/red
with their provenance in the label. The switch writes `live_inspector` (default off);
saving it starts `cua preview serve` in the background so the overlay appears
immediately, and turning it off hides the overlay without stopping normal pointer
previews.

OCR profiles: `paddleocr` is the default and was better on the mixed
Chinese/English OCR benchmark; `easyocr-en-reference` is the official
OmniParser EasyOCR English path (CRAFT + english_g2, English-only); and
`ppocr-zh-desktop` is the earlier tract port, available only where its exported graphs were
built locally.

Never automated: terminals, task manager, registry, `mmc`, Control Panel, password managers,
Windows Settings (including `ms-settings:` URIs), and the Win key.

## Tests

```powershell
powershell -ExecutionPolicy Bypass -File tests\run-all.ps1    # 9 suites, including perception
powershell -ExecutionPolicy Bypass -File tools\uia-probe.ps1 -Apps qqmusic,cloudmusic  # capability report
```

Suites cover the CLI surface, deep behaviours (unicode input, drag, capture, error paths),
control patterns and geometry, the browser bridge, stock Windows apps (Notepad, Character
Map, System Information, Volume Mixer, Explorer) and third-party desktop apps (QQ Music,
NetEase Cloud Music, Soda Music — skipped when not installed), and a long-horizon
Bilibili scenario that is screen-recorded end to end (`cua rec`).

`tools/uia-probe.ps1` is a separate diagnostic: it launches an app, measures the UIA tree
(provider size, name / rectangle / runtime-id coverage, pattern histogram), attempts one
safety-filtered pattern action with read-back, probes message-level input and capture, then
classifies the app as `NO_PROVIDER` / `READ_ONLY` / `A11Y_RECT_ONLY` / `MSG_LEVEL_ONLY` /
`A11Y_PARTIAL` / `A11Y_FULL` / `NEEDS_REAL_INPUT` / `CAPTURE_BLACK`. `-SelfTest` checks the
ladder without touching any app.

## Pointer preview

Every mutating desktop command (`click`, `set-value`, `type`, `key`, `drag`, window moves, …)
drives a click-through topmost overlay that shows a fake cursor where the action will land,
what it is doing while it runs, and what it did afterwards — a11y actions point at the target
window even though the real cursor never moves, and coordinate actions are exact (the cursor is
pinned to the true target even at screen edges, where the bubble flips sides). The cursor is
colour-coded by phase — amber 即将, blue 正在, green 已 (+ ripple), red ✗ — matching the
browser's in-page cursor. It holds ~8 s after the last action for the user to read the
outcome, then fades out: nothing stays parked on screen. Sandbox commands show no preview
(the hidden desktop is invisible). Inside a Child Session the preview runs in that session,
but RDP only reliably carries its bubble; the read-only viewer therefore draws its own fake
cursor on top of the RDP picture — same 220 ms ease-out glide with four fading trail layers,
ripple on click, 8 s idle hide, and the layer is click-through, so it never eats input meant
for the session. Turn that viewer layer off with `cua session start --no-cursor` (or restart
with it) when recording a clean screen.
The overlay is a resident host (`cua preview serve`,
auto-spawned on first use, `cua preview stop` to exit, idle-exits after 30 minutes); disable
with `pointer_preview: false` in config.json or `CUA_POINTER_PREVIEW=0`. Every mutating
command's bubble labels the delivery type — `[键鼠]` real pointer/keyboard input, `[UIA]`
accessibility patterns (the real pointer never moves), `[消息]` posted window messages,
`[窗口]` window management, `[系统]` process launch, `[剪贴板]` clipboard writes.

## Main-session control overlay

`cua settings` → **主会话控制** has three independent opt-in switches (all default off):
**主会话控制边框** draws the same rounded rim / haze / colour-breathing glow as the child-session
viewer (1 px white rim, 10 px white haze, 30 px tint, 2.8 s breathing, 9 s cyan→violet→pink→amber
cycle), but split across four thin edge windows so it does not upload a 2560×1440 layered surface
every frame; **屏幕顶部被控提示** shows a one-line capsule at the top centre of the
primary screen — black .88 fill, white .30 border, blinking 6 px dot, `CUA 正在控制这台电脑 · 点击已屏蔽`,
and a `■ 停止代理` button; and **点击打断** installs a dedicated low-level mouse hook while
control is active. A real user left click writes `control/interrupt.json`, switches the capsule to
`⏸ 已接管` with a `▶ 继续代理` button, and makes the following `cua` commands exit with code 2 until
the marker ages out (30 s). **继续代理** clears the marker immediately: a paused `cua wait` resumes
on its next poll, and subsequent commands run normally. **停止代理** is a hard stop (a paused
`wait` exits at once). Injected clicks from cua's own input path are ignored (`LLMHF_INJECTED`), so
automation never interrupts itself. The capsule body is click-through (`WS_EX_TRANSPARENT`); a
1/255-alpha hit window sits exactly over the active stop/resume button so that press is consumed
instead of falling through, and the low-level hook records button presses on mouse-down so a
mouse-up after the paused pill moves under the cursor cannot turn a stop into a resume. The border
depth and highlight width scale with monitor DPI and screen width, and the hook runs on its own
message thread so pointer input is never serialized behind the overlay renderer. The frame is
action-scoped and truthful: `state`/`shot`/`wait` do not arm it, every CLI control command and
every Python host mutation releases it with a 700 ms anti-strobe tail. The frame follows the
outer edges of the entire primary screen, including the taskbar area. Its click-through windows
are stacked above the taskbar.

## Known limits

The real-app suites need a quiet desktop: they click at screen coordinates, so an unrelated
full-screen window (a music client left open, say) can swallow the click. Run them with no
third-party app occupying the screen.
The hidden desktop drives apps through UIA patterns and window messages; UWP apps cannot start
there, and DRM-protected windows refuse `PrintWindow`. Message-level input reaches classic
controls (EDIT/RICHEDIT/BUTTON) but not XAML/DirectUI surfaces — use the a11y actions for those.
Browser control is a bridge: it needs the CUA Browser extension loaded, works on the user's
real profile, and never opens a window of its own. `file://` pages need explicit file access on
the extension; screenshotting an occluded/background tab can hang — `tab.select` first (a
minimized or covered window refuses trusted input outright with `INPUT_NOT_DELIVERED`).
