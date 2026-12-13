// job.rs — children die with the process that needed them.
//
// cua spawns short-lived helpers (the WGC capture child, MCP tool processes).
// A helper that outlives its parent keeps a pipe, a GPU device or a desktop
// claim with nobody to serve, and the next command sees a busy or wedged
// machine. Assigning those children to a kill-on-close job makes the kernel
// enforce the lifetime instead of hoping every error path remembers to kill.
//
// The resident daemon is deliberately not adopted: it is started with
// CREATE_BREAKAWAY_FROM_JOB and is supposed to outlive its launcher.
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::GetCurrentProcess;

fn job_handle() -> Option<HANDLE> {
    // Stored as an isize: HANDLE is a raw pointer and not Sync, but the handle
    // value is stable for the life of the process and the job is created once.
    static HANDLE_BITS: std::sync::OnceLock<isize> = std::sync::OnceLock::new();
    let bits = *HANDLE_BITS.get_or_init(|| unsafe {
        let Ok(job) = CreateJobObjectW(None, windows::core::PCWSTR::null()) else {
            return 0;
        };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok.is_err() {
            let _ = CloseHandle(job);
            return 0;
        }
        job.0 as isize
    });
    (bits != 0).then_some(HANDLE(bits as *mut core::ffi::c_void))
}

/// Put `child` in the kill-on-close job. Best effort: a failed assignment (the
/// process already belongs to a non-nestable job) must not fail the action.
pub fn adopt(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;
    let Some(job) = job_handle() else {
        return;
    };
    let process = HANDLE(child.as_raw_handle() as *mut core::ffi::c_void);
    unsafe {
        let _ = AssignProcessToJobObject(job, process);
    }
}

/// Adopt the current process as well, so a launcher that is itself killed takes
/// its in-process helpers down. Used by the resident host at startup.
pub fn adopt_self() {
    let Some(job) = job_handle() else {
        return;
    };
    unsafe {
        let _ = AssignProcessToJobObject(job, GetCurrentProcess());
    }
}
