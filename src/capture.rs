//! Monitor/window enumeration and the paced background frame capture worker.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::Sender;
use image::{RgbaImage, imageops};
use xcap::{Monitor, Window};

use crate::camera::Camera;
use crate::clicks::{Clicks, Placement, View};

/// Shared flags connecting the UI, the capture worker and the audio recorders.
#[derive(Default)]
pub struct SessionControl {
    /// Set by the UI to end the recording.
    pub stop: AtomicBool,
    /// Set by the UI while recording is paused.
    pub paused: AtomicBool,
    /// Set by the capture worker the instant the first video frame is captured.
    /// Audio recorders discard samples until this is set, so both tracks start together.
    pub video_started: AtomicBool,
    /// Set by the UI while the pointer is over this app's own window.
    pub pointer_inside: AtomicBool,
}

impl SessionControl {
    pub fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }
    /// Audio should be written only while the video clock is running.
    pub fn audio_active(&self) -> bool {
        self.video_started.load(Ordering::Acquire) && !self.is_paused() && !self.is_stopped()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MonitorInfo {
    pub id: u32,
    pub label: String,
    /// Origin in the OS desktop coordinate space (points on macOS, pixels elsewhere).
    pub x: i32,
    pub y: i32,
    /// Size in the OS desktop coordinate space.
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub id: u32,
    pub label: String,
}

/// Bounding box in captured-image pixel coordinates of a given monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub monitor_id: u32,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureTarget {
    Monitor(u32),
    Window(u32),
    Region(Region),
}

/// List all connected displays, labelled `Monitor N (Primary) — W×H` at native resolution.
pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
    let monitors = Monitor::all().context("enumerating monitors")?;
    let mut out = Vec::with_capacity(monitors.len());
    for (i, m) in monitors.iter().enumerate() {
        let id = m.id()?;
        let (width, height) = (m.width()?, m.height()?);
        let scale_factor = m.scale_factor().unwrap_or(1.0);
        let (pw, ph) = native_pixels(width, height, scale_factor);
        let primary = if m.is_primary().unwrap_or(false) { " (Primary)" } else { "" };
        out.push(MonitorInfo {
            id,
            label: format!("Monitor {}{primary} — {pw}×{ph}", i + 1),
            x: m.x()?,
            y: m.y()?,
            width,
            height,
            scale_factor,
        });
    }
    Ok(out)
}

/// macOS reports display bounds in points; other platforms already report physical pixels.
fn native_pixels(width: u32, height: u32, scale: f32) -> (u32, u32) {
    if cfg!(target_os = "macos") {
        (
            (width as f32 * scale).round() as u32,
            (height as f32 * scale).round() as u32,
        )
    } else {
        (width, height)
    }
}

/// Process names of compositor/shell helper surfaces that should never be offered.
const HELPER_APPS: &[&str] = &[
    "Window Server",
    "Dock",
    "Control Center",
    "Notification Center",
    "SystemUIServer",
    "Spotlight",
    "TextInputMenuAgent",
    "Program Manager",
    "Windows Input Experience",
];

/// List capturable application windows as `App Name — Window Title`.
///
/// Minimized, hidden (no title and no owning app), zero-size or tiny helper windows and
/// this application's own windows are filtered out.
pub fn list_windows() -> Result<Vec<WindowInfo>> {
    let own_pid = std::process::id();
    let mut out = Vec::new();
    for w in Window::all().context("enumerating windows")? {
        let Ok(id) = w.id() else { continue };
        if w.pid().is_ok_and(|p| p == own_pid) {
            continue;
        }
        if w.is_minimized().unwrap_or(true) {
            continue;
        }
        let (width, height) = (w.width().unwrap_or(0), w.height().unwrap_or(0));
        let app = w.app_name().unwrap_or_default();
        let title = w.title().unwrap_or_default();
        if !is_listable(&app, &title, width, height) {
            continue;
        }
        out.push(WindowInfo { id, label: window_label(&app, &title) });
    }
    out.sort_by_key(|w| w.label.to_lowercase());
    Ok(out)
}

fn is_listable(app: &str, title: &str, width: u32, height: u32) -> bool {
    const MIN_SIDE: u32 = 48;
    if width < MIN_SIDE || height < MIN_SIDE {
        return false;
    }
    if app.trim().is_empty() && title.trim().is_empty() {
        return false;
    }
    !HELPER_APPS.iter().any(|h| app.eq_ignore_ascii_case(h))
}

fn window_label(app: &str, title: &str) -> String {
    match (app.trim(), title.trim()) {
        (a, "") => a.to_string(),
        ("", t) => t.to_string(),
        (a, t) => format!("{a} — {t}"),
    }
}

/// Grab a still image of a monitor, used as the backdrop of the region selection overlay.
pub fn screenshot_monitor(id: u32) -> Result<RgbaImage> {
    find_monitor(id)?
        .capture_image()
        .context("capturing monitor screenshot")
}

/// One picture of what would be recorded.
pub fn take_picture(target: &CaptureTarget) -> Result<RgbaImage> {
    let picture = Source::open(target)?.grab()?;
    if picture.width() == 0 || picture.height() == 0 {
        bail!("the picture is empty");
    }
    Ok(picture)
}

fn find_monitor(id: u32) -> Result<Monitor> {
    Monitor::all()?
        .into_iter()
        .find(|m| m.id().is_ok_and(|i| i == id))
        .ok_or_else(|| anyhow!("monitor {id} is no longer connected"))
}

fn find_window(id: u32) -> Result<Window> {
    Window::all()?
        .into_iter()
        .find(|w| w.id().is_ok_and(|i| i == id))
        .ok_or_else(|| anyhow!("the selected window has been closed"))
}

/// Something that yields frames; resolved inside the worker thread so platform handles never
/// cross threads.
enum Source {
    Monitor(Monitor),
    Window(Window),
    Region(Monitor, Region),
}

impl Source {
    fn open(target: &CaptureTarget) -> Result<Self> {
        Ok(match target {
            CaptureTarget::Monitor(id) => Source::Monitor(find_monitor(*id)?),
            CaptureTarget::Window(id) => Source::Window(find_window(*id)?),
            CaptureTarget::Region(r) => {
                if r.width == 0 || r.height == 0 {
                    bail!("the selected region is empty");
                }
                Source::Region(find_monitor(r.monitor_id)?, *r)
            }
        })
    }

    fn grab(&self) -> Result<RgbaImage> {
        Ok(match self {
            Source::Monitor(m) => m.capture_image()?,
            Source::Window(w) => w.capture_image()?,
            Source::Region(m, r) => {
                let full = m.capture_image()?;
                crop(&full, r)
            }
        })
    }

    /// Which part of the desktop a grabbed picture of `size` shows.
    fn view(&self, size: (u32, u32)) -> Option<View> {
        let on_monitor = |m: &Monitor, (left, top): (u32, u32)| {
            let ui_scale = f64::from(m.scale_factor().unwrap_or(1.0)).max(0.1);
            let (x, y) = (f64::from(m.x().ok()?), f64::from(m.y().ok()?));
            // xcap divides monitor positions by the scaling on Linux; the pointer is in pixels.
            let (x, y) = if cfg!(target_os = "linux") { (x * ui_scale, y * ui_scale) } else { (x, y) };
            let scale = if cfg!(target_os = "macos") { ui_scale } else { 1.0 };
            Some(View {
                x: x + f64::from(left) / scale,
                y: y + f64::from(top) / scale,
                scale,
                width: f64::from(size.0) / scale,
                height: f64::from(size.1) / scale,
                ui_scale,
            })
        };
        match self {
            Source::Monitor(m) => on_monitor(m, (0, 0)),
            Source::Region(m, r) => on_monitor(m, (r.x, r.y)),
            Source::Window(w) => {
                let (width, height) = (f64::from(w.width().ok()?), f64::from(w.height().ok()?));
                let ui_scale = w.current_monitor().and_then(|m| m.scale_factor()).unwrap_or(1.0);
                Some(View {
                    x: w.x().ok()?.into(),
                    y: w.y().ok()?.into(),
                    scale: f64::from(size.0) / width.max(1.0),
                    width,
                    height,
                    ui_scale: ui_scale.into(),
                })
            }
        }
    }
}

/// Optional things drawn into the recorded frames.
#[derive(Default)]
pub struct Overlays {
    pub clicks: Option<Clicks>,
    pub camera: Option<Camera>,
}

impl Overlays {
    fn draw(
        &mut self,
        frame: &mut [u8],
        size: (u32, u32),
        placed: Placement,
        view: impl FnOnce() -> Option<View>,
    ) {
        if let Some(camera) = &self.camera {
            camera.draw(frame, size);
        }
        if let Some(clicks) = &mut self.clicks {
            clicks.draw(frame, size, placed, view);
        }
    }
}

fn crop(full: &RgbaImage, r: &Region) -> RgbaImage {
    let x = r.x.min(full.width().saturating_sub(1));
    let y = r.y.min(full.height().saturating_sub(1));
    let w = r.width.min(full.width() - x).max(1);
    let h = r.height.min(full.height() - y).max(1);
    imageops::crop_imm(full, x, y, w, h).to_image()
}

/// Messages from the capture worker to the encoder.
pub enum CaptureEvent {
    /// Sent once before any frame: the locked output dimensions.
    Started { width: u32, height: u32 },
    /// One RGBA frame of exactly `width * height * 4` bytes. Duplicated frames share storage.
    Frame(Arc<Vec<u8>>),
}

#[derive(Debug, Clone, Copy)]
pub struct CaptureStats {
    /// Frames written, including duplicates inserted to keep pace.
    pub frames: u64,
    /// The camera went silent before the end.
    pub camera_lost: bool,
}

/// Spawn the paced capture worker. Frames go into the bounded `tx` channel; the worker ends when
/// `control.stop` is set or the receiver is dropped.
pub fn spawn_capture(
    target: CaptureTarget,
    fps: u32,
    control: Arc<SessionControl>,
    overlays: Overlays,
    tx: Sender<CaptureEvent>,
) -> JoinHandle<Result<CaptureStats>> {
    thread::Builder::new()
        .name("capture".into())
        .spawn(move || capture_loop(target, fps, control, overlays, tx))
        .expect("spawn capture thread")
}

fn capture_loop(
    target: CaptureTarget,
    fps: u32,
    control: Arc<SessionControl>,
    mut overlays: Overlays,
    tx: Sender<CaptureEvent>,
) -> Result<CaptureStats> {
    const MAX_FAILURE: Duration = Duration::from_secs(2);
    let source = Source::open(&target)?;
    let interval = Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));

    // The first frame locks the output size for the whole recording.
    let first = source.grab().context("capturing first frame")?;
    let (width, height) = (first.width(), first.height());
    if width == 0 || height == 0 {
        bail!("capture source has zero size");
    }
    let send = |ev| tx.send(ev).map_err(|_| anyhow!("encoder stopped unexpectedly"));
    send(CaptureEvent::Started { width, height })?;

    let mut compose = |img: RgbaImage| {
        let size = img.dimensions();
        let placed = placement(size, width, height);
        let mut frame = fit_frame(img, width, height);
        overlays.draw(&mut frame, (width, height), placed, || source.view(size));
        Arc::new(frame)
    };
    let mut last = compose(first);
    control.video_started.store(true, Ordering::Release);
    let mut segment_start = Instant::now();
    let mut active_before = Duration::ZERO; // un-paused time accumulated before this segment
    let mut was_paused = false;
    let mut emitted: u64 = 0;
    let mut pending = Some(last.clone());
    let mut failing_since: Option<Instant> = None;

    while !control.is_stopped() {
        if control.is_paused() {
            if !was_paused {
                active_before += segment_start.elapsed();
                was_paused = true;
            }
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        if was_paused {
            segment_start = Instant::now();
            was_paused = false;
        }

        let frame = match pending.take() {
            Some(f) => f,
            None => match source.grab() {
                Ok(img) => {
                    failing_since = None;
                    compose(img)
                }
                Err(e) => {
                    let since = *failing_since.get_or_insert_with(Instant::now);
                    if since.elapsed() > MAX_FAILURE {
                        return Err(e.context("capture source stopped producing frames"));
                    }
                    last.clone()
                }
            },
        };

        // Fill every frame slot that has elapsed so video duration tracks wall-clock time:
        // missed slots repeat the previous frame, the newest slot gets the fresh one.
        let active = active_before + segment_start.elapsed();
        let due = slots_due(active, interval);
        while emitted + 1 < due {
            send(CaptureEvent::Frame(last.clone()))?;
            emitted += 1;
        }
        send(CaptureEvent::Frame(frame.clone()))?;
        emitted += 1;
        last = frame;

        let next_deadline = interval * emitted as u32;
        let active = active_before + segment_start.elapsed();
        if let Some(wait) = next_deadline.checked_sub(active) {
            thread::sleep(wait);
        }
    }

    let camera_lost = overlays.camera.as_ref().is_some_and(Camera::is_lost);
    Ok(CaptureStats { frames: emitted, camera_lost })
}

/// Number of frame slots whose start time has passed at `active` elapsed recording time.
fn slots_due(active: Duration, interval: Duration) -> u64 {
    (active.as_secs_f64() / interval.as_secs_f64()).floor() as u64 + 1
}

/// Where [`fit_frame`] puts an image: never enlarged, centred.
fn placement((iw, ih): (u32, u32), width: u32, height: u32) -> Placement {
    let scale = (f64::from(width) / f64::from(iw)).min(f64::from(height) / f64::from(ih)).min(1.0);
    let side = |v: u32, max: u32| {
        if scale < 1.0 { ((f64::from(v) * scale).round() as u32).clamp(1, max) } else { v }
    };
    Placement { scale, x: (width - side(iw, width)) / 2, y: (height - side(ih, height)) / 2 }
}

/// Conform a captured image to the locked output size. Smaller images are centred on black;
/// larger ones are scaled down preserving aspect ratio, then centred.
pub fn fit_frame(img: RgbaImage, width: u32, height: u32) -> Vec<u8> {
    if img.width() == width && img.height() == height {
        return img.into_raw();
    }
    let Placement { scale, x: off_x, y: off_y } = placement(img.dimensions(), width, height);
    let img = if scale < 1.0 {
        let w = ((img.width() as f64 * scale).round() as u32).clamp(1, width);
        let h = ((img.height() as f64 * scale).round() as u32).clamp(1, height);
        imageops::resize(&img, w, h, imageops::FilterType::Triangle)
    } else {
        img
    };

    let mut canvas = vec![0u8; (width * height * 4) as usize];
    for px in canvas.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let row_bytes = (img.width() * 4) as usize;
    let src = img.as_raw();
    for row in 0..img.height() {
        let s = (row * img.width() * 4) as usize;
        let d = (((off_y + row) * width + off_x) * 4) as usize;
        canvas[d..d + row_bytes].copy_from_slice(&src[s..s + row_bytes]);
    }
    canvas
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, v: u8) -> RgbaImage {
        RgbaImage::from_pixel(w, h, image::Rgba([v, v, v, 255]))
    }

    #[test]
    fn same_size_is_passthrough() {
        let out = fit_frame(solid(4, 3, 9), 4, 3);
        assert_eq!(out.len(), 4 * 3 * 4);
        assert!(out.chunks(4).all(|p| p == [9, 9, 9, 255]));
    }

    #[test]
    fn smaller_frame_is_centred_with_black_padding() {
        let out = fit_frame(solid(2, 2, 200), 4, 4);
        assert_eq!(out.len(), 4 * 4 * 4);
        let px = |x: u32, y: u32| &out[((y * 4 + x) * 4) as usize..][..4];
        assert_eq!(px(0, 0), [0, 0, 0, 255]);
        assert_eq!(px(1, 1), [200, 200, 200, 255]);
        assert_eq!(px(2, 2), [200, 200, 200, 255]);
        assert_eq!(px(3, 3), [0, 0, 0, 255]);
    }

    #[test]
    fn larger_frame_is_scaled_to_fit_locked_size() {
        let out = fit_frame(solid(200, 100, 50), 101, 51);
        assert_eq!(out.len(), 101 * 51 * 4);
    }

    #[test]
    fn odd_and_mismatched_aspect_never_changes_buffer_size() {
        for (w, h) in [(1, 1), (3, 7), (1000, 3), (5, 999)] {
            assert_eq!(fit_frame(solid(w, h, 1), 33, 17).len(), 33 * 17 * 4);
        }
    }

    /// Records this machine's screen and window: `xvfb-run cargo test -- --ignored x11`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs an X server"]
    fn x11_clicks_are_ringed_at_their_place() {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, WindowClass};
        use x11rb::protocol::xproto::{BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, MOTION_NOTIFY_EVENT};
        use x11rb::protocol::xtest::ConnectionExt as _;
        use x11rb::wrapper::ConnectionExt as _;

        let (conn, screen) = x11rb::connect(None).unwrap();
        let root = conn.setup().roots[screen].root;
        let win = conn.generate_id().unwrap();
        let aux = CreateWindowAux::new().override_redirect(1).background_pixel(0x20_40_60);
        conn.create_window(0, win, root, 100, 60, 300, 200, 0, WindowClass::INPUT_OUTPUT, 0, &aux).unwrap();
        conn.map_window(win).unwrap();
        conn.sync().unwrap();

        let monitor = list_monitors().unwrap().remove(0);
        let region = Region { monitor_id: monitor.id, x: 150, y: 90, width: 200, height: 120 };
        // The click is at 200,150 on the screen.
        for (target, at) in [
            (CaptureTarget::Monitor(monitor.id), Some((200, 150))),
            (CaptureTarget::Region(region), Some((50, 60))),
            (CaptureTarget::Region(Region { x: 400, ..region }), None),
        ] {
            let control = Arc::new(SessionControl::default());
            let clicks = Some(Clicks::watch(control.clone(), [255, 0, 0]));
            let overlays = Overlays { clicks, camera: None };
            let (tx, rx) = crossbeam_channel::unbounded();
            let worker = spawn_capture(target.clone(), 30, control.clone(), overlays, tx);
            let mouse = |kind, detail, x, y| {
                conn.xtest_fake_input(kind, detail, 0, root, x, y, 0).unwrap();
                conn.sync().unwrap();
            };
            thread::sleep(Duration::from_millis(300));
            mouse(MOTION_NOTIFY_EVENT, 0, 200, 150);
            mouse(BUTTON_PRESS_EVENT, 1, 0, 0);
            thread::sleep(Duration::from_millis(60));
            mouse(BUTTON_RELEASE_EVENT, 1, 0, 0);
            thread::sleep(Duration::from_millis(300));
            control.stop.store(true, Ordering::Release);
            worker.join().unwrap().unwrap();
            let events: Vec<_> = rx.try_iter().collect();
            let CaptureEvent::Started { width, .. } = events[0] else { panic!("no start") };
            // Middle of everything that turned red in any frame.
            let mut red = Vec::new();
            for e in &events[1..] {
                let CaptureEvent::Frame(f) = e else { continue };
                for (i, p) in f.as_chunks::<4>().0.iter().enumerate() {
                    if p[0] > 150 && p[1] < 60 && p[2] < 60 {
                        red.push((i as u32 % width, i as u32 / width));
                    }
                }
            }
            let mid = |v: &dyn Fn(&(u32, u32)) -> u32| {
                let (lo, hi) = (red.iter().map(v).min()?, red.iter().map(v).max()?);
                Some((lo + hi) / 2)
            };
            let got = mid(&|p| p.0).zip(mid(&|p| p.1));
            match (got, at) {
                (Some(g), Some(w)) => assert!(g.0.abs_diff(w.0) <= 1 && g.1.abs_diff(w.1) <= 1, "{target:?}: {g:?}"),
                (got, at) => assert_eq!(got, at, "{target:?}"),
            }
        }
        conn.destroy_window(win).unwrap();
        conn.sync().unwrap();
    }

    #[test]
    fn slot_pacing() {
        let i = Duration::from_millis(20);
        assert_eq!(slots_due(Duration::ZERO, i), 1);
        assert_eq!(slots_due(Duration::from_millis(19), i), 1);
        assert_eq!(slots_due(Duration::from_millis(20), i), 2);
        assert_eq!(slots_due(Duration::from_millis(105), i), 6);
    }

    #[test]
    fn crop_clamps_to_image() {
        let full = solid(10, 10, 1);
        let r = Region { monitor_id: 0, x: 8, y: 8, width: 5, height: 5 };
        let c = crop(&full, &r);
        assert_eq!((c.width(), c.height()), (2, 2));
    }

    #[test]
    fn window_filtering_and_labels() {
        assert!(!is_listable("App", "Doc", 0, 0));
        assert!(!is_listable("App", "Doc", 20, 500));
        assert!(!is_listable("", "", 800, 600));
        assert!(!is_listable("Dock", "", 800, 600));
        assert!(is_listable("Safari", "", 800, 600));
        assert_eq!(window_label("Safari", "Start Page"), "Safari — Start Page");
        assert_eq!(window_label("Safari", " "), "Safari");
    }
}
