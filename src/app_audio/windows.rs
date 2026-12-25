//! Windows: WASAPI process loopback (Windows 10 version 2004 and later).
//!
//! Apps are listed from the audio sessions on every active playback device. A session usually
//! belongs to a helper process (browsers play from a utility child), so each one is mapped up to
//! the root of its same-named process tree, and capture includes that whole tree.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{CloseHandle, HANDLE, S_OK};
use windows::Win32::Media::Audio::{
    ActivateAudioInterfaceAsync, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, DEVICE_STATE_ACTIVE, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient,
    IAudioClient, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX, eRender,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IAgileObject, IAgileObject_Impl,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, IUnknown, Interface, Ref, implement};

use super::{AudioApp, CHANNELS, SAMPLE_RATE, SampleFn};

/// COM for the current thread, released on drop if this call initialised it.
struct Com(bool);

impl Com {
    fn init() -> Self {
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct Proc {
    parent: u32,
    exe: String,
}

fn processes() -> HashMap<u32, Proc> {
    let mut out = HashMap::new();
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else { return out };
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut ok = unsafe { Process32FirstW(snap, &mut entry) }.is_ok();
    while ok {
        let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
        let exe = String::from_utf16_lossy(&entry.szExeFile[..len]);
        out.insert(entry.th32ProcessID, Proc { parent: entry.th32ParentProcessID, exe });
        ok = unsafe { Process32NextW(snap, &mut entry) }.is_ok();
    }
    let _ = unsafe { CloseHandle(snap) };
    out
}

/// Walk up through parents running the same executable (browser helpers -> browser).
fn root_of(pid: u32, procs: &HashMap<u32, Proc>) -> u32 {
    let mut cur = pid;
    for _ in 0..32 {
        let (Some(me), Some(parent)) = (procs.get(&cur), procs.get(&cur).and_then(|p| procs.get(&p.parent)))
        else {
            break;
        };
        if me.parent == cur || !parent.exe.eq_ignore_ascii_case(&me.exe) {
            break;
        }
        cur = me.parent;
    }
    cur
}

fn app_for(pid: u32, procs: &HashMap<u32, Proc>) -> Option<AudioApp> {
    let root = root_of(pid, procs);
    let exe = &procs.get(&root)?.exe;
    let name = exe.strip_suffix(".exe").or_else(|| exe.strip_suffix(".EXE")).unwrap_or(exe);
    Some(AudioApp { key: exe.to_lowercase(), name: name.to_string(), pid: root })
}

pub fn list_apps() -> Result<Vec<AudioApp>> {
    let _com = Com::init();
    let procs = processes();
    let mut apps = Vec::new();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).context("opening audio devices")?;
        let devices = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..devices.GetCount()? {
            let Ok(manager) = devices.Item(i).and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None))
            else {
                continue;
            };
            let Ok(sessions) = manager.GetSessionEnumerator() else { continue };
            for j in 0..sessions.GetCount().unwrap_or(0) {
                let Ok(control) = sessions.GetSession(j).and_then(|s| s.cast::<IAudioSessionControl2>()) else {
                    continue;
                };
                if control.IsSystemSoundsSession() == S_OK {
                    continue;
                }
                if let Ok(pid) = control.GetProcessId()
                    && pid != 0
                    && let Some(app) = app_for(pid, &procs)
                {
                    apps.push(app);
                }
            }
        }
    }
    Ok(apps)
}

/// The app's current root process: the remembered one if it still runs, else any instance.
fn resolve_pid(app: &AudioApp) -> Result<u32> {
    let procs = processes();
    let is_app = |pid: &u32| procs.get(pid).is_some_and(|p| p.exe.to_lowercase() == app.key);
    let pid = if is_app(&app.pid) { Some(app.pid) } else { procs.keys().copied().find(is_app) };
    pid.map(|p| root_of(p, &procs)).ok_or_else(|| anyhow!("{} is not running", app.name))
}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Activated(Mutex<Option<mpsc::Sender<()>>>);

impl IAgileObject_Impl for Activated_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        if let Some(tx) = self.0.lock().ok().and_then(|mut t| t.take()) {
            let _ = tx.send(());
        }
        Ok(())
    }
}

/// Activate a loopback client for `pid` and its child processes.
fn activate(pid: u32) -> Result<IAudioClient> {
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    let mut prop = PROPVARIANT::default();
    unsafe {
        let inner = &mut *prop.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob = BLOB {
            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: &params as *const _ as *mut u8,
        };
    }
    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(Mutex::new(Some(tx))).into();
    let op = unsafe {
        ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&prop), &handler)
    }
    .context("per-application audio needs Windows 10 version 2004 or later")?;
    rx.recv_timeout(Duration::from_secs(5)).map_err(|_| anyhow!("audio activation timed out"))?;
    let mut hr = HRESULT(0);
    let mut unknown: Option<IUnknown> = None;
    unsafe { op.GetActivateResult(&mut hr, &mut unknown) }?;
    hr.ok().context("activating application loopback")?;
    Ok(unknown.ok_or_else(|| anyhow!("no audio client returned"))?.cast()?)
}

struct Running {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn start(app: &AudioApp, on_samples: SampleFn) -> Result<Box<dyn Send>> {
    let pid = resolve_pid(app)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_t = stop.clone();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
    let thread = thread::Builder::new()
        .name("app-audio-wasapi".into())
        .spawn(move || {
            let _com = Com::init();
            if let Err(e) = capture(pid, on_samples, &stop_t, &ready_tx) {
                let _ = ready_tx.send(Err(e));
            }
        })
        .context("spawning WASAPI thread")?;
    match ready_rx.recv_timeout(Duration::from_secs(8)) {
        Ok(Ok(())) => Ok(Box::new(Running { stop, thread: Some(thread) })),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => {
            stop.store(true, Ordering::Release);
            Err(anyhow!("application audio did not start"))
        }
    }
}

fn capture(pid: u32, mut on_samples: SampleFn, stop: &AtomicBool, ready: &mpsc::Sender<Result<()>>) -> Result<()> {
    let client = activate(pid)?;
    let block = (CHANNELS * size_of::<f32>()) as u16;
    let format = WAVEFORMATEX {
        wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
        nChannels: CHANNELS as u16,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * u32::from(block),
        nBlockAlign: block,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    let event: HANDLE = unsafe { CreateEventW(None, false, false, None) }.context("creating audio event")?;
    let result = (|| -> Result<()> {
        unsafe {
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
                    2_000_000, // 200 ms, in 100 ns units
                    0,
                    &format,
                    None,
                )
                .context("initialising application loopback")?;
            client.SetEventHandle(event)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start().context("starting application loopback")?;
            let _ = ready.send(Ok(()));

            let mut silence = Vec::new();
            while !stop.load(Ordering::Acquire) {
                WaitForSingleObject(event, 100);
                while capture.GetNextPacketSize()? > 0 {
                    let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                    capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                    let len = frames as usize * CHANNELS;
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                        silence.clear();
                        silence.resize(len, 0.0);
                        on_samples(&silence);
                    } else {
                        on_samples(std::slice::from_raw_parts(data as *const f32, len));
                    }
                    capture.ReleaseBuffer(frames)?;
                }
            }
            let _ = client.Stop();
        }
        Ok(())
    })();
    let _ = unsafe { CloseHandle(event) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(parent: u32, exe: &str) -> Proc {
        Proc { parent, exe: exe.into() }
    }

    #[test]
    fn helper_processes_map_to_their_root() {
        let procs = HashMap::from([
            (1, p(0, "explorer.exe")),
            (10, p(1, "chrome.exe")),
            (11, p(10, "chrome.exe")),
            (12, p(11, "chrome.exe")),
            (20, p(1, "Discord.exe")),
        ]);
        assert_eq!(root_of(12, &procs), 10);
        assert_eq!(root_of(20, &procs), 20);
        let app = app_for(12, &procs).unwrap();
        assert_eq!((app.key.as_str(), app.name.as_str(), app.pid), ("chrome.exe", "chrome", 10));
    }
}
