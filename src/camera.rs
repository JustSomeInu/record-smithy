//! The webcam picture in a corner of the recording, read through the bundled ffmpeg.
//!
//! The camera is opened for one recording and released with it. Nothing here can stop a
//! recording: a camera that is missing, busy or unplugged only leaves its corner empty.

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use image::{RgbaImage, imageops};

use crate::ffmpeg;
use crate::i18n::key;

/// Picture size asked of ffmpeg; other shapes are cut to fill it.
const PICTURE: (u32, u32) = (960, 540);
/// How long one way of opening the camera may take. Some need a few seconds to wake up.
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
/// An older picture than this means the camera has stopped.
const STALE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 4] = [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight];

    pub fn label(self) -> &'static str {
        match self {
            Corner::TopLeft => key("Top left"),
            Corner::TopRight => key("Top right"),
            Corner::BottomLeft => key("Bottom left"),
            Corner::BottomRight => key("Bottom right"),
        }
    }
    /// Stable name for the settings file.
    pub fn key(self) -> &'static str {
        match self {
            Corner::TopLeft => "top-left",
            Corner::TopRight => "top-right",
            Corner::BottomLeft => "bottom-left",
            Corner::BottomRight => "bottom-right",
        }
    }
    pub fn from_key(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.key() == s)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CameraSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl CameraSize {
    pub const ALL: [CameraSize; 3] = [CameraSize::Small, CameraSize::Medium, CameraSize::Large];

    /// Stable name for the settings file.
    pub fn key(self) -> &'static str {
        match self {
            CameraSize::Small => "small",
            CameraSize::Medium => "medium",
            CameraSize::Large => "large",
        }
    }
    pub fn from_key(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.key() == s)
    }
    /// Share of the recording's width.
    fn share(self) -> f32 {
        match self {
            CameraSize::Small => 0.15,
            CameraSize::Medium => 0.22,
            CameraSize::Large => 0.32,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// What ffmpeg opens.
    pub id: String,
    pub name: String,
}

/// Cameras connected right now. Does not switch any of them on.
#[cfg(target_os = "linux")]
pub fn list(_ffmpeg: &Path) -> Vec<Device> {
    let Ok(dir) = std::fs::read_dir("/sys/class/video4linux") else { return Vec::new() };
    let read = |p: std::path::PathBuf| std::fs::read_to_string(p).map(|s| s.trim().to_string()).ok();
    let mut found: Vec<Device> = dir
        .flatten()
        // A camera has several nodes; the first one carries the picture.
        .filter(|e| read(e.path().join("index")).is_none_or(|i| i == "0"))
        .map(|e| {
            let id = format!("/dev/{}", e.file_name().to_string_lossy());
            Device { name: read(e.path().join("name")).unwrap_or_else(|| id.clone()), id }
        })
        .collect();
    found.sort_by(|a, b| a.id.cmp(&b.id));
    found
}

#[cfg(not(target_os = "linux"))]
pub fn list(ffmpeg: &Path) -> Vec<Device> {
    let (format, input) = if cfg!(windows) { ("dshow", "dummy") } else { ("avfoundation", "") };
    let out = ffmpeg::command(ffmpeg)
        .args(["-hide_banner", "-f", format, "-list_devices", "true", "-i", input])
        .stdout(Stdio::null())
        .output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stderr).into_owned()).unwrap_or_default();
    if cfg!(windows) { parse_dshow(&text) } else { parse_avfoundation(&text) }
}

/// `[dshow @ …] "Name" (video)`, followed by a line with a unique alternative name.
#[cfg(any(not(target_os = "linux"), test))]
fn parse_dshow(text: &str) -> Vec<Device> {
    let quoted = |l: &str| Some(l.split_once('"')?.1.rsplit_once('"')?.0.to_string());
    let mut found: Vec<Device> = Vec::new();
    let mut video = false;
    for line in text.lines() {
        if line.contains("Alternative name") {
            if let (true, Some(d), Some(id)) = (video, found.last_mut(), quoted(line)) {
                d.id = id;
            }
            video = false;
        } else if let Some(name) = quoted(line) {
            let kind = line.rsplit_once('"').map_or("", |(_, k)| k);
            // Some virtual cameras report no kind at all.
            video = kind.contains("video") || kind.contains("none");
            if video {
                found.push(Device { id: name.clone(), name });
            }
        }
    }
    found
}

/// `[AVFoundation … @ …] [0] Name` below "AVFoundation video devices:"; screens are listed too.
#[cfg(any(not(target_os = "linux"), test))]
fn parse_avfoundation(text: &str) -> Vec<Device> {
    text.lines()
        .skip_while(|l| !l.contains("video devices:"))
        .skip(1)
        .take_while(|l| !l.contains("audio devices:"))
        .filter_map(|l| Some(l.split_once("] [")?.1.split_once("] ")?.1.trim().to_string()))
        .filter(|name| !name.starts_with("Capture screen"))
        .map(|name| Device { id: name.clone(), name })
        .collect()
}

/// Ways to open a camera, best first. Cameras refuse sizes and rates they do not have.
fn inputs(id: &str) -> Vec<Vec<String>> {
    let make = |options: &[&str], format: &str, input: String| -> Vec<String> {
        let mut a: Vec<String> = ["-f", format].map(String::from).to_vec();
        a.extend(options.iter().map(|o| o.to_string()));
        a.extend(["-i".into(), input]);
        a
    };
    const HD: [&str; 4] = ["-video_size", "1280x720", "-framerate", "30"];
    if cfg!(windows) {
        let input = format!("video={id}");
        let buffer = ["-rtbufsize", "100M"];
        vec![make(&[&HD[..], &buffer].concat(), "dshow", input.clone()), make(&buffer, "dshow", input)]
    } else if cfg!(target_os = "macos") {
        let input = format!("{id}:none");
        vec![
            make(&HD, "avfoundation", input.clone()),
            make(&HD[2..], "avfoundation", input.clone()),
            make(&[], "avfoundation", input),
        ]
    } else {
        let mjpeg = [&["-input_format", "mjpeg"], &HD[..]].concat();
        vec![
            make(&mjpeg, "v4l2", id.into()),
            make(&["-video_size", "640x480"], "v4l2", id.into()),
            make(&[], "v4l2", id.into()),
        ]
    }
}

struct Picture {
    image: RgbaImage,
    at: Instant,
}

#[derive(Default)]
struct Shared {
    picture: Mutex<Option<Picture>>,
    /// Size to draw at, known once the recording has its first frame.
    target: Mutex<Option<(u32, u32)>>,
    closing: AtomicBool,
}

/// An open camera; dropping it releases the device.
pub struct Camera {
    child: Child,
    reader: Option<JoinHandle<()>>,
    shared: Arc<Shared>,
    corner: Corner,
    size: CameraSize,
}

impl Camera {
    /// Open camera `id`, or the first one, and wait for its first picture. Blocks for seconds.
    pub fn open(ffmpeg: &Path, id: Option<&str>, corner: Corner, size: CameraSize) -> Result<Self> {
        let devices = list(ffmpeg);
        let device = match id {
            Some(id) => devices.into_iter().find(|d| d.id == id).context("the chosen camera is not connected")?,
            None => devices.into_iter().next().context("none was found")?,
        };
        let mut last = anyhow!("the camera did not answer");
        for input in inputs(&device.id) {
            match Self::start(ffmpeg, input, corner, size) {
                Ok(c) => return Ok(c),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn start(ffmpeg: &Path, input: Vec<String>, corner: Corner, size: CameraSize) -> Result<Self> {
        let (w, h) = PICTURE;
        let mut child = ffmpeg::command(ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-fflags", "nobuffer"])
            .args(input)
            .args(["-an", "-vf"])
            .arg(format!("fps=30,scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}"))
            .args(["-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("launching ffmpeg for the camera")?;
        let mut stdout = child.stdout.take().context("no ffmpeg output")?;
        // The last line usually says best what went wrong.
        let mut stderr = child.stderr.take().map(BufReader::new);
        let problem: Arc<Mutex<String>> = Arc::default();
        let log = problem.clone();
        thread::spawn(move || {
            let lines = stderr.iter_mut().flat_map(|e| e.lines()).map_while(Result::ok);
            lines.filter(|l| !l.trim().is_empty()).for_each(|l| *log.lock().unwrap() = l);
        });
        let shared: Arc<Shared> = Arc::default();
        let mine = shared.clone();
        let reader = thread::Builder::new()
            .name("camera".into())
            .spawn(move || {
                while !mine.closing.load(Ordering::Acquire) {
                    let mut data = vec![0; (w * h * 4) as usize];
                    if stdout.read_exact(&mut data).is_err() {
                        return;
                    }
                    let Some(mut image) = RgbaImage::from_raw(w, h, data) else { return };
                    let target = *mine.target.lock().unwrap();
                    if let Some((tw, th)) = target.filter(|t| *t != (w, h)) {
                        image = imageops::resize(&image, tw, th, imageops::FilterType::Triangle);
                    }
                    *mine.picture.lock().unwrap() = Some(Picture { image, at: Instant::now() });
                }
            })
            .context("spawning camera thread")?;
        let mut camera = Self { child, reader: Some(reader), shared, corner, size };
        let since = Instant::now();
        while camera.shared.picture.lock().unwrap().is_none() {
            let ended = camera.reader.as_ref().is_none_or(JoinHandle::is_finished);
            if ended || since.elapsed() > OPEN_TIMEOUT {
                let _ = camera.child.kill();
                let _ = camera.child.wait();
                thread::sleep(Duration::from_millis(20)); // let the last message arrive
                let why = problem.lock().unwrap().trim().to_string();
                bail!("{}", if why.is_empty() { "the camera did not answer".into() } else { why });
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(camera)
    }

    /// Size and position in a frame of `w`×`h`.
    fn place(&self, w: u32, h: u32) -> (u32, u32, u32, u32) {
        let share = self.size.share();
        // Also in a tall, narrow recording the camera stays a small part of the picture.
        let cw = (w as f32 * share).min(h as f32 * share * 16.0 / 9.0 * 1.5).max(2.0);
        let (cw, ch) = ((cw as u32).clamp(1, w), ((cw * 9.0 / 16.0) as u32).clamp(1, h));
        let gap = (w.min(h) as f32 * 0.025) as u32;
        let (right, bottom) = ((w - cw).saturating_sub(gap), (h - ch).saturating_sub(gap));
        let (left, top) = (gap.min(w - cw), gap.min(h - ch));
        let (x, y) = match self.corner {
            Corner::TopLeft => (left, top),
            Corner::TopRight => (right, top),
            Corner::BottomLeft => (left, bottom),
            Corner::BottomRight => (right, bottom),
        };
        (x, y, cw, ch)
    }

    /// Copy the latest picture into an RGBA frame. Never waits for the camera.
    pub fn draw(&self, frame: &mut [u8], (w, h): (u32, u32)) {
        let (x, y, cw, ch) = self.place(w, h);
        *self.shared.target.lock().unwrap() = Some((cw, ch));
        let guard = self.shared.picture.lock().unwrap();
        let Some(p) = guard.as_ref().filter(|p| p.at.elapsed() < STALE) else { return };
        let resized;
        let image = if p.image.dimensions() == (cw, ch) {
            &p.image
        } else {
            // Only for the first frame or two, until the reader knows the size.
            resized = imageops::resize(&p.image, cw, ch, imageops::FilterType::Nearest);
            &resized
        };
        let row = (cw * 4) as usize;
        for (i, line) in image.as_raw().chunks_exact(row).enumerate() {
            let at = (((y + i as u32) * w + x) * 4) as usize;
            frame[at..at + row].copy_from_slice(line);
        }
    }

    /// True once the camera has gone silent, e.g. because it was unplugged.
    pub fn is_lost(&self) -> bool {
        self.shared.picture.lock().unwrap().as_ref().is_none_or(|p| p.at.elapsed() >= STALE)
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.shared.closing.store(true, Ordering::Release);
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
    }
}

/// Ask macOS for the camera when the user switches it on, so the first recording is not black.
#[cfg(target_os = "macos")]
pub fn ask_permission() {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, Bool};
    use objc2_foundation::NSString;

    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {
        static AVMediaTypeVideo: &'static NSString;
    }
    let Some(device) = AnyClass::get(c"AVCaptureDevice") else { return };
    let done = block2::RcBlock::new(|_granted: Bool| {});
    // SAFETY: documented class method; takes the media type and a block that receives a BOOL.
    unsafe {
        let _: () = msg_send![device, requestAccessForMediaType: AVMediaTypeVideo, completionHandler: &*done];
    }
}

#[cfg(not(target_os = "macos"))]
pub fn ask_permission() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn lavfi(source: &str) -> Vec<String> {
        ["-f", "lavfi", "-i", source].map(String::from).to_vec()
    }

    #[test]
    fn reads_windows_camera_lists() {
        let text = "[in#0 @ 0001] \"Integrated Camera\" (video)\n\
            [in#0 @ 0001]   Alternative name \"@device_pnp_\\\\?\\usb#vid_04f2\"\n\
            [in#0 @ 0001] \"OBS Virtual Camera\" (none)\n\
            [in#0 @ 0001]   Alternative name \"@device_sw_{860B}\"\n\
            [in#0 @ 0001] \"Microphone (USB)\" (audio)\n\
            [in#0 @ 0001]   Alternative name \"@device_cm_{33D9}\"\n\
            [in#0 @ 0001] Error opening input: Immediate exit requested\n";
        let got = parse_dshow(text);
        let want = [
            ("@device_pnp_\\\\?\\usb#vid_04f2", "Integrated Camera"),
            ("@device_sw_{860B}", "OBS Virtual Camera"),
        ];
        assert_eq!(got.iter().map(|d| (d.id.as_str(), d.name.as_str())).collect::<Vec<_>>(), want);
        assert!(parse_dshow("Unknown input format: 'dshow'").is_empty());
    }

    #[test]
    fn reads_mac_camera_lists_without_screens() {
        let text = "[AVFoundation indev @ 0x1] AVFoundation video devices:\n\
            [AVFoundation indev @ 0x1] [0] FaceTime HD Camera\n\
            [AVFoundation indev @ 0x1] [1] Capture screen 0\n\
            [AVFoundation indev @ 0x1] AVFoundation audio devices:\n\
            [AVFoundation indev @ 0x1] [0] MacBook Pro Microphone\n";
        let names: Vec<String> = parse_avfoundation(text).into_iter().map(|d| d.name).collect();
        assert_eq!(names, ["FaceTime HD Camera"]);
    }

    #[test]
    fn picture_appears_in_its_corner_only() {
        let Ok(ff) = ffmpeg::locate() else { return };
        let (w, h) = (640, 360);
        for corner in Corner::ALL {
            let input = lavfi("color=red:size=640x480:rate=30");
            let cam = Camera::start(&ff, input, corner, CameraSize::Medium).unwrap();
            let mut frame = vec![0u8; (w * h * 4) as usize];
            cam.draw(&mut frame, (w, h));
            let red = |x: u32, y: u32| frame[((y * w + x) * 4) as usize] > 200;
            let spots = [red(30, 30), red(w - 30, 30), red(30, h - 30), red(w - 30, h - 30)];
            assert_eq!(spots, Corner::ALL.map(|c| c == corner), "{corner:?}");
            assert!(!red(w / 2, h / 2));
            assert!(!cam.is_lost());
        }
    }

    #[test]
    fn a_camera_that_fails_or_stops_is_reported_and_leaves_the_frame_alone() {
        let Ok(ff) = ffmpeg::locate() else { return };
        let missing = ["-f", "v4l2", "-i", "/dev/no-such-camera"].map(String::from).to_vec();
        assert!(Camera::start(&ff, missing, Corner::TopLeft, CameraSize::Small).is_err());

        // Half a second of picture, then nothing.
        let short = lavfi("color=red:size=320x180:rate=30:duration=0.5");
        let cam = Camera::start(&ff, short, Corner::TopLeft, CameraSize::Small).unwrap();
        thread::sleep(STALE + Duration::from_millis(700));
        assert!(cam.is_lost());
        let mut frame = vec![7u8; 320 * 180 * 4];
        cam.draw(&mut frame, (320, 180));
        assert!(frame.iter().all(|v| *v == 7), "no frozen picture");
    }

    #[test]
    fn fits_into_any_shape_of_recording() {
        let Ok(ff) = ffmpeg::locate() else { return };
        for size in CameraSize::ALL {
            let mut cam = Camera::start(&ff, lavfi("color=red:size=320x180"), Corner::TopLeft, size).unwrap();
            for corner in Corner::ALL {
                cam.corner = corner;
                for (w, h) in [(16, 16), (1, 1), (3000, 17), (17, 3000), (3840, 2160)] {
                    let (x, y, cw, ch) = cam.place(w, h);
                    assert!(x + cw <= w && y + ch <= h, "{w}×{h}");
                    cam.draw(&mut vec![0; (w * h * 4) as usize], (w, h));
                }
            }
        }
    }
}
