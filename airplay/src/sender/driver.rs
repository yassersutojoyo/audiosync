//! The driver thread: it owns the stream, every speaker's session, the
//! pairings in progress and the discovery directory, feeds them the time,
//! the host's commands and what the I/O threads read, and carries out what
//! they ask (P3, P6, P47, P129, P141, P142).
//!
//! One loop does it all. Each turn runs the timers that are due (the
//! stream's cuts and sends, the sessions' timeouts, retries, discovery),
//! then hands every output where it goes: requests to a session's writer
//! thread, datagrams to its sockets, events to the host. Then it waits for
//! the next deadline or the next message. The stream's packets are due
//! about every 8 ms, so the wait for them is a plain sleep, which every
//! platform keeps to well under a millisecond; messages that come in
//! meanwhile wait at most that long.

mod ap2;
mod dacp;
mod outcomes;
mod targets;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::ap2::PinPairing;
use crate::audio::SAMPLE_RATE;
use crate::bad_network::{BadNetwork, Fate, Shaper};
use crate::connects::{ConnectQueue, StartKind};
use crate::discovery::{
    BrowseEvent, Browser, Device, DeviceKey, Directory, DirectoryEvent, Endpoint, Features,
    ProtocolPath, ScopedAddr, ServiceKind, Verdict,
};
use crate::encrypted::{Encryption, ReceiverKey};
use crate::error::{
    ErrorKind, SessionError, UnreachableCause, UnsupportedReason, UserReason, Warning,
};
use crate::homekit::{HomeKitCredentials, SrpDone, SrpWork};
use crate::ids::{Entropy, OsEntropy, SessionIds};
use crate::latency::ReportedLatency;
use crate::metadata::Metadata;
use crate::pairing::{self, LegacyVerifier, Pairing, PairingEvent, PairingState};
use crate::reconnect::Backoff;
use crate::rtp::{HEADER_BYTES as RTP_HEADER_BYTES, RtpHeader, SyncPacket};
use crate::sdp::Codec;
use crate::secret::Secret;
use crate::session::{
    Output, Session, SessionConfig, SessionEvent, State, TEARDOWN_TIMEOUT, UdpSendResult,
};
use crate::stream::{self, SpeakerConfig, SpeakerCounters, Stream, StreamEvent, Transmit};
use crate::takeover::TakeoverReport;
use crate::targets::{Target, TargetId, Targets};
use crate::transport::{self, IoEvent, RtspIo, SessionIo, SessionKey};
use crate::volume::Volume;

use super::{
    NowPlaying, Progress, ReceiverEvent, ReceiverInfo, SenderEvent, SpeakerError, SpeakerEvent,
    SpeakerOptions, SpeakerState, TimingMemory,
};

/// Waits shorter than this are slept precisely; longer ones wait on the
/// message channel first, whose wake-up some platforms round to a coarse
/// timer tick.
const PRECISE_WAIT: Duration = Duration::from_millis(20);
/// The longest the loop goes without a turn.
const IDLE_TURN: Duration = Duration::from_millis(100);
/// How often discovery is polled.
const DISCOVERY_POLL: Duration = Duration::from_millis(20);
/// How long a receiver found before has to answer a fresh browse (P18).
const CONFIRM_WAIT: Duration = Duration::from_secs(10);
/// How long the end of a shutdown waits for the I/O threads. The UDP
/// threads end once their close's wake-up datagram reaches them, the RTSP
/// reader within `transport::POLL_INTERVAL`. Two end later and nothing
/// waits for them: a UDP thread whose wake-up couldn't be sent, at
/// `transport::UDP_BACKSTOP`, and a writer blocked in a send that a socket
/// shutdown doesn't wake (Windows), at its own send timeout.
const THREAD_GRACE: Duration = Duration::from_millis(100);
/// Room for the last turns and the thread wait, so a shutdown finishes
/// within 2 s overall (P129): sessions still open 2 s minus this after the
/// stop are closed.
const SHUTDOWN_RESERVE: Duration = Duration::from_millis(250);
/// Messages handled before the timers get their turn again, so a flood of
/// datagrams can't hold back the audio.
const INPUTS_PER_TURN: usize = 256;
/// The most events held behind a full event channel (P237).
const MAX_HELD_EVENTS: usize = 1024;

/// What the host asks of the driver.
pub(crate) enum Command {
    AddSpeaker {
        device: Box<Device>,
        options: SpeakerOptions,
        counters: Arc<SpeakerCounters>,
    },
    RemoveSpeaker(DeviceKey),
    RetryClosed(DeviceKey),
    SetDelay(DeviceKey, Duration),
    SetVolume(DeviceKey, Volume),
    KeepVolume(DeviceKey, Volume),
    ReadVolume(DeviceKey),
    SetNowPlaying(NowPlaying),
    SetLatency(u32),
    SetMasterGain(f64),
    RestartTimeline,
    Pause,
    Resume,
    StartDiscovery(Box<dyn Browser + Send>),
    StopDiscovery,
    ArrivalTime(i64, mpsc::SyncSender<Instant>),
    StartPairing {
        device: Box<Device>,
        /// The speaker's password, if the host has one (P39, P46).
        password: Option<Secret>,
    },
    SubmitPin(DeviceKey, Secret),
    CancelPairing(DeviceKey),
    ForgetHomeKit(DeviceKey),
    SetAirPlay2DeviceId([u8; 6]),
    AddTarget {
        target: Box<Target>,
        members: Vec<(DeviceKey, SpeakerOptions, Arc<SpeakerCounters>)>,
    },
    RemoveTarget(TargetId),
    SetTargetDelay(TargetId, Duration),
    SetTargetVolume(TargetId, Volume),
    ReadTargetVolume(TargetId),
    SetDacpAdvertiser(Box<dyn crate::dacp::DacpAdvertiser + Send>),
    Shutdown,
}

/// Everything that reaches the driver, on one channel.
pub(crate) enum Input {
    /// Boxed: a speaker's options carry its HomeKit credentials.
    Command(Box<Command>),
    Io(IoEvent),
    Remote(super::remote::RemoteInput),
    /// A pair-setup's SRP step, run on its own thread (P223).
    Computed {
        session: SessionKey,
        done: Box<SrpDone>,
    },
}

/// A session that is starting, playing or closing.
struct Active {
    key: SessionKey,
    session: Session,
    codec: Codec,
    software_volume: bool,
    software_mute: bool,
    /// The connect attempt in progress, so a late result of an earlier one
    /// is dropped.
    attempt: u32,
    io: Option<SessionIo>,
    stream_id: Option<stream::SpeakerId>,
    /// The session reached the stream; kept after its sockets close.
    played: bool,
}

enum Phase {
    Active(Box<Active>),
    /// An AirPlay 2 session (P2), up to the limit of P204.
    Ap2(Box<ap2::Ap2Active>),
    /// A new session starts at this time (P142).
    Waiting(Instant),
    /// The start fell due and waits for its connect's turn (P222); `ap2`
    /// when it goes over AirPlay 2, so it holds that place (P169).
    Queued {
        ap2: bool,
    },
    /// Waits for discovery to list it able to play again (P215).
    Unannounced,
    /// Waits for the user (P142).
    Failed,
    /// Nothing runs: after a teardown during shutdown.
    Idle,
}

impl Phase {
    /// Its session reached the stream.
    fn played(&self) -> bool {
        match self {
            Phase::Active(active) => active.played,
            Phase::Ap2(active) => active.played,
            _ => false,
        }
    }
}

/// A pairing the host asked for: the legacy one of an Apple TV (P46), or a
/// PIN pairing on the AirPlay 2 path while the switch is on (P61, P170).
enum Job {
    Legacy(Box<Pairing>),
    HomeKit(Box<PinPairing>),
}

impl Job {
    fn state(&self) -> PairingState {
        match self {
            Job::Legacy(pairing) => pairing.state(),
            Job::HomeKit(pairing) => pairing.state(),
        }
    }

    fn poll_output(&mut self) -> Option<pairing::Output> {
        match self {
            Job::Legacy(pairing) => pairing.poll_output(),
            Job::HomeKit(pairing) => pairing.poll_output(),
        }
    }

    fn poll_timeout(&self) -> Option<Instant> {
        match self {
            Job::Legacy(pairing) => pairing.poll_timeout(),
            Job::HomeKit(pairing) => pairing.poll_timeout(),
        }
    }

    fn handle_timeout(&mut self, now: Instant) {
        match self {
            Job::Legacy(pairing) => pairing.handle_timeout(now),
            Job::HomeKit(pairing) => pairing.handle_timeout(now),
        }
    }

    fn handle_connected(&mut self, now: Instant) {
        match self {
            Job::Legacy(pairing) => pairing.handle_connected(now),
            Job::HomeKit(pairing) => pairing.handle_connected(now),
        }
    }

    fn handle_connect_failed(&mut self, now: Instant) {
        match self {
            Job::Legacy(pairing) => pairing.handle_connect_failed(now),
            Job::HomeKit(pairing) => pairing.handle_connect_failed(now),
        }
    }

    fn handle_input(&mut self, bytes: &[u8], now: Instant) {
        match self {
            Job::Legacy(pairing) => pairing.handle_input(bytes, now),
            Job::HomeKit(pairing) => pairing.handle_input(bytes, now),
        }
    }

    fn handle_connection_closed(&mut self, now: Instant) {
        match self {
            Job::Legacy(pairing) => pairing.handle_connection_closed(now),
            Job::HomeKit(pairing) => pairing.handle_connection_closed(now),
        }
    }

    /// A PIN while none is awaited is ignored (Sender::submit_pin).
    fn submit_pin(&mut self, pin: &str, now: Instant) {
        let _ = match self {
            Job::Legacy(pairing) => pairing.submit_pin(pin, &mut OsEntropy, now),
            Job::HomeKit(pairing) => pairing.submit_pin(pin, now),
        };
    }

    fn cancel(&mut self, now: Instant) {
        match self {
            Job::Legacy(pairing) => pairing.cancel(),
            Job::HomeKit(pairing) => pairing.cancel(now),
        }
    }
}

/// What waits in the connect queue (P222).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Turn {
    Session(DeviceKey),
    /// A pairing the host asked for outside a session (P47, P153).
    Pairing(DeviceKey),
}

/// A pairing in progress, on a connection of its own (P47).
struct PairingRun {
    key: SessionKey,
    pairing: Job,
    /// The connect attempt in progress, so a late result of an earlier one
    /// is dropped.
    attempt: u32,
    io: Option<RtspIo>,
    /// A legacy pairing that may go on to the AirPlay 2 path (P220).
    switch: Option<Box<outcomes::Switch>>,
}

/// A speaker the host added.
struct Speaker {
    device: Device,
    options: SpeakerOptions,
    counters: Arc<SpeakerCounters>,
    backoff: Backoff,
    phase: Phase,
    /// The host removed it: forget it once its session is closed.
    removing: bool,
    /// The AirPlay 1 attempt ended in Unsupported or Refused, which sends
    /// the speaker to the AirPlay 2 path while the switch is on (P2). A
    /// target member reads only this one (P177); the device's outcome lives
    /// in `Driver::airplay1_outcomes` (P218).
    airplay1_outcome: Option<ErrorKind>,
    /// Refused only because 16 AirPlay 2 sessions ran (P204): it starts
    /// once one of them ends for good (P169).
    ap2_waiting: bool,
    /// Refused because it takes only PTP and the service runs in another
    /// address family: it starts once no session holds the service (P205).
    ptp_waiting: bool,
    /// When it was refused for either, as a count of such refusals: the
    /// lowest waiting one is the first refused (P169).
    ap2_refusal: u64,
    /// Its AirPlay 2 session failed and waits for its own retry, so it
    /// keeps its AirPlay 2 place (P169, P204).
    ap2_retry: bool,
    /// The target the host added it with (P177).
    target: Option<TargetId>,
    /// The host asked for its volume (P122), so a new AirPlay 2 session
    /// reads once after its initial volume (P184).
    reads_volume: bool,
    /// How the start queues when `Phase::Waiting` falls due (P222).
    next_start: StartKind,
    /// Reported Connecting while it waited for its turn (P224).
    told_connecting: bool,
    /// How its last start queued, which a P228 restart queues as again.
    started_as: StartKind,
    /// A P228 restart waits for its turn: its connect is the start it
    /// replaces, not counted again.
    restarting: bool,
    /// Its retry waits out a back-off the receiver asked for (P154), which
    /// discovery listing it again doesn't cut short (P142).
    receiver_wait: bool,
    /// Its AirPlay 2 setup failed, so its sessions go over AirPlay 1 until
    /// the host adds it again (P231).
    airplay1_fallback: bool,
    /// The receiver closed its session: the end of the evidence window and
    /// the `gid` it advertised then (P249).
    evidence: Option<(Instant, Option<String>)>,
    /// The receiver closed its session and it hasn't played since, so a
    /// Busy answer means it was taken (P249).
    after_close: bool,
    /// Its session was lost without that close and it hasn't played since,
    /// so a Busy answer is probed for another sender: the `gid` advertised
    /// at the loss (P266).
    after_loss: Option<Option<String>>,
}

impl Speaker {
    fn new(
        device: Device,
        options: SpeakerOptions,
        counters: Arc<SpeakerCounters>,
        target: Option<TargetId>,
        retry_unit: Duration,
    ) -> Speaker {
        Speaker {
            device,
            options,
            counters,
            backoff: Backoff::with_unit(retry_unit),
            phase: Phase::Idle,
            removing: false,
            airplay1_outcome: None,
            ap2_waiting: false,
            ptp_waiting: false,
            ap2_refusal: 0,
            ap2_retry: false,
            reads_volume: false,
            target,
            next_start: StartKind::Host,
            told_connecting: false,
            started_as: StartKind::Host,
            restarting: false,
            receiver_wait: false,
            airplay1_fallback: false,
            evidence: None,
            after_close: false,
            after_loss: None,
        }
    }

    /// Runs an AirPlay 2 session, waits to retry it, or waits for the turn
    /// of a session that will (P169, P204, P222).
    fn holds_ap2(&self) -> bool {
        match self.phase {
            Phase::Ap2(_) => true,
            Phase::Waiting(_) => self.ap2_retry,
            Phase::Queued { ap2 } => ap2 || self.ap2_retry,
            _ => false,
        }
    }

    /// Waits for its turn, then starts as `kind` (P222).
    fn wait_until(&mut self, at: Instant, kind: StartKind) {
        self.phase = Phase::Waiting(at);
        self.next_start = kind;
    }
}

/// What a connect and its setup read from a device's records (P142): the
/// port and addresses of both services, the verdict without its busy hint
/// (from `pw`, flags bits 3, 7 and 9, `cn`, `et`, `tp`, `sr`, `ss`, `ch`,
/// the model and the features, P16), the `cn` list (P74), `et` (P45, P60),
/// both `pk` keys, the features (P14, P60) and `srcvers`. Flags bit 17
/// (P15), the group keys and the other version keys (P19) are left out.
#[derive(PartialEq)]
struct ConnectInputs<'a> {
    raop: Option<(u16, &'a [ScopedAddr])>,
    airplay: Option<(u16, &'a [ScopedAddr])>,
    verdict: Verdict,
    codecs: Option<&'a [u64]>,
    encryption: Option<&'a [u64]>,
    raop_key: Option<&'a [u8]>,
    airplay_key: Option<&'a [u8; 32]>,
    features: Features,
    source_version: Option<&'a str>,
}

impl ConnectInputs<'_> {
    fn of(device: &Device) -> ConnectInputs<'_> {
        fn at(service: Option<&Endpoint>) -> Option<(u16, &[ScopedAddr])> {
            service.map(|service| (service.port, service.addresses.as_slice()))
        }
        let raop = device.raop_txt.as_ref();
        let airplay = device.airplay_txt.as_ref();
        ConnectInputs {
            raop: at(device.raop.as_ref()),
            airplay: at(device.airplay.as_ref()),
            verdict: Verdict {
                busy_hint: false,
                ..device.verdict
            },
            codecs: raop.and_then(|txt| txt.codecs.as_deref()),
            encryption: raop.and_then(|txt| txt.encryption.as_deref()),
            raop_key: raop.and_then(|txt| txt.public_key.as_deref()),
            airplay_key: airplay.and_then(|txt| txt.public_key.as_ref()),
            features: device.features(),
            source_version: airplay.and_then(|txt| txt.source_version.as_deref()),
        }
    }
}

pub(crate) struct Driver {
    stream: Stream,
    inputs: mpsc::Receiver<Input>,
    /// A sender for the I/O threads, into the same channel.
    io_sink: mpsc::Sender<Input>,
    events: mpsc::SyncSender<SenderEvent>,
    /// Events that found the channel full, sent in order once it has room
    /// (P237).
    held_events: RefCell<VecDeque<SenderEvent>>,
    latency_frames: Arc<AtomicU32>,
    sounding: Arc<AtomicBool>,
    speakers: BTreeMap<DeviceKey, Speaker>,
    sessions: HashMap<SessionKey, DeviceKey>,
    pairings: BTreeMap<DeviceKey, PairingRun>,
    pairing_sessions: HashMap<SessionKey, DeviceKey>,
    /// The connections of AirPlay 2 PIN pairings that paired, waiting for
    /// the speaker's session (P153).
    held: BTreeMap<DeviceKey, ap2::Held>,
    /// How long a held pairing connection waits to be claimed (P153).
    held_for: Duration,
    /// What one second of a speaker's retry schedule lasts (P142).
    retry_unit: Duration,
    /// How long no retry starts after a receiver's close (P249).
    evidence_window: Option<Duration>,
    /// Every `groupUUID` this sender used, lowercased (P249).
    own_groups: BTreeSet<String>,
    /// Speakers removed after the receiver closed them, so a Busy answer
    /// once the host takes them back is still Taken (P249).
    closed_removed: BTreeSet<DeviceKey>,
    /// Speakers last reported Taken: no target takes them up until the host
    /// starts them (P181).
    taken: BTreeSet<DeviceKey>,
    /// The `GET /info` probes waiting for an answer (P249 (b)).
    info_probes: HashMap<SessionKey, DeviceKey>,
    /// How often an AirPlay 2 session posts its feedback (P132).
    feedback_interval: Duration,
    /// AirPlay 2 sessions at once (P204).
    ap2_sessions: usize,
    stream_ids: HashMap<stream::SpeakerId, DeviceKey>,
    next_session: u64,
    /// Refusals for an AirPlay 2 place or the PTP service so far (P169,
    /// P204, P205).
    ap2_refusals: u64,
    directory: Directory,
    browser: Option<Box<dyn Browser + Send>>,
    /// Services an earlier browser found that the running one has not yet,
    /// and until when it may (P18).
    unconfirmed: BTreeMap<(ServiceKind, String), (DeviceKey, Instant)>,
    reported: BTreeSet<DeviceKey>,
    /// What is playing, and when the host set it.
    now_playing: Option<(NowPlaying, Instant)>,
    retired: Vec<JoinHandle<()>>,
    /// The threads of a closed PTP service, which keep its ports bound
    /// until they end (P158).
    ptp_closing: Vec<JoinHandle<()>>,
    /// Set by shutdown: sessions still open at this time are closed.
    stopping: Option<Instant>,
    /// The AirPlay 2 switch (P2, P170).
    airplay2: bool,
    /// The AirPlay 2 preference (P214).
    airplay2_preferred: bool,
    /// The timing entry of each device: the host's, or the timing a
    /// session SETUP took during this run (P157, P217).
    timing_memory: BTreeMap<DeviceKey, TimingMemory>,
    /// HomeKit credentials a password pairing gave during this run (P152).
    homekit: BTreeMap<DeviceKey, HomeKitCredentials>,
    /// Devices whose HomeKit credentials an answer turned down during this
    /// run (P154); a new pairing takes them off.
    homekit_turned_down: BTreeSet<DeviceKey>,
    /// The random device ID of the AirPlay 2 session SETUP (P5, P43).
    device_id: [u8; 6],
    /// The PTP service, bound only while an AirPlay 2 session may need it
    /// (P158, P170).
    ptp: Option<ap2::PtpRun>,
    ptp_ports: crate::ptp::PtpPorts,
    ptp_receiver_ports: crate::ptp::PtpPorts,
    /// The host was told that PTP is unavailable (P158).
    ptp_unavailable_told: bool,
    /// The stereo pairs and home theater groups in view (P176).
    targets: Targets,
    /// The targets the host added (P177).
    driven: BTreeMap<TargetId, targets::TargetRun>,
    /// When the sender last tore down a member of a target (P181).
    teardowns: HashMap<DeviceKey, Instant>,
    /// Speakers told their session goes without PTP because the service
    /// runs in another address family (P158, P179).
    ptp_family_told: BTreeSet<DeviceKey>,
    /// The PTP family of a speaker's next session after one connected
    /// outside the service's: IPv6 when true, or None for NTP only (P158,
    /// P179).
    ptp_restart: BTreeMap<DeviceKey, Option<bool>>,
    /// The family, IPv6 when true, the PTP service moved to for a speaker:
    /// its later sessions start there while it still has an address in it.
    ptp_moved: BTreeMap<DeviceKey, bool>,
    /// Speakers whose current session is the restart after a move, so a
    /// fallback in it goes to NTP instead of moving the service back.
    ptp_retrying: BTreeSet<DeviceKey>,
    /// Speakers whose current session goes without PTP because the service
    /// runs in another family: a timing refusal from it is a wait (P205).
    ptp_excluded: BTreeSet<DeviceKey>,
    /// The PTP service closed: receivers waiting for it start (P205).
    ptp_freed: bool,
    /// A receiver entered or left the SETPEERS list (P207, P209).
    peers_dirty: bool,
    /// Speakers set up again after a refused SETPEERS update, once per run
    /// (P210).
    peers_set_up_again: BTreeSet<DeviceKey>,
    /// The remote-control command server (P186 to P195).
    dacp: super::remote::Server,
    /// The AirPlay 1 outcome that moved each device to the AirPlay 2 path,
    /// for this run only (P218).
    airplay1_outcomes: BTreeMap<DeviceKey, ErrorKind>,
    /// Sessions and pairings waiting for their connect's turn (P222).
    connects: ConnectQueue<Turn>,
    /// The pairings the host asked for that wait for their turn.
    queued_pairings: BTreeMap<DeviceKey, (Box<Device>, Option<Secret>)>,
    /// Inputs handled since the last flush, against [`INPUTS_PER_TURN`].
    turn_inputs: usize,
    /// The bad-network switch of a test launch, keyed by speaker and
    /// destination so each path keeps its order (P253).
    bad_network: Option<Shaper<(stream::SpeakerId, std::net::SocketAddr), Transmit>>,
    /// The public key of the encrypted AirPlay 1 form (P59).
    receiver_key: Option<ReceiverKey>,
}

impl Driver {
    pub(crate) fn new(
        stream: Stream,
        inputs: mpsc::Receiver<Input>,
        io_sink: mpsc::Sender<Input>,
        events: mpsc::SyncSender<SenderEvent>,
        latency_frames: Arc<AtomicU32>,
    ) -> Driver {
        let sink = io_sink.clone();
        let dacp = super::remote::Server::new(Arc::new(move |input| {
            sink.send(Input::Remote(input)).is_ok()
        }));
        Driver {
            stream,
            inputs,
            io_sink,
            events,
            held_events: RefCell::new(VecDeque::new()),
            latency_frames,
            sounding: Arc::new(AtomicBool::new(false)),
            speakers: BTreeMap::new(),
            sessions: HashMap::new(),
            pairings: BTreeMap::new(),
            pairing_sessions: HashMap::new(),
            held: BTreeMap::new(),
            held_for: super::PAIRING_HOLD,
            retry_unit: Duration::from_secs(1),
            evidence_window: Some(crate::takeover::EVIDENCE_WINDOW),
            own_groups: BTreeSet::new(),
            closed_removed: BTreeSet::new(),
            taken: BTreeSet::new(),
            info_probes: HashMap::new(),
            feedback_interval: crate::ap2::session::FEEDBACK_INTERVAL,
            ap2_sessions: super::AIRPLAY2_SESSIONS,
            stream_ids: HashMap::new(),
            next_session: 0,
            ap2_refusals: 0,
            directory: Directory::new(),
            browser: None,
            unconfirmed: BTreeMap::new(),
            reported: BTreeSet::new(),
            now_playing: None,
            retired: Vec::new(),
            ptp_closing: Vec::new(),
            stopping: None,
            airplay2: false,
            airplay2_preferred: false,
            timing_memory: BTreeMap::new(),
            homekit: BTreeMap::new(),
            homekit_turned_down: BTreeSet::new(),
            device_id: random_device_id(),
            ptp: None,
            ptp_ports: crate::ptp::PtpPorts::default(),
            ptp_receiver_ports: crate::ptp::PtpPorts::default(),
            ptp_unavailable_told: false,
            targets: Targets::new(),
            driven: BTreeMap::new(),
            teardowns: HashMap::new(),
            ptp_family_told: BTreeSet::new(),
            ptp_restart: BTreeMap::new(),
            ptp_moved: BTreeMap::new(),
            ptp_retrying: BTreeSet::new(),
            ptp_excluded: BTreeSet::new(),
            ptp_freed: false,
            peers_dirty: false,
            peers_set_up_again: BTreeSet::new(),
            dacp,
            airplay1_outcomes: BTreeMap::new(),
            connects: ConnectQueue::new(),
            queued_pairings: BTreeMap::new(),
            turn_inputs: 0,
            bad_network: None,
            receiver_key: None,
        }
    }

    pub(crate) fn with_bad_network(mut self, config: Option<BadNetwork>) -> Driver {
        self.bad_network = config.map(|config| {
            let mut seed = [0u8; 8];
            // Without the OS source the draws only repeat between runs.
            let _ = OsEntropy.fill(&mut seed);
            Shaper::new(config, u64::from_le_bytes(seed))
        });
        self
    }

    pub(crate) fn with_ptp_ports(
        mut self,
        local: crate::ptp::PtpPorts,
        receiver: crate::ptp::PtpPorts,
    ) -> Driver {
        self.ptp_ports = local;
        self.ptp_receiver_ports = receiver;
        self
    }

    pub(crate) fn with_airplay2_sessions(mut self, sessions: usize) -> Driver {
        self.ap2_sessions = sessions;
        self
    }

    /// Where the driver publishes whether a speaker sounds (P201).
    pub(crate) fn with_sounding(mut self, sounding: Arc<AtomicBool>) -> Driver {
        self.sounding = sounding;
        self
    }

    pub(crate) fn dacp_counters(&self) -> Arc<super::DacpCounters> {
        self.dacp.counters()
    }

    pub(crate) fn with_evidence_window(mut self, window: Option<Duration>) -> Driver {
        self.evidence_window = window;
        self
    }

    pub(crate) fn with_receiver_key(mut self, key: Option<ReceiverKey>) -> Driver {
        self.receiver_key = key;
        self
    }

    pub(crate) fn with_retry_unit(mut self, unit: Duration) -> Driver {
        self.retry_unit = unit;
        self
    }

    pub(crate) fn with_feedback_interval(mut self, interval: Duration) -> Driver {
        self.feedback_interval = interval;
        self
    }

    pub(crate) fn with_dacp_timeouts(mut self, idle: Duration, strike_window: Duration) -> Driver {
        self.dacp.set_timeouts(idle, strike_window);
        self
    }

    pub(crate) fn with_dacp_linger(mut self, linger: Duration) -> Driver {
        self.dacp.set_linger(linger);
        self
    }

    pub(crate) fn with_pairing_hold(mut self, hold: Duration) -> Driver {
        self.held_for = hold;
        self
    }

    pub(crate) fn with_airplay2(
        mut self,
        on: bool,
        preferred: bool,
        device_id: Option<[u8; 6]>,
    ) -> Driver {
        self.airplay2 = on;
        self.airplay2_preferred = preferred;
        if let Some(id) = device_id {
            self.device_id = id;
        }
        self
    }

    pub(crate) fn run(mut self) {
        self.emit(SenderEvent::Timeline {
            latency: self.stream.latency(),
            origin: self.stream.origin(),
            restarted: false,
        });
        loop {
            self.send_held_events();
            // Inputs already queued go first, so a stalled turn never times
            // out an answer it holds (P134).
            self.wait(Instant::now());
            let now = Instant::now();
            self.run_timers(now);
            self.flush(now);
            self.turn_inputs = 0;
            self.remote_turn(now);
            self.report_missing_members();
            if self.finished(Instant::now()) {
                break;
            }
            let deadline = self.next_deadline(Instant::now());
            self.wait(deadline);
        }
        self.close_all();
        self.join_threads(Instant::now() + THREAD_GRACE);
    }

    /// Joins the I/O threads that end by `deadline`. A thread still running
    /// then is blocked in a send that only its own timeout ends; it holds
    /// nothing but its socket, and is left to end by itself (P129).
    fn join_threads(&mut self, deadline: Instant) {
        let closing = std::mem::take(&mut self.ptp_closing);
        self.retired.extend(closing);
        loop {
            let (done, running): (Vec<_>, Vec<_>) = self
                .retired
                .drain(..)
                .partition(|handle| handle.is_finished());
            self.retired = running;
            for handle in done {
                let _ = handle.join();
            }
            if self.retired.is_empty() || Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        self.retired.clear();
    }

    /// Sends held events in order until the channel is full.
    fn send_held_events(&self) {
        let mut held = self.held_events.borrow_mut();
        while let Some(event) = held.pop_front() {
            match self.events.try_send(event) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(event)) => {
                    held.push_front(event);
                    return;
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    held.clear();
                    return;
                }
            }
        }
    }

    /// Sends `event`, or holds it while the host is behind (P237): a debug
    /// line is dropped, a newer report replaces a held one of its kind, and
    /// at the ceiling the oldest replaceable report goes first.
    fn emit(&self, event: SenderEvent) {
        self.send_held_events();
        let mut held = self.held_events.borrow_mut();
        let event = if held.is_empty() {
            match self.events.try_send(event) {
                Err(mpsc::TrySendError::Full(event)) => event,
                _ => return,
            }
        } else {
            event
        };
        if matches!(
            event,
            SenderEvent::RemoteLog(_)
                | SenderEvent::Speaker {
                    event: SpeakerEvent::Trace(_),
                    ..
                }
        ) {
            return;
        }
        held.retain(|older| !replaces(&event, older));
        if held.len() >= MAX_HELD_EVENTS {
            let oldest = held.iter().position(|older| replaces(older, older));
            held.remove(oldest.unwrap_or(0));
        }
        held.push_back(event);
    }

    fn emit_speaker(&self, key: &DeviceKey, event: SpeakerEvent) {
        self.emit(SenderEvent::Speaker {
            key: key.clone(),
            event,
        });
    }

    fn notify(&self) -> impl transport::Notify {
        let sink = self.io_sink.clone();
        move |event| sink.send(Input::Io(event)).is_ok()
    }

    /// Handles what is waiting, or waits until `deadline` for something.
    fn wait(&mut self, deadline: Instant) {
        let mut handled = 0;
        while self.turn_inputs < INPUTS_PER_TURN {
            let Ok(input) = self.inputs.try_recv() else {
                break;
            };
            self.handle(input);
            self.turn_inputs += 1;
            handled += 1;
        }
        if handled > 0 || self.turn_inputs == INPUTS_PER_TURN {
            return;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        if left > PRECISE_WAIT {
            if let Ok(input) = self.inputs.recv_timeout(left - PRECISE_WAIT) {
                self.handle(input);
                self.turn_inputs += 1;
            }
            return;
        }
        thread::sleep(left);
    }

    fn handle(&mut self, input: Input) {
        let now = Instant::now();
        match input {
            Input::Command(command) => self.command(*command, now),
            Input::Io(event) => self.io_event(event, now),
            Input::Remote(input) => self.remote_input(input),
            Input::Computed { session, done } => self.computed(session, *done, now),
        }
    }

    /// Runs a pair-setup's SRP step off this thread: the key exchange
    /// takes long enough to hold back a playing speaker's packets (P223).
    fn compute(&mut self, session: SessionKey, work: SrpWork) {
        self.offload(session, work, SrpWork::run);
    }

    /// Runs `run` on `work` off this thread; a panic in it, or a thread
    /// that can't start, hands back a failed step at once instead of at the
    /// step's deadline.
    fn offload(&mut self, session: SessionKey, work: SrpWork, run: fn(SrpWork) -> SrpDone) {
        let sink = self.io_sink.clone();
        let failed = self.io_sink.clone();
        let stopped = Box::new(work.stopped());
        let unstarted = Box::new(work.stopped());
        let spawned = transport::spawn(
            "airplay-srp",
            move || {
                let done = Box::new(run(work));
                let _ = sink.send(Input::Computed { session, done });
            },
            move || {
                let _ = failed.send(Input::Computed {
                    session,
                    done: stopped,
                });
            },
        );
        match spawned {
            Ok(handle) => self.retired.push(handle),
            Err(_) => {
                let _ = self.io_sink.send(Input::Computed {
                    session,
                    done: unstarted,
                });
            }
        }
    }

    fn computed(&mut self, session: SessionKey, done: SrpDone, now: Instant) {
        if let Some(key) = self.pairing_sessions.get(&session).cloned() {
            if let Some(PairingRun {
                pairing: Job::HomeKit(pairing),
                ..
            }) = self.pairings.get_mut(&key)
            {
                pairing.handle_computed(done, now);
            }
            return;
        }
        let Some(key) = self.sessions.get(&session).cloned() else {
            return;
        };
        if let Some(active) = self.ap2_active(&key)
            && active.key == session
        {
            active.session.handle_computed(done, now);
        }
    }

    fn next_deadline(&self, now: Instant) -> Instant {
        let mut next = now + IDLE_TURN;
        if let Some(at) = self.stream.poll_timeout() {
            next = next.min(at);
        }
        if let Some(at) = self.ptp.as_ref().and_then(|run| run.service.poll_timeout()) {
            next = next.min(at);
        }
        for speaker in self.speakers.values() {
            match &speaker.phase {
                Phase::Active(active) => {
                    if let Some(at) = active.session.poll_timeout() {
                        next = next.min(at);
                    }
                }
                Phase::Ap2(active) => {
                    if let Some(at) = active.session.poll_timeout() {
                        next = next.min(at);
                    }
                }
                Phase::Waiting(at) => next = next.min(*at),
                Phase::Queued { .. } | Phase::Unannounced | Phase::Failed | Phase::Idle => {}
            }
            if let Some((until, _)) = &speaker.evidence {
                next = next.min(*until);
            }
        }
        if let Some(at) = self.connects.poll_timeout() {
            next = next.min(at);
        }
        for run in self.pairings.values() {
            if let Some(at) = run.pairing.poll_timeout() {
                next = next.min(at);
            }
        }
        for held in self.held.values() {
            next = next.min(held.until);
        }
        if self.browser.is_some() {
            next = next.min(now + DISCOVERY_POLL);
        }
        if let Some(stopping) = self.stopping {
            next = next.min(stopping);
        }
        if let Some(at) = self.dacp.poll_timeout() {
            next = next.min(at);
        }
        if let Some(at) = self.bad_network.as_ref().and_then(Shaper::next_due) {
            next = next.min(at);
        }
        next
    }

    fn finished(&self, now: Instant) -> bool {
        let Some(stopping) = self.stopping else {
            return false;
        };
        let open = self
            .speakers
            .values()
            .any(|speaker| matches!(speaker.phase, Phase::Active(_) | Phase::Ap2(_)));
        !open || now >= stopping
    }

    fn run_timers(&mut self, now: Instant) {
        if self.stream.poll_timeout().is_some_and(|at| at <= now) {
            self.stream.handle_timeout(now);
        }
        self.sounding
            .store(self.stream.is_sounding(now), Ordering::Relaxed);
        if let Some(run) = &mut self.ptp
            && run.service.poll_timeout().is_some_and(|at| at <= now)
        {
            run.service.handle_timeout(now);
        }
        let mut due = Vec::new();
        for (key, speaker) in &mut self.speakers {
            match &mut speaker.phase {
                Phase::Active(active) => {
                    if active.session.poll_timeout().is_some_and(|at| at <= now) {
                        active.session.handle_timeout(now);
                    }
                }
                Phase::Ap2(active) => {
                    if active.session.poll_timeout().is_some_and(|at| at <= now) {
                        active.session.handle_timeout(now);
                    }
                }
                Phase::Waiting(at) if *at <= now && self.stopping.is_none() => {
                    due.push((key.clone(), speaker.next_start, *at));
                }
                _ => {}
            }
        }
        due.sort_by_key(|(_, _, at)| *at);
        self.start_sessions(due, now);
        self.end_evidence_windows(now);
        for run in self.pairings.values_mut() {
            if run.pairing.poll_timeout().is_some_and(|at| at <= now) {
                run.pairing.handle_timeout(now);
            }
        }
        let unclaimed: Vec<DeviceKey> = self
            .held
            .iter()
            .filter(|(_, held)| held.until <= now)
            .map(|(key, _)| key.clone())
            .collect();
        for key in unclaimed {
            self.drop_held(&key);
        }
        self.poll_discovery(now);
        let (done, running): (Vec<_>, Vec<_>) = self
            .retired
            .drain(..)
            .partition(|handle| handle.is_finished());
        self.retired = running;
        for handle in done {
            let _ = handle.join();
        }
    }

    /// Hands every output where it goes, until nothing more comes.
    fn flush(&mut self, now: Instant) {
        loop {
            let mut progressed = false;
            if std::mem::take(&mut self.peers_dirty) {
                progressed = true;
                self.refresh_peers(now);
            }
            if std::mem::take(&mut self.ptp_freed) {
                progressed = true;
                self.wake_ptp_waiters(now);
            }
            self.warn_outranked();
            let keys: Vec<DeviceKey> = self
                .speakers
                .iter()
                .filter(|(_, speaker)| matches!(speaker.phase, Phase::Active(_)))
                .map(|(key, _)| key.clone())
                .collect();
            for key in keys {
                while let Some(output) = self.next_output(&key) {
                    progressed = true;
                    self.apply_output(&key, output, now);
                }
            }
            let ap2: Vec<DeviceKey> = self
                .speakers
                .iter()
                .filter(|(_, speaker)| matches!(speaker.phase, Phase::Ap2(_)))
                .map(|(key, _)| key.clone())
                .collect();
            for key in ap2 {
                while let Some(output) = self.next_ap2_output(&key) {
                    progressed = true;
                    self.apply_ap2_output(&key, output, now);
                }
                if let Some((session, work)) = self
                    .ap2_active(&key)
                    .and_then(|active| Some((active.key, active.session.take_work()?)))
                {
                    self.compute(session, work);
                }
            }
            let pairings: Vec<DeviceKey> = self.pairings.keys().cloned().collect();
            for key in pairings {
                while let Some(output) = self
                    .pairings
                    .get_mut(&key)
                    .and_then(|run| run.pairing.poll_output())
                {
                    progressed = true;
                    self.apply_pairing_output(&key, output, now);
                }
                if let Some(PairingRun {
                    key: session,
                    pairing: Job::HomeKit(pairing),
                    ..
                }) = self.pairings.get_mut(&key)
                    && let Some(work) = pairing.take_work()
                {
                    let session = *session;
                    self.compute(session, work);
                }
                if self
                    .pairings
                    .get(&key)
                    .is_some_and(|run| run.pairing.state() == PairingState::Closed)
                {
                    self.finish_pairing(&key, now);
                }
            }
            while let Some(transmit) = self.stream.poll_transmit() {
                progressed = true;
                self.transmit(transmit, now);
            }
            while let Some(transmit) = self
                .bad_network
                .as_mut()
                .and_then(|shaper| shaper.pop_due(now))
            {
                progressed = true;
                self.send_transmit(transmit, now);
            }
            if self.send_ptp() {
                progressed = true;
            }
            if self.delay_flushes(now) {
                progressed = true;
            }
            while let Some(event) = self.stream.poll_event() {
                progressed = true;
                self.stream_event(event, now);
            }
            if !progressed {
                break;
            }
        }
    }

    fn active(&mut self, key: &DeviceKey) -> Option<&mut Active> {
        match &mut self.speakers.get_mut(key)?.phase {
            Phase::Active(active) => Some(active),
            _ => None,
        }
    }

    fn next_output(&mut self, key: &DeviceKey) -> Option<Output> {
        self.active(key)?.session.poll_output()
    }

    fn apply_output(&mut self, key: &DeviceKey, output: Output, now: Instant) {
        match output {
            Output::Connect(address) => {
                let notify = self.notify();
                let Some(active) = self.active(key) else {
                    return;
                };
                active.attempt += 1;
                if transport::connect(active.key, active.attempt, address, notify).is_err() {
                    active.session.handle_connect_failed(now);
                }
            }
            Output::Send(bytes) => {
                if let Some(io) = self.active(key).and_then(|active| active.io.as_ref()) {
                    io.write(bytes);
                }
            }
            Output::Close => self.release(key),
            Output::Event(event) => self.session_event(key, event, now),
        }
        // Packets stop as soon as the session no longer plays (P35, P129).
        let stopped = self
            .active(key)
            .filter(|active| !active.session.media_allowed())
            .and_then(|active| active.stream_id.take());
        if let Some(id) = stopped {
            self.stream.remove_speaker(id);
            self.stream_ids.remove(&id);
        }
    }

    fn apply_pairing_output(&mut self, key: &DeviceKey, output: pairing::Output, now: Instant) {
        let notify = self.notify();
        let Some(run) = self.pairings.get_mut(key) else {
            return;
        };
        match output {
            pairing::Output::Connect(address) => {
                run.attempt += 1;
                if transport::connect(run.key, run.attempt, address, notify).is_err() {
                    run.pairing.handle_connect_failed(now);
                }
            }
            pairing::Output::Send(bytes) => {
                if let Some(io) = &run.io {
                    io.write(bytes);
                }
            }
            pairing::Output::Close => {
                if let Some(io) = run.io.take() {
                    self.retired.extend(io.close());
                }
            }
            pairing::Output::Event(event) => {
                if let PairingEvent::Failed { error, .. } = &event
                    && self.switch_pairing(key, error, now)
                {
                    return;
                }
                if let PairingEvent::HomeKitPaired(credentials)
                | PairingEvent::PairedUnverified(credentials) = &event
                {
                    self.keep_homekit(key, credentials.clone());
                }
                self.emit(SenderEvent::Pairing {
                    key: key.clone(),
                    event,
                })
            }
        }
    }

    /// Forgets a pairing, closing its connection if it is still open, and
    /// the connection of one that paired.
    fn end_pairing(&mut self, key: &DeviceKey) {
        if self.queued_pairings.remove(key).is_some() {
            self.connects.remove(&Turn::Pairing(key.clone()));
        }
        if let Some(mut run) = self.pairings.remove(key) {
            self.pairing_sessions.remove(&run.key);
            if let Some(io) = run.io.take() {
                self.retired.extend(io.close());
            }
        }
        self.drop_held(key);
    }

    /// A pairing ended. An AirPlay 2 PIN pairing that paired keeps its
    /// connection for the speaker's session (P153); any other closes.
    fn finish_pairing(&mut self, key: &DeviceKey, now: Instant) {
        let Some(run) = self.pairings.remove(key) else {
            return;
        };
        let PairingRun {
            key: session_key,
            pairing,
            attempt,
            io,
            switch: _,
        } = run;
        let session = match pairing {
            Job::HomeKit(pairing) => pairing.into_session(),
            Job::Legacy(_) => None,
        };
        match (session, io) {
            (Some(session), Some(io)) => self.hold(key, session_key, attempt, session, io, now),
            (_, io) => {
                self.pairing_sessions.remove(&session_key);
                if let Some(io) = io {
                    self.retired.extend(io.close());
                }
            }
        }
    }

    /// Starts a pairing with a device on a connection of its own (P47), with
    /// the speaker's password when the host gave one (P46); one already
    /// running for it is dropped. With the switch on, a device on the
    /// AirPlay 2 path, also through an outcome remembered for it (P218),
    /// gets the PIN pairing of P61 instead (P153, P219); a legacy pairing
    /// of an AirPlay 2 capable device may go on to it (P220). Its connect
    /// takes a turn in the queue (P222).
    fn start_pairing(&mut self, device: Device, password: Option<Secret>, now: Instant) {
        if self.stopping.is_some() {
            return;
        }
        let key = device.key.clone();
        self.end_pairing(&key);
        let homekit_paired = self.homekit_paired(&key);
        // A paired speaker never pairs again over the legacy path, which
        // goes to whoever published its RAOP record (P2).
        if homekit_paired && !self.airplay2 {
            let error = SessionError::new(ErrorKind::Unsupported(UnsupportedReason::AirPlay2Only));
            self.emit(SenderEvent::Pairing {
                key,
                event: PairingEvent::Failed {
                    error,
                    wrong_pin: false,
                },
            });
            return;
        }
        self.queued_pairings
            .insert(key.clone(), (Box::new(device), password));
        self.connects.push(Turn::Pairing(key), StartKind::Host, now);
        self.take_turns(now);
    }

    /// A queued pairing's turn came: it opens its connection. False when
    /// it ended before connecting.
    fn begin_pairing(&mut self, key: &DeviceKey, now: Instant) -> bool {
        let Some((device, password)) = self.queued_pairings.remove(key) else {
            return false;
        };
        let device = *device;
        let key = key.clone();
        let homekit_paired = self.homekit_paired(&key);
        let mut entropy = OsEntropy;
        let mut client = [0u8; 8];
        let ids = self.session_ids();
        let (Ok(ids), Ok(())) = (ids, entropy.fill(&mut client)) else {
            let mut error = SessionError::new(ErrorKind::PairingFailed);
            error.detail = Some("the random number source is unavailable");
            self.emit(SenderEvent::Pairing {
                key,
                event: PairingEvent::Failed {
                    error,
                    wrong_pin: false,
                },
            });
            return false;
        };
        let session_key = SessionKey(self.next_session);
        self.next_session += 1;
        let airplay1_outcome = self.airplay1_outcomes.get(&key).copied();
        let ap2 = self.airplay2
            && device.choose_path_preferring(
                true,
                self.airplay2_preferred,
                airplay1_outcome,
                homekit_paired,
            ) == Ok(ProtocolPath::AirPlay2);
        let switchable = self.airplay2
            && !ap2
            && device.choose_path(true, Some(ErrorKind::Refused)) == Ok(ProtocolPath::AirPlay2);
        let mut switch = None;
        let pairing = if ap2 {
            Job::HomeKit(Box::new(self.pin_pairing(&device, password, ids, now)))
        } else {
            if switchable {
                switch = Some(Box::new(outcomes::Switch {
                    device: device.clone(),
                    password: password.clone(),
                }));
            }
            Job::Legacy(Box::new(
                Pairing::new(
                    device.connect_socket_addrs(),
                    ids,
                    u64::from_be_bytes(client),
                    now,
                )
                .with_password(password)
                .for_airplay2_capable(device.verdict.airplay2),
            ))
        };
        self.pairing_sessions.insert(session_key, key.clone());
        self.pairings.insert(
            key,
            PairingRun {
                key: session_key,
                pairing,
                attempt: 0,
                io: None,
                switch,
            },
        );
        true
    }

    /// What a pairing's I/O threads report.
    fn pairing_io_event(&mut self, key: &DeviceKey, event: IoEvent, now: Instant) {
        let notify = self.notify();
        let Some(run) = self.pairings.get_mut(key) else {
            return self.held_io_event(key, &event);
        };
        match event {
            IoEvent::Connected {
                session,
                attempt,
                stream,
            } => {
                if attempt != run.attempt || run.pairing.state() != PairingState::Connecting {
                    return;
                }
                match RtspIo::open(session, attempt, stream, notify) {
                    Ok(io) => {
                        run.io = Some(io);
                        run.pairing.handle_connected(now);
                    }
                    Err(_) => run.pairing.handle_connect_failed(now),
                }
            }
            IoEvent::ConnectFailed { attempt, .. } => {
                if attempt == run.attempt {
                    run.pairing.handle_connect_failed(now);
                }
            }
            // Only the current connection's: a late event from an earlier
            // attempt is dropped.
            IoEvent::Rtsp { attempt, bytes, .. } => {
                if attempt == run.attempt {
                    run.pairing.handle_input(&bytes, now);
                }
            }
            IoEvent::RtspClosed { attempt, .. } => {
                if attempt == run.attempt {
                    run.pairing.handle_connection_closed(now);
                }
            }
            IoEvent::Control { .. }
            | IoEvent::TimingRequest { .. }
            | IoEvent::Ptp { .. }
            | IoEvent::Info { .. } => {}
        }
    }

    /// Applies each due delay change once its session can send the FLUSH at
    /// once; until then that session starts no other request (P100).
    fn delay_flushes(&mut self, now: Instant) -> bool {
        let mut applied = false;
        for id in self.stream.delays_due() {
            let Some(key) = self.stream_ids.get(&id).cloned() else {
                continue;
            };
            let free = match self.active(&key) {
                Some(active) => active.session.flush_slot(),
                None => self
                    .ap2_active(&key)
                    .is_none_or(|active| active.session.flush_slot()),
            };
            if free {
                self.stream.apply_delay(id, now);
                applied = true;
            }
        }
        applied
    }

    /// A session's FLUSH got its answer, success or not. A resume from a
    /// pause waits until no FLUSH of that session is queued or in flight,
    /// so the answer to an earlier delay FLUSH doesn't release it (P213).
    fn flush_answered(&mut self, key: &DeviceKey, now: Instant) {
        let id = match self.active(key) {
            Some(active) => (!active.session.flushing()).then_some(active.stream_id),
            None => self
                .ap2_active(key)
                .and_then(|active| (!active.session.flushing()).then_some(active.stream_id)),
        };
        if let Some(Some(id)) = id {
            self.stream.flush_answered(id, now);
        }
    }

    /// Closes a session's sockets and takes it off the stream (P141).
    fn release(&mut self, key: &DeviceKey) {
        let Some(active) = self.active(key) else {
            return;
        };
        let io = active.io.take();
        let stream_id = active.stream_id.take();
        if let Some(io) = io {
            self.retired.extend(io.close());
        }
        if let Some(id) = stream_id {
            self.stream.remove_speaker(id);
            self.stream_ids.remove(&id);
        }
    }

    /// Ends the active session's bookkeeping and sets the next phase.
    fn end_session(&mut self, key: &DeviceKey, phase: Phase) {
        self.release(key);
        self.release_ap2(key);
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        speaker.restarting = false;
        match std::mem::replace(&mut speaker.phase, phase) {
            Phase::Active(active) => {
                self.sessions.remove(&active.key);
                if let Some(end) = active.session.announce_end() {
                    let encrypted = active.session.encryption().is_some();
                    self.directory.note_announce(key, encrypted, end);
                }
            }
            Phase::Ap2(active) => {
                self.sessions.remove(&active.key);
                self.sessions.remove(&active.events_key);
                self.peers_dirty = true;
                self.close_unused_ptp();
            }
            Phase::Queued { .. } => {
                self.connects.remove(&Turn::Session(key.clone()));
            }
            Phase::Waiting(_) | Phase::Unannounced | Phase::Failed | Phase::Idle => {}
        }
    }

    fn session_event(&mut self, key: &DeviceKey, event: SessionEvent, now: Instant) {
        match event {
            SessionEvent::Methods(methods) => {
                self.emit_speaker(key, SpeakerEvent::Methods(methods))
            }
            SessionEvent::Server(server) => self.emit_speaker(key, SpeakerEvent::Server(server)),
            SessionEvent::AudioJack(jack) => self.emit_speaker(key, SpeakerEvent::AudioJack(jack)),
            SessionEvent::VolumeReported(db) => {
                self.emit_speaker(key, SpeakerEvent::VolumeReported(db))
            }
            SessionEvent::Warning(warning) => {
                self.emit_speaker(key, SpeakerEvent::Warning(warning))
            }
            SessionEvent::Trace(line) => self.emit_speaker(key, SpeakerEvent::Trace(line)),
            SessionEvent::Flushed { .. } => self.flush_answered(key, now),
            SessionEvent::Recording {
                first_seq,
                first_rtptime,
                audio_latency,
                destinations,
                ..
            } => self.on_recording(
                key,
                first_seq,
                first_rtptime,
                audio_latency,
                destinations,
                now,
            ),
            SessionEvent::Failed(error) => self.on_failed(key, error, now),
            SessionEvent::Closed => self.on_closed(key, now),
        }
    }

    /// RECORD succeeded: the speaker joins the running timeline (P103).
    fn on_recording(
        &mut self,
        key: &DeviceKey,
        first_seq: u16,
        first_rtptime: u32,
        audio_latency: Option<u32>,
        destinations: crate::session::MediaDestinations,
        now: Instant,
    ) {
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        let Phase::Active(active) = &mut speaker.phase else {
            return;
        };
        let config = SpeakerConfig {
            codec: active.codec,
            destinations,
            ssrc: active.session.ids().ssrc,
            first_seq,
            first_rtptime,
            delay: speaker.options.delay,
            software_volume: active.software_volume.then_some(speaker.options.volume),
            software_mute: active.software_mute,
            muted: speaker.options.volume == Volume::Muted,
            reported_latency: ReportedLatency::from_audio_latency(audio_latency),
            encryption: active
                .session
                .encryption()
                .map(|encryption| encryption.audio_key().clone()),
            airplay2: None,
        };
        let id = self
            .stream
            .add_speaker_with_counters(config, speaker.counters.clone(), now);
        active.stream_id = Some(id);
        active.played = true;
        speaker.backoff.on_playing();
        speaker.after_close = false;
        speaker.after_loss = None;
        self.stream_ids.insert(id, key.clone());
        self.emit_speaker(key, SpeakerEvent::State(SpeakerState::Playing));
        self.send_now_playing(key, now);
        self.forget_outcome(key, "an AirPlay 1 RECORD was answered with 200");
    }

    /// A session failed (P133): a PCM refusal is retried with ALAC at once
    /// (P74); anything else waits for the backoff, or for the user (P142).
    fn on_failed(&mut self, key: &DeviceKey, error: SessionError, now: Instant) {
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        let was_ap2 = matches!(speaker.phase, Phase::Ap2(_));
        // Only a session that played was taken; a close during its setup
        // is retried as before.
        let played = speaker.phase.played();
        let closing = speaker.removing || self.stopping.is_some();
        let alac_retry = error.fallback == Some(Codec::Alac) && !closing;
        // A refusal after an encrypted ANNOUNCE doesn't choose the path (P59).
        let key_sent = matches!(&speaker.phase, Phase::Active(active)
            if active.session.encryption().is_some() && active.session.announce_end().is_some());
        // An AirPlay 1 attempt that ended in Unsupported or Refused moves
        // the speaker to the AirPlay 2 path at once, when it is on (P2).
        let path_switch = self.airplay2
            && !closing
            && !alac_retry
            && !key_sent
            && !speaker.airplay1_fallback
            && matches!(speaker.phase, Phase::Active(_))
            && matches!(error.kind, ErrorKind::Unsupported(_) | ErrorKind::Refused)
            && speaker.device.choose_path(true, Some(error.kind)) == Ok(ProtocolPath::AirPlay2);
        if path_switch {
            speaker.airplay1_outcome = Some(error.kind);
        }
        let target = speaker.target.clone();
        if path_switch {
            self.remember_outcome(key, error.kind, "an AirPlay 1 attempt");
        }
        let fallback = was_ap2 && !closing && !alac_retry && self.falls_back(key, error.kind);
        // Soon after the sender's own TEARDOWN, a member that refuses or
        // asks for pairing is still letting go of the old session (P181).
        let settling = !closing
            && !alac_retry
            && !path_switch
            && !fallback
            && target.is_some()
            && self.settling(key, error.kind, now);
        if settling {
            self.teardowns.remove(key);
        }
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        speaker.receiver_wait = false;
        speaker.airplay1_fallback |= fallback;
        let plain = !closing && !alac_retry && !path_switch && !fallback && !settling;
        let held = plain && played && self.evidence_window.is_some() && error.closed_by_receiver();
        let taken = plain && error.kind == ErrorKind::Busy && speaker.after_close;
        let probe =
            plain && error.kind == ErrorKind::Busy && !taken && speaker.after_loss.is_some();
        if plain && !held && error.kind == ErrorKind::Lost && speaker.after_loss.is_none() {
            speaker.after_loss = Some(speaker.device.group_keys().gid.clone());
        }
        let retry_at = if closing || held || taken {
            None
        } else if alac_retry || path_switch || fallback {
            Some(now)
        } else if settling {
            speaker.backoff.on_failure(ErrorKind::Lost, now)
        } else if let Some(wait) = error.retry_after {
            speaker.receiver_wait = true;
            Some(speaker.backoff.on_receiver_state(wait, now))
        } else if error.own_network() {
            Some(speaker.backoff.on_own_network(now))
        } else if !was_ap2
            && error.unreachable == Some(UnreachableCause::Refused)
            && let Some(at) = speaker.backoff.on_refused_connect(now)
        {
            Some(at)
        } else {
            if !was_ap2 && !played && error.closed_by_receiver() {
                speaker.backoff.on_closed_in_setup(now);
            }
            speaker.backoff.on_failure(error.kind, now)
        };
        speaker.ap2_retry = was_ap2 && retry_at.is_some() && !fallback;
        speaker.next_start = StartKind::Retry;
        let next = match retry_at {
            _ if closing => Phase::Idle,
            Some(at) => Phase::Waiting(at),
            None => Phase::Failed,
        };
        self.end_session(key, next);
        // A refusal for the receiver's state is retried, so the host must not
        // read it as a request to pair again (P154).
        let reason = if error.retry_after.is_some() {
            UserReason::Refused
        } else {
            error.kind.user_reason()
        };
        if held || taken {
            self.yield_speaker(key, held, now);
        } else if probe && self.busy_evidence(key, now) {
            return;
        } else if fallback {
            self.log_fallback(key, error.kind);
        } else {
            self.emit_speaker(
                key,
                SpeakerEvent::Error(SpeakerError {
                    error,
                    reason,
                    retry_at,
                }),
            );
        }
        if closing {
            self.stopped(key, now);
        } else if alac_retry {
            self.directory.remember_pcm_refused(key);
            self.start_session(key, StartKind::Host, now);
        } else if path_switch || fallback {
            if let Some(id) = &target {
                self.move_target_to_airplay2(id, key, now);
            }
            self.start_session(key, StartKind::Host, now);
        } else if !held && !taken {
            let state = retry_at.map_or(SpeakerState::Failed, |at| SpeakerState::Retrying { at });
            self.emit_speaker(key, SpeakerEvent::State(state));
        }
        // A session that retries keeps its place; one that gave up hands it on.
        if was_ap2 && (retry_at.is_none() || fallback) {
            self.wake_ap2_waiter(now);
        }
    }

    /// The receiver closed the session (`held`): no attempt until the
    /// evidence window ends. Otherwise a retry after that close was
    /// answered Busy: another sender has it (P249).
    fn yield_speaker(&mut self, key: &DeviceKey, held: bool, now: Instant) {
        let window = self.evidence_window.unwrap_or_default();
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        let report = if held {
            let gid = speaker.device.group_keys().gid.clone();
            speaker.evidence = Some((now + window, gid));
            speaker.after_close = true;
            let address = (speaker.device.airplay_socket_addrs().into_iter())
                .chain(speaker.device.connect_socket_addrs())
                .next();
            if let Some(address) = address {
                self.probe_info(key, address);
            }
            TakeoverReport::ClosedByReceiver
        } else {
            return self.report_taken(key, None);
        };
        self.emit_speaker(key, SpeakerEvent::Takeover(report));
    }

    fn report_taken(&mut self, key: &DeviceKey, group: Option<String>) {
        self.taken.insert(key.clone());
        let report = TakeoverReport::Taken { group };
        self.emit_speaker(key, SpeakerEvent::Takeover(report));
    }

    /// Evidence windows that ended with no evidence (P249).
    fn end_evidence_windows(&mut self, now: Instant) {
        let mut ended = Vec::new();
        for (key, speaker) in &mut self.speakers {
            if speaker
                .evidence
                .as_ref()
                .is_some_and(|(until, _)| *until <= now)
            {
                speaker.evidence = None;
                ended.push(key.clone());
            }
        }
        for key in ended {
            self.emit_speaker(&key, SpeakerEvent::Takeover(TakeoverReport::NoEvidence));
        }
    }

    /// Starts a speaker again after its window ended with no evidence, its
    /// target's other members left alone (P181, S482).
    fn retry_closed(&mut self, key: &DeviceKey, now: Instant) {
        let waits = self.speakers.get(key).is_some_and(|speaker| {
            speaker.after_close
                && speaker.evidence.is_none()
                && !speaker.removing
                && matches!(speaker.phase, Phase::Failed)
        });
        if waits && self.stopping.is_none() {
            self.start_session(key, StartKind::Retry, now);
        }
    }

    /// A TXT update during a speaker's evidence window that shows another
    /// sender's group (P249).
    fn check_evidence(&mut self, device: &Device) {
        self.evidence_found(&device.key, |gid, own| {
            crate::takeover::foreign_group(device, gid, own)
        });
    }

    /// The one `GET /info` of a speaker's evidence window, on a connection
    /// of its own with no pairing or session (P249 (b)).
    fn probe_info(&mut self, key: &DeviceKey, address: std::net::SocketAddr) {
        let mut request = crate::rtsp::Request::new(crate::rtsp::Method::Get, "/info");
        request.headers.push("CSeq", "1");
        request
            .headers
            .push(crate::ap2::bodies::PROTOCOL_VERSION_HEADER, "1");
        request.headers.push("User-Agent", crate::user_agent());
        let probe = SessionKey(self.next_session);
        self.next_session += 1;
        if transport::probe_info(probe, address, request.encode(), self.notify()).is_ok() {
            self.info_probes.insert(probe, key.clone());
        }
    }

    /// A Busy answer after a plain loss: Taken when the TXT record shows
    /// another sender, else one `/info` probe unless one is open (P266).
    fn busy_evidence(&mut self, key: &DeviceKey, now: Instant) -> bool {
        let Some(speaker) = self.speakers.get(key) else {
            return false;
        };
        let gid = speaker.after_loss.as_ref().and_then(Option::as_deref);
        if let Some(group) = crate::takeover::foreign_group(&speaker.device, gid, &self.own_groups)
        {
            self.taken_after_loss(key, group, now);
            return true;
        }
        let address = (speaker.device.airplay_socket_addrs().into_iter())
            .chain(speaker.device.connect_socket_addrs())
            .next();
        if let Some(address) = address
            && !self.info_probes.values().any(|probed| probed == key)
        {
            self.probe_info(key, address);
        }
        false
    }

    /// Another sender has a speaker waiting to retry after a loss: the retry
    /// is cancelled and no session starts until the host asks (P266).
    fn taken_after_loss(&mut self, key: &DeviceKey, group: String, now: Instant) {
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        if !matches!(speaker.phase, Phase::Waiting(_)) {
            return;
        }
        speaker.phase = Phase::Failed;
        speaker.after_loss = None;
        let place = std::mem::take(&mut speaker.ap2_retry);
        self.report_taken(key, Some(group));
        if place {
            self.wake_ap2_waiter(now);
        }
    }

    /// An answer to a speaker's `/info` probe (P249 (b), P266).
    fn info_answer(&mut self, probe: SessionKey, body: Option<Vec<u8>>, now: Instant) {
        let (Some(key), Some(body)) = (self.info_probes.remove(&probe), body) else {
            return;
        };
        let Some(speaker) = self.speakers.get(&key) else {
            return;
        };
        let keys = speaker.device.group_keys().clone();
        let after_loss = (speaker.after_loss.clone()).filter(|_| speaker.evidence.is_none());
        if let Some(gid) = after_loss {
            let own = &self.own_groups;
            let found = crate::takeover::info_evidence(&body, &keys, gid.as_deref(), own);
            if let Some(group) = found {
                self.taken_after_loss(&key, group, now);
            }
            return;
        }
        self.evidence_found(&key, |gid, own| {
            crate::takeover::info_evidence(&body, &keys, gid, own)
        });
    }

    /// Reports `key` as Taken when its evidence window is open and `find`
    /// gives a foreign group from the `gid` at the close and our own groups.
    fn evidence_found(
        &mut self,
        key: &DeviceKey,
        find: impl FnOnce(Option<&str>, &BTreeSet<String>) -> Option<String>,
    ) {
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        let Some((_, gid)) = &speaker.evidence else {
            return;
        };
        let Some(group) = find(gid.as_deref(), &self.own_groups) else {
            return;
        };
        speaker.evidence = None;
        self.report_taken(key, Some(group));
    }

    /// A teardown finished.
    fn on_closed(&mut self, key: &DeviceKey, now: Instant) {
        let was_ap2 = self
            .speakers
            .get(key)
            .is_some_and(|speaker| matches!(speaker.phase, Phase::Ap2(_)));
        self.end_session(key, Phase::Idle);
        let Some(speaker) = self.speakers.get(key) else {
            return;
        };
        if speaker.removing || self.stopping.is_some() {
            self.stopped(key, now);
            if was_ap2 {
                self.wake_ap2_waiter(now);
            }
        } else {
            // Added again while it was being removed.
            self.start_session(key, StartKind::Host, now);
        }
    }

    /// An AirPlay 2 session ended for good: the first speakers refused only
    /// for the limit start now, one per free place (P169, P204), through
    /// the usual restart, and so do those waiting for PTP once no service
    /// runs (P205). A woken speaker holds its place until it starts.
    fn wake_ap2_waiter(&mut self, now: Instant) {
        if self.stopping.is_some() {
            return;
        }
        let ptp_free = self.ptp.is_none();
        loop {
            let holding = self.speakers.values().filter(|s| s.holds_ap2()).count();
            if holding >= self.ap2_sessions {
                return;
            }
            let Some((key, speaker)) = self
                .speakers
                .iter_mut()
                .filter(|(_, speaker)| {
                    (speaker.ap2_waiting || (speaker.ptp_waiting && ptp_free))
                        && !speaker.removing
                        && matches!(speaker.phase, Phase::Failed)
                })
                .min_by_key(|(_, speaker)| speaker.ap2_refusal)
            else {
                return;
            };
            speaker.ap2_waiting = false;
            speaker.ptp_waiting = false;
            speaker.ap2_retry = true;
            speaker.wait_until(now, StartKind::Host);
            let key = key.clone();
            self.emit_speaker(
                &key,
                SpeakerEvent::State(SpeakerState::Retrying { at: now }),
            );
        }
    }

    /// Reports a speaker stopped, and forgets it if the host removed it: a
    /// target that has it as a member and waited for it takes it now (P181).
    fn stopped(&mut self, key: &DeviceKey, now: Instant) {
        if self
            .speakers
            .get(key)
            .is_some_and(|speaker| speaker.removing)
            && self
                .speakers
                .remove(key)
                .is_some_and(|speaker| speaker.after_close)
        {
            self.closed_removed.insert(key.clone());
        }
        self.emit_speaker(key, SpeakerEvent::State(SpeakerState::Stopped));
        self.rejoin_member(key, now);
    }

    fn traced(&self, key: &DeviceKey) -> bool {
        self.speakers
            .get(key)
            .is_some_and(|speaker| speaker.options.trace_timing)
    }

    /// What an AirPlay 1 datagram that left for the receiver carries, read
    /// back from its bytes: a sync's stated time, and an audio packet's RTP
    /// numbers and the first non-zero payload byte when it has one (silence
    /// is not traced). The sender's side of P102, which a receiver's output
    /// can't show.
    fn trace_sent(&self, key: &DeviceKey, kind: stream::PacketKind, bytes: &[u8]) {
        let line = match kind {
            stream::PacketKind::Sync => SyncPacket::parse(bytes).map(|sync| {
                let at = self.stream.clock().seconds_of(sync.time);
                format!(
                    "sync rtp_heard={} at_s={at:.9} next_rtp={}",
                    sync.rtp_heard, sync.next_rtp
                )
            }),
            stream::PacketKind::Audio => RtpHeader::parse(bytes).and_then(|header| {
                let payload = &bytes[RTP_HEADER_BYTES..];
                let sound_at = payload.iter().position(|&byte| byte != 0)?;
                Some(format!(
                    "audio seq={} rtp={} sound_at={sound_at}",
                    header.seq, header.timestamp
                ))
            }),
            _ => None,
        };
        if let Some(line) = line {
            self.emit_speaker(key, SpeakerEvent::Trace(line));
        }
    }

    /// Hands an audio or resend datagram to the bad-network switch when it
    /// is on (P253), any other straight to its socket.
    fn transmit(&mut self, transmit: Transmit, now: Instant) {
        let shaped = matches!(
            transmit.kind,
            stream::PacketKind::Audio | stream::PacketKind::Resend
        );
        let Some(shaper) = self.bad_network.as_mut().filter(|_| shaped) else {
            return self.send_transmit(transmit, now);
        };
        let speaker = transmit.speaker;
        let fate = shaper.offer((speaker, transmit.to), transmit, now);
        let dropped = match fate {
            Fate::Send(transmit) => return self.send_transmit(transmit, now),
            Fate::Dropped => true,
            Fate::Delayed => false,
        };
        if let Some(counters) = self.stream.speaker_counters(speaker) {
            counters.note_bad_network(dropped);
        }
    }

    fn send_transmit(&mut self, transmit: Transmit, now: Instant) {
        let Some(key) = self.stream_ids.get(&transmit.speaker).cloned() else {
            return;
        };
        if self
            .speakers
            .get(&key)
            .is_some_and(|speaker| matches!(speaker.phase, Phase::Ap2(_)))
        {
            return self.ap2_transmit(&key, transmit, now);
        }
        let traced = self.traced(&key);
        let Some(active) = self.active(&key) else {
            return;
        };
        if !active.session.media_allowed() {
            return;
        }
        let Some(io) = &active.io else {
            return;
        };
        let Some(result) = io.send(transmit.from, transmit.to, &transmit.bytes) else {
            return;
        };
        let sent = result == UdpSendResult::Sent;
        active.session.handle_udp_send(result, now);
        if traced && sent {
            self.trace_sent(&key, transmit.kind, &transmit.bytes);
        }
    }

    fn stream_event(&mut self, event: StreamEvent, now: Instant) {
        match event {
            StreamEvent::Flush {
                speaker,
                seq,
                rtptime,
            } => {
                let Some(key) = self.stream_ids.get(&speaker).cloned() else {
                    return;
                };
                let sent = match self.active(&key) {
                    Some(active) => active.session.flush(seq, rtptime, now),
                    None => self.ap2_flush(&key, seq, rtptime, now),
                };
                if !sent {
                    self.stream.flush_answered(speaker, now);
                }
            }
            StreamEvent::FirstSound {
                speaker,
                packet,
                rtptime,
                at,
            } => {
                let Some(key) = self.stream_ids.get(&speaker).cloned() else {
                    return;
                };
                if self.traced(&key) {
                    let at = self.stream.clock().seconds(at);
                    let line =
                        format!("first_sound packet={packet} rtptime={rtptime} at_s={at:.6}");
                    self.emit_speaker(&key, SpeakerEvent::Trace(line));
                }
                if let Some(latency) = self.stream.speaker_latency(speaker) {
                    self.emit_speaker(&key, SpeakerEvent::Latency(latency));
                }
            }
            StreamEvent::LatencyHeld { frames } => {
                self.emit(SenderEvent::LatencyHeld { frames });
            }
            StreamEvent::StepWaiting { margin } => {
                let line = format!(
                    "step_waits margin_ms={:.1} latency_frames={}",
                    margin.as_secs_f64() * 1000.0,
                    self.stream.latency_frames()
                );
                let keys: Vec<DeviceKey> = self.stream_ids.values().cloned().collect();
                for key in keys {
                    self.emit_speaker(&key, SpeakerEvent::Trace(line.clone()));
                }
            }
            StreamEvent::MarginTry { receiver, .. }
            | StreamEvent::MarginTryFailed { receiver, .. }
            | StreamEvent::MarginTryHeld { receiver, .. } => {
                let Some(line) = event.margin_line() else {
                    return;
                };
                // A receiver that left the stream is named in the line; every
                // speaker logs it then.
                let at: Vec<DeviceKey> = self
                    .stream
                    .speakers_at(receiver)
                    .into_iter()
                    .filter_map(|id| self.stream_ids.get(&id).cloned())
                    .collect();
                let keys = if at.is_empty() {
                    self.stream_ids.values().cloned().collect()
                } else {
                    at
                };
                for key in keys {
                    self.emit_speaker(&key, SpeakerEvent::Trace(line.clone()));
                }
            }
            StreamEvent::ResendRate { speaker, requests } => {
                let Some(key) = self.stream_ids.get(&speaker).cloned() else {
                    return;
                };
                let mut line = format!("resend_rate requests_per_min={requests}");
                if requests > 20 {
                    line.push_str(" warning: more than 20 a minute, the receiver is cutting out");
                }
                self.emit_speaker(&key, SpeakerEvent::Trace(line));
            }
            StreamEvent::LatencyShortfall {
                speaker,
                reported_us,
                latency_frames,
            } => {
                let Some(key) = self.stream_ids.get(&speaker).cloned() else {
                    return;
                };
                let warning = Warning::LatencyShortfall {
                    reported_us,
                    latency_frames,
                };
                self.emit_speaker(&key, SpeakerEvent::Warning(warning));
            }
            StreamEvent::Timeline {
                latency,
                origin,
                restarted,
            } => {
                self.latency_frames
                    .store(self.stream.latency_frames(), Ordering::Relaxed);
                self.emit(SenderEvent::Timeline {
                    latency,
                    origin,
                    restarted,
                });
            }
        }
    }

    fn io_event(&mut self, event: IoEvent, now: Instant) {
        if let IoEvent::Ptp { bytes, source, at } = event {
            if let Some(run) = &mut self.ptp {
                run.service.handle_message(&bytes, source, at);
            }
            return;
        }
        if let IoEvent::Info { probe, body } = event {
            return self.info_answer(probe, body, now);
        }
        let session = match &event {
            IoEvent::Connected { session, .. }
            | IoEvent::ConnectFailed { session, .. }
            | IoEvent::Rtsp { session, .. }
            | IoEvent::RtspClosed { session, .. }
            | IoEvent::Control { session, .. }
            | IoEvent::TimingRequest { session, .. } => *session,
            IoEvent::Ptp { .. } | IoEvent::Info { .. } => return,
        };
        if let Some(key) = self.pairing_sessions.get(&session).cloned() {
            return self.pairing_io_event(&key, event, now);
        }
        let Some(key) = self.sessions.get(&session).cloned() else {
            return;
        };
        if let IoEvent::Connected {
            attempt, stream, ..
        } = &event
        {
            self.remote_connected(&key, session, *attempt, stream);
        }
        if self
            .speakers
            .get(&key)
            .is_some_and(|speaker| matches!(speaker.phase, Phase::Ap2(_)))
        {
            return self.ap2_io_event(&key, event, now);
        }
        let notify = self.notify();
        let Some(speaker) = self.speakers.get_mut(&key) else {
            return;
        };
        let counters = speaker.counters.clone();
        let Phase::Active(active) = &mut speaker.phase else {
            return;
        };
        if active.key != session {
            return;
        }
        match event {
            IoEvent::Connected {
                attempt, stream, ..
            } => {
                if attempt != active.attempt || active.session.state() != State::Connecting {
                    return;
                }
                let clock = self.stream.clock();
                match SessionIo::open(session, attempt, stream, clock, counters, notify) {
                    Ok((io, connection)) => {
                        active.io = Some(io);
                        active.session.handle_connected(connection, now);
                    }
                    Err(_) => active.session.handle_connect_failed(now),
                }
            }
            IoEvent::ConnectFailed {
                attempt,
                cause,
                own_network,
                why,
                ..
            } => {
                if attempt == active.attempt {
                    active.session.trace_connect_failed(&why, now);
                }
                if attempt == active.attempt && own_network {
                    active.session.handle_own_network_error(now, cause);
                } else if attempt == active.attempt {
                    active.session.handle_connect_error(now, cause);
                }
            }
            // Only the current connection's: after the reconnect of P58 the
            // earlier connection's reader and writer may still report its
            // close, which must not end the new attempt.
            IoEvent::Rtsp { attempt, bytes, .. } => {
                if attempt == active.attempt {
                    active.session.handle_input(&bytes, now);
                }
            }
            IoEvent::RtspClosed {
                attempt, by_peer, ..
            } => {
                if attempt == active.attempt && by_peer {
                    active.session.handle_connection_closed(now);
                } else if attempt == active.attempt {
                    active.session.handle_connection_failed(now);
                }
            }
            IoEvent::Control { bytes, .. } => {
                if let Some(id) = active.stream_id {
                    self.stream.handle_control_packet(id, &bytes, now);
                }
            }
            IoEvent::TimingRequest { at, .. } => active.session.handle_timing_request(at),
            IoEvent::Ptp { .. } | IoEvent::Info { .. } => {}
        }
    }

    fn command(&mut self, command: Command, now: Instant) {
        match command {
            // A target's members stay the target's: the host adds and
            // removes them through the target.
            Command::AddSpeaker {
                device,
                options,
                counters,
            } => {
                if !self.is_target_member(&device.key) {
                    self.add_speaker(*device, options, counters, now);
                }
            }
            Command::RemoveSpeaker(key) => {
                if !self.is_target_member(&key) {
                    self.remove_speaker(&key, now);
                }
            }
            Command::RetryClosed(key) => self.retry_closed(&key, now),
            Command::SetDelay(key, delay) => {
                let Some(speaker) = self.speakers.get_mut(&key) else {
                    return;
                };
                speaker.options.delay = delay;
                let id = match &speaker.phase {
                    Phase::Active(active) => active.stream_id,
                    Phase::Ap2(active) => active.stream_id,
                    _ => None,
                };
                if let Some(id) = id {
                    self.stream.set_delay(id, delay, now);
                }
            }
            Command::SetVolume(key, volume) => self.set_volume(&key, volume, now),
            Command::KeepVolume(key, volume) => self.keep_volume(&key, volume),
            Command::ReadVolume(key) => self.read_volume(&key, now),
            Command::SetNowPlaying(now_playing) => {
                self.now_playing = Some((now_playing, now));
                let keys: Vec<DeviceKey> = self.stream_ids.values().cloned().collect();
                for key in keys {
                    self.send_now_playing(&key, now);
                }
            }
            Command::SetLatency(frames) => self.stream.set_latency(frames, now),
            Command::SetMasterGain(gain) => self.stream.set_master_gain(gain),
            Command::RestartTimeline => self.stream.restart(now),
            Command::Pause => {
                self.stream.pause(now);
            }
            Command::Resume => {
                self.stream.resume(now);
            }
            Command::SetAirPlay2DeviceId(id) => self.device_id = id,
            Command::StartDiscovery(browser) => {
                // What the old browser still holds, a receiver that left included, counts first.
                if let Some(mut old) = self.browser.take() {
                    let mut changes = Vec::new();
                    while let Some(event) = old.poll_event() {
                        changes.extend(self.directory.apply(event));
                    }
                    self.report_changes(changes);
                }
                self.browser = Some(browser);
                self.unconfirmed = (self.directory.services())
                    .map(|(id, key)| (id.clone(), (key.clone(), now + CONFIRM_WAIT)))
                    .collect();
                self.poll_discovery(now);
            }
            Command::StopDiscovery => self.stop_discovery(),
            Command::ArrivalTime(n, reply) => {
                let _ = reply.try_send(self.stream.arrival_time(n));
            }
            Command::StartPairing { device, password } => {
                self.start_pairing(*device, password, now);
            }
            Command::SubmitPin(key, pin) => {
                if let Some(run) = self.pairings.get_mut(&key) {
                    run.pairing.submit_pin(pin.expose(), now);
                }
            }
            Command::CancelPairing(key) => {
                if self.queued_pairings.remove(&key).is_some() {
                    self.connects.remove(&Turn::Pairing(key.clone()));
                    self.emit(SenderEvent::Pairing {
                        key: key.clone(),
                        event: PairingEvent::Stopped,
                    });
                }
                if let Some(run) = self.pairings.get_mut(&key) {
                    run.pairing.cancel(now);
                }
                self.drop_held(&key);
            }
            Command::ForgetHomeKit(key) => {
                self.drop_held(&key);
                self.forget_homekit(&key);
            }
            Command::AddTarget { target, members } => self.add_target(*target, members, now),
            Command::RemoveTarget(id) => self.remove_target(&id, now),
            Command::SetTargetDelay(id, delay) => self.set_target_delay(&id, delay, now),
            Command::SetTargetVolume(id, volume) => self.set_target_volume(&id, volume, now),
            Command::SetDacpAdvertiser(advertiser) => self.set_dacp_advertiser(advertiser),
            Command::ReadTargetVolume(id) => self.read_target_volume(&id, now),
            Command::Shutdown => self.shutdown(now),
        }
    }

    fn add_speaker(
        &mut self,
        device: Device,
        options: SpeakerOptions,
        counters: Arc<SpeakerCounters>,
        now: Instant,
    ) {
        if self.stopping.is_some() {
            return;
        }
        let key = device.key.clone();
        self.taken.remove(&key);
        let Some(speaker) = self.speakers.get_mut(&key) else {
            let take_back = options.take_back;
            let mut speaker = Speaker::new(device, options, counters, None, self.retry_unit);
            speaker.after_close = self.closed_removed.remove(&key) && take_back;
            self.speakers.insert(key.clone(), speaker);
            if self.controls_driven_target(&key) {
                let reason = crate::error::UnsupportedReason::PlaysThroughSpeakers;
                return self.refuse(&key, SessionError::new(ErrorKind::Unsupported(reason)), now);
            }
            self.start_session(&key, StartKind::Host, now);
            return;
        };
        let (delay, volume) = (options.delay, options.volume);
        speaker.device = device;
        speaker.options = options;
        speaker.counters = counters;
        // A switch-on during teardown forgets the close, as after Stopped.
        speaker.after_close &= !speaker.removing || speaker.options.take_back;
        speaker.removing = false;
        speaker.airplay1_fallback = false;
        speaker.evidence = None;
        // Its target went while it tore down: the host owns it alone now.
        if speaker
            .target
            .as_ref()
            .is_some_and(|id| !self.driven.contains_key(id))
        {
            speaker.target = None;
        }
        match speaker.phase {
            Phase::Active(_) | Phase::Ap2(_) => {
                self.command(Command::SetDelay(key.clone(), delay), now);
                self.set_volume(&key, volume, now);
            }
            // Asked again while waiting for its turn: a host start now.
            Phase::Queued { .. } => {
                speaker.backoff = Backoff::with_unit(self.retry_unit);
                self.connects.push(Turn::Session(key), StartKind::Host, now);
                self.take_turns(now);
            }
            Phase::Waiting(_) | Phase::Unannounced | Phase::Failed | Phase::Idle => {
                speaker.backoff = Backoff::with_unit(self.retry_unit);
                speaker.airplay1_outcome = None;
                self.start_session(&key, StartKind::Host, now);
            }
        }
    }

    fn remove_speaker(&mut self, key: &DeviceKey, now: Instant) {
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        speaker.removing = true;
        if speaker.target.is_some() {
            self.note_teardown(key.clone(), now);
        }
        self.ptp_family_told.remove(key);
        self.ptp_restart.remove(key);
        self.ptp_moved.remove(key);
        self.ptp_retrying.remove(key);
        self.ptp_excluded.remove(key);
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        let held = speaker.holds_ap2();
        match &mut speaker.phase {
            Phase::Active(active) => active.session.teardown(now),
            Phase::Ap2(active) => active.session.teardown(now),
            Phase::Queued { .. }
            | Phase::Waiting(_)
            | Phase::Unannounced
            | Phase::Failed
            | Phase::Idle => {
                // A start still waiting for its turn opens no connection (P224).
                self.connects.remove(&Turn::Session(key.clone()));
                self.stopped(key, now);
                if held {
                    self.wake_ap2_waiter(now);
                }
            }
        }
    }

    fn keep_volume(&mut self, key: &DeviceKey, volume: Volume) {
        if matches!(volume, Volume::Db(db) if db.is_nan()) {
            return;
        }
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        speaker.options.volume = volume;
        if let Phase::Ap2(active) = &mut speaker.phase {
            active.session.keep_volume(volume);
        }
    }

    fn set_volume(&mut self, key: &DeviceKey, volume: Volume, now: Instant) {
        if matches!(volume, Volume::Db(db) if db.is_nan()) {
            return;
        }
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        speaker.options.volume = volume;
        if let Phase::Ap2(active) = &mut speaker.phase {
            return active.session.set_volume(volume, now);
        }
        let Phase::Active(active) = &mut speaker.phase else {
            return;
        };
        active.session.set_volume(volume, now);
        if (active.software_volume || active.software_mute)
            && let Some(id) = active.stream_id
        {
            self.stream.set_software_volume(id, volume);
        }
    }

    /// A start of a new session fell due: it waits in the connect queue
    /// for its turn, reported Connecting meanwhile (P222, P224). Whether it
    /// takes the one AirPlay 2 place is decided now, so a later AirPlay 2
    /// start can't take the place ahead of it (P169).
    fn start_session(&mut self, key: &DeviceKey, kind: StartKind, now: Instant) {
        self.start_sessions(vec![(key.clone(), kind, now)], now);
    }

    /// Starts that fell due together, with the times they fell due: all
    /// are queued before any takes a turn, so the turns go by kind and time.
    fn start_sessions(&mut self, starts: Vec<(DeviceKey, StartKind, Instant)>, now: Instant) {
        let mut queued = Vec::new();
        for (key, kind, due) in starts {
            if self.queue_start(&key, kind, due, now) {
                queued.push(key);
            }
        }
        self.take_turns(now);
        for key in queued {
            let Some(speaker) = self.speakers.get_mut(&key) else {
                continue;
            };
            if let Phase::Queued { ap2 } = speaker.phase
                && !speaker.told_connecting
            {
                speaker.told_connecting = true;
                // The planned path goes before Connecting (P214); the turn
                // reports the path the session actually takes.
                let path = if ap2 {
                    ProtocolPath::AirPlay2
                } else {
                    ProtocolPath::AirPlay1
                };
                self.emit_speaker(&key, SpeakerEvent::Path(path));
                self.emit_speaker(&key, SpeakerEvent::State(SpeakerState::Connecting));
            }
        }
    }

    /// Puts a start in the connect queue; false when it was refused at
    /// once instead.
    fn queue_start(
        &mut self,
        key: &DeviceKey,
        kind: StartKind,
        due: Instant,
        now: Instant,
    ) -> bool {
        if !self.speakers.contains_key(key) {
            return false;
        }
        // Reported unannounced, never Connecting while it waits (P215, P224).
        if self.still_unannounced(key) {
            let held = self.speakers.get_mut(key).is_some_and(|speaker| {
                let held = speaker.holds_ap2();
                speaker.ap2_retry = false;
                speaker.restarting = false;
                held
            });
            self.unannounce(key);
            // Its retry's place goes on, as at any end before its session (P169).
            if held {
                self.wake_ap2_waiter(now);
            }
            return false;
        }
        if let Some(speaker) = self.speakers.get_mut(key) {
            speaker.started_as = kind;
        }
        let ap2 = self.plans_ap2(key);
        let kind = if ap2 && self.held.contains_key(key) {
            StartKind::OpenConnection
        } else {
            kind
        };
        if ap2 && self.ap2_place_taken(key) {
            // Refused at once, without a connection (P204, P222).
            self.begin_session(key, now);
            return false;
        }
        if let Some(speaker) = self.speakers.get_mut(key) {
            speaker.phase = Phase::Queued { ap2 };
        }
        self.connects.push(Turn::Session(key.clone()), kind, due);
        true
    }

    /// Starts every queued session and pairing whose turn has come; one
    /// that ends before connecting leaves the turn to the next (P222).
    fn take_turns(&mut self, now: Instant) {
        while let Some((turn, kind)) = self.connects.pop(now) {
            let restarting = match &turn {
                Turn::Session(key) => self
                    .speakers
                    .get_mut(key)
                    .is_some_and(|speaker| std::mem::take(&mut speaker.restarting)),
                Turn::Pairing(_) => false,
            };
            let connecting = match &turn {
                Turn::Session(key) => self.begin_session(key, now),
                Turn::Pairing(key) => self.begin_pairing(key, now),
            };
            if connecting && kind != StartKind::OpenConnection {
                self.connects.connected(now);
                if let Turn::Session(key) = &turn
                    && let Some(speaker) = self.speakers.get(key)
                    && !restarting
                {
                    speaker.counters.count_connect_start(now);
                }
            }
        }
    }

    /// Starts a new session for a speaker: fresh identifiers, the device's
    /// current addresses and codec (P17, P74, P142). A speaker that needs
    /// the legacy pairing without credentials still connects: it is asked
    /// OPTIONS before PairingRequired is reported, so a receiver that can't
    /// take AirPlay 1 audio is Unsupported instead (P46). True when a new
    /// connection opens.
    fn begin_session(&mut self, key: &DeviceKey, now: Instant) -> bool {
        let held = self.speakers.get_mut(key).is_some_and(|speaker| {
            let held = speaker.holds_ap2();
            speaker.ap2_waiting = false;
            speaker.ptp_waiting = false;
            speaker.ap2_retry = false;
            speaker.restarting = false;
            held
        });
        self.open_session(key, now);
        let holds = self.speakers.get_mut(key).is_some_and(|speaker| {
            speaker.told_connecting = false;
            speaker.holds_ap2()
        });
        // A queued start or a retry that ends anywhere but an AirPlay 2
        // session hands its place on (P169, P222).
        if held && !holds {
            self.wake_ap2_waiter(now);
        }
        match self.speakers.get(key).map(|speaker| &speaker.phase) {
            Some(Phase::Active(_)) => true,
            // One that went on over its pairing's connection opened none.
            Some(Phase::Ap2(active)) => active.io.is_none(),
            _ => false,
        }
    }

    /// Whether the speaker's next session goes over AirPlay 2 (P2).
    fn plans_ap2(&mut self, key: &DeviceKey) -> bool {
        if self.homekit_paired(key) {
            return self.airplay2;
        }
        if !self.airplay2 {
            return false;
        }
        if let Some(device) = self.directory.device(key).cloned()
            && let Some(speaker) = self.speakers.get_mut(key)
        {
            speaker.device = device;
        }
        self.speakers.get(key).is_some_and(|speaker| {
            if speaker.device.verdict.airplay2 && self.target_on_airplay2(speaker) {
                return true;
            }
            if speaker.airplay1_fallback {
                return false;
            }
            let device = &speaker.device;
            let outcome = self.airplay1_outcome(key, speaker);
            // Legacy credentials keep the preference off it (P214).
            let prefers = self.airplay2_preferred && speaker.options.credentials.is_none();
            let preferred =
                super::planned_path(device, true, prefers, outcome) == Ok(ProtocolPath::AirPlay2);
            // Only the preference sends it there: AirPlay 1 plays it
            // rather than waiting for a taken AirPlay 2 place (P214).
            let fallback = device.choose_path(true, outcome) == Ok(ProtocolPath::AirPlay1)
                && self.ap2_place_taken(key);
            preferred && !fallback
        })
    }

    /// Whether the speaker's records give it no path, so a start would end
    /// unannounced at once (P215).
    fn still_unannounced(&mut self, key: &DeviceKey) -> bool {
        if self.homekit_paired(key) {
            return false;
        }
        if self.lapsed(key) {
            return true;
        }
        if self.plans_ap2(key) {
            return false;
        }
        let Some(speaker) = self.speakers.get_mut(key) else {
            return false;
        };
        if let Some(device) = self.directory.device(key) {
            speaker.device = device.clone();
        }
        let has_credentials = speaker.options.credentials.is_some();
        super::plan_with(&speaker.device, has_credentials, self.airplay2)
            .is_err_and(|kind| self.unannounced(key, kind))
    }

    /// Discovery saw the speaker and lists none of its records now (P215).
    fn lapsed(&self, key: &DeviceKey) -> bool {
        self.browser.is_some() && self.directory.seen(key) && self.directory.device(key).is_none()
    }

    /// Reports Connecting, unless the speaker was told so while it waited
    /// for its turn.
    pub(super) fn report_connecting(&mut self, key: &DeviceKey) {
        let told = self
            .speakers
            .get_mut(key)
            .is_some_and(|speaker| std::mem::take(&mut speaker.told_connecting));
        if !told {
            self.emit_speaker(key, SpeakerEvent::State(SpeakerState::Connecting));
        }
    }

    fn open_session(&mut self, key: &DeviceKey, now: Instant) {
        if self.homekit_paired(key) {
            return self.open_paired(key, now);
        }
        // The records kept from before its lapse are no path to play on: a
        // pair member left RAOP-only and then gone would retry a dead
        // address every 30 s (P215, P216).
        if self.lapsed(key) {
            return self.unannounce(key);
        }
        if self.plans_ap2(key) {
            return self.start_ap2(key, now);
        }
        self.open_airplay1(key, now);
    }

    fn open_airplay1(&mut self, key: &DeviceKey, now: Instant) {
        let planned = {
            let Some(speaker) = self.speakers.get_mut(key) else {
                return;
            };
            if let Some(device) = self.directory.device(key) {
                speaker.device = device.clone();
            }
            let pcm = speaker.options.pcm && !self.directory.pcm_refused(key);
            let device = &speaker.device;
            let (needs_pairing, plan) = match super::plan_with(
                device,
                speaker.options.credentials.is_some(),
                self.airplay2,
            ) {
                Err(ErrorKind::PairingRequired) => (true, Ok(())),
                plan => (false, plan),
            };
            plan.and_then(|()| device.choose_codec(pcm).map_err(ErrorKind::Unsupported))
                .map(|codec| (codec, needs_pairing))
        };
        let (codec, needs_pairing) = match planned {
            Ok(planned) => planned,
            Err(kind) => return self.refuse(key, SessionError::new(kind), now),
        };
        let mut entropy = OsEntropy;
        let Ok(ids) = self.session_ids() else {
            let mut error = SessionError::new(ErrorKind::Unreachable);
            error.detail = Some("the random number source is unavailable");
            return self.refuse(key, error, now);
        };
        // The pair-verify of a paired Apple TV, with a fresh X25519 key for
        // this connection (P55).
        let verifier = match self
            .speakers
            .get(key)
            .and_then(|speaker| speaker.options.credentials.as_ref())
        {
            Some(credentials) => match LegacyVerifier::new(credentials, &mut entropy) {
                Ok(verifier) => Some(verifier),
                Err(_) => {
                    let mut error = SessionError::new(ErrorKind::Unreachable);
                    error.detail = Some("the random number source is unavailable");
                    return self.refuse(key, error, now);
                }
            },
            None => None,
        };
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        let receiver_key = self
            .receiver_key
            .filter(|_| self.directory.encrypted_form(&speaker.device));
        let Ok(encryption) = receiver_key.map(|key| Encryption::new(&key)).transpose() else {
            let mut error = SessionError::new(ErrorKind::Unreachable);
            error.detail = Some("the random number source is unavailable");
            return self.refuse(key, error, now);
        };
        let device = &speaker.device;
        let options = &speaker.options;
        let raop = device.raop_txt.as_ref();
        let software_volume = raop.and_then(|txt| txt.software_volume) == Some(true);
        let software_mute =
            !software_volume && raop.and_then(|txt| txt.software_mute) == Some(true);
        let mut config = SessionConfig::new(device.connect_socket_addrs(), options.volume);
        config.codec = codec;
        config.alac_fallback = device.alac_fallback();
        config.apple_tv_without_credentials = device.is_apple_tv() && options.credentials.is_none();
        config.needs_pairing = needs_pairing;
        config.verifier = verifier.map(|verifier| Box::new(verifier) as _);
        config.password = options.password.clone();
        config.airplay2_capable = device.verdict.airplay2;
        config.software_volume = software_volume;
        config.software_mute = software_mute;
        config.metadata = device.metadata_support();
        config.encryption = encryption;
        config.trace = options.trace;
        let record = raop
            .filter(|_| options.trace)
            .map(|txt| format!("record [{}]", txt.traced));
        if device.needs_auth_setup() {
            // A fresh X25519 public key whose secret is thrown away; the
            // answer is discarded either way (P60).
            config.auth_setup_key = pairing::auth_setup_key(&mut entropy).ok();
        }
        let session_key = SessionKey(self.next_session);
        self.next_session += 1;
        let remote = ids.active_remote;
        speaker.phase = Phase::Active(Box::new(Active {
            key: session_key,
            session: Session::new(config, ids, now),
            codec,
            software_volume,
            software_mute,
            attempt: 0,
            io: None,
            stream_id: None,
            played: false,
        }));
        self.sessions.insert(session_key, key.clone());
        self.remote_open(key, remote, now);
        self.emit_speaker(key, SpeakerEvent::Path(ProtocolPath::AirPlay1));
        if let Some(line) = record {
            self.emit_speaker(key, SpeakerEvent::Trace(line));
        }
        self.report_connecting(key);
    }

    /// Whether the sender holds HomeKit credentials for a device, from the
    /// host or from a PIN pairing in this run.
    fn homekit_paired(&self, key: &DeviceKey) -> bool {
        self.homekit.contains_key(key)
            || self
                .speakers
                .get(key)
                .is_some_and(|speaker| speaker.options.homekit_credentials.is_some())
    }

    /// A HomeKit-paired speaker plays over AirPlay 2 or not at all (P2).
    /// Without its `_airplay._tcp` service in view it is unreachable and
    /// retried on the usual schedule.
    fn open_paired(&mut self, key: &DeviceKey, now: Instant) {
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        if let Some(device) = self.directory.device(key) {
            speaker.device = device.clone();
        }
        let path = speaker
            .device
            .choose_path_paired(self.airplay2, speaker.airplay1_outcome, true);
        if let Err(reason) = path {
            return self.refuse(key, SessionError::new(ErrorKind::Unsupported(reason)), now);
        }
        if speaker.device.airplay_socket_addrs().is_empty() {
            let mut error = SessionError::new(ErrorKind::Unreachable);
            error.detail = Some("the speaker's AirPlay 2 service is not in view");
            return self.refuse(key, error, now);
        }
        self.start_ap2(key, now)
    }

    /// A session that can't start (P46, P74, P139): reported like a failed
    /// session, without connecting.
    fn refuse(&mut self, key: &DeviceKey, error: SessionError, now: Instant) {
        if self.unannounced(key, error.kind) {
            return self.unannounce(key);
        }
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        let retry_at = speaker.backoff.on_failure(error.kind, now);
        speaker.phase = retry_at.map_or(Phase::Failed, Phase::Waiting);
        speaker.next_start = StartKind::Retry;
        speaker.receiver_wait = false;
        let reason = error.kind.user_reason();
        self.emit_speaker(
            key,
            SpeakerEvent::Error(SpeakerError {
                error,
                reason,
                retry_at,
            }),
        );
        let state = retry_at.map_or(SpeakerState::Failed, |at| SpeakerState::Retrying { at });
        self.emit_speaker(key, SpeakerEvent::State(state));
    }

    /// Pauses the retries of a speaker that stopped announcing itself,
    /// telling the host once (P215).
    fn unannounce(&mut self, key: &DeviceKey) {
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        let told = matches!(speaker.phase, Phase::Unannounced);
        speaker.phase = Phase::Unannounced;
        if !told {
            self.emit_speaker(key, SpeakerEvent::State(SpeakerState::Unannounced));
        }
    }

    /// An Unsupported whose only cause is that the speaker stopped
    /// announcing itself: its RAOP record lapsed, or discovery saw it and
    /// lists none of its records now (P215). With HomeKit credentials,
    /// "AirPlay 2 only" comes from the switch instead.
    fn unannounced(&self, key: &DeviceKey, kind: ErrorKind) -> bool {
        kind == ErrorKind::Unsupported(UnsupportedReason::AirPlay2Only)
            && !self.homekit_paired(key)
            && (self.directory.raop_seen(key)
                || (self.directory.seen(key) && self.directory.device(key).is_none()))
    }

    /// Discovery listed an unannounced speaker again, or one waiting to
    /// retry on records that `changed` since or after it had left: a session
    /// starts now, the first of a fresh schedule, unless the records still
    /// leave it unannounced (P215, P142). A back-off the receiver asked for
    /// still holds (P154).
    fn announced(&mut self, key: &DeviceKey, changed: bool, now: Instant) {
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        let retry = changed
            && !speaker.receiver_wait
            && matches!(speaker.phase, Phase::Waiting(_))
            && speaker.next_start == StartKind::Retry;
        if !(retry || matches!(speaker.phase, Phase::Unannounced)) || self.stopping.is_some() {
            return;
        }
        speaker.backoff = Backoff::with_unit(self.retry_unit);
        // Its paused retry schedule resumes: a retry for the queue (P142, P222).
        self.start_session(key, StartKind::Retry, now);
    }

    /// Sends what is playing to one playing speaker, on either path, as far
    /// as it lists the types (P123 to P127). Each item applies from the
    /// audio arriving now.
    fn send_now_playing(&mut self, key: &DeviceKey, now: Instant) {
        let Some((now_playing, set_at)) = self.now_playing.clone() else {
            return;
        };
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        let stream_id = match &speaker.phase {
            Phase::Active(active) => active.stream_id,
            Phase::Ap2(active) => active.stream_id,
            _ => None,
        };
        let Some(rtptime) = stream_id.and_then(|id| self.stream.rtptime_now(id)) else {
            return;
        };
        let frames = |duration: Duration| {
            (duration.as_secs_f64() * f64::from(SAMPLE_RATE)).round() as u64 as u32
        };
        let track = now_playing
            .track
            .map(|info| Metadata::Track { info, rtptime });
        let progress = now_playing
            .progress
            .and_then(|progress| progress_at(progress, set_at, now))
            .map(|progress| {
                let start = rtptime.wrapping_sub(frames(progress.elapsed));
                Metadata::Progress {
                    start,
                    current: rtptime,
                    end: start.wrapping_add(frames(progress.length)),
                }
            });
        // Each session picks its own path's image (P185); refusals are the
        // session's to report.
        let artwork = now_playing.artwork;
        match &mut speaker.phase {
            Phase::Active(active) => {
                let session = &mut active.session;
                if let Some(track) = track {
                    let _ = session.send_metadata(track, now);
                }
                if let Some(artwork) = artwork {
                    let _ = session.send_artwork(artwork, rtptime, now);
                }
                if let Some(progress) = progress {
                    let _ = session.send_metadata(progress, now);
                }
            }
            Phase::Ap2(active) => {
                let session = &mut active.session;
                if let Some(track) = track {
                    let _ = session.send_metadata(track, now);
                }
                if let Some(artwork) = artwork {
                    let _ = session.send_artwork(artwork, rtptime, now);
                }
                if let Some(progress) = progress {
                    let _ = session.send_metadata(progress, now);
                }
            }
            _ => {}
        }
    }

    /// A read-back of a playing speaker's volume (P122); on the AirPlay 2
    /// path it goes at the session's next 1 s read tick (P184).
    fn read_volume(&mut self, key: &DeviceKey, now: Instant) {
        let Some(speaker) = self.speakers.get_mut(key) else {
            return;
        };
        speaker.reads_volume = true;
        match &mut speaker.phase {
            Phase::Active(active) => {
                active.session.read_volume(now);
            }
            Phase::Ap2(active) if active.stream_id.is_some() => active.session.read_volume(now),
            _ => {}
        }
    }

    fn poll_discovery(&mut self, now: Instant) {
        let Some(browser) = self.browser.as_mut() else {
            return;
        };
        let mut events = Vec::new();
        while let Some(event) = browser.poll_event() {
            if let BrowseEvent::Resolved(record) = &event {
                self.unconfirmed
                    .remove(&(record.kind, record.instance.clone()));
            }
            events.push(event);
        }
        let dead = browser.is_dead();
        let speakers = &self.speakers;
        self.unconfirmed.retain(|(kind, instance), (key, until)| {
            if *until > now {
                return true;
            }
            match speakers.get(key) {
                Some(speaker) => !speaker.phase.played(),
                None => {
                    events.push(BrowseEvent::Removed {
                        kind: *kind,
                        instance: instance.clone(),
                    });
                    false
                }
            }
        });
        let mut changes = Vec::new();
        for event in events {
            changes.extend(self.directory.apply(event));
        }
        self.report_changes(changes);
        if dead {
            // Nothing will change the list any more: drop it rather than
            // keep one that silently goes stale, and tell the host.
            self.stop_discovery();
            self.emit(SenderEvent::DiscoveryFailed);
        }
    }

    /// Reports what discovery changed in the directory to the host: the
    /// devices first, each with its target, then the targets (P176).
    fn report_changes(&mut self, changes: Vec<DirectoryEvent>) {
        if changes.is_empty() {
            return;
        }
        let before = self.target_refs();
        let target_changes = self.targets.update(self.directory.devices());
        let after = self.target_refs();
        let mut updated = BTreeSet::new();
        for change in changes {
            match change {
                DirectoryEvent::Updated(device) => {
                    // The next session uses the new records; a running one
                    // is untouched (P18, P19).
                    let mut changed = false;
                    self.check_evidence(&device);
                    if let Some(speaker) = self.speakers.get_mut(&device.key) {
                        changed = ConnectInputs::of(&speaker.device) != ConnectInputs::of(&device);
                        speaker.device = (*device).clone();
                    }
                    let key = device.key.clone();
                    self.restart_unconnected(&key, Instant::now());
                    // A receiver that restarted or changed its settings may
                    // answer AirPlay 1 differently when it comes back (P218).
                    if device.raop.is_none() {
                        self.forget_outcome(&key, "its _raop._tcp service went away");
                    }
                    updated.insert(key.clone());
                    let mut info = Box::new(ReceiverInfo::new(*device));
                    info.target = after.get(&key).cloned();
                    self.rejoin_member(&key, Instant::now());
                    let appeared = self.reported.insert(key.clone());
                    let event = if appeared {
                        ReceiverEvent::Appeared(info)
                    } else {
                        ReceiverEvent::Changed(info)
                    };
                    self.emit(SenderEvent::Receiver(event));
                    self.announced(&key, changed || appeared, Instant::now());
                }
                DirectoryEvent::Removed(key) => {
                    self.forget_outcome(&key, "its services went away");
                    if self.reported.remove(&key) {
                        self.emit(SenderEvent::Receiver(ReceiverEvent::Gone(key)));
                    }
                }
            }
        }
        let moved: Vec<DeviceKey> = self
            .reported
            .iter()
            .filter(|key| !updated.contains(*key) && before.get(*key) != after.get(*key))
            .cloned()
            .collect();
        for key in moved {
            if let Some(device) = self.directory.device(&key).cloned() {
                let mut info = Box::new(ReceiverInfo::new(device));
                info.target = after.get(&key).cloned();
                self.emit(SenderEvent::Receiver(ReceiverEvent::Changed(info)));
            }
        }
        for change in target_changes {
            self.emit(SenderEvent::Receiver(ReceiverEvent::Target(change)));
        }
    }

    /// Stops browsing and reports every listed receiver gone. The
    /// directory keeps what it learned about PCM refusals (P74).
    fn stop_discovery(&mut self) {
        self.browser = None;
        self.unconfirmed.clear();
        self.directory.clear_services();
        for key in std::mem::take(&mut self.reported) {
            self.emit(SenderEvent::Receiver(ReceiverEvent::Gone(key)));
        }
        for change in self.targets.clear() {
            self.emit(SenderEvent::Receiver(ReceiverEvent::Target(change)));
        }
    }

    /// Tears every speaker down in parallel; the loop ends once all are
    /// closed, or early enough that the whole shutdown, threads included,
    /// stays within 2 s (P129).
    fn shutdown(&mut self, now: Instant) {
        if self.stopping.is_some() {
            return;
        }
        self.stopping = Some(now + TEARDOWN_TIMEOUT - SHUTDOWN_RESERVE);
        self.browser = None;
        // Stopping drops every start still waiting for its turn (P224).
        for turn in self.connects.clear() {
            if let Turn::Pairing(key) = turn {
                self.queued_pairings.remove(&key);
                self.emit(SenderEvent::Pairing {
                    key,
                    event: PairingEvent::Stopped,
                });
            }
        }
        for run in self.pairings.values_mut() {
            run.pairing.cancel(now);
        }
        let held: Vec<DeviceKey> = self.held.keys().cloned().collect();
        for key in held {
            self.drop_held(&key);
        }
        let keys: Vec<DeviceKey> = self.speakers.keys().cloned().collect();
        for key in keys {
            let Some(speaker) = self.speakers.get_mut(&key) else {
                continue;
            };
            match &mut speaker.phase {
                Phase::Active(active) => active.session.teardown(now),
                Phase::Ap2(active) => active.session.teardown(now),
                _ => {
                    speaker.phase = Phase::Idle;
                    self.stopped(&key, now);
                }
            }
        }
    }

    /// Closes whatever is still open when the loop ends.
    fn close_all(&mut self) {
        self.stop_remote();
        let pairings: Vec<DeviceKey> = self
            .pairings
            .keys()
            .chain(self.held.keys())
            .cloned()
            .collect();
        for key in pairings {
            self.end_pairing(&key);
        }
        let keys: Vec<DeviceKey> = self.speakers.keys().cloned().collect();
        for key in keys {
            if self
                .speakers
                .get(&key)
                .is_some_and(|speaker| matches!(speaker.phase, Phase::Active(_) | Phase::Ap2(_)))
            {
                self.end_session(&key, Phase::Idle);
                self.emit_speaker(&key, SpeakerEvent::State(SpeakerState::Stopped));
            }
        }
    }
}

/// Six random bytes for the AirPlay 2 device ID when the host stores none
/// (P5). Without a random source the ID is all zeros, which the session
/// SETUP still marks as locally administered.
fn random_device_id() -> [u8; 6] {
    let mut bytes = [0u8; 6];
    let _ = OsEntropy.fill(&mut bytes);
    bytes
}

/// `progress` as the host set it at `set_at`, carried on to `now`, so a
/// speaker that starts later shows where the track is by then (the host
/// sets progress only while the track plays); `None` once past its end.
fn progress_at(progress: Progress, set_at: Instant, now: Instant) -> Option<Progress> {
    let elapsed = progress.elapsed + now.saturating_duration_since(set_at);
    (elapsed <= progress.length).then_some(Progress {
        elapsed,
        length: progress.length,
    })
}

/// Whether `newer` leaves nothing of `older` for the host to act on: the
/// latest of these per speaker, receiver or target is all it shows (P237).
fn replaces(newer: &SenderEvent, older: &SenderEvent) -> bool {
    match (newer, older) {
        (
            SenderEvent::Speaker { key, event },
            SenderEvent::Speaker {
                key: older_key,
                event: older_event,
            },
        ) => {
            key == older_key
                && match (event, older_event) {
                    (SpeakerEvent::Warning(warning), SpeakerEvent::Warning(older)) => {
                        std::mem::discriminant(warning) == std::mem::discriminant(older)
                    }
                    _ => {
                        std::mem::discriminant(event) == std::mem::discriminant(older_event)
                            && matches!(
                                event,
                                SpeakerEvent::State(_)
                                    | SpeakerEvent::Path(_)
                                    | SpeakerEvent::Error(_)
                                    | SpeakerEvent::Latency(_)
                                    | SpeakerEvent::Methods(_)
                                    | SpeakerEvent::Server(_)
                                    | SpeakerEvent::AudioJack(_)
                                    | SpeakerEvent::VolumeReported(_)
                            )
                    }
                }
        }
        // The hosts take Appeared and Changed alike, as the receiver's
        // current record.
        (SenderEvent::Receiver(event), SenderEvent::Receiver(older)) => {
            let key = |event: &ReceiverEvent| match event {
                ReceiverEvent::Appeared(info) | ReceiverEvent::Changed(info) => {
                    Some(info.device.key.clone())
                }
                ReceiverEvent::Gone(key) => Some(key.clone()),
                ReceiverEvent::Target(_) => None,
            };
            let changed = |event: &ReceiverEvent| matches!(event, ReceiverEvent::Changed(_));
            key(event).is_some() && key(event) == key(older) && (!changed(event) || changed(older))
        }
        (SenderEvent::TargetMissing { id, .. }, SenderEvent::TargetMissing { id: older, .. }) => {
            id == older
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::SenderClock;
    use crate::discovery::BrowseEvent;
    use crate::sender::MAX_SENDER_EVENTS;
    use crate::stream::StreamConfig;

    #[test]
    fn progress_set_earlier_is_carried_to_a_speaker_that_starts_later() {
        let set_at = Instant::now();
        let progress = Progress {
            elapsed: Duration::from_secs(30),
            length: Duration::from_secs(40),
        };
        assert_eq!(progress_at(progress, set_at, set_at), Some(progress));
        let later = progress_at(progress, set_at, set_at + Duration::from_secs(4));
        assert_eq!(
            later.map(|later| later.elapsed),
            Some(Duration::from_secs(34))
        );
        assert_eq!(
            progress_at(progress, set_at, set_at + Duration::from_secs(11)),
            None
        );
    }

    // A pause FLUSH that no session sends (no AirPlay 1 session, and
    // `ap2_flush` gives false) doesn't hold the resume (P213).
    #[test]
    fn a_pause_flush_no_session_sends_does_not_hold_the_resume() {
        use crate::discovery::DeviceId;
        use crate::session::{MediaDestinations, ReceiverPorts};

        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, _events) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let mut driver = Driver::new(stream, receiver, inputs, events, latency);
        let destinations = MediaDestinations::new(
            "192.0.2.21:7000".parse().expect("address"),
            ReceiverPorts {
                server_port: 50_000,
                control_port: 50_001,
                timing_port: 50_002,
            },
        );
        let config = SpeakerConfig::new(Codec::Alac, destinations, 1, 7, 99);
        let id = driver.stream.add_speaker(config, now);
        let key = DeviceKey::Id(DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, 1]));
        driver.stream_ids.insert(id, key);
        let mut later = now;
        for _ in 0..100 {
            later += Duration::from_millis(10);
            driver.stream.handle_timeout(later);
        }
        while driver.stream.poll_transmit().is_some() {}
        while driver.stream.poll_event().is_some() {}

        driver.command(Command::Pause, later);
        assert!(driver.stream.waits_for_flush(id));
        while let Some(event) = driver.stream.poll_event() {
            driver.stream_event(event, later);
        }
        assert!(!driver.stream.waits_for_flush(id));
    }

    // A panic in the thread running a pairing's SRP step (a bug) hands the
    // session a failed step at once instead of at the step's deadline.
    // covers: P223
    #[test]
    fn a_panicking_srp_step_hands_back_a_failed_step_at_once() {
        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, _events) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let mut driver = Driver::new(stream, receiver, inputs, events, latency);
        driver.offload(SessionKey(7), SrpWork::for_tests(), |_| {
            panic!("a bug in the SRP step (test)")
        });
        match driver.inputs.recv_timeout(Duration::from_secs(5)) {
            Ok(Input::Computed { session, done }) => {
                assert_eq!(session, SessionKey(7));
                assert!(format!("{done:?}").contains("ok: false"), "{done:?}");
            }
            Ok(_) => panic!("expected the failed step"),
            Err(error) => panic!("no step came back: {error:?}"),
        }
    }

    // A pairing's SRP step whose thread can't be started hands the session a
    // failed step at once too.
    // covers: P223
    #[test]
    fn an_srp_step_whose_thread_cannot_start_hands_back_a_failed_step_at_once() {
        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, _events) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let mut driver = Driver::new(stream, receiver, inputs, events, latency);
        crate::test_hooks::SPAWN_FAILS.with(|fails| fails.set(true));
        driver.offload(SessionKey(7), SrpWork::for_tests(), SrpWork::run);
        crate::test_hooks::SPAWN_FAILS.with(|fails| fails.set(false));
        match driver.inputs.recv_timeout(Duration::from_secs(1)) {
            Ok(Input::Computed { session, done }) => {
                assert_eq!(session, SessionKey(7));
                assert!(format!("{done:?}").contains("ok: false"), "{done:?}");
            }
            Ok(_) => panic!("expected the failed step"),
            Err(error) => panic!("no step came back: {error:?}"),
        }
    }

    // A thread that outlives its session's close, such as an RTSP writer
    // blocked in a send that a socket shutdown doesn't wake (Windows) and
    // only its own timeout ends, doesn't hold up shutdown (P129).
    // covers: P129
    #[test]
    fn shutdown_does_not_wait_for_a_thread_stuck_after_its_close() {
        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, _events) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let mut driver = Driver::new(stream, receiver, inputs.clone(), events, latency);
        let (release, stuck) = mpsc::channel::<()>();
        driver.retired.push(thread::spawn(move || {
            let _ = stuck.recv_timeout(Duration::from_secs(10));
        }));
        let run = thread::spawn(move || driver.run());
        let started = Instant::now();
        inputs
            .send(Input::Command(Box::new(Command::Shutdown)))
            .expect("the driver runs");
        run.join().expect("the driver ends");
        let took = started.elapsed();
        let _ = release.send(());
        assert!(took < Duration::from_secs(1), "shutdown took {took:?}");
    }

    // The old PTP service's thread still runs when a session wants the
    // service bound again: the start waits for a later turn instead of
    // joining it, and the speaker keeps the AirPlay 2 place (P158, P169).
    #[test]
    fn a_ptp_bind_waits_for_the_old_service_without_stalling_the_driver() {
        // The picked ports are let go before the driver binds them, so a
        // parallel test can take one; only that clash picks again.
        for _ in 0..5 {
            if ptp_bind_after_the_old_service() {
                return;
            }
        }
        panic!("another socket took a picked PTP port on every pick");
    }

    /// False when a picked port was taken before the driver bound it, which
    /// the driver tells as PTP unavailable.
    fn ptp_bind_after_the_old_service() -> bool {
        use crate::discovery::{DeviceId, ScopedAddr, ServiceKind, ServiceRecord};
        use std::net::{IpAddr, Ipv4Addr, TcpListener, UdpSocket};

        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, _events) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        // Both sockets are held until both are bound, so the two ports
        // differ, and on the address the driver binds.
        let bind_ip = crate::ptp::service_bind_ip(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let free = || {
            let [event, general] = [(); 2].map(|()| {
                UdpSocket::bind((bind_ip, 0))
                    .and_then(|socket| Ok((socket.local_addr()?.port(), socket)))
                    .expect("a free port")
            });
            crate::ptp::PtpPorts {
                event: event.0,
                general: general.0,
            }
        };
        let (local, remote) = (free(), free());
        let mut driver = Driver::new(stream, receiver, inputs, events, latency)
            .with_airplay2(true, false, Some([0x10, 0x20, 0x30, 0x40, 0x50, 0x60]))
            .with_ptp_ports(local, remote)
            .with_airplay2_sessions(1);

        // Receivers that take the connection and never answer.
        let listener = TcpListener::bind("127.0.0.1:0").expect("a listener");
        let port = listener.local_addr().expect("an address").port();
        let device = |n: u8| {
            let id = DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, n]);
            let record = ServiceRecord {
                kind: ServiceKind::AirPlay,
                instance: format!("Speaker {n}"),
                host: format!("speaker-{n}.local"),
                port,
                txt: [
                    "features=0x0,0x10240".to_owned(),
                    "flags=0x4".to_owned(),
                    "model=Speaker1,1".to_owned(),
                    format!("deviceid={id}"),
                ]
                .into_iter()
                .map(String::into_bytes)
                .collect(),
                addresses: vec![ScopedAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST))],
            };
            Device::from_records(DeviceKey::Id(id), None, Some(&record)).expect("a device")
        };
        let options = || SpeakerOptions::new(Volume::Db(-20.0));
        let counters = || Arc::new(SpeakerCounters::default());

        let (release, stuck) = mpsc::channel::<()>();
        driver.ptp_closing.push(thread::spawn(move || {
            let _ = stuck.recv_timeout(Duration::from_secs(10));
        }));
        let (first, second) = (device(1), device(2));
        let (first_key, second_key) = (first.key.clone(), second.key.clone());
        let started = Instant::now();
        driver.add_speaker(first, options(), counters(), now);
        let took = started.elapsed();
        assert!(took < Duration::from_secs(1), "the driver waited {took:?}");
        assert!(driver.speakers[&first_key].holds_ap2());
        assert!(driver.ptp.is_none());
        driver.add_speaker(second, options(), counters(), now);
        assert!(
            driver.speakers[&second_key].ap2_waiting,
            "a second AirPlay 2 speaker is refused meanwhile"
        );

        let _ = release.send(());
        let deadline = Instant::now() + Duration::from_secs(5);
        while driver
            .ptp_closing
            .iter()
            .any(|thread| !thread.is_finished())
        {
            assert!(Instant::now() < deadline, "the old thread ends");
            thread::sleep(Duration::from_millis(5));
        }
        driver.run_timers(now + Duration::from_secs(1));
        assert!(matches!(driver.speakers[&first_key].phase, Phase::Ap2(_)));
        if driver.ptp_unavailable_told {
            return false;
        }
        assert!(driver.ptp.is_some(), "the service is bound");
        assert!(driver.speakers[&second_key].ap2_waiting);
        drop(listener);
        true
    }

    // A on PTP, B waiting for PTP on another network, C on NTP: once A
    // ends, the service closes and B starts; C never holds it open (P205).
    // covers: P205
    #[test]
    fn a_ptp_waiter_starts_once_the_last_ptp_session_ends_whatever_ntp_sessions_run() {
        for _ in 0..5 {
            if ptp_waiter_after_the_last_ptp_session() {
                return;
            }
        }
        panic!("another socket took a picked PTP port on every pick");
    }

    fn ptp_waiter_after_the_last_ptp_session() -> bool {
        use crate::discovery::{DeviceId, ScopedAddr, ServiceKind, ServiceRecord};
        use std::net::{IpAddr, Ipv4Addr, TcpListener, UdpSocket};

        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, _events) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let free = || {
            let [event, general] = [(); 2].map(|()| {
                UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
                    .and_then(|socket| Ok((socket.local_addr()?.port(), socket)))
                    .expect("a free port")
            });
            crate::ptp::PtpPorts {
                event: event.0,
                general: general.0,
            }
        };
        let (local, remote) = (free(), free());
        let mut driver = Driver::new(stream, receiver, inputs, events, latency)
            .with_airplay2(true, false, Some([0x10, 0x20, 0x30, 0x40, 0x50, 0x60]))
            .with_ptp_ports(local, remote);
        let listener = TcpListener::bind("127.0.0.1:0").expect("a listener");
        let port = listener.local_addr().expect("an address").port();
        let device = |n: u8| {
            let id = DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, n]);
            let record = ServiceRecord {
                kind: ServiceKind::AirPlay,
                instance: format!("Speaker {n}"),
                host: format!("speaker-{n}.local"),
                port,
                txt: [
                    "features=0x0,0x10240".to_owned(),
                    "flags=0x4".to_owned(),
                    "model=Speaker1,1".to_owned(),
                    format!("deviceid={id}"),
                ]
                .into_iter()
                .map(String::into_bytes)
                .collect(),
                addresses: vec![ScopedAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST))],
            };
            Device::from_records(DeviceKey::Id(id), None, Some(&record)).expect("a device")
        };
        let options = || SpeakerOptions::new(Volume::Db(-20.0));
        let counters = || Arc::new(SpeakerCounters::default());
        let (a, b, c) = (device(1), device(2), device(3));
        let (a_key, b_key, c_key) = (a.key.clone(), b.key.clone(), c.key.clone());
        driver.add_speaker(a, options(), counters(), now);
        if driver.ptp_unavailable_told {
            return false;
        }
        assert!(driver.ptp.is_some(), "the service is bound");
        // Each start comes at its own connect turn (P222).
        let (b_turn, c_turn) = (
            now + crate::connects::CONNECT_SPACING,
            now + crate::connects::CONNECT_SPACING * 2,
        );
        driver.add_speaker(b, options(), counters(), b_turn);
        driver.add_speaker(c, options(), counters(), c_turn);
        // A is served; C, set up with the PtpPeer, had its SETUP answered
        // with NTP but not yet its RECORD; B was refused with "PTP in use on
        // another network".
        if let Phase::Ap2(active) = &mut driver.speakers.get_mut(&a_key).expect("A").phase {
            active.ptp_served = true;
        }
        assert!(
            matches!(&driver.speakers[&c_key].phase, Phase::Ap2(active) if active.ptp_configured),
            "C was offered the PtpPeer"
        );
        driver.ap2_event(
            &c_key,
            crate::ap2::Ap2Event::TimingChosen(crate::ap2::Timing::Ntp),
            c_turn,
        );
        assert!(driver.ptp.is_some(), "A still uses the service");
        driver.end_session(&b_key, Phase::Failed);
        driver.ap2_refusals += 1;
        let refusal = driver.ap2_refusals;
        let waiter = driver.speakers.get_mut(&b_key).expect("B");
        waiter.ptp_waiting = true;
        waiter.ap2_refusal = refusal;

        driver.end_session(&a_key, Phase::Failed);
        driver.flush(c_turn);
        assert!(driver.ptp.is_none(), "C on NTP holds no service");
        assert!(
            !driver.speakers[&b_key].ptp_waiting
                && matches!(driver.speakers[&b_key].phase, Phase::Waiting(_)),
            "B starts"
        );
        assert!(matches!(driver.speakers[&c_key].phase, Phase::Ap2(_)));
        drop(listener);
        true
    }

    // A plays on a PTP service bound over IPv6. B speaks both, has no IPv6
    // address and remembers PTP, and only the preference sends it to
    // AirPlay 2: AirPlay 1 plays it instead of a wait for PTP (P214).
    // covers: P214
    #[test]
    fn a_dual_speaker_only_the_preference_sends_to_airplay2_plays_airplay1_rather_than_wait_for_ptp()
     {
        for _ in 0..5 {
            if dual_speaker_beside_a_ptp_service_elsewhere() {
                return;
            }
        }
        panic!("another socket took a picked PTP port on every pick");
    }

    fn dual_speaker_beside_a_ptp_service_elsewhere() -> bool {
        use crate::discovery::{DeviceId, ScopedAddr, ServiceKind, ServiceRecord};
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, UdpSocket};

        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, _events) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let bind_ip = crate::ptp::service_bind_ip(v6);
        let free = || {
            let [event, general] = [(); 2].map(|()| {
                UdpSocket::bind((bind_ip, 0))
                    .and_then(|socket| Ok((socket.local_addr()?.port(), socket)))
                    .expect("a free port")
            });
            crate::ptp::PtpPorts {
                event: event.0,
                general: general.0,
            }
        };
        let (local, remote) = (free(), free());
        let mut driver = Driver::new(stream, receiver, inputs, events, latency)
            .with_airplay2(true, true, Some([0x10, 0x20, 0x30, 0x40, 0x50, 0x60]))
            .with_ptp_ports(local, remote);
        let listener_v6 = TcpListener::bind((v6, 0)).expect("a listener");
        let listener_v4 = TcpListener::bind("127.0.0.1:0").expect("a listener");
        let record = |kind: ServiceKind, n: u8, address: IpAddr, port: u16, txt: Vec<String>| {
            ServiceRecord {
                kind,
                instance: format!("Speaker {n}"),
                host: format!("speaker-{n}.local"),
                port,
                txt: txt.into_iter().map(String::into_bytes).collect(),
                addresses: vec![ScopedAddr::new(address)],
            }
        };
        // Features bits 38, 41 (PTP) and 48 (P16, P157).
        let airplay_txt = |id: DeviceId| {
            vec![
                "features=0x0,0x10240".to_owned(),
                "flags=0x4".to_owned(),
                "model=Speaker1,1".to_owned(),
                format!("deviceid={id}"),
            ]
        };
        let a_id = DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, 1]);
        let a_port = listener_v6.local_addr().expect("an address").port();
        let a_record = record(ServiceKind::AirPlay, 1, v6, a_port, airplay_txt(a_id));
        let a = Device::from_records(DeviceKey::Id(a_id), None, Some(&a_record)).expect("A");
        let b_id = DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, 2]);
        let v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let b_port = listener_v4.local_addr().expect("an address").port();
        let raop_txt = [
            "txtvers=1",
            "ch=2",
            "cn=0",
            "et=0",
            "sr=44100",
            "ss=16",
            "tp=UDP",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let b_raop = record(ServiceKind::Raop, 2, v4, b_port, raop_txt);
        let b_airplay = record(ServiceKind::AirPlay, 2, v4, b_port, airplay_txt(b_id));
        let b =
            Device::from_records(DeviceKey::Id(b_id), Some(&b_raop), Some(&b_airplay)).expect("B");
        assert_eq!(b.choose_path(true, None), Ok(ProtocolPath::AirPlay1));
        let (a_key, b_key) = (a.key.clone(), b.key.clone());
        let counters = || Arc::new(SpeakerCounters::default());
        driver.add_speaker(a, SpeakerOptions::new(Volume::Db(-20.0)), counters(), now);
        if driver.ptp_unavailable_told {
            return false;
        }
        assert!(driver.ptp.is_some(), "the service is bound over IPv6");
        assert!(
            matches!(&driver.speakers[&a_key].phase, Phase::Ap2(active) if active.may_take_ptp())
        );
        let mut options = SpeakerOptions::new(Volume::Db(-20.0));
        options.timing = Some(super::super::TimingMemory::of(&b, crate::ap2::Timing::Ptp));
        // B starts at its own connect turn (P222).
        driver.add_speaker(
            b,
            options,
            counters(),
            now + crate::connects::CONNECT_SPACING,
        );
        let b = &driver.speakers[&b_key];
        assert!(!b.ptp_waiting, "B waits for PTP");
        assert!(matches!(b.phase, Phase::Active(_)), "B is not on AirPlay 1");
        drop((listener_v6, listener_v4));
        true
    }

    /// A driver with one AirPlay 2 place, and a receiver that takes the
    /// connection and never answers.
    fn one_place_driver(now: Instant) -> (Driver, std::net::TcpListener) {
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, _events) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let driver = Driver::new(stream, receiver, inputs, events, latency)
            .with_airplay2(true, false, Some([0x10, 0x20, 0x30, 0x40, 0x50, 0x60]))
            .with_airplay2_sessions(1);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a listener");
        (driver, listener)
    }

    fn place_key(n: u8) -> DeviceKey {
        DeviceKey::Id(crate::discovery::DeviceId([
            0x02, 0x00, 0x5E, 0x00, 0x53, n,
        ]))
    }

    fn place_record(
        kind: crate::discovery::ServiceKind,
        n: u8,
        port: u16,
    ) -> crate::discovery::ServiceRecord {
        use crate::discovery::{ScopedAddr, ServiceKind, ServiceRecord};
        use std::net::{IpAddr, Ipv4Addr};
        let txt = match kind {
            ServiceKind::Raop => [
                "txtvers=1",
                "ch=2",
                "cn=0",
                "et=0",
                "sr=44100",
                "ss=16",
                "tp=UDP",
            ]
            .map(str::to_owned)
            .to_vec(),
            ServiceKind::AirPlay => vec![
                "features=0x0,0x10040".to_owned(),
                "flags=0x4".to_owned(),
                "model=Speaker1,1".to_owned(),
                format!("deviceid=02:00:5E:00:53:{n:02X}"),
            ],
        };
        ServiceRecord {
            kind,
            instance: format!("Speaker {n}"),
            host: format!("speaker-{n}.local"),
            port,
            txt: txt.into_iter().map(String::into_bytes).collect(),
            addresses: vec![ScopedAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST))],
        }
    }

    fn place_device(n: u8, port: u16, raop: bool, airplay: bool) -> Device {
        use crate::discovery::ServiceKind;
        let raop = raop.then(|| place_record(ServiceKind::Raop, n, port));
        let airplay = airplay.then(|| place_record(ServiceKind::AirPlay, n, port));
        Device::from_records(place_key(n), raop.as_ref(), airplay.as_ref()).expect("a device")
    }

    /// Discovery that runs and reports nothing more.
    struct QuietBrowser;

    impl crate::discovery::Browser for QuietBrowser {
        fn poll_event(&mut self) -> Option<crate::discovery::BrowseEvent> {
            None
        }
    }

    /// Discovery saw the speaker's AirPlay record and then its goodbye (P215).
    fn lapse(driver: &mut Driver, n: u8, port: u16) {
        use crate::discovery::{BrowseEvent, ServiceKind};
        driver.browser = Some(Box::new(QuietBrowser));
        let record = place_record(ServiceKind::AirPlay, n, port);
        let instance = record.instance.clone();
        driver.directory.apply(BrowseEvent::Resolved(record));
        driver.directory.apply(BrowseEvent::Removed {
            kind: ServiceKind::AirPlay,
            instance,
        });
        assert!(driver.lapsed(&place_key(n)));
    }

    /// A browser that hands over its events, then nothing.
    struct Held(Vec<crate::discovery::BrowseEvent>);

    impl crate::discovery::Browser for Held {
        fn poll_event(&mut self) -> Option<crate::discovery::BrowseEvent> {
            (!self.0.is_empty()).then(|| self.0.remove(0))
        }
    }

    // A fresh browse first takes in what the old browser still holds, a
    // receiver that left included (S352).
    #[test]
    fn a_fresh_browse_takes_in_what_the_old_browser_still_held() {
        use crate::discovery::{BrowseEvent, ServiceKind};
        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, seen) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let mut driver = Driver::new(stream, receiver, inputs, events, latency);
        let first = place_record(ServiceKind::AirPlay, 1, 7000);
        let instance = first.instance.clone();
        let browser = Held(vec![BrowseEvent::Resolved(first)]);
        driver.command(Command::StartDiscovery(Box::new(browser)), now);
        driver.browser = Some(Box::new(Held(vec![BrowseEvent::Removed {
            kind: ServiceKind::AirPlay,
            instance,
        }])));
        let second = place_record(ServiceKind::AirPlay, 2, 7000);
        let fresh = Held(vec![BrowseEvent::Resolved(second)]);
        driver.command(Command::StartDiscovery(Box::new(fresh)), now);
        let listed: Vec<(bool, DeviceKey)> = seen
            .try_iter()
            .filter_map(|event| match event {
                SenderEvent::Receiver(ReceiverEvent::Appeared(info)) => {
                    Some((true, info.device.key))
                }
                SenderEvent::Receiver(ReceiverEvent::Gone(key)) => Some((false, key)),
                _ => None,
            })
            .collect();
        assert_eq!(
            listed,
            [
                (true, place_key(1)),
                (false, place_key(1)),
                (true, place_key(2))
            ]
        );
    }

    // A fresh browse asks for every receiver again. One that went without a
    // goodbye never answers it and leaves the list after ten seconds, a
    // speaker that is on once it is off; a session that plays is an answer.
    // covers: P18
    #[test]
    fn a_receiver_that_does_not_answer_a_fresh_browse_leaves_after_ten_seconds_unless_it_is_on() {
        use crate::discovery::{BrowseEvent, ServiceKind};
        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, seen) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let mut driver = Driver::new(stream, receiver, inputs, events, latency);
        let browse = |driver: &mut Driver, answering: &[u8], at: Instant| {
            let records = answering
                .iter()
                .map(|&n| {
                    BrowseEvent::Resolved(crate::discovery::ServiceRecord {
                        instance: format!("02005E0053{n:02X}@Speaker {n}"),
                        ..place_record(ServiceKind::Raop, n, 7000)
                    })
                })
                .collect();
            driver.command(Command::StartDiscovery(Box::new(Held(records))), at);
        };
        let listed = |driver: &Driver| -> Vec<u8> {
            (1..=4)
                .filter(|&n| driver.directory.device(&place_key(n)).is_some())
                .collect()
        };
        browse(&mut driver, &[1, 2, 3, 4], now);
        for on in [4, 3] {
            let device = place_device(on, 7000, true, false);
            driver.add_speaker(device, place_options(), place_counters(), now);
        }
        let playing = driver.speakers.get_mut(&place_key(4)).expect("on");
        let Phase::Active(active) = &mut playing.phase else {
            panic!("no session");
        };
        active.played = true;

        browse(&mut driver, &[1], now);
        driver.run_timers(now + Duration::from_millis(9_900));
        assert_eq!(listed(&driver), [1, 2, 3, 4], "ten seconds to answer");
        driver.run_timers(now + Duration::from_secs(10));
        assert_eq!(listed(&driver), [1, 3, 4]);
        let gone: Vec<DeviceKey> = seen
            .try_iter()
            .filter_map(|event| match event {
                SenderEvent::Receiver(ReceiverEvent::Gone(key)) => Some(key),
                _ => None,
            })
            .collect();
        assert_eq!(gone, [place_key(2)]);

        driver.speakers.clear();
        driver.run_timers(now + Duration::from_secs(11));
        assert_eq!(listed(&driver), [1, 4]);
    }

    fn place_options() -> SpeakerOptions {
        SpeakerOptions::new(Volume::Db(-20.0))
    }

    fn place_counters() -> Arc<SpeakerCounters> {
        Arc::new(SpeakerCounters::default())
    }

    /// X (AirPlay 1) takes the connect turn, so A (AirPlay 2) waits in the
    /// queue holding the one place and B is refused for it.
    fn a_queued_and_b_refused(driver: &mut Driver, port: u16, now: Instant) {
        let (x, a, b) = (
            place_device(1, port, true, false),
            place_device(2, port, false, true),
            place_device(3, port, false, true),
        );
        driver.add_speaker(x, place_options(), place_counters(), now);
        assert!(matches!(
            driver.speakers[&place_key(1)].phase,
            Phase::Active(_)
        ));
        driver.add_speaker(a, place_options(), place_counters(), now);
        assert!(matches!(
            driver.speakers[&place_key(2)].phase,
            Phase::Queued { ap2: true }
        ));
        driver.add_speaker(b, place_options(), place_counters(), now);
        assert!(driver.speakers[&place_key(3)].ap2_waiting, "B is refused");
    }

    fn b_got_the_place(driver: &Driver) -> bool {
        let b = &driver.speakers[&place_key(3)];
        !b.ap2_waiting && b.holds_ap2()
    }

    // A, queued for AirPlay 2, holds the one place, so B is refused; when
    // A's turn comes its records send it to AirPlay 1, and B gets the place
    // without waiting for another AirPlay 2 session to end.
    // covers: P169, P222
    #[test]
    fn a_queued_airplay2_start_that_ends_before_its_session_hands_the_place_on() {
        let now = Instant::now();
        let (mut driver, listener) = one_place_driver(now);
        let port = listener.local_addr().expect("an address").port();
        a_queued_and_b_refused(&mut driver, port, now);

        // Discovery now shows A's RAOP record too, as the device its turn reads.
        driver.speakers.get_mut(&place_key(2)).expect("A").device =
            place_device(2, port, true, true);
        driver.run_timers(now + crate::connects::CONNECT_SPACING);
        assert!(matches!(
            driver.speakers[&place_key(2)].phase,
            Phase::Active(_)
        ));
        assert!(b_got_the_place(&driver), "B gets the place A let go");
        drop(listener);
    }

    // The same with A's records gone by its turn: A is unannounced and B
    // gets the place.
    // covers: P215, P222
    #[test]
    fn a_queued_airplay2_start_whose_records_lapse_hands_the_place_on() {
        let now = Instant::now();
        let (mut driver, listener) = one_place_driver(now);
        let port = listener.local_addr().expect("an address").port();
        a_queued_and_b_refused(&mut driver, port, now);

        lapse(&mut driver, 2, port);
        driver.run_timers(now + crate::connects::CONNECT_SPACING);
        assert!(matches!(
            driver.speakers[&place_key(2)].phase,
            Phase::Unannounced
        ));
        assert!(b_got_the_place(&driver), "B gets the place A let go");
        drop(listener);
    }

    // A's AirPlay 2 session dropped and waits for its retry, keeping the one
    // place, so B is refused; A's records lapse before the retry falls due,
    // so the retry ends unannounced and hands the place to B.
    // covers: P169, P215
    #[test]
    fn an_airplay2_retry_whose_records_lapse_hands_the_place_on() {
        let now = Instant::now();
        let (mut driver, listener) = one_place_driver(now);
        let port = listener.local_addr().expect("an address").port();
        let (a, b) = (
            place_device(2, port, false, true),
            place_device(3, port, false, true),
        );
        driver.add_speaker(a, place_options(), place_counters(), now);
        assert!(matches!(
            driver.speakers[&place_key(2)].phase,
            Phase::Ap2(_)
        ));
        let retry_at = now + Duration::from_secs(1);
        driver.end_session(&place_key(2), Phase::Waiting(retry_at));
        let waiting = driver.speakers.get_mut(&place_key(2)).expect("A");
        waiting.ap2_retry = true;
        waiting.next_start = StartKind::Retry;
        driver.add_speaker(b, place_options(), place_counters(), now);
        assert!(driver.speakers[&place_key(3)].ap2_waiting, "B is refused");

        lapse(&mut driver, 2, port);
        driver.run_timers(retry_at);
        let a = &driver.speakers[&place_key(2)];
        assert!(matches!(a.phase, Phase::Unannounced));
        assert!(!a.ap2_retry, "A holds no place for a later start");
        assert!(b_got_the_place(&driver), "B gets the place A let go");
        drop(listener);
    }

    /// A verifier without keys, for driving a session by hand.
    struct OpenVerifier;

    impl crate::session::Verifier for OpenVerifier {
        fn first_request(&mut self) -> Vec<u8> {
            vec![1, 0, 0, 0]
        }

        fn second_request(
            &mut self,
            _first_response: &[u8],
        ) -> Result<Vec<u8>, crate::session::VerifyFailure> {
            Ok(vec![0, 0, 0, 0])
        }
    }

    fn answer(cseq: u32, body: &[u8]) -> Vec<u8> {
        let mut response = crate::rtsp::Response::new(200, "OK");
        response.headers.push("CSeq", cseq.to_string());
        response.body = body.to_vec();
        response.encode()
    }

    // After the reconnect of P58, the earlier connection's reader and writer
    // can both still report its close (and the reader its last bytes). Those
    // carry the earlier connect attempt and are dropped, so they don't end
    // the new attempt as Unreachable.
    // covers: P228
    #[test]
    fn late_events_from_the_connection_before_a_reconnect_are_dropped() {
        use crate::discovery::{ScopedAddr, ServiceKind, ServiceRecord};
        use crate::session::Connection;
        use std::net::IpAddr;

        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, emitted) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let mut driver = Driver::new(stream, receiver, inputs, events, latency);

        // A receiver address that takes the reconnect and never answers.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a listener");
        let address = listener.local_addr().expect("an address");
        let record = ServiceRecord {
            kind: ServiceKind::Raop,
            instance: "0123456789AB@Living Room".to_owned(),
            host: "living.local".to_owned(),
            port: address.port(),
            txt: vec![b"et=0".to_vec()],
            addresses: vec![ScopedAddr::new(address.ip())],
        };
        let device =
            Device::from_records(record.device_key(), Some(&record), None).expect("a device");
        let key = device.key.clone();

        // A session whose second pair-verify step was answered 200, with
        // OPTIONS out: a close now gets the one reconnect.
        let mut config = SessionConfig::new(vec![address], Volume::Db(-20.0));
        config.verifier = Some(Box::new(OpenVerifier));
        let ids = SessionIds::generate(&mut OsEntropy).expect("identifiers");
        let mut session = Session::new(config, ids, now);
        let connection = Connection {
            local: address.ip(),
            control_port: 1,
            timing_port: 2,
        };
        session.handle_connected(connection, now);
        session.handle_input(&answer(0, &[0x5A; 96]), now);
        session.handle_input(&answer(1, &[]), now);
        while session.poll_output().is_some() {}
        let session_key = SessionKey(0);
        driver.next_session = 1;
        driver.sessions.insert(session_key, key.clone());
        driver.speakers.insert(
            key.clone(),
            Speaker {
                device,
                options: SpeakerOptions::new(Volume::Db(-20.0)),
                counters: Arc::new(SpeakerCounters::default()),
                backoff: Backoff::new(),
                phase: Phase::Active(Box::new(Active {
                    key: session_key,
                    session,
                    codec: Codec::Alac,
                    software_volume: false,
                    software_mute: false,
                    attempt: 1,
                    io: None,
                    stream_id: None,
                    played: false,
                })),
                removing: false,
                airplay1_outcome: None,
                ap2_waiting: false,
                ptp_waiting: false,
                ap2_refusal: 0,
                ap2_retry: false,
                reads_volume: false,
                target: None,
                next_start: StartKind::Host,
                told_connecting: false,
                started_as: StartKind::Host,
                restarting: false,
                receiver_wait: false,
                airplay1_fallback: false,
                evidence: None,
                after_close: false,
                after_loss: None,
            },
        );

        // The reader's close: the session connects again, as attempt 2.
        let closed = |attempt| IoEvent::RtspClosed {
            session: session_key,
            attempt,
            by_peer: true,
        };
        driver.io_event(closed(1), now);
        driver.flush(now);
        let state = |driver: &mut Driver| {
            driver
                .active(&key)
                .map(|active| (active.session.state(), active.attempt))
        };
        assert_eq!(state(&mut driver), Some((State::Connecting, 2)));

        // Connecting again after a connection, it keeps its session when
        // discovery adds an address (P228).
        let mut wider = record.clone();
        let added: IpAddr = "192.0.2.58".parse().expect("an address");
        wider.addresses.push(ScopedAddr::new(added));
        let changes = driver.directory.apply(BrowseEvent::Resolved(wider));
        driver.report_changes(changes);
        driver.run_timers(now);
        assert_eq!(state(&mut driver), Some((State::Connecting, 2)));
        assert_eq!(
            driver.active(&key).map(|active| active.key),
            Some(session_key)
        );

        // The writer's close and the reader's last bytes, late: dropped.
        driver.io_event(closed(1), now);
        driver.io_event(closed(1), now);
        driver.io_event(
            IoEvent::Rtsp {
                session: session_key,
                attempt: 1,
                bytes: answer(2, &[]),
            },
            now,
        );
        driver.flush(now);
        assert_eq!(state(&mut driver), Some((State::Connecting, 2)));
        let failed = emitted.try_iter().any(|event| {
            matches!(
                event,
                SenderEvent::Speaker {
                    event: SpeakerEvent::Error(_),
                    ..
                }
            )
        });
        assert!(!failed, "no error from the earlier connection's events");

        // The current attempt's close still counts (here: Unreachable, as
        // it closes while connecting).
        driver.io_event(closed(2), now);
        driver.flush(now);
        let failed = emitted.try_iter().any(|event| {
            matches!(
                event,
                SenderEvent::Speaker {
                    event: SpeakerEvent::Error(_),
                    ..
                }
            )
        });
        assert!(failed);
        drop(listener);
    }

    // A driver that stalled past the response timeout, with the answer
    // already queued, reads the answer before its timers count it missing;
    // without the answer the same stall times the request out.
    // covers: P134
    #[test]
    fn an_answer_queued_while_the_driver_stalled_is_read_before_the_timers_run() {
        assert!(
            !times_out_after_a_stall(true),
            "the queued answer timed out"
        );
        assert!(times_out_after_a_stall(false), "no answer, yet no timeout");
    }

    /// Whether OPTIONS, sent 11 s before the driver's first turn, times out
    /// when its answer was or wasn't queued before that turn.
    fn times_out_after_a_stall(answered: bool) -> bool {
        use crate::discovery::{ScopedAddr, ServiceKind, ServiceRecord};
        use crate::session::{Connection, RESPONSE_TIMEOUT};

        let address: std::net::SocketAddr = "192.0.2.21:7000".parse().expect("an address");
        let now = Instant::now();
        let sent = now
            .checked_sub(RESPONSE_TIMEOUT + Duration::from_secs(1))
            .expect("a clock older than the timeout");
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, emitted) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let mut driver = Driver::new(stream, receiver, inputs.clone(), events, latency);
        let record = ServiceRecord {
            kind: ServiceKind::Raop,
            instance: "0123456789AB@Living Room".to_owned(),
            host: "living.local".to_owned(),
            port: address.port(),
            txt: vec![b"et=0".to_vec()],
            addresses: vec![ScopedAddr::new(address.ip())],
        };
        let device =
            Device::from_records(record.device_key(), Some(&record), None).expect("a device");
        let key = device.key.clone();

        // OPTIONS went out 11 s ago, after the pair-verify.
        let mut config = SessionConfig::new(vec![address], Volume::Db(-20.0));
        config.verifier = Some(Box::new(OpenVerifier));
        let ids = SessionIds::generate(&mut OsEntropy).expect("identifiers");
        let mut session = Session::new(config, ids, sent);
        let connection = Connection {
            local: address.ip(),
            control_port: 1,
            timing_port: 2,
        };
        session.handle_connected(connection, sent);
        session.handle_input(&answer(0, &[0x5A; 96]), sent);
        session.handle_input(&answer(1, &[]), sent);
        while session.poll_output().is_some() {}
        let session_key = SessionKey(0);
        driver.next_session = 1;
        driver.sessions.insert(session_key, key.clone());
        driver.speakers.insert(
            key.clone(),
            Speaker {
                device,
                options: SpeakerOptions::new(Volume::Db(-20.0)),
                counters: Arc::new(SpeakerCounters::default()),
                backoff: Backoff::new(),
                phase: Phase::Active(Box::new(Active {
                    key: session_key,
                    session,
                    codec: Codec::Alac,
                    software_volume: false,
                    software_mute: false,
                    attempt: 1,
                    io: None,
                    stream_id: None,
                    played: false,
                })),
                removing: false,
                airplay1_outcome: None,
                ap2_waiting: false,
                ptp_waiting: false,
                ap2_refusal: 0,
                ap2_retry: false,
                reads_volume: false,
                target: None,
                next_start: StartKind::Host,
                told_connecting: false,
                started_as: StartKind::Host,
                restarting: false,
                receiver_wait: false,
                airplay1_fallback: false,
                evidence: None,
                after_close: false,
                after_loss: None,
            },
        );

        // The answer arrived during the stall, before the turn that runs
        // the timers; shutdown comes only once the driver has gone quiet.
        if answered {
            inputs
                .send(Input::Io(IoEvent::Rtsp {
                    session: session_key,
                    attempt: 1,
                    bytes: answer(2, &[]),
                }))
                .expect("the driver's queue");
        }
        let timeout = |event: &SenderEvent| {
            matches!(
                event,
                SenderEvent::Speaker {
                    event: SpeakerEvent::Error(error),
                    ..
                } if error.error.kind == ErrorKind::Timeout
            )
        };
        // Without the answer, a slow runner may start the driver late, so
        // the shutdown waits for the timeout rather than a short quiet.
        let quiet = Duration::from_millis(if answered { 300 } else { 5000 });
        let run = thread::spawn(move || driver.run());
        let mut timed_out = false;
        while let Ok(event) = emitted.recv_timeout(quiet) {
            if timeout(&event) {
                timed_out = true;
                break;
            }
        }
        inputs
            .send(Input::Command(Box::new(Command::Shutdown)))
            .expect("the driver runs");
        run.join().expect("the driver ends");
        timed_out || emitted.try_iter().any(|event| timeout(&event))
    }

    // A turn's closing wait and the next turn's first drain share one
    // budget, so a flood never runs more than it between two flushes.
    #[test]
    fn a_flood_of_inputs_runs_one_budget_between_two_flushes() {
        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, _emitted) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let mut driver = Driver::new(stream, receiver, inputs.clone(), events, latency);
        let flood = 3 * INPUTS_PER_TURN;
        for _ in 0..flood {
            inputs
                .send(Input::Io(IoEvent::RtspClosed {
                    session: SessionKey(99),
                    attempt: 1,
                    by_peer: true,
                }))
                .expect("the driver's queue");
        }

        // As in `run`: one turn's closing wait, then the next turn's first.
        driver.wait(now + Duration::from_secs(1));
        driver.wait(Instant::now());
        let left = driver.inputs.try_iter().count();
        assert_eq!(flood - left, INPUTS_PER_TURN);
    }

    // An AirPlay 2 only receiver first listed with its IPv6 address alone:
    // the session still connecting there starts again on the IPv4 address
    // discovery adds, instead of waiting out the connect timeout.
    // covers: P228
    #[test]
    fn a_connecting_airplay2_session_starts_again_on_an_address_discovery_adds() {
        use crate::ap2::Ap2Output;
        use crate::discovery::{DeviceId, ScopedAddr, ServiceKind, ServiceRecord};
        use std::net::{IpAddr, SocketAddr};

        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, _events) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let mut driver = Driver::new(stream, receiver, inputs, events, latency).with_airplay2(
            true,
            false,
            Some([0x10, 0x20, 0x30, 0x40, 0x50, 0x60]),
        );
        let id = DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, 0x55]);
        let v6: IpAddr = "2001:db8::55".parse().expect("an address");
        let v4: IpAddr = "192.0.2.55".parse().expect("an address");
        let record = |addresses: &[IpAddr]| ServiceRecord {
            kind: ServiceKind::AirPlay,
            instance: "Test TV".to_owned(),
            host: "speaker.local".to_owned(),
            port: 7000,
            txt: [
                "features=0x0,0x10040".to_owned(),
                "flags=0x4".to_owned(),
                "model=Speaker1,1".to_owned(),
                format!("deviceid={id}"),
            ]
            .into_iter()
            .map(String::into_bytes)
            .collect(),
            addresses: addresses.iter().copied().map(ScopedAddr::new).collect(),
        };
        let changes = driver.directory.apply(BrowseEvent::Resolved(record(&[v6])));
        driver.report_changes(changes);
        let device = driver.directory.devices().next().cloned().expect("listed");
        let key = device.key.clone();
        let counters = Arc::new(SpeakerCounters::default());
        // It starts as a P179 restart on NTP only, which its own restart keeps.
        driver.ptp_restart.insert(key.clone(), None);
        driver.add_speaker(
            device,
            SpeakerOptions::new(Volume::Db(-20.0)),
            Arc::clone(&counters),
            now,
        );
        assert_eq!(
            driver.next_ap2_output(&key),
            Some(Ap2Output::Connect(SocketAddr::new(v6, 7000)))
        );
        let mut relist = |addresses: &[IpAddr]| {
            let changes = driver
                .directory
                .apply(BrowseEvent::Resolved(record(addresses)));
            driver.report_changes(changes);
            driver.run_timers(Instant::now() + Duration::from_secs(1));
            driver.next_ap2_output(&key)
        };

        // A refresh with the same addresses leaves it connecting.
        assert_eq!(relist(&[v6]), None);
        assert_eq!(
            relist(&[v4, v6]),
            Some(Ap2Output::Connect(SocketAddr::new(v4, 7000)))
        );
        // Neither does a refresh that lists fewer.
        assert_eq!(relist(&[v4]), None);
        // The new session's connect is the same start, counted once.
        assert_eq!(counters.connect_starts(), 1);
        assert!(driver.ptp_excluded.contains(&key));
    }

    // A RAOP receiver first listed with its IPv6 address alone: the AirPlay
    // 1 session still connecting there starts again on the IPv4 address
    // discovery adds; once connected, a new address leaves it alone.
    // covers: P228
    #[test]
    fn a_connecting_airplay1_session_starts_again_on_an_address_discovery_adds() {
        use crate::discovery::{ScopedAddr, ServiceKind, ServiceRecord};
        use crate::session::Connection;
        use std::net::{IpAddr, SocketAddr};

        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, _events) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let mut driver = Driver::new(stream, receiver, inputs, events, latency);
        let v6: IpAddr = "2001:db8::56".parse().expect("an address");
        let v4: IpAddr = "192.0.2.56".parse().expect("an address");
        let other: IpAddr = "192.0.2.57".parse().expect("an address");
        let record = |addresses: &[IpAddr]| ServiceRecord {
            kind: ServiceKind::Raop,
            instance: "0123456789AB@Living Room".to_owned(),
            host: "living.local".to_owned(),
            port: 5000,
            txt: vec![b"cn=0,1".to_vec(), b"et=0".to_vec()],
            addresses: addresses.iter().copied().map(ScopedAddr::new).collect(),
        };
        let changes = driver.directory.apply(BrowseEvent::Resolved(record(&[v6])));
        driver.report_changes(changes);
        let device = driver.directory.devices().next().cloned().expect("listed");
        let key = device.key.clone();
        let counters = Arc::new(SpeakerCounters::default());
        driver.add_speaker(
            device,
            SpeakerOptions::new(Volume::Db(-20.0)),
            Arc::clone(&counters),
            now,
        );
        assert_eq!(
            driver.next_output(&key),
            Some(Output::Connect(SocketAddr::new(v6, 5000)))
        );
        let relist = |driver: &mut Driver, addresses: &[IpAddr]| {
            let changes = driver
                .directory
                .apply(BrowseEvent::Resolved(record(addresses)));
            driver.report_changes(changes);
            driver.run_timers(Instant::now() + Duration::from_secs(1));
            driver.next_output(&key)
        };

        // A refresh with the same addresses leaves it connecting.
        assert_eq!(relist(&mut driver, &[v6]), None);
        assert_eq!(
            relist(&mut driver, &[v4, v6]),
            Some(Output::Connect(SocketAddr::new(v4, 5000)))
        );
        // Neither does a refresh that lists fewer.
        assert_eq!(relist(&mut driver, &[v4]), None);
        // The new session's connect is the same start, counted once.
        assert_eq!(counters.connect_starts(), 1);

        let connection = Connection {
            local: v4,
            control_port: 1,
            timing_port: 2,
        };
        let active = driver.active(&key).expect("an AirPlay 1 session");
        active.session.handle_connected(connection, now);
        relist(&mut driver, &[v4, other]);
        let remote = driver
            .active(&key)
            .and_then(|active| active.session.remote_addr());
        assert_eq!(remote, Some(SocketAddr::new(v4, 5000)));
    }

    // Every instance a renamed device left behind goes with the stop, so
    // none comes back as a ghost under its old name (P18).
    // covers: P18
    #[test]
    fn stopping_discovery_forgets_every_instance_of_a_device() {
        use crate::discovery::{ScopedAddr, ServiceKind, ServiceRecord};

        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, _events) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let mut driver = Driver::new(stream, receiver, inputs, events, latency);
        for name in ["0123456789AB@Dapur", "0123456789AB@Ruang"] {
            let changes = driver.directory.apply(BrowseEvent::Resolved(ServiceRecord {
                kind: ServiceKind::Raop,
                instance: name.to_owned(),
                host: "living.local".to_owned(),
                port: 5000,
                txt: vec![b"cn=0,1".to_vec(), b"et=0".to_vec()],
                addresses: vec![ScopedAddr::new("192.0.2.58".parse().expect("an address"))],
            }));
            driver.report_changes(changes);
        }
        driver.stop_discovery();
        assert_eq!(driver.directory.devices().count(), 0);
    }

    const KITCHEN: [u8; 4] = [192, 0, 2, 59];

    /// A RAOP receiver at a fixed address, on `port`.
    fn kitchen(port: u16) -> crate::discovery::ServiceRecord {
        use crate::discovery::{ScopedAddr, ServiceKind, ServiceRecord};
        ServiceRecord {
            kind: ServiceKind::Raop,
            instance: "0123456789AB@Kitchen".to_owned(),
            host: "kitchen.local".to_owned(),
            port,
            txt: vec![b"cn=0,1".to_vec(), b"et=0".to_vec()],
            addresses: vec![ScopedAddr::new(KITCHEN.into())],
        }
    }

    /// The receiver's `_airplay._tcp` record, AirPlay 1 only, with `keys`.
    fn kitchen_airplay(keys: &[&str]) -> crate::discovery::ServiceRecord {
        use crate::discovery::{ScopedAddr, ServiceKind, ServiceRecord};
        let mut txt = vec![
            b"features=0x0".to_vec(),
            b"deviceid=01:23:45:67:89:AB".to_vec(),
        ];
        txt.extend(keys.iter().map(|key| key.as_bytes().to_vec()));
        ServiceRecord {
            kind: ServiceKind::AirPlay,
            instance: "Kitchen".to_owned(),
            host: "kitchen.local".to_owned(),
            port: 7000,
            txt,
            addresses: vec![ScopedAddr::new(KITCHEN.into())],
        }
    }

    fn connect_kitchen(port: u16) -> Output {
        Output::Connect(std::net::SocketAddr::from((KITCHEN, port)))
    }

    /// A driver with a speaker on [`kitchen`] port 5000, its session
    /// connecting.
    fn kitchen_driver(now: Instant) -> (Driver, DeviceKey) {
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, _events) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let mut driver = Driver::new(stream, receiver, inputs, events, latency);
        for record in [kitchen(5000), kitchen_airplay(&["flags=0x4"])] {
            let changes = driver.directory.apply(BrowseEvent::Resolved(record));
            driver.report_changes(changes);
        }
        let device = driver.directory.devices().next().cloned().expect("listed");
        let key = device.key.clone();
        driver.add_speaker(
            device,
            SpeakerOptions::new(Volume::Db(-20.0)),
            Arc::new(SpeakerCounters::default()),
            now,
        );
        assert_eq!(driver.next_output(&key), Some(connect_kitchen(5000)));
        (driver, key)
    }

    /// Discovery lists [`kitchen`] on `port`; what the speaker sends by `at`.
    fn relist_kitchen(
        driver: &mut Driver,
        key: &DeviceKey,
        port: u16,
        at: Instant,
    ) -> Option<Output> {
        relist(driver, key, kitchen(port), at)
    }

    fn relist(
        driver: &mut Driver,
        key: &DeviceKey,
        record: crate::discovery::ServiceRecord,
        at: Instant,
    ) -> Option<Output> {
        let changes = driver.directory.apply(BrowseEvent::Resolved(record));
        driver.report_changes(changes);
        driver.run_timers(at);
        driver.next_output(key)
    }

    // A receiver that restarts on a new port after the short retries are
    // used up: discovery listing it again starts a session at once instead
    // of after the 30 s wait. The same records again change nothing.
    // covers: P142
    #[test]
    fn a_speaker_waiting_to_retry_starts_at_once_when_discovery_lists_it_again() {
        let now = Instant::now();
        let (mut driver, key) = kitchen_driver(now);
        let mut failed_at = now;
        let mut retry_at = now;
        for attempt in 1..=6 {
            if attempt > 1 {
                assert_eq!(
                    driver.next_output(&key),
                    Some(connect_kitchen(5000)),
                    "attempt {attempt}"
                );
            }
            failed_at = retry_at;
            driver.on_failed(&key, SessionError::new(ErrorKind::Unreachable), failed_at);
            let Phase::Waiting(at) = driver.speakers[&key].phase else {
                panic!("attempt {attempt} is not retried");
            };
            retry_at = at;
            if attempt < 6 {
                driver.run_timers(retry_at);
            }
        }
        assert_eq!(retry_at - failed_at, Duration::from_secs(30));

        let soon = failed_at + Duration::from_secs(1);
        assert_eq!(relist_kitchen(&mut driver, &key, 5000, soon), None);
        assert!(matches!(driver.speakers[&key].phase, Phase::Waiting(at) if at == retry_at));
        // Nor does another sender's session (flags bit 17) or a group the
        // receiver joined (P15, P19).
        for keys in [
            &["flags=0x20004"][..],
            &["flags=0x4", "gid=6F3D1B2A-0C4E-4A5B-9D8E-7F6A5B4C3D2E"][..],
        ] {
            assert_eq!(relist(&mut driver, &key, kitchen_airplay(keys), soon), None);
            assert!(matches!(driver.speakers[&key].phase, Phase::Waiting(at) if at == retry_at));
        }
        assert_eq!(
            relist_kitchen(&mut driver, &key, 5001, soon),
            Some(connect_kitchen(5001))
        );
    }

    // A receiver with one service that left the network with a goodbye and
    // is announced again before the 30 s wait is over: that is discovery
    // listing it again, not the same records once more.
    // covers: P142, P215
    #[test]
    fn a_speaker_that_left_and_came_back_while_waiting_to_retry_starts_at_once() {
        use crate::discovery::ServiceKind;
        let now = Instant::now();
        let (mut driver, key) = kitchen_driver(now);
        let leave = |driver: &mut Driver, kind: ServiceKind, instance: &str| {
            let changes = driver.directory.apply(BrowseEvent::Removed {
                kind,
                instance: instance.to_owned(),
            });
            driver.report_changes(changes);
        };
        leave(&mut driver, ServiceKind::AirPlay, "Kitchen");
        let mut failed_at = now;
        for _ in 0..5 {
            driver.on_failed(&key, SessionError::new(ErrorKind::Unreachable), failed_at);
            let Phase::Waiting(at) = driver.speakers[&key].phase else {
                panic!("not retried");
            };
            driver.run_timers(at);
            assert_eq!(driver.next_output(&key), Some(connect_kitchen(5000)));
            failed_at = at;
        }
        driver.on_failed(&key, SessionError::new(ErrorKind::Unreachable), failed_at);
        let long_wait = failed_at + Duration::from_secs(30);
        assert!(matches!(driver.speakers[&key].phase, Phase::Waiting(at) if at == long_wait));

        leave(&mut driver, ServiceKind::Raop, "0123456789AB@Kitchen");
        assert!(driver.directory.device(&key).is_none(), "it left");
        assert_eq!(driver.next_output(&key), None);

        let soon = failed_at + Duration::from_secs(5);
        assert_eq!(
            relist_kitchen(&mut driver, &key, 5000, soon),
            Some(connect_kitchen(5000)),
            "it is back"
        );
    }

    // A wait the receiver asked for holds even when discovery lists it on
    // new records.
    // covers: P142, P154
    #[test]
    fn a_wait_the_receiver_asked_for_holds_when_discovery_lists_it_again() {
        let now = Instant::now();
        let (mut driver, key) = kitchen_driver(now);
        let mut error = SessionError::new(ErrorKind::PairingFailed);
        error.retry_after = Some(Duration::from_secs(60));
        driver.on_failed(&key, error, now);
        let Phase::Waiting(retry_at) = driver.speakers[&key].phase else {
            panic!("not retried");
        };
        assert_eq!(retry_at - now, Duration::from_secs(60));

        let before = retry_at - Duration::from_secs(1);
        assert_eq!(relist_kitchen(&mut driver, &key, 5001, before), None);
        driver.run_timers(retry_at);
        assert_eq!(driver.next_output(&key), Some(connect_kitchen(5001)));
    }

    // Windows takes about 2 s to report a refused connect, the Mac and
    // Linux none.
    // covers: P268
    #[test]
    fn a_speaker_that_closed_in_setup_and_starts_again_is_tried_within_5_s_of_being_back() {
        let mut closed = SessionError::new(ErrorKind::Lost);
        closed.detail = Some("connection closed");
        let mut refused = SessionError::new(ErrorKind::Unreachable);
        refused.unreachable = Some(UnreachableCause::Refused);
        for refusal in [Duration::ZERO, Duration::from_secs(2)] {
            for away in [21, 30, 38].map(Duration::from_secs) {
                let now = Instant::now();
                let (mut driver, key) = kitchen_driver(now);
                let mut fail = |error: &SessionError, at: Instant| {
                    driver.on_failed(&key, error.clone(), at);
                    let Phase::Waiting(retry_at) = driver.speakers[&key].phase else {
                        panic!("not retried");
                    };
                    driver.run_timers(retry_at);
                    assert_eq!(driver.next_output(&key), Some(connect_kitchen(5000)));
                    retry_at
                };
                let second = fail(&closed, now);
                assert_eq!(second - now, Duration::from_secs(1));
                let back = second + away;
                let mut tried = fail(&closed, second);
                while tried < back {
                    tried = fail(&refused, tried + refusal);
                }
                assert!(
                    tried - back <= Duration::from_secs(5) + refusal,
                    "away {away:?}, refused after {refusal:?}: tried {:?} after it was back",
                    tried - back
                );
            }
        }
    }

    // A host that stops polling: what waits stays within the bound, and
    // once it polls again each speaker's last state still reaches it.
    // covers: P237
    #[test]
    fn a_host_that_does_not_poll_finds_at_most_the_bound_waiting_and_the_last_state() {
        use crate::discovery::DeviceId;

        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, emitted) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let driver = Driver::new(stream, receiver, inputs, events, latency);
        let key = DeviceKey::Id(DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, 1]));
        for n in 0..4 * MAX_SENDER_EVENTS {
            driver.emit_speaker(&key, SpeakerEvent::Trace(format!("line {n}")));
            let state = if n % 2 == 0 {
                SpeakerState::Connecting
            } else {
                SpeakerState::Playing
            };
            driver.emit_speaker(&key, SpeakerEvent::State(state));
        }
        driver.emit_speaker(&key, SpeakerEvent::State(SpeakerState::Failed));

        let waiting: Vec<SenderEvent> = emitted.try_iter().collect();
        assert!(
            waiting.len() <= MAX_SENDER_EVENTS,
            "{} waiting",
            waiting.len()
        );
        driver.emit(SenderEvent::RemoteLog("after the poll".to_owned()));
        let last_state = waiting
            .iter()
            .chain(&emitted.try_iter().collect::<Vec<_>>())
            .filter_map(|event| match event {
                SenderEvent::Speaker {
                    event: SpeakerEvent::State(state),
                    ..
                } => Some(*state),
                _ => None,
            })
            .next_back();
        assert_eq!(last_state, Some(SpeakerState::Failed));
    }

    // A receiver that keeps going and coming back while the host doesn't
    // poll leaves one held report, and a report held before a speaker's
    // state still arrives before it; reports of many receivers stop at the
    // ceiling.
    // covers: P237
    #[test]
    fn held_reports_stay_bounded_and_in_order_while_receivers_flap() {
        use crate::discovery::DeviceId;

        let now = Instant::now();
        let (stream, _writer) = Stream::new(StreamConfig::default(), SenderClock::new(now), now);
        let (inputs, receiver) = mpsc::channel();
        let (events, emitted) = mpsc::sync_channel(MAX_SENDER_EVENTS);
        let latency = Arc::new(AtomicU32::new(0));
        let mut driver = Driver::new(stream, receiver, inputs, events, latency);
        let changes = driver.directory.apply(BrowseEvent::Resolved(kitchen(5000)));
        driver.report_changes(changes);
        let info = emitted
            .try_iter()
            .find_map(|event| match event {
                SenderEvent::Receiver(ReceiverEvent::Appeared(info)) => Some(info),
                _ => None,
            })
            .expect("listed");
        let key = info.device.key.clone();
        for n in 0..MAX_SENDER_EVENTS {
            driver.emit(SenderEvent::RemoteLog(format!("line {n}")));
        }
        driver.emit(SenderEvent::Receiver(ReceiverEvent::Appeared(info.clone())));
        driver.emit_speaker(&key, SpeakerEvent::State(SpeakerState::Connecting));
        for _ in 0..4 * MAX_SENDER_EVENTS {
            driver.emit(SenderEvent::Receiver(ReceiverEvent::Gone(key.clone())));
            driver.emit(SenderEvent::Receiver(ReceiverEvent::Appeared(info.clone())));
            driver.emit_speaker(&key, SpeakerEvent::Warning(Warning::JackDisconnected));
        }
        driver.emit_speaker(&key, SpeakerEvent::State(SpeakerState::Playing));
        assert_eq!(driver.held_events.borrow().len(), 3);

        while emitted.try_recv().is_ok() {}
        driver.send_held_events();
        let delivered: Vec<SenderEvent> = emitted.try_iter().collect();
        let appeared = delivered
            .iter()
            .position(|event| matches!(event, SenderEvent::Receiver(ReceiverEvent::Appeared(_))));
        let playing = delivered.iter().position(|event| {
            matches!(
                event,
                SenderEvent::Speaker {
                    event: SpeakerEvent::State(SpeakerState::Playing),
                    ..
                }
            )
        });
        assert!(appeared.is_some() && appeared < playing, "{delivered:?}");

        for n in 0..8 * MAX_SENDER_EVENTS {
            let mut other = info.clone();
            other.device.key =
                DeviceKey::Id(DeviceId([0x02, 0x00, 0x5E, 0x01, (n >> 8) as u8, n as u8]));
            driver.emit(SenderEvent::Receiver(ReceiverEvent::Appeared(other)));
        }
        assert!(driver.held_events.borrow().len() <= MAX_HELD_EVENTS);
    }
}
