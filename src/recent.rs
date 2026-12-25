//! Recently saved clips: the remembered list, and opening a clip or showing it in the system file
//! manager.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Result, bail};

/// Clips kept in the list; as many as fit the popover in the shortest window.
pub const MAX: usize = 6;

/// [`open`] or [`reveal`].
pub type Action = fn(&Path) -> Result<()>;

/// Put `path` first, dropping an older entry for the same file and anything past [`MAX`].
pub fn push(list: &mut Vec<PathBuf>, path: PathBuf) {
    list.retain(|p| *p != path);
    list.insert(0, path);
    list.truncate(MAX);
}

/// One path per line, newest first.
pub fn parse(text: &str) -> Vec<PathBuf> {
    text.lines().filter(|l| !l.trim().is_empty()).take(MAX).map(PathBuf::from).collect()
}

/// Paths a line of text cannot hold (line breaks, not Unicode) are left out.
pub fn serialize(list: &[PathBuf]) -> String {
    list.iter()
        .filter_map(|p| p.to_str())
        .filter(|p| !p.contains(['\n', '\r']))
        .map(|p| format!("{p}\n"))
        .collect()
}

/// Open a clip in the default player. Waits for the launcher, so call it off the GUI thread.
pub fn open(path: &Path) -> Result<()> {
    if !path.exists() {
        bail!("{} no longer exists", path.display());
    }
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    // explorer exits with 1 even on success.
    if !run(Command::new(program).arg(path)) && !cfg!(windows) {
        bail!("could not open {}", path.display());
    }
    Ok(())
}

/// Show a clip in the file manager. Waits for the launcher, so call it off the GUI thread.
pub fn reveal(path: &Path) -> Result<()> {
    let folder = path.parent().unwrap_or(path);
    if !folder.exists() {
        bail!("{} no longer exists", folder.display());
    }

    #[cfg(target_os = "macos")]
    let shown = (path.exists() && run(Command::new("open").arg("-R").arg(path)))
        || run(Command::new("open").arg(folder));

    #[cfg(windows)]
    let shown = {
        use std::os::windows::process::CommandExt;
        // explorer wants `/select,"C:\a b\c.mp4"` verbatim, which normal quoting would break.
        if path.exists() {
            run(Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())));
        } else {
            run(Command::new("explorer").arg(folder));
        }
        true
    };

    #[cfg(all(unix, not(target_os = "macos")))]
    let shown = (path.exists()
        && run(Command::new("dbus-send").args([
            "--session",
            "--print-reply",
            "--dest=org.freedesktop.FileManager1",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
            &format!("array:string:{}", file_uri(path)),
            "string:",
        ])))
        || run(Command::new("xdg-open").arg(folder));

    if !shown {
        bail!("could not open {}", folder.display());
    }
    Ok(())
}

fn run(cmd: &mut Command) -> bool {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// `file://` URI with everything but unreserved characters and `/` percent-encoded.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for b in path.as_os_str().as_encoded_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => uri.push(*b as char),
            _ => uri.push_str(&format!("%{b:02X}")),
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_first_without_duplicates_and_capped() {
        let mut list = Vec::new();
        for i in 0..MAX + 3 {
            push(&mut list, PathBuf::from(format!("/v/{i}.mp4")));
        }
        assert_eq!(list.len(), MAX);
        assert_eq!(list[0], PathBuf::from(format!("/v/{}.mp4", MAX + 2)));
        let older = list[4].clone();
        push(&mut list, older.clone());
        assert_eq!(list[0], older);
        assert_eq!(list.iter().filter(|p| **p == older).count(), 1);
        assert_eq!(list.len(), MAX);
    }

    #[test]
    fn list_roundtrips_as_text() {
        let list = vec![PathBuf::from("/home/u/Videos/A b ö.mp4"), PathBuf::from("C:\\clips\\x.gif")];
        assert_eq!(parse(&serialize(&list)), list);
        assert_eq!(parse(""), Vec::<PathBuf>::new());
        assert_eq!(parse("\n/a.mp4\r\n\n"), vec![PathBuf::from("/a.mp4")]);
        assert_eq!(serialize(&[PathBuf::from("/bad\nname.mp4")]), "");
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn file_uris_are_escaped() {
        assert_eq!(file_uri(Path::new("/home/u/A b, [x].mp4")), "file:///home/u/A%20b%2C%20%5Bx%5D.mp4");
    }

    #[test]
    fn missing_files_are_reported() {
        assert!(open(Path::new("/no/such/clip.mp4")).is_err());
        assert!(reveal(Path::new("/no/such/clip.mp4")).is_err());
    }
}
