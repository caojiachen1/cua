use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use anyhow::{Context, Result, bail};
use tracing::{debug, info};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_IO_PENDING, FILETIME, HANDLE,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_SHARE_MODE, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows::Win32::Foundation::{BOOL, HANDLE as WtsHandle};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::RemoteDesktop::{
    WTSEnableChildSessions, WTSGetChildSessionId, WTSIsChildSessionsEnabled, WTSLogoffSession,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::PCWSTR;

type CreateChildSessionTransportFn = unsafe extern "system" fn(*mut u16, u32) -> i32;

pub const NO_CHILD_SESSION_ID: u32 = u32::MAX;

/// The child session attached to this console, if Windows reports one.
pub fn child_session_id() -> Option<u32> {
    let mut session_id = 0u32;
    let ok = unsafe { WTSGetChildSessionId(&mut session_id) };
    if ok.as_bool() && session_id != NO_CHILD_SESSION_ID && session_id != 0 {
        Some(session_id)
    } else {
        None
    }
}

pub fn child_sessions_enabled() -> bool {
    let mut enabled = BOOL(0);
    let ok = unsafe { WTSIsChildSessionsEnabled(&mut enabled) };
    ok.as_bool() && enabled.as_bool()
}

pub fn logoff_child_session(session_id: u32) -> Result<()> {
    unsafe { WTSLogoffSession(WtsHandle::default(), session_id, true) }
        .with_context(|| format!("WTSLogoffSession({session_id})"))
}

/// Create the child session when none exists. Existing sessions are reused so
/// "start" never tears down a live desktop.
pub fn start_child_session(
    credential: Option<&ChildCredential>,
    parent_session_id: u32,
) -> Result<u32> {
    if let Some(session_id) = child_session_id() {
        return Ok(session_id);
    }
    let mut enabled = BOOL(0);
    unsafe {
        if WTSIsChildSessionsEnabled(&mut enabled) == BOOL(0) {
            bail!("WTSIsChildSessionsEnabled failed");
        }
        if !enabled.as_bool() && WTSEnableChildSessions(BOOL(1)) == BOOL(0) {
            bail!("child sessions are disabled and WTSEnableChildSessions failed (run `cua session setup` once)");
        }
    }
    let session_id = create_headless_child_session(credential, 1, parent_session_id)
        .context("create headless child session")?;
    if session_id <= 0 {
        bail!("child session creation returned session id {session_id}");
    }
    Ok(session_id as u32)
}

/// Creates the undocumented loopback transport used by Windows child sessions.
/// This is the same primitive FreeRDP uses for `/connect-child-session`.
pub fn create_child_session_transport() -> Result<Vec<u16>> {
    let mut enabled = BOOL(0);
    unsafe {
        if WTSIsChildSessionsEnabled(&mut enabled) == BOOL(0) {
            bail!("WTSIsChildSessionsEnabled failed");
        }
    }
    if !enabled.as_bool() {
        unsafe {
            if WTSEnableChildSessions(BOOL(1)) == BOOL(0) {
                bail!(
                    "child sessions are disabled and WTSEnableChildSessions failed (run elevated once)"
                );
            }
        }
    }

    let lib = unsafe { libloading::Library::new("winsta.dll") }.context("load winsta.dll")?;
    let create: libloading::Symbol<CreateChildSessionTransportFn> = unsafe {
        lib.get(b"WinStationCreateChildSessionTransport\0")
            .context("resolve WinStationCreateChildSessionTransport")?
    };

    let mut path = [0u16; 0x80];
    let status = unsafe { create(path.as_mut_ptr(), path.len() as u32) };
    if status < 0 {
        bail!("WinStationCreateChildSessionTransport failed: NTSTATUS 0x{status:08x}");
    }

    let len = path.iter().position(|&c| c == 0).unwrap_or(path.len());
    if len == 0 {
        bail!("WinStationCreateChildSessionTransport returned an empty pipe path");
    }

    // FreeRDP does the same: 32-bit winsta may return a path without the
    // Win32 namespace prefix, which CreateFileW cannot open as-is.
    let mut normalized = path[..len].to_vec();
    let prefix = [b'\\' as u16, b'\\' as u16, b'.' as u16, b'\\' as u16];
    if normalized.len() < 4 || normalized[..4] != prefix {
        normalized.splice(0..0, prefix);
    }
    info!(path = %String::from_utf16_lossy(&normalized), "child session transport created");
    Ok(normalized)
}

pub fn open_child_session_pipe(path: &[u16]) -> Result<PipeStream> {
    let mut wide = path.to_vec();
    wide.push(0);
    let handle = unsafe {
        CreateFileW(
            PCWSTR::from_raw(wide.as_ptr()),
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            None,
        )
        .context("open child session pipe")?
    };
    Ok(PipeStream::new(handle))
}

struct ReadState {
    buf: Vec<u8>,
    pos: usize,
    closed: bool,
}

struct PipeShared {
    file: Arc<File>,
    state: Mutex<ReadState>,
    cv: Condvar,
    write_lock: Mutex<()>,
    stop: AtomicBool,
    read_timeout_ms: AtomicU64,
}

impl PipeShared {
    fn mark_closed(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        self.cv.notify_all();
    }
}

/// A duplex named-pipe stream with a background reader.
///
/// `ironrdp-blocking::Framed` expects a blocking `Read`. The RDP protocol needs
/// to process input while the read side is idle, so reads are decoupled: a
/// dedicated thread drains the pipe, and `Read` blocks on a condition variable
/// until bytes are available. Writes can happen concurrently from the input
/// thread; the underlying handle is a duplex pipe.
pub struct PipeStream {
    shared: Arc<PipeShared>,
    reader: Option<thread::JoinHandle<()>>,
}

impl std::fmt::Debug for PipeStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PipeStream").finish_non_exhaustive()
    }
}

impl PipeStream {
    fn new(handle: HANDLE) -> Self {
        let file = Arc::new(unsafe { File::from_raw_handle(handle.0 as RawHandle) });
        let shared = Arc::new(PipeShared {
            file,
            state: Mutex::new(ReadState {
                buf: Vec::with_capacity(64 * 1024),
                pos: 0,
                closed: false,
            }),
            cv: Condvar::new(),
            write_lock: Mutex::new(()),
            stop: AtomicBool::new(false),
            read_timeout_ms: AtomicU64::new(0),
        });

        let reader_shared = Arc::clone(&shared);
        let reader = thread::Builder::new()
            .name("rdp-pipe-reader".to_owned())
            .spawn(move || reader_loop(reader_shared))
            .expect("spawn pipe reader");

        Self {
            shared,
            reader: Some(reader),
        }
    }

    pub fn closer(&self) -> PipeCloser {
        PipeCloser {
            shared: Arc::clone(&self.shared),
        }
    }
}

#[derive(Clone)]
pub struct PipeCloser {
    shared: Arc<PipeShared>,
}

impl PipeCloser {
    pub fn close(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.mark_closed();
    }

    pub fn set_read_timeout(&self, timeout: std::time::Duration) {
        self.shared
            .read_timeout_ms
            .store(timeout.as_millis().max(1) as u64, Ordering::Relaxed);
    }
}

impl Read for PipeStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let mut state = self.shared.state.lock().unwrap();
        loop {
            if state.pos < state.buf.len() {
                let available = state.buf.len() - state.pos;
                let n = available.min(out.len());
                out[..n].copy_from_slice(&state.buf[state.pos..state.pos + n]);
                state.pos += n;
                if state.pos == state.buf.len() {
                    state.buf.clear();
                    state.pos = 0;
                }
                return Ok(n);
            }
            if state.closed {
                return Ok(0);
            }
            let timeout_ms = self.shared.read_timeout_ms.load(Ordering::Relaxed);
            if timeout_ms == 0 {
                state = self.shared.cv.wait(state).unwrap();
            } else {
                let (next, wait) = self
                    .shared
                    .cv
                    .wait_timeout(state, std::time::Duration::from_millis(timeout_ms))
                    .unwrap();
                state = next;
                if wait.timed_out() && state.pos >= state.buf.len() {
                    return Err(io::Error::new(io::ErrorKind::WouldBlock, "pipe read timeout"));
                }
            }
        }
    }
}

impl Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _guard = self.shared.write_lock.lock().unwrap();
        let handle = HANDLE(self.shared.file.as_raw_handle());
        let mut written = 0u32;
        unsafe {
            WriteFile(handle, Some(buf), Some(&mut written), None)
                .map_err(|error| io::Error::new(io::ErrorKind::Other, error))?;
        }
        debug!(bytes = written, "child session pipe write");
        Ok(written as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Owns the manual-reset read event and closes it on every exit path; the
/// reader thread is recreated on each viewer reconnect, so a leaked handle
/// here accumulates for the life of the process.
struct EventHandle(HANDLE);

impl Drop for EventHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// A pending overlapped read keeps `overlapped` (stack) and the read buffer
/// (heap) alive until the I/O manager completes it. Returning with the read
/// still in flight frees both while the kernel can still write into them, so
/// every early exit cancels first and waits for the completion.
fn cancel_pending_read(handle: HANDLE, event: HANDLE, overlapped: &OVERLAPPED) {
    unsafe {
        let _ = CancelIoEx(handle, Some(overlapped as *const OVERLAPPED));
        // CancelIoEx only asks the driver to cancel; the completion (and the
        // final write into OVERLAPPED) is signalled through the event.
        let _ = WaitForSingleObject(event, 5_000);
    }
}

fn reader_loop(shared: Arc<PipeShared>) {
    let event =
        EventHandle(unsafe { CreateEventW(None, true, false, None) }.expect("create pipe read event"));
    let event_raw = event.0;
    let mut overlapped = OVERLAPPED {
        hEvent: event_raw,
        ..Default::default()
    };
    let handle = HANDLE(shared.file.as_raw_handle());
    let mut scratch = vec![0u8; 64 * 1024];

    loop {
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        unsafe {
            let _ = windows::Win32::System::Threading::ResetEvent(event_raw);
        }

        let mut read = 0u32;
        let result = unsafe {
            ReadFile(
                handle,
                Some(&mut scratch),
                Some(&mut read),
                Some(&mut overlapped),
            )
        };

        match result {
            Ok(()) => {
                debug!(bytes = read, "child session ReadFile immediate");
                if read == 0 {
                    shared.mark_closed();
                    break;
                }
                push_bytes(&shared, &scratch[..read as usize]);
                continue;
            }
            Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {
                debug!("child session ReadFile pending");
                loop {
                    let wait = unsafe { WaitForSingleObject(event_raw, 500) };
                    if wait == WAIT_OBJECT_0 {
                        break;
                    }
                    if wait == WAIT_TIMEOUT {
                        if shared.stop.load(Ordering::SeqCst) {
                            cancel_pending_read(handle, event_raw, &overlapped);
                            return;
                        }
                        continue;
                    }
                    debug!(?wait, "child session read wait failed");
                    cancel_pending_read(handle, event_raw, &overlapped);
                    shared.mark_closed();
                    return;
                }
            }
            Err(error)
                if error.code() == ERROR_BROKEN_PIPE.to_hresult()
                    || error.code() == ERROR_HANDLE_EOF.to_hresult() =>
            {
                debug!("child session pipe closed");
                shared.mark_closed();
                break;
            }
            Err(error) => {
                debug!(code = format!("{:08x}", error.code().0), "child session ReadFile error");
                shared.mark_closed();
                break;
            }
        }

        let mut transferred = 0u32;
        let ok = unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, false) };
        if ok.is_err() || transferred == 0 {
            debug!(?ok, transferred, "child session overlapped read done");
            shared.mark_closed();
            break;
        }
        debug!(bytes = transferred, "child session pipe read (overlapped)");
        push_bytes(&shared, &scratch[..transferred as usize]);
    }
}

fn push_bytes(shared: &PipeShared, bytes: &[u8]) {
    if std::env::var_os("CUA_RDP_DUMP").is_some() {
        let prefix_len = bytes.len().min(24);
        let prefix = bytes[..prefix_len]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join("");
        debug!(len = bytes.len(), prefix, "child session raw bytes");
    }
    let mut state = shared.state.lock().unwrap();
    let pos = state.pos;
    if pos > 0 && pos > state.buf.len() / 2 {
        state.buf.drain(..pos);
        state.pos = 0;
    }
    state.buf.extend_from_slice(bytes);
    shared.cv.notify_all();
}

impl Drop for PipeStream {
    fn drop(&mut self) {
        // Do not close the handle here: a cloned writer may still be alive.
        // The owning transport is closed explicitly when the viewer exits.
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.mark_closed();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Windows Credential Manager
// ---------------------------------------------------------------------------

#[repr(C)]
struct CredentialW {
    flags: u32,
    type_: u32,
    target_name: *mut u16,
    comment: *mut u16,
    last_written: FILETIME,
    credential_blob_size: u32,
    credential_blob: *mut u8,
    persist: u32,
    attribute_count: u32,
    attributes: *mut c_void,
    target_alias: *mut u16,
    user_name: *mut u16,
}

#[link(name = "advapi32")]
extern "system" {
    fn CredReadW(
        target_name: *const u16,
        type_: u32,
        flags: u32,
        credential: *mut *mut CredentialW,
    ) -> i32;
    fn CredWriteW(credential: *const CredentialW, flags: u32) -> i32;
    fn CredDeleteW(target_name: *const u16, type_: u32, flags: u32) -> i32;
    fn CredFree(buffer: *const c_void);
}

const CREDENTIAL_TARGET: &str = "cua-child-session";
const CRED_TYPE_GENERIC: u32 = 1;
const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
const ERROR_NOT_FOUND: u32 = 1168;

fn credential_target_wide() -> Vec<u16> {
    let mut target: Vec<u16> = CREDENTIAL_TARGET.encode_utf16().collect();
    target.push(0);
    target
}

#[repr(C)]
struct HeadlessSessionParams {
    size: u32,
    kind: u32,
    logon_timeout_ms: u32,
    cb_auth_identity: u32,
    auth_identity: *mut c_void,
    initial_program: *mut u16,
    parent_session_id: u32,
}

/// Creates the headless/child session that the RDP transport will attach to.
/// `WinStationCreateChildSessionTransport` only creates a pipe; the child
/// session itself must exist, otherwise the server accepts TLS + CredSSP and
/// then drops the connection as soon as the MCS Connect Initial arrives.
pub fn create_headless_child_session(
    credential: Option<&ChildCredential>,
    kind: u32,
    parent_session_id: u32,
) -> Result<i32> {
    use windows::Win32::Security::Authentication::Identity::{
        SspiEncodeStringsAsAuthIdentity, SspiFreeAuthIdentity, SspiLocalFree,
        SspiMarshalAuthIdentity,
    };

    let mut identity: *mut c_void = ptr::null_mut();
    let mut identity_bytes: *mut i8 = ptr::null_mut();
    let mut identity_len = 0u32;
    if let Some(credential) = credential {
        let mut user_wide: Vec<u16> = credential.username.encode_utf16().collect();
        user_wide.push(0);
        let mut domain_wide: Vec<u16> = credential
            .domain
            .as_deref()
            .unwrap_or_default()
            .encode_utf16()
            .collect();
        domain_wide.push(0);
        let mut password_wide: Vec<u16> = credential.password.encode_utf16().collect();
        password_wide.push(0);

        unsafe {
            SspiEncodeStringsAsAuthIdentity(
                PCWSTR::from_raw(user_wide.as_ptr()),
                PCWSTR::from_raw(domain_wide.as_ptr()),
                PCWSTR::from_raw(password_wide.as_ptr()),
                &mut identity,
            )
            .context("SspiEncodeStringsAsAuthIdentity")?;
        }
        if identity.is_null() {
            bail!("SspiEncodeStringsAsAuthIdentity returned a null identity");
        }
        unsafe {
            SspiMarshalAuthIdentity(identity, &mut identity_len, &mut identity_bytes)
                .context("SspiMarshalAuthIdentity")?;
        }
        if identity_bytes.is_null() || identity_len == 0 {
            unsafe {
                SspiFreeAuthIdentity(Some(identity as *const c_void));
            }
            bail!("SspiMarshalAuthIdentity returned an empty buffer");
        }
        if std::env::var_os("CUA_HEADLESS_DUMP").is_some() {
            let header = unsafe { std::slice::from_raw_parts(identity_bytes as *const u8, 48) };
            info!(identity_len, header = ?header, "marshaled auth identity header");
        }
    }

    let library = unsafe { libloading::Library::new("wtsapi32.dll") }
        .context("load wtsapi32.dll for headless session")?;
    let create: libloading::Symbol<
        unsafe extern "system" fn(*const HeadlessSessionParams, *mut i32) -> i32,
    > = unsafe { library.get(b"EXPERIMENTAL_WTSCreateHeadlessSession") }
        .context("resolve EXPERIMENTAL_WTSCreateHeadlessSession")?;

    let params = HeadlessSessionParams {
        size: std::mem::size_of::<HeadlessSessionParams>() as u32,
        kind,
        logon_timeout_ms: if credential.is_some() { 10_000 } else { 0 },
        cb_auth_identity: identity_len,
        auth_identity: identity_bytes.cast(),
        initial_program: ptr::null_mut(),
        parent_session_id,
    };

    let mut session_id = -1i32;
    let ok = unsafe { create(&params, &mut session_id) };
    if !identity_bytes.is_null() {
        unsafe { SspiLocalFree(Some(identity_bytes as *const c_void)) };
    }
    if !identity.is_null() {
        unsafe { SspiFreeAuthIdentity(Some(identity as *const c_void)) };
    }
    if ok == 0 {
        let error = unsafe { windows::Win32::Foundation::GetLastError() };
        bail!("EXPERIMENTAL_WTSCreateHeadlessSession failed: {error:?}");
    }

    info!(session_id, kind, parent_session_id, "headless child session created");
    Ok(session_id)
}

#[derive(Clone, Debug)]
pub struct ChildCredential {
    pub username: String,
    pub password: String,
    pub domain: Option<String>,
}

pub fn load_child_credential() -> Option<ChildCredential> {
    load_saved_child_credential().or_else(fallback_credential)
}

/// Reads only the credential saved by the viewer, without falling back to the
/// current Windows account. The credential dialog uses this to decide whether
/// to show "clear saved credential" and to prefill the account field.
pub fn load_saved_child_credential() -> Option<ChildCredential> {
    let target = credential_target_wide();
    let mut raw: *mut CredentialW = ptr::null_mut();
    let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw) };
    if ok == 0 || raw.is_null() {
        return None;
    }

    let credential = unsafe { &*raw };
    let username = wide_ptr_to_string(credential.user_name).unwrap_or_default();
    let password = if credential.credential_blob.is_null()
        || credential.credential_blob_size == 0
    {
        String::new()
    } else {
        let bytes = unsafe {
            std::slice::from_raw_parts(
                credential.credential_blob,
                credential.credential_blob_size as usize,
            )
        };
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .take_while(|&unit| unit != 0)
            .collect();
        String::from_utf16_lossy(&units)
    };

    unsafe { CredFree(raw as *const c_void) };

    if username.is_empty() || password.is_empty() {
        return None;
    }

    let (domain, username) = match username.split_once('\\') {
        Some((domain, user)) if !domain.is_empty() => {
            (Some(domain.to_owned()), user.to_owned())
        }
        _ => (None, username),
    };

    Some(ChildCredential {
        username,
        password,
        domain,
    })
}

fn fallback_credential() -> Option<ChildCredential> {
    let username = std::env::var("USERNAME").ok()?;
    if username.is_empty() {
        return None;
    }
    Some(ChildCredential {
        username,
        password: String::new(),
        domain: std::env::var("USERDOMAIN").ok().filter(|d| !d.is_empty()),
    })
}

/// Saves the automatic-logon secret in Windows Credential Manager, encrypted
/// for the current Windows user. The password never goes through argv, pipes or
/// logs, matching the old .NET CredentialStore.
pub fn save_child_credential(username: &str, password: &str) -> Result<()> {
    let username = username.trim();
    if username.is_empty() || password.is_empty() {
        bail!("account and password must not be empty");
    }

    let target = credential_target_wide();
    let comment: Vec<u16> = "cua child session automatic logon"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let user: Vec<u16> = username.encode_utf16().chain(std::iter::once(0)).collect();
    let mut secret: Vec<u16> = password.encode_utf16().collect();
    let blob_size = secret.len() * std::mem::size_of::<u16>();

    let credential = CredentialW {
        flags: 0,
        type_: CRED_TYPE_GENERIC,
        target_name: target.as_ptr() as *mut u16,
        comment: comment.as_ptr() as *mut u16,
        last_written: FILETIME::default(),
        credential_blob_size: blob_size as u32,
        credential_blob: secret.as_mut_ptr() as *mut u8,
        persist: CRED_PERSIST_LOCAL_MACHINE,
        attribute_count: 0,
        attributes: ptr::null_mut(),
        target_alias: ptr::null_mut(),
        user_name: user.as_ptr() as *mut u16,
    };

    let ok = unsafe { CredWriteW(&credential, 0) };
    for unit in secret.iter_mut() {
        *unit = 0;
    }
    if ok == 0 {
        let error = unsafe { windows::Win32::Foundation::GetLastError() };
        bail!("CredWrite failed: {error:?}");
    }
    Ok(())
}

pub fn delete_child_credential() -> Result<()> {
    let target = credential_target_wide();
    let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
    if ok == 0 {
        let error = unsafe { windows::Win32::Foundation::GetLastError() };
        if error.0 != ERROR_NOT_FOUND {
            bail!("CredDelete failed: {error:?}");
        }
    }
    Ok(())
}

fn wide_ptr_to_string(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len)))
    }
}
