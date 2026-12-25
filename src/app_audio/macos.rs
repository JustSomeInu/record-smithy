//! macOS: ScreenCaptureKit (macOS 13 and later), using the Screen Recording permission the app
//! already needs for video.
//!
//! A stream is filtered to the chosen application's windows with `capturesAudio` on, which makes
//! ScreenCaptureKit deliver only that app's audio. Its video output is kept to a tiny frame at one
//! frame per second, since only the audio is used.

use std::mem::MaybeUninit;
use std::ptr::{NonNull, null_mut};
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{CMBlockBuffer, CMSampleBuffer, CMTime, kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment};
use objc2_foundation::{NSArray, NSError, NSOperatingSystemVersion, NSProcessInfo};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamOutput, SCStreamOutputType,
};

use super::{AudioApp, CHANNELS, SAMPLE_RATE, SampleFn, to_interleaved_stereo};

fn require_macos_13() -> Result<()> {
    let v = NSOperatingSystemVersion { majorVersion: 13, minorVersion: 0, patchVersion: 0 };
    if !NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(v) {
        bail!("per-application audio needs macOS 13 or later");
    }
    Ok(())
}

fn ns_error(e: &NSError) -> anyhow::Error {
    anyhow!("{}", e.localizedDescription())
}

/// Fetch the shareable content and run `f` on it inside the completion handler.
fn with_content<T: 'static>(f: impl Fn(&SCShareableContent) -> Result<T> + 'static) -> Result<T> {
    let (tx, rx) = mpsc::channel::<Result<T>>();
    let handler = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        let result = match (unsafe { content.as_ref() }, unsafe { error.as_ref() }) {
            (Some(c), _) => f(c),
            (None, Some(e)) => Err(ns_error(e).context("Screen Recording permission is required")),
            (None, None) => Err(anyhow!("no shareable content")),
        };
        let _ = tx.send(result);
    });
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true, true, &handler,
        );
    }
    rx.recv_timeout(Duration::from_secs(5)).map_err(|_| anyhow!("ScreenCaptureKit did not respond"))?
}

pub fn list_apps() -> Result<Vec<AudioApp>> {
    require_macos_13()?;
    with_content(|content| {
        // Only apps with an on-screen window: the full list is mostly background agents.
        let mut with_windows = std::collections::HashSet::new();
        for w in unsafe { content.windows() }.iter() {
            if let Some(app) = unsafe { w.owningApplication() } {
                with_windows.insert(unsafe { app.processID() });
            }
        }
        Ok(unsafe { content.applications() }
            .iter()
            .filter(|a| with_windows.contains(&unsafe { a.processID() }))
            .map(|a| unsafe {
                AudioApp {
                    key: a.bundleIdentifier().to_string(),
                    name: a.applicationName().to_string(),
                    pid: a.processID() as u32,
                }
            })
            .collect())
    })
}

pub struct OutputIvars {
    on_samples: Mutex<SampleFn>,
    stereo: Mutex<Vec<f32>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "ClipForgeAppAudioOutput"]
    #[ivars = OutputIvars]
    struct AudioOutput;

    unsafe impl NSObjectProtocol for AudioOutput {}

    unsafe impl SCStreamOutput for AudioOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, buffer: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind != SCStreamOutputType::Audio {
                return;
            }
            let (Ok(mut stereo), Ok(mut out)) = (self.ivars().stereo.lock(), self.ivars().on_samples.lock()) else {
                return;
            };
            if read_samples(buffer, &mut stereo) {
                out(&stereo);
            }
        }
    }
);

impl AudioOutput {
    fn new(on_samples: SampleFn) -> Retained<Self> {
        let this = Self::alloc().set_ivars(OutputIvars {
            on_samples: Mutex::new(on_samples),
            stereo: Mutex::new(Vec::new()),
        });
        unsafe { msg_send![super(this), init] }
    }
}

/// Copy a sample buffer's audio out as interleaved stereo `f32`.
fn read_samples(buffer: &CMSampleBuffer, out: &mut Vec<f32>) -> bool {
    // An AudioBufferList with room for two buffers (planar stereo).
    #[repr(C)]
    struct TwoBuffers {
        list: AudioBufferList,
        extra: AudioBuffer,
    }
    let mut storage = MaybeUninit::<TwoBuffers>::zeroed();
    let mut block: *mut CMBlockBuffer = null_mut();
    let status = unsafe {
        buffer.audio_buffer_list_with_retained_block_buffer(
            null_mut(),
            storage.as_mut_ptr().cast(),
            size_of::<TwoBuffers>(),
            None,
            None,
            kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
            &mut block,
        )
    };
    if status != 0 {
        return false;
    }
    // Keeps the sample memory alive until we have copied it, then releases it.
    let _block = NonNull::new(block).map(|b| unsafe { CFRetained::from_raw(b) });
    let list = unsafe { &(*storage.as_ptr()).list };
    let count = (list.mNumberBuffers as usize).min(2);
    let buffers: Vec<(&[f32], usize)> = unsafe { std::slice::from_raw_parts(list.mBuffers.as_ptr(), count) }
        .iter()
        .filter(|b| !b.mData.is_null())
        .map(|b| unsafe {
            (
                std::slice::from_raw_parts(b.mData as *const f32, b.mDataByteSize as usize / size_of::<f32>()),
                b.mNumberChannels.max(1) as usize,
            )
        })
        .collect();
    to_interleaved_stereo(&buffers, out);
    !out.is_empty()
}

struct Running {
    stream: Retained<SCStream>,
    _output: Retained<AudioOutput>,
}

// ScreenCaptureKit streams may be stopped from any thread.
unsafe impl Send for Running {}

impl Drop for Running {
    fn drop(&mut self) {
        let (tx, rx) = mpsc::channel::<()>();
        let done = RcBlock::new(move |_: *mut NSError| {
            let _ = tx.send(());
        });
        unsafe { self.stream.stopCaptureWithCompletionHandler(Some(&done)) };
        let _ = rx.recv_timeout(Duration::from_secs(2));
    }
}

struct Filter(Retained<SCContentFilter>);
unsafe impl Send for Filter {}

pub fn start(app: &AudioApp, on_samples: SampleFn) -> Result<Box<dyn Send>> {
    require_macos_13()?;
    let (key, name) = (app.key.clone(), app.name.clone());
    let filter = with_content(move |content| {
        let target = unsafe { content.applications() }
            .iter()
            .find(|a| unsafe { a.bundleIdentifier() }.to_string() == key)
            .ok_or_else(|| anyhow!("{name} is not running"))?;
        let display = unsafe { content.displays() }.firstObject().ok_or_else(|| anyhow!("no display found"))?;
        let apps = NSArray::from_retained_slice(&[target]);
        let filter = unsafe {
            SCContentFilter::initWithDisplay_includingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &display,
                &apps,
                &NSArray::new(),
            )
        };
        Ok(Filter(filter))
    })?;

    let config = unsafe { SCStreamConfiguration::new() };
    unsafe {
        config.setCapturesAudio(true);
        config.setSampleRate(SAMPLE_RATE as _);
        config.setChannelCount(CHANNELS as _);
        config.setExcludesCurrentProcessAudio(true);
        config.setWidth(16);
        config.setHeight(16);
        config.setMinimumFrameInterval(CMTime::new(1, 1));
    }
    let stream =
        unsafe { SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &filter.0, &config, None) };
    let output = AudioOutput::new(on_samples);
    let queue = DispatchQueue::new("clip-forge.app-audio", None);
    unsafe {
        stream.addStreamOutput_type_sampleHandlerQueue_error(
            ProtocolObject::from_ref(&*output),
            SCStreamOutputType::Audio,
            Some(&queue),
        )
    }
    .map_err(|e| ns_error(&e).context("adding the audio output"))?;

    let (tx, rx) = mpsc::channel::<Result<()>>();
    let started = RcBlock::new(move |error: *mut NSError| {
        let _ = tx.send(match unsafe { error.as_ref() } {
            Some(e) => Err(ns_error(e).context("starting application audio capture")),
            None => Ok(()),
        });
    });
    unsafe { stream.startCaptureWithCompletionHandler(Some(&started)) };
    rx.recv_timeout(Duration::from_secs(5)).map_err(|_| anyhow!("ScreenCaptureKit did not start"))??;
    Ok(Box::new(Running { stream, _output: output }))
}
