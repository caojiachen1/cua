# cua-rdp-viewer

Native Win32 viewer for Windows **child sessions**. It talks RDP directly to the
local `WinStationCreateChildSessionTransport` pipe — no `mstscax.dll`, no ActiveX,
no WinForms.

## Why it exists

The old viewer embedded Microsoft's RDP ActiveX control in a WinForms host. That
worked, but the extra window/message layer caused input quirks (the first click
after focus being swallowed, drags starting on the title bar not always reaching
the session). This crate owns the window and the protocol stack end to end:

```
Win32 window (Rust + windows-rs)
        │
ironrdp-session / connector
        │
TLS (native-tls / SChannel)
        │
named pipe from winsta.dll!WinStationCreateChildSessionTransport
```

The child-session pipe expects a real RDP connection, not just an X.224 blob.
The working order is:

1. TLS handshake over the pipe (the server waits for ClientHello).
2. CredSSP with the child-session credential.
3. A **second** X.224 Connection Request, required before MCS.
4. MCS, capability exchange, licensing, activation.
5. Fast-path graphics and input.

`vendor/ironrdp-blocking` carries the X.224-after-CredSSP step; upstream IronRDP
does not issue it for this transport.

## Requirements

- Windows 10/11 with Child Sessions enabled (`cua session setup`, then sign out
  and back in).
- An existing child session. Create one with `cua session start`.
- A saved child-session credential in Windows Credential Manager, target
  `cua-child-session` (`cua session login`), or pass credentials on the command
  line.

The viewer only connects to the local machine. It does not accept a host name or
remote address.

## Run

```powershell
cua-rdp-viewer
cua-rdp-viewer --width 1600 --height 1000
cua-rdp-viewer --read-only
```

Options:

```
--width <px>       remote desktop width (default 1280)
--height <px>      remote desktop height (default 800)
--title <text>     window title
--pipe <path>      attach to an existing child-session pipe
--username <name>  override child-session credential
--password <pass>  override child-session credential
--domain <domain>  override credential domain
--read-only        observe without sending mouse or keyboard
```

## Build

```powershell
cargo build --release -p cua-rdp-viewer
```

The binary lands in `target\release\cua-rdp-viewer.exe`; `install.ps1` and
`package.ps1` also place it in `bin\`.

## UI

Dark, edge-to-edge window: `#090B0F` caption, header and content canvas, DWM
rounded corners, a 52 px header and a 30 px telemetry footer. The remote cursor
is drawn from server pointer shapes when available and otherwise follows the
local pointer. Mouse and keyboard map to fast-path input; `--read-only` gates
both.
