#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod appfocus;
mod childagent;
mod childsession;
mod desktop;
mod credential_dialog;
mod hostpipe;
mod cursorpipe;
mod power;
mod quarantine;
mod rdp;
mod ui;
mod vnc;
mod wgc;

fn main() -> anyhow::Result<()> {
    // The viewer is per-monitor DPI aware; this must happen before Args::parse
    // reads the panel resolution and system DPI, otherwise a 150% console
    // reports the virtualized 1707x960 desktop instead of 2560x1440.
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let args = ui::Args::parse()?;
    ui::run(args)
}
