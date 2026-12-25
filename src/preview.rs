//! Clip preview for the trim panel: single frames, a filmstrip and silent playback, decoded from
//! the recorded video by FFmpeg on a worker thread and handed to the GUI as textures.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError, bounded};
use eframe::egui;

use crate::encoder::{RecordedClip, Trim, cut_filter};
use crate::ffmpeg;

/// Largest decoded preview frame, twice the size it is drawn at so it stays sharp on HiDPI.
const MAX_FRAME: (u32, u32) = (640, 360);
const MAX_THUMB: (u32, u32) = (160, 80);
/// Pictures in the filmstrip, spread evenly over the clip.
pub const THUMBS: usize = 14;
const MAX_FPS: u32 = 30;

enum Request {
    /// Show the frame at this time.
    Frame { at: f64, cover: String },
    Play { run: u64, kept: Vec<Trim>, speed: f64, cover: String },
}

struct Picture {
    size: (u32, u32),
    rgba: Vec<u8>,
}

enum Event {
    Frame(Picture),
    /// A playback frame and its position in the clip.
    Playing { run: u64, at: f64, picture: Picture },
    Ended { run: u64 },
    Thumb(usize, Picture),
}

/// GUI side of the preview worker. Requests replace each other, so dragging a trim handle only
/// ever decodes the latest position.
pub struct Preview {
    requests: Sender<Request>,
    /// The worker's end, used to drop a request it has not picked up yet.
    stale: Receiver<Request>,
    events: Receiver<Event>,
    worker: JoinHandle<()>,
    pub frame: Option<egui::TextureHandle>,
    pub thumbs: Vec<Option<egui::TextureHandle>>,
    /// Playback position in seconds while playing.
    pub position: Option<f64>,
    run: u64,
    /// Time of the single frame shown last.
    shown: f64,
    /// [`cover_filter`](crate::encoder::cover_filter) for the hidden parts, so the preview shows
    /// what will be saved.
    cover: String,
}

impl Preview {
    pub fn spawn(ctx: &egui::Context, ffmpeg: PathBuf, clip: &RecordedClip) -> Self {
        let (req_tx, req_rx) = bounded(1);
        let (ev_tx, ev_rx) = bounded(2);
        let stale = req_rx.clone();
        let (ctx, clip) = (ctx.clone(), clip.clone());
        let worker = thread::Builder::new()
            .name("preview".into())
            .spawn(move || {
                let send = move |ev| {
                    let sent = ev_tx.send(ev).is_ok();
                    ctx.request_repaint();
                    sent
                };
                Worker { ffmpeg, clip, requests: req_rx, send }.run();
            })
            .expect("spawn preview thread");
        let preview = Self {
            requests: req_tx,
            stale,
            events: ev_rx,
            worker,
            frame: None,
            thumbs: vec![None; THUMBS],
            position: None,
            run: 0,
            shown: 0.0,
            cover: String::new(),
        };
        preview.request(Request::Frame { at: 0.0, cover: String::new() });
        preview
    }

    fn request(&self, mut req: Request) {
        while let Err(TrySendError::Full(back)) = self.requests.try_send(req) {
            let _ = self.stale.try_recv();
            req = back;
        }
    }

    /// Show the frame at `secs`, ending any playback.
    pub fn show(&mut self, secs: f64) {
        self.position = None;
        self.shown = secs;
        self.request(Request::Frame { at: secs, cover: self.cover.clone() });
    }

    /// Hide parts of the picture from now on. True when that changes anything.
    pub fn set_cover(&mut self, cover: String) -> bool {
        let changed = self.cover != cover;
        self.cover = cover;
        if changed && !self.is_playing() {
            self.show(self.shown);
        }
        changed
    }

    /// Play the `kept` parts one after the other.
    pub fn play(&mut self, kept: Vec<Trim>, speed: f64) {
        let Some(first) = kept.first() else { return };
        self.run += 1;
        self.position = Some(first.start);
        self.request(Request::Play { run: self.run, kept, speed, cover: self.cover.clone() });
    }

    /// The moment of the clip that is shown.
    pub fn time(&self) -> f64 {
        self.position.unwrap_or(self.shown)
    }

    pub fn is_playing(&self) -> bool {
        self.position.is_some()
    }

    /// Take over finished pictures. Returns true when playback has just run to its end.
    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        let mut ended = false;
        while let Ok(ev) = self.events.try_recv() {
            match ev {
                Event::Frame(p) => self.set_frame(ctx, p),
                Event::Playing { run, at, picture } if run == self.run && self.is_playing() => {
                    self.position = Some(at);
                    self.set_frame(ctx, picture);
                }
                Event::Ended { run } if run == self.run && self.is_playing() => {
                    self.position = None;
                    ended = true;
                }
                Event::Playing { .. } | Event::Ended { .. } => {}
                Event::Thumb(i, p) => {
                    self.thumbs[i] =
                        Some(ctx.load_texture(format!("thumb-{i}"), image(p), egui::TextureOptions::LINEAR));
                }
            }
        }
        ended
    }

    fn set_frame(&mut self, ctx: &egui::Context, p: Picture) {
        let img = image(p);
        match &mut self.frame {
            Some(t) => t.set(img, egui::TextureOptions::LINEAR),
            None => self.frame = Some(ctx.load_texture("clip-preview", img, egui::TextureOptions::LINEAR)),
        }
    }

    /// Stop the worker and wait until it has let go of the video file, which Windows cannot
    /// delete while it is open. Blocks for up to one frame decode.
    pub fn close(self) {
        let Self { requests, stale, events, worker, .. } = self;
        drop((requests, stale, events));
        let _ = worker.join();
    }
}

fn image(p: Picture) -> egui::ColorImage {
    egui::ColorImage::from_rgba_unmultiplied([p.size.0 as usize, p.size.1 as usize], &p.rgba)
}

struct Worker<F: Fn(Event) -> bool> {
    ffmpeg: PathBuf,
    clip: RecordedClip,
    requests: Receiver<Request>,
    /// Hands an event to the GUI; false once it has gone away.
    send: F,
}

impl<F: Fn(Event) -> bool> Worker<F> {
    fn run(self) {
        let mut thumb = 0;
        let mut next: Option<Request> = None;
        loop {
            // Requests go first; the filmstrip fills in while there are none.
            let req = match next.take() {
                Some(r) => r,
                None if thumb < THUMBS => match self.requests.try_recv() {
                    Ok(r) => r,
                    Err(TryRecvError::Disconnected) => return,
                    Err(TryRecvError::Empty) => {
                        let at = self.clip.duration * (thumb as f64 + 0.5) / THUMBS as f64;
                        if let Ok(p) = self.grab(at, MAX_THUMB, "")
                            && !(self.send)(Event::Thumb(thumb, p))
                        {
                            return;
                        }
                        thumb += 1;
                        continue;
                    }
                },
                None => match self.requests.recv() {
                    Ok(r) => r,
                    Err(_) => return,
                },
            };
            match req {
                Request::Frame { at, cover } => {
                    if let Ok(p) = self.grab(at, MAX_FRAME, &cover)
                        && !(self.send)(Event::Frame(p))
                    {
                        return;
                    }
                }
                Request::Play { run, kept, speed, cover } => match self.play(run, &kept, speed, &cover) {
                    Ok(Playback::Ended) => {
                        if !(self.send)(Event::Ended { run }) {
                            return;
                        }
                    }
                    Ok(Playback::Interrupted(r)) => next = Some(r),
                    Ok(Playback::Closed) => return,
                    Err(_) => {
                        if !(self.send)(Event::Ended { run }) {
                            return;
                        }
                    }
                },
            }
        }
    }

    fn spawn(&self, args: Vec<String>) -> Result<Child> {
        ffmpeg::command(&self.ffmpeg)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("launching ffmpeg for the preview")
    }

    fn grab(&self, at: f64, max: (u32, u32), cover: &str) -> Result<Picture> {
        let size = fit_within((self.clip.width, self.clip.height), max);
        let mut child = self.spawn(frame_args(&self.clip.video, at, self.clip.fps, size, cover))?;
        let picture = read_picture(&mut child, size);
        let _ = child.kill();
        let _ = child.wait();
        picture
    }

    fn play(&self, run: u64, kept: &[Trim], speed: f64, cover: &str) -> Result<Playback> {
        let size = fit_within((self.clip.width, self.clip.height), MAX_FRAME);
        let fps = self.clip.fps.clamp(1, MAX_FPS);
        let mut child = self.spawn(play_args(&self.clip, kept, speed, fps, size, cover))?;
        let outcome = self.play_frames(&mut child, run, kept, speed / f64::from(fps), size);
        let _ = child.kill();
        let _ = child.wait();
        Ok(outcome)
    }

    /// `step` is how far every shown frame moves on in the kept parts.
    fn play_frames(&self, child: &mut Child, run: u64, kept: &[Trim], step: f64, size: (u32, u32)) -> Playback {
        let interval = Duration::from_secs(1) / self.clip.fps.clamp(1, MAX_FPS);
        let mut due: Option<Instant> = None;
        for i in 0u32.. {
            let picture = read_picture(child, size);
            // Start the clock at the first frame; after a stall, continue from now rather than
            // rushing to catch up.
            let at = due.map_or_else(Instant::now, |d| d.max(Instant::now() - interval));
            match self.requests.recv_deadline(at) {
                Ok(r) => return Playback::Interrupted(r),
                Err(RecvTimeoutError::Disconnected) => return Playback::Closed,
                Err(RecvTimeoutError::Timeout) => {}
            }
            // Checked after the wait, so the last frame stays up for its full interval too.
            let Ok(picture) = picture else { return Playback::Ended };
            due = Some(at + interval);
            let at = clip_time(kept, f64::from(i) * step);
            if !(self.send)(Event::Playing { run, at, picture }) {
                return Playback::Closed;
            }
        }
        Playback::Ended
    }
}

enum Playback {
    Ended,
    Interrupted(Request),
    Closed,
}

/// Where in the clip `secs` of playing the kept parts lead.
fn clip_time(kept: &[Trim], mut secs: f64) -> f64 {
    for part in kept {
        // Half a thousandth less, as the times are sums of rounded ones.
        if secs < part.len() - 5e-4 {
            return part.start + secs;
        }
        secs = (secs - part.len()).max(0.0);
    }
    kept.last().map_or(0.0, |k| k.end)
}

fn read_picture(child: &mut Child, size: (u32, u32)) -> Result<Picture> {
    let mut rgba = vec![0; size.0 as usize * size.1 as usize * 4];
    child.stdout.as_mut().context("no ffmpeg output")?.read_exact(&mut rgba)?;
    Ok(Picture { size, rgba })
}

/// Largest size with the aspect ratio of `size` inside `max`, never enlarged.
fn fit_within(size: (u32, u32), max: (u32, u32)) -> (u32, u32) {
    let (w, h) = (f64::from(size.0.max(1)), f64::from(size.1.max(1)));
    let scale = (f64::from(max.0) / w).min(f64::from(max.1) / h).min(1.0);
    (((w * scale).round() as u32).max(1), ((h * scale).round() as u32).max(1))
}

/// Seek half a frame early: FFmpeg shows the first frame at or after the seek point, so rounding
/// can neither skip the wanted frame nor run past the last one.
fn seek_point(secs: f64, fps: u32) -> String {
    format!("{:.4}", (secs - 0.5 / f64::from(fps.max(1))).max(0.0))
}

fn raw_output(filter: String) -> Vec<String> {
    ["-vf", &filter, "-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"].map(String::from).to_vec()
}

fn seek_input(video: &Path, at: f64, fps: u32) -> Vec<String> {
    let mut a = ["-hide_banner", "-loglevel", "error", "-ss"].map(String::from).to_vec();
    a.extend([seek_point(at, fps), "-i".into(), video.display().to_string()]);
    a
}

fn frame_args(video: &Path, at: f64, fps: u32, (w, h): (u32, u32), cover: &str) -> Vec<String> {
    let mut a = seek_input(video, at, fps);
    a.extend(["-frames:v".into(), "1".into()]);
    a.extend(raw_output(format!("{cover}scale={w}:{h}")));
    a
}

fn play_args(
    clip: &RecordedClip,
    kept: &[Trim],
    speed: f64,
    fps: u32,
    (w, h): (u32, u32),
    cover: &str,
) -> Vec<String> {
    let mut a = seek_input(&clip.video, kept.first().map_or(0.0, |k| k.start), clip.fps);
    let cut = cut_filter(kept, clip.fps);
    let frames = (kept.iter().map(|k| k.len()).sum::<f64>() * f64::from(fps) / speed).round().max(1.0) as u64;
    a.extend(["-frames:v".into(), frames.to_string()]);
    a.extend(raw_output(format!("{cut}{cover}setpts=(PTS-STARTPTS)/{speed},fps={fps}:round=up,scale={w}:{h}")));
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::Quality;

    #[test]
    fn preview_keeps_aspect_and_never_enlarges() {
        assert_eq!(fit_within((2560, 1440), MAX_FRAME), (640, 360));
        assert_eq!(fit_within((1080, 1920), MAX_FRAME), (203, 360));
        assert_eq!(fit_within((100, 50), MAX_FRAME), (100, 50));
        assert_eq!(fit_within((4000, 16), MAX_FRAME), (640, 3));
        assert_eq!(fit_within((9000, 2), MAX_FRAME), (640, 1));
    }

    #[test]
    fn seeks_half_a_frame_early() {
        assert_eq!(seek_point(0.0, 30), "0.0000");
        assert_eq!(seek_point(1.0, 50), "0.9900");
    }

    /// A clip whose frame `i` is a solid grey of `i * 8` (skipped without ffmpeg).
    fn test_clip(name: &str, frames: u32) -> Option<(PathBuf, RecordedClip)> {
        use crate::capture::CaptureEvent;
        let ff = ffmpeg::locate().ok()?;
        let dir = std::env::temp_dir().join(format!("clip-forge-preview-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("video.mp4");
        let (tx, rx) = bounded(3);
        let enc = crate::encoder::spawn_live_encoder(ff.clone(), 30, Quality::High, video.clone(), Default::default(), rx);
        tx.send(CaptureEvent::Started { width: 64, height: 36 }).unwrap();
        for i in 0..frames {
            let v = (i * 8) as u8;
            let data = [v, v, v, 255].repeat(64 * 36);
            tx.send(CaptureEvent::Frame(std::sync::Arc::new(data))).unwrap();
        }
        drop(tx);
        let (width, height) = enc.join().unwrap().unwrap();
        let clip = RecordedClip {
            temp_dir: dir,
            video,
            video_bytes: 0,
            audio: Vec::new(),
            width,
            height,
            fps: 30,
            duration: f64::from(frames) / 30.0,
            quality: Quality::High,
        };
        Some((ff, clip))
    }

    fn worker(ffmpeg: PathBuf, clip: RecordedClip) -> Worker<impl Fn(Event) -> bool> {
        let (_, requests) = bounded(1);
        Worker { ffmpeg, clip, requests, send: |_| true }
    }

    #[test]
    fn grabs_the_exact_frame_including_the_last() {
        let Some((ff, clip)) = test_clip("grab", 30) else { return };
        let w = worker(ff, clip.clone());
        for i in [0u32, 1, 15, 29] {
            let p = w.grab(f64::from(i) / 30.0, MAX_FRAME, "").unwrap();
            assert_eq!(p.size, (64, 36));
            let got = i32::from(p.rgba[0]);
            assert!((got - i as i32 * 8).abs() <= 3, "frame {i}: grey {got}");
        }
        clip.discard();
    }

    #[test]
    fn hidden_parts_are_hidden_in_the_preview_too() {
        use crate::encoder::{Cover, Crop, cover_filter};
        let Some((ff, clip)) = test_clip("cover", 30) else { return };
        let w = worker(ff, clip.clone());
        let cover = cover_filter(&[Crop { x: 0, y: 0, width: 32, height: 36 }], Cover::Solid, clip.height);
        let p = w.grab(20.0 / 30.0, MAX_FRAME, &cover).unwrap();
        let grey = |x: usize| p.rgba[(18 * 64 + x) * 4];
        assert!(grey(10) < 8 && grey(50) > 150, "{} {}", grey(10), grey(50));
        clip.discard();
    }

    #[test]
    fn playback_shows_every_kept_frame_and_no_other() {
        let Some((ff, clip)) = test_clip("frames", 30) else { return };
        let (tx, shown) = crossbeam_channel::unbounded();
        let (_open, requests) = bounded(1);
        let send = move |ev| tx.send(ev).is_ok();
        let w = Worker { ffmpeg: ff, clip: clip.clone(), requests, send };
        let play = |kept: Vec<Trim>, speed| {
            assert!(matches!(w.play(1, &kept, speed, ""), Ok(Playback::Ended)));
            let frames = shown.try_iter().map(|ev| match ev {
                Event::Playing { picture, .. } => (i32::from(picture.rgba[0]) + 4) / 8,
                _ => panic!("unexpected event"),
            });
            frames.collect::<Vec<_>>()
        };
        let part = |a: u32, b: u32| Trim { start: f64::from(a) / 30.0, end: f64::from(b) / 30.0 };
        let whole = || vec![part(6, 18)];
        assert_eq!(play(whole(), 1.0), (6..18).collect::<Vec<_>>());
        assert_eq!(play(whole(), 2.0), [6, 8, 10, 12, 14, 16]);
        let pieces = || vec![part(6, 9), part(14, 16), part(20, 23)];
        assert_eq!(play(pieces(), 1.0), [6, 7, 8, 14, 15, 20, 21, 22]);
        assert_eq!(play(pieces(), 2.0), [6, 8, 15, 21]);
        assert_eq!(play(whole(), 0.5), (12..36).map(|i| i / 2).collect::<Vec<_>>());
        clip.discard();
    }

    #[test]
    fn the_position_jumps_over_what_is_cut_out() {
        let kept = [Trim { start: 1.0, end: 2.0 }, Trim { start: 5.0, end: 6.0 }];
        let at = |secs| (clip_time(&kept, secs) * 1000.0).round() / 1000.0;
        assert_eq!([at(0.0), at(0.5), at(1.0), at(1.5), at(9.0)], [1.0, 1.5, 5.0, 5.5, 6.0]);
    }

    #[test]
    fn preview_fills_the_strip_plays_the_kept_range_and_closes() {
        let Some((ff, clip)) = test_clip("play", 30) else { return };
        let ctx = egui::Context::default();
        let mut p = Preview::spawn(&ctx, ff, &clip);
        let range = Trim { start: 0.2, end: 0.6 };
        let deadline = Instant::now() + Duration::from_secs(60);
        while p.frame.is_none() || p.thumbs.iter().any(Option::is_none) {
            assert!(Instant::now() < deadline, "filmstrip never completed");
            p.poll(&ctx);
            thread::sleep(Duration::from_millis(5));
        }
        p.play(vec![range], 1.0);
        let mut seen = Vec::new();
        while !p.poll(&ctx) {
            assert!(Instant::now() < deadline, "playback never ended");
            if p.position != seen.last().copied() {
                seen.extend(p.position);
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert!(!p.is_playing());
        assert!(seen.is_sorted() && seen.iter().all(|t| (0.2..=0.6).contains(t)), "{seen:?}");
        assert!(*seen.last().unwrap() > 0.5, "stopped early: {seen:?}");

        // A new request interrupts playback, and closing mid-play does not hang.
        p.play(vec![Trim { start: 0.0, end: 1.0 }], 4.0);
        p.show(0.5);
        assert!(!p.is_playing());
        p.play(vec![Trim { start: 0.0, end: 1.0 }], 1.0);
        p.close();
        clip.discard();
    }
}
