//! The text behind "Copy error report". It is only put on the clipboard, never sent anywhere.

use std::path::PathBuf;

/// Places and names that say who the user is, and what stands in for them.
struct Private {
    replace: Vec<(String, &'static str)>,
}

impl Private {
    fn here() -> Self {
        let env = |k: &str| std::env::var(k).ok().filter(|v| v.len() > 1);
        let home = env(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
        let temp = std::env::temp_dir();
        Self::new(home.map(PathBuf::from), Some(temp), env(if cfg!(windows) { "USERNAME" } else { "USER" }))
    }

    fn new(home: Option<PathBuf>, temp: Option<PathBuf>, user: Option<String>) -> Self {
        let dir = |p: PathBuf| p.to_str().map(|s| s.trim_end_matches(['/', '\\']).to_string());
        let mut replace = Vec::new();
        // The temporary folder often lies inside the home folder, so it goes first.
        replace.extend(temp.and_then(dir).map(|d| (d, "<temp>")));
        replace.extend(home.and_then(dir).map(|d| (d, "~")));
        for (a, b) in [('/', "/<user>/"), ('\\', "\\<user>\\")] {
            replace.extend(user.iter().filter(|u| u.len() > 1).map(|u| (format!("{a}{u}{a}"), b)));
        }
        replace.retain(|(from, _)| from.len() > 1);
        Self { replace }
    }

    fn hide(&self, text: &str) -> String {
        self.replace.iter().fold(text.to_string(), |t, (from, to)| t.replace(from, to))
    }
}

/// System name and version, e.g. `Ubuntu 24.04 (linux x86_64, X11)`.
fn system() -> String {
    let run = |program: &str, args: &[&str]| {
        let out = crate::ffmpeg::command(program.as_ref()).args(args).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!text.is_empty()).then_some(text)
    };
    let name = if cfg!(windows) {
        run("cmd", &["/c", "ver"])
    } else if cfg!(target_os = "macos") {
        run("/usr/bin/sw_vers", &["-productVersion"]).map(|v| format!("macOS {v}"))
    } else {
        std::fs::read_to_string("/etc/os-release").ok().and_then(|s| {
            let line = s.lines().find_map(|l| l.strip_prefix("PRETTY_NAME="))?;
            Some(line.trim_matches('"').to_string())
        })
    };
    let display = match () {
        _ if !cfg!(target_os = "linux") => "",
        _ if crate::hotkeys::is_wayland() => ", Wayland",
        _ => ", X11",
    };
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    format!("{} ({os} {arch}{display})", name.unwrap_or_else(|| "unknown".into()))
}

/// The whole report. `details` are `name: value` facts about the recording. Starts a program on
/// some systems, so call it off the GUI thread.
pub fn build(error: &str, details: &[(&str, String)]) -> String {
    compose(&system(), error, details, &Private::here())
}

fn compose(system: &str, error: &str, details: &[(&str, String)], private: &Private) -> String {
    let mut text = format!("Record Smithy {}\nSystem: {system}\n", env!("CARGO_PKG_VERSION"));
    for (name, value) in details {
        text += &format!("{name}: {value}\n");
    }
    text += &format!("\nError:\n{error}\n");
    private.hide(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_happened_but_not_who_it_happened_to() {
        let private = Private::new(Some("/home/jane".into()), Some("/tmp".into()), Some("jane".into()));
        let error = "Save: /home/jane/Videos/a.mp4: denied; /media/jane/usb; /tmp/clip-forge-1/video.mp4";
        let text = compose("Linux", error, &[("Format", "MP4".into())], &private);
        assert!(text.starts_with(concat!("Record Smithy ", env!("CARGO_PKG_VERSION"), "\nSystem: Linux\nFormat: MP4\n")));
        assert!(text.contains("Save: ~/Videos/a.mp4: denied; /media/<user>/usb; <temp>/clip-forge-1/video.mp4"));
        assert!(!text.contains("jane"));
    }

    #[test]
    fn windows_folders_are_shortened_too() {
        let home = r"C:\Users\Jane Doe";
        let private = Private::new(
            Some(home.into()),
            Some(format!(r"{home}\AppData\Local\Temp\").into()),
            Some("Jane Doe".into()),
        );
        let got = private.hide(r"C:\Users\Jane Doe\AppData\Local\Temp\x D:\Jane Doe\y C:\Users\Jane Doe\z");
        assert_eq!(got, r"<temp>\x D:\<user>\y ~\z");
    }

    #[test]
    fn an_empty_or_root_home_changes_nothing() {
        let private = Private::new(Some("/".into()), None, Some(String::new()));
        assert_eq!(private.hide("a // /b"), "a // /b");
        assert!(system().contains(std::env::consts::ARCH));
    }
}
