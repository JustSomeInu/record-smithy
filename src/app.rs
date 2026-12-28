//! Application state and the recording lifecycle. All blocking work (device opening, capture,
//! encoding, finalizing, exporting, file dialogs) runs on worker threads; the GUI thread only
//! polls channels.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded, unbounded};
use eframe::egui;
use image::RgbaImage;

use crate::app_audio::{self, AudioApp};
use crate::camera::{self, Camera};
use crate::audio::{self, AudioInput, AudioSource, InputDeviceInfo, LevelMeter, PendingTrack, Recycled};
use crate::capture::{
    self, CaptureStats, CaptureTarget, MonitorInfo, Overlays, Region, SessionControl, WindowInfo,
};
use crate::clicks::{self, Clicks};
use crate::encoder::{self, Edit, OutputFormat, Quality, RecordedClip};
use crate::finish::{self, SleepStep, SleepTimer};
use crate::hotkeys::{Action, Hotkeys};
use crate::i18n::{self, key, num, t, tf};
use crate::marks::{Marker, Shape};
use crate::preview::Preview;
use crate::settings::Options;
use crate::undo::Undo;
use crate::shot::{Shot, Taken};
use crate::{clipboard, ffmpeg, ocr, recent, report, settings, suite, ui};

/// This app's name among the apps of the suite, and the ones it hands clips and screenshots to.
const SUITE_ID: &str = "clip-forge";
const CLIPS_TO: [&str; 2] = ["cut-forge", "handbrake-gui"];
const SHOTS_TO: [&str; 2] = ["img-forge", "pdf-anvil"];

/// Those of `apps` that are meant for a saved file and open it.
fn meant_for(apps: &[suite::Entry], file: &Path) -> Vec<suite::Entry> {
    let kind = file.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
    let wanted: &[&str] = match kind.as_str() {
        "mp4" => &CLIPS_TO,
        "png" | "jpg" => &SHOTS_TO,
        _ => return Vec::new(),
    };
    apps.iter().filter(|a| wanted.contains(&a.id.as_str()) && a.opens.contains(&kind)).cloned().collect()
}

/// What the worker that reads the text of a screenshot has to tell.
enum Reading {
    /// How much of the text recognition is downloaded, in percent.
    Loading(u64),
    Started,
    /// The number of lines that were copied.
    Done(Result<usize>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    Monitor,
    Window,
    Region,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusKind {
    Info,
    Ok,
    Error,
}

pub struct Status {
    pub text: String,
    pub kind: StatusKind,
}

/// State of the region selection overlay.
pub struct RegionSelect {
    pub monitor: MonitorInfo,
    pub texture: egui::TextureHandle,
    /// Size of the captured screenshot, i.e. the pixel space regions are expressed in.
    pub image_size: [u32; 2],
    /// Drag start/end in overlay coordinates.
    pub drag: Option<(egui::Pos2, egui::Pos2)>,
}

pub enum OverlayAction {
    None,
    Confirm(Region),
    Cancel,
}

pub struct Recording {
    capture: JoinHandle<Result<CaptureStats>>,
    encoder: JoinHandle<Result<(u32, u32)>>,
    system: Option<AudioInput>,
    temp_dir: PathBuf,
    video: PathBuf,
    fps: u32,
    quality: Quality,
    /// Size of the video file so far, kept up to date by the encoder.
    written: Arc<AtomicU64>,
    has_audio: bool,
    started: Instant,
    paused_total: Duration,
    paused_at: Option<Instant>,
    /// Problems that did not stop the recording, repeated when it is over.
    warnings: Vec<String>,
}

impl Recording {
    pub fn elapsed(&self) -> Duration {
        let paused = self.paused_total + self.paused_at.map_or(Duration::ZERO, |p| p.elapsed());
        self.started.elapsed().saturating_sub(paused)
    }
    /// Rough size of the MP4 if stopped now; `None` until ffmpeg has written something.
    pub fn estimated_bytes(&self) -> Option<u64> {
        // ffmpeg opens the file with a few header bytes well before the first frames land in it.
        let video = Some(self.written.load(Ordering::Relaxed)).filter(|b| *b > 1000)?;
        let secs = self.elapsed().as_secs_f64();
        Some(encoder::estimate_mp4_bytes(video, secs, secs, self.has_audio))
    }
    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }
}

/// What dragging on the preview does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EditTool {
    #[default]
    Crop,
    Hide,
    Mark(Shape),
}

pub struct Review {
    pub clip: RecordedClip,
    pub edit: Edit,
    pub preview: Preview,
    pub tool: EditTool,
    /// The hidden part last touched, as an index into `edit.hidden`.
    pub selected: Option<usize>,
    /// The cut piece last touched, as an index into `edit.cuts`.
    pub cut: Option<usize>,
    pub marker: Marker,
    pub history: Undo<Edit>,
}

impl Review {
    /// Delete the temporary recording once the preview has released it.
    fn discard(self) {
        self.preview.close();
        self.clip.discard();
    }
}

pub struct Prepared {
    temp_dir: PathBuf,
    system: Option<AudioInput>,
    /// `Some(Err)` when the camera was wanted but cannot be used.
    camera: Option<Result<Camera>>,
}

pub struct Finalized {
    clip: Result<RecordedClip>,
    warning: Option<String>,
    mic_buffer: Option<Recycled>,
}

pub enum Phase {
    Idle,
    /// Waiting until the deadline before recording starts or the screenshot is taken.
    Countdown(Instant),
    Starting(Receiver<Result<Prepared>>),
    Recording(Box<Recording>),
    Finalizing(Receiver<Finalized>),
    Review(Review),
    /// Taking a screenshot, with this window out of the way.
    Shooting(Receiver<Result<Taken>>),
    Shot(Box<Shot>),
    /// Like `Exporting`, for a screenshot.
    ShotSaving(Box<Shot>, Receiver<Result<Option<PathBuf>>>),
    /// Save dialog and export in progress. `Ok(None)` means the dialog was cancelled.
    Exporting(Review, Receiver<Result<Option<PathBuf>>>),
}

struct Enumeration {
    monitors: Option<Vec<MonitorInfo>>,
    windows: Option<Vec<WindowInfo>>,
    mics: Vec<InputDeviceInfo>,
    /// `None` when not queried (Sys Audio off): keep the previous list.
    apps: Option<Result<Vec<AudioApp>, String>>,
}

pub struct ClipForgeApp {
    pub mode: CaptureMode,
    pub monitors: Vec<MonitorInfo>,
    pub monitor_id: Option<u32>,
    pub windows: Vec<WindowInfo>,
    pub window_id: Option<u32>,
    pub region: Option<Region>,
    pub region_select: Option<RegionSelect>,
    screenshot_rx: Option<Receiver<Result<(MonitorInfo, RgbaImage)>>>,

    pub mic_on: bool,
    pub mic_devices: Vec<InputDeviceInfo>,
    pub mic_device: Option<String>,
    mic: Option<AudioInput>,
    mic_rx: Option<Receiver<Result<AudioInput>>>,
    pub meter: LevelMeter,
    pub sys_audio_on: bool,
    /// `None` records all desktop audio; `Some` records only that application.
    pub sys_audio_app: Option<AudioApp>,
    /// Applications offered by the Sys Audio source picker, or why none can be listed.
    pub audio_apps: Result<Vec<AudioApp>, String>,

    pub format: OutputFormat,
    pub fps: u32,
    pub quality: Quality,
    /// Seconds to wait between pressing Record and capturing; `0` starts right away.
    pub countdown: u32,
    /// What the running countdown leads to is a screenshot.
    shot_next: bool,
    pub ffmpeg: Result<PathBuf, String>,

    /// Saved clips, newest first.
    pub recent: Vec<PathBuf>,
    /// File sizes for `recent`, `None` for a missing file. Empty until looked up.
    pub recent_sizes: Vec<Option<u64>>,
    sizes_rx: Option<Receiver<Vec<Option<u64>>>>,
    /// Folder of the last saved clip, where the next save dialog starts.
    last_dir: Option<PathBuf>,
    /// Outcomes of opening, copying or sending a clip.
    notes: (Sender<Result<String>>, Receiver<Result<String>>),
    /// The text of a screenshot is being read.
    reading: Option<Receiver<Reading>>,
    /// The clip saved last, until it is put away or a new recording starts.
    pub saved: Option<PathBuf>,
    /// Installed apps an MP4 can be sent to.
    targets: Vec<suite::Entry>,
    targets_rx: Option<Receiver<Vec<suite::Entry>>>,

    pub options: Options,
    /// Put the computer to sleep after saving; on purpose not remembered.
    pub sleep_after: bool,
    sleep: Option<SleepTimer>,
    hotkeys: Option<Hotkeys>,
    /// Why the hotkeys do not work, or which keys the desktop gave them.
    pub hotkey_note: Option<Result<String, String>>,
    /// The hotkey waiting for the user to press its new keys.
    pub picking_keys: Option<Action>,
    /// Like the microphone, never on when the app starts.
    pub camera_on: bool,
    pub cameras: Vec<camera::Device>,
    cameras_rx: Option<Receiver<Vec<camera::Device>>>,
    /// Still to be done: check that the restored window is on a connected monitor.
    check_place: bool,
    /// eframe's record of the window place, from when it was last visible.
    window_place: Option<String>,
    minimized: bool,

    control: Arc<SessionControl>,
    pub phase: Phase,
    pub status: Option<Status>,
    enum_rx: Receiver<Enumeration>,
    /// Tells the enumerator to list audio apps; only while Sys Audio is on, because listing them
    /// on macOS asks for the Screen Recording permission.
    want_apps: Arc<AtomicBool>,
    /// A newer version, once GitHub told of one.
    pub newer: Option<String>,
    newer_rx: Option<Receiver<String>>,
}

impl ClipForgeApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        ui::apply_theme(&cc.egui_ctx);
        let ffmpeg = ffmpeg::locate().map_err(|e| e.to_string());
        let status = ffmpeg.as_ref().err().map(|e| Status {
            text: e.lines().next().unwrap_or_default().to_string(),
            kind: StatusKind::Error,
        });
        let want_apps = Arc::new(AtomicBool::new(false));
        let recent = settings::load_recent();
        let last_dir = recent.first().and_then(|p| p.parent()).filter(|d| d.is_dir()).map(Path::to_path_buf);
        let options = settings::load_options();
        i18n::set(options.language);
        let mut app = Self {
            mode: if options.window_mode { CaptureMode::Window } else { CaptureMode::Monitor },
            monitors: Vec::new(),
            monitor_id: None,
            windows: Vec::new(),
            window_id: None,
            region: None,
            region_select: None,
            screenshot_rx: None,
            mic_on: false,
            mic_devices: Vec::new(),
            mic_device: None,
            mic: None,
            mic_rx: None,
            meter: LevelMeter::default(),
            sys_audio_on: false,
            sys_audio_app: None,
            audio_apps: Ok(Vec::new()),
            format: OutputFormat::Mp4,
            fps: 30,
            quality: settings::load_quality().unwrap_or_default(),
            countdown: settings::load_countdown().unwrap_or_default(),
            shot_next: false,
            ffmpeg,
            recent,
            recent_sizes: Vec::new(),
            sizes_rx: None,
            last_dir,
            notes: unbounded(),
            reading: None,
            saved: None,
            targets: Vec::new(),
            targets_rx: None,
            options,
            sleep_after: false,
            sleep: None,
            hotkeys: None,
            hotkey_note: None,
            picking_keys: None,
            camera_on: false,
            cameras: Vec::new(),
            cameras_rx: None,
            check_place: cfg!(target_os = "linux") && !crate::hotkeys::is_wayland(),
            minimized: false,
            window_place: cc.storage.and_then(|s| s.get_string(WINDOW_KEY)),
            control: Arc::new(SessionControl::default()),
            phase: Phase::Idle,
            status,
            enum_rx: spawn_enumerator(cc.egui_ctx.clone(), want_apps.clone()),
            want_apps,
            newer: None,
            newer_rx: None,
        };
        app.apply_hotkeys(&cc.egui_ctx);
        app.look_for_update(&cc.egui_ctx);
        // So that Smithy Hub finds this app. It opens no files.
        if let Some(dir) = settings::suite_dir().filter(|_| !cfg!(debug_assertions)) {
            let _ = suite::register(&dir, SUITE_ID, "Record Smithy", env!("CARGO_PKG_VERSION"), &[]);
        }
        app
    }

    // ---------------------------------------------------------------- status

    pub fn info(&mut self, text: impl Into<String>) {
        self.status = Some(Status { text: text.into(), kind: StatusKind::Info });
    }
    pub fn ok(&mut self, text: impl Into<String>) {
        self.status = Some(Status { text: text.into(), kind: StatusKind::Ok });
    }
    pub fn error(&mut self, err: impl std::fmt::Display) {
        self.status = Some(Status { text: format!("{err:#}"), kind: StatusKind::Error });
    }

    // ---------------------------------------------------------------- queries

    pub fn is_idle(&self) -> bool {
        matches!(self.phase, Phase::Idle)
    }
    pub fn recording(&self) -> Option<&Recording> {
        match &self.phase {
            Phase::Recording(r) => Some(r),
            _ => None,
        }
    }
    /// Whole seconds left before recording starts, while counting down.
    pub fn countdown_left(&self) -> Option<u32> {
        match self.phase {
            Phase::Countdown(at) => Some(secs_left(at.saturating_duration_since(Instant::now()))),
            _ => None,
        }
    }
    pub fn mic_starting(&self) -> bool {
        self.mic_rx.is_some()
    }

    /// Why Record is unavailable, if it is.
    pub fn record_blocker(&self) -> Option<&'static str> {
        if !self.is_idle() {
            return Some(key("busy"));
        }
        if self.ffmpeg.is_err() {
            return Some(key("ffmpeg not found"));
        }
        if self.mic_on && self.mic_rx.is_some() {
            return Some(key("microphone starting"));
        }
        self.source_blocker()
    }

    /// Why no screenshot can be taken, if so. It needs neither ffmpeg nor the microphone.
    pub fn shot_blocker(&self) -> Option<&'static str> {
        if self.is_idle() { self.source_blocker() } else { Some(key("busy")) }
    }

    fn source_blocker(&self) -> Option<&'static str> {
        match self.mode {
            CaptureMode::Monitor if self.monitor_id.is_none() => Some(key("no monitor selected")),
            CaptureMode::Window if self.window_id.is_none() => Some(key("no window selected")),
            CaptureMode::Region if self.region.is_none() => Some(key("no region selected")),
            _ => None,
        }
    }

    fn target(&self) -> Result<CaptureTarget> {
        Ok(match self.mode {
            CaptureMode::Monitor => {
                CaptureTarget::Monitor(self.monitor_id.ok_or_else(|| anyhow!("select a monitor"))?)
            }
            CaptureMode::Window => {
                CaptureTarget::Window(self.window_id.ok_or_else(|| anyhow!("select a window"))?)
            }
            CaptureMode::Region => {
                CaptureTarget::Region(self.region.ok_or_else(|| anyhow!("select a region"))?)
            }
        })
    }

    // ---------------------------------------------------------------- polling

    fn poll(&mut self, ctx: &egui::Context) {
        self.want_apps.store(self.sys_audio_on, Ordering::Relaxed);
        while let Ok(e) = self.enum_rx.try_recv() {
            self.apply_enumeration(e);
            self.check_place(ctx);
        }
        self.poll_mic();
        self.poll_screenshot(ctx);
        if let Some(sizes) = self.sizes_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.recent_sizes = sizes;
            self.sizes_rx = None;
        }
        if let Some(targets) = self.targets_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.targets = targets;
            self.targets_rx = None;
        }
        if let Some(version) = self.newer_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            (self.newer, self.newer_rx) = (Some(version), None);
        }
        if let Some(cameras) = self.cameras_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.cameras = cameras;
            self.cameras_rx = None;
        }
        match self.notes.1.try_recv() {
            Ok(Ok(note)) => self.ok(note),
            Ok(Err(e)) => self.error(e),
            Err(_) => {}
        }
        self.poll_reading();
    }

    fn poll_reading(&mut self) {
        while let Some(rx) = &self.reading {
            match rx.try_recv() {
                Ok(Reading::Loading(percent)) => self.info(format!("Downloading the text recognition, only this once… {percent}%")),
                Ok(Reading::Started) => self.info("Reading the text…"),
                Ok(Reading::Done(result)) => {
                    self.reading = None;
                    match result {
                        Ok(0) => self.info("No text found in the picture"),
                        Ok(1) => self.ok("Text copied (1 line)"),
                        Ok(lines) => self.ok(format!("Text copied ({lines} lines)")),
                        Err(e) => self.error(e),
                    }
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.reading = None;
                    self.error(anyhow!("The text could not be read"));
                }
            }
        }
    }

    /// X11 window managers may leave a restored window where a monitor used to be. (On Windows and
    /// macOS eframe takes care of that; on Wayland the compositor places windows.)
    fn check_place(&mut self, ctx: &egui::Context) {
        if !self.check_place || self.monitors.is_empty() {
            return;
        }
        let (rect, scale) = ctx.input(|i| (i.viewport().outer_rect, i.pixels_per_point()));
        let Some(rect) = rect else { return };
        self.check_place = false;
        let monitors: Vec<egui::Rect> = self
            .monitors
            .iter()
            .map(|m| {
                let min = egui::pos2(m.x as f32, m.y as f32) * m.scale_factor;
                egui::Rect::from_min_size(min, egui::vec2(m.width as f32, m.height as f32) * m.scale_factor)
            })
            .collect();
        if let Some(to) = visible_place(rect * scale, &monitors) {
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(to / scale));
        }
    }

    fn apply_enumeration(&mut self, e: Enumeration) {
        if let Some(monitors) = e.monitors {
            if !self.monitor_id.is_some_and(|id| monitors.iter().any(|m| m.id == id)) {
                self.monitor_id = monitors
                    .iter()
                    .find(|m| m.label.contains("(Primary)"))
                    .or(monitors.first())
                    .map(|m| m.id);
            }
            self.monitors = monitors;
        }
        if let Some(windows) = e.windows {
            let recording = !self.is_idle();
            if !recording && !self.window_id.is_some_and(|id| windows.iter().any(|w| w.id == id)) {
                self.window_id = None;
            }
            self.windows = windows;
        }
        if self
            .mic_device
            .as_ref()
            .is_some_and(|id| !e.mics.iter().any(|d| &d.id == id))
        {
            self.mic_device = None;
        }
        self.mic_devices = e.mics;
        // The chosen app stays selected even when it drops out of the list (it may just have
        // paused playback); capture finds it again by its key.
        let Some(apps) = e.apps else { return };
        if let (Ok(apps), Some(sel)) = (&apps, &mut self.sys_audio_app)
            && let Some(fresh) = apps.iter().find(|a| a.key == sel.key)
        {
            *sel = fresh.clone();
        }
        self.audio_apps = apps;
    }

    fn poll_mic(&mut self) {
        let Some(rx) = &self.mic_rx else { return };
        match rx.try_recv() {
            Ok(Ok(input)) => {
                self.mic_rx = None;
                if self.mic_on {
                    self.mic = Some(input);
                } else {
                    drop_in_background(input);
                }
            }
            Ok(Err(e)) => {
                self.mic_rx = None;
                self.mic_on = false;
                self.error(e.context("Mic"));
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => self.mic_rx = None,
        }
    }

    fn poll_screenshot(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.screenshot_rx else { return };
        match rx.try_recv() {
            Ok(Ok((monitor, img))) => {
                self.screenshot_rx = None;
                let image_size = [img.width(), img.height()];
                let texture = ctx.load_texture("region-backdrop", texture_image(img), egui::TextureOptions::LINEAR);
                self.region_select = Some(RegionSelect { monitor, texture, image_size, drag: None });
            }
            Ok(Err(e)) => {
                self.screenshot_rx = None;
                self.error(e.context("Region"));
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => self.screenshot_rx = None,
        }
    }

    fn poll_phase(&mut self, ctx: &egui::Context) {
        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Countdown(at) => {
                if Instant::now() >= at {
                    if self.shot_next {
                        self.take_shot(ctx);
                    } else {
                        self.start_recording();
                    }
                } else {
                    self.phase = Phase::Countdown(at);
                }
            }
            Phase::Starting(rx) => match rx.try_recv() {
                Ok(Ok(prepared)) => {
                    if let Err(e) = self.begin_capture(prepared) {
                        self.error(e.context("Record"));
                    }
                }
                Ok(Err(e)) => self.error(e.context("Record")),
                Err(TryRecvError::Empty) => self.phase = Phase::Starting(rx),
                Err(TryRecvError::Disconnected) => self.error("recording failed to start"),
            },
            Phase::Recording(rec) => {
                let died = rec.capture.is_finished();
                self.phase = Phase::Recording(rec);
                if died {
                    // The source vanished (window closed, display unplugged): finish what we have.
                    self.stop_recording(ctx);
                }
            }
            Phase::Finalizing(rx) => match rx.try_recv() {
                Ok(done) => {
                    if let (Some(mic), Some(buf)) = (self.mic.as_mut(), done.mic_buffer) {
                        mic.recycle(buf);
                    } else if self.mic_on && self.mic.as_ref().is_some_and(|m| !m.can_record()) {
                        // The writer lost its buffer; reopen the device for the next recording.
                        self.reopen_mic();
                    }
                    match done.clip {
                        Ok(clip) => {
                            // A clip was just encoded, so ffmpeg was found; without it the preview
                            // stays empty.
                            let ffmpeg = self.ffmpeg.clone().unwrap_or_default();
                            let preview = Preview::spawn(ctx, ffmpeg, &clip);
                            let edit = Edit::new(clip.duration);
                            let secs = clip.duration;
                            self.phase = Phase::Review(Review {
                                clip,
                                history: Undo::new(edit.clone()),
                                edit,
                                preview,
                                tool: EditTool::default(),
                                selected: None,
                                cut: None,
                                marker: Marker::default(),
                            });
                            match done.warning {
                                Some(w) => self.error(w),
                                None => self.info(format!("Recorded {} — edit, then save", fmt_clock(secs))),
                            }
                        }
                        Err(e) => self.error(e),
                    }
                }
                Err(TryRecvError::Empty) => self.phase = Phase::Finalizing(rx),
                Err(TryRecvError::Disconnected) => self.error("finalizing the recording failed"),
            },
            Phase::Exporting(review, rx) => match rx.try_recv() {
                Ok(Ok(Some(path))) => {
                    thread::spawn(move || review.discard());
                    self.remember_clip(&path);
                    self.ok("Saved");
                    self.after_save(ctx, path);
                }
                Ok(Ok(None)) => self.phase = Phase::Review(review),
                Ok(Err(e)) => {
                    self.phase = Phase::Review(review);
                    self.error(e.context("Save"));
                }
                Err(TryRecvError::Empty) => self.phase = Phase::Exporting(review, rx),
                Err(TryRecvError::Disconnected) => {
                    self.phase = Phase::Review(review);
                    self.error("export failed");
                }
            },
            Phase::Shooting(rx) => {
                let taken = match rx.try_recv() {
                    Ok(taken) => taken,
                    Err(TryRecvError::Empty) => {
                        self.phase = Phase::Shooting(rx);
                        return;
                    }
                    Err(TryRecvError::Disconnected) => Err(anyhow!("no picture was taken")),
                };
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                match taken {
                    Ok(taken) => {
                        self.phase = Phase::Shot(Box::new(Shot::new(ctx, taken)));
                        self.info("Edit, then save or copy");
                    }
                    Err(e) => self.error(e.context("Screenshot")),
                }
            }
            Phase::ShotSaving(shot, rx) => match rx.try_recv() {
                Ok(Ok(Some(path))) => {
                    self.remember_clip(&path);
                    self.refresh_targets(ctx);
                    self.ok("Saved");
                    self.saved = Some(path);
                }
                Ok(Ok(None)) => self.phase = Phase::Shot(shot),
                Ok(Err(e)) => {
                    self.phase = Phase::Shot(shot);
                    self.error(e.context("Save"));
                }
                Err(TryRecvError::Empty) => self.phase = Phase::ShotSaving(shot, rx),
                Err(TryRecvError::Disconnected) => {
                    self.phase = Phase::Shot(shot);
                    self.error("export failed");
                }
            },
            other => self.phase = other,
        }
    }

    /// The "When finished" actions. Only ever called for a clip that was saved without an error.
    fn after_save(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.refresh_targets(ctx);
        if self.options.sound {
            let (tx, ctx) = (self.notes.0.clone(), ctx.clone());
            thread::spawn(move || {
                if let Err(e) = finish::play_chime() {
                    let _ = tx.send(Err(e.context("Sound")));
                    ctx.request_repaint();
                }
            });
        }
        if self.options.open_folder {
            self.open_clip(ctx, path.clone(), recent::reveal);
        }
        if self.sleep_after {
            self.sleep = Some(SleepTimer::start());
        }
        self.saved = Some(path);
    }

    /// Seconds until the computer sleeps, while that countdown runs.
    pub fn sleep_left(&self) -> Option<u32> {
        match self.sleep.as_ref()?.step(self.can_sleep()) {
            SleepStep::Wait(secs) => Some(secs),
            _ => None,
        }
    }

    fn can_sleep(&self) -> bool {
        self.is_idle() && self.region_select.is_none() && self.screenshot_rx.is_none()
    }

    pub fn cancel_sleep(&mut self) {
        if self.sleep.take().is_some() {
            self.info("The computer stays awake");
        }
    }

    fn poll_sleep(&mut self, ctx: &egui::Context) {
        let Some(timer) = &self.sleep else { return };
        match timer.step(self.can_sleep()) {
            SleepStep::Wait(_) => ctx.request_repaint_after(Duration::from_millis(200)),
            SleepStep::Drop => self.sleep = None,
            SleepStep::Sleep => {
                self.sleep = None;
                // A development build must not send the machine it is tested on to sleep.
                if cfg!(debug_assertions) {
                    self.info("Development build: not going to sleep");
                    return;
                }
                let (tx, ctx) = (self.notes.0.clone(), ctx.clone());
                thread::spawn(move || {
                    if let Err(e) = suite::sleep_now() {
                        let _ = tx.send(Err(e.into()));
                        ctx.request_repaint();
                    }
                });
            }
        }
    }

    // ---------------------------------------------------------------- options

    pub fn save_options(&self) {
        settings::save_options(&self.options);
    }

    /// Register the hotkeys as chosen, or give them back. They are also given back while new keys
    /// are being picked, as the old ones would otherwise never reach the window.
    pub fn apply_hotkeys(&mut self, ctx: &egui::Context) {
        self.hotkeys = None;
        self.hotkey_note = None;
        if !self.options.hotkeys || self.picking_keys.is_some() {
            return;
        }
        let o = &self.options;
        let mut wanted = vec![(Action::Record, o.record_keys.clone()), (Action::Pause, o.pause_keys.clone())];
        if o.shot_hotkey {
            wanted.push((Action::Shot, o.shot_keys.clone()));
        }
        match Hotkeys::register(ctx, &wanted) {
            Ok(h) => self.hotkeys = Some(h),
            Err(e) => self.hotkey_note = Some(Err(e.to_string())),
        }
    }

    fn poll_hotkeys(&mut self, ctx: &egui::Context) {
        #[cfg(target_os = "linux")]
        if let Some(news) = self.hotkeys.as_ref().and_then(|h| h.news.try_recv().ok()) {
            self.hotkey_note = Some(news.map_err(|e| e.to_string()));
        }
        while let Some(action) = self.hotkeys.as_ref().and_then(Hotkeys::pressed) {
            match (action, &self.phase) {
                (Action::Record, Phase::Idle) => self.record(),
                (Action::Record, Phase::Countdown(_)) => self.cancel_countdown(),
                (Action::Record, Phase::Recording(_)) => {
                    self.stop_recording(ctx);
                    // The clip is edited and saved in the window, so bring it back.
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                (Action::Record, Phase::Review(_)) => self.info("Save or discard this clip first"),
                (Action::Record | Action::Shot, Phase::Shot(_)) => self.info("Save or discard this screenshot first"),
                (Action::Record, _) => {}
                (Action::Shot, Phase::Idle) => self.shoot(ctx),
                (Action::Shot, Phase::Countdown(_)) if self.shot_next => self.cancel_countdown(),
                (Action::Shot, _) => {}
                (Action::Pause, _) => self.toggle_pause(),
            }
        }
    }

    pub fn set_camera(&mut self, ctx: &egui::Context, on: bool) {
        self.camera_on = on;
        if on {
            camera::ask_permission();
            self.refresh_cameras(ctx);
        }
    }

    /// Ask on a worker whether there is a newer version, if that is wanted.
    pub fn look_for_update(&mut self, ctx: &egui::Context) {
        (self.newer, self.newer_rx) = (None, None);
        if !self.options.update_notice {
            return;
        }
        let (tx, rx) = bounded(1);
        let ctx = ctx.clone();
        thread::spawn(move || {
            if let Some(version) = crate::update::check("record-smithy", env!("CARGO_PKG_VERSION")) {
                let _ = tx.send(version);
                ctx.request_repaint();
            }
        });
        self.newer_rx = Some(rx);
    }

    /// Look for cameras on a worker; does not switch any of them on.
    pub fn refresh_cameras(&mut self, ctx: &egui::Context) {
        let (tx, rx) = bounded(1);
        let (ffmpeg, ctx) = (self.ffmpeg.clone().unwrap_or_default(), ctx.clone());
        thread::spawn(move || {
            let _ = tx.send(camera::list(&ffmpeg));
            ctx.request_repaint();
        });
        self.cameras_rx = Some(rx);
    }

    /// Put a report about the current error on the clipboard.
    pub fn copy_report(&self, ctx: &egui::Context) {
        let Some(status) = self.status.as_ref().filter(|s| s.kind == StatusKind::Error) else { return };
        // Names of windows, devices and apps can be private, so they stay out.
        let mode = match self.mode {
            CaptureMode::Monitor => "monitor",
            CaptureMode::Window => "window",
            CaptureMode::Region => "region",
        };
        let monitors: Vec<String> =
            self.monitors.iter().map(|m| format!("{}×{} at {}x", m.width, m.height, m.scale_factor)).collect();
        let on = |v: bool| if v { "on" } else { "off" };
        let sound = match (&self.sys_audio_app, self.sys_audio_on) {
            (Some(_), true) => "one app",
            (_, v) => on(v),
        };
        let details = [
            ("Capture", mode.to_string()),
            ("Output", format!("{}, {} fps, {}", self.format.label(), self.fps, self.quality.label())),
            ("Monitors", monitors.join(", ")),
            ("Audio", format!("mic {}, system {sound}", on(self.mic_on))),
            (
                "Options",
                format!(
                    "clicks {}, camera {}, hotkeys {}",
                    on(self.options.clicks),
                    on(self.camera_on),
                    on(self.options.hotkeys)
                ),
            ),
            ("ffmpeg", self.ffmpeg.as_ref().map_or("not found".into(), |p| p.display().to_string())),
        ];
        let error = status.text.clone();
        self.in_background(ctx, move || {
            clipboard::copy_text(&report::build(&error, &details))?;
            Ok(t("Error report copied").into())
        });
    }

    /// Run `work` on a worker and show what it returns in the status line.
    fn in_background(&self, ctx: &egui::Context, work: impl FnOnce() -> Result<String> + Send + 'static) {
        let (tx, ctx) = (self.notes.0.clone(), ctx.clone());
        thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
    }

    // ---------------------------------------------------------------- recent clips

    fn remember_clip(&mut self, path: &Path) {
        self.last_dir = path.parent().map(Path::to_path_buf);
        recent::push(&mut self.recent, path.to_path_buf());
        self.recent_sizes.clear();
        self.sizes_rx = None;
        settings::save_recent(&self.recent);
    }

    /// Forget the list; the files stay where they are.
    pub fn clear_recent(&mut self) {
        self.recent.clear();
        self.recent_sizes.clear();
        settings::save_recent(&self.recent);
    }

    /// Look up which recent clips still exist, off the GUI thread as they may be on a slow drive.
    pub fn refresh_recent(&mut self, ctx: &egui::Context) {
        self.refresh_targets(ctx);
        let (tx, rx) = bounded(1);
        let (list, ctx) = (self.recent.clone(), ctx.clone());
        thread::spawn(move || {
            let _ = tx.send(list.iter().map(|p| std::fs::metadata(p).ok().map(|m| m.len())).collect());
            ctx.request_repaint();
        });
        self.sizes_rx = Some(rx);
    }

    /// Run [`recent::open`] or [`recent::reveal`] on a worker and report a failure.
    pub fn open_clip(&self, ctx: &egui::Context, path: PathBuf, how: recent::Action) {
        let (tx, ctx) = (self.notes.0.clone(), ctx.clone());
        thread::spawn(move || {
            if let Err(e) = how(&path) {
                let _ = tx.send(Err(e));
                ctx.request_repaint();
            }
        });
    }

    /// Put a saved clip on the clipboard as a file.
    pub fn copy_clip(&self, ctx: &egui::Context, path: PathBuf) {
        self.in_background(ctx, move || {
            clipboard::copy_file(&path)?;
            let clip = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4") || e.eq_ignore_ascii_case("gif"));
            Ok(if clip { t("Clip copied") } else { t("File copied") }.into())
        });
    }

    /// The installed apps a saved file can be sent to.
    pub fn targets_for(&self, file: &Path) -> Vec<suite::Entry> {
        meant_for(&self.targets, file)
    }

    /// Look which apps are installed, off the GUI thread.
    fn refresh_targets(&mut self, ctx: &egui::Context) {
        let Some(dir) = settings::suite_dir() else { return };
        let (tx, rx) = bounded(1);
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send(suite::installed(&dir));
            ctx.request_repaint();
        });
        self.targets_rx = Some(rx);
    }

    /// Open one of the saved files in another app of the suite.
    pub fn send_clip(&self, ctx: &egui::Context, path: PathBuf, target: &suite::Entry) {
        let Some(dir) = settings::suite_dir().filter(|_| self.recent.contains(&path)) else { return };
        let (id, name) = (target.id.clone(), target.name.clone());
        self.in_background(ctx, move || {
            suite::send(&dir, SUITE_ID, &id, &[path])?;
            Ok(tf("Opened in {}", &[&name]))
        });
    }

    // ---------------------------------------------------------------- audio

    pub fn set_mic(&mut self, on: bool) {
        if on == self.mic_on || !self.is_idle() {
            return;
        }
        self.mic_on = on;
        if on {
            self.reopen_mic();
        } else {
            if let Some(m) = self.mic.take() {
                drop_in_background(m);
            }
            self.meter.set(0.0);
        }
    }

    pub fn set_mic_device(&mut self, id: Option<String>) {
        if id == self.mic_device || !self.is_idle() {
            return;
        }
        self.mic_device = id;
        if self.mic_on {
            self.reopen_mic();
        }
    }

    fn reopen_mic(&mut self) {
        if let Some(m) = self.mic.take() {
            drop_in_background(m);
        }
        self.meter.set(0.0);
        let (tx, rx) = bounded(1);
        let source = AudioSource::Mic(self.mic_device.clone());
        let (meter, control) = (self.meter.clone(), self.control.clone());
        thread::spawn(move || {
            let _ = tx.send(AudioInput::open(source, meter, control));
        });
        self.mic_rx = Some(rx);
    }

    // ---------------------------------------------------------------- region

    pub fn begin_region_select(&mut self) {
        self.mode = CaptureMode::Region;
        if self.screenshot_rx.is_some() || self.region_select.is_some() {
            return;
        }
        let Some(monitor) = self.monitor_id.and_then(|id| self.monitors.iter().find(|m| m.id == id)).cloned()
        else {
            self.error("Region: no monitor available");
            return;
        };
        let (tx, rx) = bounded(1);
        thread::spawn(move || {
            let shot = capture::screenshot_monitor(monitor.id).map(|img| (monitor, img));
            let _ = tx.send(shot);
        });
        self.screenshot_rx = Some(rx);
    }

    fn handle_overlay(&mut self, action: OverlayAction) {
        match action {
            OverlayAction::None => {}
            OverlayAction::Confirm(r) => {
                self.region_select = None;
                self.region = Some(r);
                self.monitor_id = Some(r.monitor_id);
                self.info(format!("Region {}×{} at {}, {}", r.width, r.height, r.x, r.y));
            }
            OverlayAction::Cancel => self.region_select = None,
        }
    }

    // ---------------------------------------------------------------- transport

    /// The Record button: count down first when asked to, then record.
    pub fn record(&mut self) {
        if self.countdown == 0 || self.record_blocker().is_some() {
            self.start_recording();
            return;
        }
        self.count_down(false);
    }

    /// The Screenshot button: counts down like Record, then takes the picture.
    pub fn shoot(&mut self, ctx: &egui::Context) {
        if self.countdown == 0 || self.shot_blocker().is_some() {
            self.take_shot(ctx);
        } else {
            self.count_down(true);
        }
    }

    fn count_down(&mut self, shot: bool) {
        self.shot_next = shot;
        self.phase = Phase::Countdown(Instant::now() + Duration::from_secs(self.countdown.into()));
        self.info("Get ready…");
    }

    fn take_shot(&mut self, ctx: &egui::Context) {
        if let Some(why) = self.shot_blocker() {
            self.error(format!("Screenshot: {why}"));
            return;
        }
        let target = match self.target() {
            Ok(t) => t,
            Err(e) => return self.error(e),
        };
        self.saved = None;
        // A Wayland compositor lets no app bring back its own minimized window, so there it stays.
        let hide = !self.minimized && !crate::hotkeys::is_wayland();
        if hide {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        let (tx, rx) = bounded(1);
        let ctx = ctx.clone();
        thread::spawn(move || {
            if hide {
                // Until the window has faded away; macOS takes the longest.
                thread::sleep(Duration::from_millis(if cfg!(target_os = "macos") { 800 } else { 450 }));
            }
            let _ = tx.send(capture::take_picture(&target).map(Taken::new));
            ctx.request_repaint();
        });
        self.phase = Phase::Shooting(rx);
        self.info("Taking the picture…");
    }

    /// Put the edited screenshot on the clipboard. It stays open.
    pub fn copy_shot(&self, ctx: &egui::Context) {
        let Phase::Shot(shot) = &self.phase else { return };
        let (taken, edit) = (shot.taken.clone(), shot.edit.clone());
        self.in_background(ctx, move || {
            clipboard::copy_image(&edit.apply(&taken))?;
            Ok(t("Picture copied").into())
        });
    }

    pub fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    /// Put the text of the screenshot on the clipboard, after loading what reads it if need be.
    pub fn copy_shot_text(&mut self, ctx: &egui::Context) {
        let Phase::Shot(shot) = &self.phase else { return };
        let (taken, edit) = (shot.taken.clone(), shot.edit.clone());
        let (tx, rx) = unbounded();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let tell = |news| {
                let _ = tx.send(news);
                ctx.request_repaint();
            };
            let read = || -> Result<usize> {
                if !ocr::ready() {
                    let mut shown = None;
                    ocr::download(|done, all| {
                        let percent = done * 100 / all.max(1);
                        if shown.replace(percent) != Some(percent) {
                            tell(Reading::Loading(percent));
                        }
                    })?;
                }
                tell(Reading::Started);
                let text = ocr::read(&edit.to_read(&taken).into())?;
                if !text.is_empty() {
                    clipboard::copy_text(&text)?;
                }
                Ok(text.lines().count())
            };
            let done = read();
            tell(Reading::Done(done));
        });
        self.reading = Some(rx);
    }

    pub fn save_shot(&mut self, ctx: &egui::Context) {
        let shot = match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Shot(shot) => shot,
            other => {
                self.phase = other;
                return;
            }
        };
        let (format, ext) = (shot.format, shot.format.extension());
        let name = format!("screenshot-{}.{ext}", chrono::Local::now().format("%Y-%m-%d_%H-%M-%S"));
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(t("Save screenshot"))
            .set_file_name(&name)
            .add_filter(format.label(), &[ext]);
        if let Some(dir) = &self.last_dir {
            dialog = dialog.set_directory(dir);
        }
        let dialog = dialog.save_file();
        let (taken, edit) = (shot.taken.clone(), shot.edit.clone());
        let (tx, rx) = bounded(1);
        let ctx = ctx.clone();
        thread::spawn(move || {
            let result = (|| {
                let Some(handle) = block_on(dialog) else { return Ok(None) };
                let path = with_extension(handle.path(), ext);
                let picture = edit.apply(&taken);
                write_then_rename(&path, |out| format.write(&picture, out))?;
                Ok(Some(path))
            })();
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.phase = Phase::ShotSaving(shot, rx);
        self.info(format!("Saving {}…", format.label()));
    }

    pub fn cancel_countdown(&mut self) {
        if matches!(self.phase, Phase::Countdown(_)) {
            self.phase = Phase::Idle;
            self.info("Cancelled");
        }
    }

    fn start_recording(&mut self) {
        if let Some(why) = self.record_blocker() {
            self.error(format!("Record: {why}"));
            return;
        }
        if let Err(e) = self.target() {
            self.error(e);
            return;
        }
        if let Some(r) = std::mem::replace(&mut self.phase, Phase::Idle).into_review() {
            thread::spawn(move || r.discard());
        }
        self.saved = None;
        for flag in [&self.control.stop, &self.control.paused, &self.control.video_started] {
            flag.store(false, Ordering::Release);
        }
        let system = self.sys_audio_on.then(|| match &self.sys_audio_app {
            Some(app) => AudioSource::App(app.clone()),
            None => AudioSource::System,
        });
        let camera = (self.camera_on && self.ffmpeg.is_ok()).then(|| {
            let o = &self.options;
            (self.ffmpeg.clone().unwrap_or_default(), o.camera.clone(), o.corner, o.camera_size)
        });
        let control = self.control.clone();
        let (tx, rx) = bounded(1);
        thread::spawn(move || {
            let prepared = (|| {
                let temp_dir = std::env::temp_dir().join(format!(
                    "record-smithy-{}-{}",
                    std::process::id(),
                    chrono::Local::now().format("%Y%m%d-%H%M%S%3f")
                ));
                std::fs::create_dir_all(&temp_dir)?;
                let system = if let Some(source) = system {
                    let input = AudioInput::open(source, LevelMeter::default(), control)
                        .map_err(|e| e.context("Sys Audio"));
                    match input {
                        Ok(i) => Some(i),
                        Err(e) => {
                            let _ = std::fs::remove_dir_all(&temp_dir);
                            return Err(e);
                        }
                    }
                } else {
                    None
                };
                let camera = camera.map(|(ff, id, corner, size)| Camera::open(&ff, id.as_deref(), corner, size));
                Ok(Prepared { temp_dir, system, camera })
            })();
            let _ = tx.send(prepared);
        });
        self.phase = Phase::Starting(rx);
        self.info("Starting…");
    }

    fn begin_capture(&mut self, mut prepared: Prepared) -> Result<()> {
        let cleanup = |p: &Prepared| {
            let _ = std::fs::remove_dir_all(&p.temp_dir);
        };
        let (Ok(ffmpeg_path), Ok(target)) = (self.ffmpeg.clone(), self.target()) else {
            cleanup(&prepared);
            return Err(anyhow!("capture target or ffmpeg unavailable"));
        };
        if let Some(sys) = prepared.system.as_mut()
            && let Err(e) = sys.start_recording(&prepared.temp_dir.join("system.wav"))
        {
            cleanup(&prepared);
            return Err(e);
        }
        if self.mic_on {
            let started = match self.mic.as_mut() {
                Some(mic) => mic.start_recording(&prepared.temp_dir.join("mic.wav")),
                None => Err(anyhow!("microphone is not ready")),
            };
            if let Err(e) = started {
                cleanup(&prepared);
                return Err(e.context("Mic"));
            }
        }

        let video = prepared.temp_dir.join("video.mp4");
        let (tx, rx) = bounded(3);
        let written = Arc::new(AtomicU64::new(0));
        let encoder = encoder::spawn_live_encoder(
            ffmpeg_path,
            self.fps,
            self.quality,
            video.clone(),
            written.clone(),
            rx,
        );
        let (camera, camera_error) = match prepared.camera.take() {
            Some(Ok(c)) => (Some(c), None),
            Some(Err(e)) => (None, Some(e)),
            None => (None, None),
        };
        let accent = ui::accent();
        let clicks = (self.options.clicks && clicks::unavailable().is_none())
            .then(|| Clicks::watch(self.control.clone(), [accent.r(), accent.g(), accent.b()]));
        let overlays = Overlays { clicks, camera };
        let capture = capture::spawn_capture(target, self.fps, self.control.clone(), overlays, tx);
        let camera_error = camera_error.map(|e| format!("{:#}", e.context("Recording without the camera")));
        self.phase = Phase::Recording(Box::new(Recording {
            warnings: camera_error.iter().cloned().collect(),
            capture,
            encoder,
            written,
            has_audio: self.mic_on || prepared.system.is_some(),
            system: prepared.system,
            temp_dir: prepared.temp_dir,
            video,
            fps: self.fps,
            quality: self.quality,
            started: Instant::now(),
            paused_total: Duration::ZERO,
            paused_at: None,
        }));
        match camera_error {
            Some(e) => self.error(e),
            None => self.info("Recording"),
        }
        Ok(())
    }

    pub fn toggle_pause(&mut self) {
        let Phase::Recording(rec) = &mut self.phase else { return };
        match rec.paused_at.take() {
            Some(at) => {
                rec.paused_total += at.elapsed();
                self.control.paused.store(false, Ordering::Release);
                self.info("Recording");
            }
            None => {
                rec.paused_at = Some(Instant::now());
                self.control.paused.store(true, Ordering::Release);
                self.info("Paused");
            }
        }
    }

    pub fn stop_recording(&mut self, ctx: &egui::Context) {
        let Phase::Recording(rec) = std::mem::replace(&mut self.phase, Phase::Idle) else {
            return;
        };
        self.control.stop.store(true, Ordering::Release);
        self.control.paused.store(false, Ordering::Release);
        let mic_pending = self.mic.as_mut().and_then(|m| m.stop_recording());
        let (tx, rx) = bounded(1);
        let ctx = ctx.clone();
        thread::Builder::new()
            .name("finalize".into())
            .spawn(move || {
                let _ = tx.send(finalize(*rec, mic_pending));
                ctx.request_repaint();
            })
            .expect("spawn finalize thread");
        self.phase = Phase::Finalizing(rx);
        self.info("Finishing…");
    }

    pub fn discard(&mut self) {
        if matches!(self.phase, Phase::Shot(_)) {
            self.phase = Phase::Idle;
            self.info("Discarded");
            return;
        }
        if let Some(r) = std::mem::replace(&mut self.phase, Phase::Idle).into_review() {
            thread::spawn(move || r.discard());
            self.info("Discarded");
        }
    }

    pub fn save(&mut self, ctx: &egui::Context) {
        let Phase::Review(mut review) = std::mem::replace(&mut self.phase, Phase::Idle) else {
            return;
        };
        let Ok(ffmpeg_path) = self.ffmpeg.clone() else {
            self.phase = Phase::Review(review);
            self.error("Save: ffmpeg not found");
            return;
        };
        if review.edit.kept(review.clip.fps).is_empty() {
            self.phase = Phase::Review(review);
            self.error("Save: everything is cut out");
            return;
        }
        let format = self.format;
        let ext = format.extension();
        let name = format!("clip-{}.{ext}", chrono::Local::now().format("%Y-%m-%d_%H-%M-%S"));
        // The dialog is created here (macOS requires the main thread) and awaited on a worker.
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title(t("Save recording"))
            .set_file_name(&name)
            .add_filter(format.label(), &[ext]);
        if let Some(dir) = &self.last_dir {
            dialog = dialog.set_directory(dir);
        }
        let dialog = dialog.save_file();
        if review.preview.is_playing() {
            review.preview.show(review.edit.trim.start);
        }
        let clip = review.clip.clone();
        let edit = review.edit.clone();
        let (tx, rx) = bounded(1);
        let ctx = ctx.clone();
        thread::spawn(move || {
            let result = (|| {
                let Some(handle) = block_on(dialog) else { return Ok(None) };
                let path = with_extension(handle.path(), ext);
                write_then_rename(&path, |out| match format {
                    OutputFormat::Mp4 => encoder::export_mp4(&ffmpeg_path, &clip, &edit, out),
                    OutputFormat::Gif => encoder::export_gif(&ffmpeg_path, &clip, &edit, out),
                })?;
                Ok(Some(path))
            })();
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.phase = Phase::Exporting(review, rx);
        self.info(format!("Saving {}…", format.label()));
    }
}

impl Phase {
    fn into_review(self) -> Option<Review> {
        match self {
            Phase::Review(r) => Some(r),
            _ => None,
        }
    }
}

/// The chosen name with the extension it needs. The dialog has only asked about replacing the name
/// as typed, so one that was completed here never replaces a file.
fn with_extension(chosen: &Path, ext: &str) -> PathBuf {
    if chosen.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
        return chosen.to_path_buf();
    }
    let name = chosen.file_name().unwrap_or_default().to_string_lossy();
    std::iter::once(format!("{name}.{ext}"))
        .chain((2..).map(|n| format!("{name} ({n}).{ext}")))
        .map(|name| chosen.with_file_name(name))
        .find(|p| !p.exists())
        .expect("endless names")
}

/// Let `write` fill a new file next to `path` and move it there when it is complete, so a failed
/// export never leaves half a clip or destroys the one that is being replaced.
fn write_then_rename(path: &Path, write: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let ext = path.extension().unwrap_or_default().to_string_lossy();
    let part = path.with_file_name(format!(".clip-forge-{}.part.{ext}", std::process::id()));
    let done = write(&part).and_then(|()| Ok(std::fs::rename(&part, path)?));
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

/// Where to move a window that no monitor shows enough of to grab it; `None` if it is fine.
fn visible_place(window: egui::Rect, monitors: &[egui::Rect]) -> Option<egui::Pos2> {
    let seen = |m: &egui::Rect| {
        let part = m.intersect(window);
        part.width() >= 100.0 && part.height() >= 40.0
    };
    if monitors.iter().any(seen) {
        return None;
    }
    monitors.first().map(|m| m.min + egui::vec2(60.0, 60.0))
}

fn finalize(rec: Recording, mic: Option<PendingTrack>) -> Finalized {
    let capture = rec.capture.join().unwrap_or_else(|_| Err(anyhow!("capture thread panicked")));
    let encoded = rec.encoder.join().unwrap_or_else(|_| Err(anyhow!("encoder thread panicked")));

    let mut warnings = rec.warnings;
    let mut audio = Vec::new();
    let mut mic_buffer = None;
    if let Some(p) = mic {
        let (res, buf) = p.wait();
        mic_buffer = buf;
        match res {
            Ok(path) => audio.push(path),
            Err(e) => warnings.push(format!("{:#}", e.context("Mic track lost"))),
        }
    }
    if let Some(mut sys) = rec.system
        && let Some(p) = sys.stop_recording()
    {
        match p.wait().0 {
            Ok(path) => audio.push(path),
            Err(e) => warnings.push(format!("{:#}", e.context("Sys Audio track lost"))),
        }
    }

    if capture.as_ref().is_ok_and(|s| s.camera_lost) {
        warnings.push(key("The camera stopped during the recording").to_string());
    }

    let clip = match (capture, encoded) {
        (Ok(stats), Ok((width, height))) if stats.frames > 0 => Ok(RecordedClip {
            temp_dir: rec.temp_dir.clone(),
            video_bytes: std::fs::metadata(&rec.video).map_or(0, |m| m.len()),
            video: rec.video,
            audio,
            width,
            height,
            fps: rec.fps,
            duration: stats.frames as f64 / rec.fps as f64,
            quality: rec.quality,
        }),
        (Ok(_), Ok(_)) => Err(anyhow!("no frames were captured")),
        (Err(c), Err(e)) if c.to_string().contains("encoder stopped") => Err(e),
        (Err(c), _) => Err(c),
        (_, Err(e)) => Err(e),
    };
    if clip.is_err() {
        let _ = std::fs::remove_dir_all(&rec.temp_dir);
    }
    Finalized {
        clip,
        warning: (!warnings.is_empty()).then(|| warnings.join("; ")),
        mic_buffer,
    }
}

impl eframe::App for ClipForgeApp {
    /// Also runs while the window is minimized, so putting the toolbar away does not hold up the
    /// countdown, the hotkeys or the end of a recording.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.minimized = ctx.input(|i| i.viewport().minimized == Some(true));
        self.poll_hotkeys(ctx);
        self.poll_phase(ctx);
        self.poll_sleep(ctx);
        if !matches!(self.phase, Phase::Idle | Phase::Review(_) | Phase::Shot(_)) {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        self.control.pointer_inside.store(ctx.input(|i| i.pointer.has_pointer()), Ordering::Relaxed);
        ui::toolbar(self, ui);

        if let Some(sel) = self.region_select.as_mut() {
            let builder = overlay_builder(&sel.monitor);
            let action = ctx.show_viewport_immediate(
                egui::ViewportId::from_hash_of("clip-forge-region"),
                builder,
                |ui, _class| ui::region_overlay(sel, ui),
            );
            self.handle_overlay(action);
        }

        let busy = !matches!(self.phase, Phase::Idle | Phase::Review(_) | Phase::Shot(_));
        if busy || self.mic_on || self.screenshot_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    /// eframe has just noted the window's place. A minimized window has none, so keep the last one.
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if self.minimized {
            if let Some(place) = &self.window_place {
                storage.set_string(WINDOW_KEY, place.clone());
            }
        } else {
            self.window_place = storage.get_string(WINDOW_KEY);
        }
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn on_exit(&mut self) {
        self.hotkeys = None;
        self.control.stop.store(true, Ordering::Release);
        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Review(r) | Phase::Exporting(r, _) => r.discard(),
            Phase::Recording(rec) => {
                let temp = rec.temp_dir.clone();
                let _ = finalize(*rec, self.mic.as_mut().and_then(|m| m.stop_recording()));
                let _ = std::fs::remove_dir_all(temp);
            }
            _ => {}
        }
    }
}

/// Where eframe keeps the window's place in its storage.
const WINDOW_KEY: &str = "window";

fn overlay_builder(m: &MonitorInfo) -> egui::ViewportBuilder {
    // Viewport positions are logical points; xcap reports physical pixels outside macOS.
    let scale = if cfg!(target_os = "macos") { 1.0 } else { m.scale_factor.max(0.5) };
    egui::ViewportBuilder::default()
        .with_title(t("Select Region"))
        .with_position([m.x as f32 / scale, m.y as f32 / scale])
        .with_inner_size([m.width as f32 / scale, m.height as f32 / scale])
        .with_decorations(false)
        .with_always_on_top()
        .with_fullscreen(true)
}

/// Downscale very large screenshots for display; selection math uses the original size.
fn texture_image(img: RgbaImage) -> egui::ColorImage {
    const MAX: u32 = 4096;
    let img = if img.width() > MAX || img.height() > MAX {
        let s = MAX as f32 / img.width().max(img.height()) as f32;
        image::imageops::resize(
            &img,
            ((img.width() as f32 * s) as u32).max(1),
            ((img.height() as f32 * s) as u32).max(1),
            image::imageops::FilterType::Triangle,
        )
    } else {
        img
    };
    egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw())
}

/// Background refresh of monitors, windows and microphones so the GUI never enumerates.
fn spawn_enumerator(ctx: egui::Context, want_apps: Arc<AtomicBool>) -> Receiver<Enumeration> {
    let (tx, rx) = bounded(1);
    thread::Builder::new()
        .name("enumerate".into())
        .spawn(move || loop {
            let e = Enumeration {
                monitors: capture::list_monitors().ok(),
                windows: capture::list_windows().ok(),
                mics: audio::list_input_devices(),
                apps: want_apps
                    .load(Ordering::Relaxed)
                    .then(|| app_audio::list_apps().map_err(|e| format!("{e:#}"))),
            };
            match tx.try_send(e) {
                Err(crossbeam_channel::TrySendError::Disconnected(_)) => break,
                _ => ctx.request_repaint(),
            }
            thread::sleep(Duration::from_millis(1500));
        })
        .expect("spawn enumerator");
    rx
}

fn drop_in_background<T: Send + 'static>(v: T) {
    thread::spawn(move || drop(v));
}

/// Minimal executor for the file dialog future.
pub fn block_on<F: Future>(fut: F) -> F::Output {
    struct Unpark(Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut fut = pin!(fut);
    loop {
        if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
            return v;
        }
        thread::park();
    }
}

/// Remaining time rounded up, so a 3 second countdown reads 3, 2, 1.
fn secs_left(left: Duration) -> u32 {
    left.as_millis().div_ceil(1000) as u32
}

/// File size with decimal units, as file managers and upload limits usually count.
pub fn fmt_size(bytes: u64) -> String {
    match bytes {
        0..1_000_000 => format!("{} KB", bytes.div_ceil(1000)),
        1_000_000..1_000_000_000 => num(format!("{:.1} MB", bytes as f64 / 1e6)),
        _ => num(format!("{:.2} GB", bytes as f64 / 1e9)),
    }
}

/// `MM:SS` for the transport timer.
pub fn fmt_clock(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    format!("{:02}:{:02}", total / 60, total % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_files_go_to_the_apps_meant_for_their_kind() {
        let app = |id: &str, opens: &[&str]| suite::Entry {
            id: id.into(),
            name: id.into(),
            path: "/x".into(),
            opens: opens.iter().map(|e| e.to_string()).collect(),
            version: String::new(),
        };
        let apps = [
            app("audio-editor", &["mp4", "mp3"]),
            app("cut-forge", &["mp4"]),
            app("img-forge", &["png", "jpg", "gif"]),
            app("pdf-anvil", &["png", "pdf"]),
        ];
        let ids = |file: &str| meant_for(&apps, Path::new(file)).into_iter().map(|e| e.id).collect::<Vec<_>>();
        assert_eq!(ids("/v/a.MP4"), ["cut-forge"]);
        assert_eq!(ids("/v/a.png"), ["img-forge", "pdf-anvil"]);
        assert_eq!(ids("/v/a.jpg"), ["img-forge"], "the other one does not open it");
        assert!(ids("/v/a.gif").is_empty() && ids("/v/a").is_empty());
    }

    #[test]
    fn clock_format() {
        assert_eq!(fmt_clock(0.0), "00:00");
        assert_eq!(fmt_clock(59.9), "00:59");
        assert_eq!(fmt_clock(61.0), "01:01");
        assert_eq!(fmt_clock(3600.0), "60:00");
    }

    #[test]
    fn size_format() {
        assert_eq!(fmt_size(0), "0 KB");
        assert_eq!(fmt_size(1), "1 KB");
        assert_eq!(fmt_size(4_230_000), "4.2 MB");
        assert_eq!(fmt_size(1_500_000_000), "1.50 GB");
    }

    #[test]
    fn countdown_rounds_up() {
        assert_eq!(secs_left(Duration::from_secs(3)), 3);
        assert_eq!(secs_left(Duration::from_millis(2001)), 3);
        assert_eq!(secs_left(Duration::from_millis(2000)), 2);
        assert_eq!(secs_left(Duration::from_millis(1)), 1);
        assert_eq!(secs_left(Duration::ZERO), 0);
    }

    #[test]
    fn a_failed_save_keeps_the_file_that_was_there() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.mp4");
        std::fs::write(&path, "old").unwrap();
        let failed = write_then_rename(&path, |out| {
            std::fs::write(out, "half")?;
            Err(anyhow!("disk full"))
        });
        assert!(failed.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        write_then_rename(&path, |out| {
            assert_eq!(out.extension(), path.extension(), "ffmpeg picks the format by it");
            Ok(std::fs::write(out, "new")?)
        })
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "nothing left behind");
    }

    #[test]
    fn a_completed_name_never_replaces_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let named = |n: &str| dir.path().join(n);
        assert_eq!(with_extension(&named("clip.MP4"), "mp4"), named("clip.MP4"));
        assert_eq!(with_extension(&named("demo v1.2"), "mp4"), named("demo v1.2.mp4"));
        std::fs::write(named("clip.mp4"), "").unwrap();
        assert_eq!(with_extension(&named("clip"), "mp4"), named("clip (2).mp4"));
        assert_eq!(with_extension(&named("clip.mp4"), "mp4"), named("clip.mp4"), "confirmed in the dialog");
    }

    #[test]
    fn a_window_from_a_missing_monitor_comes_back() {
        let rect = |x: f32, y: f32, w: f32, h: f32| egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h));
        let two = [rect(0.0, 0.0, 1920.0, 1080.0), rect(1920.0, 0.0, 1920.0, 1080.0)];
        let window = rect(2500.0, 300.0, 880.0, 330.0);
        assert_eq!(visible_place(window, &two), None);
        assert_eq!(visible_place(window, &two[..1]), Some(egui::pos2(60.0, 60.0)));
        assert_eq!(visible_place(rect(-700.0, 10.0, 880.0, 330.0), &two), None, "enough to grab");
        assert_eq!(visible_place(rect(1910.0, 10.0, 880.0, 330.0), &two[..1]), Some(egui::pos2(60.0, 60.0)));
        assert_eq!(visible_place(window, &[]), None);
    }

    #[test]
    fn block_on_ready() {
        assert_eq!(block_on(async { 7 }), 7);
    }
}
