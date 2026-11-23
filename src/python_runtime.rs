// python_runtime.rs — the one place that decides which Python a cell runs.
//
// The CLI and the settings window compile this module separately so both agree
// on the config keys and on what "bundled", "PATH" and "custom" mean.

use std::path::{Path, PathBuf};

pub const MODE_KEY: &str = "python_mode";
pub const PATH_KEY: &str = "python_path";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PythonMode {
    /// The embeddable Python shipped next to cua.exe.
    Bundled,
    /// The first python.exe on PATH.
    Path,
    /// A directory chosen in settings (it must contain python.exe).
    Custom,
}

impl PythonMode {
    pub fn as_str(self) -> &'static str {
        match self {
            PythonMode::Bundled => "bundled",
            PythonMode::Path => "path",
            PythonMode::Custom => "custom",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "path" => PythonMode::Path,
            "custom" | "folder" | "directory" => PythonMode::Custom,
            _ => PythonMode::Bundled,
        }
    }
}

/// Accept either python.exe or a directory containing it. A directory picker
/// is what the settings window offers, but `--python` may be a full path.
pub fn normalize(p: &Path) -> Option<PathBuf> {
    if p.is_file() {
        return Some(p.to_path_buf());
    }
    if p.is_dir() {
        for name in ["python.exe", "python3.exe"] {
            let candidate = p.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn find_on_path() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for name in ["python.exe", "python3.exe"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn bundled(exe_dir: &Path, source_dir: Option<&Path>) -> Option<PathBuf> {
    let mut candidates = vec![exe_dir.join("python").join("python.exe")];
    if let Some(src) = source_dir {
        candidates.push(src.join("python.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Resolve the configured choice. `Bundled` falls back to PATH when the
/// shipped runtime is missing (source checkouts and stripped installs), while
/// an explicit `Path` or `Custom` choice never silently falls through.
pub fn resolve(
    mode: PythonMode,
    custom: &str,
    exe_dir: &Path,
    source_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    match mode {
        PythonMode::Bundled => bundled(exe_dir, source_dir)
            .or_else(find_on_path)
            .ok_or_else(|| "bundled Python not found and no python.exe on PATH".to_string()),
        PythonMode::Path => {
            find_on_path().ok_or_else(|| "no python.exe found on PATH".to_string())
        }
        PythonMode::Custom => {
            let raw = custom.trim();
            if raw.is_empty() {
                return Err("no Python directory selected".to_string());
            }
            normalize(Path::new(raw))
                .ok_or_else(|| format!("no python.exe in {raw}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_choice_finds_python_exe() {
        let dir = std::env::temp_dir().join(format!("cua-python-runtime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("python.exe"), b"").unwrap();
        assert_eq!(normalize(&dir), Some(dir.join("python.exe")));
        assert_eq!(normalize(&dir.join("python.exe")), Some(dir.join("python.exe")));
        assert_eq!(normalize(&dir.join("missing")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
