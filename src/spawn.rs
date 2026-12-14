// spawn.rs — start a detached helper without leaking the caller's handles.
//
// Windows duplicates every inheritable handle into `CreateProcess`, not only the
// three standard streams. When a driver reads cua's stdout through a pipe
// (PowerShell `cua do ... | ...`, a job object, an IDE runner), a long-lived
// helper that inherited that pipe keeps the write end open: the command exits in
// 90 ms, the driver waits for EOF, and the call looks like a hang until the
// helper dies.
//
// `std::process::Command` always passes `bInheritHandles = TRUE`, and it offers
// no flag to change that. Clearing `HANDLE_FLAG_INHERIT` on our own standard
// handles for the duration of the spawn covers the pipe case but not the rest of
// the handle table, so this module builds the command line itself and calls
// `CreateProcessW` with inheritance off. The pattern is the same one
// `perception::serve` and the browser bridge already use for their daemons.
//
// Only `program`, `args` and `current_dir` are honoured: every caller here is an
// in-process re-exec of our own binary, and a caller that needs extra environment
// must put it on the command line instead.
use std::io;
use std::process::Command;

/// Spawn a long-lived helper: no std handles, no console window, and no
/// inherited handles at all. `flags` are `CreateProcess` creation flags.
/// Returns the child pid.
pub fn detached(cmd: &mut Command, flags: u32) -> io::Result<u32> {
    #[cfg(windows)]
    {
        win::spawn(cmd, flags)
    }
    #[cfg(not(windows))]
    {
        use std::process::Stdio;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.spawn().map(|c| c.id())
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt as _;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
    };

    pub fn spawn(cmd: &Command, flags: u32) -> io::Result<u32> {
        let mut line: Vec<u16> = Vec::new();
        append_quoted(&mut line, cmd.get_program());
        for arg in cmd.get_args() {
            line.push(b' ' as u16);
            append_quoted(&mut line, arg);
        }
        line.push(0);

        let current_dir: Option<Vec<u16>> = cmd.get_current_dir().map(|dir| {
            let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
            wide.push(0);
            wide
        });

        // No STARTF_USESTDHANDLES and bInheritHandles = FALSE: the child starts
        // with null std handles and cannot see any handle of ours.
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut info = PROCESS_INFORMATION::default();
        let cwd = current_dir
            .as_ref()
            .map(|v| PCWSTR(v.as_ptr()))
            .unwrap_or(PCWSTR::null());
        unsafe {
            CreateProcessW(
                PCWSTR::null(),
                PWSTR(line.as_mut_ptr()),
                None,
                None,
                false,
                PROCESS_CREATION_FLAGS(flags),
                None,
                cwd,
                &startup,
                &mut info,
            )
            .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("CreateProcessW: {e}")))?;
            let _ = CloseHandle(info.hThread);
            let _ = CloseHandle(info.hProcess);
        }
        Ok(info.dwProcessId)
    }

    /// Quote one argv element the way `CommandLineToArgvW` parses it: doubles
    /// backslashes that sit in front of a quote or the closing quote, escapes
    /// embedded quotes, and leaves plain words alone.
    fn append_quoted(cmd: &mut Vec<u16>, arg: &OsStr) {
        let wide: Vec<u16> = arg.encode_wide().collect();
        let plain = !wide.is_empty()
            && !wide
                .iter()
                .any(|&c| c == b' ' as u16 || c == b'\t' as u16 || c == b'"' as u16);
        if plain {
            cmd.extend_from_slice(&wide);
            return;
        }
        cmd.push(b'"' as u16);
        let mut backslashes = 0usize;
        for &c in &wide {
            if c == b'\\' as u16 {
                backslashes += 1;
                continue;
            }
            if c == b'"' as u16 {
                cmd.extend(std::iter::repeat(b'\\' as u16).take(backslashes * 2 + 1));
            } else {
                cmd.extend(std::iter::repeat(b'\\' as u16).take(backslashes));
            }
            backslashes = 0;
            cmd.push(c);
        }
        cmd.extend(std::iter::repeat(b'\\' as u16).take(backslashes * 2));
        cmd.push(b'"' as u16);
    }
}
