//! Launch the child-session agent into an existing WTS child session.
//!
//! Windows exposes no unprivileged process-launch API for a child session.
//! The supported path is Task Scheduler's `TASK_RUN_USE_SESSION` flag, which
//! is what the original host used (`TaskLauncher.cs`). This module builds the
//! temporary task through the Task Scheduler COM service and removes it again
//! after the running instance has been created.

use std::ffi::c_void;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use winsafe::prelude::*;
use winsafe::vt::IRegisteredTaskVT;

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn task_xml(user: &str, exe: &Path, data_dir: &Path) -> String {
    let user = xml_escape(user);
    let exe_path = exe.to_string_lossy().to_string();
    let exe = xml_escape(&exe_path);
    let args = xml_escape(&format!(
        "__agent --data-dir \"{}\"",
        data_dir.to_string_lossy()
    ));
    let work = xml_escape(
        Path::new(&exe_path)
            .parent()
            .map(|path| path.to_string_lossy().to_string())
            .unwrap_or_default()
            .as_str(),
    );
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>cua</Author>
    <Description>cua child-session agent</Description>
  </RegistrationInfo>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>true</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>{args}</Arguments>
      <WorkingDirectory>{work}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>"#
    )
}

fn agent_pipe_name(session_id: u32) -> String {
    format!(r"\\.\pipe\cua-child-agent-{session_id}")
}

fn agent_alive(session_id: u32) -> bool {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(agent_pipe_name(session_id))
        .is_ok()
}

/// Start `cua-agent.exe __agent` inside `session_id` and return the pipe name.
/// Reuses a live agent without launching a duplicate.
pub fn ensure_agent(session_id: u32, data_dir: &Path) -> Result<String> {
    let pipe = agent_pipe_name(session_id);
    if agent_alive(session_id) {
        return Ok(pipe);
    }

    let exe = std::env::current_exe()
        .context("current_exe")?
        .with_file_name("cua-agent.exe");
    if !exe.is_file() {
        bail!("cua-agent.exe not found next to the viewer: {}", exe.display());
    }

    let user = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
        (Ok(domain), Ok(name)) if !domain.is_empty() && !name.is_empty() => format!("{domain}\\{name}"),
        (_, Ok(name)) if !name.is_empty() => name,
        _ => bail!("cannot resolve the current Windows account"),
    };

    // STA keeps the Task Scheduler proxy on this thread; keep the guard alive
    // until the task has been registered and started.
    let _com = winsafe::CoInitializeEx(
        winsafe::co::COINIT::APARTMENTTHREADED | winsafe::co::COINIT::DISABLE_OLE1DDE,
    )
    .map_err(|error| anyhow!("CoInitializeEx: {error}"))?;
    let service = winsafe::CoCreateInstance::<winsafe::ITaskService>(
        &winsafe::co::CLSID::TaskScheduler,
        None,
        winsafe::co::CLSCTX::INPROC_SERVER,
    )
    .map_err(|error| anyhow!("TaskScheduler CoCreateInstance: {error}"))?;
    service
        .Connect(None, None, None, None)
        .map_err(|error| anyhow!("TaskScheduler.Connect: {error}"))?;
    let root = service
        .GetFolder("\\")
        .map_err(|error| anyhow!("TaskScheduler.GetFolder: {error}"))?;
    let xml = task_xml(&user, &exe, data_dir);

    // The child session can be published before its desktop is ready, and
    // Task Scheduler then accepts RunEx but the action exits immediately.
    // Mirror the original host: keep retrying briefly instead of failing the
    // seat on the first launch.
    for attempt in 1..=6 {
        if agent_alive(session_id) {
            return Ok(pipe);
        }
        let definition = service
            .NewTask()
            .map_err(|error| anyhow!("TaskScheduler.NewTask: {error}"))?;
        definition
            .put_XmlText(&xml)
            .map_err(|error| anyhow!("TaskDefinition.put_XmlText: {error}"))?;

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let name = format!("cua-child-agent-{}-{stamp}-{attempt}", std::process::id());
        let task = root
            .RegisterTaskDefinition(
                Some(&name),
                &definition,
                winsafe::co::TASK_CREATION::CREATE,
                Some(&user),
                None,
                winsafe::co::TASK_LOGON::INTERACTIVE_TOKEN,
                None,
            )
            .map_err(|error| anyhow!("TaskFolder.RegisterTaskDefinition: {error}"))?;

        // winsafe exposes the RunEx vtable slot but not a typed wrapper.
        let run_ex = unsafe {
            let vtable = *(task.ptr() as *mut *const IRegisteredTaskVT);
            (*vtable).RunEx
        };
        let hr = unsafe {
            run_ex(
                task.ptr(),
                winsafe::VARIANT::default(),
                4, // TASK_RUN_USE_SESSION
                session_id as i32,
                std::ptr::null(),
                std::ptr::null_mut::<*mut c_void>(),
            )
        };
        let _ = root.DeleteTask(&name);
        // winsafe's raw slot returns HRESULT as u32: failure is the sign bit.
        if hr & 0x8000_0000 != 0 {
            tracing::warn!(session_id, attempt, hr = format!("0x{:08X}", hr as u32), "RunEx failed");
            std::thread::sleep(std::time::Duration::from_secs(1));
            continue;
        }

        // Give the agent a moment to create its message pipe. A fresh
        // cua-agent.exe takes several seconds to load its 100 MB image.
        for _ in 0..100 {
            if agent_alive(session_id) {
                return Ok(pipe);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if attempt < 6 {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    bail!("child agent did not create {pipe} after 6 launch attempts")
}
