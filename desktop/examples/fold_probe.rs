//! Measures the level AudioSync's whole-system capture reads from the default
//! output, to compare an eight-channel output against a stereo one
//! (`.github/workflows/win-8ch-fold.yml`, the Windows row of the multichannel
//! fold in `docs/PLATFORM_DIFFERENCES.md`).
//!
//! From `desktop/`: `cargo run --release --example fold_probe`. It plays a
//! 1 kHz sine at -6 dBFS in stereo on the default output, so it is loud on a
//! real speaker: run it only where nobody listens, such as a CI runner.
//! It prints the default output's mix format, then one `LEVEL` line per
//! capture, each 2.5 s with the first 500 ms skipped, with every captured
//! channel's peak in dBFS: the output's endpoint loopback and the probe's own
//! process loopback, both asked for stereo float at 48 kHz with Windows
//! converting, as `open_stream_from` in `src/audio/wasapi/loopback.rs` asks
//! today, and the process loopback asked for the output's own channels, as
//! it asks first on an output with more than two (S492). Each line also gives
//! L and R after the core's fold, `fold_to_stereo`, which AudioSync runs.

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
    use std::mem::ManuallyDrop;
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};
    use std::{ptr, slice};

    use audiosync_core::channels::fold_to_stereo;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
        AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync,
        IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
        IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
        IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eConsole, eRender,
    };
    use windows::Win32::Media::Multimedia::{
        KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT,
    };
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{
        BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    };
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
    use windows::Win32::System::Variant::VT_BLOB;
    use windows::core::{HRESULT, IUnknown, Interface, PCWSTR, Ref};
    use windows_core::implement;

    const RATE: u32 = 48_000;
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

    #[derive(Clone, Copy)]
    enum Path {
        Endpoint,
        Process,
    }

    fn measure() -> Fallible<()> {
        init_com()?;
        let (channels, mask) = mix_format()?;
        println!("MIX channels={channels} rate={RATE} mask=0x{mask:x}");
        let playing = Arc::new(AtomicBool::new(true));
        let player = {
            let playing = Arc::clone(&playing);
            thread::spawn(move || play(&playing))
        };
        let rows = [
            ("endpoint-stereo", Path::Endpoint, 2, 0x3),
            ("process-stereo", Path::Process, 2, 0x3),
            ("process-native", Path::Process, channels, mask),
        ];
        let mut result = Ok(());
        for (name, path, channels, mask) in rows {
            match capture(path, channels, mask) {
                Ok((peaks, folded)) => {
                    let peaks: Vec<String> =
                        peaks.iter().map(|&p| format!("{:.2}", db(p))).collect();
                    println!(
                        "LEVEL path={name} channels={channels} peaks_db={} folded_db={:.2},{:.2}",
                        peaks.join(","),
                        db(folded[0]),
                        db(folded[1])
                    );
                }
                Err(message) => {
                    println!("LEVEL path={name} channels={channels} failed: {message}");
                    result = Err(message);
                }
            }
        }
        playing.store(false, Ordering::Relaxed);
        player
            .join()
            .map_err(|_| "the player thread panicked".to_string())??;
        result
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

    /// The default output's mix format: channels and speaker mask.
    fn mix_format() -> Fallible<(u16, u32)> {
        let client = default_client()?;
        // SAFETY: GetMixFormat hands over a COM allocation, read and then
        // freed here; the extensible part is read only when the tag says so.
        unsafe {
            let format = client
                .GetMixFormat()
                .map_err(|e| failed("IAudioClient::GetMixFormat", &e))?;
            let (tag, channels) = ((*format).wFormatTag, (*format).nChannels);
            let mask = if tag == WAVE_FORMAT_EXTENSIBLE {
                (*format.cast::<WAVEFORMATEXTENSIBLE>()).dwChannelMask
            } else {
                0
            };
            CoTaskMemFree(Some(format.cast()));
            Ok((channels, mask))
        }
    }

    fn float_format(channels: u16, mask: u32) -> WAVEFORMATEXTENSIBLE {
        let block = channels * 4;
        WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE,
                nChannels: channels,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * u32::from(block),
                nBlockAlign: block,
                wBitsPerSample: 32,
                cbSize: 22,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: 32,
            },
            dwChannelMask: mask,
            SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
        }
    }

    fn stereo_float() -> WAVEFORMATEX {
        WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        }
    }

    /// Initializes `client` for `channels` float channels at 48 kHz, Windows
    /// converting: a plain format for stereo, an extensible one past it, as
    /// `open_stream_from` does.
    fn initialize(
        client: IAudioClient,
        flags: u32,
        channels: u16,
        mask: u32,
    ) -> Fallible<(IAudioClient, Event)> {
        let event = Event::new()?;
        let plain = stereo_float();
        let extensible = float_format(channels, mask);
        let format: *const WAVEFORMATEX = if channels > 2 {
            (&raw const extensible).cast()
        } else {
            &raw const plain
        };
        // SAFETY: `format` points to `plain` or `extensible`, which live
        // through Initialize, which copies it.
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
                    format,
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
        let (client, event) = initialize(default_client()?, 0, 2, 0x3)?;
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
                    let samples =
                        slice::from_raw_parts_mut(data.cast::<f32>(), frames as usize * 2);
                    for frame in samples.as_chunks_mut::<2>().0 {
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

    /// Each channel's peak over the measured part, and the peaks of L and R
    /// after the core's fold by `mask` (S492), which AudioSync runs.
    fn capture(path: Path, channels: u16, mask: u32) -> Fallible<(Vec<f64>, [f64; 2])> {
        let client = match path {
            Path::Endpoint => default_client()?,
            Path::Process => activate_own_tree()?,
        };
        let (client, event) = initialize(client, AUDCLNT_STREAMFLAGS_LOOPBACK, channels, mask)?;
        let width = usize::from(channels);
        let mut peaks = vec![0.0f64; width];
        let mut folded = [0.0f64; 2];
        let mut stereo = Vec::new();
        let mut frames = 0u64;
        // SAFETY: calls on the capture stream this function owns; GetBuffer
        // hands out `count` frames of `width` floats, readable until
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
                            let values =
                                slice::from_raw_parts(data.cast::<f32>(), count as usize * width);
                            for frame in values.chunks_exact(width) {
                                for (peak, &value) in peaks.iter_mut().zip(frame) {
                                    *peak = peak.max(f64::from(value).abs());
                                }
                            }
                            stereo.resize(count as usize * 2, 0.0);
                            fold_to_stereo(values, width, mask, &mut stereo);
                            for frame in stereo.as_chunks::<2>().0 {
                                for (peak, &value) in folded.iter_mut().zip(frame) {
                                    *peak = peak.max(f64::from(value).abs());
                                }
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
        Ok((peaks, folded))
    }

    #[repr(C)]
    struct ActivationArgs {
        params: AUDIOCLIENT_ACTIVATION_PARAMS,
        variant: ManuallyDrop<PROPVARIANT>,
    }

    /// A process loopback client for this process's tree, which holds the
    /// tone's player.
    fn activate_own_tree() -> Fallible<IAudioClient> {
        let done = Arc::new(Event::new()?);
        let handler: IActivateAudioInterfaceCompletionHandler = ActivationDone {
            done: Arc::clone(&done),
        }
        .into();
        let mut args = Box::new(ActivationArgs {
            params: AUDIOCLIENT_ACTIVATION_PARAMS {
                ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
                Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                    ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                        TargetProcessId: std::process::id(),
                        ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                    },
                },
            },
            variant: ManuallyDrop::new(PROPVARIANT::default()),
        });
        let blob = BLOB {
            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: (&raw mut args.params).cast(),
        };
        // SAFETY: gives the variant the BLOB arm of its union, pointing at
        // the parameters next to it. It owns nothing and is never dropped.
        unsafe {
            let value = &mut *args.variant.Anonymous.Anonymous;
            value.vt = VT_BLOB;
            value.Anonymous.blob = blob;
        }
        // SAFETY: the device path and interface ID are static; the variant
        // stays allocated until the activation completed (or for good,
        // below); the handler is agile, as the call requires.
        let operation = unsafe {
            ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                // `ManuallyDrop` is `repr(transparent)`.
                Some((&raw const args.variant).cast::<PROPVARIANT>()),
                &handler,
            )
        }
        .map_err(|e| failed("ActivateAudioInterfaceAsync", &e))?;
        // SAFETY: waits on an event this function owns.
        if unsafe { WaitForSingleObject(done.0, 5_000) } != WAIT_OBJECT_0 {
            // Windows may still read the parameters, so they stay allocated.
            std::mem::forget(args);
            return Err("ActivateAudioInterfaceAsync timed out".into());
        }
        drop(args);
        let mut result = HRESULT(0);
        let mut interface: Option<IUnknown> = None;
        // SAFETY: the activation completed, so its result is ready.
        unsafe { operation.GetActivateResult(&mut result, &mut interface) }
            .map_err(|e| failed("GetActivateResult", &e))?;
        result
            .ok()
            .map_err(|e| failed("ActivateAudioInterfaceAsync", &e))?;
        interface
            .ok_or_else(|| "ActivateAudioInterfaceAsync returned no interface".to_string())?
            .cast::<IAudioClient>()
            .map_err(|e| failed("IUnknown::QueryInterface(IAudioClient)", &e))
    }

    /// Sets an event when an activation completes, on a Windows thread.
    #[implement(IActivateAudioInterfaceCompletionHandler)]
    struct ActivationDone {
        done: Arc<Event>,
    }

    impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationDone_Impl {
        fn ActivateCompleted(
            &self,
            _operation: Ref<IActivateAudioInterfaceAsyncOperation>,
        ) -> windows_core::Result<()> {
            // SAFETY: sets an event this object keeps alive.
            unsafe { SetEvent(self.done.0) }
        }
    }

    struct Event(HANDLE);

    // SAFETY: an event handle can be waited on and set from any thread.
    unsafe impl Send for Event {}
    // SAFETY: as above.
    unsafe impl Sync for Event {}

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
