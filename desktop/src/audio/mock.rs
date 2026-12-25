//! An in-memory driver, and the backend over it: for tests of the backend
//! logic and of the UI's adapter over it.
//!
//! [`MockBackend`] is the real [`Controller`] over a [`MockDriver`] that
//! keeps a pretend list of processes, audio sessions and outputs. Nothing
//! plays: a started output only records that it started. Methods on
//! [`MockBackend`] change the pretend world the way Windows would (an output
//! or input device is unplugged, an app quits, a device refuses to start),
//! and the next
//! [`AudioBackend::poll`](super::backend::AudioBackend::poll) reports it.
//!
//! For the double-audio check, each mock output has a mute, a volume and the
//! processes with an active session on it; an output AudioSync plays to has
//! an active session of AudioSync's own, as on Windows.
//!
//! The same mute and volume are each output's own volume in Windows, which
//! the backend follows for the outputs that are on (spec S192 to S202): the
//! mock records which outputs have a change listener and every write, and a
//! change made through [`MockBackend`] notifies a followed output, as Windows
//! does.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use audiosync_core::eq::EqProcessor;
use audiosync_core::policy::system_volume::{Level, Lower, master_for_gain, position_db};
use audiosync_core::reader::Reader;
use audiosync_core::render::{Renderer, RendererControl};
use audiosync_core::ring::{Ring, RingWriter};
use audiosync_core::volume::SharedGain;

use super::SESSION_RATE;
use super::backend::{BackendError, OutputKind, UNKNOWN_DEVICE_NAME};
use super::capture::{
    CAPTURE_ATTEMPTS, CaptureAttempt, CaptureTarget, Feeds, LoopbackMode, NameReader, SystemRoute,
};
use super::controller::{
    CaptureHandle, CaptureState, Controller, Driver, FEED_FADE, MasterReading, PowerNotice,
    RendererHandle, VolumeChange,
};
use super::outputs::{
    DeviceTraits, Endpoint, EndpointProperties, EndpointReading, Listing, RenderFormat,
    StreamSetup, list_endpoints,
};
use super::pipewire::graph::{self, Balance};
use super::process::{ProcessEntry, ProcessTable};
use super::render::{Stall, StallSlot};
use super::routing::{EndpointAudio, EndpointVolume};
use super::test_cells::SyncRefCell;

/// AudioSync's process ID in the mock.
pub const MOCK_OWN_PID: u32 = 1000;

/// How every mock output says its stream is set up: stereo float at 48 kHz,
/// with a 20 ms buffer.
pub const MOCK_STREAM: StreamSetup = StreamSetup {
    format: RenderFormat {
        rate: 48_000,
        channels: 2,
        channel_mask: 0x3,
        convert: false,
    },
    buffer_frames: 960,
};

/// The mock's Explorer, which started AudioSync and every mock app.
const EXPLORER_PID: u32 = 900;

/// `E_ACCESSDENIED`: what Windows answers when a process running as
/// administrator is opened for a wait.
const ACCESS_DENIED: i32 = 0x8007_0005_u32 as i32;

/// The lowest level above 0 of a mock output, in dB.
const MOCK_LOWEST_DB: f64 = -65.25;

/// How a mock output starts: unmuted, at full volume.
const FULL_VOLUME: EndpointVolume = EndpointVolume {
    muted: false,
    level: 1.0,
    hands_free: false,
};

/// A write to an output's own volume, as the mock driver records it.
#[derive(Clone, Debug, PartialEq)]
pub enum VolumeWrite {
    /// `SetMasterVolumeLevelScalar`, 0 to 1.
    Level { id: String, level: f32 },
    /// `SetMute(false)`.
    Unmute { id: String },
    /// `SetMute(true)`.
    Mute { id: String },
}

impl VolumeWrite {
    pub fn id(&self) -> &str {
        let (VolumeWrite::Level { id, .. } | VolumeWrite::Mute { id } | VolumeWrite::Unmute { id }) =
            self;
        id
    }
}

/// What the mock driver records of the outputs' own volumes: the outputs
/// with a change listener, and every write. Shared, so a test can still read
/// it once the backend is gone.
#[derive(Clone, Debug, Default)]
pub struct VolumeRecord(Arc<Mutex<Recorded>>);

#[derive(Debug, Default)]
struct Recorded {
    watched: BTreeSet<String>,
    writes: Vec<VolumeWrite>,
    /// The output of every read of an own volume, in order.
    reads: Vec<String>,
    /// How many of them came while an output played.
    reads_in_sound: usize,
}

impl VolumeRecord {
    /// The outputs with a change listener now, sorted.
    pub fn watched(&self) -> Vec<String> {
        self.lock().watched.iter().cloned().collect()
    }

    /// Every write so far, in order.
    pub fn writes(&self) -> Vec<VolumeWrite> {
        self.lock().writes.clone()
    }

    /// The output of every read so far, in order.
    pub fn reads(&self) -> Vec<String> {
        self.lock().reads.clone()
    }

    /// How many of them came while an output played.
    pub fn reads_in_sound(&self) -> usize {
        self.lock().reads_in_sound
    }

    fn lock(&self) -> MutexGuard<'_, Recorded> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

type Look = Box<dyn FnMut(&VolumeWrite) + Send>;

/// The outputs' own volumes, besides their mute and volume themselves.
#[derive(Default)]
struct DeviceVolumes {
    record: VolumeRecord,
    /// Called at every write, before it takes effect.
    look: Option<Look>,
    /// The followed outputs whose mute or volume changed since the backend
    /// last asked.
    changed: BTreeMap<String, bool>,
    /// The outputs' volumes read in dB too, so the master is the default
    /// output's (S493), on this curve: 60 log10 of the position, in steps of
    /// 0.75 down to -65.25.
    decibels: bool,
    /// The dB on that curve times this, as on a device whose own isn't it.
    bend: Option<f64>,
    /// How low that curve goes instead, in dB.
    lowest_db: Option<f64>,
    /// Writes change nothing and read back later, as PipeWire's.
    untagged: bool,
    /// Writes work but change nothing, as on a device that ignores them.
    ignore_writes: bool,
    /// Writes wait here until a test applies them, as PipeWire's and a slow
    /// driver's do.
    late: Option<Vec<(VolumeWrite, Vec<f32>, Duration)>>,
    /// The channels of the outputs with more than one volume, with the
    /// balance as the PipeWire driver keeps it.
    channels: BTreeMap<String, (Balance, Vec<f32>)>,
    /// Every level written lands on the next step of this many dB.
    step_db: BTreeMap<String, f64>,
    /// Writes fail with this error.
    write_error: Option<BackendError>,
    /// The outputs that refuse every write to their volume.
    refusing: BTreeSet<String>,
    /// Those that refuse only a mute or an unmute.
    refusing_mutes: BTreeSet<String>,
    /// The mutes don't read beside the levels in dB.
    hides_mutes: bool,
    /// Calls on the outputs' own volumes (listener registrations, reads and
    /// writes) don't answer in time, as while Windows audio hangs.
    stall: bool,
    /// Notifications wait in `held` until a test lets them through, as
    /// Windows' come some time after the change.
    hold: bool,
    held: BTreeMap<String, bool>,
}

/// What a mock capture shares with the driver.
struct CaptureLink {
    target: CaptureTarget,
    state: CaptureState,
    /// The ring writer, until the capture stops.
    writer: Option<RingWriter>,
    /// The processing half of the capture's equalizer.
    equalizer: EqProcessor,
    /// The network senders' feeds, until the capture stops.
    feeds: Feeds,
    /// A mix lacks the stream of one of its apps.
    missing: bool,
    /// How often a mix was moved onto new apps.
    retargets: u32,
    /// The endpoints a whole-system capture was routed to, in order.
    routes: Vec<Option<String>>,
    /// The apps on its endpoint the last route has heard on their own.
    players: Option<Vec<u32>>,
    /// The apps there it was last told to have their own streams open of.
    ready: Vec<u32>,
    /// The processes it was last told to leave out.
    left_out: Vec<u32>,
    /// The driver's log, for the routes.
    log: Option<Arc<SyncRefCell<Vec<String>>>>,
    /// How often it was told that an output's format changed.
    format_changes: u32,
    /// Whether it still hears its endpoint loopback after `route(None)`.
    unmoved: bool,
    /// The format it captures in.
    setup: CaptureAttempt,
    /// The error code its app's process refused a wait with, as an app
    /// running as administrator does (S327).
    watch_refused: Option<i32>,
    /// The processes that refuse a wait, for the apps a mix follows.
    unwatchable: BTreeSet<u32>,
    /// The level of the live AirPlay feed, while one runs.
    live: Option<f32>,
}

/// The error a wait on `target`'s apps is refused with. As on Windows, one
/// app of a mix that can't be waited for leaves the whole mix unwatched.
fn refused_watch(target: &CaptureTarget, unwatchable: &BTreeSet<u32>) -> Option<i32> {
    let refused = match target {
        CaptureTarget::Loopback(activation) => {
            activation.mode == LoopbackMode::IncludeTree
                && unwatchable.contains(&activation.target_pid)
        }
        CaptureTarget::Mix(activations) => activations
            .iter()
            .any(|activation| unwatchable.contains(&activation.target_pid)),
        CaptureTarget::Input { .. } => false,
    };
    refused.then_some(ACCESS_DENIED)
}

fn lock(link: &Mutex<CaptureLink>) -> std::sync::MutexGuard<'_, CaptureLink> {
    link.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A mock capture.
pub struct MockCapture {
    link: Arc<Mutex<CaptureLink>>,
}

impl CaptureHandle for MockCapture {
    fn state(&self) -> CaptureState {
        lock(&self.link).state.clone()
    }

    /// The first way a real capture tries, unless a test chose another.
    fn setup(&self) -> Option<CaptureAttempt> {
        Some(lock(&self.link).setup)
    }

    /// A mix follows its apps, as a real one does.
    fn retarget(&mut self, target: &CaptureTarget) -> bool {
        let mut link = lock(&self.link);
        if !matches!(
            (&link.target, target),
            (CaptureTarget::Mix(_), CaptureTarget::Mix(_))
        ) {
            return false;
        }
        link.target = target.clone();
        link.watch_refused = refused_watch(target, &link.unwatchable);
        link.retargets += 1;
        link.missing = false;
        true
    }

    fn holds_all(&self) -> bool {
        !lock(&self.link).missing
    }

    fn route(&mut self, route: Option<&SystemRoute>) {
        let endpoint = route.map(|route| route.endpoint.clone());
        let mut link = lock(&self.link);
        link.players = route.and_then(|route| route.players.clone());
        if link.routes.last() != Some(&endpoint) {
            if let Some(log) = &link.log {
                log.borrow_mut().push(format!("route {endpoint:?}"));
            }
            link.routes.push(endpoint);
        }
    }

    fn leave_out(&mut self, pids: &[u32]) {
        lock(&self.link).left_out = pids.to_vec();
    }

    fn make_ready(&mut self, players: &[u32]) {
        lock(&self.link).ready = players.to_vec();
    }

    fn format_changed(&mut self) {
        lock(&self.link).format_changes += 1;
    }

    fn left_route(&self) -> bool {
        !lock(&self.link).unmoved
    }

    fn watch_refused(&self) -> Option<i32> {
        lock(&self.link).watch_refused
    }
}

impl Drop for MockCapture {
    fn drop(&mut self) {
        let mut link = lock(&self.link);
        // A mock output's fade plays at once, so the capture ends at the stop
        // request; the FEED_FADE a real one delivers on (S189) is given here.
        if let (Some(level), Some(feed)) = (link.live, link.feeds.airplay.as_mut()) {
            let frames = (FEED_FADE.as_secs_f64() * f64::from(SESSION_RATE)) as usize;
            feed.push(&vec![level; frames * 2], frames, Instant::now());
        }
        link.writer = None;
        link.feeds = Feeds::default();
    }
}

/// A mock output. Its fade-out has played as soon as it was asked for,
/// unless the driver holds fades.
pub struct MockRenderer {
    ended: Arc<AtomicBool>,
    /// Set once the backend dropped it.
    dropped: Arc<AtomicBool>,
    faded: Arc<AtomicUsize>,
    quick_stops: Arc<[AtomicUsize; 2]>,
    /// While set, no fade-out has played yet.
    hold_fades: Arc<AtomicBool>,
    stop_requested: bool,
    stall: Arc<StallSlot>,
    /// How its stream was opened: in its device's format then.
    setup: StreamSetup,
    invalidated: Arc<AtomicBool>,
    parts: Arc<Mutex<StreamParts>>,
    on_stop: Option<fn()>,
}

impl Drop for MockRenderer {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Relaxed);
        release(&self.parts);
    }
}

/// What a mock stream renders with: what its renderer is made of until
/// [`MockBackend::render_output`] first renders it, then the renderer.
#[derive(Default)]
struct StreamParts {
    unstarted: Option<(Reader, RendererControl, Arc<SharedGain>)>,
    renderer: Option<Renderer>,
}

/// Lets a stream's renderer go as its render thread ends, so its start
/// lead leaves the session lead (S208).
fn release(parts: &Mutex<StreamParts>) {
    *parts.lock().unwrap_or_else(PoisonError::into_inner) = StreamParts::default();
}

/// What the driver keeps of each output started.
struct RendererLink {
    id: String,
    /// The ring its reader reads.
    ring: Arc<Ring>,
    parts: Arc<Mutex<StreamParts>>,
    ended: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
    stall: Arc<StallSlot>,
    /// The format its stream was opened in.
    format: RenderFormat,
    /// Set when its audio session says it was disconnected.
    invalidated: Arc<AtomicBool>,
}

impl RendererLink {
    /// Whether it still plays: neither ended by itself nor dropped.
    fn plays(&self) -> bool {
        !self.ended.load(Ordering::Relaxed) && !self.dropped.load(Ordering::Relaxed)
    }

    /// Runs `f` on its renderer, made as its first render needs it; not
    /// once its stream ended or was dropped.
    fn with_renderer(&self, f: impl FnOnce(&mut Renderer)) {
        let mut parts = self.parts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((reader, control, gain)) = parts.unstarted.take() {
            let channels = usize::from(self.format.channels);
            parts.renderer = Renderer::new(
                reader,
                &control,
                gain,
                SESSION_RATE,
                self.format.rate,
                channels,
            )
            .ok();
        }
        if let Some(renderer) = parts.renderer.as_mut() {
            f(renderer);
        }
    }

    /// Ends its stream as its render thread would.
    fn end(&self) {
        self.ended.store(true, Ordering::Relaxed);
        release(&self.parts);
    }
}

impl RendererHandle for MockRenderer {
    fn request_stop(&mut self) {
        if !self.stop_requested {
            self.stop_requested = true;
            self.faded.fetch_add(1, Ordering::Relaxed);
            if let Some(on_stop) = self.on_stop {
                on_stop();
            }
        }
    }

    fn request_quick_stop(&mut self, at_once: bool) {
        self.quick_stops[usize::from(at_once)].fetch_add(1, Ordering::Relaxed);
        self.request_stop();
    }

    fn has_ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }

    fn is_faded(&self) -> bool {
        self.has_ended() || (self.stop_requested && !self.hold_fades.load(Ordering::Relaxed))
    }

    fn setup(&self) -> Option<StreamSetup> {
        Some(self.setup)
    }

    fn stall(&self) -> Option<Stall> {
        self.stall.get()
    }

    fn invalidated(&self) -> bool {
        self.invalidated.load(Ordering::Relaxed)
    }
}

/// The pretend world of the mock.
pub struct MockDriver {
    processes: Vec<ProcessEntry>,
    session_pids: Vec<u32>,
    window_pids: Vec<u32>,
    app_names: BTreeMap<u32, String>,
    outputs: Vec<Endpoint>,
    /// Connected outputs the listing leaves out, as PipeWire's does
    /// AudioSync's own sink.
    unlisted: BTreeSet<String>,
    /// The active capture endpoints, as Windows would describe them.
    inputs: Vec<EndpointReading>,
    inputs_error: Option<BackendError>,
    /// Endpoints as Windows would describe them, which go through the
    /// listing's own rules.
    readings: Vec<EndpointReading>,
    changed: bool,
    listing_error: Option<BackendError>,
    session_error: Option<BackendError>,
    output_errors: BTreeMap<String, BackendError>,
    /// The mix formats of the outputs whose device isn't in
    /// [`MOCK_STREAM`]'s format.
    output_formats: BTreeMap<String, RenderFormat>,
    /// The outputs whose device format Windows said changed, not yet taken.
    format_notices: Vec<String>,
    /// Whether the format reads don't answer in time.
    formats_hang: bool,
    /// The device periods, in device frames, the next stream on each output
    /// publishes its start lead for as it opens (S208).
    periods: BTreeMap<String, usize>,
    capture_error: Option<BackendError>,
    /// The error only the next capture start fails with.
    next_capture_error: Option<BackendError>,
    /// The error the capture start after the next one fails with.
    later_capture_error: Option<BackendError>,
    /// The format the next captures start in.
    capture_setup: CaptureAttempt,
    /// The processes that can't be opened to wait for their exit.
    unwatchable: BTreeSet<u32>,
    /// The creation time of the process started last.
    last_created: u64,
    capture: Option<Arc<Mutex<CaptureLink>>>,
    /// Every output started that hasn't ended by itself.
    renderers: Vec<RendererLink>,
    /// The processes with an active audio session on each output, besides
    /// AudioSync's own, by endpoint ID.
    active_sessions: BTreeMap<String, Vec<u32>>,
    /// The processes with an active stream from an input (S485).
    listening: Vec<u32>,
    /// The process that opens such a stream right after the next reading.
    listens_next: Option<u32>,
    /// The sink each process's streams were last pointed at, as on Linux;
    /// `None` on a driver that points none (S487).
    pointed: Option<BTreeMap<u32, String>>,
    /// The mute and volume of the outputs set otherwise than unmuted at full
    /// volume; `None` when they can't be read.
    volumes: BTreeMap<String, Option<EndpointVolume>>,
    /// The listeners, notifications and writes of the outputs' own volumes.
    device_volumes: DeviceVolumes,
    endpoint_audio_error: Option<BackendError>,
    /// An audio session was created since the controller last asked.
    new_sessions: bool,
    faded: Arc<AtomicUsize>,
    quick_stops: Arc<[AtomicUsize; 2]>,
    hold_fades: Arc<AtomicBool>,
    captures_started: Vec<CaptureTarget>,
    /// A log shared with other fakes, so a test sees what came first.
    capture_log: Option<Arc<SyncRefCell<Vec<String>>>>,
    renderers_started: Vec<String>,
    start_gains: Vec<(String, f32)>,
    /// Every capture start asked for, refused ones included.
    capture_attempts: usize,
    /// Windows' suspend and resume notices not yet taken.
    power_notices: Vec<PowerNotice>,
    /// The system clock: it stands still between polls unless a test moves
    /// it, as across a sleep.
    wall_clock: SystemTime,
    /// The clock that stands still while the PC sleeps.
    awake_clock: Duration,
    /// How far the system clock moves while an output start that doesn't
    /// answer holds the caller.
    hang_cost: Duration,
    /// How long each capture start holds the caller, as Windows' does.
    capture_wait: Duration,
    /// Runs as each output is asked to stop.
    output_stop_hook: Option<fn()>,
    /// The endpoint ID of every output start asked for, refused ones
    /// included.
    renderer_attempts: Vec<String>,
}

impl Default for MockDriver {
    fn default() -> Self {
        MockDriver::new()
    }
}

impl MockDriver {
    /// No app and no output; AudioSync runs as [`MOCK_OWN_PID`], started by
    /// Explorer.
    pub fn new() -> MockDriver {
        MockDriver {
            processes: vec![
                ProcessEntry {
                    pid: EXPLORER_PID,
                    parent_pid: 4,
                    created: Some(1),
                    executable: "explorer.exe".to_owned(),
                },
                ProcessEntry {
                    pid: MOCK_OWN_PID,
                    parent_pid: EXPLORER_PID,
                    created: Some(2),
                    executable: "audiosync.exe".to_owned(),
                },
            ],
            session_pids: Vec::new(),
            window_pids: Vec::new(),
            app_names: BTreeMap::new(),
            outputs: Vec::new(),
            unlisted: BTreeSet::new(),
            inputs: Vec::new(),
            inputs_error: None,
            readings: Vec::new(),
            changed: false,
            listing_error: None,
            session_error: None,
            output_errors: BTreeMap::new(),
            output_formats: BTreeMap::new(),
            format_notices: Vec::new(),
            formats_hang: false,
            periods: BTreeMap::new(),
            capture_error: None,
            next_capture_error: None,
            later_capture_error: None,
            capture_setup: CAPTURE_ATTEMPTS[0],
            unwatchable: BTreeSet::new(),
            last_created: 0,
            capture: None,
            renderers: Vec::new(),
            active_sessions: BTreeMap::new(),
            listening: Vec::new(),
            listens_next: None,
            pointed: None,
            volumes: BTreeMap::new(),
            device_volumes: DeviceVolumes::default(),
            endpoint_audio_error: None,
            new_sessions: false,
            faded: Arc::new(AtomicUsize::new(0)),
            quick_stops: Arc::default(),
            hold_fades: Arc::new(AtomicBool::new(false)),
            captures_started: Vec::new(),
            capture_log: None,
            renderers_started: Vec::new(),
            start_gains: Vec::new(),
            capture_attempts: 0,
            renderer_attempts: Vec::new(),
            power_notices: Vec::new(),
            wall_clock: SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
            awake_clock: Duration::ZERO,
            hang_cost: Duration::ZERO,
            capture_wait: Duration::ZERO,
            output_stop_hook: None,
        }
    }

    /// Every capture started, in order.
    pub fn captures_started(&self) -> &[CaptureTarget] {
        &self.captures_started
    }

    /// What the running capture takes in now, a mix's apps as it follows
    /// them.
    pub fn capture_target(&self) -> Option<CaptureTarget> {
        self.capture.as_ref().map(|link| lock(link).target.clone())
    }

    /// The running mix loses the stream of one of its apps, as when its
    /// loopback fails to open.
    pub fn lose_mix_stream(&self) {
        if let Some(link) = &self.capture {
            lock(link).missing = true;
        }
    }

    /// The endpoints the running whole-system capture was routed to, each
    /// change once.
    #[cfg(windows)]
    pub fn capture_routes(&self) -> Vec<Option<String>> {
        self.capture
            .as_ref()
            .map_or_else(Vec::new, |link| lock(link).routes.clone())
    }

    /// The apps on its endpoint the running capture's last route has heard
    /// on their own.
    #[cfg(windows)]
    pub fn capture_players(&self) -> Option<Vec<u32>> {
        self.capture
            .as_ref()
            .and_then(|link| lock(link).players.clone())
    }

    /// The apps whose own streams the running capture has open, unheard.
    #[cfg(windows)]
    pub fn capture_ready(&self) -> Vec<u32> {
        self.capture
            .as_ref()
            .map_or_else(Vec::new, |link| lock(link).ready.clone())
    }

    /// Keeps the running capture on its endpoint loopback after it is
    /// routed away, while `hold`.
    #[cfg(windows)]
    pub fn hold_capture_move(&self, hold: bool) {
        if let Some(link) = &self.capture {
            lock(link).unmoved = hold;
        }
    }

    /// How often the running capture was told that an output's format
    /// changed.
    pub fn capture_format_changes(&self) -> u32 {
        self.capture
            .as_ref()
            .map_or(0, |link| lock(link).format_changes)
    }

    /// The processes the running capture was last told to leave out.
    pub fn capture_left_out(&self) -> Vec<u32> {
        self.capture
            .as_ref()
            .map_or_else(Vec::new, |link| lock(link).left_out.clone())
    }

    /// How often the running mix was moved onto new apps.
    pub fn capture_retargets(&self) -> u32 {
        self.capture.as_ref().map_or(0, |link| lock(link).retargets)
    }

    /// Whether the running capture feeds the AirPlay sender.
    pub fn capture_feeds_airplay(&self) -> bool {
        self.capture
            .as_ref()
            .is_some_and(|link| lock(link).feeds.airplay.is_some())
    }

    /// Whether the running capture feeds the Google Cast sender.
    pub fn capture_feeds_cast(&self) -> bool {
        self.capture
            .as_ref()
            .is_some_and(|link| lock(link).feeds.cast.is_some())
    }

    /// The endpoint ID of every output started, in order.
    pub fn renderers_started(&self) -> &[String] {
        &self.renderers_started
    }

    /// The endpoint ID and gain of every output started, in order: a real
    /// render thread plays its first period at that gain.
    pub fn start_gains(&self) -> &[(String, f32)] {
        &self.start_gains
    }

    /// How many capture starts were asked for, refused ones included.
    pub fn capture_attempts(&self) -> usize {
        self.capture_attempts
    }

    /// How many starts of output `id` were asked for, refused ones included.
    pub fn renderer_attempts(&self, id: &str) -> usize {
        self.renderer_attempts
            .iter()
            .filter(|attempt| *attempt == id)
            .count()
    }

    /// How many outputs were asked to fade out and stop.
    pub fn renderers_faded(&self) -> usize {
        self.faded.load(Ordering::Relaxed)
    }

    /// How many of them because the original takes over there, `at_once` or
    /// behind what the device still holds (S524).
    pub fn quick_stops(&self, at_once: bool) -> usize {
        self.quick_stops[usize::from(at_once)].load(Ordering::Relaxed)
    }

    /// While `hold` is set, the outputs asked to fade out haven't played
    /// their fades yet, so the backend keeps them running.
    pub fn hold_fades(&self, hold: bool) {
        self.hold_fades.store(hold, Ordering::Relaxed);
    }

    /// How many outputs started are still running: neither ended by
    /// themselves nor dropped by the backend.
    pub fn renderers_running(&self) -> usize {
        self.renderers
            .iter()
            .filter(|renderer| renderer.plays())
            .count()
    }

    /// The ring the running capture writes.
    pub fn capture_ring(&self) -> Option<Arc<Ring>> {
        self.capture.as_ref().and_then(|link| {
            lock(link)
                .writer
                .as_ref()
                .map(|writer| Arc::clone(writer.ring()))
        })
    }

    /// The endpoint ID and the ring read of every output still running, in
    /// start order.
    pub fn renderer_rings(&self) -> Vec<(String, Arc<Ring>)> {
        self.renderers
            .iter()
            .filter(|renderer| renderer.plays())
            .map(|renderer| (renderer.id.clone(), Arc::clone(&renderer.ring)))
            .collect()
    }

    /// Whether the last capture started still runs.
    pub fn capture_running(&self) -> bool {
        self.capture
            .as_ref()
            .is_some_and(|link| lock(link).writer.is_some())
    }

    fn end_renderers_of(&mut self, id: &str) {
        for renderer in &self.renderers {
            if renderer.id == id {
                renderer.end();
            }
        }
    }

    /// The mute and volume of output `id`.
    fn volume_of(&self, id: &str) -> Option<EndpointVolume> {
        self.volumes.get(id).copied().unwrap_or(Some(FULL_VOLUME))
    }

    /// The mix format of output `id`'s device.
    fn device_format(&self, id: &str) -> RenderFormat {
        self.output_formats
            .get(id)
            .copied()
            .unwrap_or(MOCK_STREAM.format)
    }

    fn is_connected(&self, id: &str) -> bool {
        self.outputs.iter().any(|output| output.id == id)
    }

    /// Output `id`'s mute or volume changed: Windows notifies its listener,
    /// now or once a test lets held notifications through.
    fn notify_volume(&mut self, id: &str, own: bool) {
        if self.device_volumes.record.lock().watched.contains(id) {
            let volumes = &mut self.device_volumes;
            let queue = if volumes.hold {
                &mut volumes.held
            } else {
                &mut volumes.changed
            };
            *queue.entry(id.to_owned()).or_insert(true) &= own && !volumes.untagged;
        }
    }

    /// Records a write to output `id`'s own volume, and makes it unless the
    /// writes fail or are ignored.
    fn write_volume(&mut self, write: VolumeWrite) -> Result<(), BackendError> {
        let id = write.id().to_owned();
        if let Some(look) = &mut self.device_volumes.look {
            look(&write);
        }
        self.device_volumes.record.lock().writes.push(write.clone());
        if self.device_volumes.stall {
            return Err(BackendError::NotResponding);
        }
        if let Some(error) = &self.device_volumes.write_error {
            return Err(error.clone());
        }
        if !self.is_connected(&id) {
            return Err(BackendError::DeviceGone);
        }
        let refuses_mutes = self.device_volumes.refusing_mutes.contains(&id);
        if self.device_volumes.refusing.contains(&id)
            || (refuses_mutes && !matches!(write, VolumeWrite::Level { .. }))
        {
            return Err(BackendError::DeviceBusy);
        }
        let now = self.channel_clock();
        let sent = self.awake_clock;
        let volumes = &mut self.device_volumes;
        let channels = match (&write, volumes.channels.get_mut(&id)) {
            (VolumeWrite::Level { level, .. }, Some((balance, _))) => balance.write(*level, now),
            _ => Vec::new(),
        };
        if let Some(late) = &mut volumes.late {
            late.push((write, channels, sent));
        } else if !volumes.ignore_writes {
            self.apply_write(&write, &channels);
        }
        Ok(())
    }

    fn channel_clock(&self) -> std::time::Instant {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        *START.get_or_init(std::time::Instant::now) + self.awake_clock
    }

    /// A level as the device takes it.
    fn rounded(&self, id: &str, level: f32) -> f32 {
        match self.device_volumes.step_db.get(id) {
            Some(step) if level > 0.0 => {
                let db = position_db(f64::from(level) * 100.0);
                10f64.powf((db / step).round() * step / 60.0).min(1.0) as f32
            }
            _ => level,
        }
    }

    fn apply_write(&mut self, write: &VolumeWrite, channels: &[f32]) {
        let (id, level, muted) = match write {
            VolumeWrite::Level { id, level } => (id, Some(*level), None),
            VolumeWrite::Mute { id } => (id, None, Some(true)),
            VolumeWrite::Unmute { id } => (id, None, Some(false)),
        };
        let mut level = level.map(|level| self.rounded(id, level));
        if !channels.is_empty() {
            let taken: Vec<f32> = channels
                .iter()
                .map(|channel| self.rounded(id, channel.cbrt()).powi(3))
                .collect();
            level = Some(graph::endpoint_volume(false, &taken).level);
            let at = self.channel_clock();
            if let Some((balance, now)) = self.device_volumes.channels.get_mut(id) {
                balance.seen(&taken, at);
                *now = taken;
            }
        }
        let now = self.volume_of(id);
        let volume = EndpointVolume {
            muted: muted.unwrap_or(now.is_some_and(|now| now.muted)),
            level: level.unwrap_or(now.map_or(1.0, |now| now.level)),
            hands_free: now.is_some_and(|now| now.hands_free),
        };
        self.volumes.insert(id.clone(), Some(volume));
        self.notify_volume(id, true);
    }
}

impl Driver for MockDriver {
    type Capture = MockCapture;
    type Renderer = MockRenderer;

    fn own_pid(&self) -> u32 {
        MOCK_OWN_PID
    }

    fn processes(&mut self) -> Result<ProcessTable, BackendError> {
        Ok(ProcessTable::new(self.processes.iter().cloned()))
    }

    fn session_pids(&mut self) -> Result<Vec<u32>, BackendError> {
        if let Some(error) = &self.session_error {
            return Err(error.clone());
        }
        Ok(self.session_pids.clone())
    }

    fn window_pids(&mut self) -> Option<Vec<u32>> {
        Some(self.window_pids.clone())
    }

    fn app_name_reader(&self) -> NameReader {
        let names = self.app_names.clone();
        Arc::new(move |pid| names.get(&pid).cloned())
    }

    fn outputs(&mut self) -> Result<Listing, BackendError> {
        if let Some(error) = &self.listing_error {
            return Err(error.clone());
        }
        let mut listing = list_endpoints(self.readings.clone(), None);
        let listed = |output: &&Endpoint| !self.unlisted.contains(&output.id);
        listing
            .endpoints
            .extend(self.outputs.iter().filter(listed).cloned());
        Ok(listing)
    }

    fn outputs_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    fn format_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.format_notices)
    }

    fn power_notices(&mut self) -> Vec<PowerNotice> {
        std::mem::take(&mut self.power_notices)
    }

    fn wall_clock(&self) -> SystemTime {
        self.wall_clock
    }

    fn awake_clock(&self) -> Duration {
        self.awake_clock
    }

    fn output_format(&mut self, id: &str) -> Result<RenderFormat, BackendError> {
        if self.formats_hang {
            return Err(BackendError::NotResponding);
        }
        if !self.is_connected(id) {
            return Err(BackendError::DeviceGone);
        }
        Ok(self.device_format(id))
    }

    fn inputs(&mut self) -> Result<Vec<EndpointReading>, BackendError> {
        if let Some(error) = &self.inputs_error {
            return Err(error.clone());
        }
        Ok(self.inputs.clone())
    }

    fn listening_pids(&mut self) -> Result<Vec<u32>, BackendError> {
        let read = self.listening.clone();
        self.listening.extend(self.listens_next.take());
        Ok(read)
    }

    fn targets_streams(&self) -> bool {
        self.pointed.is_some()
    }

    fn target_streams(&mut self, pids: &[u32], sink: Option<&str>) {
        let Some(pointed) = &mut self.pointed else {
            return;
        };
        for &pid in pids {
            if let Some(log) = &self.capture_log {
                log.borrow_mut().push(format!("point {pid} {sink:?}"));
            }
            match sink {
                Some(sink) => pointed.insert(pid, sink.to_owned()),
                None => pointed.remove(&pid),
            };
        }
    }

    fn endpoint_audio(&mut self) -> Result<Vec<EndpointAudio>, BackendError> {
        if let Some(error) = &self.endpoint_audio_error {
            return Err(error.clone());
        }
        Ok(self
            .outputs
            .iter()
            .map(|output| {
                let mut active_pids = self
                    .active_sessions
                    .get(&output.id)
                    .cloned()
                    .unwrap_or_default();
                if self
                    .renderers
                    .iter()
                    .any(|renderer| renderer.id == output.id && renderer.plays())
                {
                    active_pids.push(MOCK_OWN_PID);
                }
                EndpointAudio {
                    id: output.id.clone(),
                    name: output.name.clone(),
                    is_default: output.is_default,
                    virtual_device: output.kind == OutputKind::Virtual,
                    volume: self.volume_of(&output.id),
                    active_pids,
                    silent_pids: Vec::new(),
                    mix_pids: Vec::new(),
                }
            })
            .collect())
    }

    fn watch_endpoint_volume(&mut self, id: &str) -> Result<(), BackendError> {
        if !self.is_connected(id) {
            return Err(BackendError::DeviceGone);
        }
        if self.device_volumes.stall {
            return Err(BackendError::NotResponding);
        }
        self.device_volumes
            .record
            .lock()
            .watched
            .insert(id.to_owned());
        Ok(())
    }

    fn unwatch_endpoint_volume(&mut self, id: &str) {
        self.device_volumes.record.lock().watched.remove(id);
        self.device_volumes.changed.remove(id);
        self.device_volumes.held.remove(id);
    }

    fn new_audio_sessions(&mut self) -> bool {
        std::mem::take(&mut self.new_sessions)
    }

    fn endpoint_volume_changes(&mut self) -> Vec<VolumeChange> {
        std::mem::take(&mut self.device_volumes.changed)
            .into_iter()
            .map(|(id, own)| VolumeChange { id, own })
            .collect()
    }

    fn endpoint_volume(&mut self, id: &str) -> Result<EndpointVolume, BackendError> {
        let plays = self.renderers.iter().any(|renderer| renderer.plays());
        {
            let mut record = self.device_volumes.record.lock();
            record.reads.push(id.to_owned());
            record.reads_in_sound += usize::from(plays);
        }
        if self.device_volumes.stall {
            return Err(BackendError::NotResponding);
        }
        if !self.is_connected(id) {
            return Err(BackendError::DeviceGone);
        }
        self.volume_of(id).ok_or(BackendError::System {
            call: "IAudioEndpointVolume::GetMute",
            code: 0x8000_4005_u32 as i32,
        })
    }

    fn set_endpoint_level(&mut self, id: &str, level: f32) -> Result<(), BackendError> {
        let write = VolumeWrite::Level {
            id: id.to_owned(),
            level,
        };
        self.write_volume(write)
    }

    fn set_endpoint_db(&mut self, id: &str, db: f64) -> Result<(), BackendError> {
        let db = db / self.device_volumes.bend.unwrap_or(1.0);
        self.set_endpoint_level(id, (master_for_gain(db) / 100.0) as f32)
    }

    fn set_endpoint_mute(&mut self, id: &str, muted: bool) -> Result<(), BackendError> {
        let id = id.to_owned();
        let write = if muted {
            VolumeWrite::Mute { id }
        } else {
            VolumeWrite::Unmute { id }
        };
        self.write_volume(write)
    }

    fn master_reading(&mut self, id: &str) -> Result<MasterReading, BackendError> {
        if !self.device_volumes.decibels {
            return Err(BackendError::UnsupportedFormat);
        }
        let volume = self.endpoint_volume(id)?;
        let position = f64::from(volume.level);
        Ok(MasterReading {
            level: Level {
                position,
                db: position_db(position * 100.0) * self.device_volumes.bend.unwrap_or(1.0),
            },
            muted: volume.muted && !self.device_volumes.hides_mutes,
            mute_known: !self.device_volumes.hides_mutes,
            lowest_db: self.device_volumes.lowest_db.unwrap_or(MOCK_LOWEST_DB),
            hands_free: volume.hands_free,
        })
    }

    fn lower_endpoint(
        &mut self,
        id: &str,
        lower: Lower,
        _found: Level,
    ) -> Result<Level, BackendError> {
        let level = match lower {
            Lower::Zero => 0.0,
            Lower::To(db) => 10f64.powf(
                (db / 0.75).floor() * 0.75 / (60.0 * self.device_volumes.bend.unwrap_or(1.0)),
            ),
        };
        self.set_endpoint_level(id, level as f32)?;
        if self.device_volumes.untagged {
            let position = f64::from(level as f32);
            return Ok(Level {
                position,
                db: position_db(position * 100.0),
            });
        }
        self.master_reading(id).map(|reading| reading.level)
    }

    fn level_reads_back(&self, level: f32) -> Option<f32> {
        self.device_volumes.untagged.then_some(level)
    }

    fn start_capture(
        &mut self,
        target: CaptureTarget,
        writer: RingWriter,
        equalizer: EqProcessor,
        feeds: Feeds,
    ) -> Result<MockCapture, BackendError> {
        thread::sleep(self.capture_wait);
        self.capture_attempts += 1;
        if let Some(error) = self.next_capture_error.take() {
            return Err(error);
        }
        if let Some(error) = &self.capture_error {
            return Err(error.clone());
        }
        if let CaptureTarget::Input { endpoint_id, .. } = &target
            && !self
                .inputs
                .iter()
                .any(|input| input.id.as_deref() == Ok(endpoint_id.as_str()))
        {
            return Err(BackendError::InputGone);
        }
        self.captures_started.push(target.clone());
        if let Some(log) = &self.capture_log {
            log.borrow_mut().push(format!("capture {target:?}"));
        }
        self.next_capture_error = self.later_capture_error.take();
        let watch_refused = refused_watch(&target, &self.unwatchable);
        let link = Arc::new(Mutex::new(CaptureLink {
            target,
            state: CaptureState::Running,
            writer: Some(writer),
            equalizer,
            feeds,
            missing: false,
            retargets: 0,
            routes: Vec::new(),
            players: None,
            ready: Vec::new(),
            left_out: Vec::new(),
            log: self.capture_log.clone(),
            format_changes: 0,
            unmoved: false,
            setup: self.capture_setup,
            watch_refused,
            unwatchable: self.unwatchable.clone(),
            live: None,
        }));
        self.capture = Some(Arc::clone(&link));
        Ok(MockCapture { link })
    }

    fn start_renderer(
        &mut self,
        endpoint: &Endpoint,
        reader: Reader,
        control: RendererControl,
        gain: Arc<SharedGain>,
    ) -> Result<MockRenderer, BackendError> {
        self.renderer_attempts.push(endpoint.id.clone());
        if let Some(log) = &self.capture_log {
            log.borrow_mut().push(format!("output {}", endpoint.id));
        }
        let enumerated =
            (self.readings.iter()).any(|reading| reading.id.as_deref() == Ok(endpoint.id.as_str()));
        if !enumerated && !self.outputs.iter().any(|output| output.id == endpoint.id) {
            return Err(BackendError::DeviceGone);
        }
        if let Some(error) = self.output_errors.get(&endpoint.id) {
            if *error == BackendError::NotResponding {
                self.wall_clock += self.hang_cost;
            }
            return Err(error.clone());
        }
        self.renderers
            .retain(|renderer| !renderer.ended.load(Ordering::Relaxed));
        let ended = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));
        let stall = Arc::new(StallSlot::default());
        let invalidated = Arc::new(AtomicBool::new(false));
        let format = self.device_format(&endpoint.id);
        let ring = Arc::clone(reader.ring());
        self.start_gains.push((endpoint.id.clone(), gain.get()));
        let unstarted = match self.periods.remove(&endpoint.id) {
            Some(period) => {
                let channels = usize::from(format.channels);
                Renderer::new(reader, &control, gain, SESSION_RATE, format.rate, channels)
                    .expect("a mock format renders")
                    .set_period_frames(period);
                None
            }
            None => Some((reader, control, gain)),
        };
        let parts = Arc::new(Mutex::new(StreamParts {
            unstarted,
            renderer: None,
        }));
        self.renderers.push(RendererLink {
            id: endpoint.id.clone(),
            ring,
            parts: Arc::clone(&parts),
            ended: Arc::clone(&ended),
            dropped: Arc::clone(&dropped),
            stall: Arc::clone(&stall),
            format,
            invalidated: Arc::clone(&invalidated),
        });
        self.renderers_started.push(endpoint.id.clone());
        Ok(MockRenderer {
            ended,
            dropped,
            faded: Arc::clone(&self.faded),
            quick_stops: Arc::clone(&self.quick_stops),
            hold_fades: Arc::clone(&self.hold_fades),
            stop_requested: false,
            stall,
            setup: StreamSetup {
                format,
                ..MOCK_STREAM
            },
            invalidated,
            parts,
            on_stop: self.output_stop_hook,
        })
    }
}

/// The backend over the mock driver.
pub type MockBackend = Controller<MockDriver>;

impl Controller<MockDriver> {
    /// A mock with no app and no output.
    pub fn empty() -> MockBackend {
        Controller::with_driver(MockDriver::new())
    }

    /// A mock with a few apps and outputs. Every output is off; the speakers
    /// are the default output.
    pub fn demo() -> MockBackend {
        let mut backend = MockBackend::empty();
        backend.add_app(2000, "music.exe");
        backend.add_app(3000, "browser.exe");
        backend.add_helper(3001, 3000, "browser.exe");
        backend.add_app(4000, "video.exe");
        backend.connect_output_as("speakers", "Speakers", OutputKind::BuiltIn);
        backend.connect_output_as("headphones", "Headphones", OutputKind::Headphones);
        backend.connect_output_as("tv", "TV (HDMI)", OutputKind::Hdmi);
        backend.connect_output_as("bluetooth", "Bluetooth Speaker", OutputKind::Bluetooth);
        backend.set_default_output("speakers");
        backend
    }

    /// Writes each capture start and each stream pointed at an output into
    /// `log`, next to other fakes' calls.
    pub fn log_captures_to(&mut self, log: &Arc<SyncRefCell<Vec<String>>>) {
        self.driver_mut().capture_log = Some(Arc::clone(log));
    }

    /// Starts an app with a window and an audio session, started by Explorer.
    pub fn add_app(&mut self, pid: u32, executable: &str) {
        self.add_process(pid, EXPLORER_PID, executable, true);
        self.driver_mut().window_pids.push(pid);
    }

    /// Has the app whose top process is `pid` give itself `name`.
    pub fn name_app(&mut self, pid: u32, name: &str) {
        self.driver_mut().app_names.insert(pid, name.to_owned());
    }

    /// Starts a helper process of `parent_pid` that holds the app's audio
    /// session (as a browser's audio process does).
    pub fn add_helper(&mut self, pid: u32, parent_pid: u32, executable: &str) {
        self.add_process(pid, parent_pid, executable, true);
    }

    /// Starts an app, started by Explorer, that hasn't opened an audio
    /// stream yet.
    pub fn add_silent_app(&mut self, pid: u32, executable: &str) {
        self.add_process(pid, EXPLORER_PID, executable, false);
    }

    /// Starts an app, started by Explorer, that shows a window but hasn't
    /// opened an audio stream yet.
    pub fn add_windowed_app(&mut self, pid: u32, executable: &str) {
        self.add_process(pid, EXPLORER_PID, executable, false);
        self.driver_mut().window_pids.push(pid);
    }

    /// Ends the audio session of process `pid`, which keeps running (as an
    /// app may do while it is paused).
    pub fn close_audio_session(&mut self, pid: u32) {
        self.driver_mut()
            .session_pids
            .retain(|&session_pid| session_pid != pid);
    }

    fn add_process(&mut self, pid: u32, parent_pid: u32, executable: &str, audio: bool) {
        let driver = self.driver_mut();
        // A process started after one that quit is still a later one.
        let created = driver
            .processes
            .iter()
            .filter_map(|process| process.created)
            .chain([driver.last_created])
            .max()
            .unwrap_or(0)
            + 1;
        driver.last_created = created;
        driver.processes.retain(|process| process.pid != pid);
        driver.processes.push(ProcessEntry {
            pid,
            parent_pid,
            created: Some(created),
            executable: executable.to_owned(),
        });
        if audio && !driver.session_pids.contains(&pid) {
            driver.session_pids.push(pid);
        }
    }

    /// Makes process `pid` one AudioSync can't open to wait for its exit,
    /// as an app running as administrator: a capture of its tree then
    /// doesn't notice when it quits.
    pub fn refuse_watch(&mut self, pid: u32) {
        let driver = self.driver_mut();
        driver.unwatchable.insert(pid);
        if let Some(link) = &driver.capture {
            lock(link).unwatchable.insert(pid);
        }
    }

    /// Makes the creation time of process `pid` one that can't be read.
    pub fn hide_start_time(&mut self, pid: u32) {
        for process in &mut self.driver_mut().processes {
            if process.pid == pid {
                process.created = None;
            }
        }
    }

    /// Quits a process. A capture of its tree reports that its source quit,
    /// unless it couldn't watch it.
    pub fn quit_app(&mut self, pid: u32) {
        let driver = self.driver_mut();
        driver.processes.retain(|process| process.pid != pid);
        driver
            .session_pids
            .retain(|&session_pid| session_pid != pid);
        if let Some(link) = &driver.capture {
            let mut link = lock(link);
            let processes = &driver.processes;
            let captures_app = match &link.target {
                CaptureTarget::Loopback(activation) => {
                    activation.mode == LoopbackMode::IncludeTree && activation.target_pid == pid
                }
                // A mix reports a quit once all of its apps quit.
                CaptureTarget::Mix(activations) => {
                    !activations.is_empty()
                        && activations.iter().all(|activation| {
                            !processes
                                .iter()
                                .any(|process| process.pid == activation.target_pid)
                        })
                }
                CaptureTarget::Input { .. } => false,
            };
            if captures_app && link.watch_refused.is_none() && link.state == CaptureState::Running {
                link.state = CaptureState::SourceQuit;
            }
        }
    }

    /// Connects an input device, or renames a connected one. `enumerator`
    /// is its device's enumerator name, as Windows reports it.
    pub fn connect_input(&mut self, id: &str, name: &str, enumerator: &str) {
        let driver = self.driver_mut();
        driver.inputs.retain(|input| input.id.as_deref() != Ok(id));
        let index = driver.inputs.len() as u32;
        driver.inputs.push(EndpointReading {
            index,
            id: Ok(id.to_owned()),
            properties: Ok(EndpointProperties {
                name: Some(name.to_owned()),
                enumerator: Some(enumerator.to_owned()),
                ..EndpointProperties::default()
            }),
        });
        driver.changed = true;
    }

    /// Gives a connected input device `channels` channels.
    pub fn set_input_channels(&mut self, id: &str, channels: u16) {
        let driver = self.driver_mut();
        for input in &mut driver.inputs {
            if input.id.as_deref() == Ok(id)
                && let Ok(properties) = &mut input.properties
            {
                properties.channels = Some(channels);
            }
        }
        driver.changed = true;
    }

    /// Makes listing the input devices fail with `error`, or work again.
    pub fn fail_input_listing(&mut self, error: Option<BackendError>) {
        self.driver_mut().inputs_error = error;
    }

    /// Unplugs an input device. A capture from it fails as Windows fails it,
    /// with its stream invalidated.
    pub fn disconnect_input(&mut self, id: &str) {
        let driver = self.driver_mut();
        driver.inputs.retain(|input| input.id.as_deref() != Ok(id));
        driver.changed = true;
        if let Some(link) = &driver.capture {
            let mut link = lock(link);
            let captures_it = matches!(
                &link.target,
                CaptureTarget::Input { endpoint_id, .. } if endpoint_id == id
            );
            if captures_it && link.state == CaptureState::Running {
                link.state = CaptureState::Failed(BackendError::DeviceGone);
            }
        }
    }

    /// Connects an output of an unknown kind, or renames a connected one.
    pub fn connect_output(&mut self, id: &str, name: &str) {
        let driver = self.driver_mut();
        match driver.outputs.iter_mut().find(|output| output.id == id) {
            Some(output) => {
                output.name = name.to_owned();
                output.name_read = true;
            }
            None => driver.outputs.push(Endpoint {
                id: id.to_owned(),
                name: name.to_owned(),
                name_read: true,
                is_default: false,
                kind: OutputKind::Other,
                traits: DeviceTraits::default(),
            }),
        }
        driver.changed = true;
    }

    /// Leaves a connected output out of the listing.
    pub fn leave_out_of_the_listing(&mut self, id: &str) {
        let driver = self.driver_mut();
        driver.unlisted.insert(id.to_owned());
        driver.changed = true;
    }

    /// Connects an output of this kind, or changes a connected one.
    pub fn connect_output_as(&mut self, id: &str, name: &str, kind: OutputKind) {
        self.connect_output(id, name);
        let driver = self.driver_mut();
        if let Some(output) = driver.outputs.iter_mut().find(|output| output.id == id) {
            output.kind = kind;
        }
    }

    /// Connects an output of this kind whose name Windows can't read.
    pub fn connect_nameless_output(&mut self, id: &str, kind: OutputKind) {
        self.connect_output_as(id, UNKNOWN_DEVICE_NAME, kind);
        let driver = self.driver_mut();
        if let Some(output) = driver.outputs.iter_mut().find(|output| output.id == id) {
            output.name_read = false;
        }
    }

    /// Sets what Windows says about a connected output's device.
    pub fn set_output_traits(&mut self, id: &str, traits: DeviceTraits) {
        let driver = self.driver_mut();
        if let Some(output) = driver.outputs.iter_mut().find(|output| output.id == id) {
            output.traits = traits;
        }
        driver.changed = true;
    }

    /// Disconnects an output; an output playing on it stops by itself.
    pub fn disconnect_output(&mut self, id: &str) {
        self.disconnect_output_unnoticed(id);
        self.driver_mut().end_renderers_of(id);
    }

    /// Disconnects an output without telling the output playing on it, which
    /// plays on until the backend stops it, as a Windows stream whose device
    /// went away may.
    pub fn disconnect_output_unnoticed(&mut self, id: &str) {
        let driver = self.driver_mut();
        driver.outputs.retain(|output| output.id != id);
        driver.changed = true;
        // Its volume control goes with it, and its listener is never called
        // again, even once the device is back.
        let volumes = &mut driver.device_volumes;
        volumes.record.lock().watched.remove(id);
        volumes.changed.remove(id);
        volumes.held.remove(id);
    }

    /// Adds an endpoint as Windows would describe it, which the listing
    /// lists or leaves out by its own rules.
    pub fn enumerate_endpoint(&mut self, reading: EndpointReading) {
        let driver = self.driver_mut();
        driver.readings.push(reading);
        driver.changed = true;
    }

    /// Makes every later listing of the outputs fail with `error`, or work
    /// again with `None`.
    pub fn fail_listing(&mut self, error: Option<BackendError>) {
        self.driver_mut().listing_error = error;
    }

    /// Makes every later listing of the audio sessions fail with `error`,
    /// or work again with `None`.
    pub fn fail_session_listing(&mut self, error: Option<BackendError>) {
        self.driver_mut().session_error = error;
    }

    /// Makes `id` Windows' default output.
    pub fn set_default_output(&mut self, id: &str) {
        let driver = self.driver_mut();
        for output in &mut driver.outputs {
            output.is_default = output.id == id;
        }
        driver.changed = true;
    }

    /// Makes every later start of output `id` fail with `error`, or succeed
    /// again with `None`.
    pub fn fail_output(&mut self, id: &str, error: Option<BackendError>) {
        let errors = &mut self.driver_mut().output_errors;
        match error {
            Some(error) => errors.insert(id.to_owned(), error),
            None => errors.remove(id),
        };
    }

    /// Stops the output playing on `id` as if its stream failed, while the
    /// device stays connected (as after a change of its format).
    pub fn end_renderer(&mut self, id: &str) {
        self.driver_mut().end_renderers_of(id);
    }

    /// Renders `frames` frames of the output playing on `id` as its render
    /// thread would, and returns what it rendered.
    pub fn render_output(&mut self, id: &str, frames: usize) -> Vec<f32> {
        let mut played = Vec::new();
        for link in &mut self.driver_mut().renderers {
            if link.id != id || !link.plays() {
                continue;
            }
            link.with_renderer(|renderer| {
                let mut out = vec![0.0; frames * renderer.channels()];
                renderer.render(&mut out);
                played = out;
            });
        }
        played
    }

    /// Plays the output on `id` for 10 s of its device frames on a device
    /// that takes frames twice as fast as the capture writes them, as one on
    /// a runaway clock (S347): its reads run dry while the capture's stamps
    /// stay fresh, so its callbacks starve.
    pub fn starve_output(&mut self, id: &str) {
        let driver = self.driver_mut();
        let Some(capture) = driver.capture.clone() else {
            return;
        };
        let mut capture = lock(&capture);
        let Some(writer) = capture.writer.as_mut() else {
            return;
        };
        let Some(link) = (driver.renderers.iter()).find(|link| link.id == id && link.plays())
        else {
            return;
        };
        // Every 5 ms, a block of 5 ms and a callback of 10 ms.
        let (block, callback) = (SESSION_RATE as usize / 200, link.format.rate as usize / 100);
        link.with_renderer(|renderer| {
            let mut out = vec![0.0; callback * renderer.channels()];
            let silence = vec![0.0; block * 2];
            let start = writer
                .ring()
                .stamp()
                .map_or(1_000_000_000, |stamp| stamp.time_ns);
            for tick in 1..=1000 {
                let now = start + tick * 5_000_000;
                writer.write_at(&silence, block, now);
                renderer.render_at(&mut out, now);
            }
        });
    }

    /// Ends the output playing on `id` as a render thread ends a stream
    /// that stopped taking frames (S326), while the device stays listed.
    pub fn stall_renderer(&mut self, id: &str, stall: Stall) {
        for renderer in &self.driver().renderers {
            if renderer.id == id && renderer.plays() {
                renderer.stall.record(stall);
                renderer.end();
            }
        }
    }

    /// Changes the mix format of output `id`'s device, and Windows says so
    /// (S330).
    pub fn change_output_format(&mut self, id: &str, format: RenderFormat) {
        let driver = self.driver_mut();
        driver.output_formats.insert(id.to_owned(), format);
        driver.format_notices.push(id.to_owned());
    }

    /// Windows audio stops answering the output format reads in time.
    pub fn hang_output_formats(&mut self) {
        self.driver_mut().formats_hang = true;
    }

    /// Windows says output `id`'s device format changed while it didn't.
    pub fn notify_output_format(&mut self, id: &str) {
        self.driver_mut().format_notices.push(id.to_owned());
    }

    /// The next stream opened on output `id` publishes its start lead for a
    /// device period of `frames` frames as it opens (S208).
    pub fn set_output_period(&mut self, id: &str, frames: usize) {
        self.driver_mut().periods.insert(id.to_owned(), frames);
    }

    /// The session lead K of the ring the outputs started last read, in
    /// capture frames (S208).
    pub fn session_lead(&self) -> Option<i64> {
        let renderer = self.driver().renderers.last()?;
        Some(renderer.ring.session_leads().session_lead())
    }

    /// The audio session of the output playing on `id` says it was
    /// disconnected, before its render thread notices (S330).
    pub fn disconnect_session(&mut self, id: &str) {
        for renderer in &self.driver().renderers {
            if renderer.id == id && renderer.plays() {
                renderer.invalidated.store(true, Ordering::Relaxed);
            }
        }
    }

    /// The format the output playing on `id` opened its stream in.
    pub fn playing_format(&self, id: &str) -> Option<RenderFormat> {
        self.driver()
            .renderers
            .iter()
            .rev()
            .find(|renderer| renderer.id == id && renderer.plays())
            .map(|renderer| renderer.format)
    }

    /// Makes the captures started from now on deliver `setup`'s format.
    pub fn set_capture_setup(&mut self, setup: CaptureAttempt) {
        self.driver_mut().capture_setup = setup;
    }

    /// Makes every later capture start fail with `error`, or succeed again
    /// with `None`.
    pub fn refuse_captures(&mut self, error: Option<BackendError>) {
        self.driver_mut().capture_error = error;
    }

    /// Makes only the next capture start fail with `error`.
    pub fn refuse_next_capture(&mut self, error: BackendError) {
        self.driver_mut().next_capture_error = Some(error);
    }

    /// Makes the capture start after the next one that works fail with
    /// `error`.
    pub fn refuse_capture_after_next(&mut self, error: BackendError) {
        self.driver_mut().later_capture_error = Some(error);
    }

    /// Windows tells of a suspend or a resume, as the next poll finds out.
    pub fn notify_power(&mut self, notice: PowerNotice) {
        self.driver_mut().power_notices.push(notice);
    }

    /// The system clock moves on by `span` before the next poll, as when the
    /// PC sleeps that long.
    pub fn pass_wall_time(&mut self, span: Duration) {
        self.driver_mut().wall_clock += span;
    }

    /// The system clock is set back by `span` before the next poll, as a
    /// time sync can.
    pub fn set_wall_clock_back(&mut self, span: Duration) {
        self.driver_mut().wall_clock -= span;
    }

    /// The UI loop is held `span` before the next poll while the PC stays
    /// awake, as a native menu held open does.
    pub fn hold_ui_loop(&mut self, span: Duration) {
        self.driver_mut().wall_clock += span;
        self.driver_mut().awake_clock += span;
    }

    /// Makes each output start that doesn't answer hold the caller for
    /// `span` of wall time.
    pub fn hang_output_starts_for(&mut self, span: Duration) {
        self.driver_mut().hang_cost = span;
    }

    /// Makes each capture start hold the caller for `span`.
    pub fn slow_capture_starts(&mut self, span: Duration) {
        self.driver_mut().capture_wait = span;
    }

    /// Runs `hook` as each output started from now on is asked to stop.
    pub fn on_output_stop(&mut self, hook: fn()) {
        self.driver_mut().output_stop_hook = Some(hook);
    }

    /// Makes the running capture fail with `error`.
    pub fn fail_capture(&mut self, error: BackendError) {
        if let Some(link) = &self.driver().capture {
            let mut link = lock(link);
            if link.writer.is_some() {
                link.state = CaptureState::Failed(error);
            }
        }
    }

    /// Gives process `pid` an active audio session on output `id`, as when
    /// it plays there.
    pub fn play_on(&mut self, pid: u32, id: &str) {
        let pids = self
            .driver_mut()
            .active_sessions
            .entry(id.to_owned())
            .or_default();
        if !pids.contains(&pid) {
            pids.push(pid);
        }
    }

    /// Has the driver point apps' streams at a sink, as on Linux.
    pub fn point_streams(&mut self) {
        self.driver_mut().pointed = Some(BTreeMap::new());
    }

    /// The sink process `pid`'s streams were last pointed at.
    pub fn pointed_at(&self, pid: u32) -> Option<String> {
        self.driver().pointed.as_ref()?.get(&pid).cloned()
    }

    /// Process `pid` opens (`true`) or closes a stream from a microphone.
    pub fn listen(&mut self, pid: u32, on: bool) {
        let listening = &mut self.driver_mut().listening;
        listening.retain(|&listener| listener != pid);
        if on {
            listening.push(pid);
        }
    }

    /// Process `pid` opens a stream from a microphone right after the next
    /// reading of who has one.
    pub fn listen_after_a_reading(&mut self, pid: u32) {
        self.driver_mut().listens_next = Some(pid);
    }

    /// Ends the active session of process `pid` on output `id`, as when it
    /// pauses: its session there turns inactive.
    pub fn pause_on(&mut self, pid: u32, id: &str) {
        if let Some(pids) = self.driver_mut().active_sessions.get_mut(id) {
            pids.retain(|&active| active != pid);
        }
    }

    /// Gives process `pid` a new active audio session on output `id`, and
    /// raises Windows' notice of a new session.
    pub fn open_session(&mut self, pid: u32, id: &str) {
        self.play_on(pid, id);
        self.driver_mut().new_sessions = true;
    }

    /// Moves the active session of process `pid` from output `from` to
    /// output `to`, as the volume mixer's per-app output does.
    pub fn move_session(&mut self, pid: u32, from: &str, to: &str) {
        self.pause_on(pid, from);
        self.play_on(pid, to);
    }

    /// Mutes or unmutes output `id`, as Windows' Sound settings do: a
    /// followed output is notified.
    pub fn mute_output(&mut self, id: &str, muted: bool) {
        let driver = self.driver_mut();
        let now = driver.volume_of(id).unwrap_or(FULL_VOLUME);
        let volume = EndpointVolume { muted, ..now };
        driver.volumes.insert(id.to_owned(), Some(volume));
        driver.notify_volume(id, false);
    }

    /// Lets the outputs' volumes read in dB, so the master is the default
    /// output's (S493); `untagged` as on Linux, whose events carry no tag.
    pub fn read_decibels(&mut self, untagged: bool) {
        let volumes = &mut self.driver_mut().device_volumes;
        volumes.decibels = true;
        volumes.untagged = untagged;
    }

    /// Sets the master volume of output `id`, 0 to 1, as Windows' Sound
    /// settings do: a followed output is notified.
    pub fn set_output_level(&mut self, id: &str, level: f32) {
        let driver = self.driver_mut();
        let muted = driver.volume_of(id).is_some_and(|volume| volume.muted);
        let level = driver.rounded(id, level);
        let at = driver.channel_clock();
        if let Some((balance, now)) = driver.device_volumes.channels.get_mut(id) {
            // The system's slider keeps the balance too, through 0.
            *now = balance.at(level);
            balance.seen(now, at);
        }
        let now = driver.volume_of(id).unwrap_or(FULL_VOLUME);
        let volume = EndpointVolume {
            muted,
            level,
            ..now
        };
        driver.volumes.insert(id.to_owned(), Some(volume));
        driver.notify_volume(id, false);
    }

    /// Output `id`, a Bluetooth headset, changes to call mode on Linux,
    /// where its sink is another one, at `level`: its stream ends.
    /// [`Self::leave_call_mode`] takes it back.
    pub fn enter_call_mode(&mut self, id: &str, level: f32) {
        self.change_headset_mode(id, level, true);
    }

    /// The call is over: output `id` is its stereo sink again, at `level`.
    pub fn leave_call_mode(&mut self, id: &str, level: f32) {
        self.change_headset_mode(id, level, false);
    }

    fn change_headset_mode(&mut self, id: &str, level: f32, hands_free: bool) {
        let driver = self.driver_mut();
        let volume = EndpointVolume {
            level,
            hands_free,
            ..FULL_VOLUME
        };
        driver.volumes.insert(id.to_owned(), Some(volume));
        driver.notify_volume(id, false);
        driver.end_renderers_of(id);
    }

    /// Gives output `id` a volume for each of its channels, at `volumes`.
    pub fn split_channels(&mut self, id: &str, volumes: &[f32]) {
        let driver = self.driver_mut();
        let mut balance = Balance::default();
        balance.seen(volumes, driver.channel_clock());
        driver
            .device_volumes
            .channels
            .insert(id.to_owned(), (balance, volumes.to_vec()));
    }

    /// The channel volumes of output `id`, if it has more than one.
    pub fn channels(&self, id: &str) -> Option<Vec<f32>> {
        let channels = self.driver().device_volumes.channels.get(id)?;
        Some(channels.1.clone())
    }

    /// Makes the volume of output `id` move in steps of `step_db`.
    pub fn round_volume_writes(&mut self, id: &str, step_db: f64) {
        let steps = &mut self.driver_mut().device_volumes.step_db;
        steps.insert(id.to_owned(), step_db);
    }

    /// Makes every volume read, and take, `times` the dB its position has here.
    pub fn bend_volume_curve(&mut self, times: f64) {
        self.driver_mut().device_volumes.bend = Some(times);
    }

    /// Lets every volume go down to `lowest_db`.
    pub fn lower_the_lowest_volume(&mut self, lowest_db: f64) {
        self.driver_mut().device_volumes.lowest_db = Some(lowest_db);
    }

    /// Notifies output `id`'s volume listener without changing anything, as
    /// Windows does for a change AudioSync doesn't show (a channel's volume).
    pub fn notify_volume(&mut self, id: &str) {
        self.driver_mut().notify_volume(id, false);
    }

    /// Makes later writes to the outputs' own volumes work without changing
    /// anything (`true`), as on a device that ignores them, or work again.
    pub fn ignore_volume_writes(&mut self, ignore: bool) {
        self.driver_mut().device_volumes.ignore_writes = ignore;
    }

    /// Makes later writes to the outputs' own volumes wait until
    /// [`apply_late_write`](Self::apply_late_write).
    pub fn delay_volume_writes(&mut self) {
        self.driver_mut().device_volumes.late = Some(Vec::new());
    }

    /// Applies the oldest waiting write; false without one.
    pub fn apply_late_write(&mut self) -> bool {
        let driver = self.driver_mut();
        let late = driver.device_volumes.late.as_mut();
        let Some((write, channels, _)) = late
            .filter(|late| !late.is_empty())
            .map(|late| late.remove(0))
        else {
            return false;
        };
        driver.apply_write(&write, &channels);
        true
    }

    /// How long ago the oldest waiting write was made.
    pub fn oldest_late_write(&self) -> Option<Duration> {
        let (.., sent) = self.driver().device_volumes.late.as_ref()?.first()?;
        Some(self.driver().awake_clock - *sent)
    }

    /// Whether a write of `level` to output `id` still waits.
    pub fn awaits_level(&self, id: &str, level: f32) -> bool {
        let mut late = self.driver().device_volumes.late.iter().flatten();
        late.any(|(write, ..)| match write {
            VolumeWrite::Level { id: on, level: at } => on == id && *at == level,
            _ => false,
        })
    }

    /// Whether a level written to output `id` waits still.
    pub fn waits_to_show(&self, id: &str) -> bool {
        let mut late = self.driver().device_volumes.late.iter().flatten();
        late.any(|(write, ..)| matches!(write, VolumeWrite::Level { id: to, .. } if to == id))
    }

    /// Applies every waiting write to output `id`, as before a later move of
    /// the user's there.
    pub fn apply_late_writes_to(&mut self, id: &str) {
        let driver = self.driver_mut();
        let Some(late) = &mut driver.device_volumes.late else {
            return;
        };
        let (now, later) = std::mem::take(late)
            .into_iter()
            .partition::<Vec<_>, _>(|(write, ..)| write.id() == id);
        *late = later;
        for (write, channels, _) in now {
            driver.apply_write(&write, &channels);
        }
    }

    /// Holds the volume notifications back (`true`) until this is called
    /// with `false`, which lets them through, as Windows sends them some
    /// time after a change.
    pub fn hold_volume_notifications(&mut self, hold: bool) {
        let volumes = &mut self.driver_mut().device_volumes;
        volumes.hold = hold;
        if !hold {
            let held = std::mem::take(&mut volumes.held);
            volumes.changed.extend(held);
        }
    }

    /// Makes later calls on the outputs' own volumes (listener
    /// registrations, reads and writes) not answer in time (`true`), as
    /// while Windows audio hangs, or work again.
    pub fn stall_device_volumes(&mut self, stall: bool) {
        self.driver_mut().device_volumes.stall = stall;
    }

    /// Makes later writes to the outputs' own volumes fail with `error`, or
    /// work again with `None`.
    pub fn refuse_volume_writes(&mut self, error: Option<BackendError>) {
        self.driver_mut().device_volumes.write_error = error;
    }

    /// Makes the mutes not read beside the levels in dB, or read again.
    pub fn hide_mutes(&mut self, hide: bool) {
        self.driver_mut().device_volumes.hides_mutes = hide;
    }

    /// Has output `id` refuse every write to its own volume, or take them.
    pub fn refuse_volume_writes_to(&mut self, id: &str, refuse: bool) {
        let refusing = &mut self.driver_mut().device_volumes.refusing;
        if refuse {
            refusing.insert(id.to_owned());
        } else {
            refusing.remove(id);
        }
    }

    /// Has output `id` refuse every mute and unmute, or take them.
    pub fn refuse_mute_writes_to(&mut self, id: &str, refuse: bool) {
        let refusing = &mut self.driver_mut().device_volumes.refusing_mutes;
        if refuse {
            refusing.insert(id.to_owned());
        } else {
            refusing.remove(id);
        }
    }

    /// The outputs with a volume listener and the writes to their volumes,
    /// readable after the backend is gone.
    pub fn volume_record(&self) -> VolumeRecord {
        self.driver().device_volumes.record.clone()
    }

    /// Calls `look` at every write to an output's volume, before the write
    /// takes effect.
    #[cfg(test)]
    pub fn look_at_volume_writes(&mut self, look: impl FnMut(&VolumeWrite) + Send + 'static) {
        self.driver_mut().device_volumes.look = Some(Box::new(look));
    }

    /// Makes the mute and volume of output `id` unreadable.
    pub fn hide_output_volume(&mut self, id: &str) {
        self.driver_mut().volumes.insert(id.to_owned(), None);
    }

    /// Makes every later double-audio snapshot fail with `error`, or work
    /// again with `None`.
    pub fn fail_endpoint_audio(&mut self, error: Option<BackendError>) {
        self.driver_mut().endpoint_audio_error = error;
    }

    /// Writes `frames` frames of silence to the running capture's ring, as if
    /// the source played.
    pub fn feed_capture(&mut self, frames: usize) {
        self.feed_capture_level(frames, 0.0);
    }

    /// Writes `frames` stereo frames whose every sample is `level` to the
    /// running capture's ring, through its equalizer as a real capture does,
    /// and returns what was written; nothing without a running capture.
    pub fn feed_capture_level(&mut self, frames: usize, level: f32) -> Vec<f32> {
        let Some(link) = &self.driver().capture else {
            return Vec::new();
        };
        let mut link = lock(link);
        let CaptureLink {
            writer, equalizer, ..
        } = &mut *link;
        let Some(writer) = writer.as_mut() else {
            return Vec::new();
        };
        let mut block = vec![level; frames * 2];
        equalizer.process(&mut block);
        writer.write(&block, frames);
        block
    }

    /// Hands `frames` stereo frames whose every sample is `level` to the
    /// running capture's Cast tap, as a real capture does after its ring.
    pub fn feed_cast(&mut self, frames: usize, level: f32) {
        let Some(link) = &self.driver().capture else {
            return;
        };
        if let Some(cast) = lock(link).feeds.cast.as_mut() {
            cast.push(&vec![level; frames * 2], frames);
        }
    }

    /// Hands the running capture's AirPlay feed stereo frames whose every
    /// sample is `level`, in real time on a thread of its own as a real
    /// capture does, until the capture ends.
    pub fn feed_airplay_live(&self, level: f32) -> JoinHandle<()> {
        let link = self.driver().capture.clone();
        if let Some(link) = &link {
            lock(link).live = Some(level);
        }
        thread::spawn(move || {
            let Some(link) = link else {
                return;
            };
            let frames = SESSION_RATE as usize / 100;
            let block = vec![level; frames * 2];
            let started = Instant::now();
            // Half a second ahead, so a thread the OS holds back under load
            // never leaves the sender's cut without frames (P112).
            let ahead = f64::from(SESSION_RATE) / 2.0;
            let mut fed = 0.0;
            loop {
                {
                    let mut link = lock(&link);
                    let Some(feed) = link.feeds.airplay.as_mut() else {
                        return;
                    };
                    while fed < started.elapsed().as_secs_f64() * f64::from(SESSION_RATE) + ahead {
                        feed.push(&block, frames, Instant::now());
                        fed += frames as f64;
                    }
                }
                thread::sleep(Duration::from_millis(2));
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::backend::{AudioBackend, SourceId};

    #[test]
    fn the_demo_offers_apps_and_outputs() {
        let mut backend = MockBackend::demo();
        let sources = backend.list_sources().unwrap();
        let names: Vec<&str> = sources.iter().map(|source| source.name.as_str()).collect();
        assert_eq!(names, ["All System Audio", "Browser", "Music", "Video"]);
        let browser = &sources[1];
        assert_eq!(browser.id, SourceId::App { root_pid: 3000 });
        let outputs = backend.list_outputs().unwrap();
        let names: Vec<&str> = outputs.iter().map(|output| output.name.as_str()).collect();
        assert_eq!(
            names,
            ["Bluetooth Speaker", "Headphones", "Speakers", "TV (HDMI)"]
        );
        assert!(
            outputs
                .iter()
                .all(|output| !output.enabled && !output.playing)
        );
        assert_eq!(outputs.iter().filter(|output| output.is_default).count(), 1);
    }

    #[test]
    fn the_demo_plays_what_is_turned_on() {
        let mut backend = MockBackend::demo();
        backend.set_output_enabled("tv", true).unwrap();
        backend.start(&SourceId::App { root_pid: 3000 }).unwrap();
        assert_eq!(backend.playing_ids(), ["tv"]);
        backend.stop();
        assert!(backend.playing_ids().is_empty());
    }

    #[test]
    fn a_renamed_output_is_announced() {
        let mut backend = MockBackend::demo();
        backend.list_outputs().unwrap();
        backend.poll();
        backend.connect_output("tv", "Living Room TV");
        assert_eq!(
            backend.poll(),
            [crate::audio::backend::BackendEvent::OutputsChanged]
        );
        let outputs = backend.list_outputs().unwrap();
        assert!(outputs.iter().any(|output| output.name == "Living Room TV"));
    }
}
