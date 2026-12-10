// Embeds assets/app.ico as icon resource #1 into both binaries. gpui's Windows
// platform loads resource #1 via LoadImageW for the window class, which gives
// the settings window its title-bar and taskbar icon for free. rc.exe lives in
// the portable Windows SDK on this machine (same reason gpui needs
// GPUI_FXC_PATH), so it is located explicitly instead of via the registry.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico = manifest.join("assets").join("app.ico");
    if !ico.is_file() {
        println!("cargo:warning=assets/app.ico missing; skipping icon resource");
        return;
    }
    println!("cargo:rerun-if-changed={}", ico.display());

    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    // rc.exe resolves quoted icon paths relative to the .rc file, so stage the
    // ico next to it in OUT_DIR
    let staged = out.join("app.ico");
    fs::copy(&ico, &staged).unwrap();
    let rc_file = out.join("app.rc");
    fs::write(&rc_file, "1 ICON \"app.ico\"\r\n").unwrap();
    let res_file = out.join("app.res");

    let Some(rc) = find_rc() else {
        // Same posture as crates/rdp-viewer/build.rs: a missing resource
        // compiler costs the icon, not the build. Hard-coding one machine's SDK
        // path used to panic every other clone and the Windows CI runner.
        println!(
            "cargo:warning=rc.exe not found; skipping icon resource (set CUA_RC_PATH to the Windows SDK x64 rc.exe)"
        );
        return;
    };
    let status = Command::new(rc)
        .args(["/nologo", "/fo"])
        .arg(&res_file)
        .arg(&rc_file)
        .status()
        .expect("failed to run rc.exe");
    if !status.success() {
        panic!("rc.exe failed to compile the icon resource");
    }
    println!("cargo:rustc-link-arg-bins={}", res_file.display());
}

/// SDK root from `HKLM\SOFTWARE\Microsoft\Windows Kits\Installed Roots`.
/// `reg.exe` keeps this dependency-free; a missing key just falls through to
/// the other probes. This is also the only probe that finds an SDK installed on
/// a drive other than the system one without guessing drive letters.
fn kits_root_from_registry() -> Option<PathBuf> {
    for key in [
        r"HKLM\SOFTWARE\Microsoft\Windows Kits\Installed Roots",
        r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows Kits\Installed Roots",
    ] {
        let Ok(output) = Command::new("reg")
            .args(["query", key, "/v", "KitsRoot10"])
            .output()
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            if let Some(index) = line.find("REG_SZ") {
                let root = PathBuf::from(line[index + "REG_SZ".len()..].trim());
                if root.is_dir() {
                    return Some(root);
                }
            }
        }
    }
    None
}

/// Locate the SDK's resource compiler without assuming any machine's layout:
/// `CUA_RC_PATH` wins, then the installed SDK (registry, `WindowsSdkDir`, the
/// Program Files roots), then whatever `rc.exe` PATH resolves to.
fn find_rc() -> Option<PathBuf> {
    if let Some(set) = env::var_os("CUA_RC_PATH").map(PathBuf::from) {
        if set.is_file() {
            return Some(set);
        }
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(kits) = kits_root_from_registry() {
        roots.push(kits.join("bin"));
    }
    if let Some(kits) = env::var_os("WindowsSdkDir").map(PathBuf::from) {
        roots.push(kits.join("bin"));
    }
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(dir) = env::var_os(var) {
            roots.push(PathBuf::from(dir).join("Windows Kits").join("10").join("bin"));
        }
    }
    // Newest SDK version that ships an x64 rc.exe wins.
    let mut found: Vec<(Vec<u64>, PathBuf)> = Vec::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(&root) else { continue };
        for entry in entries.flatten() {
            let candidate = entry.path().join("x64").join("rc.exe");
            if !candidate.is_file() {
                continue;
            }
            let version = entry
                .file_name()
                .to_string_lossy()
                .split('.')
                .map(|part| part.parse::<u64>().unwrap_or(0))
                .collect::<Vec<_>>();
            found.push((version, candidate));
        }
    }
    found.sort();
    if let Some((_, best)) = found.pop() {
        return Some(best);
    }
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join("rc.exe"))
        .find(|p| p.is_file())
}
