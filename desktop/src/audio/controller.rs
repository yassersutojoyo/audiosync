//! The backend logic, the same on every platform: sessions, the output
//! policy, and what happens when devices come and go. The platform calls go
//! through a [`Driver`]: WASAPI on Windows, an in-memory mock in tests.
//!
//! A session owns one ring at [`SESSION_RATE`], one capture writing to it
//! through the equalizer, and one renderer per playing output, each reading
//! the ring through its own delay reader. Each session gets a new equalizer:
//! the capture thread owns its processing half, the session its control half,
//! which takes new settings live. Outputs are added and removed by the core's
//! output sync (spec S117, S161), keyed by endpoint ID. An output whose
//! device goes away stops, whether its stream notices or the device list no
//! longer shows the device, and stays on; it plays again once the device is
//! listed (S68). One whose stream ended while the device was still listed,
//! and that can't start again, is lost once the list drops the device. An
//! output that can't start is turned off and reported (S69), except one
//! whose device another app holds in exclusive mode: that one stays on, as
//! the user chose, is reported once as busy, and is tried again every few
//! seconds until it plays.
//!
//! A capture lost because Windows audio restarted, or the device it captures
//! through went away, ends its session and starts it again about a second
//! later, with streaming on all along, trying once a second for about five
//! seconds while Windows audio comes back; if it can't start by then, or is
//! lost again within a few seconds, streaming stops and the loss is reported.
//! A capture whose app quit, or that failed otherwise, ends streaming at once.
//!
//! Everything the controller does and reports goes to the debug log
//! ([`DebugLog`]), from the thread that calls it, never from an audio
//! thread; while a session runs, [`AudioBackend::poll`] adds a status line
//! every few seconds from the counters the audio threads keep.
//!
//! While a session runs, [`AudioBackend::poll`] also checks every few
//! seconds whether the source is heard twice, straight from an output as
//! well as through AudioSync ([`routing`](super::routing)), from a read-only
//! snapshot of the endpoints and the processes, and reports a change as
//! [`BackendEvent::HeardTwice`].
//!
//! Local outputs play at the hold-backs of the local delay model (S172 to
//! S178, see [`outputs`](super::outputs)): offsets relative to the reference
//! output, with the AirPlay latency L on top while an AirPlay speaker is
//! chosen. Whenever an output joins or leaves, an offset or the reference
//! changes, or the AirPlay condition or L changes, every playing output
//! whose hold-back changed is re-timed (S177).
//!
//! With an AirPlay sender ([`Controller::set_airplay`]), the capture also
//! feeds the sender and AirPlay speakers that are on join the stream while a
//! session runs ([`airplay`](super::airplay)). L is the sender's base
//! latency L_s plus the user's adjustment (S178). A new capture carries on
//! the sender's timeline after a silent gap (P143); a new L_s from the
//! sender re-times every playing output.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use audiosync_airplay::takeover::TakeoverReport;
use audiosync_core::channels::InputPair;
use audiosync_core::eq::{self, EqControl, EqProcessor, EqSettings};
use audiosync_core::fade::FADE_MS;
use audiosync_core::lead::HeldLead;
use audiosync_core::policy::Seconds;
use audiosync_core::policy::airplay_reconnect::{SENDER_RETRY_SECONDS, SenderRestart, SenderStart};
use audiosync_core::policy::airplay_standby::StandbyMarks;
use audiosync_core::policy::call_listeners::{CallListeners, Facts, ListenerAction};
use audiosync_core::policy::delay::{BRIEF_LOSS_HOLD, native_airplay_latency_ms};
use audiosync_core::policy::on_demand::{self, Action, OnDemand, Status};
use audiosync_core::policy::source::AudioSource;
use audiosync_core::policy::source_quit::{
    SourceQuitAction, SourceQuitWatch, Streaming, WhenSourceQuits,
};
use audiosync_core::policy::speakers::SpeakerKey;
use audiosync_core::policy::system_volume::{FoldRecord, Level, Lower};
use audiosync_core::policy::wake_resume::{self, Pending, Verdict};
use audiosync_core::reader::{Reader, ReaderCounters};
use audiosync_core::render::{RendererControl, STOP_FADE_CAP};
use audiosync_core::ring::{Ring, RingWriter};
use audiosync_core::volume::{NO_ZONE_POSITION, SharedGain, sanitize_position};

use super::SESSION_RATE;
use super::airplay::{AirPlayLink, AirPlaySpeakers, FeedSlot, SenderStarter, StartedSender};
use super::app_output::{
    AppEndpoints, AppRecord, AppRecordStore, AppRedirect, Process, render_interface,
};
use super::backend::{
    AirPlayInfo, AirPlayPasswordPrompt, AirPlayPinPrompt, AirPlayProblem, AudioBackend,
    BackendError, BackendEvent, CastDiscovery, CastInfo, CastProblem, InTarget, OutputInfo,
    OutputKind, SourceId, SourceInfo, StopReason, StoredStandby, TIMED_OUT, ZoneVolumes,
};
use super::calibration::{CalibrationTap, Engine, Microphone, MicrophoneError};
use super::capture::{
    Activation, AppNames, CaptureAttempt, CaptureGlitches, CaptureTarget, Feeds, LoopbackMode,
    NameReader, SampleType, SystemRoute, decide_apps_capture, decide_capture,
    decide_except_capture, describe_pair, input_sources, name_apps, playing_endpoints, relays,
    running_app, source_list, system_route,
};
use super::cast::{CastLink, CastSpeakers, CastTrack};
use super::cast_address::CastAddress;
use super::clock_probe::{ClockQueue, describe_clock_queue};
use super::default_output::{
    Candidate, DefaultEndpoints, DefaultSwitch, Record, RecordStore, Role, heard_instead,
};
use super::local_volume::{LevelSaver, LocalVolumeMemory, LocalVolumes};
use super::now_playing::{
    Follow, Mix, POLL_INTERVAL, SharedLabels, TrackInfo, TrackReader, TrackSource, app_label,
};
#[cfg(test)]
use super::outputs::OutputParams;
use super::outputs::{
    AirPlay, Endpoint, EndpointReading, Listing, ListingNote, OutputPolicy, OutputSettings,
    RenderFormat, StreamSetup, output_kind, unnumbered,
};
use super::pairings::PairingStore;
use super::process::ProcessTable;
use super::render::{Stall, StallSign, WakeCounts};
use super::routing::{
    self, Captured, DirectPath, DirectReason, EndpointAudio, EndpointVolume, PlayedOn,
};
use super::system_master::{
    BootStamp, FoldSaver, FoldsToSave, MasterView, RowFold, StoredFold, StoredMaster,
};
use crate::debug_log::DebugLog;
use crate::now_playing_card::Transport;

pub(crate) mod device_volume;
mod system_master;

pub use system_master::MasterReading;
use system_master::{Starting, SystemMaster};

#[cfg(test)]
mod log_lines_tests;
#[cfg(test)]
mod on_demand_feed_tests;
#[cfg(test)]
mod own_output_tests;
#[cfg(test)]
mod pair_no_evidence_tests;
#[cfg(test)]
mod sleep_idle_tests;
#[cfg(test)]
mod system_master_tests;
#[cfg(test)]
mod wake_close_tests;

/// How often the debug log gets a status line while a session runs.
const STATUS_INTERVAL: Duration = Duration::from_secs(5);

/// How often the debug log gets each playing output's level.
const LEVEL_INTERVAL: Duration = Duration::from_secs(10);

/// How often a running session checks whether the source is heard twice
/// ([`routing`](super::routing)).
const ROUTING_INTERVAL: Duration = Duration::from_secs(3);

/// How often the double-audio check runs while an app source may still be
/// following its move at the start, or the whole system's apps a new default
/// output, for at most [`START_ROUTING_WINDOW`].
const START_ROUTING_INTERVAL: Duration = Duration::from_millis(250);

const START_ROUTING_WINDOW: Duration = Duration::from_secs(2);

/// Seconds after which an app that listens to a microphone and never played
/// is a recorder to the capture, not a call about to sound (S480).
pub(super) const LISTENS_ONLY_AFTER: f64 = 60.0;

/// Seconds a call left out has to be gone from the endpoint captured before
/// that is heard again: longer than its old stream sounds on (S480).
const CALL_GONE_AFTER: f64 = 0.25;

/// Seconds an app heard from its own stream may play on no endpoint and keep
/// it: longer than its stream takes to move to a new default (S480).
const PLAYER_MOVES_WITHIN: f64 = 0.25;

/// How long a pin to the output the user picked in a call has before the
/// host looks whether the app plays there, and how often it is set (S486).
const FOLLOWS_WITHIN: f64 = 0.3;
const FOLLOW_TRIES: u32 = 5;

/// How often a session of several apps looks for apps whose audio sessions
/// came or went: each app is its own loopback in the running mix.
const MIX_FOLLOW_INTERVAL: Duration = Duration::from_secs(2);

/// How long a volume rests before the log writes it: a slider, the phone's
/// included, sends a step about every 100 ms and the line is one per drag
/// (S348).
const VOLUME_LOG_PAUSE: Duration = Duration::from_secs(1);

/// A volume that moved and isn't logged yet.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum VolumeMove {
    Master,
    Output(String),
    AirPlay(String),
    Zones,
}

/// A capture lost because Windows audio restarted, or its device went away
/// ([`BackendError::DeviceGone`]), starts again at this poll after the one
/// that noticed: about a second later at the UI's two polls a second, so
/// that the audio service is back.
const RESTART_DELAY_POLLS: u32 = 2;

/// A session's first check for sound comes this long after it starts, and
/// the next ones this far apart until sound arrives (S350). Tests, whose
/// rings stay silent, run each check by hand instead.
#[cfg(not(test))]
const FIRST_AUDIO_CHECK: Duration = Duration::from_secs(3);
#[cfg(not(test))]
const AUDIO_RECHECK: Duration = Duration::from_secs(2);
#[cfg(test)]
const FIRST_AUDIO_CHECK: Duration = Duration::from_secs(3600);
#[cfg(test)]
const AUDIO_RECHECK: Duration = Duration::from_secs(3600);

/// A capture lost that way is tried this many times, [`RESTART_DELAY_POLLS`]
/// apart (about five seconds in all), before streaming stops: Windows audio
/// can take a few seconds to come back.
const RESTART_TRIES: u32 = 5;

/// An output whose device another app holds ([`BackendError::DeviceBusy`])
/// is tried again this many polls after its last try: about every three
/// seconds at the UI's two polls a second. Each try starts an output thread
/// and opens the device while the UI thread waits, too much for every poll,
/// and the user hears it within three seconds once the device is free.
const BUSY_RETRY_POLLS: u32 = 6;

/// An output whose device didn't answer in time while it started
/// ([`BackendError::NotResponding`]) is tried again this many polls later:
/// about every ten seconds at the UI's two polls a second. Each such try
/// holds the UI thread for up to five seconds, so most of the time the
/// window stays responsive while Windows audio comes back.
const STALL_RETRY_POLLS: u32 = 20;

/// An output whose device Windows still lists but refuses to open as if it
/// were gone ([`BackendError::DeviceGone`]: `AUDCLNT_E_ENDPOINT_CREATE_FAILED`
/// while it rebuilds the endpoint after a wake, say) is tried at every poll
/// for this many polls, about thirty seconds at the UI's two polls a second;
/// still refused then, it stays on with a notice and is tried again every
/// [`BUSY_RETRY_POLLS`] (S331).
const REFUSED_NOTICE_POLLS: u32 = 60;

/// A capture that started again counts as working once it has run this many
/// polls (about five seconds); a loss before then means the restart failed,
/// and streaming stops. After it, the next loss is restarted again.
const RESTART_TRIAL_POLLS: u32 = 10;

/// A resume opens a window of this many polls, about 60 s, in which a lost
/// capture is tried until it starts (S332). No Windows wake has been
/// measured yet; a Bluetooth endpoint listed again after one can take tens
/// of seconds.
const RESUME_WINDOW_POLLS: u32 = 120;

/// A second runaway of an output this many polls after its reopen, about
/// 30 s, posts the struggling notice instead of reopening it again (S347).
const RUNAWAY_RETRY_POLLS: u64 = 60;

/// An output runs away once its starved share reaches this percent while
/// every other output of the session stays under [`OTHERS_BELOW_PERCENT`]
/// (S347).
const RUNAWAY_PERCENT: u32 = 50;

/// See [`RUNAWAY_PERCENT`].
const OTHERS_BELOW_PERCENT: u32 = 10;

/// A poll this long in wall time after the one before, less the time the PC
/// was awake meanwhile, counts as a resume when no notice said so (S332):
/// above the 5 s a start that doesn't answer may hold a poll.
const RESUME_GAP: Duration = Duration::from_secs(10);

/// A held start lead (S328) of an output whose device is still listed, so
/// one that stopped by itself and starts again, ends this many polls after
/// its renderer stopped at the latest: [`BRIEF_LOSS_HOLD`] in UI polls.
const BRIEF_LOSS_POLLS: u32 =
    (BRIEF_LOSS_HOLD.as_millis() / super::outputs::POLL_PERIOD.as_millis()) as u32;

/// Polls from a Bluetooth output's first start on a link that just came up,
/// late by an amount its A2DP link never reports, to its restart's
/// fade-out (S325): 2 s.
const FRESH_RESTART_POLLS: u32 = 4;

/// Polls a restarted output rests between its old stream's release and its
/// new start: 1 s.
const FRESH_REST_POLLS: u32 = 2;

/// A sender that couldn't start is tried again this many polls later, 10 s
/// (S101), until one runs.
const AIRPLAY_RESTART_POLLS: u32 =
    (SENDER_RETRY_SECONDS * 1000.0) as u32 / super::outputs::POLL_PERIOD.as_millis() as u32;

/// How a running capture is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureState {
    /// It captures.
    Running,
    /// The app it captures quit.
    SourceQuit,
    /// It failed and stopped.
    Failed(BackendError),
}

/// A running capture. Dropping it stops the capture and waits for its thread.
pub trait CaptureHandle {
    /// How the capture is doing.
    fn state(&self) -> CaptureState;

    /// The format Windows delivers the capture in, for the debug log, when
    /// known.
    fn setup(&self) -> Option<CaptureAttempt>;

    /// Moves a running mix onto the apps of `target` without stopping it.
    /// False when this capture can't: it is then started again.
    fn retarget(&mut self, _target: &CaptureTarget) -> bool {
        false
    }

    /// Captures the whole system through `route`, or by process loopback
    /// without AudioSync's tree with `None`, moving between them without a
    /// gap (S480). Any process loopback that failed to open again is tried
    /// once more, also a captured app's; else it does nothing for those.
    fn route(&mut self, _route: Option<&SystemRoute>) {}

    /// Keeps the streams of processes `pids` out of a whole-system capture
    /// that links each stream itself (S487), and tells one by endpoint
    /// loopback that an app is left out (S480). Does nothing for any other.
    fn leave_out(&mut self, _pids: &[u32]) {}

    /// Has a whole-system capture by endpoint loopback open the own streams
    /// of `players` at the next [`Self::route`], unheard (S480). Does nothing
    /// for any other.
    fn make_ready(&mut self, _players: &[u32]) {}

    /// Windows says an output's format changed: a whole-system capture
    /// converted for the old one is opened again (S480). Does nothing for
    /// any other.
    fn format_changed(&mut self) {}

    /// Windows' default output is another one now, which gives no notice of
    /// a format: a stream converted for other channels is opened again (S480).
    fn default_moved(&mut self) {
        self.format_changed();
    }

    /// Whether no endpoint loopback of an earlier route is heard any more;
    /// true for any other capture.
    fn left_route(&self) -> bool {
        true
    }

    /// Whether a mix has a stream for each of its apps; true for any other
    /// capture, and while it can't be told.
    fn holds_all(&self) -> bool {
        true
    }

    /// The discontinuities and gap fill counted so far, for the status
    /// line; zero for a capture that doesn't count them.
    fn glitches(&self) -> CaptureGlitches {
        CaptureGlitches::default()
    }

    /// The Windows error code with which the captured app's process refused
    /// to be opened for a wait (an app running as administrator, say): the
    /// capture then can't tell that the app quit (S327). `None` while it
    /// watches its app, and for any other capture.
    fn watch_refused(&self) -> Option<i32> {
        None
    }

    /// Whether it failed because its input device delivered no packet for
    /// 2 s after its first (S329).
    fn went_quiet(&self) -> bool {
        false
    }
}

/// A running output. Dropping it stops the output at once and waits for its
/// thread.
pub trait RendererHandle {
    /// Asks the output to fade out and stop once its device has played the
    /// fade (S185), without waiting for it, so that several outputs can fade
    /// out together before they are dropped.
    fn request_stop(&mut self);

    /// [`RendererHandle::request_stop`] for an output on which the original
    /// is about to play or plays already (S524). `at_once` also silences what
    /// the system already holds of the copy, where that is possible.
    fn request_quick_stop(&mut self, at_once: bool);

    /// Whether it stopped by itself, because its device went away or failed.
    fn has_ended(&self) -> bool;

    /// Whether its device has played the fade-out a stop asked for, or it
    /// can play nothing more because its stream ended (S185).
    fn is_faded(&self) -> bool;

    /// How its stream is set up, for the debug log, when known.
    fn setup(&self) -> Option<StreamSetup>;

    /// How much its stream held that the device hadn't played at each
    /// probe time, for the debug log: once, when every sample is in.
    fn clock_queue(&self) -> Option<ClockQueue> {
        None
    }

    /// Its render thread's late and empty wakes so far, for the status line;
    /// zero for an output that doesn't count them.
    fn wakes(&self) -> WakeCounts {
        WakeCounts::default()
    }

    /// Why its stream ended when it stopped taking frames (S326); `None`
    /// for any other end, and for an output that doesn't watch for it.
    fn stall(&self) -> Option<Stall> {
        None
    }

    /// Whether Windows said its stream was disconnected because its format
    /// changed or its device went away (S330), which the render thread may
    /// only notice at its next wait.
    fn invalidated(&self) -> bool {
        false
    }
}

/// What Windows or logind said of the sleep (S332).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    all(not(windows), not(target_os = "linux"), not(test)),
    expect(
        dead_code,
        reason = "only the Windows and Linux drivers tell of a sleep"
    )
)]
pub enum PowerNotice {
    /// The PC is about to sleep.
    Suspend,
    /// The PC woke.
    Resume,
}

/// The platform calls the backend makes.
pub trait Driver: Send {
    /// A running capture.
    type Capture: CaptureHandle + Send;
    /// A running output.
    type Renderer: RendererHandle + Send;

    /// AudioSync's own process ID.
    fn own_pid(&self) -> u32;

    /// A snapshot of the running processes.
    fn processes(&mut self) -> Result<ProcessTable, BackendError>;

    /// The IDs of the processes that own an audio session on a connected
    /// output.
    fn session_pids(&mut self) -> Result<Vec<u32>, BackendError>;

    /// The IDs of the processes that show a top-level window on the
    /// desktop, so an app can be offered before it plays and a background
    /// process isn't; `None` where the platform can't tell.
    fn window_pids(&mut self) -> Option<Vec<u32>> {
        None
    }

    /// Reads the name an app gives itself, as the Start menu or Task
    /// Manager shows it, from its top process ID; `None` where it can't.
    fn app_name_reader(&self) -> NameReader {
        Arc::new(|_| None)
    }

    /// Reads the full path of a process's executable; `None` where it can't.
    fn app_path_reader(&self) -> NameReader {
        Arc::new(|_| None)
    }

    /// The connected render endpoints, and notes for the log on the ones
    /// left out or listed without their properties.
    fn outputs(&mut self) -> Result<Listing, BackendError>;

    /// Whether outputs may have changed since the last call.
    fn outputs_changed(&mut self) -> bool;

    /// The render endpoints whose device format Windows said changed since
    /// the last call, each once (S330). Windows may say so for other
    /// reasons too.
    fn format_notices(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// The system's suspend and resume notices since the last call, in the
    /// order they came (S332).
    fn power_notices(&mut self) -> Vec<PowerNotice> {
        Vec::new()
    }

    /// The system clock, which counts the time the PC sleeps (S332).
    fn wall_clock(&self) -> SystemTime {
        SystemTime::now()
    }

    /// A clock that stands still while the PC sleeps (S332). Where there is
    /// none it never moves, so a whole wall gap counts as asleep.
    fn awake_clock(&self) -> Duration {
        Duration::ZERO
    }

    /// The format an output on the endpoint `id` would open in now, from its
    /// device's current mix format (S330).
    fn output_format(&mut self, _id: &str) -> Result<RenderFormat, BackendError> {
        Err(BackendError::UnsupportedFormat)
    }

    /// A snapshot of the active render endpoints for the double-audio check
    /// ([`routing`](super::routing)): each one's name, whether it is the
    /// default output, its mute and master volume, and the processes with an
    /// active audio session on it. It only reads: no mute, volume or default
    /// output changes.
    fn endpoint_audio(&mut self) -> Result<Vec<EndpointAudio>, BackendError>;

    /// The IDs of the processes with an active stream from a microphone or
    /// another input, read without opening one (S485).
    fn listening_pids(&mut self) -> Result<Vec<u32>, BackendError> {
        Ok(Vec::new())
    }

    /// Whether [`Driver::target_streams`] moves anything (S487).
    fn targets_streams(&self) -> bool {
        false
    }

    /// Plays every output stream of `pids` on `sink`, or with `None` lets
    /// them follow the default again (S487).
    fn target_streams(&mut self, _pids: &[u32], _sink: Option<&str>) {}

    /// Whether an audio session was created or changed state on a render
    /// endpoint since the last call (S470). The notification runs on a system thread and only
    /// marks.
    fn new_audio_sessions(&mut self) -> bool {
        false
    }

    /// Starts following the endpoint `id`'s own mute and master volume
    /// (spec S195): a change notification from Windows marks it for
    /// [`Driver::endpoint_volume_changes`]. The notification runs on a system
    /// thread and only marks; nothing is read there.
    /// [`BackendError::NotResponding`] when Windows audio didn't answer in
    /// time: the endpoint isn't followed then.
    fn watch_endpoint_volume(&mut self, id: &str) -> Result<(), BackendError>;

    /// Stops following the endpoint `id`'s volume. Does nothing when it isn't
    /// followed.
    fn unwatch_endpoint_volume(&mut self, id: &str);

    /// The endpoints followed whose mute or volume Windows reported changed
    /// since the last call, each once however many notifications came.
    fn endpoint_volume_changes(&mut self) -> Vec<VolumeChange>;

    /// The endpoint `id`'s mute and master volume, read now
    /// (`IAudioEndpointVolume::GetMute` and `GetMasterVolumeLevelScalar`):
    /// an error when its volume control can't be activated or read (S194),
    /// and [`BackendError::NotResponding`] when Windows audio didn't answer
    /// in time.
    fn endpoint_volume(&mut self, id: &str) -> Result<EndpointVolume, BackendError>;

    /// Sets the endpoint `id`'s master volume, 0 to 1
    /// (`SetMasterVolumeLevelScalar`): only the fix the user clicks (S197)
    /// and a local output's remembered or found level (S472).
    /// [`BackendError::NotResponding`] when Windows audio didn't answer in
    /// time.
    fn set_endpoint_level(&mut self, id: &str, level: f32) -> Result<(), BackendError>;

    /// Mutes or unmutes the endpoint `id` (`SetMute`): only the fix the user
    /// clicks (S197) and the master where it is the system volume (S493).
    /// [`BackendError::NotResponding`] when Windows audio didn't answer in
    /// time.
    fn set_endpoint_mute(&mut self, id: &str, muted: bool) -> Result<(), BackendError>;

    /// The endpoint `id`'s own volume in dB beside its position and mute
    /// (S499); an error where it can't be read.
    fn master_reading(&mut self, _id: &str) -> Result<MasterReading, BackendError> {
        Err(BackendError::UnsupportedFormat)
    }

    /// The computer's boot, where the system tells one (S545).
    fn boot(&self) -> Option<BootStamp> {
        None
    }

    /// The level [`Driver::lower_endpoint`] asks for over `found`, before it
    /// does (S545); its position isn't known where the write is in dB.
    fn asked_level(&self, lower: Lower, found: Level) -> Level {
        match lower {
            Lower::Zero => Level {
                position: 0.0,
                db: f64::NEG_INFINITY,
            },
            Lower::To(db) => Level { db, ..found },
        }
    }

    /// The fold's write (S502): lowers the endpoint `id`, whose level is
    /// `found`, and returns the level it took.
    fn lower_endpoint(
        &mut self,
        _id: &str,
        _lower: Lower,
        _found: Level,
    ) -> Result<Level, BackendError> {
        Err(BackendError::UnsupportedFormat)
    }

    /// The jack or port the output plays through, where the system tells and
    /// keeps a volume for each (S506).
    fn output_port(&self, endpoint: &Endpoint) -> Option<String> {
        endpoint
            .traits
            .form_factor
            .map(|form_factor| form_factor.to_string())
    }

    /// Where a write of `level` shows only later and without AudioSync's
    /// tag, the level it will read as (S496).
    fn level_reads_back(&self, _level: f32) -> Option<f32> {
        None
    }

    /// The active capture endpoints (input devices), as Windows describes
    /// them; [`input_sources`] decides which to offer.
    fn inputs(&mut self) -> Result<Vec<EndpointReading>, BackendError>;

    /// Starts capturing `target`, writing to the ring through
    /// `equalizer` and `writer`, and handing the same audio to the AirPlay and
    /// Google Cast senders' feeds in `feeds`. Returns once the capture runs, or
    /// with why it couldn't start. Each feed goes back to its slot when the
    /// capture stops.
    fn start_capture(
        &mut self,
        target: CaptureTarget,
        writer: RingWriter,
        equalizer: EqProcessor,
        feeds: Feeds,
    ) -> Result<Self::Capture, BackendError>;

    /// Starts rendering to `endpoint` through `reader`, controlled through
    /// `control` (made for that reader), at the gain in `gain`. Returns once
    /// it plays, or with why it couldn't start: [`BackendError::DeviceGone`]
    /// when the device went away.
    fn start_renderer(
        &mut self,
        endpoint: &Endpoint,
        reader: Reader,
        control: RendererControl,
        gain: Arc<SharedGain>,
    ) -> Result<Self::Renderer, BackendError>;

    /// Starts recording the default input device, mono at its own rate,
    /// with room for `seconds`.
    fn open_microphone(&mut self, _seconds: f64) -> Result<Box<dyn Microphone>, MicrophoneError> {
        Err(MicrophoneError::Missing)
    }

    /// The default output's seam for S469's switch, where the driver keeps
    /// one itself (S477).
    fn default_endpoints(&self) -> Option<Box<dyn DefaultEndpoints>> {
        None
    }
}

/// A followed endpoint whose mute or volume changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeChange {
    pub id: String,
    /// Only AudioSync's own writes did it, as far as the system tells.
    pub own: bool,
}

/// Output `id`'s gain: 0 while a calibration lets only `solo` be heard.
fn solo_gain(solo: Option<&str>, id: &str, gain: f32) -> f32 {
    match solo {
        Some(solo) if solo != id => 0.0,
        _ => gain,
    }
}

/// A running session.
struct Session<D: Driver> {
    source: SourceId,
    /// The executable a single app ran as the session started: a lost
    /// capture opens again only on a process still running it (S380).
    app_executable: Option<String>,
    /// What the capture takes in.
    target: CaptureTarget,
    ring: Arc<Ring>,
    /// The capture; `None` while one lost with Windows audio is opened
    /// again (S329), the outputs playing silence meanwhile.
    capture: Option<D::Capture>,
    /// How the session's first capture delivered its audio: one opened
    /// again at another rate or channel count starts the session again
    /// (S20).
    started_as: Option<CaptureAttempt>,
    /// The reopen of a lost capture, while one waits.
    reopen: Option<CaptureReopen>,
    /// The control half of the capture's equalizer.
    equalizer: EqControl,
    /// The playing outputs, by endpoint ID.
    outputs: BTreeMap<String, Playing<D::Renderer>>,
    /// Polls left in the trial of a capture that started again after a loss
    /// ([`RESTART_TRIAL_POLLS`]); 0 for one that runs as it should.
    trial_polls: u32,
    /// The senders' feeds the capture started without because an earlier
    /// capture, let go while Windows audio hung, still held them: the
    /// session starts again once that one gives one back.
    waits_for_feed: MissingFeeds,
    /// The session lead last written to the debug log, in capture frames.
    logged_lead: Option<i64>,
    /// The captured app, when its capture can't watch it for its exit.
    unwatched: Option<UnwatchedApp>,
    /// The start leads of switched-on outputs whose renderers stopped as
    /// their devices went away, still counted in the session lead (S328).
    held_leads: BTreeMap<String, LostLead>,
    /// Whether a follow found none of the apps of an "only these" mix, whose
    /// quit then waits for the next follow.
    quit_held: bool,
    /// When the next check for sound is due (S350); `None` once sound arrived.
    audio_check: Option<Instant>,
    /// Whether a check reported the session waiting for its first sound.
    said_waiting: bool,
}

/// A single app captured whose process Windows won't open for a wait (an
/// app running as administrator, say): the host checks every
/// [`MIX_FOLLOW_INTERVAL`] that it still runs (S327).
#[derive(Clone)]
struct UnwatchedApp {
    pid: u32,
    /// Its start time as the capture started, when it could be read: a
    /// process ID reused by another process has another one.
    created: Option<u64>,
    /// Its executable as the capture started, when it was listed: a process
    /// ID reused by another app is told by it even without start times.
    executable: Option<String>,
    /// When the last check ran; `None` before the first.
    checked: Option<Instant>,
}

/// The start lead of an output whose renderer stopped while it stays on.
struct LostLead {
    lead: HeldLead,
    /// Polls left while its device is listed ([`BRIEF_LOSS_POLLS`], after
    /// the [`STALL_RETRY_POLLS`] wait of one that stalled again).
    polls_left: u32,
}

/// Keeps the start lead of output `id`'s renderer counting after it stops,
/// when the output stays switched on (S328).
fn keep_lead(held: &mut BTreeMap<String, LostLead>, id: &str, control: &RendererControl) {
    if let Some(lead) = control.hold_lead() {
        held.insert(
            id.to_owned(),
            LostLead {
                lead,
                polls_left: BRIEF_LOSS_POLLS,
            },
        );
    }
}

/// The reopen of a capture lost because Windows audio restarted or its
/// device went away (S329).
#[derive(Clone, Copy)]
struct CaptureReopen {
    /// Polls left before the next try ([`RESTART_DELAY_POLLS`]).
    wait: u32,
    /// The tries left after that one ([`RESTART_TRIES`]).
    tries_left: u32,
    /// When a try first found the input held by another app; busy answers
    /// take no try (S333).
    busy_since: Option<Instant>,
    /// A try found the input device no longer listed: no try is made until
    /// it is listed again (S329).
    away: bool,
}

/// Where the PC is in a sleep (S332).
#[derive(Default)]
struct PowerState {
    /// The wall time of the poll that took a suspend notice, until the
    /// resume.
    suspended: Option<SystemTime>,
    /// The wall time and the awake clock at which the last poll, or the last
    /// pass over the outputs, ended: starts that don't answer hold those for
    /// seconds, which mustn't look like a sleep.
    awake: Option<(SystemTime, Duration)>,
    /// `Instant` and the awake clock at launch or the last wake: what the
    /// first ran beyond the second since was sleep, and no clock correction.
    ran_from: Option<(Instant, Duration)>,
    /// Polls left in the resume window; 0 outside one.
    window: u32,
}

/// What found a resume (S332).
#[derive(Clone, Copy)]
enum ResumeFound {
    Notice,
    Clock,
}

/// An output whose stream stalled (S326), until its reopened stream has
/// played [`RESTART_TRIAL_POLLS`].
#[derive(Clone, Copy)]
struct StallTrial {
    /// Polls left before the reopened stream counts as playing; set when it
    /// starts.
    polls: u32,
    /// Whether [`BackendEvent::OutputStalled`] told of it.
    told: bool,
}

/// What an output that ran away leads to (S347).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunawayStep {
    /// Its stream ends and opens again at once.
    Reopen,
    /// It plays on, and [`BackendEvent::OutputStruggling`] tells of it.
    Notice,
    /// It plays on, already told of.
    Quiet,
}

/// The outputs that ran away (S347): a second runaway within
/// [`RUNAWAY_RETRY_POLLS`] of a reopen posts the struggling notice instead.
#[derive(Default)]
struct RunawayRetry {
    /// Each output's poll of its latest reopen, and whether it was told of.
    entries: BTreeMap<String, (u64, bool)>,
}

impl RunawayRetry {
    fn ran_away(&mut self, id: &str, poll: u64) -> RunawayStep {
        match self.entries.get_mut(id) {
            Some((reopened, told)) if poll.saturating_sub(*reopened) < RUNAWAY_RETRY_POLLS => {
                if std::mem::replace(told, true) {
                    RunawayStep::Quiet
                } else {
                    RunawayStep::Notice
                }
            }
            // A notice already up stays through a later reopen.
            Some((reopened, _)) => {
                *reopened = poll;
                RunawayStep::Reopen
            }
            None => {
                self.entries.insert(id.to_owned(), (poll, false));
                RunawayStep::Reopen
            }
        }
    }

    /// Forgets output `id`; true when it was told of, so its notice ends.
    fn forget(&mut self, id: &str) -> bool {
        self.entries.remove(id).is_some_and(|(_, told)| told)
    }

    /// Forgets every output and returns those told of.
    fn clear(&mut self) -> Vec<String> {
        std::mem::take(&mut self.entries)
            .into_iter()
            .filter_map(|(id, (_, told))| told.then_some(id))
            .collect()
    }
}

/// The outputs among `percents`, each one's starved share, that ran away
/// (S347): at least [`RUNAWAY_PERCENT`] while every other stays under
/// [`OTHERS_BELOW_PERCENT`], so a capture that starves them all never counts.
fn runaways(percents: &BTreeMap<String, u32>) -> Vec<String> {
    percents
        .iter()
        .filter(|&(id, &percent)| {
            percent >= RUNAWAY_PERCENT
                && percents
                    .iter()
                    .all(|(other, &p)| other == id || p < OTHERS_BELOW_PERCENT)
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// An output whose listed device refuses to open as if it were gone, or
/// doesn't answer (S331).
struct Refusal {
    /// Polls left of its first [`REFUSED_NOTICE_POLLS`], or once told,
    /// before its next try.
    left: u32,
    /// Whether [`BackendEvent::OutputRefused`] told of it.
    told: bool,
    since: Instant,
    /// The poll of its last try, unless the outputs changed since: an extra
    /// check before the next poll skips it.
    tried_at: Option<u64>,
}

/// Which of the senders' feeds a capture started without.
#[derive(Clone, Copy)]
struct MissingFeeds {
    airplay: bool,
    cast: bool,
}

/// A playing output and the handles its delay and gain are changed through.
struct Playing<R> {
    /// Its delay, faded out and in when it changes (S187), and its reader's
    /// lag and counters.
    control: RendererControl,
    gain: Arc<SharedGain>,
    handle: R,
    /// Its stream ran away (S347), which is acted on once.
    ran_away: bool,
    drift: DriftLog,
}

/// What the debug log last said of an output's re-anchors and followed
/// clock rate (S207).
#[derive(Default)]
struct DriftLog {
    stalls: u64,
    late: u64,
    /// Since when the followed rate has been past 1000 ppm.
    past_since: Option<Instant>,
    logged_ppm: i64,
}

impl DriftLog {
    /// The lines for the renderer's counters read at `now`: one when either
    /// re-anchor count moved, and the followed rate once past 1000 ppm for
    /// 10 s, then at each change of it while it stays past.
    fn lines(
        &mut self,
        label: &str,
        stalls: u64,
        late: u64,
        ppm: i64,
        now: Instant,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        if stalls != self.stalls {
            self.stalls = stalls;
            lines.push(format!("{label} re-anchored at its delay after a stall"));
        }
        if late != self.late {
            self.late = late;
            lines.push(format!(
                "{label} re-anchored at its delay after a lasting lateness"
            ));
        }
        if ppm.abs() <= 1000 {
            self.past_since = None;
            self.logged_ppm = 0;
            return lines;
        }
        let since = *self.past_since.get_or_insert(now);
        if now.duration_since(since) >= Duration::from_secs(10) && ppm != self.logged_ppm {
            self.logged_ppm = ppm;
            lines.push(format!("{label} follows its clock at {ppm} ppm"));
        }
        lines
    }
}

/// Where the one restart of an output that started on a new Bluetooth link
/// stands (S325). Outside `Due` the output takes part as if it played.
enum FreshRestart<R> {
    /// Playing; polls left before it fades out.
    Due(u32),
    /// Fading out; its stream is released once the fade has played.
    Fading { playing: Playing<R>, since: Instant },
    /// Released; polls left before the output sync starts it again.
    Resting(u32),
}

/// A running session's source, and for an input device the channel pair it
/// captured, kept while a switch away from it starts.
#[derive(Clone)]
struct SwitchFrom {
    source: SourceId,
    pair: Option<(String, u16)>,
}

/// Outputs asked to fade out, waiting for their devices to play the fade
/// before they are dropped (S185, S186): those of a session that ended, with
/// its capture and ring, which they still read until then, or those switched
/// off during a session. Nothing waits for them on the UI thread: each poll
/// drops what has faded, and what hasn't after [`STOP_FADE_CAP`].
struct Retiring<D: Driver> {
    outputs: Vec<Playing<D::Renderer>>,
    /// The ended session's capture, unless it was lost, and ring.
    session: Option<(Option<D::Capture>, Arc<Ring>)>,
    /// When the fade-outs were asked for.
    since: Instant,
    /// The capture feeds a network sender, whose input fades out only on
    /// the audio pushed after the request: the capture runs on for
    /// [`FEED_FADE`], or until an output has played its fade, which takes
    /// at least as long in real time.
    feeds: bool,
}

/// F plus one 10 ms capture packet (S189).
pub(crate) const FEED_FADE: Duration = Duration::from_millis(FADE_MS as u64 + 10);

/// The double-audio check of the running session.
#[derive(Default)]
struct RoutingState {
    /// When the check last ran; `None` until the session's first check.
    last_check: Option<Instant>,
    /// The endpoints the source played on at the last check.
    played_on: Vec<PlayedOn>,
    /// The endpoints an app source played on as it started, which the app
    /// may be leaving for its move (S471): each drops at its first idle check.
    at_start: Vec<String>,
    /// Until when [`START_ROUTING_INTERVAL`] applies while `at_start` isn't
    /// empty.
    at_start_until: Option<Instant>,
    /// Until when [`START_ROUTING_INTERVAL`] applies after a change of the
    /// outputs or a call's end: streams move later, with no notice (S480).
    default_moved_until: Option<Instant>,
    /// What was last reported: empty while the source is heard only through
    /// AudioSync.
    reported: Vec<DirectPath>,
    /// The last report sent.
    told: Vec<DirectPath>,
    /// The last error of the check: an error that repeats is logged once.
    error: Option<BackendError>,
    /// How the whole system is captured besides process loopback (S480);
    /// `None` while process loopback alone is heard.
    route: Option<SystemRoute>,
    /// The endpoint the capture is leaving, for a local output there or, in
    /// a call, for another endpoint: a copy starts there once it has left.
    leaving: Option<String>,
    /// The endpoints apps played on, with their processes, when process
    /// loopback was last kept for them, for the log.
    players: Vec<String>,
    /// Since when each app the route hears from its own stream has played on
    /// no endpoint, in seconds of `calls_clock` (S480).
    players_moving: BTreeMap<u32, f64>,
    /// The processes the capture was last told to leave out.
    left_out: Vec<u32>,
}

/// Where apps' own outputs are moved, and where their restore record is kept (S471).
pub type AppOutput = (Box<dyn AppEndpoints>, Box<dyn AppRecordStore>);

/// Asks Windows for them, `None` when it can't give them.
pub type AskAppOutput = Box<dyn FnMut() -> Option<AppOutput> + Send>;

/// The audio backend over a driver. See the module documentation.
pub struct Controller<D: Driver> {
    driver: D,
    policy: OutputPolicy,
    /// How long AirPlay and Google Cast were last held back to meet each
    /// other, in ms, for the debug log.
    network_hold_backs: (f64, f64),
    /// The connected endpoints, sorted by ID, as last listed successfully.
    present: Vec<Endpoint>,
    /// Whether the last listing worked: false before the first one and after
    /// a failed one, so the next refresh lists again.
    listing_ok: bool,
    /// Whether a change of the outputs still owes its volume listeners a
    /// renewal (S202): one whose listing failed renews at the next that works.
    renew_owed: bool,
    session: Option<Session<D>>,
    /// The equalizer settings, for the running session and the next.
    equalizer: EqSettings,
    /// The channel pair each input device plays, by endpoint ID; one
    /// without an entry plays channels 1-2.
    input_pairs: BTreeMap<String, u16>,
    /// Events for the next poll.
    pending: Vec<BackendEvent>,
    /// What [`Self::held_out`] answered at the last poll.
    held_out_shown: Vec<String>,
    /// The debug log; it writes nothing unless `AUDIOSYNC_DEBUG=1`.
    log: DebugLog,
    /// The last name of every output listed, so the log names outputs
    /// that are gone.
    names: BTreeMap<String, String>,
    /// How each output's stream was set up the last time it played.
    setups: BTreeMap<String, StreamSetup>,
    /// Volumes that moved, with their last move, for the log.
    volume_moves: BTreeMap<VolumeMove, Instant>,
    /// AirPlay rows a phone's volume steps hold, with the last step; the
    /// page never sends a release, so the hold ends once they rest.
    phone_holds: BTreeMap<String, Instant>,
    /// The last error listing the outputs, and listing the sources: an
    /// error that repeats at every poll is logged once.
    listing_error: Option<BackendError>,
    sources_error: Option<BackendError>,
    /// Why the input devices couldn't be listed last time, if they couldn't:
    /// the log tells once per failure, and the list keeps the last inputs
    /// listed, so the chosen one doesn't show as unplugged while it captures.
    inputs_error: Option<BackendError>,
    inputs_listed: Vec<SourceInfo>,
    /// The names the listed apps give themselves, read off this thread.
    app_names: AppNames,
    /// The name and kind of each input device listed in this run, and the
    /// endpoint IDs a device left when a capture followed it to another
    /// (S329).
    inputs_seen: BTreeMap<String, (String, OutputKind)>,
    inputs_left_behind: BTreeSet<String>,
    /// The notes of the last listing: notes that repeat at every listing
    /// are logged once.
    listing_notes: Vec<ListingNote>,
    /// When the log last got a status line, and the frames captured then.
    last_status: Option<(Instant, u64)>,
    /// When the log last got the outputs' levels.
    last_levels: Option<Instant>,
    /// The double-audio check of the running session.
    routing: RoutingState,
    /// The AirPlay side, once there is a sender.
    airplay: Option<AirPlaySpeakers>,
    /// The AirPlay speakers' standby marks, for a sender that starts later
    /// (P263).
    airplay_standby_marks: StoredStandby,
    /// The AirPlay speakers' own volumes, for a sender that starts later (S101).
    airplay_volumes: BTreeMap<String, f64>,
    /// The speakers met before, by key, that S503's first row is not for;
    /// `None` when it is for none (S515).
    met: Option<BTreeSet<String>>,
    /// The sender's feed, which each capture borrows.
    feed: Option<FeedSlot>,
    /// The Google Cast side, once its host runs; it holds its own feed.
    cast: Option<CastSpeakers>,
    /// Starts a new sender when the user retries after the sender stopped
    /// or couldn't start.
    starter: Option<SenderStarter>,
    sender_restart: SenderRestart,
    /// The paired Apple TVs' credentials while no sender ever started: the
    /// first one that does gets them.
    waiting_store: Option<PairingStore>,
    /// Outputs fading out before they stop.
    retiring: Vec<Retiring<D>>,
    /// A start that waits for the last session's outputs to fade out: the
    /// first poll after they have faded starts it (S186).
    next_start: Option<SourceId>,
    /// While a source switch waits in `next_start`, what the last session
    /// played: a new source that can't start gives way to it (S141).
    switch_from: Option<SwitchFrom>,
    /// The own volume and mute of each output that is on and connected
    /// (spec S192 to S202), followed through Windows' notifications.
    device_volumes: device_volume::Followed,
    /// Each local output's remembered and found Windows level (S472).
    local_volumes: LocalVolumeMemory,
    level_saver: Option<LevelSaver>,
    /// The master as the default output's system volume (S493).
    system_master: SystemMaster,
    /// The outputs reported busy ([`BackendEvent::OutputBusy`]) that
    /// haven't played since or been switched off, each with the polls left
    /// before its next try ([`BUSY_RETRY_POLLS`]).
    busy: BTreeMap<String, u32>,
    /// The outputs on that don't play while their device is still listed:
    /// starting them failed as if the device were gone, or didn't answer in
    /// time, or waited behind a start that didn't (their stream may have
    /// just ended). Once the listing drops one,
    /// it is lost ([`BackendEvent::OutputLost`]), as an output that played
    /// is.
    unplayable: BTreeSet<String>,
    /// The computer plays by itself, since no speaker is heard yet or none
    /// that is on can be: AudioSync's copies are silent until it has given
    /// way (S162).
    own_output_plays: bool,
    /// The output whose copy stopped since it became the default, until a
    /// listing names another or the stream ends.
    new_default: Option<String>,
    /// When the first AirPlay speaker that plays is heard, while the computer
    /// plays by itself.
    heard_at: Option<Duration>,
    /// The outputs whose device didn't answer in time at their last start,
    /// each with the polls left before its next try ([`STALL_RETRY_POLLS`]).
    stalled: BTreeMap<String, u32>,
    /// The stalled outputs whose own start didn't answer in time, not just
    /// one waiting behind another's ([`Controller::sync_outputs`]): they
    /// start last in a pass, so the others aren't kept waiting behind them.
    hung: BTreeSet<String>,
    /// The outputs whose listed devices refuse to open as if they were
    /// gone, or don't answer (S331).
    refused: BTreeMap<String, Refusal>,
    /// The outputs whose stream stalled and hasn't played five seconds
    /// since (S326).
    stall_trials: BTreeMap<String, StallTrial>,
    /// The outputs reported lost ([`BackendEvent::OutputLost`]) that
    /// haven't played since.
    lost: BTreeSet<String>,
    /// The outputs that ran away (S347).
    runaway: RunawayRetry,
    /// What AirPlay receivers with a screen show of the playing track.
    track_info: TrackInfo,
    /// The source track info last followed, as it looks to track info.
    track_source: Option<(SourceId, TrackSource)>,
    /// Whether a quit of the captured app stops the session or moves it to
    /// the whole system (spec S227).
    quit_watch: SourceQuitWatch,
    /// When a session of several apps last looked for apps that started or
    /// ended their audio ([`MIX_FOLLOW_INTERVAL`]).
    mix_checked: Option<Instant>,
    /// The microphone calibration's way into every capture.
    calibration_tap: Arc<CalibrationTap>,
    /// The one local output a calibration lets be heard.
    calibration_solo: Option<String>,
    /// Where Windows' default output is read and moved while the whole
    /// system streams, and where its restore record is kept (S469); `None`
    /// where it isn't moved.
    default_output: Option<(Box<dyn DefaultEndpoints>, Box<dyn RecordStore>)>,
    default_switch: DefaultSwitch,
    /// Whether the default output gets no copy of the whole system (S473).
    holds_out_default_sink: bool,
    /// Set in a test copy (S475): it never moves the default output or an
    /// app's output and never writes an output's own level.
    leaves_system_outputs: bool,
    /// The endpoint a test copy captures the whole system from in place of
    /// the default output, by ID or name (S480).
    system_endpoint: Option<String>,
    /// Where one captured app's own output is moved to the silent endpoint,
    /// and where its restore record is kept (S471); `None` where it isn't.
    app_output: Option<AppOutput>,
    /// Asks again for what was missing at launch, and the processes listening
    /// to a microphone it was last asked for (S486).
    app_output_retry: Option<(AskAppOutput, Vec<u32>)>,
    app_redirect: AppRedirect,
    /// The apps listening to a microphone left out of a whole-system stream
    /// (S485), on the clock `calls_clock` starts, those that stayed on the
    /// silent endpoint, those whose pin Windows refuses or that have no
    /// output to pin to (S510).
    call_listeners: CallListeners,
    calls_clock: Instant,
    calls_stayed: Vec<String>,
    calls_refused: Vec<String>,
    /// Those on a cable nobody hears that couldn't be moved, said once (S523).
    calls_unheard: Vec<String>,
    /// Apps the user moved off their pin during the call (S509).
    calls_released: Vec<String>,
    /// Whether a call left out was sent to an output (S486, S487).
    calls_sent: bool,
    /// The output the user picked that each pinned call is on its way to, how
    /// often it was pinned there and when last, on the same clock (S486).
    calls_following: BTreeMap<String, (String, u32, f64)>,
    /// When each app left out was first found listening, by executable, on
    /// the clock `calls_clock` starts; infinite once it played as it listened
    /// (S480).
    listened_since: BTreeMap<String, f64>,
    /// The endpoints captured since each app was left out, and when it was
    /// first found gone from all of them, on the same clock; infinite while
    /// it is on one, minus infinity before (S480).
    calls_there: BTreeMap<String, (BTreeSet<String>, f64)>,
    /// The endpoints as listed for a running call, until the outputs change
    /// (S509).
    call_outputs: Option<Vec<Candidate>>,
    /// When the redirect last ran, and what it said once this stream.
    app_checked: Option<Instant>,
    app_said: Vec<&'static str>,
    /// Keeps S474's guard process running while a restore record is on disk.
    restore_guard: Option<Box<dyn FnMut() + Send>>,
    /// When the switch was last checked for a change it didn't make.
    default_checked: Option<Instant>,
    /// The zone volumes (S249), for the senders started later too.
    zone_volumes: ZoneVolumes,
    /// Sessions started so far, captures started again included: a
    /// calibration tells by it that its session went on.
    sessions_started: u64,
    /// Polls so far, the clock of `appeared`.
    polls: u64,
    /// Whether a listing of the outputs ever worked: the endpoints of the
    /// first are settled, so none of them is in `appeared`.
    listed_once: bool,
    /// The poll at which each endpoint listed after the first listing
    /// appeared, until a start of its output uses it up (S325).
    appeared: BTreeMap<String, u64>,
    /// The poll at which each output's link dropped while its endpoint
    /// stayed listed (a stall, a runaway or a stream that stopped by
    /// itself): its next start counts as fresh however late (S325). The mark
    /// outlives its ID leaving the list, so a device gone and back keeps it.
    relinked: BTreeMap<String, u64>,
    /// The outputs restarting once because their Bluetooth link was new
    /// when they started (S325).
    fresh_restarts: BTreeMap<String, FreshRestart<D::Renderer>>,
    /// Where the PC is in a sleep (S332).
    power: PowerState,
    /// Resume Playback After Sleep (S465).
    resume_after_sleep: bool,
    /// What the last sleep noted, until the wake decides (S465).
    wake_resume: Option<Pending>,
    /// Lasting sound, yielded and released AirPlay speakers (S481 to
    /// S483), on seconds since `on_demand_origin`.
    on_demand: OnDemand<String>,
    on_demand_origin: Instant,
    /// When the policy last took the capture's peak.
    on_demand_fed: Option<Instant>,
    /// The speakers last reported in [`BackendEvent::SpeakersTaken`].
    on_demand_taken: BTreeSet<String>,
}

impl<D: Driver> Controller<D> {
    fn on_demand_now(&self, now: Instant) -> Seconds {
        now.saturating_duration_since(self.on_demand_origin)
            .as_secs_f64()
    }

    /// The idle release the policy holds, `None` while it is off (S483).
    #[cfg(test)]
    pub fn release_minutes(&self) -> Option<u32> {
        self.on_demand.release_minutes()
    }

    /// Feeds the policy the speakers switched on, the AirPlay sender's
    /// takeover reports and the capture's peak in windows of
    /// [`on_demand::WINDOW`] since the last feed, and carries out what it
    /// decides (S481 to S483).
    fn feed_on_demand(&mut self, at: Instant) {
        let now = self.on_demand_now(at);
        let mut on: BTreeSet<String> = self
            .airplay
            .as_ref()
            .map(|airplay| airplay.enabled_ids().into_iter().collect())
            .unwrap_or_default();
        let cast_on = self.cast.as_ref().and_then(CastSpeakers::enabled_id);
        on.extend(cast_on);
        for id in self.on_demand.switched_on_keys() {
            if !on.contains(&id) {
                self.on_demand.switched_off(&id);
                if let Some(airplay) = self.airplay.as_mut() {
                    airplay.set_let_go(&id, false);
                }
            }
        }
        let plays = self.cast.as_ref().and_then(CastSpeakers::playing_id);
        for id in &on {
            let status = self.on_demand.status(id);
            // A Cast speaker that gave no answer came back by itself (S339).
            let back = plays.as_ref() == Some(id) && matches!(status, Some(Status::Waiting { .. }));
            if back || status.is_none() {
                self.on_demand.switched_on(id.clone());
            }
        }
        let mut actions = Vec::new();
        match self.cast.as_mut().and_then(CastSpeakers::take_waiting) {
            Some((id, true)) => self.on_demand.quiet_end(&id),
            Some((id, false)) => self.on_demand.taken(&id, now),
            None => {}
        }
        let takeovers = self
            .airplay
            .as_mut()
            .map(AirPlaySpeakers::take_takeovers)
            .unwrap_or_default();
        let answered = self
            .airplay
            .as_mut()
            .map(AirPlaySpeakers::take_answered)
            .unwrap_or_default();
        for (id, member) in &answered {
            self.on_demand.answered(id, member);
        }
        for (id, member, report) in takeovers {
            match report {
                TakeoverReport::ClosedByReceiver => {
                    self.on_demand.closed_by_receiver(&id, &member);
                }
                TakeoverReport::Taken { .. } => {
                    self.on_demand.taken(&id, now);
                    self.let_go(&id, true);
                }
                TakeoverReport::NoEvidence => {
                    let partner_plays = (self.airplay.as_ref())
                        .is_some_and(|airplay| airplay.partner_plays(&id, &member));
                    let action = self.on_demand.no_evidence(&id, &member, partner_plays, now);
                    actions.extend(action);
                }
            }
        }
        let fed = *self.on_demand_fed.get_or_insert(at);
        let windows = (at.saturating_duration_since(fed).as_secs_f64() / on_demand::WINDOW) as u32;
        // A poll inside one window keeps the peak and the start of the
        // window for the next poll.
        if windows > 0 {
            let peak = self
                .session
                .as_ref()
                .map_or(0.0, |session| session.ring.take_demand_peak());
            self.on_demand_fed = Some(if windows > 100 {
                at
            } else {
                fed + Duration::from_secs_f64(f64::from(windows) * on_demand::WINDOW)
            });
            actions.extend(self.on_demand.windows(peak, windows, now));
        }
        if let Some(cast) = self.cast.as_mut() {
            cast.set_quiet(!self.on_demand.playing_since_wake());
        }
        self.apply_on_demand(actions);
        let taken: BTreeSet<String> = self
            .on_demand
            .switched_on_keys()
            .into_iter()
            .filter(|id| matches!(self.on_demand.status(id), Some(Status::Waiting { .. })))
            .collect();
        if taken != self.on_demand_taken {
            self.on_demand_taken = taken.clone();
            self.pending
                .push(BackendEvent::SpeakersTaken { ids: taken });
        }
    }

    fn apply_on_demand(&mut self, actions: Vec<Action<String>>) {
        for action in actions {
            match action {
                Action::Release(id) => self.let_go(&id, true),
                // A speaker the sender still holds after a close starts
                // again from a removal, as a switch off and on does.
                Action::Start(id) => {
                    self.let_go(&id, true);
                    self.let_go(&id, false);
                }
                Action::Retry(member) => {
                    if let Some(airplay) = self.airplay.as_mut() {
                        airplay.retry_member(&member);
                    }
                }
            }
        }
    }

    /// Lets the speaker `id` go or takes it back, on the Cast side when it is
    /// the Cast speaker that is on, else on the AirPlay side.
    fn let_go(&mut self, id: &str, let_go: bool) {
        if let Some(cast) = self
            .cast
            .as_mut()
            .filter(|cast| cast.enabled_id().as_deref() == Some(id))
        {
            cast.set_let_go(let_go);
        } else if let Some(airplay) = self.airplay.as_mut() {
            airplay.set_let_go(id, let_go);
        }
    }

    /// A stopped backend over `driver`, with no output set, the equalizer
    /// off and the debug log off.
    pub fn with_driver(driver: D) -> Controller<D> {
        let power = PowerState {
            ran_from: Some((Instant::now(), driver.awake_clock())),
            ..PowerState::default()
        };
        Controller {
            driver,
            policy: OutputPolicy::new(AirPlay::Unavailable),
            network_hold_backs: (0.0, 0.0),
            present: Vec::new(),
            listing_ok: false,
            renew_owed: false,
            session: None,
            equalizer: EqSettings::default(),
            input_pairs: BTreeMap::new(),
            pending: Vec::new(),
            held_out_shown: Vec::new(),
            log: DebugLog::default(),
            names: BTreeMap::new(),
            setups: BTreeMap::new(),
            volume_moves: BTreeMap::new(),
            phone_holds: BTreeMap::new(),
            listing_error: None,
            sources_error: None,
            inputs_error: None,
            inputs_listed: Vec::new(),
            app_names: AppNames::default(),
            inputs_seen: BTreeMap::new(),
            inputs_left_behind: BTreeSet::new(),
            listing_notes: Vec::new(),
            last_status: None,
            last_levels: None,
            routing: RoutingState::default(),
            airplay: None,
            airplay_standby_marks: StoredStandby::default(),
            airplay_volumes: BTreeMap::new(),
            met: Some(BTreeSet::new()),
            feed: None,
            cast: None,
            starter: None,
            sender_restart: SenderRestart::default(),
            waiting_store: None,
            retiring: Vec::new(),
            next_start: None,
            switch_from: None,
            quit_watch: SourceQuitWatch::default(),
            mix_checked: None,
            device_volumes: device_volume::Followed::default(),
            local_volumes: LocalVolumeMemory::default(),
            level_saver: None,
            system_master: SystemMaster::default(),
            busy: BTreeMap::new(),
            unplayable: BTreeSet::new(),
            own_output_plays: false,
            new_default: None,
            heard_at: None,
            stalled: BTreeMap::new(),
            hung: BTreeSet::new(),
            refused: BTreeMap::new(),
            stall_trials: BTreeMap::new(),
            lost: BTreeSet::new(),
            runaway: RunawayRetry::default(),
            track_info: TrackInfo::default(),
            track_source: None,
            calibration_tap: Arc::new(CalibrationTap::new()),
            calibration_solo: None,
            default_output: None,
            default_switch: DefaultSwitch::default(),
            holds_out_default_sink: false,
            leaves_system_outputs: false,
            system_endpoint: None,
            app_output: None,
            app_output_retry: None,
            app_redirect: AppRedirect::default(),
            call_listeners: CallListeners::default(),
            calls_clock: Instant::now(),
            calls_stayed: Vec::new(),
            calls_refused: Vec::new(),
            calls_unheard: Vec::new(),
            calls_released: Vec::new(),
            calls_sent: false,
            calls_following: BTreeMap::new(),
            listened_since: BTreeMap::new(),
            calls_there: BTreeMap::new(),
            call_outputs: None,
            app_checked: None,
            app_said: Vec::new(),
            restore_guard: None,
            default_checked: None,
            zone_volumes: ZoneVolumes::default(),
            sessions_started: 0,
            polls: 0,
            listed_once: false,
            appeared: BTreeMap::new(),
            relinked: BTreeMap::new(),
            fresh_restarts: BTreeMap::new(),
            power,
            resume_after_sleep: false,
            wake_resume: None,
            on_demand: OnDemand::new(0.0),
            on_demand_origin: Instant::now(),
            on_demand_fed: None,
            on_demand_taken: BTreeSet::new(),
        }
    }

    /// Reads the playing track through `reader` for the AirPlay receivers
    /// that show it, while they play.
    pub fn set_track_reader(&mut self, reader: Box<dyn TrackReader>) {
        self.track_info.set_reader(reader);
    }

    /// What receivers show while no track counts, as the UI words it.
    pub fn set_receiver_labels(&mut self, labels: SharedLabels) {
        self.track_info.set_labels(labels);
    }

    /// Starts a new AirPlay sender through `starter` when the user retries
    /// after the one running stopped.
    #[cfg(test)]
    pub fn set_airplay_starter(&mut self, starter: SenderStarter) {
        self.starter = Some(starter);
    }

    /// Starts the AirPlay sender through `starter`, with the paired Apple
    /// TVs' credentials in `store`, and keeps `starter` to start a new one
    /// when the user retries. A sender that can't start, or whose discovery
    /// can't, is reported as [`BackendEvent::AirPlayStopped`], whose Retry
    /// tries again.
    pub fn start_airplay(&mut self, mut starter: SenderStarter, store: PairingStore) {
        let started = starter();
        self.starter = Some(starter);
        self.waiting_store = Some(store);
        match started {
            Some(started) => self.use_sender(started),
            None => {
                self.log
                    .log(|| "AirPlay: no sender runs; it is tried again in 10 s".to_owned());
                if self
                    .sender_restart
                    .failed(SenderStart::First, AIRPLAY_RESTART_POLLS)
                {
                    self.pending.push(BackendEvent::AirPlayStopped);
                }
            }
        }
    }

    /// Plays to AirPlay through `started`: the first sender, or one that
    /// replaces a sender that stopped. One whose discovery couldn't start
    /// lists nothing, so it counts as stopped, is reported and is tried
    /// again in 10 s.
    fn use_sender(&mut self, started: StartedSender) {
        let StartedSender {
            link,
            feed,
            browsing,
        } = started;
        match self.airplay.as_mut() {
            Some(airplay) => {
                airplay.replace_link(link);
                self.feed = feed;
            }
            None => {
                let store = self
                    .waiting_store
                    .take()
                    .unwrap_or_else(PairingStore::in_memory);
                self.set_airplay_with_pairings(link, feed, store);
            }
        }
        if !browsing {
            // Its notice is discovery's, below.
            self.sender_restart
                .failed(SenderStart::Due, AIRPLAY_RESTART_POLLS);
        }
        if !browsing && let Some(airplay) = self.airplay.as_mut() {
            airplay.discovery_unavailable(&mut self.pending);
        }
    }

    /// A sender that couldn't start is tried again once its 10 s are up; a
    /// failure then isn't told again (S101).
    fn restart_airplay_when_due(&mut self) {
        if !self.sender_restart.poll() {
            return;
        }
        self.log
            .log(|| "AirPlay: starting a sender again, 10 s after one couldn't".to_owned());
        if !self.restart_airplay(SenderStart::Due) {
            self.log
                .log(|| "AirPlay: no sender runs; it is tried again in 10 s".to_owned());
        }
    }

    /// Starts a new sender in place of none or one that stopped; one that
    /// can't start, or whose discovery can't, is dropped and tried again in
    /// 10 s, so a running capture restarts only for one that lists
    /// receivers. Returns whether one started.
    fn restart_airplay(&mut self, start: SenderStart) -> bool {
        self.sender_restart.cancel();
        let Some(started) = self
            .starter
            .as_mut()
            .and_then(|starter| starter())
            .filter(|started| started.browsing)
        else {
            if self.sender_restart.failed(start, AIRPLAY_RESTART_POLLS) {
                self.pending.push(BackendEvent::AirPlayStopped);
            }
            return false;
        };
        // A running capture feeds the old sender, or none: it starts again
        // with the new sender's feed (the capture can't swap it while it
        // runs). One waiting for its input device holds no feed and waits on;
        // its next try takes the new feed (S329).
        let source = self
            .session
            .as_ref()
            .filter(|session| !session.reopen.is_some_and(|reopen| reopen.away))
            .map(|session| session.source.clone());
        if source.is_some() {
            self.end_session();
        }
        self.use_sender(started);
        self.sync_airplay_rule();
        if let Some(source) = source
            && let Err(error) = self.begin_session(&source)
        {
            self.log.log(|| {
                format!("the capture couldn't start again after a sender restart: {error}")
            });
            self.airplay_streaming(false);
            self.pending.push(BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(error),
            });
        }
        self.pending.push(BackendEvent::AirPlayChanged);
        true
    }

    /// Sends what the backend does to `log`.
    /// Moves Windows' default output through `endpoints` while the whole
    /// system streams, with the restore record in `store`, after restoring
    /// what a record an earlier run left says (S469).
    pub fn set_default_switch(
        &mut self,
        endpoints: Box<dyn DefaultEndpoints>,
        store: Box<dyn RecordStore>,
    ) {
        if self.leaves_system_outputs {
            return;
        }
        self.default_output = Some((endpoints, store));
        self.restore_default_at_launch();
    }

    /// What a record an earlier run left says, put back before streaming (S469).
    fn restore_default_at_launch(&mut self) {
        let Some((endpoints, store)) = self.default_output.as_mut() else {
            return;
        };
        let lines = self
            .default_switch
            .restore_at_launch(endpoints.as_mut(), store.as_mut());
        self.system_master.check_soon();
        for line in lines {
            self.log.log(|| line);
        }
        self.put_back_stand_in();
    }

    /// Has a fold of the master saved by `saver` right after its write (S502).
    pub fn set_fold_saver(&mut self, saver: FoldSaver) {
        self.system_master.fold_saver = Some(saver);
    }

    /// Leaves Windows' default output, apps' outputs and the outputs' own
    /// levels as they are: a test copy (S475).
    pub fn leave_system_outputs(&mut self) {
        self.leaves_system_outputs = true;
        self.system_endpoint = std::env::var("AUDIOSYNC_SYSTEM_ENDPOINT").ok();
    }

    /// The driver's own seam for [`Self::set_default_switch`], if it has one.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "only the PipeWire driver keeps one")
    )]
    pub fn driver_default_endpoints(&self) -> Option<Box<dyn DefaultEndpoints>> {
        self.driver.default_endpoints()
    }

    /// Holds the default output out of a whole-system stream, where the
    /// host can't move it (S473).
    #[cfg_attr(
        not(any(test, target_os = "linux")),
        expect(dead_code, reason = "only Linux can't move the default")
    )]
    pub fn hold_out_default_sink(&mut self) {
        self.holds_out_default_sink = true;
    }

    /// Moves a captured app's own output through `endpoints` while it
    /// streams, with the restore record in `store`, after restoring what a
    /// record an earlier run left says (S471).
    pub fn set_app_output(
        &mut self,
        endpoints: Box<dyn AppEndpoints>,
        store: Box<dyn AppRecordStore>,
    ) {
        if self.leaves_system_outputs {
            return;
        }
        self.app_output = Some((endpoints, store));
        self.restore_apps_at_launch();
    }

    /// Has `ask` asked for the per-app interface once more for each call,
    /// since it was missing at launch (S486).
    pub fn set_app_output_retry(&mut self, ask: AskAppOutput) {
        self.app_output_retry = Some((ask, Vec::new()));
    }

    /// What a record an earlier run left says, put back before streaming (S471).
    fn restore_apps_at_launch(&mut self) {
        let Some((mut endpoints, mut store)) = self.app_output.take() else {
            return;
        };
        let running = match store.load() {
            Ok(Some(record)) => self.recorded_running(&record),
            _ => Vec::new(),
        };
        let lines =
            self.app_redirect
                .restore_at_launch(endpoints.as_mut(), store.as_mut(), &running);
        for line in lines {
            self.log.log(|| line);
        }
        self.app_output = Some((endpoints, store));
    }

    /// Calls `keep` on every poll while a restore record of S469 or S471 is
    /// on disk, so S474's guard runs.
    pub fn set_restore_guard(&mut self, keep: Box<dyn FnMut() + Send>) {
        self.restore_guard = Some(keep);
    }

    /// For S474's guard: puts the recorded apps back once one runs and drops
    /// an uninstalled one; true while one is still worth waiting for.
    pub fn retry_recorded_apps(&mut self) -> bool {
        // Taken before the look: Windows' notice wakes the guard only when
        // none is waiting.
        self.driver.new_audio_sessions();
        let Some(record) = self.app_redirect.record() else {
            return false;
        };
        let opened = self.driver.processes().is_ok_and(|table| {
            let mut recorded = record.apps.iter().chain(&record.calls);
            recorded.any(|app| table.running(&app.exe).next().is_some() || app.uninstalled())
        });
        if opened {
            self.restore_apps("");
        }
        self.app_redirect.record().is_some_and(|record| {
            let mut recorded = record.apps.iter().chain(&record.calls);
            recorded.any(|app| app.awaited())
        })
    }

    /// The running processes of each executable `record` holds, those with
    /// an audio session first.
    fn recorded_running(&mut self, record: &AppRecord) -> Vec<Process> {
        let Ok(table) = self.driver.processes() else {
            return Vec::new();
        };
        let path = self.driver.app_path_reader();
        let sessions: Vec<u32> = self
            .driver
            .endpoint_audio()
            .map(|audio| {
                audio
                    .into_iter()
                    .flat_map(|endpoint| endpoint.active_pids)
                    .collect()
            })
            .unwrap_or_default();
        let mut running: Vec<Process> = record
            .apps
            .iter()
            .chain(
                record
                    .calls
                    .iter()
                    .filter(|app| !self.call_listeners.left_out().any(|out| *out == app.exe)),
            )
            .flat_map(|app| {
                table.running(&app.exe).map(|pid| Process {
                    pid,
                    exe: app.exe.clone(),
                    path: path(pid).unwrap_or_default(),
                })
            })
            .collect();
        running.sort_by_key(|process| !sessions.contains(&process.pid));
        running
    }

    /// Logs a line once per stream under `key`.
    fn say_once(&mut self, key: &'static str, line: impl FnOnce() -> String) {
        if !self.app_said.contains(&key) {
            self.app_said.push(key);
            self.log.log(line);
        }
    }

    /// Moves the captured app's own output while one app streams to an
    /// output, and otherwise puts back what the record holds (S471); every
    /// [`ROUTING_INTERVAL`], or at once with `now`. An app that isn't
    /// running is put back once it runs again.
    fn sync_app_output(&mut self, now: bool) {
        if self.app_output.is_none() {
            return;
        }
        let due = now
            || self
                .app_checked
                .is_none_or(|at| at.elapsed() >= ROUTING_INTERVAL);
        let plays = self.has_speaker();
        let root = self
            .session
            .as_ref()
            .and_then(|session| match &session.target {
                CaptureTarget::Loopback(activation)
                    if activation.mode == LoopbackMode::IncludeTree && plays =>
                {
                    Some(activation.target_pid)
                }
                _ => None,
            });
        if root.is_none() {
            self.app_said.clear();
            // The app's own sound comes back only after every output faded
            // and the found levels are back (S186, S491).
            if !self.retiring.is_empty() {
                self.app_checked = None;
                return;
            }
        }
        // Apps pinned for a call are put back when they rejoin (S486).
        let moved = self
            .app_redirect
            .record()
            .is_some_and(|record| !record.apps.is_empty());
        if !due || (root.is_none() && !moved) {
            return;
        }
        self.app_checked = Some(Instant::now());
        match root {
            Some(root) if !self.app_said.contains(&"gone") => self.redirect_app(root),
            Some(_) => {}
            None => self.restore_apps(""),
        }
    }

    fn restore_apps(&mut self, why: &str) {
        let Some(record) = self.app_redirect.record().cloned() else {
            return;
        };
        let running = self.recorded_running(&record);
        let Some((endpoints, store)) = self.app_output.as_mut() else {
            return;
        };
        let lines = self
            .app_redirect
            .restore(endpoints.as_mut(), store.as_mut(), &running);
        for line in lines {
            self.log.log(|| format!("{why}{line}"));
        }
    }

    fn put_back_stale(&mut self, silent: &str) {
        let Some(record) = self.app_redirect.record().cloned() else {
            return;
        };
        let running = self.recorded_running(&record);
        let Some((endpoints, store)) = self.app_output.as_mut() else {
            return;
        };
        let lines =
            self.app_redirect
                .put_back_stale(endpoints.as_mut(), store.as_mut(), silent, &running);
        for line in lines {
            self.log.log(|| line);
        }
    }

    fn redirect_app(&mut self, root: u32) {
        let chosen = self.policy.enabled_ids();
        let silent = self
            .default_output
            .as_mut()
            .and_then(|(endpoints, _)| endpoints.endpoints().ok())
            .and_then(|listed| self.default_switch.silent(&listed, &chosen));
        if let Some(recorded) = self.app_redirect.stale_silent(silent.as_deref()) {
            self.say_once("changed", || {
                format!(
                    "app output: the silent endpoint {recorded} is gone or no longer the one \
                     picked, so the apps moved there are put back"
                )
            });
            match silent.as_deref() {
                Some(current) => self.put_back_stale(current),
                None => {
                    self.restore_apps("");
                    if self.app_redirect.record().is_some() {
                        return;
                    }
                }
            }
        }
        let Some(silent) = silent else {
            self.say_once("none", || {
                "app output: not moved, no silent endpoint, so the app plays on the PC too"
                    .to_owned()
            });
            return;
        };
        let (Ok(table), Ok(audio)) = (self.driver.processes(), self.driver.endpoint_audio()) else {
            return;
        };
        let moved: Vec<String> = self
            .app_redirect
            .record()
            .map(|record| record.apps.iter().map(|app| app.exe.clone()).collect())
            .unwrap_or_default();
        let path = self.driver.app_path_reader();
        let playing: Vec<Process> = table
            .tree(root)
            .into_iter()
            .filter(|pid| {
                audio
                    .iter()
                    .any(|endpoint| endpoint.active_pids.contains(pid))
            })
            .filter_map(|pid| {
                Some(Process {
                    pid,
                    exe: table.get(pid)?.executable.clone(),
                    path: path(pid).unwrap_or_default(),
                })
            })
            .collect();
        // Windows keeps the choice per executable, so a helper running
        // another executable (a shared web view host) would move every app
        // that uses it.
        let own = table.get(root).map(|entry| entry.executable.clone());
        // Nothing captures the app the source switched away from any more.
        if let (Some(exe), Some(record)) = (&own, self.app_redirect.record().cloned()) {
            let own = Process {
                pid: root,
                exe: exe.clone(),
                path: path(root).unwrap_or_default(),
            };
            // Windows refuses a process with no audio session.
            let mut running = self.recorded_running(&record);
            running.retain(|process| {
                audio
                    .iter()
                    .any(|endpoint| endpoint.active_pids.contains(&process.pid))
            });
            if let Some((endpoints, store)) = self.app_output.as_mut() {
                let (endpoints, store) = (endpoints.as_mut(), store.as_mut());
                let redirect = &mut self.app_redirect;
                let lines = redirect.put_back_others(endpoints, store, &own, &running);
                for line in lines {
                    self.log.log(|| line);
                }
            }
        }
        // The move reaches every process of the executable, and one outside
        // the captured tree would then play nowhere.
        let tree = table.tree(root);
        let elsewhere = own.as_ref().and_then(|own| {
            audio
                .iter()
                .flat_map(|endpoint| &endpoint.active_pids)
                .find(|&&pid| {
                    !tree.contains(&pid)
                        && table
                            .get(pid)
                            .is_some_and(|entry| entry.executable.eq_ignore_ascii_case(own))
                })
                .map(|&pid| (own.clone(), pid))
        });
        if let Some((exe, pid)) = elsewhere {
            self.say_once("elsewhere", || {
                format!(
                    "app output: {exe} isn't moved, process {pid} runs it outside the captured app"
                )
            });
            self.restore_apps("");
            return;
        }
        let (playing, shared): (Vec<Process>, Vec<Process>) =
            playing.into_iter().partition(|process| {
                own.as_ref()
                    .is_some_and(|own| own.eq_ignore_ascii_case(&process.exe))
            });
        // A paused app moves too, so its first note plays where nobody
        // listens; Windows refuses a process with no audio session at all.
        let idle_root = own
            .filter(|_| !playing.iter().any(|process| process.pid == root))
            .map(|exe| Process {
                pid: root,
                exe,
                path: path(root).unwrap_or_default(),
            });
        if let Some(helper) = shared.first() {
            let exe = helper.exe.clone();
            self.say_once("shared", || {
                format!("app output: {exe} isn't moved, it isn't the app's own executable")
            });
        }
        let stuck = playing.iter().find_map(|process| {
            let endpoint = audio.iter().find(|endpoint| {
                endpoint.id != silent && endpoint.active_pids.contains(&process.pid)
            })?;
            moved
                .contains(&process.exe)
                .then(|| (process.exe.clone(), endpoint.id.clone()))
        });
        if let Some((exe, endpoint)) = stuck {
            self.say_once("stuck", || {
                format!(
                    "app output: {exe} still plays on {endpoint}; its playback may need a \
                     restart to move"
                )
            });
        }
        let Some((endpoints, store)) = self.app_output.as_mut() else {
            return;
        };
        let lines =
            self.app_redirect
                .redirect(endpoints.as_mut(), store.as_mut(), &silent, &playing);
        let idle_lines = idle_root.map(|root| {
            let lines = self.app_redirect.redirect(
                endpoints.as_mut(),
                store.as_mut(),
                &silent,
                std::slice::from_ref(&root),
            );
            let moved = self
                .app_redirect
                .record()
                .is_some_and(|record| record.apps.iter().any(|app| app.exe == root.exe));
            (lines, moved)
        });
        for line in lines {
            self.log.log(|| line);
        }
        // Refused until the app opens a session: said once, not every check.
        if let Some((lines, moved)) = idle_lines {
            for line in lines {
                if moved {
                    self.log.log(|| line);
                } else {
                    self.say_once("idle", || line);
                }
            }
        }
    }

    /// Asks again for the per-app interface that was missing at launch, once
    /// for each process that starts to listen to a microphone (S486).
    fn ask_for_app_output_again(&mut self) {
        if !moves_default(self.running_source().as_ref()) && !self.default_switch.switched() {
            return;
        }
        let Some((ask, asked_for)) = self.app_output_retry.as_mut() else {
            return;
        };
        let (Ok(table), Ok(mut listening)) =
            (self.driver.processes(), self.driver.listening_pids())
        else {
            return;
        };
        let own = table.tree(self.driver.own_pid());
        listening.retain(|pid| !own.contains(pid));
        let new_call = listening.iter().any(|pid| !asked_for.contains(pid));
        *asked_for = listening;
        if new_call && let Some((endpoints, store)) = ask() {
            self.app_output_retry = None;
            self.set_app_output(endpoints, store);
        }
    }

    /// Leaves an app listening to a microphone out of a whole-system stream
    /// while S469's switch holds, by pinning its output to the default the
    /// switch recorded, or while S470's rule holds instead or the computer
    /// still plays by itself (S162), where the capture alone leaves it out,
    /// and puts it back when the core says it rejoins (S485, S486).
    fn sync_call_listeners(&mut self) {
        self.ask_for_app_output_again();
        let whole_system = self.default_switch.holds_out_default()
            || (moves_default(self.running_source().as_ref()) && !self.default_switch.switched())
            || (self.default_switch.switched()
                && (self.app_output.is_some() || self.driver.targets_streams()));
        let pinned = self
            .app_redirect
            .record()
            .is_some_and(|record| !record.calls.is_empty());
        if !whole_system && self.call_listeners.left_out().next().is_none() && !pinned {
            return;
        }
        let Ok(table) = self.driver.processes() else {
            return;
        };
        let own = table.tree(self.driver.own_pid());
        let exe = |pid: &u32| {
            (!own.contains(pid))
                .then(|| table.get(*pid).map(|entry| entry.executable.clone()))
                .flatten()
        };
        let listeners = |pids: Vec<u32>| -> Vec<String> {
            let mut apps: Vec<String> = pids.iter().filter_map(exe).collect();
            apps.sort();
            apps.dedup();
            apps
        };
        let mut listening = if whole_system {
            listeners(self.driver.listening_pids().unwrap_or_default())
        } else {
            Vec::new()
        };
        let audio = self.driver.endpoint_audio().unwrap_or_default();
        let silent = self
            .default_switch
            .record()
            .map(|record| record.silent.clone());
        let on_silent: Vec<String> = audio
            .iter()
            .filter(|endpoint| Some(&endpoint.id) == silent.as_ref())
            .flat_map(|endpoint| endpoint.active_pids.iter().filter_map(exe))
            .collect();
        let now = self.calls_clock.elapsed().as_secs_f64();
        // Read again before an app rejoins: a call may have begun while the
        // outputs were read (S485).
        let quiet = |out: &str| !listening.iter().any(|app| app == out);
        let rejoining = self.call_listeners.left_out().any(quiet);
        if whole_system
            && rejoining
            && let Ok(pids) = self.driver.listening_pids()
        {
            listening = listeners(pids);
        }
        let actions = self.call_listeners.update(
            Facts {
                whole_system,
                listening: &listening,
                on_silent: &on_silent,
            },
            now,
        );
        let returned = self.default_switch.record().is_none();
        if !returned {
            // Each pin is the switch's own again.
            self.calls_following.clear();
        }
        let default = match self.default_output.as_mut() {
            Some((endpoints, _)) if returned && self.calls_sent => {
                endpoints.default_id(Role::Console).ok().flatten()
            }
            _ => None,
        };
        // As without AudioSync, a call then follows the default.
        let picked_another = default
            .as_ref()
            .is_some_and(|default| self.default_switch.picked(default));
        // A pin the rule no longer holds (an earlier run's, or one whose app
        // quit before it rejoined) is put back once the app runs.
        let leftover: Vec<String> = self
            .app_redirect
            .record()
            .map(|record| {
                record
                    .calls
                    .iter()
                    .map(|app| app.exe.clone())
                    .filter(|exe| {
                        picked_another
                            || self.calls_following.contains_key(exe)
                            || !self.call_listeners.left_out().any(|out| out == exe)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let sessions: Vec<u32> = audio
            .iter()
            .flat_map(|endpoint| endpoint.active_pids.iter().copied())
            .collect();
        let path = self.driver.app_path_reader();
        let running = |exe: &str| -> Vec<Process> {
            let mut running: Vec<Process> = table
                .running(exe)
                .map(|pid| Process {
                    pid,
                    exe: exe.to_owned(),
                    path: path(pid).unwrap_or_default(),
                })
                .collect();
            running.sort_by_key(|process| !sessions.contains(&process.pid));
            running
        };
        let pids = |exe: &str| -> Vec<u32> { table.running(exe).collect() };
        let mut lines = Vec::new();
        for action in actions {
            match action {
                ListenerAction::LeaveOut(exe) => {
                    lines.push(format!("call: {exe} listens to a microphone, left out"));
                }
                ListenerAction::Stayed(exe) => {
                    lines.push(format!(
                        "call: {exe} still plays on the silent endpoint after its move, so it \
                         stays in the stream"
                    ));
                    self.calls_stayed.push(exe);
                }
                ListenerAction::Rejoin(exe) => {
                    self.calls_stayed.retain(|stayed| *stayed != exe);
                    self.calls_refused.retain(|refused| *refused != exe);
                    self.calls_unheard.retain(|unheard| *unheard != exe);
                    self.calls_released.retain(|released| *released != exe);
                    self.calls_following.remove(&exe);
                    // Not checked in this pass: its stream is still moving
                    // back and would be captured twice.
                    self.routing.default_moved_until = Some(Instant::now() + START_ROUTING_WINDOW);
                    lines.push(format!("call: {exe} rejoins the stream"));
                    match self.app_output.as_mut() {
                        Some((endpoints, store)) => lines.extend(self.app_redirect.unpin(
                            endpoints.as_mut(),
                            store.as_mut(),
                            &exe,
                            &running(&exe),
                        )),
                        None => self.driver.target_streams(&pids(&exe), None),
                    }
                }
            }
        }
        if !self.default_switch.switched() {
            // Nothing is pinned now, so no refusal keeps a call in the stream.
            self.calls_refused.clear();
        }
        // Before the pins below, so no moved stream is captured on its way.
        self.leave_out_of_capture(&self.left_out_pids(&table));
        if let Some((endpoints, store)) = self.app_output.as_mut() {
            for exe in leftover {
                let mut running = running(&exe);
                running.retain(|process| sessions.contains(&process.pid));
                let Some(process) = running.first() else {
                    continue;
                };
                let (endpoints, store) = (endpoints.as_mut(), store.as_mut());
                let in_call = self.call_listeners.left_out().any(|out| out == exe);
                if in_call && default.is_none() {
                    // It couldn't be read, so where the call belongs is unknown.
                    continue;
                }
                let picked = default
                    .as_ref()
                    .filter(|_| in_call && self.app_redirect.followed_default(&exe));
                if let Some(picked) = picked {
                    let (tries, since) = match self.calls_following.get(&exe) {
                        Some((to, tries, since)) if to == picked => (*tries, *since),
                        _ => (0, f64::NEG_INFINITY),
                    };
                    if now - since < FOLLOWS_WITHIN {
                        continue;
                    }
                    let playing = |endpoint: &&EndpointAudio| {
                        let mut pids = endpoint.active_pids.iter();
                        pids.any(|pid| running.iter().any(|process| process.pid == *pid))
                    };
                    let arrived =
                        tries > 0 && audio.iter().filter(playing).all(|on| on.id == *picked);
                    if !arrived && tries < FOLLOW_TRIES {
                        if let Some(said) = self.app_redirect.release(endpoints, store, process, "")
                        {
                            lines.extend(said);
                            self.calls_released.push(exe);
                            continue;
                        }
                        // Clearing a pin this soon after the default moved moves no
                        // playing sound, a new pin does; a second or so later both do.
                        if tries > 0 {
                            lines.extend(self.app_redirect.unpin(endpoints, store, &exe, &running));
                        }
                        let process = std::slice::from_ref(process);
                        lines.extend(self.app_redirect.pin(endpoints, store, picked, process));
                        let following = (picked.clone(), tries + 1, now);
                        self.calls_following.insert(exe, following);
                        continue;
                    }
                }
                self.calls_following.remove(&exe);
                lines.extend(self.app_redirect.unpin(endpoints, store, &exe, &running));
            }
        } else if picked_another {
            for exe in self.call_listeners.left_out() {
                self.driver.target_streams(&pids(exe), None);
            }
        }
        // Listed again once a device change woke the poll, so a call follows
        // its output out of the active list (S509, S511).
        if self.call_listeners.left_out().next().is_none() {
            self.call_outputs = None;
            self.calls_sent = false;
        } else if self.call_outputs.is_none()
            && let Some((endpoints, _)) = self.default_output.as_mut()
        {
            self.call_outputs = endpoints.endpoints().ok();
        }
        let listed = self.call_outputs.as_deref();
        let target = match self.default_output.as_mut() {
            _ if self.call_listeners.left_out().next().is_none() => None,
            Some((endpoints, _)) => {
                let on = self.policy.enabled_ids();
                self.default_switch
                    .call_target(endpoints.as_mut(), listed, &on)
            }
            None => self
                .default_switch
                .record()
                .map(|record| record.console.clone()),
        };
        if self.default_switch.record().is_none() {
            lines.extend(self.pin_off_the_cable(&audio, running));
            for line in lines {
                self.log.log(|| line);
            }
            return;
        }
        self.calls_sent |= target.is_some();
        let audible: Option<Vec<String>> = listed.map(|listed| {
            let heard = listed
                .iter()
                .filter(|output| Some(&output.id) != silent.as_ref());
            heard.map(|output| render_interface(&output.id)).collect()
        });
        let mut acted = Vec::new();
        let mut refused = Vec::new();
        let in_stream = self.calls_refused.clone();
        for exe in self.call_listeners.left_out() {
            let done = |list: &[String]| list.iter().any(|app| app == exe);
            if done(&self.calls_stayed) {
                continue;
            }
            // Windows refuses an app with no audio session, so the pin
            // waits until the app plays.
            let process = || {
                running(exe)
                    .into_iter()
                    .find(|process| sessions.contains(&process.pid))
            };
            let lost = done(&on_silent)
                && match (self.app_output.as_mut(), &audible, process()) {
                    (Some((endpoints, _)), Some(audible), Some(process)) => {
                        self.app_redirect
                            .lost(endpoints.as_mut(), &process, audible)
                    }
                    _ => false,
                };
            if lost {
                self.calls_released.retain(|released| released != exe);
            } else if done(&self.calls_released) {
                continue;
            }
            let Some(target) = target.as_deref() else {
                // The pinned output left and none can take its place, so
                // the call is heard in the stream until one is active.
                refused.push((
                    exe.to_owned(),
                    Vec::new(),
                    format!("call: no output is active to pin {exe} to, so it stays in the stream"),
                ));
                continue;
            };
            let Some((endpoints, store)) = self.app_output.as_mut() else {
                // The driver skips the streams it already moved.
                self.driver.target_streams(&pids(exe), Some(target));
                self.calls_refused.retain(|refused| refused != exe);
                continue;
            };
            let Some(process) = process() else {
                continue;
            };
            if self.app_redirect.pinned_to(exe, target) {
                self.calls_refused.retain(|refused| refused != exe);
                continue;
            }
            if let Some(said) = self.app_redirect.release(
                endpoints.as_mut(),
                store.as_mut(),
                &process,
                silent.as_deref().unwrap_or_default(),
            ) {
                lines.extend(said);
                self.calls_refused.retain(|refused| refused != exe);
                self.calls_released.push(exe.to_owned());
                continue;
            }
            let said = self.app_redirect.pin(
                endpoints.as_mut(),
                store.as_mut(),
                target,
                std::slice::from_ref(&process),
            );
            if self.app_redirect.pinned_to(exe, target) {
                lines.extend(said);
                self.calls_refused.retain(|refused| refused != exe);
                acted.push(exe.to_owned());
            } else {
                // Not stayed: the call is heard in the stream while the pin
                // is tried again at each poll (S510).
                refused.push((
                    exe.to_owned(),
                    said,
                    format!(
                        "call: {exe}'s pin was refused, so it stays in the stream and the pin \
                         is tried again at each poll"
                    ),
                ));
            }
        }
        for exe in acted {
            self.call_listeners.acted(&exe, now);
            // It may be gone from there at the first look (S480).
            if let Some(silent) = silent.as_ref().filter(|_| on_silent.contains(&exe)) {
                let there = (BTreeSet::from([silent.clone()]), f64::INFINITY);
                self.calls_there.insert(exe, there);
            }
        }
        for (exe, said, why) in refused {
            if !self.calls_refused.contains(&exe) {
                lines.extend(said);
                lines.push(why);
                self.calls_refused.push(exe.clone());
            }
            self.call_listeners.refused(&exe);
        }
        if self.calls_refused != in_stream {
            self.leave_out_of_capture(&self.left_out_pids(&table));
        }
        for line in lines {
            self.log.log(|| line);
        }
    }

    /// Pins each call that plays on a cable that is the default output
    /// without the switch, where nobody hears it, to one that sounds (S523).
    fn pin_off_the_cable(
        &mut self,
        audio: &[EndpointAudio],
        running: impl Fn(&str) -> Vec<Process>,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        let (Some((endpoints, store)), Some(listed)) =
            (self.app_output.as_mut(), self.call_outputs.as_deref())
        else {
            return lines;
        };
        let target = heard_instead(listed, &self.policy.enabled_ids());
        let for_calls = listed
            .iter()
            .any(|output| output.communications && target == Some(output.id.as_str()));
        let active: Vec<String> = listed
            .iter()
            .map(|output| render_interface(&output.id))
            .collect();
        for exe in self.call_listeners.left_out() {
            let running = running(exe);
            let pids: Vec<u32> = running.iter().map(|process| process.pid).collect();
            let unheard = |id: &str| {
                let mut outputs = listed.iter();
                outputs.any(|output| output.id == id && output.swallows(&pids))
            };
            let cable = audio
                .iter()
                .find(|endpoint| endpoint.is_default && unheard(&endpoint.id));
            let (Some(cable), Some(process)) = (cable, running.first()) else {
                continue;
            };
            let pinned = self
                .app_redirect
                .record()
                .is_some_and(|record| record.calls.iter().any(|app| app.exe == *exe));
            if cable.active_pids.iter().any(|pid| pids.contains(pid)) {
                self.app_redirect.lost(endpoints.as_mut(), process, &active);
            } else if !for_calls || !pinned {
                continue;
            } else if let Some(said) =
                self.app_redirect
                    .release(endpoints.as_mut(), store.as_mut(), process, &cable.id)
            {
                lines.extend(said);
                continue;
            }
            let said = match target {
                Some(target) if self.app_redirect.pinned_to(exe, target) => continue,
                Some(target) => self.app_redirect.pin(
                    endpoints.as_mut(),
                    store.as_mut(),
                    target,
                    std::slice::from_ref(process),
                ),
                None => vec![format!(
                    "call: {exe} plays on a virtual cable that is the default output, and nobody \
                     hears it: no other output is on or used for calls"
                )],
            };
            if target.is_some_and(|target| self.app_redirect.pinned_to(exe, target)) {
                self.default_switch.sent_off(cable.id.clone());
                self.calls_sent = true;
                lines.extend(said);
            } else if !self.calls_unheard.iter().any(|told| told == exe) {
                self.calls_unheard.push(exe.to_owned());
                lines.extend(said);
            }
        }
        lines
    }

    /// The processes of the apps a call leaves out of the stream, without
    /// those that stayed in it (S485) or whose pin is refused (S510).
    fn left_out_pids(&self, table: &ProcessTable) -> Vec<u32> {
        self.call_listeners
            .left_out()
            .filter(|exe| !self.calls_stayed.iter().any(|stayed| stayed == exe))
            .filter(|exe| !self.calls_refused.iter().any(|refused| refused == exe))
            .flat_map(|exe| table.running(exe))
            .collect()
    }

    /// Takes processes `pids` out of the running capture at once, not at the
    /// next routing check (S486, S487).
    fn leave_out_of_capture(&mut self, pids: &[u32]) {
        if let Some(capture) = self
            .session
            .as_mut()
            .and_then(|session| session.capture.as_mut())
        {
            capture.leave_out(pids);
        }
        let players =
            |route: &SystemRoute| route.players.iter().flatten().any(|pid| pids.contains(pid));
        if let Some(mut route) = self.routing.route.clone()
            && (route.apps.iter().any(|pid| pids.contains(pid)) || players(&route))
        {
            route.apps.retain(|pid| !pids.contains(pid));
            if let Some(players) = route.players.as_mut() {
                players.retain(|pid| !pids.contains(pid));
            }
            self.route_system(Some(route));
        }
        // A call that plays on the endpoint captured is left out of it now
        // (S480), not at the next check of where apps play.
        if self.routing.left_out != pids {
            self.routing.left_out = pids.to_vec();
            self.check_routing_as(Instant::now(), false);
        }
    }

    /// Whether the speakers have taken over from the computer's own output
    /// (S162, S469).
    fn has_speaker(&self) -> bool {
        !self.own_output_plays && self.can_be_heard()
    }

    /// Whether a speaker is on that can be heard, as far as is known: none
    /// whose device refuses or is busy, and no network speaker in trouble.
    fn can_be_heard(&self) -> bool {
        let local = |id: &str| self.can_play_on(id);
        self.policy.enabled_ids().into_iter().any(local)
            || self
                .airplay
                .as_ref()
                .is_some_and(AirPlaySpeakers::can_be_heard)
            || self.cast.as_ref().is_some_and(CastSpeakers::can_be_heard)
    }

    /// Whether local output `id` can be heard, as far as is known.
    fn can_play_on(&self, id: &str) -> bool {
        self.present.iter().any(|endpoint| endpoint.id == id)
            && !self.busy.contains_key(id)
            && !self.unplayable.contains(id)
    }

    /// Whether a speaker is heard by now, while the computer still plays by
    /// itself: a local one once its device has started, or where the original
    /// plays already (S470), a Cast one as it plays, an AirPlay one L later
    /// (S162).
    fn is_heard(&mut self) -> bool {
        let held_out = self.held_out();
        let original = |id: &str| held_out.iter().any(|held| held == id);
        let local = |id: &str| self.can_play_on(id) && (self.is_playing(id) || original(id));
        if self.policy.enabled_ids().into_iter().any(local)
            || self
                .cast
                .as_ref()
                .is_some_and(|cast| cast.playing_id().is_some())
        {
            return true;
        }
        let plays = |airplay: &AirPlaySpeakers| !airplay.playing().is_empty();
        if !self.airplay.as_ref().is_some_and(plays) {
            self.heard_at = None;
            return false;
        }
        let now = self.driver.awake_clock();
        let wait = self.policy.network_latency_ms().unwrap_or_default();
        let due = now + Duration::from_secs_f64(wait / 1000.0);
        let due = self.heard_at.map_or(due, |before| before.min(due));
        self.heard_at = Some(due);
        now >= due
    }

    /// A speaker is switched on: the master and the default follow before its
    /// first row and its first sound (S502, S503). The default stays while the
    /// computer still plays by itself (S469).
    fn take_over_default(&mut self) {
        if self.can_be_heard()
            && let Some(source) = self.running_source()
        {
            self.sync_default_output(moves_default(Some(&source)));
            self.sync_master(true);
        }
    }

    /// After [`Self::take_over_default`] for a network speaker: the copy it
    /// stopped starts again when the default couldn't go back (S524).
    fn start_copies_again(&mut self) {
        let failures = self.sync_outputs();
        self.report_failures(failures);
    }

    /// Starts, checks or ends the default output's switch for a stream that
    /// is of the whole system or not (S469); one that plays to no output
    /// counts as not, since moving the default would silence the PC. The
    /// check runs every [`ROUTING_INTERVAL`].
    fn sync_default_output(&mut self, streams_system: bool) {
        let whole_system = streams_system && self.has_speaker();
        let fading = !self.retiring.is_empty();
        let Some((mut endpoints, mut store)) = self.default_output.take() else {
            return;
        };
        // Out of the controller while the mirror's start uses it.
        let mut switch = std::mem::take(&mut self.default_switch);
        if !whole_system {
            // The next stream moves the default off that output itself (S469).
            self.new_default = None;
        }
        let chosen: Vec<String> = self
            .policy
            .enabled_ids()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let chosen: Vec<&str> = chosen.iter().map(String::as_str).collect();
        let due = self
            .default_checked
            .is_none_or(|at| at.elapsed() >= ROUTING_INTERVAL);
        let lines = if !whole_system && fading {
            // The PC's own sound comes back only after every output faded
            // and the found levels are back (S186, S491).
            Vec::new()
        } else if !whole_system {
            // A stream left with no output keeps a fallback: a default the
            // user moved meanwhile stays theirs (S469).
            let keep = streams_system && switch.holds_out_default();
            switch.restore(endpoints.as_mut(), store.as_mut(), keep)
        } else if !switch.engaged() {
            self.default_checked = Some(Instant::now());
            switch.engage(
                endpoints.as_mut(),
                store.as_mut(),
                &mut Starting(self),
                &chosen,
            )
        } else if due {
            self.default_checked = Some(Instant::now());
            let silent = switch.pair().map(|(_, silent)| silent.to_owned());
            let lines = switch.check(
                endpoints.as_mut(),
                store.as_mut(),
                &mut Starting(self),
                &chosen,
            );
            if let Some(silent) = silent.filter(|_| !switch.switched()) {
                self.hold_out_given_back(endpoints.as_mut(), &silent);
            }
            lines
        } else {
            Vec::new()
        };
        self.default_output = Some((endpoints, store));
        self.default_switch = switch;
        if !lines.is_empty() {
            self.system_master.check_soon();
        }
        for line in lines {
            self.log.log(|| line);
        }
        self.put_back_stand_in();
    }

    /// The outputs that get no copy, since the original plays there
    /// (S470): for one app on Windows every output the app plays on, and
    /// the default output while the whole system streams unswitched (S473).
    fn held_out(&self) -> Vec<String> {
        let apps = self
            .session
            .as_ref()
            .is_some_and(|session| match &session.target {
                CaptureTarget::Loopback(activation) => activation.mode == LoopbackMode::IncludeTree,
                CaptureTarget::Mix(_) => true,
                CaptureTarget::Input { .. } => false,
            });
        if apps && self.default_output.is_some() {
            return self
                .routing
                .played_on
                .iter()
                .map(|played| played.endpoint_id.clone())
                .collect();
        }
        let whole_system = self.session.as_ref().is_some_and(|session| {
            matches!(&session.target, CaptureTarget::Loopback(activation)
                if activation.mode == LoopbackMode::ExcludeTree)
        });
        let holds = self.default_switch.holds_out_default()
            || (self.holds_out_default_sink && whole_system);
        self.present
            .iter()
            .filter(|endpoint| holds && endpoint.is_default)
            .map(|endpoint| &endpoint.id)
            .chain(&self.new_default)
            .cloned()
            .collect()
    }

    /// The original's player opens its stream on `speaker` tens of
    /// milliseconds after the default moved there and plays through the same
    /// device, so a copy stopped just before it is never heard beside it for
    /// long (S524).
    fn stop_copy_on(&mut self, speaker: &str) {
        let stopped = [speaker.to_owned()];
        self.detach_outputs(&stopped, &stopped, true);
    }

    /// Keeps the copy off the output the default went back to from `silent`,
    /// since the listing still has the old default. After a refused move the
    /// copy starts again (S524).
    fn hold_out_given_back(&mut self, endpoints: &mut dyn DefaultEndpoints, silent: &str) {
        let now = endpoints.default_id(Role::Console).ok().flatten();
        if let Some(now) = now.filter(|now| now != silent) {
            self.new_default = Some(now);
        }
    }

    pub fn set_debug_log(&mut self, log: DebugLog) {
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.set_debug_log(log.clone());
        }
        if let Some(cast) = self.cast.as_mut() {
            cast.set_debug_log(log.clone());
        }
        self.track_info.set_debug_log(log.clone());
        self.log = log;
    }

    /// Plays to AirPlay speakers through `link`, fed by the capture through
    /// `feed`: local outputs follow the AirPlay sync rule from now on. Apple
    /// TV pairings are kept for this run only.
    #[cfg_attr(not(test), expect(dead_code, reason = "the app keeps its pairings"))]
    pub fn set_airplay(&mut self, link: Box<dyn AirPlayLink>, feed: Option<FeedSlot>) {
        self.set_airplay_with_pairings(link, feed, PairingStore::in_memory());
    }

    /// [`Controller::set_airplay`], with the paired Apple TVs' credentials
    /// in `store`.
    pub fn set_airplay_with_pairings(
        &mut self,
        link: Box<dyn AirPlayLink>,
        feed: Option<FeedSlot>,
        store: PairingStore,
    ) {
        let mut airplay = AirPlaySpeakers::new(link, self.policy.master(), self.log.clone(), store);
        if let Some(before) = &self.airplay {
            self.airplay_standby_marks = (before.standby_marks(), before.standby_names());
            self.airplay_volumes = before.own_volumes();
        }
        let (marks, names) = self.airplay_standby_marks.clone();
        airplay.restore_standby_marks(marks);
        airplay.restore_standby_names(names);
        airplay.set_zones(self.zone_volumes.airplay.clone());
        for (id, volume) in &self.airplay_volumes {
            airplay.set_volume(id, *volume);
        }
        self.log.log(|| {
            format!(
                "AirPlay: the sender runs, L = {} ms; local outputs line up with each other \
                 until an AirPlay speaker is chosen",
                airplay.latency().as_millis()
            )
        });
        self.policy.set_airplay(AirPlay::Available {
            chosen: false,
            latency: airplay.latency(),
        });
        self.airplay = Some(airplay);
        self.feed = feed;
        self.hold_back_network();
        if self.session.is_some() {
            self.airplay_streaming(true);
        }
    }

    /// Plays to Google Cast speakers through `link`, fed by the capture.
    pub fn set_cast(&mut self, link: Box<dyn CastLink>) {
        let mut cast = CastSpeakers::new(link, self.log.clone());
        cast.set_master(self.policy.master());
        cast.set_zones(self.zone_volumes.cast.clone());
        cast.set_streaming(self.session.is_some());
        self.cast = Some(cast);
        self.sync_cast_rule();
    }

    /// AirPlay and Google Cast speakers that are on join the stream, or
    /// leave it.
    fn airplay_streaming(&mut self, streaming: bool) {
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.set_streaming(streaming);
        }
        if let Some(cast) = self.cast.as_mut() {
            cast.set_streaming(streaming);
        }
        self.sync_airplay_rule();
        self.sync_cast_rule();
    }

    /// Holds AirPlay or Google Cast back, live, so that with both on they
    /// play at the longer of L and the Cast offset, as local outputs do (C77).
    fn hold_back_network(&mut self) {
        let airplay = self.policy.airplay_hold_back_ms();
        let cast = self.policy.cast_hold_back_ms();
        if let Some(speakers) = self.airplay.as_mut() {
            speakers.set_hold_back(airplay);
        }
        if let Some(speakers) = self.cast.as_mut() {
            speakers.set_hold_back(cast);
        }
        if (airplay, cast) != self.network_hold_backs {
            self.network_hold_backs = (airplay, cast);
            self.log.log(|| {
                format!(
                    "AirPlay held back {} ms and Google Cast {} ms to meet each other",
                    airplay.round(),
                    cast.round()
                )
            });
        }
    }

    /// Writes the session lead to the debug log once every local output has
    /// reported its start lead, and again whenever it moves.
    fn log_session_lead(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let Some(lead) = session.ring.session_leads().published_session_lead() else {
            return;
        };
        if session.logged_lead == Some(lead) {
            return;
        }
        session.logged_lead = Some(lead);
        let ms = lead as f64 * 1000.0 / f64::from(SESSION_RATE);
        let outputs = session.outputs.len();
        self.log
            .log(|| format!("lead: the local session lead is {ms:.1} ms over {outputs} output(s)"));
    }

    /// Re-times the other outputs, live, when a Google Cast speaker is
    /// switched on or off or its offset changes: they wait the larger of L
    /// and that offset.
    fn sync_cast_rule(&mut self) {
        let anchor = self.cast.as_ref().and_then(CastSpeakers::anchor);
        let changed = self.policy.set_cast_offset(anchor);
        self.hold_back_network();
        if !changed {
            return;
        }
        self.log.log(|| match anchor {
            Some(offset) => format!(
                "the other outputs wait for the Google Cast speaker: its offset is {} ms",
                offset.as_millis()
            ),
            None => "no Google Cast speaker is on: the outputs no longer wait for one".to_owned(),
        });
        self.retime();
    }

    /// Re-times local outputs, live, when whether an AirPlay speaker is
    /// chosen, or L_s while one is, changed (S177, S178).
    fn sync_airplay_rule(&mut self) {
        let Some(airplay) = &self.airplay else {
            return;
        };
        let rule = AirPlay::Available {
            chosen: airplay.chosen(),
            latency: airplay.latency(),
        };
        let changed = self.policy.set_airplay(rule);
        self.hold_back_network();
        if !changed {
            return;
        }
        self.log.log(|| match rule {
            AirPlay::Available {
                chosen: true,
                latency,
            } => format!(
                "local outputs play at L + their offset (L = {} ms: the sender's {} ms and the \
                 adjustment {} ms): an AirPlay speaker is chosen",
                native_airplay_latency_ms(
                    latency.as_secs_f64() * 1000.0,
                    self.policy.airplay_adjustment_ms()
                ),
                latency.as_millis(),
                self.policy.airplay_adjustment_ms()
            ),
            _ => "local outputs line up with each other: no AirPlay speaker is chosen".to_owned(),
        });
        self.retime();
    }

    /// Gives the senders what their receivers should show of the playing
    /// track, while an AirPlay or Cast speaker plays the capture.
    fn sync_track_info(&mut self) {
        let sending = self.session.is_some()
            && (self
                .airplay
                .as_ref()
                .is_some_and(|airplay| airplay.chosen())
                || self.cast.as_ref().is_some_and(CastSpeakers::chosen)
                || self.resume_after_sleep);
        if self.session.is_none() {
            self.track_source = None;
        }
        let source = if sending { self.track_source() } else { None };
        let now = Instant::now();
        let now_playing = self.track_info.sync(source.as_ref(), now);
        if let Some(cast) = self.cast.as_mut() {
            let track = if self.track_info.reads() {
                self.track_info.cast_track(now)
            } else {
                Some(CastTrack::default())
            };
            cast.set_track(track);
        }
        if let (Some(now_playing), Some(airplay)) = (now_playing, self.airplay.as_mut()) {
            airplay.set_now_playing(now_playing);
        }
    }

    /// The session's source as track info sees it: which media sessions
    /// count, and the name the source list shows. An app or input device is
    /// looked up once per session; when the process snapshot fails, no media
    /// session counts until a later poll finds the app.
    fn track_source(&mut self) -> Option<TrackSource> {
        let id = self.session.as_ref()?.source.clone();
        if let Some((known, source)) = &self.track_source
            && *known == id
        {
            return Some(source.clone());
        }
        let source = match &id {
            SourceId::WholeSystem => TrackSource {
                follow: Follow::AnyApp,
                name: None,
                mix: None,
            },
            SourceId::Apps { executables, .. } | SourceId::AppsExcept { executables } => {
                TrackSource {
                    follow: Follow::Mix {
                        executables: executables.clone(),
                        except: matches!(id, SourceId::AppsExcept { .. }),
                    },
                    name: None,
                    mix: Some(Mix {
                        apps: executables
                            .iter()
                            .map(|app| self.app_names.label(app))
                            .collect(),
                        except: matches!(id, SourceId::AppsExcept { .. }),
                    }),
                }
            }
            SourceId::App { root_pid } => {
                let Ok(processes) = self.driver.processes() else {
                    return Some(TrackSource {
                        follow: Follow::App {
                            executable: String::new(),
                            pid: Some(*root_pid),
                        },
                        name: None,
                        mix: None,
                    });
                };
                let executable = processes
                    .get(*root_pid)
                    .map(|entry| entry.executable.clone())
                    .unwrap_or_default();
                TrackSource {
                    name: (!executable.is_empty()).then(|| self.app_names.label(&executable)),
                    follow: Follow::App {
                        executable,
                        pid: Some(*root_pid),
                    },
                    mix: None,
                }
            }
            // An input device has no media session; receivers get the
            // labels with its name, or without one when it isn't listed.
            SourceId::Input { endpoint_id } => {
                let unnamed = TrackSource {
                    follow: Follow::App {
                        executable: String::new(),
                        pid: None,
                    },
                    name: None,
                    mix: None,
                };
                // A failed listing isn't kept, so a later poll can still name it.
                let Ok(readings) = self.driver.inputs() else {
                    return Some(unnamed);
                };
                TrackSource {
                    name: input_sources(readings)
                        .into_iter()
                        .find(|input| {
                            matches!(&input.id, SourceId::Input { endpoint_id: listed } if listed == endpoint_id)
                        })
                        .map(|input| input.name),
                    ..unnamed
                }
            }
        };
        self.track_source = Some((id, source.clone()));
        Some(source)
    }

    /// The driver.
    #[cfg(test)]
    pub fn driver(&self) -> &D {
        &self.driver
    }

    /// Waits for the app names being read.
    #[cfg(test)]
    pub fn wait_app_names(&mut self) {
        self.app_names.wait();
    }

    /// The driver, to change.
    #[cfg(test)]
    pub fn driver_mut(&mut self) -> &mut D {
        &mut self.driver
    }

    /// Lets the next poll follow a mix's apps, as if [`MIX_FOLLOW_INTERVAL`]
    /// passed.
    #[cfg(test)]
    pub fn pass_mix_follow(&mut self) {
        self.mix_checked = None;
    }

    /// The output settings.
    #[cfg(test)]
    pub fn policy(&self) -> &OutputPolicy {
        &self.policy
    }

    /// The IDs of the playing outputs, sorted.
    pub fn playing_ids(&self) -> Vec<String> {
        self.session
            .as_ref()
            .map(|session| session.outputs.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The delay and gain a playing output applies right now.
    #[cfg(test)]
    pub fn playing_params(&self, id: &str) -> Option<OutputParams> {
        let playing = self.session.as_ref()?.outputs.get(id)?;
        Some(OutputParams {
            delay_frames: playing.control.delay_frames(),
            gain: playing.gain.get(),
        })
    }

    /// The resyncs a playing output's reader counted so far.
    #[cfg(test)]
    pub fn playing_resyncs(&self, id: &str) -> Option<u64> {
        let playing = self.session.as_ref()?.outputs.get(id)?;
        Some(playing.control.counters().resyncs)
    }

    /// Frames captured since the start: 0 until the source plays something.
    #[cfg(test)]
    pub fn frames_captured(&self) -> u64 {
        self.session
            .as_ref()
            .map_or(0, |session| session.ring.frames_written())
    }

    fn is_playing(&self, id: &str) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.outputs.contains_key(id))
    }

    /// Lists the connected endpoints again. Returns whether the list changed,
    /// and the error when listing failed. A failed listing keeps the last
    /// list, and the next refresh lists again.
    fn refresh_outputs(&mut self) -> (bool, Result<(), BackendError>) {
        let Listing {
            endpoints: mut listed,
            notes,
        } = match self.driver.outputs() {
            Ok(listing) => listing,
            Err(error) => {
                self.listing_ok = false;
                if self.listing_error.as_ref() != Some(&error) {
                    self.log
                        .log(|| format!("listing the outputs failed: {error}"));
                    self.listing_error = Some(error.clone());
                }
                return (false, Err(error));
            }
        };
        listed.sort_by(|a, b| a.id.cmp(&b.id));
        listed.dedup_by(|a, b| a.id == b.id);
        let changed = listed != self.present;
        // The first listing, or the first since one failed, shows every
        // output as it is; later ones mark what changed.
        let previous = self.listing_ok.then_some(self.present.as_slice());
        self.log.log(|| match previous {
            Some(_) if !changed => format!("outputs listed again, no change ({})", listed.len()),
            _ => describe_listing(previous, &listed, &self.setups),
        });
        // An endpoint left out, or listed without its properties, is
        // logged with the full listing and whenever the notes change.
        if previous.is_none() || notes != self.listing_notes {
            for note in &notes {
                self.log.log(|| note.to_string());
            }
        }
        self.listing_notes = notes;
        for endpoint in &listed {
            self.names
                .insert(endpoint.id.clone(), endpoint.name.clone());
        }
        self.listing_error = None;
        if self.listed_once {
            for endpoint in &listed {
                if !self.present.iter().any(|known| known.id == endpoint.id) {
                    self.appeared.insert(endpoint.id.clone(), self.polls);
                }
            }
            let was = self.present.iter().find(|endpoint| endpoint.is_default);
            let is = listed.iter().find(|endpoint| endpoint.is_default);
            if was.map(|endpoint| &endpoint.id) != is.map(|endpoint| &endpoint.id)
                && let Some(capture) = self
                    .session
                    .as_mut()
                    .and_then(|session| session.capture.as_mut())
            {
                capture.default_moved();
            }
        }
        // One that left is fresh again once it's back.
        self.appeared
            .retain(|id, _| listed.iter().any(|endpoint| endpoint.id == *id));
        let first = !self.listed_once;
        self.listed_once = true;
        let default = listed.iter().find(|endpoint| endpoint.is_default);
        if self.new_default.as_ref() != default.map(|endpoint| &endpoint.id) {
            self.new_default = None;
        }
        self.present = listed;
        self.policy.set_listed(&self.present);
        if first {
            self.recover_local_volumes();
        }
        self.listing_ok = true;
        // A busy output whose device is gone no longer waits for it: it is
        // lost, stays on and is tried again once it is listed (S68).
        let present = &self.present;
        let pending = &mut self.pending;
        let unplayable = &mut self.unplayable;
        self.busy.retain(|id, _| {
            let listed = present.iter().any(|endpoint| endpoint.id == *id);
            if !listed {
                pending.push(BackendEvent::OutputFree { id: id.clone() });
                unplayable.insert(id.clone());
            }
            listed
        });
        // A device that came back is read afresh; one gone is let go.
        self.follow_device_volumes();
        self.system_master.check_soon();
        if self.system_master.rests() {
            self.sync_master(false);
        }
        (changed, Ok(()))
    }

    /// Lists the endpoints again when the driver says they may have changed,
    /// when `force` is set, or when the last listing failed or never ran, and
    /// queues [`BackendEvent::OutputsChanged`] when the list differs.
    fn refresh_if_needed(&mut self, force: bool) {
        let notified = self.driver.outputs_changed();
        if notified {
            self.log
                .log(|| format!("{AUDIO_SYSTEM} reported a change of the outputs"));
            for refusal in self.refused.values_mut() {
                refusal.tried_at = None;
            }
            // A new default takes the apps' streams along with no new session (S480).
            if matches!(self.running_source(), Some(SourceId::WholeSystem)) {
                let now = Instant::now();
                self.check_routing_as(now, false);
                self.routing.default_moved_until = Some(now + START_ROUTING_WINDOW);
            }
        }
        if force || notified || !self.listing_ok {
            self.call_outputs = None;
            let (changed, listed) = self.refresh_outputs();
            // The move's own notice may wait behind this pass, whose other steps can take 0.1 s.
            self.stop_new_defaults_copy();
            if changed && !self.pending.contains(&BackendEvent::OutputsChanged) {
                self.pending.push(BackendEvent::OutputsChanged);
            }
            // A device unplugged and plugged in again (or whose stream
            // ended) may be listed as before, without its volume listener.
            self.renew_owed |= force || notified;
            if self.renew_owed && listed.is_ok() {
                self.renew_owed = false;
                self.renew_device_volumes();
            }
            self.reopen_listed_input();
        }
    }

    /// Lists the input devices when the capture waits for its own
    /// ([`Self::take_inputs`]).
    fn reopen_listed_input(&mut self) {
        if self.waiting_input().is_some()
            && let Ok(readings) = self.driver.inputs()
        {
            self.take_inputs(&readings);
        }
    }

    /// The endpoint ID of the input device the capture waits for, if it does.
    fn waiting_input(&self) -> Option<String> {
        let session = self.session.as_ref()?;
        match &session.source {
            SourceId::Input { endpoint_id }
                if session
                    .reopen
                    .is_some_and(|reopen| reopen.away && reopen.wait == 0) =>
            {
                Some(endpoint_id.clone())
            }
            _ => None,
        }
    }

    /// Takes in the input devices as `readings` list them now: each listing
    /// is remembered, and a capture that waits for its input device tries at
    /// the next poll once the device is listed again, under its endpoint ID
    /// or under a new one ([`Self::moved_input`]), which becomes the source
    /// (S329).
    fn take_inputs(&mut self, readings: &[EndpointReading]) {
        let listed = listed_inputs(readings);
        let found = self.waiting_input().and_then(|from| {
            let to = if listed.iter().any(|(id, ..)| *id == from) {
                Some(from.clone())
            } else {
                self.moved_input(&from, &listed)
            };
            to.map(|to| (from, to))
        });
        self.note_inputs(&listed);
        let Some((endpoint_id, to)) = found else {
            return;
        };
        if to == endpoint_id {
            self.log
                .log(|| "the capture's input device is listed again: it opens again".to_owned());
        } else {
            self.log.log(|| {
                format!(
                    "the capture's input device is listed under a new endpoint ID ({to}, was \
                     {endpoint_id}): the capture follows it"
                )
            });
            // The UI hands the pair over too, but only after a try this
            // listing may already have made due.
            if let Some(pair) = self.input_pairs.remove(&endpoint_id) {
                self.input_pairs.insert(to.clone(), pair);
            }
            self.inputs_left_behind.insert(endpoint_id.clone());
            let name = listed
                .iter()
                .find(|(id, ..)| *id == to)
                .map_or_else(|| to.clone(), |(_, name, _)| name.clone());
            self.pending.push(BackendEvent::InputMoved {
                from: endpoint_id,
                to: to.clone(),
                name,
            });
        }
        if let Some(session) = self.session.as_mut() {
            session.source = SourceId::Input { endpoint_id: to };
            if let Some(reopen) = session.reopen.as_mut() {
                reopen.wait = 1;
            }
        }
    }

    /// The endpoint ID input device `from`, no longer listed, most likely
    /// has now among `listed`, by the rule outputs follow a device to a new
    /// ID with (S329): the only one listed with its name, unnumbered, and
    /// kind that is new in this run or an ID a device left, while `from` is
    /// the only one with that name and kind that was listed and is gone.
    fn moved_input(&self, from: &str, listed: &[(String, String, OutputKind)]) -> Option<String> {
        let (name, kind) = self.inputs_seen.get(from)?;
        let own_name = unnumbered(name);
        let same = |name: &str, other: &OutputKind| other == kind && unnumbered(name) == own_name;
        let new: Vec<&String> = listed
            .iter()
            .filter(|(id, name, kind)| {
                same(name, kind)
                    && (!self.inputs_seen.contains_key(id) || self.inputs_left_behind.contains(id))
            })
            .map(|(id, ..)| id)
            .collect();
        let gone = self
            .inputs_seen
            .iter()
            .filter(|(id, (name, kind))| {
                same(name, kind)
                    && !self.inputs_left_behind.contains(*id)
                    && !listed.iter().any(|(listed, ..)| listed == *id)
            })
            .count();
        match new.as_slice() {
            [to] if gone == 1 => Some((*to).clone()),
            _ => None,
        }
    }

    /// Remembers the input devices `listed` now; an ID a device left that is
    /// listed again is a device of its own once more.
    fn note_inputs(&mut self, listed: &[(String, String, OutputKind)]) {
        for (id, name, kind) in listed {
            self.inputs_left_behind.remove(id);
            self.inputs_seen.insert(id.clone(), (name.clone(), *kind));
        }
    }

    /// [`Self::start_outputs`], then the computer's own output: it comes back
    /// in this step when no speaker that is on can be heard any more, and
    /// gives way in the step that finds one heard, before AudioSync's copies
    /// make a sound (S162).
    fn sync_outputs(&mut self) -> Vec<(String, BackendError)> {
        let mut failures = self.start_outputs();
        let plays = if self.own_output_plays {
            !self.is_heard()
        } else {
            !self.can_be_heard()
        };
        if self.session.is_none() || plays == self.own_output_plays {
            return failures;
        }
        self.own_output_plays = plays;
        self.heard_at = None;
        let held_out = self.held_out();
        let source = self.running_source();
        self.sync_app_output(true);
        // A call that has just begun leaves the stream before the default
        // moves (S485).
        self.sync_call_listeners();
        self.sync_default_output(moves_default(source.as_ref()));
        // A call that followed the default goes back to its own output now,
        // not at the next look at the calls.
        self.sync_call_listeners();
        self.system_master.check_soon();
        self.sync_master(self.can_be_heard() || !self.retiring.is_empty());
        if self.held_out() != held_out {
            // A default that couldn't move plays the original (S470), and one
            // that moved gets its copy, whose device may refuse it.
            failures.extend(self.sync_outputs());
        }
        for id in self.playing_ids() {
            self.apply_gain(&id);
        }
        failures
    }

    /// Fades out the outputs `ids`, those also in `held_out` because the source
    /// plays there itself (S470), `at_once` or behind what was handed over.
    fn detach_outputs(&mut self, ids: &[String], held_out: &[String], at_once: bool) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let mut switched_off = Vec::new();
        for id in ids {
            let Some(mut playing) = session.outputs.remove(id) else {
                continue;
            };
            let original_plays = held_out.contains(id);
            if original_plays {
                playing.handle.request_quick_stop(at_once);
            } else {
                playing.handle.request_stop();
            }
            switched_off.push(playing);
            self.log.log(|| {
                let why = if original_plays {
                    "the source plays there itself"
                } else {
                    "switched off"
                };
                format!("output {} stopped: {why}", label(&self.names, id))
            });
        }
        if !switched_off.is_empty() {
            self.retiring.push(Retiring {
                outputs: switched_off,
                session: None,
                since: Instant::now(),
                feeds: false,
            });
        }
    }

    /// Adds and removes renderers so the playing outputs are the enabled,
    /// connected ones. Returns the outputs that couldn't start; they are
    /// turned off (S69). One whose device is gone stays on and is tried
    /// again at the next poll, for about thirty seconds while its device is
    /// still listed ([`REFUSED_NOTICE_POLLS`]), then is told of and tried
    /// every few seconds (S331); one whose device another
    /// app holds stays on and is tried again every few seconds
    /// ([`BUSY_RETRY_POLLS`]). Once a start doesn't answer in time, which
    /// held the UI thread for the whole wait, the starts left in the pass
    /// wait as that one does ([`STALL_RETRY_POLLS`]) without a try, so a
    /// pass holds the window that long once at most; the outputs whose own
    /// start hung go last in the next pass.
    fn start_outputs(&mut self) -> Vec<(String, BackendError)> {
        self.cancel_stale_fresh_restarts();
        let held_out = self.held_out();
        let Some(session) = self.session.as_ref() else {
            return Vec::new();
        };
        let active: Vec<&str> = session.outputs.keys().map(String::as_str).collect();
        let mut plan = self.policy.plan(true, &self.present, &active);
        for held_out in &held_out {
            plan.attach.retain(|endpoint| endpoint.id != *held_out);
            if session.outputs.contains_key(held_out) && !plan.detach.contains(held_out) {
                plan.detach.push(held_out.clone());
            }
        }
        // AudioSync's copy must not reach the endpoint the whole system is
        // captured from: the capture leaves it before the output starts.
        let captured = self.routing.route.as_ref();
        let captured = captured.map(|route| route.endpoint.clone());
        if let Some(captured) = captured
            && plan.attach.iter().any(|endpoint| endpoint.id == captured)
        {
            self.leave_endpoint(captured);
        }
        let Some(session) = self.session.as_mut() else {
            return Vec::new();
        };
        if let Some(leaving) = &self.routing.leaving {
            if session
                .capture
                .as_ref()
                .is_none_or(|capture| capture.left_route())
            {
                self.routing.leaving = None;
            } else {
                plan.attach.retain(|endpoint| endpoint.id != *leaving);
            }
        }

        // A switched-off output fades out first, together with any others
        // switched off now; one whose device isn't listed has nothing to
        // fade (S185, S186).
        self.detach_outputs(&plan.detach, &held_out, false);
        let Some(session) = self.session.as_mut() else {
            return Vec::new();
        };

        let mut failures = Vec::new();
        // The outputs whose own start hung last time go last: one that
        // waited behind them doesn't wait behind them again.
        let mut attach = plan.attach;
        attach.sort_by_key(|endpoint| self.hung.contains(&endpoint.id));
        // Each try may hold the UI thread for seconds (S332).
        if self.power.suspended.is_some() {
            attach.clear();
        }
        // Whether a start in this pass didn't answer in time.
        let mut held = false;
        for endpoint in attach {
            // A busy or stalled output waits for its next try.
            let waits = |tries: &BTreeMap<String, u32>| {
                tries.get(&endpoint.id).is_some_and(|&wait| wait > 0)
            };
            let refused_waits = self.refused.get(&endpoint.id).is_some_and(|refusal| {
                (refusal.told && refusal.left > 0) || refusal.tried_at == Some(self.polls)
            });
            if waits(&self.busy) || waits(&self.stalled) || refused_waits {
                continue;
            }
            if self
                .fresh_restarts
                .get(&endpoint.id)
                .is_some_and(|restart| !matches!(restart, FreshRestart::Due(_)))
            {
                continue;
            }
            // A start before it hung, which most likely means Windows audio
            // isn't answering at all: it waits as that one does instead of
            // holding the window as long again.
            if held {
                // It waited behind a hang this time, so next time it goes
                // before the one that hung, whatever happened before.
                self.hung.remove(&endpoint.id);
                self.unplayable.insert(endpoint.id.clone());
                self.stalled.insert(endpoint.id.clone(), STALL_RETRY_POLLS);
                self.log.log(|| {
                    format!(
                        "output {} isn't started yet: a start before it didn't answer in time; \
                         it stays on and is tried again in about ten seconds",
                        label(&self.names, &endpoint.id)
                    )
                });
                continue;
            }
            // Its remembered level goes on before its first audio (S472).
            // One that starts in a call waits for its stereo sink (S512).
            let current = self.driver.endpoint_volume(&endpoint.id).ok();
            let in_call = current.is_some_and(|volume| volume.hands_free);
            let current = current.map(|volume| f64::from(volume.level));
            if !in_call
                && !self.leaves_system_outputs
                && !self.system_master.drives(&endpoint.id)
                && let Some(level) = self.local_volumes.switched_on(&endpoint.id, current)
            {
                // On disk first, so no crash leaves the output at a level set here.
                if let Some(saver) = &mut self.level_saver
                    && let Err(error) = saver(&self.local_volumes.stored)
                {
                    self.log.log(|| {
                        format!("the outputs' own levels couldn't be saved before a start: {error}")
                    });
                }
                let set = self.driver.set_endpoint_level(&endpoint.id, level as f32);
                if set.is_err() {
                    self.local_volumes.refused(&endpoint.id);
                }
                self.log.log(|| {
                    format!(
                        "output {} device volume set to its remembered {}%: {}",
                        label(&self.names, &endpoint.id),
                        (level * 100.0).round(),
                        device_volume::outcome(&set)
                    )
                });
            }
            let params = self.policy.params(&endpoint.id);
            let reader = Reader::new(Arc::clone(&session.ring), SESSION_RATE);
            reader.control().set_delay_frames(params.delay_frames);
            let control = RendererControl::new(&reader);
            control.set_bluetooth(endpoint.kind == OutputKind::Bluetooth);
            let played = params.gain;
            let solo = solo_gain(self.calibration_solo.as_deref(), &endpoint.id, params.gain);
            let first = if self.own_output_plays { 0.0 } else { solo };
            let gain = Arc::new(SharedGain::new(first));
            let started =
                self.driver
                    .start_renderer(&endpoint, reader, control.clone(), Arc::clone(&gain));
            // PipeWire restarting takes its outputs along, as a Windows audio
            // restart does: they stay on and open again (S331).
            let started = match started {
                Err(BackendError::ServiceNotRunning) => Err(BackendError::DeviceGone),
                started => started,
            };
            // A device that now refuses or doesn't answer is no longer held
            // by another app, so the busy notice would mislead.
            if let Err(BackendError::DeviceGone | BackendError::NotResponding) = started
                && self.busy.remove(&endpoint.id).is_some()
            {
                self.log.log(|| {
                    format!(
                        "output {}: the other app let go of its device, but the device doesn't \
                         open yet; it is no longer busy and stays on",
                        label(&self.names, &endpoint.id)
                    )
                });
                self.pending.push(BackendEvent::OutputFree {
                    id: endpoint.id.clone(),
                });
            }
            if started.is_err() {
                self.local_volumes.start_refused(&endpoint.id);
            }
            let failed = match started {
                Ok(handle) => {
                    self.local_volumes.started(&endpoint.id);
                    if let Some(trial) = self.stall_trials.get_mut(&endpoint.id) {
                        trial.polls = RESTART_TRIAL_POLLS;
                    }
                    self.unplayable.remove(&endpoint.id);
                    self.stalled.remove(&endpoint.id);
                    self.hung.remove(&endpoint.id);
                    // Its disconnected notice clears once it plays, not once it is
                    // listed (S68).
                    let was_lost = self.lost.remove(&endpoint.id);
                    let mut refusal_told = false;
                    if let Some(refusal) = self.refused.remove(&endpoint.id)
                        && refusal.told
                    {
                        self.log.log(|| {
                            format!(
                                "output {} opens again after its device refused for {} s",
                                label(&self.names, &endpoint.id),
                                refusal.since.elapsed().as_secs()
                            )
                        });
                        refusal_told = true;
                    }
                    // A stall's notice shares this one and clears only
                    // after five seconds of play (S326).
                    let stall_told = self
                        .stall_trials
                        .get(&endpoint.id)
                        .is_some_and(|trial| trial.told);
                    if (refusal_told || was_lost) && !stall_told {
                        self.pending.push(BackendEvent::OutputPlaysAgain {
                            id: endpoint.id.clone(),
                        });
                    }
                    if self.busy.remove(&endpoint.id).is_some() {
                        self.log.log(|| {
                            format!(
                                "output {}: the other app let go of its device",
                                label(&self.names, &endpoint.id)
                            )
                        });
                        self.pending.push(BackendEvent::OutputFree {
                            id: endpoint.id.clone(),
                        });
                    }
                    let setup = handle.setup();
                    if let Some(setup) = setup {
                        self.setups.insert(endpoint.id.clone(), setup);
                    }
                    self.log.log(|| {
                        describe_output_start(
                            &label(&self.names, &endpoint.id),
                            setup,
                            self.policy.hold_back_ms(&endpoint.id),
                            self.policy.settings(&endpoint.id).volume,
                            played,
                            control.extra_lead_frames(),
                        )
                    });
                    // A new start replaces a restart still due, and uses up
                    // its endpoint's appearance (S325).
                    self.fresh_restarts.remove(&endpoint.id);
                    let appeared = self.appeared.remove(&endpoint.id);
                    let relinked = self.relinked.remove(&endpoint.id);
                    if endpoint.kind == OutputKind::Bluetooth {
                        let age = relinked
                            .or(appeared)
                            .map(|poll| self.polls.saturating_sub(poll));
                        if age.is_some() {
                            self.fresh_restarts.insert(
                                endpoint.id.clone(),
                                FreshRestart::Due(FRESH_RESTART_POLLS),
                            );
                        }
                        self.log
                            .log(|| describe_fresh_link(&label(&self.names, &endpoint.id), age));
                    }
                    session.outputs.insert(
                        endpoint.id.clone(),
                        Playing {
                            control,
                            gain,
                            handle,
                            ran_away: false,
                            drift: DriftLog::default(),
                        },
                    );
                    None
                }
                // Listed a moment ago and gone now, or rebuilt by Windows
                // (after a wake, or a change of its format): it stays on and
                // plays once it can (S68), and is lost once the listing drops
                // it. Told once; the next tries, at every poll, are quiet.
                // Still listed and refused about thirty seconds on, it gets
                // the notice and a try every few seconds (S331). So does one
                // that never answers, tried less often.
                Err(error @ (BackendError::DeviceGone | BackendError::NotResponding)) => {
                    let refusal =
                        self.refused
                            .entry(endpoint.id.clone())
                            .or_insert_with(|| Refusal {
                                left: REFUSED_NOTICE_POLLS,
                                told: false,
                                since: Instant::now(),
                                tried_at: None,
                            });
                    refusal.tried_at = Some(self.polls);
                    let tell = !refusal.told && refusal.left == 0;
                    if refusal.told || tell {
                        refusal.told = true;
                        refusal.left = BUSY_RETRY_POLLS;
                    }
                    if tell {
                        self.log.log(|| {
                            format!(
                                "output {} is still listed, but its device hasn't opened for \
                                 about thirty seconds; it stays on and is tried again every few \
                                 seconds",
                                label(&self.names, &endpoint.id)
                            )
                        });
                        self.pending.push(BackendEvent::OutputRefused {
                            id: endpoint.id.clone(),
                        });
                    }
                    let first = self.unplayable.insert(endpoint.id.clone());
                    // Windows audio didn't answer in time (after a wake, say):
                    // it is tried again a few seconds later, since each try
                    // may hold the UI thread that long.
                    if error == BackendError::NotResponding {
                        held = true;
                        self.stalled.insert(endpoint.id.clone(), STALL_RETRY_POLLS);
                        self.hung.insert(endpoint.id.clone());
                        self.log.log(|| {
                            format!(
                                "output {} didn't answer in time while starting; it stays on and \
                                 is tried again in about ten seconds",
                                label(&self.names, &endpoint.id)
                            )
                        });
                    } else if first {
                        self.log.log(|| {
                            format!(
                                "output {} went away while starting; it stays on",
                                label(&self.names, &endpoint.id)
                            )
                        });
                    }
                    None
                }
                // Another app holds the device in exclusive mode: it stays
                // on, as the user chose, and plays once that app lets go.
                // Told once; the next tries, every few seconds, are quiet.
                Err(BackendError::DeviceBusy) => {
                    // A refusal after it gets its 30 s and its notice again.
                    self.refused.remove(&endpoint.id);
                    let first = self
                        .busy
                        .insert(endpoint.id.clone(), BUSY_RETRY_POLLS)
                        .is_none();
                    if first {
                        self.log.log(|| {
                            format!(
                                "output {} is busy: another app holds its device in exclusive \
                                 mode; it stays on and is tried again every few seconds",
                                label(&self.names, &endpoint.id)
                            )
                        });
                        self.pending.push(BackendEvent::OutputBusy {
                            id: endpoint.id.clone(),
                        });
                    }
                    None
                }
                Err(error) => Some(error),
            };
            if let Some(error) = failed {
                self.log.log(|| {
                    format!(
                        "output {} could not start: {error} It is turned off.",
                        label(&self.names, &endpoint.id)
                    )
                });
                self.policy.set_enabled(&endpoint.id, false);
                self.stall_trials.remove(&endpoint.id);
                self.unplayable.remove(&endpoint.id);
                self.stalled.remove(&endpoint.id);
                self.hung.remove(&endpoint.id);
                if self
                    .refused
                    .remove(&endpoint.id)
                    .is_some_and(|refusal| refusal.told)
                {
                    self.pending.push(BackendEvent::OutputPlaysAgain {
                        id: endpoint.id.clone(),
                    });
                }
                // Off, it no longer waits for its device, so a later
                // busy device is told again.
                if self.busy.remove(&endpoint.id).is_some() {
                    self.pending.push(BackendEvent::OutputFree {
                        id: endpoint.id.clone(),
                    });
                }
                failures.push((endpoint.id, error));
            }
        }
        // The capture couldn't leave a call out of the default output while
        // AudioSync's copy played there (S480).
        if !self.routing.left_out.is_empty()
            && plan.detach.iter().any(|id| held_out.contains(id))
            && self.driver.endpoint_audio().is_ok_and(|endpoints| {
                let mut there = endpoints
                    .iter()
                    .filter(|endpoint| endpoint.is_default)
                    .flat_map(|endpoint| &endpoint.active_pids);
                there.any(|pid| self.routing.left_out.contains(pid))
            })
        {
            self.check_routing_as(Instant::now(), false);
        }
        self.power.awake = Some((self.driver.wall_clock(), self.driver.awake_clock()));
        failures
    }

    /// Stops the playing outputs whose device the last successful listing
    /// doesn't show, and returns their IDs. A stream may not notice that its
    /// device went away (Windows can stop signalling it without a word), but
    /// the device list does (S68). There is nothing to fade (S185).
    fn stop_unlisted_outputs(&mut self) -> Vec<String> {
        let Some(session) = self.session.as_mut() else {
            return Vec::new();
        };
        let present = &self.present;
        let unlisted: Vec<String> = session
            .outputs
            .keys()
            .filter(|id| !present.iter().any(|endpoint| endpoint.id == **id))
            .cloned()
            .collect();
        for id in &unlisted {
            if let Some(playing) = session.outputs.remove(id)
                && self.policy.settings(id).enabled
            {
                keep_lead(&mut session.held_leads, id, &playing.control);
            }
            // Its lost notice takes the struggling notice's place (S68).
            self.runaway.forget(id);
        }
        for id in &unlisted {
            self.log.log(|| {
                format!(
                    "output {} stopped: its device is no longer listed",
                    label(&self.names, id)
                )
            });
        }
        unlisted
    }

    /// Forgets the outputs that couldn't play while their device was listed
    /// ([`Controller::unplayable`]) whose device the last successful listing
    /// no longer shows, or that were switched off, and returns the IDs of
    /// the first: they are lost now.
    fn forget_unlisted_unplayable(&mut self) -> Vec<String> {
        let present = &self.present;
        let policy = &self.policy;
        let mut gone = Vec::new();
        self.unplayable.retain(|id| {
            let listed = present.iter().any(|endpoint| endpoint.id == *id);
            if !listed && policy.settings(id).enabled {
                gone.push(id.clone());
            }
            listed && policy.settings(id).enabled
        });
        // Listed again later, a device's refusals count afresh.
        let unplayable = &self.unplayable;
        self.refused.retain(|id, _| unplayable.contains(id));
        for id in &gone {
            self.log.log(|| {
                format!(
                    "output {}, which couldn't play, is no longer listed",
                    label(&self.names, id)
                )
            });
        }
        gone
    }

    /// Moves each restart of an output on a new Bluetooth link a poll on
    /// (S325): one due fades out, one whose fade has played (or that is
    /// still fading after [`STOP_FADE_CAP`]) is released and rests, and one
    /// rested is left to the output sync, which starts it again.
    fn tick_fresh_restarts(&mut self) {
        // First, so one whose rest ends as its device leaves is still lost.
        self.cancel_stale_fresh_restarts();
        let ids: Vec<String> = self.fresh_restarts.keys().cloned().collect();
        for id in ids {
            let Some(restart) = self.fresh_restarts.remove(&id) else {
                continue;
            };
            let next = match restart {
                FreshRestart::Due(polls) if polls > 1 => Some(FreshRestart::Due(polls - 1)),
                FreshRestart::Due(_) => {
                    self.begin_fresh_restart(&id, "its Bluetooth link was new when it started")
                }
                FreshRestart::Fading { playing, since } => {
                    if playing.handle.is_faded()
                        || playing.handle.has_ended()
                        || since.elapsed() >= STOP_FADE_CAP
                    {
                        drop(playing);
                        Some(FreshRestart::Resting(FRESH_REST_POLLS))
                    } else {
                        Some(FreshRestart::Fading { playing, since })
                    }
                }
                FreshRestart::Resting(polls) if polls > 1 => Some(FreshRestart::Resting(polls - 1)),
                FreshRestart::Resting(_) => None,
            };
            if let Some(next) = next {
                self.fresh_restarts.insert(id, next);
            }
        }
    }

    /// Fades out output `id` for its restart, its start lead still counted
    /// (S328), or cancels the restart when it no longer plays: its start
    /// failed or stalled since (S68, S326, S331).
    fn begin_fresh_restart(&mut self, id: &str, why: &str) -> Option<FreshRestart<D::Renderer>> {
        let session = self.session.as_mut()?;
        let Some(mut playing) = session.outputs.remove(id) else {
            self.log.log(|| {
                format!(
                    "output {}: its restart for a new Bluetooth link is cancelled: it stopped \
                     before",
                    label(&self.names, id)
                )
            });
            return None;
        };
        keep_lead(&mut session.held_leads, id, &playing.control);
        playing.handle.request_stop();
        self.log
            .log(|| format!("output {} restarts: {why}", label(&self.names, id)));
        Some(FreshRestart::Fading {
            playing,
            since: Instant::now(),
        })
    }

    /// Cancels the restarts (S325) of the outputs switched off or no longer
    /// listed. One fading goes on fading as a switched-off output does; one
    /// out of its stream whose device left is lost.
    fn cancel_stale_fresh_restarts(&mut self) {
        let stale: Vec<(String, bool)> = self
            .fresh_restarts
            .keys()
            .filter_map(|id| {
                let enabled = self.policy.settings(id).enabled;
                let listed = self.present.iter().any(|endpoint| endpoint.id == *id);
                (!enabled || !listed).then(|| (id.clone(), enabled))
            })
            .collect();
        for (id, enabled) in stale {
            let out_of_stream = !matches!(self.fresh_restarts.get(&id), Some(FreshRestart::Due(_)));
            self.cancel_fresh_restart(
                &id,
                if enabled {
                    "its device isn't listed"
                } else {
                    "switched off"
                },
            );
            if enabled && out_of_stream {
                self.lost.insert(id.clone());
                self.pending.push(BackendEvent::OutputLost { id });
            }
        }
    }

    /// Cancels the restarts (S325) still due at a sleep (S332): the link's
    /// timing before it says nothing about the link after. One already
    /// fading or resting is out of its stream and finishes as it would.
    fn cancel_fresh_restarts_for_sleep(&mut self) {
        let due: Vec<String> = self
            .fresh_restarts
            .iter()
            .filter(|(_, restart)| matches!(restart, FreshRestart::Due(_)))
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            self.cancel_fresh_restart(&id, "the PC slept");
        }
    }

    fn cancel_fresh_restart(&mut self, id: &str, why: &str) {
        let Some(restart) = self.fresh_restarts.remove(id) else {
            return;
        };
        if let FreshRestart::Fading { playing, since } = restart {
            self.retiring.push(Retiring {
                outputs: vec![playing],
                session: None,
                since,
                feeds: false,
            });
        }
        self.log.log(|| {
            format!(
                "output {}: its restart for a new Bluetooth link is cancelled: {why}",
                label(&self.names, id)
            )
        });
    }

    fn report_failures(&mut self, failures: Vec<(String, BackendError)>) {
        self.pending.extend(
            failures
                .into_iter()
                .map(|(id, error)| BackendEvent::OutputFailed { id, error }),
        );
    }

    /// Ends the session (S186): every output, the AirPlay sender's input and
    /// the Cast tap fade out at once while the capture runs on, and once the outputs'
    /// devices have played their fades (or [`STOP_FADE_CAP`] passed), the
    /// outputs stop, then the capture. The UI thread doesn't wait: a poll, a
    /// new start or the drop finishes it.
    fn end_session(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        let Session {
            outputs,
            capture,
            ring,
            reopen,
            audio_check,
            said_waiting,
            ..
        } = session;
        if said_waiting && audio_check.is_some() {
            self.pending
                .push(BackendEvent::WaitingForAudio { waiting: false });
        }
        // A capture told busy, or waiting for its input device, no longer
        // waits (S333, S329).
        if reopen.is_some_and(|reopen| reopen.busy_since.is_some() || reopen.away) {
            self.pending.push(BackendEvent::CaptureFree);
        }
        let mut outputs: Vec<Playing<D::Renderer>> = outputs.into_values().collect();
        for playing in &mut outputs {
            playing.handle.request_stop();
        }
        // The session's end cancels every restart for a new Bluetooth link
        // (S325); one fading fades on with the session's outputs.
        for (id, restart) in std::mem::take(&mut self.fresh_restarts) {
            if let FreshRestart::Fading { playing, .. } = restart {
                outputs.push(playing);
            }
            self.log.log(|| {
                format!(
                    "output {}: its restart for a new Bluetooth link is cancelled: the session \
                     ended",
                    label(&self.names, &id)
                )
            });
        }
        if let Some(feed) = &self.feed {
            feed.request_fade_out();
        }
        if let Some(cast) = &self.cast {
            cast.request_fade_out();
        }
        let feeds = self.feed.as_ref().is_some_and(|feed| !feed.is_free())
            || self.cast.as_ref().is_some_and(|cast| !cast.is_free());
        self.retiring.push(Retiring {
            outputs,
            session: Some((capture, ring)),
            since: Instant::now(),
            feeds,
        });
        self.last_status = None;
        self.last_levels = None;
        self.reap(false);
        // Without a session, nothing is heard twice.
        let routing = std::mem::take(&mut self.routing);
        if !routing.reported.is_empty() {
            self.log
                .log(|| "double audio: none, streaming stopped".to_owned());
            self.pending
                .push(BackendEvent::HeardTwice { paths: Vec::new() });
        }
    }

    /// Stops the retiring outputs whose devices have played their fade-outs,
    /// or that are still fading after [`STOP_FADE_CAP`], and then the capture
    /// and ring of an ended session (S186). With `wait`, returns only once
    /// none is left, which takes at most that cap.
    fn reap(&mut self, wait: bool) {
        while !self.retiring.is_empty() {
            let now = Instant::now();
            let mut index = 0;
            while index < self.retiring.len() {
                let entry = &self.retiring[index];
                let waited = now.saturating_duration_since(entry.since);
                let faded = entry
                    .outputs
                    .iter()
                    .all(|playing| playing.handle.is_faded() || playing.handle.has_ended())
                    && (!entry.feeds
                        || waited >= FEED_FADE
                        || entry.outputs.iter().any(|playing| {
                            playing.handle.is_faded() && !playing.handle.has_ended()
                        }));
                if faded || waited >= STOP_FADE_CAP {
                    let entry = self.retiring.remove(index);
                    self.retire(entry, faded, waited);
                } else {
                    index += 1;
                }
            }
            if !wait || self.retiring.is_empty() {
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Drops what `entry` holds: an ended session's capture first, then the
    /// outputs (S115, S186), then the ring. The capture and each renderer
    /// wait for their threads before the ring they use is freed (S134); a
    /// thread let go because Windows audio doesn't answer holds its share
    /// of the ring until it ends.
    fn retire(&mut self, entry: Retiring<D>, faded: bool, waited: Duration) {
        let Retiring {
            outputs, session, ..
        } = entry;
        let stopped = outputs.len();
        let (capture, ring) = session.unzip();
        drop(capture.flatten());
        drop(outputs);
        if !faded {
            self.log.log(|| {
                format!(
                    "{stopped} output(s) still fading after {} ms: stopped anyway",
                    waited.as_millis()
                )
            });
        }
        if let Some(ring) = ring {
            let captured = ring.frames_written();
            drop(ring);
            self.log.log(|| {
                format!(
                    "session ended: the capture and {stopped} output(s) stopped in {} ms; \
                     {captured} frames captured",
                    waited.as_millis()
                )
            });
        }
    }

    /// Logs each volume that moved and has rested [`VOLUME_LOG_PAUSE`], and
    /// lets go of a phone's hold that rested as long.
    fn log_rested_volumes(&mut self, now: Instant) {
        let rested = |at: &Instant| now.saturating_duration_since(*at) >= VOLUME_LOG_PAUSE;
        let released: Vec<String> = self
            .phone_holds
            .iter()
            .filter(|&(_, at)| rested(at))
            .map(|(id, _)| id.clone())
            .collect();
        for id in released {
            self.phone_holds.remove(&id);
            if let Some(airplay) = self.airplay.as_mut() {
                airplay.set_volume_dragging(&id, false);
            }
        }
        let rested: Vec<VolumeMove> = self
            .volume_moves
            .iter()
            .filter(|&(_, at)| rested(at))
            .map(|(moved, _)| moved.clone())
            .collect();
        let limited = match self.session.as_ref() {
            Some(session) if rested.iter().any(|m| matches!(m, VolumeMove::Output(_))) => {
                session.equalizer.take_gain_reduction_db()
            }
            _ => 0.0,
        };
        for moved in rested {
            self.volume_moves.remove(&moved);
            match moved {
                VolumeMove::Master => self
                    .log
                    .log(|| format!("master volume: {}", logged_volume(self.policy.master()))),
                VolumeMove::Output(id) => self.log.log(|| {
                    let gain = self.policy.params(&id).gain;
                    format!(
                        "output {} volume: {} (gain {gain:.3}, EQ limiter took up to {limited:.2} dB)",
                        label(&self.names, &id),
                        logged_volume(self.policy.settings(&id).volume),
                    )
                }),
                VolumeMove::AirPlay(id) => {
                    if let Some(airplay) = self.airplay.as_ref() {
                        airplay.log_row(&id);
                    }
                }
                VolumeMove::Zones => self.log.log(|| {
                    let zones = &self.zone_volumes;
                    let named: Vec<String> = zones
                        .names
                        .iter()
                        .map(|(name, volume)| format!("\"{name}\" {}", logged_volume(*volume)))
                        .collect();
                    format!(
                        "zone volumes: {} ({} local, {} AirPlay and {} Cast speaker(s) in a zone)",
                        named.join(", "),
                        zones.outputs.len(),
                        zones.airplay.len(),
                        zones.cast.len()
                    )
                }),
            }
        }
    }

    /// Logs each playing output's clock queue once its probe has every
    /// sample.
    fn log_clock_queues(&mut self) {
        if !self.log.enabled() {
            return;
        }
        let Some(session) = &self.session else {
            return;
        };
        for (id, playing) in &session.outputs {
            if let Some(queue) = playing.handle.clock_queue() {
                let name = self.names.get(id).map_or(id.as_str(), String::as_str);
                self.log.log(|| describe_clock_queue(name, &queue));
            }
        }
    }

    /// Logs each playing output's re-anchors and followed clock rate, as the
    /// Mac does (S207).
    fn log_drift(&mut self, now: Instant) {
        if !self.log.enabled() {
            return;
        }
        let Some(session) = self.session.as_mut() else {
            return;
        };
        for (id, playing) in &mut session.outputs {
            let control = &playing.control;
            for line in playing.drift.lines(
                &label(&self.names, id),
                control.stall_reanchors(),
                control.late_reanchors(),
                control.followed_ppm(),
                now,
            ) {
                self.log.log(|| line);
            }
        }
    }

    /// Logs each playing output's peak and RMS every [`LEVEL_INTERVAL`],
    /// read from the atomics its renderer keeps.
    fn log_levels_if_due(&mut self, now: Instant) {
        if !self.log.enabled() {
            return;
        }
        let Some(session) = &self.session else {
            return;
        };
        match self.last_levels {
            Some(at) if now.saturating_duration_since(at) < LEVEL_INTERVAL => return,
            None => {
                self.last_levels = Some(now);
                return;
            }
            Some(_) => self.last_levels = Some(now),
        }
        for (id, playing) in &session.outputs {
            if let Some((peak, rms)) = playing.control.take_level() {
                self.log.log(|| {
                    format!(
                        "output {} level: peak {peak:.1} dBFS, RMS {rms:.1} dBFS",
                        label(&self.names, id)
                    )
                });
            }
        }
    }

    /// Logs how the session is doing, at most every [`STATUS_INTERVAL`]:
    /// the frames captured, and each playing output's delay, volume and
    /// reader counters, all read from the atomics the audio threads keep.
    fn log_status_if_due(&mut self, now: Instant) {
        if !self.log.enabled() {
            return;
        }
        let Some(session) = &self.session else {
            return;
        };
        let frames = session.ring.frames_written();
        let Some(span) = status_due(&mut self.last_status, now, frames) else {
            return;
        };
        self.log.log(|| {
            let outputs: Vec<OutputStatus> = session
                .outputs
                .iter()
                .map(|(id, playing)| OutputStatus {
                    label: label(&self.names, id),
                    hold_back_ms: self.policy.hold_back_ms(id),
                    delay_frames: playing.control.delay_frames(),
                    volume: self.policy.settings(id).volume,
                    gain: playing.gain.get(),
                    lag_frames: playing.control.lag_frames(),
                    counters: playing.control.counters(),
                    slowed_frames: playing.control.slowed_frames(),
                    sped_frames: playing.control.sped_frames(),
                    shortfall_frames: playing.control.shortfall_frames(),
                    shortage_frames: playing.control.shortage_frames(),
                    least_slack_ns: playing.control.least_slack_ns(),
                    wakes: playing.handle.wakes(),
                })
                .collect();
            let airplay = self.airplay.as_ref().and_then(AirPlaySpeakers::status);
            describe_status(
                &session.source,
                span,
                session
                    .capture
                    .as_ref()
                    .map(CaptureHandle::glitches)
                    .unwrap_or_default(),
                &outputs,
                airplay.as_deref(),
            )
        });
    }

    /// Gives a playing output its current hold-back; one that didn't change
    /// doesn't re-anchor its reader. Returns whether it changed.
    fn apply_delay(&self, id: &str) -> bool {
        let Some(playing) = self.session.as_ref().and_then(|s| s.outputs.get(id)) else {
            return false;
        };
        let frames = self.policy.params(id).delay_frames;
        if playing.control.delay_frames() == frames {
            return false;
        }
        playing.control.set_delay_frames(frames);
        true
    }

    /// Lets go of the held start leads (S328) of the outputs that no longer
    /// count: one whose device is listed once its new renderer published its
    /// own lead or [`BRIEF_LOSS_POLLS`] went by, one whose device is missing
    /// once the policy stops counting it, and one switched off or the
    /// reference at once. `polled` counts a poll.
    fn release_held_leads(&mut self, polled: bool) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let policy = &self.policy;
        let present = &self.present;
        let outputs = &session.outputs;
        session.held_leads.retain(|id, held| {
            if polled {
                held.polls_left = held.polls_left.saturating_sub(1);
            }
            if !policy.settings(id).enabled {
                return false;
            }
            if !present.iter().any(|endpoint| endpoint.id == *id) {
                return policy.counts_while_lost(id);
            }
            policy.reference() != Some(id.as_str())
                && held.polls_left > 0
                && !outputs
                    .get(id)
                    .is_some_and(|playing| playing.control.start_lead_frames().is_some())
        });
    }

    /// Gives every playing output its current hold-back, after the outputs
    /// taking part, an offset, the reference, the AirPlay condition or L
    /// changed (S177): an increase inserts that much silence, a decrease
    /// skips forward, and an output whose hold-back is unchanged gets no
    /// call.
    fn retime(&self) {
        if let Some(session) = &self.session {
            for (id, held) in &session.held_leads {
                held.lead.set_hold_back(self.policy.params(id).delay_frames);
            }
        }
        for id in self.playing_ids() {
            if self.apply_delay(&id) {
                self.log.log(|| {
                    format!(
                        "output {} delay now {} ms ({} frames)",
                        label(&self.names, &id),
                        self.policy.hold_back_ms(&id),
                        self.policy.params(&id).delay_frames
                    )
                });
            }
        }
    }

    /// Gives every output but the one the master drives the gain of the
    /// master position `position`.
    fn set_others_master(&mut self, position: f64) {
        let before = self.policy.master();
        if self.policy.set_master(position) {
            for id in self.playing_ids() {
                self.apply_gain(&id);
            }
            let master = self.policy.master();
            if let Some(airplay) = self.airplay.as_mut()
                && master != before
            {
                airplay.set_master(master);
            }
            if let Some(cast) = self.cast.as_mut() {
                cast.set_master(master);
            }
            let after = self.policy.master();
            if after != before {
                let now = Instant::now();
                self.volume_moves.insert(VolumeMove::Master, now);
                for id in self.playing_ids() {
                    self.volume_moves.insert(VolumeMove::Output(id), now);
                }
            }
        }
    }

    /// Gives a playing output its current gain.
    fn apply_gain(&self, id: &str) {
        if let Some(session) = self.session.as_ref()
            && let Some(playing) = session.outputs.get(id)
        {
            let gain = solo_gain(
                self.calibration_solo.as_deref(),
                id,
                self.policy.params(id).gain,
            );
            let gain = if self.own_output_plays { 0.0 } else { gain };
            playing.gain.set(gain);
        }
    }

    /// Starts a session capturing `source`, or, while the last session's
    /// outputs still fade out (its capture holds the AirPlay feed and its
    /// outputs their endpoints), leaves it to the first poll after they have
    /// faded, at most [`STOP_FADE_CAP`] later (S186), so the UI thread never
    /// waits for a fade. A source that can't be captured is refused at once
    /// either way.
    fn begin_session(&mut self, source: &SourceId) -> Result<(), BackendError> {
        self.next_start = None;
        self.reap(false);
        if !self.last_session_fading() {
            return self.start_session(source);
        }
        self.capture_target(source, None)?;
        self.log
            .log(|| "the capture starts once the last session's outputs have faded out".to_owned());
        self.next_start = Some(source.clone());
        Ok(())
    }

    /// Takes the stall that ended output `id`'s stream (S326) and logs it.
    /// A first stall, or one after the reopened stream played
    /// [`RESTART_TRIAL_POLLS`], is opened again at once without a notice;
    /// returns true for one before that, which stays on, is told once
    /// ([`BackendEvent::OutputStalled`]) and waits [`STALL_RETRY_POLLS`]
    /// for its next try.
    fn note_stall(&mut self, id: &str, stall: Stall) -> bool {
        let again = self
            .stall_trials
            .get(id)
            .is_some_and(|trial| trial.polls > 0);
        let sign = match stall.sign {
            StallSign::FullPadding => "its buffer stayed full",
            StallSign::FrozenClock => "its device clock stood still",
            StallSign::Panicked => "its render loop panicked",
            StallSign::NoPull => "PipeWire stopped asking it for frames",
        };
        let next = if again {
            "it stalled again within five seconds of its reopen, so it stays on and is opened \
             again in about ten seconds"
        } else {
            "it is opened again"
        };
        self.log.log(|| {
            let what = if stall.sign == StallSign::Panicked {
                "stopped:".to_owned()
            } else {
                format!(
                    "stalled: it took no frame for {} ms,",
                    stall.span.as_millis()
                )
            };
            format!("output {} {what} {sign}; {next}", label(&self.names, id))
        });
        let trial = self
            .stall_trials
            .entry(id.to_owned())
            .or_insert(StallTrial {
                polls: 0,
                told: false,
            });
        trial.polls = 0;
        if !again {
            return false;
        }
        if !trial.told {
            trial.told = true;
            self.pending
                .push(BackendEvent::OutputStalled { id: id.to_owned() });
        }
        self.unplayable.insert(id.to_owned());
        self.stalled.insert(id.to_owned(), STALL_RETRY_POLLS);
        true
    }

    /// Ends at once, without a fade, the stream of each playing output that
    /// Windows invalidated under it (S330): its audio session said so, or
    /// its device now reports another format than the stream opened in.
    /// The same poll's [`Self::sync_outputs`] opens it again in the new
    /// format at its current hold-back, and as it takes part throughout, no
    /// other output is re-timed. A notice whose device still reports the
    /// stream's format changes nothing. Returns the outputs it ended: like
    /// one that stopped by itself, one whose device went away with its
    /// session is lost (S68).
    fn drop_reformatted_outputs(&mut self) -> Vec<String> {
        let noticed = self.driver.format_notices();
        let Some(session) = self.session.as_mut() else {
            return Vec::new();
        };
        if !noticed.is_empty()
            && let Some(capture) = session.capture.as_mut()
        {
            capture.format_changed();
        }
        let mut dropped = Vec::new();
        let marked: Vec<(String, bool, Option<RenderFormat>)> = session
            .outputs
            .iter()
            .filter_map(|(id, playing)| {
                let invalidated = playing.handle.invalidated();
                (invalidated || noticed.contains(id)).then(|| {
                    let opened = playing.handle.setup().map(|setup| setup.format);
                    (id.clone(), invalidated, opened)
                })
            })
            .collect();
        for (id, invalidated, opened) in marked {
            let now = match self.driver.output_format(&id) {
                Err(BackendError::NotResponding) => {
                    self.log.log(|| {
                        format!(
                            "output {}: Windows audio didn't answer its format read in time",
                            label(&self.names, &id)
                        )
                    });
                    None
                }
                read => read.ok(),
            };
            let changed = matches!((opened, now), (Some(opened), Some(now)) if opened != now);
            if !invalidated && !changed {
                continue;
            }
            if let Some(session) = self.session.as_mut()
                && let Some(playing) = session.outputs.remove(&id)
                && self.policy.settings(&id).enabled
            {
                keep_lead(&mut session.held_leads, &id, &playing.control);
            }
            // Written once the old stream is released (S126).
            self.log.log(|| {
                let (opened, now) = (describe_format(opened), describe_format(now));
                let output = label(&self.names, &id);
                if changed {
                    format!(
                        "output {output}: its format changed from {opened} to {now}; it opens \
                         again in the new format"
                    )
                } else {
                    format!(
                        "output {output}: Windows disconnected its stream, opened in {opened}; \
                         it opens again in {now}"
                    )
                }
            });
            dropped.push(id);
        }
        dropped
    }

    /// Acts once on each playing output that ran away (S347): the first
    /// time, or [`RUNAWAY_RETRY_POLLS`] after its latest reopen, its stream
    /// ends at once, without a fade, its lead held, and the same poll's
    /// [`Self::sync_outputs`] opens it again; a second time within those
    /// polls it plays on and [`BackendEvent::OutputStruggling`] tells of it
    /// once. Returns the outputs it ended.
    fn drop_runaway_outputs(&mut self) -> Vec<String> {
        let Some(session) = self.session.as_mut() else {
            return Vec::new();
        };
        let percents: BTreeMap<String, u32> = session
            .outputs
            .iter()
            .map(|(id, playing)| (id.clone(), playing.control.starved_percent()))
            .collect();
        let mut dropped = Vec::new();
        for id in runaways(&percents) {
            let Some(playing) = session.outputs.get_mut(&id) else {
                continue;
            };
            if std::mem::replace(&mut playing.ran_away, true) {
                continue;
            }
            let percent = percents[&id];
            let step = self.runaway.ran_away(&id, self.polls);
            if step == RunawayStep::Reopen {
                self.relinked.insert(id.clone(), self.polls);
                if let Some(playing) = session.outputs.remove(&id)
                    && self.policy.settings(&id).enabled
                {
                    keep_lead(&mut session.held_leads, &id, &playing.control);
                }
                dropped.push(id.clone());
            } else if step == RunawayStep::Notice {
                self.pending
                    .push(BackendEvent::OutputStruggling { id: id.clone() });
            }
            // Written once a dropped stream is released (S126).
            self.log.log(|| {
                let next = match step {
                    RunawayStep::Reopen => "it opens again",
                    RunawayStep::Notice => {
                        "it ran away again within 30 s of its reopen, so it plays on with the \
                         struggling notice"
                    }
                    RunawayStep::Quiet => "it plays on",
                };
                format!(
                    "output {} ran away: {percent}% of its callbacks starved over 5 s while the \
                     capture wrote; {next}",
                    label(&self.names, &id)
                )
            });
        }
        dropped
    }

    /// Counts a poll of play for each reopened output that stalled (S326):
    /// once one has played [`RESTART_TRIAL_POLLS`], its stall is over, and
    /// a notice about it clears.
    fn tick_stall_trials(&mut self) {
        let Some(session) = &self.session else {
            return;
        };
        let mut over = Vec::new();
        self.stall_trials.retain(|id, trial| {
            if trial.polls == 0 || !session.outputs.contains_key(id) {
                return true;
            }
            trial.polls -= 1;
            if trial.polls > 0 {
                return true;
            }
            if trial.told {
                over.push(id.clone());
            }
            false
        });
        for id in over {
            self.log.log(|| {
                format!(
                    "output {} has played five seconds since its reopen: no longer stalled",
                    label(&self.names, &id)
                )
            });
            self.pending.push(BackendEvent::OutputPlaysAgain { id });
        }
    }

    /// Starts the session again once a sender's feed (AirPlay or Google
    /// Cast), which an earlier capture let go while Windows audio hung still
    /// held when it started, is back in its slot: the capture can't take a
    /// feed while it runs, as for Retry. Streaming stays on meanwhile.
    fn take_back_feed(&mut self) {
        // A capture opened again takes the feeds that are back itself.
        let Some((source, missing)) = self
            .session
            .as_ref()
            .filter(|session| session.capture.is_some())
            .map(|session| (session.source.clone(), session.waits_for_feed))
        else {
            return;
        };
        let airplay_back = missing.airplay && self.feed.as_ref().is_some_and(FeedSlot::is_free);
        let cast_back = missing.cast && self.cast.as_ref().is_some_and(CastSpeakers::is_free);
        if !airplay_back && !cast_back {
            return;
        }
        let sender = if airplay_back {
            "AirPlay"
        } else {
            "Google Cast"
        };
        self.log.log(|| {
            format!(
                "the {sender} feed is back from the capture that hung: the capture starts again \
                 to feed the speakers"
            )
        });
        self.end_session();
        if let Err(error) = self.begin_session(&source) {
            self.log
                .log(|| format!("the capture couldn't start again with the feed: {error}"));
            self.airplay_streaming(false);
            self.release_busy();
            self.pending.push(BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(error),
            });
        }
    }

    /// Takes the system's suspend and resume notices, and a poll more than
    /// [`RESUME_GAP`] of wall time after the last as a resume whose notice
    /// was missed (S332). A resume opens the resume window: a lost capture's
    /// tries start then, and the spans counted in wall time start over. The
    /// window's end is logged with the capture's state.
    fn follow_power(&mut self) {
        let now = self.driver.wall_clock();
        let ran = self.driver.awake_clock();
        let gap = self.power.awake.and_then(|(last, ran_then)| {
            let wall = now.duration_since(last).ok()?;
            Some(wall.saturating_sub(ran.saturating_sub(ran_then)))
        });
        let mut found = None;
        for notice in self.driver.power_notices() {
            match notice {
                PowerNotice::Suspend if self.power.suspended.is_none() => {
                    self.power.suspended = Some(now);
                    let at = self.on_demand_now(Instant::now());
                    self.on_demand.set_asleep(true, at);
                    self.note_sleep_playback();
                    self.cancel_fresh_restarts_for_sleep();
                    if let Some(airplay) = self.airplay.as_mut() {
                        airplay.sleeping();
                    }
                    if let Some(cast) = self.cast.as_mut() {
                        cast.set_asleep(true);
                    }
                    self.log.log(|| {
                        "the PC is going to sleep: a capture lost now is opened again once it \
                         wakes"
                            .to_owned()
                    });
                }
                // Windows tells a wake the user started twice.
                PowerNotice::Resume if self.power.suspended.is_some() || self.power.window == 0 => {
                    found = Some(ResumeFound::Notice);
                }
                PowerNotice::Suspend | PowerNotice::Resume => {}
            }
        }
        // A suspend that polls go on after for longer didn't sleep, or its
        // resume notice went missing: a lost capture mustn't wait for good.
        let suspend_over = self
            .power
            .suspended
            .and_then(|since| now.duration_since(since).ok())
            .is_some_and(|span| span > RESUME_GAP);
        if found.is_none() && (suspend_over || gap.is_some_and(|gap| gap > RESUME_GAP)) {
            found = Some(ResumeFound::Clock);
        }
        match found {
            Some(found) => self.resume(found, now, gap),
            None if self.power.window > 0 => {
                self.power.window -= 1;
                if self.power.window == 0 {
                    let state = match &self.session {
                        None => "no capture runs",
                        Some(session) if session.reopen.is_some() => {
                            "the capture is still being opened again"
                        }
                        Some(_) => "the capture runs",
                    };
                    self.log
                        .log(|| format!("the 60 s after the wake are over: {state}"));
                }
            }
            None => {}
        }
    }

    /// The PC woke, as `found` showed, at wall time `now`, `gap` after the
    /// poll before (S332).
    fn resume(&mut self, found: ResumeFound, now: SystemTime, gap: Option<Duration>) {
        // Without a suspend notice (Linux, or one Windows missed) the reading before the gap stands for the sleep.
        if self.power.suspended.is_none() {
            self.note_sleep_playback();
        }
        if let Some(pending) = self.wake_resume.as_mut() {
            pending.woke_at = Some(Instant::now());
        }
        // A suspend taken in this same poll slept for the gap.
        let asleep = self
            .power
            .suspended
            .take()
            .and_then(|since| now.duration_since(since).ok())
            .filter(|span| !span.is_zero())
            .or(gap)
            .unwrap_or_default();
        self.power.window = RESUME_WINDOW_POLLS;
        let at = self.on_demand_now(Instant::now());
        self.on_demand.set_asleep(false, at);
        // The next windows start here: Windows' clock ran on over the sleep,
        // which is no pause in a song (S482).
        self.on_demand_fed = None;
        if let Some(session) = self.session.as_mut() {
            if let Some(reopen) = session.reopen.as_mut() {
                reopen.wait = reopen.wait.min(RESTART_DELAY_POLLS);
            }
            if let Some(app) = session.unwatched.as_mut() {
                app.checked = Some(Instant::now());
            }
        }
        for refusal in self.refused.values_mut().filter(|refusal| !refusal.told) {
            refusal.left = REFUSED_NOTICE_POLLS;
        }
        // A sleep whose suspend notice went missing cancels them here.
        self.cancel_fresh_restarts_for_sleep();
        let (at, awake) = (Instant::now(), self.driver.awake_clock());
        let from = self.power.ran_from.replace((at, awake));
        let slept = from.map(|(since, awake_then)| {
            let ran = at.saturating_duration_since(since);
            ran.saturating_sub(awake.saturating_sub(awake_then))
        });
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.woke(slept.unwrap_or_default());
        }
        if let Some(cast) = self.cast.as_mut() {
            cast.set_asleep(false);
        }
        self.pending.push(BackendEvent::Woke);
        let by = match found {
            ResumeFound::Notice => "as Windows' resume notice said",
            ResumeFound::Clock => "as the clock showed",
        };
        self.log.log(|| {
            format!(
                "the PC woke after {:.0} s asleep, {by}; a capture lost now is opened again for \
                 the next 60 s",
                asleep.as_secs_f64()
            )
        });
    }

    /// A sleep notes the player the newest reading shows playing, while
    /// streaming runs (S465); a new sleep replaces what the last one noted.
    fn note_sleep_playback(&mut self) {
        self.wake_resume = None;
        if !self.resume_after_sleep {
            return;
        }
        let streaming = self.session.is_some();
        let reading = self.track_info.latest().and_then(|(session, _)| session);
        match wake_resume::noted(true, streaming, reading) {
            Some(noted) => {
                self.log.log(|| {
                    let player = app_label(&noted.app_id);
                    format!("resume after sleep: noted {player} playing")
                });
                self.wake_resume = Some(Pending {
                    noted,
                    woke_at: None,
                    back_at: None,
                    user_acted: false,
                    stale: self
                        .airplay
                        .as_ref()
                        .map_or_else(Vec::new, AirPlaySpeakers::playing),
                    capture_back_at: None,
                });
            }
            None => self.log.log(|| {
                let why = if streaming {
                    "no player read as playing"
                } else {
                    "streaming is off"
                };
                format!("resume after sleep: nothing noted, {why}")
            }),
        }
    }

    /// At each poll from the wake until the verdict (S465): the outputs are
    /// back once streaming runs with its capture open again (S332) and, with
    /// an AirPlay speaker switched on, listed or not, one plays that did not play at the sleep, was
    /// seen not playing since, or plays on 12 s after the capture is back; a
    /// reading after that may decide.
    fn wake_resume_tick(&mut self) {
        let Some(woke_at) = self
            .wake_resume
            .as_ref()
            .and_then(|pending| pending.woke_at)
        else {
            return;
        };
        let now = Instant::now();
        let streaming = self.session.is_some();
        let capture_back = self
            .session
            .as_ref()
            .is_some_and(|session| session.reopen.is_none());
        let airplay = self
            .airplay
            .as_ref()
            .map(|airplay| (!airplay.enabled_ids().is_empty(), airplay.playing()));
        let latest = self.track_info.latest();
        let Some(pending) = self.wake_resume.as_mut() else {
            return;
        };
        pending.capture_back_at = capture_back.then(|| *pending.capture_back_at.get_or_insert(now));
        let survived = pending
            .capture_back_at
            .is_some_and(|at| now.saturating_duration_since(at) >= wake_resume::SURVIVED_AFTER);
        let airplay_back = airplay.is_none_or(|(chosen, playing)| {
            wake_resume::airplay_back(&mut pending.stale, &playing, survived) || !chosen
        });
        let back = capture_back && airplay_back;
        if back && pending.back_at.is_none() {
            pending.back_at = Some(now);
        }
        // A reading the reader made before the sleep may be taken just after the wake.
        if let Some((Some(session), at)) = latest
            && at >= woke_at + POLL_INTERVAL
            && session.app_id == pending.noted.app_id
            && session.playing
        {
            pending.user_acted = true;
        }
        let after = latest
            .filter(|(_, at)| pending.back_at.is_some_and(|back_at| *at > back_at))
            .map(|(session, _)| session);
        let verdict = wake_resume::decide(
            self.resume_after_sleep,
            Some(&pending.noted),
            streaming,
            pending.user_acted,
            pending.back_at.is_some(),
            after,
            now.saturating_duration_since(woke_at),
        );
        if verdict == Verdict::Wait {
            return;
        }
        let player = app_label(&pending.noted.app_id).to_owned();
        self.wake_resume = None;
        match verdict {
            Verdict::Resume => {
                self.log
                    .log(|| format!("resume after sleep: play sent to {player}"));
                self.track_info.send(Transport::Play);
            }
            Verdict::Skip(reason) => self
                .log
                .log(|| format!("resume after sleep: skipped for {player}, {reason}")),
            Verdict::Wait => {}
        }
    }

    /// Lets go of the running session's capture, lost because Windows audio
    /// restarted or its device went away, and opens only the capture again
    /// [`RESTART_DELAY_POLLS`] polls later, up to [`RESTART_TRIES`] times
    /// (S329). The outputs keep their readers and hold-backs on the same
    /// ring and play silence meanwhile; the AirPlay and Google Cast speakers
    /// stay in the stream.
    fn lose_capture(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let quiet = session
            .capture
            .as_ref()
            .is_some_and(|capture| capture.went_quiet());
        drop(session.capture.take());
        session.unwatched = None;
        session.reopen = Some(CaptureReopen {
            wait: RESTART_DELAY_POLLS,
            tries_left: RESTART_TRIES - 1,
            busy_since: None,
            away: false,
        });
        if quiet {
            self.log.log(|| {
                "the input device delivered no packet for 2 s, so its capture counts as lost"
                    .to_owned()
            });
        }
        self.log.log(|| {
            format!(
                "the capture was lost: {AUDIO_SYSTEM} audio restarted or its device went away; \
                 it opens again in a moment while the outputs play on"
            )
        });
    }

    /// Opens the lost capture of the running session again once its wait
    /// is over (S329). Back in the way the session started with, it takes
    /// its place and starts the trial of a restarted capture; back at
    /// another rate or channel count, the session starts again (S20). A
    /// failed try waits for the next while tries are left and it may work
    /// later; after the last, streaming stops (S21), unless the captured app
    /// quit and the setting moves to the whole system (S227). An input that
    /// another app holds takes no try: it is tried every
    /// [`BUSY_RETRY_POLLS`] for as long as it stays held (S333). An input
    /// device no longer listed takes no try either: the capture waits until
    /// it is listed again (S329). From a
    /// suspend notice until the resume no try is made; in a resume window,
    /// a try that fails as one that may pass, or doesn't answer in time, is
    /// followed by another until the window ends (S332).
    fn reopen_capture_when_due(&mut self) {
        if self.power.suspended.is_some() {
            return;
        }
        let in_window = self.power.window > 0;
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let Some(reopen) = session.reopen.as_mut() else {
            return;
        };
        if reopen.away && reopen.wait == 0 {
            return;
        }
        reopen.wait = reopen.wait.saturating_sub(1);
        if reopen.wait > 0 {
            return;
        }
        let tries_left = reopen.tries_left;
        let busy_since = reopen.busy_since;
        let away = reopen.away;
        let source = session.source.clone();
        let app_executable = session.app_executable.clone();
        let ring = Arc::clone(&session.ring);
        let started_as = session.started_as;
        // The lost capture's thread, let go while Windows audio hangs, may
        // still hold the ring's writer: that try fails as one Windows audio
        // didn't answer, and the next may work.
        let mut writer_held = false;
        let opened = match self.capture_target(&source, app_executable.as_deref()) {
            Ok((target, _)) => match ring.writer() {
                Some(writer) => self
                    .open_capture(&target, writer)
                    .map(|opened| (target, opened)),
                None => {
                    writer_held = true;
                    Err(BackendError::NotResponding)
                }
            },
            Err(error) => Err(error),
        };
        match opened {
            Ok((target, (capture, equalizer, waits_for_feed))) => {
                let now_as = capture.setup();
                if another_format(started_as, now_as) {
                    drop(capture);
                    self.log.log(|| {
                        "the capture is back at another rate or channel count: the session \
                         starts again"
                            .to_owned()
                    });
                    self.end_session();
                    self.next_start = Some(source);
                    self.start_when_faded();
                    return;
                }
                let unwatched = self.unwatched_app(&target, &capture);
                if let Some(session) = self.session.as_mut() {
                    session.capture = Some(capture);
                    session.unwatched = unwatched;
                    session.target = target;
                    session.equalizer = equalizer;
                    session.waits_for_feed = waits_for_feed;
                    session.reopen = None;
                    session.trial_polls = RESTART_TRIAL_POLLS;
                }
                // The new capture knows no route and no call yet (S485).
                self.routing.route = None;
                self.routing.left_out.clear();
                self.sync_call_listeners();
                if let Some(since) = busy_since {
                    self.log.log(|| {
                        format!(
                            "the other app let go of the input after {:.1} s",
                            since.elapsed().as_secs_f64()
                        )
                    });
                    self.pending.push(BackendEvent::CaptureFree);
                } else if away {
                    self.pending.push(BackendEvent::CaptureFree);
                }
                self.log
                    .log(|| "the capture runs again; the outputs played on".to_owned());
            }
            Err(error @ BackendError::DeviceBusy) => {
                if busy_since.is_none() {
                    self.log.log(|| {
                        format!(
                            "the capture couldn't open again: {error} It tries again every 3 s \
                             while the outputs play on."
                        )
                    });
                    self.pending.push(BackendEvent::CaptureBusy);
                }
                if let Some(session) = self.session.as_mut() {
                    session.reopen = Some(CaptureReopen {
                        wait: BUSY_RETRY_POLLS,
                        tries_left,
                        busy_since: Some(busy_since.unwrap_or_else(Instant::now)),
                        away,
                    });
                }
            }
            Err(BackendError::InputGone) => {
                if !away {
                    self.log.log(|| {
                        "the capture's input device is no longer listed: it opens again once the \
                         device is listed, while the outputs play on"
                            .to_owned()
                    });
                    self.pending.push(BackendEvent::InputAway);
                }
                if let Some(session) = self.session.as_mut() {
                    session.reopen = Some(CaptureReopen {
                        wait: 0,
                        tries_left,
                        busy_since,
                        away: true,
                    });
                }
            }
            Err(error) if in_window && (writer_held || may_start_later(&error)) => {
                self.log.log(|| {
                    let why = if writer_held {
                        "the lost capture still holds the ring.".to_owned()
                    } else {
                        error.to_string()
                    };
                    format!(
                        "the capture couldn't open again yet after the wake: {why} It tries \
                         again in a moment."
                    )
                });
                if let Some(session) = self.session.as_mut() {
                    session.reopen = Some(CaptureReopen {
                        wait: RESTART_DELAY_POLLS,
                        tries_left,
                        busy_since,
                        away,
                    });
                }
            }
            Err(error) if in_window && answered_late(&error) => {
                self.log.log(|| {
                    format!(
                        "the capture didn't open again in time after the wake: {error} It tries \
                         again in about ten seconds."
                    )
                });
                if let Some(session) = self.session.as_mut() {
                    session.reopen = Some(CaptureReopen {
                        wait: STALL_RETRY_POLLS,
                        tries_left,
                        busy_since,
                        away,
                    });
                }
            }
            Err(error) if tries_left > 0 && (writer_held || may_start_later(&error)) => {
                self.log.log(|| {
                    if writer_held {
                        "the capture couldn't open again yet: the lost capture still holds the \
                         ring. It tries again in a moment."
                            .to_owned()
                    } else {
                        format!(
                            "the capture couldn't open again yet: {error} It tries again in a \
                             moment."
                        )
                    }
                });
                if let Some(session) = self.session.as_mut() {
                    session.reopen = Some(CaptureReopen {
                        wait: RESTART_DELAY_POLLS,
                        tries_left: tries_left - 1,
                        busy_since,
                        away,
                    });
                }
            }
            Err(BackendError::SourceGone)
                if self.decide_quit(&source, Streaming::Rebuilding)
                    == SourceQuitAction::SwitchToSystem =>
            {
                self.switch_to_system();
            }
            Err(error) => {
                self.log
                    .log(|| format!("the capture couldn't open again: {error}"));
                self.end_session();
                self.stop_for(error);
            }
        }
    }

    /// Ends streaming after the capture couldn't start: the network
    /// speakers leave the stream, and the UI hears why (S21); a source whose
    /// app quit stops as at a quit while streaming (S142, S227 e).
    fn stop_for(&mut self, error: BackendError) {
        self.airplay_streaming(false);
        self.release_busy();
        let reason = match error {
            BackendError::SourceGone => StopReason::SourceQuit,
            error => StopReason::CaptureFailed(error),
        };
        self.pending.push(BackendEvent::Stopped { reason });
    }

    /// Ends the wait of every output reported busy, once streaming stopped:
    /// nothing plays to them now. A later session tells again of one whose
    /// device is still held. The outputs that couldn't play are forgotten
    /// too: a device that goes away while nothing streams isn't lost. So is
    /// the wait of one that didn't answer in time: a new session tries it
    /// at once.
    fn release_busy(&mut self) {
        self.unplayable.clear();
        self.lost.clear();
        self.stalled.clear();
        self.hung.clear();
        for (id, refusal) in std::mem::take(&mut self.refused) {
            if refusal.told {
                self.pending.push(BackendEvent::OutputPlaysAgain { id });
            }
        }
        for (id, trial) in std::mem::take(&mut self.stall_trials) {
            if trial.told {
                self.pending.push(BackendEvent::OutputPlaysAgain { id });
            }
        }
        for id in self.runaway.clear() {
            self.pending.push(BackendEvent::OutputPlaysAgain { id });
        }
        for id in std::mem::take(&mut self.busy).into_keys() {
            self.pending.push(BackendEvent::OutputFree { id });
        }
    }

    /// Whether an ended session's outputs are still fading out.
    fn last_session_fading(&self) -> bool {
        self.retiring.iter().any(|entry| entry.session.is_some())
    }

    /// Starts the session that waits for the last one's outputs to fade, once
    /// they have; a capture that can't start then ends it with that reason,
    /// unless a switch can give way to the source before it (S141).
    fn start_when_faded(&mut self) {
        if self.last_session_fading() {
            return;
        }
        let Some(source) = self.next_start.take() else {
            return;
        };
        let from = self.switch_from.take();
        match self.start_rebuilt(&source) {
            Ok(()) => self.follow_device_volumes(),
            Err(error) => {
                self.log.log(|| format!("the start failed: {error}"));
                if let Some(from) = from
                    && self.start_old_source(from, &error, true)
                {
                    self.follow_device_volumes();
                    return;
                }
                self.stop_for(error);
            }
        }
    }

    /// What the running session plays, for a switch away from it; while a
    /// switch waits, what the session before it played, since the waiting
    /// source never played; while an old source that a failed switch gave
    /// way to waits for the fade, that source.
    fn switch_origin(&self) -> Option<SwitchFrom> {
        let Some(session) = &self.session else {
            if self.switch_from.is_some() {
                return self.switch_from.clone();
            }
            return self.next_start.as_ref().map(|source| {
                let pair = match source {
                    SourceId::Input { endpoint_id } => Some((
                        endpoint_id.clone(),
                        self.input_pairs.get(endpoint_id).copied().unwrap_or(0),
                    )),
                    _ => None,
                };
                SwitchFrom {
                    source: source.clone(),
                    pair,
                }
            });
        };
        let pair = match &session.target {
            CaptureTarget::Input { endpoint_id, pair } => Some((endpoint_id.clone(), *pair)),
            CaptureTarget::Loopback(_) | CaptureTarget::Mix(_) => None,
        };
        Some(SwitchFrom {
            source: session.source.clone(),
            pair,
        })
    }

    /// Starts the source the last session played again, on the channel pair
    /// it played, after `error` kept the new one from starting (S141); the
    /// AirPlay and Google Cast speakers never left the stream. `faded` says
    /// whether the old outputs are done fading, so it can start at once.
    /// Returns whether it started; if not, the new pair stays stored.
    fn start_old_source(&mut self, from: SwitchFrom, error: &BackendError, faded: bool) -> bool {
        let new_pair = from.pair.as_ref().map(|(endpoint_id, _)| {
            let pair = self.input_pairs.get(endpoint_id).copied().unwrap_or(0);
            (endpoint_id.clone(), pair)
        });
        if let Some((endpoint_id, pair)) = &from.pair {
            self.set_input_pair(endpoint_id, *pair);
        }
        let started = if faded {
            self.start_session(&from.source)
        } else {
            self.begin_session(&from.source)
        };
        match started {
            Ok(()) => {
                self.log.log(|| {
                    format!(
                        "the new source couldn't start, so {} plays again; the AirPlay and Google \
                         Cast speakers stayed in the stream",
                        describe_source(&from.source)
                    )
                });
                self.pending.push(BackendEvent::SwitchFailed {
                    error: error.clone(),
                });
                true
            }
            Err(again) => {
                self.log
                    .log(|| format!("the source before it couldn't start again either: {again}"));
                if let Some((endpoint_id, pair)) = new_pair {
                    self.set_input_pair(&endpoint_id, pair);
                }
                false
            }
        }
    }

    /// Starts the session that waited for the last one to fade, or a capture
    /// lost a moment ago. Its app quitting meanwhile counts as a quit while
    /// streaming (spec S227 e): set to switch, the whole system starts instead.
    fn start_rebuilt(&mut self, source: &SourceId) -> Result<(), BackendError> {
        match self.start_session(source) {
            Err(BackendError::SourceGone)
                if self.decide_quit(source, Streaming::Rebuilding)
                    == SourceQuitAction::SwitchToSystem =>
            {
                self.log.log(|| {
                    "the captured app quit before its capture started: capturing the whole \
                     system instead, as set"
                        .to_owned()
                });
                self.silence_before_system();
                self.start_session(&SourceId::WholeSystem)?;
                self.pending.push(BackendEvent::SwitchedToSystem);
                Ok(())
            }
            result => result,
        }
    }

    /// What the setting makes of the quit of `source`'s app (spec S227). The
    /// capture itself reports that its app ended, so the source's own
    /// process ID names the app that quit.
    fn decide_quit(&mut self, source: &SourceId, streaming: Streaming) -> SourceQuitAction {
        // A mix's capture reports a quit once all of its apps quit.
        let root_pid = match source {
            SourceId::App { root_pid } => root_pid,
            SourceId::Apps { root_pids, .. } if !root_pids.is_empty() => &root_pids[0],
            _ => return SourceQuitAction::Keep,
        };
        let app = root_pid.to_string();
        let source = AudioSource::App {
            bundle_id: app.clone(),
        };
        self.quit_watch.app_exited(&source, Some(&app), streaming)
    }

    /// Puts the quit app's output back and moves the default, or holds it
    /// out, before the whole system's capture starts, as a picked source
    /// does: its first block would otherwise play twice (S469, S470, S471).
    fn silence_before_system(&mut self) {
        self.sync_app_output(true);
        self.sync_default_output(true);
    }

    /// Ends the session whose app quit and goes on with the whole system, as
    /// a change of source does: the outputs fade over and the AirPlay
    /// speakers stay in the stream (spec S186, S227).
    fn switch_to_system(&mut self) {
        self.log
            .log(|| "the captured app quit: capturing the whole system instead, as set".to_owned());
        self.end_session();
        self.silence_before_system();
        let started = self.begin_session(&SourceId::WholeSystem);
        self.follow_device_volumes();
        match started {
            Ok(()) => self.pending.push(BackendEvent::SwitchedToSystem),
            Err(error) => {
                self.log
                    .log(|| format!("the whole system couldn't be captured: {error}"));
                self.airplay_streaming(false);
                self.release_busy();
                self.pending.push(BackendEvent::Stopped {
                    reason: StopReason::SystemSwitchFailed(error),
                });
            }
        }
    }

    /// What capturing `source` opens, from the running processes where it
    /// names apps, and for "all except" from the apps with audio sessions.
    /// A single app's top process must run `app_executable` when one is
    /// given, and the executable it runs comes back with the capture.
    fn capture_target(
        &mut self,
        source: &SourceId,
        app_executable: Option<&str>,
    ) -> Result<(CaptureTarget, Option<String>), BackendError> {
        let own_pid = self.driver.own_pid();
        let target = match source {
            SourceId::WholeSystem | SourceId::Input { .. } => {
                decide_capture(source, own_pid, &ProcessTable::default(), &self.input_pairs)
            }
            SourceId::App { root_pid } => {
                let processes = self.driver.processes()?;
                let runs = processes
                    .get(*root_pid)
                    .map(|entry| entry.executable.clone());
                // The app's process ID may have gone to another app since.
                if let (Some(expected), Some(executable)) = (app_executable, &runs)
                    && !expected.eq_ignore_ascii_case(executable)
                {
                    return Err(BackendError::SourceGone);
                }
                return decide_capture(source, own_pid, &processes, &self.input_pairs)
                    .map(|target| (target, runs));
            }
            SourceId::Apps {
                root_pids,
                executables,
            } => {
                let processes = self.driver.processes()?;
                // Without the sessions, the chosen top processes still play.
                let sessions = self.driver.session_pids().unwrap_or_default();
                decide_apps_capture(&processes, &sessions, own_pid, root_pids, executables)
            }
            SourceId::AppsExcept { executables } => {
                let processes = self.driver.processes()?;
                let sessions = self.driver.session_pids()?;
                Ok(decide_except_capture(
                    &processes,
                    &sessions,
                    own_pid,
                    executables,
                ))
            }
        };
        target.map(|target| (target, None))
    }

    /// The capture a mix's follow moves to. A mix whose top processes all
    /// quit may still play an instance only the audio sessions name, so a
    /// list that can't be read then decides nothing.
    fn follow_target(&mut self, source: &SourceId) -> Result<CaptureTarget, BackendError> {
        let SourceId::Apps {
            root_pids,
            executables,
        } = source
        else {
            return self.capture_target(source, None).map(|(target, _)| target);
        };
        let processes = self.driver.processes()?;
        let sessions = self.driver.session_pids();
        let target = decide_apps_capture(
            &processes,
            sessions.as_deref().unwrap_or_default(),
            self.driver.own_pid(),
            root_pids,
            executables,
        );
        match (target, sessions) {
            (Err(BackendError::SourceGone), Err(error)) => Err(error),
            (target, _) => target,
        }
    }

    /// Starts a session capturing `source` now, after the running one ended.
    fn start_session(&mut self, source: &SourceId) -> Result<(), BackendError> {
        if matches!(source, SourceId::Input { .. })
            && let Ok(readings) = self.driver.inputs()
        {
            self.note_inputs(&listed_inputs(&readings));
        }
        let (target, app_executable) = self.capture_target(source, None)?;
        let ring = Ring::for_rate(SESSION_RATE).map_err(|_| BackendError::UnsupportedFormat)?;
        let writer = ring.writer().ok_or(BackendError::UnsupportedFormat)?;
        let (capture, equalizer, waits_for_feed) = self.open_capture(&target, writer)?;
        let unwatched = self.unwatched_app(&target, &capture);
        self.log.log(|| self.policy.describe_lead());
        self.policy.end_brief_losses();
        self.session = Some(Session {
            source: source.clone(),
            app_executable,
            target,
            ring,
            started_as: capture.setup(),
            capture: Some(capture),
            reopen: None,
            equalizer,
            outputs: BTreeMap::new(),
            trial_polls: 0,
            waits_for_feed,
            logged_lead: None,
            unwatched,
            held_leads: BTreeMap::new(),
            quit_held: false,
            audio_check: Some(Instant::now() + FIRST_AUDIO_CHECK),
            said_waiting: false,
        });
        // A call already running leaves now, not at the first poll (S485). The
        // new capture knows of none that left as the default moved.
        self.routing.left_out.clear();
        self.sync_call_listeners();
        self.refresh_if_needed(false);
        // An app already playing is moved, then holds its output out from
        // the first pass, not the first poll (S470, S471).
        if self.default_output.is_some() && !matches!(source, SourceId::WholeSystem) {
            self.sync_app_output(true);
            self.check_routing(Instant::now());
            self.routing.at_start = self
                .routing
                .played_on
                .iter()
                .map(|played| played.endpoint_id.clone())
                .collect();
            self.hold_at_start_briefly();
            self.routing.at_start_until = Some(Instant::now() + START_ROUTING_WINDOW);
            self.routing.last_check = None;
        }
        let failures = self.sync_outputs();
        self.report_failures(failures);
        // Endpoint loopback joins at once, whatever plays (S480).
        if cfg!(windows) && matches!(source, SourceId::WholeSystem) {
            self.check_routing(Instant::now());
        }
        // An output that couldn't start was turned off: the others no
        // longer wait for it (S177).
        self.retime();
        self.airplay_streaming(true);
        Ok(())
    }

    /// Starts capturing `target` through `writer`, through an equalizer at the
    /// current settings, feeding the senders whose feeds are free. Returns
    /// the capture, its equalizer's control half and the feeds it went
    /// without.
    fn open_capture(
        &mut self,
        target: &CaptureTarget,
        writer: RingWriter,
    ) -> Result<(D::Capture, EqControl, MissingFeeds), BackendError> {
        // The capture equalizes at the session rate, after any resampling
        // (a positive rate is always accepted).
        let (mut equalizer, processor) = eq::equalizer();
        equalizer.set_sample_rate(f64::from(SESSION_RATE));
        equalizer.set_settings(self.equalizer);
        let feed = self.feed.as_ref().and_then(FeedSlot::lease);
        let feeds_airplay = feed.is_some();
        let cast = self.cast.as_ref().and_then(CastSpeakers::lease);
        let waits_for_feed = MissingFeeds {
            airplay: self.feed.is_some() && !feeds_airplay,
            cast: self.cast.is_some() && cast.is_none(),
        };
        let feeds = Feeds {
            airplay: feed,
            cast,
            calibration: Some(Arc::clone(&self.calibration_tap)),
        };
        let capture = self
            .driver
            .start_capture(target.clone(), writer, processor, feeds)?;
        self.log
            .log(|| describe_capture_start(target, capture.setup(), feeds_airplay));
        for (missing, sender) in [
            (waits_for_feed.airplay, "AirPlay"),
            (waits_for_feed.cast, "Google Cast"),
        ] {
            if missing {
                self.log.log(|| {
                    format!(
                        "the {sender} feed is still held by an earlier capture that hung: the \
                         capture starts again once it's back"
                    )
                });
            }
        }
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.capture_started();
        }
        self.sessions_started += 1;
        Ok((capture, equalizer, waits_for_feed))
    }

    /// The app `capture` takes in, when it is a single app whose process
    /// can't be waited for (S327), with its start time read now; `None` for
    /// any other capture.
    fn unwatched_app(
        &mut self,
        target: &CaptureTarget,
        capture: &D::Capture,
    ) -> Option<UnwatchedApp> {
        let CaptureTarget::Loopback(activation) = target else {
            return None;
        };
        if activation.mode != LoopbackMode::IncludeTree {
            return None;
        }
        let code = capture.watch_refused()?;
        let pid = activation.target_pid;
        self.log.log(|| {
            format!(
                "the captured app (process {pid}) can't be watched for its exit (error \
                 {code:#010x}): AudioSync checks every 2 s that it still runs"
            )
        });
        let entry = self
            .driver
            .processes()
            .ok()
            .and_then(|processes| processes.get(pid).cloned());
        Some(UnwatchedApp {
            pid,
            created: entry.as_ref().and_then(|entry| entry.created),
            executable: entry.map(|entry| entry.executable),
            checked: None,
        })
    }

    /// Whether the running session's unwatched app quit, checked every
    /// [`MIX_FOLLOW_INTERVAL`] (S327): its process ID is no longer listed, or
    /// is listed with another executable or start time. A start time that
    /// can't be read either time doesn't count as another, and a list that
    /// can't be read waits for the next check.
    fn unwatched_app_quit(&mut self, now: Instant) -> bool {
        let Some(app) = self
            .session
            .as_mut()
            .and_then(|session| session.unwatched.as_mut())
        else {
            return false;
        };
        if app
            .checked
            .is_some_and(|last| now.saturating_duration_since(last) < MIX_FOLLOW_INTERVAL)
        {
            return false;
        }
        app.checked = Some(now);
        let app = app.clone();
        let Ok(processes) = self.driver.processes() else {
            return false;
        };
        let runs = processes.get(app.pid).is_some_and(|entry| {
            app.executable
                .as_deref()
                .is_none_or(|executable| executable.eq_ignore_ascii_case(&entry.executable))
                && match (app.created, entry.created) {
                    (Some(then), Some(now)) => then == now,
                    _ => true,
                }
        });
        if !runs {
            self.log.log(|| {
                format!(
                    "the check found the captured app (process {}) gone",
                    app.pid
                )
            });
        }
        !runs
    }

    /// For a session of several apps, every [`MIX_FOLLOW_INTERVAL`]: when
    /// the apps to capture changed (one started or ended its audio, or a
    /// chosen app started again), the running mix takes them in or leaves
    /// them out, and the ring and the outputs go on. Only a capture that
    /// can't follow starts again.
    fn follow_mix_apps(&mut self, now: Instant) {
        let Some(session) = &self.session else {
            self.mix_checked = None;
            return;
        };
        // A capture being opened again is opened on the apps of the moment.
        if session.capture.is_none() {
            return;
        }
        if !matches!(
            session.source,
            SourceId::Apps { .. } | SourceId::AppsExcept { .. }
        ) || self
            .mix_checked
            .is_some_and(|last| now.saturating_duration_since(last) < MIX_FOLLOW_INTERVAL)
        {
            return;
        }
        self.mix_checked = Some(now);
        let (source, running) = (session.source.clone(), session.target.clone());
        let target = match self.follow_target(&source) {
            Ok(target) => {
                if let Some(session) = self.session.as_mut() {
                    session.quit_held = false;
                }
                target
            }
            // One app Windows won't let AudioSync wait for leaves the whole
            // mix unwatched, so its capture never reports the quit itself.
            Err(BackendError::SourceGone) if matches!(source, SourceId::Apps { .. }) => {
                // The next follow takes in an app that starts again (a
                // relaunch to update), as the Mac looks again after a quit.
                if let Some(session) = self.session.as_mut()
                    && !session.quit_held
                {
                    session.quit_held = true;
                    return;
                }
                if self.decide_quit(&source, Streaming::Running) == SourceQuitAction::SwitchToSystem
                {
                    self.switch_to_system();
                    return;
                }
                let reason = StopReason::SourceQuit;
                self.log
                    .log(|| format!("the capture ended: {}", describe_stop(&reason)));
                self.end_session();
                self.airplay_streaming(false);
                self.release_busy();
                self.pending.push(BackendEvent::Stopped { reason });
                return;
            }
            Err(_) => return,
        };
        if same_mix(&target, &running) {
            // An app whose loopback failed to open, or failed while it runs,
            // is tried again.
            if let Some(capture) = self
                .session
                .as_mut()
                .and_then(|session| session.capture.as_mut())
                && !capture.holds_all()
            {
                capture.retarget(&target);
            }
            return;
        }
        self.log.log(|| {
            format!(
                "the apps of {} changed: capturing {} now",
                describe_source(&source),
                describe_capture(&target, None)
            )
        });
        if let Some(session) = self.session.as_mut()
            && session
                .capture
                .as_mut()
                .is_some_and(|capture| capture.retarget(&target))
        {
            session.target = target;
            return;
        }
        self.end_session();
        if let Err(error) = self.begin_session(&source) {
            self.log
                .log(|| format!("the capture couldn't start again: {error}"));
            self.airplay_streaming(false);
            self.release_busy();
            self.pending.push(BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(error),
            });
        }
    }

    /// Checks whether the source is heard twice, at the first poll of a
    /// session and then every [`ROUTING_INTERVAL`].
    fn check_routing_if_due(&mut self, now: Instant) {
        if self.session.is_none() {
            return;
        }
        let due = self
            .routing
            .last_check
            .is_none_or(|last| now.saturating_duration_since(last) >= self.routing_interval(now));
        if due {
            self.check_routing(now);
        }
    }

    /// A new session may be the app starting to play: checked at once, so
    /// its output is held out or the app moved before its first note.
    /// Returns whether Windows reported one since the last call.
    fn take_new_sessions(&mut self, now: Instant) -> bool {
        if !self.driver.new_audio_sessions() {
            return false;
        }
        // What recorded a cable may have stopped, so its call is unheard (S523).
        self.call_outputs = None;
        // A call leaves the stream first: the other apps are heard from their
        // own streams then, which follow the default however late this pass is.
        self.sync_call_listeners();
        // One left out for its microphone earlier may only play from now on.
        if !self.routing.left_out.is_empty() {
            self.check_routing_as(now, false);
        }
        // A call's microphone on a cable's recording side ends the cable's
        // use as the silent endpoint (S469). Checked before the routing, so
        // the capture moves once for the call, not again at the next poll.
        self.default_checked = None;
        self.sync_default_output(moves_default(self.running_source().as_ref()));
        self.check_routing(now);
        self.sync_app_output(true);
        // The app may be leaving the outputs it just opened its session on
        // for its move, as at the start (S471).
        if self.app_redirect.record().is_some() {
            let mut added = false;
            for played in &self.routing.played_on {
                if played.idle_checks == 0 && !self.routing.at_start.contains(&played.endpoint_id) {
                    self.routing.at_start.push(played.endpoint_id.clone());
                    added = true;
                }
            }
            if added {
                self.hold_at_start_briefly();
                self.routing.at_start_until = Some(now + START_ROUTING_WINDOW);
            }
        }
        true
    }

    fn routing_interval(&self, now: Instant) -> Duration {
        let following = !self.routing.at_start.is_empty()
            && self.routing.at_start_until.is_some_and(|until| now < until);
        let default_moved = self
            .routing
            .default_moved_until
            .is_some_and(|until| now < until);
        if following || default_moved {
            START_ROUTING_INTERVAL
        } else {
            ROUTING_INTERVAL
        }
    }

    /// Checks whether the source is heard twice now, whenever the last check
    /// ran; the next poll reports a change.
    #[cfg(test)]
    pub fn check_routing_now(&mut self) {
        if self.session.is_some() {
            self.check_routing(Instant::now());
        }
    }

    /// Runs the running session's next check for sound now, whenever it is
    /// due (S350).
    #[cfg(test)]
    pub fn check_audio_now(&mut self) {
        let now = Instant::now();
        if let Some(due) = self
            .session
            .as_mut()
            .and_then(|session| session.audio_check.as_mut())
        {
            *due = now;
        }
        self.check_audio(now);
    }

    /// Checks whether the running session has captured sound once its check
    /// is due, until it has (S18, S350), and queues
    /// [`BackendEvent::WaitingForAudio`] when the answer changed.
    fn check_audio(&mut self, now: Instant) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        // A capture being reopened, or an input away or busy, has its own
        // outcome or notice, which playing something won't answer.
        if session.reopen.is_some() {
            if let Some(due) = session.audio_check.as_mut() {
                *due = now + FIRST_AUDIO_CHECK;
            }
            if std::mem::take(&mut session.said_waiting) {
                self.pending
                    .push(BackendEvent::WaitingForAudio { waiting: false });
            }
            return;
        }
        if session.audio_check.is_none_or(|due| now < due) {
            return;
        }
        if session.ring.heard() {
            session.audio_check = None;
            if session.said_waiting {
                self.pending
                    .push(BackendEvent::WaitingForAudio { waiting: false });
            }
            return;
        }
        session.audio_check = Some(now + AUDIO_RECHECK);
        if !std::mem::replace(&mut session.said_waiting, true) {
            self.pending
                .push(BackendEvent::WaitingForAudio { waiting: true });
        }
    }

    /// Checks whether the source of the running session is heard twice, and
    /// queues [`BackendEvent::HeardTwice`] when the answer changed. A
    /// snapshot that fails keeps the last answer.
    fn check_routing(&mut self, now: Instant) {
        self.check_routing_as(now, true);
    }

    /// [`Self::check_routing`], or with `report` false only the whole
    /// system's route, leaving the heard-twice checks and their count alone.
    fn check_routing_as(&mut self, now: Instant, report: bool) {
        let Some(session) = &self.session else {
            return;
        };
        // An input device is no render stream Windows could play straight.
        let activations = match &session.target {
            CaptureTarget::Loopback(activation) => vec![*activation],
            CaptureTarget::Mix(activations) => activations.clone(),
            CaptureTarget::Input { .. } => return,
        };
        if report {
            self.routing.last_check = Some(now);
        }
        let mut rendered: Vec<String> = session.outputs.keys().cloned().collect();
        // A network speaker's copy counts too; its ID matches no endpoint.
        rendered.extend(self.airplay.iter().flat_map(AirPlaySpeakers::playing));
        rendered.extend(self.cast.as_ref().and_then(CastSpeakers::playing_id));
        let snapshot = self
            .driver
            .endpoint_audio()
            .and_then(|endpoints| Ok((endpoints, self.driver.processes()?)));
        let (mut endpoints, processes) = match snapshot {
            Ok(snapshot) => snapshot,
            Err(error) => {
                if self.routing.error.as_ref() != Some(&error) {
                    self.log
                        .log(|| format!("the double-audio check failed: {error}"));
                    self.routing.error = Some(error);
                }
                return;
            }
        };
        if self.routing.error.take().is_some() {
            self.log
                .log(|| "the double-audio check works again".to_owned());
        }
        for endpoint in &mut endpoints {
            if endpoint.name.is_empty() {
                endpoint.name = self
                    .names
                    .get(&endpoint.id)
                    .cloned()
                    .unwrap_or_else(|| endpoint.id.clone());
            }
        }
        let captured = match activations.as_slice() {
            [activation] if activation.mode == LoopbackMode::ExcludeTree => {
                Captured::AllExcept(processes.tree(activation.target_pid))
            }
            // A mix takes in each app's tree.
            _ => Captured::Only(
                activations
                    .iter()
                    .flat_map(|activation| processes.tree(activation.target_pid))
                    .collect(),
            ),
        };
        // Endpoint loopback is Windows' route; PipeWire captures its own way.
        if cfg!(windows)
            && let [activation] = activations.as_slice()
            && activation.mode == LoopbackMode::ExcludeTree
        {
            let counted = self.with_awaited_calls(&endpoints, &processes);
            let mut local = rendered.clone();
            let so_far = self.routing.route.as_ref().map(|route| &route.endpoint);
            if so_far.is_none() || so_far == self.routing.leaving.as_ref() {
                local.extend(self.routing.leaving.clone());
            }
            let left_out = self.left_out_pids(&processes);
            let route = system_route(
                &counted,
                activation.target_pid,
                &processes,
                &local,
                self.system_endpoint.as_deref(),
                &left_out,
            );
            // Where a copy plays the players alone are heard (S480), so the
            // endpoint captured so far stays unless the copy is on it too.
            let taken = so_far
                .or(self.routing.leaving.as_ref())
                .filter(|id| !rendered.contains(id));
            let route = route.map(|route| match taken {
                Some(taken) if local.contains(&route.endpoint) => SystemRoute {
                    endpoint: taken.clone(),
                    ..route
                },
                _ => route,
            });
            // Windows lists no default for a moment as one goes, and process
            // loopback alone would carry the call meanwhile (S485).
            let default = endpoints.iter().any(|endpoint| endpoint.is_default);
            let stays = !left_out.is_empty() && !default;
            let route = route.or_else(|| self.routing.route.clone().filter(|_| stays));
            let moving = self.moving_players(&endpoints, &processes);
            let others = [left_out.as_slice(), &[activation.target_pid]].concat();
            let route = route.map(|route| route.keeping(&moving, &others, &processes));
            let players: Vec<String> = if route.is_none() {
                playing_endpoints(&endpoints, activation.target_pid, &processes)
                    .map(|endpoint| format!("{} {:?}", endpoint.name, endpoint.active_pids))
                    .collect()
            } else {
                Vec::new()
            };
            if players != self.routing.players {
                self.log
                    .log(|| format!("whole system: apps play on {}", players.join("; ")));
                self.routing.players = players;
            }
            // Off the regular check a stream may not have moved yet, and an
            // app taken by process loopback could then reach the endpoint too.
            // With no endpoint to take, process loopback alone can't double.
            let left = route.is_none()
                && self.system_endpoint.is_none()
                && self.routing.route.as_ref().is_some_and(|old| {
                    let default = endpoints.iter().find(|endpoint| endpoint.is_default);
                    default.is_none_or(|endpoint| endpoint.id != old.endpoint)
                });
            let players =
                |route: &Option<SystemRoute>| route.as_ref().map(|route| route.players.clone());
            if report
                || left
                || route.as_ref().is_some_and(|route| route.apps.is_empty())
                || players(&route) != players(&self.routing.route)
            {
                let ready = if route.as_ref().is_some_and(|route| route.players.is_none()) {
                    let own = activation.target_pid;
                    self.players_beside_callers(&counted, &left_out, own, &processes)
                } else {
                    Vec::new()
                };
                if let Some(capture) = self
                    .session
                    .as_mut()
                    .and_then(|session| session.capture.as_mut())
                {
                    capture.make_ready(&ready);
                }
                self.route_system(route);
            }
        }
        if !report {
            return;
        }
        if matches!(captured, Captured::Only(_))
            && let Some(capture) = self
                .session
                .as_mut()
                .and_then(|session| session.capture.as_mut())
        {
            capture.route(None);
        }
        let answer = routing::check(&captured, &endpoints, &rendered, &self.routing.played_on);
        let changed = answer.paths != self.routing.reported;
        if changed {
            self.log.log(|| {
                describe_routing(
                    &answer.paths,
                    &self.routing.reported,
                    &endpoints,
                    &captured,
                    &rendered,
                    &answer.played_on,
                )
            });
            self.routing.reported.clone_from(&answer.paths);
        }
        // Where the source can be moved to a silent endpoint (Windows),
        // AudioSync handles double audio itself and asks for no change, so
        // a report made before one existed is taken back.
        let told = if self.double_audio_left_to_user() {
            answer.paths
        } else {
            Vec::new()
        };
        if told != self.routing.told {
            self.routing.told.clone_from(&told);
            self.pending.push(BackendEvent::HeardTwice { paths: told });
        }
        self.routing.played_on = answer.played_on;
        self.hold_at_start_briefly();
    }

    /// The processes the route hears from their own streams that Windows lists
    /// on no endpoint, as it does while a stream moves to a new default. One
    /// let go would take tens of ms to open again (S480).
    fn moving_players(&mut self, audio: &[EndpointAudio], processes: &ProcessTable) -> Vec<u32> {
        let now = self.calls_clock.elapsed().as_secs_f64();
        let route = self.routing.route.clone();
        let own = |route: SystemRoute| Some([route.players?, route.apps].concat());
        let mut moving = route.and_then(own).unwrap_or_default();
        let plays = |pid: &u32| audio.iter().any(|on| on.active_pids.contains(pid));
        moving.retain(|pid| processes.contains(*pid) && !plays(pid));
        let since = &mut self.routing.players_moving;
        since.retain(|pid, _| moving.contains(pid));
        moving.retain(|pid| now - *since.entry(*pid).or_insert(now) < PLAYER_MOVES_WITHIN);
        moving
    }

    /// The processes heard from their own streams once `left_out`, which
    /// plays nothing on the endpoint captured, sounds there, or an app left out
    /// before that plays there calls again. A stream takes tens of ms to
    /// open, and a call can sound before that (S480).
    fn players_beside_callers(
        &self,
        audio: &[EndpointAudio],
        left_out: &[u32],
        own_pid: u32,
        processes: &ProcessTable,
    ) -> Vec<u32> {
        let named = self.system_endpoint.as_deref();
        let audio = on_captured(audio, left_out, named);
        let mut ready = BTreeSet::new();
        for exe in self.listened_since.keys() {
            let caller: Vec<u32> = processes
                .running(exe)
                .chain(left_out.iter().copied())
                .collect();
            let route = system_route(&audio, own_pid, processes, &[], named, &caller);
            ready.extend(route.and_then(|route| route.players).into_iter().flatten());
        }
        ready.into_iter().collect()
    }

    /// `endpoints`, with an app left out that plays nowhere, or that was sent
    /// to an output and may follow the default again (S486), counted on the
    /// one captured, since its call may sound there any moment; one that only
    /// ever listened counts for [`LISTENS_ONLY_AFTER`], and one that played
    /// there, or on the endpoint captured before and may follow to this one,
    /// for [`CALL_GONE_AFTER`] more (S480).
    fn with_awaited_calls(
        &mut self,
        endpoints: &[EndpointAudio],
        processes: &ProcessTable,
    ) -> Vec<EndpointAudio> {
        let now = self.calls_clock.elapsed().as_secs_f64();
        let playing: Vec<u32> = endpoints
            .iter()
            .flat_map(|endpoint| endpoint.active_pids.iter().copied())
            .collect();
        let plays = |exe: &str| processes.running(exe).any(|pid| playing.contains(&pid));
        for exe in self.call_listeners.left_out() {
            let since = self.listened_since.entry(exe.to_owned()).or_insert(now);
            if plays(exe) {
                *since = f64::INFINITY;
            }
        }
        let named = self.system_endpoint.as_deref();
        let captured = endpoints
            .iter()
            .find(|endpoint| endpoint.is_captured(named));
        if let Some(captured) = captured {
            let relays = relays(endpoints, processes);
            let plays_on = |exe: &str, id: &str| {
                let on = |endpoint: &&EndpointAudio| endpoint.id == id;
                let pids = endpoints.iter().filter(on).flat_map(|on| &on.active_pids);
                let mut pids = pids.filter(|pid| !relays.contains(pid));
                pids.any(|&pid| processes.running(exe).any(|own| own == pid))
            };
            let left_out = |exe: &str| self.call_listeners.left_out().any(|out| out == exe);
            // A call keeps the output it is on as the switch moves the default.
            let kept = self.default_switch.switched();
            self.calls_there.retain(|exe, (ids, _)| {
                ids.retain(|id| *id == captured.id || !kept);
                left_out(exe) && !ids.is_empty()
            });
            for exe in self.call_listeners.left_out() {
                let there = self.calls_there.entry(exe.to_owned());
                let (ids, gone) = there.or_insert_with(|| (BTreeSet::new(), f64::NEG_INFINITY));
                ids.insert(captured.id.clone());
                if ids.iter().any(|id| plays_on(exe, id)) {
                    *gone = f64::INFINITY;
                } else if plays(exe) {
                    *gone = gone.min(now);
                }
            }
        }
        let sent = self.calls_sent && !self.default_switch.switched();
        let mut awaited = self.left_out_pids(processes);
        awaited.retain(|pid| {
            processes.get(*pid).is_some_and(|entry| {
                let exe = &entry.executable;
                let since = self.listened_since.get(exe);
                let new = since.is_some_and(|since| now - since < LISTENS_ONLY_AFTER);
                let there = self.calls_there.get(exe);
                let sounds = there.is_some_and(|(_, gone)| now - gone < CALL_GONE_AFTER);
                sent || sounds || !plays(exe) && new
            })
        });
        on_captured(endpoints, &awaited, named)
    }

    /// Moves the whole system's capture to `route` (S480).
    fn route_system(&mut self, route: Option<SystemRoute>) {
        if let Some(capture) = self
            .session
            .as_mut()
            .and_then(|session| session.capture.as_mut())
        {
            capture.route(route.as_ref());
        }
        if route != self.routing.route {
            self.log.log(|| match &route {
                Some(route) => match &route.players {
                    Some(players) => format!(
                        "whole system: a call plays on endpoint {}, so processes {:?} there and {:?} \
                         on other endpoints are captured by process loopback",
                        route.endpoint, players, route.apps
                    ),
                    None => format!(
                        "whole system: captured from endpoint {} by endpoint loopback, and processes {:?} \
                         on other endpoints by process loopback",
                        route.endpoint, route.apps
                    ),
                },
                None => "whole system: captured by process loopback without AudioSync".to_owned(),
            });
            // No copy starts there until the capture has left it; in a call it
            // hears the old endpoint until the new one's loopback is open.
            let old = self.routing.route.take().map(|old| old.endpoint);
            let in_call = !self.routing.left_out.is_empty();
            let new = route.as_ref().map(|route| &route.endpoint);
            if old.is_some() && (new.is_none() || in_call && new != old.as_ref()) {
                self.routing.leaving = old;
            } else if !in_call {
                self.routing.leaving = None;
            }
            self.routing.route = route;
        }
    }

    /// Has the capture stop hearing `endpoint`, where a copy is to start: for
    /// the players' own streams in a call, which process loopback alone would
    /// carry (S485), else for process loopback alone (S480).
    fn leave_endpoint(&mut self, endpoint: String) {
        self.routing.leaving = Some(endpoint);
        if !self.routing.left_out.is_empty() {
            self.check_routing_as(Instant::now(), false);
        }
        let heard = |route: &SystemRoute| {
            route.players.is_none() && self.routing.leaving.as_ref() == Some(&route.endpoint)
        };
        if self.routing.route.as_ref().is_some_and(heard) {
            self.route_system(None);
        }
    }

    /// Whether nothing takes the source off the outputs the user hears, so
    /// the notice is their only word of double audio (S382).
    fn double_audio_left_to_user(&mut self) -> bool {
        let chosen = self.policy.enabled_ids();
        let Some((endpoints, _)) = self.default_output.as_mut() else {
            return true;
        };
        self.default_switch.holds_out_default()
            || endpoints
                .endpoints()
                .is_ok_and(|listed| self.default_switch.silent(&listed, &chosen).is_none())
    }

    /// Keeps the endpoints of [`RoutingState::at_start`] one idle check from
    /// dropping, while the app still plays there.
    fn hold_at_start_briefly(&mut self) {
        let state = &mut self.routing;
        state.at_start.retain(|id| {
            state
                .played_on
                .iter()
                .any(|played| played.endpoint_id == *id)
        });
        for played in &mut state.played_on {
            if state.at_start.contains(&played.endpoint_id) {
                played.idle_checks = routing::HOLD_CHECKS;
            }
        }
    }

    /// The sources to offer, from the processes and audio sessions now.
    fn read_sources(&mut self) -> Result<Vec<SourceInfo>, BackendError> {
        let processes = self.driver.processes()?;
        let session_pids = self.driver.session_pids()?;
        let window_pids = self.driver.window_pids();
        let mut sources = source_list(
            &processes,
            &session_pids,
            window_pids.as_deref(),
            self.driver.own_pid(),
        );
        let read = self.driver.app_name_reader();
        self.app_names.ask(&sources, &read);
        name_apps(&mut sources, &self.app_names);
        match self.driver.inputs() {
            Ok(readings) => {
                if self.inputs_error.take().is_some() {
                    self.log
                        .log(|| "listing the input devices works again".to_owned());
                }
                self.take_inputs(&readings);
                self.inputs_listed = input_sources(readings);
            }
            Err(error) => {
                if self.inputs_error.as_ref() != Some(&error) {
                    self.log.log(|| {
                        format!(
                            "listing the input devices failed, so the last listing stays: {error}"
                        )
                    });
                    self.inputs_error = Some(error);
                }
            }
        }
        sources.extend(self.inputs_listed.iter().cloned());
        Ok(sources)
    }
}

/// Whether streaming `source` moves Windows' default output (S469): only
/// the whole system does, so an app source never silences other apps.
fn moves_default(source: Option<&SourceId>) -> bool {
    source == Some(&SourceId::WholeSystem)
}

impl<D: Driver> Drop for Controller<D> {
    fn drop(&mut self) {
        self.shut_down();
    }
}

impl<D: Driver> AudioBackend for Controller<D> {
    fn shut_down(&mut self) {
        // The Cast host's quit runs beside the fade and the AirPlay
        // teardown, so the quit stays within its budget.
        let cast = self.cast.as_mut().and_then(CastSpeakers::begin_shutdown);
        self.next_start = None;
        self.end_session();
        self.system_master.quits();
        self.reap(true);
        // Before the original sound comes back on the output (S491).
        self.put_back_local_volumes();
        self.sync_app_output(true);
        self.sync_default_output(false);
        self.sync_call_listeners();
        self.stop_following_device_volumes();
        self.met = self.met_speakers();
        self.airplay = None;
        self.starter = None;
        self.sender_restart.cancel();
        if let Some(cast) = cast {
            let clean = cast.join().unwrap_or(false);
            if !clean {
                self.log
                    .log(|| "Google Cast: the host didn't stop in time".to_owned());
            }
        }
    }

    fn list_sources(&mut self) -> Result<Vec<SourceInfo>, BackendError> {
        let sources = self.read_sources();
        match &sources {
            Err(error) if self.sources_error.as_ref() != Some(error) => {
                self.log
                    .log(|| format!("listing the sources failed: {error}"));
                self.sources_error = Some(error.clone());
            }
            Ok(_) if self.sources_error.is_some() => {
                self.log
                    .log(|| "listing the sources works again".to_owned());
                self.sources_error = None;
            }
            _ => {}
        }
        sources
    }

    fn find_app(
        &mut self,
        root_pid: u32,
        executable: &str,
    ) -> Result<Option<SourceInfo>, BackendError> {
        let processes = self.driver.processes().inspect_err(|error| {
            self.log
                .log(|| format!("looking for {executable} failed: {error}"));
        })?;
        Ok(running_app(&processes, root_pid, executable))
    }

    fn list_outputs(&mut self) -> Result<Vec<OutputInfo>, BackendError> {
        self.refresh_outputs().1?;
        Ok(self.outputs())
    }

    fn outputs(&self) -> Vec<OutputInfo> {
        let mut outputs: Vec<OutputInfo> = self
            .present
            .iter()
            // VB-CABLE stays a silent endpoint but is no speaker to pick (VC45).
            .filter(|endpoint| !endpoint.traits.vb_cable)
            .map(|endpoint| {
                let settings = self.policy.settings(&endpoint.id);
                OutputInfo {
                    id: endpoint.id.clone(),
                    name: endpoint.name.clone(),
                    name_read: endpoint.name_read,
                    kind: endpoint.kind,
                    traits: endpoint.traits.clone(),
                    is_default: endpoint.is_default,
                    is_reference: self.policy.reference() == Some(endpoint.id.as_str()),
                    enabled: settings.enabled,
                    delay_ms: settings.delay_ms,
                    volume: settings.volume,
                    // A restart for a new Bluetooth link is no pause (S325).
                    playing: self.is_playing(&endpoint.id)
                        || self
                            .fresh_restarts
                            .get(&endpoint.id)
                            .is_some_and(|restart| !matches!(restart, FreshRestart::Due(_))),
                    device_volume: self.device_volumes.reading(&endpoint.id),
                    plays_original: self.held_out().contains(&endpoint.id),
                }
            })
            .collect();
        outputs.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });
        outputs
    }

    fn enabled_outputs(&self) -> Vec<String> {
        self.policy
            .enabled_ids()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    fn start(&mut self, source: &SourceId) -> Result<(), BackendError> {
        self.quit_watch.source_picked();
        let from = self.switch_origin();
        self.switch_from = None;
        if self.running_source().is_none() {
            // A new session, not a change of source (S162).
            self.own_output_plays = !self.can_be_heard();
            self.heard_at = None;
        }
        self.end_session();
        self.sync_app_output(true);
        self.sync_default_output(moves_default(Some(source)));
        self.sync_master(self.can_be_heard());
        self.log
            .log(|| format!("starting: capturing {}", describe_source(source)));
        let started = match self.begin_session(source) {
            Ok(()) => {
                if self.next_start.is_some() {
                    self.switch_from = from;
                }
                // Moved now, not at the first poll: a paused app's first note
                // would double on the output it plays on (S471).
                self.sync_app_output(true);
                Ok(())
            }
            Err(error) => {
                self.log.log(|| format!("the start failed: {error}"));
                if let Some(from) = from
                    && self.start_old_source(from, &error, false)
                {
                    Ok(())
                } else {
                    // A failed switch leaves no session: the network
                    // speakers leave the stream as at a stop (S114).
                    self.airplay_streaming(false);
                    self.release_busy();
                    Err(error)
                }
            }
        };
        // Outputs that couldn't start were turned off.
        self.follow_device_volumes();
        started
    }

    fn switch_waits(&self) -> bool {
        self.switch_from.is_some()
    }

    fn stop(&mut self) {
        if self.session.is_some() || self.next_start.is_some() {
            self.log.log(|| "stopping".to_owned());
        }
        self.next_start = None;
        self.switch_from = None;
        // A read can take seconds, so the sound ends first.
        self.end_session();
        self.hear_last_move();
        // Before the original sound comes back on the output (S491).
        self.put_back_local_volumes();
        self.sync_app_output(true);
        self.sync_default_output(false);
        self.sync_master(false);
        self.sync_call_listeners();
        self.airplay_streaming(false);
        self.release_busy();
    }

    fn default_output_record(&self) -> Option<Record> {
        self.default_switch.record().cloned()
    }

    fn app_output_record(&self) -> Option<AppRecord> {
        self.app_redirect.record().cloned()
    }

    fn records_unread(&self) -> (bool, bool) {
        (self.default_switch.unread(), self.app_redirect.unread())
    }

    fn local_volumes(&self) -> LocalVolumes {
        self.local_volumes.stored.clone()
    }

    fn set_local_volumes(&mut self, stored: LocalVolumes) {
        self.local_volumes.replace(stored);
    }

    fn set_level_saver(&mut self, saver: LevelSaver) {
        self.level_saver = Some(saver);
    }

    fn restore_after_late_read(&mut self) {
        if self.default_switch.unread() {
            self.restore_default_at_launch();
        }
        if self.app_redirect.unread() {
            let app_streams = matches!(self.running_source(), Some(SourceId::App { .. }));
            match self.app_output.as_mut() {
                // Put back, the app would be heard twice until the next check.
                Some((_, store)) if app_streams => {
                    if let Err(error) = self.app_redirect.adopt(store.as_mut()) {
                        self.log.log(|| {
                            format!("app output: the restore record couldn't be read: {error}")
                        });
                    }
                    self.app_checked = None;
                }
                _ => self.restore_apps_at_launch(),
            }
        }
    }

    fn met_speakers(&self) -> Option<BTreeSet<String>> {
        let met = self.met.as_ref()?;
        let outputs = self.policy.kept_settings().into_iter();
        let airplay = self.airplay.iter().flat_map(AirPlaySpeakers::own_volumes);
        let keys = outputs
            .map(|(id, _)| SpeakerKey::Local(id))
            .chain(airplay.map(|(id, _)| SpeakerKey::AirPlay(id)))
            .map(|key| key.to_string());
        Some(keys.chain(met.iter().cloned()).collect())
    }

    fn restore_met_speakers(&mut self, stored: Option<BTreeSet<String>>) {
        self.met = stored;
    }

    fn restore_default_output(&mut self) {
        let streaming = moves_default(self.running_source().as_ref());
        let Some((mut endpoints, mut store)) = self.default_output.take() else {
            return;
        };
        let silent = self.default_switch.pair();
        let silent = silent.map(|(_, silent)| silent.to_owned());
        if let Some(speaker) = self.default_switch.gives_back_to(endpoints.as_mut()) {
            self.stop_copy_on(&speaker);
        }
        let lines = self
            .default_switch
            .restore(endpoints.as_mut(), store.as_mut(), streaming);
        if let Some(silent) = silent.filter(|_| streaming) {
            self.hold_out_given_back(endpoints.as_mut(), &silent);
        }
        self.default_output = Some((endpoints, store));
        for line in lines {
            self.log.log(|| format!("Windows session ends: {line}"));
        }
        self.put_back_stand_in();
        if self.app_output.is_some() {
            self.app_said.push("gone");
            self.restore_apps("Windows session ends: ");
        }
        self.sync_outputs();
    }

    fn running_source(&self) -> Option<SourceId> {
        self.session
            .as_ref()
            .map(|session| session.source.clone())
            .or_else(|| self.next_start.clone())
    }

    fn waits_for_input(&self) -> bool {
        self.waiting_input().is_some()
    }

    fn input_peak(&mut self) -> Option<f32> {
        self.session
            .as_ref()
            .filter(|session| matches!(session.source, SourceId::Input { .. }))
            .map(|session| session.ring.take_peak())
    }

    // Not for an input device, whose peaks the level meter takes (AmbientMode.follows, WindowRules.swift:155).
    fn sound_peak(&mut self) -> Option<f32> {
        self.session
            .as_ref()
            .filter(|session| !matches!(session.source, SourceId::Input { .. }))
            .map(|session| session.ring.take_peak())
    }

    fn sound_bands(&mut self) -> Option<[f32; 3]> {
        self.session
            .as_ref()
            .map(|session| session.ring.take_band_peaks(SESSION_RATE))
    }

    fn set_output_enabled(&mut self, id: &str, enabled: bool) -> Result<(), BackendError> {
        self.log.log(|| {
            let state = if enabled { "on" } else { "off" };
            format!("output {} switched {state}", label(&self.names, id))
        });
        let key = SpeakerKey::Local(id.to_owned()).to_string();
        let unmet = self.met.as_ref().is_some_and(|met| !met.contains(&key));
        let plays = self.session.is_some()
            && enabled
            && self.present.iter().any(|endpoint| endpoint.id == id);
        let unset = enabled && !self.policy.has_settings(id);
        let first = unset && unmet;
        if plays && unset && self.heard_output().is_some_and(|(heard, _)| heard == id) {
            // Before it has settings, since one never heard has no row to fold (S502).
            self.sync_master(true);
        }
        self.policy.set_enabled(id, enabled);
        // Switched off, a busy or stalled output no longer waits for its
        // device: switched on again, it is tried at once.
        if !enabled {
            self.lost.remove(id);
            self.stalled.remove(id);
            self.hung.remove(id);
            if self.refused.remove(id).is_some_and(|refusal| refusal.told) {
                self.pending
                    .push(BackendEvent::OutputPlaysAgain { id: id.to_owned() });
            }
            if self.stall_trials.remove(id).is_some_and(|trial| trial.told) {
                self.pending
                    .push(BackendEvent::OutputPlaysAgain { id: id.to_owned() });
            }
            if self.runaway.forget(id) {
                self.pending
                    .push(BackendEvent::OutputPlaysAgain { id: id.to_owned() });
            }
        }
        if !enabled && self.busy.remove(id).is_some() {
            self.pending
                .push(BackendEvent::OutputFree { id: id.to_owned() });
        }
        if self.session.is_none() {
            if first {
                self.give_first_row(id, false);
            }
            self.follow_device_volumes();
            return Ok(());
        }
        if enabled {
            self.refresh_if_needed(false);
        }
        if plays {
            self.take_over_default();
        }
        if first {
            self.give_first_row(id, false);
        }
        let mut result = Ok(());
        for (failed, error) in self.sync_outputs() {
            if failed == id {
                result = Err(error);
            } else {
                self.pending
                    .push(BackendEvent::OutputFailed { id: failed, error });
            }
        }
        self.release_held_leads(false);
        self.retime();
        // An output that couldn't start was turned off again.
        self.follow_device_volumes();
        result
    }

    fn set_output_delay(&mut self, id: &str, delay_ms: f64) {
        let before = self.policy.settings(id).delay_ms;
        if self.policy.set_delay_ms(id, delay_ms) {
            let after = self.policy.settings(id).delay_ms;
            if after != before {
                self.log.log(|| {
                    let reference = if self.policy.reference() == Some(id) {
                        ", the reference: not used"
                    } else {
                        ""
                    };
                    format!(
                        "output {} offset: {after} ms{reference}",
                        label(&self.names, id)
                    )
                });
            }
            self.retime();
        }
    }

    fn set_output_volume(&mut self, id: &str, position: f64) {
        let before = self.policy.settings(id).volume;
        if self.policy.set_volume(id, position) {
            self.apply_gain(id);
            if self.policy.settings(id).volume != before {
                self.volume_moves
                    .insert(VolumeMove::Output(id.to_owned()), Instant::now());
            }
        }
    }

    fn has_output_settings(&self, id: &str) -> bool {
        self.policy.has_settings(id)
    }

    fn kept_output_settings(&self) -> Vec<(String, OutputSettings)> {
        self.policy.kept_settings()
    }

    fn move_output_settings(&mut self, from: &str, to: &str) -> Result<(), BackendError> {
        let settings = self.policy.take_settings(from);
        let current = self.driver.endpoint_volume(to).ok();
        let current = current.map(|volume| f64::from(volume.level));
        self.local_volumes.moved(from, to, current);
        self.system_master.moved(from, to);
        self.log.log(|| {
            format!(
                "output {} takes over the settings of {}, which is forgotten",
                label(&self.names, to),
                label(&self.names, from)
            )
        });
        self.policy.set_delay_ms(to, settings.delay_ms);
        self.policy.set_volume(to, settings.volume);
        if settings.enabled {
            self.set_output_enabled(to, true)
        } else {
            self.policy.set_enabled(to, false);
            Ok(())
        }
    }

    fn fix_device_volume(&mut self, id: &str) {
        self.fix_followed_device_volume(id);
    }

    fn set_device_volume(&mut self, id: &str, level: f64) -> bool {
        self.set_followed_device_level(id, level)
    }

    fn set_master_volume(&mut self, position: f64) {
        if let Some(position) = sanitize_position(position) {
            self.move_master(position);
        }
    }

    fn mute_master(&mut self, muted: bool) {
        self.mute_system_master(muted);
    }

    fn master_view(&self) -> MasterView {
        self.system_master_view()
    }

    fn dismiss_master_notice(&mut self) {
        self.close_master_notice();
    }

    fn in_app_master(&self) -> f64 {
        self.system_master.in_app
    }

    fn stored_master(&self) -> Option<StoredMaster> {
        let mut stored = self.system_master.stored()?;
        if let Some(fold) = self.late_master() {
            stored.keep_through(&fold);
        }
        Some(StoredMaster {
            in_app: Some(self.master_for_older()),
            ..stored
        })
    }

    fn folds_to_save(&self) -> FoldsToSave {
        self.saved_folds()
    }

    fn take_row_folds(&mut self) -> Vec<RowFold> {
        std::mem::take(&mut self.system_master.row_folds)
    }

    fn loses_the_old_master(&mut self) -> bool {
        self.start_loses_the_old_master()
    }

    fn set_stored_master(&mut self, stored: Option<StoredMaster>) {
        self.system_master.restore(stored);
    }

    fn set_stored_folds(&mut self, folds: BTreeMap<String, StoredFold>) {
        self.system_master.restore_folds(folds);
    }

    fn take_lost_volumes(&mut self) -> Vec<(String, FoldRecord, Level)> {
        std::mem::take(&mut self.system_master.lost)
    }

    fn restore_in_app_master(&mut self, position: f64) {
        if let Some(position) = sanitize_position(position) {
            self.take_in_app_master(position);
        }
    }

    fn follow_volumes(&mut self) {
        // A jack's change comes with the outputs', before or after its volume.
        self.refresh_if_needed(false);
        self.follow_port();
        self.read_device_volume_changes();
        self.settle_late_writes();
        self.keep_folds();
    }

    fn set_zone_volumes(&mut self, zones: ZoneVolumes, own: &[(SpeakerKey, f64)]) {
        if zones == self.zone_volumes && own.is_empty() {
            return;
        }
        if zones != self.zone_volumes {
            self.volume_moves.insert(VolumeMove::Zones, Instant::now());
        }
        let changed = self.policy.set_zones(zones.outputs.clone());
        let mut airplay_own = BTreeMap::new();
        let mut cast_own = BTreeMap::new();
        for (key, volume) in own {
            match key {
                SpeakerKey::Local(id) => self.set_output_volume(id, *volume),
                SpeakerKey::AirPlay(id) => {
                    airplay_own.insert(id.clone(), *volume);
                }
                SpeakerKey::Cast(id) => {
                    cast_own.insert(id.clone(), *volume);
                }
            }
        }
        for id in changed {
            self.apply_gain(&id);
        }
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.set_levels(zones.airplay.clone(), &airplay_own);
        } else {
            self.airplay_volumes.extend(airplay_own);
        }
        if let Some(cast) = self.cast.as_mut() {
            cast.set_levels(zones.cast.clone(), &cast_own);
        }
        self.zone_volumes = zones;
    }

    fn level_heard(&self, key: &SpeakerKey) -> Option<f64> {
        match key {
            SpeakerKey::Local(id) => Some(self.policy.level_heard(id)),
            SpeakerKey::AirPlay(id) => Some(self.airplay.as_ref()?.device_level_of(id)),
            SpeakerKey::Cast(id) => {
                let zone = self.zone_volumes.cast.get(id).copied();
                let zone = zone.unwrap_or(NO_ZONE_POSITION);
                self.cast.as_ref()?.level_heard(id, zone)
            }
        }
    }

    fn master_volume(&self) -> f64 {
        self.shown_master()
    }

    fn set_equalizer(&mut self, settings: EqSettings) {
        if settings != self.equalizer {
            self.log
                .log(|| format!("equalizer: {}", describe_equalizer(&settings)));
        }
        if settings.enabled != self.equalizer.enabled {
            let now = Instant::now();
            for id in self.playing_ids() {
                self.volume_moves.insert(VolumeMove::Output(id), now);
            }
        }
        self.equalizer = settings;
        if let Some(session) = self.session.as_mut() {
            session.equalizer.set_settings(settings);
        }
    }

    fn airplay_speakers(&self) -> Vec<AirPlayInfo> {
        self.airplay
            .as_ref()
            .map(AirPlaySpeakers::speakers)
            .unwrap_or_default()
    }

    fn airplay_browsing(&self) -> bool {
        self.airplay
            .as_ref()
            .is_some_and(|airplay| !airplay.is_stopped())
    }

    fn browse_again(&mut self) {
        if let Some(airplay) = self
            .airplay
            .as_mut()
            .filter(|airplay| !airplay.is_stopped())
        {
            airplay.browse_again();
        }
        if let Some(cast) = self.cast.as_mut() {
            cast.browse_again();
        }
    }

    fn enabled_airplay(&self) -> Vec<String> {
        self.airplay
            .as_ref()
            .map(AirPlaySpeakers::enabled_ids)
            .unwrap_or_default()
    }

    fn set_airplay_enabled(&mut self, id: &str, enabled: bool) -> Result<(), AirPlayProblem> {
        let Some(airplay) = self.airplay.as_mut() else {
            // Without a sender nothing is listed, so nothing can play.
            return if enabled {
                Err(AirPlayProblem::Unsupported)
            } else {
                Ok(())
            };
        };
        let key = SpeakerKey::AirPlay(id.to_owned()).to_string();
        let unmet = self.met.as_ref().is_some_and(|met| !met.contains(&key));
        let first = enabled && unmet && !airplay.has_settings(id);
        let result = airplay.set_enabled(id, enabled);
        if enabled && result.is_ok() {
            self.take_over_default();
        }
        if first && result.is_ok() {
            self.give_first_row(id, true);
        }
        let Some(airplay) = self.airplay.as_mut() else {
            return result;
        };
        // An off and on inside one poll still reaches the policy (S482).
        if !enabled {
            self.on_demand.switched_off(&id.to_owned());
            airplay.set_let_go(id, false);
        } else if result.is_ok() {
            // A pick, of one already on too, is the user's switch, as on the Mac.
            airplay.picked(id);
            self.on_demand.switched_on(id.to_owned());
        }
        self.sync_airplay_rule();
        if enabled && result.is_ok() {
            self.start_copies_again();
        }
        result
    }

    fn start_airplay_pairing(&mut self, id: &str) -> Result<(), AirPlayProblem> {
        match self.airplay.as_mut() {
            Some(airplay) => airplay.start_pairing(id),
            None => Err(AirPlayProblem::Unsupported),
        }
    }

    fn submit_airplay_pin(&mut self, id: &str, pin: &str) -> bool {
        self.airplay
            .as_mut()
            .is_some_and(|airplay| airplay.submit_pin(id, pin))
    }

    fn cancel_airplay_pairing(&mut self, id: &str) {
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.cancel_pairing(id);
        }
    }

    fn forget_airplay_pairing(&mut self, id: &str) {
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.forget_pairing(id);
        }
        self.sync_airplay_rule();
    }

    fn airplay_pin_prompt(&self) -> Option<AirPlayPinPrompt> {
        self.airplay.as_ref().and_then(AirPlaySpeakers::pin_prompt)
    }

    fn begin_airplay_attempt(&mut self, id: &str) {
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.begin_attempt(id);
        }
    }

    fn ask_airplay_password(&mut self, id: &str) -> Result<(), AirPlayProblem> {
        match self.airplay.as_mut() {
            Some(airplay) => airplay.ask_password(id),
            None => Err(AirPlayProblem::Unsupported),
        }
    }

    fn submit_airplay_password(&mut self, id: &str, password: &str) -> bool {
        let taken = self
            .airplay
            .as_mut()
            .is_some_and(|airplay| airplay.submit_password(id, password));
        self.sync_airplay_rule();
        taken
    }

    fn cancel_airplay_password(&mut self, id: &str) {
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.cancel_password(id);
        }
        self.sync_airplay_rule();
    }

    fn airplay_password_prompt(&self) -> Option<AirPlayPasswordPrompt> {
        self.airplay
            .as_ref()
            .and_then(AirPlaySpeakers::password_prompt)
    }

    fn airplay_waiting_for_user(&self) -> BTreeSet<String> {
        self.airplay
            .as_ref()
            .map(AirPlaySpeakers::waiting_for_user)
            .unwrap_or_default()
    }

    fn airplay_holding_target(&self, id: &str) -> Option<InTarget> {
        self.airplay.as_ref()?.holding_target(id)
    }

    fn airplay_listed_name(&self, id: &str) -> Option<String> {
        Some(self.airplay.as_ref()?.listed_name(id)?.to_owned())
    }

    fn set_airplay_volume(&mut self, id: &str, position: f64) {
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.set_volume(id, position);
        } else {
            self.airplay_volumes.insert(id.to_owned(), position);
        }
    }

    fn restore_airplay_standby_marks(
        &mut self,
        marks: BTreeMap<String, StandbyMarks>,
        names: BTreeMap<String, String>,
    ) {
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.restore_standby_marks(marks.clone());
            airplay.restore_standby_names(names.clone());
        }
        self.airplay_standby_marks = (marks, names);
    }

    fn airplay_standby_marks(&self) -> Option<StoredStandby> {
        let airplay = self.airplay.as_ref()?;
        Some((airplay.standby_marks(), airplay.standby_names()))
    }

    fn move_airplay_row(&mut self, id: &str, row: f64) {
        if let Some(airplay) = self.airplay.as_mut()
            && airplay.move_row(id, row)
        {
            self.volume_moves
                .insert(VolumeMove::AirPlay(id.to_owned()), Instant::now());
        }
    }

    fn set_airplay_volume_dragging(&mut self, id: &str, dragging: bool) {
        self.phone_holds.remove(id);
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.set_volume_dragging(id, dragging);
        }
    }

    fn hold_airplay_volume_for_phone(&mut self, id: &str) {
        if let Some(airplay) = self.airplay.as_mut() {
            // A window drag owns its hold until the mouse lets go (S291).
            if airplay.volume_dragging(id) && !self.phone_holds.contains_key(id) {
                return;
            }
            airplay.set_volume_dragging(id, true);
            self.phone_holds.insert(id.to_owned(), Instant::now());
        }
    }

    fn airplay_play_pause_pressed(&mut self, app: &str, playing: bool) {
        if let Some(pending) = self.wake_resume.as_mut() {
            pending.user_acted = true;
        }
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.play_pause_pressed(app, playing, Instant::now());
        }
    }

    #[cfg(test)]
    fn set_airplay_delay(&mut self, id: &str, delay_ms: f64) {
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.set_delay(id, delay_ms);
        }
    }

    fn airplay_sender_latency_ms(&self) -> Option<f64> {
        self.policy.sender_latency_ms()
    }

    fn airplay_adjustment_base_ms(&self) -> f64 {
        self.policy.adjustment_base_ms()
    }

    fn airplay_adjustment(&self) -> f64 {
        self.policy.airplay_adjustment_ms()
    }

    fn set_airplay_adjustment(&mut self, adjustment_ms: f64) {
        let before = self.policy.airplay_adjustment_ms();
        if self.policy.set_airplay_adjustment_ms(adjustment_ms) {
            let after = self.policy.airplay_adjustment_ms();
            if after != before {
                self.log
                    .log(|| format!("AirPlay delay adjustment: {after} ms"));
            }
            self.hold_back_network();
            self.retime();
        }
    }

    fn cast_speakers(&self) -> Vec<CastInfo> {
        self.cast
            .as_ref()
            .map(CastSpeakers::speakers)
            .unwrap_or_default()
    }

    fn cast_discovery(&self) -> CastDiscovery {
        self.cast
            .as_ref()
            .map_or(CastDiscovery::Off, CastSpeakers::discovery)
    }

    fn cast_on(&self) -> bool {
        (self.cast.as_ref()).is_some_and(|cast| cast.is_on() && !cast.away())
    }

    fn cast_enabled(&self) -> Option<String> {
        self.cast.as_ref().and_then(CastSpeakers::enabled_id)
    }

    fn pick_cast(&mut self) {
        if let Some(cast) = self.cast.as_mut() {
            cast.pick();
        }
    }

    fn set_cast_enabled(&mut self, id: &str, enabled: bool) -> Result<(), CastProblem> {
        let Some(cast) = self.cast.as_mut() else {
            return if enabled {
                Err(CastProblem::NotResponding)
            } else {
                Ok(())
            };
        };
        let result = cast.set_enabled(id, enabled);
        if enabled && result.is_ok() {
            self.take_over_default();
        }
        // An off and on inside one poll still reaches the policy (S482).
        if !enabled {
            self.on_demand.switched_off(&id.to_owned());
        } else if result.is_ok()
            && let Some(on) = self.cast_enabled()
        {
            // A pick, of the one already on too, is the user's switch, as on the Mac.
            self.on_demand.switched_on(on);
        }
        self.sync_cast_rule();
        if enabled && result.is_ok() {
            self.start_copies_again();
        }
        result
    }

    fn turn_cast_on_when_listed(&mut self, id: &str) -> bool {
        self.cast
            .as_mut()
            .map(|cast| cast.turn_on_when_listed(id))
            .is_some()
    }

    fn cast_on_to_save(&self) -> Option<String> {
        self.cast.as_ref().and_then(CastSpeakers::on_to_save)
    }

    fn move_cast_row(&mut self, id: &str, row: f64) {
        if let Some(cast) = self.cast.as_mut() {
            cast.move_row(id, row);
        }
    }

    fn set_cast_muted(&mut self, id: &str, muted: bool) {
        if let Some(cast) = self.cast.as_mut() {
            cast.set_muted(id, muted);
        }
    }

    fn set_cast_offset(&mut self, id: &str, offset_ms: f64) {
        if let Some(cast) = self.cast.as_mut()
            && cast.set_offset(id, offset_ms)
        {
            self.sync_cast_rule();
        }
    }

    fn airplay_ahead_ms(&self) -> f64 {
        self.airplay.as_ref().map_or(0.0, AirPlaySpeakers::ahead_ms)
    }

    fn resync_cast(&mut self, id: &str) {
        if let Some(cast) = self.cast.as_mut() {
            cast.resync(id);
        }
    }

    fn add_cast_address(&mut self, address: CastAddress) {
        if let Some(cast) = self.cast.as_mut() {
            cast.add_address(address);
        }
    }

    fn set_cast_found(&mut self, address: &CastAddress, id: &str) {
        if let Some(cast) = self.cast.as_mut() {
            cast.set_found(address, id);
        }
    }

    fn remove_cast_address(&mut self, address: &CastAddress) {
        if let Some(cast) = self.cast.as_mut() {
            cast.remove_address(address);
            self.sync_cast_rule();
        }
    }

    fn cast_memory_json(&self) -> Option<String> {
        self.cast.as_ref().and_then(CastSpeakers::memory_json)
    }

    fn fill_cast_memory(&mut self, json: &str) {
        if let Some(cast) = self.cast.as_mut() {
            cast.fill_memory(json);
        }
    }

    fn set_cast_file_unread(&mut self, unread: bool) {
        if let Some(cast) = self.cast.as_mut() {
            cast.set_file_unread(unread);
        }
    }

    fn calibration_engine(&self) -> Engine {
        let playing = self.playing_ids();
        Engine {
            session: self.session.as_ref().map(|_| self.sessions_started),
            hold_backs_ms: playing
                .iter()
                .map(|id| (id.clone(), self.policy.hold_back_ms(id)))
                .collect(),
            playing,
            reference: self.policy.reference().map(str::to_owned),
        }
    }

    fn calibration_tap(&self) -> Option<Arc<CalibrationTap>> {
        Some(Arc::clone(&self.calibration_tap))
    }

    fn set_calibration_solo(&mut self, id: Option<&str>) {
        if self.calibration_solo.as_deref() == id {
            return;
        }
        self.calibration_solo = id.map(str::to_owned);
        self.log.log(|| match id {
            Some(id) => format!("calibration: only {} is heard", label(&self.names, id)),
            None => "calibration: every output is heard again".to_owned(),
        });
        for id in self.playing_ids() {
            self.apply_gain(&id);
        }
    }

    fn set_calibration_airplay_solo(&mut self, id: Option<&str>) {
        if let Some(airplay) = self.airplay.as_mut() {
            airplay.set_calibration_solo(id);
        }
    }

    fn open_microphone(&mut self, seconds: f64) -> Result<Box<dyn Microphone>, MicrophoneError> {
        self.driver.open_microphone(seconds)
    }

    fn set_when_source_quits(&mut self, setting: WhenSourceQuits) {
        self.quit_watch.set_setting(setting);
    }

    fn set_resume_after_sleep(&mut self, on: bool) {
        self.resume_after_sleep = on;
    }

    fn set_release_when_quiet(&mut self, minutes: Option<u32>) {
        let now = self.on_demand_now(Instant::now());
        let actions = self.on_demand.set_release(minutes, now);
        self.apply_on_demand(actions);
    }

    fn set_input_pair(&mut self, endpoint_id: &str, pair: u16) {
        if pair == 0 {
            self.input_pairs.remove(endpoint_id);
        } else {
            self.input_pairs.insert(endpoint_id.to_owned(), pair);
        }
    }

    fn silent_output_missing(&mut self) -> bool {
        let chosen = self.policy.enabled_ids();
        self.default_output.as_mut().is_some_and(|(endpoints, _)| {
            endpoints
                .endpoints()
                .is_ok_and(|listed| self.default_switch.silent(&listed, &chosen).is_none())
        })
    }

    fn silent_output_installing(&mut self, installing: bool) {
        self.default_switch.hold_out_cable(installing);
    }

    fn silent_output_added(&mut self) {
        // A whole-system stream that started without a silent endpoint
        // holds the default out; it moves now (VC36).
        self.default_switch.try_again();
        self.routing.last_check = None;
    }

    fn retry_airplay(&mut self) {
        if self
            .airplay
            .as_ref()
            .is_some_and(|airplay| !airplay.is_stopped())
        {
            // A late click (the other window hadn't refreshed yet): the
            // sender runs, so there is nothing to replace.
            self.log
                .log(|| "AirPlay: Retry, but the sender runs".to_owned());
            return;
        }
        if self.starter.is_none() {
            self.log
                .log(|| "AirPlay: Retry, but there is no way to start a sender".to_owned());
            return;
        }
        self.log
            .log(|| "AirPlay: Retry: starting a new sender".to_owned());
        self.restart_airplay(SenderStart::Retry);
    }

    fn follow_new_sessions(&mut self) {
        if !self.take_new_sessions(Instant::now()) {
            return;
        }
        // The device notice may have come before Windows moved this role.
        self.stop_new_defaults_copy();
        // A microphone that just opened leaves its call out now (S486, S514).
        self.sync_call_listeners();
        let failures = self.sync_outputs();
        self.report_failures(failures);
        self.release_held_leads(false);
        self.retime();
    }

    fn stop_new_defaults_copy(&mut self) {
        // Until the first speaker is heard the copies are silent beside the
        // original (S162).
        if self.own_output_plays
            || !(self.default_switch.engaged() || self.holds_out_default_sink)
            || !matches!(self.running_source(), Some(SourceId::WholeSystem))
        {
            return;
        }
        let default = (self.default_output.as_mut())
            .and_then(|(endpoints, _)| endpoints.default_id(Role::Console).ok().flatten());
        if let Some(default) = default.filter(|id| self.playing_ids().contains(id)) {
            // A player opens there 40 to 190 ms after the move, so what the
            // device still holds of the copy covers part of its gap (S524).
            let stopped = [default.clone()];
            self.detach_outputs(&stopped, &stopped, false);
            self.new_default = Some(default);
        }
    }

    fn follow_outputs(&mut self) -> bool {
        if !matches!(self.running_source(), Some(SourceId::WholeSystem)) {
            return false;
        }
        self.refresh_if_needed(false);
        // The switch's own change is told here too and needs no check.
        let default = self
            .default_output
            .as_mut()
            .and_then(|(endpoints, _)| endpoints.default_id(Role::Console).ok().flatten());
        if self.default_switch.left(default.as_deref()) {
            self.default_checked = None;
        }
        self.sync_default_output(true);
        // A call whose output left plays into the stream until it is moved (S487).
        self.sync_call_listeners();
        let failures = self.sync_outputs();
        self.report_failures(failures);
        self.release_held_leads(false);
        self.retime();
        // An app that opens its sound again for the new default misses its first
        // pin, and the second isn't left to the next regular look (S486).
        let now = self.calls_clock.elapsed().as_secs_f64();
        let regular = super::outputs::POLL_PERIOD.as_secs_f64();
        let mut following = self.calls_following.values();
        if following.any(|(_, tries, since)| *tries == 1 && now - since < regular) {
            return true;
        }
        self.routing.leaving.is_some()
            && self
                .routing
                .default_moved_until
                .is_some_and(|until| Instant::now() < until)
    }

    fn poll(&mut self) -> Vec<BackendEvent> {
        self.polls += 1;
        self.follow_power();
        // A busy or stalled output's next try comes a poll closer.
        // So does the end of a listed device's refusals.
        for wait in self
            .busy
            .values_mut()
            .chain(self.stalled.values_mut())
            .chain(self.refused.values_mut().map(|refusal| &mut refusal.left))
        {
            *wait = wait.saturating_sub(1);
        }
        self.tick_stall_trials();
        self.device_volumes.tick();
        self.restart_airplay_when_due();
        if self.policy.tick() {
            self.log.log(|| {
                "a lost output's 10 s are up: it no longer counts for the others' delays".to_owned()
            });
        }
        self.log_session_lead();
        self.log_clock_queues();
        self.log_rested_volumes(Instant::now());
        self.check_audio(Instant::now());
        // Outputs that faded out stop, and then an ended session's capture;
        // a start that waited for them goes ahead.
        self.reap(false);
        self.put_back_local_volumes();
        self.start_when_faded();
        self.reopen_capture_when_due();
        // A session whose capture stopped ends first. One lost because
        // Windows audio restarted, or its device went away, is opened again
        // a moment later while the outputs play on (S329).
        let mut lost = false;
        // Around a sleep, any loss that may pass is opened again (S332).
        let waking = self.power.suspended.is_some() || self.power.window > 0;
        let stop_reason = match self.session.as_mut() {
            None => None,
            Some(session) => match session.capture.as_ref().map(CaptureHandle::state) {
                None => None,
                Some(CaptureState::Running) => {
                    session.trial_polls = session.trial_polls.saturating_sub(1);
                    None
                }
                // An input unplugged again within the trial is waited for too.
                Some(CaptureState::Failed(BackendError::DeviceGone))
                    if session.trial_polls == 0
                        || input_left(&mut self.driver, &session.source) =>
                {
                    lost = true;
                    None
                }
                Some(CaptureState::Failed(error)) if waking && may_start_later(&error) => {
                    lost = true;
                    None
                }
                // "All except" outlives its apps: the mix follows the apps left.
                // "Only these" ends at its follow, as an unwatched one does.
                Some(CaptureState::SourceQuit)
                    if matches!(
                        session.source,
                        SourceId::Apps { .. } | SourceId::AppsExcept { .. }
                    ) =>
                {
                    if !session.quit_held {
                        self.mix_checked = None;
                    }
                    None
                }
                Some(CaptureState::SourceQuit) => Some(StopReason::SourceQuit),
                Some(CaptureState::Failed(error)) => Some(StopReason::CaptureFailed(error)),
            },
        };
        let stop_reason = match stop_reason {
            None if !lost && self.unwatched_app_quit(Instant::now()) => {
                Some(StopReason::SourceQuit)
            }
            other => other,
        };
        let quit_source = match stop_reason {
            Some(StopReason::SourceQuit) => self.session.as_ref().map(|s| s.source.clone()),
            _ => None,
        };
        let stop_reason = match quit_source {
            Some(source)
                if self.decide_quit(&source, Streaming::Running)
                    == SourceQuitAction::SwitchToSystem =>
            {
                self.switch_to_system();
                None
            }
            _ => stop_reason,
        };
        if lost {
            self.lose_capture();
        }
        if let Some(reason) = stop_reason {
            self.log
                .log(|| format!("the capture ended: {}", describe_stop(&reason)));
            self.end_session();
            self.airplay_streaming(false);
            self.release_busy();
            self.pending.push(BackendEvent::Stopped { reason });
        }
        self.take_back_feed();

        // What the AirPlay sender reported.
        if let Some(airplay) = self.airplay.as_mut() {
            let now = Instant::now();
            airplay.heard(self.feed.as_ref().map_or(0.0, FeedSlot::sound_seconds), now);
            airplay.set_playback(
                self.track_info.playback(),
                self.track_info.player_state(),
                now,
            );
            let events = airplay.poll();
            for control in airplay.take_remote_controls() {
                self.track_info.send(control);
                if let Some(pending) = self.wake_resume.as_mut() {
                    pending.user_acted = true;
                }
            }
            self.pending.extend(events);
            self.sync_airplay_rule();
        }
        self.feed_on_demand(Instant::now());
        if let Some(cast) = self.cast.as_mut() {
            let events = cast.poll();
            for event in &events {
                if let BackendEvent::CastIdentified { from, to } = event {
                    self.on_demand.identified(from, to.clone());
                }
            }
            self.pending.extend(events);
            self.sync_cast_rule();
        }
        self.sync_track_info();
        self.wake_resume_tick();

        // Outputs that stopped by themselves.
        let mut stopped: Vec<(String, Option<Stall>)> = Vec::new();
        if let Some(session) = self.session.as_mut() {
            stopped = session
                .outputs
                .iter()
                .filter(|(_, playing)| playing.handle.has_ended())
                .map(|(id, playing)| (id.clone(), playing.handle.stall()))
                .collect();
            // Released before the log says why they ended (S126).
            for (id, _) in &stopped {
                let Some(playing) = session.outputs.remove(id) else {
                    continue;
                };
                // Windows invalidates a stream for a device removal and for a
                // format change alike; only the removal drops the link (S325).
                let opened = playing.handle.setup().map(|setup| setup.format);
                let reformatted = playing.handle.invalidated()
                    && opened.is_some_and(|opened| {
                        self.driver.output_format(id).is_ok_and(|now| now != opened)
                    });
                if !reformatted {
                    self.relinked.insert(id.clone(), self.polls);
                }
                if self.policy.settings(id).enabled {
                    keep_lead(&mut session.held_leads, id, &playing.control);
                }
            }
        }
        let mut ended = Vec::new();
        let mut stalled_again = false;
        for (id, stall) in stopped {
            match stall {
                Some(stall) if self.note_stall(&id, stall) => {
                    stalled_again = true;
                    if let Some(held) = self
                        .session
                        .as_mut()
                        .and_then(|session| session.held_leads.get_mut(&id))
                    {
                        held.polls_left += STALL_RETRY_POLLS;
                    }
                }
                Some(_) => ended.push(id),
                None => {
                    self.log.log(|| {
                        format!(
                            "output {} stopped by itself: its stream failed or its device went \
                             away",
                            label(&self.names, &id)
                        )
                    });
                    ended.push(id);
                }
            }
        }
        ended.extend(self.drop_reformatted_outputs());
        ended.extend(self.drop_runaway_outputs());

        // A stopped output may mean a device went away before its
        // notification arrived, so the list is read again then too.
        self.refresh_if_needed(!ended.is_empty() || stalled_again);
        // An output whose device is no longer listed is lost too, whether or
        // not its stream noticed, and so is one that couldn't play while its
        // device was still listed.
        ended.extend(self.stop_unlisted_outputs());
        ended.extend(self.forget_unlisted_unplayable());
        self.tick_fresh_restarts();
        self.sync_default_output(moves_default(self.running_source().as_ref()));
        let plays = self.can_be_heard() || !self.retiring.is_empty();
        self.sync_master(plays && self.running_source().is_some());
        // Before the outputs, so one a captured app plays on is held out in
        // this pass (S470).
        let now = Instant::now();
        if !self.take_new_sessions(now) {
            self.check_routing_if_due(now);
            self.sync_app_output(false);
        }
        self.sync_call_listeners();
        // An install keeps its own record from its worker thread (VC42).
        let recorded = self.default_switch.record().is_some()
            || self.app_redirect.record().is_some()
            || self.default_switch.installing();
        if recorded && let Some(keep) = self.restore_guard.as_mut() {
            keep();
        }
        let failures = self.sync_outputs();
        self.release_held_leads(true);
        // An output that left or joined moves the others (S177).
        self.retime();
        for id in ended {
            // An output whose device is still there plays again at once
            // (after a format change, say); one that isn't is lost.
            if !self.is_playing(&id) && !failures.iter().any(|(failed, _)| *failed == id) {
                self.lost.insert(id.clone());
                self.pending.push(BackendEvent::OutputLost { id });
            }
        }
        self.report_failures(failures);
        // Outputs that couldn't start were turned off; then what Windows
        // reported of the followed outputs' own volumes.
        self.follow_device_volumes();
        self.follow_port();
        self.read_device_volume_changes();
        self.settle_late_writes();
        self.keep_folds();
        self.follow_mix_apps(now);
        self.log_status_if_due(now);
        self.log_levels_if_due(now);
        self.log_drift(now);
        self.power.awake = Some((self.driver.wall_clock(), self.driver.awake_clock()));
        let mut held_out = self.held_out();
        held_out.sort();
        if held_out != self.held_out_shown {
            self.held_out_shown = held_out;
            self.pending.push(BackendEvent::HeldOutChanged);
        }
        let events = std::mem::take(&mut self.pending);
        // A device volume that changed is logged when its decision changes
        // (S201), so its event isn't; nor is every step of the master.
        for event in events.iter().filter(|event| {
            !matches!(
                event,
                BackendEvent::DeviceVolumeChanged { .. } | BackendEvent::MasterChanged
            )
        }) {
            self.log
                .log(|| format!("event: {}", describe_event(event, &self.names)));
        }
        events
    }
}

/// Whether a capture opened again after a loss delivers another rate or
/// channel count than the one its session started with (S329); unknown
/// either way counts as the same.
fn another_format(started: Option<CaptureAttempt>, now: Option<CaptureAttempt>) -> bool {
    match (started, now) {
        (Some(started), Some(now)) => {
            started.format.rate != now.format.rate || started.format.channels != now.format.channels
        }
        _ => false,
    }
}

/// The endpoint ID, name and kind of each input device in `readings` that
/// has an ID; one whose name can't be read goes by its ID.
fn listed_inputs(readings: &[EndpointReading]) -> Vec<(String, String, OutputKind)> {
    readings
        .iter()
        .filter_map(|reading| {
            let id = reading.id.clone().ok()?;
            let properties = reading.properties.clone().unwrap_or_default();
            let kind = output_kind(
                properties.form_factor,
                properties.enumerator.as_deref().unwrap_or_default(),
                properties.display_port,
            );
            Some((id.clone(), properties.name.unwrap_or(id), kind))
        })
        .collect()
}

/// Whether `source` is an input device that is no longer listed.
fn input_left(driver: &mut impl Driver, source: &SourceId) -> bool {
    let SourceId::Input { endpoint_id } = source else {
        return false;
    };
    driver.inputs().is_ok_and(|readings| {
        !listed_inputs(&readings)
            .iter()
            .any(|(id, ..)| id == endpoint_id)
    })
}

/// Whether a capture that couldn't start again after a loss may start at a
/// later try: Windows audio or PipeWire isn't back yet, the device is held or failed for
/// now, or a running capture's input device went inactive while a sleep is
/// near (a reopen waits for its listing instead, S329). An app that quit, or a source that
/// can't be captured, stays so.
/// An activation Windows never completed, or a capture thread that didn't
/// answer in time ([`BackendError::NotResponding`]), is the last try: each
/// one held the UI thread for the whole wait.
fn may_start_later(error: &BackendError) -> bool {
    match error {
        BackendError::DeviceGone
        | BackendError::DeviceBusy
        | BackendError::InputGone
        | BackendError::ServiceNotRunning => true,
        BackendError::System { code, .. } => *code != TIMED_OUT,
        _ => false,
    }
}

/// Whether a start failed because Windows didn't answer in time: a capture
/// thread that didn't, or an activation Windows never completed.
fn answered_late(error: &BackendError) -> bool {
    matches!(
        error,
        BackendError::NotResponding
            | BackendError::System {
                code: TIMED_OUT,
                ..
            }
    )
}

/// How the log names an output: its last listed name and its endpoint ID.
fn label(names: &BTreeMap<String, String>, id: &str) -> String {
    match names.get(id) {
        Some(name) => format!("\"{name}\" ({id})"),
        None => format!("({id})"),
    }
}

/// The log lines for a listing of `listed` after `previous`: a heading, then
/// each output, and each output gone. Against an earlier listing, a new
/// output is marked `+`, a changed one (a new name, kind or default output)
/// `*`, and one gone `-`.
fn describe_listing(
    previous: Option<&[Endpoint]>,
    listed: &[Endpoint],
    setups: &BTreeMap<String, StreamSetup>,
) -> String {
    let mut text = format!("outputs listed: {}", listed.len());
    for endpoint in listed {
        let mark = match previous.map(|previous| previous.iter().find(|e| e.id == endpoint.id)) {
            None => ' ',
            Some(None) => '+',
            Some(Some(before)) if before != endpoint => '*',
            Some(Some(_)) => ' ',
        };
        let default = if endpoint.is_default {
            format!(", {AUDIO_SYSTEM} default")
        } else {
            String::new()
        };
        let played = setups.get(&endpoint.id).map_or_else(String::new, |setup| {
            format!(
                ", last played at {} Hz, {} ch",
                setup.format.rate, setup.format.channels
            )
        });
        text.push_str(&format!(
            "\n  {mark} \"{}\" ({}): {:?}{default}{played}",
            endpoint.name, endpoint.id, endpoint.kind
        ));
    }
    for gone in previous
        .unwrap_or_default()
        .iter()
        .filter(|before| !listed.iter().any(|endpoint| endpoint.id == before.id))
    {
        text.push_str(&format!("\n  - \"{}\" ({}): gone", gone.name, gone.id));
    }
    text
}

/// `endpoints` with `pids` playing on the one captured alone: on two they
/// would pass for relays.
fn on_captured(
    endpoints: &[EndpointAudio],
    pids: &[u32],
    named: Option<&str>,
) -> Vec<EndpointAudio> {
    let mut counted = endpoints.to_vec();
    for endpoint in &mut counted {
        endpoint.active_pids.retain(|pid| !pids.contains(pid));
    }
    let mut captured = counted.iter_mut();
    if let Some(endpoint) = captured.find(|endpoint| endpoint.is_captured(named)) {
        endpoint.active_pids.extend(pids);
    }
    counted
}

/// The log lines for a double-audio answer of `paths` after `previous`: a
/// heading, each endpoint the source is heard from straight and why, with
/// its mute and volume, then each endpoint dropped since and why.
fn describe_routing(
    paths: &[DirectPath],
    previous: &[DirectPath],
    endpoints: &[EndpointAudio],
    captured: &Captured,
    rendered: &[String],
    played_on: &[PlayedOn],
) -> String {
    let silent = !endpoints.iter().any(|endpoint| {
        endpoint
            .active_pids
            .iter()
            .any(|&pid| captured.captures(pid))
    });
    let mut text = if paths.is_empty() {
        "double audio: none, the source is heard only through AudioSync".to_owned()
    } else {
        format!(
            "double audio: the source plays straight from {} output(s) too",
            paths.len()
        )
    };
    for path in paths {
        let endpoint = endpoints.iter().find(|e| e.id == path.endpoint_id);
        let why = match path.reason {
            DirectReason::DefaultEndpoint => {
                format!("the {AUDIO_SYSTEM} default output, and the whole system is captured")
            }
            DirectReason::Session => {
                let pids: Vec<String> = endpoint
                    .map(|endpoint| {
                        endpoint
                            .active_pids
                            .iter()
                            .filter(|&&pid| captured.captures(pid))
                            .map(u32::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let idle = played_on
                    .iter()
                    .find(|played| played.endpoint_id == path.endpoint_id)
                    .map_or(0, |played| played.idle_checks);
                match pids.as_slice() {
                    [] if silent => "the source played there last and is silent now".to_owned(),
                    [] => format!("no active session of the source there for {idle} check(s)"),
                    [pid] => format!("an active session of process {pid}"),
                    _ => format!("active sessions of processes {}", pids.join(", ")),
                }
            }
        };
        let volume = describe_volume(endpoint.and_then(|endpoint| endpoint.volume));
        let plays = if path.audiosync_plays_here {
            "; AudioSync plays there too"
        } else {
            ""
        };
        text.push_str(&format!(
            "\n  \"{}\" ({}): {why}; {volume}{plays}",
            path.endpoint_name, path.endpoint_id
        ));
    }
    let not_default = format!("not the {AUDIO_SYSTEM} default output anymore");
    for gone in previous.iter().filter(|gone| {
        !paths
            .iter()
            .any(|path| path.endpoint_id == gone.endpoint_id)
    }) {
        let why = match endpoints.iter().find(|e| e.id == gone.endpoint_id) {
            None => "not connected anymore",
            Some(_) if rendered.is_empty() => "AudioSync plays to no output",
            Some(endpoint) => match endpoint.volume {
                Some(volume) if volume.muted => "muted",
                Some(volume) if volume.level <= 0.0 => "volume 0",
                _ if endpoint.virtual_device && !rendered.contains(&endpoint.id) => {
                    "a software device AudioSync doesn't play to"
                }
                _ if gone.reason == DirectReason::DefaultEndpoint && !endpoint.is_default => {
                    not_default.as_str()
                }
                _ => "the source doesn't play there anymore",
            },
        };
        text.push_str(&format!(
            "\n  no longer \"{}\" ({}): {why}",
            gone.endpoint_name, gone.endpoint_id
        ));
    }
    text
}

/// An endpoint's mute and volume, as the log shows them.
fn describe_volume(volume: Option<EndpointVolume>) -> String {
    match volume {
        Some(volume) => format!(
            "{}, volume {:.2}",
            if volume.muted { "muted" } else { "not muted" },
            volume.level
        ),
        None => "mute and volume unknown".to_owned(),
    }
}

/// Whether two captures take in the same process trees, in any order.
fn same_mix(a: &CaptureTarget, b: &CaptureTarget) -> bool {
    let trees = |target: &CaptureTarget| -> Vec<Activation> {
        let mut trees = match target {
            CaptureTarget::Loopback(activation) => vec![*activation],
            CaptureTarget::Mix(activations) => activations.clone(),
            CaptureTarget::Input { .. } => Vec::new(),
        };
        trees.sort_by_key(|activation| activation.target_pid);
        trees
    };
    trees(a) == trees(b)
}

/// A source as the log names it.
fn describe_source(source: &SourceId) -> String {
    match source {
        SourceId::WholeSystem => "the whole system".to_owned(),
        SourceId::App { root_pid } => format!("the app of process {root_pid}"),
        SourceId::Apps {
            root_pids,
            executables,
        } => format!(
            "the apps of processes {root_pids:?} and others running {}",
            executables.join(", ")
        ),
        SourceId::AppsExcept { executables } => {
            format!("All Apps Except {}", executables.join(", "))
        }
        SourceId::Input { endpoint_id } => format!("the input device {endpoint_id}"),
    }
}

/// The audio system the debug log names for the host's outputs and capture.
const AUDIO_SYSTEM: &str = if cfg!(target_os = "linux") {
    "PipeWire"
} else {
    "Windows"
};

/// The audio system that converts between AudioSync's float samples and a
/// device's format.
const CONVERTER: &str = if cfg!(target_os = "linux") {
    "PipeWire"
} else {
    "Windows"
};

/// What a capture captures, and the format the audio system delivers it in.
fn describe_capture(target: &CaptureTarget, setup: Option<CaptureAttempt>) -> String {
    let what = match target {
        CaptureTarget::Loopback(activation) => {
            let pid = activation.target_pid;
            match activation.mode {
                LoopbackMode::ExcludeTree => {
                    format!("everything except process {pid} and its children")
                }
                LoopbackMode::IncludeTree => format!("process {pid} and its children"),
            }
        }
        CaptureTarget::Mix(activations) => {
            let pids: Vec<u32> = activations.iter().map(|a| a.target_pid).collect();
            format!("processes {pids:?} and their children, mixed")
        }
        CaptureTarget::Input { endpoint_id, pair } => {
            let playing = setup.map_or(InputPair::FIRST, |attempt| attempt.pair);
            let channels = describe_pair(playing);
            if setup.is_some() && *pair != playing.index {
                format!(
                    "input device {endpoint_id}, {channels} (saved pair {} is not available)",
                    pair + 1
                )
            } else {
                format!("input device {endpoint_id}, {channels}")
            }
        }
    };
    let format = match setup {
        Some(attempt) => {
            let sample = match attempt.format.sample {
                SampleType::F32 => "32-bit float",
                SampleType::I16 => "16-bit integer",
            };
            let converted = if attempt.autoconvert {
                format!(", converted by {CONVERTER}")
            } else {
                String::new()
            };
            format!(
                "{} Hz, {} ch, {sample}{converted}",
                attempt.format.rate, attempt.format.channels
            )
        }
        None => "format not known".to_owned(),
    };
    format!("{what}; {format}")
}

/// How an output's stream is set up, as the log shows it.
fn describe_stream(setup: Option<StreamSetup>) -> String {
    let Some(setup) = setup else {
        return "stream format not known".to_owned();
    };
    let format = setup.format;
    let samples = if format.convert {
        format!("float, converted by {CONVERTER} to the device's format")
    } else {
        "float, the device's own format".to_owned()
    };
    let buffer_ms = f64::from(setup.buffer_frames) * 1_000.0 / f64::from(format.rate.max(1));
    format!(
        "{}, {samples}; buffer {} frames ({buffer_ms:.1} ms)",
        // Its samples part already says whether it converts.
        describe_format(Some(RenderFormat {
            convert: false,
            ..format
        })),
        setup.buffer_frames
    )
}

/// An output's rate, channels and channel mask, as the log shows them.
fn describe_format(format: Option<RenderFormat>) -> String {
    match format {
        Some(format) => format!(
            "{} Hz, {} ch (mask 0x{:x}){}",
            format.rate,
            format.channels,
            format.channel_mask,
            if format.convert {
                format!(", converted by {CONVERTER}")
            } else {
                String::new()
            }
        ),
        None => "a format not known".to_owned(),
    }
}

/// The log line of a capture that started: what it captures, the format
/// Windows delivers it in, and whether it feeds the AirPlay sender.
fn describe_capture_start(
    target: &CaptureTarget,
    setup: Option<CaptureAttempt>,
    feeds_airplay: bool,
) -> String {
    let airplay = if feeds_airplay {
        "; it feeds the AirPlay sender"
    } else {
        ""
    };
    format!(
        "capture started: {}{airplay}",
        describe_capture(target, setup)
    )
}

/// What a Bluetooth output's start decided of its link (S325): `age` is the
/// polls since its endpoint appeared, `None` for one listed at launch or
/// whose appearance an earlier start used up.
fn describe_fresh_link(output: &str, age: Option<u64>) -> String {
    let Some(age) = age else {
        return format!("output {output}: it plays as is: its Bluetooth link isn't new");
    };
    let seconds = age as f64 * super::outputs::POLL_PERIOD.as_secs_f64();
    format!(
        "output {output}: its Bluetooth link came up {seconds:.1} s before this start; it \
         restarts once 2 s from now"
    )
}

/// A volume slider position for the log: a dragged slider gives long
/// fractions such as 27.536231994628906.
fn logged_volume(volume: f64) -> f64 {
    (volume * 100.0).round() / 100.0
}

/// The log line of an output that started: the output as [`label`] names
/// it, how its stream is set up, its hold-back in ms, its volume slider
/// position, the gain it plays at and, for a Bluetooth output, what its
/// start lead adds in capture frames (S230).
fn describe_output_start(
    label: &str,
    setup: Option<StreamSetup>,
    hold_back_ms: f64,
    volume: f64,
    gain: f32,
    extra_lead_frames: i64,
) -> String {
    let bluetooth = if extra_lead_frames > 0 {
        let ms = extra_lead_frames as f64 * 1_000.0 / f64::from(SESSION_RATE);
        format!("; Bluetooth, extra lead {ms:.1} ms")
    } else {
        String::new()
    };
    format!(
        "output {label} started: {}; delay {hold_back_ms} ms, volume {} (gain {gain:.3}){bluetooth}",
        describe_stream(setup),
        logged_volume(volume),
    )
}

/// What a status line covers: the time since the last one, and the frames
/// the capture had written by then and by now.
#[derive(Clone, Copy, Debug, PartialEq)]
struct StatusSpan {
    elapsed: Duration,
    frames_then: u64,
    frames: u64,
}

/// Whether a status check at `now`, with `frames` captured so far, owes the
/// log a status line. `last` is the mark of the last line: when it came and
/// the frames captured then. The first check of a session only sets the
/// mark; a later one owes a line once [`STATUS_INTERVAL`] has passed since
/// the mark, and moves the mark to `now`.
fn status_due(last: &mut Option<(Instant, u64)>, now: Instant, frames: u64) -> Option<StatusSpan> {
    let Some((since, frames_then)) = *last else {
        *last = Some((now, frames));
        return None;
    };
    let elapsed = now.saturating_duration_since(since);
    if elapsed < STATUS_INTERVAL {
        return None;
    }
    *last = Some((now, frames));
    Some(StatusSpan {
        elapsed,
        frames_then,
        frames,
    })
}

/// One playing output's part of a status line, as read from the atomics its
/// audio thread keeps.
#[derive(Clone, Debug, PartialEq)]
struct OutputStatus {
    /// The output as [`label`] names it.
    label: String,
    /// Its hold-back, in ms.
    hold_back_ms: f64,
    /// The delay its renderer was asked for, in session-rate frames.
    delay_frames: i64,
    /// Its volume slider position.
    volume: f64,
    /// The gain it plays at.
    gain: f32,
    /// Its reader's last published lag.
    lag_frames: i64,
    /// Its reader's counters.
    counters: ReaderCounters,
    /// Capture frames its converter was slowed down by to keep the reader
    /// off W or follow the capture's clock (S206, S207), sped up by to
    /// follow it (S207), and device frames it couldn't produce.
    slowed_frames: u64,
    sped_frames: u64,
    shortfall_frames: u64,
    /// The shortages its slow-down made up (S206) and its least slack, `None`
    /// before the observer's warm-up (S229).
    shortage_frames: u64,
    least_slack_ns: Option<i64>,
    /// Its render thread's late and empty wakes.
    wakes: WakeCounts,
}

/// A status line: what the session captures from `source`, how fast over
/// `span` and the capture's `glitches` so far, then a line per output in
/// `outputs` (or that none plays), then the AirPlay sender's status when it
/// has one.
fn describe_status(
    source: &SourceId,
    span: StatusSpan,
    glitches: CaptureGlitches,
    outputs: &[OutputStatus],
    airplay: Option<&str>,
) -> String {
    let seconds = span.elapsed.as_secs_f64();
    let mut text = format!(
        "status: capturing {}; {} frames captured, {:.0} frames/s over {seconds:.1} s; \
         discontinuities {}, gap fill {} frames, silent packets {}, \
         zero holes {} ({} frames, longest {:.1} ms, {} with flagged or filled silence)",
        describe_source(source),
        span.frames,
        span.frames.saturating_sub(span.frames_then) as f64 / seconds,
        glitches.discontinuities,
        glitches.gap_fill_frames,
        glitches.silent_packets,
        glitches.zero_holes.holes,
        glitches.zero_holes.frames,
        glitches.longest_zero_hole_ms(),
        glitches.zero_holes.flagged,
    );
    for output in outputs {
        let counters = output.counters;
        text.push_str(&format!(
            "\n  output {}: delay {} ms ({} frames), volume {} (gain {:.3}), lag {} frames; \
             primes {}, resyncs {}, starved reads {} ({} frames), drift skips {} ({} frames), \
             drift silences {} ({} frames), rejected copies {}, slowed {} frames, \
             sped {} frames, shortfall {} frames, shortage {} frames, least slack {}, \
             late wakes {}, empty wakes {}",
            output.label,
            output.hold_back_ms,
            output.delay_frames,
            logged_volume(output.volume),
            output.gain,
            output.lag_frames,
            counters.primes,
            counters.resyncs,
            counters.starved_renders,
            counters.starved_frames,
            counters.drift_skips,
            counters.drift_skip_frames,
            counters.drift_silences,
            counters.drift_silence_frames,
            counters.rejected_copies,
            output.slowed_frames,
            output.sped_frames,
            output.shortfall_frames,
            output.shortage_frames,
            output
                .least_slack_ns
                .map_or("n/a".to_owned(), |ns| format!("{:.1} ms", ns as f64 / 1e6)),
            output.wakes.late,
            output.wakes.empty,
        ));
    }
    if outputs.is_empty() {
        text.push_str("\n  no output plays");
    }
    if let Some(airplay) = airplay {
        text.push('\n');
        text.push_str(airplay);
    }
    text
}

/// The equalizer settings as the log shows them.
fn describe_equalizer(settings: &EqSettings) -> String {
    let bands: Vec<String> = settings
        .gains_db
        .iter()
        .map(|gain| format!("{gain:+.1}"))
        .collect();
    format!(
        "{}, preamp {:+.1} dB, bands {} dB",
        if settings.enabled { "on" } else { "off" },
        settings.preamp_db,
        bands.join(" ")
    )
}

/// Why playback stopped on its own, as the log says it.
fn describe_stop(reason: &StopReason) -> String {
    match reason {
        StopReason::SourceQuit => "the source app quit".to_owned(),
        StopReason::CaptureFailed(error) => format!("the capture was lost ({error})"),
        StopReason::SystemSwitchFailed(error) => {
            format!("the source app quit and the whole system didn't start ({error})")
        }
    }
}

/// An event the backend reports, as the log says it.
fn describe_event(event: &BackendEvent, names: &BTreeMap<String, String>) -> String {
    match event {
        BackendEvent::OutputsChanged => "the outputs changed".to_owned(),
        BackendEvent::MasterChanged => "the master changed".to_owned(),
        BackendEvent::OutputLost { id } => format!("output {} lost", label(names, id)),
        BackendEvent::OutputFailed { id, error } => {
            format!("output {} failed: {error}", label(names, id))
        }
        BackendEvent::OutputBusy { id } => {
            format!(
                "output {} busy: another app holds its device",
                label(names, id)
            )
        }
        BackendEvent::OutputFree { id } => {
            format!("output {} no longer waits for its device", label(names, id))
        }
        BackendEvent::CaptureBusy => "capture busy: another app holds its input".to_owned(),
        BackendEvent::InputMoved { from, to, .. } => {
            format!("the capture follows its input device from {from} to {to}")
        }
        BackendEvent::InputAway => "the capture waits for its input device to be listed".to_owned(),
        BackendEvent::CaptureFree => "the capture no longer waits for its input".to_owned(),
        BackendEvent::OutputStalled { id } => {
            format!(
                "output {} stalled again soon after a reopen",
                label(names, id)
            )
        }
        BackendEvent::OutputStruggling { id } => {
            format!(
                "output {} ran away again soon after a reopen",
                label(names, id)
            )
        }
        BackendEvent::OutputRefused { id } => {
            format!(
                "output {} didn't open for about thirty seconds",
                label(names, id)
            )
        }
        BackendEvent::OutputPlaysAgain { id } => {
            format!(
                "output {} no longer counts as stalled or refused",
                label(names, id)
            )
        }
        BackendEvent::Stopped { reason } => format!("session stops: {}", describe_stop(reason)),
        BackendEvent::SwitchedToSystem => {
            "the captured app quit: the whole system is the source now".to_owned()
        }
        BackendEvent::SwitchFailed { error } => {
            format!("the new source couldn't start ({error}): the one before it plays again")
        }
        BackendEvent::HeardTwice { paths } if paths.is_empty() => {
            "the source is heard only through AudioSync again".to_owned()
        }
        BackendEvent::HeardTwice { paths } => {
            let endpoints: Vec<String> = paths
                .iter()
                .map(|path| label(names, &path.endpoint_id))
                .collect();
            format!(
                "the source is heard twice, straight from {}",
                endpoints.join(", ")
            )
        }
        BackendEvent::WaitingForAudio { waiting: true } => {
            "the source has played no sound yet in this session".to_owned()
        }
        BackendEvent::WaitingForAudio { waiting: false } => {
            "no longer waiting for sound: it arrived, the capture closed, or the session ended"
                .to_owned()
        }
        BackendEvent::Woke => "the PC woke".to_owned(),
        BackendEvent::AirPlayChanged => "the AirPlay speakers changed".to_owned(),
        BackendEvent::AirPlayPlaying { id } => format!("AirPlay speaker ({id}) plays"),
        BackendEvent::AirPlayTrouble { id, problem } => {
            format!("AirPlay speaker ({id}) stopped ({problem:?}); the sender keeps trying")
        }
        BackendEvent::AirPlayUnannounced { id, unannounced } => format!(
            "AirPlay speaker ({id}) {}",
            if *unannounced {
                "is not on the network; it plays once it is announced"
            } else {
                "is announced again"
            }
        ),
        BackendEvent::AirPlayWaitOver { id } => {
            format!("AirPlay speaker ({id}) no longer waits: the sender started it")
        }
        BackendEvent::SpeakersTaken { ids } => {
            format!("speakers another device uses now: {ids:?}")
        }
        BackendEvent::AirPlayFailed { id, problem } => {
            format!("AirPlay speaker ({id}) can't play ({problem:?}); it is turned off")
        }
        BackendEvent::AirPlayMemberNeedsPassword { id, member_id } => {
            format!(
                "AirPlay target ({id}) turned off: its member ({member_id}) asks for a password"
            )
        }
        BackendEvent::AirPlayPaired { id } => format!("AirPlay speaker ({id}) paired and on"),
        BackendEvent::AirPlayStopped => {
            "the AirPlay sender stopped; it waits for the user's Retry".to_owned()
        }
        BackendEvent::AirPlayPtpFree => {
            "an AirPlay session bound the PTP ports; they are free again".to_owned()
        }
        BackendEvent::AirPlayPtpPortsTaken => {
            "PTP port 319 or 320 is taken; AirPlay speakers that need PTP can't play".to_owned()
        }
        BackendEvent::DeviceVolumeChanged { id } => {
            format!("output {}: its own volume changed", label(names, id))
        }
        BackendEvent::HeldOutChanged => "the outputs held out changed".to_owned(),
        BackendEvent::CastChanged => "the Google Cast speakers changed".to_owned(),
        BackendEvent::CastIdentified { from, to } => {
            format!("Google Cast speaker {from}, added by address, is {to}")
        }
        BackendEvent::CastPlaying { id } => format!("Google Cast speaker ({id}) plays"),
        BackendEvent::CastFailed { id, problem } => {
            format!("Google Cast speaker ({id}) can't play ({problem:?}); it is turned off")
        }
        BackendEvent::CastSenderFailed { was_on } => match was_on {
            Some(id) => format!("the Google Cast sender stopped; speaker ({id}) is turned off"),
            None => "the Google Cast sender stopped".to_owned(),
        },
        BackendEvent::CastUnauthenticated { id } => {
            format!("Google Cast speaker ({id}) didn't prove it's genuine; it plays anyway")
        }
        BackendEvent::CastMemoryChanged => "the Google Cast settings changed".to_owned(),
        BackendEvent::PairingStore { saved: true } => {
            "the AirPlay pairings' file can be written again".to_owned()
        }
        BackendEvent::PairingStore { saved: false } => {
            "the AirPlay pairings' file couldn't be written; pairings added or forgotten \
             since last until AudioSync quits"
                .to_owned()
        }
        BackendEvent::PairingsKeptAside { file } => {
            format!("the AirPlay pairings' file ignored at launch was kept as {file}")
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::thread;

    use audiosync_airplay::clock::SenderClock;
    use audiosync_airplay::discovery::Device;
    use audiosync_airplay::error::ErrorKind;
    use audiosync_airplay::sender::{NowPlaying, SpeakerState};
    use audiosync_airplay::stream::{Stream, StreamConfig};
    use audiosync_airplay::volume::Volume;
    use audiosync_core::render::STOP_FADE_CAP;

    use super::*;
    use crate::audio::airplay::tests::{Call, FakeAirPlay, OPEN_TXT, device, id_of};
    use crate::audio::app_output::Previous;
    use crate::audio::app_output::tests as app_fakes;
    use crate::audio::backend::OutputKind;
    use crate::audio::capture::Activation;
    use crate::audio::default_output::tests as switch_fakes;
    use crate::audio::mock::{MOCK_OWN_PID, MockBackend};
    use crate::audio::now_playing::DROP_AFTER;
    use crate::audio::now_playing::fake::{FakeReader, shared_labels, track};
    use crate::audio::outputs::{EndpointProperties, EndpointReading, form_factor};
    use crate::audio::render::StallSign;
    use crate::audio::routing::{DirectPath, DirectReason, HOLD_CHECKS};
    use crate::audio::test_cells::{SyncCell, SyncRefCell};
    use crate::debug_log::{FILE_NAME, TEST_FLUSH, assert_in_order, read_messages, test_dir};
    use audiosync_core::policy::call_listeners::{HOLD, STAYED_AFTER};

    const SPEAKERS: &str = "speakers";
    const HEADPHONES: &str = "headphones";
    const USB_OUTPUT: &str = "usb-dac";
    const PLAYER_PID: u32 = 2000;

    /// A stopped mock with two outputs, both on and listed once (as the UI
    /// does), and one app.
    fn backend() -> MockBackend {
        let mut backend = MockBackend::empty();
        backend.connect_output(SPEAKERS, "Speakers");
        backend.connect_output(HEADPHONES, "Headphones");
        backend.add_app(PLAYER_PID, "player.exe");
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        backend.set_output_enabled(HEADPHONES, true).unwrap();
        backend.list_outputs().unwrap();
        backend
    }

    fn playing(backend: &MockBackend) -> Vec<String> {
        backend.playing_ids()
    }

    // covers: S10
    #[test]
    fn the_whole_system_is_captured_without_audiosync() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(
            backend.driver().captures_started(),
            [CaptureTarget::Loopback(Activation {
                mode: LoopbackMode::ExcludeTree,
                target_pid: MOCK_OWN_PID,
            })]
        );
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
    }

    /// The default-output seam's fakes, shared with the test.
    type SwitchFakes = (
        switch_fakes::Calls,
        switch_fakes::Shared<switch_fakes::Fake>,
        switch_fakes::Shared<switch_fakes::Store>,
    );

    fn with_switch(backend: &mut MockBackend) -> SwitchFakes {
        let calls = switch_fakes::Calls::default();
        let fake =
            switch_fakes::Shared(Arc::new(SyncRefCell::new(switch_fakes::Fake::new(&calls))));
        let store =
            switch_fakes::Shared(Arc::new(SyncRefCell::new(switch_fakes::Store::new(&calls))));
        backend.set_default_switch(Box::new(fake.clone()), Box::new(store.clone()));
        (calls, fake, store)
    }

    fn console(fake: &switch_fakes::Shared<switch_fakes::Fake>) -> Option<String> {
        fake.0.borrow().console.clone()
    }

    // covers: S469
    #[test]
    fn a_whole_system_stream_moves_the_default_and_a_stop_puts_it_back() {
        let mut backend = backend();
        let (_, fake, store) = with_switch(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
        assert_eq!(
            backend.default_output_record(),
            Some(switch_fakes::the_record())
        );
        backend.stop();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::SPEAKERS));
        assert_eq!(store.0.borrow().record, None);
        assert_eq!(backend.default_output_record(), None);
    }

    // covers: S212, S469
    #[test]
    fn a_record_read_while_the_whole_system_streams_never_plays_it_twice() {
        // The default a crash left on the cable, and one back on the
        // speakers, which the stream moves itself.
        for left_on in [switch_fakes::CABLE, switch_fakes::SPEAKERS] {
            let mut backend = backend();
            let calls = switch_fakes::Calls::default();
            let mut fake = switch_fakes::Fake::new(&calls);
            fake.console = Some(left_on.to_owned());
            fake.multimedia = Some(left_on.to_owned());
            let fake = switch_fakes::Shared(Arc::new(SyncRefCell::new(fake)));
            let mut store = switch_fakes::Store::new(&calls);
            store.record = Some(switch_fakes::the_record());
            store.held = true;
            let store = switch_fakes::Shared(Arc::new(SyncRefCell::new(store)));
            backend.set_default_switch(Box::new(fake.clone()), Box::new(store.clone()));
            store.0.borrow_mut().held = false;
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.restore_after_late_read();
            assert_eq!(
                console(&fake).as_deref(),
                Some(switch_fakes::CABLE),
                "the speakers play it and the copy, left on {left_on}"
            );
            backend.default_checked = None;
            backend.poll();
            assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
            assert!(backend.default_switch.switched());
            let record = Some(switch_fakes::the_record());
            assert_eq!(backend.default_output_record(), record);
            backend.stop();
            assert_eq!(console(&fake).as_deref(), Some(switch_fakes::SPEAKERS));
            assert_eq!(store.0.borrow().record, None);
        }
    }

    /// The switch fake, noting the output-level writes made before each default move.
    struct LevelsSeen {
        fake: switch_fakes::Shared<switch_fakes::Fake>,
        record: crate::audio::mock::VolumeRecord,
        seen: Arc<SyncRefCell<Vec<Vec<crate::audio::mock::VolumeWrite>>>>,
    }

    impl DefaultEndpoints for LevelsSeen {
        fn default_id(&mut self, role: Role) -> Result<Option<String>, String> {
            self.fake.default_id(role)
        }

        fn set_default(&mut self, id: &str, role: Role) -> Result<(), String> {
            self.seen.borrow_mut().push(self.record.writes());
            self.fake.set_default(id, role)
        }

        fn endpoints(&mut self) -> Result<Vec<crate::audio::default_output::Candidate>, String> {
            self.fake.endpoints()
        }
    }

    // covers: S491, S472
    #[test]
    fn the_found_level_goes_back_before_the_default_output_at_a_stop_and_a_quit() {
        let mut backend = backend();
        backend.set_output_level(SPEAKERS, 0.18);
        backend.poll();
        let calls = switch_fakes::Calls::default();
        let fake =
            switch_fakes::Shared(Arc::new(SyncRefCell::new(switch_fakes::Fake::new(&calls))));
        let store =
            switch_fakes::Shared(Arc::new(SyncRefCell::new(switch_fakes::Store::new(&calls))));
        let seen = Arc::new(SyncRefCell::new(Vec::new()));
        let levels = LevelsSeen {
            fake: fake.clone(),
            record: backend.volume_record(),
            seen: Arc::clone(&seen),
        };
        backend.set_default_switch(Box::new(levels), Box::new(store));
        let found = crate::audio::mock::VolumeWrite::Level {
            id: SPEAKERS.to_owned(),
            level: 0.18,
        };
        let session = |backend: &mut MockBackend, quit: bool| {
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.poll();
            // Raised in Windows while it streams.
            backend.set_output_level(SPEAKERS, 0.6);
            backend.poll();
            if quit {
                backend.shut_down();
            } else {
                backend.stop();
                for _ in 0..10 {
                    backend.poll();
                }
            }
            assert_eq!(console(&fake).as_deref(), Some(switch_fakes::SPEAKERS));
            let before_restore = seen.borrow().last().cloned().unwrap_or_default();
            let put_back = before_restore
                .iter()
                .filter(|write| **write == found)
                .count();
            assert_eq!(
                put_back,
                if quit { 2 } else { 1 },
                "quit {quit}: {before_restore:?}"
            );
        };
        session(&mut backend, false);
        session(&mut backend, true);
    }

    // covers: S517, S472
    #[cfg(windows)]
    #[test]
    fn a_close_request_puts_back_the_level_of_a_second_local_output() {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, SendMessageW, WM_CLOSE};

        let mut backend = backend();
        backend.set_output_level(HEADPHONES, 0.18);
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        // Raised in Windows while it streams.
        backend.set_output_level(HEADPHONES, 0.6);
        backend.poll();
        assert_eq!(crate::platform::counted_quits(), 0);
        let window = crate::platform::on_session_end(Box::new(|| {})).expect("the hidden window");
        let hwnd = HWND(window as *mut core::ffi::c_void);
        // SAFETY: the window belongs to this thread, so its procedure runs right here.
        unsafe { SendMessageW(hwnd, WM_CLOSE, None, None) };
        // What main does once that quit has ended the event loop.
        if crate::platform::counted_quits() == 1 {
            backend.shut_down();
        }
        let found = crate::audio::mock::VolumeWrite::Level {
            id: HEADPHONES.to_owned(),
            level: 0.18,
        };
        let writes = backend.volume_record().writes();
        assert!(writes.contains(&found), "{writes:?}");
        // SAFETY: made on this thread above.
        unsafe { DestroyWindow(hwnd) }.expect("a close request leaves the window");
    }

    // covers: S491, S472
    #[test]
    fn the_found_level_goes_back_before_the_default_output_after_a_late_switch_off() {
        let mut backend = backend();
        backend.set_output_level(SPEAKERS, 0.18);
        backend.poll();
        let calls = switch_fakes::Calls::default();
        let fake =
            switch_fakes::Shared(Arc::new(SyncRefCell::new(switch_fakes::Fake::new(&calls))));
        let store =
            switch_fakes::Shared(Arc::new(SyncRefCell::new(switch_fakes::Store::new(&calls))));
        let seen = Arc::new(SyncRefCell::new(Vec::new()));
        let levels = LevelsSeen {
            fake: fake.clone(),
            record: backend.volume_record(),
            seen: Arc::clone(&seen),
        };
        backend.set_default_switch(Box::new(levels), Box::new(store));
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.set_output_level(SPEAKERS, 0.6);
        backend.poll();
        // The headphones are switched off just before the stop and fade out longer.
        backend.driver().hold_fades(true);
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        backend.poll();
        backend.stop();
        backend.end_renderer(SPEAKERS);
        for _ in 0..5 {
            backend.poll();
        }
        backend.driver().hold_fades(false);
        for _ in 0..5 {
            backend.poll();
        }
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::SPEAKERS));
        let found = crate::audio::mock::VolumeWrite::Level {
            id: SPEAKERS.to_owned(),
            level: 0.18,
        };
        let before_restore = seen.borrow().last().cloned().unwrap_or_default();
        assert!(before_restore.contains(&found), "{before_restore:?}");
    }

    // covers: VC41
    #[test]
    fn a_stream_started_while_vb_cable_installs_never_takes_the_cable_as_the_default() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        let on = |id: &str| (Some(id.to_owned()), Some(id.to_owned()));
        {
            let mut fake = fake.0.borrow_mut();
            for candidate in &mut fake.endpoints {
                candidate.vb_cable = candidate.id == switch_fakes::CABLE;
            }
            // Windows moved the defaults to the cable as it appeared.
            (fake.console, fake.multimedia) = on(switch_fakes::CABLE);
        }
        backend.silent_output_installing(true);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(backend.default_output_record(), None);
        // The install sets them back within its guard, then is done.
        {
            let mut fake = fake.0.borrow_mut();
            (fake.console, fake.multimedia) = on(switch_fakes::SPEAKERS);
        }
        backend.silent_output_installing(false);
        backend.silent_output_added();
        backend.poll();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
        assert_eq!(
            backend.default_output_record(),
            Some(switch_fakes::the_record())
        );
    }

    // covers: VC36
    #[test]
    fn an_added_silent_output_has_the_routing_checked_at_the_next_poll() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        let checked = Instant::now();
        backend.routing.last_check = Some(checked);
        backend.poll();
        assert_eq!(backend.routing.last_check, Some(checked), "not due yet");
        backend.silent_output_added();
        backend.poll();
        assert!(backend.routing.last_check > Some(checked));
    }

    // covers: VC36
    #[test]
    fn the_double_audio_report_clears_once_an_added_silent_output_takes_over() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        for candidate in &mut fake.0.borrow_mut().endpoints {
            candidate.vb_cable = candidate.id == switch_fakes::CABLE;
        }
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.set_default_output(TV);
        backend.list_outputs().unwrap();
        backend.silent_output_installing(true);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(heard_twice(&backend.poll()), [[TV]]);
        backend.silent_output_installing(false);
        backend.silent_output_added();
        assert_eq!(heard_twice(&backend.poll()), [Vec::<String>::new()]);
    }

    // covers: VC36
    #[test]
    fn a_cable_added_outside_the_app_takes_the_default_once_the_install_guard_is_over() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        let cable = {
            let mut fake = fake.0.borrow_mut();
            let at = fake
                .endpoints
                .iter()
                .position(|candidate| candidate.id == switch_fakes::CABLE)
                .unwrap();
            fake.endpoints.remove(at)
        };
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(backend.default_output_record(), None);
        // The installer adds the cable while the stream runs.
        fake.0.borrow_mut().endpoints.push(cable);
        backend.default_checked = None;
        backend.poll();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::SPEAKERS));
        backend.default_switch.settled();
        backend.default_checked = None;
        backend.poll();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
        assert_eq!(
            backend.default_output_record(),
            Some(switch_fakes::the_record())
        );
    }

    // covers: S382
    #[test]
    fn double_audio_held_back_while_a_silent_output_exists_is_reported_once_it_goes() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.set_default_output(TV);
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(
            heard_twice(&backend.poll()).is_empty(),
            "the switch handles it"
        );
        fake.0
            .borrow_mut()
            .endpoints
            .retain(|candidate| candidate.id != switch_fakes::CABLE);
        assert_eq!(check_routing(&mut backend), [[TV]]);
    }

    // covers: VC45
    #[test]
    fn vb_cable_is_no_speaker_and_no_source_while_it_is_the_silent_endpoint() {
        use crate::audio::outputs::DeviceTraits;
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        for candidate in &mut fake.0.borrow_mut().endpoints {
            candidate.vb_cable = candidate.id == switch_fakes::CABLE;
        }
        backend.connect_output_as(switch_fakes::CABLE, "CABLE Input", OutputKind::Virtual);
        backend.set_output_traits(
            switch_fakes::CABLE,
            DeviceTraits {
                vb_cable: true,
                ..DeviceTraits::default()
            },
        );
        let speaker_ids = |backend: &mut MockBackend| -> Vec<String> {
            let listed = backend.list_outputs().unwrap();
            listed.into_iter().map(|output| output.id).collect()
        };
        assert_eq!(speaker_ids(&mut backend), [HEADPHONES, SPEAKERS]);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
        assert_eq!(speaker_ids(&mut backend), [HEADPHONES, SPEAKERS]);

        let input = |id: &str, name: &str, vb_cable: bool| EndpointReading {
            index: 0,
            id: Ok(id.to_owned()),
            properties: Ok(EndpointProperties {
                name: Some(name.to_owned()),
                vb_cable,
                ..EndpointProperties::default()
            }),
        };
        let sources = input_sources(vec![
            input("cable-out", "CABLE Output", true),
            input("mic", "Microphone", false),
        ]);
        let names: Vec<&str> = sources.iter().map(|source| source.name.as_str()).collect();
        assert_eq!(names, ["Microphone"]);
    }

    // covers: S469, S186
    #[test]
    fn the_default_comes_back_only_once_the_outputs_have_faded() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.driver().hold_fades(true);
        backend.stop();
        backend.poll();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
        assert!(backend.default_output_record().is_some());
        backend.driver().hold_fades(false);
        backend.poll();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::SPEAKERS));
        assert_eq!(backend.default_output_record(), None);

        // A change to one app's source fades the whole system's copy out
        // first too.
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.driver().hold_fades(true);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.poll();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
        backend.driver().hold_fades(false);
        backend.poll();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::SPEAKERS));
    }

    // covers: S474
    #[test]
    fn the_restore_guard_is_kept_only_while_a_record_is_on_disk() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let mut backend = backend();
        let _fakes = with_switch(&mut backend);
        let kept = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&kept);
        backend.set_restore_guard(Box::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }));
        backend.poll();
        assert_eq!(kept.load(Ordering::Relaxed), 0);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        assert_eq!(kept.load(Ordering::Relaxed), 1);
        backend.stop();
        backend.poll();
        assert_eq!(kept.load(Ordering::Relaxed), 1);
    }

    // covers: S469
    #[test]
    fn a_whole_system_stream_to_no_output_leaves_the_default_alone() {
        let mut backend = backend();
        let (calls, fake, _) = with_switch(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
        backend.set_output_enabled(SPEAKERS, false).unwrap();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        backend.poll();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::SPEAKERS));
        backend.stop();
        calls.borrow_mut().clear();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        assert!(calls.borrow().is_empty(), "{:?}", calls.borrow());
    }

    // covers: S469
    #[test]
    fn the_only_output_unplugged_mid_stream_puts_the_default_back() {
        let mut backend = backend();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        let (_, fake, _) = with_switch(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
        backend.disconnect_output(SPEAKERS);
        backend.poll();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::SPEAKERS));
    }

    // covers: S469, S331
    #[test]
    fn the_only_output_on_gives_the_default_back_while_it_refuses_and_takes_it_once_it_plays() {
        for refusal in [
            BackendError::DeviceBusy,
            BackendError::DeviceGone,
            BackendError::NotResponding,
        ] {
            for mid_stream in [true, false] {
                let mut backend = backend();
                backend.set_output_enabled(SPEAKERS, false).unwrap();
                let (calls, fake, _) = with_switch(&mut backend);
                if mid_stream {
                    backend.start(&SourceId::WholeSystem).unwrap();
                    assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
                    backend.fail_output(HEADPHONES, Some(refusal.clone()));
                    backend.end_renderer(HEADPHONES);
                    backend.poll();
                    backend.poll();
                } else {
                    backend.fail_output(HEADPHONES, Some(refusal.clone()));
                    backend.start(&SourceId::WholeSystem).unwrap();
                }
                assert_eq!(console(&fake).as_deref(), Some(switch_fakes::SPEAKERS));

                // Its tries leave the default alone.
                calls.borrow_mut().clear();
                for _ in 0..REFUSED_NOTICE_POLLS + 2 * BUSY_RETRY_POLLS {
                    backend.poll();
                }
                assert!(calls.borrow().is_empty(), "{:?}", calls.borrow());
                assert!(backend.policy().settings(HEADPHONES).enabled);
                assert!(playing(&backend).is_empty());

                backend.fail_output(HEADPHONES, None);
                for _ in 0..=STALL_RETRY_POLLS {
                    backend.poll();
                }
                assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
                assert_eq!(playing(&backend), [HEADPHONES]);
                // Silent until the default has moved, so nothing plays twice.
                let started = backend.driver().start_gains().last().cloned();
                assert_eq!(started, Some((HEADPHONES.to_owned(), 0.0)));
                assert!(backend.playing_params(HEADPHONES).unwrap().gain > 0.0);
            }
        }
    }

    // covers: S469
    #[test]
    fn a_cast_speaker_that_reconnects_gives_the_default_back_until_it_plays() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN, id};
        use audiosync_cast::error::EndReason;
        use audiosync_cast::host::{AttemptId, HostEvent};
        use audiosync_cast::session::SessionEvent;

        let mut backend = backend();
        for id in [SPEAKERS, HEADPHONES] {
            backend.set_output_enabled(id, false).unwrap();
        }
        let (_, switch, _) = with_switch(&mut backend);
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        for (event, default) in [
            (SessionEvent::Playing, switch_fakes::CABLE),
            (
                SessionEvent::Recovering(EndReason::Silent),
                switch_fakes::SPEAKERS,
            ),
            (SessionEvent::Playing, switch_fakes::CABLE),
        ] {
            cast.report(HostEvent::Session {
                attempt: AttemptId(1),
                device: id(KITCHEN),
                event,
            });
            backend.poll();
            assert_eq!(console(&switch).as_deref(), Some(default));
        }
    }

    // covers: S469
    #[test]
    fn an_airplay_speaker_that_cant_be_heard_gives_the_default_back_until_it_plays() {
        let mut backend = backend();
        for id in [SPEAKERS, HEADPHONES] {
            backend.set_output_enabled(id, false).unwrap();
        }
        let (_, switch, _) = with_switch(&mut backend);
        let sender = FakeAirPlay::new();
        backend.set_airplay(sender.link(), None);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let id = id_of(&kitchen);
        sender.appear(&kitchen);
        backend.poll();
        backend.set_airplay_enabled(&id, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        sender.state(&kitchen, SpeakerState::Playing);
        // One retry heals without a notice (S222).
        sender.fail(&kitchen, ErrorKind::Unreachable);
        backend.poll();
        assert_eq!(console(&switch).as_deref(), Some(switch_fakes::CABLE));
        for troubled in [true, false] {
            if troubled {
                sender.lose(&kitchen, ErrorKind::Unreachable);
            } else {
                sender.state(&kitchen, SpeakerState::Unannounced);
            }
            backend.poll();
            assert_eq!(console(&switch).as_deref(), Some(switch_fakes::SPEAKERS));
            sender.state(&kitchen, SpeakerState::Connecting);
            backend.poll();
            assert_eq!(console(&switch).as_deref(), Some(switch_fakes::SPEAKERS));
            sender.state(&kitchen, SpeakerState::Playing);
            backend.poll();
            assert_eq!(console(&switch).as_deref(), Some(switch_fakes::SPEAKERS));
            // Its delayed sound arrives (S178).
            backend.hold_ui_loop(Duration::from_millis(1750));
            backend.poll();
            assert_eq!(console(&switch).as_deref(), Some(switch_fakes::CABLE));
        }
        assert_eq!(backend.enabled_airplay(), [id]);

        sender.fail(&kitchen, ErrorKind::PasswordRequired);
        backend.poll();
        backend.poll();
        assert!(backend.enabled_airplay().is_empty());
        assert_eq!(console(&switch).as_deref(), Some(switch_fakes::SPEAKERS));
    }

    // covers: S469, S470
    #[test]
    fn a_fallback_outlasts_a_moment_with_no_output() {
        let mut backend = backend();
        let (calls, fake, _) = with_switch(&mut backend);
        fake.0.borrow_mut().broken = true;
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_output_enabled(SPEAKERS, false).unwrap();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        backend.poll();
        fake.0.borrow_mut().broken = false;
        calls.borrow_mut().clear();
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        backend.poll();
        assert!(calls.borrow().is_empty(), "{:?}", calls.borrow());
    }

    // covers: S471
    #[test]
    fn quitting_puts_a_moved_app_back() {
        let mut backend = backend();
        with_switch(&mut backend);
        let (apps, _) = with_app_outputs(&mut backend, None);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend.poll();
        assert_eq!(player_output(&apps), render_interface(switch_fakes::CABLE));
        backend.shut_down();
        assert_eq!(player_output(&apps), "");
    }

    // covers: S469
    #[test]
    fn quitting_puts_the_default_back() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
        backend.shut_down();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::SPEAKERS));
    }

    // covers: S227, S469, S471
    #[test]
    fn a_quit_switch_puts_the_app_back_and_silences_the_default_before_the_whole_system_is_captured()
     {
        const RELAUNCHED: u32 = PLAYER_PID + 1;
        let mut backend = backend();
        let calls = switch_fakes::Calls::default();
        let fake =
            switch_fakes::Shared(Arc::new(SyncRefCell::new(switch_fakes::Fake::new(&calls))));
        let store =
            switch_fakes::Shared(Arc::new(SyncRefCell::new(switch_fakes::Store::new(&calls))));
        backend.set_default_switch(Box::new(fake), Box::new(store));
        let processes = [
            app_fakes::process(PLAYER_PID, "player.exe"),
            app_fakes::process(RELAUNCHED, "player.exe"),
        ];
        let apps = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Fake::new(
            &calls, &processes,
        ))));
        let app_store = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Store {
            calls: Arc::clone(&calls),
            record: None,
            failing: false,
        })));
        backend.set_app_output(Box::new(apps.clone()), Box::new(app_store));
        backend.log_captures_to(&calls);
        backend.set_when_source_quits(WhenSourceQuits::SwitchToSystem);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert_eq!(player_output(&apps), render_interface(switch_fakes::CABLE));
        calls.borrow_mut().clear();

        // An update relaunches the app as it quits, so its output can be put back at once.
        backend.quit_app(PLAYER_PID);
        backend.add_silent_app(RELAUNCHED, "player.exe");
        assert_eq!(
            backend.poll(),
            [BackendEvent::MasterChanged, BackendEvent::SwitchedToSystem]
        );
        poll_quietly(&mut backend, 1);
        let log = calls.borrow().clone();
        let at = |prefix: &str| {
            log.iter()
                .position(|call| call.starts_with(prefix))
                .unwrap_or_else(|| panic!("no {prefix:?} in {log:?}"))
        };
        let capture = at("capture");
        assert!(at("set player.exe") < capture, "{log:?}");
        assert!(at("set Console") < capture, "{log:?}");
        assert_eq!(player_output(&apps), "");
    }

    // covers: S227, S470
    #[test]
    fn a_quit_switch_without_a_silent_default_never_copies_to_the_default_output() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        fake.0.borrow_mut().broken = true;
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        backend.set_when_source_quits(WhenSourceQuits::SwitchToSystem);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES]);
        let before = backend.driver().renderers_started().len();

        backend.quit_app(PLAYER_PID);
        assert!(backend.poll().contains(&BackendEvent::SwitchedToSystem));
        backend.poll();
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
        let started = &backend.driver().renderers_started()[before..];
        assert!(
            !started.iter().any(|id| id == SPEAKERS),
            "the default output played a copy: {started:?}"
        );
        assert_eq!(playing(&backend), [HEADPHONES]);
    }

    // covers: S469
    #[test]
    fn a_record_left_on_disk_is_restored_before_any_stream() {
        let mut backend = backend();
        let calls = switch_fakes::Calls::default();
        let mut left = switch_fakes::Fake::new(&calls);
        left.console = Some(switch_fakes::CABLE.to_owned());
        left.multimedia = Some(switch_fakes::CABLE.to_owned());
        let fake = switch_fakes::Shared(Arc::new(SyncRefCell::new(left)));
        let mut kept = switch_fakes::Store::new(&calls);
        kept.record = Some(switch_fakes::the_record());
        let store = switch_fakes::Shared(Arc::new(SyncRefCell::new(kept)));
        backend.set_default_switch(Box::new(fake.clone()), Box::new(store.clone()));
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::SPEAKERS));
        assert_eq!(store.0.borrow().record, None);
    }

    // covers: S469
    #[test]
    fn one_app_or_an_input_leaves_the_default_alone() {
        let mut backend = backend();
        let (calls, _, _) = with_switch(&mut backend);
        let source = SourceId::App {
            root_pid: PLAYER_PID,
        };
        backend.start(&source).unwrap();
        backend.poll();
        backend.stop();
        assert!(calls.borrow().is_empty(), "{:?}", calls.borrow());
    }

    // covers: S470
    #[test]
    fn without_the_switch_the_default_output_gets_no_copy_and_stays_on() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        fake.0.borrow_mut().broken = true;
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(playing(&backend), [HEADPHONES]);
        let speakers = backend
            .outputs()
            .into_iter()
            .find(|output| output.id == SPEAKERS)
            .expect("listed");
        assert!(speakers.enabled && speakers.plays_original);
        backend.stop();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S473
    #[test]
    fn on_linux_the_default_sink_gets_no_copy_of_the_whole_system() {
        let mut backend = backend();
        backend.hold_out_default_sink();
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(playing(&backend), [HEADPHONES]);
        let speakers = backend
            .outputs()
            .into_iter()
            .find(|output| output.id == SPEAKERS)
            .expect("listed");
        assert!(speakers.enabled && speakers.plays_original);
        backend.set_default_output(HEADPHONES);
        backend.list_outputs().unwrap();
        backend.poll();
        assert_eq!(playing(&backend), [SPEAKERS]);
        backend.stop();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S469, S470
    #[test]
    fn the_session_query_restores_and_the_stream_runs_on_without_a_copy() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        backend.restore_default_output();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::SPEAKERS));
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
        assert_eq!(playing(&backend), [HEADPHONES]);
    }

    /// `backend` streaming the whole system to both outputs, the default moved
    /// from the speakers to the cable; the system takes `by_itself` once none
    /// is configured, as on Linux.
    fn with_a_default_to_give_back(
        mut backend: MockBackend,
        by_itself: Option<&str>,
    ) -> (MockBackend, SwitchFakes) {
        backend.connect_output(switch_fakes::CABLE, "Cable");
        let fakes = with_switch(&mut backend);
        {
            let mut fake = fakes.1.0.borrow_mut();
            fake.endpoints[0].id = SPEAKERS.to_owned();
            fake.console = Some(SPEAKERS.to_owned());
            fake.multimedia = Some(SPEAKERS.to_owned());
            fake.by_itself = by_itself.map(str::to_owned);
        }
        backend.set_output_volume(SPEAKERS, 40.0);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_default_output(switch_fakes::CABLE);
        backend.poll();
        assert_eq!(console(&fakes.1).as_deref(), Some(switch_fakes::CABLE));
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        (backend, fakes)
    }

    // covers: S469, S524
    #[test]
    fn a_copy_stops_right_before_the_default_is_given_back_to_its_speaker() {
        type Ends = fn(&mut MockBackend, &switch_fakes::Shared<switch_fakes::Fake>);
        let ends: [(&str, Ends); 3] = [
            ("another app uses the cable", |_, fake| {
                fake.0.borrow_mut().endpoints[2].relayed = true;
            }),
            ("the cable is switched on", |backend, _| {
                backend
                    .set_output_enabled(switch_fakes::CABLE, true)
                    .unwrap();
            }),
            ("the cable is gone", |_, fake| {
                fake.0.borrow_mut().endpoints.remove(2);
            }),
        ];
        let systems = [None, Some(SPEAKERS)];
        for (by_itself, (why, end)) in systems.iter().flat_map(|by| ends.map(|end| (*by, end))) {
            let (logged_to, log, dir) = logged_backend("controller-gives-back");
            let (mut backend, (_, fake, _)) = with_a_default_to_give_back(logged_to, by_itself);
            let copied = |backend: &MockBackend| playing(backend).iter().any(|id| id == SPEAKERS);
            // Its device still plays what the copy has left (S186).
            backend.driver().hold_fades(true);
            end(&mut backend, &fake);
            backend.default_checked = None;
            backend.poll();
            assert_eq!(
                console(&fake).as_deref(),
                Some(SPEAKERS),
                "{why}: in the same pass"
            );
            assert!(!copied(&backend), "{why}: the original plays there");
            assert!(backend.driver().quick_stops(true) > 0, "{why}");
            assert_in_order(
                &logged(&log, &dir),
                &[
                    "output \"Speakers\" (speakers) stopped: the source plays there itself",
                    "default output: Console ",
                ],
            );
            backend.driver().hold_fades(false);
            backend.poll();
            assert!(!copied(&backend), "{why}: before the new default is listed");
            backend.stop();
        }
    }

    // covers: S469, S524
    #[test]
    fn a_speaker_the_default_is_refused_gets_its_copy_back_at_its_level() {
        let (mut backend, (calls, fake, _)) = with_a_default_to_give_back(backend(), None);
        let level = backend.playing_params(SPEAKERS).unwrap().gain;
        assert!(level > 0.0 && level < 1.0, "{level}");
        let stopped = backend.driver().renderers_faded();
        fake.0.borrow_mut().ignored = true;
        fake.0.borrow_mut().endpoints[2].relayed = true;
        backend.default_checked = None;
        backend.poll();
        let asked = format!("set Console {SPEAKERS}");
        assert!(calls.borrow().contains(&asked), "{:?}", calls.borrow());
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
        assert_eq!(backend.driver().renderers_faded(), stopped + 1);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(backend.playing_params(SPEAKERS).unwrap().gain, level);
        backend.default_checked = None;
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(backend.driver().renderers_faded(), stopped + 1);
        backend.stop();
    }

    // covers: S469, S524
    #[test]
    fn a_network_speaker_switched_on_as_the_default_is_refused_leaves_every_copy_playing() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        let after = ["AirPlay", "Google Cast"].map(|kind| {
            let (mut backend, (_, fake, _)) = with_a_default_to_give_back(backend(), None);
            let sender = FakeAirPlay::new();
            backend.set_airplay(sender.link(), None);
            let speaker = device(1, "Kitchen", OPEN_TXT);
            sender.appear(&speaker);
            let cast = FakeCast::default();
            cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
            backend.set_cast(cast.link());
            backend.poll();
            let stopped = backend.driver().quick_stops(true);
            fake.0.borrow_mut().ignored = true;
            fake.0.borrow_mut().endpoints[2].relayed = true;
            backend.default_checked = None;
            if kind == "AirPlay" {
                backend.set_airplay_enabled(&id_of(&speaker), true).unwrap();
            } else {
                backend.set_cast_enabled(KITCHEN, true).unwrap();
            }
            assert_eq!(backend.driver().quick_stops(true), stopped + 1, "{kind}");
            let after = playing(&backend);
            backend.stop();
            after
        });
        // In the same step, not at the next poll up to 500 ms later.
        assert_eq!(after, [[HEADPHONES, SPEAKERS], [HEADPHONES, SPEAKERS]]);
    }

    // covers: S469, S524
    #[test]
    fn the_session_query_mutes_no_copy_once_somebody_else_moved_the_default() {
        let (mut backend, (_, fake, _)) = with_a_default_to_give_back(backend(), None);
        fake.0.borrow_mut().console = Some(HEADPHONES.to_owned());
        fake.0.borrow_mut().multimedia = Some(HEADPHONES.to_owned());
        backend.restore_default_output();
        assert_eq!(console(&fake).as_deref(), Some(HEADPHONES));
        assert_eq!(playing(&backend), [SPEAKERS]);
        assert_eq!(backend.driver().quick_stops(true), 0);
        backend.stop();
    }

    // covers: S469, S524
    #[test]
    fn a_copy_is_silent_before_the_session_query_gives_the_default_back() {
        let (backend, log, dir) = logged_backend("controller-session-query");
        let (mut backend, _fakes) = with_a_default_to_give_back(backend, None);
        backend.restore_default_output();
        let messages = logged(&log, &dir);
        assert_in_order(
            &messages,
            &[
                "output \"Speakers\" (speakers) stopped: the source plays there itself",
                "Windows session ends: default output: Console restored to speakers",
            ],
        );
        assert_eq!(playing(&backend), [HEADPHONES]);
        backend.stop();
    }

    // covers: S470
    #[test]
    fn an_output_the_app_plays_on_gets_no_copy() {
        let mut backend = backend();
        with_switch(&mut backend);
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        backend.play_on(PLAYER_PID, HEADPHONES);
        backend.check_routing_now();
        backend.poll();
        assert_eq!(playing(&backend), [SPEAKERS]);
        let headphones = backend
            .outputs()
            .into_iter()
            .find(|output| output.id == HEADPHONES)
            .expect("listed");
        assert!(headphones.enabled && headphones.plays_original);
    }

    // covers: S470
    #[test]
    fn an_output_an_app_of_a_mix_plays_on_gets_no_copy() {
        let mut backend = backend();
        with_switch(&mut backend);
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        backend
            .start(&SourceId::Apps {
                root_pids: vec![PLAYER_PID],
                executables: vec!["player.exe".to_owned()],
            })
            .unwrap();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        backend.play_on(PLAYER_PID, HEADPHONES);
        backend.check_routing_now();
        backend.poll();
        assert_eq!(playing(&backend), [SPEAKERS]);
    }

    // covers: S470
    #[test]
    fn with_no_spare_output_the_default_gets_no_copy() {
        let mut backend = backend();
        let (calls, fake, _) = with_switch(&mut backend);
        fake.0
            .borrow_mut()
            .endpoints
            .retain(|candidate| candidate.kind != OutputKind::Virtual);
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        assert!(calls.borrow().is_empty(), "{:?}", calls.borrow());
        assert_eq!(playing(&backend), [HEADPHONES]);
        let speakers = backend
            .outputs()
            .into_iter()
            .find(|output| output.id == SPEAKERS)
            .expect("listed");
        assert!(speakers.enabled && speakers.plays_original);
    }

    /// With no silent endpoint, streaming the whole system from the speakers,
    /// the default output, to the headphones.
    fn with_the_default_held_out() -> MockBackend {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        fake.0
            .borrow_mut()
            .endpoints
            .retain(|candidate| candidate.kind != OutputKind::Virtual);
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES]);
        backend
    }

    // covers: S470
    #[test]
    fn a_new_default_output_swaps_the_held_out_copy_before_the_next_poll() {
        let mut backend = with_the_default_held_out();
        backend.set_default_output(HEADPHONES);
        backend.follow_outputs();
        assert_eq!(playing(&backend), [SPEAKERS]);
    }

    // covers: S469, S470
    #[test]
    fn a_speaker_made_the_default_loses_its_copy_at_the_first_notice() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.stop_new_defaults_copy();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        fake.0.borrow_mut().console = Some(SPEAKERS.to_owned());
        fake.0.borrow_mut().multimedia = Some(SPEAKERS.to_owned());
        backend.set_default_output(SPEAKERS);
        assert_eq!(backend.driver().quick_stops(false), 0);
        backend.stop_new_defaults_copy();
        assert_eq!(playing(&backend), [HEADPHONES]);
        // Its player opens tens of ms later, so the copy fades out behind what
        // the device still holds.
        assert_eq!(backend.driver().quick_stops(false), 1);
        assert_eq!(backend.driver().quick_stops(true), 0);
        // Nor does it start again before the outputs are listed.
        backend.open_session(PLAYER_PID, SPEAKERS);
        backend.follow_new_sessions();
        assert_eq!(playing(&backend), [HEADPHONES]);
        backend.follow_outputs();
        assert_eq!(playing(&backend), [HEADPHONES]);
    }

    // covers: S470, S524
    #[test]
    fn a_pass_that_lists_a_new_default_stops_its_copy_before_the_rest_of_the_pass() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        windows_picks(&mut backend, &fake, SPEAKERS);
        // The move's own notice still waits behind this pass.
        backend.refresh_if_needed(false);
        assert_eq!(playing(&backend), [HEADPHONES]);
        assert_eq!(backend.driver().quick_stops(false), 1);
    }

    /// The user makes `id` the default in Windows' own settings.
    fn windows_picks(
        backend: &mut MockBackend,
        fake: &switch_fakes::Shared<switch_fakes::Fake>,
        id: &str,
    ) {
        {
            let mut fake = fake.0.borrow_mut();
            fake.console = Some(id.to_owned());
            fake.multimedia = Some(id.to_owned());
        }
        backend.set_default_output(id);
    }

    // covers: S469, S470
    #[test]
    fn a_poll_before_the_check_starts_no_copy_on_a_speaker_made_the_default() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        // The regular check of the default isn't due for another 3 s.
        backend.default_checked = Some(Instant::now());
        windows_picks(&mut backend, &fake, SPEAKERS);
        backend.stop_new_defaults_copy();
        assert_eq!(playing(&backend), [HEADPHONES]);
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES]);
        backend.follow_outputs();
        assert_eq!(playing(&backend), [HEADPHONES]);
    }

    /// Streaming the whole system to `on` while a silent cable was Windows'
    /// default before the stream, so the switch had nothing to move.
    fn with_a_cable_as_the_default(
        on: &[&str],
    ) -> (MockBackend, switch_fakes::Shared<switch_fakes::Fake>) {
        let mut backend = backend();
        let (calls, fake, _) = with_switch(&mut backend);
        for id in [SPEAKERS, HEADPHONES] {
            backend.set_output_enabled(id, on.contains(&id)).unwrap();
        }
        windows_picks(&mut backend, &fake, switch_fakes::CABLE);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        assert!(calls.borrow().is_empty(), "{:?}", calls.borrow());
        assert_eq!(playing(&backend), on);
        (backend, fake)
    }

    // covers: S469, S470
    #[test]
    fn a_speaker_picked_over_a_cable_that_was_the_default_plays_it_once() {
        let (mut backend, fake) = with_a_cable_as_the_default(&[HEADPHONES, SPEAKERS]);
        windows_picks(&mut backend, &fake, SPEAKERS);
        backend.stop_new_defaults_copy();
        assert_eq!(playing(&backend), [HEADPHONES]);
        backend.follow_outputs();
        assert_eq!(playing(&backend), [HEADPHONES], "as the outputs are listed");
        backend.open_session(PLAYER_PID, SPEAKERS);
        backend.follow_new_sessions();
        assert_eq!(playing(&backend), [HEADPHONES], "as the app plays there");
        backend.default_checked = None;
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES], "at a later poll");
    }

    // covers: S469, S470
    #[test]
    fn a_speaker_switched_on_after_it_was_picked_over_a_cable_gets_no_copy() {
        let (mut backend, fake) = with_a_cable_as_the_default(&[HEADPHONES]);
        windows_picks(&mut backend, &fake, SPEAKERS);
        backend.stop_new_defaults_copy();
        backend.follow_outputs();
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES]);
    }

    // covers: S469, S470
    #[test]
    fn a_speaker_made_the_default_plays_a_copy_again_in_the_next_stream() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        windows_picks(&mut backend, &fake, SPEAKERS);
        backend.stop_new_defaults_copy();
        backend.follow_outputs();
        assert_eq!(playing(&backend), [HEADPHONES]);
        backend.stop();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S469, S470
    #[test]
    fn a_speaker_made_the_default_mid_stream_loses_its_copy_before_the_next_poll() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        fake.0.borrow_mut().console = Some(switch_fakes::SPEAKERS.to_owned());
        fake.0.borrow_mut().multimedia = Some(switch_fakes::SPEAKERS.to_owned());
        backend.set_default_output(SPEAKERS);
        backend.follow_outputs();
        assert_eq!(playing(&backend), [HEADPHONES]);
    }

    // Today's behavior, documented in PLATFORM_DIFFERENCES.md, "Plugging in
    // headphones while the whole system streams".
    // covers: S469, S470
    #[test]
    fn headphones_windows_makes_the_default_play_the_original_and_leave_it_on_the_speakers() {
        let plays_original = |backend: &MockBackend, id: &str| {
            backend
                .outputs()
                .into_iter()
                .any(|output| output.id == id && output.plays_original)
        };
        let windows_picks = |fake: &switch_fakes::Shared<switch_fakes::Fake>, id: &str| {
            let mut fake = fake.0.borrow_mut();
            fake.console = Some(id.to_owned());
            fake.multimedia = Some(id.to_owned());
        };
        let mut backend = MockBackend::empty();
        backend.connect_output(SPEAKERS, "Speakers");
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        let (_, fake, _) = with_switch(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        // The original plays on the cable, the speakers play the copy.
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
        assert_eq!(playing(&backend), [SPEAKERS]);

        // Headphones plugged in, and Windows makes them its default itself.
        backend.connect_output(HEADPHONES, "Headphones");
        backend.set_default_output(HEADPHONES);
        windows_picks(&fake, HEADPHONES);
        backend.follow_outputs();
        assert_eq!(console(&fake).as_deref(), Some(HEADPHONES));
        assert_eq!(playing(&backend), [SPEAKERS]);
        assert!(plays_original(&backend, HEADPHONES));

        // Unplugged: Windows goes back to the speakers, which then play the
        // original and get no copy until the next start.
        backend.disconnect_output(HEADPHONES);
        backend.set_default_output(SPEAKERS);
        windows_picks(&fake, switch_fakes::SPEAKERS);
        backend.follow_outputs();
        assert!(playing(&backend).is_empty());
        assert!(plays_original(&backend, SPEAKERS));
    }

    // covers: S469, S477
    #[test]
    fn the_switchs_own_change_runs_no_check_though_its_endpoint_is_not_listed() {
        let mut backend = backend();
        let (_, fake, _) = with_switch(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(console(&fake).as_deref(), Some(switch_fakes::CABLE));
        assert!(backend.present.iter().all(|e| e.id != switch_fakes::CABLE));
        let checked = backend.default_checked;
        backend.follow_outputs();
        assert_eq!(backend.default_checked, checked);
    }

    // covers: S470, S480
    #[cfg(windows)]
    #[test]
    fn a_copy_that_waits_for_the_capture_to_leave_its_output_asks_to_be_called_again() {
        let mut backend = with_the_default_held_out();
        backend.driver().hold_capture_move(true);
        backend.set_default_output(HEADPHONES);
        assert!(backend.follow_outputs());
        assert!(backend.follow_outputs(), "the capture is still there");
        assert!(playing(&backend).is_empty());
        backend.driver().hold_capture_move(false);
        assert!(!backend.follow_outputs());
        assert_eq!(playing(&backend), [SPEAKERS]);
    }

    /// Music and a call left out play on the speakers, the default output,
    /// and AudioSync's copy plays on the headphones.
    #[cfg(windows)]
    fn in_a_call_on_the_default() -> MockBackend {
        let mut backend = with_the_default_held_out();
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.add_app(CALL_PID, "call.exe");
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend.play_on(CALL_PID, SPEAKERS);
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        backend
    }

    /// Process loopback alone, which carries the call, was never heard since
    /// the capture had `before` routes.
    #[cfg(windows)]
    #[track_caller]
    fn call_was_never_captured(backend: &MockBackend, before: usize) {
        let routes = backend.driver().capture_routes();
        assert!(!routes[before..].contains(&None), "{routes:?}");
    }

    // covers: S485
    #[test]
    fn a_stream_that_starts_during_a_call_leaves_it_out_before_the_first_poll() {
        let mut backend = backend();
        backend.add_app(CALL_PID, "call");
        backend.play_on(CALL_PID, SPEAKERS);
        backend.listen(CALL_PID, true);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
    }

    // covers: S329, S480, S485
    #[cfg(windows)]
    #[test]
    fn a_capture_lost_during_a_call_opens_again_without_the_call() {
        let mut backend = in_a_call_on_the_default();
        backend.fail_capture(BackendError::DeviceGone);
        poll_quietly(&mut backend, RESTART_DELAY_POLLS + 1);
        assert_eq!(backend.driver().captures_started().len(), 2);
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
    }

    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn a_call_stays_out_while_windows_lists_no_default_output() {
        let mut backend = in_a_call_on_the_default();
        let before = backend.driver().capture_routes().len();
        backend.disconnect_output(SPEAKERS);
        backend.follow_outputs();
        call_was_never_captured(&backend, before);
        backend.set_default_output(TV);
        backend.move_session(PLAYER_PID, SPEAKERS, TV);
        backend.move_session(CALL_PID, SPEAKERS, TV);
        backend.follow_outputs();
        call_was_never_captured(&backend, before);
        assert_eq!(
            backend.driver().capture_routes().last(),
            Some(&Some(TV.to_owned()))
        );
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
    }

    // covers: S470, S480, S485
    #[cfg(windows)]
    #[test]
    fn a_call_stays_out_as_the_default_and_a_copy_trade_outputs() {
        let mut backend = in_a_call_on_the_default();
        let before = backend.driver().capture_routes().len();
        backend.set_default_output(HEADPHONES);
        backend.move_session(PLAYER_PID, SPEAKERS, HEADPHONES);
        backend.move_session(CALL_PID, SPEAKERS, HEADPHONES);
        backend.follow_outputs();
        backend.poll();
        assert_eq!(playing(&backend), [SPEAKERS]);
        call_was_never_captured(&backend, before);
        assert_eq!(
            backend.driver().capture_routes().last(),
            Some(&Some(HEADPHONES.to_owned()))
        );
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
    }

    /// The user makes `id` the default during that call. The music follows
    /// first, and the call still plays on the speakers.
    #[cfg(windows)]
    fn the_music_follows_to(backend: &mut MockBackend, id: &str) {
        let (endpoints, _) = backend.default_output.as_mut().unwrap();
        for role in [Role::Console, Role::Multimedia] {
            endpoints.set_default(id, role).unwrap();
        }
        backend.set_default_output(id);
        backend.stop_new_defaults_copy();
        assert!(!playing(backend).iter().any(|on| on == id));
        backend.pause_on(PLAYER_PID, SPEAKERS);
        backend.open_session(PLAYER_PID, id);
        backend.follow_new_sessions();
    }

    // covers: S470, S480, S485
    #[cfg(windows)]
    #[test]
    fn a_call_that_follows_the_music_to_a_speaker_made_the_default_stays_out() {
        let mut backend = in_a_call_on_the_default();
        let before = backend.driver().capture_routes().len();
        the_music_follows_to(&mut backend, HEADPHONES);
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        backend.move_session(CALL_PID, SPEAKERS, HEADPHONES);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        call_was_never_captured(&backend, before);
    }

    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn a_call_that_follows_the_music_to_an_output_without_a_copy_stays_out() {
        let mut backend = in_a_call_on_the_default();
        let before = backend.driver().capture_routes().len();
        the_music_follows_to(&mut backend, TV);
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        // However long it takes.
        backend.calls_clock -= Duration::from_millis(250);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        backend.move_session(CALL_PID, SPEAKERS, TV);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        call_was_never_captured(&backend, before);
    }

    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn a_call_that_reaches_an_output_the_default_already_left_stays_out() {
        let mut backend = in_a_call_on_the_default();
        backend.connect_output(switch_fakes::HEADSET, "Headset");
        let mut music = SPEAKERS;
        for id in [switch_fakes::HEADSET, TV] {
            backend.set_default_output(id);
            backend.move_session(PLAYER_PID, music, id);
            backend.check_routing_now();
            music = id;
        }
        backend.move_session(CALL_PID, SPEAKERS, switch_fakes::HEADSET);
        backend.check_routing_now();
        backend.calls_clock -= Duration::from_millis(250);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
    }

    /// As a browser's video that follows the default before the browser's call.
    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn a_call_stays_out_after_another_sound_of_its_app_came_and_went_on_the_new_default() {
        let mut backend = in_a_call_on_the_default();
        backend.set_default_output(TV);
        backend.move_session(PLAYER_PID, SPEAKERS, TV);
        backend.play_on(CALL_PID, TV);
        backend.check_routing_now();
        backend.pause_on(CALL_PID, TV);
        backend.check_routing_now();
        backend.calls_clock -= Duration::from_millis(250);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
    }

    /// The default moved first, so for a look it was an app on another output.
    // covers: S480
    #[cfg(windows)]
    #[test]
    fn music_on_no_endpoint_on_its_way_to_the_new_default_keeps_its_stream_in_a_call() {
        let mut backend = in_a_call_on_the_default();
        backend.set_default_output(TV);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), Some(Vec::new()));
        backend.pause_on(PLAYER_PID, SPEAKERS);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
    }

    /// The pin holds it on the speakers, so the cable's loopback has no call.
    // covers: S480, S486
    #[cfg(windows)]
    #[test]
    fn a_call_counts_on_no_silent_endpoint_the_default_moves_to_during_it() {
        let mut backend = backend();
        let (switch, _apps) = with_a_call_app_and_no_stream(&mut backend);
        backend.connect_output(switch_fakes::SPEAKERS, "Original");
        backend.set_default_output(switch_fakes::SPEAKERS);
        let cable = switch.0.borrow_mut().endpoints.remove(2);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.play_on(PLAYER_PID, switch_fakes::SPEAKERS);
        backend.play_on(CALL_PID, switch_fakes::SPEAKERS);
        backend.listen(CALL_PID, true);
        backend.poll();
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        switch.0.borrow_mut().endpoints.push(cable);
        for _ in 0..2 {
            backend.default_checked = None;
            backend.poll();
            backend.default_switch.settled();
        }
        assert!(backend.default_switch.switched());
        backend.set_default_output(switch_fakes::CABLE);
        backend.move_session(PLAYER_PID, switch_fakes::SPEAKERS, switch_fakes::CABLE);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), None);
        backend.stop();
    }

    /// Its old stream sounds on for a moment as the one on the other output
    /// starts, and the endpoint's loopback brings what was mixed before.
    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn the_endpoint_a_call_left_is_heard_again_only_after_a_moment() {
        let mut backend = in_a_call_on_the_default();
        backend.set_default_output(TV);
        backend.move_session(PLAYER_PID, SPEAKERS, TV);
        backend.move_session(CALL_PID, SPEAKERS, TV);
        backend.check_routing_now();
        backend.move_session(CALL_PID, TV, HEADPHONES);
        for _ in 0..2 {
            backend.check_routing_now();
            assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        }
        backend.calls_clock -= Duration::from_millis(250);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), None);
        // It never played on the output captured from now on.
        backend.set_default_output(SPEAKERS);
        backend.move_session(PLAYER_PID, TV, SPEAKERS);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), None);
    }

    /// One whose stream is on its way to a new default output and one that
    /// stopped look the same at first.
    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn an_app_that_plays_nowhere_in_a_call_keeps_its_own_stream_for_a_moment() {
        let mut backend = in_a_call_on_the_default();
        backend.pause_on(PLAYER_PID, SPEAKERS);
        for _ in 0..2 {
            backend.check_routing_now();
            assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        }
        backend.calls_clock -= Duration::from_millis(250);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), Some(Vec::new()));
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        // Never one that calls itself.
        backend.pause_on(PLAYER_PID, SPEAKERS);
        backend.listen(PLAYER_PID, true);
        backend.poll();
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), Some(Vec::new()));
    }

    // covers: S480, S486
    #[cfg(windows)]
    #[test]
    fn the_silent_endpoint_is_heard_again_only_a_moment_after_a_call_was_sent_away() {
        let mut backend = backend();
        let _fakes = with_a_routed_call_app(&mut backend);
        backend.play_on(PLAYER_PID, switch_fakes::CABLE);
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        backend.sync_call_listeners();
        // It is gone before the first look at where apps play.
        backend.move_session(CALL_PID, switch_fakes::CABLE, switch_fakes::SPEAKERS);
        for _ in 0..2 {
            backend.check_routing_now();
            assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        }
        backend.calls_clock -= Duration::from_millis(250);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), None);
        backend.stop();
    }

    /// The streams of both outputs are open and silent yet, as a relay's are.
    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn a_call_on_its_way_between_two_outputs_is_no_relay() {
        let mut backend = in_a_call_on_the_default();
        let processes = backend.driver_mut().processes().unwrap();
        let mut endpoints = backend.driver_mut().endpoint_audio().unwrap();
        for endpoint in &mut endpoints {
            endpoint.active_pids.retain(|&pid| pid != CALL_PID);
            if [SPEAKERS, TV].contains(&endpoint.id.as_str()) {
                endpoint.active_pids.push(CALL_PID);
                endpoint.silent_pids = vec![CALL_PID];
            }
        }
        let counted = backend.with_awaited_calls(&endpoints, &processes);
        let own = backend.driver().own_pid();
        let route = system_route(&counted, own, &processes, &[], None, &[CALL_PID]);
        assert_eq!(route.unwrap().players, Some(vec![PLAYER_PID]));
    }

    /// Music plays on the speakers, the default output, beside an app that
    /// can call and does nothing yet.
    #[cfg(windows)]
    fn beside_a_silent_call_app() -> MockBackend {
        let mut backend = with_the_default_held_out();
        backend.add_app(CALL_PID, "call.exe");
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend.poll();
        assert_eq!(backend.driver().capture_players(), None);
        backend
    }

    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn a_call_app_that_takes_its_microphone_first_is_out_before_its_first_sound() {
        let mut backend = beside_a_silent_call_app();
        let before = backend.driver().capture_routes().len();
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        backend.open_session(CALL_PID, SPEAKERS);
        backend.follow_new_sessions();
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        call_was_never_captured(&backend, before);
        // On another output the music needs no streams of its own.
        backend.move_session(CALL_PID, SPEAKERS, HEADPHONES);
        backend.check_routing_now();
        backend.calls_clock -= Duration::from_millis(250);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), None);
    }

    /// A dictation or a recorder: the music is on the endpoint's loopback
    /// again after a minute, and stays there from then on.
    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn an_app_that_only_listens_takes_the_music_off_its_route_once() {
        let mut backend = beside_a_silent_call_app();
        let on_their_own = |backend: &mut MockBackend| {
            backend.check_routing_now();
            backend.driver().capture_players().is_some()
        };
        backend.listen(CALL_PID, true);
        backend.poll();
        assert!(on_their_own(&mut backend));
        backend.calls_clock -= Duration::from_secs_f64(LISTENS_ONLY_AFTER);
        assert!(!on_their_own(&mut backend));
        backend.listen(CALL_PID, false);
        backend.poll();
        backend.calls_clock -= Duration::from_secs_f64(HOLD);
        backend.poll();
        assert!(backend.driver().capture_left_out().is_empty());
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        assert!(!on_their_own(&mut backend), "known to only listen");
        // Once it played, it may do so again right after its microphone.
        backend.open_session(CALL_PID, SPEAKERS);
        backend.follow_new_sessions();
        assert!(on_their_own(&mut backend));
        backend.pause_on(CALL_PID, SPEAKERS);
        backend.poll();
        assert!(on_their_own(&mut backend));
    }

    /// The call can sound before a stream opened for it would be open.
    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn the_music_has_its_own_stream_open_before_an_app_that_called_calls_again() {
        let mut backend = beside_a_silent_call_app();
        backend.play_on(CALL_PID, SPEAKERS);
        backend.check_routing_now();
        assert!(backend.driver().capture_ready().is_empty(), "never called");
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        backend.listen(CALL_PID, false);
        backend.poll();
        backend.calls_clock -= Duration::from_secs_f64(HOLD);
        backend.poll();
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), None);
        assert_eq!(backend.driver().capture_ready(), [PLAYER_PID]);
        backend.pause_on(CALL_PID, SPEAKERS);
        backend.check_routing_now();
        assert!(backend.driver().capture_ready().is_empty(), "plays nothing");
    }

    /// Its microphone is open for over a minute before the call sounds.
    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn the_music_has_its_own_stream_open_while_an_app_only_listens() {
        let mut backend = beside_a_silent_call_app();
        backend.listen(CALL_PID, true);
        backend.poll();
        assert!(backend.driver().capture_ready().is_empty(), "heard on it");
        backend.calls_clock -= Duration::from_secs_f64(LISTENS_ONLY_AFTER);
        backend.poll();
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        assert_eq!(backend.driver().capture_players(), None);
        assert_eq!(backend.driver().capture_ready(), [PLAYER_PID]);
    }

    /// A browser with a dictation page: what it plays afterwards is no call.
    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn an_app_that_plays_only_after_it_listened_is_not_awaited_as_it_listens_again() {
        let mut backend = beside_a_silent_call_app();
        backend.listen(CALL_PID, true);
        backend.poll();
        backend.calls_clock -= Duration::from_secs_f64(LISTENS_ONLY_AFTER);
        backend.listen(CALL_PID, false);
        backend.poll();
        backend.calls_clock -= Duration::from_secs_f64(HOLD);
        backend.poll();
        assert!(backend.driver().capture_left_out().is_empty());
        backend.open_session(CALL_PID, SPEAKERS);
        backend.follow_new_sessions();
        backend.check_routing_now();
        backend.pause_on(CALL_PID, SPEAKERS);
        backend.listen(CALL_PID, true);
        backend.poll();
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        assert_eq!(backend.driver().capture_players(), None);
    }

    /// The capture hears the old default output until the new one's loopback
    /// is open, and a copy there meanwhile would come back as an echo.
    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn a_copy_waits_in_a_call_until_the_capture_has_left_the_old_default_output() {
        let mut backend = in_a_call_on_the_default();
        backend.driver().hold_capture_move(true);
        backend.set_default_output(TV);
        backend.move_session(PLAYER_PID, SPEAKERS, TV);
        backend.move_session(CALL_PID, SPEAKERS, TV);
        assert!(backend.follow_outputs(), "the capture is still there");
        assert_eq!(playing(&backend), [HEADPHONES]);
        backend.driver().hold_capture_move(false);
        assert!(!backend.follow_outputs());
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // The adapter redraws only on a poll with events, so each flip of a
    // row's held-out state must come with one.
    // covers: S470
    #[test]
    fn a_held_out_output_that_changes_raises_an_event() {
        fn headphones_held(backend: &MockBackend) -> bool {
            backend
                .outputs()
                .into_iter()
                .any(|output| output.id == HEADPHONES && output.plays_original)
        }
        let mut backend = backend();
        with_switch(&mut backend);
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.poll();
        backend.play_on(PLAYER_PID, HEADPHONES);
        backend.check_routing_now();
        let held = backend.poll();
        assert!(headphones_held(&backend));
        assert!(!held.is_empty(), "held out without an event");
        backend.pause_on(PLAYER_PID, HEADPHONES);
        backend.play_on(PLAYER_PID, SPEAKERS);
        for _ in 0..=routing::HOLD_CHECKS + 1 {
            backend.check_routing_now();
            let events = backend.poll();
            if !headphones_held(&backend) {
                assert!(!events.is_empty(), "cleared without an event");
                return;
            }
        }
        panic!("the headphones stayed held out");
    }

    // covers: S470
    #[test]
    fn an_output_the_app_already_plays_on_gets_no_copy_at_the_start() {
        let mut backend = backend();
        with_switch(&mut backend);
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        backend.play_on(PLAYER_PID, HEADPHONES);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert_eq!(playing(&backend), [SPEAKERS]);
        backend.poll();
        backend.check_routing_now();
        backend.poll();
        assert_eq!(playing(&backend), [SPEAKERS], "an app that stays is held");
    }

    /// The per-app output seam's fakes, shared with the test.
    type AppFakes = (
        app_fakes::Shared<app_fakes::Fake>,
        app_fakes::Shared<app_fakes::Store>,
    );

    fn with_app_outputs(backend: &mut MockBackend, record: Option<AppRecord>) -> AppFakes {
        let calls = app_fakes::Calls::default();
        let player = [app_fakes::process(PLAYER_PID, "player.exe")];
        let fake = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Fake::new(
            &calls, &player,
        ))));
        let store = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Store {
            calls,
            record,
            failing: false,
        })));
        backend.set_app_output(Box::new(fake.clone()), Box::new(store.clone()));
        (fake, store)
    }

    fn player_output(fake: &app_fakes::Shared<app_fakes::Fake>) -> String {
        fake.0.borrow().output("player.exe", Role::Console)
    }

    const CALL_PID: u32 = 2100;

    /// A whole-system stream with the default switched to the listed cable
    /// and the per-app seam set, knowing the player and a call app.
    fn with_a_call_app(backend: &mut MockBackend) -> AppFakes {
        let (_, fakes) = with_a_call_app_and_no_stream(backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        fakes
    }

    fn with_a_call_app_and_no_stream(
        backend: &mut MockBackend,
    ) -> (switch_fakes::Shared<switch_fakes::Fake>, AppFakes) {
        backend.connect_output(switch_fakes::CABLE, "Cable");
        backend.add_app(CALL_PID, "call.exe");
        let (_, switch, _) = with_switch(backend);
        let calls = app_fakes::Calls::default();
        let known = [
            app_fakes::process(PLAYER_PID, "player.exe"),
            app_fakes::process(CALL_PID, "call.exe"),
        ];
        let fake = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Fake::new(
            &calls, &known,
        ))));
        let store = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Store {
            calls,
            record: None,
            failing: false,
        })));
        backend.set_app_output(Box::new(fake.clone()), Box::new(store.clone()));
        (switch, (fake, store))
    }

    fn call_output(fake: &app_fakes::Shared<app_fakes::Fake>) -> String {
        fake.0.borrow().output("call.exe", Role::Console)
    }

    // covers: S486
    #[test]
    fn a_call_app_plays_on_the_original_default_and_rejoins_after_the_hold() {
        let mut backend = backend();
        let (apps, store) = with_a_call_app(&mut backend);
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        backend.poll();
        let original = render_interface(switch_fakes::SPEAKERS);
        assert_eq!(call_output(&apps), original);
        assert_eq!(player_output(&apps), "");
        assert!(store.0.borrow().record.is_some());
        backend.listen(CALL_PID, false);
        backend.poll();
        assert_eq!(call_output(&apps), original);
        backend.calls_clock -= Duration::from_secs_f64(HOLD);
        backend.poll();
        assert_eq!(call_output(&apps), "");
        assert_eq!(store.0.borrow().record, None);
        backend.stop();
    }

    // covers: S486
    #[test]
    fn a_call_app_is_put_back_when_streaming_stops() {
        let mut backend = backend();
        let (apps, store) = with_a_call_app(&mut backend);
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_ne!(call_output(&apps), "");
        backend.stop();
        assert_eq!(call_output(&apps), "");
        assert_eq!(store.0.borrow().record, None);
    }

    // covers: S486
    #[test]
    fn a_call_pin_left_by_an_earlier_run_is_put_back_at_launch() {
        let mut backend = backend();
        backend.add_app(CALL_PID, "call.exe");
        let calls = app_fakes::Calls::default();
        let fake = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Fake::new(
            &calls,
            &[app_fakes::process(CALL_PID, "call.exe")],
        ))));
        let original = render_interface(switch_fakes::SPEAKERS);
        for role in [Role::Console, Role::Multimedia] {
            fake.0.borrow_mut().put("call.exe", role, &original);
        }
        let record = AppRecord {
            original,
            calls: vec![Previous {
                recorded: 0,
                exe: "call.exe".into(),
                path: String::new(),
                console: String::new(),
                multimedia: String::new(),
                target: String::new(),
            }],
            ..AppRecord::default()
        };
        let store = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Store {
            calls,
            record: Some(record),
            failing: false,
        })));
        backend.set_app_output(Box::new(fake.clone()), Box::new(store.clone()));
        assert_eq!(call_output(&fake), "");
        assert_eq!(store.0.borrow().record, None);
    }

    // covers: S486
    #[test]
    fn a_call_app_that_quit_before_it_rejoined_is_put_back_when_it_runs_again() {
        let mut backend = backend();
        let (apps, store) = with_a_call_app(&mut backend);
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_ne!(call_output(&apps), "");
        backend.listen(CALL_PID, false);
        backend.pause_on(CALL_PID, switch_fakes::CABLE);
        backend.quit_app(CALL_PID);
        backend.calls_clock -= Duration::from_secs_f64(HOLD);
        backend.poll();
        assert_ne!(call_output(&apps), "");
        backend.add_app(CALL_PID, "call.exe");
        backend.play_on(CALL_PID, SPEAKERS);
        backend.poll();
        assert_eq!(call_output(&apps), "");
        assert_eq!(store.0.borrow().record, None);
        backend.stop();
    }

    // covers: S486
    #[test]
    fn a_leftover_call_pin_waits_for_a_sound_session_without_rewriting_the_record() {
        let mut backend = backend();
        let (apps, store) = with_a_call_app(&mut backend);
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        backend.poll();
        backend.listen(CALL_PID, false);
        backend.pause_on(CALL_PID, switch_fakes::CABLE);
        backend.quit_app(CALL_PID);
        backend.calls_clock -= Duration::from_secs_f64(HOLD);
        backend.poll();
        backend.add_app(CALL_PID, "call.exe");
        apps.0.borrow_mut().sessionless.push(CALL_PID);
        store.0.borrow().calls.borrow_mut().clear();
        for _ in 0..5 {
            backend.poll();
        }
        assert_eq!(*store.0.borrow().calls.borrow(), Vec::<String>::new());
        assert_ne!(store.0.borrow().record, None);
        backend.stop();
    }

    // covers: S486
    #[test]
    fn a_call_app_still_on_the_silent_endpoint_stays_in_the_stream() {
        let mut backend = backend();
        let (apps, _) = with_a_call_app(&mut backend);
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        backend.poll();
        assert!(backend.calls_stayed.is_empty());
        backend.calls_clock -= Duration::from_secs_f64(STAYED_AFTER);
        backend.poll();
        assert_eq!(backend.calls_stayed, vec!["call.exe".to_owned()]);
        assert_ne!(call_output(&apps), "");
        backend.stop();
        assert_eq!(call_output(&apps), "");
    }

    /// `default`, an endpoint of the cable, is Windows' default output from
    /// before the stream, as its installer can leave it, with the endpoints as
    /// `set` changes them; then a call starts to play there.
    fn in_a_call_on_a_cable_that_was_the_default(
        backend: &mut MockBackend,
        default: &str,
        set: impl FnOnce(&mut Vec<Candidate>),
    ) -> (switch_fakes::Shared<switch_fakes::Fake>, AppFakes) {
        let (mut switch, apps) = with_a_call_app_and_no_stream(backend);
        {
            let mut fake = switch.0.borrow_mut();
            fake.endpoints[2].vb_cable = true;
            set(&mut fake.endpoints);
        }
        for role in [Role::Console, Role::Multimedia] {
            switch.set_default(default, role).unwrap();
        }
        backend.set_default_output(default);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let now = console(&switch).unwrap();
        backend.play_on(CALL_PID, &now);
        backend.listen(CALL_PID, true);
        backend.poll();
        (switch, apps)
    }

    /// The outputs that are on in AudioSync, the computer's own speaker and
    /// one more, and the cable where calls play too.
    fn on_in_audiosync(endpoints: &mut [Candidate]) {
        endpoints[0].id = SPEAKERS.to_owned();
        endpoints[1].id = HEADPHONES.to_owned();
        endpoints[2].communications = true;
    }

    // covers: S523
    #[test]
    fn a_call_on_a_cable_that_was_the_default_plays_on_the_output_the_user_has_for_calls() {
        let mut backend = backend();
        let (_, (apps, store)) =
            in_a_call_on_a_cable_that_was_the_default(&mut backend, switch_fakes::CABLE, |all| {
                on_in_audiosync(all);
                all[2].communications = false;
                all[1].id = switch_fakes::HEADSET.to_owned();
                all[1].communications = true;
            });
        assert!(!backend.default_switch.switched());
        assert_eq!(call_output(&apps), render_interface(switch_fakes::HEADSET));
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        // Put back as any call's pin is.
        backend.listen(CALL_PID, false);
        backend.calls_clock -= Duration::from_secs_f64(HOLD);
        backend.poll();
        assert_eq!(call_output(&apps), "");
        assert_eq!(store.0.borrow().record, None);
        // So is the cable itself, which the user set for the app by hand.
        let cable = render_interface(switch_fakes::CABLE);
        for role in [Role::Console, Role::Multimedia] {
            apps.0.borrow_mut().put("call.exe", role, &cable);
        }
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(call_output(&apps), render_interface(switch_fakes::HEADSET));
        backend.listen(CALL_PID, false);
        backend.calls_clock -= Duration::from_secs_f64(HOLD);
        backend.poll();
        assert_eq!(call_output(&apps), cable);
        backend.stop();
    }

    // covers: S523
    #[test]
    fn a_call_on_a_cable_that_was_the_default_plays_on_an_output_that_is_on() {
        for (speaker, heard) in [(SPEAKERS, SPEAKERS), ("off", HEADPHONES)] {
            let mut backend = backend();
            let (_, (apps, _)) = in_a_call_on_a_cable_that_was_the_default(
                &mut backend,
                switch_fakes::CABLE,
                |all| {
                    on_in_audiosync(all);
                    all[0].id = speaker.to_owned();
                },
            );
            assert_eq!(call_output(&apps), render_interface(heard));
            assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
            backend.stop();
            assert_eq!(call_output(&apps), "", "the pin stays after the stream");
        }
    }

    /// A second endpoint of the cable is free, so the default moves there.
    // covers: S523
    #[test]
    fn a_call_isnt_sent_to_a_cable_that_was_the_default_when_the_switch_moved_it() {
        const WIDE: &str = "{0.0.0.00000000}.wide";
        let mut backend = backend();
        backend.connect_output(WIDE, "Wide");
        let (_, (apps, _)) = in_a_call_on_a_cable_that_was_the_default(&mut backend, WIDE, |all| {
            on_in_audiosync(all);
            all[2].communications = false;
            let mut wide = all[2].clone();
            wide.id = WIDE.to_owned();
            wide.form_factor = Some(form_factor::LINE_LEVEL);
            all.push(wide);
        });
        assert!(backend.default_switch.switched());
        assert_eq!(call_output(&apps), render_interface(SPEAKERS));
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        backend.stop();
    }

    // covers: S523
    #[test]
    fn a_call_on_a_cable_with_no_output_to_go_to_stays_there_and_is_said_once() {
        let (mut backend, log, dir) = logged_backend("controller-call-on-a-cable");
        let (_, (apps, _)) =
            in_a_call_on_a_cable_that_was_the_default(&mut backend, switch_fakes::CABLE, |all| {
                all[2].communications = true;
            });
        for _ in 0..3 {
            backend.poll();
        }
        assert_eq!(call_output(&apps), "");
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        let mut told = logged(&log, &dir);
        told.retain(|line| line.contains("nobody hears it"));
        assert_eq!(told.len(), 1, "{told:?}");
        backend.stop();
    }

    /// An equalizer that records the cable plays the call on. A call app
    /// whose own microphone is the cable passes nothing on.
    // covers: S523
    #[test]
    fn a_call_on_a_cable_another_app_records_stays_there() {
        for (recorder, moved) in [(Some(9_000), false), (None, false), (Some(CALL_PID), true)] {
            let mut backend = backend();
            let (_, (apps, _)) = in_a_call_on_a_cable_that_was_the_default(
                &mut backend,
                switch_fakes::CABLE,
                |all| {
                    on_in_audiosync(all);
                    all[2].recorders = vec![recorder];
                },
            );
            assert_eq!(!call_output(&apps).is_empty(), moved, "{recorder:?}");
            assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
            backend.stop();
        }
    }

    // covers: S486, S523
    #[test]
    fn a_call_moved_off_the_cable_follows_an_output_the_user_picks() {
        let mut backend = backend();
        let (mut switch, (apps, _)) =
            in_a_call_on_a_cable_that_was_the_default(&mut backend, switch_fakes::CABLE, |all| {
                on_in_audiosync(all);
            });
        backend.move_session(CALL_PID, switch_fakes::CABLE, SPEAKERS);
        backend.poll();
        assert_eq!(call_output(&apps), render_interface(SPEAKERS));
        for role in [Role::Console, Role::Multimedia] {
            switch.set_default(HEADPHONES, role).unwrap();
        }
        backend.set_default_output(HEADPHONES);
        backend.poll();
        assert_eq!(call_output(&apps), render_interface(HEADPHONES));
        backend.stop();
    }

    /// Windows sends a call whose pinned output leaves to the default, where
    /// its app reads "Default" again.
    fn headset_leaves(
        backend: &mut MockBackend,
        switch: &switch_fakes::Shared<switch_fakes::Fake>,
        apps: &app_fakes::Shared<app_fakes::Fake>,
    ) -> Candidate {
        let headset = switch.0.borrow_mut().endpoints.remove(1);
        backend.disconnect_output(&headset.id);
        for role in [Role::Console, Role::Multimedia] {
            apps.0.borrow_mut().put("call.exe", role, "");
        }
        backend.move_session(CALL_PID, &headset.id, switch_fakes::CABLE);
        backend.poll();
        headset
    }

    // covers: S509, S523
    #[test]
    fn a_call_off_the_cable_is_pinned_again_once_its_only_output_is_back() {
        let mut backend = backend();
        backend.connect_output(switch_fakes::HEADSET, "Headset");
        let (switch, (apps, _)) =
            in_a_call_on_a_cable_that_was_the_default(&mut backend, switch_fakes::CABLE, |all| {
                all[1].communications = true;
            });
        let headset = render_interface(switch_fakes::HEADSET);
        assert_eq!(call_output(&apps), headset);
        backend.move_session(CALL_PID, switch_fakes::CABLE, switch_fakes::HEADSET);
        let back = headset_leaves(&mut backend, &switch, &apps);
        assert_eq!(call_output(&apps), "");
        switch.0.borrow_mut().endpoints.push(back);
        backend.connect_output(switch_fakes::HEADSET, "Headset");
        backend.poll();
        assert_eq!(call_output(&apps), headset, "nobody hears the caller");
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        backend.stop();
        assert_eq!(call_output(&apps), "");
    }

    // covers: S509, S523
    #[test]
    fn a_call_off_the_cable_goes_back_to_the_output_for_calls_unless_the_user_moved_it() {
        for by_hand in [false, true] {
            let mut backend = backend();
            backend.connect_output(switch_fakes::HEADSET, "Headset");
            let (switch, (apps, _)) = in_a_call_on_a_cable_that_was_the_default(
                &mut backend,
                switch_fakes::CABLE,
                |all| {
                    all[0].id = SPEAKERS.to_owned();
                    let mut headphones = all[1].clone();
                    headphones.id = HEADPHONES.to_owned();
                    all.push(headphones);
                    all[1].communications = true;
                },
            );
            backend.move_session(CALL_PID, switch_fakes::CABLE, switch_fakes::HEADSET);
            let back = headset_leaves(&mut backend, &switch, &apps);
            let mut heard = render_interface(SPEAKERS);
            assert_eq!(call_output(&apps), heard);
            backend.move_session(CALL_PID, switch_fakes::CABLE, SPEAKERS);
            if by_hand {
                heard = render_interface(HEADPHONES);
                for role in [Role::Console, Role::Multimedia] {
                    apps.0.borrow_mut().put("call.exe", role, &heard);
                }
                backend.move_session(CALL_PID, SPEAKERS, HEADPHONES);
            } else {
                heard = render_interface(switch_fakes::HEADSET);
            }
            switch.0.borrow_mut().endpoints.push(back);
            backend.connect_output(switch_fakes::HEADSET, "Headset");
            backend.poll();
            assert_eq!(call_output(&apps), heard, "moved by hand: {by_hand}");
            backend.poll();
            assert_eq!(call_output(&apps), heard, "moved by hand: {by_hand}");
            backend.stop();
        }
    }

    // covers: S486, S523
    #[test]
    fn a_failed_per_app_probe_is_tried_again_for_a_call_on_a_cable_that_calls_use() {
        let mut backend = backend();
        let (switch, (apps, _)) =
            in_a_call_on_a_cable_that_was_the_default(&mut backend, switch_fakes::CABLE, |all| {
                on_in_audiosync(all);
                all[2].recorders = vec![None];
            });
        assert!(backend.default_switch.holds_out_default());
        // As if the interface had failed its check at launch.
        let mut outputs = backend.app_output.take();
        backend.set_app_output_retry(Box::new(move || outputs.take()));
        switch.0.borrow_mut().endpoints[2].recorders.clear();
        backend.call_outputs = None;
        backend.poll();
        assert_eq!(call_output(&apps), render_interface(SPEAKERS));
        backend.stop();
    }

    // covers: S523
    #[test]
    fn a_call_leaves_the_cable_once_the_app_that_recorded_it_stops() {
        let mut backend = backend();
        let (switch, (apps, _)) =
            in_a_call_on_a_cable_that_was_the_default(&mut backend, switch_fakes::CABLE, |all| {
                on_in_audiosync(all);
                all[2].recorders = vec![Some(9_000)];
            });
        assert_eq!(call_output(&apps), "");
        switch.0.borrow_mut().endpoints[2].recorders.clear();
        // Windows' notice comes for a session that ends too.
        backend.open_session(CALL_PID, switch_fakes::CABLE);
        backend.follow_new_sessions();
        assert_eq!(call_output(&apps), render_interface(SPEAKERS));
        backend.stop();
    }

    // covers: S487
    #[test]
    fn the_capture_is_told_which_processes_a_call_leaves_out() {
        let mut backend = backend();
        let _fakes = with_a_call_app(&mut backend);
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        backend.listen(CALL_PID, false);
        backend.calls_clock -= Duration::from_secs_f64(HOLD);
        backend.poll();
        assert_eq!(backend.driver().capture_left_out(), Vec::<u32>::new());
        backend.stop();
    }

    // covers: S485
    #[test]
    fn a_call_that_begins_while_the_last_one_is_let_back_in_stays_left_out() {
        let mut backend = backend();
        let _fakes = with_a_call_app(&mut backend);
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        backend.poll();
        // Its stream follows the pin; one that stays is in the stream (S485).
        backend.move_session(CALL_PID, switch_fakes::CABLE, switch_fakes::SPEAKERS);
        backend.listen(CALL_PID, false);
        backend.calls_clock -= Duration::from_secs_f64(HOLD);
        backend.listen_after_a_reading(CALL_PID);
        backend.poll();
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        backend.stop();
    }

    // covers: S485, S486
    #[test]
    fn a_call_whose_microphone_is_the_cable_is_left_out_without_the_switch() {
        let mut backend = backend();
        backend.connect_output(switch_fakes::CABLE, "Cable");
        backend.add_app(CALL_PID, "call.exe");
        let (_, switch, _) = with_switch(&mut backend);
        // The call records the cable's recording side, so the cable is never
        // the silent endpoint (S469) and S470's rule holds instead.
        switch.0.borrow_mut().endpoints[2].relayed = true;
        with_app_outputs(&mut backend, None);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(console(&switch).as_deref(), Some(switch_fakes::SPEAKERS));
        backend.play_on(CALL_PID, switch_fakes::SPEAKERS);
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        backend.stop();
    }

    // Under S470 nothing is pinned, so leaving the call out of the capture
    // needs no per-app interface (a failed probe, S486).
    // covers: S485, S486
    #[test]
    fn a_call_is_left_out_without_the_switch_when_the_per_app_interface_is_missing() {
        let mut backend = backend();
        backend.connect_output(switch_fakes::CABLE, "Cable");
        backend.add_app(CALL_PID, "call.exe");
        let (_, switch, _) = with_switch(&mut backend);
        switch.0.borrow_mut().endpoints[2].relayed = true;
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(console(&switch).as_deref(), Some(switch_fakes::SPEAKERS));
        backend.play_on(CALL_PID, switch_fakes::SPEAKERS);
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        backend.stop();
    }

    // covers: S485, S486
    #[test]
    fn a_missing_per_app_interface_is_asked_for_once_a_call_which_then_leaves_the_stream() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let mut backend = backend();
        let (_, (apps, _)) = with_a_call_app_and_no_stream(&mut backend);
        // As if the interface had been missing at launch and for the first call.
        let mut outputs = backend.app_output.take();
        let asked = Arc::new(AtomicU32::new(0));
        let count = Arc::clone(&asked);
        backend.set_app_output_retry(Box::new(move || {
            let earlier = count.fetch_add(1, Ordering::Relaxed);
            outputs.take_if(|_| earlier > 0)
        }));
        let asked = || asked.load(Ordering::Relaxed);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.poll();
        assert!(backend.default_switch.switched());
        assert_eq!(asked(), 0, "no call yet");
        backend.listen(CALL_PID, true);
        for _ in 0..3 {
            backend.poll();
        }
        assert_eq!(asked(), 1, "not at each poll");
        assert_eq!(backend.driver().capture_left_out(), Vec::<u32>::new());
        backend.listen(CALL_PID, false);
        backend.poll();
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(asked(), 2);
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        assert_eq!(call_output(&apps), render_interface(switch_fakes::SPEAKERS));
        backend.stop();
    }

    // covers: S486, S514
    #[test]
    fn a_call_is_left_out_at_the_notice_of_a_new_session_not_at_the_next_poll() {
        let mut backend = backend();
        let _fakes = with_a_call_app(&mut backend);
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.poll();
        backend.listen(CALL_PID, true);
        backend.open_session(CALL_PID, switch_fakes::CABLE);
        backend.follow_new_sessions();
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        backend.stop();
    }

    // covers: S487
    #[test]
    fn an_output_that_leaves_checks_for_calls_before_the_next_poll() {
        let mut backend = backend();
        let _fakes = with_a_call_app(&mut backend);
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.poll();
        backend.listen(CALL_PID, true);
        backend.disconnect_output(HEADPHONES);
        backend.follow_outputs();
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        backend.stop();
    }

    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn a_call_left_out_has_the_apps_on_the_endpoint_heard_on_their_own_at_once() {
        let mut backend = backend();
        backend.connect_output(switch_fakes::CABLE, "Cable");
        backend.connect_output(switch_fakes::SPEAKERS, "Original");
        backend.add_app(CALL_PID, "call.exe");
        let (_, switch, _) = with_switch(&mut backend);
        switch.0.borrow_mut().endpoints[2].relayed = true;
        with_app_outputs(&mut backend, None);
        backend.set_default_output(switch_fakes::SPEAKERS);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.play_on(PLAYER_PID, switch_fakes::SPEAKERS);
        backend.play_on(CALL_PID, switch_fakes::SPEAKERS);
        backend.poll();
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_players(), None);
        backend.listen(CALL_PID, true);
        backend.poll();
        // Not at the next check of where apps play, seconds later.
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        backend.stop();
    }

    /// AudioSync's copy plays on the original output when a call recording
    /// the cable gives it the default back, or the user does (`by_user`),
    /// where the copy still plays (S524); the call plays on `call_output`.
    #[cfg(windows)]
    fn with_the_default_back_on_an_output_that_plays(
        backend: &mut MockBackend,
        call_output: &str,
        by_user: bool,
    ) {
        backend.connect_output(switch_fakes::CABLE, "Cable");
        backend.connect_output(switch_fakes::SPEAKERS, "Original");
        backend
            .set_output_enabled(switch_fakes::SPEAKERS, true)
            .unwrap();
        backend.add_app(CALL_PID, "call.exe");
        let (_, switch, _) = with_switch(backend);
        with_app_outputs(backend, None);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_default_output(switch_fakes::CABLE);
        backend.play_on(PLAYER_PID, switch_fakes::CABLE);
        backend.poll();
        assert!(backend.is_playing(switch_fakes::SPEAKERS));
        if by_user {
            windows_picks(backend, &switch, switch_fakes::SPEAKERS);
        } else {
            switch.0.borrow_mut().endpoints[2].relayed = true;
            backend.set_default_output(switch_fakes::SPEAKERS);
        }
        backend.move_session(PLAYER_PID, switch_fakes::CABLE, switch_fakes::SPEAKERS);
        backend.listen(CALL_PID, true);
        backend.open_session(CALL_PID, call_output);
        // As at the notice, but the copy isn't told to stop yet.
        assert!(backend.take_new_sessions(Instant::now()));
        backend.sync_call_listeners();
        assert_eq!(console(&switch).as_deref(), Some(switch_fakes::SPEAKERS));
    }

    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn a_call_leaves_the_capture_as_soon_as_the_copy_on_its_output_stops() {
        let mut backend = backend();
        with_the_default_back_on_an_output_that_plays(&mut backend, switch_fakes::SPEAKERS, false);
        backend.poll();
        assert!(!backend.is_playing(switch_fakes::SPEAKERS));
        // Process loopback alone holds the call; the next check of where apps
        // play comes up to 500 ms later.
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        backend.stop();
    }

    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn a_call_is_never_captured_while_the_copy_on_its_output_still_plays() {
        let mut backend = backend();
        with_the_default_back_on_an_output_that_plays(&mut backend, switch_fakes::SPEAKERS, true);
        assert!(backend.is_playing(switch_fakes::SPEAKERS));
        assert_eq!(backend.driver().capture_players(), Some(vec![PLAYER_PID]));
        // The copy's own output is never the endpoint captured.
        assert_eq!(
            backend.driver().capture_routes().last(),
            Some(&Some(switch_fakes::CABLE.to_owned()))
        );
        backend.stop();
    }

    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn a_call_on_another_output_moves_no_capture_as_the_copy_stops() {
        let mut backend = backend();
        with_the_default_back_on_an_output_that_plays(&mut backend, HEADPHONES, true);
        assert!(backend.is_playing(switch_fakes::SPEAKERS));
        let routes = backend.driver().capture_routes();
        // As in a poll that finds the move before its notice comes.
        backend.sync_outputs();
        assert!(!backend.is_playing(switch_fakes::SPEAKERS));
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        assert_eq!(backend.driver().capture_routes(), routes);
        backend.stop();
    }

    // covers: S469, S486
    #[cfg(windows)]
    #[test]
    fn a_new_session_checks_at_once_whether_a_call_records_the_cable() {
        let mut backend = backend();
        backend.connect_output(switch_fakes::CABLE, "Cable");
        backend.connect_output(switch_fakes::SPEAKERS, "Original");
        let (_, switch, _) = with_switch(&mut backend);
        with_app_outputs(&mut backend, None);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_default_output(switch_fakes::CABLE);
        backend.play_on(PLAYER_PID, switch_fakes::CABLE);
        backend.poll();
        switch.0.borrow_mut().endpoints[2].relayed = true;
        backend.default_checked = Some(Instant::now());
        // The call's microphone session on the cable's recording side.
        backend.add_app(CALL_PID, "call.exe");
        backend.open_session(CALL_PID, switch_fakes::SPEAKERS);
        // At Windows' notice, not at the next poll up to 500 ms later.
        backend.follow_new_sessions();
        assert_eq!(console(&switch).as_deref(), Some(switch_fakes::SPEAKERS));
        // The capture moved for the call at the notice; the poll moves it no more.
        let moved = backend.driver().capture_routes();
        backend.poll();
        assert_eq!(backend.driver().capture_routes(), moved);
        backend.stop();
    }

    /// Music plays on the cable, the default the switch chose, beside an app
    /// that can call; a call that records the cable gives the default back.
    #[cfg(windows)]
    fn beside_a_call_app_on_the_cable(
        name: &str,
    ) -> (
        MockBackend,
        switch_fakes::Shared<switch_fakes::Fake>,
        DebugLog,
        PathBuf,
    ) {
        let (mut backend, log, dir) = logged_backend(name);
        backend.connect_output(switch_fakes::CABLE, "Cable");
        backend.connect_output(switch_fakes::SPEAKERS, "Original");
        backend.add_app(CALL_PID, "call.exe");
        let (_, switch, _) = with_switch(&mut backend);
        let calls = app_fakes::Calls::default();
        let known = [app_fakes::process(CALL_PID, "call.exe")];
        let apps = app_fakes::Fake::new(&calls, &known);
        let store = app_fakes::Store {
            calls,
            record: None,
            failing: false,
        };
        backend.set_app_output(
            Box::new(app_fakes::Shared(Arc::new(SyncRefCell::new(apps)))),
            Box::new(app_fakes::Shared(Arc::new(SyncRefCell::new(store)))),
        );
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_default_output(switch_fakes::CABLE);
        backend.play_on(PLAYER_PID, switch_fakes::CABLE);
        backend.poll();
        (backend, switch, log, dir)
    }

    // covers: S480, S486
    #[cfg(windows)]
    #[test]
    fn the_music_is_on_its_own_stream_before_a_call_gives_the_default_back() {
        let (mut backend, switch, log, dir) =
            beside_a_call_app_on_the_cable("controller-call-before-default");
        // The call records the cable, so the default goes back (S469) and
        // takes the music's stream along.
        switch.0.borrow_mut().endpoints[2].relayed = true;
        backend.listen(CALL_PID, true);
        backend.open_session(CALL_PID, switch_fakes::CABLE);
        backend.follow_new_sessions();
        assert_in_order(
            &logged(&log, &dir),
            &[
                "whole system: a call plays on endpoint",
                "default output: Console restored",
            ],
        );
        backend.stop();
    }

    /// Its microphone comes first, just before or more than a minute ago.
    // covers: S480, S486
    #[cfg(windows)]
    #[test]
    fn the_music_is_on_its_own_stream_before_a_call_without_a_sound_gives_the_default_back() {
        for long_ago in [false, true] {
            let (mut backend, switch, log, dir) =
                beside_a_call_app_on_the_cable("controller-listener-before-default");
            backend.listen(CALL_PID, true);
            if long_ago {
                backend.poll();
                backend.calls_clock -= Duration::from_secs_f64(LISTENS_ONLY_AFTER);
                backend.check_routing_now();
                assert_eq!(backend.driver().capture_players(), None);
            }
            let before = logged(&log, &dir).len();
            switch.0.borrow_mut().endpoints[2].relayed = true;
            backend.open_session(CALL_PID, switch_fakes::CABLE);
            if !long_ago {
                backend.pause_on(CALL_PID, switch_fakes::CABLE);
            }
            backend.follow_new_sessions();
            assert_in_order(
                &logged(&log, &dir)[before..],
                &[
                    "whole system: a call plays on endpoint",
                    "default output: Console restored",
                ],
            );
            backend.stop();
        }
    }

    // covers: S486, S510
    #[test]
    fn a_call_whose_pin_was_refused_is_left_out_once_the_default_is_back() {
        let mut backend = backend();
        backend.connect_output(switch_fakes::CABLE, "Cable");
        backend.add_app(CALL_PID, "call.exe");
        let (_, switch, _) = with_switch(&mut backend);
        // Its fake knows no call, so it refuses the pin.
        with_app_outputs(&mut backend, None);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(backend.driver().capture_left_out(), Vec::<u32>::new());
        // The call records the cable, so the default goes back (S469) and
        // nothing needs a pin (S470).
        switch.0.borrow_mut().endpoints[2].relayed = true;
        backend.default_checked = None;
        backend.poll();
        assert_eq!(console(&switch).as_deref(), Some(switch_fakes::SPEAKERS));
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        backend.stop();
    }

    /// [`with_a_call_app`] as the capture's route reads it: the cable is the
    /// default and the original output is listed.
    #[cfg(windows)]
    fn with_a_routed_call_app(backend: &mut MockBackend) -> AppFakes {
        let fakes = with_a_call_app(backend);
        backend.connect_output(switch_fakes::SPEAKERS, "Original");
        backend.set_default_output(switch_fakes::CABLE);
        backend.poll();
        fakes
    }

    #[cfg(windows)]
    fn routed_apps(backend: &MockBackend) -> Option<Vec<u32>> {
        backend
            .routing
            .route
            .as_ref()
            .map(|route| route.apps.clone())
    }

    /// It was left out as the default moved, before there was a capture.
    // covers: S480, S485
    #[cfg(windows)]
    #[test]
    fn a_switch_to_the_whole_system_in_a_call_is_routed_before_an_output_opens() {
        let mut backend = backend();
        let _fakes = with_a_routed_call_app(&mut backend);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.poll();
        backend.play_on(CALL_PID, switch_fakes::SPEAKERS);
        backend.listen(CALL_PID, true);
        backend.poll();
        let log = switch_fakes::Calls::default();
        backend.log_captures_to(&log);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        let route = format!("route {:?}", Some(switch_fakes::CABLE));
        assert_in_order(&log.borrow(), &["capture", &route, "output "]);
    }

    // covers: S480, S486
    #[cfg(windows)]
    #[test]
    fn a_call_app_moved_to_the_original_output_is_not_captured_there() {
        let mut backend = backend();
        let _fakes = with_a_routed_call_app(&mut backend);
        backend.play_on(PLAYER_PID, switch_fakes::CABLE);
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        backend.poll();
        // The pin moves its stream.
        backend.move_session(CALL_PID, switch_fakes::CABLE, switch_fakes::SPEAKERS);
        backend.check_routing_now();
        assert_eq!(routed_apps(&backend), Some(Vec::new()));
        // Its old stream may sound on for 0.25 s (S480).
        backend.calls_clock -= Duration::from_millis(250);
        backend.check_routing_now();
        assert_eq!(routed_apps(&backend), Some(Vec::new()));
        // Once it rejoined, an app still playing there is captured again
        // at the next check, sooner than the regular one.
        backend.routing.default_moved_until = None;
        backend.listen(CALL_PID, false);
        backend.calls_clock -= Duration::from_secs_f64(HOLD);
        backend.poll();
        assert_eq!(routed_apps(&backend), Some(Vec::new()));
        backend.routing.last_check = Instant::now().checked_sub(START_ROUTING_INTERVAL);
        backend.poll();
        assert_eq!(routed_apps(&backend), Some(vec![CALL_PID]));
        backend.stop();
    }

    // covers: S480, S486
    #[cfg(windows)]
    #[test]
    fn an_app_captured_on_another_output_leaves_the_capture_as_its_call_starts() {
        let mut backend = backend();
        let _fakes = with_a_routed_call_app(&mut backend);
        backend.play_on(PLAYER_PID, switch_fakes::SPEAKERS);
        backend.play_on(CALL_PID, switch_fakes::SPEAKERS);
        backend.check_routing_now();
        assert_eq!(routed_apps(&backend), Some(vec![PLAYER_PID, CALL_PID]));
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(routed_apps(&backend), Some(vec![PLAYER_PID]));
        backend.stop();
    }

    // covers: S485, S486
    #[cfg(windows)]
    #[test]
    fn a_call_app_that_stayed_is_captured_wherever_it_plays() {
        let mut backend = backend();
        let _fakes = with_a_routed_call_app(&mut backend);
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        backend.poll();
        backend.calls_clock -= Duration::from_secs_f64(STAYED_AFTER);
        backend.poll();
        backend.move_session(CALL_PID, switch_fakes::CABLE, switch_fakes::SPEAKERS);
        backend.check_routing_now();
        assert_eq!(routed_apps(&backend), Some(vec![CALL_PID]));
        backend.stop();
    }

    // covers: S485, S486
    #[test]
    fn a_call_whose_sound_comes_after_its_microphone_is_moved_then() {
        for polls_before in [1, 10, 120] {
            let mut backend = backend();
            let (apps, _) = with_a_call_app(&mut backend);
            let next_poll = |backend: &mut MockBackend| {
                backend.calls_clock -= Duration::from_millis(500);
                backend.poll();
            };
            backend.listen(CALL_PID, true);
            backend.poll();
            for _ in 1..polls_before {
                next_poll(&mut backend);
            }
            assert_eq!(call_output(&apps), "", "nothing to move yet");
            backend.play_on(CALL_PID, switch_fakes::CABLE);
            next_poll(&mut backend);
            assert_eq!(
                call_output(&apps),
                render_interface(switch_fakes::SPEAKERS),
                "sound at poll {polls_before}"
            );
            backend.move_session(CALL_PID, switch_fakes::CABLE, switch_fakes::SPEAKERS);
            next_poll(&mut backend);
            assert!(backend.calls_stayed.is_empty());
            backend.stop();
        }
    }

    // covers: S485, S510
    #[test]
    fn a_call_whose_first_pin_is_refused_is_pinned_at_the_next_poll() {
        let mut backend = backend();
        let (apps, _) = with_a_call_app(&mut backend);
        // Windows refuses the first pin once, as for a session just opened.
        apps.0.borrow_mut().sessionless.push(CALL_PID);
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(call_output(&apps), "");
        assert_eq!(
            backend.driver().capture_left_out(),
            Vec::<u32>::new(),
            "a refused pin keeps the call in the stream"
        );
        apps.0.borrow_mut().sessionless.clear();
        backend.calls_clock -= Duration::from_millis(500);
        backend.poll();
        assert_eq!(
            call_output(&apps),
            render_interface(switch_fakes::SPEAKERS),
            "one refused pin keeps the call on the network speakers for the whole call"
        );
        assert!(backend.calls_stayed.is_empty());
        backend.stop();
    }

    /// A call app pinned to the original output, the speakers, with the
    /// default-output seam's fake shared with the test (S486).
    fn with_a_pinned_call(
        backend: &mut MockBackend,
    ) -> (
        app_fakes::Shared<app_fakes::Fake>,
        app_fakes::Shared<app_fakes::Store>,
        switch_fakes::Shared<switch_fakes::Fake>,
    ) {
        backend.connect_output(switch_fakes::CABLE, "Cable");
        backend.add_app(CALL_PID, "call.exe");
        let (_, switch, _) = with_switch(backend);
        let calls = app_fakes::Calls::default();
        let known = [app_fakes::process(CALL_PID, "call.exe")];
        let apps = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Fake::new(
            &calls, &known,
        ))));
        let store = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Store {
            calls,
            record: None,
            failing: false,
        })));
        backend.set_app_output(Box::new(apps.clone()), Box::new(store.clone()));
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(call_output(&apps), render_interface(switch_fakes::SPEAKERS));
        backend.move_session(CALL_PID, switch_fakes::CABLE, switch_fakes::SPEAKERS);
        (apps, store, switch)
    }

    /// The speakers leave the active list, as the original output does when
    /// a headset goes hands-free, and Windows sends the call to the default.
    fn original_leaves(
        backend: &mut MockBackend,
        switch: &switch_fakes::Shared<switch_fakes::Fake>,
    ) {
        switch
            .0
            .borrow_mut()
            .endpoints
            .retain(|endpoint| endpoint.id != switch_fakes::SPEAKERS);
        backend.disconnect_output(switch_fakes::SPEAKERS);
        backend.move_session(CALL_PID, switch_fakes::SPEAKERS, switch_fakes::CABLE);
    }

    const CHOSEN: &str = "{0.0.0.00000000}.chosen";

    /// The user moves the call to an output of their own in Windows' volume
    /// mixer, which is what the app reads from then on.
    fn user_moves_the_call(
        apps: &app_fakes::Shared<app_fakes::Fake>,
        switch: &switch_fakes::Shared<switch_fakes::Fake>,
    ) -> String {
        let mut fake = switch.0.borrow_mut();
        let mut output = fake.endpoints[1].clone();
        output.id = CHOSEN.to_owned();
        fake.endpoints.push(output);
        let chosen = render_interface(CHOSEN);
        for role in [Role::Console, Role::Multimedia] {
            apps.0.borrow_mut().put("call.exe", role, &chosen);
        }
        chosen
    }

    // covers: S486, S509
    #[test]
    fn a_call_whose_output_the_user_chose_left_is_pinned_again_where_it_is_heard() {
        for (original_left, heard) in [
            (false, switch_fakes::SPEAKERS),
            (true, switch_fakes::HEADSET),
        ] {
            let mut backend = backend();
            let (apps, _, switch) = with_a_pinned_call(&mut backend);
            let chosen = user_moves_the_call(&apps, &switch);
            backend.connect_output(CHOSEN, "Chosen");
            backend.move_session(CALL_PID, switch_fakes::SPEAKERS, CHOSEN);
            if original_left {
                let left = |output: &Candidate| output.id != switch_fakes::SPEAKERS;
                switch.0.borrow_mut().endpoints.retain(left);
                backend.disconnect_output(switch_fakes::SPEAKERS);
            }
            backend.calls_clock -= Duration::from_secs_f64(STAYED_AFTER);
            backend.poll();
            assert_eq!(call_output(&apps), chosen, "the user's choice stands");
            // That output leaves, and Windows sends the call to the default.
            let left = |output: &Candidate| output.id != CHOSEN;
            switch.0.borrow_mut().endpoints.retain(left);
            backend.disconnect_output(CHOSEN);
            backend.move_session(CALL_PID, CHOSEN, switch_fakes::CABLE);
            backend.poll();
            assert_eq!(
                call_output(&apps),
                render_interface(heard),
                "nobody hears the call, original left {original_left}"
            );
            assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
            assert!(backend.calls_stayed.is_empty());
            backend.stop();
        }
    }

    // covers: S509
    #[test]
    fn a_running_call_lists_the_outputs_only_once_they_changed() {
        let mut backend = backend();
        let (_, _, switch) = with_a_pinned_call(&mut backend);
        // The switch's own check lists them on its own clock.
        backend.default_checked = Some(Instant::now() + Duration::from_secs(60));
        let listings = || switch.0.borrow().listings;
        backend.poll();
        let before = listings();
        for _ in 0..3 {
            backend.poll();
        }
        assert_eq!(listings(), before, "listed again with nothing changed");
        backend.stop();
    }

    // covers: S486, S509
    #[test]
    fn a_call_the_user_moved_keeps_that_output_when_its_pinned_output_leaves() {
        let mut backend = backend();
        let (apps, store, switch) = with_a_pinned_call(&mut backend);
        let chosen = user_moves_the_call(&apps, &switch);
        original_leaves(&mut backend, &switch);
        backend.poll();
        backend.poll();
        assert_eq!(call_output(&apps), chosen);
        assert_eq!(apps.0.borrow().output("call.exe", Role::Multimedia), chosen);
        assert_eq!(store.0.borrow().record, None);
        backend.stop();
        assert_eq!(call_output(&apps), chosen);
    }

    // covers: S486, S509
    #[test]
    fn a_call_that_reads_the_default_once_its_output_left_is_pinned_again() {
        let mut backend = backend();
        let (apps, _, switch) = with_a_pinned_call(&mut backend);
        // Windows dropped the app's own choice with the endpoint: it reads
        // "Default" now, which is no choice of the user's.
        for role in [Role::Console, Role::Multimedia] {
            apps.0.borrow_mut().put("call.exe", role, "");
        }
        original_leaves(&mut backend, &switch);
        backend.poll();
        assert_eq!(call_output(&apps), render_interface(switch_fakes::HEADSET));
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        backend.stop();
    }

    // covers: S509, S510
    #[test]
    fn a_call_whose_output_left_with_none_to_take_its_place_stays_in_the_stream() {
        let mut backend = backend();
        let (apps, _, switch) = with_a_pinned_call(&mut backend);
        let headset = switch
            .0
            .borrow()
            .endpoints
            .iter()
            .find(|endpoint| endpoint.id == switch_fakes::HEADSET)
            .cloned()
            .unwrap();
        switch
            .0
            .borrow_mut()
            .endpoints
            .retain(|endpoint| endpoint.id != switch_fakes::HEADSET);
        original_leaves(&mut backend, &switch);
        backend.poll();
        assert_eq!(backend.driver().capture_left_out(), Vec::<u32>::new());
        backend.calls_clock -= Duration::from_secs_f64(STAYED_AFTER);
        backend.poll();
        assert!(backend.calls_stayed.is_empty());
        assert_eq!(backend.driver().capture_left_out(), Vec::<u32>::new());
        switch.0.borrow_mut().endpoints.push(headset);
        backend.connect_output(switch_fakes::HEADSET, "Headset");
        backend.poll();
        assert_eq!(call_output(&apps), render_interface(switch_fakes::HEADSET));
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        backend.stop();
    }

    /// Takes every real output out of the fake, as when the only headset is
    /// between two profiles, and gives them back for later.
    fn outputs_leave(
        switch: &switch_fakes::Shared<switch_fakes::Fake>,
    ) -> Vec<crate::audio::default_output::Candidate> {
        let mut fake = switch.0.borrow_mut();
        let (silent, real) = std::mem::take(&mut fake.endpoints)
            .into_iter()
            .partition(|endpoint| endpoint.id == switch_fakes::CABLE);
        fake.endpoints = silent;
        real
    }

    // covers: S510, S511
    #[test]
    fn on_linux_a_call_pointed_at_a_sink_that_returned_leaves_the_stream_again() {
        let mut backend = backend();
        backend.connect_output(switch_fakes::CABLE, "Silent");
        backend.add_app(CALL_PID, "call");
        backend.point_streams();
        let (_, switch, _) = with_switch(&mut backend);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.listen(CALL_PID, true);
        backend.poll();
        let speakers = Some(switch_fakes::SPEAKERS.to_owned());
        assert_eq!(backend.pointed_at(CALL_PID), speakers);
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        let real = outputs_leave(&switch);
        backend.disconnect_output(switch_fakes::SPEAKERS);
        backend.poll();
        assert_eq!(backend.driver().capture_left_out(), Vec::<u32>::new());
        switch.0.borrow_mut().endpoints.extend(real);
        backend.connect_output(switch_fakes::SPEAKERS, "Speakers");
        backend.poll();
        assert_eq!(backend.pointed_at(CALL_PID), speakers);
        assert_eq!(
            backend.driver().capture_left_out(),
            [CALL_PID],
            "the call plays on the sink and in the stream"
        );
        backend.stop();
    }

    // covers: S509, S510
    #[test]
    fn a_call_the_user_moves_once_an_output_is_back_leaves_the_stream_again() {
        let mut backend = backend();
        let (apps, _, switch) = with_a_pinned_call(&mut backend);
        let real = outputs_leave(&switch);
        original_leaves(&mut backend, &switch);
        backend.poll();
        assert_eq!(backend.driver().capture_left_out(), Vec::<u32>::new());
        // The headset comes back, and the user picks it for the call first.
        let headset = real
            .into_iter()
            .filter(|output| output.id == switch_fakes::HEADSET);
        switch.0.borrow_mut().endpoints.extend(headset);
        backend.connect_output(switch_fakes::HEADSET, "Headset");
        let chosen = render_interface(switch_fakes::HEADSET);
        for role in [Role::Console, Role::Multimedia] {
            apps.0.borrow_mut().put("call.exe", role, &chosen);
        }
        backend.move_session(CALL_PID, switch_fakes::CABLE, switch_fakes::HEADSET);
        backend.poll();
        assert_eq!(call_output(&apps), chosen);
        assert_eq!(
            backend.driver().capture_left_out(),
            [CALL_PID],
            "the call plays on the user's output and in the stream"
        );
        backend.stop();
    }

    // covers: S510
    #[test]
    fn a_pin_refused_again_and_again_writes_the_record_once() {
        let mut backend = backend();
        let (apps, store) = with_a_call_app(&mut backend);
        apps.0.borrow_mut().failing = Some(Role::Console);
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        let saves = || {
            let store = store.0.borrow();
            let calls = store.calls.borrow();
            calls.iter().filter(|call| call.starts_with("save")).count()
        };
        backend.poll();
        let first = saves();
        for _ in 0..5 {
            backend.calls_clock -= Duration::from_millis(500);
            backend.poll();
        }
        assert_eq!(
            saves(),
            first,
            "a repeated refusal writes the settings file again"
        );
        assert_eq!(backend.driver().capture_left_out(), Vec::<u32>::new());
        apps.0.borrow_mut().failing = None;
        backend.poll();
        assert_eq!(call_output(&apps), render_interface(switch_fakes::SPEAKERS));
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        assert!(backend.calls_stayed.is_empty());
        backend.stop();
    }

    // covers: S486, S509
    #[test]
    fn a_call_is_not_pinned_to_an_original_output_that_is_no_longer_active() {
        let mut backend = backend();
        let (apps, store, switch) = with_a_pinned_call(&mut backend);
        // The original (a Bluetooth headset's stereo endpoint, say) leaves as
        // the headset enters its hands-free profile, whose endpoint holds the
        // communications role; Windows sends the call to the default.
        {
            let mut fake = switch.0.borrow_mut();
            fake.endpoints
                .retain(|endpoint| endpoint.id != switch_fakes::SPEAKERS);
            for endpoint in &mut fake.endpoints {
                endpoint.communications = endpoint.id == switch_fakes::HEADSET;
            }
        }
        backend.disconnect_output(switch_fakes::SPEAKERS);
        backend.move_session(CALL_PID, switch_fakes::SPEAKERS, switch_fakes::CABLE);
        backend.poll();
        let hands_free = render_interface(switch_fakes::HEADSET);
        assert_eq!(
            call_output(&apps),
            hands_free,
            "the call is pinned to an output that is gone"
        );
        assert_eq!(
            store
                .0
                .borrow()
                .record
                .as_ref()
                .map(|record| record.calls[0].target.clone()),
            Some(hands_free.clone())
        );
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        backend.move_session(CALL_PID, switch_fakes::CABLE, switch_fakes::HEADSET);
        backend.calls_clock -= Duration::from_secs_f64(STAYED_AFTER);
        backend.poll();
        assert!(backend.calls_stayed.is_empty());
        assert_eq!(backend.driver().capture_left_out(), [CALL_PID]);
        backend.stop();
    }

    // covers: S475
    #[test]
    fn a_test_copy_moves_neither_the_default_nor_an_app() {
        let mut backend = backend();
        backend.leave_system_outputs();
        let (_, fake, _) = with_switch(&mut backend);
        let (apps, _) = with_app_outputs(&mut backend, None);
        let console_before = console(&fake);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(console(&fake), console_before);
        backend.stop();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.poll();
        assert_eq!(player_output(&apps), "");
    }

    // covers: S470, S471
    #[test]
    fn an_app_with_no_active_session_is_moved_as_the_stream_starts() {
        let mut backend = backend();
        with_switch(&mut backend);
        let (apps, _) = with_app_outputs(&mut backend, None);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert_eq!(player_output(&apps), render_interface(switch_fakes::CABLE));
    }

    // covers: S470, S471
    #[test]
    fn a_new_session_of_the_app_is_checked_at_once() {
        let mut backend = backend();
        with_switch(&mut backend);
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        let (apps, _) = with_app_outputs(&mut backend, None);
        apps.0.borrow_mut().sessionless.push(PLAYER_PID);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.poll();
        assert_eq!(player_output(&apps), "");
        apps.0.borrow_mut().sessionless.clear();
        backend.open_session(PLAYER_PID, SPEAKERS);
        backend.poll();
        assert_eq!(player_output(&apps), render_interface(switch_fakes::CABLE));
        assert_eq!(playing(&backend), [HEADPHONES]);
    }

    // covers: S470, S471
    #[test]
    fn a_session_turning_active_holds_its_output_out_before_the_next_poll() {
        let mut backend = backend();
        with_switch(&mut backend);
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        let (apps, _) = with_app_outputs(&mut backend, None);
        apps.0.borrow_mut().sessionless.push(PLAYER_PID);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        apps.0.borrow_mut().sessionless.clear();
        backend.open_session(PLAYER_PID, SPEAKERS);
        backend.follow_new_sessions();
        assert_eq!(playing(&backend), [HEADPHONES]);
        assert_eq!(player_output(&apps), render_interface(switch_fakes::CABLE));
    }

    // covers: S471
    #[test]
    fn a_second_instance_of_the_app_outside_the_captured_tree_is_never_moved_uncaptured() {
        const OTHER_PID: u32 = PLAYER_PID + 10;
        let (mut backend, (apps, _)) = player_on_speakers();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.poll();
        assert_eq!(player_output(&apps), render_interface(switch_fakes::CABLE));
        backend.add_app(OTHER_PID, "player.exe");
        backend.open_session(OTHER_PID, SPEAKERS);
        backend.follow_new_sessions();
        let captured = match backend.driver().capture_target() {
            Some(CaptureTarget::Loopback(activation)) => activation.target_pid == OTHER_PID,
            Some(CaptureTarget::Mix(trees)) => trees
                .iter()
                .any(|activation| activation.target_pid == OTHER_PID),
            _ => false,
        };
        let moved = player_output(&apps) == render_interface(switch_fakes::CABLE);
        assert!(captured || !moved, "the second instance plays nowhere");
    }

    /// The backend of [`backend`] moving the default and apps' outputs, with
    /// the cable listed, Speakers the default, and the player playing there.
    fn player_on_speakers() -> (MockBackend, AppFakes) {
        let mut backend = backend();
        with_switch(&mut backend);
        backend.set_default_output(SPEAKERS);
        backend.connect_output_as(CABLE, "Cable Input", OutputKind::Virtual);
        backend.list_outputs().unwrap();
        let fakes = with_app_outputs(&mut backend, None);
        backend.play_on(PLAYER_PID, SPEAKERS);
        (backend, fakes)
    }

    // covers: S470, S471
    #[test]
    fn an_app_still_on_its_output_at_the_first_poll_gives_it_back_at_the_next_check() {
        let (mut backend, (apps, _)) = player_on_speakers();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert_eq!(player_output(&apps), render_interface(switch_fakes::CABLE));
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES]);
        backend.move_session(PLAYER_PID, SPEAKERS, CABLE);
        backend.check_routing_now();
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S470, S471
    #[test]
    fn an_app_that_follows_the_move_late_gives_its_output_back_within_a_second() {
        let (mut backend, _) = player_on_speakers();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES]);
        backend.move_session(PLAYER_PID, SPEAKERS, CABLE);
        backend.check_routing_if_due(Instant::now() + Duration::from_millis(300));
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S470, S471
    #[test]
    fn an_app_that_opens_a_session_mid_stream_and_follows_the_move_gives_its_output_back_within_half_a_second()
     {
        let mut backend = backend();
        with_switch(&mut backend);
        backend.set_default_output(SPEAKERS);
        backend.connect_output_as(CABLE, "Cable Input", OutputKind::Virtual);
        backend.list_outputs().unwrap();
        let (apps, _) = with_app_outputs(&mut backend, None);
        apps.0.borrow_mut().sessionless.push(PLAYER_PID);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.poll();
        apps.0.borrow_mut().sessionless.clear();
        backend.open_session(PLAYER_PID, SPEAKERS);
        backend.poll();
        assert_eq!(player_output(&apps), render_interface(switch_fakes::CABLE));
        assert_eq!(playing(&backend), [HEADPHONES]);
        backend.move_session(PLAYER_PID, SPEAKERS, CABLE);
        backend.check_routing_if_due(Instant::now() + Duration::from_millis(300));
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S470, S471
    #[test]
    fn an_app_started_after_a_fade_gives_its_output_back_at_the_next_check() {
        let (mut backend, (apps, _)) = player_on_speakers();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.driver().hold_fades(true);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.driver().hold_fades(false);
        backend.poll();
        assert_eq!(player_output(&apps), render_interface(switch_fakes::CABLE));
        assert_eq!(playing(&backend), [HEADPHONES]);
        backend.move_session(PLAYER_PID, SPEAKERS, CABLE);
        backend.check_routing_now();
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S470, S471
    #[test]
    fn an_output_the_app_leaves_for_the_move_at_the_start_plays_at_the_first_poll() {
        let mut backend = backend();
        with_switch(&mut backend);
        backend.set_default_output(SPEAKERS);
        backend.connect_output_as(CABLE, "Cable Input", OutputKind::Virtual);
        backend.list_outputs().unwrap();
        let (apps, _) = with_app_outputs(&mut backend, None);
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert_eq!(player_output(&apps), render_interface(switch_fakes::CABLE));
        backend.move_session(PLAYER_PID, SPEAKERS, CABLE);
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S471
    #[test]
    fn an_app_source_moves_only_that_apps_output_and_a_stop_puts_it_back() {
        let mut backend = backend();
        let (_, switch, _) = with_switch(&mut backend);
        let (apps, store) = with_app_outputs(&mut backend, None);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend.poll();
        assert_eq!(player_output(&apps), render_interface(switch_fakes::CABLE));
        assert_eq!(console(&switch).as_deref(), Some(switch_fakes::SPEAKERS));
        assert!(backend.app_output_record().is_some());
        backend.stop();
        assert_eq!(player_output(&apps), "");
        assert_eq!(store.0.borrow().record, None);
        assert_eq!(backend.app_output_record(), None);
    }

    // covers: S471, S186
    #[test]
    fn a_moved_app_comes_back_only_once_the_outputs_have_faded() {
        let mut backend = backend();
        with_switch(&mut backend);
        let (apps, _) = with_app_outputs(&mut backend, None);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend.poll();
        assert_eq!(player_output(&apps), render_interface(switch_fakes::CABLE));
        backend.driver().hold_fades(true);
        backend.stop();
        backend.poll();
        assert_eq!(player_output(&apps), render_interface(switch_fakes::CABLE));
        backend.driver().hold_fades(false);
        backend.poll();
        assert_eq!(player_output(&apps), "");
        assert_eq!(backend.app_output_record(), None);
    }

    // covers: S471
    #[test]
    fn the_whole_system_never_moves_an_apps_output() {
        let mut backend = backend();
        with_switch(&mut backend);
        let (apps, _) = with_app_outputs(&mut backend, None);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend.poll();
        assert_eq!(player_output(&apps), "");
    }

    // covers: S471
    #[test]
    fn the_next_launch_puts_back_an_app_a_crash_left_moved() {
        let mut backend = backend();
        with_switch(&mut backend);
        let silent = render_interface(switch_fakes::CABLE);
        let record = AppRecord {
            silent: silent.clone(),
            apps: vec![Previous {
                recorded: 0,
                exe: "player.exe".into(),
                path: String::new(),
                console: String::new(),
                multimedia: String::new(),
                target: String::new(),
            }],
            ..AppRecord::default()
        };
        let calls = app_fakes::Calls::default();
        let player = [app_fakes::process(PLAYER_PID, "player.exe")];
        let mut fake = app_fakes::Fake::new(&calls, &player);
        fake.put("player.exe", Role::Console, &silent);
        fake.put("player.exe", Role::Multimedia, &silent);
        let fake = app_fakes::Shared(Arc::new(SyncRefCell::new(fake)));
        let store = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Store {
            calls,
            record: Some(record),
            failing: false,
        })));
        backend.set_app_output(Box::new(fake.clone()), Box::new(store.clone()));
        assert_eq!(player_output(&fake), "");
        assert_eq!(store.0.borrow().record, None);
    }

    // covers: S212, S471
    #[test]
    fn a_record_read_while_its_app_streams_never_plays_the_app_twice() {
        let mut backend = backend();
        with_switch(&mut backend);
        let (apps, store) = with_app_outputs(&mut backend, None);
        let silent = render_interface(switch_fakes::CABLE);
        for role in [Role::Console, Role::Multimedia] {
            apps.0.borrow_mut().put("player.exe", role, &silent);
        }
        let left = Some(AppRecord {
            silent: silent.clone(),
            apps: vec![Previous {
                recorded: 1,
                exe: "player.exe".into(),
                path: String::new(),
                console: String::new(),
                multimedia: String::new(),
                target: silent.clone(),
            }],
            ..AppRecord::default()
        });
        store.0.borrow_mut().record = left.clone();
        store.0.borrow_mut().failing = true;
        backend.restore_apps_at_launch();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        store.0.borrow_mut().failing = false;
        backend.restore_after_late_read();
        assert_eq!(player_output(&apps), silent, "heard on the PC and its copy");
        backend.app_checked = None;
        backend.poll();
        assert_eq!(player_output(&apps), silent);
        assert_eq!(backend.app_output_record(), left);
        backend.stop();
        assert_eq!(player_output(&apps), "");
        assert_eq!(store.0.borrow().record, None);
    }

    // covers: S486
    #[test]
    fn a_call_pin_an_earlier_stream_left_moves_to_this_streams_default() {
        let mut backend = backend();
        backend.connect_output(switch_fakes::CABLE, "Cable");
        with_switch(&mut backend);
        let headset = render_interface("{0.0.0.00000000}.headset");
        let calls = app_fakes::Calls::default();
        let mut fake = app_fakes::Fake::new(&calls, &[app_fakes::process(CALL_PID, "call.exe")]);
        for role in [Role::Console, Role::Multimedia] {
            fake.put("call.exe", role, &headset);
        }
        let fake = app_fakes::Shared(Arc::new(SyncRefCell::new(fake)));
        let record = AppRecord {
            original: headset.clone(),
            calls: vec![Previous {
                recorded: 0,
                exe: "call.exe".into(),
                path: String::new(),
                console: String::new(),
                multimedia: String::new(),
                target: headset.clone(),
            }],
            ..AppRecord::default()
        };
        let store = app_fakes::Shared(Arc::new(SyncRefCell::new(app_fakes::Store {
            calls,
            record: Some(record),
            failing: false,
        })));
        backend.set_app_output(Box::new(fake.clone()), Box::new(store.clone()));
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.add_app(CALL_PID, "call.exe");
        backend.play_on(CALL_PID, switch_fakes::CABLE);
        backend.listen(CALL_PID, true);
        backend.poll();
        assert_eq!(
            call_output(&fake),
            render_interface(switch_fakes::SPEAKERS),
            "the call stays on the default of the stream that pinned it first"
        );
        backend.stop();
        assert_eq!(call_output(&fake), "");
        assert_eq!(store.0.borrow().record, None);
    }

    // covers: S471
    #[test]
    fn an_app_left_on_an_earlier_silent_endpoint_doesnt_stop_this_streams_redirect() {
        let mut backend = backend();
        with_switch(&mut backend);
        let gone = render_interface("{0.0.0.00000000}.gone-cable");
        let ghost = Previous {
            recorded: 1,
            exe: "ghost.exe".into(),
            path: String::new(),
            console: String::new(),
            multimedia: String::new(),
            target: gone.clone(),
        };
        let record = AppRecord {
            silent: gone,
            apps: vec![ghost.clone()],
            ..AppRecord::default()
        };
        let (apps, store) = with_app_outputs(&mut backend, Some(record));
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend.poll();
        assert_eq!(player_output(&apps), render_interface(switch_fakes::CABLE));
        backend.stop();
        assert_eq!(player_output(&apps), "");
        let kept = store.0.borrow().record.clone().map(|record| record.apps);
        assert_eq!(kept, Some(vec![ghost]));
    }

    // covers: S474
    #[test]
    fn the_guards_retry_puts_a_closed_app_back_once_it_opens() {
        let mut backend = backend();
        backend.quit_app(PLAYER_PID);
        let silent = render_interface(switch_fakes::CABLE);
        let record = AppRecord {
            silent: silent.clone(),
            apps: vec![Previous {
                recorded: 0,
                exe: "player.exe".into(),
                path: String::new(),
                console: String::new(),
                multimedia: String::new(),
                target: silent.clone(),
            }],
            ..AppRecord::default()
        };
        let (apps, store) = with_app_outputs(&mut backend, Some(record));
        for role in [Role::Console, Role::Multimedia] {
            apps.0.borrow_mut().put("player.exe", role, &silent);
        }
        assert!(backend.retry_recorded_apps(), "it isn't running");
        assert_eq!(player_output(&apps), silent);
        backend.add_app(PLAYER_PID, "player.exe");
        assert!(!backend.retry_recorded_apps());
        assert_eq!(player_output(&apps), "");
        assert_eq!(store.0.borrow().record, None);
    }

    // covers: S474
    #[test]
    fn the_guards_retry_takes_the_notice_so_the_next_one_wakes_it() {
        let mut backend = backend();
        with_switch(&mut backend);
        let (_, store) = with_app_outputs(&mut backend, None);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert!(store.0.borrow().record.is_some());
        backend.open_session(PLAYER_PID, SPEAKERS);
        backend.retry_recorded_apps();
        assert!(!backend.driver_mut().new_audio_sessions());
    }

    // covers: S474
    #[test]
    fn the_guard_stops_waiting_thirty_days_after_the_move_and_keeps_the_record() {
        let days_ago = |days: u64| {
            let mut backend = backend();
            backend.quit_app(PLAYER_PID);
            let moved = Previous {
                recorded: crate::audio::app_output::now_secs() - days * 24 * 60 * 60,
                exe: "player.exe".into(),
                path: String::new(),
                console: String::new(),
                multimedia: String::new(),
                target: String::new(),
            };
            let record = AppRecord {
                silent: render_interface(switch_fakes::CABLE),
                apps: vec![moved],
                ..AppRecord::default()
            };
            let (_, store) = with_app_outputs(&mut backend, Some(record));
            let waits = backend.retry_recorded_apps();
            let kept = store.0.borrow().record.is_some();
            (waits, kept)
        };
        assert_eq!(days_ago(29), (true, true));
        assert_eq!(days_ago(31), (false, true));
    }

    // covers: S474
    #[test]
    fn the_guard_stops_waiting_for_an_app_uninstalled_meanwhile() {
        let name = format!("audiosync-uninstalled-{}.exe", std::process::id());
        let file = std::env::temp_dir().join(&name);
        std::fs::write(&file, "").unwrap();
        let mut backend = backend();
        let record = AppRecord {
            silent: render_interface(switch_fakes::CABLE),
            apps: vec![Previous {
                recorded: 0,
                exe: name,
                path: file.to_string_lossy().into_owned(),
                console: String::new(),
                multimedia: String::new(),
                target: String::new(),
            }],
            ..AppRecord::default()
        };
        let (_, store) = with_app_outputs(&mut backend, Some(record));
        assert!(backend.retry_recorded_apps(), "a record with no date waits");
        std::fs::remove_file(&file).unwrap();
        assert!(!backend.retry_recorded_apps());
        assert_eq!(store.0.borrow().record, None);
    }

    // covers: S471
    #[test]
    fn a_switch_to_another_app_puts_the_first_ones_output_back() {
        let mut backend = backend();
        let (apps, store) = with_a_call_app(&mut backend);
        backend.stop();
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend.play_on(CALL_PID, SPEAKERS);
        let app = |root_pid| SourceId::App { root_pid };
        backend.start(&app(PLAYER_PID)).unwrap();
        let silent = render_interface(switch_fakes::CABLE);
        assert_eq!(player_output(&apps), silent);
        backend.driver().hold_fades(true);
        backend.start(&app(CALL_PID)).unwrap();
        backend.driver().hold_fades(false);
        backend.poll();
        assert_eq!(call_output(&apps), silent);
        assert_eq!(player_output(&apps), "", "nobody captures it now");
        backend.stop();
        assert_eq!(call_output(&apps), "");
        assert_eq!(store.0.borrow().record, None);
    }

    // covers: S471
    #[test]
    fn without_a_silent_endpoint_no_app_is_moved() {
        let mut backend = backend();
        let (apps, _) = with_app_outputs(&mut backend, None);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend.poll();
        assert_eq!(player_output(&apps), "");
    }

    // covers: S382
    #[test]
    fn with_the_default_switch_no_double_audio_notice_is_posted() {
        let mut backend = backend();
        with_switch(&mut backend);
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.list_outputs().unwrap();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.play_on(PLAYER_PID, TV);
        assert!(check_routing(&mut backend).is_empty());
    }

    // covers: S380
    #[test]
    fn an_app_is_captured_with_its_tree() {
        let mut backend = backend();
        let source = SourceId::App {
            root_pid: PLAYER_PID,
        };
        backend.start(&source).unwrap();
        assert_eq!(
            backend.driver().captures_started(),
            [CaptureTarget::Loopback(Activation {
                mode: LoopbackMode::IncludeTree,
                target_pid: PLAYER_PID,
            })]
        );
        assert_eq!(backend.running_source(), Some(source));
    }

    fn included(pids: &[u32]) -> CaptureTarget {
        CaptureTarget::Mix(
            pids.iter()
                .map(|&target_pid| Activation {
                    mode: LoopbackMode::IncludeTree,
                    target_pid,
                })
                .collect(),
        )
    }

    // covers: S242
    #[test]
    fn an_all_except_mix_takes_in_an_app_that_starts_playing_without_a_new_session() {
        let mut backend = backend();
        let source = SourceId::AppsExcept {
            executables: vec!["PLAYER.exe".to_owned()],
        };
        backend.start(&source).unwrap();
        assert_eq!(backend.driver().captures_started(), [included(&[])]);
        let outputs = playing(&backend);
        backend.add_app(3000, "video.exe");
        let events = backend.poll();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, BackendEvent::Stopped { .. })),
            "{events:?}"
        );
        assert_eq!(
            backend.driver().captures_started().len(),
            1,
            "the capture, the ring and the outputs go on"
        );
        assert_eq!(backend.driver().capture_target(), Some(included(&[3000])));
        assert_eq!(playing(&backend), outputs);
        assert_eq!(backend.running_source(), Some(source));
    }

    // covers: S242
    #[test]
    fn a_mix_tries_again_an_app_whose_stream_it_lost() {
        let mut backend = backend();
        let source = SourceId::AppsExcept {
            executables: vec!["PLAYER.exe".to_owned()],
        };
        backend.start(&source).unwrap();
        backend.add_app(3000, "video.exe");
        backend.poll();
        assert_eq!(backend.driver().capture_retargets(), 1);
        backend.driver().lose_mix_stream();
        backend.mix_checked = None;
        backend.poll();
        assert_eq!(backend.driver().capture_retargets(), 2, "asked again");
        assert_eq!(backend.driver().captures_started().len(), 1);
        backend.mix_checked = None;
        backend.poll();
        assert_eq!(
            backend.driver().capture_retargets(),
            2,
            "a mix that holds every app is left alone"
        );
    }

    // covers: S242
    #[test]
    fn an_only_these_mix_takes_in_a_second_instance_of_its_app() {
        let mut backend = backend();
        let source = SourceId::Apps {
            root_pids: vec![PLAYER_PID],
            executables: vec!["player.exe".to_owned()],
        };
        backend.start(&source).unwrap();
        assert_eq!(
            backend.driver().captures_started(),
            [included(&[PLAYER_PID])]
        );
        backend.add_app(PLAYER_PID + 1, "player.exe");
        backend.add_app(3000, "video.exe");
        backend.poll();
        assert_eq!(backend.driver().captures_started().len(), 1);
        assert_eq!(
            backend.driver().capture_target(),
            Some(included(&[PLAYER_PID, PLAYER_PID + 1]))
        );
        // Once every app of it quits, the source quit at the next follow.
        backend.quit_app(PLAYER_PID);
        backend.quit_app(PLAYER_PID + 1);
        backend.poll();
        backend.mix_checked = None;
        let events = backend.poll();
        assert!(
            events.iter().any(|event| matches!(
                event,
                BackendEvent::Stopped {
                    reason: StopReason::SourceQuit
                }
            )),
            "{events:?}"
        );
    }

    // covers: S327
    #[test]
    fn an_only_these_mix_streams_on_through_a_relaunch_of_its_app() {
        let mut backend = backend();
        let source = SourceId::Apps {
            root_pids: vec![PLAYER_PID],
            executables: vec!["player.exe".to_owned()],
        };
        backend.start(&source).unwrap();
        // A relaunch to update: the process quits and a new one starts.
        backend.quit_app(PLAYER_PID);
        backend.add_app(PLAYER_PID + 1, "player.exe");
        let mut events = backend.poll();
        backend.mix_checked = None;
        events.extend(backend.poll());
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, BackendEvent::Stopped { .. })),
            "{events:?}"
        );
        assert_eq!(backend.driver().captures_started().len(), 1);
        assert_eq!(
            backend.driver().capture_target(),
            Some(included(&[PLAYER_PID + 1]))
        );
    }

    // covers: S380
    #[test]
    fn an_only_these_mix_leaves_out_another_app_that_took_a_quit_apps_process_id() {
        const BROWSER_PID: u32 = PLAYER_PID + 10;
        let mut backend = backend();
        backend.add_app(BROWSER_PID, "browser.exe");
        backend
            .start(&SourceId::Apps {
                root_pids: vec![PLAYER_PID, BROWSER_PID],
                executables: vec!["player.exe".to_owned(), "browser.exe".to_owned()],
            })
            .unwrap();
        backend.quit_app(BROWSER_PID);
        backend.add_app(BROWSER_PID, "chat.exe");
        backend.mix_checked = None;
        backend.poll();
        assert_eq!(
            backend.driver().capture_target(),
            Some(included(&[PLAYER_PID]))
        );
    }

    // covers: S327
    #[test]
    fn an_only_these_mix_quits_when_only_another_app_on_its_apps_process_id_runs() {
        let mut backend = backend();
        backend.refuse_watch(PLAYER_PID);
        backend
            .start(&SourceId::Apps {
                root_pids: vec![PLAYER_PID],
                executables: vec!["PLAYER.exe".to_owned()],
            })
            .unwrap();
        backend.quit_app(PLAYER_PID);
        backend.add_app(PLAYER_PID, "chat.exe");
        backend.mix_checked = None;
        let mut events = backend.poll();
        backend.mix_checked = None;
        events.extend(backend.poll());
        assert!(
            events.iter().any(|event| matches!(
                event,
                BackendEvent::Stopped {
                    reason: StopReason::SourceQuit
                }
            )),
            "{events:?}"
        );
    }

    // covers: S380
    #[test]
    fn audiosync_itself_is_never_captured() {
        let mut backend = backend();
        let result = backend.start(&SourceId::App {
            root_pid: MOCK_OWN_PID,
        });
        assert_eq!(result, Err(BackendError::OwnProcess));
        assert!(backend.driver().captures_started().is_empty());
        assert_eq!(backend.running_source(), None);
        assert!(playing(&backend).is_empty());
    }

    // covers: S121
    #[test]
    fn an_app_that_quit_before_the_start_is_gone() {
        let mut backend = backend();
        backend.quit_app(PLAYER_PID);
        let result = backend.start(&SourceId::App {
            root_pid: PLAYER_PID,
        });
        assert_eq!(result, Err(BackendError::SourceGone));
        assert_eq!(backend.running_source(), None);
    }

    // covers: S161
    #[test]
    fn a_start_plays_every_enabled_connected_output() {
        let mut backend = backend();
        backend.connect_output("tv", "TV");
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(backend.driver().renderers_started(), [HEADPHONES, SPEAKERS]);
    }

    // covers: S6 (the Windows host; the capture feeds AudioSync's own AirPlay sender, not a FIFO)
    #[test]
    fn one_capture_writes_one_equalized_ring_that_each_output_on_reads() {
        let mut backend = backend();
        backend.connect_output("tv", "TV");
        let fake = FakeAirPlay::new();
        let clock = SenderClock::new(Instant::now());
        let (_stream, input) = Stream::new(StreamConfig::default(), clock, Instant::now());
        backend.set_airplay(fake.link(), Some(FeedSlot::new(input)));
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        fake.appear(&kitchen);
        backend.poll();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.set_equalizer(EqSettings {
            enabled: true,
            preamp_db: 6.0,
            ..EqSettings::default()
        });

        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(backend.driver().captures_started().len(), 1);
        assert!(backend.driver().capture_feeds_airplay());
        let ring = backend.driver().capture_ring().expect("the capture runs");
        let rings = backend.driver().renderer_rings();
        let ids: Vec<&str> = rings.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, [HEADPHONES, SPEAKERS], "the TV is off");
        assert!(
            rings.iter().all(|(_, read)| Arc::ptr_eq(read, &ring)),
            "every output reads the capture's ring"
        );

        // Past the 10 ms on ramp (S28) and the limiter's 2 ms delay (S26).
        backend.feed_capture_level(960, 0.25);
        let before = ring.frames_written();
        let raised = 0.25 * 10f32.powf(6.0 / 20.0);
        let written = backend.feed_capture_level(4, 0.25);
        assert!(
            written.iter().all(|s| (s - raised).abs() < 1e-4),
            "equalized on the way into the ring: {written:?}"
        );
        assert_eq!(ring.frames_written(), before + 4);
    }

    // covers: S121
    #[test]
    fn a_capture_that_cant_start_starts_nothing() {
        let mut backend = backend();
        backend.refuse_captures(Some(BackendError::System {
            call: "IAudioClient::Initialize",
            code: -1,
        }));
        assert!(backend.start(&SourceId::WholeSystem).is_err());
        assert_eq!(backend.running_source(), None);
        assert!(backend.driver().renderers_started().is_empty());
    }

    // covers: S119, S161
    #[test]
    fn outputs_turned_on_and_off_while_playing_follow_at_once() {
        let mut backend = backend();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(playing(&backend), [SPEAKERS]);
        backend.set_output_enabled(HEADPHONES, true).unwrap();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        backend.set_output_enabled(SPEAKERS, false).unwrap();
        assert_eq!(playing(&backend), [HEADPHONES]);
    }

    // covers: S186
    #[test]
    fn a_stop_ends_every_output_after_asking_them_to_fade_out() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.stop();
        assert!(playing(&backend).is_empty());
        assert_eq!(backend.running_source(), None);
        assert_eq!(backend.driver().renderers_faded(), 2);
    }

    // covers: S114, S121
    #[test]
    fn a_failed_start_leaves_nothing_running_and_every_feed_free() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        let clock = SenderClock::new(Instant::now());
        let (_stream, input) = Stream::new(StreamConfig::default(), clock, Instant::now());
        let feed = FeedSlot::new(input);
        backend.set_airplay(fake.link(), Some(feed.clone()));
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let id = id_of(&kitchen);
        fake.appear(&kitchen);
        backend.poll();
        backend.set_airplay_enabled(&id, true).unwrap();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        let cast_free =
            |backend: &MockBackend| backend.cast.as_ref().is_some_and(CastSpeakers::is_free);

        backend.refuse_captures(Some(BackendError::DeviceGone));
        assert_eq!(
            backend.start(&SourceId::WholeSystem),
            Err(BackendError::DeviceGone)
        );
        assert_eq!(backend.running_source(), None);
        assert!(!backend.driver().capture_running());
        assert!(backend.driver().renderers_started().is_empty());
        assert!(feed.is_free(), "the AirPlay feed is back in its slot");
        assert!(cast_free(&backend), "the Cast tap is back in its slot");
        assert!(fake.take_calls().is_empty(), "no AirPlay speaker joined");
        assert!(cast.state().started.is_empty(), "no Cast session started");

        // A source change where neither the new source nor the old one can
        // start leaves the same state behind, network speakers included.
        backend.refuse_captures(None);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(backend.driver().capture_feeds_airplay());
        assert_eq!(cast.state().started.len(), 1, "the Cast speaker joined");
        assert_eq!(cast.state().stops, 0);
        fake.take_calls();
        backend.refuse_captures(Some(BackendError::DeviceGone));
        assert!(
            backend
                .start(&SourceId::App {
                    root_pid: PLAYER_PID,
                })
                .is_err()
        );
        assert_eq!(backend.running_source(), None);
        assert!(!backend.driver().capture_running());
        assert_eq!(backend.driver().renderers_running(), 0);
        assert!(feed.is_free(), "the AirPlay feed is back in its slot");
        assert!(cast_free(&backend), "the Cast tap is back in its slot");
        assert_eq!(
            fake.take_calls(),
            [Call::Remove(id.clone()), Call::Latency(4_410)],
            "the AirPlay speaker left the stream"
        );
        assert_eq!(cast.state().stops, 1, "the Cast speaker left the stream");
        assert!(
            backend.feed_capture_level(4, 0.25).is_empty(),
            "the old capture's ring writer was let go"
        );

        backend.refuse_captures(None);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(backend.driver().capture_feeds_airplay());
        assert!(backend.driver().capture_feeds_cast());
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S115
    #[test]
    fn a_second_stop_is_safe_and_no_capture_runs_once_a_stop_finished() {
        let mut backend = backend();
        backend.stop();
        assert_eq!(backend.driver().capture_attempts(), 0);
        assert_eq!(backend.driver().renderers_faded(), 0);

        backend.start(&SourceId::WholeSystem).unwrap();
        backend.driver().hold_fades(true);
        backend.stop();
        backend.stop();
        assert_eq!(
            backend.driver().renderers_faded(),
            2,
            "each output is asked to fade once"
        );
        assert!(
            backend.driver().capture_running(),
            "a second stop doesn't cut the fades short"
        );
        assert_eq!(
            backend.feed_capture_level(4, 0.25).len(),
            8,
            "the fades play on frames still being captured"
        );
        backend.driver().hold_fades(false);
        backend.poll();
        assert!(!backend.driver().capture_running());
        assert!(
            backend.feed_capture_level(4, 0.25).is_empty(),
            "no capture callback writes once the stop finished"
        );
        assert_eq!(backend.driver().renderers_running(), 0);
        assert!(playing(&backend).is_empty());
        assert_eq!(backend.running_source(), None);

        backend.stop();
        assert!(backend.feed_capture_level(4, 0.25).is_empty());
        let events = backend.poll();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, BackendEvent::Stopped { .. })),
            "{events:?}"
        );
        assert!(!backend.driver().capture_running());
        assert_eq!(backend.driver().renderers_faded(), 2);
        assert_eq!(backend.driver().captures_started().len(), 1);

        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert!(backend.driver().capture_running());
    }

    // covers: S351, S186
    #[test]
    fn a_shut_down_fades_every_output_and_the_airplay_input_once_within_the_fade_cap() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        use audiosync_core::policy::session::QUIT_BUDGET;
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        let clock = SenderClock::new(Instant::now());
        let (_stream, input) = Stream::new(StreamConfig::default(), clock, Instant::now());
        let feed = FeedSlot::new(input);
        backend.set_airplay(fake.link(), Some(feed.clone()));
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        fake.appear(&kitchen);
        backend.poll();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(!feed.fading_out());
        backend.driver().hold_fades(true);

        let asked = Instant::now();
        backend.shut_down();
        let took = asked.elapsed();
        assert_eq!(backend.driver().renderers_faded(), 2, "every output");
        assert!(feed.fading_out(), "the AirPlay input");
        assert!(
            (STOP_FADE_CAP..Duration::from_secs_f64(QUIT_BUDGET)).contains(&took),
            "held fades are waited for up to the cap, within Quit's budget: {took:?}"
        );
        assert!(!backend.driver().capture_running());
        assert_eq!(backend.driver().renderers_running(), 0);

        backend.driver().hold_fades(false);
        backend.shut_down();
        assert_eq!(backend.driver().renderers_faded(), 2);
        drop(backend);
        assert_eq!(cast.state().shutdowns, 1, "the steps ran once");
    }

    // covers: S114
    #[test]
    fn a_start_that_fails_before_its_capture_never_tries_one_and_holds_no_feed() {
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        let clock = SenderClock::new(Instant::now());
        let (_stream, input) = Stream::new(StreamConfig::default(), clock, Instant::now());
        let feed = FeedSlot::new(input);
        backend.set_airplay(fake.link(), Some(feed.clone()));

        assert_eq!(
            backend.start(&SourceId::App { root_pid: 9999 }),
            Err(BackendError::SourceGone)
        );
        assert_eq!(backend.driver().capture_attempts(), 0);
        assert_eq!(backend.running_source(), None);
        assert!(!backend.driver().capture_running());
        assert!(backend.driver().renderers_started().is_empty());
        assert!(feed.is_free(), "the AirPlay feed was never leased");
        assert!(backend.feed_capture_level(4, 0.25).is_empty());

        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(backend.driver().capture_feeds_airplay());
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S114
    #[test]
    fn each_start_captures_into_a_fresh_ring_through_an_equalizer_already_set() {
        let mut backend = backend();
        backend.connect_input("mic", "Microphone", "USB");
        let source = SourceId::Input {
            endpoint_id: "mic".to_owned(),
        };
        backend.start(&source).unwrap();
        backend.feed_capture_level(4, 0.5);
        backend.stop();
        backend.set_equalizer(EqSettings {
            enabled: true,
            preamp_db: 6.0,
            ..EqSettings::default()
        });

        backend.start(&source).unwrap();
        assert_eq!(
            backend.input_peak(),
            Some(0.0),
            "nothing of the last session is left in the ring"
        );
        let raised = 0.25 * 10f32.powf(6.0 / 20.0);
        // Past the 10 ms on ramp (S28) and the limiter's 2 ms delay (S26).
        backend.feed_capture_level(960, 0.25);
        let first = backend.feed_capture_level(4, 0.25);
        assert!(
            first.iter().all(|s| (s - raised).abs() < 1e-4),
            "captured audio is equalized: {first:?}"
        );
        let peak = backend.input_peak().unwrap();
        assert!((peak - raised).abs() < 1e-4, "{peak}");
    }

    /// How long a call on the UI thread may take without counting as a wait:
    /// half the fade cap, so a preempted runner thread passes and a call that
    /// waits out the cap still fails.
    const NO_WAIT: Duration = Duration::from_millis(STOP_FADE_CAP.as_millis() as u64 / 2);

    // covers: S185
    #[test]
    fn a_speaker_switched_off_fades_out_before_its_stream_stops() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.driver().hold_fades(true);
        let asked = Instant::now();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        assert!(asked.elapsed() < NO_WAIT, "the UI thread doesn't wait");
        assert_eq!(playing(&backend), [SPEAKERS]);
        assert_eq!(backend.driver().renderers_faded(), 1, "asked to fade out");
        assert_eq!(
            backend.driver().renderers_running(),
            2,
            "its stream runs while it fades"
        );
        backend.poll();
        assert_eq!(backend.driver().renderers_running(), 2);
        backend.driver().hold_fades(false);
        backend.poll();
        assert_eq!(
            backend.driver().renderers_running(),
            1,
            "stopped once it faded"
        );
    }

    // covers: S186
    #[test]
    fn a_stop_waits_for_every_output_to_fade_and_never_more_than_500_ms() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.driver().hold_fades(true);
        let asked = Instant::now();
        backend.stop();
        assert!(asked.elapsed() < NO_WAIT, "the UI thread doesn't wait");
        assert_eq!(backend.running_source(), None);
        assert_eq!(
            backend.driver().renderers_faded(),
            2,
            "every output is asked at once"
        );
        assert!(
            backend.driver().capture_running(),
            "the capture runs while they fade"
        );
        assert_eq!(backend.driver().renderers_running(), 2);
        backend.poll();
        assert!(backend.driver().capture_running());
        // Once every output has faded, the next poll stops them and then
        // the capture.
        backend.driver().hold_fades(false);
        backend.poll();
        assert!(!backend.driver().capture_running());
        assert_eq!(backend.driver().renderers_running(), 0);

        // Outputs that never fade are stopped anyway once 500 ms have passed.
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.driver().hold_fades(true);
        backend.stop();
        backend.poll();
        assert!(backend.driver().capture_running());
        thread::sleep(STOP_FADE_CAP + Duration::from_millis(20));
        backend.poll();
        assert!(!backend.driver().capture_running());
        assert_eq!(backend.driver().renderers_running(), 0);

        // A source change is a stop and a start: the new capture waits for
        // the old outputs' fades, never more than 500 ms, and the UI thread
        // doesn't wait for it.
        backend.start(&SourceId::WholeSystem).unwrap();
        let asked = Instant::now();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert!(asked.elapsed() < NO_WAIT, "the UI thread doesn't wait");
        assert_eq!(backend.driver().captures_started().len(), 3);
        thread::sleep(STOP_FADE_CAP + Duration::from_millis(20));
        backend.poll();
        assert_eq!(backend.driver().captures_started().len(), 4);
        assert_eq!(
            backend.driver().renderers_running(),
            2,
            "only the new outputs"
        );
        backend.driver().hold_fades(false);
    }

    // covers: S186
    #[test]
    fn a_source_change_fades_the_airplay_input_out_on_the_old_capture_and_in_on_the_new() {
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        let clock = SenderClock::new(Instant::now());
        let (_stream, input) = Stream::new(StreamConfig::default(), clock, Instant::now());
        let feed = FeedSlot::new(input);
        backend.set_airplay(fake.link(), Some(feed.clone()));
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        fake.appear(&kitchen);
        backend.poll();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(!feed.fading_out());

        backend.driver().hold_fades(true);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert!(feed.fading_out(), "the old source fades out");
        assert!(
            backend.driver().capture_feeds_airplay() && !feed.is_free(),
            "on the old capture, which still feeds it"
        );
        backend.driver().hold_fades(false);
        backend.poll();
        assert_eq!(backend.driver().captures_started().len(), 2);
        assert!(backend.driver().capture_feeds_airplay());
        assert!(
            !feed.fading_out(),
            "the new capture's lease starts its fade-in from silence"
        );
    }

    // C141, S482: with nothing playing the Cast sender is told Quiet, and a
    // session that ended as Quiet leaves the speaker waiting for sound,
    // with no new start.
    #[test]
    fn a_quiet_cast_outage_leaves_the_speaker_waiting_for_sound() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN, id};
        use audiosync_cast::error::LaunchError;
        use audiosync_cast::host::{AttemptId, HostEvent};
        use audiosync_cast::session::{SessionEnd, SessionError};
        use audiosync_core::policy::on_demand::Status;
        let mut backend = backend();
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        assert!(cast.state().quiet);
        let attempt = cast.state().next;
        cast.report(HostEvent::Ended {
            attempt: AttemptId(attempt),
            device: id(KITCHEN),
            end: SessionEnd::Failed(SessionError::Launch(LaunchError::Quiet)),
        });
        backend.poll();
        backend.poll();
        let status = backend.on_demand.status(&KITCHEN.to_owned());
        assert!(matches!(status, Some(Status::Waiting { .. })), "{status:?}");
        assert_eq!(cast.state().started.len(), 1, "not relaunched");
    }

    // covers: S482
    #[test]
    fn a_speaker_waiting_for_sound_is_reported_taken_until_its_switch_goes_off() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN, id};
        use audiosync_cast::error::LaunchError;
        use audiosync_cast::host::{AttemptId, HostEvent};
        use audiosync_cast::session::{SessionEnd, SessionError};
        let taken_reports = |events: Vec<BackendEvent>| -> Vec<BTreeSet<String>> {
            events
                .into_iter()
                .filter_map(|event| match event {
                    BackendEvent::SpeakersTaken { ids } => Some(ids),
                    _ => None,
                })
                .collect()
        };
        let mut backend = backend();
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(taken_reports(backend.poll()).is_empty());
        let attempt = cast.state().next;
        cast.report(HostEvent::Ended {
            attempt: AttemptId(attempt),
            device: id(KITCHEN),
            end: SessionEnd::Failed(SessionError::Launch(LaunchError::Quiet)),
        });
        let mut reports = taken_reports(backend.poll());
        reports.extend(taken_reports(backend.poll()));
        assert_eq!(reports, [BTreeSet::from([KITCHEN.to_owned()])]);
        assert!(taken_reports(backend.poll()).is_empty(), "told once");
        backend.set_cast_enabled(KITCHEN, false).unwrap();
        assert_eq!(taken_reports(backend.poll()), [BTreeSet::new()]);
    }

    // As on the Mac, starting a stream alone does not take a speaker back from
    // the other device: fresh lasting sound or its switch does (S482).
    // covers: S482
    #[test]
    fn a_new_stream_without_sound_leaves_a_taken_speaker_with_the_other_device() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN, id};
        use audiosync_cast::error::LaunchError;
        use audiosync_cast::host::{AttemptId, HostEvent};
        use audiosync_cast::session::{SessionEnd, SessionError};
        let mut backend = backend();
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let attempt = cast.state().next;
        cast.report(HostEvent::Ended {
            attempt: AttemptId(attempt),
            device: id(KITCHEN),
            end: SessionEnd::Failed(SessionError::Launch(LaunchError::Quiet)),
        });
        backend.poll();
        backend.poll();
        assert!(!backend.on_demand_taken.is_empty());
        backend.stop();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        assert!(!backend.on_demand_taken.is_empty());
        assert_ne!(
            backend.on_demand.status(&KITCHEN.to_owned()),
            Some(Status::Active)
        );
    }

    // covers: S186, S189
    #[test]
    fn with_only_a_cast_speaker_a_source_change_keeps_the_old_capture_until_its_tap_faded() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        let mut backend = backend();
        backend.set_output_enabled(SPEAKERS, false).unwrap();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert_eq!(
            backend.driver().captures_started().len(),
            1,
            "the old capture feeds the fade-out"
        );
        assert!(backend.driver().capture_feeds_cast());
        thread::sleep(FEED_FADE);
        backend.poll();
        assert_eq!(backend.driver().captures_started().len(), 2);
        assert!(backend.driver().capture_feeds_cast());
    }

    // covers: S186, S189
    #[test]
    fn a_source_change_after_every_output_ended_keeps_the_old_capture_until_the_cast_tap_faded() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        let mut backend = backend();
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.end_renderer(HEADPHONES);
        backend.end_renderer(SPEAKERS);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert_eq!(
            backend.driver().captures_started().len(),
            1,
            "an ended output plays no fade the tap could ride on"
        );
        thread::sleep(FEED_FADE);
        backend.poll();
        assert_eq!(backend.driver().captures_started().len(), 2);
    }

    // covers: S186, S189
    #[test]
    fn with_only_an_airplay_speaker_a_source_change_keeps_the_old_capture_until_its_feed_faded() {
        let mut backend = backend();
        backend.set_output_enabled(SPEAKERS, false).unwrap();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        let fake = FakeAirPlay::new();
        let clock = SenderClock::new(Instant::now());
        let (_stream, input) = Stream::new(StreamConfig::default(), clock, Instant::now());
        let feed = FeedSlot::new(input);
        backend.set_airplay(fake.link(), Some(feed.clone()));
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        fake.appear(&kitchen);
        backend.poll();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert_eq!(
            backend.driver().captures_started().len(),
            1,
            "the old capture feeds the fade-out"
        );
        assert!(feed.fading_out() && !feed.is_free());
        thread::sleep(FEED_FADE);
        backend.poll();
        assert_eq!(backend.driver().captures_started().len(), 2);
        assert!(backend.driver().capture_feeds_airplay());
    }

    // covers: S189
    #[test]
    fn a_source_change_fades_the_cast_tap_out_on_the_old_capture_and_in_on_the_new() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        let fade = audiosync_core::fade::fade_frames(SESSION_RATE);
        let mut backend = backend();
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        let heard = |backend: &mut MockBackend| -> Vec<i16> {
            backend.feed_cast(2 * fade, 0.5);
            let mut bytes = Vec::new();
            cast.state().readers[0].read_into(&mut bytes, 2 * fade);
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|frame| i16::from_le_bytes([frame[0], frame[1]]))
                .collect()
        };
        let largest_step = |samples: &[i16]| {
            samples
                .windows(2)
                .map(|pair| (i32::from(pair[1]) - i32::from(pair[0])).abs())
                .max()
                .unwrap_or(0)
        };
        let first = heard(&mut backend);
        let full = i32::from(first[2 * fade - 1]);
        assert!(full > 10_000, "{full}");
        // S191 (b): no step above A × g × π / (2F), plus rounding.
        let bound = full as f64 * std::f64::consts::PI / (2.0 * fade as f64) + 2.0;
        assert_eq!(first[0], 0, "the first capture fades in from silence");
        assert!(f64::from(largest_step(&first)) <= bound);

        backend.driver().hold_fades(true);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        let last = heard(&mut backend);
        assert!(
            last[fade..].iter().all(|sample| *sample == 0),
            "the old capture fades out to silence"
        );
        assert!(f64::from(largest_step(&last)) <= bound);

        backend.driver().hold_fades(false);
        backend.poll();
        assert!(backend.driver().capture_feeds_cast());
        let next = heard(&mut backend);
        assert_eq!(next[0], 0, "the new capture fades in from silence");
        assert!(i32::from(next[2 * fade - 1]) > 10_000, "up to full level");
        assert!(f64::from(largest_step(&next)) <= bound);
    }

    // covers: S186
    #[test]
    fn a_source_change_starts_the_new_capture_at_a_poll_once_the_old_outputs_faded() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.driver().hold_fades(true);
        let app = SourceId::App {
            root_pid: PLAYER_PID,
        };
        let asked = Instant::now();
        backend.start(&app).unwrap();
        assert!(asked.elapsed() < NO_WAIT, "the UI thread doesn't wait");
        assert_eq!(backend.running_source(), Some(app.clone()));
        assert_eq!(
            backend.driver().captures_started().len(),
            1,
            "the new capture waits"
        );
        assert!(
            backend.driver().capture_running(),
            "the old capture runs while its outputs fade"
        );
        backend.poll();
        assert_eq!(backend.driver().captures_started().len(), 1);
        backend.driver().hold_fades(false);
        backend.poll();
        assert_eq!(backend.driver().captures_started().len(), 2);
        assert_eq!(backend.driver().renderers_running(), 2);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(backend.running_source(), Some(app.clone()));

        // A source that can't be captured gives way at once to the one that
        // played, which starts once the old outputs faded (S141); another
        // pick during that fade that fails at the poll gives way to it too.
        backend.driver().hold_fades(true);
        backend.start(&SourceId::App { root_pid: 4321 }).unwrap();
        assert_eq!(backend.running_source(), Some(app.clone()));
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.refuse_next_capture(BackendError::DeviceGone);
        backend.driver().hold_fades(false);
        let events = backend.poll();
        assert!(events.contains(&BackendEvent::SwitchFailed {
            error: BackendError::SourceGone,
        }));
        assert!(events.contains(&BackendEvent::SwitchFailed {
            error: BackendError::DeviceGone,
        }));
        assert_eq!(backend.running_source(), Some(app.clone()));
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);

        // Only when the old source can't start again either does streaming
        // stop, with the new one's reason.
        backend.driver().hold_fades(true);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.refuse_captures(Some(BackendError::DeviceGone));
        backend.driver().hold_fades(false);
        let events = backend.poll();
        assert!(events.contains(&BackendEvent::Stopped {
            reason: StopReason::CaptureFailed(BackendError::DeviceGone),
        }));
        assert_eq!(backend.running_source(), None);

        // A stop while the start waits forgets it.
        backend.refuse_captures(None);
        backend.start(&app).unwrap();
        backend.driver().hold_fades(true);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.stop();
        assert_eq!(backend.running_source(), None);
        backend.driver().hold_fades(false);
        backend.poll();
        assert_eq!(backend.running_source(), None);
        assert_eq!(backend.driver().renderers_running(), 0);
    }

    // covers: S186
    #[test]
    fn removing_several_outputs_asks_all_to_fade_then_waits_once() {
        let mut backend = backend();
        backend.connect_output(USB_OUTPUT, "USB DAC");
        backend.set_output_enabled(USB_OUTPUT, true).unwrap();
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(backend.driver().renderers_running(), 3);
        backend.driver().hold_fades(true);
        let asked = Instant::now();
        backend.set_output_enabled(SPEAKERS, false).unwrap();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        assert!(asked.elapsed() < NO_WAIT, "the UI thread doesn't wait");
        assert_eq!(
            backend.driver().renderers_faded(),
            2,
            "both asked before either stopped"
        );
        assert_eq!(backend.driver().renderers_running(), 3);
        assert_eq!(playing(&backend), [USB_OUTPUT]);
        backend.driver().hold_fades(false);
        backend.poll();
        assert_eq!(backend.driver().renderers_running(), 1);
    }

    // covers: S71, S176
    #[test]
    fn each_output_plays_at_its_own_delay_and_volume() {
        let mut backend = backend();
        backend.set_output_delay(SPEAKERS, 120.0);
        backend.set_output_volume(SPEAKERS, 50.0);
        backend.set_output_delay(HEADPHONES, 0.0);
        backend.set_output_volume(HEADPHONES, 100.0);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(
            backend.playing_params(SPEAKERS),
            Some(OutputParams {
                delay_frames: 5_760,
                gain: 0.125,
            })
        );
        assert_eq!(
            backend.playing_params(HEADPHONES),
            Some(OutputParams {
                delay_frames: 0,
                gain: 1.0,
            })
        );
    }

    // covers: S26, S71
    #[test]
    fn the_equalizer_leaves_an_outputs_gain_as_it_is() {
        let mut backend = backend();
        backend.set_output_volume(SPEAKERS, 50.0);
        backend.set_output_volume(HEADPHONES, 100.0);
        backend.start(&SourceId::WholeSystem).unwrap();
        let gains_db = [5.0, 4.0, 1.0, 0.0, -2.0, 1.0, 0.0, 1.0, 4.0, 5.0];
        let on = EqSettings {
            enabled: true,
            preamp_db: 0.5,
            gains_db,
        };
        backend.set_equalizer(on);
        let gain = |backend: &MockBackend, id| backend.playing_params(id).unwrap().gain;
        assert_eq!(gain(&backend, SPEAKERS), 0.125);
        assert_eq!(gain(&backend, HEADPHONES), 1.0);
    }

    // covers: S26, S413
    #[test]
    fn the_airplay_stream_gain_is_the_master_alone_with_the_equalizer_on() {
        let mut backend = backend();
        let gains_db = [5.0, 4.0, 1.0, 0.0, -2.0, 1.0, 0.0, 1.0, 4.0, 5.0];
        let on = EqSettings {
            enabled: true,
            preamp_db: 0.5,
            gains_db,
        };
        backend.set_equalizer(on);
        backend.set_master_volume(50.0);
        let fake = FakeAirPlay::new();
        backend.set_airplay(fake.link(), None);
        let last_gain = |fake: &FakeAirPlay| {
            let calls = fake.take_calls();
            calls.iter().rev().find_map(|call| match call {
                Call::MasterGain(gain) => Some(*gain),
                _ => None,
            })
        };
        assert_eq!(last_gain(&fake), Some(0.125), "a new sender gets the gain");
        backend.set_master_volume(100.0);
        assert_eq!(last_gain(&fake), Some(1.0));
    }

    // covers: S26, S415
    #[test]
    fn the_cast_stream_plays_as_loud_with_the_equalizer_on_as_off() {
        use crate::audio::cast::CastLease;
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        /// The first sample of a block read after a block of 0.5 went in.
        fn level(fake: &FakeCast, lease: &mut CastLease) -> f64 {
            lease.push(&[0.5; 64], 32);
            let mut bytes = Vec::new();
            fake.state().readers[0].read_into(&mut bytes, 32);
            f64::from(i16::from_le_bytes([bytes[0], bytes[1]]))
        }
        let mut backend = backend();
        let gains_db = [5.0, 4.0, 1.0, 0.0, -2.0, 1.0, 0.0, 1.0, 4.0, 5.0];
        let on = EqSettings {
            enabled: true,
            preamp_db: 0.5,
            gains_db,
        };
        let off = EqSettings {
            enabled: false,
            ..on
        };
        backend.set_equalizer(on);
        backend.set_master_volume(50.0);
        let fake = FakeCast::default();
        fake.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(fake.link());
        let cast = backend.cast.as_mut().expect("the Cast speakers");
        cast.poll();
        let mut lease = cast.lease().expect("the tap");
        cast.set_streaming(true);
        cast.set_enabled(KITCHEN, true).unwrap();
        // Past the lease's fade-in (S189).
        let fade = audiosync_core::fade::fade_frames(SESSION_RATE);
        lease.push(&vec![0.5; 2 * fade], fade);
        fake.state().readers[0].read_into(&mut Vec::new(), fade);
        let with_eq = level(&fake, &mut lease);
        backend.set_equalizer(off);
        level(&fake, &mut lease);
        assert_eq!(level(&fake, &mut lease), with_eq);
    }

    // covers: S232
    #[test]
    fn a_calibration_lets_one_output_be_heard_and_then_all_again() {
        let mut backend = backend();
        backend.set_output_volume(SPEAKERS, 50.0);
        backend.start(&SourceId::WholeSystem).unwrap();
        let gain = |backend: &MockBackend, id| backend.playing_params(id).unwrap().gain;
        backend.set_calibration_solo(Some(SPEAKERS));
        assert_eq!(gain(&backend, SPEAKERS), 0.125);
        assert_eq!(gain(&backend, HEADPHONES), 0.0);
        backend.set_output_volume(HEADPHONES, 80.0);
        assert_eq!(
            gain(&backend, HEADPHONES),
            0.0,
            "a volume change keeps it silent"
        );
        backend.set_calibration_solo(None);
        assert_eq!(gain(&backend, SPEAKERS), 0.125);
        assert!(gain(&backend, HEADPHONES) > 0.0);
    }

    // covers: S232
    #[test]
    fn a_calibration_sees_a_restarted_session_as_another() {
        let mut backend = backend();
        assert_eq!(backend.calibration_engine().session, None);
        backend.start(&SourceId::WholeSystem).unwrap();
        let first = backend.calibration_engine();
        assert!(first.session.is_some());
        assert_eq!(first.playing.len(), 2);
        assert_eq!(first.hold_backs_ms.len(), 2);
        backend.stop();
        poll_quietly(&mut backend, 3);
        backend.start(&SourceId::WholeSystem).unwrap();
        poll_quietly(&mut backend, 3);
        assert_ne!(backend.calibration_engine().session, first.session);
    }

    // covers: S71, S175, S177
    #[test]
    fn delay_and_volume_changes_apply_live() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_output_delay(SPEAKERS, 250.0);
        backend.set_output_volume(SPEAKERS, 50.0);
        backend.set_master_volume(50.0);
        assert_eq!(
            backend.playing_params(SPEAKERS),
            Some(OutputParams {
                delay_frames: 12_000,
                gain: 0.015_625,
            })
        );
        backend.set_output_delay(SPEAKERS, f64::NAN);
        assert_eq!(
            backend.playing_params(SPEAKERS).unwrap().delay_frames,
            12_000
        );
        assert_eq!(backend.master_volume(), 50.0);
    }

    // covers: S137, S138 (a lost output is handled as an unplug)
    #[test]
    fn a_device_removed_and_added_again_plays_again_with_its_settings() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(backend.poll().is_empty());

        backend.disconnect_output(HEADPHONES);
        let events = backend.poll();
        assert!(events.contains(&BackendEvent::OutputLost {
            id: HEADPHONES.to_owned(),
        }));
        assert!(events.contains(&BackendEvent::OutputsChanged));
        assert_eq!(playing(&backend), [SPEAKERS]);
        assert!(backend.policy().settings(HEADPHONES).enabled, "it stays on");

        // Changed while away: applies when it's back.
        backend.set_output_delay(HEADPHONES, 300.0);
        assert!(backend.poll().is_empty());

        backend.connect_output(HEADPHONES, "Headphones");
        assert_eq!(
            backend.poll(),
            [
                BackendEvent::OutputsChanged,
                BackendEvent::OutputPlaysAgain {
                    id: HEADPHONES.to_owned(),
                },
            ]
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(
            backend.playing_params(HEADPHONES).unwrap().delay_frames,
            14_400
        );
    }

    // covers: S138
    #[test]
    fn a_headset_back_at_another_rate_plays_in_it_with_the_delay_it_had() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_output_delay(HEADPHONES, 300.0);
        let before = backend.playing_params(HEADPHONES).unwrap();

        backend.disconnect_output(HEADPHONES);
        backend.poll();
        // Back in its hands-free profile.
        let hands_free = RenderFormat {
            rate: 16_000,
            ..crate::audio::mock::MOCK_STREAM.format
        };
        backend.change_output_format(HEADPHONES, hands_free);
        backend.connect_output(HEADPHONES, "Headphones");
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(backend.playing_format(HEADPHONES), Some(hands_free));
        assert_eq!(backend.playing_params(HEADPHONES), Some(before));
    }

    // covers: S68, S137
    #[test]
    fn an_unplugged_output_whose_stream_never_notices_is_lost_and_comes_back() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();

        // Its renderer never ends by itself: the device list tells.
        backend.disconnect_output_unnoticed(HEADPHONES);
        let events = backend.poll();
        assert!(events.contains(&BackendEvent::OutputLost {
            id: HEADPHONES.to_owned(),
        }));
        assert!(events.contains(&BackendEvent::OutputsChanged));
        assert_eq!(playing(&backend), [SPEAKERS]);
        assert_eq!(
            backend.driver().renderers_running(),
            1,
            "its renderer stopped"
        );
        assert_eq!(
            backend.driver().renderers_faded(),
            0,
            "at once: a device that is gone has nothing to fade (S185)"
        );
        assert!(backend.policy().settings(HEADPHONES).enabled, "it stays on");
        assert!(backend.poll().is_empty(), "reported once");

        backend.connect_output(HEADPHONES, "Headphones");
        assert_eq!(
            backend.poll(),
            [
                BackendEvent::OutputsChanged,
                BackendEvent::OutputPlaysAgain {
                    id: HEADPHONES.to_owned(),
                },
            ]
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(
            backend.driver().renderers_started(),
            [HEADPHONES, SPEAKERS, HEADPHONES],
            "started again"
        );
    }

    // covers: S68
    #[test]
    fn an_output_the_ui_saw_disappear_is_lost_at_the_next_poll() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.disconnect_output_unnoticed(HEADPHONES);
        let outputs = backend.list_outputs().unwrap();
        assert!(outputs.iter().all(|output| output.id != HEADPHONES));
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputLost {
                id: HEADPHONES.to_owned(),
            }]
        );
        assert_eq!(playing(&backend), [SPEAKERS]);
    }

    // covers: S331, S68
    #[test]
    fn an_output_lost_while_still_listed_is_lost_again_once_the_listing_drops_it() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        // Its stream dies first, and opening it again fails as if the device
        // were gone, while Windows still lists it.
        backend.end_renderer(HEADPHONES);
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceGone));
        let lost = BackendEvent::OutputLost {
            id: HEADPHONES.to_owned(),
        };
        assert_eq!(backend.poll(), std::slice::from_ref(&lost));
        assert_eq!(playing(&backend), [SPEAKERS]);
        assert!(backend.poll().is_empty(), "still listed: nothing new");

        // Then the listing drops it: now it is gone for the user too.
        backend.disconnect_output_unnoticed(HEADPHONES);
        let events = backend.poll();
        assert!(events.contains(&lost), "{events:?}");
        assert!(events.contains(&BackendEvent::OutputsChanged));
        assert!(backend.policy().settings(HEADPHONES).enabled, "it stays on");
        assert!(backend.poll().is_empty(), "reported once");

        backend.fail_output(HEADPHONES, None);
        backend.connect_output(HEADPHONES, "Headphones");
        assert_eq!(
            backend.poll(),
            [
                BackendEvent::OutputsChanged,
                BackendEvent::OutputPlaysAgain {
                    id: HEADPHONES.to_owned(),
                },
            ]
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S331, S68
    #[test]
    fn an_output_that_cant_start_for_a_vanishing_device_is_lost_once_the_listing_drops_it() {
        let mut backend = backend();
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceGone));
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(backend.poll().is_empty());
        backend.disconnect_output_unnoticed(HEADPHONES);
        let events = backend.poll();
        assert!(
            events.contains(&BackendEvent::OutputLost {
                id: HEADPHONES.to_owned(),
            }),
            "{events:?}"
        );
        assert!(backend.poll().is_empty(), "reported once");
    }

    // covers: S68
    #[test]
    fn an_output_that_plays_again_after_a_reset_is_lost_once_when_unplugged() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        // A format change: the stream ends and plays again a poll later.
        backend.end_renderer(HEADPHONES);
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceGone));
        backend.poll();
        backend.fail_output(HEADPHONES, None);
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        // Unplugged now, it is lost as any playing output is: once.
        backend.disconnect_output_unnoticed(HEADPHONES);
        let lost: Vec<BackendEvent> = backend
            .poll()
            .into_iter()
            .filter(|event| matches!(event, BackendEvent::OutputLost { .. }))
            .collect();
        assert_eq!(
            lost,
            [BackendEvent::OutputLost {
                id: HEADPHONES.to_owned(),
            }]
        );
    }

    fn listing_error() -> BackendError {
        BackendError::System {
            call: "IMMDeviceEnumerator::EnumAudioEndpoints",
            code: 0x8000_4005_u32 as i32,
        }
    }

    // covers: S381
    #[test]
    fn a_failed_listing_is_tried_again_without_a_device_change() {
        let mut backend = MockBackend::empty();
        backend.connect_output(SPEAKERS, "Speakers");
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        backend.fail_listing(Some(listing_error()));
        assert_eq!(backend.list_outputs(), Err(listing_error()));
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(playing(&backend).is_empty(), "nothing listed yet");

        // Listing works again, and no device changed since.
        backend.fail_listing(None);
        assert_eq!(backend.poll(), [BackendEvent::OutputsChanged]);
        assert_eq!(playing(&backend), [SPEAKERS]);
    }

    // covers: S381
    #[test]
    fn a_failed_listing_keeps_the_last_list_and_the_outputs_that_play() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_listing(Some(listing_error()));
        backend.set_default_output(SPEAKERS);
        // The speakers, now the default output, play the whole system
        // straight too; the double-audio tests cover that report.
        let mut events = backend.poll();
        events.retain(|event| !matches!(event, BackendEvent::HeardTwice { .. }));
        assert!(events.is_empty(), "{events:?}");
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);

        backend.fail_listing(None);
        assert_eq!(
            backend.poll(),
            [BackendEvent::MasterChanged, BackendEvent::OutputsChanged]
        );
        let outputs = backend.list_outputs().unwrap();
        assert!(
            outputs
                .iter()
                .any(|output| output.id == SPEAKERS && output.is_default)
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S331
    #[test]
    fn a_device_that_vanishes_while_starting_stays_on() {
        let mut backend = backend();
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceGone));
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(backend.poll().is_empty());
        assert_eq!(playing(&backend), [SPEAKERS]);
        assert!(backend.policy().settings(HEADPHONES).enabled);
        backend.fail_output(HEADPHONES, None);
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S331
    #[test]
    fn an_output_whose_device_another_app_holds_stays_on_and_plays_once_free() {
        let mut backend = backend();
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputBusy {
                id: HEADPHONES.to_owned(),
            }]
        );
        assert!(
            backend.policy().settings(HEADPHONES).enabled,
            "it stays on, as the user chose"
        );
        assert_eq!(playing(&backend), [SPEAKERS]);
        // Tried again every few seconds, and told once.
        poll_quietly(&mut backend, 2 * BUSY_RETRY_POLLS);
        assert_eq!(playing(&backend), [SPEAKERS]);
        backend.fail_output(HEADPHONES, None);
        // It plays at its next try.
        let events: Vec<BackendEvent> =
            (0..BUSY_RETRY_POLLS).flat_map(|_| backend.poll()).collect();
        assert_eq!(
            events,
            [BackendEvent::OutputFree {
                id: HEADPHONES.to_owned(),
            }]
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert!(backend.poll().is_empty());
    }

    // covers: S331
    #[test]
    fn a_busy_output_is_tried_again_every_few_seconds_not_at_every_poll() {
        let mut backend = backend();
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(backend.driver().renderer_attempts(HEADPHONES), 1);
        // Thirty seconds at the UI's two polls a second: each try starts
        // an output thread and opens the device, so one about every three
        // seconds, not one at every poll.
        for _ in 0..60 {
            backend.poll();
        }
        let attempts = backend.driver().renderer_attempts(HEADPHONES);
        assert!((10..=11).contains(&attempts), "{attempts} tries");
        assert!(backend.policy().settings(HEADPHONES).enabled);
        assert_eq!(playing(&backend), [SPEAKERS]);
        // Once free, it plays within about three seconds.
        backend.fail_output(HEADPHONES, None);
        let mut polls = 0;
        while !playing(&backend).iter().any(|id| id == HEADPHONES) {
            assert!(polls < 6, "not playing after {polls} polls");
            backend.poll();
            polls += 1;
        }
    }

    // covers: S331
    #[test]
    fn an_audio_service_that_restarts_mid_stream_leaves_every_output_on() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_listing(Some(BackendError::ServiceNotRunning));
        for id in [HEADPHONES, SPEAKERS] {
            backend.fail_output(id, Some(BackendError::ServiceNotRunning));
            backend.end_renderer(id);
        }
        let events = backend.poll();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, BackendEvent::OutputFailed { .. })),
            "{events:?}"
        );
        assert!(backend.policy().settings(HEADPHONES).enabled);
        assert!(backend.policy().settings(SPEAKERS).enabled);
        backend.fail_listing(None);
        for id in [HEADPHONES, SPEAKERS] {
            backend.fail_output(id, None);
        }
        for _ in 0..BUSY_RETRY_POLLS {
            backend.poll();
        }
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S331
    #[test]
    fn an_output_taken_over_by_another_app_while_playing_waits_for_it() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        // Windows ends a shared stream when another app takes the device
        // in exclusive mode; opening it again then finds it in use.
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
        backend.end_renderer(HEADPHONES);
        let events = backend.poll();
        assert!(
            events.contains(&BackendEvent::OutputBusy {
                id: HEADPHONES.to_owned(),
            }),
            "{events:?}"
        );
        assert!(backend.policy().settings(HEADPHONES).enabled);
        assert_eq!(playing(&backend), [SPEAKERS]);
        backend.fail_output(HEADPHONES, None);
        // It plays at its next try.
        for _ in 0..BUSY_RETRY_POLLS {
            backend.poll();
        }
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S331
    #[test]
    fn a_busy_output_whose_device_then_refuses_to_open_is_no_longer_busy() {
        for refusal in [BackendError::DeviceGone, BackendError::NotResponding] {
            let mut backend = backend();
            backend.fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
            backend.start(&SourceId::WholeSystem).unwrap();
            assert_eq!(
                backend.poll(),
                [BackendEvent::OutputBusy {
                    id: HEADPHONES.to_owned(),
                }]
            );
            // The other app let go while Windows rebuilds the endpoint.
            backend.fail_output(HEADPHONES, Some(refusal));
            let events: Vec<BackendEvent> =
                (0..BUSY_RETRY_POLLS).flat_map(|_| backend.poll()).collect();
            assert_eq!(
                events,
                [BackendEvent::OutputFree {
                    id: HEADPHONES.to_owned(),
                }]
            );
            assert!(backend.policy().settings(HEADPHONES).enabled);
        }
    }

    // covers: S331
    #[test]
    fn turning_on_an_output_whose_device_is_busy_keeps_it_on() {
        let mut backend = backend();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
        assert_eq!(backend.set_output_enabled(HEADPHONES, true), Ok(()));
        assert!(backend.policy().settings(HEADPHONES).enabled);
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputBusy {
                id: HEADPHONES.to_owned(),
            }]
        );
        // Switched off while it waits, it no longer does.
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputFree {
                id: HEADPHONES.to_owned(),
            }]
        );
        backend.fail_output(HEADPHONES, None);
        backend.poll();
        assert_eq!(playing(&backend), [SPEAKERS]);
    }

    // covers: S117, S331
    #[test]
    fn stopping_ends_the_wait_for_a_busy_output() {
        let mut backend = backend();
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
        backend.start(&SourceId::WholeSystem).unwrap();
        let busy = BackendEvent::OutputBusy {
            id: HEADPHONES.to_owned(),
        };
        assert_eq!(backend.poll(), std::slice::from_ref(&busy));
        backend.stop();
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputFree {
                id: HEADPHONES.to_owned(),
            }]
        );
        assert!(backend.policy().settings(HEADPHONES).enabled, "it stays on");
        // Started again while the other app still holds it: told again.
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(backend.poll(), [busy]);
    }

    // covers: S117, S331
    #[test]
    fn a_session_that_ends_by_itself_ends_the_wait_for_a_busy_output() {
        let mut backend = backend();
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.poll();
        backend.quit_app(PLAYER_PID);
        let events = backend.poll();
        assert!(
            events.contains(&BackendEvent::Stopped {
                reason: StopReason::SourceQuit,
            }),
            "{events:?}"
        );
        assert!(
            events.contains(&BackendEvent::OutputFree {
                id: HEADPHONES.to_owned(),
            }),
            "{events:?}"
        );
    }

    // covers: S331
    #[test]
    fn an_output_whose_device_doesnt_answer_stays_on_and_is_tried_again_seconds_later() {
        let mut backend = backend();
        // The last output of the pass: no other start waits behind it.
        backend.fail_output(SPEAKERS, Some(BackendError::NotResponding));
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(backend.poll().is_empty(), "no notice: it is tried again");
        assert!(backend.policy().settings(SPEAKERS).enabled, "it stays on");
        assert_eq!(playing(&backend), [HEADPHONES]);

        backend.fail_output(SPEAKERS, None);
        backend.poll();
        assert_eq!(
            backend.driver().renderer_attempts(SPEAKERS),
            1,
            "not at the next poll: a try that hangs holds the window for seconds"
        );
        for _ in 0..40 {
            backend.poll();
        }
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(backend.driver().renderer_attempts(SPEAKERS), 2);
    }

    // covers: S331
    #[test]
    fn an_output_that_never_answers_gets_its_notice_after_30_s_until_it_plays() {
        let mut backend = backend();
        backend.fail_output(SPEAKERS, Some(BackendError::NotResponding));
        backend.start(&SourceId::WholeSystem).unwrap();
        poll_quietly(&mut backend, REFUSED_NOTICE_POLLS - 1);
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputRefused {
                id: SPEAKERS.to_owned(),
            }]
        );
        assert!(backend.policy().settings(SPEAKERS).enabled, "it stays on");
        // Told once, and still tried only every ten seconds.
        let tries = backend.driver().renderer_attempts(SPEAKERS);
        poll_quietly(&mut backend, 2 * STALL_RETRY_POLLS);
        assert_eq!(backend.driver().renderer_attempts(SPEAKERS), tries + 2);
        backend.fail_output(SPEAKERS, None);
        poll_quietly(&mut backend, STALL_RETRY_POLLS - 1);
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputPlaysAgain {
                id: SPEAKERS.to_owned(),
            }]
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S331
    #[test]
    fn once_a_start_doesnt_answer_the_other_starts_of_that_pass_wait_their_turn() {
        let mut backend = backend();
        backend.connect_output(USB_OUTPUT, "USB DAC");
        backend.set_output_enabled(USB_OUTPUT, true).unwrap();
        backend.list_outputs().unwrap();
        // The headphones start first, and hang: Windows audio isn't back
        // after a wake. The others would most likely hang as well, each
        // holding the window as long, so they aren't tried in that pass.
        backend.fail_output(HEADPHONES, Some(BackendError::NotResponding));
        backend.fail_output(SPEAKERS, Some(BackendError::NotResponding));
        backend.start(&SourceId::WholeSystem).unwrap();
        let attempts = |backend: &MockBackend| {
            [HEADPHONES, SPEAKERS, USB_OUTPUT].map(|id| backend.driver().renderer_attempts(id))
        };
        assert_eq!(attempts(&backend), [1, 0, 0]);
        poll_quietly(&mut backend, STALL_RETRY_POLLS - 1);
        assert_eq!(attempts(&backend), [1, 0, 0], "they wait like it");
        for id in [HEADPHONES, SPEAKERS, USB_OUTPUT] {
            assert!(backend.policy().settings(id).enabled, "{id} stays on");
        }

        // At the next pass the outputs not tried yet go first: the speakers
        // hang now, so the USB DAC waits again, and so do the headphones.
        backend.poll();
        assert_eq!(attempts(&backend), [1, 1, 0]);
        // Windows audio answers again: at the next pass the USB DAC, never
        // tried, goes first, and every output plays.
        backend.fail_output(HEADPHONES, None);
        backend.fail_output(SPEAKERS, None);
        poll_quietly(&mut backend, STALL_RETRY_POLLS);
        assert_eq!(attempts(&backend), [2, 2, 1]);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS, USB_OUTPUT]);
    }

    // covers: S331
    #[test]
    fn a_healthy_output_isnt_kept_waiting_behind_one_that_keeps_hanging() {
        let mut backend = backend();
        backend.fail_output(HEADPHONES, Some(BackendError::NotResponding));
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(backend.driver().renderer_attempts(SPEAKERS), 0);
        // At the next pass the speakers, which didn't hang, go before the
        // headphones, which still do.
        poll_quietly(&mut backend, STALL_RETRY_POLLS);
        assert_eq!(playing(&backend), [SPEAKERS]);
        assert_eq!(backend.driver().renderer_attempts(HEADPHONES), 2);
    }

    // covers: S331
    #[test]
    fn an_output_that_answers_again_isnt_starved_behind_one_that_still_hangs() {
        let mut backend = backend();
        // After a wake both hang: the headphones at the start, the speakers
        // at the next pass, so both have hung once.
        backend.fail_output(HEADPHONES, Some(BackendError::NotResponding));
        backend.fail_output(SPEAKERS, Some(BackendError::NotResponding));
        backend.start(&SourceId::WholeSystem).unwrap();
        poll_quietly(&mut backend, STALL_RETRY_POLLS);
        // Windows answers for the speakers again; the headphones still hang.
        backend.fail_output(SPEAKERS, None);
        poll_quietly(&mut backend, 2 * STALL_RETRY_POLLS - 1);
        // The headphones haven't answered for 30 s now (S331).
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputRefused {
                id: HEADPHONES.to_owned(),
            }]
        );
        poll_quietly(&mut backend, STALL_RETRY_POLLS);
        assert_eq!(playing(&backend), [SPEAKERS]);
    }

    // covers: S117, S331
    #[test]
    fn stopping_ends_the_wait_for_an_output_that_didnt_answer() {
        let mut backend = backend();
        backend.fail_output(SPEAKERS, Some(BackendError::NotResponding));
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.stop();
        backend.poll();
        // Windows audio answers again: started again, it is tried at once.
        backend.fail_output(SPEAKERS, None);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        assert_eq!(backend.driver().renderer_attempts(SPEAKERS), 2);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    /// Refuses `HEADPHONES` as if its device were gone until its first 30 s
    /// are up and the notice is out, and returns its tries so far.
    fn refuse_for_30_s(backend: &mut MockBackend) -> usize {
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceGone));
        backend.start(&SourceId::WholeSystem).unwrap();
        poll_quietly(backend, REFUSED_NOTICE_POLLS - 1);
        assert!(backend.policy().settings(HEADPHONES).enabled);
        let tries = backend.driver().renderer_attempts(HEADPHONES);
        assert_eq!(tries, REFUSED_NOTICE_POLLS as usize, "a try at every poll");
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputRefused {
                id: HEADPHONES.to_owned(),
            }]
        );
        backend.driver().renderer_attempts(HEADPHONES)
    }

    // covers: S331
    #[test]
    fn an_output_whose_listed_device_keeps_refusing_stays_on_and_is_tried_every_3_s() {
        let mut backend = backend();
        let tries = refuse_for_30_s(&mut backend);
        assert!(backend.policy().settings(HEADPHONES).enabled, "it stays on");
        for round in 1..=3 {
            poll_quietly(&mut backend, BUSY_RETRY_POLLS - 1);
            assert_eq!(
                backend.driver().renderer_attempts(HEADPHONES),
                tries + round - 1
            );
            poll_quietly(&mut backend, 1);
            assert_eq!(
                backend.driver().renderer_attempts(HEADPHONES),
                tries + round
            );
        }
        // It opens at its next try: the notice clears and it plays.
        backend.fail_output(HEADPHONES, None);
        poll_quietly(&mut backend, BUSY_RETRY_POLLS - 1);
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputPlaysAgain {
                id: HEADPHONES.to_owned(),
            }]
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        poll_quietly(&mut backend, 2 * BUSY_RETRY_POLLS);
    }

    // covers: S331, S326
    #[test]
    fn a_refused_try_that_doesnt_answer_waits_10_s_and_the_next_refusal_3_s() {
        let mut backend = backend();
        let tries = refuse_for_30_s(&mut backend);
        backend.fail_output(HEADPHONES, Some(BackendError::NotResponding));
        poll_quietly(&mut backend, BUSY_RETRY_POLLS);
        assert_eq!(backend.driver().renderer_attempts(HEADPHONES), tries + 1);
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceGone));
        poll_quietly(&mut backend, STALL_RETRY_POLLS - 1);
        assert_eq!(backend.driver().renderer_attempts(HEADPHONES), tries + 1);
        poll_quietly(&mut backend, 1);
        assert_eq!(backend.driver().renderer_attempts(HEADPHONES), tries + 2);
        poll_quietly(&mut backend, BUSY_RETRY_POLLS - 1);
        assert_eq!(backend.driver().renderer_attempts(HEADPHONES), tries + 2);
        poll_quietly(&mut backend, 1);
        assert_eq!(backend.driver().renderer_attempts(HEADPHONES), tries + 3);
        assert!(backend.policy().settings(HEADPHONES).enabled);
    }

    // covers: S331, S69
    #[test]
    fn a_refused_output_that_then_fails_hard_is_turned_off_at_once() {
        let mut backend = backend();
        let tries = refuse_for_30_s(&mut backend);
        backend.fail_output(HEADPHONES, Some(BackendError::UnsupportedFormat));
        poll_quietly(&mut backend, BUSY_RETRY_POLLS - 1);
        assert_eq!(
            backend.poll(),
            [
                BackendEvent::OutputPlaysAgain {
                    id: HEADPHONES.to_owned(),
                },
                BackendEvent::OutputFailed {
                    id: HEADPHONES.to_owned(),
                    error: BackendError::UnsupportedFormat,
                },
            ]
        );
        assert!(!backend.policy().settings(HEADPHONES).enabled);
        poll_quietly(&mut backend, STALL_RETRY_POLLS);
        assert_eq!(backend.driver().renderer_attempts(HEADPHONES), tries + 1);
    }

    // covers: S331
    #[test]
    fn switching_off_a_refused_output_ends_its_tries_and_its_notice() {
        let mut backend = backend();
        let tries = refuse_for_30_s(&mut backend);
        assert_eq!(backend.set_output_enabled(HEADPHONES, false), Ok(()));
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputPlaysAgain {
                id: HEADPHONES.to_owned(),
            }]
        );
        poll_quietly(&mut backend, 3 * BUSY_RETRY_POLLS);
        assert_eq!(backend.driver().renderer_attempts(HEADPHONES), tries);
    }

    // covers: S331
    #[test]
    fn a_refused_output_another_app_held_meanwhile_gets_its_30_s_and_its_notice_again() {
        let mut backend = backend();
        refuse_for_30_s(&mut backend);
        let id = HEADPHONES.to_owned();
        let polled = |backend: &mut MockBackend, polls: u32| -> Vec<BackendEvent> {
            (0..polls).flat_map(|_| backend.poll()).collect()
        };
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
        assert_eq!(
            polled(&mut backend, BUSY_RETRY_POLLS),
            [BackendEvent::OutputBusy { id: id.clone() }]
        );
        // The other app let go, but the device refuses to open again.
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceGone));
        assert_eq!(
            polled(&mut backend, BUSY_RETRY_POLLS),
            [BackendEvent::OutputFree { id: id.clone() }]
        );
        assert_eq!(
            polled(&mut backend, REFUSED_NOTICE_POLLS),
            [BackendEvent::OutputRefused { id }]
        );
    }

    // covers: S331
    #[test]
    fn an_output_refused_for_a_moment_gets_the_whole_wait_again_next_time() {
        let mut backend = backend();
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceGone));
        backend.start(&SourceId::WholeSystem).unwrap();
        poll_quietly(&mut backend, REFUSED_NOTICE_POLLS - 2);
        // It opens after all, and plays.
        backend.fail_output(HEADPHONES, None);
        poll_quietly(&mut backend, 1);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        // Its stream restarts later (a format change), refused again for a
        // moment: as long a wait as the first time.
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceGone));
        backend.end_renderer(HEADPHONES);
        let lost = BackendEvent::OutputLost {
            id: HEADPHONES.to_owned(),
        };
        assert_eq!(backend.poll(), [lost]);
        poll_quietly(&mut backend, REFUSED_NOTICE_POLLS - 1);
        assert!(backend.policy().settings(HEADPHONES).enabled);
    }

    // covers: S331, S69
    #[test]
    fn a_busy_output_that_then_fails_another_way_is_told_busy_again_later() {
        let mut backend = backend();
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
        backend.start(&SourceId::WholeSystem).unwrap();
        let busy = BackendEvent::OutputBusy {
            id: HEADPHONES.to_owned(),
        };
        assert_eq!(backend.poll(), std::slice::from_ref(&busy));
        // At its next try the device fails another way: turned off, it no
        // longer waits for the other app.
        backend.fail_output(HEADPHONES, Some(BackendError::UnsupportedFormat));
        let events: Vec<BackendEvent> =
            (0..BUSY_RETRY_POLLS).flat_map(|_| backend.poll()).collect();
        assert_eq!(
            events,
            [
                BackendEvent::OutputFree {
                    id: HEADPHONES.to_owned(),
                },
                BackendEvent::OutputFailed {
                    id: HEADPHONES.to_owned(),
                    error: BackendError::UnsupportedFormat,
                },
            ]
        );
        assert!(!backend.policy().settings(HEADPHONES).enabled);
        // Turned on again while an app holds it once more: told again.
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
        assert_eq!(backend.set_output_enabled(HEADPHONES, true), Ok(()));
        assert_eq!(backend.poll(), [busy]);
    }

    // covers: S331
    #[test]
    fn a_busy_output_whose_device_goes_away_no_longer_waits() {
        let mut backend = backend();
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.disconnect_output(HEADPHONES);
        let events = backend.poll();
        assert!(
            events.contains(&BackendEvent::OutputFree {
                id: HEADPHONES.to_owned(),
            }),
            "{events:?}"
        );
        assert!(
            backend.policy().settings(HEADPHONES).enabled,
            "it stays on (S68)"
        );
        // Back and still held by the other app: told again.
        backend.connect_output(HEADPHONES, "Headphones");
        let events = backend.poll();
        assert!(
            events.contains(&BackendEvent::OutputBusy {
                id: HEADPHONES.to_owned(),
            }),
            "{events:?}"
        );
    }

    // covers: S68, S331
    #[test]
    fn a_busy_output_that_is_unplugged_is_lost_until_it_plays() {
        let mut backend = backend();
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceBusy));
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        backend.disconnect_output(HEADPHONES);
        let events = backend.poll();
        let lost = BackendEvent::OutputLost {
            id: HEADPHONES.to_owned(),
        };
        assert_eq!(
            events.iter().filter(|event| **event == lost).count(),
            1,
            "{events:?}"
        );
        poll_quietly(&mut backend, 2 * BUSY_RETRY_POLLS);
        backend.fail_output(HEADPHONES, None);
        backend.connect_output(HEADPHONES, "Headphones");
        let events = backend.poll();
        assert!(
            events.contains(&BackendEvent::OutputPlaysAgain {
                id: HEADPHONES.to_owned(),
            }),
            "{events:?}"
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S69
    #[test]
    fn an_output_that_cant_start_is_turned_off_and_reported() {
        let mut backend = backend();
        let error = BackendError::System {
            call: "IAudioClient::Initialize",
            code: 0x8889_0008_u32 as i32,
        };
        backend.fail_output(HEADPHONES, Some(error.clone()));
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputFailed {
                id: HEADPHONES.to_owned(),
                error: error.clone(),
            }]
        );
        assert!(!backend.policy().settings(HEADPHONES).enabled);
        assert_eq!(playing(&backend), [SPEAKERS]);
        assert!(backend.poll().is_empty(), "not retried");
    }

    // covers: S69
    #[test]
    fn turning_on_an_output_that_cant_start_returns_the_error() {
        let mut backend = backend();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_output(HEADPHONES, Some(BackendError::UnsupportedFormat));
        assert_eq!(
            backend.set_output_enabled(HEADPHONES, true),
            Err(BackendError::UnsupportedFormat)
        );
        assert!(!backend.policy().settings(HEADPHONES).enabled);
        assert!(
            backend.poll().is_empty(),
            "the caller already has the error"
        );
    }

    // covers: S326
    #[test]
    fn an_output_that_stops_while_its_device_stays_plays_again_unreported() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.end_renderer(SPEAKERS);
        assert!(backend.poll().is_empty());
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(
            backend.driver().renderers_started(),
            [HEADPHONES, SPEAKERS, SPEAKERS]
        );
    }

    /// A stream that took no frame for 2 s while its buffer stayed full.
    const FULL_STALL: Stall = Stall {
        span: Duration::from_secs(2),
        sign: StallSign::FullPadding,
    };

    // covers: S347
    #[test]
    fn an_output_running_away_reopens_once_and_the_second_within_30_s_posts_the_struggling_notice()
    {
        let shares = |pairs: &[(&str, u32)]| -> BTreeMap<String, u32> {
            pairs.iter().map(|&(id, p)| (id.to_owned(), p)).collect()
        };
        assert_eq!(runaways(&shares(&[("a", 80)])), ["a"]);
        assert_eq!(runaways(&shares(&[("a", 80), ("b", 9)])), ["a"]);
        // An input gap starves every output: none ran away.
        assert!(runaways(&shares(&[("a", 80), ("b", 60)])).is_empty());
        assert!(runaways(&shares(&[("a", 80), ("b", 10)])).is_empty());
        assert!(runaways(&shares(&[("a", 49), ("b", 0)])).is_empty());

        let mut retry = RunawayRetry::default();
        let steps = [
            retry.ran_away("a", 100),
            retry.ran_away("a", 100 + RUNAWAY_RETRY_POLLS - 1),
            retry.ran_away("a", 100 + RUNAWAY_RETRY_POLLS - 1),
            retry.ran_away("a", 100 + RUNAWAY_RETRY_POLLS),
        ];
        use RunawayStep::{Notice, Quiet, Reopen};
        assert_eq!(steps, [Reopen, Notice, Quiet, Reopen]);
        // Switched off or unlisted, its notice ends and the next is a first.
        assert!(retry.forget("a"));
        assert!(!retry.forget("a"));
        assert_eq!(retry.ran_away("a", 300), Reopen);
        assert_eq!(retry.ran_away("b", 300), Reopen);
        assert_eq!(retry.ran_away("b", 301), Notice);
        assert_eq!(retry.clear(), ["b"]);
        assert_eq!(retry.ran_away("b", 302), Reopen);
    }

    // covers: S347
    #[test]
    fn a_device_pulling_twice_as_fast_reopens_then_plays_on_with_the_struggling_notice() {
        let (mut backend, log, dir) = logged_backend("controller-runaway");
        backend.start(&SourceId::WholeSystem).unwrap();
        let hold_back = backend.policy().hold_back_ms(SPEAKERS);
        backend.starve_output(HEADPHONES);
        let lead = backend.session_lead();
        assert!(lead > Some(0), "its first callback published its lead");
        assert!(backend.poll().is_empty(), "a first runaway posts no notice");
        assert_eq!(
            backend.driver().renderers_faded(),
            0,
            "it ends without a fade"
        );
        assert_eq!(
            backend.driver().renderers_started(),
            [HEADPHONES, SPEAKERS, HEADPHONES],
            "it opens again, and the other output isn't"
        );
        assert!(backend.policy().settings(HEADPHONES).enabled);
        assert_eq!(backend.session_lead(), lead, "its lead is held");
        assert_eq!(backend.policy().hold_back_ms(SPEAKERS), hold_back);

        backend.starve_output(HEADPHONES);
        let struggling = BackendEvent::OutputStruggling {
            id: HEADPHONES.to_owned(),
        };
        assert_eq!(backend.poll(), [struggling]);
        // Its share stays up, and the stream isn't taken again past the 30 s.
        poll_quietly(&mut backend, RUNAWAY_RETRY_POLLS as u32 + 1);
        assert_eq!(starts_of(&backend, HEADPHONES), 2);
        let ran_away: Vec<String> = (logged(&log, &dir).into_iter())
            .filter(|line| line.contains("ran away:"))
            .collect();
        assert_eq!(
            ran_away,
            [
                "output \"Headphones\" (headphones) ran away: 100% of its callbacks starved over \
                 5 s while the capture wrote; it opens again",
                "output \"Headphones\" (headphones) ran away: 100% of its callbacks starved over \
                 5 s while the capture wrote; it ran away again within 30 s of its reopen, so it \
                 plays on with the struggling notice",
            ]
        );

        backend.stop();
        assert!(backend.poll().contains(&BackendEvent::OutputPlaysAgain {
            id: HEADPHONES.to_owned(),
        }));
    }

    // covers: S326
    #[test]
    fn a_stalled_output_reopens_at_the_next_poll_with_a_debug_line() {
        let (mut backend, log, dir) = logged_backend("controller-stall");
        backend.start(&SourceId::WholeSystem).unwrap();
        let hold_back = backend.policy().hold_back_ms(SPEAKERS);
        backend.stall_renderer(HEADPHONES, FULL_STALL);
        assert!(backend.poll().is_empty(), "a first stall posts no notice");
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(
            backend.driver().renderers_started(),
            [HEADPHONES, SPEAKERS, HEADPHONES],
            "the other output isn't opened again"
        );
        assert_eq!(
            backend.policy().hold_back_ms(SPEAKERS),
            hold_back,
            "nor re-timed"
        );
        assert!(backend.policy().settings(HEADPHONES).enabled);
        assert_in_order(
            &logged(&log, &dir),
            &[
                "output \"Headphones\" (headphones) stalled: it took no frame for 2000 ms, its \
               buffer stayed full; it is opened again",
            ],
        );

        // Once it has played five seconds again, a stall is a first one.
        poll_quietly(&mut backend, RESTART_TRIAL_POLLS);
        backend.stall_renderer(
            HEADPHONES,
            Stall {
                sign: StallSign::FrozenClock,
                ..FULL_STALL
            },
        );
        assert!(backend.poll().is_empty());
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_in_order(
            &logged(&log, &dir),
            &[
                "output \"Headphones\" (headphones) stalled: it took no frame for 2000 ms, its \
               device clock stood still; it is opened again",
            ],
        );
    }

    // covers: S326, S328
    #[test]
    fn a_stalled_output_keeps_its_lead_in_the_session_lead_until_it_reopens() {
        let mut backend = backend();
        backend.set_output_period(HEADPHONES, 9_600);
        backend.set_output_period(SPEAKERS, 480);
        backend.start(&SourceId::WholeSystem).unwrap();
        let before = backend.session_lead();
        backend.stall_renderer(HEADPHONES, FULL_STALL);
        assert!(backend.poll().is_empty(), "a first stall posts no notice");
        assert_eq!(starts_of(&backend, HEADPHONES), 2);
        assert_eq!(backend.session_lead(), before);
    }

    // covers: S326, S328
    #[test]
    fn a_second_stall_keeps_the_outputs_lead_in_the_session_lead_through_its_retry() {
        let mut backend = backend();
        backend.set_output_period(HEADPHONES, 9_600);
        backend.set_output_period(SPEAKERS, 480);
        backend.start(&SourceId::WholeSystem).unwrap();
        let before = backend.session_lead();
        backend.stall_renderer(HEADPHONES, FULL_STALL);
        backend.set_output_period(HEADPHONES, 9_600);
        poll_quietly(&mut backend, 1);
        backend.stall_renderer(HEADPHONES, FULL_STALL);
        assert!(!backend.poll().is_empty(), "the second stall is told");
        for poll in 1..STALL_RETRY_POLLS {
            poll_quietly(&mut backend, 1);
            assert_eq!(backend.session_lead(), before, "poll {poll} of the wait");
        }
        backend.set_output_period(HEADPHONES, 9_600);
        poll_quietly(&mut backend, 1);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(backend.session_lead(), before);
    }

    // covers: S328
    #[test]
    fn a_held_lead_ends_once_its_hold_runs_out_while_the_device_stays_listed() {
        let mut backend = backend();
        backend.set_output_period(HEADPHONES, 9_600);
        backend.set_output_period(SPEAKERS, 480);
        backend.start(&SourceId::WholeSystem).unwrap();
        let before = backend.session_lead();
        // The reopened stream never publishes a lead of its own.
        backend.stall_renderer(HEADPHONES, FULL_STALL);
        poll_quietly(&mut backend, BRIEF_LOSS_POLLS - 1);
        assert_eq!(backend.session_lead(), before);
        poll_quietly(&mut backend, 1);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert!(backend.session_lead() < before);
    }

    // covers: S328
    #[test]
    fn an_output_switched_off_while_its_lead_is_held_drops_the_lead_at_once() {
        let mut backend = backend();
        backend.set_output_period(HEADPHONES, 9_600);
        backend.set_output_period(SPEAKERS, 480);
        backend.start(&SourceId::WholeSystem).unwrap();
        let before = backend.session_lead();
        backend.stall_renderer(HEADPHONES, FULL_STALL);
        poll_quietly(&mut backend, 1);
        assert_eq!(backend.session_lead(), before);
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        assert!(backend.session_lead() < before);
    }

    // covers: S326
    #[test]
    fn a_second_stall_in_a_row_posts_the_lost_notice_and_keeps_the_output_on() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.stall_renderer(HEADPHONES, FULL_STALL);
        poll_quietly(&mut backend, 1);
        // It stalls again a second and a half after the reopen.
        poll_quietly(&mut backend, 3);
        backend.stall_renderer(HEADPHONES, FULL_STALL);
        let stalled = BackendEvent::OutputStalled {
            id: HEADPHONES.to_owned(),
        };
        assert_eq!(backend.poll(), std::slice::from_ref(&stalled));
        assert!(backend.policy().settings(HEADPHONES).enabled, "it stays on");
        assert_eq!(playing(&backend), [SPEAKERS]);

        // Opened again ten seconds later; a stall soon after that is told
        // no more, and waits the same.
        poll_quietly(&mut backend, STALL_RETRY_POLLS - 1);
        assert_eq!(playing(&backend), [SPEAKERS]);
        poll_quietly(&mut backend, 1);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        backend.stall_renderer(HEADPHONES, FULL_STALL);
        assert!(backend.poll().is_empty(), "told once");
        assert_eq!(playing(&backend), [SPEAKERS]);
        poll_quietly(&mut backend, STALL_RETRY_POLLS);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);

        // Five seconds of play clear the notice.
        poll_quietly(&mut backend, RESTART_TRIAL_POLLS - 1);
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputPlaysAgain {
                id: HEADPHONES.to_owned(),
            }]
        );
        poll_quietly(&mut backend, 2);
        assert_eq!(
            backend.driver().renderers_started().len(),
            2 + 3,
            "the speakers were never opened again"
        );
    }

    // covers: S331, S326
    #[test]
    fn a_stalled_output_that_opens_after_a_refusal_keeps_its_notice_until_five_seconds_of_play() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.stall_renderer(HEADPHONES, FULL_STALL);
        poll_quietly(&mut backend, 4);
        backend.stall_renderer(HEADPHONES, FULL_STALL);
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputStalled {
                id: HEADPHONES.to_owned(),
            }]
        );
        // Its reopen is refused for 30 s, then it opens.
        backend.fail_output(HEADPHONES, Some(BackendError::DeviceGone));
        poll_quietly(&mut backend, STALL_RETRY_POLLS + REFUSED_NOTICE_POLLS - 1);
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputRefused {
                id: HEADPHONES.to_owned(),
            }]
        );
        backend.fail_output(HEADPHONES, None);
        poll_quietly(&mut backend, BUSY_RETRY_POLLS);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        // A stall within five seconds of that open finds the notice still up.
        poll_quietly(&mut backend, 1);
        backend.stall_renderer(HEADPHONES, FULL_STALL);
        assert!(backend.poll().is_empty(), "told once");
        poll_quietly(&mut backend, STALL_RETRY_POLLS);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        poll_quietly(&mut backend, RESTART_TRIAL_POLLS - 1);
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputPlaysAgain {
                id: HEADPHONES.to_owned(),
            }]
        );
    }

    // covers: S142
    #[test]
    fn the_session_ends_when_the_captured_app_quits() {
        let mut backend = backend();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.quit_app(PLAYER_PID);
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::SourceQuit,
            }]
        );
        assert_eq!(backend.running_source(), None);
        assert!(playing(&backend).is_empty());
    }

    // covers: S21
    #[test]
    fn the_session_ends_when_capture_fails() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        let error = BackendError::System {
            call: "IAudioCaptureClient::GetBuffer",
            code: 0x8000_4005_u32 as i32,
        };
        backend.fail_capture(error.clone());
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(error),
            }]
        );
        assert_eq!(backend.running_source(), None);
        backend.poll();
        assert_eq!(backend.driver().captures_started().len(), 1, "no restart");
    }

    /// Polls `count` times, expecting no event other than a wake.
    fn poll_quietly(backend: &mut MockBackend, count: u32) {
        for _ in 0..count {
            let mut events = backend.poll();
            events.retain(|event| *event != BackendEvent::Woke);
            assert!(events.is_empty(), "{events:?}");
        }
    }

    /// Starts capturing the player, which Windows won't let AudioSync wait
    /// for when `refused`.
    fn start_player(backend: &mut MockBackend, refused: bool) {
        if refused {
            backend.refuse_watch(PLAYER_PID);
        }
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
    }

    // covers: S327
    #[test]
    fn an_unwatched_app_that_leaves_the_process_list_quits_the_source_within_one_check() {
        let mut backend = backend();
        start_player(&mut backend, true);
        backend.quit_app(PLAYER_PID);
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::SourceQuit,
            }]
        );
        assert_eq!(backend.running_source(), None);
        assert!(playing(&backend).is_empty());
    }

    // covers: S327
    #[test]
    fn an_unwatched_app_whose_process_id_returns_with_another_start_time_counts_as_quit() {
        let mut backend = backend();
        start_player(&mut backend, true);
        backend.quit_app(PLAYER_PID);
        backend.add_app(PLAYER_PID, "player.exe");
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::SourceQuit,
            }]
        );
        // The next start captures the app's new process from the stored
        // source.
        start_player(&mut backend, false);
        assert_eq!(backend.driver().captures_started().len(), 2);
        assert_eq!(
            backend.running_source(),
            Some(SourceId::App {
                root_pid: PLAYER_PID
            })
        );
    }

    // covers: S327
    #[test]
    fn an_unwatched_app_streams_on_while_it_runs_and_is_checked_every_two_seconds() {
        let mut backend = backend();
        start_player(&mut backend, true);
        poll_quietly(&mut backend, 3);
        backend.quit_app(PLAYER_PID);
        let last_check = |backend: &mut MockBackend, at: Option<Instant>| {
            backend
                .session
                .as_mut()
                .and_then(|session| session.unwatched.as_mut())
                .expect("the app is checked")
                .checked = at;
        };
        last_check(&mut backend, Some(Instant::now()));
        poll_quietly(&mut backend, 1);
        last_check(
            &mut backend,
            Instant::now().checked_sub(MIX_FOLLOW_INTERVAL),
        );
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::SourceQuit,
            }]
        );
    }

    // covers: S327
    #[test]
    fn only_a_single_app_that_refused_a_watch_is_checked() {
        let checked = |source: SourceId, refused: bool| {
            let mut backend = backend();
            if refused {
                backend.refuse_watch(PLAYER_PID);
            }
            backend.start(&source).unwrap();
            backend
                .session
                .as_ref()
                .is_some_and(|session| session.unwatched.is_some())
        };
        let app = SourceId::App {
            root_pid: PLAYER_PID,
        };
        assert!(checked(app.clone(), true));
        assert!(!checked(app, false), "a watched app");
        assert!(!checked(SourceId::WholeSystem, true), "the whole system");
        let mix = SourceId::Apps {
            root_pids: vec![PLAYER_PID],
            executables: vec!["player.exe".to_owned()],
        };
        assert!(!checked(mix, true), "a mix");
    }

    // covers: S327
    #[test]
    fn a_mix_with_an_unwatched_app_gets_the_same_quit_handling_once_all_its_apps_quit() {
        const ADMIN_PID: u32 = PLAYER_PID + 10;
        let mix = SourceId::Apps {
            root_pids: vec![PLAYER_PID, ADMIN_PID],
            executables: vec!["player.exe".to_owned(), "admin.exe".to_owned()],
        };
        for setting in [WhenSourceQuits::Stop, WhenSourceQuits::SwitchToSystem] {
            let outcome = |refused: bool| {
                let mut backend = backend();
                backend.add_app(ADMIN_PID, "admin.exe");
                backend.set_when_source_quits(setting);
                if refused {
                    backend.refuse_watch(ADMIN_PID);
                }
                backend.start(&mix).unwrap();
                backend.quit_app(PLAYER_PID);
                backend.quit_app(ADMIN_PID);
                backend.poll();
                backend.mix_checked = None;
                let events = backend.poll();
                poll_quietly(&mut backend, 2);
                (events, backend.running_source(), playing(&backend))
            };
            let watched = outcome(false);
            assert!(!watched.0.is_empty(), "{setting:?}");
            assert_eq!(outcome(true), watched, "{setting:?}");
        }
    }

    // covers: S327
    #[test]
    fn a_mix_on_a_later_instance_streams_on_when_the_session_list_fails_once() {
        let mut backend = backend();
        let source = SourceId::Apps {
            root_pids: vec![PLAYER_PID],
            executables: vec!["player.exe".to_owned()],
        };
        backend.start(&source).unwrap();
        backend.add_app(PLAYER_PID + 100, "player.exe");
        poll_quietly(&mut backend, 1);
        backend.quit_app(PLAYER_PID);
        backend.mix_checked = None;
        poll_quietly(&mut backend, 1);
        let outputs = playing(&backend);
        backend.fail_session_listing(Some(BackendError::DeviceGone));
        backend.mix_checked = None;
        poll_quietly(&mut backend, 1);
        backend.fail_session_listing(None);
        backend.mix_checked = None;
        poll_quietly(&mut backend, 1);
        assert_eq!(backend.running_source(), Some(source));
        assert_eq!(backend.driver().captures_started().len(), 1);
        assert_eq!(playing(&backend), outputs);
    }

    // covers: S327
    #[test]
    fn an_unwatched_app_whose_process_id_another_app_took_counts_as_quit_without_a_start_time() {
        let mut backend = backend();
        start_player(&mut backend, true);
        backend.hide_start_time(PLAYER_PID);
        poll_quietly(&mut backend, 1);
        backend.quit_app(PLAYER_PID);
        backend.add_app(PLAYER_PID, "other.exe");
        backend.hide_start_time(PLAYER_PID);
        backend
            .session
            .as_mut()
            .and_then(|session| session.unwatched.as_mut())
            .expect("the app is checked")
            .checked = None;
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::SourceQuit,
            }]
        );
    }

    // covers: S327
    #[test]
    fn an_unwatched_app_that_restarts_gets_the_same_quit_handling_as_a_watched_one() {
        for setting in [WhenSourceQuits::Stop, WhenSourceQuits::SwitchToSystem] {
            let outcome = |refused: bool| {
                let mut backend = backend();
                backend.set_when_source_quits(setting);
                start_player(&mut backend, refused);
                backend.quit_app(PLAYER_PID);
                backend.add_app(PLAYER_PID + 1, "player.exe");
                let events = backend.poll();
                poll_quietly(&mut backend, 2);
                (
                    events,
                    backend.running_source(),
                    backend.driver().captures_started().to_vec(),
                    playing(&backend),
                )
            };
            assert_eq!(outcome(true), outcome(false), "{setting:?}");
        }
    }

    // covers: S329
    #[test]
    fn a_capture_lost_to_a_windows_audio_restart_starts_again_a_moment_later() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        poll_quietly(&mut backend, 1);
        assert_eq!(
            backend.running_source(),
            Some(SourceId::WholeSystem),
            "streaming stays on"
        );
        assert_eq!(
            playing(&backend),
            [HEADPHONES, SPEAKERS],
            "and so do the outputs"
        );
        poll_quietly(&mut backend, RESTART_DELAY_POLLS - 1);
        assert_eq!(backend.driver().captures_started().len(), 1, "not yet");
        poll_quietly(&mut backend, 1);
        assert_eq!(backend.driver().captures_started().len(), 2);
        assert!(backend.driver().capture_running());
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
    }

    // covers: S329
    #[test]
    fn a_capture_device_gone_reopens_only_the_capture_and_keeps_every_output_running() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        let mut backend = backend();
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        let fake = FakeAirPlay::new();
        let clock = SenderClock::new(Instant::now());
        let (_stream, input) = Stream::new(StreamConfig::default(), clock, Instant::now());
        let feed = FeedSlot::new(input);
        backend.set_airplay(fake.link(), Some(feed.clone()));
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let id = id_of(&kitchen);
        fake.appear(&kitchen);
        backend.poll();
        backend.set_airplay_enabled(&id, true).unwrap();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        let ring = backend.driver().capture_ring().expect("a ring");
        assert!(backend.driver().capture_feeds_cast());
        fake.take_calls();
        // The Cast speaker's join reports itself; nothing else may.
        let poll_quietly = |backend: &mut MockBackend, count: u32| {
            for _ in 0..count {
                let events = backend.poll();
                assert!(
                    events
                        .iter()
                        .all(|event| matches!(event, BackendEvent::CastChanged)),
                    "{events:?}"
                );
            }
        };

        backend.fail_capture(BackendError::DeviceGone);
        poll_quietly(&mut backend, 1);
        assert!(!backend.driver().capture_running(), "the capture is let go");
        assert_eq!(
            playing(&backend),
            [HEADPHONES, SPEAKERS],
            "the outputs play silence meanwhile"
        );
        poll_quietly(&mut backend, RESTART_DELAY_POLLS);
        assert_eq!(backend.driver().captures_started().len(), 2);
        assert!(backend.driver().capture_running());
        assert!(
            Arc::ptr_eq(&backend.driver().capture_ring().expect("a ring"), &ring),
            "the ring's timeline goes on"
        );
        assert!(backend.driver().capture_feeds_airplay());
        assert!(!feed.is_free(), "the new capture holds the AirPlay feed");
        assert!(
            backend.driver().capture_feeds_cast(),
            "and feeds the Cast speaker"
        );
        assert_eq!(cast.state().stops, 0, "the Cast speaker stays connected");
        assert_eq!(
            backend.driver().renderers_started(),
            [HEADPHONES, SPEAKERS],
            "no output started again"
        );
        assert_eq!(backend.driver().renderers_faded(), 0);
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
        let calls = fake.take_calls();
        assert!(
            !calls
                .iter()
                .any(|call| matches!(call, Call::Remove(_) | Call::Pause)),
            "the AirPlay speaker stays in the stream: {calls:?}"
        );
        assert_eq!(backend.enabled_airplay(), [id]);
    }

    // covers: S329, S157 (the same format keeps the session)
    #[test]
    fn a_capture_reopen_waits_while_the_lost_capture_still_holds_the_ring() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        let ring = backend.driver().capture_ring().expect("a ring");
        backend.fail_capture(BackendError::DeviceGone);
        poll_quietly(&mut backend, 1);
        // The lost capture's thread, let go while Windows audio hangs, still
        // holds the ring's writer at the first try.
        let held = ring.writer().expect("the mock capture let it go");
        poll_quietly(&mut backend, RESTART_DELAY_POLLS);
        assert_eq!(backend.driver().captures_started().len(), 1);
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        drop(held);
        poll_quietly(&mut backend, RESTART_DELAY_POLLS);
        assert_eq!(backend.driver().captures_started().len(), 2);
        assert!(backend.driver().capture_running());
    }

    // covers: S329, S20, S140, S157 (another rate restarts the session on a new ring)
    #[test]
    fn a_capture_back_in_another_format_restarts_the_session() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        let ring = backend.driver().capture_ring().expect("a ring");
        backend.fail_capture(BackendError::DeviceGone);
        // Windows audio comes back at 44.1 kHz.
        backend.set_capture_setup(crate::audio::capture::CAPTURE_ATTEMPTS[3]);
        poll_quietly(&mut backend, 1 + RESTART_DELAY_POLLS);
        assert_eq!(
            backend.driver().captures_started().len(),
            3,
            "the reopened capture gives way to a new session's"
        );
        assert!(backend.driver().capture_running());
        assert!(
            !Arc::ptr_eq(&backend.driver().capture_ring().expect("a ring"), &ring),
            "a new ring"
        );
        assert_eq!(
            backend.driver().renderers_started(),
            [HEADPHONES, SPEAKERS, HEADPHONES, SPEAKERS]
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
    }

    // covers: S157
    #[test]
    fn a_new_capture_rate_rebuilds_and_an_unreadable_one_keeps_the_session() {
        let [at_48, _, at_48_i16, at_44_1] = crate::audio::capture::CAPTURE_ATTEMPTS.map(Some);
        assert!(another_format(at_44_1, at_48), "44.1 to 48 kHz");
        assert!(another_format(at_48, at_44_1), "48 to 44.1 kHz");
        assert!(!another_format(at_48, at_48_i16), "the same rate");
        assert!(!another_format(at_44_1, None), "unreadable now");
        assert!(!another_format(None, at_48), "unreadable at the start");
    }

    // covers: S329, S21
    #[test]
    fn a_capture_that_fails_its_last_try_stops_as_before() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceGone));
        poll_quietly(&mut backend, RESTART_TRIES * RESTART_DELAY_POLLS);
        assert_eq!(
            playing(&backend),
            [HEADPHONES, SPEAKERS],
            "the outputs play on through the tries"
        );
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(BackendError::DeviceGone),
            }]
        );
        assert_eq!(backend.driver().capture_attempts(), 1 + 5);
        assert_eq!(backend.running_source(), None);
        assert!(playing(&backend).is_empty());
    }

    /// The UI polls in `seconds`.
    fn polls_in(seconds: u64) -> u32 {
        let polls = Duration::from_secs(seconds).as_millis()
            / super::super::outputs::POLL_PERIOD.as_millis();
        u32::try_from(polls).expect("a test's span")
    }

    /// The PC sleeps two hours while the session runs: Windows tells of the
    /// suspend before and of the resume after.
    fn sleep_two_hours(backend: &mut MockBackend) {
        backend.notify_power(PowerNotice::Suspend);
        poll_quietly(backend, 1);
        backend.pass_wall_time(Duration::from_secs(2 * 3600));
        backend.notify_power(PowerNotice::Resume);
    }

    /// Polls, expecting no event, until the capture was tried once more, at
    /// most `polls` times.
    fn poll_until_tried(backend: &mut MockBackend, polls: u32) {
        let goal = backend.driver().capture_attempts() + 1;
        for _ in 0..polls {
            poll_quietly(backend, 1);
            if backend.driver().capture_attempts() >= goal {
                return;
            }
        }
        panic!("not tried again within {polls} polls");
    }

    /// Sets when the running session's unwatched app was last checked.
    fn set_app_checked(backend: &mut MockBackend, at: Option<Instant>) {
        backend
            .session
            .as_mut()
            .and_then(|session| session.unwatched.as_mut())
            .expect("the app is checked")
            .checked = at;
    }

    // covers: S332
    #[test]
    fn a_capture_lost_after_a_resume_keeps_trying_until_60_s_after_it() {
        let (mut backend, log, dir) = logged_backend("controller-resume-notice");
        backend.start(&SourceId::WholeSystem).unwrap();
        sleep_two_hours(&mut backend);
        // Windows audio isn't back yet: every try fails for 40 s.
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceGone));
        poll_quietly(&mut backend, polls_in(40));
        assert_eq!(
            backend.running_source(),
            Some(SourceId::WholeSystem),
            "streaming stays on"
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        let tries = backend.driver().capture_attempts();
        assert!(
            tries >= (polls_in(40) / RESTART_DELAY_POLLS) as usize,
            "tried at the usual spacing: {tries} tries"
        );
        // A try that doesn't answer in time waits 10 s for the next one.
        backend.refuse_captures(None);
        backend.refuse_next_capture(BackendError::NotResponding);
        poll_until_tried(&mut backend, RESTART_DELAY_POLLS);
        let tries = backend.driver().capture_attempts();
        assert!(!backend.driver().capture_running());
        poll_quietly(&mut backend, STALL_RETRY_POLLS - 1);
        assert_eq!(backend.driver().capture_attempts(), tries, "not yet");
        poll_quietly(&mut backend, 1);
        assert!(backend.driver().capture_running(), "it plays again");
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_in_order(
            &logged(&log, &dir),
            &[
                "the PC is going to sleep",
                "the PC woke after 7200 s asleep, as Windows' resume notice said",
            ],
        );
    }

    /// Streams with Resume Playback After Sleep `on`, Spotify read playing.
    fn streaming_with_spotify(
        name: &str,
        on: bool,
    ) -> (MockBackend, FakeReader, DebugLog, PathBuf) {
        let (mut backend, log, dir) = logged_backend(name);
        let reader = FakeReader::with_icon(b"icon");
        backend.set_track_reader(reader.reader());
        backend.set_receiver_labels(shared_labels());
        backend.set_resume_after_sleep(on);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        reader.read(Some(track("Spotify.exe", "Song", true, None)));
        backend.poll();
        (backend, reader, log, dir)
    }

    /// The wake's poll, then one more with Spotify still read paused.
    fn wake_with_spotify_paused(backend: &mut MockBackend, reader: &FakeReader) {
        reader.read(Some(track("Spotify.exe", "Song", false, None)));
        backend.poll();
        reader.read(Some(track("Spotify.exe", "Song", false, None)));
        backend.poll();
    }

    // covers: S465
    #[test]
    fn the_wake_sends_play_to_the_player_that_played_at_the_sleep() {
        let (mut backend, reader, log, dir) =
            streaming_with_spotify("controller-wake-resume", true);
        backend.notify_power(PowerNotice::Suspend);
        backend.poll();
        backend.pass_wall_time(Duration::from_secs(3600));
        backend.notify_power(PowerNotice::Resume);
        wake_with_spotify_paused(&mut backend, &reader);
        assert_eq!(reader.take_sent(), [Transport::Play]);
        backend.poll();
        assert!(reader.take_sent().is_empty(), "sent once");
        assert_in_order(
            &logged(&log, &dir),
            &[
                "resume after sleep: noted Spotify.exe playing",
                "resume after sleep: play sent to Spotify.exe",
            ],
        );
    }

    // covers: S170 (no line holds a path under the user's profile)
    #[test]
    fn the_log_names_the_player_of_a_wake_whose_id_is_a_path_by_its_file() {
        const PLAYER: &str = r"D:\Profiles\me\player.exe";
        let (mut backend, reader, log, dir) =
            streaming_with_spotify("controller-wake-resume-path", true);
        reader.read(Some(track(PLAYER, "Other Song", true, None)));
        backend.poll();
        backend.notify_power(PowerNotice::Suspend);
        backend.poll();
        backend.notify_power(PowerNotice::Resume);
        for _ in 0..2 {
            reader.read(Some(track(PLAYER, "Other Song", false, None)));
            backend.poll();
        }
        assert_eq!(reader.take_sent(), [Transport::Play]);
        let said = logged(&log, &dir);
        assert_in_order(
            &said,
            &[
                "from the session of player.exe",
                "resume after sleep: noted player.exe playing",
                "resume after sleep: play sent to player.exe",
            ],
        );
        assert!(
            !said.iter().any(|line| line.contains("Profiles")),
            "{said:#?}"
        );
    }

    // covers: S465
    #[test]
    fn an_airplay_speaker_playing_at_the_sleep_counts_back_only_once_it_plays_again() {
        let (mut backend, reader, _log, _dir) =
            streaming_with_spotify("controller-wake-resume-airplay", true);
        let fake = FakeAirPlay::new();
        backend.set_airplay(fake.link(), None);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        fake.appear(&kitchen);
        backend.poll();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        fake.state(&kitchen, SpeakerState::Playing);
        backend.poll();
        backend.notify_power(PowerNotice::Suspend);
        backend.poll();
        backend.pass_wall_time(Duration::from_secs(3600));
        backend.notify_power(PowerNotice::Resume);
        wake_with_spotify_paused(&mut backend, &reader);
        assert!(
            reader.take_sent().is_empty(),
            "the sender has not reported the drop yet"
        );
        fake.fail(&kitchen, ErrorKind::Unreachable);
        backend.poll();
        fake.state(&kitchen, SpeakerState::Playing);
        wake_with_spotify_paused(&mut backend, &reader);
        assert_eq!(reader.take_sent(), [Transport::Play]);
    }

    // A speaker switched on whose record lapsed over the sleep stays in the
    // sender (P215) and is still waited for, as the Mac waits for every
    // switched-on AirPlay speaker (`playableAirPlay`), listed or not.
    // covers: S465
    #[test]
    fn the_wake_waits_for_a_switched_on_airplay_speaker_not_listed_yet() {
        let (mut backend, reader, _log, _dir) =
            streaming_with_spotify("controller-wake-resume-unlisted", true);
        let fake = FakeAirPlay::new();
        backend.set_airplay(fake.link(), None);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        fake.appear(&kitchen);
        backend.poll();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        fake.state(&kitchen, SpeakerState::Playing);
        backend.poll();
        backend.notify_power(PowerNotice::Suspend);
        backend.poll();
        backend.pass_wall_time(Duration::from_secs(3600));
        backend.notify_power(PowerNotice::Resume);
        fake.gone(&kitchen);
        fake.state(&kitchen, SpeakerState::Unannounced);
        wake_with_spotify_paused(&mut backend, &reader);
        assert!(
            reader.take_sent().is_empty(),
            "the switched-on speaker has not played since the wake"
        );
        fake.appear(&kitchen);
        fake.state(&kitchen, SpeakerState::Playing);
        wake_with_spotify_paused(&mut backend, &reader);
        assert_eq!(reader.take_sent(), [Transport::Play]);
    }

    // The jump reads as a wake (S332), but `Instant` ran no hour.
    // covers: P262
    #[test]
    fn a_clock_set_an_hour_forward_takes_no_time_from_the_standby_run() {
        use crate::audio::airplay::tests::{denon_receiver, unanswered};

        let mut backend = backend();
        let fake = FakeAirPlay::new();
        backend.set_airplay(fake.link(), None);
        let den = denon_receiver();
        fake.appear(&den);
        backend.poll();
        backend.set_airplay_enabled(&id_of(&den), true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        fake.state(&den, SpeakerState::Playing);
        backend.poll();
        unanswered(&fake, &den);
        backend.poll();
        backend.pass_wall_time(Duration::from_secs(3600));
        backend.poll();
        let airplay = backend.airplay.as_mut().unwrap();
        assert!(
            airplay.update_standby(Instant::now() + Duration::from_secs(40)),
            "the hint shows 40 s into the run"
        );
    }

    // covers: S465
    #[test]
    fn a_wake_the_clock_shows_sends_play_without_a_suspend_notice() {
        let (mut backend, reader, _log, _dir) =
            streaming_with_spotify("controller-wake-resume-clock", true);
        backend.pass_wall_time(Duration::from_secs(3600));
        wake_with_spotify_paused(&mut backend, &reader);
        assert_eq!(reader.take_sent(), [Transport::Play]);
    }

    // covers: S465
    #[test]
    fn the_wake_waits_for_a_lost_capture_to_run_again() {
        let (mut backend, reader, _log, _dir) =
            streaming_with_spotify("controller-wake-resume-reopen", true);
        backend.notify_power(PowerNotice::Suspend);
        backend.poll();
        backend.notify_power(PowerNotice::Resume);
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceGone));
        wake_with_spotify_paused(&mut backend, &reader);
        assert!(!backend.driver().capture_running());
        assert!(reader.take_sent().is_empty(), "nothing while it reopens");

        backend.refuse_captures(None);
        for _ in 0..polls_in(10) {
            if backend.driver().capture_running() {
                break;
            }
            backend.poll();
        }
        assert!(backend.driver().capture_running());
        wake_with_spotify_paused(&mut backend, &reader);
        assert_eq!(reader.take_sent(), [Transport::Play]);
    }

    // covers: S465
    #[test]
    fn the_wake_sends_nothing_with_the_switch_off_or_after_a_press() {
        let (mut backend, reader, _log, _dir) =
            streaming_with_spotify("controller-wake-resume-off", false);
        backend.notify_power(PowerNotice::Suspend);
        backend.poll();
        backend.notify_power(PowerNotice::Resume);
        wake_with_spotify_paused(&mut backend, &reader);
        assert!(reader.take_sent().is_empty());

        let (mut backend, reader, log, dir) =
            streaming_with_spotify("controller-wake-resume-pressed", true);
        backend.notify_power(PowerNotice::Suspend);
        backend.poll();
        backend.notify_power(PowerNotice::Resume);
        backend.airplay_play_pause_pressed("Spotify.exe", false);
        wake_with_spotify_paused(&mut backend, &reader);
        assert!(reader.take_sent().is_empty());
        assert_in_order(
            &logged(&log, &dir),
            &["resume after sleep: skipped for Spotify.exe, the user acted"],
        );
    }

    // covers: S332, S329, S21
    #[test]
    fn a_capture_still_failing_60_s_after_a_resume_stops_as_before() {
        let (mut backend, log, dir) = logged_backend("controller-resume-window");
        backend.start(&SourceId::WholeSystem).unwrap();
        sleep_two_hours(&mut backend);
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceGone));
        poll_quietly(&mut backend, polls_in(60) - 1);
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
        // Once the window has ended, the tries of S329 it had left when it
        // was lost follow, and the last stops streaming with the notice of a
        // capture that couldn't start.
        let mut events = Vec::new();
        for _ in 0..RESTART_TRIES * RESTART_DELAY_POLLS {
            events.extend(backend.poll());
        }
        assert_eq!(
            events,
            [BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(BackendError::DeviceGone),
            }]
        );
        assert_eq!(backend.running_source(), None);
        assert!(playing(&backend).is_empty());
        assert_in_order(
            &logged(&log, &dir),
            &[
                "the PC woke after",
                "the 60 s after the wake are over: the capture is still being opened again",
                "the capture couldn't open again: ",
            ],
        );
    }

    // covers: S332
    #[test]
    fn a_poll_10_s_of_wall_time_after_the_last_counts_as_a_resume() {
        // Polls 9 s apart are a slow UI, not a sleep: the tries of S329.
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceGone));
        let mut events = Vec::new();
        for _ in 0..=RESTART_TRIES * RESTART_DELAY_POLLS {
            backend.pass_wall_time(Duration::from_secs(9));
            events.extend(backend.poll());
        }
        assert_eq!(
            events,
            [BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(BackendError::DeviceGone),
            }]
        );

        // Without a notice, a poll more than 10 s after the last one counts
        // as a resume: the lost capture gets the resume window.
        let (mut backend, log, dir) = logged_backend("controller-resume-clock");
        backend.start(&SourceId::WholeSystem).unwrap();
        poll_quietly(&mut backend, 1);
        backend.pass_wall_time(Duration::from_secs(11));
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceGone));
        poll_quietly(&mut backend, polls_in(30));
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
        backend.refuse_captures(None);
        poll_quietly(&mut backend, RESTART_DELAY_POLLS);
        assert!(backend.driver().capture_running());
        assert_in_order(
            &logged(&log, &dir),
            &["the PC woke after 11 s asleep, as the clock showed"],
        );
    }

    // covers: S332
    #[test]
    fn a_suspend_that_polls_go_on_after_for_10_s_ends_as_a_resume() {
        // A suspend notice with polls going on after it for 10 s ends as a
        // resume too, so a capture lost meanwhile isn't left waiting.
        let mut suspended = backend();
        suspended.start(&SourceId::WholeSystem).unwrap();
        suspended.notify_power(PowerNotice::Suspend);
        suspended.fail_capture(BackendError::DeviceGone);
        for _ in 0..=10 {
            poll_quietly(&mut suspended, 1);
            suspended.pass_wall_time(Duration::from_secs(1));
        }
        assert_eq!(
            suspended.driver().capture_attempts(),
            1,
            "no try while it sleeps"
        );
        poll_quietly(&mut suspended, 1 + RESTART_DELAY_POLLS);
        assert!(suspended.driver().capture_running());
    }

    // covers: S332, S139 (an output lost across a sleep takes the usual path)
    #[test]
    fn an_output_lost_after_a_suspend_notice_is_tried_at_the_resume() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.notify_power(PowerNotice::Suspend);
        poll_quietly(&mut backend, 1);
        let tries = backend.driver().renderer_attempts(HEADPHONES);
        backend.end_renderer(HEADPHONES);
        backend.poll();
        assert_eq!(
            backend.driver().renderer_attempts(HEADPHONES),
            tries,
            "no try while it sleeps"
        );
        backend.pass_wall_time(Duration::from_secs(2 * 3600));
        backend.notify_power(PowerNotice::Resume);
        backend.poll();
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S332, S329, S139 (a capture lost after the resume window gets the usual tries)
    #[test]
    fn a_capture_lost_as_the_resume_window_ends_gets_the_usual_tries() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        sleep_two_hours(&mut backend);
        poll_quietly(&mut backend, polls_in(60) - 1);
        // Lost at the window's last poll: its tries fall after the window.
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceGone));
        poll_quietly(&mut backend, RESTART_TRIES * RESTART_DELAY_POLLS);
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(BackendError::DeviceGone),
            }]
        );
        assert_eq!(backend.driver().capture_attempts(), 1 + 5);
    }

    // covers: S332, S329
    #[test]
    fn polls_held_by_starts_that_dont_answer_are_no_resume() {
        let (mut backend, log, dir) = logged_backend("controller-resume-hung");
        backend.start(&SourceId::WholeSystem).unwrap();
        // Both outputs' streams end, and their starts again each hold the
        // poll 11 s without an answer.
        backend.hang_output_starts_for(Duration::from_secs(11));
        backend.fail_output(SPEAKERS, Some(BackendError::NotResponding));
        backend.fail_output(HEADPHONES, Some(BackendError::NotResponding));
        backend.end_renderer(SPEAKERS);
        backend.end_renderer(HEADPHONES);
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceGone));
        // The capture gets the tries of S329, not a resume window.
        let mut events = Vec::new();
        for _ in 0..=RESTART_TRIES * RESTART_DELAY_POLLS {
            events.extend(backend.poll());
        }
        assert!(
            events.contains(&BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(BackendError::DeviceGone),
            }),
            "{events:?}"
        );
        let lines = logged(&log, &dir);
        assert!(
            !lines.iter().any(|line| line.contains("the PC woke")),
            "{lines:?}"
        );
    }

    // covers: S332
    #[test]
    fn a_wall_clock_set_back_11_s_is_no_resume() {
        let (mut backend, log, dir) = logged_backend("controller-resume-clock-back");
        backend.start(&SourceId::WholeSystem).unwrap();
        poll_quietly(&mut backend, 1);
        backend.set_wall_clock_back(Duration::from_secs(11));
        backend.poll();
        let lines = logged(&log, &dir);
        assert!(
            !lines.iter().any(|line| line.contains("the PC woke")),
            "{lines:?}"
        );
    }

    // covers: S332
    #[test]
    fn a_ui_loop_held_24_s_while_the_pc_stays_awake_is_no_resume() {
        let (mut backend, log, dir) = logged_backend("controller-resume-held-loop");
        backend.start(&SourceId::WholeSystem).unwrap();
        poll_quietly(&mut backend, 1);
        backend.hold_ui_loop(Duration::from_secs(24));
        backend.poll();
        let lines = logged(&log, &dir);
        assert!(
            !lines.iter().any(|line| line.contains("the PC woke")),
            "{lines:?}"
        );
    }

    // covers: S332, S329
    #[test]
    fn a_menu_held_30_s_hands_on_what_queued_and_burns_no_capture_try() {
        let (mut backend, log, dir) = logged_backend("controller-menu-held");
        let fake = FakeAirPlay::new();
        backend.set_airplay(fake.link(), None);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        fake.appear(&kitchen);
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        poll_quietly(&mut backend, 1);
        // Both queue while a native menu holds the polls 30 s, longer than
        // the 5 tries of S329 take.
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceGone));
        fake.gone(&kitchen);
        backend.hold_ui_loop(Duration::from_secs(30));
        assert_eq!(backend.poll(), [BackendEvent::AirPlayChanged]);
        assert!(backend.airplay_speakers().is_empty());
        assert_eq!(backend.driver().capture_attempts(), 1);
        poll_until_tried(&mut backend, RESTART_DELAY_POLLS);
        assert_eq!(backend.driver().capture_attempts(), 1 + 1, "one try");
        // The other 4 tries follow at their spacing in polls.
        poll_quietly(&mut backend, (RESTART_TRIES - 1) * RESTART_DELAY_POLLS - 1);
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(BackendError::DeviceGone),
            }]
        );
        assert_eq!(backend.driver().capture_attempts(), 1 + 5);
        let lines = logged(&log, &dir);
        assert!(
            !lines.iter().any(|line| line.contains("the PC woke")),
            "{lines:?}"
        );
    }

    // covers: S332, S331, S327
    #[test]
    fn a_refusal_or_an_app_check_never_counts_the_time_asleep() {
        // Refused for all but the last poll of its 30 s before the sleep: at
        // the resume, it gets its whole 30 s again.
        let mut refused = backend();
        refused.fail_output(HEADPHONES, Some(BackendError::DeviceGone));
        refused.start(&SourceId::WholeSystem).unwrap();
        poll_quietly(&mut refused, REFUSED_NOTICE_POLLS - 2);
        sleep_two_hours(&mut refused);
        poll_quietly(&mut refused, REFUSED_NOTICE_POLLS - 1);
        assert!(refused.policy().settings(HEADPHONES).enabled);
        assert_eq!(
            refused.poll(),
            [BackendEvent::OutputRefused {
                id: HEADPHONES.to_owned(),
            }]
        );

        // An unwatched app's check, due as the PC slept, comes a whole
        // interval after the resume.
        let mut watched = backend();
        start_player(&mut watched, true);
        poll_quietly(&mut watched, 1);
        sleep_two_hours(&mut watched);
        watched.quit_app(PLAYER_PID);
        set_app_checked(
            &mut watched,
            Instant::now().checked_sub(MIX_FOLLOW_INTERVAL),
        );
        poll_quietly(&mut watched, 1);
        set_app_checked(
            &mut watched,
            Instant::now().checked_sub(MIX_FOLLOW_INTERVAL),
        );
        assert_eq!(
            watched.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::SourceQuit,
            }]
        );
    }

    const AT_44_1: RenderFormat = RenderFormat {
        rate: 44_100,
        ..crate::audio::mock::MOCK_STREAM.format
    };

    // covers: S330, S138, S140 (an output at another rate reopens alone in it)
    #[test]
    fn a_format_notice_for_a_playing_output_reopens_it_in_the_new_format_in_the_same_poll() {
        let (mut backend, log, dir) = logged_backend("controller-format-notice");
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.change_output_format(HEADPHONES, AT_44_1);
        assert!(backend.poll().is_empty(), "no notice");
        assert_eq!(
            backend.driver().renderers_started(),
            [HEADPHONES, SPEAKERS, HEADPHONES],
            "only that output opens again"
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(backend.playing_format(HEADPHONES), Some(AT_44_1));
        assert!(
            backend.driver().renderers_faded() == 0,
            "an invalidated stream has no fade to play"
        );
        assert_in_order(
            &logged(&log, &dir),
            &[
                "output \"Headphones\" (headphones): its format changed from 48000 Hz, 2 ch (mask \
                 0x3) to 44100 Hz, 2 ch (mask 0x3); it opens again in the new format",
                "output \"Headphones\" (headphones) started: 44100 Hz",
            ],
        );
        poll_quietly(&mut backend, 2);
        assert_eq!(backend.driver().renderers_started().len(), 3);
    }

    // covers: S480, S492
    #[test]
    fn a_format_notice_reaches_the_capture_also_for_an_output_that_doesnt_play() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        poll_quietly(&mut backend, 2);
        assert_eq!(backend.driver().capture_format_changes(), 0);
        backend.notify_output_format("an output that plays the original");
        poll_quietly(&mut backend, 2);
        assert_eq!(backend.driver().capture_format_changes(), 1);
    }

    /// The speakers are stereo, the TV 7.1. The apps' process loopbacks were
    /// opened on the speakers, so Windows converts them for two channels until
    /// they are opened again.
    // covers: S480, S492
    #[cfg(windows)]
    #[test]
    fn a_default_output_moved_to_one_with_other_channels_reaches_the_capture_of_an_app() {
        let told = |backend: &MockBackend| {
            let driver = backend.driver();
            (driver.capture_format_changes(), driver.capture_attempts())
        };
        let mut backend = backend();
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.change_output_format(
            TV,
            RenderFormat {
                channels: 8,
                channel_mask: 0x63f,
                ..crate::audio::mock::MOCK_STREAM.format
            },
        );
        backend.set_default_output(SPEAKERS);
        backend
            .start(&SourceId::Apps {
                root_pids: vec![PLAYER_PID],
                executables: vec!["player.exe".to_owned()],
            })
            .unwrap();
        for _ in 0..3 {
            backend.poll();
        }
        let before = told(&backend);
        backend.set_default_output(TV);
        for _ in 0..3 {
            backend.poll();
        }
        assert_ne!(
            told(&backend),
            before,
            "the capture is neither told of the TV's channels nor started again"
        );
    }

    /// So a loopback that failed to open again is tried once more, also that
    /// of a single app, whose mix nothing else checks.
    // covers: S480
    #[cfg(windows)]
    #[test]
    fn the_regular_check_of_where_apps_play_reaches_the_capture_of_an_app() {
        let mut backend = backend();
        start_player(&mut backend, false);
        backend.check_routing_now();
        assert_eq!(backend.driver().capture_routes(), [None::<String>]);
    }

    // covers: S330
    #[test]
    fn a_format_read_that_doesnt_answer_logs_a_line_and_the_output_opens_again() {
        let (mut backend, log, dir) = logged_backend("controller-format-hang");
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.hang_output_formats();
        backend.disconnect_session(HEADPHONES);
        assert!(backend.poll().is_empty(), "no notice");
        assert_eq!(
            backend.driver().renderers_started(),
            [HEADPHONES, SPEAKERS, HEADPHONES]
        );
        assert_in_order(
            &logged(&log, &dir),
            &[
                "output \"Headphones\" (headphones): Windows audio didn't answer its format read \
                 in time",
                "output \"Headphones\" (headphones): Windows disconnected its stream",
            ],
        );
    }

    // covers: S330
    #[test]
    fn a_format_notice_that_changes_nothing_leaves_the_output_playing() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.notify_output_format(HEADPHONES);
        poll_quietly(&mut backend, 2);
        assert_eq!(backend.driver().renderers_started(), [HEADPHONES, SPEAKERS]);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S330 (a new channel mask or a mix format that turns integer reopens alone)
    #[test]
    fn a_format_notice_that_changes_only_the_mask_or_the_conversion_reopens_in_the_same_poll() {
        let base = crate::audio::mock::MOCK_STREAM.format;
        let masked = RenderFormat {
            channel_mask: 0x603,
            ..base
        };
        let converted = RenderFormat {
            convert: true,
            ..base
        };
        for (format, name) in [(masked, "channel mask"), (converted, "conversion")] {
            let mut backend = backend();
            backend.start(&SourceId::WholeSystem).unwrap();
            backend.change_output_format(HEADPHONES, format);
            assert!(backend.poll().is_empty(), "{name}: no notice");
            assert_eq!(
                backend.driver().renderers_started(),
                [HEADPHONES, SPEAKERS, HEADPHONES],
                "{name}"
            );
            assert_eq!(backend.playing_format(HEADPHONES), Some(format), "{name}");
        }
    }

    #[test]
    fn a_format_that_converts_reads_apart_from_one_that_doesnt() {
        let own = crate::audio::mock::MOCK_STREAM.format;
        let converted = RenderFormat {
            convert: !own.convert,
            ..own
        };
        assert_ne!(describe_format(Some(own)), describe_format(Some(converted)));
    }

    // covers: S330, S177
    #[test]
    fn a_format_reopen_never_moves_another_outputs_hold_back() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        let hold_backs = |backend: &MockBackend| {
            [HEADPHONES, SPEAKERS].map(|id| backend.policy().hold_back_ms(id))
        };
        let before = hold_backs(&backend);
        // A Bluetooth headset moving to its hands-free profile: its session
        // says so before the render thread notices, in the same format here.
        backend.disconnect_session(HEADPHONES);
        assert!(backend.poll().is_empty(), "no notice");
        assert_eq!(
            backend.driver().renderers_started(),
            [HEADPHONES, SPEAKERS, HEADPHONES]
        );
        assert_eq!(hold_backs(&backend), before);
        backend.change_output_format(SPEAKERS, AT_44_1);
        assert!(backend.poll().is_empty(), "no notice");
        assert_eq!(
            backend.driver().renderers_started(),
            [HEADPHONES, SPEAKERS, HEADPHONES, SPEAKERS]
        );
        assert_eq!(hold_backs(&backend), before);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S328, S330
    #[test]
    fn a_format_reopen_keeps_the_outputs_lead_in_the_session_lead() {
        let mut backend = backend();
        backend.set_output_period(HEADPHONES, 9_600);
        backend.set_output_period(SPEAKERS, 480);
        backend.start(&SourceId::WholeSystem).unwrap();
        let before = backend.session_lead();
        // The reopened stream hasn't published a lead of its own yet.
        backend.disconnect_session(HEADPHONES);
        assert!(backend.poll().is_empty(), "no notice");
        assert_eq!(
            backend.driver().renderers_started(),
            [HEADPHONES, SPEAKERS, HEADPHONES]
        );
        assert_eq!(backend.session_lead(), before);
    }

    // covers: S330, S68
    #[test]
    fn a_session_disconnected_with_its_device_unplugged_is_lost() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        // Its session says so before its render thread notices.
        backend.disconnect_session(HEADPHONES);
        backend.disconnect_output_unnoticed(HEADPHONES);
        let events = backend.poll();
        assert!(
            events.contains(&BackendEvent::OutputLost {
                id: HEADPHONES.to_owned(),
            }),
            "{events:?}"
        );
        assert_eq!(playing(&backend), [SPEAKERS]);
        assert!(backend.policy().settings(HEADPHONES).enabled, "it stays on");
    }

    const BUDS: &str = "buds";

    /// Lists Bluetooth earbuds after the first read and switches them on one
    /// poll later, which starts them while a session runs.
    fn fresh_buds(backend: &mut MockBackend) {
        backend.connect_output_as(BUDS, "Buds", OutputKind::Bluetooth);
        backend.poll();
        backend.poll();
        backend.set_output_enabled(BUDS, true).unwrap();
    }

    fn starts_of(backend: &MockBackend, id: &str) -> usize {
        backend
            .driver()
            .renderers_started()
            .iter()
            .filter(|started| *started == id)
            .count()
    }

    // covers: S325
    #[test]
    fn a_fresh_bluetooth_output_restarts_once_2_s_after_its_start() {
        let (mut backend, log, dir) = logged_backend("controller-fresh-link");
        backend.start(&SourceId::WholeSystem).unwrap();
        fresh_buds(&mut backend);
        assert_eq!(starts_of(&backend, BUDS), 1);
        poll_quietly(&mut backend, 3);
        assert_eq!(backend.driver().renderers_faded(), 0, "not before 2 s");
        poll_quietly(&mut backend, 1);
        assert_eq!(
            backend.driver().renderers_faded(),
            1,
            "it fades out 2 s after its start"
        );
        // The mock plays a fade at once; then it rests 1 s.
        for _ in 0..2 {
            poll_quietly(&mut backend, 1);
            assert_eq!(starts_of(&backend, BUDS), 1, "it rests");
        }
        poll_quietly(&mut backend, 1);
        assert_eq!(starts_of(&backend, BUDS), 2, "then starts again");
        assert_eq!(playing(&backend), [BUDS, HEADPHONES, SPEAKERS]);
        poll_quietly(&mut backend, 20);
        assert_eq!(starts_of(&backend, BUDS), 2, "once");
        assert_eq!(backend.driver().renderers_faded(), 1);
        assert_eq!(
            backend.driver().renderers_started().len(),
            4,
            "the others play on"
        );
        assert_in_order(
            &logged(&log, &dir),
            &[
                "output \"Buds\" (buds) started: ",
                "output \"Buds\" (buds): its Bluetooth link came up 0.5 s before this start; \
                 it restarts once 2 s from now",
                "output \"Buds\" (buds) restarts: its Bluetooth link was new when it started",
                "output \"Buds\" (buds) started: ",
                "output \"Buds\" (buds): it plays as is: its Bluetooth link isn't new",
            ],
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S325
    #[test]
    fn a_bluetooth_output_listed_at_launch_starts_as_is_and_one_started_after_4_s_restarts() {
        let mut at_launch = MockBackend::empty();
        at_launch.connect_output_as(BUDS, "Buds", OutputKind::Bluetooth);
        at_launch.set_output_enabled(BUDS, true).unwrap();
        at_launch.list_outputs().unwrap();
        at_launch.start(&SourceId::WholeSystem).unwrap();
        poll_quietly(&mut at_launch, 20);
        assert_eq!(at_launch.driver().renderers_started(), [BUDS]);
        assert_eq!(at_launch.driver().renderers_faded(), 0);

        let mut later = backend();
        later.start(&SourceId::WholeSystem).unwrap();
        later.connect_output_as(BUDS, "Buds", OutputKind::Bluetooth);
        later.poll();
        poll_quietly(&mut later, 8);
        later.set_output_enabled(BUDS, true).unwrap();
        poll_quietly(&mut later, 20);
        assert_eq!(starts_of(&later, BUDS), 2);
        assert_eq!(later.driver().renderers_faded(), 1);
    }

    // covers: S325
    #[test]
    fn a_wired_output_that_just_appeared_starts_as_is() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.connect_output_as(USB_OUTPUT, "USB DAC", OutputKind::Usb);
        backend.poll();
        backend.poll();
        backend.set_output_enabled(USB_OUTPUT, true).unwrap();
        poll_quietly(&mut backend, 20);
        assert_eq!(starts_of(&backend, USB_OUTPUT), 1);
        assert_eq!(backend.driver().renderers_faded(), 0);
    }

    // covers: S325, S177
    #[test]
    fn a_fresh_link_restart_never_moves_another_outputs_hold_back() {
        let mut backend = MockBackend::empty();
        backend.connect_output_as(BUILT_IN, "Speakers", OutputKind::BuiltIn);
        backend.connect_output_as(USB, "USB Speaker", OutputKind::Usb);
        backend.set_output_enabled(BUILT_IN, true).unwrap();
        backend.set_output_enabled(USB, true).unwrap();
        backend.set_output_delay(USB, 150.0);
        backend.set_output_delay(BUDS, -250.0);
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        fresh_buds(&mut backend);
        let others = |backend: &MockBackend| {
            [BUILT_IN, USB].map(|id| {
                (
                    backend.policy().hold_back_ms(id),
                    delay_frames(backend, id) / 48,
                )
            })
        };
        assert_eq!(others(&backend), [(250.0, 250), (400.0, 400)]);
        for _ in 0..30 {
            poll_quietly(&mut backend, 1);
            assert_eq!(others(&backend), [(250.0, 250), (400.0, 400)]);
        }
        assert_eq!(starts_of(&backend, BUDS), 2, "it restarted");
        assert_eq!(delay_frames(&backend, BUDS), 0);
    }

    // covers: S325, S328, S177
    #[test]
    fn every_output_plays_its_hold_back_through_a_bluetooth_drop_past_10_s_and_its_return() {
        let mut backend = MockBackend::empty();
        backend.connect_output_as(BUILT_IN, "Speakers", OutputKind::BuiltIn);
        backend.connect_output_as(USB, "USB Speaker", OutputKind::Usb);
        backend.connect_output_as(BUDS, "Buds", OutputKind::Bluetooth);
        for id in [BUILT_IN, USB, BUDS] {
            backend.set_output_enabled(id, true).unwrap();
        }
        backend.set_output_delay(USB, 150.0);
        backend.set_output_delay(BUDS, -250.0);
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        let off = |backend: &MockBackend, when: &str| {
            for id in playing(backend) {
                let wanted = backend.policy().hold_back_ms(&id);
                let real = delay_frames(backend, &id);
                assert!(
                    (real - (wanted * 48.0) as i64).abs() <= 1,
                    "{when}: {id} plays {real} frames, its hold-back is {wanted} ms"
                );
            }
        };
        run_polls(&mut backend, 10);
        off(&backend, "before the drop");
        backend.disconnect_output(BUDS);
        for _ in 0..24 {
            backend.poll();
            off(&backend, "lost");
        }
        backend.connect_output_as(BUDS, "Buds", OutputKind::Bluetooth);
        for _ in 0..40 {
            backend.poll();
            off(&backend, "back");
        }
        assert!(playing(&backend).contains(&BUDS.to_owned()));
        assert_eq!(delay_frames(&backend, BUILT_IN) / 48, 250);
    }

    // covers: S325
    #[test]
    fn switching_it_off_or_ending_the_session_cancels_the_restart() {
        // Switched off before its restart, it stays off; on again, it plays
        // as is.
        let mut switched = backend();
        switched.start(&SourceId::WholeSystem).unwrap();
        fresh_buds(&mut switched);
        poll_quietly(&mut switched, 2);
        switched.set_output_enabled(BUDS, false).unwrap();
        poll_quietly(&mut switched, 20);
        assert_eq!(starts_of(&switched, BUDS), 1);
        switched.set_output_enabled(BUDS, true).unwrap();
        poll_quietly(&mut switched, 20);
        assert_eq!(starts_of(&switched, BUDS), 2, "no restart");
        assert_eq!(switched.driver().renderers_faded(), 1, "the switch-off");

        // A session that ends while the restart's fade plays leaves nothing
        // behind: the next session starts the output at once, as is.
        let mut ended = backend();
        ended.start(&SourceId::WholeSystem).unwrap();
        fresh_buds(&mut ended);
        poll_quietly(&mut ended, 4);
        assert_eq!(ended.driver().renderers_faded(), 1, "the restart's fade");
        ended.stop();
        poll_quietly(&mut ended, 1);
        ended.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(starts_of(&ended, BUDS), 2, "started with the session");
        poll_quietly(&mut ended, 20);
        assert_eq!(starts_of(&ended, BUDS), 2);
    }

    // covers: S412
    #[test]
    fn no_airplay_session_starts_while_the_pc_sleeps_and_its_failures_post_no_notice() {
        let trouble = |events: Vec<BackendEvent>| {
            events
                .iter()
                .any(|event| matches!(event, BackendEvent::AirPlayTrouble { .. }))
        };
        let (mut backend, fake, kitchen) = with_airplay();
        let office = device(2, "Office", OPEN_TXT);
        fake.appear(&office);
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        fake.state(&kitchen, SpeakerState::Playing);
        backend.poll();
        fake.take_calls();
        backend.notify_power(PowerNotice::Suspend);
        backend.poll();
        backend.set_airplay_enabled(&id_of(&office), true).unwrap();
        fake.lose(&kitchen, ErrorKind::Unreachable);
        assert!(
            !trouble(backend.poll()),
            "no notice for a loss while asleep"
        );
        let added = |calls: &[Call], speaker: &Device| {
            calls
                .iter()
                .any(|call| matches!(call, Call::Add { id, .. } if *id == id_of(speaker)))
        };
        let calls = fake.take_calls();
        assert!(!added(&calls, &office), "no start while asleep");
        backend.pass_wall_time(Duration::from_secs(2 * 3600));
        backend.notify_power(PowerNotice::Resume);
        backend.poll();
        let calls = fake.take_calls();
        assert!(added(&calls, &office), "started at the resume");
        // The loss after the wake counts from its first failure.
        fake.fail(&kitchen, ErrorKind::Unreachable);
        fake.fail(&kitchen, ErrorKind::Unreachable);
        assert!(!trouble(backend.poll()));
        fake.fail(&kitchen, ErrorKind::Unreachable);
        assert!(trouble(backend.poll()));
    }

    // covers: S412
    #[test]
    fn a_cast_speakers_connect_failures_while_the_pc_sleeps_count_nothing_toward_turning_it_off() {
        use audiosync_cast::error::ConnectError;

        use crate::audio::cast::tests::{FakeCast, KITCHEN, connect_failed};
        let off = |events: Vec<BackendEvent>| {
            events
                .iter()
                .any(|event| matches!(event, BackendEvent::CastFailed { .. }))
        };
        let mut backend = backend();
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        cast.report(connect_failed(1, KITCHEN, ConnectError::NoStatus));
        assert!(!off(backend.poll()));
        backend.notify_power(PowerNotice::Suspend);
        backend.poll();
        for _ in 0..3 {
            cast.report(connect_failed(1, KITCHEN, ConnectError::NoStatus));
        }
        assert!(!off(backend.poll()), "no failure counts while asleep");
        backend.pass_wall_time(Duration::from_secs(2 * 3600));
        backend.notify_power(PowerNotice::Resume);
        backend.poll();
        // The failure before the sleep still counts.
        cast.report(connect_failed(1, KITCHEN, ConnectError::NoStatus));
        assert!(!off(backend.poll()));
        cast.report(connect_failed(1, KITCHEN, ConnectError::NoStatus));
        assert!(off(backend.poll()));
    }

    // covers: S325, S332
    #[test]
    fn a_sleep_cancels_a_fresh_link_restart_and_the_output_plays_on() {
        let noticed = |backend: &mut MockBackend| sleep_two_hours(backend);
        let by_clock = |backend: &mut MockBackend| {
            backend.pass_wall_time(Duration::from_secs(11));
        };
        let sleeps: [&dyn Fn(&mut MockBackend); 2] = [&noticed, &by_clock];
        for sleep in sleeps {
            let mut backend = backend();
            backend.start(&SourceId::WholeSystem).unwrap();
            fresh_buds(&mut backend);
            poll_quietly(&mut backend, 1);
            sleep(&mut backend);
            poll_quietly(&mut backend, 20);
            assert_eq!(starts_of(&backend, BUDS), 1, "no restart");
            assert_eq!(backend.driver().renderers_faded(), 0);
            assert_eq!(playing(&backend), [BUDS, HEADPHONES, SPEAKERS]);
        }
    }

    /// Bluetooth earbuds listed at launch, so on a settled link, playing.
    fn settled_buds() -> MockBackend {
        let mut backend = MockBackend::empty();
        backend.connect_output_as(BUDS, "Buds", OutputKind::Bluetooth);
        backend.set_output_enabled(BUDS, true).unwrap();
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend
    }

    // covers: S325, S326, S68
    #[test]
    fn a_bluetooth_output_reopened_after_a_stall_or_a_loss_restarts_once_2_s_later() {
        let stall = |backend: &mut MockBackend| backend.stall_renderer(BUDS, FULL_STALL);
        let loss = |backend: &mut MockBackend| backend.end_renderer(BUDS);
        let causes: [&dyn Fn(&mut MockBackend); 2] = [&stall, &loss];
        for cause in causes {
            let mut backend = settled_buds();
            cause(&mut backend);
            poll_quietly(&mut backend, 1);
            assert_eq!(starts_of(&backend, BUDS), 2, "reopened at once");
            poll_quietly(&mut backend, 3);
            assert_eq!(backend.driver().renderers_faded(), 0, "not before 2 s");
            poll_quietly(&mut backend, 1);
            assert_eq!(backend.driver().renderers_faded(), 1, "its restart");
            poll_quietly(&mut backend, 3);
            assert_eq!(starts_of(&backend, BUDS), 3, "then it starts again");
            poll_quietly(&mut backend, 20);
            assert_eq!(starts_of(&backend, BUDS), 3, "once");
        }
    }

    // covers: S325, S332
    #[test]
    fn a_sleep_or_a_switch_off_cancels_the_restart_after_a_stall() {
        let mut slept = settled_buds();
        slept.stall_renderer(BUDS, FULL_STALL);
        poll_quietly(&mut slept, 2);
        sleep_two_hours(&mut slept);
        poll_quietly(&mut slept, 20);
        assert_eq!(starts_of(&slept, BUDS), 2, "no restart");
        assert_eq!(slept.driver().renderers_faded(), 0);

        let mut switched = settled_buds();
        switched.stall_renderer(BUDS, FULL_STALL);
        poll_quietly(&mut switched, 2);
        switched.set_output_enabled(BUDS, false).unwrap();
        poll_quietly(&mut switched, 20);
        assert_eq!(starts_of(&switched, BUDS), 2, "no restart");
        assert_eq!(switched.driver().renderers_faded(), 1, "the switch-off");
    }

    // covers: S325, S330, S68
    #[test]
    fn a_stream_ended_by_a_format_change_is_no_new_link_and_one_by_a_device_removal_is() {
        // Windows disconnects the session and the render thread ends too.
        let mut reformatted = settled_buds();
        reformatted.change_output_format(BUDS, AT_44_1);
        reformatted.disconnect_session(BUDS);
        reformatted.end_renderer(BUDS);
        poll_quietly(&mut reformatted, 20);
        assert_eq!(starts_of(&reformatted, BUDS), 2, "reopened, no restart");
        assert_eq!(reformatted.driver().renderers_faded(), 0);

        let mut removed = settled_buds();
        removed.disconnect_session(BUDS);
        removed.end_renderer(BUDS);
        poll_quietly(&mut removed, 20);
        assert_eq!(starts_of(&removed, BUDS), 3, "reopened, then restarted");
        assert_eq!(removed.driver().renderers_faded(), 1);
    }

    // covers: S325, S68
    #[test]
    fn an_output_whose_device_leaves_as_its_restart_rest_ends_is_lost() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        fresh_buds(&mut backend);
        // Fade out, release, then the first of its two polls of rest.
        poll_quietly(&mut backend, 6);
        assert_eq!(starts_of(&backend, BUDS), 1);
        backend.disconnect_output(BUDS);
        let events = backend.poll();
        assert!(
            events.contains(&BackendEvent::OutputLost {
                id: BUDS.to_owned(),
            }),
            "{events:?}"
        );
        assert_eq!(starts_of(&backend, BUDS), 1);
        assert!(backend.policy().settings(BUDS).enabled, "it stays on");
    }

    /// Polls `count` times, whatever the events.
    fn run_polls(backend: &mut MockBackend, count: u32) {
        for _ in 0..count {
            backend.poll();
        }
    }

    /// The earbuds leave the list and come back a poll later.
    fn power_cycle_buds(backend: &mut MockBackend) {
        backend.disconnect_output(BUDS);
        backend.poll();
        backend.connect_output_as(BUDS, "Buds", OutputKind::Bluetooth);
        backend.poll();
    }

    fn buds_restarts(backend: &MockBackend) -> (usize, usize) {
        (starts_of(backend, BUDS), backend.driver().renderers_faded())
    }

    // covers: S325
    #[test]
    fn a_bluetooth_output_back_mid_session_restarts_once_and_not_at_305_s() {
        let (mut backend, log, dir) = logged_backend("controller-no-calm-restart");
        backend.connect_output_as(BUDS, "Buds", OutputKind::Bluetooth);
        backend.set_output_enabled(BUDS, true).unwrap();
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        power_cycle_buds(&mut backend);
        run_polls(&mut backend, 20);
        assert_eq!(
            buds_restarts(&backend),
            (3, 1),
            "back, then its 2 s restart"
        );
        run_polls(&mut backend, 2000);
        assert_eq!(buds_restarts(&backend), (3, 1), "nothing at 305 s");
        assert!(playing(&backend).contains(&BUDS.to_owned()));
        let lines = logged(&log, &dir);
        assert!(
            !lines.iter().any(|line| line.contains("quiet restart")),
            "{lines:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    fn microphone(backend: &mut MockBackend) -> SourceId {
        backend.connect_input("mic", "Microphone", "USB");
        SourceId::Input {
            endpoint_id: "mic".to_owned(),
        }
    }

    // covers: S333
    #[test]
    fn a_capture_start_on_a_busy_input_fails_with_the_busy_reason() {
        let mut backend = backend();
        let source = microphone(&mut backend);
        backend.refuse_captures(Some(BackendError::DeviceBusy));
        assert_eq!(backend.start(&source), Err(BackendError::DeviceBusy));
        assert_eq!(backend.running_source(), None);
        assert!(playing(&backend).is_empty());
    }

    // covers: S333, S329
    #[test]
    fn a_lost_capture_whose_input_is_busy_keeps_trying_every_3_s() {
        let mut backend = backend();
        let source = microphone(&mut backend);
        backend.start(&source).unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceBusy));
        poll_quietly(&mut backend, RESTART_DELAY_POLLS);
        assert_eq!(
            backend.poll(),
            [BackendEvent::CaptureBusy],
            "the first busy answer is told"
        );
        // Then about 40 s of busy answers, told no more: far past the 5
        // tries of a lost capture.
        let busy_tries = 13;
        poll_quietly(&mut backend, busy_tries * BUSY_RETRY_POLLS);
        assert_eq!(
            backend.driver().capture_attempts(),
            2 + busy_tries as usize,
            "one try every BUSY_RETRY_POLLS"
        );
        assert_eq!(backend.running_source(), Some(source));
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        backend.refuse_captures(None);
        poll_quietly(&mut backend, BUSY_RETRY_POLLS - 1);
        assert_eq!(backend.poll(), [BackendEvent::CaptureFree]);
        assert!(backend.driver().capture_running());
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S333
    #[test]
    fn a_busy_capture_is_told_free_when_streaming_stops() {
        let mut backend = backend();
        let source = microphone(&mut backend);
        backend.start(&source).unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceBusy));
        poll_quietly(&mut backend, RESTART_DELAY_POLLS);
        assert_eq!(backend.poll(), [BackendEvent::CaptureBusy]);
        backend.stop();
        assert_eq!(backend.poll(), [BackendEvent::CaptureFree]);
    }

    // covers: S333, S329
    #[test]
    fn a_busy_input_that_goes_away_gets_the_usual_tries() {
        let mut backend = backend();
        let source = microphone(&mut backend);
        backend.start(&source).unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceBusy));
        poll_quietly(&mut backend, RESTART_DELAY_POLLS);
        assert_eq!(backend.poll(), [BackendEvent::CaptureBusy]);
        backend.refuse_captures(Some(BackendError::DeviceGone));
        // The busy answer took none of the 5 tries.
        poll_quietly(
            &mut backend,
            BUSY_RETRY_POLLS + (RESTART_TRIES - 1) * RESTART_DELAY_POLLS - 1,
        );
        assert_eq!(
            backend.poll(),
            [
                BackendEvent::CaptureFree,
                BackendEvent::Stopped {
                    reason: StopReason::CaptureFailed(BackendError::DeviceGone),
                }
            ]
        );
        assert_eq!(backend.driver().capture_attempts(), 1 + 1 + 5);
        assert_eq!(backend.running_source(), None);
    }

    // covers: S211 (the order: whole system, apps, inputs)
    #[test]
    fn input_devices_are_listed_after_the_apps() {
        let mut backend = backend();
        backend.connect_input("mic", "Microphone", "USB");
        let ids: Vec<SourceId> = backend
            .list_sources()
            .unwrap()
            .into_iter()
            .map(|source| source.id)
            .collect();
        assert_eq!(
            ids,
            [
                SourceId::WholeSystem,
                SourceId::App {
                    root_pid: PLAYER_PID
                },
                SourceId::Input {
                    endpoint_id: "mic".to_owned()
                },
            ]
        );
    }

    // covers: S329
    #[test]
    fn an_input_device_unplugged_while_streaming_waits_for_it_without_timed_tries() {
        let mut backend = backend();
        backend.connect_input("mic", "Microphone", "USB");
        let source = SourceId::Input {
            endpoint_id: "mic".to_owned(),
        };
        let mic = CaptureTarget::Input {
            endpoint_id: "mic".to_owned(),
            pair: 0,
        };
        backend.start(&source).unwrap();
        assert_eq!(
            backend.driver().captures_started(),
            std::slice::from_ref(&mic)
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        backend.disconnect_input("mic");
        // The first try finds the device gone from the list; none follows.
        let events: Vec<BackendEvent> = (0..10 * RESTART_DELAY_POLLS)
            .flat_map(|_| backend.poll())
            .collect();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, BackendEvent::Stopped { .. })),
            "{events:?}"
        );
        assert_eq!(backend.driver().capture_attempts(), 1 + 1);
        assert_eq!(backend.running_source(), Some(source.clone()));
        assert_eq!(
            playing(&backend),
            [HEADPHONES, SPEAKERS],
            "the outputs play on"
        );
        backend.connect_input("mic", "Microphone", "USB");
        for _ in 0..2 * RESTART_DELAY_POLLS {
            backend.poll();
        }
        assert_eq!(backend.driver().captures_started(), [mic.clone(), mic]);
        assert_eq!(backend.driver().capture_attempts(), 1 + 1 + 1);
        assert_eq!(backend.running_source(), Some(source));
    }

    // covers: S329
    #[test]
    fn an_input_still_listed_whose_capture_fails_gets_the_five_tries() {
        let mut backend = backend();
        backend.connect_input("mic", "Microphone", "USB");
        backend
            .start(&SourceId::Input {
                endpoint_id: "mic".to_owned(),
            })
            .unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceGone));
        poll_quietly(&mut backend, RESTART_TRIES * RESTART_DELAY_POLLS);
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(BackendError::DeviceGone),
            }]
        );
        assert_eq!(backend.driver().capture_attempts(), 1 + 5);
        assert_eq!(backend.running_source(), None);
    }

    // covers: S355
    #[test]
    fn the_level_meter_reads_the_peak_only_while_an_input_device_is_captured() {
        let mut backend = backend();
        backend.connect_input("mic", "Microphone", "USB");
        assert_eq!(backend.input_peak(), None, "stopped");
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.feed_capture_level(480, 0.5);
        assert_eq!(backend.input_peak(), None, "not an input device");
        backend
            .start(&SourceId::Input {
                endpoint_id: "mic".to_owned(),
            })
            .unwrap();
        let written = backend.feed_capture_level(480, 0.5);
        let loudest = written.iter().copied().map(f32::abs).fold(0.0, f32::max);
        assert!(loudest > 0.0);
        assert_eq!(backend.input_peak(), Some(loudest));
        assert_eq!(backend.input_peak(), Some(0.0), "taken once");
        backend.stop();
        assert_eq!(backend.input_peak(), None);
    }

    #[test]
    fn the_now_playing_art_rests_whenever_streaming_is_off() {
        use crate::ambient::{Driver, NO_COVER, WINDOW_DENSITY, WINDOW_SLOT};
        use crate::window_rules::ambient_breath::OPACITY;
        let idle = Some(std::time::Duration::from_secs_f64(1.0 / 30.0));
        let mut backend = backend();
        let mut art = Driver::default();
        let frames = |backend: &mut MockBackend, art: &mut Driver, seconds: f64| {
            for _ in 0..(seconds * 30.0).round() as u32 {
                backend.feed_capture_level(480, 0.8);
                art.advance(1.0 / 30.0, || backend.sound_bands());
            }
        };
        frames(&mut backend, &mut art, 2.0);
        assert_eq!(art.interval(true, false), idle, "never started");

        backend.start(&SourceId::WholeSystem).unwrap();
        frames(&mut backend, &mut art, 1.5);
        assert_ne!(
            art.interval(true, false),
            idle,
            "streaming follows the sound"
        );

        backend.stop();
        frames(&mut backend, &mut art, 1.5);
        assert_eq!(art.interval(true, false), idle, "back to the breath");
        frames(&mut backend, &mut art, 5.0);
        assert_eq!(art.interval(true, false), idle, "and it stays there");
        for strand in art.strands(&NO_COVER, WINDOW_DENSITY, WINDOW_SLOT, false) {
            assert_eq!((strand.breath, strand.sound), (OPACITY, 0.0));
        }
    }

    #[test]
    fn the_band_levels_are_read_from_any_running_source() {
        let mut backend = backend();
        assert_eq!(backend.sound_bands(), None, "stopped");
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(
            backend.sound_bands(),
            Some([0.0; 3]),
            "the first take turns the split on"
        );
        backend.feed_capture_level(480, 0.5);
        let bands = backend.sound_bands().unwrap();
        assert!(bands.iter().any(|&band| band > 0.0), "{bands:?}");
        backend.stop();
        assert_eq!(backend.sound_bands(), None);
    }

    // covers: S350
    #[test]
    fn sound_the_level_meter_read_first_still_counts_as_heard() {
        let mut backend = backend();
        backend.connect_input("mic", "Microphone", "USB");
        backend
            .start(&SourceId::Input {
                endpoint_id: "mic".to_owned(),
            })
            .unwrap();
        backend.poll();
        backend.feed_capture_level(480, 0.5);
        assert!(backend.input_peak().is_some_and(|peak| peak > 0.0));
        backend.check_audio_now();
        assert!(
            !backend
                .poll()
                .contains(&BackendEvent::WaitingForAudio { waiting: true })
        );
    }

    // covers: S329
    #[test]
    fn an_input_device_back_within_the_restart_tries_is_captured_again() {
        let mut backend = backend();
        backend.connect_input("mic", "Microphone", "USB");
        let source = SourceId::Input {
            endpoint_id: "mic".to_owned(),
        };
        backend.start(&source).unwrap();
        backend.disconnect_input("mic");
        let events: Vec<BackendEvent> = (0..2 * RESTART_DELAY_POLLS)
            .flat_map(|_| backend.poll())
            .collect();
        assert_eq!(events, [BackendEvent::InputAway]);
        assert_eq!(backend.driver().capture_attempts(), 1 + 1, "one try failed");
        backend.connect_input("mic", "Microphone", "USB");
        let events: Vec<BackendEvent> = (0..RESTART_DELAY_POLLS)
            .flat_map(|_| backend.poll())
            .collect();
        assert_eq!(events, [BackendEvent::CaptureFree]);
        assert_eq!(backend.driver().capture_attempts(), 1 + 2);
        assert!(backend.driver().capture_running());
        assert_eq!(backend.running_source(), Some(source));
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    /// A session capturing input "mic", a USB "Microphone (USB Audio)",
    /// whose device has left the list.
    fn input_away() -> MockBackend {
        let mut backend = backend();
        backend.connect_input("mic", "Microphone (USB Audio)", "USB");
        backend
            .start(&SourceId::Input {
                endpoint_id: "mic".to_owned(),
            })
            .unwrap();
        backend.disconnect_input("mic");
        for _ in 0..2 * RESTART_DELAY_POLLS {
            backend.poll();
        }
        assert_eq!(backend.driver().capture_attempts(), 1 + 1);
        backend
    }

    // covers: S329
    #[test]
    fn an_input_device_that_leaves_again_right_after_it_came_back_is_waited_for() {
        let mut backend = input_away();
        backend.connect_input("mic", "Microphone (USB Audio)", "USB");
        for _ in 0..RESTART_DELAY_POLLS {
            backend.poll();
        }
        assert!(backend.driver().capture_running());
        backend.disconnect_input("mic");
        let events: Vec<BackendEvent> = (0..2 * RESTART_DELAY_POLLS)
            .flat_map(|_| backend.poll())
            .collect();
        assert_eq!(events, [BackendEvent::InputAway]);
        assert_eq!(
            backend.running_source(),
            Some(SourceId::Input {
                endpoint_id: "mic".to_owned(),
            })
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S329
    #[test]
    fn an_input_device_away_follows_the_same_device_listed_under_a_new_id() {
        let mut backend = input_away();
        backend.connect_input("mic-port-2", "Microphone (2- USB Audio)", "USB");
        for _ in 0..RESTART_DELAY_POLLS {
            backend.poll();
        }
        let moved = SourceId::Input {
            endpoint_id: "mic-port-2".to_owned(),
        };
        assert_eq!(backend.running_source(), Some(moved));
        assert_eq!(
            backend.driver().captures_started().last(),
            Some(&CaptureTarget::Input {
                endpoint_id: "mic-port-2".to_owned(),
                pair: 0,
            })
        );
        assert!(backend.driver().capture_running());
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S329
    #[test]
    fn an_input_device_away_never_follows_another_device() {
        let mic = Some(SourceId::Input {
            endpoint_id: "mic".to_owned(),
        });
        // Another name, the same name on another bus, and two that could
        // each be the device.
        for others in [
            &[("webcam", "Microphone (Webcam)", "USB")][..],
            &[("bt", "Microphone (USB Audio)", "BTHENUM")],
            &[
                ("port-2", "Microphone (2- USB Audio)", "USB"),
                ("port-3", "Microphone (3- USB Audio)", "USB"),
            ],
        ] {
            let mut backend = input_away();
            for (id, name, enumerator) in others {
                backend.connect_input(id, name, enumerator);
            }
            for _ in 0..4 * RESTART_DELAY_POLLS {
                backend.poll();
            }
            assert_eq!(backend.running_source(), mic, "{others:?}");
            assert_eq!(backend.driver().capture_attempts(), 1 + 1, "{others:?}");
        }
    }

    // covers: S355
    #[test]
    fn a_failed_input_listing_keeps_the_apps_and_the_inputs_listed_before() {
        let mut backend = backend();
        backend.connect_input("mic", "Microphone", "USB");
        backend.fail_input_listing(Some(BackendError::System {
            call: "IMMDeviceEnumerator::EnumAudioEndpoints",
            code: 1,
        }));
        let ids = |backend: &mut MockBackend| -> Vec<SourceId> {
            backend
                .list_sources()
                .expect("the apps are listed")
                .into_iter()
                .map(|source| source.id)
                .collect()
        };
        let apps = [
            SourceId::WholeSystem,
            SourceId::App {
                root_pid: PLAYER_PID,
            },
        ];
        assert_eq!(ids(&mut backend), apps);
        assert_eq!(ids(&mut backend), apps, "every refresh");
        backend.fail_input_listing(None);
        let listed = ids(&mut backend);
        assert_eq!(listed.len(), 3, "the input is back");
        backend.fail_input_listing(Some(BackendError::NotResponding));
        assert_eq!(ids(&mut backend), listed, "the input stays listed");
    }

    // covers: S355
    #[test]
    fn a_microphone_blocked_by_windows_privacy_settings_isnt_tried_again() {
        assert!(!may_start_later(&BackendError::MicrophoneBlocked));
        assert!(may_start_later(&BackendError::InputGone));
    }

    // covers: S329, S21
    #[test]
    fn a_capture_that_cant_start_again_after_windows_audio_restarted_stops_streaming() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceGone));
        // Five tries a second apart, the first a second after the loss.
        poll_quietly(&mut backend, 5 * RESTART_DELAY_POLLS);
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(BackendError::DeviceGone),
            }]
        );
        assert_eq!(backend.driver().capture_attempts(), 1 + 5);
        assert_eq!(backend.running_source(), None);
        assert!(playing(&backend).is_empty());
        backend.refuse_captures(None);
        poll_quietly(&mut backend, RESTART_DELAY_POLLS + 1);
        assert_eq!(backend.running_source(), None, "no try once it stopped");
    }

    // covers: S332 (outside a resume window such a try is the last)
    #[test]
    fn a_capture_restart_that_times_out_is_the_last_try() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        // Windows never completed the activation: each try held the UI
        // thread for the whole wait, so there is no other.
        let timed_out = BackendError::System {
            call: "ActivateAudioInterfaceAsync",
            code: crate::audio::backend::TIMED_OUT,
        };
        backend.refuse_captures(Some(timed_out.clone()));
        poll_quietly(&mut backend, RESTART_DELAY_POLLS);
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(timed_out),
            }]
        );
        assert_eq!(backend.driver().capture_attempts(), 1 + 1);
        assert_eq!(backend.running_source(), None);
        // Another Windows error is still tried again.
        backend.refuse_captures(None);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::System {
            call: "IAudioClient::Initialize",
            code: -1,
        }));
        poll_quietly(&mut backend, 1 + 2 * RESTART_DELAY_POLLS);
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
    }

    // covers: S332 (outside a resume window such a try is the last)
    #[test]
    fn a_capture_restart_whose_thread_doesnt_answer_is_the_last_try() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        // The capture thread didn't answer within its wait: that try held
        // the UI thread for the whole wait, so there is no other.
        backend.refuse_captures(Some(BackendError::NotResponding));
        poll_quietly(&mut backend, RESTART_DELAY_POLLS);
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(BackendError::NotResponding),
            }]
        );
        assert_eq!(backend.driver().capture_attempts(), 1 + 1);
        assert_eq!(backend.running_source(), None);
    }

    // covers: S329
    #[test]
    fn a_capture_lost_to_an_audio_service_not_back_yet_gets_the_usual_tries() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::ServiceNotRunning));
        poll_quietly(&mut backend, 1 + 2 * RESTART_DELAY_POLLS);
        assert_eq!(backend.driver().capture_attempts(), 1 + 2);
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
        backend.refuse_captures(None);
        poll_quietly(&mut backend, RESTART_DELAY_POLLS);
        assert!(backend.driver().capture_running());
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S329
    #[test]
    fn a_capture_that_cant_start_again_at_first_is_tried_again_for_a_few_seconds() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        backend.refuse_captures(Some(BackendError::DeviceGone));
        // Windows audio takes a few seconds to come back: two tries fail.
        poll_quietly(&mut backend, 1 + 2 * RESTART_DELAY_POLLS);
        assert_eq!(backend.driver().capture_attempts(), 1 + 2);
        assert_eq!(
            backend.running_source(),
            Some(SourceId::WholeSystem),
            "streaming stays on"
        );
        backend.refuse_captures(None);
        poll_quietly(&mut backend, RESTART_DELAY_POLLS);
        assert_eq!(backend.driver().captures_started().len(), 2);
        assert!(backend.driver().capture_running());
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        // It has the trial of any capture that started again.
        poll_quietly(&mut backend, 3);
        backend.fail_capture(BackendError::DeviceGone);
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(BackendError::DeviceGone),
            }]
        );
    }

    // covers: S142
    #[test]
    fn an_app_that_quit_while_its_capture_waits_to_start_again_stops_streaming_at_once() {
        let mut backend = backend();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        poll_quietly(&mut backend, 1);
        backend.quit_app(PLAYER_PID);
        poll_quietly(&mut backend, RESTART_DELAY_POLLS - 1);
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::SourceQuit,
            }]
        );
        assert_eq!(backend.running_source(), None);
    }

    // covers: S380
    #[test]
    fn a_lost_app_capture_is_not_opened_again_on_another_app_that_took_its_process_id() {
        let mut backend = backend();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        poll_quietly(&mut backend, 1);
        backend.quit_app(PLAYER_PID);
        backend.add_app(PLAYER_PID, "chat.exe");
        poll_quietly(&mut backend, RESTART_DELAY_POLLS - 1);
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::SourceQuit,
            }]
        );
        assert_eq!(backend.driver().captures_started().len(), 1);
    }

    // covers: S329
    #[test]
    fn a_restarted_capture_that_fails_again_soon_stops_streaming() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        poll_quietly(&mut backend, RESTART_DELAY_POLLS + 1);
        assert_eq!(backend.driver().captures_started().len(), 2);
        // A second or two later: within its trial.
        poll_quietly(&mut backend, 3);
        backend.fail_capture(BackendError::DeviceGone);
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::CaptureFailed(BackendError::DeviceGone),
            }]
        );
        assert_eq!(backend.running_source(), None);
    }

    // covers: S329
    #[test]
    fn a_restarted_capture_that_ran_a_while_is_restarted_again_after_the_next_loss() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        poll_quietly(&mut backend, RESTART_DELAY_POLLS + 1);
        poll_quietly(&mut backend, RESTART_TRIAL_POLLS);
        backend.fail_capture(BackendError::DeviceGone);
        poll_quietly(&mut backend, RESTART_DELAY_POLLS + 1);
        assert_eq!(backend.driver().captures_started().len(), 3);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S329
    #[test]
    fn a_stop_while_the_capture_waits_to_restart_cancels_the_restart() {
        let mut backend = backend();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        poll_quietly(&mut backend, 1);
        backend.stop();
        poll_quietly(&mut backend, RESTART_DELAY_POLLS + 1);
        assert_eq!(backend.driver().captures_started().len(), 1);
        assert_eq!(backend.running_source(), None);
    }

    // covers: S142
    #[test]
    fn an_app_that_quits_ends_the_session_without_a_restart() {
        let mut backend = backend();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        // A capture whose app quit reports that first, whatever its stream
        // says (EC6).
        backend.quit_app(PLAYER_PID);
        assert_eq!(
            backend.poll(),
            [BackendEvent::Stopped {
                reason: StopReason::SourceQuit,
            }]
        );
        poll_quietly(&mut backend, RESTART_DELAY_POLLS + 1);
        assert_eq!(backend.driver().captures_started().len(), 1);
    }

    // covers: S164, S227
    #[test]
    fn an_app_that_quits_gives_way_to_the_whole_system_when_set_and_airplay_plays_on() {
        let (mut backend, fake, kitchen) = with_airplay();
        let id = id_of(&kitchen);
        backend.set_airplay_enabled(&id, true).unwrap();
        backend.set_when_source_quits(WhenSourceQuits::SwitchToSystem);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        fake.take_calls();

        backend.quit_app(PLAYER_PID);
        assert_eq!(backend.poll(), [BackendEvent::SwitchedToSystem]);
        poll_quietly(&mut backend, 1);
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
        assert_eq!(backend.driver().captures_started().len(), 2);
        assert!(backend.driver().capture_running());
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert!(
            !fake
                .take_calls()
                .iter()
                .any(|call| matches!(call, Call::Remove(_))),
            "the AirPlay speaker stays in the stream"
        );
        assert_eq!(backend.enabled_airplay(), [id]);

        // The app starting again changes nothing (S227 c).
        backend.add_app(PLAYER_PID + 1, "player.exe");
        poll_quietly(&mut backend, 2);
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
    }

    // covers: P143, S141
    #[test]
    fn a_source_switch_under_a_sounding_airplay_speaker_sends_the_sender_nothing() {
        let (mut backend, fake, kitchen) = with_airplay();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        fake.set_sounding(true);
        fake.report_latency(
            &kitchen,
            300_000,
            audiosync_airplay::latency::LatencySources::AUDIO_LATENCY,
        );
        poll_quietly(&mut backend, 2);
        fake.take_calls();

        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        poll_quietly(&mut backend, 2);
        assert_eq!(backend.driver().captures_started().len(), 2);
        let calls = fake.take_calls();
        assert!(
            !calls.iter().any(|call| matches!(
                call,
                Call::Pause
                    | Call::Latency(_)
                    | Call::Delay(..)
                    | Call::Remove(_)
                    | Call::Add { .. }
            )),
            "no restart, flush, re-timing or rejoin at a switch: {calls:?}"
        );
    }

    // covers: S227
    #[test]
    fn an_app_that_quit_while_its_capture_waits_to_start_again_gives_way_when_set() {
        let mut backend = backend();
        backend.set_when_source_quits(WhenSourceQuits::SwitchToSystem);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        poll_quietly(&mut backend, 1);
        backend.quit_app(PLAYER_PID);
        poll_quietly(&mut backend, RESTART_DELAY_POLLS - 1);
        assert_eq!(backend.poll(), [BackendEvent::SwitchedToSystem]);
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
        assert_eq!(backend.driver().captures_started().len(), 2, "one rebuild");
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S227, S329
    #[test]
    fn an_app_that_quits_as_its_capture_comes_back_in_another_format_gives_way_when_set() {
        let mut backend = backend();
        backend.set_when_source_quits(WhenSourceQuits::SwitchToSystem);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        backend.set_capture_setup(crate::audio::capture::CAPTURE_ATTEMPTS[3]);
        backend.refuse_capture_after_next(BackendError::SourceGone);
        poll_quietly(&mut backend, RESTART_DELAY_POLLS);
        assert_eq!(backend.poll(), [BackendEvent::SwitchedToSystem]);
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
    }

    // covers: S327
    #[test]
    fn a_mix_that_quit_while_its_capture_waits_gives_way_though_the_session_list_fails() {
        let mut backend = backend();
        backend.set_when_source_quits(WhenSourceQuits::SwitchToSystem);
        backend
            .start(&SourceId::Apps {
                root_pids: vec![PLAYER_PID],
                executables: vec!["player.exe".to_owned()],
            })
            .unwrap();
        backend.fail_capture(BackendError::DeviceGone);
        poll_quietly(&mut backend, 1);
        backend.quit_app(PLAYER_PID);
        backend.fail_session_listing(Some(BackendError::DeviceGone));
        poll_quietly(&mut backend, RESTART_DELAY_POLLS - 1);
        assert_eq!(backend.poll(), [BackendEvent::SwitchedToSystem]);
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
    }

    // covers: S227
    #[test]
    fn an_app_picked_while_the_last_session_fades_that_quits_before_its_start_gives_way_when_set() {
        let (mut backend, fake, kitchen) = with_airplay();
        let id = id_of(&kitchen);
        backend.set_airplay_enabled(&id, true).unwrap();
        backend.set_when_source_quits(WhenSourceQuits::SwitchToSystem);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.driver().hold_fades(true);
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert_eq!(
            backend.driver().captures_started().len(),
            1,
            "the start waits for the fade"
        );
        fake.take_calls();

        backend.quit_app(PLAYER_PID);
        backend.driver().hold_fades(false);
        assert!(backend.poll().contains(&BackendEvent::SwitchedToSystem));
        assert_eq!(backend.running_source(), Some(SourceId::WholeSystem));
        assert_eq!(backend.driver().captures_started().len(), 2);
        assert!(backend.driver().capture_running());
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert!(
            !fake
                .take_calls()
                .iter()
                .any(|call| matches!(call, Call::Remove(_))),
            "the AirPlay speaker stays in the stream"
        );
        assert_eq!(backend.enabled_airplay(), [id]);
    }

    // covers: S114, S186
    #[test]
    fn a_new_start_replaces_the_running_session() {
        let mut backend = backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert_eq!(backend.driver().captures_started().len(), 2);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(backend.driver().renderers_faded(), 2);
    }

    // covers: S133
    // covers: S17
    #[test]
    fn frames_captured_count_from_each_start() {
        let mut backend = backend();
        assert_eq!(backend.frames_captured(), 0);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(backend.frames_captured(), 0, "nothing played yet");
        backend.feed_capture(480);
        assert_eq!(backend.frames_captured(), 480);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(backend.frames_captured(), 0);
    }

    // covers: S381
    #[test]
    fn outputs_are_listed_by_name_with_their_settings() {
        let mut backend = backend();
        backend.set_default_output(SPEAKERS);
        backend.set_output_volume(SPEAKERS, 80.0);
        backend.start(&SourceId::WholeSystem).unwrap();
        let outputs = backend.list_outputs().unwrap();
        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[0].name, "Headphones");
        let speakers = &outputs[1];
        assert_eq!(speakers.id, SPEAKERS);
        assert!(speakers.is_default);
        assert!(speakers.enabled);
        assert!(speakers.playing);
        assert_eq!(speakers.volume, 80.0);
        assert_eq!(speakers.delay_ms, 0.0);
    }

    // covers: S381
    #[test]
    fn a_new_default_output_is_announced() {
        let mut backend = backend();
        backend.list_outputs().unwrap();
        backend.set_default_output(HEADPHONES);
        assert_eq!(
            backend.poll(),
            [BackendEvent::MasterChanged, BackendEvent::OutputsChanged]
        );
        assert!(backend.poll().is_empty());
    }

    // covers: S145
    #[test]
    fn a_new_default_output_leaves_playing_outputs_alone() {
        let mut backend = backend();
        backend.set_default_output(SPEAKERS);
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let delays = [SPEAKERS, HEADPHONES].map(|id| delay_frames(&backend, id));
        let captures = backend.driver().capture_attempts();
        backend.set_default_output(HEADPHONES);
        // The line under the master names the default output.
        assert_eq!(
            backend.poll(),
            [BackendEvent::OutputsChanged, BackendEvent::MasterChanged]
        );
        poll_quietly(&mut backend, 10);
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        assert_eq!(starts_of(&backend, SPEAKERS), 1);
        assert_eq!(starts_of(&backend, HEADPHONES), 1);
        assert_eq!(
            [SPEAKERS, HEADPHONES].map(|id| delay_frames(&backend, id)),
            delays
        );
        assert_eq!(backend.driver().capture_attempts(), captures);
    }

    // covers: S211
    #[test]
    fn sources_list_the_whole_system_then_apps() {
        let mut backend = backend();
        let sources = backend.list_sources().unwrap();
        let names: Vec<&str> = sources.iter().map(|source| source.name.as_str()).collect();
        assert_eq!(names, ["All System Audio", "Player"]);
    }

    // covers: S161
    #[test]
    fn settings_made_while_stopped_are_kept_for_the_start() {
        let mut backend = MockBackend::empty();
        backend.connect_output("first", "First");
        backend.set_output_enabled("first", true).unwrap();
        backend.set_output_enabled("later", true).unwrap();
        backend.set_output_delay("later", 40.0);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(playing(&backend), ["first"], "later isn't connected yet");
        backend.connect_output("later", "Later");
        backend.poll();
        assert_eq!(playing(&backend), ["first", "later"]);
        // 40 ms after the output at 0.
        assert_eq!(backend.playing_params("later").unwrap().delay_frames, 1_920);
    }

    // covers: S114, S31
    #[test]
    fn the_equalizer_set_while_stopped_applies_at_the_start_then_live() {
        let mut backend = backend();
        backend.set_equalizer(EqSettings {
            enabled: true,
            preamp_db: 6.0,
            ..EqSettings::default()
        });
        backend.start(&SourceId::WholeSystem).unwrap();
        let raised = 0.25 * 10f32.powf(6.0 / 20.0);
        // Past the 10 ms on and off ramps (S27, S28) and the 2 ms delay (S26).
        backend.feed_capture_level(960, 0.25);
        let out = backend.feed_capture_level(4, 0.25);
        assert_eq!(out.len(), 8);
        assert!(out.iter().all(|s| (s - raised).abs() < 1e-4), "{out:?}");

        backend.set_equalizer(EqSettings::default());
        backend.feed_capture_level(960, 0.25);
        assert_eq!(backend.feed_capture_level(4, 0.25), [0.25; 8], "off");
    }

    // covers: S27
    #[test]
    fn turning_the_equalizer_off_ramps_to_the_dry_signal_over_10_ms_across_blocks() {
        let mut backend = backend();
        backend.set_equalizer(EqSettings {
            enabled: true,
            preamp_db: 6.0,
            ..EqSettings::default()
        });
        backend.start(&SourceId::WholeSystem).unwrap();
        let raised = 0.25 * 10f32.powf(6.0 / 20.0);
        backend.feed_capture_level(960, 0.25);
        backend.set_equalizer(EqSettings {
            enabled: false,
            preamp_db: 6.0,
            ..EqSettings::default()
        });
        // The 2 ms delay (S26), then 10 ms at the session rate, in blocks of 96 frames.
        let held = eq::lookahead_frames(f64::from(SESSION_RATE));
        let left: Vec<f32> = (0..6)
            .flat_map(|_| backend.feed_capture_level(96, 0.25))
            .step_by(2)
            .collect();
        let step = (raised - 0.25) / 480.0;
        for (frame, &sample) in left.iter().enumerate() {
            let expected = raised - step * (frame + 1).saturating_sub(held) as f32;
            assert!((sample - expected).abs() < 1e-4, "frame {frame}: {sample}");
        }
        assert_eq!(backend.feed_capture_level(4, 0.25), [0.25; 8], "dry after");
    }

    // covers: S146, S161, S165 (the local half: eight outputs attached by one sync)
    /// EC10: eight local outputs switched on together, while streaming
    /// runs and before it starts.
    #[test]
    fn ec10_eight_local_outputs_switched_on_together_all_play_on_their_own_renderers() {
        let mut backend = MockBackend::empty();
        let ids: Vec<String> = (1..=8).map(|n| format!("output-{n}")).collect();
        for (n, id) in ids.iter().enumerate() {
            backend.connect_output(id, &format!("Output {}", n + 1));
        }
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        for (n, id) in ids.iter().enumerate() {
            backend.set_output_volume(id, 20.0 + 10.0 * n as f64);
            backend.set_output_enabled(id, true).unwrap();
        }
        assert!(backend.poll().is_empty());
        assert_eq!(playing(&backend), ids);
        assert_eq!(backend.driver().renderers_running(), 8, "one renderer each");
        let mut started = backend.driver().renderers_started().to_vec();
        started.sort();
        assert_eq!(started, ids, "each started once");
        // Each reads through its own controls: eight different gains.
        let mut gains: Vec<f32> = ids
            .iter()
            .map(|id| backend.playing_params(id).unwrap().gain)
            .collect();
        gains.dedup();
        assert_eq!(gains.len(), 8, "{gains:?}");

        // All eight start together with the next session too.
        backend.stop();
        backend.poll();
        assert_eq!(backend.driver().renderers_running(), 0);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(backend.poll().is_empty());
        assert_eq!(playing(&backend), ids);
        assert_eq!(backend.driver().renderers_running(), 8);
    }

    // covers: S161
    #[test]
    fn enabled_outputs_count_the_ones_not_connected() {
        let mut backend = backend();
        backend.set_output_enabled("away", true).unwrap();
        assert_eq!(backend.enabled_outputs(), ["away", HEADPHONES, SPEAKERS]);
        let listed: Vec<String> = backend.outputs().into_iter().map(|o| o.id).collect();
        assert_eq!(
            listed,
            [HEADPHONES, SPEAKERS],
            "only connected ones are listed"
        );
    }

    /// The backend of [`backend`], logging to a debug log of its own in a
    /// folder for the test `name`; returns the log and the folder too.
    fn logged_backend(name: &str) -> (MockBackend, DebugLog, PathBuf) {
        let dir = test_dir(name);
        let log = DebugLog::new(Some(dir.join(FILE_NAME)));
        let mut backend = backend();
        backend.set_debug_log(log.clone());
        (backend, log, dir)
    }

    /// What `log`, kept in `dir`, holds so far, without the time stamps.
    fn logged(log: &DebugLog, dir: &Path) -> Vec<String> {
        assert!(log.flush(TEST_FLUSH), "the log is written");
        read_messages(&dir.join(FILE_NAME))
    }

    #[test]
    fn a_session_start_logs_the_lead_it_chose() {
        let (mut backend, log, dir) = logged_backend("controller-lead");
        backend.connect_input("mic", "Microphone", "USB");
        backend.start(&SourceId::WholeSystem).unwrap();
        backend
            .start(&SourceId::Input {
                endpoint_id: "mic".to_owned(),
            })
            .unwrap();
        backend.stop();
        assert_in_order(
            &logged(&log, &dir),
            &[
                "lead: local outputs play at their device's start lead",
                "starting: capturing the input device mic",
                "lead: local outputs play at their device's start lead",
            ],
        );
    }

    #[test]
    fn a_start_and_an_output_switch_are_logged() {
        let (mut backend, log, dir) = logged_backend("controller-start");
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        backend.set_output_enabled(HEADPHONES, true).unwrap();
        backend.stop();
        let messages = logged(&log, &dir);
        assert_in_order(
            &messages,
            &[
                "starting: capturing the whole system",
                &format!(
                    "capture started: everything except process 1000 and its children; \
                     48000 Hz, 2 ch, 32-bit float, converted by {CONVERTER}"
                ),
                "output \"Headphones\" (headphones) started: 48000 Hz, 2 ch (mask 0x3), \
                 float, the device's own format; buffer 960 frames (20.0 ms); delay 0 ms, volume ",
                "output \"Speakers\" (speakers) started: 48000 Hz",
                "output \"Headphones\" (headphones) switched off",
                "output \"Headphones\" (headphones) stopped: switched off",
                "output \"Headphones\" (headphones) switched on",
                "output \"Headphones\" (headphones) started: 48000 Hz",
                "stopping",
                "session ended: the capture and 2 output(s) stopped in ",
            ],
        );
        assert!(
            !messages.iter().any(|m| m.starts_with("event:")),
            "nothing to report: {messages:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_bluetooth_outputs_start_names_its_extra_lead() {
        let (mut backend, log, dir) = logged_backend("controller-bluetooth");
        backend.connect_output_as("buds", "Buds", OutputKind::Bluetooth);
        backend.set_output_enabled("buds", true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.stop();
        let messages = logged(&log, &dir);
        let started = |prefix: &str| {
            messages
                .iter()
                .find(|m| m.starts_with(prefix))
                .unwrap_or_else(|| panic!("no {prefix}: {messages:?}"))
                .clone()
        };
        assert!(
            started("output \"Buds\" (buds) started: ")
                .ends_with("; Bluetooth, extra lead 10.7 ms")
        );
        assert!(!started("output \"Speakers\" (speakers) started: ").contains("Bluetooth"));
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S230
    #[test]
    fn a_bth_enumerator_makes_a_bluetooth_output_whose_start_lead_is_a_block_longer() {
        let mut backend = backend();
        let bluetooth = [
            (2, "a2dp", "BTHENUM"),
            (3, "le", "BTHLEDevice"),
            (4, "ble", "BTHLE"),
        ];
        for (index, id, enumerator) in bluetooth {
            backend.enumerate_endpoint(EndpointReading {
                index,
                id: Ok(id.to_owned()),
                properties: Ok(EndpointProperties {
                    name: Some(id.to_owned()),
                    form_factor: Some(1),
                    enumerator: Some(enumerator.to_owned()),
                    display_port: false,
                    channels: None,
                    vb_cable: false,
                }),
            });
        }
        backend.poll();
        let listed = backend.list_outputs().unwrap();
        for (_, id, _) in bluetooth {
            let output = listed.iter().find(|o| o.id == id).expect("listed");
            assert_eq!(output.kind, OutputKind::Bluetooth, "{id}");
            backend.set_output_enabled(id, true).unwrap();
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        let extra = |id: &str| {
            let session = backend.session.as_ref().expect("a session");
            session.outputs[id].control.extra_lead_frames()
        };
        let block = audiosync_core::render::BLUETOOTH_LEAD_FRAMES as i64;
        for (_, id, _) in bluetooth {
            assert_eq!(extra(id), block, "{id}");
        }
        assert_eq!((extra(SPEAKERS), extra(HEADPHONES)), (0, 0));
    }

    #[test]
    fn a_start_that_fails_and_an_output_that_cant_start_are_logged() {
        let (mut backend, log, dir) = logged_backend("controller-failures");
        backend.refuse_captures(Some(BackendError::SourceGone));
        assert!(backend.start(&SourceId::WholeSystem).is_err());
        backend.refuse_captures(None);
        backend.fail_output(SPEAKERS, Some(BackendError::UnsupportedFormat));
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.poll();
        let messages = logged(&log, &dir);
        assert_in_order(
            &messages,
            &[
                "starting: capturing the whole system",
                "the start failed: The app isn't running anymore.",
                "starting: capturing the whole system",
                "capture started:",
                "output \"Headphones\" (headphones) started:",
                "output \"Speakers\" (speakers) could not start: \
                 The device's audio format isn't supported. It is turned off.",
                "event: output \"Speakers\" (speakers) failed: \
                 The device's audio format isn't supported.",
            ],
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn device_changes_and_the_events_they_bring_are_logged() {
        let (mut backend, log, dir) = logged_backend("controller-devices");
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.disconnect_output(HEADPHONES);
        backend.poll();
        backend.connect_output_as("tv", "TV", OutputKind::Hdmi);
        backend.set_default_output("tv");
        backend.poll();
        // A listing that keeps failing is logged once, until it works again.
        backend.fail_listing(Some(listing_error()));
        backend.disconnect_output("tv");
        backend.poll();
        backend.poll();
        backend.fail_listing(None);
        backend.poll();
        backend.poll();
        let messages = logged(&log, &dir);
        let changed = &format!("{AUDIO_SYSTEM} reported a change of the outputs");
        assert_in_order(
            &messages,
            &[
                "output \"Headphones\" (headphones) stopped by itself",
                changed,
                "outputs listed: 1",
                "    \"Speakers\" (speakers): Other, last played at 48000 Hz, 2 ch",
                "  - \"Headphones\" (headphones): gone",
                "event: the outputs changed",
                "event: output \"Headphones\" (headphones) lost",
                changed,
                "outputs listed: 2",
                "    \"Speakers\" (speakers): Other",
                &format!("  + \"TV\" (tv): Hdmi, {AUDIO_SYSTEM} default"),
                "event: the outputs changed",
                changed,
                "listing the outputs failed: \
                 IMMDeviceEnumerator::EnumAudioEndpoints failed (0x80004005).",
                "outputs listed: 1",
                "    \"Speakers\" (speakers): Other",
                "event: the outputs changed",
            ],
        );
        let failures = messages
            .iter()
            .filter(|m| m.starts_with("listing the outputs failed"))
            .count();
        assert_eq!(failures, 1, "{messages:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S381
    #[test]
    fn endpoints_left_out_of_the_listing_are_logged_once() {
        let (mut backend, log, dir) = logged_backend("controller-left-out");
        backend.enumerate_endpoint(EndpointReading {
            index: 2,
            id: Ok("buds-call".to_owned()),
            properties: Ok(EndpointProperties {
                name: Some("Headset (Example Buds Hands-Free)".to_owned()),
                form_factor: Some(5),
                enumerator: Some("BTHHFENUM".to_owned()),
                display_port: false,
                channels: None,
                vb_cable: false,
            }),
        });
        backend.enumerate_endpoint(EndpointReading {
            index: 3,
            id: Err("IMMDevice::GetId failed (0x80070490)".to_owned()),
            properties: Ok(EndpointProperties::default()),
        });
        backend.poll();
        let listed = backend.list_outputs().unwrap();
        assert_eq!(
            listed.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            [HEADPHONES, SPEAKERS],
            "neither endpoint is listed"
        );
        let messages = logged(&log, &dir);
        let hands_free = "output \"Headset (Example Buds Hands-Free)\" (buds-call) left out: \
                          a Bluetooth hands-free endpoint, for calls only";
        let no_id = "render endpoint 3 left out: it couldn't be read \
                     (IMMDevice::GetId failed (0x80070490))";
        let changed = &format!("{AUDIO_SYSTEM} reported a change of the outputs");
        assert_in_order(
            &messages,
            &[
                changed,
                "outputs listed again, no change (2)",
                hands_free,
                no_id,
                "outputs listed again, no change (2)",
            ],
        );
        for note in [hands_free, no_id] {
            let count = messages.iter().filter(|m| m.as_str() == note).count();
            assert_eq!(count, 1, "logged once, not at every listing: {messages:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S348
    #[test]
    fn a_volume_drag_is_logged_once_after_its_last_step() {
        let (mut backend, log, dir) = logged_backend("controller-volume-drag");
        for volume in [40.0, 45.0, 50.0] {
            backend.set_output_volume(HEADPHONES, volume);
        }
        let gain = backend.policy().params(HEADPHONES).gain;
        let now = Instant::now();
        backend.log_rested_volumes(now);
        assert!(logged(&log, &dir).is_empty(), "nothing while it moves");
        backend.log_rested_volumes(now + VOLUME_LOG_PAUSE);
        backend.log_rested_volumes(now + 2 * VOLUME_LOG_PAUSE);
        assert_eq!(
            logged(&log, &dir),
            [format!(
                "output \"Headphones\" (headphones) volume: 50 (gain {gain:.3}, \
                 EQ limiter took up to 0.00 dB)"
            )]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_master_change_logs_each_playing_outputs_gain_once_it_rests() {
        let (mut backend, log, dir) = logged_backend("controller-master-gain");
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_master_volume(70.0);
        backend.set_master_volume(80.0);
        backend.log_rested_volumes(Instant::now() + VOLUME_LOG_PAUSE);
        let expected: Vec<String> = [(HEADPHONES, "Headphones"), (SPEAKERS, "Speakers")]
            .into_iter()
            .map(|(id, name)| {
                let gain = backend.policy().params(id).gain;
                let volume = backend.policy().settings(id).volume;
                format!(
                    "output \"{name}\" ({id}) volume: {volume} (gain {gain:.3}, \
                     EQ limiter took up to 0.00 dB)"
                )
            })
            .collect();
        let messages = logged(&log, &dir);
        let gains: Vec<&String> = messages
            .iter()
            .filter(|m| m.starts_with("output ") && m.contains(" volume: "))
            .collect();
        assert_eq!(gains, expected.iter().collect::<Vec<_>>(), "{messages:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn switching_the_equalizer_on_or_off_logs_each_playing_outputs_gain_once() {
        let (mut backend, log, dir) = logged_backend("controller-eq-switch-gain");
        backend.start(&SourceId::WholeSystem).unwrap();
        let gain_lines = || {
            logged(&log, &dir)
                .iter()
                .filter(|m| m.starts_with("output ") && m.contains("EQ limiter took"))
                .count()
        };
        let mut step = EqSettings::default();
        step.gains_db[0] = 6.0;
        backend.set_equalizer(step);
        backend.log_rested_volumes(Instant::now() + VOLUME_LOG_PAUSE);
        assert_eq!(gain_lines(), 0, "a band step logs no gain");
        backend.set_equalizer(EqSettings {
            enabled: true,
            ..step
        });
        backend.log_rested_volumes(Instant::now() + VOLUME_LOG_PAUSE);
        backend.log_rested_volumes(Instant::now() + 2 * VOLUME_LOG_PAUSE);
        assert_eq!(gain_lines(), 2, "one line per playing output");
        backend.set_equalizer(step);
        backend.log_rested_volumes(Instant::now() + VOLUME_LOG_PAUSE);
        assert_eq!(gain_lines(), 4, "switching it off logs them again");
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S348
    #[test]
    fn a_master_drag_is_logged_once_after_its_last_step() {
        let (mut backend, log, dir) = logged_backend("controller-master-drag");
        for volume in [70.0, 75.0, 80.0] {
            backend.set_master_volume(volume);
        }
        let now = Instant::now();
        backend.log_rested_volumes(now);
        assert!(logged(&log, &dir).is_empty(), "nothing while it moves");
        backend.log_rested_volumes(now + VOLUME_LOG_PAUSE);
        backend.log_rested_volumes(now + 2 * VOLUME_LOG_PAUSE);
        assert_eq!(logged(&log, &dir), ["master volume: 80"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    // covers: S348
    #[test]
    fn a_zone_drag_is_logged_once_after_its_last_step_with_its_value() {
        let (mut backend, log, dir) = logged_backend("controller-zone-drag");
        for volume in [70.0, 75.0, 80.0] {
            let zones = ZoneVolumes {
                outputs: BTreeMap::from([(HEADPHONES.to_owned(), volume)]),
                names: vec![("Upstairs".to_owned(), volume)],
                ..ZoneVolumes::default()
            };
            backend.set_zone_volumes(zones, &[]);
        }
        let now = Instant::now();
        backend.log_rested_volumes(now);
        assert!(logged(&log, &dir).is_empty(), "nothing while it moves");
        backend.log_rested_volumes(now + VOLUME_LOG_PAUSE);
        backend.log_rested_volumes(now + 2 * VOLUME_LOG_PAUSE);
        assert_eq!(
            logged(&log, &dir),
            ["zone volumes: \"Upstairs\" 80 (1 local, 0 AirPlay and 0 Cast speaker(s) in a zone)"]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_logged_volume_is_rounded_to_two_decimals() {
        let (mut backend, log, dir) = logged_backend("controller-volume-rounded");
        backend.set_output_volume(HEADPHONES, 27.536_231_994_628_906);
        backend.set_master_volume(63.333_333_333);
        backend.log_rested_volumes(Instant::now() + VOLUME_LOG_PAUSE);
        let messages = logged(&log, &dir);
        assert!(
            messages
                .iter()
                .any(|m| m.starts_with("output \"Headphones\" (headphones) volume: 27.54 (")),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|m| m == "master volume: 63.33"),
            "{messages:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn each_rendered_outputs_level_is_logged_once_per_ten_seconds() {
        let (mut logging, log, dir) = logged_backend("controller-levels");
        logging.start(&SourceId::WholeSystem).unwrap();
        let start = Instant::now();
        // The first check only starts the window.
        logging.log_levels_if_due(start);
        logging.render_output(HEADPHONES, 480);
        logging.log_levels_if_due(start + LEVEL_INTERVAL - Duration::from_secs(1));
        logging.log_levels_if_due(start + LEVEL_INTERVAL);
        logging.log_levels_if_due(start + LEVEL_INTERVAL + Duration::from_secs(1));
        let levels: Vec<String> = logged(&log, &dir)
            .into_iter()
            .filter(|m| m.contains(" level: "))
            .collect();
        // The ring holds no audio, so Headphones rendered silence; Speakers rendered nothing.
        assert_eq!(
            levels,
            ["output \"Headphones\" (headphones) level: peak -inf dBFS, RMS -inf dBFS"]
        );
        let _ = std::fs::remove_dir_all(dir);

        let mut quiet = backend();
        quiet.start(&SourceId::WholeSystem).unwrap();
        quiet.log_levels_if_due(start);
        quiet.render_output(HEADPHONES, 480);
        quiet.log_levels_if_due(start + LEVEL_INTERVAL);
        assert_eq!(quiet.last_levels, None, "no window without the debug log");
        let outputs = &quiet.session.as_ref().unwrap().outputs;
        assert!(
            outputs[HEADPHONES].control.take_level().is_some(),
            "the level is left untaken"
        );
    }

    // covers: S291
    #[test]
    fn a_phone_hold_ends_once_its_steps_rest_and_a_window_drag_holds_on() {
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        let clock = SenderClock::new(Instant::now());
        let (_stream, input) = Stream::new(StreamConfig::default(), clock, Instant::now());
        backend.set_airplay(fake.link(), Some(FeedSlot::new(input)));
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let id = id_of(&kitchen);
        fake.appear(&kitchen);
        backend.poll();
        backend.set_airplay_enabled(&id, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        fake.state(&kitchen, SpeakerState::Playing);
        backend.poll();
        let held = |backend: &MockBackend| backend.airplay.as_ref().unwrap().volume_dragging(&id);

        // The first step 0.5 s ago, the second now.
        let first = Instant::now()
            .checked_sub(Duration::from_millis(500))
            .expect("the clock runs past a second");
        backend.hold_airplay_volume_for_phone(&id);
        backend.phone_holds.insert(id.clone(), first);
        backend.move_airplay_row(&id, 30.0);
        backend.hold_airplay_volume_for_phone(&id);
        backend.move_airplay_row(&id, 35.0);
        let second = Instant::now();
        backend.log_rested_volumes(first + Duration::from_millis(1200));
        assert!(held(&backend), "the second step pushes the release out");
        backend.log_rested_volumes(second + VOLUME_LOG_PAUSE);
        assert!(!held(&backend), "let go once they rest");

        backend.hold_airplay_volume_for_phone(&id);
        backend.set_airplay_volume_dragging(&id, true);
        backend.move_airplay_row(&id, 40.0);
        backend.log_rested_volumes(Instant::now() + VOLUME_LOG_PAUSE);
        assert!(held(&backend), "a window drag holds until its release");

        backend.set_airplay_volume_dragging(&id, false);
        backend.set_airplay_volume_dragging(&id, true);
        backend.hold_airplay_volume_for_phone(&id);
        backend.log_rested_volumes(Instant::now() + VOLUME_LOG_PAUSE);
        assert!(
            held(&backend),
            "a phone step during a window drag leaves the hold to the mouse"
        );
        backend.set_airplay_volume_dragging(&id, false);
        assert!(!held(&backend), "the mouse release ends it");
    }

    #[test]
    fn setting_changes_are_logged_when_they_change_something() {
        let (mut backend, log, dir) = logged_backend("controller-settings");
        backend.set_output_delay(SPEAKERS, 120.0);
        backend.set_output_delay(SPEAKERS, 120.0);
        backend.set_output_volume(HEADPHONES, 50.0);
        let gain = backend.policy().params(HEADPHONES).gain;
        backend.log_rested_volumes(Instant::now() + VOLUME_LOG_PAUSE);
        backend.set_master_volume(80.0);
        backend.log_rested_volumes(Instant::now() + VOLUME_LOG_PAUSE);
        let mut settings = EqSettings {
            enabled: true,
            preamp_db: -3.0,
            ..EqSettings::default()
        };
        settings.gains_db[0] = 6.0;
        backend.set_equalizer(settings);
        backend.set_equalizer(settings);
        let messages = logged(&log, &dir);
        assert_eq!(
            messages[..3],
            [
                "output \"Speakers\" (speakers) offset: 120 ms".to_owned(),
                format!(
                    "output \"Headphones\" (headphones) volume: 50 (gain {gain:.3}, \
                     EQ limiter took up to 0.00 dB)"
                ),
                "master volume: 80".to_owned(),
            ]
        );
        assert_eq!(
            messages[3..],
            ["equalizer: on, preamp -3.0 dB, bands \
              +6.0 +0.0 +0.0 +0.0 +0.0 +0.0 +0.0 +0.0 +0.0 +0.0 dB"]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_status_line_comes_every_few_seconds_while_streaming() {
        let (mut backend, log, dir) = logged_backend("controller-status");
        backend.set_output_delay(SPEAKERS, 120.0);
        backend.start(&SourceId::WholeSystem).unwrap();
        let start = Instant::now();
        // The first check only notes where the count starts.
        backend.log_status_if_due(start);
        backend.feed_capture(48_000);
        backend.log_status_if_due(start + Duration::from_secs(1));
        backend.log_status_if_due(start + STATUS_INTERVAL);
        backend.log_status_if_due(start + STATUS_INTERVAL + Duration::from_secs(1));
        backend.stop();
        backend.log_status_if_due(start + STATUS_INTERVAL * 3);
        let messages = logged(&log, &dir);
        let status = messages.iter().filter(|m| m.starts_with("status:")).count();
        assert_eq!(status, 1, "{messages:?}");
        assert_in_order(
            &messages,
            &[
                "status: capturing the whole system; 48000 frames captured, \
                 9600 frames/s over 5.0 s",
                "  output \"Headphones\" (headphones): delay 0 ms (0 frames), volume ",
                "  output \"Speakers\" (speakers): delay 120 ms (5760 frames), volume ",
                "session ended:",
            ],
        );
        // Nothing reads the mock's ring, so every reader counter is 0, and
        // the mock's outputs count no wakes.
        let counters = "lag 0 frames; primes 0, resyncs 0, starved reads 0 (0 frames), \
                        drift skips 0 (0 frames), drift silences 0 (0 frames), rejected copies 0, \
                        slowed 0 frames, sped 0 frames, shortfall 0 frames, shortage 0 frames, \
                        least slack n/a, late wakes 0, empty wakes 0";
        let outputs = messages.iter().filter(|m| m.starts_with("  output "));
        assert!(outputs.clone().count() == 2 && outputs.clone().all(|m| m.ends_with(counters)));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The double-audio reports among `events`: the endpoint IDs of each.
    fn heard_twice(events: &[BackendEvent]) -> Vec<Vec<String>> {
        events
            .iter()
            .filter_map(|event| match event {
                BackendEvent::HeardTwice { paths } => {
                    Some(paths.iter().map(|path| path.endpoint_id.clone()).collect())
                }
                _ => None,
            })
            .collect()
    }

    /// Runs the double-audio check now, and returns what the next poll
    /// reports about it.
    fn check_routing(backend: &mut MockBackend) -> Vec<Vec<String>> {
        backend.check_routing_now();
        heard_twice(&backend.poll())
    }

    const TV: &str = "tv";
    const CABLE: &str = "cable";

    /// The backend of [`backend`] with a TV and a virtual cable connected
    /// and off, streaming the player.
    fn streaming_player() -> MockBackend {
        let mut backend = backend();
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.connect_output_as(CABLE, "Cable Input", OutputKind::Virtual);
        backend.list_outputs().unwrap();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert!(
            heard_twice(&backend.poll()).is_empty(),
            "the player is silent"
        );
        backend
    }

    // covers: S382
    #[test]
    fn an_app_heard_straight_from_an_output_is_reported_when_that_changes() {
        let mut backend = streaming_player();
        backend.play_on(PLAYER_PID, TV);
        let events = {
            backend.check_routing_now();
            backend.poll()
        };
        let paths: Vec<&DirectPath> = events
            .iter()
            .flat_map(|event| match event {
                BackendEvent::HeardTwice { paths } => paths.iter().collect(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(
            paths,
            [&DirectPath {
                endpoint_id: TV.to_owned(),
                endpoint_name: "TV".to_owned(),
                reason: DirectReason::Session,
                audiosync_plays_here: false,
            }]
        );
        assert!(
            check_routing(&mut backend).is_empty(),
            "no change, no report"
        );
        // It plays on an output AudioSync plays to as well.
        backend.play_on(PLAYER_PID, SPEAKERS);
        assert_eq!(check_routing(&mut backend), [[SPEAKERS, TV]]);
        // A helper process of the app counts as the app.
        backend.add_helper(PLAYER_PID + 1, PLAYER_PID, "player.exe");
        backend.pause_on(PLAYER_PID, SPEAKERS);
        backend.play_on(PLAYER_PID + 1, SPEAKERS);
        assert!(check_routing(&mut backend).is_empty(), "the same outputs");
    }

    // covers: S355
    #[test]
    fn an_input_device_source_runs_no_double_audio_check() {
        let mut backend = streaming_player();
        backend.play_on(PLAYER_PID, TV);
        assert_eq!(check_routing(&mut backend), [[TV]], "an app is checked");
        backend.connect_input("mic", "Microphone", "USB");
        backend
            .start(&SourceId::Input {
                endpoint_id: "mic".to_owned(),
            })
            .unwrap();
        backend.poll();
        backend.play_on(PLAYER_PID, SPEAKERS);
        assert!(check_routing(&mut backend).is_empty());
        assert!(check_routing(&mut backend).is_empty());
    }

    // covers: S382
    #[test]
    fn an_app_moved_to_a_virtual_cable_is_heard_once_again() {
        let mut backend = streaming_player();
        backend.play_on(PLAYER_PID, TV);
        assert_eq!(check_routing(&mut backend), [[TV]]);
        backend.move_session(PLAYER_PID, TV, CABLE);
        for _ in 0..HOLD_CHECKS {
            assert!(check_routing(&mut backend).is_empty(), "the TV is held");
        }
        assert_eq!(check_routing(&mut backend), [Vec::<String>::new()]);
        // A virtual device AudioSync plays to passes the sound on to
        // something the user listens to.
        backend.set_output_enabled(CABLE, true).unwrap();
        assert_eq!(check_routing(&mut backend), [[CABLE]]);
    }

    // covers: S382
    #[test]
    fn muting_the_output_or_turning_it_down_to_0_clears_the_report() {
        let mut backend = streaming_player();
        backend.play_on(PLAYER_PID, TV);
        assert_eq!(check_routing(&mut backend), [[TV]]);
        backend.mute_output(TV, true);
        assert_eq!(check_routing(&mut backend), [Vec::<String>::new()]);
        backend.mute_output(TV, false);
        assert_eq!(check_routing(&mut backend), [[TV]]);
        backend.set_output_level(TV, 0.0);
        assert_eq!(check_routing(&mut backend), [Vec::<String>::new()]);
        // An output whose volume can't be read counts as heard.
        backend.hide_output_volume(TV);
        assert_eq!(check_routing(&mut backend), [[TV]]);
    }

    // covers: S382
    #[test]
    fn a_paused_app_stays_reported_where_it_played() {
        let mut backend = streaming_player();
        backend.play_on(PLAYER_PID, TV);
        assert_eq!(check_routing(&mut backend), [[TV]]);
        backend.pause_on(PLAYER_PID, TV);
        for _ in 0..HOLD_CHECKS * 2 {
            assert!(check_routing(&mut backend).is_empty(), "still reported");
        }
        backend.play_on(PLAYER_PID, CABLE);
        for _ in 0..HOLD_CHECKS {
            assert!(check_routing(&mut backend).is_empty(), "held a few checks");
        }
        assert_eq!(check_routing(&mut backend), [Vec::<String>::new()]);
    }

    // covers: S382
    #[test]
    fn stopping_or_changing_the_source_clears_the_report() {
        let mut backend = streaming_player();
        backend.play_on(PLAYER_PID, TV);
        assert_eq!(check_routing(&mut backend), [[TV]]);
        backend.stop();
        assert_eq!(heard_twice(&backend.poll()), [Vec::<String>::new()]);
        assert!(check_routing(&mut backend).is_empty(), "nothing streams");

        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        assert_eq!(heard_twice(&backend.poll()), [[TV]]);
        backend.add_app(3000, "video.exe");
        backend.start(&SourceId::App { root_pid: 3000 }).unwrap();
        assert_eq!(
            heard_twice(&backend.poll()),
            [Vec::<String>::new()],
            "the new source plays nowhere yet"
        );
    }

    // covers: S382
    #[test]
    fn nothing_is_heard_twice_while_no_output_plays() {
        let mut backend = streaming_player();
        backend.play_on(PLAYER_PID, TV);
        assert_eq!(check_routing(&mut backend), [[TV]]);
        backend.set_output_enabled(SPEAKERS, false).unwrap();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        assert_eq!(check_routing(&mut backend), [Vec::<String>::new()]);
    }

    // covers: S382
    /// A whole-system session on the speakers, where the player plays,
    /// with the headphones as its local output.
    #[cfg(windows)]
    fn routed_to_the_speakers() -> MockBackend {
        let mut backend = MockBackend::empty();
        backend.connect_output(SPEAKERS, "Speakers");
        backend.connect_output(HEADPHONES, "Headphones");
        backend.add_app(PLAYER_PID, "player.exe");
        backend.set_default_output(SPEAKERS);
        backend.set_output_enabled(HEADPHONES, true).unwrap();
        backend.list_outputs().unwrap();
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(
            backend.driver().capture_routes().last(),
            Some(&Some(SPEAKERS.to_owned())),
            "from the start, before the first poll"
        );
        backend
    }

    // covers: S480
    #[cfg(windows)]
    #[test]
    fn an_app_captured_on_its_own_that_starts_on_the_endpoint_leaves_it_at_once() {
        let mut backend = MockBackend::empty();
        backend.connect_output(SPEAKERS, "Speakers");
        backend.connect_output(HEADPHONES, "Headphones");
        backend.add_app(PLAYER_PID, "player.exe");
        backend.set_default_output(SPEAKERS);
        backend.list_outputs().unwrap();
        backend.play_on(PLAYER_PID, HEADPHONES);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(
            backend.driver().capture_routes().last(),
            Some(&Some(SPEAKERS.to_owned()))
        );
        backend.open_session(PLAYER_PID, SPEAKERS);
        backend.poll();
        assert_eq!(
            backend.driver().capture_routes().last(),
            Some(&None),
            "its sound would come twice"
        );
    }

    // covers: S480
    #[cfg(windows)]
    #[test]
    fn the_whole_system_stays_on_endpoint_loopback_at_any_endpoint_volume() {
        let mut backend = routed_to_the_speakers();
        backend.set_output_level(SPEAKERS, 0.2);
        backend.poll();
        assert_eq!(
            backend.driver().capture_routes(),
            [Some(SPEAKERS.to_owned())]
        );
    }

    // covers: S480
    #[cfg(windows)]
    #[test]
    fn a_local_output_switched_on_at_the_endpoint_starts_once_the_capture_moved() {
        let mut backend = routed_to_the_speakers();
        backend.driver().hold_capture_move(true);
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        backend.poll();
        assert_eq!(backend.driver().capture_routes().last(), Some(&None));
        backend.poll();
        assert!(!backend.playing_ids().contains(&SPEAKERS.to_owned()));
        backend.driver().hold_capture_move(false);
        backend.poll();
        assert!(backend.playing_ids().contains(&SPEAKERS.to_owned()));
        assert_eq!(backend.driver().capture_routes().last(), Some(&None));
    }

    /// The default output changed mid-song moves the player's stream with no
    /// new session: the capture follows at that poll, not up to 3 s later.
    // covers: S480
    #[cfg(windows)]
    #[test]
    fn a_default_output_changed_mid_song_moves_the_capture_at_once() {
        let mut backend = routed_to_the_speakers();
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.list_outputs().unwrap();
        backend.poll();
        for (from, to) in [(SPEAKERS, TV), (TV, SPEAKERS)] {
            backend.set_default_output(to);
            backend.move_session(PLAYER_PID, from, to);
            backend.poll();
            assert_eq!(
                backend.driver().capture_routes().last(),
                Some(&Some(to.to_owned())),
                "{:?}",
                backend.driver().capture_routes()
            );
        }
    }

    /// The new default is an output AudioSync plays on, so no endpoint is
    /// left to capture: the capture leaves the old one at once.
    // covers: S480
    #[cfg(windows)]
    #[test]
    fn a_default_moved_to_an_output_audiosync_plays_on_moves_the_capture_at_once() {
        let mut backend = routed_to_the_speakers();
        backend.poll();
        backend.set_default_output(HEADPHONES);
        backend.move_session(PLAYER_PID, SPEAKERS, HEADPHONES);
        backend.poll();
        assert_eq!(
            backend.driver().capture_routes().last(),
            Some(&None),
            "{:?}",
            backend.driver().capture_routes()
        );
    }

    /// Windows' notice of a new default can come before the player's stream
    /// moves: the capture keeps its route rather than take the player twice,
    /// by the new endpoint and by process loopback.
    // covers: S480
    #[cfg(windows)]
    #[test]
    fn a_default_output_noticed_before_the_stream_moves_never_takes_the_player_twice() {
        let mut backend = routed_to_the_speakers();
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.list_outputs().unwrap();
        backend.poll();
        backend.set_default_output(TV);
        backend.poll();
        assert_eq!(
            backend.driver().capture_routes().last(),
            Some(&Some(SPEAKERS.to_owned())),
            "{:?}",
            backend.driver().capture_routes()
        );
        // No session notice comes with the move: the checks run every 250 ms
        // for a while after the default changed.
        backend.move_session(PLAYER_PID, SPEAKERS, TV);
        backend.routing.last_check = Instant::now().checked_sub(START_ROUTING_INTERVAL);
        backend.poll();
        assert_eq!(
            backend.driver().capture_routes().last(),
            Some(&Some(TV.to_owned()))
        );
    }

    #[test]
    fn the_whole_system_is_heard_twice_from_the_default_output() {
        let mut backend = backend();
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.set_default_output(TV);
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        let events = backend.poll();
        let reasons: Vec<(String, DirectReason, bool)> = events
            .iter()
            .flat_map(|event| match event {
                BackendEvent::HeardTwice { paths } => paths
                    .iter()
                    .map(|path| {
                        (
                            path.endpoint_id.clone(),
                            path.reason,
                            path.audiosync_plays_here,
                        )
                    })
                    .collect(),
                _ => Vec::new(),
            })
            .collect();
        // AudioSync's own sessions on the speakers and headphones don't
        // count.
        assert_eq!(
            reasons,
            [(TV.to_owned(), DirectReason::DefaultEndpoint, false)]
        );
        backend.play_on(PLAYER_PID, HEADPHONES);
        assert_eq!(check_routing(&mut backend), [[HEADPHONES, TV]]);
        backend.set_default_output(SPEAKERS);
        backend.pause_on(PLAYER_PID, HEADPHONES);
        backend.play_on(PLAYER_PID, SPEAKERS);
        assert_eq!(
            check_routing(&mut backend),
            [[HEADPHONES, SPEAKERS]],
            "the headphones are held a few checks"
        );
        for _ in 1..HOLD_CHECKS {
            assert!(check_routing(&mut backend).is_empty());
        }
        assert_eq!(check_routing(&mut backend), [[SPEAKERS]]);
    }

    // covers: S382
    #[test]
    fn an_airplay_speaker_on_but_not_playing_is_no_copy() {
        let (mut backend, fake, kitchen) = with_airplay();
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.set_default_output(TV);
        backend.set_output_enabled(SPEAKERS, false).unwrap();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        backend.list_outputs().unwrap();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(
            heard_twice(&backend.poll()).is_empty(),
            "only the PC is heard"
        );
        fake.state(&kitchen, SpeakerState::Playing);
        backend.poll();
        assert_eq!(check_routing(&mut backend), [[TV]]);
    }

    // covers: S382
    #[test]
    fn a_cast_speaker_on_but_not_playing_is_no_copy() {
        use audiosync_cast::audio::StreamFormat;
        use audiosync_cast::discovery::DeviceId;
        use audiosync_cast::host::{AttemptId, HostEvent};
        use audiosync_cast::session::SessionEvent;

        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        let mut backend = backend();
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.set_default_output(TV);
        backend.set_output_enabled(SPEAKERS, false).unwrap();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        backend.list_outputs().unwrap();
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(heard_twice(&backend.poll()).is_empty(), "still connecting");
        let device = DeviceId::parse(KITCHEN).unwrap();
        cast.report(HostEvent::Started {
            attempt: AttemptId(1),
            device,
            format: StreamFormat::wav(48_000).unwrap(),
        });
        cast.report(HostEvent::Session {
            attempt: AttemptId(1),
            device,
            event: SessionEvent::Playing,
        });
        backend.poll();
        assert_eq!(check_routing(&mut backend), [[TV]]);
    }

    // covers: S382
    #[test]
    fn the_whole_system_is_heard_twice_while_only_an_airplay_speaker_plays() {
        let (mut backend, fake, kitchen) = with_airplay();
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.set_default_output(TV);
        backend.set_output_enabled(SPEAKERS, false).unwrap();
        backend.set_output_enabled(HEADPHONES, false).unwrap();
        backend.list_outputs().unwrap();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        fake.state(&kitchen, SpeakerState::Playing);
        backend.start(&SourceId::WholeSystem).unwrap();
        // On Windows the start's own check (S480) runs before a poll hears the
        // speaker play, so the report comes at the next check, not the poll.
        let mut told = heard_twice(&backend.poll());
        told.extend(check_routing(&mut backend));
        assert_eq!(told, [[TV]]);
    }

    // covers: S382
    #[test]
    fn another_app_pausing_now_and_then_doesnt_flap_the_whole_system_report() {
        let mut backend = backend();
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.set_default_output(TV);
        backend.list_outputs().unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(heard_twice(&backend.poll()), [[TV]]);
        // One app plays on the TV all along, another on the headphones now
        // and then.
        backend.play_on(PLAYER_PID, TV);
        backend.add_app(3000, "video.exe");
        backend.play_on(3000, HEADPHONES);
        assert_eq!(check_routing(&mut backend), [[HEADPHONES, TV]]);
        for _ in 0..3 {
            backend.pause_on(3000, HEADPHONES);
            for _ in 0..HOLD_CHECKS {
                assert!(check_routing(&mut backend).is_empty(), "held");
            }
            backend.play_on(3000, HEADPHONES);
            assert!(check_routing(&mut backend).is_empty());
        }
    }

    // covers: S382
    #[test]
    fn the_check_runs_at_the_first_poll_then_every_few_seconds() {
        let mut backend = backend();
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.list_outputs().unwrap();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.play_on(PLAYER_PID, TV);
        let start = Instant::now();
        backend.check_routing_if_due(start);
        assert_eq!(heard_twice(&backend.poll()), [[TV]], "the first check");
        backend.mute_output(TV, true);
        backend.check_routing_if_due(start + ROUTING_INTERVAL / 2);
        assert!(heard_twice(&backend.poll()).is_empty(), "not due yet");
        backend.check_routing_if_due(start + ROUTING_INTERVAL);
        assert_eq!(heard_twice(&backend.poll()), [Vec::<String>::new()]);
    }

    // covers: S382
    #[test]
    fn a_snapshot_that_fails_keeps_the_last_answer() {
        let mut backend = streaming_player();
        backend.play_on(PLAYER_PID, TV);
        assert_eq!(check_routing(&mut backend), [[TV]]);
        backend.fail_endpoint_audio(Some(listing_error()));
        backend.mute_output(TV, true);
        assert!(check_routing(&mut backend).is_empty());
        backend.fail_endpoint_audio(None);
        assert_eq!(check_routing(&mut backend), [Vec::<String>::new()]);
    }

    // covers: S382
    #[test]
    fn double_audio_is_logged_when_it_changes() {
        let (mut backend, log, dir) = logged_backend("controller-double-audio");
        backend.connect_output_as(TV, "TV", OutputKind::Hdmi);
        backend.list_outputs().unwrap();
        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.poll();
        backend.play_on(PLAYER_PID, TV);
        backend.play_on(PLAYER_PID, SPEAKERS);
        backend.set_output_level(SPEAKERS, 0.25);
        check_routing(&mut backend);
        check_routing(&mut backend);
        backend.mute_output(SPEAKERS, true);
        check_routing(&mut backend);
        backend.fail_endpoint_audio(Some(listing_error()));
        check_routing(&mut backend);
        check_routing(&mut backend);
        backend.fail_endpoint_audio(None);
        backend.pause_on(PLAYER_PID, TV);
        backend.pause_on(PLAYER_PID, SPEAKERS);
        backend.mute_output(SPEAKERS, false);
        check_routing(&mut backend);
        backend.stop();
        backend.poll();
        let messages = logged(&log, &dir);
        assert_in_order(
            &messages,
            &[
                "double audio: the source plays straight from 2 output(s) too",
                "  \"Speakers\" (speakers): an active session of process 2000; \
                 not muted, volume 0.25; AudioSync plays there too",
                "  \"TV\" (tv): an active session of process 2000; \
                 not muted, volume 1.00",
                "event: the source is heard twice, straight from \"Speakers\" (speakers), \
                 \"TV\" (tv)",
                "double audio: the source plays straight from 1 output(s) too",
                "  \"TV\" (tv): an active session of process 2000; not muted, volume 1.00",
                "  no longer \"Speakers\" (speakers): muted",
                "event: the source is heard twice, straight from \"TV\" (tv)",
                "the double-audio check failed: \
                 IMMDeviceEnumerator::EnumAudioEndpoints failed (0x80004005).",
                "double audio: the source plays straight from 2 output(s) too",
                "  \"Speakers\" (speakers): the source played there last and is silent now; \
                 not muted, volume 0.25; AudioSync plays there too",
                "  \"TV\" (tv): the source played there last and is silent now; \
                 not muted, volume 1.00",
                "double audio: none, streaming stopped",
                "event: the source is heard only through AudioSync again",
            ],
        );
        let failures = messages
            .iter()
            .filter(|m| m.starts_with("the double-audio check failed"))
            .count();
        assert_eq!(failures, 1, "logged once: {messages:?}");
        let changes = messages
            .iter()
            .filter(|m| m.starts_with("double audio:"))
            .count();
        assert_eq!(changes, 4, "only changes are logged: {messages:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `backend()` with an AirPlay sender that lists one speaker it can
    /// play, Kitchen.
    fn with_airplay() -> (MockBackend, FakeAirPlay, Device) {
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        backend.set_airplay(fake.link(), None);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        fake.appear(&kitchen);
        assert_eq!(backend.poll(), [BackendEvent::AirPlayChanged]);
        (backend, fake, kitchen)
    }

    fn delay_frames(backend: &MockBackend, id: &str) -> i64 {
        backend.playing_params(id).expect("it plays").delay_frames
    }

    const BUILT_IN: &str = "builtin";
    const USB: &str = "usb";
    const BLUETOOTH: &str = "bluetooth";

    /// A stopped mock with the PC's own speakers (the reference), a USB
    /// speaker at +150 ms and a Bluetooth speaker at −250 ms, all on and
    /// listed, and one app.
    fn local_delay_backend() -> MockBackend {
        let mut backend = MockBackend::empty();
        backend.connect_output_as(BUILT_IN, "Speakers", OutputKind::BuiltIn);
        backend.connect_output_as(USB, "USB Speaker", OutputKind::Usb);
        backend.connect_output_as(BLUETOOTH, "Earbuds", OutputKind::Bluetooth);
        backend.add_app(PLAYER_PID, "player.exe");
        for id in [BUILT_IN, USB, BLUETOOTH] {
            backend.set_output_enabled(id, true).unwrap();
        }
        backend.set_output_delay(USB, 150.0);
        backend.set_output_delay(BLUETOOTH, -250.0);
        backend.list_outputs().unwrap();
        backend
    }

    /// The hold-backs the three outputs of [`local_delay_backend`] play
    /// at, in whole ms: the PC's speakers, USB, Bluetooth; `None` for one
    /// that doesn't play.
    fn held(backend: &MockBackend) -> [Option<i64>; 3] {
        [BUILT_IN, USB, BLUETOOTH].map(|id| {
            backend
                .playing_params(id)
                .map(|params| params.delay_frames / 48)
        })
    }

    // covers: S176
    #[test]
    fn only_local_outputs_a_speakers_offset_is_applied() {
        let mut backend = local_delay_backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(held(&backend), [Some(250), Some(400), Some(0)]);
    }

    // covers: S177
    #[test]
    fn a_late_speaker_switched_on_or_off_retimes_the_running_others() {
        let mut backend = local_delay_backend();
        backend.set_output_enabled(BLUETOOTH, false).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(held(&backend), [Some(0), Some(150), None]);
        backend.set_output_enabled(BLUETOOTH, true).unwrap();
        assert_eq!(held(&backend), [Some(250), Some(400), Some(0)]);
        backend.set_output_enabled(BLUETOOTH, false).unwrap();
        assert_eq!(held(&backend), [Some(0), Some(150), None]);
        // A device that goes away leaves too once 10 s have passed (S328),
        // and joins again when it's back.
        backend.set_output_enabled(BLUETOOTH, true).unwrap();
        backend.disconnect_output(BLUETOOTH);
        backend.poll();
        poll_quietly(&mut backend, 20);
        assert_eq!(held(&backend), [Some(0), Some(150), None]);
        backend.connect_output_as(BLUETOOTH, "Earbuds", OutputKind::Bluetooth);
        backend.poll();
        assert_eq!(held(&backend), [Some(250), Some(400), Some(0)]);
    }

    // covers: S328, S138
    #[test]
    fn a_bluetooth_output_unlisted_for_one_poll_leaves_the_built_in_delay_unchanged() {
        let mut backend = local_delay_backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(held(&backend), [Some(250), Some(400), Some(0)]);
        backend.disconnect_output(BLUETOOTH);
        backend.poll();
        assert_eq!(held(&backend), [Some(250), Some(400), None]);
        assert!(backend.policy().settings(BLUETOOTH).enabled);
        backend.connect_output_as(BLUETOOTH, "Earbuds", OutputKind::Bluetooth);
        backend.poll();
        assert_eq!(held(&backend), [Some(250), Some(400), Some(0)]);
        // Lost as its stream fails before the listing drops it: the same.
        backend.disconnect_output_unnoticed(BLUETOOTH);
        backend.end_renderer(BLUETOOTH);
        backend.poll();
        assert_eq!(held(&backend), [Some(250), Some(400), None]);
    }

    // covers: S328
    #[test]
    fn a_bluetooth_output_unlisted_for_one_poll_keeps_its_lead_in_the_session_lead() {
        let mut backend = local_delay_backend();
        for (id, frames) in [(BUILT_IN, 480), (USB, 480), (BLUETOOTH, 9_600)] {
            backend.set_output_period(id, frames);
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        let before = backend.session_lead();
        // Its stream plays on; the listing drops it.
        backend.disconnect_output_unnoticed(BLUETOOTH);
        backend.poll();
        assert_eq!(playing(&backend), [BUILT_IN, USB]);
        assert_eq!(backend.session_lead(), before);
        backend.set_output_period(BLUETOOTH, 9_600);
        backend.connect_output_as(BLUETOOTH, "Earbuds", OutputKind::Bluetooth);
        backend.poll();
        assert_eq!(playing(&backend), [BLUETOOTH, BUILT_IN, USB]);
        assert_eq!(backend.session_lead(), before);
    }

    // covers: S177
    #[test]
    fn a_new_offset_resyncs_only_the_output_whose_hold_back_changed() {
        let mut backend = local_delay_backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        let play_a_second = |backend: &mut MockBackend| {
            for _ in 0..100 {
                backend.feed_capture(480);
                for id in [BUILT_IN, USB, BLUETOOTH] {
                    backend.render_output(id, 480);
                }
            }
        };
        let resyncs = |backend: &MockBackend| {
            [BUILT_IN, USB, BLUETOOTH].map(|id| backend.playing_resyncs(id))
        };
        play_a_second(&mut backend);
        let before = resyncs(&backend);
        backend.set_output_delay(USB, 200.0);
        play_a_second(&mut backend);
        let after = resyncs(&backend);
        assert_eq!([after[0], after[2]], [before[0], before[2]]);
        assert!(after[1] > before[1], "{before:?} {after:?}");
    }

    // covers: S328, S138
    #[test]
    fn a_bluetooth_output_still_unlisted_after_10_s_retimes_the_others_once() {
        let mut backend = local_delay_backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.disconnect_output(BLUETOOTH);
        backend.poll();
        // 10 s after the poll that found it gone, at the UI's two polls a second.
        poll_quietly(&mut backend, 19);
        assert_eq!(held(&backend), [Some(250), Some(400), None]);
        poll_quietly(&mut backend, 1);
        assert_eq!(held(&backend), [Some(0), Some(150), None]);
        backend.connect_output_as(BLUETOOTH, "Earbuds", OutputKind::Bluetooth);
        backend.poll();
        assert_eq!(held(&backend), [Some(250), Some(400), Some(0)]);
    }

    // covers: S328
    #[test]
    fn a_lost_bluetooth_output_switched_off_retimes_the_others_at_once() {
        let mut backend = local_delay_backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.disconnect_output(BLUETOOTH);
        backend.poll();
        backend.set_output_enabled(BLUETOOTH, false).unwrap();
        assert_eq!(held(&backend), [Some(0), Some(150), None]);
    }

    // covers: S328
    #[test]
    fn a_session_restart_counts_only_the_outputs_listed_then() {
        let mut backend = local_delay_backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.disconnect_output(BLUETOOTH);
        backend.poll();
        backend.stop();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(held(&backend), [Some(0), Some(150), None]);
    }

    // covers: S177
    #[test]
    fn editing_the_lowest_offset_retimes_the_others() {
        let mut backend = local_delay_backend();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_output_delay(BLUETOOTH, -300.0);
        assert_eq!(held(&backend), [Some(300), Some(450), Some(0)]);
        backend.set_output_delay(USB, 200.0);
        assert_eq!(held(&backend), [Some(300), Some(500), Some(0)]);
    }

    // covers: S177
    #[test]
    fn a_late_speaker_that_cant_start_doesnt_hold_the_others_back() {
        let mut backend = local_delay_backend();
        backend.set_output_enabled(BLUETOOTH, false).unwrap();
        // Started after the others (IDs in order), at −250 ms, and failing.
        let late = "zz-late";
        backend.connect_output_as(late, "Late Earbuds", OutputKind::Bluetooth);
        backend.set_output_enabled(late, true).unwrap();
        backend.set_output_delay(late, -250.0);
        backend.list_outputs().unwrap();
        backend.fail_output(
            late,
            Some(BackendError::System {
                call: "IAudioClient::Initialize",
                code: 0x8889_0008_u32 as i32,
            }),
        );
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(backend.playing_params(late).is_none(), "it is turned off");
        assert_eq!(held(&backend), [Some(0), Some(150), None]);
    }

    /// [`local_delay_backend`] with an AirPlay sender (L = 1750 ms) that
    /// lists Kitchen.
    fn local_delay_with_airplay() -> (MockBackend, FakeAirPlay, Device) {
        let mut backend = local_delay_backend();
        let fake = FakeAirPlay::new();
        backend.set_airplay(fake.link(), None);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        fake.appear(&kitchen);
        backend.poll();
        (backend, fake, kitchen)
    }

    // covers: S176, S178
    #[test]
    fn an_airplay_speaker_chosen_adds_the_sender_latency_on_top() {
        let (mut backend, _fake, kitchen) = local_delay_with_airplay();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(held(&backend), [Some(250), Some(400), Some(0)]);
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        assert_eq!(held(&backend), [Some(1750), Some(1900), Some(1500)]);
        backend
            .set_airplay_enabled(&id_of(&kitchen), false)
            .unwrap();
        assert_eq!(held(&backend), [Some(250), Some(400), Some(0)]);
    }

    // covers: S244, S176, S177
    #[test]
    fn live_input_waits_for_an_airplay_speaker_like_any_source() {
        let (mut backend, fake, kitchen) = local_delay_with_airplay();
        backend.connect_input("mic", "Microphone", "USB");
        let mic = SourceId::Input {
            endpoint_id: "mic".to_owned(),
        };
        backend.start(&mic).unwrap();
        assert_eq!(held(&backend), [Some(250), Some(400), Some(0)], "no wait");
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        assert_eq!(held(&backend), [Some(1750), Some(1900), Some(1500)]);
        fake.take_calls();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(held(&backend), [Some(1750), Some(1900), Some(1500)]);
        assert_eq!(delay_calls(&fake), [], "to the system mix");
        backend.start(&mic).unwrap();
        assert_eq!(held(&backend), [Some(1750), Some(1900), Some(1500)]);
        assert_eq!(delay_calls(&fake), [], "back to live input");
    }

    fn delay_calls(fake: &FakeAirPlay) -> Vec<Call> {
        fake.take_calls()
            .into_iter()
            .filter(|call| matches!(call, Call::Delay(..)))
            .collect()
    }

    // covers: S244, S176, S177
    #[test]
    fn live_input_waits_for_a_cast_speaker_and_a_source_switch_re_times_nothing() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        let (mut backend, fake, kitchen) = local_delay_with_airplay();
        let id = id_of(&kitchen);
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.connect_input("mic", "Microphone", "USB");
        let mic = SourceId::Input {
            endpoint_id: "mic".to_owned(),
        };
        backend.set_airplay_enabled(&id, true).unwrap();
        backend.start(&mic).unwrap();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        fake.take_calls();
        backend.set_cast_offset(KITCHEN, 3000.0);
        assert_eq!(held(&backend), [Some(3000), Some(3150), Some(2750)]);
        assert_eq!(
            delay_calls(&fake),
            [Call::Delay(id, Duration::from_millis(1250))]
        );
        for (source, name) in [(SourceId::WholeSystem, "system mix"), (mic, "live input")] {
            backend.start(&source).unwrap();
            assert_eq!(
                held(&backend),
                [Some(3000), Some(3150), Some(2750)],
                "{name}"
            );
            assert_eq!(delay_calls(&fake), [], "{name}");
        }
    }

    // covers: C77
    #[test]
    fn airplay_speakers_wait_for_a_cast_speaker_whose_offset_is_longer_than_l() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        let (mut backend, fake, kitchen) = local_delay_with_airplay();
        let id = id_of(&kitchen);
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.set_airplay_enabled(&id, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        fake.take_calls();
        backend.set_cast_offset(KITCHEN, 3000.0);
        assert_eq!(held(&backend), [Some(3000), Some(3150), Some(2750)]);
        assert_eq!(
            fake.take_calls(),
            [Call::Delay(id.clone(), Duration::from_millis(1250))]
        );
        backend.set_cast_offset(KITCHEN, 1000.0);
        assert_eq!(held(&backend), [Some(1750), Some(1900), Some(1500)]);
        assert_eq!(fake.take_calls(), [Call::Delay(id, Duration::ZERO)]);
    }

    // covers: S401, S394
    #[test]
    fn with_d_s_at_0_airplay_plays_ahead_of_a_cast_speaker_only_at_a_negative_airplay_delay() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        use audiosync_airplay::latency::LatencySources;
        let (mut backend, fake, kitchen) = local_delay_with_airplay();
        let den = device(2, "Den", OPEN_TXT);
        fake.appear(&den);
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        for speaker in [&kitchen, &den] {
            backend.set_airplay_enabled(&id_of(speaker), true).unwrap();
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.set_cast_offset(KITCHEN, 20_000.0);
        fake.report_latency(&kitchen, 1_000_000, LatencySources::AUDIO_LATENCY);
        fake.report_latency(&den, 0, LatencySources::AUDIO_LATENCY);
        backend.poll();
        // L = L_s + E = 1750 + 1000: Den wants 1000 + 17 250, within the limit.
        assert_eq!(backend.airplay_ahead_ms(), 0.0);
        backend.set_airplay_adjustment(-2000.0);
        // L = 750: Den wants 1000 + 19 250.
        assert_eq!(backend.airplay_ahead_ms(), 250.0);
    }

    // covers: S401, S394, S283, P99
    #[test]
    fn how_far_airplay_plays_ahead_follows_e_a_receiver_offset_and_a_removed_speaker() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        use audiosync_airplay::latency::LatencySources;
        let (mut backend, fake, kitchen) = local_delay_with_airplay();
        let den = device(2, "Den", OPEN_TXT);
        fake.appear(&den);
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        // The app never sets d_s (S180); 3 s here brings them past P99's limit.
        for speaker in [&kitchen, &den] {
            backend.set_airplay_enabled(&id_of(speaker), true).unwrap();
            backend.set_airplay_delay(&id_of(speaker), 3000.0);
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.set_cast_offset(KITCHEN, 20_000.0);
        let report = |backend: &mut MockBackend, speaker: &Device, ms: u64| {
            fake.report_latency(speaker, ms * 1000, LatencySources::AUDIO_LATENCY);
            backend.poll();
        };
        report(&mut backend, &kitchen, 250);
        report(&mut backend, &den, 250);
        // E = 250 ms, L = 2000 ms: both want 3000 + 18 000 ms.
        assert_eq!(backend.airplay_ahead_ms(), 1000.0);
        report(&mut backend, &kitchen, 450);
        // A new E holds them back 200 ms less and gives Den E − e_s = 200:
        // a stale hold-back would say 1200, a stale offset 800.
        assert_eq!(
            backend.airplay_ahead_ms(),
            1000.0,
            "Den: 3000 + 200 + 17 800"
        );
        report(&mut backend, &den, 50);
        assert_eq!(
            backend.airplay_ahead_ms(),
            1200.0,
            "Den's offset alone: 400"
        );
        backend.set_airplay_enabled(&id_of(&den), false).unwrap();
        assert_eq!(backend.airplay_ahead_ms(), 800.0, "Kitchen: 3000 + 17 800");
    }

    // covers: C104
    #[test]
    fn the_master_never_reaches_the_cast_speakers_device_volume() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        let (mut backend, _fake, _kitchen) = local_delay_with_airplay();
        backend.set_master_volume(50.0);
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        let own = [(SpeakerKey::Cast(KITCHEN.to_owned()), 80.0)];
        backend.set_zone_volumes(ZoneVolumes::default(), &own);
        assert_eq!(cast.state().volumes, [0.8]);
        backend.set_master_volume(0.0);
        assert_eq!(cast.state().volumes, [0.8]);
        assert!(cast.state().mutes.is_empty());
    }

    // covers: S241
    #[test]
    fn calibrate_all_waits_for_the_cast_feeds_hold_back_and_a_guess_by_format() {
        use audiosync_cast::audio::{Codec, StreamFormat};
        use audiosync_cast::discovery::DeviceId;
        use audiosync_cast::host::{AttemptId, HostEvent};
        use audiosync_cast::media::MediaError;
        use audiosync_cast::session::SessionEvent;
        use audiosync_core::calibrate_all::Class;

        use crate::audio::calibrate_all::lineup;
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        let (mut backend, _fake, kitchen) = local_delay_with_airplay();
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        let device = DeviceId::parse(KITCHEN).unwrap();
        cast.report(HostEvent::Started {
            attempt: AttemptId(1),
            device,
            format: StreamFormat::wav(48_000).unwrap(),
        });
        backend.poll();
        let wait = |backend: &MockBackend| {
            lineup(backend)
                .members
                .into_iter()
                .find(|member| member.class == Class::Cast)
                .map(|member| member.latency_ms)
        };
        // No offset: the feed is held back to L = 1750 ms, then the WAV guess.
        assert_eq!(wait(&backend), Some(1750.0 + 3000.0));
        backend.set_cast_offset(KITCHEN, 1000.0);
        assert_eq!(wait(&backend), Some(1000.0 + 750.0 + 500.0), "measured");
        backend.set_cast_offset(KITCHEN, 0.0);
        assert_eq!(wait(&backend), Some(1750.0 + 3000.0), "0 ms is no offset");
        cast.report(HostEvent::Session {
            attempt: AttemptId(1),
            device,
            event: SessionEvent::FormatFallback {
                from: Codec::Wav,
                to: Codec::Flac,
                reason: MediaError::LoadFailed {
                    detailed_error_code: None,
                },
            },
        });
        backend.poll();
        assert_eq!(wait(&backend), Some(1750.0 + 6000.0), "FLAC");
    }

    // covers: S178
    #[test]
    fn the_airplay_delay_is_an_adjustment_on_top_of_the_sender_latency() {
        let (mut backend, fake, kitchen) = local_delay_with_airplay();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(backend.airplay_sender_latency_ms(), Some(1750.0));
        backend.set_airplay_adjustment(250.0);
        assert_eq!(backend.airplay_adjustment(), 250.0);
        assert_eq!(held(&backend), [Some(2000), Some(2150), Some(1750)]);
        // A is relative: a new L_s moves L with it.
        fake.set_latency(Duration::from_secs(1));
        backend.poll();
        assert_eq!(backend.airplay_sender_latency_ms(), Some(1000.0));
        assert_eq!(held(&backend), [Some(1250), Some(1400), Some(1000)]);
        backend.set_airplay_adjustment(f64::NAN);
        assert_eq!(backend.airplay_adjustment(), 250.0, "ignored");
        backend.set_airplay_adjustment(-9000.0);
        assert_eq!(backend.airplay_adjustment(), -2000.0, "clamped");
        assert_eq!(held(&backend), [Some(250), Some(400), Some(0)], "L = 0");
    }

    // covers: S235
    #[test]
    fn an_airplay_speaker_at_l_1750_with_delay_0_gets_a_calibration_window_of_at_least_l() {
        let (mut backend, _fake) = playing_airplay_for_calibration();
        backend.set_airplay_adjustment(-1750.0);
        let airplay = airplay_member(&backend);
        assert_eq!(airplay.offset_ms, Some(0.0), "the field shows 0");
        assert_eq!(
            airplay.latency_ms,
            1750.0 + 0.0 + 500.0,
            "L_s, hold-back, allowance"
        );
    }

    // covers: S235
    #[test]
    fn an_airplay_speaker_joins_calibration_at_the_paths_upper_bound_while_the_sender_reports_no_latency()
     {
        let (mut backend, fake) = playing_airplay_for_calibration();
        // A sender that reports no latency yet reaches the controller as 0.
        fake.set_latency(Duration::ZERO);
        backend.poll();
        assert_eq!(airplay_member(&backend).latency_ms, 3000.0 + 500.0);
    }

    fn playing_airplay_for_calibration() -> (MockBackend, FakeAirPlay) {
        let (mut backend, fake, kitchen) = local_delay_with_airplay();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        fake.state(&kitchen, SpeakerState::Playing);
        backend.poll();
        (backend, fake)
    }

    fn airplay_member(backend: &MockBackend) -> crate::audio::calibrate_all::Member {
        crate::audio::calibrate_all::lineup(backend)
            .members
            .into_iter()
            .find(|member| member.class == audiosync_core::calibrate_all::Class::AirPlay)
            .expect("the speaker plays")
    }

    // covers: S176, S178
    #[test]
    fn an_airplay_speaker_on_moves_local_outputs_to_l_plus_their_delay_and_off_back() {
        let (mut backend, fake, kitchen) = with_airplay();
        let id = id_of(&kitchen);
        backend.set_output_delay(SPEAKERS, 150.0);
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(delay_frames(&backend, SPEAKERS), 7_200, "its own delay");
        assert_eq!(delay_frames(&backend, HEADPHONES), 0);
        fake.take_calls();

        backend.set_airplay_enabled(&id, true).unwrap();
        // L + offset (S176): 1750 + 150 ms and 1750 + 0 ms at 48 kHz.
        assert_eq!(delay_frames(&backend, SPEAKERS), 91_200);
        assert_eq!(delay_frames(&backend, HEADPHONES), 84_000);
        assert_eq!(
            fake.take_calls(),
            [
                Call::Latency(8_820),
                Call::Add {
                    id: id.clone(),
                    volume: Volume::Db(-12.0),
                    delay: Duration::ZERO,
                }
            ]
        );
        assert_eq!(backend.enabled_airplay(), std::slice::from_ref(&id));

        backend.set_airplay_enabled(&id, false).unwrap();
        assert_eq!(delay_frames(&backend, SPEAKERS), 7_200, "back to its own");
        assert_eq!(delay_frames(&backend, HEADPHONES), 0);
        assert_eq!(fake.take_calls(), [Call::Remove(id), Call::Latency(4_410)]);
    }

    // covers: S21
    #[test]
    fn airplay_speakers_join_with_the_capture_and_leave_when_streaming_stops() {
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        let clock = SenderClock::new(Instant::now());
        let (_stream, input) = Stream::new(StreamConfig::default(), clock, Instant::now());
        let feed = FeedSlot::new(input);
        backend.set_airplay(fake.link(), Some(feed.clone()));
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let id = id_of(&kitchen);
        fake.appear(&kitchen);
        backend.poll();
        backend.set_airplay_enabled(&id, true).unwrap();
        assert!(fake.take_calls().is_empty(), "nothing streams yet");

        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(backend.driver().capture_feeds_airplay());
        assert!(!feed.is_free(), "the capture holds the feed");
        assert_eq!(
            fake.take_calls(),
            [
                Call::Latency(8_820),
                Call::Add {
                    id: id.clone(),
                    volume: Volume::Db(-12.0),
                    delay: Duration::ZERO,
                }
            ]
        );
        assert_eq!(delay_frames(&backend, SPEAKERS), 84_000);

        backend.stop();
        assert_eq!(
            fake.take_calls(),
            [Call::Remove(id.clone()), Call::Latency(4_410)]
        );
        assert!(feed.is_free(), "the feed is back for the next capture");
        assert_eq!(backend.enabled_airplay(), [id], "it stays on");
    }

    fn now_playing_sent(fake: &FakeAirPlay) -> Vec<NowPlaying> {
        fake.take_calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::NowPlaying(now_playing) => Some(now_playing),
                _ => None,
            })
            .collect()
    }

    // covers: S218
    #[test]
    fn the_playing_track_reaches_airplay_receivers_while_they_play() {
        let (mut backend, fake, kitchen) = with_airplay();
        let reader = FakeReader::with_icon(b"icon");
        backend.set_track_reader(reader.reader());
        backend.set_receiver_labels(shared_labels());
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.poll();
        assert_eq!(reader.following(), None, "nothing streams yet");

        backend
            .start(&SourceId::App {
                root_pid: PLAYER_PID,
            })
            .unwrap();
        backend.poll();
        assert_eq!(
            reader.following(),
            Some(Follow::App {
                executable: "player.exe".to_owned(),
                pid: Some(PLAYER_PID),
            })
        );
        reader.read(Some(track("player.exe", "Song", false, Some(b"cover"))));
        backend.poll();
        let sent = now_playing_sent(&fake);
        assert_eq!(sent.len(), 1, "{sent:?}");
        let track_sent = sent[0].track.as_ref().expect("a track");
        assert_eq!(
            track_sent.title, "Song",
            "a paused track of the source app counts"
        );
        assert_eq!(
            sent[0]
                .artwork
                .as_ref()
                .map(|artwork| artwork.large.as_slice()),
            Some(&b"cover"[..])
        );

        reader.read(Some(track("player.exe", "Song", false, Some(b"cover"))));
        backend.poll();
        assert!(now_playing_sent(&fake).is_empty(), "nothing changed");

        reader.read(None);
        backend.poll();
        assert!(now_playing_sent(&fake).is_empty(), "the paused track stays");
        thread::sleep(DROP_AFTER);
        reader.read(None);
        backend.poll();
        let sent = now_playing_sent(&fake);
        let track_sent = sent[0].track.as_ref().expect("labels");
        assert_eq!(
            (
                track_sent.artist.as_str(),
                sent[0]
                    .artwork
                    .as_ref()
                    .map(|artwork| artwork.large.as_slice())
            ),
            ("Player", Some(&b"icon"[..])),
            "with no session, the source's name and AudioSync's icon"
        );

        backend.stop();
        backend.poll();
        assert_eq!(reader.following(), None, "reading stops with the stream");
        assert_eq!(
            now_playing_sent(&fake),
            [NowPlaying::default()],
            "a receiver that starts later gets no track from before"
        );
    }

    // covers: S218
    #[test]
    fn a_mix_shows_only_a_playing_track_and_otherwise_its_picker_name() {
        let (mut backend, fake, kitchen) = with_airplay();
        let reader = FakeReader::with_icon(b"icon");
        backend.set_track_reader(reader.reader());
        backend.set_receiver_labels(shared_labels());
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        let mix_artist = |reader: &FakeReader, backend: &mut MockBackend, track| {
            reader.read(track);
            backend.poll();
            now_playing_sent(&fake)
                .last()
                .and_then(|sent| sent.track.as_ref())
                .map(|track| track.artist.clone())
        };

        backend
            .start(&SourceId::AppsExcept {
                executables: vec!["chat.exe".to_owned(), "game.exe".to_owned()],
            })
            .unwrap();
        backend.poll();
        let playing = Some(track("Spotify.exe", "Song", true, Some(b"cover")));
        assert_eq!(
            mix_artist(&reader, &mut backend, playing).as_deref(),
            Some("Song artist")
        );
        let paused = Some(track("Spotify.exe", "Song", false, Some(b"cover")));
        assert_eq!(
            mix_artist(&reader, &mut backend, paused).as_deref(),
            Some("Every app but Chat + Game"),
            "the app that played last keeps no paused track in a mix, as on the Mac"
        );

        backend.stop();
        backend.poll();
        backend
            .start(&SourceId::Apps {
                root_pids: Vec::new(),
                executables: vec!["player.exe".to_owned(), "chat.exe".to_owned()],
            })
            .unwrap();
        backend.poll();
        assert_eq!(
            mix_artist(&reader, &mut backend, None).as_deref(),
            Some("Player + Chat")
        );
    }

    // covers: S476
    #[test]
    fn a_mix_is_named_to_airplay_receivers_by_the_names_its_apps_give_themselves() {
        let (mut backend, fake, kitchen) = with_airplay();
        let reader = FakeReader::with_icon(b"icon");
        backend.set_track_reader(reader.reader());
        backend.set_receiver_labels(shared_labels());
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.add_app(7000, "WhatsApp.Root.exe");
        backend.name_app(7000, "WhatsApp");
        backend.list_sources().unwrap();
        backend.wait_app_names();

        backend
            .start(&SourceId::Apps {
                root_pids: Vec::new(),
                executables: vec!["player.exe".to_owned(), "WhatsApp.Root.exe".to_owned()],
            })
            .unwrap();
        backend.poll();
        reader.read(None);
        backend.poll();
        let artist = now_playing_sent(&fake)
            .last()
            .and_then(|sent| sent.track.as_ref())
            .map(|track| track.artist.clone());
        assert_eq!(artist.as_deref(), Some("Player + WhatsApp"));
    }

    // covers: S218
    #[test]
    fn an_input_device_source_names_the_device_to_airplay_receivers() {
        let (mut backend, fake, kitchen) = with_airplay();
        backend.connect_input("mic", "USB Microphone", "USB");
        let reader = FakeReader::with_icon(b"icon");
        backend.set_track_reader(reader.reader());
        backend.set_receiver_labels(shared_labels());
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend
            .start(&SourceId::Input {
                endpoint_id: "mic".to_owned(),
            })
            .unwrap();
        backend.poll();
        reader.read(None);
        backend.poll();
        let sent = now_playing_sent(&fake);
        let track_sent = sent.last().and_then(|sent| sent.track.as_ref());
        assert_eq!(
            track_sent.map(|track| (track.title.as_str(), track.artist.as_str())),
            Some(("Title label", "USB Microphone")),
            "{sent:?}"
        );
    }

    // covers: S218
    #[test]
    fn an_input_device_that_cant_be_named_gets_the_unnamed_source_label() {
        let (mut backend, fake, kitchen) = with_airplay();
        backend.connect_input("mic", "USB Microphone", "USB");
        let reader = FakeReader::with_icon(b"icon");
        backend.set_track_reader(reader.reader());
        backend.set_receiver_labels(shared_labels());
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend
            .start(&SourceId::Input {
                endpoint_id: "mic".to_owned(),
            })
            .unwrap();
        backend.fail_input_listing(Some(BackendError::NotResponding));
        backend.poll();
        reader.read(None);
        backend.poll();
        let sent = now_playing_sent(&fake);
        let track_sent = sent.last().and_then(|sent| sent.track.as_ref());
        assert_eq!(
            track_sent.map(|track| track.artist.as_str()),
            Some("Unnamed label"),
            "{sent:?}"
        );

        backend.fail_input_listing(None);
        reader.read(None);
        backend.poll();
        let sent = now_playing_sent(&fake);
        assert_eq!(
            sent.last()
                .and_then(|sent| sent.track.as_ref())
                .map(|track| track.artist.as_str()),
            Some("USB Microphone"),
            "a listing that works again names the device: {sent:?}"
        );
    }

    // covers: S329
    #[test]
    fn a_capture_started_while_a_hung_one_holds_the_airplay_feed_takes_it_once_its_back() {
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        let clock = SenderClock::new(Instant::now());
        let (_stream, input) = Stream::new(StreamConfig::default(), clock, Instant::now());
        let feed = FeedSlot::new(input);
        backend.set_airplay(fake.link(), Some(feed.clone()));
        // The last capture, let go while Windows audio hung, still holds the
        // feed: the next one starts without it.
        let held = feed.lease().expect("the feed is free");
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(!backend.driver().capture_feeds_airplay());
        backend.poll();
        assert!(!backend.driver().capture_feeds_airplay(), "still held");

        // Windows audio answers: that capture ends and gives the feed back,
        // and the session starts again to feed the speakers, streaming on.
        drop(held);
        let events = backend.poll();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, BackendEvent::Stopped { .. })),
            "{events:?}"
        );
        assert!(
            backend.driver().capture_feeds_airplay(),
            "the capture feeds the speakers"
        );
        assert!(!feed.is_free(), "the new capture holds the feed");
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        backend.poll();
        assert!(backend.driver().capture_feeds_airplay(), "it starts once");
    }

    // covers: S329
    #[test]
    fn a_capture_started_while_a_hung_one_holds_the_cast_tap_takes_it_once_its_back() {
        use crate::audio::cast::tests::FakeCast;
        let mut backend = backend();
        backend.set_cast(FakeCast::default().link());
        let held = backend
            .cast
            .as_ref()
            .and_then(CastSpeakers::lease)
            .expect("the tap is free");
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(!backend.driver().capture_feeds_cast());
        backend.poll();
        assert!(!backend.driver().capture_feeds_cast(), "still held");

        drop(held);
        let events = backend.poll();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, BackendEvent::Stopped { .. })),
            "{events:?}"
        );
        assert!(
            backend.driver().capture_feeds_cast(),
            "the capture feeds the Cast speaker"
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        backend.poll();
        assert_eq!(
            backend.driver().captures_started().len(),
            2,
            "it starts once"
        );
    }

    // covers: S281
    #[test]
    fn a_new_l_from_the_sender_re_anchors_the_playing_outputs() {
        let (mut backend, fake, kitchen) = with_airplay();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        assert_eq!(delay_frames(&backend, SPEAKERS), 84_000);
        fake.set_latency(Duration::from_secs(1));
        backend.poll();
        assert_eq!(delay_frames(&backend, SPEAKERS), 48_000);
    }

    // covers: S177
    #[test]
    fn an_airplay_speaker_that_needs_a_password_is_turned_off_and_outputs_follow() {
        let (mut backend, fake, kitchen) = with_airplay();
        let id = id_of(&kitchen);
        backend.set_output_delay(SPEAKERS, 150.0);
        backend.set_airplay_enabled(&id, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        fake.state(&kitchen, SpeakerState::Playing);
        assert_eq!(
            backend.poll(),
            [
                BackendEvent::AirPlayChanged,
                BackendEvent::AirPlayPlaying { id: id.clone() }
            ]
        );
        fake.fail(&kitchen, ErrorKind::PasswordRequired);
        assert_eq!(
            backend.poll(),
            [
                BackendEvent::AirPlayChanged,
                BackendEvent::AirPlayFailed {
                    id: id.clone(),
                    problem: AirPlayProblem::NeedsPassword,
                }
            ]
        );
        assert!(backend.enabled_airplay().is_empty());
        assert_eq!(delay_frames(&backend, SPEAKERS), 7_200);
    }

    #[test]
    fn airplay_is_logged() {
        let (mut backend, log, dir) = logged_backend("airplay_is_logged");
        let fake = FakeAirPlay::new();
        backend.set_airplay(fake.link(), None);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        let id = id_of(&kitchen);
        fake.appear(&kitchen);
        backend.poll();
        backend.set_airplay_enabled(&id, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        fake.state(&kitchen, SpeakerState::Playing);
        fake.fail(&kitchen, ErrorKind::Lost);
        backend.poll();
        backend.stop();
        let messages = logged(&log, &dir);
        assert_in_order(
            &messages,
            &[
                "AirPlay: the sender runs, L = 1750 ms",
                "AirPlay receiver found: \"Kitchen\" (02005E005301), can play",
                "AirPlay speaker \"Kitchen\" (02005E005301) switched on",
                "local outputs play at L + their offset (L = 1750 ms",
                "capture started:",
                "AirPlay speaker \"Kitchen\" (02005E005301) added: volume 60 (-12.0 dB), delay 0 ms",
                "AirPlay speaker \"Kitchen\" (02005E005301): playing",
                "AirPlay speaker \"Kitchen\" (02005E005301) error: Lost (ConnectionLost)",
                "AirPlay speaker \"Kitchen\" (02005E005301) removed",
            ],
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A starter that hands out `senders` in turn, then fails.
    fn starter_of(senders: Vec<Option<StartedSender>>) -> SenderStarter {
        let mut senders = senders.into_iter();
        Box::new(move || senders.next().flatten())
    }

    fn not_browsing(fake: &FakeAirPlay) -> Option<StartedSender> {
        Some(StartedSender {
            link: fake.link(),
            feed: None,
            browsing: false,
        })
    }

    // covers: S101
    #[test]
    fn an_airplay_sender_that_cant_start_at_launch_is_reported_and_retry_starts_one() {
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        let clock = SenderClock::new(Instant::now());
        let (_stream, input) = Stream::new(StreamConfig::default(), clock, Instant::now());
        let feed = FeedSlot::new(input);
        backend.start_airplay(
            starter_of(vec![
                None,
                Some(StartedSender::browsing(fake.link(), Some(feed))),
            ]),
            PairingStore::in_memory(),
        );
        assert_eq!(backend.poll(), [BackendEvent::AirPlayStopped]);
        assert!(backend.poll().is_empty(), "told once");
        backend.start(&SourceId::WholeSystem).unwrap();
        assert!(!backend.driver().capture_feeds_airplay());

        backend.retry_airplay();
        assert_eq!(backend.poll(), [BackendEvent::AirPlayChanged]);
        assert!(
            backend.driver().capture_feeds_airplay(),
            "the capture feeds the new sender"
        );
        assert_eq!(playing(&backend), [HEADPHONES, SPEAKERS]);
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        fake.appear(&kitchen);
        backend.poll();
        assert_eq!(backend.airplay_speakers().len(), 1);
    }

    // covers: S329
    #[test]
    fn a_retry_while_the_input_device_is_away_keeps_waiting_for_it() {
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        let clock = SenderClock::new(Instant::now());
        let (_stream, input) = Stream::new(StreamConfig::default(), clock, Instant::now());
        backend.start_airplay(
            starter_of(vec![
                None,
                Some(StartedSender::browsing(
                    fake.link(),
                    Some(FeedSlot::new(input)),
                )),
            ]),
            PairingStore::in_memory(),
        );
        assert_eq!(backend.poll(), [BackendEvent::AirPlayStopped]);
        backend.connect_input("mic", "Microphone", "USB");
        let source = SourceId::Input {
            endpoint_id: "mic".to_owned(),
        };
        backend.start(&source).unwrap();
        backend.disconnect_input("mic");
        let events: Vec<BackendEvent> = (0..2 * RESTART_DELAY_POLLS)
            .flat_map(|_| backend.poll())
            .collect();
        assert_eq!(events, [BackendEvent::InputAway]);
        backend.retry_airplay();
        assert_eq!(backend.poll(), [BackendEvent::AirPlayChanged]);
        assert_eq!(backend.running_source(), Some(source));
        assert_eq!(backend.driver().capture_attempts(), 1 + 1);
        backend.connect_input("mic", "Microphone", "USB");
        let events: Vec<BackendEvent> = (0..RESTART_DELAY_POLLS)
            .flat_map(|_| backend.poll())
            .collect();
        assert_eq!(events, [BackendEvent::CaptureFree]);
        assert!(
            backend.driver().capture_feeds_airplay(),
            "the capture feeds the new sender"
        );
    }

    // covers: S101
    #[test]
    fn an_airplay_sender_whose_discovery_cant_start_is_reported_and_retry_starts_a_new_one() {
        let mut backend = backend();
        let first = FakeAirPlay::new();
        let second = FakeAirPlay::new();
        backend.start_airplay(
            starter_of(vec![
                not_browsing(&first),
                Some(StartedSender::browsing(second.link(), None)),
            ]),
            PairingStore::in_memory(),
        );
        assert_eq!(backend.poll(), [BackendEvent::AirPlayStopped]);
        assert!(backend.poll().is_empty(), "told once");

        backend.retry_airplay();
        backend.poll();
        let kitchen = device(1, "Kitchen", OPEN_TXT);
        second.appear(&kitchen);
        backend.poll();
        assert_eq!(backend.airplay_speakers().len(), 1);
    }

    // covers: S101
    #[test]
    fn a_retry_whose_discovery_still_cant_start_is_reported_again() {
        let mut backend = backend();
        let first = FakeAirPlay::new();
        let second = FakeAirPlay::new();
        let third = FakeAirPlay::new();
        backend.start_airplay(
            starter_of(vec![
                not_browsing(&first),
                not_browsing(&second),
                Some(StartedSender::browsing(third.link(), None)),
            ]),
            PairingStore::in_memory(),
        );
        assert_eq!(backend.poll(), [BackendEvent::AirPlayStopped]);
        backend.retry_airplay();
        let events = backend.poll();
        assert!(events.contains(&BackendEvent::AirPlayStopped), "{events:?}");
        // And Retry still works after that.
        backend.retry_airplay();
        assert!(!backend.poll().contains(&BackendEvent::AirPlayStopped));
    }

    // covers: S101
    #[test]
    fn a_retry_whose_sender_still_cant_start_is_reported_again() {
        let mut backend = backend();
        backend.start_airplay(starter_of(vec![None, None]), PairingStore::in_memory());
        assert_eq!(backend.poll(), [BackendEvent::AirPlayStopped]);
        backend.retry_airplay();
        assert_eq!(backend.poll(), [BackendEvent::AirPlayStopped]);
        assert!(backend.airplay_speakers().is_empty());
    }

    /// Polls in 10 s, the wait before a failed sender start is tried again.
    fn polls_in_ten_seconds() -> usize {
        (Duration::from_secs(10).as_millis() / super::super::outputs::POLL_PERIOD.as_millis())
            as usize
    }

    /// A starter that counts its calls and gives a sender only at call `works_at`.
    fn counted_starter(fake: &FakeAirPlay, works_at: u32) -> (SenderStarter, Arc<SyncCell<u32>>) {
        let starts = Arc::new(SyncCell::new(0));
        let counted = starts.clone();
        let fake = fake.clone();
        let starter: SenderStarter = Box::new(move || {
            counted.set(counted.get() + 1);
            (counted.get() == works_at).then(|| StartedSender::browsing(fake.link(), None))
        });
        (starter, starts)
    }

    // covers: S101
    #[test]
    fn an_airplay_sender_that_cant_start_is_started_again_every_ten_seconds_until_one_runs() {
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        let (starter, starts) = counted_starter(&fake, 3);
        backend.start_airplay(starter, PairingStore::in_memory());
        let wait = polls_in_ten_seconds();
        let events: Vec<BackendEvent> = (1..wait).flat_map(|_| backend.poll()).collect();
        assert_eq!(events, [BackendEvent::AirPlayStopped]);
        assert_eq!(starts.get(), 1, "nothing starts before 10 s");
        assert!(
            backend.poll().is_empty(),
            "a start failing again is told once"
        );
        assert_eq!(starts.get(), 2, "10 s after the failed start");
        for _ in 1..wait {
            backend.poll();
        }
        assert_eq!(starts.get(), 2);
        assert_eq!(backend.poll(), [BackendEvent::AirPlayChanged]);
        assert_eq!(starts.get(), 3);
        assert!(backend.airplay_browsing());
        for _ in 0..3 * wait {
            backend.poll();
        }
        assert_eq!(starts.get(), 3, "a running sender isn't started again");
    }

    // covers: S101
    #[test]
    fn a_retry_while_a_restart_waits_starts_the_sender_once() {
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        let (starter, starts) = counted_starter(&fake, 2);
        backend.start_airplay(starter, PairingStore::in_memory());
        backend.poll();
        backend.poll();
        backend.retry_airplay();
        assert_eq!(starts.get(), 2);
        for _ in 0..3 * polls_in_ten_seconds() {
            backend.poll();
        }
        assert_eq!(
            starts.get(),
            2,
            "the restart the failure planned is dropped"
        );
        assert!(backend.airplay_browsing());
    }

    #[test]
    fn a_retry_after_the_shut_down_starts_no_airplay_sender() {
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        let (starter, starts) = counted_starter(&fake, 2);
        backend.start_airplay(starter, PairingStore::in_memory());
        backend.shut_down();
        backend.retry_airplay();
        assert_eq!(starts.get(), 1);
        assert!(!backend.airplay_browsing());
    }

    // covers: S101
    #[test]
    fn an_airplay_sender_whose_discovery_cant_start_is_started_again_every_ten_seconds() {
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        let starts = Arc::new(SyncCell::new(0));
        let counted = starts.clone();
        let link = fake.clone();
        let starter: SenderStarter = Box::new(move || {
            counted.set(counted.get() + 1);
            Some(StartedSender {
                link: link.link(),
                feed: None,
                browsing: counted.get() == 3,
            })
        });
        backend.start_airplay(starter, PairingStore::in_memory());
        let wait = polls_in_ten_seconds();
        let events: Vec<BackendEvent> = (1..wait).flat_map(|_| backend.poll()).collect();
        assert_eq!(events, [BackendEvent::AirPlayStopped]);
        assert!(
            !backend.poll().contains(&BackendEvent::AirPlayStopped),
            "told once"
        );
        assert_eq!(starts.get(), 2, "10 s after the start without discovery");
        for _ in 0..wait {
            backend.poll();
        }
        assert_eq!(starts.get(), 3);
        assert!(backend.airplay_browsing());
        for _ in 0..3 * wait {
            backend.poll();
        }
        assert_eq!(starts.get(), 3, "a sender that lists isn't started again");
    }

    // covers: S101
    #[test]
    fn restarts_whose_discovery_still_cant_start_leave_a_running_capture_alone() {
        let mut backend = backend();
        let fake = FakeAirPlay::new();
        let starts = Arc::new(SyncCell::new(0));
        let counted = starts.clone();
        let starter: SenderStarter = Box::new(move || {
            counted.set(counted.get() + 1);
            Some(StartedSender {
                link: fake.link(),
                feed: None,
                browsing: false,
            })
        });
        backend.start_airplay(starter, PairingStore::in_memory());
        backend.start(&SourceId::WholeSystem).unwrap();
        let captures = backend.driver().captures_started().len();
        let outputs = playing(&backend);
        for _ in 0..2 * polls_in_ten_seconds() {
            backend.poll();
        }
        assert_eq!(starts.get(), 3, "two restarts");
        assert_eq!(backend.driver().captures_started().len(), captures);
        assert_eq!(playing(&backend), outputs);
    }

    // covers: S281, S178, S177
    #[test]
    fn a_new_airplay_latency_retimes_the_local_outputs_and_keeps_the_adjustment() {
        use audiosync_airplay::latency::LatencySources;

        let (mut backend, fake, kitchen) = local_delay_with_airplay();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_airplay_adjustment(250.0);
        assert_eq!(held(&backend), [Some(2000), Some(2150), Some(1750)]);
        fake.report_latency(&kitchen, 220_000, LatencySources::AUDIO_LATENCY);
        backend.poll();
        assert_eq!(backend.airplay_sender_latency_ms(), Some(1970.0), "L_s + E");
        assert_eq!(held(&backend), [Some(2220), Some(2370), Some(1970)]);
        fake.set_latency(Duration::from_secs(2));
        backend.poll();
        assert_eq!(backend.airplay_sender_latency_ms(), Some(2220.0));
        assert_eq!(backend.airplay_adjustment(), 250.0, "A stays");
        assert_eq!(held(&backend), [Some(2470), Some(2620), Some(2220)]);
    }

    // covers: S187, S177
    #[test]
    fn an_airplay_latency_step_fades_each_local_output_out_and_in() {
        let (mut backend, fake, kitchen) = local_delay_with_airplay();
        backend.set_output_delay(USB, 250.0);
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        fake.set_latency(Duration::from_millis(500));
        backend.poll();
        let play = |backend: &mut MockBackend, ticks: usize| {
            let mut played: [Vec<f32>; 2] = Default::default();
            for _ in 0..ticks {
                backend.feed_capture_level(480, 0.5);
                for (id, out) in [BUILT_IN, USB].iter().zip(&mut played) {
                    let block = backend.render_output(id, 480);
                    out.extend(block.chunks(2).map(|frame| frame[0]));
                }
            }
            played
        };
        let before = play(&mut backend, 100);
        fake.set_latency(Duration::from_millis(1000));
        backend.poll();
        assert_eq!(held(&backend)[..2], [Some(1000), Some(1250)]);
        let after = play(&mut backend, 100);
        for (d_ms, (before, after)) in [0, 250].iter().zip(before.iter().zip(&after)) {
            let full = *before.last().unwrap();
            assert!(full > 0.1, "d = {d_ms} ms plays before the step: {full}");
            let jump = std::iter::once(&full)
                .chain(after)
                .zip(after)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(
                jump < full / 100.0,
                "d = {d_ms} ms jumps by {jump} of {full}"
            );
            assert!(after.contains(&0.0), "d = {d_ms} ms pauses for the step");
            assert_eq!(*after.last().unwrap(), full, "d = {d_ms} ms plays again");
        }
    }

    // covers: S281
    #[test]
    fn a_new_airplay_latency_beside_a_cast_speaker_waits_for_the_longer_of_the_two() {
        use crate::audio::cast::tests::{FakeCast, KITCHEN};
        let (mut backend, fake, kitchen) = local_delay_with_airplay();
        let id = id_of(&kitchen);
        let cast = FakeCast::default();
        cast.announce(KITCHEN, "Kitchen", audiosync_cast::discovery::DEVICE_PORT);
        backend.set_cast(cast.link());
        backend.poll();
        backend.set_airplay_enabled(&id, true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        backend.set_cast_enabled(KITCHEN, true).unwrap();
        backend.set_cast_offset(KITCHEN, 3000.0);
        assert_eq!(held(&backend), [Some(3000), Some(3150), Some(2750)]);
        fake.take_calls();

        fake.set_latency(Duration::from_secs(2));
        backend.poll();
        assert_eq!(backend.airplay_sender_latency_ms(), Some(2000.0));
        assert_eq!(
            held(&backend),
            [Some(3000), Some(3150), Some(2750)],
            "the Cast wait stays the longer"
        );
        assert_eq!(
            delay_calls(&fake),
            [Call::Delay(id.clone(), Duration::from_millis(1000))]
        );

        fake.set_latency(Duration::from_millis(3500));
        backend.poll();
        assert_eq!(
            held(&backend),
            [Some(3500), Some(3650), Some(3250)],
            "L is now the longer"
        );
        assert_eq!(delay_calls(&fake), [Call::Delay(id, Duration::ZERO)]);
    }

    // covers: S283, S237
    #[test]
    fn calibrate_all_measures_relative_to_the_reported_latency() {
        use audiosync_airplay::latency::LatencySources;
        use audiosync_core::calibrate_all::{AIRPLAY_LATENCY_ALLOWANCE_MS, Class};
        use audiosync_core::policy::delay::native_airplay_adjustment_ms;

        use crate::audio::calibrate_all::lineup;

        let (mut backend, fake, kitchen) = local_delay_with_airplay();
        backend.set_airplay_enabled(&id_of(&kitchen), true).unwrap();
        backend.start(&SourceId::WholeSystem).unwrap();
        fake.state(&kitchen, SpeakerState::Playing);
        fake.report_latency(&kitchen, 220_000, LatencySources::AUDIO_LATENCY);
        backend.poll();
        let member = lineup(&backend)
            .members
            .into_iter()
            .find(|member| member.class == Class::AirPlay)
            .expect("Kitchen is measured");
        assert_eq!(member.offset_ms, Some(1970.0), "the field: L_s + E + A");
        assert_eq!(
            member.latency_ms,
            1970.0 + 220.0 + AIRPLAY_LATENCY_ALLOWANCE_MS,
            "the window adds R_s"
        );
        // Heard 30 ms after the reference, Kitchen moves A by those 30 ms
        // alone: E is already in L_s + E.
        let sender_ms = backend.airplay_sender_latency_ms().expect("a sender");
        assert_eq!(
            native_airplay_adjustment_ms(1970.0 + 30.0, sender_ms),
            Some(30.0)
        );
    }

    /// A local output switched on at the captured endpoint and off again
    /// hands the whole system back to that endpoint's loopback.
    // covers: S480
    #[cfg(windows)]
    #[test]
    fn a_local_output_switched_on_and_off_at_the_endpoint_gives_the_capture_back_to_it() {
        let mut backend = routed_to_the_speakers();
        backend.set_output_enabled(SPEAKERS, true).unwrap();
        backend.poll();
        backend.check_routing_now();
        backend.poll();
        assert_eq!(backend.driver().capture_routes().last(), Some(&None));
        backend.set_output_enabled(SPEAKERS, false).unwrap();
        backend.poll();
        backend.check_routing_now();
        backend.poll();
        assert_eq!(
            backend.driver().capture_routes().last(),
            Some(&Some(SPEAKERS.to_owned())),
            "{:?}",
            backend.driver().capture_routes()
        );
    }
}
