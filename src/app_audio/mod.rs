//! Audio from a single application instead of the whole desktop mix.
//!
//! Each platform backend captures the chosen app as interleaved stereo `f32` at [`SAMPLE_RATE`]:
//! PipeWire links on Linux, WASAPI process loopback on Windows (10 2004+), and a ScreenCaptureKit
//! app filter on macOS (13+). Backends stop delivering samples while the app is silent, so
//! [`start`] wraps them in a wall-clock gap filler that inserts silence and keeps the track in step
//! with the video.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use self::windows as platform;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
mod platform {
    use super::{AudioApp, SampleFn};
    use anyhow::{Result, bail};
    pub fn list_apps() -> Result<Vec<AudioApp>> {
        Ok(Vec::new())
    }
    pub fn start(_: &AudioApp, _: SampleFn) -> Result<Box<dyn Send>> {
        bail!("per-application audio is not supported on this platform")
    }
}

/// Every backend delivers this rate and [`CHANNELS`] interleaved channels.
pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;

/// An application that can be recorded on its own.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AudioApp {
    /// Stable identity that survives the app restarting its audio: the binary name on Linux, the
    /// lower-cased executable name on Windows, the bundle identifier on macOS.
    pub key: String,
    /// Name shown in the picker.
    pub name: String,
    /// A process of the app (on Windows the root of its process tree).
    pub pid: u32,
}

/// Receives interleaved stereo samples at [`SAMPLE_RATE`].
pub type SampleFn = Box<dyn FnMut(&[f32]) + Send>;

/// Applications that can be captured right now, sorted by name, one entry per app.
pub fn list_apps() -> Result<Vec<AudioApp>> {
    let own = std::process::id();
    let mut apps = platform::list_apps()?;
    apps.retain(|a| a.pid != own && !a.key.is_empty());
    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.key.cmp(&b.key)));
    let mut seen = std::collections::HashSet::new();
    apps.retain(|a| seen.insert(a.key.clone()));
    Ok(apps)
}

/// A running capture. Dropping it stops the backend and the gap filler.
pub struct AppCapture {
    backend: Option<Box<dyn Send>>,
    stop: Arc<AtomicBool>,
    ticker: Option<JoinHandle<()>>,
}

impl Drop for AppCapture {
    fn drop(&mut self) {
        // Stop the backend first so no callback races the ticker's final fill.
        drop(self.backend.take());
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.ticker.take() {
            let _ = t.join();
        }
    }
}

/// Start capturing `app`, handing samples (real or filled silence) to `sink`. Blocks until the
/// backend is running or has failed.
pub fn start(app: &AudioApp, sink: impl FnMut(&[f32]) + Send + 'static) -> Result<AppCapture> {
    let clock = Arc::new(Mutex::new(GapFiller::new(Box::new(sink))));
    let c = clock.clone();
    let backend = platform::start(
        app,
        Box::new(move |s: &[f32]| {
            if let Ok(mut c) = c.lock() {
                c.push(s);
            }
        }),
    )?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_t = stop.clone();
    let started = Instant::now();
    let ticker = thread::Builder::new()
        .name("app-audio-clock".into())
        .spawn(move || {
            while !stop_t.load(Ordering::Acquire) {
                thread::sleep(GapFiller::TICK);
                if let Ok(mut c) = clock.lock() {
                    c.fill(started.elapsed());
                }
            }
        })
        .context("spawning app audio clock")?;
    Ok(AppCapture { backend: Some(backend), stop, ticker: Some(ticker) })
}

/// Core Audio buffers to interleaved stereo: two planar buffers are interleaved, one interleaved
/// buffer keeps its first two channels, and mono is duplicated.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn to_interleaved_stereo(buffers: &[(&[f32], usize)], out: &mut Vec<f32>) {
    out.clear();
    match buffers {
        [(l, _), (r, _), ..] => {
            for (l, r) in l.iter().zip(r.iter()) {
                out.extend_from_slice(&[*l, *r]);
            }
        }
        [(data, channels)] if *channels >= 2 => {
            for frame in data.chunks_exact(*channels) {
                out.extend_from_slice(&frame[..2]);
            }
        }
        [(data, _)] => {
            for s in data.iter() {
                out.extend_from_slice(&[*s, *s]);
            }
        }
        [] => {}
    }
}

/// Counts delivered frames against the wall clock and inserts silence once the backend falls
/// more than [`Self::MAX_LAG`] behind (the app went quiet or paused its stream).
struct GapFiller {
    frames: u64,
    out: SampleFn,
    zeros: Vec<f32>,
}

impl GapFiller {
    const TICK: Duration = Duration::from_millis(20);
    /// Backends deliver in bursts of a few tens of milliseconds; only a longer shortfall is a gap.
    const MAX_LAG: Duration = Duration::from_millis(120);
    /// Filling stops this far short of the clock so a late real buffer does not run ahead.
    const HEADROOM: Duration = Duration::from_millis(40);

    fn new(out: SampleFn) -> Self {
        Self { frames: 0, out, zeros: Vec::new() }
    }

    fn push(&mut self, samples: &[f32]) {
        self.frames += (samples.len() / CHANNELS) as u64;
        (self.out)(samples);
    }

    fn fill(&mut self, elapsed: Duration) {
        let frames_in = |d: Duration| (d.as_secs_f64() * SAMPLE_RATE as f64) as u64;
        let expected = frames_in(elapsed);
        if expected <= self.frames + frames_in(Self::MAX_LAG) {
            return;
        }
        let missing = (expected - frames_in(Self::HEADROOM)).saturating_sub(self.frames) as usize;
        self.zeros.clear();
        self.zeros.resize(missing * CHANNELS, 0.0);
        let zeros = std::mem::take(&mut self.zeros);
        self.push(&zeros);
        self.zeros = zeros;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filler() -> (GapFiller, Arc<Mutex<Vec<f32>>>) {
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        (GapFiller::new(Box::new(move |s: &[f32]| g.lock().unwrap().extend_from_slice(s))), got)
    }

    #[test]
    fn silence_fills_a_quiet_app_up_to_the_clock() {
        let (mut f, got) = filler();
        f.fill(Duration::from_millis(100));
        assert!(got.lock().unwrap().is_empty(), "small lag is jitter, not a gap");
        f.fill(Duration::from_secs(1));
        // One second elapsed, filled to 40 ms short of it.
        assert_eq!(f.frames, 48_000 - 1_920);
        assert!(got.lock().unwrap().iter().all(|&s| s == 0.0));
    }

    #[test]
    fn steady_audio_is_never_padded() {
        let (mut f, got) = filler();
        let chunk = vec![0.5f32; 480 * CHANNELS]; // 10 ms
        for i in 1..=200u64 {
            f.push(&chunk);
            f.fill(Duration::from_millis(i * 10 + 50));
        }
        let got = got.lock().unwrap();
        assert_eq!(got.len(), 200 * 480 * CHANNELS);
        assert!(got.iter().all(|&s| s == 0.5));
    }

    #[test]
    fn core_audio_layouts_become_interleaved_stereo() {
        let mut out = Vec::new();
        to_interleaved_stereo(&[(&[1.0, 2.0], 1), (&[-1.0, -2.0], 1)], &mut out);
        assert_eq!(out, [1.0, -1.0, 2.0, -2.0]);
        to_interleaved_stereo(&[(&[1.0, -1.0, 9.0, 2.0, -2.0, 9.0], 3)], &mut out);
        assert_eq!(out, [1.0, -1.0, 2.0, -2.0]);
        to_interleaved_stereo(&[(&[0.5, 0.25], 1)], &mut out);
        assert_eq!(out, [0.5, 0.5, 0.25, 0.25]);
    }

    #[test]
    fn audio_resuming_after_a_gap_keeps_counting() {
        let (mut f, _) = filler();
        f.push(&vec![0.1; 4_800 * CHANNELS]); // 100 ms of sound
        f.fill(Duration::from_secs(2)); // then 1.9 s of nothing
        assert_eq!(f.frames, 96_000 - 1_920);
        f.push(&vec![0.1; 480 * CHANNELS]);
        f.fill(Duration::from_millis(2_010));
        assert_eq!(f.frames, 96_000 - 1_920 + 480);
    }
}

/// Live check against the running audio system: `CLIP_FORGE_LIVE_APP=<key> cargo test -- --ignored
/// live_app_capture --nocapture` while that app plays sound.
#[cfg(test)]
mod live {
    use super::*;

    #[test]
    #[ignore]
    fn live_app_capture() {
        let apps = list_apps().unwrap();
        eprintln!("apps: {apps:?}");
        let key = std::env::var("CLIP_FORGE_LIVE_APP").expect("set CLIP_FORGE_LIVE_APP");
        let app = AudioApp { key, name: "test".into(), pid: 0 };
        let got = Arc::new(Mutex::new((0usize, 0usize)));
        let g = got.clone();
        let cap = start(&app, move |s| {
            let mut g = g.lock().unwrap();
            g.0 += s.len();
            g.1 += s.iter().filter(|x| x.abs() > 1e-4).count();
        })
        .unwrap();
        thread::sleep(Duration::from_secs(3));
        drop(cap);
        let (total, loud) = *got.lock().unwrap();
        eprintln!("samples: {total}, non-silent: {loud}");
        assert!(total as f64 > 2.5 * SAMPLE_RATE as f64 * CHANNELS as f64, "track shorter than wall clock");
        assert!(loud > 0, "no audio from the app");
    }
}
