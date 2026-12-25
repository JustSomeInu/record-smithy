//! Rings around mouse clicks, drawn into the recorded picture.
//!
//! While a recording with this option runs, a thread looks at the pointer position and the mouse
//! buttons, and at nothing else. No keyboard is read and no permission is needed: Windows, macOS
//! and X11 tell every program where the pointer is. Wayland does not, so it cannot work there.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::capture::SessionControl;

/// How long a ring stays after the button went down.
const RING_SECS: f32 = 0.5;
/// Outer radius on a display without scaling.
const RADIUS: f32 = 26.0;
/// Short enough to see quick clicks, long enough to cost nothing.
const POLL: Duration = Duration::from_millis(6);

/// Pointer position in desktop coordinates (points on macOS, pixels elsewhere) and whether each of
/// the left, right and middle buttons is down.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Mouse {
    x: f64,
    y: f64,
    down: [bool; 3],
}

/// Why clicks cannot be highlighted on this system, if so.
pub fn unavailable() -> Option<&'static str> {
    crate::hotkeys::is_wayland().then_some(crate::i18n::key("Not available on Wayland, which hides clicks from other apps"))
}

/// Part of the desktop a captured picture shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// Top left corner in desktop coordinates.
    pub x: f64,
    pub y: f64,
    /// Picture pixels per desktop unit.
    pub scale: f64,
    /// Size in desktop units.
    pub width: f64,
    pub height: f64,
    /// Display scaling, so rings look equally large everywhere.
    pub ui_scale: f64,
}

/// Where a captured picture went inside the video frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub scale: f64,
    pub x: u32,
    pub y: u32,
}

impl View {
    /// Pixel in the video frame for a point on the desktop; `None` outside the picture.
    fn to_frame(self, x: f64, y: f64, placed: Placement) -> Option<(f32, f32)> {
        let (dx, dy) = (x - self.x, y - self.y);
        if !(0.0..self.width).contains(&dx) || !(0.0..self.height).contains(&dy) {
            return None;
        }
        let k = self.scale * placed.scale;
        Some(((dx * k) as f32 + placed.x as f32, (dy * k) as f32 + placed.y as f32))
    }
}

struct Ring {
    x: f32,
    y: f32,
    radius: f32,
    since: Instant,
}

/// Watches for clicks until dropped.
pub struct Clicks {
    new: Arc<Mutex<Vec<(f64, f64)>>>,
    stop: Arc<AtomicBool>,
    watcher: Option<JoinHandle<()>>,
    rings: Vec<Ring>,
    color: [u8; 3],
}

impl Clicks {
    pub fn watch(control: Arc<SessionControl>, color: [u8; 3]) -> Self {
        Self::watch_with(platform::source, control, color)
    }

    /// `source` runs on the watching thread and yields the function that reads the mouse.
    fn watch_with<S>(source: fn() -> Option<S>, control: Arc<SessionControl>, color: [u8; 3]) -> Self
    where
        S: FnMut() -> Option<Mouse> + 'static,
    {
        let new: Arc<Mutex<Vec<(f64, f64)>>> = Arc::default();
        let stop: Arc<AtomicBool> = Arc::default();
        let (list, end) = (new.clone(), stop.clone());
        let watcher = thread::Builder::new()
            .name("clicks".into())
            .spawn(move || {
                let Some(mut read) = source() else { return };
                // A button already held when recording starts is not a click.
                let mut before = read().map_or([true; 3], |m| m.down);
                while !end.load(Ordering::Acquire) {
                    if let Some(now) = read() {
                        let pressed = now.down.iter().zip(before).any(|(now, was)| *now && !was);
                        before = now.down;
                        // Clicks on this app's own window (Stop, Pause) are not part of the show.
                        let own = control.pointer_inside.load(Ordering::Relaxed);
                        if pressed && !own && control.audio_active() {
                            list.lock().unwrap().push((now.x, now.y));
                        }
                    }
                    thread::sleep(POLL);
                }
            })
            .ok();
        Self { new, stop, watcher, rings: Vec::new(), color }
    }

    /// Draw the current rings into an RGBA frame. `view` is asked for only after a new click, as
    /// finding a window's place takes a moment.
    pub fn draw(
        &mut self,
        frame: &mut [u8],
        size: (u32, u32),
        placed: Placement,
        view: impl FnOnce() -> Option<View>,
    ) {
        let new = std::mem::take(&mut *self.new.lock().unwrap());
        if !new.is_empty()
            && let Some(view) = view()
        {
            let radius = (f64::from(RADIUS) * view.ui_scale * placed.scale) as f32;
            for (x, y) in new {
                if let Some((x, y)) = view.to_frame(x, y, placed) {
                    self.rings.push(Ring { x, y, radius, since: Instant::now() });
                }
            }
        }
        self.rings.retain(|r| r.since.elapsed().as_secs_f32() < RING_SECS);
        for r in &self.rings {
            let t = r.since.elapsed().as_secs_f32() / RING_SECS;
            draw_ring(frame, size, r, t, self.color);
        }
    }
}

impl Drop for Clicks {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(w) = self.watcher.take() {
            let _ = w.join();
        }
    }
}

/// A ring that grows and fades with `t` from 0 to 1, with a dark edge so it shows on any colour.
fn draw_ring(frame: &mut [u8], (w, h): (u32, u32), ring: &Ring, t: f32, color: [u8; 3]) {
    let radius = ring.radius.max(6.0) * (0.55 + 0.45 * t);
    let line = (ring.radius * 0.16).max(2.0);
    let fade = 1.0 - t * t;
    let reach = radius + line + 2.0;
    let from = |c: f32| (c - reach).floor().max(0.0) as u32;
    let to = |c: f32, max: u32| ((c + reach).ceil().max(0.0) as u32).min(max);
    for y in from(ring.y)..to(ring.y, h) {
        for x in from(ring.x)..to(ring.x, w) {
            let off = ((x as f32 + 0.5 - ring.x).hypot(y as f32 + 0.5 - ring.y) - radius).abs();
            let cover = |half: f32| (half + 0.5 - off).clamp(0.0, 1.0) * fade;
            let at = ((y * w + x) * 4) as usize;
            for (i, px) in frame[at..at + 3].iter_mut().enumerate() {
                let dark = f32::from(*px) * (1.0 - 0.5 * cover(line / 2.0 + 1.5));
                let ink = cover(line / 2.0);
                *px = (dark * (1.0 - ink) + f32::from(color[i]) * ink).round() as u8;
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::Mouse;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

    pub fn source() -> Option<impl FnMut() -> Option<Mouse>> {
        Some(|| {
            let mut p = POINT::default();
            // SAFETY: plain queries; `p` outlives the call that fills it.
            unsafe {
                GetCursorPos(&mut p).ok()?;
                // The top bit, i.e. the sign, says the button is down.
                let down = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].map(|b| GetAsyncKeyState(i32::from(b.0)) < 0);
                Some(Mouse { x: p.x.into(), y: p.y.into(), down })
            }
        })
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::Mouse;
    use objc2_core_graphics::{CGEvent, CGEventSource, CGEventSourceStateID, CGMouseButton};

    /// Position and buttons only, which macOS gives out without asking for a permission.
    pub fn source() -> Option<impl FnMut() -> Option<Mouse>> {
        Some(|| {
            let event = CGEvent::new(None)?;
            let p = CGEvent::location(Some(&event));
            let state = CGEventSourceStateID::CombinedSessionState;
            let down = [CGMouseButton::Left, CGMouseButton::Right, CGMouseButton::Center]
                .map(|b| CGEventSource::button_state(state, b));
            Some(Mouse { x: p.x, y: p.y, down })
        })
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::Mouse;
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, KeyButMask};

    pub fn source() -> Option<impl FnMut() -> Option<Mouse>> {
        let (conn, screen) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        Some(move || {
            let p = conn.query_pointer(root).ok()?.reply().ok()?;
            let down = [KeyButMask::BUTTON1, KeyButMask::BUTTON3, KeyButMask::BUTTON2].map(|b| p.mask.contains(b));
            Some(Mouse { x: p.root_x.into(), y: p.root_y.into(), down })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHOLE: Placement = Placement { scale: 1.0, x: 0, y: 0 };

    #[test]
    fn clicks_land_on_the_right_pixel() {
        // Second monitor to the left of the first, no scaling.
        let v = View { x: -1920.0, y: 100.0, scale: 1.0, width: 1920.0, height: 1080.0, ui_scale: 1.0 };
        assert_eq!(v.to_frame(-1900.0, 150.0, WHOLE), Some((20.0, 50.0)));
        assert_eq!(v.to_frame(0.0, 150.0, WHOLE), None, "on the other monitor");
        assert_eq!(v.to_frame(-1900.0, 99.0, WHOLE), None);
        // A Retina display: points in, pixels out.
        let v = View { x: 0.0, y: 0.0, scale: 2.0, width: 1440.0, height: 900.0, ui_scale: 2.0 };
        assert_eq!(v.to_frame(100.0, 50.0, WHOLE), Some((200.0, 100.0)));
        // A window that was enlarged while recording is shrunk and centred.
        let placed = Placement { scale: 0.5, x: 10, y: 0 };
        assert_eq!(v.to_frame(100.0, 50.0, placed), Some((110.0, 50.0)));
    }

    #[test]
    fn ring_surrounds_the_click_and_fades() {
        let size = (100, 80);
        let ring = Ring { x: 50.0, y: 40.0, radius: 26.0, since: Instant::now() };
        let draw = |t| {
            let mut f = vec![255u8; 100 * 80 * 4];
            draw_ring(&mut f, size, &ring, t, [255, 0, 0]);
            f
        };
        let px = |f: &[u8], x: usize, y: usize| [f[(y * 100 + x) * 4], f[(y * 100 + x) * 4 + 1]];
        let start = draw(0.0);
        let r = (26.0 * 0.55) as usize;
        assert_eq!(px(&start, 50, 40), [255, 255], "the clicked spot stays visible");
        assert_eq!(px(&start, 50 + r, 40), [255, 0]);
        assert_eq!(px(&start, 50, 40 - r), [255, 0]);
        assert_eq!(px(&start, 2, 2), [255, 255]);
        let late = draw(0.95);
        assert!(px(&late, 50 + 25, 40)[1] > 200, "nearly gone");
        assert!(start.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "stays opaque");
        // At the very edge nothing is written outside the picture.
        let edge = Ring { x: 99.5, y: 0.0, ..ring };
        draw_ring(&mut vec![0; 100 * 80 * 4], size, &edge, 0.5, [1, 2, 3]);
    }

    /// One reading every poll: up, down (a click), held, up, down again at another place.
    fn script() -> Option<impl FnMut() -> Option<Mouse>> {
        let at = |x: f64, left: bool| Mouse { x, y: 5.0, down: [left, false, false] };
        let mut steps = [at(1.0, true), at(1.0, false), at(2.0, true), at(3.0, true), at(3.0, false), at(4.0, true)]
            .into_iter();
        let mut last = Mouse::default();
        Some(move || {
            last = steps.next().unwrap_or(last);
            Some(last)
        })
    }

    #[test]
    fn only_presses_during_the_recording_count() {
        let seen = |recording: bool, inside: bool| {
            let control = Arc::new(SessionControl::default());
            control.video_started.store(recording, Ordering::Release);
            control.pointer_inside.store(inside, Ordering::Release);
            let clicks = Clicks::watch_with(script, control, [0; 3]);
            thread::sleep(POLL * 30);
            clicks.new.lock().unwrap().iter().map(|c| c.0).collect::<Vec<_>>()
        };
        assert_eq!(seen(true, false), [2.0, 4.0]);
        assert!(seen(false, false).is_empty(), "before the first frame or while paused");
        assert!(seen(true, true).is_empty(), "on this app's own window");
    }
}
