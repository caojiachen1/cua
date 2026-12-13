# cua cookbook (load on demand)

Short recipes; exact flags live in `REFERENCE.md`.

## Cheapest first look at a window

```
cua advise --window <sel>                       # which path: text, pixels, or blocked
cua find --window <sel> --interactive --limit 12
cua click --window <sel> --index <i>
cua text --window <sel>
```

No screenshot and no tree dump. Only take `shot` when `advise` says `game`/`no_tree`, or
when `find` came back empty and coordinates are the only route.

## Replace a field without focus

```
cua find --window <sel> --role edit --limit 5
cua set-text --window <sel> --index <i> --text "..." --verify
```

`WM_SETTEXT` is one message: no focus change, no keystrokes, no clipboard. If the receipt
fails or the readback differs, the control ignores it — use `set-value`, then `type`.

## Unexpected dialog

`state`/`find`/`advise` list `popups` and the blocking `modal`. An action on the owner is
refused with `MODAL_BLOCKED`; retarget `--window hwnd:<modal>` instead of clicking through it.

## Stable button across UI shifts

1. `cua state --window <sel>` and find the control index.
2. `cua locator save --window <sel> --index <i> --name send`.
3. On later runs `cua locator toggle send --on` or `cua locator click send`.
4. If resolution returns `ambiguous_locator`, re-observe and save a more
   specific element; never fall back to raw coordinates.

## Form fill with verification

Use `cua locator set-value name --value "..."`, then `cua locator get-value name`.
A `ACTION_FAILED ... reads ... expected ...` receipt means the control rejected
or normalized the value; re-observe instead of retrying blindly.

## Multi-window app sweep

```
cua app-view --app process:Code --max-windows 4 --out code.png
cua state --window <hwnd-from-windows-array>
```

`app-view` is for orientation. Each window's `composite_rect` is relative to the
stacked PNG; actions still use the window's own coordinates.

## Retry a flaky step

```json
{"id":"click","cmd":"click","args":["--window","proc:app","--index","7"],
 "retry":{"attempts":3,"delay_ms":400},"timeout_ms":5000}
```

A non-zero `cua` exit is treated as a failed attempt when `retry.attempts > 1`.

## Verify before mutating

Put `assert` on the step before the click, or use `when` to skip the whole
branch. `assert.path` can address `last.result.ok` or any saved variable.
`--dry-run` validates shape and prints the step count without running anything.

## Guarded launch

`cua launch --exe WeChat.exe` returns `APP_SINGLETON_RISK` when a known
single-instance app is already running. Use the existing window or pass
`--ack-existing` only when raising the existing instance is intended.

## Explicit popup cleanup

Inside a child session, `cua session dismiss-popups --confirm` closes visible
error/warning/sign-in dialogs via `CloseMainWindow`; it does not touch normal app
windows. Review the returned pid/title list before relying on it.

## Produce a run report

```
cua traj start --name demo
cua plan --file plan.json --events demo.jsonl
cua traj stop
cua traj report --name demo --out demo.html
```
