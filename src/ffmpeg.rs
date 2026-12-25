//! Locating the `ffmpeg` executable.
//!
//! Search order:
//! 1. `CLIP_FORGE_FFMPEG` environment variable (explicit override).
//! 2. Next to the running executable.
//! 3. Platform bundle locations (macOS `.app/Contents/Resources`, Linux `../lib/clip-forge`, `bin/`).
//! 4. Every directory on `PATH`.

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Result, bail};

#[cfg(windows)]
const FFMPEG_NAME: &str = "ffmpeg.exe";
#[cfg(not(windows))]
const FFMPEG_NAME: &str = "ffmpeg";

/// Environment variable that, when set, points directly at an `ffmpeg` binary.
pub const OVERRIDE_ENV: &str = "CLIP_FORGE_FFMPEG";

/// Resolve the path of `ffmpeg`, returning a diagnostic listing every location searched on failure.
pub fn locate() -> Result<PathBuf> {
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok())
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let mut dirs: Vec<PathBuf> = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect())
        .unwrap_or_default();
    // Apps launched from Finder get a minimal PATH; include the usual package-manager dirs.
    if cfg!(target_os = "macos") {
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"].map(PathBuf::from));
    }
    locate_with(env::var_os(OVERRIDE_ENV), exe_dir.as_deref(), env::join_paths(dirs).ok())
}

/// Testable core of [`locate`].
pub fn locate_with(
    override_path: Option<OsString>,
    exe_dir: Option<&Path>,
    path_var: Option<OsString>,
) -> Result<PathBuf> {
    let mut searched: Vec<PathBuf> = Vec::new();

    if let Some(p) = override_path.filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        if is_executable(&p) {
            return Ok(p);
        }
        searched.push(p);
    }

    if let Some(dir) = exe_dir {
        for candidate in bundle_candidates(dir) {
            if is_executable(&candidate) {
                return Ok(candidate);
            }
            searched.push(candidate);
        }
    }

    if let Some(path_var) = path_var {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(FFMPEG_NAME);
            if is_executable(&candidate) {
                return Ok(candidate);
            }
        }
        searched.push(PathBuf::from(format!("$PATH/{FFMPEG_NAME}")));
    }

    let list = searched
        .iter()
        .map(|p| format!("  - {}", p.display()))
        .collect::<Vec<_>>()
        .join("\n");
    bail!(
        "ffmpeg was not found. Place `{FFMPEG_NAME}` next to the Record Smithy program, \
         install it on your PATH, or set {OVERRIDE_ENV}.\nSearched:\n{list}"
    )
}

/// Locations relative to the executable directory, in priority order.
fn bundle_candidates(exe_dir: &Path) -> Vec<PathBuf> {
    let mut v = vec![exe_dir.join(FFMPEG_NAME), exe_dir.join("bin").join(FFMPEG_NAME)];
    if let Some(parent) = exe_dir.parent() {
        // macOS: Foo.app/Contents/MacOS/clip-forge -> Foo.app/Contents/Resources/ffmpeg
        v.push(parent.join("Resources").join(FFMPEG_NAME));
        // Linux FHS-style: /usr/bin/clip-forge -> /usr/lib/clip-forge/ffmpeg
        v.push(parent.join("lib").join("clip-forge").join(FFMPEG_NAME));
    }
    v
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Create a `Command` for ffmpeg that never opens a console window on Windows.
pub fn command(ffmpeg: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.stdin(Stdio::null());
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(name: &str) -> PathBuf {
        let d = env::temp_dir().join(format!("clip-forge-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn make_exe(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn prefers_executable_dir_over_path() {
        let root = temp_dir("prefer");
        let exe_dir = root.join("app");
        let path_dir = root.join("sys");
        make_exe(&exe_dir.join(FFMPEG_NAME));
        make_exe(&path_dir.join(FFMPEG_NAME));
        let found = locate_with(None, Some(&exe_dir), Some(path_dir.clone().into_os_string())).unwrap();
        assert_eq!(found, exe_dir.join(FFMPEG_NAME));
    }

    #[test]
    fn finds_macos_bundle_resources() {
        let root = temp_dir("bundle");
        let macos = root.join("Clip.app/Contents/MacOS");
        fs::create_dir_all(&macos).unwrap();
        let res = root.join("Clip.app/Contents/Resources").join(FFMPEG_NAME);
        make_exe(&res);
        assert_eq!(locate_with(None, Some(&macos), None).unwrap(), res);
    }

    #[test]
    fn falls_back_to_path() {
        let root = temp_dir("path");
        let path_dir = root.join("sys");
        make_exe(&path_dir.join(FFMPEG_NAME));
        let found =
            locate_with(None, Some(&root.join("empty")), Some(path_dir.clone().into_os_string())).unwrap();
        assert_eq!(found, path_dir.join(FFMPEG_NAME));
    }

    #[test]
    fn missing_reports_searched_locations() {
        let root = temp_dir("missing");
        let err = locate_with(None, Some(&root), Some(OsString::new())).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("ffmpeg was not found"));
        assert!(msg.contains(&root.display().to_string()));
    }
}
