//! One Cast session end to end (sections 5 to 8): connect with retries,
//! launch, the stream server, `LOAD` until `PLAYING`, recovery, Resync,
//! volume, diagnostics and teardown. Driven on the host's thread through
//! [`CastSession::run_for`]; the stream server runs on its own threads.

use std::collections::VecDeque;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::audio::{AudioReader, Codec, StreamFormat};
use crate::channel::{Event, PlaybackEnd, new_volume_ask};
use crate::client::{
    CastClient, DeviceAuth, Fingerprint, FingerprintBook, FingerprintChange, QUIT_BUDGET,
};
use crate::device_keys::DeviceKeyBook;
use crate::discovery::DeviceId;
use crate::error::{Backoff, ConnectError, EndReason, LaunchError, ReconnectPacer};
use crate::group::{GroupMember, GroupRecords, MemberList, MultizoneMessage};
use crate::ids::RequestIds;
use crate::media::{
    IdleReason, LoadRequest, MediaError, MediaStatus, Metadata, PlayerState, VolumeError,
};
use crate::status::{AppSession, ControlType, DeviceVolume, LostVolume, answers_volume};
use crate::stream::{ServerEvent, StreamConfig, StreamError, StreamServer};

/// How long the device may take to fetch the stream after the `LOAD`
/// reply (C85).
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// The diagnostics interval while playing (C78).
pub const DIAGNOSTICS_INTERVAL: Duration = Duration::from_secs(1);
/// Drift since the `LOAD` above which a Resync is offered (C79).
pub const RESYNC_DRIFT: Duration = Duration::from_millis(250);
/// A `BUFFERING` this soon after a `LOAD`'s `PLAYING` is the device's
/// start-up, not a dry run, unless it lasts this long too (C51).
pub const START_UP_BUFFERING: Duration = Duration::from_secs(1);
/// The teardown budget when the user stops: two steps of 2 s and the
/// closes (C87).
pub const STOP_BUDGET: Duration = Duration::from_secs(5);
/// Session events kept for a host that doesn't poll.
pub const MAX_SESSION_EVENTS: usize = 64;
/// How soon after an unrequested `FINISHED` another one ends the session
/// instead of reloading it again (C86).
pub const FINISHED_WINDOW: Duration = Duration::from_secs(10 * 60);
const SLICE: Duration = Duration::from_millis(50);
/// How long a click holds for a start that is still connecting (C151).
pub const CLICK_HOLDS: Duration = Duration::from_secs(30);
/// How long an app that lists no media is asked again before its media
/// counts as ended: another sender may stand between its `LAUNCH` and its
/// `LOAD` (C81).
const EMPTY_MEDIA_WAIT: Duration = Duration::from_secs(3);
const EMPTY_MEDIA_POLL: Duration = Duration::from_millis(250);
/// How long a device that somebody took over has to say what it is used for
/// now: its next app may be listed only after ours left (C43).
const TAKEOVER_LOOK: Duration = Duration::from_secs(3);
/// How long a stop inside a `LOAD` waits to hear whose media the app has (C87).
const LAST_MEDIA_WAIT: Duration = Duration::from_millis(500);

/// When the sender asks the device for its position and reloads a device
/// that plays too far behind what it was sent (C143).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LagRule {
    /// How often a media `GET_STATUS` asks for the position.
    pub poll: Duration,
    /// The faster poll while the lag is over the baseline by more than
    /// `fast_margin` and a reload for lag may come.
    pub fast_poll: Duration,
    pub fast_margin: Duration,
    /// Play time after `PLAYING` before the baseline counts.
    pub settle: Duration,
    /// How far over the baseline the lag may rise; the second status in a
    /// row over it brings the reload.
    pub margin: Duration,
    /// The least time after a reload, for lag or the user's, before a
    /// reload for lag; it doubles after each reload for lag that did not
    /// hold through this long.
    pub spacing: Duration,
    /// Where the doubling spacing stops.
    pub max_spacing: Duration,
}

impl Default for LagRule {
    fn default() -> LagRule {
        LagRule {
            poll: Duration::from_secs(5),
            fast_poll: Duration::from_secs(2),
            fast_margin: Duration::from_millis(750),
            settle: Duration::from_secs(10),
            margin: Duration::from_millis(1500),
            spacing: Duration::from_secs(60),
            max_spacing: Duration::from_secs(30 * 60),
        }
    }
}

/// Takes a session event at once, or hands it back when it can't.
pub type EventSink = Box<dyn FnMut(SessionEvent) -> Result<(), SessionEvent> + Send>;

/// The time the session reads its `FINISHED` window against (C86); a test
/// may replace it.
pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// The newest level and mute the host asked for, each with its ask id, until
/// the session sends them: a `LOAD` or recovery sends them without waiting for
/// the commands behind them.
pub type AskedVolume = Arc<Mutex<Asked>>;

#[derive(Debug, Default)]
pub struct Asked {
    pub level: Option<(u64, f64)>,
    pub mute: Option<(u64, bool)>,
}

/// Why a session could not start or carry on.
#[derive(Debug)]
pub enum SessionError {
    Connect(ConnectError),
    Launch(LaunchError),
    Media(MediaError),
    Stream(StreamError),
    /// A fault in the sender itself, not the device or the network (C107).
    Internal,
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionError::Connect(error) => error.fmt(f),
            SessionError::Launch(error) => error.fmt(f),
            SessionError::Media(error) => error.fmt(f),
            SessionError::Stream(error) => error.fmt(f),
            SessionError::Internal => f.write_str("the Cast sender hit an internal error"),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<ConnectError> for SessionError {
    fn from(error: ConnectError) -> SessionError {
        SessionError::Connect(error)
    }
}

impl From<LaunchError> for SessionError {
    fn from(error: LaunchError) -> SessionError {
        SessionError::Launch(error)
    }
}

impl From<MediaError> for SessionError {
    fn from(error: MediaError) -> SessionError {
        SessionError::Media(error)
    }
}

impl From<StreamError> for SessionError {
    fn from(error: StreamError) -> SessionError {
        SessionError::Stream(error)
    }
}

/// How a session ended.
#[derive(Debug)]
pub enum SessionEnd {
    /// The sender's own teardown (C87).
    Stopped,
    /// Someone else stopped or replaced the app or the stream, and the device
    /// says nothing of another use (C43, C86).
    TakenOver,
    /// The user deselected the device while the sender retried (C80).
    Deselected,
    /// A failure the session could not recover from.
    Failed(SessionError),
}

/// The sender's view of a playing session, once per second (C78).
#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostics {
    /// Audio sent since the `LOAD`.
    pub sent: Duration,
    /// Audio waiting in the sender's queue (C64).
    pub queued: Duration,
    pub current_time: Option<f64>,
    pub player_state: Option<PlayerState>,
    /// Frames dropped since the `LOAD` (C64).
    pub frames_dropped: u64,
    /// `BUFFERING` after `PLAYING` since the `LOAD` (C51).
    pub rebuffers: u32,
    /// Dropped audio plus time spent rebuffering, since the `LOAD` (C79).
    pub drift: Duration,
    /// The drift is over [`RESYNC_DRIFT`]; the host may offer Resync. The
    /// sender never restarts on its own (C79).
    pub resync_offered: bool,
    /// Silent frames sent since the `LOAD` because the sender's input ran
    /// dry (C52, C78).
    pub underrun_frames: u64,
    /// Audio sent since the `LOAD`, or waiting in the queue, that the
    /// device has not played yet, by its latest position (C143).
    pub receiver_lag: Option<Duration>,
    pub idle_reason: Option<IdleReason>,
    /// How long ago the device's latest media status arrived.
    pub status_age: Option<Duration>,
    /// The least lag seen since the stream played, once it counts (C143).
    pub lag_baseline: Option<Duration>,
}

/// What the session reports to the host.
#[derive(Debug)]
pub enum SessionEvent {
    /// The device plays the stream (C49).
    Playing,
    Diagnostics(Diagnostics),
    /// The receiver ran dry (C51).
    Rebuffering,
    /// Someone paused the device itself; [`SessionEvent::Playing`] follows
    /// once its next `PLAYING` loaded the stream again (C113).
    Paused,
    /// The device played more than the margin over its baseline behind
    /// what it was sent, and the sender loads the stream again (C143).
    LagReload {
        lag: Duration,
        baseline: Duration,
        /// The least time since the previous reload for lag that allowed
        /// this one.
        spacing: Duration,
    },
    /// The device's volume as its latest status reports it; the host moves
    /// its control there and sends nothing back (C69, C70). The flag says
    /// it is the first status since a mute was sent, so a level it repeats
    /// leaves a level the host still awaits awaited.
    Volume(DeviceVolume, bool),
    /// A level asked for that no status will answer (C70, C104), as the
    /// channel reports it.
    VolumeUnanswered {
        level: f64,
        ask: u64,
    },
    /// A connect attempt failed; the next one follows after `retry_in`
    /// (C80).
    ConnectFailed {
        error: ConnectError,
        retry_in: Duration,
    },
    /// The channel failed and the sender reconnects (C81, C86), or it looks
    /// who took the device over (C43).
    Recovering(EndReason),
    /// The session carries on; `relaunched` when the app had to be
    /// launched and loaded again (C81).
    Recovered {
        relaunched: bool,
    },
    /// The device saw the stream end while the sender kept it open (C86),
    /// and the sender loaded it again.
    Reloaded,
    /// The device refused WAV before it played, and the sender loads FLAC
    /// once instead (C84).
    FormatFallback {
        from: Codec,
        to: Codec,
        reason: MediaError,
    },
    /// From the stream server, for the log.
    Stream(ServerEvent),
    /// A group's member list changed (C94); the host matches the members
    /// to the devices it found (C95).
    Members(Vec<GroupMember>),
    /// A multizone message type the session doesn't act on, once per type
    /// and session, for the log (C96).
    GroupMessage(String),
    /// The device's certificate differs from the one recorded at its last
    /// connect, for the log only; the connection goes on (C21).
    CertificateChanged {
        before: Fingerprint,
        after: Fingerprint,
    },
    /// A connect's challenge was judged and the session goes ahead: the
    /// debug line of C132, and whether the host shows the notice of C131.
    DeviceAuth {
        line: String,
        warn: bool,
    },
    /// Which apps the device says it runs and its two screen flags, when a
    /// session starts and at each change, for the log only (C37).
    DeviceState(String),
    Ended(SessionEnd),
}

/// What a session plays and where.
#[derive(Clone, Debug)]
pub struct SessionConfig {
    /// The device's addresses and port (C15, C16).
    pub addresses: Vec<SocketAddr>,
    /// The format to try first: WAV, or the one that last worked on this
    /// device (C84).
    pub format: StreamFormat,
    pub metadata: Metadata,
    /// PNG or JPEG artwork served before the first `LOAD`; its URL joins
    /// `metadata` (C53). Artwork the stream server refuses is left out.
    pub artwork: Option<Vec<u8>>,
    /// Set for a Cast group: every connect takes the addresses from its
    /// latest records instead of `addresses` (C90, C93), and the stream
    /// server answers its members too (C103).
    pub group: Option<GroupRecords>,
    /// A single device's latest addresses: every reconnect takes them
    /// instead of `addresses`, and the stream server answers them (C111).
    pub records: Option<GroupRecords>,
    /// Where every connect records the device's certificate fingerprint
    /// (C21) once the start succeeded; `None`, or a group, records nothing.
    pub fingerprints: Option<Fingerprints>,
    /// Where every connect judges the device's answer to the challenge
    /// (C129); `None` judges each as a device with no entry.
    pub auth: Option<DeviceAuth>,
}

/// The fingerprint book a session records its device in, kept by the host
/// across sessions (C21).
#[derive(Clone, Debug)]
pub struct Fingerprints {
    pub id: DeviceId,
    pub book: Arc<Mutex<FingerprintBook>>,
}

impl Fingerprints {
    /// Records the fingerprint `client` connected with; the event to log
    /// when it changed.
    fn record(&self, client: &CastClient) -> Option<SessionEvent> {
        let after = client.fingerprint()?;
        match FingerprintBook::record_in(&self.book, self.id, after) {
            FingerprintChange::Changed { before } => {
                Some(SessionEvent::CertificateChanged { before, after })
            }
            FingerprintChange::First | FingerprintChange::Same => None,
        }
    }
}

/// Whether a failed first `LOAD` in `codec` is retried in FLAC (C84):
/// `LOAD_FAILED`, or `IDLE` with `ERROR` before the first `PLAYING`, with
/// WAV.
pub fn falls_back_to_flac(codec: Codec, error: &MediaError) -> bool {
    codec == Codec::Wav
        && matches!(
            error,
            MediaError::LoadFailed { .. } | MediaError::Idle(IdleReason::Error)
        )
}

/// Connects, retrying while `selected` stays true: after 1 s, then doubling
/// up to 30 s (C80). `on_failure` hears each failure with the wait before
/// the next attempt. None once it is deselected.
pub fn connect_retrying(
    addresses: &[SocketAddr],
    selected: &AtomicBool,
    auth: Option<&DeviceAuth>,
    on_failure: impl FnMut(ConnectError, Duration),
) -> Result<CastClient, ConnectError> {
    connect_retrying_with(|| addresses.to_vec(), selected, auth, on_failure)
}

/// [`connect_retrying`] with the addresses read again before every
/// attempt, as a group's records may move while it retries (C90).
pub fn connect_retrying_with(
    mut addresses: impl FnMut() -> Vec<SocketAddr>,
    selected: &AtomicBool,
    auth: Option<&DeviceAuth>,
    mut on_failure: impl FnMut(ConnectError, Duration),
) -> Result<CastClient, ConnectError> {
    let mut backoff = Backoff::new();
    // A deselect ends the attempt as before: with no address to report.
    let deselected = || Err(ConnectError::NoAddress);
    loop {
        if !selected.load(Ordering::SeqCst) {
            return deselected();
        }
        let ids = RequestIds::random();
        match CastClient::connect_authed(&addresses(), ids, selected, None, auth) {
            Ok(client) => return Ok(client),
            Err(_) if !selected.load(Ordering::SeqCst) => return deselected(),
            // A refusal is not a connect failure (C130).
            Err(error @ ConnectError::Refused(_)) => return Err(error),
            Err(error) => {
                let wait = if error.own_network() {
                    backoff.own_network_wait()
                } else {
                    backoff.next_wait()
                };
                on_failure(error, wait);
                let until = Instant::now() + wait;
                while Instant::now() < until {
                    if !selected.load(Ordering::SeqCst) {
                        return deselected();
                    }
                    thread::sleep(SLICE.min(until.saturating_duration_since(Instant::now())));
                }
            }
        }
    }
}

/// One Cast session.
pub struct CastSession {
    client: CastClient,
    server: StreamServer,
    addresses: Vec<SocketAddr>,
    app: AppSession,
    load: LoadRequest,
    media_session_id: Option<i64>,
    selected: Arc<AtomicBool>,
    events: VecDeque<SessionEvent>,
    /// Takes the events of a recovery as they happen (C80, C81), which
    /// would otherwise wait in `events` until the recovery is over.
    recovery_sink: Option<EventSink>,
    recovering: bool,
    /// The next recovery loads again: a `LOAD` went out and its reply never
    /// came, so the device may play a media session whose id the sender never
    /// learned (C81), or what it plays comes from the old local address (C55).
    load_unanswered: bool,
    /// The level in force: the later of the last one the host sent, true
    /// while no status has answered it, and the last one reported (C81).
    in_force: Option<(f64, bool)>,
    /// The level the last channel left unanswered, until the session is back
    /// and has sent it again or given it up (C70).
    lost_volume: Option<LostVolume>,
    /// The mute or unmute the last channel left unanswered (C70).
    lost_mute: Option<bool>,
    /// What a device just launched on is held to, until it plays and a
    /// status answers it (C81, C105).
    relaunch_check: Option<RelaunchCheck>,
    /// The mute a device just launched on is held to until it plays (C81,
    /// C105): whether it has said it is muted since it was last sent one.
    held_mute: Option<bool>,
    ended: bool,
    /// The state the log got last (C37).
    device_state: String,
    last_volume: Option<DeviceVolume>,
    /// A mute was sent and no status has come since (C70).
    mute_asked: bool,
    last_media: Option<MediaStatus>,
    /// When `last_media` arrived.
    media_at: Instant,
    playing: bool,
    /// The device reported `PAUSED` since the stream last played (C113).
    paused: bool,
    load_sent_frames: u64,
    load_dropped_frames: u64,
    load_underrun_frames: u64,
    rebuffers: u32,
    stalled: Duration,
    stall_since: Option<Instant>,
    /// A start-up `BUFFERING`'s start, until `PLAYING` ends it or it lasts
    /// [`START_UP_BUFFERING`] and counts as a dry run from then (C51).
    start_up_stall: Option<Instant>,
    next_diagnostics: Instant,
    playing_since: Instant,
    next_position_poll: Instant,
    last_position_poll: Instant,
    /// Whether the latest status asks for the fast poll (C143).
    lag_fast_poll: bool,
    lag_baseline: Option<Duration>,
    /// The first position a status gave since `PLAYING`, and whether a
    /// later one moved half the settle time past it: a position that never
    /// moves says nothing of the lag (C143).
    first_position: Option<f64>,
    position_moved: bool,
    /// The first position that moved past `first_position`, and the frames
    /// sent by then: a stand-still after it stays out of the baseline.
    moving_since: Option<(f64, u64)>,
    /// Statuses in an unbroken run over the lag margin, and when the latest
    /// counted one came (C143).
    lag_over_count: u32,
    lag_over_at: Instant,
    last_lag_reload: Option<Instant>,
    /// Reloads for lag since the spacing was last `spacing` (C143).
    lag_doublings: u32,
    /// Whether the latest reload for lag still holds: every status within
    /// the first spacing after its `PLAYING` under the margin (C143).
    lag_reload_held: Option<bool>,
    /// When the recovery after an `IDLE` `ERROR` ended, on `clock`; another
    /// within [`ReconnectPacer::HEALTHY`] of play ends the session (C86).
    error_recovered: Option<Instant>,
    /// What plays was loaded before an outage, which may have ended the
    /// device's fetch: its `ERROR` is no refusal (C86).
    outlived_outage: bool,
    /// The first `PLAYING`, on `clock`.
    first_played: Option<Instant>,
    /// The session has had 60 s of healthy play: no `ERROR` ends it (C86).
    healthy_minute: bool,
    /// When the latest unrequested `FINISHED` arrived, on `clock` (C86).
    last_finished: Option<Instant>,
    finished_window: Duration,
    lag_rule: LagRule,
    clock: Clock,
    /// Set by the host once it quits: every teardown from then on keeps to
    /// [`QUIT_BUDGET`] (C88).
    quitting: Arc<AtomicBool>,
    group: Option<GroupRecords>,
    /// Where every reconnect goes: the group's records or a single
    /// device's (C90, C111).
    records: Option<GroupRecords>,
    members: MemberList,
    group_types_logged: LoggedTypes,
    fingerprints: Option<Fingerprints>,
    auth: Option<DeviceAuth>,
    pacer: ReconnectPacer,
    asked: AskedVolume,
    /// The newest ask a recovery or a `LOAD` took from `asked`.
    taken_ask: u64,
    /// The same for the mute.
    taken_mute: u64,
    /// Set by the host when the device announces itself (C81).
    announced: Arc<AtomicBool>,
    /// Set by the host while its policy is Quiet (C141).
    quiet: Arc<AtomicBool>,
}

/// The most multizone types logged in one session, and the longest a
/// logged type may be: a leader may send any number of made-up types.
const MAX_LOGGED_TYPES: usize = 16;
const MAX_TYPE_CHARS: usize = 64;

/// Multizone types already logged this session (C96).
#[derive(Debug, Default)]
struct LoggedTypes(Vec<String>);

impl LoggedTypes {
    /// The type as it is logged, the first time it is seen.
    fn first_sight(&mut self, kind: &str) -> Option<String> {
        let kind: String = kind.chars().take(MAX_TYPE_CHARS).collect();
        if self.0.len() >= MAX_LOGGED_TYPES || self.0.contains(&kind) {
            return None;
        }
        self.0.push(kind.clone());
        Some(kind)
    }
}

fn teardown_budget(quitting: &AtomicBool) -> Duration {
    if quitting.load(Ordering::SeqCst) {
        QUIT_BUDGET
    } else {
        STOP_BUDGET
    }
}

impl fmt::Debug for CastSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CastSession")
            .field("client", &self.client)
            .field("server", &self.server)
            .finish()
    }
}

impl CastSession {
    /// Connects (retrying while `selected` stays true, C80), launches or
    /// reuses the Default Media Receiver, opens the stream server on the
    /// channel's local address and loads the stream until it plays.
    pub fn start(
        config: SessionConfig,
        reader: AudioReader,
        selected: Arc<AtomicBool>,
        on_failure: impl FnMut(ConnectError, Duration),
    ) -> Result<CastSession, SessionError> {
        let quitting = Arc::new(AtomicBool::new(false));
        let asked = AskedVolume::default();
        let clicked = (true, Arc::default());
        CastSession::start_with(
            config, reader, selected, quitting, asked, clicked, on_failure,
        )
    }

    /// [`CastSession::start`] with the host's quit flag, once set teardowns
    /// keep to [`QUIT_BUDGET`], and with where it leaves each level it asks
    /// for: the device's first sound is at the newest one (C105). One nobody
    /// `clicked` looks at the device first (C150). While the host's `quiet`
    /// flag is set nothing plays: an outage then launches nothing (C80, C141).
    pub fn start_with(
        mut config: SessionConfig,
        reader: AudioReader,
        selected: Arc<AtomicBool>,
        quitting: Arc<AtomicBool>,
        asked: AskedVolume,
        (clicked, quiet): (bool, Arc<AtomicBool>),
        mut on_failure: impl FnMut(ConnectError, Duration),
    ) -> Result<CastSession, SessionError> {
        // The wall clock goes on through a sleep, `Instant` doesn't everywhere.
        let asked_at = SystemTime::now();
        let group = config.group.clone();
        let records = group.clone().or_else(|| config.records.clone());
        if let Some(auth) = &mut config.auth {
            auth.records.clone_from(&records);
        }
        let auth = config.auth.as_ref();
        let mut own_network = false;
        let on_failure = |error: ConnectError, wait| {
            own_network |= error.own_network();
            on_failure(error, wait);
        };
        let mut client = match &records {
            Some(records) => {
                connect_retrying_with(|| records.look_up(&selected), &selected, auth, on_failure)?
            }
            None => connect_retrying(&config.addresses, &selected, auth, on_failure)?,
        };
        let decision = client.take_auth();
        // A failed start drops its events, so it takes back the mark whose
        // warning (C131) would go with them, and the next start warns again.
        let mut unsent = UnsentWarning(
            auth.filter(|_| decision.as_ref().is_some_and(|decision| decision.warn))
                .map(|auth| (Arc::clone(&auth.book), auth.entry_key())),
        );
        if let Some(records) = &records {
            records.set_reached(client.address());
        }
        if group.is_some() {
            client.request_members();
        }
        client.set_selected(Arc::clone(&selected));
        // The LAUNCH may wake it at a level nobody chose (C105).
        let left_at = client
            .status()
            .filter(|status| status.volume.has_level)
            .map(|status| (status.volume.level, false));
        let clicked = clicked && asked_at.elapsed().is_ok_and(|ago| ago < CLICK_HOLDS);
        let launched = if own_network && !clicked && quiet.load(Ordering::SeqCst) {
            Err(LaunchError::Quiet)
        } else {
            launch(&mut client, clicked)
        };
        let app = match launched {
            Ok(app) => app,
            Err(error) => {
                client.stop(teardown_budget(&quitting));
                return Err(error.into());
            }
        };
        let allowed: Vec<IpAddr> = match &group {
            Some(_) => Vec::new(),
            None => vec![client.address().ip()],
        };
        let stream_config = StreamConfig {
            local_ip: client.local_address().ip(),
            allowed,
            format: config.format,
        };
        let server = match StreamServer::start(stream_config, reader) {
            Ok(server) => server,
            Err(error) => {
                client.stop(teardown_budget(&quitting));
                return Err(error.into());
            }
        };
        if let Some(group) = &group {
            server.follow_group(group.clone());
            server.set_group_limit(1);
        }
        let mut addresses = vec![client.address()];
        addresses.extend(config.addresses.iter().filter(|a| **a != client.address()));
        let mut metadata = config.metadata;
        if let Some(url) = config
            .artwork
            .and_then(|bytes| server.set_artwork(bytes).ok())
        {
            metadata.images = vec![url];
        }
        let load = LoadRequest {
            url: server.url(),
            content_type: config.format.content_type().to_owned(),
            metadata,
        };
        let mut session = CastSession {
            client,
            server,
            addresses,
            app,
            load,
            media_session_id: None,
            selected,
            events: VecDeque::new(),
            recovery_sink: None,
            recovering: false,
            load_unanswered: false,
            in_force: left_at,
            lost_volume: None,
            lost_mute: None,
            relaunch_check: Some(RelaunchCheck::Due),
            held_mute: None,
            ended: false,
            device_state: String::new(),
            last_volume: None,
            mute_asked: false,
            last_media: None,
            media_at: Instant::now(),
            playing: false,
            paused: false,
            load_sent_frames: 0,
            load_dropped_frames: 0,
            load_underrun_frames: 0,
            rebuffers: 0,
            stalled: Duration::ZERO,
            stall_since: None,
            start_up_stall: None,
            next_diagnostics: Instant::now(),
            playing_since: Instant::now(),
            next_position_poll: Instant::now(),
            last_position_poll: Instant::now(),
            lag_fast_poll: false,
            lag_baseline: None,
            first_position: None,
            position_moved: false,
            moving_since: None,
            lag_over_count: 0,
            lag_over_at: Instant::now(),
            last_lag_reload: None,
            lag_doublings: 0,
            lag_reload_held: None,
            error_recovered: None,
            outlived_outage: false,
            first_played: None,
            healthy_minute: false,
            last_finished: None,
            finished_window: FINISHED_WINDOW,
            lag_rule: LagRule::default(),
            clock: Arc::new(Instant::now),
            quitting,
            group,
            records,
            members: MemberList::new(),
            group_types_logged: LoggedTypes::default(),
            fingerprints: None,
            auth: config.auth,
            pacer: ReconnectPacer::default(),
            asked,
            taken_ask: 0,
            taken_mute: 0,
            announced: Arc::new(AtomicBool::new(false)),
            quiet,
        };
        if let Err(error) = session.load_with_fallback() {
            let error = if session.server.failed() {
                SessionError::Internal
            } else if matches!(error, MediaError::Ended(EndReason::TakenOver)) {
                let found = session.taken_by();
                found.map_or(error.into(), SessionError::from)
            } else {
                error.into()
            };
            session.teardown(teardown_budget(&session.quitting));
            return Err(error);
        }
        // Recorded only once the start succeeded, as a failed one drops its
        // events; a group's leader may hand over to another device (C97).
        session.fingerprints = config.fingerprints.filter(|_| session.group.is_none());
        if let Some(event) = session
            .fingerprints
            .as_ref()
            .and_then(|fingerprints| fingerprints.record(&session.client))
        {
            session.events.push_front(event);
        }
        if let Some(decision) = decision {
            session.events.push_front(SessionEvent::DeviceAuth {
                line: decision.line,
                warn: decision.warn,
            });
        }
        unsent.0 = None;
        Ok(session)
    }

    /// The format the device plays, after any fallback (C84).
    pub fn format(&self) -> StreamFormat {
        self.server.format()
    }

    /// The flag the host clears when the user deselects the device; retries
    /// stop with it (C80).
    pub fn selected(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.selected)
    }

    /// The stream URL sent as `contentId` (C55 to C57).
    pub fn stream_url(&self) -> &str {
        &self.load.url
    }

    pub fn media_session_id(&self) -> Option<i64> {
        self.media_session_id
    }

    pub fn app(&self) -> &AppSession {
        &self.app
    }

    pub fn is_ended(&self) -> bool {
        self.ended
    }

    pub fn poll_event(&mut self) -> Option<SessionEvent> {
        self.events.pop_front()
    }

    /// The device volume of the latest `RECEIVER_STATUS` (C69).
    pub fn volume(&self) -> Option<DeviceVolume> {
        self.client.status().map(|status| status.volume.clone())
    }

    /// Sets the device level (C65, C67, C70); the stream's samples are
    /// never scaled (C71).
    pub fn set_volume(&mut self, level: f64) -> Result<(), VolumeError> {
        self.ask_volume(new_volume_ask(), level)
    }

    /// [`CastSession::set_volume`] under the host's `ask`, which a report
    /// that no status will answer it carries (C70).
    pub fn ask_volume(&mut self, ask: u64, level: f64) -> Result<(), VolumeError> {
        // The LOAD or recovery that took this ask dealt with it.
        if ask <= self.taken_ask {
            if ask < self.taken_ask {
                self.report(SessionEvent::VolumeUnanswered { level, ask });
            }
            return Ok(());
        }
        let result = self.client.set_volume(ask, level);
        if !level.is_nan() {
            let asked = result.is_err() || self.client.volume_awaited();
            self.in_force = Some((level.clamp(0.0, 1.0), asked));
        }
        let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
        if asked.level.is_some_and(|(newest, _)| newest == ask) {
            // A write that failed ended the channel; the recovery takes the level.
            if result.is_err() && self.client.is_ended() && !self.ended {
                return Ok(());
            }
            asked.level = None;
        }
        drop(asked);
        if result.is_err() {
            self.report(SessionEvent::VolumeUnanswered { level, ask });
        }
        result
    }

    /// Replaces the C70 interval on the current channel only; a reconnect's
    /// channel keeps the default. For tests.
    #[doc(hidden)]
    pub fn set_volume_interval(&mut self, interval: Duration) {
        self.client.set_volume_interval(interval);
    }

    pub fn set_muted(&mut self, muted: bool) -> Result<(), VolumeError> {
        self.client.set_muted(muted)?;
        self.mute_asked = true;
        Ok(())
    }

    /// [`CastSession::set_muted`] under the host's `ask`, as for a level.
    pub fn ask_muted(&mut self, ask: u64, muted: bool) -> Result<(), VolumeError> {
        if ask <= self.taken_mute {
            return Ok(());
        }
        let result = self.set_muted(muted);
        let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
        if asked.mute.is_some_and(|(newest, _)| newest == ask) {
            if result.is_err() && self.client.is_ended() && !self.ended {
                return Ok(());
            }
            asked.mute = None;
        }
        result
    }

    /// [`CastSession::step_volume`] under the host's `ask`: a step pressed
    /// before the level a `LOAD` or recovery took must not move that level.
    pub fn ask_step(&mut self, ask: u64, up: bool) -> Result<(), VolumeError> {
        if ask < self.taken_ask {
            return Ok(());
        }
        self.step_volume(up).map(|_| ())
    }

    pub fn step_volume(&mut self, up: bool) -> Result<f64, VolumeError> {
        let level = self.client.step_volume(up)?;
        self.in_force = Some((level, self.client.volume_awaited()));
        Ok(level)
    }

    /// Keeps `metadata` for the next `LOAD` (a Resync); the playing stream
    /// is not reloaded for it (C54). Its artwork, if any, follows through
    /// [`CastSession::set_artwork`].
    pub fn set_metadata(&mut self, metadata: Metadata) {
        self.load.metadata = metadata;
    }

    /// Serves artwork for the metadata (C53) and puts its URL in the
    /// metadata of the next `LOAD`; returns the URL.
    pub fn set_artwork(&mut self, bytes: Vec<u8>) -> Result<String, StreamError> {
        let url = self.server.set_artwork(bytes)?;
        self.load.metadata.images = vec![url.clone()];
        Ok(url)
    }

    /// The sender's view of the session now (C78).
    pub fn diagnostics(&self) -> Diagnostics {
        let stats = self.server.stats();
        let rate = self.server.format().rate() as f64;
        let frames = |count: u64| Duration::from_secs_f64(count as f64 / rate);
        let frames_dropped = stats
            .frames_dropped
            .saturating_sub(self.load_dropped_frames);
        let stall = self.stalled
            + self
                .stall_since
                .map_or(Duration::ZERO, |since| since.elapsed());
        let drift = frames(frames_dropped) + stall;
        Diagnostics {
            sent: frames(stats.frames_sent.saturating_sub(self.load_sent_frames)),
            queued: frames(stats.frames_queued),
            current_time: self
                .last_media
                .as_ref()
                .and_then(|media| media.current_time),
            player_state: self
                .last_media
                .as_ref()
                .map(|media| media.player_state.clone()),
            frames_dropped,
            rebuffers: self.rebuffers,
            drift,
            resync_offered: drift > RESYNC_DRIFT,
            underrun_frames: stats
                .underrun_frames
                .saturating_sub(self.load_underrun_frames),
            receiver_lag: self.receiver_lag(),
            idle_reason: self
                .last_media
                .as_ref()
                .and_then(|media| media.idle_reason.clone()),
            status_age: self.last_media.as_ref().map(|_| self.media_at.elapsed()),
            lag_baseline: self.lag_baseline,
        }
    }

    /// Audio sent since the `LOAD`, and what waits in the queue for the
    /// device, less its latest position, moved on by the time since that
    /// status while it played (C143).
    fn receiver_lag(&self) -> Option<Duration> {
        let media = self.last_media.as_ref()?;
        let position = media
            .current_time
            .filter(|time| time.is_finite() && *time >= 0.0)?;
        let advanced = if media.player_state == PlayerState::Playing {
            self.media_at.elapsed().as_secs_f64()
        } else {
            0.0
        };
        let stats = self.server.stats();
        let taken = stats.frames_sent.saturating_sub(self.load_sent_frames) + stats.frames_queued;
        let sent = taken as f64 / self.server.format().rate() as f64;
        Duration::try_from_secs_f64(sent - position - advanced).ok()
    }

    /// Reloads a device that plays too far behind for long enough (C143).
    fn check_lag(&mut self) {
        let now = Instant::now();
        let rule = self.lag_rule;
        self.lag_fast_poll = false;
        // A BUFFERING position is where the device ran dry, not what it holds.
        let Some(media) = self.last_media.as_ref() else {
            return;
        };
        if media.player_state == PlayerState::Buffering {
            self.lag_over_count = 0;
        }
        if !self.playing || self.paused || media.player_state != PlayerState::Playing {
            return;
        }
        let mut stood_still = Duration::ZERO;
        if let Some(time) = media
            .current_time
            .filter(|time| time.is_finite() && *time >= 0.0)
        {
            // A poll below a stale PLAYING position starts the count again.
            let first = match self.first_position {
                Some(first) if first <= time => first,
                _ => *self.first_position.insert(time),
            };
            self.position_moved |= time >= first + rule.settle.as_secs_f64() / 2.0;
            if time > first {
                // Audio the sender dropped while the device read nothing is no stand-still.
                let stats = self.server.stats();
                let sent = stats.frames_sent + stats.frames_queued;
                let (from, sent_then) = *self.moving_since.get_or_insert((time, sent));
                let rate = self.server.format().rate() as f64;
                let behind = sent.saturating_sub(sent_then) as f64 / rate - (time - from);
                stood_still = Duration::try_from_secs_f64(behind).unwrap_or_default();
            }
        }
        if !self.position_moved || now < self.playing_since + rule.settle {
            return;
        }
        let Some(lag) = self.receiver_lag() else {
            return;
        };
        let baseline = self
            .lag_baseline
            .map_or(lag.saturating_sub(stood_still), |baseline| {
                baseline.min(lag)
            });
        self.lag_baseline = Some(baseline);
        let over = lag > baseline + rule.margin;
        if self.lag_reload_held == Some(true) {
            if now >= self.playing_since + rule.spacing {
                self.lag_reload_held = None;
                self.lag_doublings = 0;
            } else if over {
                self.lag_reload_held = Some(false);
                self.lag_doublings = self.lag_doublings.saturating_add(1);
            }
        }
        let spacing = rule
            .spacing
            .saturating_mul(2u32.saturating_pow(self.lag_doublings))
            .min(rule.max_spacing);
        let spaced = self
            .last_lag_reload
            .is_none_or(|at| now.duration_since(at) >= spacing);
        self.lag_fast_poll = spaced && lag > baseline + rule.fast_margin;
        if !over {
            self.lag_over_count = 0;
            return;
        }
        // An unrequested status right after a counted one is not a second look.
        if self.lag_over_count == 0 || now.duration_since(self.lag_over_at) >= rule.fast_poll / 2 {
            self.lag_over_count = self.lag_over_count.saturating_add(1);
            self.lag_over_at = now;
        }
        if self.lag_over_count < 2 || !spaced {
            return;
        }
        self.lag_reload_held = Some(true);
        self.last_lag_reload = Some(now);
        self.report(SessionEvent::LagReload {
            lag,
            baseline,
            spacing,
        });
        // Its own failures are recovered or end the session there.
        let _ = self.load_again();
    }

    /// The user's Resync (C79): a new `LOAD` on the same app, which brings
    /// the latency back to a fresh start at the cost of a short gap. It
    /// starts the wait before a reload for lag and ends its doubling
    /// (C143).
    pub fn resync(&mut self) -> Result<(), MediaError> {
        self.last_lag_reload = Some(Instant::now());
        self.lag_doublings = 0;
        self.lag_reload_held = None;
        self.load_again()
    }

    /// The new `LOAD` of a Resync, also after a pause on the device (C113)
    /// and for lag (C143). A failed one is recovered once with a reload
    /// (C81); if that fails too, the session ends with its reason (C83).
    /// Its own error is returned either way.
    fn load_again(&mut self) -> Result<(), MediaError> {
        if self.ended {
            return Err(MediaError::NotRunning);
        }
        let error = match self.load_until_playing() {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        if self.ended {
            return Err(error);
        }
        match &error {
            _ if !self.selected.load(Ordering::SeqCst) => self.end(SessionEnd::Deselected),
            MediaError::Ended(reason) => self.on_event(Event::Ended(reason.clone())),
            _ => self.recover(EndReason::Io("resync failed".to_owned()), true),
        }
        Err(error)
    }

    /// Sets the window of C86: an unrequested `FINISHED` sooner than this
    /// after the previous one ends the session. [`FINISHED_WINDOW`] by
    /// default.
    pub fn set_finished_window(&mut self, window: Duration) {
        self.finished_window = window;
    }

    /// Replaces [`LagRule::default`] (C143), so a test can scale it down.
    pub fn set_lag_rule(&mut self, rule: LagRule) {
        self.lag_rule = rule;
        self.next_position_poll = Instant::now() + rule.poll;
    }

    /// Replaces the clock the `FINISHED` window is read against (C86).
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }

    /// Sends the events of every later recovery to `sink` as they happen:
    /// `Recovering`, each connect failure while the device stays
    /// unreachable, and `Recovered`. An event the sink hands back stays
    /// queued ahead of the later ones, which keeps the order; the sink gets
    /// it again with the next event, or [`CastSession::poll_event`] does.
    /// `Ended` always waits for `poll_event`.
    pub fn set_recovery_sink(&mut self, sink: EventSink) {
        self.recovery_sink = Some(sink);
    }

    /// The flag the host sets when the device announces itself: a
    /// reconnect waiting for its turn goes at once (C81).
    pub fn set_announcements(&mut self, announced: Arc<AtomicBool>) {
        self.announced = announced;
    }

    /// Where the host leaves each level it asks for, next to its
    /// [`CastSession::ask_volume`], which waits while a recovery runs.
    pub fn set_asked_volume(&mut self, asked: AskedVolume) {
        self.asked = asked;
    }

    /// Drives the session for `duration`: the channel, recovery and the
    /// per-second diagnostics.
    pub fn run_for(&mut self, duration: Duration) {
        let until = Instant::now() + duration;
        while !self.ended {
            let now = Instant::now();
            if now >= until {
                break;
            }
            self.client.run_for((until - now).min(SLICE));
            while let Some(event) = self.client.poll_event() {
                self.on_event(event);
                if self.ended {
                    return;
                }
            }
            self.collect_server_events();
            if self.server.failed() {
                return self.end(SessionEnd::Failed(SessionError::Internal));
            }
            let due = if self.lag_fast_poll {
                self.next_position_poll
                    .min(self.last_position_poll + self.lag_rule.fast_poll)
            } else {
                self.next_position_poll
            };
            if self.playing && !self.paused && Instant::now() >= due {
                self.client.request_media_status();
                self.last_position_poll = Instant::now();
                self.next_position_poll = Instant::now() + self.lag_rule.poll;
            }
            if let Some(began) = self.start_up_stall
                && began.elapsed() >= START_UP_BUFFERING
            {
                self.start_up_stall = None;
                self.rebuffers += 1;
                self.stall_since = Some(began);
                self.report(SessionEvent::Rebuffering);
            }
            if self.playing && Instant::now() >= self.next_diagnostics {
                let diagnostics = self.diagnostics();
                self.report(SessionEvent::Diagnostics(diagnostics));
                self.next_diagnostics += DIAGNOSTICS_INTERVAL;
                if self.next_diagnostics < Instant::now() {
                    self.next_diagnostics = Instant::now() + DIAGNOSTICS_INTERVAL;
                }
            }
        }
    }

    /// The user stopped the stream (C87).
    pub fn stop(self) -> EndReason {
        let budget = teardown_budget(&self.quitting);
        self.finish(budget)
    }

    /// The host quits: the teardown of C87 within 3 s in total, then
    /// whatever is left is dropped (C88).
    pub fn quit(self) -> EndReason {
        self.finish(QUIT_BUDGET)
    }

    fn finish(mut self, budget: Duration) -> EndReason {
        self.teardown(budget)
    }

    fn teardown(&mut self, budget: Duration) -> EndReason {
        self.ended = true;
        let until = Instant::now() + budget;
        // Another sender's LOAD may have replaced ours without word of it yet.
        let mut replaced = false;
        if self.client.is_loading() {
            let asked_until = until.min(Instant::now() + LAST_MEDIA_WAIT);
            let media = self.client.media_sessions_until(Some(asked_until));
            replaced = self.holds_others(&media.unwrap_or_default());
        }
        // The word may come first, before the app lists the new media.
        if replaced || self.client.is_loaded_over() {
            self.client.disown_app();
        }
        let budget = until.saturating_duration_since(Instant::now());
        let reason = self.client.stop_in_place(budget);
        self.server.stop_in_place();
        reason
    }

    fn report(&mut self, event: SessionEvent) {
        queue_report(&mut self.events, event);
        if self.recovering {
            self.send_live();
        }
    }

    /// Hands the waiting events to the recovery sink in order, up to the
    /// first it refuses or an `Ended`, which the host takes by polling.
    fn send_live(&mut self) {
        let Some(sink) = self.recovery_sink.as_mut() else {
            return;
        };
        while let Some(event) = self.events.pop_front() {
            if matches!(event, SessionEvent::Ended(_)) {
                self.events.push_front(event);
                return;
            }
            if let Err(back) = sink(event) {
                self.events.push_front(back);
                return;
            }
        }
    }

    fn end(&mut self, end: SessionEnd) {
        if self.ended {
            return;
        }
        // A load after the pump's fault fails at the device, which would
        // read as the device refusing the stream.
        let end = match end {
            SessionEnd::Failed(_) if self.server.failed() => {
                SessionEnd::Failed(SessionError::Internal)
            }
            SessionEnd::TakenOver => match self.taken_by() {
                Some(found) => SessionEnd::Failed(found.into()),
                None if !self.selected.load(Ordering::SeqCst) => SessionEnd::Deselected,
                None => SessionEnd::TakenOver,
            },
            end => end,
        };
        self.teardown(teardown_budget(&self.quitting));
        self.report(SessionEvent::Ended(end));
    }

    /// What the device is used for since somebody took it over, once it says
    /// so within [`TAKEOVER_LOOK`] (C43).
    fn taken_by(&mut self) -> Option<LaunchError> {
        // After a stop on the device, the app it still lists is ours.
        let stopped = self
            .last_media
            .as_ref()
            .is_some_and(|media| media.idle_reason == Some(IdleReason::Cancelled));
        let ours = self
            .client
            .app()
            .filter(|_| stopped)
            .map(|app| app.session_id.clone());
        self.client.look_on();
        let until = Instant::now() + TAKEOVER_LOOK;
        let mut told = false;
        loop {
            let status = self.client.status();
            let found = status.and_then(|status| status.taken_by(ours.as_deref()));
            if found.is_some() || !self.selected.load(Ordering::SeqCst) || Instant::now() >= until {
                return found;
            }
            if self.client.is_ended() {
                // It can't say any more what somebody opened.
                return status
                    .filter(|status| !stopped && !status.in_standby())
                    .map(|status| LaunchError::InUse(status.screen()));
            }
            if !std::mem::replace(&mut told, true) {
                // The computer plays meanwhile (S162).
                self.report(SessionEvent::Recovering(EndReason::TakenOver));
                self.send_live();
            }
            self.client.run_for(SLICE);
        }
    }

    fn on_multizone(&mut self, message: MultizoneMessage) {
        if let MultizoneMessage::Other(kind) = &message {
            if let Some(kind) = self.group_types_logged.first_sight(kind) {
                self.report(SessionEvent::GroupMessage(kind));
            }
            return;
        }
        if self.members.apply(&message) {
            let members = self.members.members().unwrap_or_default().to_vec();
            self.server.set_group_limit(members.len() + 1);
            self.report(SessionEvent::Members(members));
        }
    }

    fn collect_server_events(&mut self) {
        while let Some(event) = self.server.poll_event() {
            self.report(SessionEvent::Stream(event));
        }
    }

    /// The first `LOAD`, and the one retry in FLAC that C84 allows.
    fn load_with_fallback(&mut self) -> Result<(), MediaError> {
        let error = match self.load_until_playing() {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        let from = self.server.format().codec();
        if !falls_back_to_flac(from, &error) {
            return Err(error);
        }
        self.load.url = self.server.set_codec(Codec::Flac);
        self.load.content_type = self.server.format().content_type().to_owned();
        self.report(SessionEvent::FormatFallback {
            from,
            to: Codec::Flac,
            reason: error,
        });
        self.load_until_playing()
    }

    /// Loads the stream and waits until it plays. When another sender's
    /// `LOAD` came during ours, the app is theirs: it is left alone, and ours
    /// ends as taken over (C43).
    fn load_until_playing(&mut self) -> Result<(), MediaError> {
        let Err(error) = self.load_and_wait() else {
            return Ok(());
        };
        if matches!(error, MediaError::Ended(_)) || !self.loaded_over(&error) {
            return Err(error);
        }
        self.client.disown_app();
        Err(MediaError::Ended(EndReason::TakenOver))
    }

    /// Whether another sender's `LOAD` ended ours, which failed with `error`.
    fn loaded_over(&mut self, error: &MediaError) -> bool {
        if error.is_loaded_over() {
            return true;
        }
        let media = self.client.media_sessions().unwrap_or_default();
        self.holds_others(&media)
    }

    /// Whether another sender's stream is among the app's `media`.
    fn holds_others(&self, media: &[MediaStatus]) -> bool {
        media
            .iter()
            .any(|media| !media.shows_nothing() && !self.is_own(media, self.media_session_id))
    }

    /// Whether a media session the app lists is the sender's; `known` is the
    /// id it has when the app names no content (C81).
    fn is_own(&self, media: &MediaStatus, known: Option<i64>) -> bool {
        match &media.content_id {
            Some(content) => content.contains(self.server.token()),
            None => media.media_session_id.is_some() && media.media_session_id == known,
        }
    }

    /// Sends `LOAD` and waits for `PLAYING` (C49), for the device's fetch
    /// (C85) and for failures (C83); resets the drift counters (C79).
    fn load_and_wait(&mut self) -> Result<(), MediaError> {
        self.playing = false;
        // Before the LOAD, so a device just launched on never plays at another
        // level (C81, C105).
        self.settle_volume();
        let fetches = self.server.stats().fetches;
        self.load_unanswered = true;
        self.client.send_load(&self.load)?;
        let mut replied: Option<Instant> = None;
        loop {
            self.client.run_for(SLICE);
            while let Some(event) = self.client.poll_event() {
                match event {
                    Event::Loaded { media_session_id } => {
                        self.load_unanswered = false;
                        self.media_session_id = Some(media_session_id);
                        replied = Some(Instant::now());
                    }
                    Event::Playing { media_session_id } => {
                        self.media_session_id = Some(media_session_id);
                        self.started_playing();
                        return Ok(());
                    }
                    Event::LoadFailed(error) => return Err(error),
                    Event::Ended(reason) => return Err(MediaError::Ended(reason)),
                    other => self.on_event(other),
                }
            }
            self.collect_server_events();
            if let Some(reason) = self.client.end_reason() {
                return Err(MediaError::Ended(reason));
            }
            // What the user sets meanwhile is due before the first sound too.
            self.settle_volume();
            if self.server.stats().fetches == fetches
                && replied.is_some_and(|at| at.elapsed() >= FETCH_TIMEOUT)
            {
                return Err(MediaError::NoFetch);
            }
            if !self.selected.load(Ordering::SeqCst) {
                return Err(MediaError::Ended(EndReason::Stopped));
            }
        }
    }

    fn started_playing(&mut self) {
        let stats = self.server.stats();
        self.playing = true;
        self.paused = false;
        self.first_played.get_or_insert((self.clock)());
        self.load_sent_frames = stats.frames_sent;
        self.load_dropped_frames = stats.frames_dropped;
        self.load_underrun_frames = stats.underrun_frames;
        self.rebuffers = 0;
        self.stalled = Duration::ZERO;
        self.stall_since = None;
        self.start_up_stall = None;
        self.next_diagnostics = Instant::now() + DIAGNOSTICS_INTERVAL;
        self.playing_since = Instant::now();
        self.next_position_poll = self.playing_since + self.lag_rule.poll;
        self.lag_fast_poll = false;
        self.lag_baseline = None;
        // The PLAYING status's own position, so the first poll inside a
        // stand-still already shows the position moved (C143).
        self.first_position = self
            .last_media
            .as_ref()
            .and_then(|media| media.current_time)
            .filter(|time| time.is_finite() && *time >= 0.0);
        self.position_moved = false;
        self.moving_since = None;
        self.lag_over_count = 0;
        self.outlived_outage = false;
        if !self.client.volume_awaited() {
            self.relaunch_check = None;
        }
        self.report(SessionEvent::Playing);
    }

    /// Sends the level in force when the device lacks it: after a launch the
    /// cap (C81, C105), else the lost level the device never got (C70). A
    /// lost level not sent is given up. The mute follows, so an unmute never
    /// sounds at another level.
    fn settle_volume(&mut self) {
        if self.client.is_ended() {
            return;
        }
        self.take_asked();
        let relaunched = self.relaunch_check == Some(RelaunchCheck::Due);
        let settles_level = relaunched || self.lost_volume.is_some();
        if !(settles_level || self.lost_mute.is_some()) {
            return;
        }
        let status = self.client.status();
        let volume = status
            .map(|status| status.volume.clone())
            .unwrap_or_default();
        let lost = self.lost_volume.take();
        let level = if relaunched {
            self.in_force
                .filter(|&(cap, asked)| {
                    !answers_volume(cap, &volume) && (asked || volume.level > cap)
                })
                .map(|(cap, _)| cap)
        } else {
            lost.as_ref()
                .filter(|lost| self.client.volume_awaited() || lost.never_arrived(&volume))
                .map(|lost| lost.level)
        };
        let ask = lost
            .as_ref()
            .filter(|lost| Some(lost.level) == level)
            .map(|lost| lost.ask);
        let sent = level.is_some_and(|level| {
            let ask = ask.unwrap_or_else(new_volume_ask);
            self.client.set_volume(ask, level).is_ok()
        });
        if let Some(lost) = lost {
            let last = (!sent || ask.is_none()).then_some((lost.ask, lost.level));
            for (ask, level) in lost.earlier.into_iter().chain(last) {
                self.client.give_up_volume(ask, level);
            }
        }
        let was_muted = self.last_volume.as_ref().is_some_and(|last| last.muted);
        let kept = (relaunched && (was_muted || self.held_mute.is_some())).then_some(true);
        if let Some(muted) = self.lost_mute.take().or(kept) {
            self.held_mute = muted.then_some(volume.muted);
            if (muted != volume.muted || self.client.mute_awaited())
                && self.client.set_muted(muted).is_err()
            {
                // A fixed volume keeps the device's own mute (C68), and the
                // command still behind this ask tells the host so.
                self.held_mute = None;
                self.taken_mute = 0;
            }
        }
        if settles_level && self.relaunch_check.is_some() {
            self.relaunch_check = self.in_force.map(|(cap, _)| {
                let over = if sent { volume.level } else { cap };
                RelaunchCheck::Settled { cap, over }
            });
        }
    }

    fn on_event(&mut self, event: Event) {
        if let Event::Status(status) = &event {
            let state = status.screen();
            if state != self.device_state {
                self.device_state.clone_from(&state);
                self.report(SessionEvent::DeviceState(state));
            }
        }
        match event {
            Event::Status(status) => {
                if status.volume.muted {
                    self.held_mute = self.held_mute.map(|_| true);
                }
                if status.volume.has_level
                    && let Some(check) = self.relaunch_check
                {
                    if let RelaunchCheck::Settled { cap, .. } = check
                        && answers_volume(cap, &status.volume)
                    {
                        // The device took the cap, whatever it has said since.
                        self.relaunch_check = Some(RelaunchCheck::Settled { cap, over: cap });
                    }
                    // Until its level is settled, a status says what the device
                    // came back with (C81).
                    let latest = self.client.status();
                    if check == RelaunchCheck::Due
                        || self.client.volume_awaited()
                        || latest.is_none_or(|latest| latest.volume != status.volume)
                    {
                        return;
                    }
                    self.relaunch_check = None;
                    if let RelaunchCheck::Settled { cap, over } = check
                        && !self.playing
                    {
                        // A fixed volume takes no level (C68).
                        let louder = status.volume.control_type != ControlType::Fixed
                            && status.volume.level > cap
                            && !answers_volume(cap, &status.volume);
                        if louder && status.volume.level > over {
                            // Nobody turned it up: nothing has played yet.
                            self.in_force = Some((cap, false));
                            self.relaunch_check = Some(RelaunchCheck::Due);
                            return self.settle_volume();
                        }
                        let over = if louder { status.volume.level } else { cap };
                        self.relaunch_check = Some(RelaunchCheck::Settled { cap, over });
                    }
                }
                if status.volume.has_level
                    && !status.volume.muted
                    && let Some(taken) = self.held_mute
                {
                    if self.relaunch_check.is_some() && !self.playing {
                        if self.client.mute_awaited() {
                            return;
                        }
                        // Nobody unmuted it: nothing has played yet. One that never
                        // took the mute is not asked for ever.
                        if taken {
                            self.held_mute = Some(false);
                            let _ = self.client.set_muted(true);
                            return;
                        }
                    }
                    self.held_mute = None;
                }
                // Louder than the cap still on its way to it: nobody's choice.
                let settling = match self.relaunch_check {
                    Some(RelaunchCheck::Settled { cap, over }) => over > cap,
                    _ => false,
                };
                if status.volume.has_level && !settling && !self.client.volume_awaited() {
                    self.in_force = Some((status.volume.level, false));
                }
                // The host shows a mute at once, so the device's next status wins even
                // when it changed nothing, as when the device ignored the mute (C70).
                let changed = self.last_volume.as_ref() != Some(&status.volume);
                if status.volume.has_level && (changed || self.mute_asked) {
                    let answers_mute = std::mem::take(&mut self.mute_asked);
                    self.last_volume = Some(status.volume.clone());
                    self.report(SessionEvent::Volume(status.volume, answers_mute));
                }
            }
            Event::VolumeUnanswered { level, ask } => {
                self.report(SessionEvent::VolumeUnanswered { level, ask });
            }
            Event::MediaStatus(status) => {
                let state = status.player_state.clone();
                self.last_media = Some(status);
                self.media_at = Instant::now();
                self.check_lag();
                match state {
                    PlayerState::Paused if self.playing && !self.paused => {
                        self.paused = true;
                        self.report(SessionEvent::Paused);
                    }
                    // Its own failures are recovered or end the session there.
                    PlayerState::Playing if self.playing && self.paused => {
                        let _ = self.load_again();
                    }
                    _ => {}
                }
            }
            Event::Multizone(message) => self.on_multizone(message),
            Event::Rebuffering if self.playing_since.elapsed() < START_UP_BUFFERING => {
                self.start_up_stall = Some(Instant::now());
            }
            Event::Rebuffering => {
                self.rebuffers += 1;
                self.stall_since = Some(Instant::now());
                self.report(SessionEvent::Rebuffering);
            }
            Event::Resumed => {
                self.start_up_stall = None;
                if let Some(since) = self.stall_since.take() {
                    self.stalled += since.elapsed();
                }
            }
            Event::PlaybackEnded(PlaybackEnd::Replaced) => self.end(SessionEnd::TakenOver),
            Event::PlaybackEnded(PlaybackEnd::Error(_)) if self.outlived_outage => {
                self.recover(EndReason::Io("playback error".to_owned()), true);
            }
            Event::PlaybackEnded(PlaybackEnd::Error(reason)) => {
                let now = (self.clock)();
                let healthy =
                    |at: Instant| now.saturating_duration_since(at) >= ReconnectPacer::HEALTHY;
                self.healthy_minute |= self
                    .error_recovered
                    .or(self.first_played)
                    .is_some_and(healthy);
                if !self.healthy_minute && self.error_recovered.is_some_and(|at| !healthy(at)) {
                    let reason = reason.unwrap_or(IdleReason::Error);
                    self.end(SessionEnd::Failed(MediaError::Idle(reason).into()));
                } else {
                    // An ERROR during the recovery still ends the session.
                    self.error_recovered = Some(now);
                    self.recover(EndReason::Io("playback error".to_owned()), true);
                    self.error_recovered = Some((self.clock)());
                }
            }
            Event::PlaybackEnded(PlaybackEnd::Finished) => {
                let now = (self.clock)();
                let too_soon = self.last_finished.is_some_and(|previous| {
                    now.saturating_duration_since(previous) < self.finished_window
                });
                if too_soon {
                    self.end(SessionEnd::Failed(
                        MediaError::Idle(IdleReason::Finished).into(),
                    ));
                } else {
                    self.last_finished = Some(now);
                    self.reload();
                }
            }
            Event::Ended(reason) => match reason {
                EndReason::TakenOver => self.end(SessionEnd::TakenOver),
                EndReason::Stopped => self.end(SessionEnd::Stopped),
                EndReason::AppClosed => self.end(SessionEnd::Failed(SessionError::Launch(
                    LaunchError::Ended(EndReason::AppClosed),
                ))),
                other => self.recover(other, false),
            },
            _ => {}
        }
    }

    /// One more `LOAD` on the running app; if it fails, the session ends
    /// with its reason, and a channel that ends meanwhile counts as on a
    /// live channel.
    fn reload(&mut self) {
        match self.load_until_playing() {
            Ok(()) => self.report(SessionEvent::Reloaded),
            Err(_) if !self.selected.load(Ordering::SeqCst) => self.end(SessionEnd::Deselected),
            Err(MediaError::Ended(reason)) => self.on_event(Event::Ended(reason)),
            Err(error) => self.end(SessionEnd::Failed(error.into())),
        }
    }

    /// C81: one reconnect at once; the running app is picked back up, or
    /// launched and loaded again. Reconnects are spaced by the pacer while
    /// the device stays selected. `reload` loads the stream again even when
    /// the app still runs, after a playback error (C86).
    fn recover(&mut self, reason: EndReason, reload: bool) {
        // A recovery inside another's load must not end the outer one's
        // live events.
        let was = std::mem::replace(&mut self.recovering, true);
        self.recover_now(reason, reload);
        self.recovering = was;
    }

    fn recover_now(&mut self, mut reason: EndReason, reload: bool) {
        let mut launch_unanswered = false;
        loop {
            if self.ended {
                return;
            }
            if let Some(lost) = self.client.take_lost_volume() {
                self.lost_volume = Some(lost);
            }
            if let Some(muted) = self.client.take_unanswered_mute() {
                self.lost_mute = Some(muted);
            }
            self.relaunch_check = self.relaunch_check.map(|_| RelaunchCheck::Due);
            self.report(SessionEvent::Recovering(reason.clone()));
            self.playing = false;
            // One connection per device at a time.
            self.client.disconnect();
            while self.client.poll_event().is_some() {}
            self.client = match self.reconnect() {
                Ok(mut client) => {
                    client.set_selected(Arc::clone(&self.selected));
                    if self.group.is_some() {
                        client.request_members();
                    }
                    if let Some(decision) = client.take_auth() {
                        self.report(SessionEvent::DeviceAuth {
                            line: decision.line,
                            warn: decision.warn,
                        });
                    }
                    client
                }
                Err(end) => return self.end(end),
            };
            if let Some(event) = self
                .fingerprints
                .as_ref()
                .and_then(|fingerprints| fingerprints.record(&self.client))
            {
                self.report(event);
            }
            if let Some(records) = &self.records {
                records.set_reached(self.client.address());
            }
            if self.group.is_none() {
                self.server.admit_only(self.client.address().ip());
            }
            // The stream URL names the local address of the channel (C55); one
            // on the old address may be out of reach, so the stream loads again.
            let local_ip = self.client.local_address().ip();
            if local_ip != self.server.address().ip() {
                // Due until a LOAD goes through, however often the channel drops first.
                self.load_unanswered = true;
                if let Err(error) = self.server.rebind(local_ip) {
                    return self.end(SessionEnd::Failed(error.into()));
                }
                self.load.url = self.server.url();
                if !self.load.metadata.images.is_empty()
                    && let Some(url) = self.server.artwork_url()
                {
                    self.load.metadata.images = vec![url];
                }
            }
            let reload = reload || self.load_unanswered;
            // The Default Media Receiver running after our own LAUNCH went
            // unanswered is the app that LAUNCH started (C81).
            let own_launch = launch_unanswered
                && self.client.status().is_some_and(|status| {
                    status
                        .default_media_receiver()
                        .and_then(|app| app.session())
                        .is_some()
                });
            let result = if self.client.resume(&self.app) {
                // A relaunched app that has not played yet is held to its level
                // until it does, which only a LOAD waits for (C81).
                let held = self.relaunch_check.is_some();
                let plays = |media: &MediaStatus| media.player_state == PlayerState::Playing;
                match self.own_media(self.media_session_id) {
                    Ok(media)
                        if reload || media.is_empty() || (held && !media.iter().any(plays)) =>
                    {
                        self.load_until_playing()
                            .map(|()| false)
                            .map_err(SessionError::from)
                    }
                    Ok(media) => {
                        let rebuffering =
                            self.stall_since.is_some() || self.start_up_stall.is_some();
                        if let Some(id) = self.media_session_id {
                            self.client.carry_on(id, &self.load.url, rebuffering, media);
                        }
                        self.outlived_outage = true;
                        self.settle_volume();
                        self.playing = true;
                        self.next_diagnostics = Instant::now() + DIAGNOSTICS_INTERVAL;
                        Ok(false)
                    }
                    Err(error) => {
                        self.client.disown_app();
                        Err(error)
                    }
                }
            } else if !own_launch && self.client.status().is_some_and(|status| !status.is_idle()) {
                return self.end(SessionEnd::TakenOver);
            } else if self.quiet.load(Ordering::SeqCst) {
                let quiet = SessionError::Launch(LaunchError::Quiet);
                return self.end(SessionEnd::Failed(quiet));
            } else {
                launch_unanswered = true;
                self.take_asked();
                self.relaunch_check = self.in_force.map(|_| RelaunchCheck::Due);
                match self.launch_or_adopt(own_launch) {
                    Ok(app) => {
                        launch_unanswered = false;
                        self.app = app;
                        self.media_session_id = None;
                        self.load_until_playing()
                            .map(|()| true)
                            .map_err(SessionError::from)
                    }
                    Err(error) => Err(error),
                }
            };
            match result {
                Ok(relaunched) => {
                    self.settle_volume();
                    self.pacer.connected(Instant::now());
                    self.report(SessionEvent::Recovered { relaunched });
                    // A reload cleared it; without one the device may still be paused.
                    if self.paused {
                        self.report(SessionEvent::Paused);
                    }
                    return;
                }
                Err(_) if !self.selected.load(Ordering::SeqCst) => {
                    return self.end(SessionEnd::Deselected);
                }
                Err(
                    SessionError::Media(MediaError::Ended(EndReason::TakenOver))
                    | SessionError::Launch(LaunchError::Ended(EndReason::TakenOver)),
                ) => return self.end(SessionEnd::TakenOver),
                // The channel died again during the launch or load: the sender never gives up on its own (C81).
                Err(
                    SessionError::Media(MediaError::Ended(next))
                    | SessionError::Launch(LaunchError::Ended(next)),
                ) if !matches!(next, EndReason::AppClosed | EndReason::Stopped) => reason = next,
                // A receiver that just restarted may leave a launch or load unanswered (C81).
                Err(
                    SessionError::Launch(LaunchError::Timeout)
                    | SessionError::Media(MediaError::Timeout),
                ) => {}
                Err(error) => return self.end(SessionEnd::Failed(error)),
            }
        }
    }
}

impl CastSession {
    /// Puts a level or a mute the host asked for during a load or a recovery
    /// in place of the lost one (C70, C81, C105).
    fn take_asked(&mut self) {
        let asked = std::mem::take(&mut *self.asked.lock().unwrap_or_else(PoisonError::into_inner));
        if let Some((ask, muted)) = asked.mute {
            self.taken_mute = ask;
            self.lost_mute = Some(muted);
            // As the host shows it from the click on (C70).
            self.mute_asked = true;
            if let Some(last) = &mut self.last_volume {
                last.muted = muted;
            }
        }
        let Some((ask, level)) = asked.level else {
            return;
        };
        self.taken_ask = ask;
        let level = level.clamp(0.0, 1.0);
        if !level.is_nan() {
            self.in_force = Some((level, true));
        }
        let taken = LostVolume {
            ask,
            level,
            earlier: Vec::new(),
            before: None,
            overtaken: false,
        };
        if let Some(lost) = self.lost_volume.replace(taken) {
            for (ask, level) in lost.earlier.into_iter().chain([(lost.ask, lost.level)]) {
                self.report(SessionEvent::VolumeUnanswered { level, ask });
            }
        }
    }

    /// The app a relaunch loads on. One that `adopt` takes over from our
    /// cut-off `LAUNCH` may be another sender's until its media is known, so
    /// a failure before that leaves it alone and unrecorded (C43, C81).
    fn launch_or_adopt(&mut self, adopt: bool) -> Result<AppSession, SessionError> {
        // Nobody asked for a new one; the one to adopt is out already (C150).
        let launched = launch(&mut self.client, adopt).map_err(SessionError::from);
        if !adopt {
            return launched;
        }
        let adopted = launched.and_then(|app| self.own_media(None).map(|_| app));
        if adopted.is_err() {
            self.client.disown_app();
        }
        adopted
    }

    /// The media of an app picked up after an outage, once that shows the app
    /// is the sender's (C81). `known` is the media session it had there.
    fn own_media(&mut self, known: Option<i64>) -> Result<Vec<MediaStatus>, SessionError> {
        let until = Instant::now() + EMPTY_MEDIA_WAIT;
        loop {
            let media = self.client.media_sessions()?;
            if !media.iter().all(|media| self.is_own(media, known)) {
                return Err(MediaError::Ended(EndReason::TakenOver).into());
            }
            if !media.is_empty() || Instant::now() >= until {
                return Ok(media);
            }
            self.client.run_for(EMPTY_MEDIA_POLL);
        }
    }

    /// Connects again, spaced by [`ReconnectPacer`] while the device stays
    /// selected (C81). The device is resolved afresh before every attempt: a
    /// group's leader may have handed over (C90, C97), a single device may
    /// have moved (C111).
    fn reconnect(&mut self) -> Result<CastClient, SessionEnd> {
        if self.announced.swap(false, Ordering::SeqCst) {
            self.pacer.announced();
        }
        let mut wait = self.pacer.next_wait(Instant::now());
        loop {
            if !self.pause(wait) {
                return Err(SessionEnd::Deselected);
            }
            let addresses = match &self.records {
                Some(records) => records.look_up(&self.selected),
                None => self.addresses.clone(),
            };
            let known = self.last_volume.as_ref();
            let ids = RequestIds::random();
            let auth = self.auth.as_ref();
            match CastClient::connect_authed(&addresses, ids, &self.selected, known, auth) {
                Ok(client) => return Ok(client),
                Err(_) if !self.selected.load(Ordering::SeqCst) => {
                    return Err(SessionEnd::Deselected);
                }
                // A refusal ends the session (C130).
                Err(error @ ConnectError::Refused(_)) => {
                    return Err(SessionEnd::Failed(error.into()));
                }
                Err(error) => {
                    wait = if error.own_network() {
                        self.pacer.own_network_wait()
                    } else {
                        self.pacer.next_wait(Instant::now())
                    };
                    self.report(SessionEvent::ConnectFailed {
                        error,
                        retry_in: wait,
                    });
                }
            }
        }
    }

    /// Waits `wait`, or less when the device announces itself; false once
    /// it is deselected.
    fn pause(&mut self, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        while Instant::now() < until && self.selected.load(Ordering::SeqCst) {
            if self.announced.swap(false, Ordering::SeqCst) {
                self.pacer.announced();
                // This attempt is the one at once.
                self.pacer.next_wait(Instant::now());
                break;
            }
            thread::sleep(SLICE.min(until.saturating_duration_since(Instant::now())));
        }
        self.selected.load(Ordering::SeqCst)
    }
}

/// Launches or reuses the app; for a start nobody `clicked` only on a device
/// nobody uses, and any other one is left as it is (C150).
fn launch(client: &mut CastClient, clicked: bool) -> Result<AppSession, LaunchError> {
    if clicked {
        return client.launch();
    }
    let (app, reused) = client.launch_unclicked()?;
    if !reused {
        return Ok(app);
    }
    let until = Instant::now() + EMPTY_MEDIA_WAIT;
    let plays = loop {
        match client.media_sessions() {
            Ok(media) if media.is_empty() && Instant::now() < until => {
                client.run_for(EMPTY_MEDIA_POLL);
            }
            Ok(media) => break Ok(!media.iter().all(MediaStatus::shows_nothing)),
            Err(MediaError::Ended(reason)) if reason != EndReason::TakenOver => {
                break Err(LaunchError::Ended(reason));
            }
            // It doesn't say, or made room for another app.
            Err(_) => break Ok(true),
        }
    };
    let status = client.status();
    let left_alone = plays.map(|plays| status.and_then(|status| status.left_alone(Some(plays))));
    match left_alone.unwrap_or_else(Some) {
        Some(error) => {
            client.disown_app();
            Err(error)
        }
        None => Ok(app),
    }
}

/// Where holding a device just launched on to the level in force stands
/// (C81, C105).
#[derive(Clone, Copy, Debug, PartialEq)]
enum RelaunchCheck {
    /// What this channel's device came back with is still to be checked.
    Due,
    /// It was, and the level or the mute sent where it differed. A level
    /// above `over` gets `cap` sent again: above the device's own while the
    /// cap is on its way, so one that keeps its own is not asked for ever.
    Settled { cap: f64, over: f64 },
}

fn queue_report(events: &mut VecDeque<SessionEvent>, mut event: SessionEvent) {
    // A level is reported once (C70): a newer one replaces it, keeping its mute
    // answer, and a full queue never drops it.
    if let SessionEvent::Volume(_, answers_mute) = &mut event {
        events.retain(|queued| match queued {
            SessionEvent::Volume(_, earlier) => {
                *answers_mute |= earlier;
                false
            }
            _ => true,
        });
    }
    make_room(events);
    events.push_back(event);
}

/// Frees a place in a full event queue: the oldest routine event goes
/// first, then the oldest connect failure, which a long outage repeats.
fn make_room(events: &mut VecDeque<SessionEvent>) {
    if events.len() < MAX_SESSION_EVENTS {
        return;
    }
    let routine = events.iter().position(|event| {
        matches!(
            event,
            SessionEvent::Diagnostics(_)
                | SessionEvent::Stream(_)
                | SessionEvent::DeviceState(_)
                | SessionEvent::Rebuffering
                | SessionEvent::GroupMessage(_)
        )
    });
    let oldest = routine.or_else(|| {
        events
            .iter()
            .position(|event| matches!(event, SessionEvent::ConnectFailed { .. }))
    });
    if let Some(index) = oldest {
        events.remove(index);
    }
}

/// A device key book entry to clear when dropped, unless taken first.
struct UnsentWarning(Option<(Arc<Mutex<DeviceKeyBook>>, String)>);

impl Drop for UnsentWarning {
    fn drop(&mut self) {
        if let Some((book, key)) = self.0.take() {
            book.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear(&key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{AudioWriter, audio_ring};
    use crate::fake_device::{Behavior, Command, FakeDevice, OnLoad, media_status};

    fn failure() -> SessionEvent {
        SessionEvent::ConnectFailed {
            error: ConnectError::NoStatus,
            retry_in: Duration::from_secs(30),
        }
    }

    #[test]
    fn logged_group_types_stop_at_their_cap_and_are_cut_short() {
        let mut logged = LoggedTypes::default();
        let first = logged.first_sight(&"X".repeat(10_000)).expect("first type");
        assert_eq!(first.chars().count(), MAX_TYPE_CHARS);
        assert_eq!(logged.first_sight(&"X".repeat(10_000)), None);
        let fresh = (0..10_000)
            .filter_map(|n| logged.first_sight(&format!("TYPE_{n}")))
            .count();
        assert_eq!(fresh, MAX_LOGGED_TYPES - 1);
        assert_eq!(logged.first_sight("TYPE_0"), None);
        let wide = LoggedTypes::default().first_sight(&"\u{e9}".repeat(100));
        assert_eq!(wide.map(|kind| kind.chars().count()), Some(MAX_TYPE_CHARS));
    }

    #[test]
    fn a_long_outage_keeps_the_queue_bounded_and_its_other_events() {
        let mut events = VecDeque::new();
        events.push_back(SessionEvent::Recovering(EndReason::Silent));
        for _ in 0..MAX_SESSION_EVENTS * 3 {
            make_room(&mut events);
            events.push_back(failure());
        }
        assert_eq!(events.len(), MAX_SESSION_EVENTS);
        assert!(matches!(events.front(), Some(SessionEvent::Recovering(_))));

        make_room(&mut events);
        events.push_back(SessionEvent::Ended(SessionEnd::Deselected));
        assert_eq!(events.len(), MAX_SESSION_EVENTS);
        assert!(matches!(events.front(), Some(SessionEvent::Recovering(_))));
        assert!(matches!(
            events.back(),
            Some(SessionEvent::Ended(SessionEnd::Deselected))
        ));
    }

    #[test]
    fn routine_events_make_room_before_connect_failures() {
        let mut events: VecDeque<SessionEvent> =
            (0..MAX_SESSION_EVENTS - 1).map(|_| failure()).collect();
        events.insert(5, SessionEvent::GroupMessage("x".to_owned()));
        make_room(&mut events);
        assert_eq!(events.len(), MAX_SESSION_EVENTS - 1);
        assert!(
            events
                .iter()
                .all(|event| matches!(event, SessionEvent::ConnectFailed { .. }))
        );
    }

    // covers: C70
    #[test]
    fn a_full_queue_never_drops_a_volume_report() {
        let mut events: VecDeque<SessionEvent> =
            (0..MAX_SESSION_EVENTS - 1).map(|_| failure()).collect();
        events.insert(5, SessionEvent::Volume(DeviceVolume::default(), false));
        make_room(&mut events);
        assert_eq!(events.len(), MAX_SESSION_EVENTS - 1);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, SessionEvent::Volume(..)))
        );
    }

    // covers: C70
    #[test]
    fn a_newer_level_keeps_the_mute_answer_of_the_report_it_replaces() {
        let mut events = VecDeque::new();
        queue_report(
            &mut events,
            SessionEvent::Volume(DeviceVolume::default(), true),
        );
        queue_report(
            &mut events,
            SessionEvent::Volume(DeviceVolume::default(), false),
        );
        assert!(
            matches!(events.make_contiguous(), [SessionEvent::Volume(_, true)]),
            "{events:?}"
        );
    }

    /// A session playing to `device`, with the writer that feeds it.
    fn playing(device: &FakeDevice) -> (AudioWriter, CastSession) {
        let (writer, reader) = audio_ring(48_000);
        let config = SessionConfig {
            addresses: vec![device.address],
            format: StreamFormat::wav(48_000).expect("rate"),
            metadata: Metadata::default(),
            artwork: None,
            group: None,
            records: None,
            fingerprints: None,
            auth: None,
        };
        let selected = Arc::new(AtomicBool::new(true));
        let session = CastSession::start(config, reader, selected, |_, _| {}).expect("plays");
        (writer, session)
    }

    /// Runs `session` until it ends, up to 5 s; returns every event seen.
    fn run_to_end(session: &mut CastSession) -> Vec<SessionEvent> {
        let until = Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        while !session.ended && Instant::now() < until {
            session.run_for(Duration::from_millis(50));
            seen.extend(std::iter::from_fn(|| session.poll_event()));
        }
        seen
    }

    fn ended_internal(event: &SessionEvent) -> bool {
        matches!(
            event,
            SessionEvent::Ended(SessionEnd::Failed(SessionError::Internal))
        )
    }

    // covers: C107
    #[test]
    fn a_panic_in_the_stream_pump_ends_the_session_as_a_fault_of_the_sender() {
        let device = FakeDevice::start(Behavior::default());
        let (_writer, mut session) = playing(&device);
        session.server.panic_in("cast-pump");
        let seen = run_to_end(&mut session);
        assert!(seen.iter().any(ended_internal), "{seen:?}");
    }

    // A reload after the pump's fault fails at the device, as a fetch of a
    // stopped stream does; that end is still the sender's fault.
    // covers: C107
    #[test]
    fn a_reload_that_fails_after_the_pump_panicked_ends_as_a_fault_of_the_sender() {
        let device = FakeDevice::start(Behavior {
            load_script: vec![
                OnLoad::Play,
                OnLoad::Error("LOAD_FAILED", serde_json::json!({})),
            ],
            ..Behavior::default()
        });
        let (_writer, mut session) = playing(&device);
        session.server.panic_in("cast-pump");
        let until = Instant::now() + Duration::from_secs(5);
        while !session.server.failed() && Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
        }
        let media_session_id = session.media_session_id().expect("playing");
        device.send(Command::Send(media_status(
            "transport-1",
            0,
            media_session_id,
            "IDLE",
            Some("FINISHED"),
        )));
        // Waiting on the device first lets the reload come before the
        // session's own check of the pump.
        thread::sleep(Duration::from_millis(200));
        let seen = run_to_end(&mut session);
        assert!(seen.iter().any(ended_internal), "{seen:?}");
    }

    #[test]
    fn rebuffering_makes_room_like_the_hosts_routine_events() {
        let mut events: VecDeque<SessionEvent> =
            (0..MAX_SESSION_EVENTS - 1).map(|_| failure()).collect();
        events.insert(5, SessionEvent::Rebuffering);
        make_room(&mut events);
        assert_eq!(events.len(), MAX_SESSION_EVENTS - 1);
        assert!(
            events
                .iter()
                .all(|event| matches!(event, SessionEvent::ConnectFailed { .. }))
        );
    }
}
