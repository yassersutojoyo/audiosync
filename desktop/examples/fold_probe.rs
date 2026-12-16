//! Measures the level AudioSync's whole-system capture reads from the default
//! output, to compare an eight-channel output against a stereo one
//! (`.github/workflows/win-8ch-fold.yml`, the Windows row of the multichannel
//! fold in `docs/PLATFORM_DIFFERENCES.md`).
//!
//! From `desktop/`: `cargo run --release --example fold_probe`. It plays a
//! 1 kHz sine at -6 dBFS in stereo on the default output for 3 s, so it is
//! loud on a real speaker: run it only where nobody listens, such as a CI
//! runner. Meanwhile it captures that output's loopback the way
//! `open_stream_from` in `src/audio/wasapi/loopback.rs` makes its first
//! attempt (stereo float at 48 kHz, Windows converting), skips the first
//! 500 ms and prints the default output's mix format, then the captured peak
//! and RMS in dBFS.

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    probe::main()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("fold_probe runs on Windows only");
}

#[cfg(windows)]
mod probe {
    use std::f64::consts::TAU;
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};
    use std::{ptr, slice};

    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient,
        IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
        WAVEFORMATEXTENSIBLE, eConsole, eRender,
    };
    use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    };
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::PCWSTR;

    const RATE: u32 = 48_000;
    const CHANNELS: u16 = 2;
    const TONE_HZ: f64 = 1_000.0;
    /// -6 dBFS.
    const TONE_PEAK: f64 = 0.5;
    const SKIP: Duration = Duration::from_millis(500);
    const MEASURE: Duration = Duration::from_millis(2_500);
    /// As `CAPTURE_BUFFER_HNS` asks: 100 ms in 100-ns units.
    const BUFFER_HNS: i64 = 1_000_000;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

    type Fallible<T> = Result<T, String>;

    fn failed(call: &str, error: &windows::core::Error) -> String {
        format!("{call} failed: {error}")
    }

    pub fn main() -> ExitCode {
        match measure() {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("fold_probe: {message}");
                ExitCode::FAILURE
            }
        }
    }

    fn measure() -> Fallible<()> {
        init_com()?;
        print_mix_format()?;
        let playing = Arc::new(AtomicBool::new(true));
        let player = {
            let playing = Arc::clone(&playing);
            thread::spawn(move || play(&playing))
        };
        let captured = capture();
        playing.store(false, Ordering::Relaxed);
        player
            .join()
            .map_err(|_| "the player thread panicked".to_string())??;
        let (frames, peak, rms) = captured?;
        println!(
            "LEVEL peak_db={:.2} rms_db={:.2} frames={frames}",
            db(peak),
            db(rms)
        );
        Ok(())
    }

    fn db(value: f64) -> f64 {
        20.0 * value.max(1e-9).log10()
    }

    fn default_client() -> Fallible<IAudioClient> {
        let enumerator: IMMDeviceEnumerator =
            // SAFETY: creates the documented MMDevice enumerator.
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                .map_err(|e| failed("CoCreateInstance(MMDeviceEnumerator)", &e))?;
        // SAFETY: calls on the live enumerator and the device it returns.
        unsafe {
            enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| failed("GetDefaultAudioEndpoint", &e))?
                .Activate::<IAudioClient>(CLSCTX_ALL, None)
                .map_err(|e| failed("IMMDevice::Activate(IAudioClient)", &e))
        }
    }

    fn print_mix_format() -> Fallible<()> {
        let client = default_client()?;
        // SAFETY: GetMixFormat hands over a COM allocation, read and then
        // freed here; the extensible part is read only when the tag says so.
        unsafe {
            let format = client
                .GetMixFormat()
                .map_err(|e| failed("IAudioClient::GetMixFormat", &e))?;
            let (tag, channels, rate) = (
                (*format).wFormatTag,
                (*format).nChannels,
                (*format).nSamplesPerSec,
            );
            let mask = if tag == WAVE_FORMAT_EXTENSIBLE {
                (*format.cast::<WAVEFORMATEXTENSIBLE>()).dwChannelMask
            } else {
                0
            };
            CoTaskMemFree(Some(format.cast()));
            println!("MIX channels={channels} rate={rate} mask=0x{mask:x}");
        }
        Ok(())
    }

    fn stereo_float() -> WAVEFORMATEX {
        let block = CHANNELS * 4;
        WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
            nChannels: CHANNELS,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * u32::from(block),
            nBlockAlign: block,
            wBitsPerSample: 32,
            cbSize: 0,
        }
    }

    fn open(flags: u32) -> Fallible<(IAudioClient, Event)> {
        let client = default_client()?;
        let event = Event::new()?;
        let format = stereo_float();
        // SAFETY: `format` lives through Initialize, which copies it.
        unsafe {
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    flags
                        | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    BUFFER_HNS,
                    0,
                    &format,
                    None,
                )
                .map_err(|e| failed("IAudioClient::Initialize", &e))?;
            client
                .SetEventHandle(event.0)
                .map_err(|e| failed("IAudioClient::SetEventHandle", &e))?;
        }
        Ok((client, event))
    }

    fn play(playing: &AtomicBool) -> Fallible<()> {
        init_com()?;
        let (client, event) = open(0)?;
        let mut phase = 0.0f64;
        // SAFETY: calls on the stream this thread owns; GetBuffer hands out
        // `frames` frames of stereo float, writable until ReleaseBuffer.
        unsafe {
            let render = client
                .GetService::<IAudioRenderClient>()
                .map_err(|e| failed("IAudioClient::GetService", &e))?;
            let buffer = client
                .GetBufferSize()
                .map_err(|e| failed("IAudioClient::GetBufferSize", &e))?;
            let mut started = false;
            while playing.load(Ordering::Relaxed) {
                let padding = client
                    .GetCurrentPadding()
                    .map_err(|e| failed("IAudioClient::GetCurrentPadding", &e))?;
                let frames = buffer.saturating_sub(padding);
                if frames > 0 {
                    let data = render
                        .GetBuffer(frames)
                        .map_err(|e| failed("IAudioRenderClient::GetBuffer", &e))?;
                    let samples = slice::from_raw_parts_mut(
                        data.cast::<f32>(),
                        frames as usize * usize::from(CHANNELS),
                    );
                    for frame in samples.chunks_exact_mut(usize::from(CHANNELS)) {
                        frame.fill((TONE_PEAK * phase.sin()) as f32);
                        phase = (phase + TAU * TONE_HZ / f64::from(RATE)) % TAU;
                    }
                    render
                        .ReleaseBuffer(frames, 0)
                        .map_err(|e| failed("IAudioRenderClient::ReleaseBuffer", &e))?;
                }
                if !started {
                    client
                        .Start()
                        .map_err(|e| failed("IAudioClient::Start", &e))?;
                    started = true;
                }
                WaitForSingleObject(event.0, 200);
            }
            let _ = client.Stop();
        }
        Ok(())
    }

    /// Frames measured, peak and RMS over both channels.
    fn capture() -> Fallible<(u64, f64, f64)> {
        let (client, event) = open(AUDCLNT_STREAMFLAGS_LOOPBACK)?;
        let (mut frames, mut peak, mut squares) = (0u64, 0.0f64, 0.0f64);
        // SAFETY: calls on the capture stream this function owns; GetBuffer
        // hands out `count` frames of stereo float, readable until
        // ReleaseBuffer.
        unsafe {
            let capture = client
                .GetService::<IAudioCaptureClient>()
                .map_err(|e| failed("IAudioClient::GetService", &e))?;
            client
                .Start()
                .map_err(|e| failed("IAudioClient::Start", &e))?;
            let start = Instant::now();
            while start.elapsed() < MEASURE {
                WaitForSingleObject(event.0, 100);
                while capture
                    .GetNextPacketSize()
                    .map_err(|e| failed("IAudioCaptureClient::GetNextPacketSize", &e))?
                    > 0
                {
                    let mut data = ptr::null_mut();
                    let mut count = 0u32;
                    let mut flags = 0u32;
                    capture
                        .GetBuffer(&mut data, &mut count, &mut flags, None, None)
                        .map_err(|e| failed("IAudioCaptureClient::GetBuffer", &e))?;
                    let silent =
                        data.is_null() || flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                    if start.elapsed() >= SKIP {
                        frames += u64::from(count);
                        if !silent {
                            let values = slice::from_raw_parts(
                                data.cast::<f32>(),
                                count as usize * usize::from(CHANNELS),
                            );
                            for &value in values {
                                let value = f64::from(value);
                                peak = peak.max(value.abs());
                                squares += value * value;
                            }
                        }
                    }
                    capture
                        .ReleaseBuffer(count)
                        .map_err(|e| failed("IAudioCaptureClient::ReleaseBuffer", &e))?;
                }
            }
            let _ = client.Stop();
        }
        if frames == 0 {
            return Err("the loopback delivered no frames".into());
        }
        let rms = (squares / (frames as f64 * f64::from(CHANNELS))).sqrt();
        Ok((frames, peak, rms))
    }

    struct Event(HANDLE);

    impl Event {
        fn new() -> Fallible<Self> {
            // SAFETY: creates an unnamed, unsignaled auto-reset event.
            unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
                .map(Self)
                .map_err(|e| failed("CreateEventW", &e))
        }
    }

    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: closes the handle this value owns, once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    fn init_com() -> Fallible<()> {
        // SAFETY: joins this thread to the multithreaded apartment.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(|e| failed("CoInitializeEx", &e))
    }
}
