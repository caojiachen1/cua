// exec_worker.rs — warm executor worker shared by the MCP server and the
// resident CLI host.
//
// `cua-core __exec-worker` is the same binary as a one-shot `cua-core`
// command, started once and kept alive. It reads one JSON request per line
// from stdin:
//
//   {"id": 1, "argv": ["state", "--window", "App", "--brief"],
//    "cwd": "D:\\work", "env": {"CUA_BRIEF": "1"}, "stdin": "..."}
//
// runs the argv through the same `run_cli_argv` path a daemon command uses
// (stdout/stderr captured to temp files, exit code returned) and writes one
// JSON line back:
//
//   {"ok": true, "id": 1, "exit": 0, "stdout": "...", "stderr": "..."}
//
// The protocol channel uses duplicated handles that belong only to the
// worker, so redirecting the process's standard handles per command cannot
// corrupt it and children spawned by a command never inherit it. A crash or
// a kill costs this one worker; the owner (the MCP worker pool, the resident
// host) starts another on demand.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6;
const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;
const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;
const DUPLICATE_SAME_ACCESS: u32 = 0x0000_0002;
const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;

#[link(name = "kernel32")]
extern "system" {
    fn GetStdHandle(nstdhandle: u32) -> isize;
    fn SetStdHandle(nstdhandle: u32, hhandle: isize) -> i32;
    fn DuplicateHandle(
        hsourceprocesshandle: isize,
        hsourcehandle: isize,
        htargetprocesshandle: isize,
        lptargethandle: *mut isize,
        dwdesiredaccess: u32,
        binherithandle: i32,
        dwoptions: u32,
    ) -> i32;
    fn GetCurrentProcess() -> isize;
    fn SetHandleInformation(hobject: isize, dwmask: u32, dwflags: u32) -> i32;
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Run one CLI argv in-process with stdout/stderr (and stdin) captured to
/// temp files. Shared by the resident CLI host (`cua daemon`) and the warm
/// `__exec-worker`; both reuse a process across commands, so the entry point
/// must behave exactly like `main()` minus `process::exit`.
pub(crate) fn run_captured(
    argv: &[String],
    cwd: Option<&str>,
    env: &HashMap<String, String>,
    stdin_text: Option<&str>,
) -> Result<Value> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stamp = now_nanos();
    let prefix = std::env::temp_dir().join(format!(
        "cua-exec-{}-{stamp}-{seq}",
        std::process::id()
    ));
    let out_path = prefix.with_extension("out");
    let err_path = prefix.with_extension("err");
    let in_path = prefix.with_extension("in");
    let out_file = File::create(&out_path)?;
    let err_file = File::create(&err_path)?;
    // A worker's own stdin is its request pipe: a command must never read
    // requests meant for the worker, so give it the piped text or NUL.
    let in_file: File = match stdin_text {
        Some(text) => {
            std::fs::write(&in_path, text)?;
            File::open(&in_path)?
        }
        None => File::open("NUL")?,
    };

    let old_cwd = std::env::current_dir().ok();
    if let Some(cwd) = cwd {
        std::env::set_current_dir(Path::new(cwd))
            .with_context(|| format!("set current directory to {cwd}"))?;
    }
    let old_env = apply_env(env);
    let (old_in, old_out, old_err) = set_std_handles(&in_file, &out_file, &err_file);

    let code = match std::thread::Builder::new()
        .name("cua-exec-dispatch".into())
        .stack_size(16 * 1024 * 1024)
        .spawn({
            let argv = argv.to_vec();
            move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::run_cli_argv(&argv)
                }))
            }
        }) {
        Ok(worker) => match worker.join() {
            Ok(Ok(code)) => code,
            Ok(Err(_)) | Err(_) => {
                eprintln!("cua exec worker: command panicked");
                101
            }
        },
        Err(e) => {
            eprintln!("cua exec worker: command worker failed to start: {e}");
            101
        }
    };

    restore_std_handles(old_in, old_out, old_err);
    drop(in_file);
    drop(out_file);
    drop(err_file);
    restore_env(&old_env);
    if let Some(old) = old_cwd {
        let _ = std::env::set_current_dir(old);
    }

    let stdout = std::fs::read(&out_path)
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_else(|e| format!("exec worker could not read captured stdout: {e}"));
    let stderr = std::fs::read(&err_path)
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_else(|e| format!("exec worker could not read captured stderr: {e}"));
    let _ = std::fs::remove_file(&out_path);
    let _ = std::fs::remove_file(&err_path);
    if stdin_text.is_some() {
        let _ = std::fs::remove_file(&in_path);
    }

    Ok(json!({
        "ok": true,
        "exit": code,
        "stdout": stdout,
        "stderr": stderr,
    }))
}

fn apply_env(snapshot: &HashMap<String, String>) -> Vec<(String, Option<String>)> {
    let old: Vec<(String, Option<String>)> = std::env::vars()
        .filter(|(key, _)| key.starts_with("CUA_"))
        .map(|(key, value)| (key, Some(value)))
        .collect();
    for (key, _) in &old {
        std::env::remove_var(key);
    }
    for (key, value) in snapshot {
        std::env::set_var(key, value);
    }
    std::env::set_var("CUA_CLI_HOST_ACTIVE", "1");
    old
}

fn restore_env(old: &[(String, Option<String>)]) {
    let before: std::collections::HashSet<&str> = old.iter().map(|(k, _)| k.as_str()).collect();
    let added: Vec<String> = std::env::vars()
        .map(|(key, _)| key)
        .filter(|key| key.starts_with("CUA_") && !before.contains(key.as_str()))
        .collect();
    for key in added {
        std::env::remove_var(key);
    }
    for (key, value) in old {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
}

fn set_std_handles(input: &File, out: &File, err: &File) -> (isize, isize, isize) {
    unsafe {
        let old_in = GetStdHandle(STD_INPUT_HANDLE);
        let old_out = GetStdHandle(STD_OUTPUT_HANDLE);
        let old_err = GetStdHandle(STD_ERROR_HANDLE);
        SetStdHandle(STD_INPUT_HANDLE, input.as_raw_handle() as isize);
        SetStdHandle(STD_OUTPUT_HANDLE, out.as_raw_handle() as isize);
        SetStdHandle(STD_ERROR_HANDLE, err.as_raw_handle() as isize);
        (old_in, old_out, old_err)
    }
}

fn restore_std_handles(old_in: isize, old_out: isize, old_err: isize) {
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    unsafe {
        SetStdHandle(STD_INPUT_HANDLE, old_in);
        SetStdHandle(STD_OUTPUT_HANDLE, old_out);
        SetStdHandle(STD_ERROR_HANDLE, old_err);
    }
}

// ---------------- worker process ----------------

fn duplicate(raw: isize) -> Result<File> {
    let mut dup: isize = 0;
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            raw,
            GetCurrentProcess(),
            &mut dup,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        bail!("DuplicateHandle: {}", std::io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(dup as std::os::windows::io::RawHandle) })
}

fn protocol_handles() -> Result<(File, File)> {
    unsafe {
        let raw_in = GetStdHandle(STD_INPUT_HANDLE);
        let raw_out = GetStdHandle(STD_OUTPUT_HANDLE);
        let stdin = duplicate(raw_in).context("duplicate worker stdin")?;
        let stdout = duplicate(raw_out).context("duplicate worker stdout")?;
        // Commands spawn children with inherited handles in places; the
        // request/response pipe must not travel with them.
        let _ = SetHandleInformation(raw_in, HANDLE_FLAG_INHERIT, 0);
        let _ = SetHandleInformation(raw_out, HANDLE_FLAG_INHERIT, 0);
        Ok((stdin, stdout))
    }
}

fn write_reply(writer: &mut File, value: &Value) -> std::io::Result<()> {
    let mut line = serde_json::to_string(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    line.push('\n');
    writer.write_all(line.as_bytes())?;
    writer.flush()
}

/// Entry point of `cua-core __exec-worker`: serve JSON-line requests on
/// stdin until the owner closes the pipe. Returns the process exit code.
pub fn serve_stdio() -> i32 {
    // Same per-process defaults a one-shot core gets in main(); a worker runs
    // commands through the resident-host path, so it needs them too.
    crate::win::dpi_aware();
    crate::win::set_handle_resolver(crate::host::resolve_handle_hwnd);
    if std::env::var_os("CUA_DET_BACKEND").is_none() {
        if let Some(v) = crate::util::load_config_json()
            .get("det_backend")
            .and_then(|x| x.as_str())
        {
            let v = v.trim().to_ascii_lowercase();
            if matches!(v.as_str(), "cuda" | "wgpu" | "cpu" | "flex") {
                std::env::set_var("CUA_DET_BACKEND", &v);
            }
        }
    }

    let (in_file, out_file) = match protocol_handles() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("cua exec worker: {e:#}");
            return 1;
        }
    };
    let mut reader = BufReader::new(in_file);
    let mut writer = out_file;

    // Stray prints (a library, a panic hook) must never land on the protocol
    // pipe. Per-command redirection happens inside run_captured.
    let null = match OpenOptions::new().read(true).write(true).open("NUL") {
        Ok(f) => f,
        Err(e) => {
            eprintln!("cua exec worker: open NUL: {e}");
            return 1;
        }
    };
    unsafe {
        SetStdHandle(STD_INPUT_HANDLE, null.as_raw_handle() as isize);
        SetStdHandle(STD_OUTPUT_HANDLE, null.as_raw_handle() as isize);
        SetStdHandle(STD_ERROR_HANDLE, null.as_raw_handle() as isize);
    }

    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break, // owner closed the request pipe
            Ok(_) => {}
            Err(e) => {
                eprintln!("cua exec worker: read request: {e}");
                break;
            }
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                let _ = write_reply(
                    &mut writer,
                    &json!({"ok": false, "error": format!("bad JSON request: {e}")}),
                );
                continue;
            }
        };
        if req.get("op").and_then(Value::as_str) == Some("ping") {
            let _ = write_reply(
                &mut writer,
                &json!({"ok": true, "pong": true, "pid": std::process::id()}),
            );
            continue;
        }
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let argv: Vec<String> = match req.get("argv").and_then(Value::as_array) {
            Some(a) if !a.is_empty() => a
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
            _ => {
                let _ = write_reply(
                    &mut writer,
                    &json!({"ok": false, "id": id, "error": "empty argv"}),
                );
                continue;
            }
        };
        let cwd = req.get("cwd").and_then(Value::as_str);
        let env: HashMap<String, String> = req
            .get("env")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let stdin_text = req.get("stdin").and_then(Value::as_str);
        let mut reply = match run_captured(&argv, cwd, &env, stdin_text) {
            Ok(v) => v,
            Err(e) => json!({"ok": false, "exit": 1, "stdout": "", "stderr": format!("{e:#}")}),
        };
        if let Some(obj) = reply.as_object_mut() {
            if !id.is_null() {
                obj.insert("id".into(), id);
            }
        }
        if write_reply(&mut writer, &reply).is_err() {
            break;
        }
    }
    drop(null);
    0
}

// ---------------- warm worker pool ----------------

/// One live `__exec-worker` process. It serves exactly one request at a time;
/// `stdout` is taken out during a call so a waiter thread can read the reply.
pub(crate) struct PooledWorker {
    pub(crate) child: Child,
    pub(crate) stdin: ChildStdin,
    pub(crate) stdout: Option<BufReader<ChildStdout>>,
}

struct PoolState {
    idle: Vec<PooledWorker>,
    live: usize,
}

/// A small pool of warm executor workers. Both the MCP server and the resident
/// CLI host keep one: process startup, UIA/COM init and module loading are
/// paid once per worker instead of once per command, concurrent commands are
/// served by separate workers, and a worker that times out or dies is simply
/// discarded and replaced on demand.
pub(crate) struct WorkerPool {
    state: Mutex<PoolState>,
    ready: Condvar,
    max: usize,
    extra_env: Vec<(String, String)>,
}

pub(crate) enum CheckoutError {
    Cancelled,
    TimedOut,
    Failed(String),
}

/// Result of one request on a worker. Only `Reply` leaves the worker reusable;
/// every other outcome leaves its reply pipe in an unknown state, so the
/// caller must kill the worker and discard it instead of releasing it.
pub(crate) enum CallOutcome {
    Reply(Value),
    TimedOut,
    Cancelled,
    Lost(String),
}

impl WorkerPool {
    pub(crate) fn new(max: usize, extra_env: Vec<(String, String)>) -> Self {
        WorkerPool {
            state: Mutex::new(PoolState {
                idle: Vec::new(),
                live: 0,
            }),
            ready: Condvar::new(),
            max: max.max(1),
            extra_env,
        }
    }

    fn spawn_worker(&self) -> Result<PooledWorker, String> {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let mut cmd = Command::new(exe);
        cmd.arg("__exec-worker");
        for (key, value) in &self.extra_env {
            cmd.env(key, value);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("spawn warm worker: {e}"))?;
        // Long-lived owners (MCP server, resident host) adopt themselves into a
        // kill-on-close job; adopting again here is the same guarantee the
        // one-shot child had: a dead owner must not leave work running.
        let _ = crate::job::adopt(&child);
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "warm worker: no stdin pipe".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "warm worker: no stdout pipe".to_string())?;
        Ok(PooledWorker {
            child,
            stdin,
            stdout: Some(BufReader::new(stdout)),
        })
    }

    /// Check out an idle worker, or start one when the pool is below its cap.
    /// With a deadline and/or cancel flag, a full pool waits in short slices
    /// so the caller's timeout and cancellation still bound the wait.
    pub(crate) fn checkout(
        &self,
        deadline: Option<Instant>,
        cancel: Option<&AtomicBool>,
    ) -> Result<PooledWorker, CheckoutError> {
        let mut st = self.state.lock().unwrap();
        loop {
            if let Some(worker) = st.idle.pop() {
                return Ok(worker);
            }
            if st.live < self.max {
                st.live += 1;
                drop(st);
                return match self.spawn_worker() {
                    Ok(worker) => Ok(worker),
                    Err(e) => {
                        let mut st = self.state.lock().unwrap();
                        st.live = st.live.saturating_sub(1);
                        self.ready.notify_one();
                        Err(CheckoutError::Failed(e))
                    }
                };
            }
            if let Some(c) = cancel {
                if c.load(Ordering::SeqCst) {
                    return Err(CheckoutError::Cancelled);
                }
            }
            if let Some(d) = deadline {
                let now = Instant::now();
                if now >= d {
                    return Err(CheckoutError::TimedOut);
                }
                let (guard, _) = self
                    .ready
                    .wait_timeout(st, (d - now).min(Duration::from_millis(20)))
                    .unwrap();
                st = guard;
            } else {
                // No deadline: block until a worker comes back.
                st = self.ready.wait(st).unwrap();
            }
        }
    }

    pub(crate) fn release(&self, worker: PooledWorker) {
        let mut st = self.state.lock().unwrap();
        st.idle.push(worker);
        self.ready.notify_one();
    }

    /// The worker is gone (killed after a timeout, or its pipe broke).
    pub(crate) fn discard(&self) {
        let mut st = self.state.lock().unwrap();
        st.live = st.live.saturating_sub(1);
        self.ready.notify_one();
    }

    /// Start warm workers in the background. Used at MCP `initialize` and at
    /// resident-host startup so the first real call does not pay process
    /// startup while the user/host is still composing it.
    pub(crate) fn prewarm(self: &Arc<Self>, count: usize) {
        let pool = Arc::clone(self);
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(15);
            for _ in 0..count {
                if let Ok(worker) = pool.checkout(Some(deadline), None) {
                    pool.release(worker);
                }
            }
        });
    }
}

/// Send one command request to a checked-out worker and wait for its reply.
/// `deadline`/`cancel` (when set) bound the wait; on timeout/cancel the worker
/// is left for the caller to kill.
pub(crate) fn call_worker(
    worker: &mut PooledWorker,
    argv: &[String],
    cwd: Option<&str>,
    env: &HashMap<String, String>,
    stdin_text: Option<&str>,
    deadline: Option<Instant>,
    cancel: Option<&AtomicBool>,
) -> CallOutcome {
    let mut payload = match serde_json::to_string(&json!({
        "argv": argv,
        "cwd": cwd,
        "env": env,
        "stdin": stdin_text,
    })) {
        Ok(s) => s,
        Err(e) => return CallOutcome::Lost(format!("encode request: {e}")),
    };
    payload.push('\n');
    if let Err(e) = worker
        .stdin
        .write_all(payload.as_bytes())
        .and_then(|_| worker.stdin.flush())
    {
        // The request never reached the worker, so nothing ran.
        return CallOutcome::Lost(format!("write request: {e}"));
    }
    let Some(stdout) = worker.stdout.take() else {
        return CallOutcome::Lost("worker stdout pipe missing".into());
    };
    let (tx, rx) = std::sync::mpsc::channel::<(std::io::Result<usize>, String)>();
    let reader = std::thread::spawn(move || {
        let mut stdout = stdout;
        let mut reply = String::new();
        let res = stdout.read_line(&mut reply);
        let _ = tx.send((res, reply));
        stdout
    });

    let mut got: Option<(std::io::Result<usize>, String)> = None;
    let mut aborted: Option<CallOutcome> = None;
    if deadline.is_none() && cancel.is_none() {
        got = rx.recv().ok();
    } else {
        loop {
            if let Some(c) = cancel {
                if c.load(Ordering::SeqCst) {
                    aborted = Some(CallOutcome::Cancelled);
                    break;
                }
            }
            let wait = match deadline {
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        aborted = Some(CallOutcome::TimedOut);
                        break;
                    }
                    (d - now).min(Duration::from_millis(20))
                }
                None => Duration::from_millis(20),
            };
            match rx.recv_timeout(wait) {
                Ok(v) => {
                    got = Some(v);
                    break;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }
    if let Some(outcome) = aborted {
        // Leave the reader thread to unblock once the caller kills the worker.
        return outcome;
    }
    match reader.join() {
        Ok(stdout) => worker.stdout = Some(stdout),
        Err(_) => return CallOutcome::Lost("reader thread panicked".into()),
    }
    match got {
        Some((Ok(n), reply)) if n > 0 => match serde_json::from_str::<Value>(reply.trim()) {
            Ok(v) => CallOutcome::Reply(v),
            Err(e) => CallOutcome::Lost(format!("unparseable reply: {e}")),
        },
        Some((Ok(_), _)) => CallOutcome::Lost("the worker closed its pipe".into()),
        Some((Err(e), _)) => CallOutcome::Lost(format!("read reply: {e}")),
        None => CallOutcome::Lost("no reply".into()),
    }
}

/// Kill a worker that can no longer be trusted (timeout, cancel, lost pipe).
/// `kill_tree` also takes down grandchildren (a batch step is one).
pub(crate) fn kill_worker(worker: &mut PooledWorker, kill_tree: bool) {
    if kill_tree {
        crate::process::terminate_tree(worker.child.id());
    }
    let _ = worker.child.kill();
    let _ = worker.child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_snapshot_round_trips_cua_vars() {
        let mut snap = HashMap::new();
        snap.insert("CUA_TEST_KEY".to_string(), "1".to_string());
        let old = apply_env(&snap);
        assert_eq!(std::env::var("CUA_TEST_KEY").ok().as_deref(), Some("1"));
        assert_eq!(std::env::var("CUA_CLI_HOST_ACTIVE").ok().as_deref(), Some("1"));
        restore_env(&old);
        assert!(std::env::var("CUA_TEST_KEY").is_err());
    }
}