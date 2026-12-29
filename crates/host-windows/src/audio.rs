//! What the PC plays, from WASAPI loopback of the default output, as 48 kHz stereo.
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use streetlight_host_core::desktop::Service;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};

struct Com;
impl Com {
    fn enter() -> Result<Self> { unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? }; Ok(Self) }
}
impl Drop for Com {
    fn drop(&mut self) { unsafe { CoUninitialize() } }
}

/// Runs until `running` ends, following the default output when it changes.
pub fn stream(epoch: u64, service: Weak<Service>, running: &AtomicBool) -> Result<()> {
    let _com = Com::enter()?;
    let devices: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let mut warned = false;
    while running.load(Ordering::Acquire) {
        match Loopback::open(&devices) {
            Ok(loopback) => {
                warned = false;
                if let Err(error) = loopback.run(&devices, epoch, &service, running) { tracing::debug!("sound restarts: {error:#}"); }
            }
            Err(error) if !warned => { warned = true; tracing::warn!("the PC's sound can't be captured: {error:#}"); }
            Err(_) => {}
        }
        std::thread::park_timeout(Duration::from_millis(200));
    }
    Ok(())
}

struct Loopback { id: String, client: IAudioClient, capture: IAudioCaptureClient }

fn default_output(devices: &IMMDeviceEnumerator) -> Result<(IMMDevice, String)> {
    unsafe {
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let id = device.GetId()?;
        let text = id.to_string();
        CoTaskMemFree(Some(id.0.cast()));
        Ok((device, text?))
    }
}

impl Loopback {
    fn open(devices: &IMMDeviceEnumerator) -> Result<Self> {
        let (device, id) = default_output(devices)?;
        let format = WAVEFORMATEX { wFormatTag: 3 /* float */, nChannels: 2, nSamplesPerSec: 48_000, nAvgBytesPerSec: 48_000 * 8,
            nBlockAlign: 8, wBitsPerSample: 32, cbSize: 0 };
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            // Windows resamples and mixes down to this format itself.
            client.Initialize(AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                1_000_000, 0, &format, None)?;
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Self { id, client, capture })
        }
    }

    fn run(&self, devices: &IMMDeviceEnumerator, epoch: u64, service: &Weak<Service>, running: &AtomicBool) -> Result<()> {
        let mut checked = Instant::now();
        let mut silence = Vec::new();
        while running.load(Ordering::Acquire) {
            while unsafe { self.capture.GetNextPacketSize()? } > 0 {
                let (mut data, mut count, mut flags) = (std::ptr::null_mut(), 0, 0);
                unsafe { self.capture.GetBuffer(&mut data, &mut count, &mut flags, None, None)? };
                let len = count as usize * 2;
                let samples = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    silence.resize(len, 0f32);
                    &silence[..len]
                } else { unsafe { std::slice::from_raw_parts(data.cast::<f32>(), len) } };
                if let Some(service) = service.upgrade() {
                    for block in samples.chunks(8192 * 2) { service.pcm(epoch, block); }
                }
                unsafe { self.capture.ReleaseBuffer(count)? };
            }
            if checked.elapsed() >= Duration::from_secs(1) {
                checked = Instant::now();
                if default_output(devices)?.1 != self.id { return Ok(()); }
            }
            std::thread::park_timeout(Duration::from_millis(3));
        }
        Ok(())
    }
}

impl Drop for Loopback {
    fn drop(&mut self) { let _ = unsafe { self.client.Stop() }; }
}
