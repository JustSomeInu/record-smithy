//! Tiny persisted preferences (recording quality, countdown, recent clips and
//! the Advanced options), stored as plain text in the platform config directory.

use std::path::PathBuf;

use crate::camera::{CameraSize, Corner};
use crate::encoder::Quality;
use crate::hotkeys::Combo;
use crate::i18n::Language;
use crate::recent;

/// `~/Library/Application Support` on macOS, `%APPDATA%` on Windows, `$XDG_CONFIG_HOME` (or
/// `~/.config`) elsewhere.
fn config_base() -> Option<PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(target_os = "macos") {
        Some(env("HOME")?.join("Library/Application Support"))
    } else if cfg!(windows) {
        env("APPDATA")
    } else {
        env("XDG_CONFIG_HOME").or_else(|| env("HOME").map(|h| h.join(".config")))
    }
}

fn config_dir() -> Option<PathBuf> {
    config_base().map(|d| d.join("clip-forge"))
}

/// Where the apps of the suite leave notes about themselves.
pub fn suite_dir() -> Option<PathBuf> {
    config_base().map(|d| d.join(crate::suite::DIR))
}

fn quality_file() -> Option<PathBuf> {
    config_dir().map(|d| d.join("quality"))
}

pub fn load_quality() -> Option<Quality> {
    Quality::from_key(&std::fs::read_to_string(quality_file()?).ok()?)
}

/// Best effort: a read-only config directory just means the choice is not remembered.
pub fn save_quality(q: Quality) {
    if let Some(path) = quality_file() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, q.key());
    }
}

/// Countdown lengths offered before recording, in seconds; `0` starts right away.
pub const COUNTDOWNS: [u32; 4] = [0, 3, 5, 10];

fn countdown_file() -> Option<PathBuf> {
    config_dir().map(|d| d.join("countdown"))
}

pub fn load_countdown() -> Option<u32> {
    parse_countdown(&std::fs::read_to_string(countdown_file()?).ok()?)
}

/// Best effort, like [`save_quality`].
pub fn save_countdown(secs: u32) {
    if let Some(path) = countdown_file() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, secs.to_string());
    }
}

fn recent_file() -> Option<PathBuf> {
    config_dir().map(|d| d.join("recent"))
}

pub fn load_recent() -> Vec<PathBuf> {
    recent_file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| recent::parse(&s))
        .unwrap_or_default()
}

/// Best effort, like [`save_quality`].
pub fn save_recent(list: &[PathBuf]) {
    if let Some(path) = recent_file() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, recent::serialize(list));
    }
}

/// Options outside the basic toolbar. Everything that acts on its own is off by default.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// Show the Advanced panels.
    pub advanced: bool,
    /// Last capture mode was Capture Window.
    pub window_mode: bool,
    pub hotkeys: bool,
    pub record_keys: Combo,
    pub pause_keys: Combo,
    /// The hotkey for screenshots has a switch of its own, below the one for all of them.
    pub shot_hotkey: bool,
    pub shot_keys: Combo,
    pub clicks: bool,
    /// Chosen camera; `None` takes the first one. Whether it is on is never remembered.
    pub camera: Option<String>,
    pub corner: Corner,
    pub camera_size: CameraSize,
    pub sound: bool,
    pub open_folder: bool,
    pub language: Language,
    /// Ask GitHub at the start whether there is a newer version.
    pub update_notice: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            advanced: false,
            window_mode: false,
            hotkeys: false,
            record_keys: Combo::default_record(),
            pause_keys: Combo::default_pause(),
            shot_hotkey: false,
            shot_keys: Combo::default_shot(),
            clicks: false,
            camera: None,
            corner: Corner::default(),
            camera_size: CameraSize::default(),
            sound: false,
            open_folder: false,
            language: Language::default(),
            update_notice: true,
        }
    }
}

impl Options {
    /// `name=value` lines; anything unknown or broken keeps its default.
    fn parse(text: &str) -> Self {
        let mut o = Self::default();
        for (name, value) in text.lines().filter_map(|l| l.split_once('=')) {
            let on = value == "1";
            match name {
                "advanced" => o.advanced = on,
                "window_mode" => o.window_mode = on,
                "hotkeys" => o.hotkeys = on,
                "record_keys" => o.record_keys = Combo::parse(value).unwrap_or(o.record_keys),
                "pause_keys" => o.pause_keys = Combo::parse(value).unwrap_or(o.pause_keys),
                "shot_hotkey" => o.shot_hotkey = on,
                "shot_keys" => o.shot_keys = Combo::parse(value).unwrap_or(o.shot_keys),
                "clicks" => o.clicks = on,
                "camera" => o.camera = Some(value.to_string()).filter(|v| !v.is_empty()),
                "corner" => o.corner = Corner::from_key(value).unwrap_or(o.corner),
                "camera_size" => o.camera_size = CameraSize::from_key(value).unwrap_or(o.camera_size),
                "sound" => o.sound = on,
                "open_folder" => o.open_folder = on,
                "language" => o.language = Language::from_key(value).unwrap_or(o.language),
                "update_notice" => o.update_notice = on,
                _ => {}
            }
        }
        o
    }

    fn serialize(&self) -> String {
        let on = |v: bool| if v { "1" } else { "0" }.to_string();
        [
            ("advanced", on(self.advanced)),
            ("window_mode", on(self.window_mode)),
            ("hotkeys", on(self.hotkeys)),
            ("record_keys", self.record_keys.key()),
            ("pause_keys", self.pause_keys.key()),
            ("shot_hotkey", on(self.shot_hotkey)),
            ("shot_keys", self.shot_keys.key()),
            ("clicks", on(self.clicks)),
            ("camera", self.camera.clone().unwrap_or_default().replace(['\n', '\r'], "")),
            ("corner", self.corner.key().to_string()),
            ("camera_size", self.camera_size.key().to_string()),
            ("sound", on(self.sound)),
            ("open_folder", on(self.open_folder)),
            ("language", self.language.key().to_string()),
            ("update_notice", on(self.update_notice)),
        ]
        .iter()
        .map(|(name, value)| format!("{name}={value}\n"))
        .collect()
    }
}

fn options_file() -> Option<PathBuf> {
    config_dir().map(|d| d.join("options"))
}

pub fn load_options() -> Options {
    let text = options_file().and_then(|p| std::fs::read_to_string(p).ok());
    Options::parse(&text.unwrap_or_default())
}

/// Best effort, like [`save_quality`].
pub fn save_options(o: &Options) {
    if let Some(path) = options_file() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, o.serialize());
    }
}

fn parse_countdown(s: &str) -> Option<u32> {
    s.trim().parse().ok().filter(|v| COUNTDOWNS.contains(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_optional_is_off_until_chosen() {
        let o = Options::parse("");
        assert_eq!(o, Options::default());
        assert!(!(o.advanced || o.hotkeys || o.shot_hotkey || o.clicks || o.sound || o.open_folder));
    }

    #[test]
    fn options_roundtrip_and_ignore_what_they_do_not_know() {
        let o = Options {
            advanced: true,
            window_mode: true,
            hotkeys: true,
            record_keys: Combo::parse("Ctrl+Shift+F9").unwrap(),
            pause_keys: Combo::parse("Alt+P").unwrap(),
            shot_hotkey: true,
            shot_keys: Combo::parse("F8").unwrap(),
            clicks: true,
            camera: Some("@device_pnp_\\\\?\\usb#vid=1".into()),
            corner: Corner::TopLeft,
            camera_size: CameraSize::Large,
            sound: true,
            open_folder: true,
            language: Language::German,
            update_notice: false,
        };
        assert_eq!(Options::parse(&o.serialize()), o);
        let odd = Options::parse("later=5\nclicks=yes\ncorner=middle\nrecord_keys=R\nsound=1\n");
        assert_eq!(odd, Options { sound: true, ..Options::default() });
    }

    #[test]
    fn countdown_accepts_only_offered_lengths() {
        for v in COUNTDOWNS {
            assert_eq!(parse_countdown(&format!("{v}\n")), Some(v));
        }
        assert_eq!(parse_countdown("9999"), None);
        assert_eq!(parse_countdown("-3"), None);
        assert_eq!(parse_countdown("soon"), None);
    }
}
