//! Audio input: device enumeration, a live RMS level meter and lock-free WAV recording.
//!
//! Each [`AudioInput`] owns a dedicated thread that holds the `cpal` stream (or, for a single
//! application, the [`crate::app_audio`] capture). The real-time
//! callback converts samples to `f32`, publishes an RMS level through an `AtomicU32`, and, while a
//! recording is armed and the video clock is running, pushes samples into a lock-free SPSC ring
//! buffer. A separate writer thread drains the ring buffer into a temporary `.wav` file.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, FromSample, SampleFormat, SizedSample, StreamConfig, SupportedStreamConfig};
use crossbeam_channel::{Receiver, Sender, bounded};
use ringbuf::traits::{Consumer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};

use crate::app_audio::{self, AppCapture, AudioApp};
use crate::capture::SessionControl;

/// Live input level in `0.0..=1.0`, shared lock-free between the audio callback and the UI.
#[derive(Clone, Default)]
pub struct LevelMeter(Arc<AtomicU32>);

impl LevelMeter {
    pub fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed);
    }
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputDeviceInfo {
    /// Stable `cpal` device id string.
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Enumerate microphone-capable input devices on the default host.
pub fn list_input_devices() -> Vec<InputDeviceInfo> {
    let host = cpal::default_host();
    let default_id = host
        .default_input_device()
        .and_then(|d| d.id().ok())
        .map(|id| id.to_string());
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    devices
        .filter_map(|d| {
            let id = d.id().ok()?.to_string();
            let name = d
                .description()
                .map(|desc| desc.name().to_string())
                .unwrap_or_else(|_| id.clone());
            Some(InputDeviceInfo { is_default: Some(&id) == default_id.as_ref(), id, name })
        })
        .collect()
}

/// Which signal an [`AudioInput`] records.
#[derive(Clone, Debug)]
pub enum AudioSource {
    /// A microphone; `None` selects the system default input.
    Mic(Option<String>),
    /// Desktop audio (loopback on Windows/macOS, a PulseAudio/PipeWire monitor on Linux).
    System,
    /// One application's audio only (see [`crate::app_audio`]).
    App(AudioApp),
}

/// Keeps an open source running; dropping it closes the source.
#[allow(dead_code)] // held only for its Drop
enum Running {
    Device(cpal::Stream),
    App(AppCapture),
}

#[derive(Clone, Copy, Debug)]
struct Format {
    channels: u16,
    sample_rate: u32,
}

/// Done flag, writer thread and output path of an in-progress WAV recording.
type ActiveWriter = (Arc<AtomicBool>, JoinHandle<(HeapCons<f32>, Result<()>)>, PathBuf);

/// A running input stream plus, optionally, an in-progress WAV recording.
pub struct AudioInput {
    stop_tx: Sender<()>,
    stream_thread: Option<JoinHandle<()>>,
    armed: Arc<AtomicBool>,
    format: Format,
    consumer: Option<HeapCons<f32>>,
    writer: Option<ActiveWriter>,
}

impl AudioInput {
    /// Open the source and start metering immediately. Samples are only recorded after
    /// [`Self::start_recording`] and only while `control.audio_active()` holds.
    pub fn open(source: AudioSource, meter: LevelMeter, control: Arc<SessionControl>) -> Result<Self> {
        let armed = Arc::new(AtomicBool::new(false));
        let (stop_tx, stop_rx) = bounded::<()>(1);
        let (ready_tx, ready_rx) = bounded::<Result<(Format, HeapCons<f32>)>>(1);
        let armed_cb = armed.clone();
        let stream_thread = thread::Builder::new()
            .name("audio-stream".into())
            .spawn(move || stream_thread(source, meter, control, armed_cb, ready_tx, stop_rx))
            .context("spawning audio thread")?;

        let (format, consumer) = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| anyhow!("audio device did not respond"))??;
        Ok(Self {
            stop_tx,
            stream_thread: Some(stream_thread),
            armed,
            format,
            consumer: Some(consumer),
            writer: None,
        })
    }

    /// Begin writing samples to `path` as 32-bit float WAV.
    pub fn start_recording(&mut self, path: &Path) -> Result<()> {
        if self.writer.is_some() {
            bail!("audio recording already in progress");
        }
        let mut consumer = self.consumer.take().ok_or_else(|| anyhow!("audio stream unavailable"))?;
        // Discard anything buffered before this recording began.
        consumer.clear();
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: self.format.sample_rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let wav = match hound::WavWriter::create(path, spec) {
            Ok(w) => w,
            Err(e) => {
                self.consumer = Some(consumer);
                return Err(e).context("creating temporary WAV file");
            }
        };
        let done = Arc::new(AtomicBool::new(false));
        let done_w = done.clone();
        let handle = thread::Builder::new()
            .name("audio-writer".into())
            .spawn(move || write_loop(consumer, wav, done_w))
            .context("spawning audio writer")?;
        self.armed.store(true, Ordering::Release);
        self.writer = Some((done, handle, path.to_path_buf()));
        Ok(())
    }

    /// Disarm the recording without waiting. The returned [`PendingTrack`] finishes the WAV file
    /// (call [`PendingTrack::wait`] off the GUI thread); hand its [`Recycled`] buffer back through
    /// [`Self::recycle`] so this input can record again.
    pub fn stop_recording(&mut self) -> Option<PendingTrack> {
        self.armed.store(false, Ordering::Release);
        let (done, handle, path) = self.writer.take()?;
        done.store(true, Ordering::Release);
        Some(PendingTrack { handle, path })
    }

    pub fn recycle(&mut self, buffer: Recycled) {
        self.consumer = Some(buffer.0);
    }

    pub fn can_record(&self) -> bool {
        self.consumer.is_some() && self.writer.is_none()
    }
}

/// The ring-buffer consumer travelling back from a finished writer thread.
pub struct Recycled(HeapCons<f32>);

/// A WAV file whose writer thread is draining the last samples.
pub struct PendingTrack {
    handle: JoinHandle<(HeapCons<f32>, Result<()>)>,
    path: PathBuf,
}

impl PendingTrack {
    /// Block until the WAV file is finalized.
    pub fn wait(self) -> (Result<PathBuf>, Option<Recycled>) {
        match self.handle.join() {
            Ok((cons, res)) => (res.map(|()| self.path), Some(Recycled(cons))),
            Err(_) => (Err(anyhow!("audio writer panicked")), None),
        }
    }
}

impl Drop for AudioInput {
    fn drop(&mut self) {
        self.armed.store(false, Ordering::Release);
        if let Some((done, handle, _)) = self.writer.take() {
            done.store(true, Ordering::Release);
            let _ = handle.join();
        }
        let _ = self.stop_tx.try_send(());
        if let Some(t) = self.stream_thread.take() {
            let _ = t.join();
        }
    }
}

type WavFile = hound::WavWriter<std::io::BufWriter<std::fs::File>>;

/// Drain the ring buffer into the WAV file until `done` is set. Always hands the consumer back.
fn write_loop(mut consumer: HeapCons<f32>, wav: WavFile, done: Arc<AtomicBool>) -> (HeapCons<f32>, Result<()>) {
    let res = drain_into(&mut consumer, wav, &done);
    (consumer, res)
}

fn drain_into(consumer: &mut HeapCons<f32>, mut wav: WavFile, done: &AtomicBool) -> Result<()> {
    let mut buf = vec![0f32; 8192];
    loop {
        // Read `done` before draining so every sample pushed before stop is written.
        let finishing = done.load(Ordering::Acquire);
        let n = consumer.pop_slice(&mut buf);
        for &s in &buf[..n] {
            wav.write_sample(s)?;
        }
        if n == 0 {
            if finishing {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
    wav.finalize().context("finalizing WAV file")
}

fn stream_thread(
    source: AudioSource,
    meter: LevelMeter,
    control: Arc<SessionControl>,
    armed: Arc<AtomicBool>,
    ready: Sender<Result<(Format, HeapCons<f32>)>>,
    stop: Receiver<()>,
) {
    let opened = match source {
        AudioSource::App(app) => open_app(&app, meter, control, armed),
        source => build_stream(&source, meter, control, armed).and_then(|(stream, format, consumer)| {
            stream.play().map_err(|e| anyhow!("starting audio stream: {e}"))?;
            Ok((Running::Device(stream), format, consumer))
        }),
    };
    let stream = match opened {
        Ok((stream, format, consumer)) => {
            let _ = ready.send(Ok((format, consumer)));
            stream
        }
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = stop.recv();
    drop(stream);
}

/// Ring buffer and sink shared by every source, sized for two seconds of stereo headroom.
fn sink_for(
    format: Format,
    meter: LevelMeter,
    control: Arc<SessionControl>,
    armed: Arc<AtomicBool>,
) -> (Sink, HeapCons<f32>) {
    let capacity = (format.sample_rate as usize * 2 * 2).max(4096);
    let (prod, cons) = HeapRb::<f32>::new(capacity).split();
    let sink = Sink {
        prod,
        meter,
        control,
        armed,
        channels: usize::from(format.channels.max(1)),
        scratch: Vec::with_capacity(16384),
        stereo: Vec::with_capacity(16384),
    };
    (sink, cons)
}

fn open_app(
    app: &AudioApp,
    meter: LevelMeter,
    control: Arc<SessionControl>,
    armed: Arc<AtomicBool>,
) -> Result<(Running, Format, HeapCons<f32>)> {
    let format = Format { channels: app_audio::CHANNELS as u16, sample_rate: app_audio::SAMPLE_RATE };
    let (mut sink, cons) = sink_for(format, meter, control, armed);
    let capture = app_audio::start(app, move |samples| sink.handle(samples))
        .with_context(|| format!("capturing {}", app.name))?;
    Ok((Running::App(capture), format, cons))
}

fn build_stream(
    source: &AudioSource,
    meter: LevelMeter,
    control: Arc<SessionControl>,
    armed: Arc<AtomicBool>,
) -> Result<(cpal::Stream, Format, HeapCons<f32>)> {
    let host = cpal::default_host();
    let candidates: Vec<(Device, SupportedStreamConfig)> = match source {
        AudioSource::Mic(id) => {
            let device = match id {
                Some(id) => host
                    .input_devices()?
                    .find(|d| d.id().is_ok_and(|d| d.to_string() == *id))
                    .or_else(|| host.default_input_device()),
                None => host.default_input_device(),
            }
            .ok_or_else(|| anyhow!("no microphone input device found"))?;
            let cfg = device.default_input_config().context("reading microphone format")?;
            vec![(device, cfg)]
        }
        AudioSource::System => system_audio_candidates(&host),
        AudioSource::App(_) => unreachable!("application audio does not use a cpal device"),
    };
    if candidates.is_empty() {
        bail!("no system audio source available");
    }

    let mut last_err = anyhow!("no system audio source available");
    for (device, supported) in candidates {
        let format = Format {
            channels: supported.channels(),
            sample_rate: supported.sample_rate(),
        };
        let (sink, cons) = sink_for(format, meter.clone(), control.clone(), armed.clone());
        let config: StreamConfig = supported.config();
        let built = match supported.sample_format() {
            SampleFormat::F32 => build::<f32>(&device, &config, sink),
            SampleFormat::I16 => build::<i16>(&device, &config, sink),
            SampleFormat::U16 => build::<u16>(&device, &config, sink),
            SampleFormat::I32 => build::<i32>(&device, &config, sink),
            SampleFormat::I8 => build::<i8>(&device, &config, sink),
            SampleFormat::U8 => build::<u8>(&device, &config, sink),
            SampleFormat::F64 => build::<f64>(&device, &config, sink),
            other => Err(anyhow!("unsupported sample format {other}")),
        };
        match built {
            Ok(stream) => return Ok((stream, format, cons)),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Candidate devices for desktop audio, most likely first.
fn system_audio_candidates(host: &cpal::Host) -> Vec<(Device, SupportedStreamConfig)> {
    const MONITOR_HINTS: &[&str] = &["monitor", "blackhole", "loopback", "soundflower", "stereo mix"];
    let mut out = Vec::new();
    // Linux exposes desktop audio as "Monitor of …" inputs; macOS users may have a virtual device.
    if let Ok(inputs) = host.input_devices() {
        for d in inputs {
            let name = d.description().map(|n| n.name().to_lowercase()).unwrap_or_default();
            if MONITOR_HINTS.iter().any(|h| name.contains(h))
                && let Ok(cfg) = d.default_input_config()
            {
                out.push((d, cfg));
            }
        }
    }
    // Windows (WASAPI) and macOS (CoreAudio aggregate) support loopback on output devices.
    if let Some(d) = host.default_output_device()
        && let Ok(cfg) = d.default_output_config()
    {
        if cfg!(any(target_os = "windows", target_os = "macos")) {
            out.insert(0, (d, cfg));
        } else {
            out.push((d, cfg));
        }
    }
    out
}

struct Sink {
    prod: HeapProd<f32>,
    meter: LevelMeter,
    control: Arc<SessionControl>,
    armed: Arc<AtomicBool>,
    /// Channel count delivered by the device.
    channels: usize,
    scratch: Vec<f32>,
    /// Recorded audio is always interleaved stereo so every track muxes into AAC cleanly.
    stereo: Vec<f32>,
}

impl Sink {
    fn process<T>(&mut self, data: &[T])
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.clear();
        scratch.extend(data.iter().map(|&s| f32::from_sample_(s)));
        self.handle(&scratch);
        self.scratch = scratch;
    }

    /// Meter and (while recording) queue interleaved `f32` samples.
    fn handle(&mut self, samples: &[f32]) {
        self.meter.set(rms_level(samples));
        if self.armed.load(Ordering::Acquire) && self.control.audio_active() {
            to_stereo(samples, self.channels, &mut self.stereo);
            // Never blocks: if the writer falls more than two seconds behind, excess samples drop.
            self.prod.push_slice(&self.stereo);
        }
    }
}

fn build<T>(device: &Device, config: &StreamConfig, mut sink: Sink) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    device
        .build_input_stream::<T, _, _>(
            *config,
            move |data: &[T], _| sink.process(data),
            |err| eprintln!("audio stream error: {err}"),
            None,
        )
        .context("opening audio input stream")
}

/// Interleaved `channels`-channel audio to interleaved stereo: mono is duplicated, extra
/// channels beyond the first two are dropped.
fn to_stereo(input: &[f32], channels: usize, out: &mut Vec<f32>) {
    out.clear();
    for frame in input.chunks_exact(channels) {
        let l = frame[0];
        let r = if channels > 1 { frame[1] } else { l };
        out.extend_from_slice(&[l, r]);
    }
}

/// RMS of `samples`, mapped to a perceptual `0.0..=1.0` meter value (−60 dBFS .. 0 dBFS).
pub fn rms_level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mean_sq = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    let rms = mean_sq.sqrt();
    if rms <= 1e-6 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rms_meter_range() {
        assert_eq!(rms_level(&[]), 0.0);
        assert_eq!(rms_level(&[0.0; 64]), 0.0);
        assert!((rms_level(&[1.0, -1.0, 1.0, -1.0]) - 1.0).abs() < 1e-6);
        let quiet = rms_level(&[0.01; 64]); // −40 dBFS
        assert!((quiet - 1.0 / 3.0).abs() < 1e-3, "{quiet}");
    }

    #[test]
    fn stereo_conversion() {
        let mut out = Vec::new();
        to_stereo(&[0.1, 0.2], 1, &mut out);
        assert_eq!(out, [0.1, 0.1, 0.2, 0.2]);
        to_stereo(&[0.1, 0.2, 0.3, 0.4, 0.5, 0.6], 3, &mut out);
        assert_eq!(out, [0.1, 0.2, 0.4, 0.5]);
    }

    #[test]
    fn level_meter_roundtrip() {
        let m = LevelMeter::default();
        m.set(0.42);
        assert_eq!(m.get(), 0.42);
    }

    #[test]
    fn writer_drains_ring_into_wav() {
        let path = std::env::temp_dir().join(format!("clip-forge-wav-{}.wav", std::process::id()));
        let (mut prod, cons) = HeapRb::<f32>::new(1024).split();
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let wav = hound::WavWriter::create(&path, spec).unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let d = done.clone();
        let h = thread::spawn(move || write_loop(cons, wav, d));
        prod.push_slice(&[0.5; 100]);
        done.store(true, Ordering::Release);
        h.join().unwrap().1.unwrap();
        let r = hound::WavReader::open(&path).unwrap();
        assert_eq!(r.len(), 100);
        let _ = std::fs::remove_file(path);
    }
}
