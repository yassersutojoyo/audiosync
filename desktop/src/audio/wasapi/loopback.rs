//! Process loopback capture, through the Application Loopback API, and
//! input device capture.
//!
//! `ActivateAudioInterfaceAsync` on the virtual process loopback device gives
//! an `IAudioClient` that captures one process tree, or everything except it.
//! The activation completes on a Windows thread, which calls our completion
//! handler; the capture thread waits for it. Process loopback has no mix
//! format, so `Initialize` names the format explicitly, trying
//! [`CAPTURE_ATTEMPTS`] in order. The capture thread is event-driven, in the
//! multithreaded apartment and registered with MMCSS; its loop passes each
//! packet to a [`CaptureConverter`], which equalizes it and writes the ring
//! and the AirPlay sender's feed. Dropping the capture waits for the thread
//! as a [`Worker`] does: stopping the stream can hang while Windows audio
//! doesn't answer, and a thread let go keeps the feed until it ends.
//!
//! An input device is opened from its own capture endpoint
//! (`IMMDevice::Activate`) and initialized in shared mode, without the
//! loopback flag, through the same formats; the rest is the same.

use std::collections::{HashMap, HashSet};
use std::mem::ManuallyDrop;
use std::ptr;
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU32, AtomicU64, Ordering, fence};
use std::sync::{Mutex, MutexGuard};
use std::thread;

use audiosync_core::channels::InputPair;
use audiosync_core::eq::EqProcessor;
use audiosync_core::ring::RingWriter;

use crate::audio::capture::Feeds;
use windows::Win32::Foundation::{E_FAIL, HANDLE, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::AUDIO_VOLUME_NOTIFICATION_DATA;
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    ActivateAudioInterfaceAsync, DEVICE_STATE, DEVICE_STATE_ACTIVE,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{BLOB, CLSCTX_ALL};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{WaitForMultipleObjects, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, HSTRING, IUnknown, Interface, Ref};
use windows_core::implement;

use super::com::{
    Apartment, ComMemory, Event, NOT_FOUND, ProAudioTask, Ready, Worker, device_code_error,
    device_error, float_format, input_code_error, or_on_panic, read_mix_format, spawn_worker,
    system_error, wave_format,
};
use super::devices::{enumerator, properties};
use super::processes::{ProcessWatch, Watch};
use crate::audio::SESSION_RATE;
use crate::audio::backend::{BackendError, TIMED_OUT};
use crate::audio::capture::{
    Activation, CAPTURE_ATTEMPTS, CaptureAttempt, CaptureConverter, CaptureCounters,
    CaptureGlitches, CaptureTarget, GapFill, LoopbackMode, MAX_MIX_APPS, SampleType, StreamFormat,
    SystemRoute, fold_attempts, pair_attempts,
};
use crate::audio::controller::{CaptureHandle, CaptureState};
use crate::audio::mix::{LaneInput, LaneStream, Leave, MixLanes, MixPlan, Opened, as_bytes};
use crate::audio::mix::{VolumeUndo, stereo_levels};
use crate::audio::outputs::RenderFormat;
use crate::audio::outputs::{HNS_PER_MS, is_hands_free};

/// The buffer a capture stream asks for, 100 ms: room for the capture thread
/// to be late without losing packets.
const CAPTURE_BUFFER_HNS: i64 = 100 * HNS_PER_MS;

/// How long a capture waits for its activation to complete, in ms.
const ACTIVATION_TIMEOUT_MS: u32 = 5_000;

/// How long the capture loop waits for a packet before it checks that the
/// stream still works and keeps the ring in real time, in ms. A process tree
/// that plays nothing delivers nothing, so the loop writes silence for the
/// time that passed ([`GapFill`]), often enough that no reader runs out of
/// its 50 ms dead band (S50); and a stream that Windows invalidated (when
/// Windows audio restarts, say) may stop signalling without a word; only a
/// call on the stream then tells.
const WAIT_MS: u32 = 10;

/// A running process loopback or input device capture.
pub struct LoopbackCapture {
    stop: Arc<Event>,
    /// The HRESULT that ended the capture, once `ended` is set.
    failure: Arc<AtomicI32>,
    ended: Arc<AtomicBool>,
    /// The frames Windows delivered, the discontinuities, silent packets,
    /// gap fill and zero holes.
    counters: Arc<CaptureCounters>,
    thread: Worker,
    /// The captured apps, to notice when they quit; empty when one can't be
    /// watched or the capture isn't of apps.
    sources: Vec<ProcessWatch>,
    /// The error the single app captured refused a watch with (S327).
    watch_refused: Option<i32>,
    /// What a mix shares with its threads, to follow its apps while it
    /// runs.
    mix: Option<Arc<MixShare>>,
    /// The apps a mix should capture.
    mix_pids: Vec<u32>,
    /// The apps on the endpoint captured whose own streams are to be open
    /// before a call needs them (S480).
    ready: Vec<u32>,
    /// How Windows accepted to deliver the capture.
    setup: CaptureAttempt,
    /// What the log calls the capture when it fails.
    call: &'static str,
    /// Whether it captures an input device, whose failures
    /// [`input_code_error`] reads.
    input: bool,
}

impl CaptureHandle for LoopbackCapture {
    fn state(&self) -> CaptureState {
        // An app that quit comes first: its stream may fail because of it.
        if !self.sources.is_empty() && self.sources.iter().all(ProcessWatch::has_exited) {
            return CaptureState::SourceQuit;
        }
        if self.ended.load(Ordering::Acquire) {
            let code = HRESULT(self.failure.load(Ordering::Relaxed));
            return CaptureState::Failed(failure_error(self.input, self.call, code));
        }
        CaptureState::Running
    }

    fn setup(&self) -> Option<CaptureAttempt> {
        Some(self.setup)
    }

    fn retarget(&mut self, target: &CaptureTarget) -> bool {
        let (Some(mix), CaptureTarget::Mix(activations)) = (&self.mix, target) else {
            return false;
        };
        self.mix_pids = pids_of(activations);
        mix.plan.set(&self.mix_pids);
        mix.wake.set();
        self.sources = watch_all(activations);
        true
    }

    fn holds_all(&self) -> bool {
        self.mix
            .as_ref()
            .is_none_or(|mix| mix.holds_all(&self.mix_pids))
    }

    fn route(&mut self, route: Option<&SystemRoute>) {
        let Some(mix) = self.mix.as_ref() else {
            return;
        };
        mix.retry_reopen();
        if mix.own == 0 {
            return;
        }
        let Some(route) = route else {
            // In this order the endpoint, where a copy may play, isn't heard between.
            mix.selected.store(mix.own, Ordering::Release);
            mix.players.store(0, Ordering::Release);
            return;
        };
        let mut held = mix
            .endpoint
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = match &*held {
            Some((key, id)) if *id == route.endpoint => *key,
            _ => {
                let key =
                    ENDPOINT_KEY | (held.as_ref().map_or(0, |(key, _)| key + 1) & !ENDPOINT_KEY);
                *held = Some((key, route.endpoint.clone()));
                key
            }
        };
        let mut plan = vec![mix.own, key];
        plan.extend(&route.apps);
        let players = route.players.as_deref();
        let ready = plan.len() + self.ready.len() <= MAX_MIX_APPS;
        let open = players.unwrap_or(if ready { &self.ready } else { &[] });
        plan.extend(open.iter().map(|pid| PLAYER_KEY | pid));
        // The mix leaves the players' own streams before a plan without them
        // comes, and goes to them only once it has read the plan that has them.
        if players.is_none() {
            mix.players.store(0, Ordering::Release);
        }
        if self.mix_pids != plan {
            mix.plan.set(&plan);
            mix.wake.set();
            self.mix_pids = plan;
        } else {
            mix.retry_missing(&plan);
        }
        mix.ask_players(players.is_some());
        mix.selected.store(ALL_BUT_OWN, Ordering::Release);
    }

    fn leave_out(&mut self, pids: &[u32]) {
        if let Some(mix) = &self.mix {
            mix.app_left_out.store(!pids.is_empty(), Ordering::Relaxed);
        }
    }

    fn make_ready(&mut self, players: &[u32]) {
        self.ready = players.to_vec();
    }

    fn format_changed(&mut self) {
        if let Some(mix) = self.mix.as_ref() {
            mix.own_in_doubt.store(true, Ordering::Release);
        }
        self.default_moved();
    }

    fn default_moved(&mut self) {
        if let Some(mix) = self.mix.as_ref() {
            mix.retry_missing(&self.mix_pids);
            mix.reopen_own.store(true, Ordering::Release);
            mix.wake.set();
        }
    }

    fn left_route(&self) -> bool {
        let Some(mix) = self.mix.as_ref().filter(|mix| mix.own != 0) else {
            return true;
        };
        let routed = mix.selected.load(Ordering::Acquire) == ALL_BUT_OWN
            && mix.players.load(Ordering::Acquire) == 0;
        match mix.endpoint_heard.load(Ordering::Acquire) {
            0 => true,
            heard => routed && self.mix_pids.contains(&heard),
        }
    }

    fn glitches(&self) -> CaptureGlitches {
        self.counters.glitches()
    }

    fn watch_refused(&self) -> Option<i32> {
        self.watch_refused
    }

    fn went_quiet(&self) -> bool {
        self.ended.load(Ordering::Acquire) && self.failure.load(Ordering::Relaxed) == WENT_QUIET.0
    }
}

/// How [`CaptureHandle::state`] reads the HRESULT a capture ended with.
fn failure_error(input: bool, call: &'static str, code: HRESULT) -> BackendError {
    if code == WENT_QUIET {
        // Read as a lost device, so the capture gets S329's tries.
        BackendError::DeviceGone
    } else if input {
        input_code_error(call, code)
    } else {
        device_code_error(call, code)
    }
}

#[cfg(test)]
impl LoopbackCapture {
    fn frames_captured(&self) -> u64 {
        self.counters.frames_captured()
    }
}

impl Drop for LoopbackCapture {
    fn drop(&mut self) {
        // The thread stops its stream and ends.
        self.stop.set();
        self.thread.finish();
    }
}

/// Starts capturing `target`, writing through `equalizer` and `writer`, and
/// to `feeds`.
pub(super) fn start(
    target: CaptureTarget,
    writer: RingWriter,
    equalizer: EqProcessor,
    feeds: Feeds,
) -> Result<LoopbackCapture, BackendError> {
    let input = matches!(target, CaptureTarget::Input { .. });
    let mut watch_refused = None;
    let (sources, call) = match &target {
        CaptureTarget::Loopback(activation) => (
            match activation.mode {
                LoopbackMode::IncludeTree => match ProcessWatch::open(activation.target_pid)? {
                    Watch::Watching(watch) => vec![watch],
                    Watch::Refused(code) => {
                        watch_refused = Some(code.0);
                        Vec::new()
                    }
                },
                LoopbackMode::ExcludeTree => Vec::new(),
            },
            "process loopback capture",
        ),
        CaptureTarget::Mix(activations) => (watch_all(activations), "process loopback capture"),
        CaptureTarget::Input { .. } => (Vec::new(), "input device capture"),
    };
    let mix_pids = match &target {
        CaptureTarget::Mix(activations) => pids_of(activations),
        CaptureTarget::Loopback(activation) if activation.mode == LoopbackMode::IncludeTree => {
            vec![activation.target_pid]
        }
        _ => Vec::new(),
    };
    let mix = match target {
        // One app is a mix of one, so it is opened again as several are (S480).
        CaptureTarget::Mix(_)
        | CaptureTarget::Loopback(Activation {
            mode: LoopbackMode::IncludeTree,
            ..
        }) => {
            let share = MixShare::new(0)?;
            share.plan.set(&mix_pids);
            Some(Arc::new(share))
        }
        // The whole system: its endpoint loopback joins once routed (S480).
        CaptureTarget::Loopback(Activation {
            mode: LoopbackMode::ExcludeTree,
            target_pid,
        }) => {
            let share = MixShare::new(target_pid)?;
            share.plan.set(&[target_pid]);
            Some(Arc::new(share))
        }
        _ => None,
    };
    let stop = Arc::new(Event::manual_reset()?);
    let failure = Arc::new(AtomicI32::new(0));
    let ended = Arc::new(AtomicBool::new(false));
    let counters = Arc::new(CaptureCounters::default());
    let (thread, setup) = {
        let stop = Arc::clone(&stop);
        let failure = Arc::clone(&failure);
        let ended = Arc::clone(&ended);
        let counters = Arc::clone(&counters);
        let mix = mix.clone();
        spawn_worker("audiosync-capture", move |ready| {
            run(
                &target,
                mix.as_ref(),
                writer,
                equalizer,
                feeds,
                &stop,
                &failure,
                &ended,
                &counters,
                ready,
            );
        })?
    };
    Ok(LoopbackCapture {
        stop,
        failure,
        ended,
        counters,
        thread,
        sources,
        watch_refused,
        mix,
        mix_pids,
        ready: Vec::new(),
        setup,
        call,
        input,
    })
}

/// Watches for the apps of a mix: all of them, or none when one of them
/// can't be watched (its exit would go unnoticed, so "all quit" can't be
/// told). An app that already quit is left out of the watch.
fn pids_of(activations: &[Activation]) -> Vec<u32> {
    activations
        .iter()
        .map(|activation| activation.target_pid)
        .collect()
}

fn watch_all(activations: &[Activation]) -> Vec<ProcessWatch> {
    let mut watches = Vec::with_capacity(activations.len());
    for activation in activations {
        match ProcessWatch::open(activation.target_pid) {
            Ok(Watch::Watching(watch)) => watches.push(watch),
            Err(_) => {}
            Ok(Watch::Refused(_)) => return Vec::new(),
        }
    }
    watches
}

/// The capture thread. The AirPlay feed goes back to its slot when the
/// converter is dropped, as the thread ends.
#[expect(
    clippy::too_many_arguments,
    reason = "everything the thread owns or shares, passed once at its start"
)]
fn run(
    target: &CaptureTarget,
    mix: Option<&Arc<MixShare>>,
    writer: RingWriter,
    equalizer: EqProcessor,
    feeds: Feeds,
    stop: &Event,
    failure: &AtomicI32,
    ended: &AtomicBool,
    counters: &Arc<CaptureCounters>,
    ready: Ready<CaptureAttempt>,
) {
    let _apartment = match Apartment::enter() {
        Ok(apartment) => apartment,
        Err(error) => return ready.fail(error),
    };
    let activations = match target {
        CaptureTarget::Mix(activations) => activations.as_slice(),
        CaptureTarget::Loopback(activation) => slice::from_ref(activation),
        CaptureTarget::Input { .. } => &[],
    };
    if let Some(share) = mix {
        return run_mix(
            activations,
            share,
            writer,
            equalizer,
            feeds,
            stop,
            failure,
            ended,
            counters,
            ready,
        );
    }
    let stream = match open_stream(target) {
        Ok(stream) => stream,
        Err(error) => return ready.fail(error),
    };
    let mut converter = match CaptureConverter::new(stream.format, writer, equalizer, feeds) {
        Ok(converter) => converter
            .reading(stream.pair)
            .folding(stream.fold)
            .counting(Arc::clone(counters)),
        Err(error) => return ready.fail(error),
    };
    let _task = ProAudioTask::join();
    // SAFETY: starts the stream initialized above.
    if let Err(error) = unsafe { stream.client.Start() } {
        return ready.fail(capture_error(target, "IAudioClient::Start", error.code()));
    }
    let waited = ready.ok(CaptureAttempt {
        format: stream.format,
        autoconvert: stream.autoconvert,
        pair: stream.pair,
    });
    if !waited {
        // Nobody waits for this capture anymore, and nothing would stop it:
        // it stops at once rather than capture unseen.
        // SAFETY: stops the stream started above.
        let _ = unsafe { stream.client.Stop() };
        return;
    }
    let input = matches!(target, CaptureTarget::Input { .. });
    let result = or_on_panic(
        || capture_loop(&stream, &mut converter, stop, counters, input),
        Err(E_FAIL),
    );
    // SAFETY: stops the stream started above.
    let _ = unsafe { stream.client.Stop() };
    if let Err(code) = result {
        failure.store(code.0, Ordering::Relaxed);
        ended.store(true, Ordering::Release);
    }
}

/// An initialized capture stream.
struct CaptureStream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    /// Set by Windows when a packet is ready. Declared after the clients, so
    /// it is closed after them.
    event: Event,
    format: StreamFormat,
    /// Whether Windows converts to `format`.
    autoconvert: bool,
    /// The channels that play as L and R.
    pair: InputPair,
    /// The speaker mask of a loopback captured at its output's own channels,
    /// which AudioSync folds (S492).
    fold: Option<u32>,
}

/// Activates and initializes a capture, trying each format of
/// [`CAPTURE_ATTEMPTS`] until one is accepted. An input device playing a
/// pair other than 1-2 first tries its own channel count
/// ([`pair_attempts`]); when Windows takes none of those, it plays 1-2.
fn open_stream(target: &CaptureTarget) -> Result<CaptureStream, BackendError> {
    open_stream_from(target, None)
}

/// [`open_stream`], or with `endpoint` the loopback of that render endpoint
/// (S480), whose failures read as `target`'s.
fn open_stream_from(
    target: &CaptureTarget,
    endpoint: Option<&str>,
) -> Result<CaptureStream, BackendError> {
    let mut first_error = None;
    let (mut attempts, channel_mask) = match target {
        CaptureTarget::Input { endpoint_id, pair } if *pair != 0 => {
            input_pair_attempts(endpoint_id, *pair)?
        }
        CaptureTarget::Loopback(_) => heard_layout(endpoint),
        _ => (Vec::new(), 0),
    };
    attempts.extend(CAPTURE_ATTEMPTS);
    for attempt in attempts {
        let (client, mut flags) = match (endpoint, target) {
            (Some(id), _) => (
                activate_render(id)?,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            ),
            (None, CaptureTarget::Loopback(activation)) => (
                activate(*activation)?,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            ),
            // `run_mix` opens each of a mix's loopbacks on its own.
            (None, CaptureTarget::Mix(_)) => return Err(BackendError::NotAnApp),
            (None, CaptureTarget::Input { endpoint_id, .. }) => (
                activate_input(endpoint_id)?,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            ),
        };
        let plain = wave_format(attempt.format);
        // Windows wants an extensible format, with its speaker mask, past two channels.
        let extensible = float_format(RenderFormat {
            rate: attempt.format.rate,
            channels: attempt.format.channels,
            channel_mask,
            convert: attempt.autoconvert,
        });
        let format: *const WAVEFORMATEX = if attempt.format.channels > 2 {
            (&raw const extensible).cast()
        } else {
            &raw const plain
        };
        if attempt.autoconvert {
            flags |= AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        }
        // SAFETY: `format` points to `plain` or `extensible`, which live
        // through the call, which copies it.
        let initialized = unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                CAPTURE_BUFFER_HNS,
                0,
                format,
                None,
            )
        };
        match initialized {
            Ok(()) => {
                let folded =
                    attempt.format.channels > 2 && matches!(target, CaptureTarget::Loopback(_));
                return finish_stream(target, client, attempt, folded.then_some(channel_mask));
            }
            Err(error) => match capture_error(target, "IAudioClient::Initialize", error.code()) {
                // No other format gets past the privacy settings, or a
                // device another app holds (S333).
                error @ (BackendError::MicrophoneBlocked | BackendError::DeviceBusy) => {
                    return Err(error);
                }
                error => {
                    first_error.get_or_insert(error);
                }
            },
        }
    }
    Err(first_error.unwrap_or(BackendError::UnsupportedFormat))
}

/// How a capture reads a failed `IAudioClient` call on its stream: as a
/// failed call on its device, as an output's are (S333), and an input's
/// `E_ACCESSDENIED` as the privacy settings' block (S141).
fn capture_error(target: &CaptureTarget, call: &'static str, code: HRESULT) -> BackendError {
    if matches!(target, CaptureTarget::Input { .. }) {
        input_code_error(call, code)
    } else {
        device_code_error(call, code)
    }
}

/// Connects an initialized client to its event and capture service.
fn finish_stream(
    target: &CaptureTarget,
    client: IAudioClient,
    attempt: CaptureAttempt,
    fold: Option<u32>,
) -> Result<CaptureStream, BackendError> {
    let event = Event::auto_reset()?;
    // SAFETY: calls on an initialized client; the event outlives the stream.
    unsafe { client.SetEventHandle(event.raw()) }
        .map_err(|error| finish_error(target, "IAudioClient::SetEventHandle", error.code()))?;
    // SAFETY: as above.
    let capture = unsafe { client.GetService::<IAudioCaptureClient>() }
        .map_err(|error| finish_error(target, "IAudioClient::GetService", error.code()))?;
    Ok(CaptureStream {
        client,
        capture,
        event,
        format: attempt.format,
        autoconvert: attempt.autoconvert,
        pair: attempt.pair,
        fold,
    })
}

/// How [`finish_stream`] reads a failed `call` on `target`'s client: as
/// `Initialize` and `Start` are (S333).
fn finish_error(target: &CaptureTarget, call: &'static str, code: HRESULT) -> BackendError {
    capture_error(target, call, code)
}

/// The attempts that capture every channel of input device `endpoint_id`
/// for the pair stored as `saved`, from its mix format, and the speaker mask
/// they name. None, and the stereo attempts alone, when the mix format can't
/// be read or the pair is gone (the log notes that, [`CaptureAttempt::pair`]).
fn input_pair_attempts(
    endpoint_id: &str,
    saved: u16,
) -> Result<(Vec<CaptureAttempt>, u32), BackendError> {
    let client = activate_input(endpoint_id)?;
    // SAFETY: a call on a live client; the mix format is freed by ComMemory
    // after `read_mix_format` copied what it needs.
    let mix = match unsafe { client.GetMixFormat() } {
        Ok(format) => {
            let memory = ComMemory::new(format);
            // SAFETY: GetMixFormat gives a readable format with its extra bytes.
            unsafe { read_mix_format(memory.as_ptr()) }
        }
        Err(_) => return Ok((Vec::new(), 0)),
    };
    Ok((
        pair_attempts(saved, mix.channels, mix.rate),
        mix.channel_mask,
    ))
}

/// The attempt that captures every channel of the output a loopback hears,
/// `endpoint` or else the default output, and its speaker mask (S492). None,
/// and the stereo attempts alone, up to two channels or when the mix format
/// or its speaker mask can't be read.
fn heard_layout(endpoint: Option<&str>) -> (Vec<CaptureAttempt>, u32) {
    let client = match endpoint {
        Some(id) => activate_render(id).ok(),
        // SAFETY: calls on a live enumerator and the device it gives.
        None => enumerator().ok().and_then(|enumerator| unsafe {
            enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .and_then(|device| device.Activate::<IAudioClient>(CLSCTX_ALL, None))
                .ok()
        }),
    };
    // SAFETY: a call on a live client; the mix format is freed by ComMemory
    // after `read_mix_format` copied what it needs.
    let mix = client
        .and_then(|client| unsafe { client.GetMixFormat() }.ok())
        .map(|format| {
            let memory = ComMemory::new(format);
            // SAFETY: GetMixFormat gives a readable format with its extra bytes.
            unsafe { read_mix_format(memory.as_ptr()) }
        });
    match mix {
        // Without a speaker mask the fold would place no channel.
        Some(mix) if mix.channel_mask != 0 => (fold_attempts(mix.channels), mix.channel_mask),
        _ => (Vec::new(), 0),
    }
}

/// The speaker mask a loopback opened on a layout [`heard_layout`] read is
/// folded by, as [`MixShare::note_fold`] keeps it.
fn heard_fold((attempts, mask): (Vec<CaptureAttempt>, u32)) -> u32 {
    // Nothing folds at two channels or fewer, whatever the mask.
    if attempts.is_empty() { 0 } else { mask }
}

/// An `IAudioClient` for the input device of capture endpoint `endpoint_id`:
/// [`BackendError::InputGone`] when Windows no longer knows the endpoint or
/// it isn't active (unplugged or disabled).
fn activate_input(endpoint_id: &str) -> Result<IAudioClient, BackendError> {
    let enumerator = enumerator()?;
    // SAFETY: calls on a live enumerator and the device it gives.
    unsafe {
        let device = match enumerator.GetDevice(&HSTRING::from(endpoint_id)) {
            Ok(device) => device,
            Err(error) if error.code() == NOT_FOUND => return Err(BackendError::InputGone),
            Err(error) => return Err(device_error("IMMDeviceEnumerator::GetDevice", &error)),
        };
        let state = device
            .GetState()
            .map_err(|error| device_error("IMMDevice::GetState", &error))?;
        let enumerator_name = properties(&device).ok().and_then(|found| found.enumerator);
        if let Some(error) = input_refusal(state, enumerator_name.as_deref()) {
            return Err(error);
        }
        device
            .Activate(CLSCTX_ALL, None)
            .map_err(|error| input_code_error("IMMDevice::Activate", error.code()))
    }
}

/// An `IAudioClient` on render endpoint `endpoint_id`, for its loopback.
fn activate_render(endpoint_id: &str) -> Result<IAudioClient, BackendError> {
    let enumerator = enumerator()?;
    // SAFETY: calls on a live enumerator and the device it gives.
    unsafe {
        let device = enumerator
            .GetDevice(&HSTRING::from(endpoint_id))
            .map_err(|error| device_error("IMMDeviceEnumerator::GetDevice", &error))?;
        device
            .Activate(CLSCTX_ALL, None)
            .map_err(|error| device_error("IMMDevice::Activate", &error))
    }
}

/// Why a capture endpoint in `state`, listed by device enumerator
/// `enumerator`, can't be opened as the input source, if it can't.
fn input_refusal(state: DEVICE_STATE, enumerator: Option<&str>) -> Option<BackendError> {
    if state != DEVICE_STATE_ACTIVE {
        return Some(BackendError::InputGone);
    }
    is_hands_free(enumerator.unwrap_or_default()).then_some(BackendError::InputHandsFree)
}

/// The activation parameters and the PROPVARIANT that carries them, kept
/// together on the heap so that they stay put while Windows reads them.
#[repr(C)]
struct ActivationArgs {
    params: AUDIOCLIENT_ACTIVATION_PARAMS,
    /// Never dropped: the `windows` crate's PROPVARIANT clears itself on
    /// drop, and clearing a VT_BLOB frees the blob (the parameters above)
    /// with `CoTaskMemFree`.
    variant: ManuallyDrop<PROPVARIANT>,
}

/// An `IAudioClient` for a process loopback capture of `activation`.
fn activate(activation: Activation) -> Result<IAudioClient, BackendError> {
    let done = Arc::new(Event::manual_reset()?);
    let handler: IActivateAudioInterfaceCompletionHandler = ActivationDone {
        done: Arc::clone(&done),
    }
    .into();
    let mode = match activation.mode {
        LoopbackMode::IncludeTree => PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
        LoopbackMode::ExcludeTree => PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    };
    let args = Box::into_raw(Box::new(ActivationArgs {
        params: AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: activation.target_pid,
                    ProcessLoopbackMode: mode,
                },
            },
        },
        variant: ManuallyDrop::new(PROPVARIANT::default()),
    }));
    // SAFETY: `args` is a live allocation this function owns. The variant
    // gets the BLOB arm of its union, pointing at the parameters next to it;
    // it owns nothing, so it is never dropped.
    unsafe {
        let variant: &mut PROPVARIANT = &mut (*args).variant;
        let value = &mut *variant.Anonymous.Anonymous;
        value.vt = VT_BLOB;
        value.Anonymous.blob = BLOB {
            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: (&raw mut (*args).params).cast(),
        };
    }
    // SAFETY: the device path and interface ID are static; the variant and
    // its blob stay allocated until the activation completed (or for good,
    // below); the handler is agile, as the call requires.
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            // `ManuallyDrop` is `repr(transparent)`.
            Some((&raw const (*args).variant).cast::<PROPVARIANT>()),
            &handler,
        )
    };
    let operation = match operation {
        Ok(operation) => operation,
        Err(error) => {
            // SAFETY: no activation started, so nothing else reads `args`.
            drop(unsafe { Box::from_raw(args) });
            return Err(system_error("ActivateAudioInterfaceAsync", &error));
        }
    };
    // SAFETY: waits on an event this function owns.
    if unsafe { WaitForSingleObject(done.raw(), ACTIVATION_TIMEOUT_MS) } != WAIT_OBJECT_0 {
        // Windows may still read `args`, so it stays allocated.
        return Err(BackendError::System {
            call: "ActivateAudioInterfaceAsync",
            code: TIMED_OUT,
        });
    }
    // SAFETY: the activation completed, so nothing else reads `args`.
    drop(unsafe { Box::from_raw(args) });
    let mut result = HRESULT(0);
    let mut interface: Option<IUnknown> = None;
    // SAFETY: the activation completed, so its result is ready.
    unsafe { operation.GetActivateResult(&mut result, &mut interface) }.map_err(|error| {
        system_error(
            "IActivateAudioInterfaceAsyncOperation::GetActivateResult",
            &error,
        )
    })?;
    result
        .ok()
        .map_err(|error| system_error("ActivateAudioInterfaceAsync", &error))?;
    interface
        .ok_or(BackendError::System {
            call: "ActivateAudioInterfaceAsync",
            code: E_FAIL.0,
        })?
        .cast::<IAudioClient>()
        .map_err(|error| system_error("IUnknown::QueryInterface(IAudioClient)", &error))
}

/// Sets an event when an activation completes. Windows calls it on one of
/// its own threads; `#[implement]` objects are agile (they answer
/// `IAgileObject` and use the free-threaded marshaler), as
/// `ActivateAudioInterfaceAsync` requires of its handler.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationDone {
    done: Arc<Event>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationDone_Impl {
    fn ActivateCompleted(
        &self,
        _operation: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows_core::Result<()> {
        self.done.set();
        Ok(())
    }
}

/// The performance counter now, in 100 ns units like a packet's position;
/// 0 when it can't be read.
fn now_hns(frequency: i64) -> u64 {
    let mut count = 0_i64;
    // SAFETY: writes one integer.
    if frequency <= 0 || unsafe { QueryPerformanceCounter(&mut count) }.is_err() {
        return 0;
    }
    (i128::from(count) * 10_000_000 / i128::from(frequency)) as u64
}

/// Captures until `stop` is set (`Ok`) or a call fails (its HRESULT).
///
/// Real-time: waits for Windows' packet event, then reads every packet and
/// hands it to the converter. When no packet came for [`WAIT_MS`], it does
/// the same: the packet size call fails once Windows invalidated the stream.
/// Process loopback delivers nothing while the captured audio is silent, so
/// [`GapFill`] keeps the ring in real time: silence for a jump in the
/// packets' positions, and, while nothing comes, silence up to shortly
/// before now at every wake. An input device that delivers no packet for
/// 2 s after its first leaves as lost ([`Quiet`]). Never allocates, locks or
/// logs; it leaves on the first error.
fn capture_loop(
    stream: &CaptureStream,
    converter: &mut CaptureConverter,
    stop: &Event,
    counters: &CaptureCounters,
    input: bool,
) -> Result<(), HRESULT> {
    let handles = [stop.raw(), stream.event.raw()];
    let packet_ready = WAIT_EVENT(WAIT_OBJECT_0.0 + 1);
    let mut gaps = GapFill::new(stream.format.rate);
    let mut quiet = Quiet::new(input);
    let mut frequency = 0_i64;
    // SAFETY: writes one integer.
    let _ = unsafe { QueryPerformanceFrequency(&mut frequency) };
    loop {
        // SAFETY: both handles live as long as this loop.
        let wait = unsafe { WaitForMultipleObjects(&handles, false, WAIT_MS) };
        if wait == WAIT_OBJECT_0 {
            return Ok(());
        }
        if wait != packet_ready && wait != WAIT_TIMEOUT {
            return Err(E_FAIL);
        }
        let packets = drain(
            stream,
            &mut gaps,
            frequency,
            counters,
            &mut |data, frames, silent| {
                converter.push(data, frames, silent);
            },
        )?;
        let fill = after_drain(&mut gaps, &mut quiet, packets, now_hns(frequency))?;
        if fill > 0 {
            converter.push(&[], fill, true);
        }
    }
}

/// How long an input device may deliver no packet after its first before
/// its capture counts as stopped, 2 s (S329, as S335 on the Mac).
const INPUT_QUIET_HNS: u64 = 2_000 * HNS_PER_MS as u64;

/// What an input capture that went quiet ends with: a customer HRESULT
/// (bit 29 set), which no Windows call returns.
const WENT_QUIET: HRESULT = HRESULT(0xA000_0001_u32 as i32);

/// Tells when an input device stopped delivering packets. Windows feeds an
/// input with packets even while it is silent; a loopback delivers none
/// while nothing plays, so it is never stopped for that (S398).
struct Quiet {
    input: bool,
    /// When the last packet was read; `None` before the first.
    last: Option<u64>,
}

impl Quiet {
    fn new(input: bool) -> Quiet {
        Quiet { input, last: None }
    }

    /// A wake at `now` that read `packets` packets; true once the capture
    /// counts as stopped.
    fn stopped(&mut self, packets: usize, now: u64) -> bool {
        if packets > 0 {
            self.last = Some(now);
            return false;
        }
        self.input
            && self
                .last
                .is_some_and(|last| now.saturating_sub(last) >= INPUT_QUIET_HNS)
    }
}

/// What a wake of [`capture_loop`] at `now` that read `packets` packets
/// leaves to do: the silent frames to write, or the HRESULT the capture
/// ends with once it counts as stopped.
fn after_drain(
    gaps: &mut GapFill,
    quiet: &mut Quiet,
    packets: usize,
    now: u64,
) -> Result<usize, HRESULT> {
    if quiet.stopped(packets, now) {
        return Err(WENT_QUIET);
    }
    Ok(if packets == 0 { gaps.idle(now) } else { 0 })
}

/// Reads every packet `stream` holds and hands each to `deliver` as its
/// bytes, frames and whether it is silent, with the silence [`GapFill`]
/// puts before it. Returns the packets read, or the HRESULT of the first
/// failing call. Never allocates, locks or logs.
fn drain(
    stream: &CaptureStream,
    gaps: &mut GapFill,
    frequency: i64,
    counters: &CaptureCounters,
    deliver: &mut dyn FnMut(&[u8], usize, bool),
) -> Result<usize, HRESULT> {
    let block = stream.format.block_align();
    let mut packets = 0;
    loop {
        // SAFETY: calls on the capture client this thread owns.
        let packet = unsafe { stream.capture.GetNextPacketSize() }.map_err(|e| e.code())?;
        if packet == 0 {
            return Ok(packets);
        }
        let mut data = ptr::null_mut();
        let mut frames = 0u32;
        let mut flags = 0u32;
        let mut position = 0u64;
        // SAFETY: as above, with writable out parameters.
        unsafe {
            stream.capture.GetBuffer(
                &mut data,
                &mut frames,
                &mut flags,
                None,
                Some(&mut position),
            )
        }
        .map_err(|e| e.code())?;
        if frames == 0 {
            return Ok(packets);
        }
        packets += 1;
        let count = frames as usize;
        // A packet without a position counts as captured just now.
        let timestamp_error = flags & (AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32) != 0;
        let start = gaps
            .packet_start(position, timestamp_error)
            .unwrap_or_else(|| {
                let length = count as u64 * 10_000_000 / u64::from(stream.format.rate);
                now_hns(frequency).saturating_sub(length)
            });
        let discontinuity = flags & (AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32) != 0;
        let (fill, skip, jumped) = gaps.packet(start, count, discontinuity);
        counters.count_packet(frames, discontinuity, fill, jumped);
        if fill > 0 {
            deliver(&[], fill, true);
        }
        let skip = skip.min(count);
        let silent = data.is_null() || flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
        if silent {
            counters.count_silent_packet();
        }
        let bytes: &[u8] = if silent {
            &[]
        } else {
            // SAFETY: GetBuffer handed out `frames` frames in the
            // initialized format, readable until ReleaseBuffer.
            unsafe { slice::from_raw_parts(data, count * block) }
        };
        if skip < count {
            let rest = if silent {
                bytes
            } else {
                &bytes[skip * block..]
            };
            deliver(rest, count - skip, silent);
        }
        // SAFETY: releases the packet read above.
        unsafe { stream.capture.ReleaseBuffer(frames) }.map_err(|e| e.code())?;
    }
}

/// The format a mix hands the converter: what [`StreamMixer`] produces.
///
/// [`StreamMixer`]: crate::audio::mix::StreamMixer
const MIX_FORMAT: StreamFormat = StreamFormat {
    sample: SampleType::F32,
    rate: SESSION_RATE,
    channels: 2,
};

/// [`MixShare::selected`] of a mix of apps, which hears every lane.
const NOT_SELECTED: u32 = u32::MAX;

/// [`MixShare::selected`] while the whole system is heard from every lane
/// but its process loopback.
const ALL_BUT_OWN: u32 = 0;

/// The bit that marks a whole-system lane's key as its endpoint loopback;
/// process IDs stay below it.
const ENDPOINT_KEY: u32 = 1 << 31;

/// The bit that marks a whole-system lane's key as the process loopback of
/// an app on the endpoint, heard instead of it while a call plays there.
const PLAYER_KEY: u32 = 1 << 30;

/// How often the opener looks at the plan when nothing wakes it, in ms.
const OPENER_WAIT_MS: u32 = 50;

/// The speaker mask noted for a process loopback to be opened again whatever
/// the default output's is.
const ANY_LAYOUT: u32 = u32::MAX;

/// How long a process loopback opened again runs before it takes the old
/// one's place: past a late wake of the mix, within its own buffer.
const REOPEN_OVERLAP: std::time::Duration = std::time::Duration::from_millis(40);

/// How long its first sound is waited for before that, as a paused app's
/// never comes: with the overlap at most S508's 100 ms.
const REOPEN_SOUND: std::time::Duration = std::time::Duration::from_millis(60);

/// Slots of a mix's retired mailbox: every lane that can reach it between
/// two sweeps of the opener, those held, those ready and those one round
/// opens, so the mix thread never finds it full.
const RETIRED_SLOTS: usize = 3 * MAX_MIX_APPS;

/// One app's loopback in a mix.
struct LoopbackLane {
    stream: CaptureStream,
    /// Its app, to tell a stream that failed because the app quit; `None`
    /// when it can't be watched.
    watch: Option<ProcessWatch>,
    frequency: i64,
    counters: Arc<CaptureCounters>,
    /// The volume of the endpoint an endpoint loopback hears (S480).
    levels: Option<LevelsWatch>,
}

impl LoopbackLane {
    /// Opens and starts the lane `key` of `share`: app `key`'s tree; for the
    /// whole system, everything but AudioSync's tree when `key` is
    /// AudioSync, or the endpoint loopback the key stands for (S480).
    fn open_in(
        share: &MixShare,
        key: u32,
        frequency: i64,
        counters: &Arc<CaptureCounters>,
    ) -> Result<Box<Opened<LoopbackLane>>, BackendError> {
        if key & ENDPOINT_KEY == 0 {
            let mode = if key == share.own {
                LoopbackMode::ExcludeTree
            } else {
                LoopbackMode::IncludeTree
            };
            let lane = LoopbackLane::open(key & !PLAYER_KEY, mode, None, frequency, counters)?;
            share.note_fold(key, lane.stream.stream.fold);
            return Ok(Box::new(Opened { pid: key, ..*lane }));
        }
        let endpoint = share
            .endpoint
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .filter(|(held, _)| *held == key)
            .ok_or(BackendError::DeviceGone)?;
        let mut lane = LoopbackLane::open(
            share.own,
            LoopbackMode::ExcludeTree,
            Some(&endpoint.1),
            frequency,
            counters,
        )?;
        share.note_fold(key, lane.stream.stream.fold);
        lane.stream.levels = LevelsWatch::open(&endpoint.1, frequency);
        Ok(Box::new(Opened { pid: key, ..*lane }))
    }

    /// Opens and starts the loopback of process `pid`'s tree in `mode`, or
    /// of `endpoint`, ready for a mix.
    fn open(
        pid: u32,
        mode: LoopbackMode,
        endpoint: Option<&str>,
        frequency: i64,
        counters: &Arc<CaptureCounters>,
    ) -> Result<Box<Opened<LoopbackLane>>, BackendError> {
        let target = CaptureTarget::Loopback(Activation {
            mode,
            target_pid: pid,
        });
        let stream = open_stream_from(&target, endpoint)?;
        let format = stream.format;
        let input = LaneInput::new(format)?.folding(stream.fold);
        // SAFETY: starts the stream initialized above; dropping the lane
        // stops it.
        unsafe { stream.client.Start() }
            .map_err(|error| lane_start_error(&target, error.code()))?;
        Ok(Box::new(Opened {
            pid,
            stream: LoopbackLane {
                stream,
                watch: (mode == LoopbackMode::IncludeTree)
                    .then(|| ProcessWatch::open(pid).ok().and_then(Watch::watching))
                    .flatten(),
                frequency,
                counters: Arc::clone(counters),
                levels: None,
            },
            input,
            rate: format.rate,
        }))
    }
}

/// How a mix lane reads a failed `IAudioClient::Start` on `target`: as the
/// single-app capture does (S333).
fn lane_start_error(target: &CaptureTarget, code: HRESULT) -> BackendError {
    capture_error(target, "IAudioClient::Start", code)
}

impl Drop for LoopbackLane {
    fn drop(&mut self) {
        // SAFETY: stops the stream started when the lane opened.
        let _ = unsafe { self.stream.client.Stop() };
    }
}

impl LaneStream for LoopbackLane {
    fn drain(
        &mut self,
        gaps: &mut GapFill,
        deliver: &mut dyn FnMut(&[u8], usize, bool),
    ) -> Result<usize, i32> {
        drain(&self.stream, gaps, self.frequency, &self.counters, deliver).map_err(|code| code.0)
    }

    fn app_exited(&self) -> bool {
        self.watch.as_ref().is_some_and(ProcessWatch::has_exited)
    }
}

/// What the mix's thread asks of a stream besides its sound.
trait MixStream: LaneStream {
    /// Set when a packet is ready; closed once the stream is dropped.
    fn event(&self) -> HANDLE;

    /// The volume of the endpoint it hears, if it is an endpoint loopback.
    fn levels(&self) -> Option<&EndpointLevels>;
}

impl MixStream for LoopbackLane {
    fn event(&self) -> HANDLE {
        self.stream.event.raw()
    }

    fn levels(&self) -> Option<&EndpointLevels> {
        self.levels.as_ref().map(|watch| &*watch.levels)
    }
}

/// `ENDPOINT_HARDWARE_SUPPORT_VOLUME` of `endpointvolume.h`, which the
/// windows crate leaves out.
const HARDWARE_VOLUME: u32 = 1;

/// A render endpoint's volume as its listener last read it, for the mix
/// thread to read without a lock.
#[derive(Default)]
struct EndpointLevels {
    /// Odd while a reading is written, raised past each.
    version: AtomicU64,
    db: [AtomicU32; 2],
    /// The loudest level of each side written since the mix last read.
    loudest: [AtomicU32; 2],
    /// The version the mix last read.
    taken: AtomicU64,
    software: AtomicBool,
    muted: AtomicBool,
    /// When the volume changed, in 100 ns units.
    at: AtomicU64,
    /// Held by a writer; the mix thread never takes it.
    writing: Mutex<()>,
}

/// The levels, the loudest since the last reading, whether they are applied
/// in software, when they changed, and whether the endpoint is muted.
type LevelsReading = ([f32; 2], [f32; 2], bool, u64, bool);

impl EndpointLevels {
    fn write(&self, db: [f32; 2], software: bool, at: u64, muted: bool) {
        let _writing = self
            .writing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The first read and a notification race; the older reading would undo a newer level.
        if at < self.at.load(Ordering::Relaxed) {
            return;
        }
        let unread = self.taken.load(Ordering::Acquire) != self.version.load(Ordering::Relaxed);
        self.version.fetch_add(1, Ordering::AcqRel);
        for ((slot, loudest), db) in self.db.iter().zip(&self.loudest).zip(db) {
            slot.store(db.to_bits(), Ordering::Relaxed);
            let before = f32::from_bits(loudest.load(Ordering::Relaxed));
            let level = if unread { before.max(db) } else { db };
            loudest.store(level.to_bits(), Ordering::Relaxed);
        }
        self.software.store(software, Ordering::Relaxed);
        self.muted.store(muted, Ordering::Relaxed);
        self.at.store(at, Ordering::Relaxed);
        self.version.fetch_add(1, Ordering::Release);
    }

    /// The reading written after `seen`, which it moves on; called on the
    /// mix's real-time thread.
    fn read(&self, seen: &mut u64) -> Option<LevelsReading> {
        let version = self.version.load(Ordering::Acquire);
        if version == *seen || version % 2 == 1 {
            return None;
        }
        let db = self
            .db
            .each_ref()
            .map(|slot| f32::from_bits(slot.load(Ordering::Relaxed)));
        let loudest = self
            .loudest
            .each_ref()
            .map(|slot| f32::from_bits(slot.load(Ordering::Relaxed)));
        let software = self.software.load(Ordering::Relaxed);
        let muted = self.muted.load(Ordering::Relaxed);
        let at = self.at.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        if self.version.load(Ordering::Relaxed) != version {
            return None;
        }
        *seen = version;
        self.taken.store(version, Ordering::Release);
        Some((db, loudest, software, at, muted))
    }
}

/// Keeps the endpoint loopback of a mix at the level of its source (S480).
#[derive(Default)]
struct EndpointLeveler {
    undo: VolumeUndo,
    /// The lane `undo` is for.
    key: u32,
    /// Whether the endpoint is muted, its volume applied in software.
    muted: bool,
    /// From a mute until the unmute is past: nothing tells which recorded
    /// frame is the first that carries the volume again.
    around_mute: bool,
}

impl EndpointLeveler {
    /// Levels the endpoint loopback in `lanes`, whose volume `levels` gives;
    /// returns whether AudioSync's process loopback is to be heard alone
    /// instead. Called on the mix's real-time thread.
    fn level<S: LaneStream>(
        &mut self,
        lanes: &mut MixLanes<S>,
        levels: impl Fn(&S) -> Option<&EndpointLevels>,
        app_left_out: bool,
    ) -> bool {
        let Some((key, lane)) = lanes.find(|pid| pid & ENDPOINT_KEY != 0) else {
            return self.around_mute;
        };
        let levels = levels(lane);
        let mut seen = levels.map_or(0, |levels| levels.taken.load(Ordering::Relaxed));
        // A lane opened again under the same key starts with readings of its own.
        if key != self.key || seen == 0 {
            (self.undo, self.key, self.muted) = (VolumeUndo::default(), key, false);
        }
        let reading = levels.and_then(|levels| levels.read(&mut seen));
        if let Some((db, loudest, software, at, muted)) = reading {
            self.undo.change(db, loudest, software, at);
            self.muted = muted;
        }
        let gains = self.undo.gains(lanes.position(key));
        lanes.compensate(key, gains);
        // Back only in a pause, where the change of side can't be heard; at
        // once when an app is left out, which process loopback plays (S485).
        let past = self.undo.settled() && (app_left_out || lanes.is_quiet());
        if app_left_out && self.around_mute && !self.muted && past {
            lanes.switch_at_once();
        }
        self.around_mute = self.muted || self.around_mute && !past;
        self.undo.floored() || self.around_mute
    }
}

/// Reads a render endpoint's volume into [`EndpointLevels`]: in software
/// only when the endpoint has no hardware volume and every call worked. A
/// muted endpoint's loopback comes at full level, whatever its volume.
struct LevelsReader {
    control: IAudioEndpointVolume,
    levels: Arc<EndpointLevels>,
    frequency: i64,
}

impl LevelsReader {
    fn read(&self, at: u64) {
        let mut channels = Vec::new();
        let (mut software, mut muted) = (false, false);
        // SAFETY: calls on a live volume control.
        unsafe {
            if let (Ok(count), Ok(mask), Ok(mute)) = (
                self.control.GetChannelCount(),
                self.control.QueryHardwareSupport(),
                self.control.GetMute(),
            ) {
                channels = (0..count)
                    .map_while(|channel| self.control.GetChannelVolumeLevel(channel).ok())
                    .collect();
                software = mask & HARDWARE_VOLUME == 0 && channels.len() == count as usize;
                muted = software && mute.as_bool();
                if muted {
                    channels.fill(0.0);
                }
            }
        }
        self.levels
            .write(stereo_levels(&channels), software, at, muted);
    }
}

/// A listener on the volume of an endpoint loopback's render endpoint,
/// unregistered on drop; `None` from [`LevelsWatch::open`] leaves the
/// stream as captured.
struct LevelsWatch {
    control: IAudioEndpointVolume,
    listener: IAudioEndpointVolumeCallback,
    levels: Arc<EndpointLevels>,
}

impl LevelsWatch {
    fn open(endpoint: &str, frequency: i64) -> Option<LevelsWatch> {
        let enumerator = enumerator().ok()?;
        // SAFETY: calls on a live enumerator and the device it gives.
        let control: IAudioEndpointVolume = unsafe {
            enumerator
                .GetDevice(&HSTRING::from(endpoint))
                .and_then(|device| device.Activate(CLSCTX_ALL, None))
                .ok()?
        };
        let levels = Arc::new(EndpointLevels::default());
        let reader = LevelsReader {
            control: control.clone(),
            levels: Arc::clone(&levels),
            frequency,
        };
        let listener: IAudioEndpointVolumeCallback = LevelsListener { reader }.into();
        // SAFETY: the listener stays alive and registered until this value
        // unregisters it on drop.
        unsafe { control.RegisterControlChangeNotify(&listener) }.ok()?;
        // Read once registered, so a change in between is never missed.
        LevelsReader {
            control: control.clone(),
            levels: Arc::clone(&levels),
            frequency,
        }
        .read(now_hns(frequency));
        Some(LevelsWatch {
            control,
            listener,
            levels,
        })
    }
}

impl Drop for LevelsWatch {
    fn drop(&mut self) {
        // SAFETY: unregisters the listener registered on this control.
        let _ = unsafe { self.control.UnregisterControlChangeNotify(&self.listener) };
    }
}

/// Reads the volume afresh at each change Windows reports, on its thread.
#[implement(IAudioEndpointVolumeCallback)]
struct LevelsListener {
    reader: LevelsReader,
}

impl IAudioEndpointVolumeCallback_Impl for LevelsListener_Impl {
    fn OnNotify(&self, _data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows_core::Result<()> {
        self.reader.read(now_hns(self.reader.frequency));
        Ok(())
    }
}

/// An app's loopback on its way into or out of a mix.
type LanePtr<S> = AtomicPtr<Opened<S>>;

/// What a mix's capture thread shares with the backend and with its
/// opener thread, all without locks. The opener does what can block:
/// activating a new app's loopback, and stopping one the mix let go; the
/// capture thread only moves the ready boxes in and out.
struct MixShare<S = LoopbackLane> {
    /// The apps the backend wants.
    plan: MixPlan,
    /// The apps whose loopbacks are in the mix.
    held: MixPlan,
    /// Loopbacks opened for the mix to take in.
    ready: [LanePtr<S>; MAX_MIX_APPS],
    /// Loopbacks the mix let go, for the opener to stop and free.
    retired: [LanePtr<S>; RETIRED_SLOTS],
    /// Wakes the opener.
    wake: Event,
    quit: AtomicBool,
    /// AudioSync's process for the whole system, whose tree its process
    /// loopback leaves out; 0 for a mix of apps.
    own: u32,
    /// What the whole system is heard from: `own` alone, or every lane but
    /// it ([`ALL_BUT_OWN`]).
    selected: AtomicU32,
    /// The key of the endpoint loopback the mix plays, 0 with none.
    endpoint_heard: AtomicU32,
    /// The speaker mask each process loopback is folded by, 0 without a
    /// fold, and whether those with another one than the default output's
    /// have to be opened again (S480). Locked as `endpoint` is.
    folds: Mutex<HashMap<u32, u32>>,
    /// Whether AudioSync's has to be opened again whatever its mask is.
    own_in_doubt: AtomicBool,
    reopen_own: AtomicBool,
    /// Whether one couldn't be, for the next route check to try again.
    reopen_failed: AtomicBool,
    /// Whether an app is left out for a call (S485).
    app_left_out: AtomicBool,
    /// The version of `plan` from which on the whole system is heard from
    /// the endpoint's apps' own process loopback instead of the endpoint's;
    /// 0 while it isn't.
    players: AtomicU64,
    /// The version of a plan that only keeps those open, unheard.
    kept: AtomicU64,
    /// The endpoint loopback's key and render endpoint; only the backend
    /// and the opener take the lock.
    endpoint: Mutex<Option<(u32, String)>>,
}

impl<S> MixShare<S> {
    /// Has the endpoint's apps heard from their own process loopbacks in the
    /// plan last set when `asked`, else has it only keep those open.
    fn ask_players(&self, asked: bool) {
        let version = self.plan.version();
        let (kept, players) = if asked { (0, version) } else { (version, 0) };
        self.kept.store(kept, Ordering::Release);
        self.players.store(players, Ordering::Release);
    }

    /// Has the process loopbacks opened again whose last try failed.
    fn retry_reopen(&self) {
        if self.reopen_failed.swap(false, Ordering::AcqRel) {
            self.reopen_own.store(true, Ordering::Release);
            self.wake.set();
        }
    }

    /// Has the opener try the apps of the plan `pids` again when the mix
    /// doesn't hold them all.
    fn retry_missing(&self, pids: &[u32]) {
        if !pids.is_empty() && !self.holds_all(pids) {
            self.plan.set(pids);
            self.wake.set();
        }
    }

    /// Lane `key` opened folded by speaker mask `fold`. When the endpoint's
    /// differs from AudioSync's process loopback's, that one converts for an
    /// output the sound no longer plays on, up to 13.5 dB too quiet (S492).
    fn note_fold(&self, key: u32, fold: Option<u32>) {
        let fold = fold.unwrap_or(0);
        if key & ENDPOINT_KEY == 0 {
            self.folds().insert(key, fold);
            if key == self.own {
                self.own_in_doubt.store(false, Ordering::Release);
            }
        } else if fold != self.fold(self.own) {
            self.own_in_doubt.store(true, Ordering::Release);
            self.reopen_own.store(true, Ordering::Release);
        }
    }

    /// The speaker mask lane `key` was last opened with, [`ANY_LAYOUT`]
    /// while it has to be opened again whatever that is.
    fn fold(&self, key: u32) -> u32 {
        if key == self.own && self.own_in_doubt.load(Ordering::Acquire) {
            return ANY_LAYOUT;
        }
        self.opened_with(key)
    }

    fn opened_with(&self, key: u32) -> u32 {
        self.folds().get(&key).copied().unwrap_or(0)
    }

    fn folds(&self) -> MutexGuard<'_, HashMap<u32, u32>> {
        self.folds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn new(own: u32) -> Result<MixShare<S>, BackendError> {
        Ok(MixShare {
            own,
            selected: AtomicU32::new(if own == 0 { NOT_SELECTED } else { own }),
            endpoint_heard: AtomicU32::new(0),
            folds: Mutex::default(),
            own_in_doubt: AtomicBool::new(false),
            reopen_own: AtomicBool::new(false),
            reopen_failed: AtomicBool::new(false),
            app_left_out: AtomicBool::new(false),
            players: AtomicU64::new(0),
            kept: AtomicU64::new(0),
            endpoint: Mutex::new(None),
            plan: MixPlan::default(),
            held: MixPlan::default(),
            ready: [const { AtomicPtr::new(ptr::null_mut()) }; MAX_MIX_APPS],
            retired: [const { AtomicPtr::new(ptr::null_mut()) }; RETIRED_SLOTS],
            wake: Event::auto_reset()?,
            quit: AtomicBool::new(false),
        })
    }

    /// Frees every box left in `slots`, stopping its stream.
    fn sweep(slots: &[LanePtr<S>]) {
        for slot in slots {
            let lane = slot.swap(ptr::null_mut(), Ordering::AcqRel);
            if !lane.is_null() {
                // SAFETY: a non-null pointer here came from `Box::into_raw`
                // and the swap made this thread its only owner. The stream
                // was opened in the multithreaded apartment, which every
                // thread of a mix enters, so any of them may stop it.
                drop(unsafe { Box::from_raw(lane) });
            }
        }
    }

    /// Whether the mix holds every app of `pids`, as far as can be told
    /// now.
    pub(super) fn holds_all(&self, pids: &[u32]) -> bool {
        let mut held = [0; MAX_MIX_APPS];
        match self.held.read(u64::MAX, &mut held) {
            Some((count, _)) => pids.iter().all(|pid| held[..count].contains(pid)),
            None => true,
        }
    }
}

impl MixShare {
    /// Hands `lane` over through the first free slot of `slots`; gives it
    /// back when none is free.
    fn post<T>(slots: &[AtomicPtr<T>], lane: Box<T>) -> Result<usize, Box<T>> {
        let raw = Box::into_raw(lane);
        for (index, slot) in slots.iter().enumerate() {
            if slot
                .compare_exchange(ptr::null_mut(), raw, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return Ok(index);
            }
        }
        // SAFETY: `raw` came from `Box::into_raw` above and was posted
        // nowhere.
        Err(unsafe { Box::from_raw(raw) })
    }
}

impl<S> Drop for MixShare<S> {
    fn drop(&mut self) {
        Self::sweep(&self.ready);
        Self::sweep(&self.retired);
    }
}

/// Reads `lane` until it gives a sample that isn't zero, for at most
/// [`REOPEN_SOUND`]: Windows gives zeros until it hands over the app's
/// first sound (S508).
fn await_sound<S: LaneStream>(lane: &mut Opened<S>) {
    let mut gaps = GapFill::new(lane.rate);
    let started = std::time::Instant::now();
    let mut sounds = false;
    while !sounds && started.elapsed() < REOPEN_SOUND {
        thread::sleep(std::time::Duration::from_millis(5));
        let read = lane.stream.drain(&mut gaps, &mut |bytes, _, silent| {
            sounds |= !silent && bytes.iter().any(|&byte| byte != 0);
        });
        if read.is_err() {
            return;
        }
    }
}

/// The opener thread of a mix: opens the loopback of each app the plan
/// names that the mix doesn't hold yet, once per plan, and each process
/// loopback again that was opened with another speaker mask than `layout`,
/// the default output's, and stops the ones the mix let go, until the mix
/// quits.
fn opener<S: LaneStream>(
    share: &MixShare<S>,
    mut open: impl FnMut(u32) -> Result<Box<Opened<S>>, BackendError>,
    layout: impl Fn() -> u32,
) {
    let _apartment = Apartment::enter();
    let (mut seen, mut count) = (0, 0);
    let mut planned = [0_u32; MAX_MIX_APPS];
    let mut held = [0_u32; MAX_MIX_APPS];
    let mut posted = [0_u32; MAX_MIX_APPS];
    let mut tried: Vec<u32> = Vec::new();
    // Those whose stream couldn't be opened again: the old one plays on.
    let mut late = HashSet::new();
    loop {
        MixShare::sweep(&share.retired);
        if share.quit.load(Ordering::Acquire) {
            // The mix hands back its last streams just before it quits.
            MixShare::sweep(&share.retired);
            MixShare::sweep(&share.ready);
            return;
        }
        if let Some((apps, version)) = share.plan.read(seen, &mut planned) {
            (seen, count) = (version, apps);
            // A new plan tries every app again, a failed one included.
            tried.clear();
        }
        if let Some((holding, _)) = share.held.read(u64::MAX, &mut held) {
            // Windows ends an endpoint loopback whose output changes its
            // format, so one that was in the mix is opened again at once.
            tried.retain(|pid| pid & ENDPOINT_KEY == 0 || !held[..holding].contains(pid));
            for &pid in &planned[..count] {
                // Each open may hang for seconds; a stop waits for one at most.
                if share.quit.load(Ordering::Acquire) {
                    break;
                }
                let waiting = share.ready.iter().zip(&posted).any(|(slot, &posted)| {
                    posted == pid && !slot.load(Ordering::Acquire).is_null()
                });
                if held[..holding].contains(&pid) || waiting || tried.contains(&pid) {
                    continue;
                }
                tried.push(pid);
                if let Ok(lane) = open(pid)
                    && let Ok(index) = MixShare::post(&share.ready, lane)
                {
                    posted[index] = pid;
                }
            }
            if share.reopen_own.swap(false, Ordering::AcqRel) && !share.quit.load(Ordering::Acquire)
            {
                let layout = layout();
                for &pid in &planned[..count] {
                    if share.quit.load(Ordering::Acquire) {
                        break;
                    }
                    // A call that ends must not wait for the apps still to come.
                    if share.plan.version() != seen {
                        share.reopen_own.store(true, Ordering::Release);
                        break;
                    }
                    // A notice of an input, or of another output, leaves the masks as they are.
                    if pid & ENDPOINT_KEY != 0 || share.fold(pid) == layout {
                        late.remove(&pid);
                        continue;
                    }
                    let was = share.opened_with(pid);
                    let Ok(mut lane) = open(pid) else {
                        share.reopen_failed.store(true, Ordering::Release);
                        late.insert(pid);
                        continue;
                    };
                    // The old one is quieter only where more channels came after stereo (S492).
                    if late.remove(&pid) && was == 0 && share.opened_with(pid) != 0 {
                        lane.input.ease_in();
                    }
                    await_sound(&mut lane);
                    // The old stream plays on until the new one holds all that comes after it;
                    // one by one, since the new one's buffer can't wait for other opens.
                    thread::sleep(REOPEN_OVERLAP);
                    if let Ok(index) = MixShare::post(&share.ready, lane) {
                        posted[index] = pid;
                    }
                }
            }
        }
        // SAFETY: waits on an event the share owns.
        let _ = unsafe { WaitForSingleObject(share.wake.raw(), OPENER_WAIT_MS) };
    }
}

/// The capture thread of a mix: opens the loopback of every app in
/// `activations`, then mixes them ([`mix_loop`]), following the plan in
/// `share` as the backend changes the apps. A mix of none writes silence
/// in real time, so an "all except" source whose other apps have no audio
/// session still runs. Fails to start only when every app's loopback fails
/// to open.
#[expect(
    clippy::too_many_arguments,
    reason = "everything the thread owns or shares, passed once at its start"
)]
fn run_mix(
    activations: &[Activation],
    share: &Arc<MixShare>,
    writer: RingWriter,
    equalizer: EqProcessor,
    feeds: Feeds,
    stop: &Event,
    failure: &AtomicI32,
    ended: &AtomicBool,
    counters: &Arc<CaptureCounters>,
    ready: Ready<CaptureAttempt>,
) {
    let mut converter = match CaptureConverter::new(MIX_FORMAT, writer, equalizer, feeds) {
        Ok(converter) => converter.summing(true).counting(Arc::clone(counters)),
        Err(error) => return ready.fail(error),
    };
    let mut frequency = 0_i64;
    // SAFETY: writes one integer.
    let _ = unsafe { QueryPerformanceFrequency(&mut frequency) };
    // The first apps open here, before the mix runs.
    let mut first_error = None;
    let mut opened = Vec::new();
    for activation in activations.iter().take(MAX_MIX_APPS) {
        match LoopbackLane::open_in(share, activation.target_pid, frequency, counters) {
            Ok(lane) => opened.push(lane),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    if let Some(error) = first_error
        && opened.is_empty()
    {
        return ready.fail(error);
    }
    let setup = opened.first().map_or(
        CaptureAttempt {
            format: MIX_FORMAT,
            autoconvert: false,
            pair: InputPair::FIRST,
        },
        |lane| CaptureAttempt {
            format: lane.stream.stream.format,
            autoconvert: lane.stream.stream.autoconvert,
            pair: InputPair::FIRST,
        },
    );
    let now = now_hns(frequency);
    let mut lanes = MixLanes::new(now);
    for lane in opened {
        let _ = lanes.adopt(lane, now);
    }
    let mut held = [0_u32; MAX_MIX_APPS];
    let count = lanes.held(&mut held);
    share.held.set(&held[..count]);
    let opener_thread = {
        let share = Arc::clone(share);
        let counters = Arc::clone(counters);
        thread::Builder::new()
            .name("audiosync-mix-opener".into())
            .spawn(move || {
                opener(
                    &share,
                    |pid| LoopbackLane::open_in(&share, pid, frequency, &counters),
                    || heard_fold(heard_layout(None)),
                )
            })
    };
    let opener_thread = match opener_thread {
        Ok(thread) => thread,
        Err(_) => return ready.fail(BackendError::NotResponding),
    };
    let _task = ProAudioTask::join();
    let result = if ready.ok(setup) {
        or_on_panic(
            || mix_loop(&mut lanes, share, &mut converter, stop, frequency),
            Err(E_FAIL),
        )
    } else {
        Ok(())
    };
    let mut handed = |lane| {
        if let Err(lane) = MixShare::post(&share.retired, lane) {
            drop(lane);
        }
    };
    lanes.retire_unless(|_| false, &mut handed);
    share.quit.store(true, Ordering::Release);
    share.wake.set();
    let _ = opener_thread.join();
    if let Err(code) = result {
        failure.store(code.0, Ordering::Relaxed);
        ended.store(true, Ordering::Release);
    }
}

/// Mixes until `stop` is set (`Ok`) or the mix fails (its HRESULT): every
/// wake takes in the loopbacks the opener has ready, lets go of the apps
/// the plan left out, reads each stream's packets and gap silence into its
/// lane, and hands on what the mixer has ready. Never allocates, frees,
/// locks, blocks or logs: streams come and go as boxes through `share`.
fn mix_loop<S: MixStream>(
    lanes: &mut MixLanes<S>,
    share: &MixShare<S>,
    converter: &mut CaptureConverter,
    stop: &Event,
    frequency: i64,
) -> Result<(), HRESULT> {
    let mut handles = [HANDLE::default(); MAX_MIX_APPS + 1];
    let mut count = wait_handles(lanes, stop, &mut handles);
    let mut seen = 0;
    let mut planned = [0_u32; MAX_MIX_APPS];
    let mut wanted = lanes.held(&mut planned);
    let (mut before, mut after) = ([0_u32; MAX_MIX_APPS], [0_u32; MAX_MIX_APPS]);
    let mut sink = |stereo: &[f32], frames: usize, filled: &[bool]| {
        converter.push_mixed(as_bytes(stereo), frames, filled);
    };
    let mut handed = |lane| retire(&share.retired, lane);
    let mut leveler = EndpointLeveler::default();
    let mut on_players = false;
    loop {
        // SAFETY: every handle lives as long as its stream, which lives
        // until the handles are taken again below.
        let wait = unsafe { WaitForMultipleObjects(&handles[..count], false, WAIT_MS) };
        if wait == WAIT_OBJECT_0 {
            return Ok(());
        }
        let packet_ready = (1..count as u32).contains(&wait.0.wrapping_sub(WAIT_OBJECT_0.0));
        if wait != WAIT_TIMEOUT && !packet_ready {
            return Err(E_FAIL);
        }
        let now = now_hns(frequency);
        let had = lanes.held(&mut before);
        if let Some((apps, version)) = share.plan.read(seen, &mut planned) {
            (seen, wanted) = (version, apps);
        }
        for slot in &share.ready {
            let lane = slot.swap(ptr::null_mut(), Ordering::AcqRel);
            if lane.is_null() {
                continue;
            }
            // SAFETY: the opener posted it from `Box::into_raw`; the swap
            // made this thread its only owner.
            let lane = unsafe { Box::from_raw(lane) };
            // An endpoint loopback never takes over: its volume readings start afresh.
            let twice = lane.pid & ENDPOINT_KEY != 0 && lanes.holds(lane.pid);
            if twice || !planned[..wanted].contains(&lane.pid) {
                handed(lane);
            } else if let Err(lane) = lanes.adopt(lane, now) {
                handed(lane);
            }
        }
        let own_alone = leveler.level(
            lanes,
            MixStream::levels,
            share.app_left_out.load(Ordering::Relaxed),
        );
        let selected = share.selected.load(Ordering::Acquire);
        select_side(
            lanes,
            share,
            (selected, own_alone),
            (&planned[..wanted], seen),
            &mut on_players,
            &mut handed,
        );
        lanes.read(now, &mut sink, &mut handed).map_err(HRESULT)?;
        let heard = lanes.heard(ENDPOINT_KEY).unwrap_or(0);
        share.endpoint_heard.store(heard, Ordering::Release);
        let has = lanes.held(&mut after);
        if before[..had] != after[..has] {
            share.held.set(&after[..has]);
            share.wake.set();
        }
        // At every wake: a stream opened again takes the old one's place under
        // the same ID, and the opener closes the old one's event.
        count = wait_handles(lanes, stop, &mut handles);
    }
}

/// Selects the side of the whole system `selected` (as [`MixShare::selected`]
/// read) and `own_alone` ask for (S480), and lets go of every lane the plan
/// `planned`, of version `seen`, no longer holds. The endpoint's apps' own
/// streams are heard, as `on_players` keeps, once each one planned is in
/// the mix, so none is missing from the switch on. While an app is left out,
/// AudioSync's process loopback, which carries it, is never heard: the side
/// heard stays until the streams planned are open, and is silent once it has
/// none (S485). Called on the mix's real-time thread.
fn select_side<S: LaneStream>(
    lanes: &mut MixLanes<S>,
    share: &MixShare<S>,
    (selected, own_alone): (u32, bool),
    (planned, seen): (&[u32], u64),
    on_players: &mut bool,
    handed: &mut impl FnMut(Box<Opened<S>>),
) {
    let from = share.players.load(Ordering::Acquire);
    let left_out = selected == ALL_BUT_OWN && share.app_left_out.load(Ordering::Relaxed);
    let opens = |lanes: &MixLanes<S>, kind: u32| {
        let mut keys = planned.iter();
        keys.any(|&key| key & kind != 0 && !lanes.holds(key))
    };
    let was = *on_players;
    *on_players = from != 0
        && selected == ALL_BUT_OWN
        && (*on_players || from <= seen && !opens(lanes, PLAYER_KEY));
    let mut leave = Leave::InTime;
    if left_out && lanes.hears_alone() {
        leave = Leave::Now;
    } else if left_out && !*on_players {
        // A plan with players none ask for, nor keep open, is about to be replaced.
        let kept = share.kept.load(Ordering::Acquire) == seen;
        let players = from != 0 || !kept && planned.iter().any(|&key| key & PLAYER_KEY != 0);
        if players || opens(lanes, ENDPOINT_KEY) {
            leave = Leave::Hold;
        }
    }
    lanes.leave(leave);
    if *on_players {
        // A call sounds meanwhile, so no pause is waited for.
        if !was {
            lanes.switch_at_once();
        }
        lanes.select(share.own, false, 0, ENDPOINT_KEY);
    } else if left_out && !own_alone {
        // With players asked for, the call plays on the endpoint.
        let call = if from != 0 { ENDPOINT_KEY } else { 0 };
        lanes.select(share.own, false, 0, call | PLAYER_KEY);
    } else if selected != NOT_SELECTED {
        lanes.select(
            share.own,
            selected != ALL_BUT_OWN || own_alone,
            ENDPOINT_KEY,
            PLAYER_KEY,
        );
    }
    let stays = |pid: u32| leave == Leave::Hold && pid & ENDPOINT_KEY != 0;
    lanes.retire_unless(|pid| planned.contains(&pid) || stays(pid), handed);
}

/// Hands `lane`, which the mix let go, to the opener through `retired`;
/// called on the mix's real-time thread.
fn retire<T>(retired: &[AtomicPtr<T>], lane: Box<T>) {
    // Unreachable at RETIRED_SLOTS; a leak beats stopping a stream here.
    if let Err(lane) = MixShare::post(retired, lane) {
        Box::leak(lane);
    }
}

/// Fills `handles` with the stop event and each open stream's packet event;
/// returns how many it holds.
fn wait_handles<S: MixStream>(
    lanes: &MixLanes<S>,
    stop: &Event,
    handles: &mut [HANDLE; MAX_MIX_APPS + 1],
) -> usize {
    handles[0] = stop.raw();
    let mut count = 1;
    for (slot, lane) in handles[1..].iter_mut().zip(lanes.streams()) {
        *slot = lane.event();
        count += 1;
    }
    count
}

#[cfg(test)]
#[path = "o1_b3_sweep.rs"]
mod o1_b3_sweep;

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use audiosync_core::ring::Ring;
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume_Impl;
    use windows::Win32::System::Threading::INFINITE;
    use windows::core::{BOOL, GUID};
    use windows_core::ComObject;

    use super::super::com::{READY_TIMEOUT, StuckThreads, spawn_worker_within};
    use super::*;

    use crate::audio::SESSION_RATE;
    use crate::audio::backend::{AudioBackend, SourceId};
    use crate::audio::mix::UNDO_FLOOR_DB;
    use crate::audio::mock::MockBackend;

    // covers: S480
    #[test]
    fn levels_keep_the_loudest_reading_the_mix_has_not_seen() {
        let levels = EndpointLevels::default();
        let mut seen = 0;
        levels.write([-20.0, -20.0], true, 1, false);
        assert_eq!(
            levels.read(&mut seen).map(|read| read.1),
            Some([-20.0, -20.0])
        );
        levels.write([0.0, -3.0], true, 2, false);
        levels.write([-20.0, -30.0], true, 3, false);
        let read = levels.read(&mut seen).unwrap();
        assert_eq!((read.0, read.1), ([-20.0, -30.0], [0.0, -3.0]));
        levels.write([-30.0, -30.0], true, 4, false);
        assert_eq!(
            levels.read(&mut seen).map(|read| read.1),
            Some([-30.0, -30.0])
        );
        assert_eq!(levels.read(&mut seen), None);
    }

    // covers: S480
    #[test]
    fn a_reading_older_than_the_stored_one_is_dropped() {
        let levels = EndpointLevels::default();
        let mut seen = 0;
        levels.write([0.0, 0.0], true, 20, false);
        levels.write([-20.0, -20.0], true, 10, false);
        let read = levels.read(&mut seen).unwrap();
        assert_eq!((read.0, read.1, read.3), ([0.0, 0.0], [0.0, 0.0], 20));
    }

    /// A stereo endpoint whose volume is applied in software. Its loopback
    /// carries that volume, but comes at full level while it is muted.
    #[implement(IAudioEndpointVolume)]
    struct SoftwareVolume {
        db: f32,
        muted: Arc<AtomicBool>,
    }

    impl SoftwareVolume {
        fn loopback_db(&self) -> f32 {
            if self.muted.load(Ordering::Relaxed) {
                0.0
            } else {
                self.db
            }
        }
    }

    impl IAudioEndpointVolume_Impl for SoftwareVolume_Impl {
        fn GetChannelCount(&self) -> windows_core::Result<u32> {
            Ok(2)
        }
        fn GetChannelVolumeLevel(&self, _: u32) -> windows_core::Result<f32> {
            Ok(self.db)
        }
        fn GetMute(&self) -> windows_core::Result<BOOL> {
            Ok(self.muted.load(Ordering::Relaxed).into())
        }
        fn QueryHardwareSupport(&self) -> windows_core::Result<u32> {
            Ok(0)
        }
        fn RegisterControlChangeNotify(
            &self,
            _: Ref<IAudioEndpointVolumeCallback>,
        ) -> windows_core::Result<()> {
            unimplemented!()
        }
        fn UnregisterControlChangeNotify(
            &self,
            _: Ref<IAudioEndpointVolumeCallback>,
        ) -> windows_core::Result<()> {
            unimplemented!()
        }
        fn SetMasterVolumeLevel(&self, _: f32, _: *const GUID) -> windows_core::Result<()> {
            unimplemented!()
        }
        fn SetMasterVolumeLevelScalar(&self, _: f32, _: *const GUID) -> windows_core::Result<()> {
            unimplemented!()
        }
        fn GetMasterVolumeLevel(&self) -> windows_core::Result<f32> {
            unimplemented!()
        }
        fn GetMasterVolumeLevelScalar(&self) -> windows_core::Result<f32> {
            unimplemented!()
        }
        fn SetChannelVolumeLevel(
            &self,
            _: u32,
            _: f32,
            _: *const GUID,
        ) -> windows_core::Result<()> {
            unimplemented!()
        }
        fn SetChannelVolumeLevelScalar(
            &self,
            _: u32,
            _: f32,
            _: *const GUID,
        ) -> windows_core::Result<()> {
            unimplemented!()
        }
        fn GetChannelVolumeLevelScalar(&self, _: u32) -> windows_core::Result<f32> {
            unimplemented!()
        }
        fn SetMute(&self, _: BOOL, _: *const GUID) -> windows_core::Result<()> {
            unimplemented!()
        }
        fn GetVolumeStepInfo(&self, _: *mut u32, _: *mut u32) -> windows_core::Result<()> {
            unimplemented!()
        }
        fn VolumeStepUp(&self, _: *const GUID) -> windows_core::Result<()> {
            unimplemented!()
        }
        fn VolumeStepDown(&self, _: *const GUID) -> windows_core::Result<()> {
            unimplemented!()
        }
        fn GetVolumeRange(
            &self,
            _: *mut f32,
            _: *mut f32,
            _: *mut f32,
        ) -> windows_core::Result<()> {
            unimplemented!()
        }
    }

    /// How loud the capture gets, in dB over the source, over a second with
    /// the mute as `muted` gives it per ms, and how loud it is at the end.
    fn captured_over_source(db: f32, muted: impl Fn(u64) -> bool) -> (f32, f32) {
        const MS: u64 = 10_000;
        const MIX_LAG_MS: u64 = 60;
        const MIX_WAKES_MS: u64 = 10;
        let mute = Arc::new(AtomicBool::new(muted(0)));
        let endpoint = ComObject::new(SoftwareVolume {
            db,
            muted: Arc::clone(&mute),
        });
        let reader = LevelsReader {
            control: endpoint.to_interface(),
            levels: Arc::default(),
            frequency: 0,
        };
        let (mut undo, mut seen) = (VolumeUndo::default(), 0);
        let mut recorded = Vec::new();
        let (mut loudest, mut last) = (f32::MIN, f32::MIN);
        for ms in 0..1_000 {
            if ms == 0 || muted(ms) != mute.load(Ordering::Relaxed) {
                mute.store(muted(ms), Ordering::Relaxed);
                reader.read(1 + ms * MS);
            }
            recorded.push(endpoint.loopback_db());
            if ms % MIX_WAKES_MS != 0 {
                continue;
            }
            if let Some((db, loudest, software, at, _)) = reader.levels.read(&mut seen) {
                undo.change(db, loudest, software, at);
            }
            let gain = 20.0 * undo.gains(Some(1 + ms * MS))[0].log10();
            let waiting = &recorded[ms.saturating_sub(MIX_LAG_MS) as usize..];
            last = gain + waiting.iter().copied().fold(f32::MIN, f32::max);
            loudest = loudest.max(last);
        }
        (loudest, last)
    }

    // covers: S480
    #[test]
    fn a_muted_output_is_never_captured_louder_than_its_source() {
        // About 70 % and 20 % of Windows' slider.
        for db in [-5.41, -24.0] {
            for (case, from, to) in [
                ("muted before the capture, then unmuted", 0, 500),
                ("muted and unmuted", 300, 600),
                ("muted for a moment", 300, 320),
                ("muted between two wakes of the mix", 303, 306),
                ("muted to the end", 300, 1_000),
            ] {
                let (loudest, last) = captured_over_source(db, |ms| (from..to).contains(&ms));
                assert!(loudest < 0.01, "{case} at {db} dB: {loudest:+.2} dB");
                assert!(last.abs() < 0.01, "{case} at {db} dB ends at {last:+.2} dB");
            }
        }
    }

    /// A lane of the whole system's mix: 10 ms at the level it was last
    /// given at each wake, and the levels of the endpoint it hears. A level
    /// that is no number is a stream that failed.
    struct FakeLane {
        level: Rc<Cell<f32>>,
        wake: u64,
        levels: Option<Arc<EndpointLevels>>,
    }

    impl LaneStream for FakeLane {
        fn drain(
            &mut self,
            gaps: &mut GapFill,
            deliver: &mut dyn FnMut(&[u8], usize, bool),
        ) -> Result<usize, i32> {
            if self.level.get().is_nan() {
                return Err(-1);
            }
            gaps.packet(self.wake * WAKE_HNS, WAKE_FRAMES, false);
            self.wake += 1;
            let samples = [self.level.get(); WAKE_FRAMES * 2];
            deliver(as_bytes(&samples), WAKE_FRAMES, false);
            Ok(1)
        }

        fn app_exited(&self) -> bool {
            false
        }
    }

    const WAKE_HNS: u64 = 100_000;
    const WAKE_FRAMES: usize = SESSION_RATE as usize / 100;

    fn fake_lane(
        pid: u32,
        levels: Option<Arc<EndpointLevels>>,
    ) -> (Box<Opened<FakeLane>>, Rc<Cell<f32>>) {
        let level = Rc::new(Cell::new(0.0));
        let format = StreamFormat {
            sample: SampleType::F32,
            rate: SESSION_RATE,
            channels: 2,
        };
        let lane = Opened {
            pid,
            stream: FakeLane {
                level: Rc::clone(&level),
                wake: 0,
                levels,
            },
            input: LaneInput::new(format).unwrap(),
            rate: SESSION_RATE,
        };
        (Box::new(lane), level)
    }

    // covers: S480, S485
    #[test]
    fn an_app_left_out_leaves_the_mix_once_the_unmute_is_past() {
        for db in [-5.41, -24.0] {
            for late in 0..3 {
                let mixed = mixed_around_a_mute(db, 40..80, late, 0.25);
                let told = 80 + late as usize;
                // 165 ms of it at most, then the change of side.
                for (wake, &(low, high)) in mixed.iter().enumerate().take(150).skip(told + 17) {
                    assert!(
                        high < 0.501,
                        "{db} dB, told at {told}: {high} at wake {wake}"
                    );
                    assert!(
                        low > 0.499 || wake == told + 17,
                        "{db} dB, told at {told}: {low} at wake {wake}"
                    );
                }
            }
        }
    }

    /// A lane with nothing but a real event, which Windows closes with it.
    struct EventLane(Event);

    impl LaneStream for EventLane {
        fn drain(
            &mut self,
            _: &mut GapFill,
            _: &mut dyn FnMut(&[u8], usize, bool),
        ) -> Result<usize, i32> {
            Ok(0)
        }

        fn app_exited(&self) -> bool {
            false
        }
    }

    impl MixStream for EventLane {
        fn event(&self) -> HANDLE {
            self.0.raw()
        }

        fn levels(&self) -> Option<&EndpointLevels> {
            None
        }
    }

    // covers: S480
    #[test]
    fn a_process_loopback_opened_again_keeps_the_mix_running_once_the_old_one_is_closed() {
        const OWN: u32 = 7;
        let lane = || {
            Box::new(Opened {
                pid: OWN,
                stream: EventLane(Event::auto_reset().expect("an event")),
                input: LaneInput::new(MIX_FORMAT).expect("an input"),
                rate: SESSION_RATE,
            })
        };
        let share = MixShare::<EventLane>::new(OWN).expect("a share");
        let ring = Ring::for_rate(SESSION_RATE).expect("a ring");
        let writer = ring.writer().expect("the only writer");
        let (_control, equalizer) = audiosync_core::eq::equalizer();
        let mut converter =
            CaptureConverter::new(MIX_FORMAT, writer, equalizer, Feeds::default()).unwrap();
        let mut frequency = 0_i64;
        // SAFETY: writes one integer.
        let _ = unsafe { QueryPerformanceFrequency(&mut frequency) };
        let now = now_hns(frequency);
        let mut lanes = MixLanes::new(now);
        assert!(lanes.adopt(lane(), now).is_ok());
        lanes.select(OWN, true, ENDPOINT_KEY, 0);
        assert!(MixShare::post(&share.ready, lane()).is_ok());
        let stop = Event::manual_reset().expect("an event");
        let mixed = thread::scope(|scope| {
            scope.spawn(|| {
                let started = Instant::now();
                let left = || {
                    share
                        .retired
                        .iter()
                        .any(|slot| !slot.load(Ordering::Acquire).is_null())
                };
                while !left() && started.elapsed() < READY_TIMEOUT {
                    thread::sleep(Duration::from_millis(1));
                }
                // As the opener frees it, its event with it.
                MixShare::sweep(&share.retired);
                thread::sleep(Duration::from_millis(100));
                stop.set();
            });
            mix_loop(&mut lanes, &share, &mut converter, &stop, frequency)
        });
        assert_eq!(mixed, Ok(()));
    }

    // covers: S480, S492
    #[test]
    fn a_process_loopback_that_failed_to_open_again_is_tried_at_the_next_route_check() {
        const OWN: u32 = 7;
        let share = MixShare::<LoopbackLane>::new(OWN).expect("a share");
        share.held.set(&[OWN]);
        share.plan.set(&[OWN, ENDPOINT_KEY]);
        let tries = AtomicU32::new(0);
        let tried = || {
            // Longer than the opener waits between two looks at the share.
            thread::sleep(Duration::from_millis(4 * u64::from(OPENER_WAIT_MS)));
            tries.load(Ordering::Relaxed)
        };
        let seen = thread::scope(|scope| {
            scope.spawn(|| {
                opener(
                    &share,
                    |pid| {
                        if pid == ENDPOINT_KEY {
                            share.note_fold(pid, Some(0x63f));
                        } else {
                            tries.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(BackendError::NotResponding)
                    },
                    || 0,
                );
            });
            let first = tried();
            share.retry_reopen();
            let seen = [first, tried(), tried()];
            share.quit.store(true, Ordering::Release);
            seen
        });
        assert_eq!(seen, [1, 2, 2]);
    }

    // covers: S480, S492
    #[test]
    fn a_default_output_with_other_channels_opens_the_process_loopback_again() {
        const OWN: u32 = 7;
        let opened_for = |folds: [u32; 2]| {
            let share = MixShare::<LoopbackLane>::new(OWN).expect("a share");
            share.note_fold(OWN, Some(folds[0]).filter(|&mask| mask != 0));
            share.held.set(&[OWN]);
            share.plan.set(&[OWN, ENDPOINT_KEY]);
            let mut opens = Vec::new();
            opener(
                &share,
                |pid| {
                    opens.push(pid);
                    if pid == ENDPOINT_KEY {
                        share.note_fold(pid, Some(folds[1]).filter(|&mask| mask != 0));
                    }
                    if pid == OWN || folds[0] == folds[1] {
                        share.quit.store(true, Ordering::Release);
                    }
                    Err(BackendError::NotResponding)
                },
                || 0,
            );
            opens
        };
        assert_eq!(opened_for([0, 0x63f]), [ENDPOINT_KEY, OWN]);
        assert_eq!(opened_for([0x63f, 0]), [ENDPOINT_KEY, OWN]);
        assert_eq!(opened_for([0x63f, 0x63f]), [ENDPOINT_KEY]);
        assert_eq!(opened_for([0, 0]), [ENDPOINT_KEY]);
    }

    /// Ends the opener when a test ends, also by a failed assertion, which
    /// would wait for the opener's thread for ever.
    struct QuitOpener<'a>(&'a MixShare);

    impl Drop for QuitOpener<'_> {
        fn drop(&mut self) {
            self.0.quit.store(true, Ordering::Release);
        }
    }

    /// The lanes the opener of a mix holding `lanes` opens, none of which
    /// opens but for its `folds`, while `script` runs: a whole-system
    /// capture's, or a mix of apps' when `own` is 0, whose default output
    /// has speaker mask `layout`. Each step of the script gives them up to
    /// then.
    fn opened_while(
        own: u32,
        lanes: &[u32],
        layout: u32,
        fold: impl Fn(usize) -> u32 + Sync,
        script: impl FnOnce(&mut LoopbackCapture, &dyn Fn() -> Vec<u32>),
    ) {
        static STUCK: StuckThreads = StuckThreads::new();
        let (thread, ()) = spawn_worker_within("audiosync-test", READY_TIMEOUT, &STUCK, |ready| {
            let _ = ready.ok(());
        })
        .expect("it starts");
        let share = Arc::new(MixShare::new(own).expect("a share"));
        share.note_fold(own, Some(fold(0)).filter(|&mask| mask != 0));
        share.held.set(lanes);
        share.plan.set(lanes);
        let mut capture = LoopbackCapture {
            stop: Arc::new(Event::manual_reset().expect("an event")),
            failure: Arc::new(AtomicI32::new(0)),
            ended: Arc::new(AtomicBool::new(false)),
            counters: Arc::new(CaptureCounters::default()),
            thread,
            sources: Vec::new(),
            watch_refused: None,
            mix: Some(Arc::clone(&share)),
            mix_pids: Vec::new(),
            ready: Vec::new(),
            setup: CAPTURE_ATTEMPTS[0],
            call: "process loopback capture",
            input: false,
        };
        let opens = Mutex::new(Vec::new());
        thread::scope(|scope| {
            let _quit = QuitOpener(&share);
            scope.spawn(|| {
                opener(
                    &share,
                    |key| {
                        let mut opens = opens.lock().unwrap();
                        opens.push(key);
                        if key != own {
                            let tries = opens.iter().filter(|&&open| open == key).count();
                            share.note_fold(key, Some(fold(tries - 1)).filter(|&mask| mask != 0));
                        }
                        Err(BackendError::NotResponding)
                    },
                    || layout,
                );
            });
            script(&mut capture, &|| {
                // Longer than the opener waits between two looks at the share.
                thread::sleep(Duration::from_millis(4 * u64::from(OPENER_WAIT_MS)));
                opens.lock().unwrap().clone()
            });
        });
    }

    // covers: S480, S492
    #[test]
    fn an_output_whose_channels_change_while_it_is_captured_is_captured_in_the_new_ones() {
        const OWN: u32 = 7;
        let route = SystemRoute {
            endpoint: "the default output".to_owned(),
            apps: Vec::new(),
            players: None,
        };
        for (before, after) in [(0, 0x63f), (0x63f, 0)] {
            let fold = move |tries| if tries == 0 { before } else { after };
            opened_while(OWN, &[OWN], 0, fold, |capture, opened| {
                capture.route(Some(&route));
                assert_eq!(opened(), [ENDPOINT_KEY]);
                let held = &capture.mix.as_ref().unwrap().held;
                held.set(&[OWN, ENDPOINT_KEY]);
                assert_eq!(opened(), [ENDPOINT_KEY]);
                // Windows ends the endpoint loopback; process loopback plays on.
                held.set(&[OWN]);
                assert_eq!(opened(), [ENDPOINT_KEY, ENDPOINT_KEY, OWN]);
            });
        }
    }

    // covers: S480
    #[test]
    fn an_endpoint_loopback_that_failed_to_open_is_tried_at_the_next_route_check() {
        const OWN: u32 = 7;
        let route = SystemRoute {
            endpoint: "the default output".to_owned(),
            apps: Vec::new(),
            players: None,
        };
        opened_while(
            OWN,
            &[OWN],
            0,
            |_| 0,
            |capture, opened| {
                capture.route(Some(&route));
                assert_eq!(opened(), [ENDPOINT_KEY]);
                capture.route(Some(&route));
                assert_eq!(opened(), [ENDPOINT_KEY, ENDPOINT_KEY]);
            },
        );
    }

    // covers: S480, S492
    #[test]
    fn a_process_loopback_alone_is_opened_again_when_an_outputs_format_changes() {
        const OWN: u32 = 7;
        opened_while(
            OWN,
            &[OWN],
            0,
            |_| 0,
            |capture, opened| {
                capture.route(None);
                assert!(opened().is_empty());
                capture.format_changed();
                assert_eq!(opened(), [OWN]);
                assert_eq!(opened(), [OWN]);
            },
        );
    }

    // covers: S480, S492
    #[test]
    fn a_process_loopback_alone_that_failed_to_open_again_is_tried_at_the_next_route_check() {
        const OWN: u32 = 7;
        opened_while(
            OWN,
            &[OWN],
            0,
            |_| 0,
            |capture, opened| {
                capture.route(None);
                capture.format_changed();
                assert_eq!(opened(), [OWN]);
                capture.route(None);
                assert_eq!(opened(), [OWN, OWN]);
            },
        );
    }

    // covers: S480, S492
    #[test]
    fn the_apps_of_a_mix_are_opened_again_when_the_default_outputs_channels_change() {
        opened_while(
            0,
            &[11, 12],
            0x63f,
            |_| 0,
            |capture, opened| {
                assert!(opened().is_empty());
                capture.format_changed();
                assert_eq!(opened(), [11, 12]);
                assert_eq!(opened(), [11, 12]);
            },
        );
    }

    /// The whole system is heard from the endpoint loopback of the default
    /// output beside process 21's own, which plays on another output.
    // covers: S480, S492
    #[test]
    fn an_app_on_another_output_is_opened_again_when_the_default_outputs_channels_change() {
        const OWN: u32 = 7;
        opened_while(
            OWN,
            &[OWN, 21],
            0x63f,
            |_| 0,
            |capture, opened| {
                assert!(opened().is_empty());
                capture.format_changed();
                let mut opened = opened();
                opened.sort_unstable();
                assert_eq!(opened, [OWN, 21]);
            },
        );
    }

    /// Unlike a format notice, which has AudioSync's own opened again on any
    /// layout.
    // covers: S480, S492
    #[test]
    fn a_moved_default_output_opens_only_the_loopbacks_on_other_channels_again() {
        const OWN: u32 = 7;
        for (layout, again) in [(0, &[][..]), (0x63f, &[OWN, 21][..])] {
            opened_while(
                OWN,
                &[OWN, 21],
                layout,
                |_| 0,
                |capture, opened| {
                    capture.default_moved();
                    assert_eq!(opened(), again);
                },
            );
        }
    }

    /// Apps 11 and 12 were opened on a stereo default output; app 13 joins
    /// once it is a 7.1 one, before the opener sees the format notice.
    // covers: S480, S492
    #[test]
    fn an_app_that_joins_after_the_channels_changed_leaves_no_other_app_on_the_old_ones() {
        let share = MixShare::new(0).expect("a share");
        share.held.set(&[11, 12]);
        share.plan.set(&[11, 12, 13]);
        share.reopen_own.store(true, Ordering::Release);
        let opens = Mutex::new(Vec::new());
        let mut opened = thread::scope(|scope| {
            let _quit = QuitOpener(&share);
            scope.spawn(|| {
                opener(
                    &share,
                    |pid| {
                        opens.lock().unwrap().push(pid);
                        // A mask noted for the whole mix stands for none of its apps.
                        share.note_fold(share.own, Some(0x63f));
                        Err(BackendError::NotResponding)
                    },
                    || 0x63f,
                );
            });
            // Longer than the opener waits between two looks at the share.
            thread::sleep(Duration::from_millis(4 * u64::from(OPENER_WAIT_MS)));
            opens.lock().unwrap().clone()
        });
        opened.sort_unstable();
        opened.dedup();
        assert_eq!(opened, [11, 12, 13]);
    }

    /// App 13 was opened on the stereo output just before the notice of the
    /// change, and the mix has not taken it in yet.
    // covers: S480, S492
    #[test]
    fn an_app_opened_just_before_the_channels_changed_is_opened_again_too() {
        let share = MixShare::new(0).expect("a share");
        share.held.set(&[11, 12]);
        share.plan.set(&[11, 12, 13]);
        let opens = Mutex::new(Vec::new());
        let opened = thread::scope(|scope| {
            let _quit = QuitOpener(&share);
            scope.spawn(|| {
                opener(
                    &share,
                    |pid| {
                        let mut opens = opens.lock().unwrap();
                        if opens.is_empty() {
                            share.reopen_own.store(true, Ordering::Release);
                        }
                        opens.push(pid);
                        Err(BackendError::NotResponding)
                    },
                    || 0x63f,
                );
            });
            // Longer than the opener waits between two looks at the share.
            thread::sleep(Duration::from_millis(4 * u64::from(OPENER_WAIT_MS)));
            opens.lock().unwrap().clone()
        });
        assert_eq!(opened, [13, 11, 12, 13]);
    }

    /// An app's process loopback that gives zeros for its first `quiet`
    /// reads, as Windows' does until it hands over the app's first sound.
    struct LateLane {
        quiet: u32,
        reads: Arc<AtomicU32>,
    }

    impl LaneStream for LateLane {
        fn drain(
            &mut self,
            _: &mut GapFill,
            deliver: &mut dyn FnMut(&[u8], usize, bool),
        ) -> Result<usize, i32> {
            let sample = if self.reads.fetch_add(1, Ordering::Relaxed) < self.quiet {
                0.0
            } else {
                0.5
            };
            deliver(as_bytes(&[sample; 2]), 1, false);
            Ok(1)
        }

        fn app_exited(&self) -> bool {
            false
        }
    }

    fn late_lane(pid: u32, quiet: u32, reads: &Arc<AtomicU32>) -> Box<Opened<LateLane>> {
        Box::new(Opened {
            pid,
            stream: LateLane {
                quiet,
                reads: Arc::clone(reads),
            },
            input: LaneInput::new(MIX_FORMAT).expect("an input"),
            rate: SESSION_RATE,
        })
    }

    // covers: S480, S508
    #[test]
    fn a_process_loopback_opened_again_takes_over_only_once_it_sounds() {
        // The second app is paused: its stream never sounds.
        for (quiet, expected) in [(4, 5..=5), (u32::MAX, 2..=40)] {
            let share = MixShare::new(0).expect("a share");
            share.held.set(&[11]);
            share.plan.set(&[11]);
            share.reopen_own.store(true, Ordering::Release);
            let reads = Arc::new(AtomicU32::new(0));
            let started = Instant::now();
            opener(
                &share,
                |pid| {
                    share.quit.store(true, Ordering::Release);
                    Ok(late_lane(pid, quiet, &reads))
                },
                || 0x63f,
            );
            let reads = reads.load(Ordering::Relaxed);
            assert!(expected.contains(&reads), "{quiet}: {reads}");
            // The apps after it wait for it, on their old streams.
            assert!(started.elapsed() < Duration::from_millis(500));
        }
    }

    /// App 31 plays what a call that just ended left out: it can't wait
    /// until every app of the mix was opened again.
    // covers: S480
    #[test]
    fn a_new_plan_goes_before_the_apps_still_to_open_again() {
        let share = MixShare::<LoopbackLane>::new(0).expect("a share");
        share.held.set(&[11, 12]);
        share.plan.set(&[11, 12]);
        share.reopen_own.store(true, Ordering::Release);
        let mut opens = Vec::new();
        opener(
            &share,
            |pid| {
                opens.push(pid);
                match opens.len() {
                    1 => share.plan.set(&[11, 12, 31]),
                    3 => share.quit.store(true, Ordering::Release),
                    _ => {}
                }
                Err(BackendError::NotResponding)
            },
            || 0x63f,
        );
        assert_eq!(opens, [11, 31, 11]);
    }

    /// The first frame, left channel, of what app 11's stream, opened for an
    /// output of mask `was`, gives once opened again after `failures` tries
    /// that failed, and the frame 5 s on. The output has the mask of
    /// `layouts` in turn, one per look at it. With `whole` the stream is the
    /// whole system's, whose mask an endpoint loopback of that output has
    /// put in doubt.
    fn opened_again_after(whole: bool, was: u32, layouts: &[u32], failures: u32) -> [f32; 2] {
        let share = MixShare::<LateLane>::new(if whole { 11 } else { 0 }).expect("a share");
        share.note_fold(11, Some(was));
        if whole {
            share.note_fold(ENDPOINT_KEY, Some(0x63f));
        }
        share.held.set(&[11]);
        share.plan.set(&[11]);
        share.reopen_own.store(true, Ordering::Release);
        let tries = AtomicU32::new(0);
        let looks = AtomicU32::new(0);
        let reads = Arc::new(AtomicU32::new(0));
        let lane = thread::scope(|scope| {
            scope.spawn(|| {
                opener(
                    &share,
                    |pid| {
                        if tries.fetch_add(1, Ordering::Relaxed) < failures {
                            return Err(BackendError::NotResponding);
                        }
                        share.note_fold(pid, Some(0x63f));
                        Ok(late_lane(pid, 0, &reads))
                    },
                    || {
                        let look = looks.fetch_add(1, Ordering::Relaxed) as usize;
                        layouts[look.min(layouts.len() - 1)]
                    },
                );
            });
            let started = Instant::now();
            let mut lane = ptr::null_mut::<Opened<LateLane>>();
            while lane.is_null() && started.elapsed() < READY_TIMEOUT {
                thread::sleep(Duration::from_millis(5));
                share.reopen_own.store(true, Ordering::Release);
                share.wake.set();
                lane = share.ready[0].swap(ptr::null_mut(), Ordering::AcqRel);
            }
            share.quit.store(true, Ordering::Release);
            lane
        });
        assert!(!lane.is_null(), "it opens in the end");
        // SAFETY: the swap made this test the only owner of the opener's box.
        let mut lane = unsafe { Box::from_raw(lane) };
        let frames = 5 * SESSION_RATE as usize;
        let samples = vec![0.5; frames * 2];
        let mut heard = Vec::new();
        lane.input
            .convert(as_bytes(&samples), frames, false, &mut |stereo, _| {
                heard.extend_from_slice(stereo);
            });
        [heard[0], heard[heard.len() - 2]]
    }

    /// The old stream plays on 13.5 dB down meanwhile, and the user may have
    /// turned the volume up for it.
    // covers: S480, S492
    #[test]
    fn a_loopback_that_opens_again_late_comes_up_to_its_level_step_by_step() {
        for whole in [false, true] {
            assert_eq!(opened_again_after(whole, 0, &[0x63f], 0), [0.5, 0.5]);
            let [first, last] = opened_again_after(whole, 0, &[0x63f], 1);
            assert!((first - 0.5 * 0.211).abs() < 0.001, "{whole}: {first}");
            assert_eq!(last, 0.5);
            // Only Windows' own conversion to stereo is known to be quieter.
            assert_eq!(opened_again_after(whole, 0x3f, &[0x63f], 1), [0.5, 0.5]);
        }
        // Stereo again after the failed try, then 7.1 a second time.
        let twice = opened_again_after(false, 0, &[0x63f, 0, 0x63f], 1);
        assert_eq!(twice, [0.5, 0.5]);
    }

    /// Any way the host checks a running mix again counts as the next check.
    // covers: S480, S492
    #[test]
    fn an_app_of_a_mix_that_failed_to_open_again_is_tried_at_the_next_check() {
        opened_while(
            0,
            &[11, 12],
            0x63f,
            |_| 0,
            |capture, opened| {
                capture.format_changed();
                assert_eq!(opened(), [11, 12]);
                let apps = [11, 12].map(|target_pid| Activation {
                    mode: LoopbackMode::IncludeTree,
                    target_pid,
                });
                if !capture.holds_all() {
                    capture.retarget(&CaptureTarget::Mix(apps.to_vec()));
                }
                capture.route(None);
                let opened = opened();
                for pid in [11, 12] {
                    let tries = opened.iter().filter(|&&open| open == pid).count();
                    assert!(tries >= 2, "app {pid} opened again {tries} times");
                }
            },
        );
    }

    // covers: S480, S492
    #[test]
    fn a_stereo_output_counts_as_no_fold_and_a_surround_one_as_its_mask() {
        assert_eq!(heard_fold((fold_attempts(2), 0x3)), 0);
        assert_eq!(heard_fold((Vec::new(), 0)), 0);
        assert_eq!(heard_fold((fold_attempts(8), 0x63f)), 0x63f);
    }

    // covers: S480
    #[test]
    fn a_format_notice_that_leaves_the_default_outputs_channels_opens_no_app_again() {
        opened_while(
            0,
            &[11, 12],
            0,
            |_| 0,
            |capture, opened| {
                capture.format_changed();
                assert!(opened().is_empty());
            },
        );
    }

    // covers: S480
    #[test]
    fn an_endpoint_loopback_opened_again_is_levelled_from_its_own_readings() {
        let mut leveler = EndpointLeveler::default();
        let mut lanes = MixLanes::new(0);
        for (db, muted) in [([0.0, 0.0], true), ([-20.0, -20.0], false)] {
            let levels = Arc::new(EndpointLevels::default());
            levels.write(db, true, 1, muted);
            lanes.retire_unless(|_| false, &mut drop);
            lanes.read(0, &mut |_, _, _| {}, &mut drop).unwrap();
            let (lane, _) = fake_lane(ENDPOINT_KEY, Some(levels));
            assert!(lanes.adopt(lane, 0).is_ok());
            leveler.level(&mut lanes, |lane| lane.levels.as_deref(), false);
            assert_eq!(leveler.muted, muted);
        }
    }

    /// What the whole system's mix hands on over 2 s, the first channel
    /// sample by sample, while music plays at 0.5 and a call left out at
    /// `call`, but for silence in the wakes of `pause`. AudioSync's process
    /// loopback and the endpoint's carry both, the player's own the music
    /// alone. From wake 50 to wake 150 the plan asks for the player's own,
    /// which opens 3 wakes later. Also whether the mix still holds it.
    fn mixed_around_a_call(call: f32, pause: std::ops::Range<u64>) -> (Vec<f32>, bool) {
        const OWN: u32 = 7;
        const PLAYER: u32 = PLAYER_KEY | 202;
        let share = MixShare::new(OWN).expect("a share");
        share.selected.store(ALL_BUT_OWN, Ordering::Release);
        let mut lanes = MixLanes::new(0);
        let [own, endpoint] = [OWN, ENDPOINT_KEY].map(|pid| {
            let (lane, level) = fake_lane(pid, None);
            assert!(lanes.adopt(lane, 0).is_ok());
            level
        });
        let (mut player_lane, player) = fake_lane(PLAYER, None);
        let mut player_lane = Some({
            player_lane.stream.wake = 53;
            player_lane
        });
        let (mut seen, mut planned, mut wanted) = (0, [0_u32; MAX_MIX_APPS], 0);
        let mut on_players = false;
        let mut mixed = Vec::new();
        for wake in 0..200 {
            let now = (wake + 1) * WAKE_HNS;
            let (music, call) = if pause.contains(&wake) {
                (0.0, 0.0)
            } else {
                (0.5, call)
            };
            own.set(music + call);
            endpoint.set(music + call);
            player.set(music);
            match wake {
                0 => share.plan.set(&[OWN, ENDPOINT_KEY]),
                50 => {
                    share.plan.set(&[OWN, ENDPOINT_KEY, PLAYER]);
                    share.players.store(share.plan.version(), Ordering::Release);
                }
                53 => assert!(lanes.adopt(player_lane.take().unwrap(), now).is_ok()),
                150 => {
                    share.players.store(0, Ordering::Release);
                    share.plan.set(&[OWN, ENDPOINT_KEY]);
                }
                _ => {}
            }
            if let Some((apps, version)) = share.plan.read(seen, &mut planned) {
                (seen, wanted) = (version, apps);
            }
            select_side(
                &mut lanes,
                &share,
                (ALL_BUT_OWN, false),
                (&planned[..wanted], seen),
                &mut on_players,
                &mut drop,
            );
            let mut sink = |out: &[f32], frames: usize, _: &[bool]| {
                mixed.extend(out[..frames * 2].iter().step_by(2));
            };
            lanes
                .read(now, &mut sink, &mut |_| panic!("no stream fails"))
                .unwrap();
        }
        (mixed, lanes.holds(PLAYER))
    }

    /// The samples of `mixed` from `wakes` that are below the music's 0.5,
    /// past the streams' own fade in at the start.
    fn dipped(mixed: &[f32], wakes: std::ops::Range<usize>) -> usize {
        let frames = wakes.start.max(5) * WAKE_FRAMES..(wakes.end * WAKE_FRAMES).min(mixed.len());
        mixed[frames].iter().filter(|&&v| v < 0.499).count()
    }

    // covers: S480
    #[test]
    fn a_call_on_the_endpoint_is_left_out_by_the_players_own_streams_never_twice() {
        let (mixed, held) = mixed_around_a_call(0.25, 0..0);
        assert!(mixed.iter().all(|&v| v < 0.751), "never twice");
        let call_out = 100 * WAKE_FRAMES..150 * WAKE_FRAMES;
        assert!(
            mixed[call_out].iter().all(|&v| (v - 0.5).abs() < 1e-3),
            "the call left out"
        );
        assert!(mixed[180 * WAKE_FRAMES..].iter().all(|&v| v > 0.749));
        // No silence comes, so each way fades out over 5 ms, stays silent
        // for the rest of that wake and fades in over 5 ms: 13.3 ms below.
        let fades = 3 * WAKE_FRAMES / 2;
        assert!(dipped(&mixed, 0..100) <= fades, "into the players' own");
        assert!(dipped(&mixed, 100..200) <= fades, "back to the endpoint");
        assert!(!held, "the player's own let go once the endpoint is heard");
    }

    // covers: S480
    #[test]
    fn a_call_on_the_endpoint_is_left_out_as_soon_as_the_players_own_streams_open() {
        let (mixed, _) = mixed_around_a_call(0.25, 0..0);
        assert!(
            mixed[55 * WAKE_FRAMES..100 * WAKE_FRAMES]
                .iter()
                .all(|&v| v < 0.501),
            "no wait for silence while the call sounds"
        );
    }

    // covers: S480
    #[test]
    fn a_switch_back_to_the_endpoint_after_a_call_waits_for_silence() {
        let (mixed, held) = mixed_around_a_call(0.25, 160..163);
        assert!(mixed.iter().all(|&v| v < 0.751), "never twice");
        assert!(
            dipped(&mixed, 100..200) <= 3 * WAKE_FRAMES,
            "only in the pause"
        );
        assert!(mixed[180 * WAKE_FRAMES..].iter().all(|&v| v > 0.749));
        assert!(!held);
    }

    /// The whole system's mix while music plays at 0.5 and a call left out
    /// at 0.25, which AudioSync's process loopback carries both.
    struct CallMix {
        share: MixShare<FakeLane>,
        lanes: MixLanes<FakeLane>,
        planned: [u32; MAX_MIX_APPS],
        wanted: usize,
        seen: u64,
        on_players: bool,
        wake: u64,
    }

    impl CallMix {
        const OWN: u32 = 7;
        const OLD: u32 = ENDPOINT_KEY | 1;
        const NEW: u32 = ENDPOINT_KEY | 2;
        const PLAYER: u32 = PLAYER_KEY | 202;

        /// Heard from the old default output's loopback, or from the
        /// player's own stream while the call plays on that output.
        fn new(call_there: bool) -> CallMix {
            let mut mix = CallMix {
                share: MixShare::new(Self::OWN).expect("a share"),
                lanes: MixLanes::new(0),
                planned: [0; MAX_MIX_APPS],
                wanted: 0,
                seen: 0,
                on_players: false,
                wake: 0,
            };
            mix.share.selected.store(ALL_BUT_OWN, Ordering::Release);
            mix.share.app_left_out.store(true, Ordering::Relaxed);
            mix.opens(Self::OWN, 0.75);
            if call_there {
                mix.opens(Self::OLD, 0.75);
                mix.opens(Self::PLAYER, 0.5);
                mix.plans(&[Self::OWN, Self::OLD, Self::PLAYER], true);
            } else {
                mix.opens(Self::OLD, 0.5);
                mix.plans(&[Self::OWN, Self::OLD], false);
            }
            mix.mixes(30);
            mix
        }

        fn opens(&mut self, key: u32, level: f32) -> Rc<Cell<f32>> {
            let (mut lane, sound) = fake_lane(key, None);
            lane.stream.wake = self.wake;
            sound.set(level);
            assert!(self.lanes.adopt(lane, self.wake * WAKE_HNS).is_ok());
            sound
        }

        /// Plans `keys` as [`LoopbackCapture::route`] does, heard from the
        /// players' own streams or not.
        fn plans(&mut self, keys: &[u32], players: bool) {
            let share = &self.share;
            if !players {
                share.players.store(0, Ordering::Release);
            }
            share.plan.set(keys);
            share.ask_players(players);
        }

        /// The loudest sample of each of the next `wakes`, and how many of
        /// their samples are below the music's 0.5.
        fn mixes(&mut self, wakes: usize) -> (Vec<f32>, usize) {
            let (mut loudest, mut below) = (Vec::new(), 0);
            for _ in 0..wakes {
                if let Some((apps, version)) = self.share.plan.read(self.seen, &mut self.planned) {
                    (self.seen, self.wanted) = (version, apps);
                }
                select_side(
                    &mut self.lanes,
                    &self.share,
                    (ALL_BUT_OWN, false),
                    (&self.planned[..self.wanted], self.seen),
                    &mut self.on_players,
                    &mut drop,
                );
                self.wake += 1;
                let mut peak = f32::MIN;
                let mut sink = |out: &[f32], frames: usize, _: &[bool]| {
                    for &sample in &out[..frames * 2] {
                        peak = peak.max(sample);
                    }
                    let left = out[..frames * 2].iter().step_by(2);
                    below += left.filter(|&&sample| sample < 0.499).count();
                };
                let now = self.wake * WAKE_HNS;
                self.lanes.read(now, &mut sink, &mut drop).unwrap();
                loudest.push(peak);
            }
            (loudest, below)
        }
    }

    fn no_call(loudest: &[f32]) -> bool {
        loudest.iter().all(|&sample| sample < 0.501)
    }

    // covers: S480, S485
    #[test]
    fn a_call_stays_out_while_the_loopback_of_a_new_default_output_opens() {
        for call_there in [true, false] {
            let mut mix = CallMix::new(call_there);
            mix.plans(&[CallMix::OWN, CallMix::NEW], false);
            let (opening, below) = mix.mixes(10);
            assert!(no_call(&opening), "{call_there}: {opening:?}");
            assert_eq!(below, 0, "{call_there}: the music plays on");
            mix.opens(CallMix::NEW, 0.5);
            let (open, below) = mix.mixes(40);
            assert!(no_call(&open), "{call_there}: {open:?}");
            assert!(below <= 3 * WAKE_FRAMES / 2, "{call_there}: {below}");
            assert!(!mix.lanes.holds(CallMix::OLD) && !mix.lanes.holds(CallMix::PLAYER));
        }
    }

    // covers: S480, S485
    #[test]
    fn a_call_on_the_new_default_output_stays_out_while_the_players_own_streams_open() {
        let mut mix = CallMix::new(false);
        mix.plans(&[CallMix::OWN, CallMix::NEW, CallMix::PLAYER], true);
        let (mut loudest, _) = mix.mixes(3);
        mix.opens(CallMix::NEW, 0.75);
        loudest.extend(mix.mixes(3).0);
        mix.opens(CallMix::PLAYER, 0.5);
        loudest.extend(mix.mixes(40).0);
        assert!(no_call(&loudest), "{loudest:?}");
        assert_eq!(mix.mixes(10).1, 0, "the player's own");
    }

    /// The call sounds 20 ms after its app is left out, and a stream opens
    /// in 50 ms.
    // covers: S480, S485
    #[test]
    fn a_call_that_sounds_as_soon_as_its_app_is_left_out_stays_out() {
        fn route(players: Option<Vec<u32>>) -> SystemRoute {
            SystemRoute {
                endpoint: "the default output".to_owned(),
                apps: Vec::new(),
                players,
            }
        }
        fn plan(capture: &LoopbackCapture) -> Vec<u32> {
            let mut keys = capture.mix_pids.clone();
            for key in keys.iter_mut().filter(|key| **key & ENDPOINT_KEY != 0) {
                *key = CallMix::OLD;
            }
            keys
        }
        let player = CallMix::PLAYER & !PLAYER_KEY;
        opened_while(
            CallMix::OWN,
            &[CallMix::OWN],
            0,
            |_| 0,
            |capture, _| {
                let mut mix = CallMix::new(false);
                mix.share.app_left_out.store(false, Ordering::Relaxed);
                let endpoint = mix.lanes.find(|key| key == CallMix::OLD).unwrap().1;
                let endpoint = Rc::clone(&endpoint.level);
                capture.make_ready(&[player]);
                capture.route(Some(&route(None)));
                mix.plans(&plan(capture), false);
                let ready = plan(capture).contains(&CallMix::PLAYER);
                if ready {
                    mix.opens(CallMix::PLAYER, 0.5);
                }
                let (loudest, below) = mix.mixes(40);
                assert!(no_call(&loudest) && below == 0, "the music once");

                mix.share.app_left_out.store(true, Ordering::Relaxed);
                capture.route(Some(&route(Some(vec![player]))));
                mix.plans(&plan(capture), true);
                let (mut loudest, mut below) = mix.mixes(2);
                endpoint.set(0.75);
                loudest.extend(mix.mixes(3).0);
                if !ready {
                    mix.opens(CallMix::PLAYER, 0.5);
                }
                let (later, dip) = mix.mixes(40);
                loudest.extend(later);
                below += dip;
                assert!(no_call(&loudest), "{loudest:?}");
                assert!(below <= 3 * WAKE_FRAMES / 2, "{below}");
            },
        );
    }

    /// Windows lists the app on no output for 15 to 18 ms as its stream moves
    /// (run 51155237577), and its own stream, let go, has to open again.
    // covers: S480, S485
    #[test]
    fn the_music_goes_on_in_a_call_while_its_app_moves_to_a_new_default_output() {
        const CALL: u32 = 303;
        let player = CallMix::PLAYER & !PLAYER_KEY;
        let mut backend = MockBackend::empty();
        backend.connect_output("old", "Old");
        backend.connect_output("new", "New");
        backend.add_app(player, "music.exe");
        backend.add_app(CALL, "call.exe");
        backend.set_default_output("old");
        backend.list_outputs().unwrap();
        backend.set_output_enabled("new", true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.play_on(player, "old");
        backend.listen(CALL, true);
        backend.poll();
        assert_eq!(backend.driver().capture_players(), Some(vec![player]));

        let mut mix = CallMix::new(true);
        let mut missing = 0;
        backend.set_default_output("new");
        backend.pause_on(player, "old");
        for moved in [false, true] {
            if moved {
                backend.play_on(player, "new");
            }
            backend.check_routing_now();
            let mut keys = vec![CallMix::OWN, CallMix::OLD];
            let players = backend.driver().capture_players().expect("a call");
            keys.extend(players.iter().map(|pid| PLAYER_KEY | pid));
            mix.plans(&keys, true);
            missing += mix.mixes(2).1;
        }
        if !mix.lanes.holds(CallMix::PLAYER) {
            missing += mix.mixes(3).1;
            mix.opens(CallMix::PLAYER, 0.5);
        }
        missing += mix.mixes(40).1;
        assert_eq!(missing, 0, "frames of the music missing");
    }

    /// It has listened for over a minute and plays nothing, and an app starts
    /// on another output.
    // covers: S480, S485
    #[test]
    fn streams_kept_ready_beside_an_app_left_out_keep_no_music_out() {
        const OTHER: u32 = 303;
        let mut mix = CallMix::new(true);
        let endpoint = mix.lanes.find(|key| key == CallMix::OLD).unwrap().1;
        endpoint.level.set(0.5);
        let keys = [CallMix::OWN, CallMix::OLD, CallMix::PLAYER, OTHER];
        mix.plans(&keys, false);
        mix.opens(OTHER, 0.25);
        mix.mixes(40);
        let (loudest, _) = mix.mixes(10);
        let both = loudest.iter().all(|&sample| (sample - 0.75).abs() < 1e-3);
        assert!(both, "{loudest:?}");
        assert_eq!(mix.lanes.heard(ENDPOINT_KEY), Some(CallMix::OLD));
        assert!(mix.lanes.holds(CallMix::PLAYER));
    }

    // covers: S480, S485
    #[test]
    fn an_output_that_fails_before_the_new_one_is_open_leaves_silence_and_no_call() {
        let mut mix = CallMix::new(false);
        let old = mix.lanes.find(|key| key == CallMix::OLD).unwrap().1;
        old.level.set(f32::NAN);
        mix.plans(&[CallMix::OWN, CallMix::NEW], false);
        let (opening, _) = mix.mixes(10);
        assert!(no_call(&opening), "{opening:?}");
        mix.opens(CallMix::NEW, 0.5);
        assert!(no_call(&mix.mixes(10).0));
        assert_eq!(mix.mixes(10).1, 0, "the new output's loopback");
    }

    /// With no app left out, process loopback alone is heard while the new
    /// loopback opens; then a call begins.
    // covers: S480, S485
    #[test]
    fn a_call_that_begins_while_a_loopback_opens_fades_out_at_once() {
        let mut mix = CallMix::new(false);
        mix.share.app_left_out.store(false, Ordering::Relaxed);
        mix.plans(&[CallMix::OWN, CallMix::NEW], false);
        mix.mixes(5);
        mix.share.app_left_out.store(true, Ordering::Relaxed);
        mix.mixes(1);
        let (mut loudest, _) = mix.mixes(3);
        mix.opens(CallMix::NEW, 0.5);
        loudest.extend(mix.mixes(10).0);
        assert!(no_call(&loudest), "{loudest:?}");
        assert_eq!(mix.mixes(10).1, 0, "the new output's loopback");
    }

    /// What the whole system's mix hands on per wake over 2 s, as the
    /// quietest and loudest sample, while the source plays at 0.5 but for a
    /// pause in wakes 150 to 154. The endpoint is at `db`; its loopback comes
    /// at full level in the `muted` wakes, and Windows tells `late` wakes
    /// after. From wake 155 on process loopback gives only silence. An app
    /// left out plays at `call`, which only process loopback hears.
    fn mixed_around_a_mute(
        db: f32,
        muted: std::ops::Range<u64>,
        late: u64,
        call: f32,
    ) -> Vec<(f32, f32)> {
        const OWN: u32 = 7;
        let mute = Arc::new(AtomicBool::new(false));
        let endpoint = ComObject::new(SoftwareVolume {
            db,
            muted: Arc::clone(&mute),
        });
        let reader = LevelsReader {
            control: endpoint.to_interface(),
            levels: Arc::default(),
            frequency: 0,
        };
        reader.read(0);
        let mut lanes = MixLanes::new(0);
        let [own, heard] = [OWN, ENDPOINT_KEY].map(|pid| {
            let levels = (pid == ENDPOINT_KEY).then(|| Arc::clone(&reader.levels));
            let (lane, level) = fake_lane(pid, levels);
            assert!(lanes.adopt(lane, 0).is_ok());
            level
        });
        let mut leveler = EndpointLeveler::default();
        let mut mixed = Vec::new();
        for wake in 0..200 {
            let now = (wake + 1) * WAKE_HNS;
            let source = if (150..155).contains(&wake) { 0.0 } else { 0.5 };
            let volume = if muted.contains(&wake) { 0.0 } else { db };
            own.set(if wake < 155 { source + call } else { 0.0 });
            heard.set(source * 10_f32.powf(volume / 20.0));
            let told = wake >= late && muted.contains(&(wake - late));
            if told != mute.swap(told, Ordering::Relaxed) {
                reader.read(now);
            }
            let own_alone = leveler.level(&mut lanes, |lane| lane.levels.as_deref(), call > 0.0);
            lanes.select(OWN, own_alone, ENDPOINT_KEY, 0);
            let mut range = (f32::MAX, f32::MIN);
            let mut sink = |out: &[f32], frames: usize, _: &[bool]| {
                for &sample in &out[..frames * 2] {
                    range = (range.0.min(sample), range.1.max(sample));
                }
            };
            lanes
                .read(now, &mut sink, &mut |_| panic!("no stream fails"))
                .unwrap();
            mixed.push(range);
        }
        mixed
    }

    // covers: S480
    #[test]
    fn an_unmuted_output_comes_back_at_one_level() {
        // About 70 % and 20 % of Windows' slider, and one past the floor.
        for db in [-5.41, -24.0, -50.0] {
            for late in 0..3 {
                for muted in [0..80, 40..80] {
                    let case = format!("{db} dB, muted in {muted:?}, told {late} wakes late");
                    let mixed = mixed_around_a_mute(db, muted, late, 0.0);
                    for wake in (60..150).chain(160..200) {
                        let (low, high) = mixed[wake];
                        assert!(
                            low > 0.499 && high < 0.501 || db < UNDO_FLOOR_DB && wake >= 155,
                            "{case}: {low} to {high} at wake {wake}"
                        );
                    }
                }
            }
        }
    }

    /// How long the fake Windows audio hangs before it answers again.
    const HANG: Duration = Duration::from_secs(3);

    /// How long a test waits for an answer.
    const TIMEOUT: Duration = Duration::from_millis(200);

    /// How long a real input device gets to deliver its first frames.
    const FIRST_FRAMES: Duration = Duration::from_secs(1);

    /// Captures each of this PC's input devices into a ring nothing plays,
    /// until Windows delivers frames (silent ones count: a muted microphone
    /// still delivers). Ignored by default since it needs Windows audio;
    /// run it on a PC with `cargo test real_inputs -- --ignored --nocapture`.
    #[test]
    #[ignore = "captures the PC's own input devices"]
    fn real_inputs_are_captured_into_the_ring() {
        use crate::audio::backend::SourceId;
        use crate::audio::capture::input_sources;

        let inputs = input_sources(super::super::devices::capture_endpoints().expect("listed"));
        if inputs.is_empty() {
            println!("skipped: this PC has no input device");
            return;
        }
        for input in inputs {
            let SourceId::Input { endpoint_id } = input.id else {
                unreachable!("only input devices are listed");
            };
            let ring = Ring::for_rate(SESSION_RATE).expect("a ring");
            let writer = ring.writer().expect("the only writer");
            let (_control, processor) = audiosync_core::eq::equalizer();
            let capture = start(
                CaptureTarget::Input {
                    endpoint_id: endpoint_id.clone(),
                    pair: 0,
                },
                writer,
                processor,
                Feeds::default(),
            )
            .unwrap_or_else(|error| panic!("{} didn't start: {error}", input.name));
            let started = Instant::now();
            while capture.frames_captured() == 0 && started.elapsed() < FIRST_FRAMES {
                thread::sleep(Duration::from_millis(20));
            }
            println!(
                "{}: {:?}, {} frames captured in {:?}, {} written",
                input.name,
                capture.setup(),
                capture.frames_captured(),
                started.elapsed(),
                ring.frames_written()
            );
            assert_eq!(capture.state(), CaptureState::Running);
            assert!(
                capture.frames_captured() > 0,
                "{} delivered no frames within {FIRST_FRAMES:?}",
                input.name
            );
        }
    }

    #[test]
    fn a_mix_that_stops_while_an_app_opens_tries_no_other_app() {
        let share = MixShare::<LoopbackLane>::new(0).expect("a share");
        share.plan.set(&[1, 2, 3]);
        let mut tried = Vec::new();
        opener(
            &share,
            |pid| {
                tried.push(pid);
                // The mix stops while Windows audio hangs in this open.
                share.quit.store(true, Ordering::Release);
                Err(BackendError::NotResponding)
            },
            || 0,
        );
        assert_eq!(tried, [1]);
    }

    #[test]
    fn a_full_retired_mailbox_never_frees_a_lane_on_the_mix_thread() {
        struct Lane(Arc<AtomicBool>);
        impl Drop for Lane {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let waiting = Box::into_raw(Box::new(Lane(Arc::new(AtomicBool::new(false)))));
        let retired = [AtomicPtr::new(waiting)];
        let freed = Arc::new(AtomicBool::new(false));
        retire(&retired, Box::new(Lane(Arc::clone(&freed))));
        assert!(!freed.load(Ordering::Relaxed), "freed on the mix thread");
        // SAFETY: `waiting` came from `Box::into_raw` above and nothing took it.
        drop(unsafe { Box::from_raw(waiting) });
    }

    #[test]
    fn a_capture_thread_that_hangs_stopping_its_stream_doesnt_hold_quitting() {
        static STUCK: StuckThreads = StuckThreads::new();
        let ring = Ring::for_rate(SESSION_RATE).expect("a ring");
        let writer = ring.writer().expect("the only writer");
        let stop = Arc::new(Event::manual_reset().expect("an event"));
        let (answer, hung) = mpsc::channel::<()>();
        let (stopped, done) = mpsc::channel();
        let (mut thread, ()) = {
            let stop = Arc::clone(&stop);
            spawn_worker_within("audiosync-test", READY_TIMEOUT, &STUCK, move |ready| {
                // The thread owns the ring's writer, as the real one does.
                let _writer = writer;
                if ready.ok(()) {
                    // SAFETY: waits on an event that outlives this thread's
                    // use of it.
                    unsafe { WaitForSingleObject(stop.raw(), INFINITE) };
                    // Stopping the stream hangs until Windows audio answers.
                    let _ = hung.recv();
                    let _ = stopped.send(());
                }
            })
            .expect("it starts")
        };
        thread.set_timeout(TIMEOUT);
        let capture = LoopbackCapture {
            stop,
            failure: Arc::new(AtomicI32::new(0)),
            ended: Arc::new(AtomicBool::new(false)),
            counters: Arc::new(CaptureCounters::default()),
            thread,
            sources: Vec::new(),
            watch_refused: None,
            mix: None,
            mix_pids: Vec::new(),
            ready: Vec::new(),
            setup: CAPTURE_ATTEMPTS[0],
            call: "process loopback capture",
            input: false,
        };
        let answers = thread::spawn(move || {
            thread::sleep(HANG);
            drop(answer);
        });
        let started = Instant::now();
        drop(capture);
        let waited = started.elapsed();
        assert!(waited < HANG / 2, "the drop waited {waited:?}");
        assert!(STUCK.any(), "the thread counts as stuck");
        // Once Windows audio answers, the thread still stops its stream, and
        // ends.
        assert_eq!(done.recv_timeout(HANG * 3), Ok(()));
        assert!(STUCK.none_within(HANG), "the thread ends");
        answers.join().expect("the answer comes");
    }

    // covers: S134
    // Only its stop-before-free part: Windows never resets the ring and has
    // no FIFO writer.
    #[test]
    fn dropping_a_capture_stops_its_stream_before_the_ring_can_go() {
        static STUCK: StuckThreads = StuckThreads::new();
        let ring = Ring::for_rate(SESSION_RATE).expect("a ring");
        let writer = ring.writer().expect("the only writer");
        let stop = Arc::new(Event::manual_reset().expect("an event"));
        let (stopped, stream_stopped) = mpsc::channel();
        let (thread, ()) = {
            let stop = Arc::clone(&stop);
            spawn_worker_within("audiosync-test", READY_TIMEOUT, &STUCK, move |ready| {
                if ready.ok(()) {
                    // SAFETY: waits on an event that outlives this thread's
                    // use of it.
                    unsafe { WaitForSingleObject(stop.raw(), INFINITE) };
                    // Stopping the stream takes a moment, so a drop that
                    // doesn't wait for it returns first.
                    thread::sleep(Duration::from_millis(20));
                    drop(writer);
                    let _ = stopped.send(());
                }
            })
            .expect("it starts")
        };
        let capture = LoopbackCapture {
            stop,
            failure: Arc::new(AtomicI32::new(0)),
            ended: Arc::new(AtomicBool::new(false)),
            counters: Arc::new(CaptureCounters::default()),
            thread,
            sources: Vec::new(),
            watch_refused: None,
            mix: None,
            mix_pids: Vec::new(),
            ready: Vec::new(),
            setup: CAPTURE_ATTEMPTS[0],
            call: "process loopback capture",
            input: false,
        };
        drop(capture);
        assert_eq!(
            stream_stopped.try_recv(),
            Ok(()),
            "the stream stopped before the drop returned"
        );
        assert_eq!(
            Arc::strong_count(&ring),
            1,
            "only the owner holds the ring, so freeing it frees nothing the thread uses"
        );
        assert!(!STUCK.any());
    }

    fn microphone() -> CaptureTarget {
        CaptureTarget::Input {
            endpoint_id: "{0.0.1.00000000}.{mic}".to_owned(),
            pair: 0,
        }
    }

    // covers: S333
    #[test]
    fn an_input_held_exclusively_is_busy_at_initialize_and_at_start() {
        use windows::Win32::Media::Audio::AUDCLNT_E_DEVICE_IN_USE;
        for call in ["IAudioClient::Initialize", "IAudioClient::Start"] {
            assert_eq!(
                capture_error(&microphone(), call, AUDCLNT_E_DEVICE_IN_USE),
                BackendError::DeviceBusy,
                "{call}"
            );
        }
    }

    // covers: S333
    #[test]
    fn an_input_whose_device_went_away_is_gone_at_initialize() {
        use windows::Win32::Media::Audio::AUDCLNT_E_DEVICE_INVALIDATED;
        assert_eq!(
            capture_error(
                &microphone(),
                "IAudioClient::Initialize",
                AUDCLNT_E_DEVICE_INVALIDATED
            ),
            BackendError::DeviceGone
        );
    }

    // covers: S333
    #[test]
    fn a_mix_lane_whose_device_went_away_is_gone_at_start() {
        use windows::Win32::Media::Audio::AUDCLNT_E_DEVICE_INVALIDATED;
        let lane = CaptureTarget::Loopback(Activation {
            mode: LoopbackMode::IncludeTree,
            target_pid: 4,
        });
        assert_eq!(
            lane_start_error(&lane, AUDCLNT_E_DEVICE_INVALIDATED),
            BackendError::DeviceGone
        );
    }

    // covers: S333
    #[test]
    fn a_capture_whose_device_went_away_after_initialize_is_gone() {
        use windows::Win32::Media::Audio::AUDCLNT_E_DEVICE_INVALIDATED;
        let app = CaptureTarget::Loopback(Activation {
            mode: LoopbackMode::IncludeTree,
            target_pid: 4,
        });
        for call in ["IAudioClient::SetEventHandle", "IAudioClient::GetService"] {
            assert_eq!(
                finish_error(&app, call, AUDCLNT_E_DEVICE_INVALIDATED),
                BackendError::DeviceGone,
                "{call}"
            );
        }
    }

    // covers: S333, S141
    #[test]
    fn an_input_blocked_by_privacy_settings_stays_microphone_blocked() {
        use windows::Win32::Foundation::E_ACCESSDENIED;
        for call in ["IAudioClient::Initialize", "IAudioClient::Start"] {
            assert_eq!(
                capture_error(&microphone(), call, E_ACCESSDENIED),
                BackendError::MicrophoneBlocked,
                "{call}"
            );
        }
    }

    // covers: S355
    #[test]
    fn a_hands_free_input_is_refused_even_when_saved() {
        use crate::audio::outputs::HANDS_FREE_ENUMERATOR;
        use windows::Win32::Media::Audio::DEVICE_STATE_UNPLUGGED;
        assert_eq!(input_refusal(DEVICE_STATE_ACTIVE, Some("USB")), None);
        assert_eq!(input_refusal(DEVICE_STATE_ACTIVE, None), None);
        assert_eq!(
            input_refusal(DEVICE_STATE_ACTIVE, Some(HANDS_FREE_ENUMERATOR)),
            Some(BackendError::InputHandsFree)
        );
        assert_eq!(
            input_refusal(DEVICE_STATE_UNPLUGGED, Some("USB")),
            Some(BackendError::InputGone)
        );
    }

    // covers: S329, S355
    #[test]
    fn a_quiet_input_stops_at_2_s_and_a_quiet_loopback_fills_silence_past_it() {
        const PACKET_HNS: u64 = 10 * HNS_PER_MS as u64;
        const SECOND_HNS: u64 = 1_000 * HNS_PER_MS as u64;
        // A fake endpoint: 10 ms packets for 1 s, then none, a wake every 10 ms.
        for input in [true, false] {
            let mut gaps = GapFill::new(SESSION_RATE);
            let mut quiet = Quiet::new(input);
            let mut now = SECOND_HNS;
            while now < 2 * SECOND_HNS {
                gaps.packet(now, 480, false);
                now += PACKET_HNS;
                assert_eq!(after_drain(&mut gaps, &mut quiet, 1, now), Ok(0));
            }
            let last_packet = now;
            let mut filled = 0;
            let mut stopped = None;
            while now < last_packet + 3 * SECOND_HNS {
                now += PACKET_HNS;
                match after_drain(&mut gaps, &mut quiet, 0, now) {
                    Ok(fill) => filled += fill,
                    Err(code) => {
                        stopped = Some((now - last_packet, code));
                        break;
                    }
                }
            }
            if input {
                let (after, code) = stopped.expect("a quiet input is stopped");
                assert_eq!(after, 2 * SECOND_HNS, "2 s after its last packet");
                assert_eq!(
                    failure_error(true, "input device capture", code),
                    BackendError::DeviceGone,
                    "so it takes S329's tries"
                );
            } else {
                assert_eq!(stopped, None, "a quiet loopback is never stopped");
                assert!(filled > 2 * SESSION_RATE as usize, "{filled} frames filled");
            }
        }
        // A slow start: no packet for 3 s from the open never stops an input.
        let mut gaps = GapFill::new(SESSION_RATE);
        let mut quiet = Quiet::new(true);
        for wake in 1..=300 {
            let now = SECOND_HNS + wake * PACKET_HNS;
            assert!(after_drain(&mut gaps, &mut quiet, 0, now).is_ok(), "{now}");
        }
    }

    #[test]
    fn a_timed_out_activation_carries_the_windows_timeout_code() {
        use windows::Win32::Foundation::ERROR_TIMEOUT;
        assert_eq!(TIMED_OUT, HRESULT::from_win32(ERROR_TIMEOUT.0).0);
    }

    #[test]
    fn activation_args_never_clear_their_variant() {
        // The `windows` crate's PROPVARIANT clears itself on drop, and
        // clearing a VT_BLOB frees the blob with CoTaskMemFree. The blob is
        // the parameters inside the same allocation, so a drop would free
        // Rust's allocation behind its back: a heap corruption.
        assert!(!std::mem::needs_drop::<ActivationArgs>());
    }
}
