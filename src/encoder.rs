//! Encoding: a live FFmpeg pipe that turns raw RGBA frames into H.264 while recording, and the
//! save-time passes that mux the WAV track(s) into an MP4 or export a GIF through `gifski`.

use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};

use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::Receiver;

use crate::capture::CaptureEvent;
use crate::draw::{self, Mark};
use crate::ffmpeg;
use crate::i18n::key;

/// Pads to even dimensions so `libx264` + `yuv420p` never rejects odd sizes.
pub const EVEN_PAD_FILTER: &str = "pad=ceil(iw/2)*2:ceil(ih/2)*2";
/// GIF exports are capped to keep file sizes reasonable.
pub const GIF_MAX_FPS: u32 = 30;
pub const GIF_MAX_WIDTH: u32 = 1280;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OutputFormat {
    #[default]
    Mp4,
    Gif,
}

impl OutputFormat {
    pub fn label(self) -> &'static str {
        match self {
            OutputFormat::Mp4 => "MP4",
            OutputFormat::Gif => "GIF",
        }
    }
    pub fn extension(self) -> &'static str {
        match self {
            OutputFormat::Mp4 => "mp4",
            OutputFormat::Gif => "gif",
        }
    }
}

/// H.264 quality level. Both are constant-quality (CRF) encodes, so the bitrate varies with the
/// content like HandBrake's RF slider: static desktops stay small, busy scenes get more bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Quality {
    /// CRF 20: visually clean for desktop work, tutorials and most footage.
    #[default]
    Standard,
    /// CRF 16: roughly twice the bitrate, for fast-moving game footage where Standard smears
    /// fine detail and shows blocking during quick camera turns.
    High,
}

impl Quality {
    pub fn label(self) -> &'static str {
        match self {
            Quality::Standard => key("Standard"),
            Quality::High => key("High"),
        }
    }
    pub fn crf(self) -> u32 {
        match self {
            Quality::Standard => 20,
            Quality::High => 16,
        }
    }
    /// Stable name for the settings file.
    pub fn key(self) -> &'static str {
        match self {
            Quality::Standard => "standard",
            Quality::High => "high",
        }
    }
    pub fn from_key(s: &str) -> Option<Quality> {
        match s.trim() {
            "standard" => Some(Quality::Standard),
            "high" => Some(Quality::High),
            _ => None,
        }
    }
}

/// Rough size of a saved MP4: the kept share of the recorded video plus one AAC track.
pub fn estimate_mp4_bytes(video_bytes: u64, duration: f64, kept: f64, has_audio: bool) -> u64 {
    const AUDIO_BYTES_PER_SEC: f64 = 192_000.0 / 8.0;
    let share = if duration > 0.0 { (kept / duration).clamp(0.0, 1.0) } else { 1.0 };
    let audio = if has_audio { kept.max(0.0) * AUDIO_BYTES_PER_SEC } else { 0.0 };
    (video_bytes as f64 * share + audio) as u64
}

/// Inclusive `[start, end]` range in seconds to keep when saving.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Trim {
    pub start: f64,
    pub end: f64,
}

impl Trim {
    /// Move the start to `secs`, keeping at least one frame before the end.
    pub fn set_start(&mut self, secs: f64, duration: f64) {
        self.start = secs.min(self.end - Self::min_len(duration)).max(0.0);
    }
    /// Move the end to `secs`, keeping at least one frame after the start.
    pub fn set_end(&mut self, secs: f64, duration: f64) {
        self.end = secs.max(self.start + Self::min_len(duration)).min(duration);
    }
    pub fn len(self) -> f64 {
        (self.end - self.start).max(0.0)
    }
    fn min_len(duration: f64) -> f64 {
        (1.0 / 30.0f64).min(duration)
    }
    /// First kept frame and the one after the last. Times between two frames go to the nearer
    /// one, which is also the one the preview shows.
    fn frames(self, fps: u32) -> (u64, u64) {
        let at = |secs: f64| (secs.max(0.0) * f64::from(fps)).round() as u64;
        let start = at(self.start);
        (start, at(self.end).max(start + 1))
    }
    /// `None` when the range covers the whole clip (no trimming needed).
    pub fn effective(self, duration: f64) -> Option<Trim> {
        let start = self.start.clamp(0.0, duration);
        let end = self.end.clamp(start, duration);
        const EPS: f64 = 1e-3;
        (start > EPS || end < duration - EPS).then_some(Trim { start, end })
    }
}

/// Part of the picture to keep, in video pixels. Always even, as `yuv420p` needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Crop {
    /// Smallest side; x264 and players get unreliable below this.
    pub const MIN_SIDE: u32 = 16;

    pub fn full((width, height): (u32, u32)) -> Self {
        Self { x: 0, y: 0, width, height }
    }

    /// The nearest crop that is even, large enough and inside a picture of (even) `size`.
    pub fn fit(self, size: (u32, u32)) -> Self {
        let side = |pos: u32, len: u32, max: u32| {
            let len = len.div_ceil(2) * 2;
            let len = len.clamp(Self::MIN_SIDE.min(max), max);
            (pos.min(max - len) / 2 * 2, len)
        };
        let (x, width) = side(self.x, self.width, size.0);
        let (y, height) = side(self.y, self.height, size.1);
        Self { x, y, width, height }
    }
}

/// How a hidden part of the picture looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cover {
    /// Very coarse blocks, blurred. Only the average colour of each block is left.
    #[default]
    Blur,
    /// Plain black.
    Solid,
}

/// Side of the blocks that hide things in a picture `height` pixels tall: larger than a line of text,
/// whatever the size of the recording.
pub fn cover_cell(height: u32) -> u32 {
    (height / 20).max(32)
}

/// Filters that hide `boxes` in a picture `height` pixels tall for good; empty or ending in a
/// comma. They work on the recorded picture, before any crop or scaling.
pub fn cover_filter(boxes: &[Crop], cover: Cover, height: u32) -> String {
    let cell = cover_cell(height);
    let cover_one = |(i, b): (usize, &Crop)| {
        let Crop { x, y, width: w, height: h } = *b;
        if cover == Cover::Solid {
            return format!("drawbox={x}:{y}:{w}:{h}:color=black:t=fill,");
        }
        let cells = |side: u32| ((side + cell / 2) / cell).max(1);
        // boxblur takes less than half the size of the colour planes, which are half as large.
        let radius = (cell / 3).min((w.min(h) / 2).saturating_sub(1) / 2);
        format!(
            "split[p{i}][b{i}];[b{i}]crop={w}:{h}:{x}:{y},scale={}:{}:flags=area,\
             scale={w}:{h}:flags=neighbor,boxblur={radius}:2[c{i}];[p{i}][c{i}]overlay={x}:{y},",
            cells(w),
            cells(h)
        )
    };
    boxes.iter().enumerate().map(cover_one).collect()
}

/// Filter that lets only the `kept` frames through, without gaps; ends in a comma. The first frame
/// it sees has to be the first one of `kept`. Empty when nothing is left out in between.
pub fn cut_filter(kept: &[Trim], fps: u32) -> String {
    if kept.len() < 2 {
        return String::new();
    }
    let (first, _) = kept[0].frames(fps);
    let part = |k: &Trim| {
        let (a, b) = k.frames(fps);
        format!("gte(n,{})*lt(n,{})", a - first, b - first)
    };
    let parts: Vec<String> = kept.iter().map(part).collect();
    format!("select='{}',setpts=N/({fps}*TB),", parts.join("+"))
}

/// Playback speeds offered when saving.
pub const SPEEDS: [f64; 5] = [0.5, 1.0, 1.5, 2.0, 4.0];

/// Changes made in the review panel, applied when saving.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub trim: Trim,
    /// `None` keeps the whole picture.
    pub crop: Option<Crop>,
    pub speed: f64,
    /// Parts of the recorded picture nobody may see, for the whole clip.
    pub hidden: Vec<Crop>,
    pub cover: Cover,
    /// Pieces left out, in order and without overlaps; see [`add_cut`](Self::add_cut).
    pub cuts: Vec<Trim>,
    /// Arrows, boxes and text on the recorded picture, on top of what is hidden.
    pub marks: Vec<Mark>,
}

impl Edit {
    pub fn new(duration: f64) -> Self {
        Self {
            trim: Trim { start: 0.0, end: duration },
            crop: None,
            speed: 1.0,
            hidden: Vec::new(),
            cover: Cover::default(),
            cuts: Vec::new(),
            marks: Vec::new(),
        }
    }

    /// Cut a new piece out of the middle of the longest part that is kept. Returns its index, or
    /// `None` when there is no room for one.
    pub fn add_cut(&mut self, fps: u32) -> Option<usize> {
        let frame = 1.0 / f64::from(fps.max(1));
        let longest = self.kept(fps).into_iter().max_by(|a, b| a.len().total_cmp(&b.len()))?;
        if longest.len() < frame * 2.5 {
            return None;
        }
        let quarter = longest.len() / 4.0;
        // On whole frames, so that the times shown are the ones that are cut at.
        let on_frame = |secs: f64| (secs / frame).round() * frame;
        let start = on_frame(longest.start + quarter).max(longest.start + frame);
        let end = on_frame(longest.end - quarter).clamp(start + frame, longest.end);
        let at = self.cuts.partition_point(|c| c.start < start);
        self.cuts.insert(at, Trim { start, end });
        Some(at)
    }

    /// Move one end of a piece. It stops at the piece's other end, the neighbours and the clip's ends.
    pub fn move_cut(&mut self, index: usize, start: bool, secs: f64, duration: f64) {
        let from = index.checked_sub(1).map_or(0.0, |i| self.cuts[i].end);
        let to = self.cuts.get(index + 1).map_or(duration, |c| c.start);
        let Some(cut) = self.cuts.get_mut(index) else { return };
        if start {
            cut.set_start(secs.max(from), duration);
        } else {
            cut.set_end(secs.min(to), duration);
        }
    }

    /// Kept parts as frame numbers `[first, after the last)`; empty when everything is cut out.
    fn kept_frames(&self, fps: u32) -> Vec<(u64, u64)> {
        let (mut from, end) = self.trim.frames(fps);
        let mut kept = Vec::new();
        for cut in &self.cuts {
            let (a, b) = cut.frames(fps);
            if a > from {
                kept.push((from, a.min(end)));
            }
            from = from.max(b);
            if from >= end {
                return kept;
            }
        }
        kept.push((from, end));
        kept
    }

    /// Kept parts in seconds, in order.
    pub fn kept(&self, fps: u32) -> Vec<Trim> {
        let secs = |frame: u64| frame as f64 / f64::from(fps.max(1));
        self.kept_frames(fps).into_iter().map(|(a, b)| Trim { start: secs(a), end: secs(b) }).collect()
    }

    /// Seconds of the recording that are kept.
    fn kept_secs(&self, fps: u32) -> f64 {
        self.kept(fps).iter().map(|k| k.len()).sum()
    }

    /// True when the recorded video can be saved as it is.
    fn keeps_video(&self, duration: f64) -> bool {
        self.trim.effective(duration).is_none()
            && self.crop.is_none()
            && self.speed == 1.0
            && self.hidden.is_empty()
            && self.cuts.is_empty()
            && self.marks.iter().all(Mark::is_empty)
    }

    /// Picture size after cropping.
    pub fn size(&self, clip: &RecordedClip) -> (u32, u32) {
        self.crop.map_or((clip.width, clip.height), |c| (c.width, c.height))
    }

    /// Length of the saved clip in seconds.
    pub fn duration(&self, fps: u32) -> f64 {
        let kept = if self.cuts.is_empty() { self.trim.len() } else { self.kept_secs(fps) };
        kept / self.speed
    }

    /// Rough size of the MP4 this saves.
    pub fn estimate_bytes(&self, clip: &RecordedClip) -> u64 {
        let (w, h) = self.size(clip);
        let area = f64::from(w) * f64::from(h) / (f64::from(clip.width) * f64::from(clip.height)).max(1.0);
        // Speeding up drops frames, slowing down only repeats them, which costs next to nothing.
        let video = clip.video_bytes as f64 * area / self.speed.max(1.0);
        let kept = self.duration(clip.fps) * self.speed;
        let audio = estimate_mp4_bytes(0, 0.0, self.duration(clip.fps), !clip.audio.is_empty());
        estimate_mp4_bytes(video as u64, clip.duration, kept, false) + audio
    }

    /// Frames in the output at `fps`.
    fn frame_count(&self, clip: &RecordedClip, fps: u32) -> u64 {
        let frames: u64 = self.kept_frames(clip.fps).iter().map(|(a, b)| b - a).sum();
        let secs = frames as f64 / f64::from(clip.fps) / self.speed;
        ((secs * f64::from(fps)).round() as u64).max(1)
    }

    /// Seek to the first kept frame. Half a frame early, because FFmpeg starts at the first frame
    /// after the seek point and rounding must not make it skip the wanted one.
    fn video_seek(&self, clip: &RecordedClip) -> Vec<String> {
        match self.kept_frames(clip.fps).first().map_or(0, |k| k.0) {
            0 => Vec::new(),
            n => vec![s("-ss"), format!("{:.4}", (n as f64 - 0.5) / f64::from(clip.fps))],
        }
    }

    /// FFmpeg options that apply all changes to the picture and end with the filters `tail`. The
    /// pictures of the marks are the inputs from number `input` on. The last frame repeats without
    /// end; limit the output with [`Self::frame_count`].
    fn video_args(&self, clip: &RecordedClip, fps: u32, overlays: &[Overlay], input: usize, tail: &str) -> Vec<String> {
        let cover = cover_filter(&self.hidden, self.cover, clip.height);
        let crop = self.crop.map(|c| format!("crop={}:{}:{}:{},", c.width, c.height, c.x, c.y));
        let rest = format!(
            "{}{}setpts=(PTS-STARTPTS)/{},fps={fps}:round=up,tpad=stop=-1:stop_mode=clone,{tail}",
            cut_filter(&self.kept(clip.fps), clip.fps),
            crop.unwrap_or_default(),
            self.speed
        );
        if overlays.is_empty() {
            return vec![s("-map"), s("0:v"), s("-vf"), format!("{cover}{rest}")];
        }
        let first = self.kept_frames(clip.fps).first().map_or(0, |k| k.0);
        let mut graph = format!("[0:v]{cover}null[v0];");
        for (i, o) in overlays.iter().enumerate() {
            // Counted from the first frame that is decoded.
            let when = o.frames.map(|(a, b)| {
                format!(":enable='gte(n,{})*lt(n,{})'", a.saturating_sub(first), b.saturating_sub(first))
            });
            let when = when.unwrap_or_default();
            graph += &format!("[v{i}][{}:v]overlay={}:{}{when}[v{}];", input + i, o.x, o.y, i + 1);
        }
        graph += &format!("[v{}]{rest}[vout]", overlays.len());
        vec![s("-filter_complex"), graph, s("-map"), s("[vout]")]
    }

    /// Draw every mark into a picture of its own in the clip's folder.
    fn overlays(&self, clip: &RecordedClip) -> Result<Vec<Overlay>> {
        let mut made = Vec::new();
        for (i, mark) in self.marks.iter().enumerate() {
            let Some(sprite) = draw::sprite(mark, (clip.width, clip.height), 1.0) else { continue };
            let file = clip.temp_dir.join(format!("mark-{i}.png"));
            sprite.image.save(&file).context("drawing a mark")?;
            let frames = mark.when.map(|(start, end)| Trim { start, end }.frames(clip.fps));
            made.push(Overlay { file, x: sprite.x, y: sprite.y, frames });
        }
        Ok(made)
    }

    /// Changes the speed of the sound but not its pitch; empty at normal speed.
    fn audio_filter(&self, clip: &RecordedClip) -> String {
        let tempo = match self.speed {
            1.0 => return String::new(),
            // Older FFmpeg versions take at most 2 per filter.
            v if v > 2.0 => format!("atempo=2,atempo={}", v / 2.0),
            v => format!("atempo={v}"),
        };
        // atempo swallows the last few hundredths of a second, so give it silence to swallow and
        // then cut to the length of the video.
        let secs = self.frame_count(clip, clip.fps) as f64 / f64::from(clip.fps);
        format!("apad=pad_dur=1,{tempo},atrim=end={secs:.6}")
    }
}

/// A mark drawn for FFmpeg to lay over the recorded picture.
#[derive(Debug)]
pub struct Overlay {
    file: PathBuf,
    x: i32,
    y: i32,
    /// Frames of the recording that show it, `[first, after the last)`; `None` is all of them.
    frames: Option<(u64, u64)>,
}

/// A finished recording waiting in the temp directory to be saved or discarded.
#[derive(Clone, Debug)]
pub struct RecordedClip {
    pub temp_dir: PathBuf,
    /// Intermediate H.264 MP4 (video only).
    pub video: PathBuf,
    /// Size of `video` on disk.
    pub video_bytes: u64,
    /// Zero, one (mic or system) or two (mic + system) WAV tracks starting at the first frame.
    pub audio: Vec<PathBuf>,
    /// Dimensions of the intermediate video (already padded to even values).
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration: f64,
    /// Quality the clip was recorded at; a re-encode for trimming, crop or speed keeps it.
    pub quality: Quality,
}

impl RecordedClip {
    pub fn discard(&self) {
        let _ = fs::remove_dir_all(&self.temp_dir);
    }
}

pub fn even(v: u32) -> u32 {
    v + (v & 1)
}

fn s<T: ToString>(v: T) -> String {
    v.to_string()
}

/// x264 settings shared by every H.264 encode, per the project encoding rules. `veryfast` keeps
/// the live pipe real-time at 60 FPS; quality is set by the CRF alone.
fn h264_args(quality: Quality) -> Vec<String> {
    let mut a: Vec<String> = ["-c:v", "libx264", "-preset", "veryfast", "-crf"].map(s).to_vec();
    a.push(s(quality.crf()));
    a.extend([s("-pix_fmt"), s("yuv420p")]);
    a
}

/// Arguments for the live pipe: raw RGBA on stdin -> video-only H.264 MP4.
pub fn live_video_args(width: u32, height: u32, fps: u32, quality: Quality, out: &Path) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba"]
        .map(s)
        .to_vec();
    a.extend([s("-s"), format!("{width}x{height}"), s("-r"), s(fps), s("-i"), s("pipe:0")]);
    a.extend([s("-vf"), s(EVEN_PAD_FILTER)]);
    a.extend(h264_args(quality));
    a.extend([s("-movflags"), s("+faststart"), out.display().to_string()]);
    a
}

/// Arguments for the final MP4: intermediate video + WAV track(s) -> H.264 + AAC with faststart.
pub fn mux_args(clip: &RecordedClip, edit: &Edit, overlays: &[Overlay], out: &Path) -> Vec<String> {
    let audio = &clip.audio;
    let copy = edit.keeps_video(clip.duration);
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-y"].map(s).to_vec();
    if !copy {
        a.extend(edit.video_seek(clip));
    }
    a.extend([s("-i"), clip.video.display().to_string()]);
    // The exact times of the kept frames, so sound and picture are cut at the same places. Every
    // kept part is an input of its own, which FFmpeg reads one after the other.
    let kept = edit.kept_frames(clip.fps);
    let trimmed = edit.trim.effective(clip.duration).is_some() || !edit.cuts.is_empty();
    let secs = |frame: u64| frame as f64 / f64::from(clip.fps);
    // `None` for silence: FFmpeg cannot seek past the end of a track that stopped early.
    let mut inputs = Vec::new();
    for wav in audio {
        let length = wav_secs(wav).filter(|_| kept.len() > 1).unwrap_or(f64::MAX);
        for (start, end) in &kept {
            if secs(*start) + 0.01 > length {
                inputs.push(None);
                continue;
            }
            inputs.push(Some(1 + inputs.iter().flatten().count()));
            if trimmed {
                a.extend([s("-ss"), format!("{:.6}", secs(*start)), s("-to"), format!("{:.6}", secs(*end))]);
            }
            a.extend([s("-i"), wav.display().to_string()]);
        }
    }
    let first_overlay = 1 + inputs.iter().flatten().count();
    for o in overlays {
        a.extend([s("-i"), o.file.display().to_string()]);
    }
    if copy {
        a.extend([s("-map"), s("0:v")]);
    } else {
        // Frame-accurate cuts, crops and speed changes need a re-encode; untouched clips are
        // copied losslessly.
        a.extend(edit.video_args(clip, clip.fps, overlays, first_overlay, EVEN_PAD_FILTER));
    }
    let tempo = edit.audio_filter(clip);
    match audio.len() {
        0 => {}
        _ if kept.len() > 1 => {
            a.extend([s("-filter_complex"), joined_audio(&kept, clip.fps, &inputs, &tempo), s("-map"), s("[aout]")]);
        }
        1 => {
            a.extend([s("-map"), s("1:a")]);
            if !tempo.is_empty() {
                a.extend([s("-af"), tempo]);
            }
        }
        n => {
            let inputs: String = (1..=n).map(|i| format!("[{i}:a]")).collect();
            let tempo = if tempo.is_empty() { tempo } else { format!(",{tempo}") };
            a.extend([
                s("-filter_complex"),
                format!("{inputs}amix=inputs={n}:duration=longest:normalize=0{tempo}[aout]"),
                s("-map"),
                s("[aout]"),
            ]);
        }
    }
    if copy {
        a.extend([s("-c:v"), s("copy")]);
    } else {
        a.extend([s("-frames:v"), s(edit.frame_count(clip, clip.fps))]);
        a.extend(h264_args(clip.quality));
    }
    if !audio.is_empty() {
        a.extend(["-c:a", "aac", "-b:a", "192k"].map(s));
    }
    a.extend([s("-movflags"), s("+faststart"), out.display().to_string()]);
    a
}

fn wav_secs(path: &Path) -> Option<f64> {
    let wav = hound::WavReader::open(path).ok()?;
    Some(f64::from(wav.duration()) / f64::from(wav.spec().sample_rate.max(1)))
}

/// Joins the kept parts of every track and mixes the tracks. `inputs` holds the FFmpeg input for every
/// part of the first track, then of the next; `None` is silence. Each part is brought to the exact length of
/// its pictures, so that a track that ends early cannot shift what comes after it.
fn joined_audio(kept: &[(u64, u64)], fps: u32, inputs: &[Option<usize>], tempo: &str) -> String {
    let mut graph = String::new();
    let tracks = inputs.len() / kept.len();
    for (track, inputs) in inputs.chunks(kept.len()).enumerate() {
        let mut parts = String::new();
        for (i, ((start, end), input)) in kept.iter().zip(inputs).enumerate() {
            let source = input.map_or(s("anullsrc=r=48000:cl=stereo"), |n| format!("[{n}:a]apad"));
            let secs = (end - start) as f64 / f64::from(fps);
            graph += &format!("{source},atrim=end={secs:.6}[p{track}_{i}];");
            parts += &format!("[p{track}_{i}]");
        }
        graph += &format!("{parts}concat=n={}:v=0:a=1[t{track}];", kept.len());
    }
    let all: String = (0..tracks).map(|t| format!("[t{t}]")).collect();
    let tempo = if tempo.is_empty() { "anull" } else { tempo };
    let mix = if tracks > 1 { format!("amix=inputs={tracks}:duration=longest:normalize=0,") } else { String::new() };
    format!("{graph}{all}{mix}{tempo}[aout]")
}

/// Output size for GIF export: width capped at [`GIF_MAX_WIDTH`], aspect preserved, even values.
pub fn gif_size(width: u32, height: u32) -> (u32, u32) {
    let w = even(width.min(GIF_MAX_WIDTH)).max(2);
    let h = ((height as f64 * w as f64 / width.max(1) as f64).round() as u32).max(2);
    (w, even(h))
}

pub fn gif_decode_args(clip: &RecordedClip, edit: &Edit, overlays: &[Overlay]) -> (Vec<String>, u32, u32, u32) {
    let fps = clip.fps.min(GIF_MAX_FPS);
    let (width, height) = edit.size(clip);
    let (w, h) = gif_size(width, height);
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error"].map(s).to_vec();
    a.extend(edit.video_seek(clip));
    a.extend([s("-i"), clip.video.display().to_string()]);
    for o in overlays {
        a.extend([s("-i"), o.file.display().to_string()]);
    }
    a.extend(edit.video_args(clip, fps, overlays, 1, &format!("scale={w}:{h}:flags=lanczos")));
    a.extend([
        s("-frames:v"),
        s(edit.frame_count(clip, fps)),
        s("-f"),
        s("rawvideo"),
        s("-pix_fmt"),
        s("rgba"),
        s("pipe:1"),
    ]);
    (a, w, h, fps)
}

/// Drain a child's stderr on a helper thread so the pipe never fills and blocks FFmpeg.
fn collect_stderr(child: &mut Child) -> JoinHandle<String> {
    let mut err = child.stderr.take();
    thread::spawn(move || {
        let mut out = String::new();
        if let Some(e) = err.as_mut() {
            let _ = e.read_to_string(&mut out);
        }
        out
    })
}

fn wait_ok(mut child: Child, stderr: JoinHandle<String>, what: &str) -> Result<()> {
    let status = child.wait().with_context(|| format!("waiting for ffmpeg ({what})"))?;
    let log = stderr.join().unwrap_or_default();
    if !status.success() {
        bail!("ffmpeg {what} failed ({status}): {}", log.trim());
    }
    Ok(())
}

/// Spawn the live encoder thread. It waits for [`CaptureEvent::Started`], launches FFmpeg with the
/// locked dimensions, and streams every frame to its stdin until the capture channel closes.
/// Returns the (even-padded) video dimensions. `written` follows the size of `out`, for display.
pub fn spawn_live_encoder(
    ffmpeg_path: PathBuf,
    fps: u32,
    quality: Quality,
    out: PathBuf,
    written: Arc<AtomicU64>,
    rx: Receiver<CaptureEvent>,
) -> JoinHandle<Result<(u32, u32)>> {
    thread::Builder::new()
        .name("encoder".into())
        .spawn(move || {
            let (width, height) = match rx.recv() {
                Ok(CaptureEvent::Started { width, height }) => (width, height),
                Ok(CaptureEvent::Frame(_)) => bail!("frame received before capture started"),
                Err(_) => bail!("capture ended before producing a frame"),
            };
            let frame_len = width as usize * height as usize * 4;
            let mut child = ffmpeg::command(&ffmpeg_path)
                .args(live_video_args(width, height, fps, quality, &out))
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .with_context(|| format!("launching {}", ffmpeg_path.display()))?;
            let stderr = collect_stderr(&mut child);
            let mut stdin = BufWriter::with_capacity(frame_len.min(8 << 20), child.stdin.take().unwrap());

            let mut write_err = None;
            for (i, ev) in rx.iter().enumerate() {
                let CaptureEvent::Frame(data) = ev else { continue };
                debug_assert_eq!(data.len(), frame_len);
                if let Err(e) = stdin.write_all(&data) {
                    write_err = Some(e);
                    break;
                }
                if i % fps.max(1) as usize == 0
                    && let Ok(meta) = fs::metadata(&out)
                {
                    written.store(meta.len(), Ordering::Relaxed);
                }
            }
            // Dropping the receiver (by leaving the loop) tells capture to stop if we failed.
            drop(rx);
            let flush = stdin.flush();
            drop(stdin);
            wait_ok(child, stderr, "video encode")?;
            if let Some(e) = write_err {
                return Err(anyhow!(e).context("writing frames to ffmpeg"));
            }
            flush.context("flushing frames to ffmpeg")?;
            Ok((even(width), even(height)))
        })
        .expect("spawn encoder thread")
}

/// Final MP4: mux the WAV track(s) into the recorded video, applying the edits.
pub fn export_mp4(ffmpeg_path: &Path, clip: &RecordedClip, edit: &Edit, out: &Path) -> Result<()> {
    let mut child = ffmpeg::command(ffmpeg_path)
        .args(mux_args(clip, edit, &edit.overlays(clip)?, out))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("launching ffmpeg for MP4 export")?;
    let stderr = collect_stderr(&mut child);
    wait_ok(child, stderr, "MP4 export")
}

/// GIF: decode the recorded video to RGBA through FFmpeg and feed `gifski`.
pub fn export_gif(ffmpeg_path: &Path, clip: &RecordedClip, edit: &Edit, out: &Path) -> Result<()> {
    let (args, w, h, fps) = gif_decode_args(clip, edit, &edit.overlays(clip)?);
    let mut child = ffmpeg::command(ffmpeg_path)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("launching ffmpeg for GIF decode")?;
    let stderr = collect_stderr(&mut child);
    let mut stdout = child.stdout.take().unwrap();

    // Without a size, gifski makes larger pictures smaller.
    let settings = gifski::Settings { quality: 90, width: Some(w), height: Some(h), ..Default::default() };
    let (collector, writer) = gifski::new(settings).context("initialising gifski")?;

    let feeder = thread::Builder::new()
        .name("gif-feed".into())
        .spawn(move || -> Result<usize> {
            let frame_len = (w * h * 4) as usize;
            let mut buf = vec![0u8; frame_len];
            let mut index = 0usize;
            loop {
                match stdout.read_exact(&mut buf) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                    Err(e) => return Err(e.into()),
                }
                let pixels: Vec<rgb::RGBA8> = buf
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| rgb::RGBA8::new(c[0], c[1], c[2], c[3]))
                    .collect();
                let img = imgref::ImgVec::new(pixels, w as usize, h as usize);
                collector.add_frame_rgba(index, img, index as f64 / fps as f64)?;
                index += 1;
            }
            Ok(index)
        })
        .context("spawning GIF feeder")?;

    let file = File::create(out).with_context(|| format!("creating {}", out.display()))?;
    let write_result = writer.write(BufWriter::new(file), &mut gifski::progress::NoProgress {});
    let frames = feeder.join().map_err(|_| anyhow!("GIF feeder panicked"))??;
    wait_ok(child, stderr, "GIF decode")?;
    if frames == 0 {
        let _ = fs::remove_file(out);
        bail!("the selected range contains no frames");
    }
    write_result.context("writing GIF")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(v: &[String]) -> String {
        v.join(" ")
    }

    #[test]
    fn live_pipe_uses_standard_flags_and_even_pad() {
        let a = joined(&live_video_args(641, 481, 30, Quality::Standard, Path::new("/tmp/v.mp4")));
        assert!(a.contains("-f rawvideo -pix_fmt rgba -s 641x481 -r 30 -i pipe:0"));
        assert!(a.contains("-vf pad=ceil(iw/2)*2:ceil(ih/2)*2"));
        assert!(a.contains("-c:v libx264 -preset veryfast -crf 20 -pix_fmt yuv420p"));
        assert!(a.contains("-movflags +faststart"));
    }

    fn clip(audio: &[&str], quality: Quality) -> RecordedClip {
        RecordedClip {
            temp_dir: PathBuf::new(),
            video: "v.mp4".into(),
            video_bytes: 10_000_000,
            audio: audio.iter().map(PathBuf::from).collect(),
            width: 1920,
            height: 1080,
            fps: 30,
            duration: 10.0,
            quality,
        }
    }

    fn trimmed_edit(start: f64, end: f64) -> Edit {
        Edit { trim: Trim { start, end }, ..Edit::new(10.0) }
    }

    #[test]
    fn mux_untrimmed_copies_video_and_encodes_aac() {
        let a = joined(&mux_args(&clip(&["mic.wav"], Quality::High), &Edit::new(10.0), &[], Path::new("out.mp4")));
        assert!(a.contains("-map 0:v -map 1:a"));
        assert!(a.contains("-c:v copy"));
        assert!(a.contains("-c:a aac -b:a 192k -movflags +faststart out.mp4"));
        assert!(!a.contains("-ss") && !a.contains("-vf") && !a.contains("-af"));
    }

    #[test]
    fn mux_trimmed_reencodes_and_trims_every_input() {
        let clip = clip(&["mic.wav", "sys.wav"], Quality::Standard);
        let a = joined(&mux_args(&clip, &trimmed_edit(1.0, 2.5), &[], Path::new("out.mp4")));
        assert!(a.contains("-ss 0.9833 -i v.mp4"));
        assert!(a.contains("-ss 1.000000 -to 2.500000 -i mic.wav -ss 1.000000 -to 2.500000 -i sys.wav"));
        assert!(a.contains("-frames:v 45"));
        assert!(a.contains("amix=inputs=2"));
        assert!(a.contains("-map [aout]"));
        assert!(a.contains("-c:v libx264 -preset veryfast -crf 20 -pix_fmt yuv420p"));
        assert!(a.contains(EVEN_PAD_FILTER));
    }

    #[test]
    fn high_quality_lowers_crf_everywhere() {
        let live = joined(&live_video_args(1920, 1080, 60, Quality::High, Path::new("v.mp4")));
        assert!(live.contains("-c:v libx264 -preset veryfast -crf 16 -pix_fmt yuv420p"));
        let trimmed = joined(&mux_args(&clip(&[], Quality::High), &trimmed_edit(0.0, 1.0), &[], Path::new("o.mp4")));
        assert!(trimmed.contains("-crf 16"));
    }

    #[test]
    fn quality_keys_roundtrip() {
        for q in [Quality::Standard, Quality::High] {
            assert_eq!(Quality::from_key(q.key()), Some(q));
        }
        assert_eq!(Quality::from_key("high\n"), Some(Quality::High));
        assert_eq!(Quality::from_key("ultra"), None);
        assert_eq!(Quality::default().crf(), 20);
    }

    #[test]
    fn mux_without_audio_has_no_audio_codec() {
        let a = joined(&mux_args(&clip(&[], Quality::Standard), &Edit::new(10.0), &[], Path::new("o.mp4")));
        assert!(!a.contains("aac"));
    }

    #[test]
    fn speed_changes_the_sound_with_the_picture() {
        let edit = |speed| Edit { speed, ..Edit::new(10.0) };
        let one = |speed| joined(&mux_args(&clip(&["m.wav"], Quality::Standard), &edit(speed), &[], Path::new("o.mp4")));
        assert!(one(2.0).contains("setpts=(PTS-STARTPTS)/2,fps=30:round=up"));
        assert!(one(2.0).contains(",atempo=2,atrim=end=5.000000 "));
        assert!(one(4.0).contains(",atempo=2,atempo=2,atrim"));
        assert!(one(0.5).contains("-af apad=pad_dur=1,atempo=0.5,atrim"));
        assert!(one(0.5).contains("-frames:v 600"));
        let two = joined(&mux_args(&clip(&["m.wav", "s.wav"], Quality::Standard), &edit(1.5), &[], Path::new("o.mp4")));
        assert!(two.contains("normalize=0,apad=pad_dur=1,atempo=1.5,atrim=end=6.666667[aout]"));
    }

    #[test]
    fn crop_is_even_large_enough_and_inside() {
        let fit = |x, y, width, height| {
            let c = Crop { x, y, width, height }.fit((1920, 1080));
            (c.x, c.y, c.width, c.height)
        };
        assert_eq!(fit(10, 20, 640, 360), (10, 20, 640, 360));
        assert_eq!(fit(11, 21, 639, 359), (10, 20, 640, 360));
        assert_eq!(fit(1900, 1079, 640, 3), (1280, 1064, 640, 16));
        assert_eq!(fit(0, 0, 9999, 9999), (0, 0, 1920, 1080));
        let tiny = Crop { x: 5, y: 5, width: 1, height: 1 }.fit((8, 20));
        assert_eq!(tiny, Crop { x: 0, y: 4, width: 8, height: 16 });
    }

    #[test]
    fn size_estimate_follows_crop_and_speed() {
        let clip = clip(&["m.wav"], Quality::Standard);
        let base = Edit::new(10.0);
        assert_eq!(base.estimate_bytes(&clip), 10_240_000);
        let crop = Some(Crop { x: 0, y: 0, width: 960, height: 540 });
        assert_eq!(Edit { crop, ..base.clone() }.estimate_bytes(&clip), 2_740_000);
        assert_eq!(Edit { speed: 2.0, ..base.clone() }.estimate_bytes(&clip), 5_120_000);
        assert_eq!(Edit { speed: 0.5, ..base.clone() }.estimate_bytes(&clip), 10_480_000);
        assert_eq!(Edit { speed: 2.0, ..trimmed_edit(0.0, 5.0) }.duration(30), 2.5);
        let cuts = vec![Trim { start: 2.0, end: 4.0 }, Trim { start: 5.0, end: 8.0 }];
        let cut = Edit { cuts, ..base.clone() };
        assert_eq!((cut.duration(30), cut.estimate_bytes(&clip)), (5.0, 5_120_000));
    }

    #[test]
    fn trim_effective() {
        assert_eq!(Trim { start: 0.0, end: 10.0 }.effective(10.0), None);
        assert_eq!(Trim { start: -1.0, end: 99.0 }.effective(10.0), None);
        assert_eq!(
            Trim { start: 2.0, end: 5.0 }.effective(10.0),
            Some(Trim { start: 2.0, end: 5.0 })
        );
    }

    #[test]
    fn size_estimate_scales_with_the_kept_part() {
        assert_eq!(estimate_mp4_bytes(10_000_000, 10.0, 10.0, false), 10_000_000);
        assert_eq!(estimate_mp4_bytes(10_000_000, 10.0, 2.5, false), 2_500_000);
        assert_eq!(estimate_mp4_bytes(10_000_000, 10.0, 5.0, true), 5_120_000);
        assert_eq!(estimate_mp4_bytes(1000, 0.0, 0.0, true), 1000);
    }

    #[test]
    fn trim_ends_never_cross_or_leave_the_clip() {
        let mut t = Trim { start: 0.0, end: 10.0 };
        t.set_start(4.0, 10.0);
        t.set_end(6.0, 10.0);
        assert_eq!(t, Trim { start: 4.0, end: 6.0 });
        t.set_start(9.0, 10.0);
        assert!(t.start < t.end);
        t.set_start(-1.0, 10.0);
        t.set_end(99.0, 10.0);
        assert_eq!(t, Trim { start: 0.0, end: 10.0 });
        t.set_end(-5.0, 10.0);
        assert!(t.end > t.start);
    }

    #[test]
    fn gif_size_caps_width_and_stays_even() {
        assert_eq!(gif_size(640, 480), (640, 480));
        assert_eq!(gif_size(2560, 1440), (1280, 720));
        let (w, h) = gif_size(3001, 1001);
        assert_eq!((w % 2, h % 2), (0, 0));
        assert!(w <= GIF_MAX_WIDTH);
    }

    /// The size that the app shows is the size that is saved.
    #[test]
    fn large_gifs_are_not_made_smaller() {
        let Ok(ff) = ffmpeg::locate() else { return };
        let dir = std::env::temp_dir().join(format!("clip-forge-gif-size-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let video = dir.join("video.mp4");
        let made = ffmpeg::command(&ff)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=5:d=1", "-pix_fmt", "yuv420p"])
            .arg(&video)
            .status();
        assert!(made.unwrap().success());
        let clip = RecordedClip {
            temp_dir: dir.clone(),
            video,
            video_bytes: 0,
            audio: vec![],
            width: 1920,
            height: 1080,
            fps: 5,
            duration: 1.0,
            quality: Quality::High,
        };
        let gif = dir.join("out.gif");
        export_gif(&ff, &clip, &Edit::new(1.0), &gif).unwrap();
        let b = fs::read(&gif).unwrap();
        let size = (u16::from_le_bytes([b[6], b[7]]), u16::from_le_bytes([b[8], b[9]]));
        assert_eq!(size, (1280, 720));
        clip.discard();
    }

    /// End-to-end through the real ffmpeg binary (skipped when none is installed): odd-sized RGBA
    /// frames over stdin, WAV mux, trimmed re-encode and GIF export.
    #[test]
    fn real_ffmpeg_pipeline() {
        let Ok(ff) = ffmpeg::locate() else {
            eprintln!("ffmpeg not found; skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("clip-forge-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (w, h, fps) = (101u32, 57u32, 30u32);

        let (tx, rx) = crossbeam_channel::bounded(3);
        let video = dir.join("video.mp4");
        let enc = spawn_live_encoder(ff.clone(), fps, Quality::High, video.clone(), Arc::default(), rx);
        tx.send(CaptureEvent::Started { width: w, height: h }).unwrap();
        for i in 0..60u32 {
            let v = (i * 4) as u8;
            let frame: Vec<u8> = (0..w * h).flat_map(|_| [v, 255 - v, 128, 255]).collect();
            tx.send(CaptureEvent::Frame(std::sync::Arc::new(frame))).unwrap();
        }
        drop(tx);
        assert_eq!(enc.join().unwrap().unwrap(), (102, 58));

        let wav = dir.join("mic.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut wr = hound::WavWriter::create(&wav, spec).unwrap();
        for i in 0..96_000 {
            let s = (i as f32 * 0.05).sin() * 0.3;
            wr.write_sample(s).unwrap();
            wr.write_sample(s).unwrap();
        }
        wr.finalize().unwrap();

        let clip = RecordedClip {
            temp_dir: dir.clone(),
            video,
            video_bytes: 0,
            audio: vec![wav.clone(), wav],
            width: 102,
            height: 58,
            fps,
            duration: 2.0,
            quality: Quality::High,
        };
        let mp4 = dir.join("out.mp4");
        export_mp4(&ff, &clip, &Edit::new(2.0), &mp4).unwrap();
        let trimmed = dir.join("trim.mp4");
        export_mp4(&ff, &clip, &trimmed_edit(0.5, 1.5), &trimmed).unwrap();
        let gif = dir.join("out.gif");
        export_gif(&ff, &clip, &trimmed_edit(0.0, 1.0), &gif).unwrap();

        for f in [&mp4, &trimmed, &gif] {
            assert!(fs::metadata(f).unwrap().len() > 100, "{} empty", f.display());
        }
        assert_eq!(&fs::read(&gif).unwrap()[..6], b"GIF89a");
        clip.discard();
    }

    const W: u32 = 320;
    const H: u32 = 128;

    /// Frame `n`: the bits of `n` as black and white 16 px cells, four by four, repeated all over
    /// the picture.
    fn counter_frame(n: u32) -> Vec<u8> {
        (0..H)
            .flat_map(|y| (0..W).map(move |x| (x, y)))
            .flat_map(|(x, y)| {
                let bit = x / 16 % 4 + 4 * (y / 16 % 4);
                let v = if n >> bit & 1 == 1 { 235 } else { 16 };
                [v, v, v, 255]
            })
            .collect()
    }

    /// Counters of all frames of a video or GIF; `bit0` is a pixel in the cell of bit 0.
    fn counters(ff: &Path, file: &Path, (w, h): (u32, u32), bit0: (u32, u32)) -> Vec<u32> {
        let out = ffmpeg::command(ff)
            .args(["-v", "error", "-i"])
            .arg(file)
            .args(["-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"])
            .output()
            .unwrap();
        assert_eq!(out.stdout.len() % (w * h * 3) as usize, 0, "unexpected picture size");
        let green = |f: &[u8], x: u32, y: u32| f[((y * w + x) * 3 + 1) as usize] > 128;
        out.stdout
            .chunks((w * h * 3) as usize)
            .map(|f| {
                (0..16u32)
                    .filter(|b| green(f, bit0.0 + b % 4 * 16, bit0.1 + b / 4 * 16))
                    .map(|b| 1 << b)
                    .sum()
            })
            .collect()
    }

    /// Real exports of a clip whose frames carry their number (skipped without ffmpeg): every
    /// format, speed and frame rate has to contain exactly the expected frames and pixels.
    #[test]
    fn edits_keep_exactly_the_expected_frames() {
        let Ok(ff) = ffmpeg::locate() else { return };
        for fps in [30u32, 60] {
            let dir = std::env::temp_dir().join(format!("clip-forge-edit-{fps}-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let (tx, rx) = crossbeam_channel::bounded(3);
            let video = dir.join("video.mp4");
            let enc = spawn_live_encoder(ff.clone(), fps, Quality::High, video.clone(), Arc::default(), rx);
            tx.send(CaptureEvent::Started { width: W, height: H }).unwrap();
            for i in 0..90 {
                tx.send(CaptureEvent::Frame(Arc::new(counter_frame(i)))).unwrap();
            }
            drop(tx);
            enc.join().unwrap().unwrap();
            let duration = 90.0 / f64::from(fps);
            let clip = RecordedClip {
                temp_dir: dir.clone(),
                video,
                video_bytes: 0,
                audio: Vec::new(),
                width: W,
                height: H,
                fps,
                duration,
                quality: Quality::High,
            };
            // Off the 64 px grid, so a crop at the wrong place reads wrong counters.
            let crop = Crop { x: 32, y: 16, width: 130, height: 112 };
            // Frame 23 is one whose time rounds up to three decimals, frame 90 is the end.
            for (first, last) in [(0u32, 90u32), (23, 61), (47, 90), (89, 90)] {
                let at = |f: u32| f64::from(f) / f64::from(fps);
                for (speed, crop) in SPEEDS.into_iter().flat_map(|v| [(v, None), (v, Some(crop))]) {
                    let edit = Edit { trim: Trim { start: at(first), end: at(last) }, crop, speed, ..Edit::new(duration) };
                    let size = edit.size(&clip);
                    let bit0 = if crop.is_some() { (40, 56) } else { (8, 8) };
                    let expected = |out_fps: u32| -> Vec<u32> {
                        let step = f64::from(fps) * speed / f64::from(out_fps);
                        let n = (f64::from(last - first) / step).round().max(1.0) as u32;
                        (0..n).map(|i| (first + (f64::from(i) * step).floor() as u32).min(last - 1)).collect()
                    };
                    let what = format!("{fps} fps, {first}..{last}, {speed}x, {crop:?}");
                    let mp4 = dir.join("out.mp4");
                    export_mp4(&ff, &clip, &edit, &mp4).unwrap();
                    assert_eq!(counters(&ff, &mp4, size, bit0), expected(fps), "mp4, {what}");
                    if first != 23 || crop.is_some() == (speed == 1.0) {
                        continue; // GIF encoding is slow, so only a few of them.
                    }
                    let gif = dir.join("out.gif");
                    export_gif(&ff, &clip, &edit, &gif).unwrap();
                    let mut want = expected(30);
                    let mut got = counters(&ff, &gif, size, bit0);
                    // GIF encoders merge equal frames into one longer one.
                    want.dedup();
                    got.dedup();
                    assert_eq!(got, want, "gif, {what}");
                }
            }
            clip.discard();
        }
    }

    /// Records `frames` numbered frames into `dir` (skipped without ffmpeg).
    fn numbered_clip(ff: &Path, dir: &Path, fps: u32, frames: u32) -> RecordedClip {
        let (tx, rx) = crossbeam_channel::bounded(3);
        let video = dir.join("video.mp4");
        let enc = spawn_live_encoder(ff.to_path_buf(), fps, Quality::High, video.clone(), Arc::default(), rx);
        tx.send(CaptureEvent::Started { width: W, height: H }).unwrap();
        for i in 0..frames {
            tx.send(CaptureEvent::Frame(Arc::new(counter_frame(i)))).unwrap();
        }
        drop(tx);
        enc.join().unwrap().unwrap();
        let duration = f64::from(frames) / f64::from(fps);
        RecordedClip { temp_dir: dir.into(), video, width: W, height: H, fps, duration, ..clip(&[], Quality::High) }
    }

    fn cut(first: u32, last: u32, fps: u32) -> Trim {
        Trim { start: f64::from(first) / f64::from(fps), end: f64::from(last) / f64::from(fps) }
    }

    #[test]
    fn cut_pieces_are_missing_from_every_format() {
        let Ok(ff) = ffmpeg::locate() else { return };
        for fps in [30, 60] {
            let dir = tempfile::tempdir().unwrap();
            let clip = numbered_clip(&ff, dir.path(), fps, 90);
            let crop = Crop { x: 32, y: 16, width: 130, height: 112 };
            for (trim, cuts, kept) in [
                ((0, 90), vec![(30, 50)], vec![(0, 30), (50, 90)]),
                ((7, 81), vec![(20, 21), (40, 60)], vec![(7, 20), (21, 40), (60, 81)]),
                // Pieces over the ends of the kept range, and outside of it.
                ((20, 70), vec![(2, 5), (10, 30), (60, 80)], vec![(30, 60)]),
            ] {
                let kept: Vec<u32> = kept.into_iter().flat_map(|(a, b)| a..b).collect();
                for (speed, crop) in [(1.0, None), (2.0, Some(crop)), (0.5, None)] {
                    let edit = Edit {
                        trim: cut(trim.0, trim.1, fps),
                        cuts: cuts.iter().map(|(a, b)| cut(*a, *b, fps)).collect(),
                        crop,
                        speed,
                        ..Edit::new(clip.duration)
                    };
                    let bit0 = if crop.is_some() { (40, 56) } else { (8, 8) };
                    let expected = |out: u32| -> Vec<u32> {
                        let step = f64::from(fps) * speed / f64::from(out);
                        let n = (kept.len() as f64 / step).round() as usize;
                        (0..n).map(|i| kept[((i as f64 * step) as usize).min(kept.len() - 1)]).collect()
                    };
                    let mp4 = dir.path().join("out.mp4");
                    export_mp4(&ff, &clip, &edit, &mp4).unwrap();
                    let got = counters(&ff, &mp4, edit.size(&clip), bit0);
                    assert_eq!(got, expected(fps), "{fps} fps, {trim:?}, {cuts:?}, {speed}x");
                    let secs = got.len() as f64 / f64::from(fps);
                    assert!((edit.duration(fps) - secs).abs() < 0.02, "shown length");
                    if speed == 2.0 {
                        let gif = dir.path().join("out.gif");
                        export_gif(&ff, &clip, &edit, &gif).unwrap();
                        let (mut want, mut got) = (expected(30), counters(&ff, &gif, edit.size(&clip), bit0));
                        want.dedup();
                        got.dedup();
                        assert_eq!(got, want, "gif, {fps} fps, {cuts:?}");
                    }
                }
            }
        }
    }

    /// Short tones mark three moments. After cutting between them they have to sit where the
    /// pictures of those moments are, also when one of the tracks ends early.
    #[test]
    fn sound_stays_with_the_picture_over_cuts() {
        const RATE: usize = 48_000;
        let Ok(ff) = ffmpeg::locate() else { return };
        let dir = tempfile::tempdir().unwrap();
        let clip = numbered_clip(&ff, dir.path(), 30, 180);
        let track = |name: &str, tones: &[f64], secs: f64| {
            let path = dir.path().join(name);
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: RATE as u32,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            };
            let mut wr = hound::WavWriter::create(&path, spec).unwrap();
            for i in 0..(RATE as f64 * secs) as usize {
                let at = i as f64 / RATE as f64;
                let on = tones.iter().any(|t| (*t..t + 0.1).contains(&at));
                let v = if on { (at * 1000.0 * std::f64::consts::TAU).sin() as f32 * 0.3 } else { 0.0 };
                wr.write_sample(v).unwrap();
                wr.write_sample(v).unwrap();
            }
            wr.finalize().unwrap();
            path
        };
        let one = track("mic.wav", &[0.5, 2.5, 5.0], 6.0);
        // Stops in the middle of the first kept part.
        let short = track("system.wav", &[0.5], 0.7);
        let cuts = vec![Trim { start: 1.0, end: 2.0 }, Trim { start: 3.0, end: 4.5 }];
        for audio in [vec![one.clone()], vec![short, one]] {
            let clip = RecordedClip { audio, ..clip.clone() };
            for speed in [1.0, 2.0] {
                let edit = Edit { cuts: cuts.clone(), speed, ..Edit::new(6.0) };
                let out = dir.path().join("out.mp4");
                export_mp4(&ff, &clip, &edit, &out).unwrap();
                let mut cmd = ffmpeg::command(&ff);
                cmd.args(["-v", "error", "-i"]).arg(&out);
                let pcm = cmd.args(["-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1"]).output().unwrap().stdout;
                let loud: Vec<f64> = pcm
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| f32::from_le_bytes(**b).abs() > 0.1)
                    .map(|(i, _)| i as f64 / RATE as f64)
                    .collect();
                let mut starts = vec![loud[0]];
                starts.extend(loud.windows(2).filter(|w| w[1] - w[0] > 0.1).map(|w| w[1]));
                let want = [0.5, 1.5, 2.5].map(|t| t / speed);
                assert_eq!(starts.len(), 3, "{starts:?}");
                assert!(starts.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.03), "{speed}x: {starts:?}");
                let secs = pcm.len() as f64 / 4.0 / RATE as f64;
                assert!((secs - 3.5 / speed).abs() < 0.05, "{speed}x: {secs} long");
            }
        }
    }

    /// Marks have to be on exactly their frames and at their place, whatever else is changed, and
    /// have their own colour.
    #[test]
    fn marks_are_burnt_in_at_their_time_and_place() {
        use crate::draw::{COLORS, Kind, Size};
        let Ok(ff) = ffmpeg::locate() else { return };
        for fps in [30, 60] {
            let dir = tempfile::tempdir().unwrap();
            let clip = numbered_clip(&ff, dir.path(), fps, 60);
            let secs = |f: u32| f64::from(f) / f64::from(fps);
            let bar = |x: f32, color, when: Option<(u32, u32)>| Mark {
                kind: Kind::Box,
                from: (x, 40.0),
                to: (x + 2.0, 100.0),
                color,
                size: Size::Large,
                when: when.map(|(a, b)| (secs(a), secs(b))),
            };
            let marks = vec![bar(80.0, COLORS[0], None), bar(200.0, COLORS[2], Some((13, 38)))];
            for (trim, cuts, crop, speed) in [
                ((0, 60), vec![], None, 1.0),
                ((5, 60), vec![(20, 30)], Some(Crop { x: 32, y: 16, width: 230, height: 100 }), 1.0),
                ((20, 50), vec![], None, 1.0),
                ((0, 60), vec![(10, 12)], None, 2.0),
            ] {
                let edit = Edit {
                    trim: cut(trim.0, trim.1, fps),
                    cuts: cuts.iter().map(|(a, b)| cut(*a, *b, fps)).collect(),
                    marks: marks.clone(),
                    crop,
                    speed,
                    ..Edit::new(clip.duration)
                };
                let kept: Vec<u32> = (trim.0..trim.1).filter(|f| !cuts.iter().any(|(a, b)| (*a..*b).contains(f))).collect();
                let (w, h) = edit.size(&clip);
                let (left, top) = crop.map_or((0, 0), |c| (c.x, c.y));
                for format in ["mp4", "gif"] {
                    let out = dir.path().join(format!("o.{format}"));
                    let export = if format == "gif" { export_gif } else { export_mp4 };
                    export(&ff, &clip, &edit, &out).unwrap();
                    let mut cmd = ffmpeg::command(&ff);
                    // GIFs leave out frames that repeat the one before, so go by their times.
                    let out_fps = if format == "gif" { 30 } else { fps };
                    cmd.args(["-v", "error", "-i"]).arg(&out);
                    cmd.args(["-r", &out_fps.to_string(), "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"]);
                    let raw = cmd.output().unwrap().stdout;
                    let frames: Vec<&[u8]> = raw.chunks((w * h * 3) as usize).collect();
                    assert!(frames.len() > 10);
                    let near = |f: &[u8], x: u32, color: [u8; 3]| {
                        let i = (((70 - top) * w + x - left) * 3) as usize;
                        f[i..i + 3].iter().zip(color).all(|(a, b)| a.abs_diff(b) < 40)
                    };
                    let what = format!("{fps} fps, {format}, {trim:?}, {cuts:?}, {speed}x");
                    assert!(frames.iter().all(|f| near(f, 81, COLORS[0])), "{what}: always there, and red");
                    let step = f64::from(fps) * speed / f64::from(out_fps);
                    let shown: Vec<bool> = frames.iter().map(|f| near(f, 201, COLORS[2])).collect();
                    let want: Vec<bool> = (0..frames.len())
                        .map(|i| (13..38).contains(&kept[((i as f64 * step) as usize).min(kept.len() - 1)]))
                        .collect();
                    if format == "mp4" {
                        assert_eq!(shown, want, "{what}");
                    } else {
                        // Times in a GIF are whole hundredths of a second.
                        let count = |v: &[bool]| v.iter().filter(|s| **s).count();
                        assert!(count(&shown).abs_diff(count(&want)) <= 2, "{what}: {shown:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn pieces_never_cross_or_touch_other_pieces() {
        let mut e = Edit::new(9.0);
        assert_eq!(e.add_cut(30), Some(0));
        let first = e.cuts[0];
        assert!(first.start > 2.0 && first.end < 7.0 && first.len() > 4.0, "{first:?}");
        e.move_cut(0, false, 5.0, 9.0);
        assert_eq!(e.add_cut(30), Some(1), "in the longer rest");
        e.move_cut(0, false, 99.0, 9.0);
        assert_eq!(e.cuts[0].end, e.cuts[1].start);
        e.move_cut(1, true, 0.0, 9.0);
        assert_eq!(e.cuts[1].start, e.cuts[0].end);
        e.move_cut(1, false, 99.0, 9.0);
        e.move_cut(0, true, -1.0, 9.0);
        assert!(e.kept(30).is_empty(), "everything is gone");
        assert_eq!(e.add_cut(30), None);
        assert_eq!(Edit::new(1.0 / 30.0).add_cut(30), None, "a single frame");
    }

    /// A tone from 1.0 s to 1.5 s has to start and end where the picture says, at its own pitch.
    #[test]
    fn sound_follows_the_speed() {
        const RATE: usize = 48_000;
        let Ok(ff) = ffmpeg::locate() else { return };
        let dir = std::env::temp_dir().join(format!("clip-forge-sound-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let video = dir.join("video.mp4");
        let (tx, rx) = crossbeam_channel::bounded(3);
        let enc = spawn_live_encoder(ff.clone(), 30, Quality::Standard, video.clone(), Arc::default(), rx);
        tx.send(CaptureEvent::Started { width: W, height: H }).unwrap();
        for i in 0..90 {
            tx.send(CaptureEvent::Frame(Arc::new(counter_frame(i)))).unwrap();
        }
        drop(tx);
        enc.join().unwrap().unwrap();
        let wav = dir.join("mic.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: RATE as u32,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut wr = hound::WavWriter::create(&wav, spec).unwrap();
        for i in 0..RATE * 3 {
            let on = (RATE..RATE * 3 / 2).contains(&i);
            let v = if on { (i as f32 / RATE as f32 * 1000.0 * std::f32::consts::TAU).sin() * 0.3 } else { 0.0 };
            wr.write_sample(v).unwrap();
            wr.write_sample(v).unwrap();
        }
        wr.finalize().unwrap();

        for audio in [vec![wav.clone()], vec![wav.clone(), wav]] {
            let clip = RecordedClip {
                temp_dir: dir.clone(),
                video: video.clone(),
                audio,
                width: W,
                height: H,
                duration: 3.0,
                ..clip(&[], Quality::Standard)
            };
            for speed in SPEEDS {
                let edit = Edit { trim: Trim { start: 0.5, end: 2.5 }, speed, ..Edit::new(3.0) };
                let out = dir.join("out.mp4");
                export_mp4(&ff, &clip, &edit, &out).unwrap();
                let pcm = ffmpeg::command(&ff)
                    .args(["-v", "error", "-i"])
                    .arg(&out)
                    .args(["-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1"])
                    .output()
                    .unwrap()
                    .stdout;
                let pcm: Vec<f32> = pcm.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
                let secs = |i: usize| i as f64 / RATE as f64;
                let from = pcm.iter().position(|v| v.abs() > 0.1).unwrap();
                let to = pcm.iter().rposition(|v| v.abs() > 0.1).unwrap();
                let near = |got: f64, want: f64| (got - want).abs() < 0.05;
                assert!(near(secs(from), 0.5 / speed), "{speed}x: starts at {}", secs(from));
                assert!(near(secs(to), 1.0 / speed), "{speed}x: ends at {}", secs(to));
                assert!(near(secs(pcm.len()), 2.0 / speed), "{speed}x: {} long", secs(pcm.len()));
                let waves = pcm[from..to].windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
                let pitch = waves as f64 / secs(to - from);
                assert!((pitch - 1000.0).abs() < 60.0, "{speed}x: {pitch} Hz");
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_hidden_part_forces_a_new_encode() {
        let hidden = vec![Crop { x: 10, y: 20, width: 100, height: 60 }];
        let edit = Edit { hidden, ..Edit::new(10.0) };
        let clip = clip(&[], Quality::Standard);
        let a = joined(&mux_args(&clip, &edit, &[], Path::new("o.mp4")));
        assert!(!a.contains("-c:v copy"), "the untouched picture must never be saved");
        assert!(a.contains("scale=2:1:flags=area"), "one block covers 54 pixels: {a}");
        let crop = Some(Crop { x: 0, y: 0, width: 200, height: 200 });
        for cover in [Cover::Blur, Cover::Solid] {
            let edit = Edit { cover, crop, ..edit.clone() };
            let (gif, ..) = gif_decode_args(&clip, &edit, &[]);
            let gif = joined(&gif);
            let hide = gif.find(if cover == Cover::Solid { "drawbox" } else { "overlay=10:20" }).unwrap();
            assert!(hide < gif.find("crop=200:200").unwrap() && hide < gif.find("lanczos").unwrap());
        }
    }

    /// Two clips that differ only inside the hidden boxes must come out (nearly) the same, in
    /// every format, and everything outside must stay as it was (skipped without ffmpeg).
    #[test]
    fn hidden_parts_cannot_be_told_apart() {
        let Ok(ff) = ffmpeg::locate() else { return };
        let dir = tempfile::tempdir().unwrap();
        // The second box reaches the picture's corner and is as small as they get.
        let boxes = [
            Crop { x: 96, y: 40, width: 120, height: 34 },
            Crop { x: W - 16, y: H - 16, width: 16, height: 16 },
        ];
        let inside = |x: u32, y: u32| {
            boxes.iter().any(|b| (b.x..b.x + b.width).contains(&x) && (b.y..b.y + b.height).contains(&y))
        };
        // Stripes like letters: light and dark every 4 pixels, shifted by `secret`.
        let record = |secret: u32| {
            let video = dir.path().join(format!("v{secret}.mp4"));
            let (tx, rx) = crossbeam_channel::bounded(3);
            let enc = spawn_live_encoder(ff.clone(), 30, Quality::High, video.clone(), Arc::default(), rx);
            tx.send(CaptureEvent::Started { width: W, height: H }).unwrap();
            let pixel = |x, y| match (inside(x, y), (x + secret) / 4 % 2) {
                (true, 0) => [16, 16, 16, 255],
                (true, _) => [235, 235, 235, 255],
                _ => [40, 160, 90, 255],
            };
            let frame: Vec<u8> = (0..H).flat_map(|y| (0..W).map(move |x| (x, y))).flat_map(|(x, y)| pixel(x, y)).collect();
            let frame = Arc::new(frame);
            for _ in 0..15 {
                tx.send(CaptureEvent::Frame(frame.clone())).unwrap();
            }
            drop(tx);
            enc.join().unwrap().unwrap();
            RecordedClip { video, width: W, height: H, duration: 0.5, ..clip(&[], Quality::High) }
        };
        let clips = [record(0), record(4)];
        let green = |file: &Path| -> Vec<u8> {
            let mut cmd = ffmpeg::command(&ff);
            cmd.args(["-v", "error", "-i"]).arg(file);
            let out = cmd.args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"]).output().unwrap();
            out.stdout.as_chunks::<3>().0.iter().map(|p| p[1]).collect()
        };
        let largest = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        let open = clips.each_ref().map(|c| green(&c.video));
        assert!(largest(&open[0], &open[1]) > 150, "the test pattern must differ to begin with");
        for cover in [Cover::Blur, Cover::Solid] {
            for (format, speed) in [("mp4", 1.0), ("mp4", 2.0), ("gif", 1.0)] {
                let edit = Edit { hidden: boxes.to_vec(), cover, speed, ..Edit::new(0.5) };
                let saved = clips.each_ref().map(|c| {
                    let out = dir.path().join(format!("o.{format}"));
                    let export = if format == "gif" { export_gif } else { export_mp4 };
                    export(&ff, c, &edit, &out).unwrap();
                    green(&out)
                });
                let what = format!("{cover:?} {format} {speed}x");
                assert_eq!(saved[0].len() % (W * H) as usize, 0);
                assert!(largest(&saved[0], &saved[1]) <= 24, "{what}: {}", largest(&saved[0], &saved[1]));
                // One frame, a few pixels away from any box.
                let far = |i: usize| {
                    let (x, y) = (i as u32 % W, i as u32 / W);
                    (x < 80 || (232..W - 32).contains(&x)) && y < H - 32
                };
                let kept = saved[0][..(W * H) as usize].iter().enumerate().filter(|(i, _)| far(*i));
                assert!(kept.clone().all(|(_, v)| v.abs_diff(160) < 12), "{what}: the rest changed");
            }
        }
    }

    #[test]
    fn even_rounds_up() {
        assert_eq!(even(5), 6);
        assert_eq!(even(6), 6);
    }
}
