//! AudioSync's own AirPlay sender ([`audiosync_airplay`]) through the C
//! interface, for the macOS app, which links one Rust static library and so
//! reaches the sender through the core's.
//!
//! The host creates a sender, starts browsing the local network and takes
//! the receivers it finds, one change at a time, with their ID, name, model,
//! whether they can play from this sender and discovery's hints. It adds and
//! removes speakers by those IDs, sets each one's volume and the master, and
//! takes what happens to them as events: their state, the errors that end
//! their sessions with the reason to show, their latency, warnings, a
//! volume changed on the speaker itself (P122), and the base latency L
//! local outputs line up with (P113, P114). The capture thread
//! hands the sender its audio through an input handle
//! ([`asc_airplay_take_input`]) at the capture rate; the input resamples it
//! to 44.1 kHz (P73) without allocating, locking or logging (P6).
//!
//! Pairing and passwords: the host opens the pairing store
//! ([`asc_airplay_open_pairings`], see [`crate::airplay_pairings`]) before
//! discovery starts. An Apple TV it holds credentials for is listed as
//! available, and every session to it verifies with them (P55); one it
//! doesn't is listed as needing a PIN. The host starts a PIN pairing
//! ([`asc_airplay_start_pairing`]) only when the user turns such a receiver
//! on, asks the user for the PIN when [`AIRPLAY_EVENT_PIN_NEEDED`] comes,
//! and submits it ([`asc_airplay_submit_pin`]); [`AIRPLAY_EVENT_PAIRED`]
//! follows once the credentials are stored, or
//! [`AIRPLAY_EVENT_PAIRING_FAILED`] with why, a wrong PIN included. A
//! receiver that turns its stored credentials down (it was reset) has them
//! forgotten and is listed as needing a PIN again. A password the host
//! hands over ([`asc_airplay_set_password`]) serves that receiver's
//! sessions and pairings until the handle is destroyed; it is never
//! stored, and forgotten when the receiver turns it down. PINs and
//! passwords cross this interface only inward, and credentials never do:
//! nothing here logs or returns a PIN, password, key or credential. The
//! AirPlay 2 path, behind its hidden switch, keeps its device ID and the
//! HomeKit credentials its pairings give in a file of their own
//! ([`asc_airplay_open_airplay2_identity`], see
//! [`crate::airplay2_identity`]), the same way.
//!
//! Threads: every `asc_airplay_*` call on a sender handle runs on one control
//! thread at a time (never an audio thread: they allocate, and
//! `asc_airplay_destroy` waits for the sender's threads), and
//! `asc_airplay_destroy` runs once no other call on that handle can run. An
//! input handle's `asc_airplay_input_write` runs on one capture thread at a
//! time, `asc_airplay_input_set_rate` on any thread, and its destroy once no
//! write can run; it may outlive its sender, whose audio then goes nowhere.
//! The sender itself runs its own threads and sockets (P6), which this
//! module never touches.
//!
//! Panics: a bug anywhere in the sender must not end the host. Every call
//! here runs its work behind [`std::panic::catch_unwind`] (the core's
//! release build unwinds): a panic inside one returns that call's failure
//! value (null, false or 0) and marks its handle dead, and a panic that
//! ends the sender's driver thread does the same, as does discovery's
//! browser dying (its mDNS daemon ended). A dead handle's calls do
//! nothing and return their failure values, except that
//! [`asc_airplay_next_event`] reports [`AIRPLAY_EVENT_FAILED`] once; the
//! host then destroys it and may create a new sender. A panic in an input
//! write marks the input and its sender dead. Destroying a dead handle
//! still frees it. The failure's detail says where the panic happened, as
//! a source file and line, never what it said (S205): a panic hook,
//! installed once by the first [`asc_airplay_create`] in front of the one
//! that was there before, notes each panic's location.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, CString, c_char};
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use audiosync_airplay::audio::SAMPLE_RATE;
use audiosync_airplay::bad_network::{self, BAD_NETWORK_ENV, BadNetwork};
use audiosync_airplay::dacp::{DacpAdvertiser, RemoteCommand};
use audiosync_airplay::discovery::mdns::{MdnsAdvertiser, MdnsBrowser};
use audiosync_airplay::discovery::{
    Browser, Device, DeviceKey, ProductKind, ProtocolPath, ServiceKind, shown_text,
};
use audiosync_airplay::encrypted::ReceiverKey;
use audiosync_airplay::error::{ErrorKind, UnsupportedReason, UserReason, Warning};
use audiosync_airplay::homekit::HomeKitCredentials;
use audiosync_airplay::input::InputWriter;
use audiosync_airplay::latency::session_latency_frames;
use audiosync_airplay::metadata::{Artwork, TrackInfo};
use audiosync_airplay::pairing::{Credentials, PairingEvent};
use audiosync_airplay::secret::Secret;
use audiosync_airplay::sender::{
    AIRPLAY2_AUTO_ENV, AIRPLAY2_SWITCH_ENV, NowPlaying, Progress, ReceiverEvent, ReceiverInfo,
    Sender, SenderConfig, SenderEvent, SpeakerError, SpeakerEvent, SpeakerOptions, SpeakerState,
    airplay2_auto, airplay2_switch,
};
use audiosync_airplay::stream::{
    MAX_DELAY, MAX_LATENCY_FRAMES, MIN_LATENCY_FRAMES, SpeakerCounters, SpeakerLatency,
};
use audiosync_airplay::takeover::TakeoverReport;
use audiosync_airplay::targets::{Target, TargetChange, TargetId};
use audiosync_airplay::volume::Volume;

use super::ring::AscRingWriter;
use super::standby::{DENON_NONE, STANDBY_OUTCOME_NONE, denon_code, standby_outcome_code};
use super::{host_slice, stereo_samples};
use crate::airplay_pairings::{Access, Loaded, PairingStore};
use crate::airplay2_identity::IdentityStore;
use crate::airplay2_timing::{self, TimingStore};
use crate::fade::InputFade;
use crate::policy::Seconds;
use crate::policy::airplay_reconnect::stays_on_after;
use crate::policy::airplay_standby::Outcome;
use crate::policy::airplay_volume::{
    MAC, Reads, kept_volume, refuses_reads, slider_held, within_echo_window,
};
use crate::policy::on_demand::{self, OnDemand};
use crate::policy::remote::{
    Action, App, Command, Control, Event as RemoteEvent, MUTED_DB, OwnVolume, Playback, Remote,
};
use crate::resample::Resampler;
use crate::ring::{RingMove, is_supported_rate};
use crate::volume::{
    NO_ZONE_POSITION, ReadBack, RowMove, device_level, device_level_for_db, device_volume,
    gain_for_position, is_echo_of, level_move, level_on_speaker, level_set_on_speaker,
    sanitize_own, set_grid_db,
};

/// What a receiver event reports ([`AscAirPlayReceiver::event`]): discovery
/// found a receiver.
pub const AIRPLAY_APPEARED: i32 = 1;
/// Its records or its verdict changed.
pub const AIRPLAY_CHANGED: i32 = 2;
/// It left the network, or discovery stopped.
pub const AIRPLAY_GONE: i32 = 3;

/// Whether a receiver can play from this sender
/// ([`AscAirPlayReceiver::availability`]): it can.
pub const AIRPLAY_AVAILABLE: i32 = 0;
/// An Apple TV that asks for a PIN once (the legacy pairing, P46).
pub const AIRPLAY_NEEDS_PIN: i32 = 1;
/// It asks for a password (P39).
pub const AIRPLAY_NEEDS_PASSWORD: i32 = 2;
/// It likely needs another kind of pairing (P16).
pub const AIRPLAY_NEEDS_PAIRING: i32 = 3;
/// Only AirPlay 2 could serve it, and that path is off (P2).
pub const AIRPLAY_AIRPLAY2_ONLY: i32 = 4;
/// The sender can't drive it (P139); [`AscAirPlayReceiver::unsupported`]
/// says why.
pub const AIRPLAY_UNSUPPORTED: i32 = 5;

/// Why a receiver can't play ([`AscAirPlayReceiver::unsupported`]): no
/// reason, it can (or the reason is not one of these).
pub const AIRPLAY_REASON_NONE: i32 = 0;
/// No encryption mode the sender supports.
pub const AIRPLAY_REASON_ENCRYPTION: i32 = 1;
/// No codec the sender may use.
pub const AIRPLAY_REASON_CODEC: i32 = 2;
/// No UDP transport.
pub const AIRPLAY_REASON_TRANSPORT: i32 = 3;
/// Its methods lack ANNOUNCE, SETUP or RECORD.
pub const AIRPLAY_REASON_METHODS: i32 = 4;
/// A format other than 44 100 Hz, 16-bit stereo.
pub const AIRPLAY_REASON_FORMAT: i32 = 5;
/// Only AirPlay 2 could serve it.
pub const AIRPLAY_REASON_AIRPLAY2_ONLY: i32 = 6;
/// It refused NTP timing, and PTP timing can't take its place (P157,
/// P158).
pub const AIRPLAY_REASON_TIMING: i32 = 7;
/// Sixteen AirPlay 2 sessions run; it waits for a place and starts when
/// one ends for good (P204).
pub const AIRPLAY_REASON_TOO_MANY_AIRPLAY2: i32 = 8;
/// The Apple TV of a home theater group that plays, or the group of an
/// Apple TV that plays by itself (P177).
pub const AIRPLAY_REASON_PLAYS_THROUGH_SPEAKERS: i32 = 9;
/// It takes only PTP, and the PTP service runs for receivers on another
/// network; it waits and starts once the service is free (P205).
pub const AIRPLAY_REASON_PTP_OTHER_NETWORK: i32 = 10;

/// What discovery saw ([`AscAirPlayReceiver::flags`]), bit by bit: it
/// announces `_raop._tcp` (AirPlay 1 audio).
pub const AIRPLAY_FLAG_RAOP: u32 = 1;
/// It announces `_airplay._tcp`.
pub const AIRPLAY_FLAG_AIRPLAY: u32 = 2;
/// Its model is an Apple TV.
pub const AIRPLAY_FLAG_APPLE_TV: u32 = 4;
/// Its records say it needs a password.
pub const AIRPLAY_FLAG_PASSWORD: u32 = 8;
/// Its flags hint that it needs pairing (only a hint, P46).
pub const AIRPLAY_FLAG_PAIRING: u32 = 16;
/// An Apple TV that needs the legacy PIN pairing.
pub const AIRPLAY_FLAG_LEGACY_PAIRING: u32 = 32;
/// Its flags hint that another sender may be playing (only a hint, P137).
pub const AIRPLAY_FLAG_BUSY: u32 = 64;
/// It lists AirPlay 2 features.
pub const AIRPLAY_FLAG_AIRPLAY2: u32 = 128;
/// The AirPlay 2 switch is on and the sender reaches it over AirPlay 2.
pub const AIRPLAY_FLAG_OVER_AIRPLAY2: u32 = 256;
/// Credentials are kept for it (a PIN pairing's, either path), and no
/// answer turned them down this run (P154).
pub const AIRPLAY_FLAG_PAIRED: u32 = 512;
/// A stereo pair or home theater group (P176): its ID is `pair:<tsid>` or
/// `theater:<group>`, and the host adds it like a speaker. Listed only with
/// the AirPlay 2 switch on.
pub const AIRPLAY_FLAG_TARGET: u32 = 1024;
/// A target with a member out of view, playing nothing, or reporting its
/// partner unreachable (P181). An added target's state and errors come
/// under its own ID, derived from its members'.
pub const AIRPLAY_FLAG_INCOMPLETE: u32 = 2048;
/// The sender reaches it over AirPlay 2 and it asks for a code every time
/// it connects (P61): auto-connect leaves it off.
pub const AIRPLAY_FLAG_CODE_EVERY_TIME: u32 = 4096;
/// Credentials are stored for it, also ones an answer turned down (P154),
/// which [`asc_airplay_forget_pairing`] drops.
pub const AIRPLAY_FLAG_CREDENTIALS_KEPT: u32 = 8192;
/// An answer turned its stored credentials down this run (P154), which the
/// host hands the next handle ([`asc_airplay_credentials_turned_down`]).
pub const AIRPLAY_FLAG_CREDENTIALS_TURNED_DOWN: u32 = 16384;

/// What kind of device a network speaker is ([`AscAirPlayReceiver::product`],
/// [`AscCastDevice::product`](crate::ffi::AscCastDevice::product); P238,
/// C138): none the records tell.
pub const PRODUCT_UNKNOWN: i32 = 0;
pub const PRODUCT_TV: i32 = 1;
/// A set-top box or streaming stick.
pub const PRODUCT_SETTOP: i32 = 2;
/// A smart or wireless speaker.
pub const PRODUCT_SPEAKER: i32 = 3;
/// A soundbar or an AV receiver.
pub const PRODUCT_SOUNDBAR: i32 = 4;
pub const PRODUCT_COMPUTER: i32 = 5;

fn product_code(kind: ProductKind) -> i32 {
    match kind {
        ProductKind::Tv => PRODUCT_TV,
        ProductKind::SetTop => PRODUCT_SETTOP,
        ProductKind::Speaker => PRODUCT_SPEAKER,
        ProductKind::Soundbar => PRODUCT_SOUNDBAR,
        ProductKind::Computer => PRODUCT_COMPUTER,
        ProductKind::Unknown => PRODUCT_UNKNOWN,
    }
}

/// What a sender event reports ([`AscAirPlayEvent::kind`]): a speaker's
/// state changed ([`AscAirPlayEvent::state`]).
pub const AIRPLAY_EVENT_STATE: i32 = 1;
/// An error ended a speaker's session ([`AscAirPlayEvent::error`]).
pub const AIRPLAY_EVENT_ERROR: i32 = 2;
/// A speaker's latencies, when it starts playing and whenever its first
/// sound time moves: L + d_s, and the latency R_s the receiver reported
/// with its sources (P110, P113, P115, P199, P202).
pub const AIRPLAY_EVENT_LATENCY: i32 = 3;
/// The base latency L or the timeline changed; local outputs line up with
/// the new L (P98, P114, P143).
pub const AIRPLAY_EVENT_TIMELINE: i32 = 4;
/// The sender stopped working: a bug ended one of its calls, its driver
/// thread or its discovery. It lists, plays and reports nothing more; the
/// host destroys it and may create a new one. Reported once, with no ID;
/// the detail says where the panic happened, or is "" (S205).
pub const AIRPLAY_EVENT_FAILED: i32 = 5;
/// The receiver of a PIN pairing shows a PIN (P48, P51): the host asks the
/// user for it and hands it to [`asc_airplay_submit_pin`]. The pairing
/// waits for it without a timeout.
pub const AIRPLAY_EVENT_PIN_NEEDED: i32 = 6;
/// A pairing ended because the receiver asks for a password
/// ([`AscAirPlayEvent::error`] [`AIRPLAY_ERROR_PASSWORD_REQUIRED`]) or turned
/// down the one given, which is then forgotten
/// ([`AIRPLAY_ERROR_WRONG_PASSWORD`]): the host asks the user, hands the
/// password over ([`asc_airplay_set_password`]) and starts the pairing again.
pub const AIRPLAY_EVENT_PASSWORD_NEEDED: i32 = 7;
/// A pairing ended without credentials ([`AscAirPlayEvent::error`]):
/// [`AIRPLAY_ERROR_WRONG_PIN`] when the receiver turned the PIN down (a new
/// pairing shows a PIN again, P52), [`AIRPLAY_ERROR_NOT_RESPONDING`] when it
/// didn't answer in time, [`AIRPLAY_ERROR_PAIRING_REQUIRED`] when it turned
/// the pairing down or cancelled it, or another reason. The detail says
/// more, for a debug log.
pub const AIRPLAY_EVENT_PAIRING_FAILED: i32 = 8;
/// A pairing succeeded and the receiver is listed as available again; its
/// credentials are in the store (P54). [`AscAirPlayEvent::detail`] is ""
/// when they were written to the file, or why they last only until the
/// handle is destroyed. With [`AIRPLAY_PAIRED_FOR_SESSION`] as its error it
/// paired for this session only and nothing was stored.
pub const AIRPLAY_EVENT_PAIRED: i32 = 9;
/// A person changed the speaker's volume on the speaker itself
/// ([`asc_airplay_read_volumes`], P122, P180): [`AscAirPlayEvent::volume`]
/// is the slider position that plays at that level through its zone. The
/// sender already took it as the speaker's position and level, so
/// a reconnect or a target member that starts late plays at it too.
pub const AIRPLAY_EVENT_VOLUME: i32 = 10;
/// Something about a speaker's session the host may show; the session goes
/// on. [`AscAirPlayEvent::warning`] says what, the detail says more, for a
/// debug log.
pub const AIRPLAY_EVENT_WARNING: i32 = 11;
/// A line for the debug log about a speaker's session
/// ([`AscAirPlayEvent::detail`]); sent only while `AUDIOSYNC_DEBUG` is `1`.
pub const AIRPLAY_EVENT_TRACE: i32 = 12;
/// A speaker's remote asked for a transport control
/// ([`AscAirPlayEvent::remote`]): the host sends it through its now-playing
/// control to the app that control follows (S274).
pub const AIRPLAY_EVENT_REMOTE: i32 = 13;
/// The host set an Lf while a speaker sounds: the sender holds it
/// ([`AscAirPlayEvent::latency_ms`] is the held L) until the stream has no
/// speaker or the timeline restarts, when a timeline event reports it
/// (P201).
pub const AIRPLAY_EVENT_LATENCY_HELD: i32 = 14;
/// A pin pairing whose verify failed got credentials, which are in the
/// store (P153); the failure that follows ends the pairing.
/// [`AscAirPlayEvent::detail`] is "" when they were written to the file, or
/// why they last only until the handle is destroyed.
pub const AIRPLAY_EVENT_STORED: i32 = 15;
/// The host lets the speaker go while it stays switched on: another sender
/// took it, or nothing played for the idle time (S482, S483). It removes
/// the speaker and adds it again only on [`AIRPLAY_EVENT_TAKE_BACK`] or the
/// user's switch. A removal never switches a speaker off for the policy: the
/// host passes over events for one the user switched off.
pub const AIRPLAY_EVENT_LET_GO: i32 = 16;
/// The host starts the speaker again from a removal and an add, as a switch
/// off and on does (S482, S483).
pub const AIRPLAY_EVENT_TAKE_BACK: i32 = 17;
/// [`AIRPLAY_EVENT_LET_GO`] for a speaker the policy holds as yielded to
/// another sender: its row says another device uses it (S482).
pub const AIRPLAY_EVENT_YIELDED: i32 = 18;

/// A paired event's [`AscAirPlayEvent::error`]: paired for this session
/// only, with nothing stored or written; the receiver asks for a code every
/// time.
pub const AIRPLAY_PAIRED_FOR_SESSION: i32 = 1;

/// A remote event's control ([`AscAirPlayEvent::remote`]): play-pause.
pub const AIRPLAY_REMOTE_PLAY_PAUSE: i32 = 1;
/// Next track.
pub const AIRPLAY_REMOTE_NEXT: i32 = 2;
/// Previous track.
pub const AIRPLAY_REMOTE_PREVIOUS: i32 = 3;

/// What the app the host's now-playing control follows does, for
/// [`asc_airplay_set_playback`]: no reading says.
pub const AIRPLAY_PLAYBACK_UNKNOWN: i32 = 0;
/// It plays.
pub const AIRPLAY_PLAYBACK_PLAYING: i32 = 1;
/// It is paused.
pub const AIRPLAY_PLAYBACK_PAUSED: i32 = 2;

/// [`AscAirPlayEvent::receiver_latency_sources`] bits: `Audio-Latency` of a
/// RECORD answer (P196).
pub const AIRPLAY_LATENCY_SOURCE_AUDIO_LATENCY: u32 = 1;
/// `audioLatencies` of `/info` (P197).
pub const AIRPLAY_LATENCY_SOURCE_AUDIO_LATENCIES: u32 = 2;
/// `arrivalToRenderLatencyMs` of the stream SETUP answer (P198).
pub const AIRPLAY_LATENCY_SOURCE_ARRIVAL_TO_RENDER: u32 = 4;

/// Whether the host keeps its debug log, which turns on the sender's trace
/// lines ([`SpeakerOptions::trace`]).
fn debug_trace_on() -> bool {
    std::env::var("AUDIOSYNC_DEBUG").as_deref() == Ok("1")
}

/// What a warning reports ([`AscAirPlayEvent::warning`]): the receiver says
/// nothing is plugged into its audio jack (P24).
pub const AIRPLAY_WARNING_JACK_DISCONNECTED: i32 = 1;
/// `POST /auth-setup` failed (P60).
pub const AIRPLAY_WARNING_AUTH_SETUP_FAILED: i32 = 2;
/// A volume, metadata, flush or keep-alive request failed (P127, P131,
/// P138).
pub const AIRPLAY_WARNING_REQUEST_FAILED: i32 = 3;
/// PTP port 319 or 320 can't be bound, so receivers that need PTP timing
/// can't play; reported once per sender (P158).
pub const AIRPLAY_WARNING_PTP_PORTS_TAKEN: i32 = 5;
/// The speaker has no address in the PTP service's family and plays on
/// NTP (P158, P179).
pub const AIRPLAY_WARNING_PTP_OUTSIDE_FAMILY: i32 = 6;
/// Three volume reads in a row failed on an AirPlay 2 session: it isn't
/// asked again (P184, S271).
pub const AIRPLAY_WARNING_VOLUME_READS_STOPPED: i32 = 7;
/// A receiver refused an artwork image or left it unanswered: the session
/// falls back to the small image or sends no more artwork, and plays on;
/// once per session (P185).
pub const AIRPLAY_WARNING_ARTWORK_REFUSED: i32 = 8;
/// The receiver's remote control can't reach AudioSync from this speaker:
/// no command server port could be bound on the session's local address
/// (P190).
pub const AIRPLAY_WARNING_REMOTE_CONTROL_UNAVAILABLE: i32 = 9;
/// The `_dacp._tcp` record couldn't be registered, so receivers may not
/// find the remote control (P188).
pub const AIRPLAY_WARNING_REMOTE_CONTROL_NOT_ADVERTISED: i32 = 10;
/// The receiver's reported latency needs a larger Lf than the sounding
/// stream it joined can take: it plays in step at the stream's Lf; the
/// detail names R_s and Lf (P201).
pub const AIRPLAY_WARNING_LATENCY_SHORTFALL: i32 = 11;
/// A session bound the PTP ports after [`AIRPLAY_WARNING_PTP_PORTS_TAKEN`]:
/// they are free again, and a later clash is reported anew (P158).
pub const AIRPLAY_WARNING_PTP_FREE: i32 = 12;
/// A SETPEERS update was refused or unanswered; the speaker plays on with
/// the list it had, and the detail names the status (P210).
pub const AIRPLAY_WARNING_PEERS_UPDATE_REFUSED: i32 = 13;
/// The receiver announced a clock that ranks ahead of AudioSync's, so it
/// may not follow AudioSync's timing (P206).
pub const AIRPLAY_WARNING_GRANDMASTER_OUTRANKED: i32 = 14;

/// A speaker's state ([`AscAirPlayEvent::state`]): a session is starting.
pub const AIRPLAY_STATE_CONNECTING: i32 = 1;
/// RECORD succeeded: it plays the shared timeline.
pub const AIRPLAY_STATE_PLAYING: i32 = 2;
/// Its last session failed; the next starts in
/// [`AscAirPlayEvent::retry_ms`] (P142).
pub const AIRPLAY_STATE_RETRYING: i32 = 3;
/// Its last session failed with an error that needs the user; no retry
/// until the host adds it again (P142).
pub const AIRPLAY_STATE_FAILED: i32 = 4;
/// It was removed, or the sender shut down, and its session is closed.
pub const AIRPLAY_STATE_STOPPED: i32 = 5;
/// It stopped announcing itself: nothing is tried until discovery lists it
/// able to play, then a session starts at once. Not a failure (P215).
pub const AIRPLAY_STATE_UNANNOUNCED: i32 = 6;

/// What to tell the user about an error that ended a session
/// ([`AscAirPlayEvent::error`], P133): the speaker didn't answer.
pub const AIRPLAY_ERROR_NOT_RESPONDING: i32 = 1;
/// The connection died or the speaker went silent while playing.
pub const AIRPLAY_ERROR_CONNECTION_LOST: i32 = 2;
/// Another sender seems to be playing to it.
pub const AIRPLAY_ERROR_BUSY: i32 = 3;
/// The speaker turned the session down.
pub const AIRPLAY_ERROR_REFUSED: i32 = 4;
/// The speaker answered in a way the sender doesn't understand.
pub const AIRPLAY_ERROR_INCOMPATIBLE: i32 = 5;
/// The speaker needs a password and none was given.
pub const AIRPLAY_ERROR_PASSWORD_REQUIRED: i32 = 6;
/// The speaker rejected the password.
pub const AIRPLAY_ERROR_WRONG_PASSWORD: i32 = 7;
/// The speaker needs pairing, or rejected or cancelled it.
pub const AIRPLAY_ERROR_PAIRING_REQUIRED: i32 = 8;
/// The sender can't drive it; [`AscAirPlayEvent::unsupported`] says why.
pub const AIRPLAY_ERROR_UNSUPPORTED: i32 = 9;
/// A pairing's receiver turned the PIN down (P52).
pub const AIRPLAY_ERROR_WRONG_PIN: i32 = 10;
/// A paired speaker didn't prove it is the one that was paired, so the
/// sender didn't connect; its stored credentials stay (P56).
pub const AIRPLAY_ERROR_RECEIVER_UNVERIFIED: i32 = 11;
/// A pairing's receiver won't show a code to this sender (P58).
pub const AIRPLAY_ERROR_CODE_REFUSED: i32 = 12;

/// What [`asc_airplay_open_pairings`] returns when it can't open a store:
/// a null or dead handle, or a path that isn't UTF-8.
pub const AIRPLAY_PAIRINGS_FAILED: i32 = -1;
/// The pairings file isn't in the expected format: it is ignored and
/// replaced by the next pairing.
pub const AIRPLAY_PAIRINGS_IGNORED: i32 = -2;

/// The largest hold-back [`asc_airplay_set_hold_back`] applies, in ms: the
/// sender's limit on a speaker's delay (P99).
pub const AIRPLAY_MAX_DELAY_MS: i32 = MAX_DELAY.as_millis() as i32;
/// A newer AudioSync wrote the pairings file: it is ignored and left as it
/// is, and pairings made now last until the handle is destroyed.
pub const AIRPLAY_PAIRINGS_NEWER: i32 = -3;
/// The pairings file can't be read: it is ignored and left as it is, and
/// pairings made now last until the handle is destroyed.
pub const AIRPLAY_PAIRINGS_UNREADABLE: i32 = -4;

/// What [`asc_airplay_pairings_access`] and
/// [`asc_airplay_airplay2_identity_access`] return for a null or dead
/// handle, an identity file left unread because AirPlay 2 is off, or a
/// file that wasn't read: another account owns it, it isn't a regular
/// file, or opening it failed.
pub const AIRPLAY_FILE_UNREAD: i32 = -1;
/// Only its owner could read or write the file, or there was none.
pub const AIRPLAY_FILE_PRIVATE: i32 = 0;
/// Other accounts could read or write the file; it is owner-only now.
pub const AIRPLAY_FILE_TIGHTENED: i32 = 1;
/// Other accounts can read or write the file, and its mode couldn't be
/// changed.
pub const AIRPLAY_FILE_STILL_OPEN: i32 = 2;

/// What [`asc_airplay_forget_pairing`] returns when the receiver wasn't
/// paired, or for a null or dead handle or a null `id`.
pub const AIRPLAY_FORGET_NOT_PAIRED: i32 = 0;
/// Its credentials are forgotten and their files written.
pub const AIRPLAY_FORGET_FORGOTTEN: i32 = 1;
/// Its credentials are forgotten for this handle, but a file that holds
/// them couldn't be written, so the next launch may find them again.
pub const AIRPLAY_FORGET_UNWRITTEN: i32 = 2;

/// Output frames the input resamples into per step; bounds its buffer.
const INPUT_CHUNK_FRAMES: usize = 4096;

/// One change discovery saw. The strings are NUL-terminated UTF-8 owned by
/// the sender handle, valid until the next `asc_airplay_next_receiver` call
/// on it or its destroy; a gone receiver has only its ID, its name and
/// model are empty and its availability is `AIRPLAY_AVAILABLE`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct AscAirPlayReceiver {
    pub event: i32,
    pub id: *const c_char,
    pub name: *const c_char,
    pub model: *const c_char,
    pub availability: i32,
    pub unsupported: i32,
    pub flags: u32,
    /// The ID of the target a receiver is a member of; "" for none, for a
    /// target, and with the AirPlay 2 switch off (P176).
    pub target: *const c_char,
    /// A home theater group's Apple TV, by its receiver ID; "" for anything
    /// else. The host keeps one off while the other is on (P229).
    pub control: *const c_char,
    /// The names of a target's members out of view or playing nothing, one
    /// per line; "" for none and for anything else (P181).
    pub missing: *const c_char,
    /// `PRODUCT_*`: its kind, a target's by its members (P238, P241);
    /// `PRODUCT_UNKNOWN` for a gone receiver.
    pub product: i32,
    /// `DENON_*`: whether it is a Denon or Marantz AV receiver, and by
    /// what (P261); `DENON_NONE` for a target and a gone receiver.
    pub denon: i32,
}

/// One thing that happened to a speaker, or to the stream. The strings are
/// NUL-terminated UTF-8 owned by the sender handle, valid until the next
/// `asc_airplay_next_event` call on it or its destroy. Fields a kind
/// doesn't use are 0, except `retry_ms` and `receiver_latency_frames`,
/// which are then -1, and the strings, which are then "".
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct AscAirPlayEvent {
    /// `AIRPLAY_EVENT_*`.
    pub kind: i32,
    /// The speaker's receiver ID; "" for a timeline event.
    pub id: *const c_char,
    /// A state event's `AIRPLAY_STATE_*`.
    pub state: i32,
    /// An error event's `AIRPLAY_ERROR_*`.
    pub error: i32,
    /// With `AIRPLAY_ERROR_UNSUPPORTED`, its `AIRPLAY_REASON_*`.
    pub unsupported: i32,
    /// Milliseconds until the next session of a retrying speaker, or of the
    /// speaker an error event names; -1 when the user must act (P142), and
    /// for an error whose retry can't play without the user (S222).
    pub retry_ms: i64,
    /// A latency event's L + d_s, or a timeline event's L, in ms (P113).
    pub latency_ms: f64,
    /// A latency event's `Audio-Latency` in frames; -1 when it sent none.
    pub receiver_latency_frames: i64,
    /// A timeline event after a restart (P143).
    pub restarted: bool,
    /// An error event's error, a warning event's warning, or a failure
    /// event's panic location (S205), for a debug log (no secrets).
    pub detail: *const c_char,
    /// A volume event's slider position, 0 to 100.
    pub volume: f64,
    /// A warning event's `AIRPLAY_WARNING_*`.
    pub warning: i32,
    /// A remote event's `AIRPLAY_REMOTE_*`.
    pub remote: i32,
    /// A latency event's R_s in microseconds, 0 when no source gave a
    /// value (P199, P202).
    pub receiver_latency_us: i64,
    /// A latency event's `AIRPLAY_LATENCY_SOURCE_*` bits, 0 when none.
    pub receiver_latency_sources: u32,
    /// A volume event's device level D, 0 to 100, which the row shows
    /// rounded down (S290).
    pub device_level: f64,
    /// A state or error event's `STANDBY_OUTCOME_*` for the standby rule
    /// (P262); `STANDBY_OUTCOME_NONE` for any other kind.
    pub standby: i32,
}

/// A speaker the host added.
struct Added {
    key: DeviceKey,
    /// Its slider position, 0 to 100.
    position: f64,
    /// Its volume reads (S291, P184).
    reads: Reads,
    /// When the host last set the volume, its own or the zone's.
    volume_set_at: Option<Instant>,
    /// The user drags its own slider, so read-backs are ignored (S271).
    dragging: bool,
    /// Another speaker is measured: it stays muted, and a level set on it
    /// meanwhile is kept, not sent (S276).
    silenced: bool,
    /// The echo of the level last sent and the baseline of its reads (S291).
    read_back: ReadBack,
    /// The device level last sent, which the host's row shows (S290).
    level: f64,
    /// A single speaker's session plays: only then is it read (S291).
    playing: bool,
    /// Set when the host added a stereo pair or home theater group.
    target: Option<TargetId>,
    /// A target's member IDs.
    members: Vec<String>,
    /// Each session's counters by receiver ID: the speaker's own, or each
    /// member's of a target (P144).
    counters: Vec<(String, Arc<SpeakerCounters>)>,
    /// Its own delay on top of the hold-back
    /// ([`asc_airplay_set_speaker_offset`]).
    offset: Duration,
    /// No device level came from the host since the add (S277).
    just_added: bool,
}

impl Added {
    /// Added now, at `position`.
    fn new(
        key: DeviceKey,
        position: f64,
        target: Option<TargetId>,
        members: Vec<String>,
        counters: Vec<(String, Arc<SpeakerCounters>)>,
    ) -> Self {
        Added {
            key,
            position,
            target,
            members,
            counters,
            reads: Reads::default(),
            volume_set_at: Some(Instant::now()),
            dragging: false,
            silenced: false,
            read_back: ReadBack::default(),
            level: 0.0,
            playing: false,
            offset: Duration::ZERO,
            just_added: true,
        }
    }

    /// The sender got `volume`: the first reading near it is its echo
    /// (S291), and its device level is the row's (S290).
    fn sent(&mut self, volume: Volume) {
        self.read_back.sent(volume.wire_db());
        self.level = device_level_for_db(volume.wire_db()).unwrap_or(0.0);
    }

    /// Sends `volume`, muted while silenced.
    fn set_volume(&mut self, sender: &Sender, volume: Volume) {
        let volume = if self.silenced { Volume::Muted } else { volume };
        self.sent(volume);
        match &self.target {
            Some(id) => sender.set_target_volume(id, volume),
            None => sender.set_volume(&self.key, volume),
        }
    }

    /// Keeps `volume`, read from the speaker, without sending it back; the
    /// reading is already the baseline (S291). A target's members still get
    /// it as a set, so they stay at one level (P180).
    fn keep_volume(&mut self, sender: &Sender, volume: Volume) {
        if self.target.is_some() {
            return self.set_volume(sender, volume);
        }
        let volume = if self.silenced { Volume::Muted } else { volume };
        self.level = device_level_for_db(volume.wire_db()).unwrap_or(0.0);
        sender.keep_volume(&self.key, volume);
    }

    fn set_delay(&self, sender: &Sender, delay: Duration) {
        match &self.target {
            Some(id) => sender.set_target_delay(id, delay),
            None => sender.set_delay(&self.key, delay),
        }
    }

    fn remove(&self, sender: &Sender) {
        match &self.target {
            Some(id) => sender.remove_target(id),
            None => sender.remove_speaker(&self.key),
        }
    }

    fn read_volume(&self, sender: &Sender) {
        match &self.target {
            Some(id) => sender.read_target_volume(id),
            None => sender.read_volume(&self.key),
        }
    }

    /// The slider is held, so a reading must not move the row (S271).
    fn held(&self) -> bool {
        slider_held(MAC.held_slider, self.dragging)
    }

    /// The host set the volume: an answer to a read asked before is old.
    fn volume_set(&mut self) {
        self.reads.set();
        self.volume_set_at = Some(Instant::now());
    }
}

/// A sender event the host hasn't taken yet.
enum Pending {
    Speaker(String, SpeakerEvent),
    /// The own volume and the device level a level set on the speaker
    /// itself led to (S290).
    Volume(String, f64, f64),
    Warning(String, Warning),
    /// A transport control a speaker's remote asked for, by the row's ID.
    Remote(String, Control),
    Timeline {
        latency: Duration,
        restarted: bool,
    },
    /// An Lf held while a speaker sounds (P201).
    LatencyHeld(u32),
    /// The sender is dead ([`AIRPLAY_EVENT_FAILED`]).
    Failed,
    /// [`AIRPLAY_EVENT_LET_GO`] (true) or [`AIRPLAY_EVENT_TAKE_BACK`]
    /// (false) for the added ID, [`AIRPLAY_EVENT_YIELDED`] for a let-go
    /// while the policy holds it as yielded.
    Demand(String, bool),
    /// A pairing event for the host: its kind (`AIRPLAY_EVENT_PIN_NEEDED`
    /// to `AIRPLAY_EVENT_PAIRED`, or `AIRPLAY_EVENT_STORED`), the receiver ID, the error and
    /// unsupported codes and the detail. Never a secret.
    Pairing {
        kind: i32,
        id: String,
        error: i32,
        unsupported: i32,
        detail: String,
    },
}

/// An AirPlay sender behind an opaque C pointer.
pub struct AscAirPlay {
    sender: Sender,
    /// The stream's audio input, until [`asc_airplay_take_input`] hands it
    /// to the host.
    input: Option<InputWriter>,
    /// Receiver changes not taken yet.
    receivers: VecDeque<ReceiverEvent>,
    /// How many receiver changes were queued, and how many the host took:
    /// an event waits until the host took every change queued before it
    /// ([`asc_airplay_next_event`]).
    receivers_queued: u64,
    receivers_taken: u64,
    /// The strings of the last receiver handed out: ID, name, model,
    /// target, control and missing.
    receiver_strings: [CString; 6],
    /// Speaker and timeline events not taken yet, each with the number of
    /// receiver changes queued before it.
    events: VecDeque<(u64, Pending)>,
    /// The strings of the last event handed out: ID, detail.
    event_strings: [CString; 2],
    /// The receivers discovery lists now, by ID, so the host adds speakers
    /// and starts pairings by ID.
    listed: HashMap<String, ReceiverInfo>,
    /// The stereo pairs and home theater groups listed now, by ID; only
    /// with the AirPlay 2 switch on.
    targets: HashMap<String, Target>,
    /// The targets the host was told about.
    targets_reported: HashSet<String>,
    /// The speakers the host added, by ID.
    added: HashMap<String, Added>,
    /// The last state of each member of an added target, by member ID.
    member_states: HashMap<String, SpeakerState>,
    /// The state last reported for each added target, by target ID.
    target_states: HashMap<String, SpeakerState>,
    /// The members of each added target that play nothing now (P181).
    target_missing: HashMap<String, Vec<String>>,
    /// How the AirPlay 1 attempt ended of each speaker the sender then
    /// moved to AirPlay 2 (P2), by ID, until the sender forgets it (P218):
    /// its listing follows the path.
    airplay1_outcome: HashMap<String, ErrorKind>,
    /// The path each running session takes, as the sender reported it: the
    /// listing names that path until the session ends (P214, S313).
    session_paths: HashMap<String, ProtocolPath>,
    /// The keys of receivers the sender got AirPlay 2 credentials for this
    /// run, by ID: it keeps them after the receiver is gone, so forgetting
    /// must still reach it.
    homekit_keys: HashMap<String, DeviceKey>,
    /// Receivers that ask for a code every time (flags bit 3) and passed a
    /// PIN pairing that stored nothing: listed as able to play until their
    /// session ends or they leave the sender (P182).
    paired_for_session: HashSet<String>,
    /// Receivers whose stored credentials an answer turned down this run:
    /// listed as needing a PIN, with the credentials kept until a new
    /// pairing replaces them (P154).
    credentials_turned_down: HashSet<String>,
    /// The paired receivers' credentials; in memory until the host opens
    /// its file ([`asc_airplay_open_pairings`]).
    store: PairingStore,
    /// What [`asc_airplay_open_pairings`] returned for the file `store`
    /// was read from.
    pairings_opened: i32,
    /// Which open of its file `store` came from, as [`take_kept`] counts.
    pairings_open: u64,
    /// The hidden AirPlay 2 switch (P2), as the sender was started with.
    airplay2: bool,
    /// The sender's AirPlay 2 preference (P214, S312).
    airplay2_preferred: bool,
    /// The AirPlay 2 device ID and HomeKit credentials; in memory until the
    /// host opens their file ([`asc_airplay_open_airplay2_identity`]).
    identity: IdentityStore,
    /// What [`asc_airplay_open_airplay2_identity`] returned for the file
    /// `identity` was read from.
    identity_opened: i32,
    /// Which open of its file `identity` came from, as [`take_kept`] counts.
    identity_open: u64,
    /// The AirPlay 2 timing entries (P217), in their own file next to the
    /// identity's, so that file stays at the format older builds read.
    timing: TimingStore,
    /// The identity file the host named while the AirPlay 2 switch was
    /// off: left closed, and opened only for Forget Pairing.
    closed_identity: Option<PathBuf>,
    /// The passwords the host handed over, by receiver ID, for this
    /// handle's life only; wiped from memory when dropped.
    passwords: HashMap<String, Secret>,
    /// The receivers with a pairing running, by ID, with the key the
    /// sender knows each by: a receiver that leaves discovery while the
    /// user reads its PIN (the wait has no timeout, P51) still takes the
    /// PIN and is still cancelled.
    pairing: HashMap<String, DeviceKey>,
    /// The receivers whose cancelled pairing hasn't reported its end yet,
    /// by ID, each with the receiver of the pairing the host started since,
    /// if any, which starts once that end comes (or, when the cancelled
    /// pairing paired after all, ends there as paired). The sender's pairing
    /// events name the receiver only, so until then every one for it is the
    /// cancelled pairing's: it never reaches the host or ends the pairing
    /// the host has now, and the two pairings never run at once.
    ending: HashMap<String, Option<Device>>,
    /// The receivers in `ending` whose pairing the host forgot since: what
    /// their cancelled pairing still reports pairs nothing.
    forgotten_while_ending: HashSet<String>,
    /// The receivers whose pairing the host forgot since they were last
    /// added: credentials the session under way then still reports are
    /// dropped.
    forgotten_since_add: HashSet<String>,
    /// The zone position, 0 to 100, of each speaker ID in a zone
    /// ([`asc_airplay_set_zone_volume`]); one not here is in no zone.
    zones: HashMap<String, f64>,
    /// The master position ([`asc_airplay_set_master`]).
    master: f64,
    /// Every speaker's delay d_s ([`asc_airplay_set_hold_back`]).
    hold_back: Duration,
    /// What is playing as the sender was last given it, so new progress
    /// goes out with the track and artwork it belongs to.
    now_playing: NowPlaying,
    /// When the sender was given `now_playing`.
    now_playing_at: Instant,
    /// Whether a call on this handle or its input panicked, or discovery
    /// died, and where the panic happened; shared with the input.
    death: Arc<Death>,
    /// How many panics the process had noted when this handle was created
    /// ([`PANICS`]).
    panics_before: u64,
    /// [`AIRPLAY_EVENT_FAILED`] was handed out.
    failure_reported: bool,
    /// Opens the browser [`asc_airplay_start_discovery`] starts discovery
    /// with.
    open_browser: OpenBrowser,
    /// The remote control's `_dacp._tcp` record has its advertiser (P188).
    advertising: bool,
    /// What speakers' remotes asked for so far (S273 to S279).
    remote: Remote,
    /// The app the host's now-playing control follows, and what it does
    /// ([`asc_airplay_set_playback`]); `None` with no app to control.
    playback: Option<(String, Playback)>,
    /// The clock the remote decisions count on.
    created_at: Instant,
    /// Lasting sound, yielded and released speakers by added ID (S481 to
    /// S483), on seconds since `created_at`.
    on_demand: OnDemand<String>,
    /// Speakers the policy asked the host to take back, until the host adds
    /// them: only such an add keeps a receiver's close in memory (P249).
    taking_back: HashSet<String>,
    /// The key of each receiver that closed, by its ID, for a retry of that
    /// member alone (P181).
    closed_keys: HashMap<String, DeviceKey>,
    /// The receivers whose session plays, for a pair's partner (S482).
    playing: HashSet<String>,
    /// The start of the window the policy takes next, and the largest
    /// peak handed over since.
    demand_fed: Option<Instant>,
    demand_peak: f32,
}

/// Opens the browser discovery runs on; `None` when it can't start.
pub(crate) type OpenBrowser = fn() -> Option<Box<dyn Browser + Send>>;

/// Discovery's browser for the app: live multicast DNS (P7).
///
/// The core's tests never browse the real network: its multicast sockets on
/// every interface make the system firewall ask the user to allow the test
/// program. In them a handle [`asc_airplay_create`] makes fails to start
/// discovery, as on a host without multicast; a test that needs discovery
/// running picks its browser with [`create_with`].
fn live_browser() -> Option<Box<dyn Browser + Send>> {
    #[cfg(not(test))]
    let browser = MdnsBrowser::new().ok();
    #[cfg(test)]
    let browser = None::<MdnsBrowser>;
    Some(Box::new(browser?))
}

/// The remote control's advertiser for the app, set up with discovery. Its
/// multicast DNS daemon starts with the first session, and never in the
/// core's tests, for the same firewall reason as [`live_browser`].
fn live_advertiser() -> Option<Box<dyn DacpAdvertiser + Send>> {
    #[cfg(not(test))]
    let advertiser = Some(MdnsAdvertiser::new());
    #[cfg(test)]
    let advertiser = None::<MdnsAdvertiser>;
    Some(Box::new(advertiser?))
}

/// The ID a receiver goes by, the one the Windows app uses too: its device
/// ID (12 uppercase hex digits), or, for a service without one, its kind
/// and instance name (`raop:<instance>`, `airplay:<instance>`).
fn receiver_id(key: &DeviceKey) -> String {
    match key {
        DeviceKey::Id(id) => id.to_string(),
        DeviceKey::Instance(ServiceKind::Raop, instance) => format!("raop:{instance}"),
        DeviceKey::Instance(ServiceKind::AirPlay, instance) => format!("airplay:{instance}"),
    }
}

/// Whether the debug hook's value (spec P74, G10) lets the receiver `id`
/// use PCM; the app logs the speakers it names.
fn pcm_debug_allows(id: &str, value: Option<&str>) -> bool {
    audiosync_airplay::sender::pcm_debug_devices(value).contains(id)
}

/// The options for the stereo pair or home theater group added under `id`
/// at `position`, held back by `delay`; `pcm_list` is the debug hook's
/// value, and the sender gives every member the target's PCM choice.
fn target_options(
    airplay: &AscAirPlay,
    id: &str,
    position: f64,
    delay: Duration,
    pcm_list: Option<&str>,
) -> SpeakerOptions {
    let zone = zone_in(&airplay.zones, id);
    let mut options = SpeakerOptions::new(speaker_volume(position, zone));
    options.delay = delay;
    options.pcm = pcm_debug_allows(id, pcm_list);
    options.trace = debug_trace_on();
    options.take_back = airplay.taking_back.contains(id);
    options
}

/// Fills in a target member's own password and credentials.
fn member_credentials(airplay: &AscAirPlay) -> impl FnMut(&DeviceKey, &mut SpeakerOptions) + '_ {
    |key, own| {
        let member = receiver_id(key);
        own.password = airplay.passwords.get(&member).cloned();
        own.credentials = airplay.store.get(&member).cloned();
        own.homekit_credentials = airplay.identity.get(&member).cloned();
        own.timing = airplay.timing.get(&member).cloned();
    }
}

/// The reason code of an unsupported receiver.
fn reason_code(reason: UnsupportedReason) -> i32 {
    match reason {
        UnsupportedReason::Encryption => AIRPLAY_REASON_ENCRYPTION,
        UnsupportedReason::Codec => AIRPLAY_REASON_CODEC,
        UnsupportedReason::Transport => AIRPLAY_REASON_TRANSPORT,
        UnsupportedReason::Methods => AIRPLAY_REASON_METHODS,
        UnsupportedReason::Format => AIRPLAY_REASON_FORMAT,
        UnsupportedReason::AirPlay2Only => AIRPLAY_REASON_AIRPLAY2_ONLY,
        UnsupportedReason::Timing => AIRPLAY_REASON_TIMING,
        UnsupportedReason::TooManyAirPlay2Sessions => AIRPLAY_REASON_TOO_MANY_AIRPLAY2,
        UnsupportedReason::PlaysThroughSpeakers => AIRPLAY_REASON_PLAYS_THROUGH_SPEAKERS,
        UnsupportedReason::PtpOtherNetwork => AIRPLAY_REASON_PTP_OTHER_NETWORK,
    }
}

/// The error code of what to tell the user, with the unsupported reason.
fn error_code(reason: UserReason) -> (i32, i32) {
    match reason {
        UserReason::NotResponding => (AIRPLAY_ERROR_NOT_RESPONDING, AIRPLAY_REASON_NONE),
        UserReason::ConnectionLost => (AIRPLAY_ERROR_CONNECTION_LOST, AIRPLAY_REASON_NONE),
        UserReason::Busy => (AIRPLAY_ERROR_BUSY, AIRPLAY_REASON_NONE),
        UserReason::Refused => (AIRPLAY_ERROR_REFUSED, AIRPLAY_REASON_NONE),
        UserReason::Incompatible => (AIRPLAY_ERROR_INCOMPATIBLE, AIRPLAY_REASON_NONE),
        UserReason::PasswordRequired => (AIRPLAY_ERROR_PASSWORD_REQUIRED, AIRPLAY_REASON_NONE),
        UserReason::WrongPassword => (AIRPLAY_ERROR_WRONG_PASSWORD, AIRPLAY_REASON_NONE),
        UserReason::PairingRequired => (AIRPLAY_ERROR_PAIRING_REQUIRED, AIRPLAY_REASON_NONE),
        UserReason::Unsupported(reason) => (AIRPLAY_ERROR_UNSUPPORTED, reason_code(reason)),
        UserReason::ReceiverUnverified => (AIRPLAY_ERROR_RECEIVER_UNVERIFIED, AIRPLAY_REASON_NONE),
        UserReason::CodeRefused => (AIRPLAY_ERROR_CODE_REFUSED, AIRPLAY_REASON_NONE),
    }
}

/// Whether a receiver can play, and if not, why: its plan first (P139,
/// P2), then discovery's hints, the legacy pairing before a password, as
/// the Windows app decides. An Apple TV that asks for a PIN needs one
/// until it is `paired`; the legacy pairing's flags stay set once paired,
/// so they can't tell.
fn availability(info: &ReceiverInfo, paired: bool) -> (i32, i32) {
    let verdict = &info.device.verdict;
    match info.plan {
        Err(ErrorKind::Unsupported(UnsupportedReason::AirPlay2Only)) => {
            (AIRPLAY_AIRPLAY2_ONLY, AIRPLAY_REASON_AIRPLAY2_ONLY)
        }
        Err(ErrorKind::Unsupported(reason)) => (AIRPLAY_UNSUPPORTED, reason_code(reason)),
        Err(_) => (AIRPLAY_UNSUPPORTED, AIRPLAY_REASON_NONE),
        Ok(()) if verdict.legacy_pairing && !paired => (AIRPLAY_NEEDS_PIN, AIRPLAY_REASON_NONE),
        Ok(()) if verdict.needs_password => (AIRPLAY_NEEDS_PASSWORD, AIRPLAY_REASON_NONE),
        Ok(()) if verdict.needs_pairing && !verdict.legacy_pairing && !paired => {
            (AIRPLAY_NEEDS_PAIRING, AIRPLAY_REASON_NONE)
        }
        Ok(()) => (AIRPLAY_AVAILABLE, AIRPLAY_REASON_NONE),
    }
}

/// Whether a receiver the sender reaches over AirPlay 2 can play, as the
/// Windows app decides: once `paired` (P61) it can; otherwise one whose
/// flags ask for pairing needs a PIN, and one whose records ask for a
/// password needs that.
fn airplay2_availability(info: &ReceiverInfo, paired: bool) -> (i32, i32) {
    let verdict = &info.device.verdict;
    if paired {
        (AIRPLAY_AVAILABLE, AIRPLAY_REASON_NONE)
    } else if verdict.needs_pairing {
        (AIRPLAY_NEEDS_PIN, AIRPLAY_REASON_NONE)
    } else if verdict.needs_password {
        (AIRPLAY_NEEDS_PASSWORD, AIRPLAY_REASON_NONE)
    } else {
        (AIRPLAY_AVAILABLE, AIRPLAY_REASON_NONE)
    }
}

/// Discovery's view of a receiver as flag bits.
fn flags(info: &ReceiverInfo) -> u32 {
    let device = &info.device;
    let verdict = &device.verdict;
    [
        (device.raop.is_some(), AIRPLAY_FLAG_RAOP),
        (device.airplay.is_some(), AIRPLAY_FLAG_AIRPLAY),
        (device.is_apple_tv(), AIRPLAY_FLAG_APPLE_TV),
        (verdict.needs_password, AIRPLAY_FLAG_PASSWORD),
        (verdict.needs_pairing, AIRPLAY_FLAG_PAIRING),
        (verdict.legacy_pairing, AIRPLAY_FLAG_LEGACY_PAIRING),
        (verdict.busy_hint, AIRPLAY_FLAG_BUSY),
        (verdict.airplay2, AIRPLAY_FLAG_AIRPLAY2),
    ]
    .into_iter()
    .filter(|(set, _)| *set)
    .fold(0, |bits, (_, bit)| bits | bit)
}

/// The receiver's model: AirPlay `model` when present, otherwise RAOP `am`,
/// as the user sees it (P236).
fn model(info: &ReceiverInfo) -> String {
    let device = &info.device;
    device
        .airplay_txt
        .as_ref()
        .and_then(|txt| txt.model.clone())
        .or_else(|| device.raop_txt.as_ref().and_then(|txt| txt.model.clone()))
        .map(|model| shown_text(&model))
        .unwrap_or_default()
}

/// `text` as a C string; a NUL inside (which no DNS-SD name should carry)
/// becomes U+FFFD.
fn c_string(text: &str) -> CString {
    CString::new(text.replace('\0', "\u{FFFD}")).unwrap_or_default()
}

/// The zone position of speaker `id`: 100 outside a zone.
fn zone_in(zones: &HashMap<String, f64>, id: &str) -> f64 {
    zones.get(id).copied().unwrap_or(NO_ZONE_POSITION)
}

/// Stores zone position `zone` for speaker `id`; 100 is no zone.
fn keep_zone(zones: &mut HashMap<String, f64>, id: &str, zone: f64) {
    if zone == NO_ZONE_POSITION {
        zones.remove(id);
    } else {
        zones.insert(id.to_owned(), zone);
    }
}

/// Two device levels closer than this are one: only the arithmetic differs.
const SAME_LEVEL: f64 = 1e-6;

/// The volume an AirPlay speaker plays at for its own volume and its zone's
/// (P118 leaves the mapping to the host; S249, S290), never the master's
/// (S413): the device level min(100, s × k) on the default line. The
/// Windows app maps its sliders the same way.
fn speaker_volume(position: f64, zone: f64) -> Volume {
    device_volume(device_level(position, zone))
}

/// What [`AscAirPlayEvent::warning`] says for a sender warning.
fn warning_code(warning: &Warning) -> i32 {
    match warning {
        Warning::JackDisconnected => AIRPLAY_WARNING_JACK_DISCONNECTED,
        Warning::AuthSetupFailed { .. } => AIRPLAY_WARNING_AUTH_SETUP_FAILED,
        Warning::RequestFailed { .. } => AIRPLAY_WARNING_REQUEST_FAILED,
        Warning::PtpUnavailable => AIRPLAY_WARNING_PTP_PORTS_TAKEN,
        Warning::PtpOutsideFamily => AIRPLAY_WARNING_PTP_OUTSIDE_FAMILY,
        Warning::VolumeReadsStopped => AIRPLAY_WARNING_VOLUME_READS_STOPPED,
        Warning::ArtworkRefused { .. } => AIRPLAY_WARNING_ARTWORK_REFUSED,
        Warning::RemoteControlUnavailable => AIRPLAY_WARNING_REMOTE_CONTROL_UNAVAILABLE,
        Warning::RemoteControlNotAdvertised => AIRPLAY_WARNING_REMOTE_CONTROL_NOT_ADVERTISED,
        Warning::LatencyShortfall { .. } => AIRPLAY_WARNING_LATENCY_SHORTFALL,
        Warning::PeersUpdateRefused { .. } => AIRPLAY_WARNING_PEERS_UPDATE_REFUSED,
        Warning::GrandmasterOutranked => AIRPLAY_WARNING_GRANDMASTER_OUTRANKED,
    }
}

/// A warning's detail for the debug log.
fn warning_detail(warning: &Warning) -> String {
    match warning {
        Warning::LatencyShortfall {
            reported_us,
            latency_frames,
        } => format!(
            "reports {} ms, more than Lf {} frames ({} ms) leaves room for; it plays at that Lf",
            reported_us / 1000,
            latency_frames,
            u64::from(*latency_frames) * 1000 / 44_100
        ),
        Warning::PeersUpdateRefused {
            status: Some(status),
        } => {
            format!("a SETPEERS update was refused with status {status}; it plays on")
        }
        Warning::PeersUpdateRefused { status: None } => {
            "a SETPEERS update went unanswered for 10 s; it plays on".to_owned()
        }
        other => format!("{other:?}"),
    }
}

/// Milliseconds from now until `at`, 0 when it has passed.
fn millis_until(at: Instant) -> i64 {
    i64::try_from(at.saturating_duration_since(Instant::now()).as_millis()).unwrap_or(i64::MAX)
}

/// A duration in milliseconds.
fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// The host's C string as UTF-8, if it is one.
///
/// # Safety
///
/// `text` is null or points to a NUL-terminated string that stays valid and
/// unchanged during the call.
unsafe fn host_text<'a>(text: *const c_char) -> Option<&'a str> {
    if text.is_null() {
        return None;
    }
    // SAFETY: non-null, and by the caller's contract NUL-terminated and
    // unchanged during the call.
    unsafe { CStr::from_ptr(text) }.to_str().ok()
}

/// Stores whose last write failed, each with its file and what opening that
/// file returned, from handles destroyed this run: the next handle that
/// opens the same file takes the store instead of reading it (S224). A
/// handle destroyed later that wrote the file, or only read it, drops the
/// one kept for it, as that handle's view of the file is the newer one.
/// Each file counts its opens, so only the handle that opened it last keeps
/// or drops a store, whatever order the handles are destroyed in.
type Kept<T> = Mutex<Vec<(PathBuf, u64, Option<(T, i32)>)>>;
static KEPT_PAIRINGS: Kept<PairingStore> = Mutex::new(Vec::new());
static KEPT_IDENTITIES: Kept<IdentityStore> = Mutex::new(Vec::new());

fn keep<T>(kept: &Kept<T>, file: &Path, open: u64, store: Option<T>, opened: i32) {
    let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((.., slot)) = kept
        .iter_mut()
        .find(|(path, opens, _)| path == file && *opens == open)
    {
        *slot = store.map(|store| (store, opened));
    }
}

/// The store kept for `file`, if any, and which open of the file this is.
fn take_kept<T>(kept: &Kept<T>, file: &Path) -> (Option<(T, i32)>, u64) {
    let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
    let at = match kept.iter().position(|(path, ..)| path == file) {
        Some(at) => at,
        None => {
            kept.push((file.to_path_buf(), 0, None));
            kept.len() - 1
        }
    };
    let (_, opens, slot) = &mut kept[at];
    *opens += 1;
    (slot.take(), *opens)
}

/// What an open call returns: the code of a file it ignored, or how many
/// receivers the store holds credentials for.
fn opened_code(opened: i32, paired: usize) -> i32 {
    if opened < 0 {
        opened
    } else {
        i32::try_from(paired).unwrap_or(i32::MAX)
    }
}

/// What an open call returns for a file that `loaded`.
fn loaded_code(loaded: &Loaded) -> i32 {
    match loaded {
        Loaded::NoFile => 0,
        Loaded::Receivers(count) => i32::try_from(*count).unwrap_or(i32::MAX),
        Loaded::Ignored(_) => AIRPLAY_PAIRINGS_IGNORED,
        Loaded::Newer(_) => AIRPLAY_PAIRINGS_NEWER,
        Loaded::Unreadable(_) => AIRPLAY_PAIRINGS_UNREADABLE,
    }
}

impl AscAirPlay {
    /// Leaves each store whose last write failed to the next handle that
    /// opens its file, so what the file lacks lasts the run (S224).
    fn keep_unsaved_stores(&mut self) {
        if let Some(file) = self.store.file().map(Path::to_path_buf) {
            let store = self
                .store
                .unsaved()
                .then(|| std::mem::take(&mut self.store));
            keep(
                &KEPT_PAIRINGS,
                &file,
                self.pairings_open,
                store,
                self.pairings_opened,
            );
        }
        if let Some(file) = self.identity.file().map(Path::to_path_buf) {
            let identity = self
                .identity
                .unsaved()
                .then(|| std::mem::take(&mut self.identity));
            keep(
                &KEPT_IDENTITIES,
                &file,
                self.identity_open,
                identity,
                self.identity_opened,
            );
        }
    }

    /// The master's gain (S413).
    fn master_gain(&self) -> f64 {
        gain_for_position(self.master)
    }

    /// Moves every event the sender reported into the host's queues
    /// ([`AscAirPlay::take_in`]).
    fn pump(&mut self) {
        while let Some(event) = self.sender.poll_event() {
            self.take_in(event);
        }
    }

    /// Takes one sender event in, and keeps the list of receivers the host
    /// can add up to date. Speaker events the host doesn't use (methods,
    /// server, audio jack) and what a cancelled pairing reports are passed
    /// over.
    fn take_in(&mut self, event: SenderEvent) {
        match event {
            SenderEvent::Receiver(event) => {
                match &event {
                    ReceiverEvent::Appeared(info) | ReceiverEvent::Changed(info) => {
                        self.listed
                            .insert(receiver_id(&info.device.key), (**info).clone());
                    }
                    ReceiverEvent::Gone(key) => {
                        self.listed.remove(&receiver_id(key));
                    }
                    // The host lists targets once the AirPlay 2 switch is on.
                    ReceiverEvent::Target(_) if !self.airplay2 => return,
                    ReceiverEvent::Target(TargetChange::Updated(target)) => {
                        self.targets
                            .insert(target.id.to_string(), (**target).clone());
                    }
                    ReceiverEvent::Target(TargetChange::Gone(id)) => {
                        self.targets.remove(&id.to_string());
                    }
                }
                self.queue_receiver(event);
            }
            SenderEvent::Speaker { key, mut event } => {
                let id = receiver_id(&key);
                match &event {
                    SpeakerEvent::State(SpeakerState::Playing) => {
                        self.playing.insert(id.clone());
                    }
                    // The sender sends no state with a receiver's close (P249).
                    SpeakerEvent::State(_)
                    | SpeakerEvent::Takeover(TakeoverReport::ClosedByReceiver) => {
                        self.playing.remove(&id);
                    }
                    _ => {}
                }
                if let SpeakerEvent::Path(path) = event {
                    self.note_session_path(&id, Some(path));
                    return;
                }
                if let SpeakerEvent::Takeover(report) = event {
                    self.takeover(key, report, Instant::now());
                    return;
                }
                if matches!(
                    event,
                    SpeakerEvent::Error(_)
                        | SpeakerEvent::State(SpeakerState::Stopped | SpeakerState::Failed)
                ) {
                    self.note_session_path(&id, None);
                }
                // Errors 1 and 3 to 6 to a verify with stored credentials
                // describe the receiver, not them: a refusal (P154).
                if let SpeakerEvent::Error(error) = &mut event
                    && error.error.kind == ErrorKind::PairingFailed
                    && self.identity.get(&id).is_some()
                {
                    error.reason = UserReason::Refused;
                }
                if let SpeakerEvent::Error(error) = &event {
                    let turned_down = self.speaker_failed(&id, error);
                    if self.paired_for_session.remove(&id) || turned_down {
                        self.relist(&id);
                    }
                }
                if matches!(event, SpeakerEvent::State(SpeakerState::Playing))
                    && self.playing_proves_credentials(&id)
                    && self.credentials_turned_down.remove(&id)
                {
                    self.relist(&id);
                }
                if let SpeakerEvent::HomeKitPaired(credentials) = event {
                    if self.forgotten_since_add.contains(&id) {
                        self.sender.forget_homekit(&key);
                        return;
                    }
                    // When the file can't be written they last for this
                    // handle; the sender keeps them as well.
                    let _ = self.identity.insert(&id, credentials);
                    if self.credentials_turned_down.remove(&id) {
                        self.relist(&id);
                    }
                    self.homekit_keys.insert(id, key);
                    return;
                }
                // Kept for this handle even when the file can't be written,
                // and the sender holds its own copy (P217).
                if let SpeakerEvent::TimingRemembered(memory) = event {
                    let _ = self.timing.keep(&id, memory);
                    return;
                }
                if matches!(event, SpeakerEvent::TimingForgotten) {
                    let _ = self.timing.forget(&id);
                    return;
                }
                if let SpeakerEvent::State(state) = &event
                    && let Some(added) = self.added.get_mut(&id)
                    && added.target.is_none()
                {
                    added.playing = *state == SpeakerState::Playing;
                }
                if matches!(
                    event,
                    SpeakerEvent::State(SpeakerState::Playing) | SpeakerEvent::VolumeReported(_)
                ) {
                    for row in self.rows_with(&id) {
                        self.on_demand.answered(&row, &id);
                    }
                }
                // P184 stops reads for one session only: the next one is
                // asked again.
                if let SpeakerEvent::State(state) = &event
                    && *state != SpeakerState::Playing
                    && let Some(owner) = self.reporting_for(&id)
                    && let Some(added) = self.added.get_mut(&owner)
                {
                    added.reads.session_stopped();
                }
                if let SpeakerEvent::VolumeReported(db) = event {
                    self.volume_reported(&id, db);
                    return;
                }
                if let SpeakerEvent::Warning(warning) = event {
                    self.warned(id, warning);
                    return;
                }
                if matches!(event, SpeakerEvent::Trace(_) | SpeakerEvent::PtpOpened) {
                    self.queue_event(Pending::Speaker(id, event));
                    return;
                }
                self.member_event(&id, &event);
                if matches!(
                    event,
                    SpeakerEvent::State(_) | SpeakerEvent::Error(_) | SpeakerEvent::Latency(_)
                ) {
                    self.queue_event(Pending::Speaker(id, event));
                }
            }
            SenderEvent::Timeline {
                latency, restarted, ..
            } => self.queue_event(Pending::Timeline { latency, restarted }),
            SenderEvent::LatencyHeld { frames } => self.queue_event(Pending::LatencyHeld(frames)),
            SenderEvent::Pairing { key, event } => {
                let id = receiver_id(&key);
                if matches!(
                    event,
                    PairingEvent::HomeKitPaired(_) | PairingEvent::PairedUnverified(_)
                ) {
                    self.homekit_keys.insert(id.clone(), key);
                }
                self.pairing_event(id, event)
            }
            // Discovery's browser died (a bug in it): the sender no
            // longer lists anything new, so it counts as dead too.
            SenderEvent::DiscoveryFailed => self.death.dead.store(true, Ordering::Release),
            SenderEvent::Remote {
                key,
                target,
                command,
            } => self.remote_command(&key, target.as_ref(), command),
            // The command server's lines name their speaker themselves.
            SenderEvent::RemoteLog(line) => {
                if debug_trace_on() {
                    let event = SpeakerEvent::Trace(line);
                    self.queue_event(Pending::Speaker(String::new(), event));
                }
            }
            SenderEvent::PathLog {
                key,
                line,
                remembered,
            } => {
                let id = receiver_id(&key);
                let before = match remembered {
                    Some(kind) => self.airplay1_outcome.insert(id.clone(), kind),
                    None => self.airplay1_outcome.remove(&id),
                };
                if before != remembered {
                    self.relist(&id);
                }
                if debug_trace_on() {
                    let event = SpeakerEvent::Trace(line);
                    self.queue_event(Pending::Speaker(id, event));
                }
            }
            // The listing turns incomplete; the members' own events say
            // which ones play.
            SenderEvent::TargetMissing { id, missing } => {
                let id = id.to_string();
                // One queued before the target was removed would mark it again.
                if !self.added.contains_key(&id) {
                    return;
                }
                let missing = missing.iter().map(receiver_id).collect();
                self.target_missing.insert(id.clone(), missing);
                if let Some(target) = self.targets.get(&id) {
                    let event = TargetChange::Updated(Box::new(target.clone()));
                    self.queue_receiver(ReceiverEvent::Target(event));
                }
            }
        }
    }

    /// A member's state and errors reach the host under the target it
    /// added as well: the target plays while any member plays, and a
    /// member's error is the target's only while no other member plays or
    /// connects (P181).
    fn member_event(&mut self, member: &str, event: &SpeakerEvent) {
        let Some(target) = self
            .added
            .iter()
            .find(|(_, added)| added.members.iter().any(|id| id == member))
            .map(|(id, _)| id.clone())
        else {
            return;
        };
        match event {
            SpeakerEvent::State(state) => {
                self.member_states.insert(member.to_owned(), *state);
            }
            SpeakerEvent::Error(_) => {
                let others_on = self.added[&target].members.iter().any(|id| {
                    id != member
                        && matches!(
                            self.member_states.get(id),
                            Some(SpeakerState::Playing | SpeakerState::Connecting)
                        )
                });
                if !others_on {
                    self.queue_event(Pending::Speaker(target, event.clone()));
                }
                return;
            }
            _ => return,
        }
        let rank = |state: &SpeakerState| match state {
            SpeakerState::Playing => (0, None),
            SpeakerState::Connecting => (1, None),
            SpeakerState::Retrying { at } => (2, Some(*at)),
            SpeakerState::Unannounced => (3, None),
            SpeakerState::Failed => (4, None),
            SpeakerState::Stopped => (5, None),
        };
        let derived = self.added[&target]
            .members
            .iter()
            .filter_map(|id| self.member_states.get(id))
            .min_by_key(|state| rank(state))
            .copied();
        if let Some(state) = derived
            && self.target_states.insert(target.clone(), state) != Some(state)
        {
            self.queue_event(Pending::Speaker(target, SpeakerEvent::State(state)));
        }
    }

    /// The grid receiver `id` keeps a level sent on, by its make (S291).
    fn set_grid(&self, id: &str) -> Option<f64> {
        let txt = self.listed.get(id)?.device.airplay_txt.as_ref()?;
        set_grid_db(txt.manufacturer.as_deref(), txt.features.map(|bits| bits.0))
    }

    /// The added speaker or target that `id` reports for: itself, or the
    /// target it is a member of.
    fn reporting_for(&self, id: &str) -> Option<String> {
        if self.added.contains_key(id) {
            return Some(id.to_owned());
        }
        self.added
            .iter()
            .find(|(_, added)| added.members.iter().any(|member| member == id))
            .map(|(target, _)| target.clone())
    }

    /// The added rows that have the receiver `id`, by ID: itself and every
    /// target it is a member of (S482).
    fn rows_with(&self, id: &str) -> Vec<String> {
        let mut rows: Vec<String> = (self.added.iter())
            .filter(|(row, added)| *row == id || added.members.iter().any(|member| member == id))
            .map(|(row, _)| row.clone())
            .collect();
        rows.sort();
        rows
    }

    /// A volume read answered `db` (S291): read after the host last set the
    /// volume and not during a drag, the first reading near a level sent is
    /// its echo and the baseline; any other reading away from the baseline
    /// is a level set on the speaker, which sets the device level and the
    /// own volume (S290), becomes the sender's level for it and goes to the
    /// host, which shows it without sending it back.
    fn volume_reported(&mut self, id: &str, db: f64) {
        let Some(owner) = self.reporting_for(id) else {
            return;
        };
        let zone = zone_in(&self.zones, &owner);
        let grid = self.set_grid(id);
        let Some(added) = self.added.get_mut(&owner) else {
            return;
        };
        let asked = added.reads.answered();
        if !asked || added.held() || !added.read_back.set_on_speaker(db, grid) {
            return;
        }
        let Some(RowMove {
            own_position: position,
            device_level: level,
        }) = level_set_on_speaker(db, added.position, added.level, zone)
        else {
            return;
        };
        added.position = position;
        // The sender keeps the level as read too, past the wire range its
        // nearest, for a reconnect or a target member that starts late
        // (P119, P180).
        added.keep_volume(&self.sender, kept_volume(db));
        // The user moved the volume on the speaker: a MuteToggle has nothing to restore (S277).
        self.remote.forget(&owner);
        self.queue_event(Pending::Volume(owner, position, level));
    }

    /// A speaker's remote asked for `command` (P193): the core's decision
    /// (S273 to S279) acts on the speaker's row, or its target's, and its
    /// line goes to the debug log.
    fn remote_command(
        &mut self,
        key: &DeviceKey,
        target: Option<&TargetId>,
        command: RemoteCommand,
    ) {
        let id = receiver_id(key);
        let row = match target.map(ToString::to_string) {
            Some(target) if self.added.contains_key(&target) => Some(target),
            _ if self.added.contains_key(&id) => Some(id.clone()),
            _ => None,
        };
        let command = match command {
            RemoteCommand::PlayPause => Command::PlayPause,
            RemoteCommand::Play => Command::Play,
            RemoteCommand::Pause => Command::Pause,
            RemoteCommand::Next => Command::Next,
            RemoteCommand::Previous => Command::Previous,
            RemoteCommand::VolumeUp => Command::VolumeUp,
            RemoteCommand::VolumeDown => Command::VolumeDown,
            RemoteCommand::MuteToggle => Command::MuteToggle,
            RemoteCommand::DeviceVolume(Volume::Muted) => Command::DeviceVolume(MUTED_DB),
            RemoteCommand::DeviceVolume(Volume::Db(db)) => Command::DeviceVolume(db),
        };
        let name = self
            .listed
            .get(&id)
            .map_or_else(|| id.clone(), |info| info.device.name.clone());
        let volume = self.own_volume(row.as_deref(), command);
        let event = RemoteEvent {
            speaker: &name,
            row: row.as_deref(),
            member: target.is_some(),
            command,
            app: self.playback.as_ref().map(|(name, playback)| App {
                name,
                playback: *playback,
            }),
            volume,
            at: self.created_at.elapsed().as_secs_f64(),
        };
        let decision = self.remote.decide(&event);
        if debug_trace_on() {
            let line = SpeakerEvent::Trace(decision.line);
            self.queue_event(Pending::Speaker(id, line));
        }
        match (decision.action, row) {
            (Action::Send(control), Some(row)) => {
                self.queue_event(Pending::Remote(row, control));
            }
            (Action::Move { to, .. }, Some(row)) => {
                let on_speaker = matches!(command, Command::DeviceVolume(_));
                self.move_level(&row, to, on_speaker);
            }
            _ => {}
        }
    }

    /// The volume of the added speaker or target `row` as a remote decision
    /// sees it: its device level (S290); for a DeviceVolume with S271's echo
    /// window and the level it asks for.
    fn own_volume(&self, row: Option<&str>, command: Command) -> OwnVolume {
        let mut own = OwnVolume {
            level: 0.0,
            dragging: false,
            echo: false,
            reported: None,
        };
        let Some((row, added)) = row.and_then(|row| Some((row, self.added.get(row)?))) else {
            return own;
        };
        let zone = zone_in(&self.zones, row);
        // With k at 0 the row shows the level set on the speaker, which
        // s × k can't give (S290).
        let level = device_level(added.position, zone);
        own.level = if level == 0.0 { added.level } else { level };
        own.dragging = added.held();
        if let Command::DeviceVolume(db) = command {
            let recent = added
                .volume_set_at
                .is_some_and(|at| within_echo_window(at.elapsed()));
            // The level the speaker has, the held one with k at 0 (S290).
            let sent = if added.silenced {
                Volume::Muted
            } else {
                device_volume(own.level)
            }
            .wire_db();
            own.echo = recent && is_echo_of(db, sent, self.set_grid(row));
            own.reported = device_level_for_db(db);
        }
        own
    }

    /// A remote moved `row` to device level `to`: as at the end of a drag,
    /// the speaker gets it, which starts S271's window, and the host shows
    /// it without sending it back (S275 to S277). A DeviceVolume is a change
    /// made on the speaker, any other command a row move (S290).
    fn move_level(&mut self, row: &str, to: f64, on_speaker: bool) {
        let zone = zone_in(&self.zones, row);
        let Some(added) = self.added.get_mut(row) else {
            return;
        };
        let moved = if on_speaker {
            level_on_speaker(to, added.position, zone)
        } else {
            let Some(moved) = level_move(to, zone) else {
                return;
            };
            moved
        };
        added.position = moved.own_position;
        added.volume_set();
        added.set_volume(&self.sender, device_volume(moved.device_level));
        self.queue_event(Pending::Volume(
            row.to_owned(),
            moved.own_position,
            moved.device_level,
        ));
    }

    /// A speaker's warning goes to the host. One that turned a volume read
    /// down, or whose AirPlay 2 reads stopped (P184), isn't asked again, so
    /// its log doesn't fill with the same line.
    fn warned(&mut self, id: String, warning: Warning) {
        if refuses_reads(&warning)
            && let Some(owner) = self.reporting_for(&id)
            && let Some(added) = self.added.get_mut(&owner)
        {
            added.reads.refused();
        }
        self.queue_event(Pending::Warning(id, warning));
    }

    /// Asks every playing added speaker that may answer for its volume (S291).
    fn read_volumes(&mut self) {
        for (id, added) in &mut self.added {
            let playing = match added.target {
                Some(_) => self.target_states.get(id) == Some(&SpeakerState::Playing),
                None => added.playing,
            };
            // A speaker that scales the samples itself reports a level of
            // its own, not the one the slider sets (P121).
            let software = self
                .listed
                .get(id)
                .and_then(|info| info.device.raop_txt.as_ref())
                .and_then(|txt| txt.software_volume)
                == Some(true);
            if added.reads.ask(playing, software) {
                added.read_volume(&self.sender);
            }
        }
    }

    /// A speaker's session ended with `error`: a password it turned down
    /// is forgotten. Stored credentials it turned down stay, since a reset
    /// receiver and an impostor at its address answer alike; it is listed
    /// as needing a PIN, and a new pairing replaces them (P154). Returns
    /// whether its listing changed.
    fn speaker_failed(&mut self, id: &str, error: &SpeakerError) -> bool {
        // Errors 1 and 3 to 6 to a verify describe the receiver, not the
        // credentials (P154).
        if error.error.kind == ErrorKind::PairingFailed {
            return false;
        }
        match error.reason {
            UserReason::WrongPassword => {
                self.passwords.remove(id);
                false
            }
            UserReason::PairingRequired
                if self.store.contains(id) || self.identity.get(id).is_some() =>
            {
                self.credentials_turned_down.insert(id.to_owned())
            }
            _ => false,
        }
    }

    /// Takes in what a pairing reported.
    fn pairing_event(&mut self, id: String, event: PairingEvent) {
        if self.ending.contains_key(&id) {
            self.ending_pairing_event(&id, event);
            return;
        }
        let (kind, error, unsupported, detail) = match event {
            // Why the prompt comes again: a debug log line only.
            PairingEvent::PinTurnedDown(why) => {
                if debug_trace_on() {
                    let line = SpeakerEvent::Trace(format!("pairing: {why}"));
                    self.queue_event(Pending::Speaker(id, line));
                }
                return;
            }
            // Stored only: the Failed that follows reaches the host (P153).
            PairingEvent::PairedUnverified(credentials) => {
                self.store_unverified(&id, credentials);
                return;
            }
            PairingEvent::PinRequested => (
                AIRPLAY_EVENT_PIN_NEEDED,
                0,
                AIRPLAY_REASON_NONE,
                String::new(),
            ),
            PairingEvent::Paired(credentials) => {
                self.pairing.remove(&id);
                let detail = self.store_paired(&id, credentials);
                (AIRPLAY_EVENT_PAIRED, 0, AIRPLAY_REASON_NONE, detail)
            }
            PairingEvent::HomeKitPaired(credentials) => {
                self.pairing.remove(&id);
                let detail = self.store_homekit_paired(&id, credentials);
                (AIRPLAY_EVENT_PAIRED, 0, AIRPLAY_REASON_NONE, detail)
            }
            PairingEvent::PairedForSession => {
                self.pairing.remove(&id);
                // Stored keys stay: the flags that made this pairing one
                // for the session came unauthenticated (P61, P154).
                self.paired_for_session.insert(id.clone());
                self.relist(&id);
                (
                    AIRPLAY_EVENT_PAIRED,
                    AIRPLAY_PAIRED_FOR_SESSION,
                    AIRPLAY_REASON_NONE,
                    String::new(),
                )
            }
            PairingEvent::Failed { error, wrong_pin } => {
                self.pairing.remove(&id);
                let reason = error.kind.user_reason();
                let detail = error.to_string();
                match reason {
                    _ if wrong_pin => (
                        AIRPLAY_EVENT_PAIRING_FAILED,
                        AIRPLAY_ERROR_WRONG_PIN,
                        AIRPLAY_REASON_NONE,
                        detail,
                    ),
                    UserReason::PasswordRequired | UserReason::WrongPassword => {
                        if reason == UserReason::WrongPassword {
                            self.passwords.remove(&id);
                        }
                        let (error, unsupported) = error_code(reason);
                        (AIRPLAY_EVENT_PASSWORD_NEEDED, error, unsupported, detail)
                    }
                    _ => {
                        let (error, unsupported) = error_code(reason);
                        (AIRPLAY_EVENT_PAIRING_FAILED, error, unsupported, detail)
                    }
                }
            }
            // The sender shut down: nothing to tell. (The end of a
            // pairing the host cancelled comes while it is `ending`.)
            PairingEvent::Stopped => return,
        };
        self.queue_event(Pending::Pairing {
            kind,
            id,
            error,
            unsupported,
            detail,
        });
    }

    /// Takes in what a pairing the host cancelled reported before its end
    /// (see `ending`). What it found out still counts: credentials it got
    /// are real, so they are stored and the receiver is listed again, and a
    /// password the receiver turned down is forgotten. Nothing reaches the
    /// host, and the pairing the host has now keeps its mark. Its end (it
    /// stopped, failed or paired: a pairing ends once) lets the pairing the
    /// host started since, if any, start; but when it paired, the receiver
    /// asks for no PIN any more, so that pairing never starts and ends there
    /// as paired: the host gets [`AIRPLAY_EVENT_PAIRED`], as from a pairing
    /// that paired. With no pairing started since, its success is stored
    /// only.
    fn ending_pairing_event(&mut self, id: &str, event: PairingEvent) {
        let event = match event {
            PairingEvent::Paired(_)
            | PairingEvent::HomeKitPaired(_)
            | PairingEvent::PairedUnverified(_)
                if self.forgotten_while_ending.contains(id) =>
            {
                if let Some(key) = self.homekit_keys.remove(id) {
                    self.sender.forget_homekit(&key);
                }
                // Not its end: the Failed that follows ends it.
                if matches!(event, PairingEvent::PairedUnverified(_)) {
                    return;
                }
                PairingEvent::Stopped
            }
            event => event,
        };
        let paired = match event {
            PairingEvent::PinRequested | PairingEvent::PinTurnedDown(_) => return,
            PairingEvent::PairedUnverified(credentials) => {
                self.store_unverified(id, credentials);
                return;
            }
            PairingEvent::Paired(credentials) => Some(self.store_paired(id, credentials)),
            PairingEvent::HomeKitPaired(credentials) => {
                Some(self.store_homekit_paired(id, credentials))
            }
            PairingEvent::Failed { error, .. } => {
                if error.kind.user_reason() == UserReason::WrongPassword {
                    self.passwords.remove(id);
                }
                None
            }
            // Its connection went with the cancel, and nothing was stored.
            PairingEvent::PairedForSession | PairingEvent::Stopped => None,
        };
        self.forgotten_while_ending.remove(id);
        let Some(Some(device)) = self.ending.remove(id) else {
            return;
        };
        match paired {
            Some(detail) => {
                self.pairing.remove(id);
                self.queue_event(Pending::Pairing {
                    kind: AIRPLAY_EVENT_PAIRED,
                    id: id.to_owned(),
                    error: 0,
                    unsupported: AIRPLAY_REASON_NONE,
                    detail,
                });
            }
            None => self.start_pairing_now(id, device),
        }
    }

    /// Stores the credentials a pairing with the receiver `id` got and
    /// lists the receiver again. Returns the detail for the host: empty, or
    /// why the pairings file couldn't be written (they last for this handle
    /// all the same).
    fn store_paired(&mut self, id: &str, credentials: Credentials) -> String {
        let detail = match self.store.insert(id, credentials) {
            Ok(()) => String::new(),
            Err(error) => format!("the pairings file couldn't be written: {error}"),
        };
        self.credentials_turned_down.remove(id);
        self.relist(id);
        detail
    }

    /// Stores the HomeKit credentials an AirPlay 2 PIN pairing with the
    /// receiver `id` got (P152), and lists the receiver again. Returns the
    /// detail for the host, as [`Self::store_paired`] does.
    fn store_homekit_paired(&mut self, id: &str, credentials: HomeKitCredentials) -> String {
        let detail = match self.identity.insert(id, credentials) {
            Ok(()) => String::new(),
            Err(error) => format!("the AirPlay 2 identity file couldn't be written: {error}"),
        };
        self.credentials_turned_down.remove(id);
        self.relist(id);
        detail
    }

    /// Stores the credentials of a PIN pairing whose verify failed (P153)
    /// and tells the host how their write went ([`AIRPLAY_EVENT_STORED`]).
    fn store_unverified(&mut self, id: &str, credentials: HomeKitCredentials) {
        let detail = self.store_homekit_paired(id, credentials);
        self.queue_event(Pending::Pairing {
            kind: AIRPLAY_EVENT_STORED,
            id: id.to_owned(),
            error: 0,
            unsupported: AIRPLAY_REASON_NONE,
            detail,
        });
    }

    /// Has the sender start a pairing with `device`, the receiver `id`,
    /// with the password handed over for it, if any.
    fn start_pairing_now(&mut self, id: &str, device: Device) {
        let password = self.passwords.get(id).cloned();
        self.sender.start_pairing_with_password(device, password);
    }

    /// Queues a receiver change for the host.
    fn queue_receiver(&mut self, event: ReceiverEvent) {
        self.receivers.push_back(event);
        self.receivers_queued += 1;
    }

    /// Queues an event for the host, behind the receiver changes queued so
    /// far.
    fn queue_event(&mut self, pending: Pending) {
        self.events.push_back((self.receivers_queued, pending));
    }

    fn demand_now(&self, at: Instant) -> Seconds {
        at.saturating_duration_since(self.created_at).as_secs_f64()
    }

    /// The host added `id`: switched on for the policy, as a user's switch
    /// (S482, S483).
    fn demand_switched_on(&mut self, id: &str) {
        self.on_demand.switched_on(id.to_owned());
    }

    /// Asks the host to let `id` go, or to start it again (S482, S483).
    fn let_go(&mut self, id: String, let_go: bool) {
        if !let_go {
            self.taking_back.insert(id.clone());
        }
        self.queue_event(Pending::Demand(id, let_go));
    }

    fn carry_out(&mut self, actions: Vec<on_demand::Action<String>>) {
        for action in actions {
            match action {
                on_demand::Action::Release(id) => self.let_go(id, true),
                on_demand::Action::Start(id) => self.let_go(id, false),
                // The Mac app would end the whole pair to start it again.
                on_demand::Action::Retry(id) => {
                    if let Some(key) = self.closed_keys.remove(&id) {
                        self.sender.retry_closed(&key);
                    }
                }
            }
        }
    }

    /// What the sender reported about a receiver that closed the session
    /// of a speaker or of a target's member (P249, S482).
    fn takeover(&mut self, key: DeviceKey, report: TakeoverReport, at: Instant) {
        let id = receiver_id(&key);
        let now = self.demand_now(at);
        for row in self.rows_with(&id) {
            match report {
                TakeoverReport::ClosedByReceiver => {
                    self.on_demand.closed_by_receiver(&row, &id);
                    self.closed_keys.insert(id.clone(), key.clone());
                }
                TakeoverReport::Taken { .. } => {
                    self.on_demand.taken(&row, now);
                    self.let_go(row, true);
                }
                TakeoverReport::NoEvidence => {
                    let mut members = self.added[&row].members.iter();
                    let partner_plays = members.any(|m| *m != id && self.playing.contains(m));
                    let action = self.on_demand.no_evidence(&row, &id, partner_plays, now);
                    self.carry_out(action.into_iter().collect());
                }
            }
        }
    }

    /// Hands the policy `peak`, the source's largest sample magnitude since
    /// the last call, in whole windows of [`on_demand::WINDOW`] up to `at`
    /// (S481). A call inside one window keeps the peak and the window's
    /// start for the next call; a longer gap goes to [`OnDemand::windows`].
    fn feed_demand(&mut self, peak: f32, at: Instant) {
        self.demand_peak = self.demand_peak.max(peak);
        let fed = *self.demand_fed.get_or_insert(at);
        let windows = (at.saturating_duration_since(fed).as_secs_f64() / on_demand::WINDOW) as u32;
        if windows == 0 {
            return;
        }
        let peak = std::mem::take(&mut self.demand_peak);
        self.demand_fed = Some(if windows > 100 {
            at
        } else {
            fed + Duration::from_secs_f64(f64::from(windows) * on_demand::WINDOW)
        });
        let now = self.demand_now(at);
        let actions = self.on_demand.windows(peak, windows, now);
        self.carry_out(actions);
    }

    /// Tells the debug log how early the speaker `id` plays when `wanted`
    /// passes the delay cap the sender holds it at (P99).
    fn trace_capped_delay(&mut self, id: &str, wanted: Duration) {
        let short_ms = millis(wanted) - millis(MAX_DELAY);
        if short_ms > 0.5 && debug_trace_on() {
            let line = format!(
                "plays {short_ms:.0} ms early: its delay stops at {} ms",
                MAX_DELAY.as_millis()
            );
            self.queue_event(Pending::Speaker(id.to_owned(), SpeakerEvent::Trace(line)));
        }
    }

    /// Whether a session of `id` that plays proved the receiver holds the
    /// stored credentials, so whatever turned them down is gone (P154):
    /// AirPlay 2 verifies its signature with them, AirPlay 1 only when they
    /// carry its key (P56); a password the user typed or a PIN session,
    /// which runs no pair-verify, proves nothing.
    fn playing_proves_credentials(&self, id: &str) -> bool {
        if self.passwords.contains_key(id) || self.paired_for_session.contains(id) {
            return false;
        }
        match self.listed.get(id) {
            Some(info) if self.over_airplay2(id, info) => self.identity.get(id).is_some(),
            Some(_) => self
                .store
                .get(id)
                .is_some_and(|credentials| credentials.receiver_key().is_some()),
            None => false,
        }
    }

    /// Whether the sender reaches the receiver `id` over AirPlay 2: only
    /// with the switch on, and then always with HomeKit credentials stored,
    /// otherwise on the path its records and its last AirPlay 1 attempt
    /// choose (P2) or the AirPlay 2 preference (P214), as the sender decides.
    /// A running session's own path comes first (S313).
    fn over_airplay2(&self, id: &str, info: &ReceiverInfo) -> bool {
        if let Some(path) = self.session_paths.get(id) {
            return *path == ProtocolPath::AirPlay2;
        }
        // Legacy credentials keep the preference off it (P214).
        self.airplay2
            && info.device.choose_path_preferring(
                true,
                self.airplay2_preferred && !self.store.contains(id),
                self.airplay1_outcome.get(id).copied(),
                self.identity.get(id).is_some(),
            ) == Ok(ProtocolPath::AirPlay2)
    }

    /// Keeps the path a session of `id` takes, or forgets it once the
    /// session ends (`None`), and lists the receiver again when that changes
    /// its path (S313).
    fn note_session_path(&mut self, id: &str, path: Option<ProtocolPath>) {
        let over = |this: &Self| this.listed.get(id).map(|info| this.over_airplay2(id, info));
        let before = over(self);
        match path {
            Some(path) => self.session_paths.insert(id.to_owned(), path),
            None => self.session_paths.remove(id),
        };
        if before != over(self) {
            self.relist(id);
        }
    }

    /// Reports a listed receiver again, as changed, after its pairing
    /// changed: its availability follows the store.
    fn relist(&mut self, id: &str) {
        if let Some(info) = self.listed.get(id) {
            let changed = ReceiverEvent::Changed(Box::new(info.clone()));
            self.queue_receiver(changed);
        }
    }

    /// Whether the receiver `id` is paired, on AirPlay 1 or AirPlay 2,
    /// with credentials no answer turned down this run.
    fn paired(&self, id: &str) -> bool {
        (self.store.contains(id) || self.identity.get(id).is_some())
            && !self.credentials_turned_down.contains(id)
    }

    /// Forgets the receiver's AirPlay 2 credentials and timing entry
    /// (P217), here and in the sender, so its next session pairs again.
    /// Returns whether it had credentials, and whether their file was
    /// written.
    fn forget_homekit(&mut self, id: &str) -> (bool, io::Result<()>) {
        let (on_disk, mut saved) = match self.closed_identity.as_deref() {
            Some(path) => forget_in_closed_files(path, id),
            None => (false, Ok(())),
        };
        let homekit = on_disk || self.identity.get(id).is_some();
        // Forgotten for this handle even when the file can't be written;
        // also when it isn't held, so a copy kept aside that holds it goes.
        saved = saved.and(self.identity.remove(id));
        if !homekit && self.timing.get(id).is_none() {
            return (false, saved);
        }
        let _ = self.timing.forget(id);
        let key = self.homekit_key(id);
        self.homekit_keys.remove(id);
        if let Some(key) = key {
            self.sender.forget_homekit(&key);
        }
        (homekit, saved)
    }

    /// The key the sender knows the receiver `id` by, for dropping its copy
    /// of the receiver's AirPlay 2 credentials.
    fn homekit_key(&self, id: &str) -> Option<DeviceKey> {
        self.listed
            .get(id)
            .map(|info| info.device.key.clone())
            .or_else(|| self.added.get(id).map(|added| added.key.clone()))
            .or_else(|| self.homekit_keys.get(id).cloned())
    }

    /// Keeps the strings of a receiver change and describes it with
    /// pointers to them.
    fn report(&mut self, event: ReceiverEvent) -> AscAirPlayReceiver {
        let mut target = String::new();
        let mut control = String::new();
        let mut missing = String::new();
        let mut product = PRODUCT_UNKNOWN;
        let mut denon = DENON_NONE;
        let (code, id, name, model, (availability, unsupported), flags) = match &event {
            ReceiverEvent::Appeared(info) | ReceiverEvent::Changed(info) => {
                product = product_code(info.device.product());
                denon = denon_code(info.device.denon_receiver());
                let id = receiver_id(&info.device.key);
                let mut paired = self.paired(&id);
                let (availability, mut flags) = if self.over_airplay2(&id, info) {
                    // A flag asking for a code every time arrives
                    // unauthenticated: stored credentials no answer turned
                    // down still pair it, and only legacy ones never do (P182).
                    let homekit = self.identity.get(&id).is_some()
                        && !self.credentials_turned_down.contains(&id);
                    let every_time = info.device.verdict.code_every_time && !homekit;
                    if info.device.verdict.code_every_time {
                        paired = homekit;
                    }
                    let session = self.paired_for_session.contains(&id);
                    let every_time_flag = if every_time {
                        AIRPLAY_FLAG_CODE_EVERY_TIME
                    } else {
                        0
                    };
                    (
                        airplay2_availability(info, homekit || session),
                        flags(info) | AIRPLAY_FLAG_OVER_AIRPLAY2 | every_time_flag,
                    )
                } else {
                    (availability(info, paired), flags(info))
                };
                if paired {
                    flags |= AIRPLAY_FLAG_PAIRED;
                }
                if self.store.contains(&id) || self.identity.get(&id).is_some() {
                    flags |= AIRPLAY_FLAG_CREDENTIALS_KEPT;
                }
                if self.credentials_turned_down.contains(&id) {
                    flags |= AIRPLAY_FLAG_CREDENTIALS_TURNED_DOWN;
                }
                if self.airplay2
                    && let Some(id) = &info.target
                {
                    target = id.to_string();
                }
                (
                    if matches!(event, ReceiverEvent::Appeared(_)) {
                        AIRPLAY_APPEARED
                    } else {
                        AIRPLAY_CHANGED
                    },
                    id,
                    info.device.name.clone(),
                    model(info),
                    availability,
                    flags,
                )
            }
            ReceiverEvent::Gone(key) => (
                AIRPLAY_GONE,
                receiver_id(key),
                String::new(),
                String::new(),
                (AIRPLAY_AVAILABLE, AIRPLAY_REASON_NONE),
                0,
            ),
            ReceiverEvent::Target(TargetChange::Updated(found)) => {
                product = product_code(found.product());
                let id = found.id.to_string();
                let mut flags = AIRPLAY_FLAG_TARGET;
                let silent = self.target_missing.get(&id).map_or(&[][..], Vec::as_slice);
                if !found.complete() || !silent.is_empty() {
                    flags |= AIRPLAY_FLAG_INCOMPLETE;
                }
                missing = found
                    .members
                    .iter()
                    .filter(|member| {
                        !member.in_view() || silent.contains(&receiver_id(&member.key))
                    })
                    // The host splits the list at newlines; names carry none (P236).
                    .map(|member| member.name.clone())
                    .collect::<Vec<_>>()
                    .join("\n");
                let airplay2 = found.members.iter().any(|member| {
                    member
                        .device
                        .as_ref()
                        .is_some_and(|device| device.verdict.airplay2)
                });
                if airplay2 {
                    flags |= AIRPLAY_FLAG_AIRPLAY2;
                }
                if let Some(key) = &found.control {
                    control = receiver_id(key);
                }
                let code = if self.targets_reported.insert(id.clone()) {
                    AIRPLAY_APPEARED
                } else {
                    AIRPLAY_CHANGED
                };
                (
                    code,
                    id,
                    found.name.clone(),
                    String::new(),
                    (AIRPLAY_AVAILABLE, AIRPLAY_REASON_NONE),
                    flags,
                )
            }
            ReceiverEvent::Target(TargetChange::Gone(gone)) => {
                let id = gone.to_string();
                self.targets_reported.remove(&id);
                (
                    AIRPLAY_GONE,
                    id,
                    String::new(),
                    String::new(),
                    (AIRPLAY_AVAILABLE, AIRPLAY_REASON_NONE),
                    0,
                )
            }
        };
        self.receiver_strings = [
            c_string(&id),
            c_string(&name),
            c_string(&model),
            c_string(&target),
            c_string(&control),
            c_string(&missing),
        ];
        AscAirPlayReceiver {
            event: code,
            id: self.receiver_strings[0].as_ptr(),
            name: self.receiver_strings[1].as_ptr(),
            model: self.receiver_strings[2].as_ptr(),
            availability,
            unsupported,
            flags,
            target: self.receiver_strings[3].as_ptr(),
            control: self.receiver_strings[4].as_ptr(),
            missing: self.receiver_strings[5].as_ptr(),
            product,
            denon,
        }
    }

    /// Keeps the strings of a sender event and describes it with pointers
    /// to them.
    fn describe(&mut self, pending: Pending) -> AscAirPlayEvent {
        let mut event = AscAirPlayEvent {
            kind: 0,
            id: ptr::null(),
            state: 0,
            error: 0,
            unsupported: AIRPLAY_REASON_NONE,
            retry_ms: -1,
            latency_ms: 0.0,
            receiver_latency_frames: -1,
            restarted: false,
            detail: ptr::null(),
            volume: 0.0,
            warning: 0,
            remote: 0,
            receiver_latency_us: 0,
            receiver_latency_sources: 0,
            device_level: 0.0,
            standby: STANDBY_OUTCOME_NONE,
        };
        let (id, detail) = match pending {
            Pending::Remote(id, control) => {
                event.kind = AIRPLAY_EVENT_REMOTE;
                event.remote = match control {
                    Control::PlayPause => AIRPLAY_REMOTE_PLAY_PAUSE,
                    Control::Next => AIRPLAY_REMOTE_NEXT,
                    Control::Previous => AIRPLAY_REMOTE_PREVIOUS,
                };
                (id, String::new())
            }
            Pending::Speaker(id, SpeakerEvent::State(state)) => {
                event.kind = AIRPLAY_EVENT_STATE;
                event.standby = standby_outcome_code(Outcome::of_state(state));
                event.state = match state {
                    SpeakerState::Connecting => AIRPLAY_STATE_CONNECTING,
                    SpeakerState::Playing => AIRPLAY_STATE_PLAYING,
                    SpeakerState::Retrying { at } => {
                        event.retry_ms = millis_until(at);
                        AIRPLAY_STATE_RETRYING
                    }
                    SpeakerState::Unannounced => AIRPLAY_STATE_UNANNOUNCED,
                    SpeakerState::Failed => AIRPLAY_STATE_FAILED,
                    SpeakerState::Stopped => AIRPLAY_STATE_STOPPED,
                };
                (id, String::new())
            }
            Pending::Speaker(
                id,
                SpeakerEvent::Error(SpeakerError {
                    error,
                    reason,
                    retry_at,
                }),
            ) => {
                event.kind = AIRPLAY_EVENT_ERROR;
                event.standby = standby_outcome_code(Outcome::of_error(&error));
                (event.error, event.unsupported) = error_code(reason);
                // -1 turns the speaker off on the Mac (S222).
                event.retry_ms = retry_at
                    .filter(|_| stays_on_after(error.kind, true))
                    .map_or(-1, millis_until);
                (id, error.to_string())
            }
            Pending::Volume(id, position, level) => {
                event.kind = AIRPLAY_EVENT_VOLUME;
                event.volume = position;
                event.device_level = level;
                (id, String::new())
            }
            Pending::Warning(id, warning) => {
                event.kind = AIRPLAY_EVENT_WARNING;
                event.warning = warning_code(&warning);
                (id, warning_detail(&warning))
            }
            Pending::Speaker(id, SpeakerEvent::Latency(latency)) => {
                let SpeakerLatency {
                    arrival_to_sound,
                    receiver_latency_frames,
                    receiver_latency_us,
                    receiver_latency_sources,
                    ..
                } = latency;
                event.kind = AIRPLAY_EVENT_LATENCY;
                event.latency_ms = millis(arrival_to_sound);
                event.receiver_latency_frames = receiver_latency_frames.map_or(-1, i64::from);
                event.receiver_latency_us = i64::try_from(receiver_latency_us).unwrap_or(i64::MAX);
                event.receiver_latency_sources = u32::from(receiver_latency_sources.bits());
                (id, String::new())
            }
            Pending::Speaker(id, SpeakerEvent::Trace(line)) => {
                event.kind = AIRPLAY_EVENT_TRACE;
                (id, line)
            }
            Pending::Speaker(id, SpeakerEvent::PtpOpened) => {
                event.kind = AIRPLAY_EVENT_WARNING;
                event.warning = AIRPLAY_WARNING_PTP_FREE;
                (id, "PtpOpened".to_owned())
            }
            // Never queued (see `pump`).
            Pending::Speaker(id, _) => (id, String::new()),
            Pending::Timeline { latency, restarted } => {
                event.kind = AIRPLAY_EVENT_TIMELINE;
                event.latency_ms = millis(latency);
                event.restarted = restarted;
                (String::new(), String::new())
            }
            Pending::LatencyHeld(frames) => {
                event.kind = AIRPLAY_EVENT_LATENCY_HELD;
                event.latency_ms = f64::from(frames) * 1000.0 / 44_100.0;
                (String::new(), String::new())
            }
            Pending::Demand(id, let_go) => {
                let yielded = matches!(
                    self.on_demand.status(&id),
                    Some(on_demand::Status::Waiting { .. })
                );
                event.kind = if let_go && yielded {
                    AIRPLAY_EVENT_YIELDED
                } else if let_go {
                    AIRPLAY_EVENT_LET_GO
                } else {
                    AIRPLAY_EVENT_TAKE_BACK
                };
                (id, String::new())
            }
            Pending::Failed => {
                event.kind = AIRPLAY_EVENT_FAILED;
                (String::new(), self.failure_detail())
            }
            Pending::Pairing {
                kind,
                id,
                error,
                unsupported,
                detail,
            } => {
                event.kind = kind;
                event.error = error;
                event.unsupported = unsupported;
                (id, detail)
            }
        };
        self.event_strings = [c_string(&id), c_string(&detail)];
        event.id = self.event_strings[0].as_ptr();
        event.detail = self.event_strings[1].as_ptr();
        event
    }
}

impl AscAirPlay {
    /// A call panicked, or the driver thread ended (see the module's
    /// Panics).
    fn is_dead(&self) -> bool {
        self.death.dead.load(Ordering::Acquire) || !self.sender.is_running()
    }

    /// The detail of [`AIRPLAY_EVENT_FAILED`] (S205): `panic at
    /// <file>:<line>` for the panic a call on this handle or its input
    /// caught; when none did (the driver thread or discovery ended),
    /// `latest panic at <file>:<line>` for the latest panic the process
    /// noted since this handle was created, which, with one sender, is
    /// usually the one that ended it; "" when there was none.
    fn failure_detail(&self) -> String {
        if let Some(at) = self.death.at.get() {
            return format!("panic at {at}");
        }
        latest_panic_since(self.panics_before)
    }
}

/// A sender's death (see the module's Panics), shared by its handle and its
/// input.
struct Death {
    /// Set by a panic in a call on the handle or its input, or by
    /// discovery's browser dying.
    dead: AtomicBool,
    /// Where the first panic a call caught happened (`<file>:<line>`).
    at: OnceLock<String>,
}

impl Death {
    fn new() -> Self {
        Death {
            dead: AtomicBool::new(false),
            at: OnceLock::new(),
        }
    }

    /// A call on this thread caught a panic: the sender is dead, and the
    /// location the panic hook noted for it is kept for the failure's
    /// detail. Runs only after a panic, which has allocated already; the
    /// location was allocated with it, and keeping it allocates nothing.
    fn panicked(&self) {
        if let Some(at) = caught_panic_location() {
            // Only the first panic's: a later one may follow from it.
            let _ = self.at.set(at);
        }
        self.dead.store(true, Ordering::Release);
    }
}

/// How many panics the hook noted in this process, on any thread.
pub(super) static PANICS: AtomicU64 = AtomicU64::new(0);

/// Where the latest panic the hook noted happened, on any thread.
pub(super) static LATEST_PANIC: Mutex<Option<String>> = Mutex::new(None);

thread_local! {
    /// Where the latest panic on this thread happened, until a call here
    /// that caught it takes it. Touched only while a panic is handled, so
    /// a thread without one (the capture thread) never sets it up.
    static PANIC_AT: Cell<Option<String>> = const { Cell::new(None) };
}

/// A panic's source location as the failure's detail gives it:
/// `<file>:<line>`, the file from its crate's folder on (the folder before
/// the last `src` in its path, or just its name without one), with forward
/// slashes; a build machine's home folder never shows (S205).
fn panic_location(file: &str, line: u32) -> String {
    let parts: Vec<&str> = file.split(['/', '\\']).collect();
    let mut from = match parts.iter().rposition(|part| *part == "src") {
        Some(src) => src.saturating_sub(1),
        None => parts.len() - 1,
    };
    // A `src` right below a home folder (a clone in ~/src) would keep the
    // account name: the file name alone then.
    let home = parts
        .iter()
        .position(|part| part.eq_ignore_ascii_case("users") || *part == "home");
    if home.is_some_and(|home| from <= home + 1) {
        from = parts.len() - 1;
    }
    format!("{}:{line}", parts[from..].join("/"))
}

/// Installs, once, the panic hook that notes where each panic happened, for
/// the failure's detail; it then runs the hook that was there before (the
/// default one prints the panic to standard error). It notes the location
/// only: a panic's message may hold anything (S205).
pub(super) fn note_panic_locations() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if let Some(location) = info.location() {
                let at = panic_location(location.file(), location.line());
                // Never waits: with another panic noting its own, this
                // one's location is only on its thread.
                if let Ok(mut latest) = LATEST_PANIC.try_lock() {
                    *latest = Some(at.clone());
                }
                // Not while the thread's locals are going away.
                let _ = PANIC_AT.try_with(|slot| slot.set(Some(at)));
                PANICS.fetch_add(1, Ordering::SeqCst);
            }
            previous(info);
        }));
    });
}

/// Installs the panic hook if it isn't yet and returns how many panics the
/// process noted so far, for [`latest_panic_since`]: a host that drives the
/// sender crate itself takes it when it creates a sender (S205).
pub fn panic_mark() -> u64 {
    note_panic_locations();
    PANICS.load(Ordering::SeqCst)
}

/// `latest panic at <file>:<line>` for the latest panic the process noted
/// since [`panic_mark`] returned `mark`; "" when there was none since.
pub fn latest_panic_since(mark: u64) -> String {
    if PANICS.load(Ordering::SeqCst) == mark {
        return String::new();
    }
    LATEST_PANIC
        .lock()
        .ok()
        .and_then(|latest| latest.clone())
        .map_or_else(String::new, |at| format!("latest panic at {at}"))
}

/// The location the hook noted for the latest panic on this thread, which a
/// call here just caught; taken, so it is never reported twice.
pub(super) fn caught_panic_location() -> Option<String> {
    PANIC_AT.try_with(Cell::take).ok().flatten()
}

/// Tests: the panic a test asked for (`tests::panic_in_next_call`);
/// nothing otherwise.
#[inline(always)]
fn injected_panic() {
    #[cfg(test)]
    if tests::PANIC_NEXT.with(|next| next.replace(false)) {
        panic!("a panic injected by a test");
    }
}

/// Runs `body` on the handle behind `airplay`, stopping a panic at this
/// boundary: `failed` for a null handle, and after a panic, which also
/// marks the handle dead. Catching costs nothing until a panic happens.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
unsafe fn catching<T: Copy>(
    airplay: *mut AscAirPlay,
    failed: T,
    body: impl FnOnce(&mut AscAirPlay) -> T,
) -> T {
    if airplay.is_null() {
        return failed;
    }
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
        injected_panic();
        // SAFETY: non-null, and by the caller's contract a live handle that
        // no other call uses now.
        body(unsafe { &mut *airplay })
    }));
    outcome.unwrap_or_else(|_| {
        // SAFETY: still live; the closure's borrow ended with it.
        unsafe { &*airplay }.death.panicked();
        failed
    })
}

/// [`catching`] for a call that does nothing on a dead handle.
///
/// # Safety
///
/// As [`catching`].
pub(crate) unsafe fn live<T: Copy>(
    airplay: *mut AscAirPlay,
    failed: T,
    body: impl FnOnce(&mut AscAirPlay) -> T,
) -> T {
    // SAFETY: as the caller's.
    unsafe {
        catching(airplay, failed, |airplay| {
            if airplay.is_dead() {
                failed
            } else {
                body(airplay)
            }
        })
    }
}

/// The capture side of an [`AscAirPlayInput`]: the sender's input, the
/// resampler from the capture rate to 44.1 kHz and its output buffer, and
/// the input's fade at the capture rate (S189).
struct Feed {
    writer: InputWriter,
    resampler: Resampler,
    /// Resampler output, stereo.
    resampled: Box<[f32]>,
    /// Fades in after each rate set and out after a stop request (S189).
    fade: InputFade,
    /// The last rate request taken in (see [`AscAirPlayInput::requested`]).
    applied: u64,
    /// The resampler runs at a supported rate the host asked for.
    ready: bool,
}

impl Feed {
    /// Resamples `block` and hands it to the sender as audio that arrived
    /// now; takes in a new rate request first, which starts a fade-in, and
    /// fades out while `closing` (S189). Returns the 44.1 kHz frames handed
    /// over. Never allocates, locks, blocks or logs (P6).
    fn write(&mut self, block: &[f32], requested: u64, closing: bool) -> usize {
        if requested != self.applied {
            self.applied = requested;
            // Low half: the rate; a new request, even for the same rate,
            // starts the resampler afresh.
            self.ready = self.resampler.set_input_rate(requested as u32).is_ok();
            if self.ready {
                self.fade.restart(requested as u32);
                // A capture build: its first block follows the silence the
                // stream sent meanwhile, on the same timeline (P143).
                self.writer.new_capture();
            }
        }
        if !self.ready {
            return 0;
        }
        if closing {
            self.fade.fade_out();
        }
        let at = Instant::now();
        let mut handed = 0;
        let (resampler, resampled, writer) =
            (&mut self.resampler, &mut self.resampled, &mut self.writer);
        self.fade.process(block, |piece| {
            handed += resample_into(resampler, resampled, writer, piece, at);
        });
        handed
    }
}

/// Resamples `block` into `resampled` and hands it to `writer` as audio that
/// arrived `at`; returns the 44.1 kHz frames handed over.
fn resample_into(
    resampler: &mut Resampler,
    resampled: &mut [f32],
    writer: &mut InputWriter,
    block: &[f32],
    at: Instant,
) -> usize {
    let frames = block.len() / 2;
    let (mut consumed, mut handed) = (0, 0);
    // Until the input is used up and nothing more comes out: the resampler
    // may take in the whole block while the buffer holds only part of its
    // output, and keeps the rest for the next call.
    loop {
        let (used, produced) = resampler.process(&block[consumed * 2..frames * 2], resampled);
        if produced > 0 {
            // Frames that come too late or don't fit are dropped there and
            // counted (P112, P144).
            writer.write_f32(&resampled[..produced * 2], at);
            handed += produced;
        }
        consumed += used;
        if used == 0 && produced == 0 {
            break;
        }
    }
    handed
}

/// The capture thread's way into a sender behind an opaque C pointer. The
/// capture side and the rate request are separate fields that share only
/// an atomic, so a rate request never borrows what a write borrows.
pub struct AscAirPlayInput {
    feed: Feed,
    /// The latest rate request: a count in the high 32 bits, bumped by
    /// every request, and the rate in Hz in the low 32 bits; 0 before the
    /// first.
    requested: AtomicU64,
    /// A stop asked the input to fade out (S189); cleared by the next rate
    /// request.
    closing: AtomicBool,
    /// Its sender's death: set by a panic in a write, which then writes
    /// nothing more.
    death: Arc<Death>,
}

/// Starts an AirPlay sender: its stream, silent until audio comes through
/// its input ([`asc_airplay_take_input`]), and its driver thread. Discovery
/// waits for [`asc_airplay_start_discovery`]. The master starts at 100.
/// Null when the thread can't start or creating the sender failed.
#[unsafe(no_mangle)]
pub extern "C" fn asc_airplay_create() -> *mut AscAirPlay {
    create_with(live_browser)
}

/// Whether AirPlay 2 is automatic per receiver (S312): the build's flag, or
/// `AUDIOSYNC_AIRPLAY2_AUTO` for this launch.
#[unsafe(no_mangle)]
pub extern "C" fn asc_airplay2_auto() -> bool {
    airplay2_auto(std::env::var(AIRPLAY2_AUTO_ENV).ok().as_deref())
}

/// The sender's configuration for the two environment variables' values:
/// the switch is `AUDIOSYNC_AIRPLAY2`, and `AUDIOSYNC_AIRPLAY2_AUTO` (or the
/// build's flag) decides what it means (S312).
fn sender_config(switch: Option<&str>, auto: Option<&str>) -> SenderConfig {
    SenderConfig {
        on_driver_thread: Some(raise_driver_thread),
        host_answers_latency: true,
        receiver_key: Some(ReceiverKey::SHARED),
        ..SenderConfig::default()
    }
    .with_airplay2_switch(airplay2_auto(auto), airplay2_switch(switch))
}

/// The bad-network switch (P253) and its debug log line: the Mac has no
/// test copy, so only a debug launch reads `value`.
fn bad_network_for(
    debug: bool,
    value: impl FnOnce() -> Option<String>,
) -> (Option<BadNetwork>, Option<String>) {
    if !debug {
        return (None, None);
    }
    let (config, line) = bad_network::switch(value().as_deref());
    (config, Some(line))
}

/// The driver thread's setup (P226): user-interactive QoS on macOS (S323).
/// A refusal leaves the thread at its default class; the class ends with the
/// thread, so there is nothing to hold.
fn raise_driver_thread() -> Box<dyn std::any::Any> {
    #[cfg(target_os = "macos")]
    // SAFETY: changes only the calling thread's own QoS class.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
    Box::new(())
}

/// [`asc_airplay_create`] with the browser [`asc_airplay_start_discovery`]
/// opens: live multicast DNS for the app, one a test supplies otherwise.
pub(crate) fn create_with(open_browser: OpenBrowser) -> *mut AscAirPlay {
    note_panic_locations();
    let panics_before = PANICS.load(Ordering::SeqCst);
    let created = panic::catch_unwind(|| {
        injected_panic();
        let (bad_network, bad_network_line) =
            bad_network_for(debug_trace_on(), || std::env::var(BAD_NETWORK_ENV).ok());
        let config = SenderConfig {
            bad_network,
            ..sender_config(
                std::env::var(AIRPLAY2_SWITCH_ENV).ok().as_deref(),
                std::env::var(AIRPLAY2_AUTO_ENV).ok().as_deref(),
            )
        };
        #[cfg(test)]
        let config = SenderConfig {
            evidence_window: config
                .evidence_window
                .filter(|_| !tests::NO_EVIDENCE.with(Cell::get)),
            ..config
        };
        let airplay2 = config.airplay2;
        let airplay2_preferred = config.airplay2_preferred;
        match Sender::start(config) {
            Ok((sender, input)) => Box::into_raw(Box::new(AscAirPlay {
                sender,
                input: Some(input),
                receivers: VecDeque::new(),
                receivers_queued: 0,
                receivers_taken: 0,
                receiver_strings: Default::default(),
                // A trace without a speaker: the host logs it as the sender's.
                events: bad_network_line
                    .map(|line| {
                        (
                            0,
                            Pending::Speaker(String::new(), SpeakerEvent::Trace(line)),
                        )
                    })
                    .into_iter()
                    .collect(),
                event_strings: Default::default(),
                listed: HashMap::new(),
                targets: HashMap::new(),
                targets_reported: HashSet::new(),
                airplay1_outcome: HashMap::new(),
                session_paths: HashMap::new(),
                homekit_keys: HashMap::new(),
                paired_for_session: HashSet::new(),
                credentials_turned_down: HashSet::new(),
                member_states: HashMap::new(),
                target_states: HashMap::new(),
                target_missing: HashMap::new(),
                added: HashMap::new(),
                store: PairingStore::in_memory(),
                pairings_opened: 0,
                pairings_open: 0,
                airplay2,
                airplay2_preferred,
                identity: IdentityStore::in_memory(),
                identity_opened: 0,
                identity_open: 0,
                timing: TimingStore::in_memory(),
                closed_identity: None,
                passwords: HashMap::new(),
                pairing: HashMap::new(),
                ending: HashMap::new(),
                forgotten_while_ending: HashSet::new(),
                forgotten_since_add: HashSet::new(),
                zones: HashMap::new(),
                master: 100.0,
                hold_back: Duration::ZERO,
                now_playing: NowPlaying::default(),
                now_playing_at: Instant::now(),
                death: Arc::new(Death::new()),
                panics_before,
                failure_reported: false,
                open_browser,
                advertising: false,
                remote: Remote::default(),
                playback: None,
                created_at: Instant::now(),
                on_demand: OnDemand::new(0.0),
                taking_back: HashSet::new(),
                closed_keys: HashMap::new(),
                playing: HashSet::new(),
                demand_fed: None,
                demand_peak: 0.0,
            })),
            Err(_) => ptr::null_mut(),
        }
    });
    created.unwrap_or_else(|_| {
        // No handle to report it: the location goes.
        drop(caught_panic_location());
        ptr::null_mut()
    })
}

/// Stops the sender and frees it: every speaker is torn down, discovery
/// stops and its threads end within about 2 s, which this call waits for
/// (P129), so a host calls it off its main thread. Sets `*airplay` to null,
/// so destroying through the same pointer again does nothing. An input
/// taken from it stays valid until its own destroy.
///
/// # Safety
///
/// `airplay` is null or points to a pointer that is null or was returned by
/// [`asc_airplay_create`] and not destroyed yet; no other call on that
/// handle runs now or later.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_destroy(airplay: *mut *mut AscAirPlay) {
    if airplay.is_null() {
        return;
    }
    // SAFETY: by the caller's contract `airplay` points to a readable and
    // writable handle pointer.
    let handle = unsafe { airplay.replace(ptr::null_mut()) };
    if handle.is_null() {
        return;
    }
    let freed = panic::catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the pointer came from Box::into_raw in asc_airplay_create,
        // and by the caller's contract it is destroyed once (the host's
        // pointer is now null), with no call in progress.
        unsafe { Box::from_raw(handle) }.keep_unsaved_stores();
    }));
    // A panic while freeing leaves what wasn't freed yet behind; the host's
    // pointer is null either way.
    drop(freed);
}

/// Starts browsing the local network for AirPlay receivers over multicast
/// DNS (P7); they arrive through [`asc_airplay_next_receiver`]. When it
/// runs already, a fresh browser takes the running one's place and the list
/// stays (S352). False when the handle is null or dead or multicast DNS
/// can't start.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_start_discovery(airplay: *mut AscAirPlay) -> bool {
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| match (airplay.open_browser)() {
            Some(browser) => {
                airplay.sender.start_discovery_with(browser);
                if !airplay.advertising
                    && let Some(advertiser) = live_advertiser()
                {
                    airplay.sender.set_dacp_advertiser(advertiser);
                    airplay.advertising = true;
                }
                true
            }
            None => false,
        })
    }
}

/// Stops browsing; every receiver discovery listed is then reported gone.
/// Speakers keep playing.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_stop_discovery(airplay: *mut AscAirPlay) {
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe { live(airplay, (), |airplay| airplay.sender.stop_discovery()) }
}

/// Takes the next change discovery saw, if one is waiting, into
/// `*receiver` and returns true. Returns false, leaving `*receiver` as it
/// was, when none is waiting or either pointer is null. Never waits.
/// Speaker and timeline events wait for [`asc_airplay_next_event`].
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `receiver` is null or points to a writable
/// `AscAirPlayReceiver`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_next_receiver(
    airplay: *mut AscAirPlay,
    receiver: *mut AscAirPlayReceiver,
) -> bool {
    if receiver.is_null() {
        return false;
    }
    let take = |airplay: &mut AscAirPlay| {
        airplay.pump();
        let Some(event) = airplay.receivers.pop_front() else {
            return false;
        };
        airplay.receivers_taken += 1;
        let report = airplay.report(event);
        // SAFETY: non-null, and by the caller's contract writable.
        unsafe { receiver.write(report) };
        true
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe { live(airplay, false, take) }
}

/// Takes the next speaker or timeline event, if one is waiting, into
/// `*event` and returns true. Returns false, leaving `*event` as it was,
/// when none is waiting or either pointer is null. Never waits. Receiver
/// changes wait for [`asc_airplay_next_receiver`], and an event waits until
/// every receiver change queued before it was taken there, so a host that
/// takes the changes first never sees an event ahead of the change it
/// follows (a speaker that turned its stored pairing down is listed as
/// needing a PIN before its error comes). A dead sender (see the module's
/// Panics) reports [`AIRPLAY_EVENT_FAILED`] once, in place of whatever
/// still waited, and nothing after it.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `event` is null or points to a writable `AscAirPlayEvent`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_next_event(
    airplay: *mut AscAirPlay,
    event: *mut AscAirPlayEvent,
) -> bool {
    if event.is_null() {
        return false;
    }
    let take = |airplay: &mut AscAirPlay| {
        if !airplay.is_dead() {
            airplay.pump();
        }
        let pending = if airplay.is_dead() {
            if airplay.failure_reported {
                return false;
            }
            airplay.failure_reported = true;
            airplay.events.clear();
            Pending::Failed
        } else {
            // An event waits for the receiver changes queued before it.
            let taken = airplay.receivers_taken;
            if !airplay
                .events
                .front()
                .is_some_and(|(after, _)| *after <= taken)
            {
                return false;
            }
            let Some((_, pending)) = airplay.events.pop_front() else {
                return false;
            };
            pending
        };
        let described = airplay.describe(pending);
        // SAFETY: non-null, and by the caller's contract writable.
        unsafe { event.write(described) };
        true
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    match unsafe { catching(airplay, None, |airplay| Some(take(airplay))) } {
        Some(taken) => taken,
        // A null handle, or that call panicked and made the sender dead,
        // whose failure then comes at once.
        // SAFETY: as above.
        None => unsafe { catching(airplay, false, take) },
    }
}

/// Adds the receiver discovery lists under `id` as a speaker, at slider
/// position `volume` (0 to 100) through its zone, held back by the
/// hold-back set last ([`asc_airplay_set_hold_back`]): a session starts at
/// once, and its state, errors and latency come as events. Its sessions
/// use the password handed over for it ([`asc_airplay_set_password`]) and
/// verify with the stored credentials, if any. Adding a speaker already
/// added applies the volume, the password and the credentials, keeps its
/// own offset ([`asc_airplay_set_speaker_offset`]) and its calibration
/// mute ([`asc_airplay_set_silenced`]) and, if it failed or waits for a
/// retry, starts a new session now; added again as a target, its single
/// session stops, and nothing else a removal does. False, adding nothing,
/// when the handle or `id` is null, `id` isn't a listed receiver, or
/// `volume` isn't finite.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_add_speaker(
    airplay: *mut AscAirPlay,
    id: *const c_char,
    volume: f64,
) -> bool {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return false;
    };
    if !volume.is_finite() {
        return false;
    }
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            airplay.pump();
            // The host sends an offset only when it changes, so a re-add keeps
            // it; a calibration still running keeps it muted (S276).
            let (offset, silenced) = airplay
                .added
                .get(id)
                .map_or((Duration::ZERO, false), |added| {
                    (added.offset, added.silenced)
                });
            let muted = |volume| if silenced { Volume::Muted } else { volume };
            if let Some(target) = airplay.targets.get(id) {
                if let Some(single) = airplay.added.get(id)
                    && single.target.is_none()
                {
                    single.remove(&airplay.sender);
                }
                let position = sanitize_own(volume);
                let mut options = target_options(
                    airplay,
                    id,
                    position,
                    (airplay.hold_back + offset).min(MAX_DELAY),
                    std::env::var(audiosync_airplay::sender::AIRPLAY_PCM_ENV)
                        .ok()
                        .as_deref(),
                );
                options.volume = muted(options.volume);
                airplay.taking_back.remove(id);
                let target_id = target.id.clone();
                let members = target
                    .members
                    .iter()
                    .map(|member| receiver_id(&member.key))
                    .collect::<Vec<String>>();
                for member in &members {
                    airplay.forgotten_since_add.remove(member);
                }
                let counters =
                    airplay
                        .sender
                        .add_target(target.clone(), options, member_credentials(airplay));
                let key = DeviceKey::Instance(ServiceKind::AirPlay, id.to_owned());
                let initial = muted(speaker_volume(position, zone_in(&airplay.zones, id)));
                let mut added = Added::new(
                    key,
                    position,
                    Some(target_id),
                    members,
                    counters
                        .into_iter()
                        .map(|(key, counters)| (receiver_id(&key), counters))
                        .collect(),
                );
                added.sent(initial);
                added.offset = offset;
                added.silenced = silenced;
                airplay.added.insert(id.to_owned(), added);
                airplay.trace_capped_delay(id, airplay.hold_back + offset);
                airplay.demand_switched_on(id);
                return true;
            }
            let Some(info) = airplay.listed.get(id) else {
                return false;
            };
            let device = info.device.clone();
            airplay.forgotten_since_add.remove(id);
            let position = sanitize_own(volume);
            let key = device.key.clone();
            let zone = zone_in(&airplay.zones, id);
            let initial = muted(speaker_volume(position, zone));
            let mut options = SpeakerOptions::new(initial);
            options.take_back = airplay.taking_back.remove(id);
            options.delay = (airplay.hold_back + offset).min(MAX_DELAY);
            options.password = airplay.passwords.get(id).cloned();
            options.credentials = airplay.store.get(id).cloned();
            options.homekit_credentials = airplay.identity.get(id).cloned();
            options.timing = airplay.timing.get(id).cloned();
            options.trace = debug_trace_on();
            options.pcm = pcm_debug_allows(
                id,
                std::env::var(audiosync_airplay::sender::AIRPLAY_PCM_ENV)
                    .ok()
                    .as_deref(),
            );
            let counters = airplay.sender.add_speaker(device, options);
            let mut added = Added::new(
                key,
                position,
                None,
                Vec::new(),
                vec![(id.to_owned(), counters)],
            );
            added.sent(initial);
            added.offset = offset;
            added.silenced = silenced;
            airplay.added.insert(id.to_owned(), added);
            airplay.trace_capped_delay(id, airplay.hold_back + offset);
            airplay.demand_switched_on(id);
            true
        })
    }
}

/// Removes the speaker added under `id`: its packets stop, TEARDOWN goes
/// out and its connection closes after the answer or 2 s (P129); a stopped
/// state event follows. False when the handle or `id` is null or no
/// speaker was added under `id`.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_remove_speaker(
    airplay: *mut AscAirPlay,
    id: *const c_char,
) -> bool {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return false;
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            let Some(added) = airplay.added.remove(id) else {
                return false;
            };
            added.remove(&airplay.sender);
            if airplay.paired_for_session.remove(id) {
                airplay.relist(id);
            }
            airplay.target_states.remove(id);
            if airplay.target_missing.remove(id).is_some()
                && let Some(target) = airplay.targets.get(id)
            {
                let event = TargetChange::Updated(Box::new(target.clone()));
                airplay.queue_receiver(ReceiverEvent::Target(event));
            }
            for member in &added.members {
                airplay.member_states.remove(member);
            }
            true
        })
    }
}

/// Sets the own volume of the speaker added under `id`, 0 up, unrounded and
/// above 100 when S290 stored it so; it plays at min(100, own × k), live
/// (P118). False, changing
/// nothing, when the handle or `id` is null, no speaker was added under
/// `id`, or `volume` isn't finite.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_volume(
    airplay: *mut AscAirPlay,
    id: *const c_char,
    volume: f64,
) -> bool {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return false;
    };
    if !volume.is_finite() {
        return false;
    }
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            let zone = zone_in(&airplay.zones, id);
            let Some(added) = airplay.added.get_mut(id) else {
                return false;
            };
            added.position = sanitize_own(volume);
            added.volume_set();
            added.set_volume(&airplay.sender, speaker_volume(added.position, zone));
            airplay.remote.forget(id);
            true
        })
    }
}

/// An AirPlay row move ([`crate::ffi::asc_airplay_row_move`]'s results,
/// S290): stores own volume `own_position` for the speaker added under `id`
/// and sends it device level `device_level`, live. False, changing nothing,
/// when the handle or `id` is null, no speaker was added under `id`, or a
/// value isn't finite.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_device_level(
    airplay: *mut AscAirPlay,
    id: *const c_char,
    own_position: f64,
    device_level: f64,
) -> bool {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return false;
    };
    if !own_position.is_finite() || !device_level.is_finite() {
        return false;
    }
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            let Some(added) = airplay.added.get_mut(id) else {
                return false;
            };
            let position = sanitize_own(own_position);
            let volume = device_volume(device_level.clamp(0.0, 100.0));
            // The Mac resends the level an add just sent: no move of the user's (S277).
            let unchanged = std::mem::take(&mut added.just_added)
                && added.position == position
                && device_level_for_db(volume.wire_db()).unwrap_or(0.0) == added.level;
            added.position = position;
            added.volume_set();
            added.set_volume(&airplay.sender, volume);
            if !unchanged {
                airplay.remote.forget(id);
            }
            true
        })
    }
}

/// Tells whether the user is dragging the volume slider of the speaker
/// added under `id`: while it is, a level read back from the speaker is
/// ignored (S271). False when the handle or `id` is null or no speaker was
/// added under `id`.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_volume_dragging(
    airplay: *mut AscAirPlay,
    id: *const c_char,
    dragging: bool,
) -> bool {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return false;
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            let Some(added) = airplay.added.get_mut(id) else {
                return false;
            };
            added.dragging = dragging;
            // A read asked before this answers with a level from the drag.
            added.reads.set();
            true
        })
    }
}

/// Keeps the speaker added under `id` muted while another speaker is
/// measured, its own volume unchanged; a level set on it meanwhile is kept,
/// not sent (S276). Unsilenced, it sends nothing: the host sends its level.
/// False when the handle or `id` is null or no speaker was added under `id`.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_silenced(
    airplay: *mut AscAirPlay,
    id: *const c_char,
    silenced: bool,
) -> bool {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return false;
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            let Some(added) = airplay.added.get_mut(id) else {
                return false;
            };
            added.silenced = silenced;
            if silenced {
                added.volume_set();
                added.set_volume(&airplay.sender, Volume::Muted);
            }
            true
        })
    }
}

/// Sets the zone position (0 to 100) of speaker `id`, 100 for no zone
/// (S249): it plays at its own position times the zone's, live once added,
/// and from its start when added later. False, changing
/// nothing, when the handle or `id` is null or `zone` isn't finite.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_zone_volume(
    airplay: *mut AscAirPlay,
    id: *const c_char,
    zone: f64,
) -> bool {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return false;
    };
    if !zone.is_finite() {
        return false;
    }
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            let zone = zone.clamp(0.0, 100.0);
            if zone == zone_in(&airplay.zones, id) {
                return true;
            }
            keep_zone(&mut airplay.zones, id, zone);
            if let Some(added) = airplay.added.get_mut(id) {
                added.volume_set();
                added.set_volume(&airplay.sender, speaker_volume(added.position, zone));
            }
            true
        })
    }
}

/// Sets the zone position of speaker `id` as [`asc_airplay_set_zone_volume`]
/// does and its own position in the same step (S252, S518): live, it gets
/// one level, the final one, and none when it has that level already. False,
/// changing nothing, when the handle or `id` is null or a value isn't finite.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_zone_and_own_volume(
    airplay: *mut AscAirPlay,
    id: *const c_char,
    zone: f64,
    own_position: f64,
) -> bool {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return false;
    };
    if !zone.is_finite() || !own_position.is_finite() {
        return false;
    }
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            let zone = zone.clamp(0.0, 100.0);
            keep_zone(&mut airplay.zones, id, zone);
            if let Some(added) = airplay.added.get_mut(id) {
                added.position = sanitize_own(own_position);
                let volume = speaker_volume(added.position, zone);
                let level = device_level_for_db(volume.wire_db()).unwrap_or(0.0);
                if (level - added.level).abs() > SAME_LEVEL {
                    added.volume_set();
                    added.set_volume(&airplay.sender, volume);
                    airplay.remote.forget(id);
                }
            }
            true
        })
    }
}

/// Asks every playing speaker added for its own volume (P122, S291), which
/// a person may have changed on the speaker itself; the host calls it once
/// a second. A stereo pair or home theater group asks its leader (P180). On
/// the AirPlay 2 path the read goes out at the session's next 1 s read tick
/// (P184). A level that moves a row comes as [`AIRPLAY_EVENT_VOLUME`],
/// already the speaker's level in the sender, so a reconnect or a member
/// that starts late plays at it and the host doesn't set it again.
/// Dropped: a level read before the host last set the volume, one that
/// comes while the row is dragged, the first one on the row of a level sent
/// or on its 0.6 dB grid point (its echo), and one within 0.05 dB of the
/// last reading kept.
/// Stopped speakers, speakers that leave volume to the sender (`sv`, P121),
/// and ones that turned a read down or whose reads stopped aren't asked.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_read_volumes(airplay: *mut AscAirPlay) {
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe { live(airplay, (), AscAirPlay::read_volumes) }
}

/// Sets the master position (0 to 100): the sender scales the stream every
/// speaker hears by its gain on the S70 curve, live, and sends no speaker a
/// volume (S413). A master that isn't finite is ignored.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_master(airplay: *mut AscAirPlay, master: f64) {
    if !master.is_finite() {
        return;
    }
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, (), |airplay| {
            airplay.master = master;
            airplay.sender.set_master_gain(airplay.master_gain());
        })
    }
}

/// Holds every speaker back by `hold_back_ms` on top of L, live, and every
/// speaker added later, so they meet an output that plays later than L,
/// such as a Google Cast speaker with a longer offset (C77). The sender caps
/// a speaker's delay at [`AIRPLAY_MAX_DELAY_MS`] (P99); past it the speakers
/// play early by the rest. A value below 0 or not finite counts as 0.
/// Returns the hold-back applied, in ms; 0 for a null or dead handle.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_hold_back(
    airplay: *mut AscAirPlay,
    hold_back_ms: f64,
) -> f64 {
    let hold_back = if hold_back_ms.is_finite() {
        Duration::from_secs_f64(hold_back_ms.clamp(0.0, millis(MAX_DELAY)) / 1000.0)
    } else {
        Duration::ZERO
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, 0.0, |airplay| {
            if hold_back != airplay.hold_back {
                airplay.hold_back = hold_back;
                let mut wanted = Vec::new();
                for (id, added) in &airplay.added {
                    added.set_delay(&airplay.sender, (hold_back + added.offset).min(MAX_DELAY));
                    wanted.push((id.clone(), hold_back + added.offset));
                }
                for (id, delay) in wanted {
                    airplay.trace_capped_delay(&id, delay);
                }
            }
            millis(hold_back)
        })
    }
}

/// Gives the speaker added under `id` a delay of its own on top of the
/// hold-back, `offset_ms` clamped to 0 to [`AIRPLAY_MAX_DELAY_MS`], the sum
/// capped there too: the host's E − e_s, so a receiver that reports less
/// latency than the largest waits for it ([engine-spec] S283). A value not
/// finite counts as 0. Returns the offset applied, in ms; -1 when the
/// handle or `id` is null or no speaker was added under `id`.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_speaker_offset(
    airplay: *mut AscAirPlay,
    id: *const c_char,
    offset_ms: f64,
) -> f64 {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return -1.0;
    };
    let offset = if offset_ms.is_finite() {
        Duration::from_secs_f64(offset_ms.clamp(0.0, millis(MAX_DELAY)) / 1000.0)
    } else {
        Duration::ZERO
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, -1.0, |airplay| {
            let hold_back = airplay.hold_back;
            let Some(added) = airplay.added.get_mut(id) else {
                return -1.0;
            };
            if offset != added.offset {
                added.offset = offset;
                added.set_delay(&airplay.sender, (hold_back + offset).min(MAX_DELAY));
                airplay.trace_capped_delay(id, hold_back + offset);
            }
            millis(offset)
        })
    }
}

/// Sets the stream's base latency Lf, clamped to 4410 to 88 200 frames
/// (P98, P202). While no speaker sounds it applies at once and a timeline
/// event reports the new L; later it is held ([`AIRPLAY_EVENT_LATENCY_HELD`])
/// until the stream has no speaker or the timeline restarts (P201). A null
/// or dead handle does nothing.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_latency(airplay: *mut AscAirPlay, frames: u32) {
    let frames = frames.clamp(MIN_LATENCY_FRAMES, MAX_LATENCY_FRAMES);
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe { live(airplay, (), |airplay| airplay.sender.set_latency(frames)) }
}

/// True once a speaker of the stream reached its first-sound time, so an Lf
/// set now is held (P201); false for a null or dead handle.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_sounding(airplay: *const AscAirPlay) -> bool {
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now; the call only reads it.
    unsafe {
        live(airplay.cast_mut(), false, |airplay| {
            airplay.sender.sounding()
        })
    }
}

/// Hands the lasting-sound policy the source's peak since the last call
/// (`asc_ring_take_demand_peak`), measured now; a speaker it lets go or
/// takes back comes as an event (S481 to S483). NULL does nothing.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_feed_demand(airplay: *mut AscAirPlay, peak: f32) {
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, (), |airplay| {
            airplay.pump();
            airplay.feed_demand(peak, Instant::now());
        });
    }
}

/// Tells the speaker policy the Mac goes to sleep (true) or woke (false):
/// a receiver's close around the wake is the sleep's loss and retried
/// (S412, S482). NULL does nothing.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_asleep(airplay: *mut AscAirPlay, asleep: bool) {
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, (), |airplay| {
            let now = airplay.demand_now(Instant::now());
            airplay.on_demand.set_asleep(asleep, now);
        });
    }
}

/// Releases the speakers after `minutes` with nothing playing, or never
/// with 0 (S483); turned off, released speakers come back as events.
/// NULL does nothing.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_release_minutes(airplay: *mut AscAirPlay, minutes: u32) {
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, (), |airplay| {
            let now = airplay.demand_now(Instant::now());
            let actions = airplay
                .on_demand
                .set_release((minutes > 0).then_some(minutes), now);
            airplay.carry_out(actions);
        });
    }
}

/// A speaker the host runs itself, the Cast speaker that is on, started
/// from the user's switch or a take-back: the policy holds it under `id`,
/// its let-go and take-back come as events with that `id` (S482, S483).
/// NULL or a null `id` does nothing.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_demand_switched_on(
    airplay: *mut AscAirPlay,
    id: *const c_char,
) {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return;
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe { live(airplay, (), |airplay| airplay.demand_switched_on(id)) }
}

/// The host's own speaker `id` was found in use or in standby (C152): it
/// waits for fresh lasting sound or the user's switch (S482). NULL or a
/// null `id` does nothing.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_demand_taken(airplay: *mut AscAirPlay, id: *const c_char) {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return;
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, (), |airplay| {
            let now = airplay.demand_now(Instant::now());
            airplay.on_demand.taken(&id.to_owned(), now);
        })
    }
}

/// [`asc_airplay_demand_taken`] for a speaker that ended on an outage while
/// Quiet (C141), which any lasting sound starts again (S482).
///
/// # Safety
///
/// As [`asc_airplay_demand_taken`]'s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_demand_quiet_end(airplay: *mut AscAirPlay, id: *const c_char) {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return;
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, (), |airplay| {
            airplay.on_demand.quiet_end(&id.to_owned());
        })
    }
}

/// A browse found the host's own speaker `from` under its own ID `to`
/// (C18): the policy keeps its state there (S482). NULL or a null ID does
/// nothing.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `from` and `to` are null or NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_demand_identified(
    airplay: *mut AscAirPlay,
    from: *const c_char,
    to: *const c_char,
) {
    // SAFETY: by the caller's contract null or NUL-terminated strings.
    let (Some(from), Some(to)) = (unsafe { host_text(from) }, unsafe { host_text(to) }) else {
        return;
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, (), |airplay| {
            airplay
                .on_demand
                .identified(&from.to_owned(), to.to_owned());
            for (_, event) in &mut airplay.events {
                if let Pending::Demand(at, _) = event
                    && at == from
                {
                    *at = to.to_owned();
                }
            }
        })
    }
}

/// The host switched speaker `id` off, or passed over its take-back: the
/// policy lets it go and a take-back whose add never came ends, so its next
/// add is the user's own (S482, P249). NULL or a null `id` does nothing.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_switched_off(airplay: *mut AscAirPlay, id: *const c_char) {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return;
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, (), |airplay| {
            airplay.taking_back.remove(id);
            airplay.on_demand.switched_off(&id.to_owned());
            airplay.remote.forget(id);
            airplay
                .events
                .retain(|(_, event)| !matches!(event, Pending::Demand(at, false) if at == id));
        })
    }
}

/// Whether the lasting-sound policy is Playing by sound that has lasted
/// since the last wake (S481), for the Cast sender's outages (C141); false
/// while asleep and for NULL.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_demand_playing(airplay: *const AscAirPlay) -> bool {
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now; the call only reads it.
    unsafe {
        live(airplay.cast_mut(), false, |airplay| {
            airplay.on_demand.playing_since_wake()
        })
    }
}

/// The stream's Lf in frames from every speaker's reported latency R_s
/// (P200, P202): `reported_us` holds `count` values in microseconds, a
/// negative one counting as 0. A null array, a count of 0 or a count no
/// array can hold gives 4410.
///
/// # Safety
///
/// `reported_us` is null or points to `count` readable values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_session_latency_frames(
    reported_us: *const i64,
    count: usize,
) -> u32 {
    // SAFETY: by the caller's contract null or `count` readable values.
    let Some(values) = (unsafe { host_slice(reported_us, count) }) else {
        return MIN_LATENCY_FRAMES;
    };
    session_latency_frames(values.iter().map(|&us| u64::try_from(us).unwrap_or(0)))
}

/// The base latency L in milliseconds (P98, P113): a local output lines up
/// with the speakers at L plus its own delay (P114). 0 for a null or dead
/// handle.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_latency_ms(airplay: *const AscAirPlay) -> f64 {
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now; the call only reads it.
    unsafe {
        live(airplay.cast_mut(), 0.0, |airplay| {
            millis(airplay.sender.latency())
        })
    }
}

/// The user paused playback on purpose (P213): a remote's Pause, a media
/// key or the app's pause button, never silence. Every speaker gets a FLUSH
/// so its buffer drops at once and no audio goes out until
/// [`asc_airplay_resume`]; the sessions stay up.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_pause(airplay: *mut AscAirPlay) {
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe { live(airplay, (), |airplay| airplay.sender.pause()) }
}

/// The user resumed after [`asc_airplay_pause`] (P213): every speaker goes
/// on from its flush point, in step, with the audio written from now on.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_resume(airplay: *mut AscAirPlay) {
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe { live(airplay, (), |airplay| airplay.sender.resume()) }
}

/// A speaker's counters (P144), as [`asc_airplay_speaker_counters`] copies
/// them: one session's, or a stereo pair's or home theater group's summed
/// over its members. They keep counting across the speaker's reconnects.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AscAirPlayCounters {
    pub packets_sent: u64,
    pub resend_requests: u64,
    pub packets_resent: u64,
    /// Requested packets not resent: no longer held, or resent three times.
    pub not_held: u64,
    pub timing_replies: u64,
    /// Packets sent more than 5 ms after their time.
    pub late_packets: u64,
    pub silent_frames: u64,
    /// The stream's count, since every session plays the one input.
    pub input_frames_dropped: u64,
    /// Datagrams dropped on the control and timing sockets because they
    /// came from another address (P86, P91).
    pub foreign_datagrams: u64,
    /// How many sessions' counters were summed: 1 for a speaker, the member
    /// count for a target.
    pub sessions: u32,
    /// Second copies of resends sent (P252).
    pub second_copies_sent: u64,
    /// Second copies of resends skipped: too late, or the list was full.
    pub second_copies_skipped: u64,
}

/// The stream's counters (P144), as [`asc_airplay_stream_counters`] copies
/// them.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AscAirPlayStreamCounters {
    /// The current input rate estimate R̂ (P101).
    pub rate_hz: f64,
    /// Packets cut and encoded, one per packet of the timeline.
    pub packets_encoded: u64,
    /// Silent frames inserted where the input hadn't arrived in time.
    pub silent_frames: u64,
    pub input_frames_dropped: u64,
}

impl AscAirPlayCounters {
    fn add(&mut self, counters: &SpeakerCounters) {
        self.packets_sent += counters.packets_sent();
        self.resend_requests += counters.resend_requests();
        self.packets_resent += counters.packets_resent();
        self.not_held += counters.not_held();
        self.timing_replies += counters.timing_replies();
        self.late_packets += counters.late_packets();
        self.silent_frames += counters.silent_frames();
        self.input_frames_dropped = counters.input_frames_dropped();
        self.foreign_datagrams += counters.foreign_datagrams();
        self.sessions += 1;
        self.second_copies_sent += counters.second_copies_sent();
        self.second_copies_skipped += counters.second_copies_skipped();
    }
}

impl AscAirPlay {
    /// Gives the sender what is playing, as of `now`, and keeps it.
    fn give_now_playing(&mut self, now_playing: NowPlaying, now: Instant) -> bool {
        if self.sender.set_now_playing(now_playing.clone()).is_err() {
            return false;
        }
        self.now_playing = now_playing;
        self.now_playing_at = now;
        true
    }

    /// The counters of the speaker added under `id`, or of `id` alone when
    /// it is a member of an added target; `None` when it is neither.
    fn counters(&self, id: &str) -> Option<AscAirPlayCounters> {
        let mut total = AscAirPlayCounters::default();
        if let Some(added) = self.added.get(id) {
            for (_, counters) in &added.counters {
                total.add(counters);
            }
            return Some(total);
        }
        let (_, member) = self
            .added
            .values()
            .flat_map(|added| &added.counters)
            .find(|(member, _)| member == id)?;
        total.add(member);
        Some(total)
    }
}

/// Copies into `out` the counters of the speaker added under `id`: a stereo
/// pair's or home theater group's summed over its members, or one member's
/// when `id` names a member of an added target. Reads atomics only, never
/// blocking the sender. False, with `out` zeroed, when the handle or `id` is
/// null, the handle is dead, or nothing was added under `id`; false and
/// nothing written when `out` is null.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string; `out` is null or
/// points to a writable `AscAirPlayCounters`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_speaker_counters(
    airplay: *const AscAirPlay,
    id: *const c_char,
    out: *mut AscAirPlayCounters,
) -> bool {
    if out.is_null() {
        return false;
    }
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let found = match unsafe { host_text(id) } {
        // SAFETY: by the caller's contract null or a live handle that no
        // other call uses now; the call only reads it.
        Some(id) => unsafe { live(airplay.cast_mut(), None, |airplay| airplay.counters(id)) },
        None => None,
    };
    // SAFETY: non-null, and by the caller's contract writable.
    unsafe { out.write(found.unwrap_or_default()) };
    found.is_some()
}

/// Copies the stream's counters into `out`. False, with `out` zeroed, for a
/// null or dead handle; false and nothing written when `out` is null.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `out` is null or points to a writable
/// `AscAirPlayStreamCounters`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_stream_counters(
    airplay: *const AscAirPlay,
    out: *mut AscAirPlayStreamCounters,
) -> bool {
    if out.is_null() {
        return false;
    }
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now; the call only reads it.
    let found = unsafe {
        live(airplay.cast_mut(), None, |airplay| {
            let stream = airplay.sender.stream_counters();
            Some(AscAirPlayStreamCounters {
                rate_hz: stream.rate(),
                packets_encoded: stream.packets_encoded(),
                silent_frames: stream.silent_frames(),
                input_frames_dropped: stream.input_frames_dropped(),
            })
        })
    };
    // SAFETY: non-null, and by the caller's contract writable.
    unsafe { out.write(found.unwrap_or_default()) };
    found.is_some()
}

/// Sets what is playing, for the receivers that show it (P123 to P127): the
/// track's title, artist and album as UTF-8 text, and its artwork as two
/// JPEGs of at most 512 KiB each (P125): `large` for AirPlay 2 sessions and
/// `small` for AirPlay 1 sessions and after a refusal (P185). Every speaker
/// that lists the type gets it now, and every speaker that starts or
/// restarts later gets it too. A null text is an empty one, and three null
/// texts send no track information; one image alone serves both paths, and
/// none (null or a length of 0) sends no artwork. Returns false, changing
/// nothing, for a null or dead handle, a text that isn't UTF-8, a null image
/// with a length, or an image the sender refuses (not a JPEG, or too large).
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; each text is null or a NUL-terminated string; `large` is null
/// or points to `large_len` bytes, and `small` to `small_len`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn asc_airplay_set_now_playing(
    airplay: *mut AscAirPlay,
    title: *const c_char,
    artist: *const c_char,
    album: *const c_char,
    large: *const u8,
    large_len: usize,
    small: *const u8,
    small_len: usize,
) -> bool {
    let mut texts = [None; 3];
    for (text, pointer) in texts.iter_mut().zip([title, artist, album]) {
        if pointer.is_null() {
            continue;
        }
        // SAFETY: non-null, and by the caller's contract NUL-terminated.
        let Some(value) = (unsafe { host_text(pointer) }) else {
            return false;
        };
        *text = Some(value);
    }
    // SAFETY: by the caller's contract null or `large_len` and `small_len`
    // bytes.
    let (Some(large), Some(small)) = (unsafe { host_slice(large, large_len) }, unsafe {
        host_slice(small, small_len)
    }) else {
        return false;
    };
    let [title, artist, album] = texts;
    let track = (title.is_some() || artist.is_some() || album.is_some()).then(|| TrackInfo {
        title: title.unwrap_or_default().to_owned(),
        artist: artist.unwrap_or_default().to_owned(),
        album: album.unwrap_or_default().to_owned(),
    });
    let artwork = match (large.is_empty(), small.is_empty()) {
        (true, true) => None,
        (false, true) => Some(Artwork::single(large.to_vec())),
        (true, false) => Some(Artwork::single(small.to_vec())),
        (false, false) => Some(Artwork {
            large: large.to_vec(),
            small: small.to_vec(),
        }),
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            let now = Instant::now();
            let progress = if track == airplay.now_playing.track {
                let since = now.saturating_duration_since(airplay.now_playing_at);
                airplay
                    .now_playing
                    .progress
                    .map(|progress| moved_on(progress, since))
            } else {
                None
            };
            let now_playing = NowPlaying {
                track,
                artwork,
                progress,
            };
            airplay.give_now_playing(now_playing, now)
        })
    }
}

/// Sets how far into the track the audio arriving now is, and how long the
/// track is, in ms, for the receivers that show progress (P126). It goes out
/// with the track and artwork set last ([`asc_airplay_set_now_playing`]),
/// now and to every speaker that starts or restarts later. A length that
/// isn't positive and finite sends none; so does another track, until this
/// is called again, while the same track set again keeps it. An elapsed
/// time outside 0 to the length is taken as its nearest end. Returns false,
/// changing nothing, for a null or dead handle.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_progress(
    airplay: *mut AscAirPlay,
    elapsed_ms: f64,
    length_ms: f64,
) -> bool {
    let progress = host_progress(elapsed_ms, length_ms);
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            let now_playing = NowPlaying {
                progress,
                ..airplay.now_playing.clone()
            };
            airplay.give_now_playing(now_playing, Instant::now())
        })
    }
}

/// Tells which app the host's now-playing control follows, by a name for
/// the debug log (UTF-8), and whether it plays (`AIRPLAY_PLAYBACK_*`), so a
/// speaker remote's Play or Pause goes as play-pause only when that changes
/// something (S274). A null or empty `app` is no app to control: transport
/// commands then do nothing. An unknown `playback` counts as no reading.
/// False, changing nothing, for a null or dead handle or an `app` that
/// isn't UTF-8.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `app` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_playback(
    airplay: *mut AscAirPlay,
    app: *const c_char,
    playback: i32,
) -> bool {
    let app = if app.is_null() {
        None
    } else {
        // SAFETY: by the caller's contract a NUL-terminated string.
        match unsafe { host_text(app) } {
            Some(app) => Some(app.to_owned()),
            None => return false,
        }
    };
    let playback = match playback {
        AIRPLAY_PLAYBACK_PLAYING => Playback::Playing,
        AIRPLAY_PLAYBACK_PAUSED => Playback::Paused,
        _ => Playback::Unknown,
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            airplay.playback = app.filter(|app| !app.is_empty()).map(|app| (app, playback));
            true
        })
    }
}

/// Progress from the host's milliseconds (P126); none without a length.
fn host_progress(elapsed_ms: f64, length_ms: f64) -> Option<Progress> {
    if !(length_ms.is_finite() && length_ms > 0.0) {
        return None;
    }
    let length = Duration::try_from_secs_f64(length_ms / 1000.0).ok()?;
    let elapsed = if elapsed_ms.is_finite() {
        Duration::from_secs_f64(elapsed_ms.clamp(0.0, length_ms) / 1000.0).min(length)
    } else {
        Duration::ZERO
    };
    Some(Progress { elapsed, length })
}

/// `progress` as it stands `since` later: the receiver's bar runs on with
/// the stream whether the player plays or not, so a resend runs on with it,
/// up to the track's end.
fn moved_on(progress: Progress, since: Duration) -> Progress {
    Progress {
        elapsed: progress.elapsed.saturating_add(since).min(progress.length),
        length: progress.length,
    }
}

/// Opens the pairing store kept in the file at `path` (see
/// [`crate::airplay_pairings`]) in place of the one in memory, whose
/// pairings it drops; meant for once, before discovery starts. Listed
/// receivers are reported again, as changed, with their availability under
/// the new store. A store whose last write failed, left by a handle
/// destroyed this run, is taken back instead of reading the file (S224);
/// for a file its first open ignored, that code is returned again.
/// Otherwise returns how many receivers it holds credentials for, or
/// [`AIRPLAY_PAIRINGS_IGNORED`], [`AIRPLAY_PAIRINGS_NEWER`] or
/// [`AIRPLAY_PAIRINGS_UNREADABLE`] for a file it ignored (the store is then
/// empty), or [`AIRPLAY_PAIRINGS_FAILED`] for a null or dead handle or a
/// null or non-UTF-8 `path`, leaving the store as it was.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `path` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_open_pairings(
    airplay: *mut AscAirPlay,
    path: *const c_char,
) -> i32 {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(path) = (unsafe { host_text(path) }) else {
        return AIRPLAY_PAIRINGS_FAILED;
    };
    if path.is_empty() {
        return AIRPLAY_PAIRINGS_FAILED;
    }
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, AIRPLAY_PAIRINGS_FAILED, |airplay| {
            airplay.pump();
            let path = PathBuf::from(path);
            let (kept, open) = take_kept(&KEPT_PAIRINGS, &path);
            let (store, opened) = kept.unwrap_or_else(|| {
                let (store, loaded) = PairingStore::open(path);
                (store, loaded_code(&loaded))
            });
            airplay.pairings_opened = opened;
            airplay.pairings_open = open;
            let code = opened_code(opened, store.len());
            airplay.store = store;
            let mut ids: Vec<String> = airplay.listed.keys().cloned().collect();
            ids.sort();
            for id in ids {
                airplay.relist(&id);
            }
            code
        })
    }
}

/// Opens the AirPlay 2 identity kept in the file at `path` (see
/// [`crate::airplay2_identity`]): the device ID the AirPlay 2 path sends
/// (P5, P43), made and written once when the file is missing, and the
/// HomeKit credentials of the receivers it paired with (P152), which later
/// sessions verify with; credentials a pairing gives from then on are
/// written to it; an identity whose last write failed comes back as
/// [`asc_airplay_open_pairings`] says for such a store. Meant for once, before
/// discovery starts. With the hidden
/// AirPlay 2 switch off it reads and writes nothing and returns 0, and only
/// [`asc_airplay_forget_pairing`] opens the file, to drop the receiver from
/// it. Returns how many receivers it holds credentials for, or
/// [`AIRPLAY_PAIRINGS_IGNORED`], [`AIRPLAY_PAIRINGS_NEWER`] or
/// [`AIRPLAY_PAIRINGS_UNREADABLE`] for a file it ignored, or
/// [`AIRPLAY_PAIRINGS_FAILED`] for a null or dead handle or a null, empty
/// or non-UTF-8 `path`, leaving the identity as it was.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `path` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_open_airplay2_identity(
    airplay: *mut AscAirPlay,
    path: *const c_char,
) -> i32 {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(path) = (unsafe { host_text(path) }) else {
        return AIRPLAY_PAIRINGS_FAILED;
    };
    if path.is_empty() {
        return AIRPLAY_PAIRINGS_FAILED;
    }
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, AIRPLAY_PAIRINGS_FAILED, |airplay| {
            if !airplay.airplay2 {
                airplay.closed_identity = Some(PathBuf::from(path));
                return 0;
            }
            airplay.pump();
            let path = PathBuf::from(path);
            airplay.timing = TimingStore::open(path.with_file_name(airplay2_timing::FILE_NAME));
            let (kept, open) = take_kept(&KEPT_IDENTITIES, &path);
            let (identity, opened) = kept.unwrap_or_else(|| {
                let (identity, loaded) = IdentityStore::open(path);
                (identity, loaded_code(&loaded))
            });
            airplay.sender.set_airplay2_device_id(identity.device_id());
            airplay.identity_opened = opened;
            airplay.identity_open = open;
            let code = opened_code(opened, identity.paired());
            airplay.identity = identity;
            code
        })
    }
}

/// Drops the receiver `id` from the AirPlay 2 identity file at `path` and
/// the timing file beside it, which stay closed while the AirPlay 2 switch
/// is off: credentials left there would verify with no PIN once it is on
/// again. Only a file this build reads is written
/// ([`crate::airplay2_identity::forget_in_file`]). Returns whether the
/// file held its credentials, and whether it was written.
fn forget_in_closed_files(path: &Path, id: &str) -> (bool, io::Result<()>) {
    let _ = TimingStore::open(path.with_file_name(airplay2_timing::FILE_NAME)).forget(id);
    crate::airplay2_identity::forget_in_file(path, id)
}

/// The `AIRPLAY_FILE_*` code for how private a file was found.
fn access_code(access: Access) -> i32 {
    match access {
        Access::Private => AIRPLAY_FILE_PRIVATE,
        Access::Tightened => AIRPLAY_FILE_TIGHTENED,
        Access::StillOpen => AIRPLAY_FILE_STILL_OPEN,
        Access::Unread => AIRPLAY_FILE_UNREAD,
    }
}

/// How private [`asc_airplay_open_pairings`] found the pairings file (S224),
/// for the host's log: [`AIRPLAY_FILE_PRIVATE`] also when there was no
/// file, or none was opened; [`AIRPLAY_FILE_UNREAD`] for a file it didn't
/// read, or a null or dead handle.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_pairings_access(airplay: *const AscAirPlay) -> i32 {
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now; the call only reads it.
    unsafe {
        live(airplay.cast_mut(), AIRPLAY_FILE_UNREAD, |airplay| {
            access_code(airplay.store.access())
        })
    }
}

/// How private [`asc_airplay_open_airplay2_identity`] found the AirPlay 2
/// identity file (S224), for the host's log: [`AIRPLAY_FILE_PRIVATE`] also
/// when there was no file, or none was opened; [`AIRPLAY_FILE_UNREAD`] for a
/// file it didn't read, with the hidden AirPlay 2 switch off, or for a null
/// or dead handle.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_airplay2_identity_access(airplay: *const AscAirPlay) -> i32 {
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now; the call only reads it.
    unsafe {
        live(airplay.cast_mut(), AIRPLAY_FILE_UNREAD, |airplay| {
            if airplay.airplay2 {
                access_code(airplay.identity.access())
            } else {
                AIRPLAY_FILE_UNREAD
            }
        })
    }
}

/// Starts a PIN pairing with the receiver discovery lists under `id`,
/// meant for one listed as [`AIRPLAY_NEEDS_PIN`] that the user turned on
/// (P46 to P54): it is asked to show a PIN, and
/// [`AIRPLAY_EVENT_PIN_NEEDED`] follows, or the pairing's failure. The
/// pairing uses the password handed over for the receiver, if any. A
/// pairing already running for it is replaced: that one is cancelled. A
/// new pairing starts only once the one cancelled before it has ended, and
/// nothing that one reports reaches the host or ends the new one; when that
/// one ended paired after all, the new one never starts and
/// [`AIRPLAY_EVENT_PAIRED`] follows instead, with no PIN asked. Playing
/// speakers are not touched. False, starting nothing, when the handle or
/// `id` is null or `id` isn't a listed receiver.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_start_pairing(
    airplay: *mut AscAirPlay,
    id: *const c_char,
) -> bool {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return false;
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            airplay.pump();
            let Some(info) = airplay.listed.get(id) else {
                return false;
            };
            let device = info.device.clone();
            let key = device.key.clone();
            if let Some(next) = airplay.ending.get_mut(id) {
                // A pairing cancelled before hasn't ended yet: this one
                // starts once it has.
                *next = Some(device);
            } else if let Some(running) = airplay.pairing.get(id).cloned() {
                // Replaced: the one running is cancelled, and this one
                // starts once it has ended.
                airplay.sender.cancel_pairing(&running);
                airplay.ending.insert(id.to_owned(), Some(device));
            } else {
                airplay.start_pairing_now(id, device);
            }
            airplay.pairing.insert(id.to_owned(), key);
            true
        })
    }
}

/// Hands the PIN the user typed to the pairing with the receiver `id`
/// (P50, P51); its outcome comes as an event. False, sending nothing, when
/// the handle, `id` or `pin` is null, no pairing runs for `id`, or `pin`
/// isn't ASCII digits only. A PIN while the pairing doesn't wait for one is
/// ignored. A receiver that left discovery since its pairing started still
/// takes it. The PIN is never kept or logged.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` and `pin` are null or NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_submit_pin(
    airplay: *mut AscAirPlay,
    id: *const c_char,
    pin: *const c_char,
) -> bool {
    // SAFETY: by the caller's contract null or NUL-terminated strings.
    let (Some(id), Some(pin)) = (unsafe { host_text(id) }, unsafe { host_text(pin) }) else {
        return false;
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            airplay.pump();
            let Some(key) = airplay.pairing.get(id) else {
                return false;
            };
            airplay.sender.submit_pin(key, pin).is_ok()
        })
    }
}

/// Stops the pairing with the receiver `id`, if one runs, also when the
/// receiver left discovery since; nothing is reported for it any more.
/// Credentials it still gets before it stops are stored all the same.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_cancel_pairing(airplay: *mut AscAirPlay, id: *const c_char) {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return;
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, (), |airplay| {
            airplay.pump();
            let Some(key) = airplay.pairing.remove(id) else {
                return;
            };
            match airplay.ending.get_mut(id) {
                // It still waits for the pairing cancelled before it, so
                // it never started and now never will.
                Some(next) => *next = None,
                None => {
                    airplay.sender.cancel_pairing(&key);
                    airplay.ending.insert(id.to_owned(), None);
                }
            }
        })
    }
}

/// Hands over the password of the receiver `id` (P39), for its next
/// sessions ([`asc_airplay_add_speaker`] adds or restarts one) and pairings
/// until the handle is destroyed; null or "" forgets it. It is kept in
/// memory only, wiped when replaced, forgotten or dropped, never stored or
/// logged, and forgotten when the receiver turns it down. False when the
/// handle or `id` is null, or `password` isn't UTF-8, which keeps the
/// stored one.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` and `password` are null or NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_set_password(
    airplay: *mut AscAirPlay,
    id: *const c_char,
    password: *const c_char,
) -> bool {
    // SAFETY: by the caller's contract null or NUL-terminated strings.
    let (Some(id), text) = (unsafe { host_text(id) }, unsafe { host_text(password) }) else {
        return false;
    };
    if text.is_none() && !password.is_null() {
        return false;
    }
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            match text.filter(|password| !password.is_empty()) {
                Some(password) => {
                    airplay
                        .passwords
                        .insert(id.to_owned(), Secret::from(password));
                }
                None => {
                    airplay.passwords.remove(id);
                }
            }
            true
        })
    }
}

/// Marks the stored credentials of the receiver `id` as turned down by an
/// answer this run (P154), as a handle that stopped working had them: it
/// is listed as needing a PIN until a new pairing replaces them or a
/// session proves them. Returns whether credentials are stored for it;
/// false when the handle or `id` is null, which marks nothing.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_credentials_turned_down(
    airplay: *mut AscAirPlay,
    id: *const c_char,
) -> bool {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return false;
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, false, |airplay| {
            if !airplay.store.contains(id) && airplay.identity.get(id).is_none() {
                return false;
            }
            airplay.credentials_turned_down.insert(id.to_owned());
            airplay.relist(id);
            true
        })
    }
}

/// Forgets the stored credentials of the receiver `id`, AirPlay 1 and
/// AirPlay 2, and writes their files (the pairings file is removed once
/// nothing is paired); the receiver is reported again as needing a PIN when
/// listed. A session running with them goes on
/// until it ends. Returns an `AIRPLAY_FORGET_*` code: whether it was
/// paired, and whether its files were written.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading
/// contract; `id` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_forget_pairing(
    airplay: *mut AscAirPlay,
    id: *const c_char,
) -> i32 {
    // SAFETY: by the caller's contract null or a NUL-terminated string.
    let Some(id) = (unsafe { host_text(id) }) else {
        return AIRPLAY_FORGET_NOT_PAIRED;
    };
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, AIRPLAY_FORGET_NOT_PAIRED, |airplay| {
            airplay.pump();
            let (homekit, saved) = airplay.forget_homekit(id);
            airplay.credentials_turned_down.remove(id);
            let paired = airplay.store.contains(id) || homekit;
            if airplay.ending.contains_key(id) {
                airplay.forgotten_while_ending.insert(id.to_owned());
            }
            airplay.forgotten_since_add.insert(id.to_owned());
            // Also when it isn't paired, so a copy kept aside that holds it
            // goes; forgotten for this handle even when the file can't be
            // written.
            let removed = airplay.store.remove(id);
            if paired {
                airplay.relist(id);
            }
            match (paired, saved.and(removed)) {
                (false, _) => AIRPLAY_FORGET_NOT_PAIRED,
                (true, Ok(_)) => AIRPLAY_FORGET_FORGOTTEN,
                (true, Err(_)) => AIRPLAY_FORGET_UNWRITTEN,
            }
        })
    }
}

/// The sender's audio input, for the capture thread: the first call hands
/// it over, every later one returns null, as does a null handle. Its
/// memory is allocated here; it starts without a rate, so its writes are
/// dropped until [`asc_airplay_input_set_rate`] gives it one.
///
/// # Safety
///
/// `airplay` is null or a live handle, called under the threading contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_take_input(airplay: *mut AscAirPlay) -> *mut AscAirPlayInput {
    // SAFETY: by the caller's contract null or a live handle that no other
    // call uses now.
    unsafe {
        live(airplay, ptr::null_mut(), |airplay| {
            let Ok(resampler) = Resampler::new(SAMPLE_RATE, SAMPLE_RATE) else {
                return ptr::null_mut();
            };
            let Some(writer) = airplay.input.take() else {
                return ptr::null_mut();
            };
            Box::into_raw(Box::new(AscAirPlayInput {
                feed: Feed {
                    writer,
                    resampler,
                    resampled: vec![0.0; INPUT_CHUNK_FRAMES * 2].into_boxed_slice(),
                    fade: InputFade::new(SAMPLE_RATE, INPUT_CHUNK_FRAMES),
                    applied: 0,
                    ready: false,
                },
                requested: AtomicU64::new(0),
                closing: AtomicBool::new(false),
                death: airplay.death.clone(),
            }))
        })
    }
}

/// Any thread: the rate in Hz of the audio the capture writes from now on,
/// rounded to whole hertz. The next write takes it in and starts the
/// resampler afresh, with a fade-in from silence over F capture-rate frames
/// (S189), so a host calls it at each capture start, even at an
/// unchanged rate. False, changing nothing, for a null handle or a rate
/// outside 8000 to 384 000 Hz. Real-time safe.
///
/// # Safety
///
/// `input` is null or a live input handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_input_set_rate(
    input: *mut AscAirPlayInput,
    rate: f64,
) -> bool {
    if input.is_null() || !rate.is_finite() {
        return false;
    }
    let rate = rate.round();
    if !(0.0..=f64::from(u32::MAX)).contains(&rate) || !is_supported_rate(rate as u32) {
        return false;
    }
    // SAFETY: the handle is live; this call borrows only the atomics, which
    // writes read but never borrow mutably.
    let (requested, closing, death) =
        unsafe { (&(*input).requested, &(*input).closing, &(*input).death) };
    let set = panic::catch_unwind(|| {
        injected_panic();
        // A new capture: open again after a stop's fade-out (S189).
        closing.store(false, Ordering::Release);
        let mut old = requested.load(Ordering::Relaxed);
        loop {
            let new = ((old >> 32).wrapping_add(1) << 32) | u64::from(rate as u32);
            match requested.compare_exchange_weak(old, new, Ordering::Release, Ordering::Relaxed) {
                Ok(_) => return true,
                Err(current) => old = current,
            }
        }
    });
    set.unwrap_or_else(|_| {
        death.panicked();
        false
    })
}

/// Capture thread: hands `frames` interleaved stereo frames at the rate
/// last set to the sender, resampled to 44.1 kHz, as audio that arrived
/// now (P73, P96). Returns the 44.1 kHz frames handed over, 0 before a
/// rate is set; the sender drops those that come too late or don't fit
/// (P112). Never allocates, locks, blocks or logs (P6); it reads the
/// monotonic clock once. Real-time safe. 0 once a write panicked (only a
/// panic itself allocates; see the module's Panics).
///
/// # Safety
///
/// `input` is null or a live input handle, written by one thread at a
/// time; `samples` is null or points to `frames` × 2 aligned floats that
/// nothing writes during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_input_write(
    input: *mut AscAirPlayInput,
    samples: *const f32,
    frames: usize,
) -> usize {
    if input.is_null() {
        return 0;
    }
    let Some(count) = stereo_samples(frames) else {
        return 0;
    };
    // SAFETY: by the caller's contract `samples` is null or holds `count`
    // floats that nothing writes during the call.
    let Some(block) = (unsafe { host_slice(samples, count) }) else {
        return 0;
    };
    // SAFETY: the handle is live; writes run on one thread at a time and
    // borrow only the `feed` field, which rate requests never touch.
    let (requested, closing, death) =
        unsafe { (&(*input).requested, &(*input).closing, &(*input).death) };
    if death.dead.load(Ordering::Acquire) {
        return 0;
    }
    let requested = requested.load(Ordering::Acquire);
    let closing = closing.load(Ordering::Acquire);
    // SAFETY: as above.
    let feed = unsafe { &mut (*input).feed };
    let written = panic::catch_unwind(AssertUnwindSafe(|| {
        injected_panic();
        feed.write(block, requested, closing)
    }));
    written.unwrap_or_else(|_| {
        death.panicked();
        0
    })
}

/// Capture thread, after a block went to both `writer`'s ring and this
/// input: announces on the ring, once, the speakers' newest timeline move
/// (P200), at the ring frame and in ring frames at the capture rate, so the
/// local outputs start it on the speakers' frame (S281). Returns whether it
/// announced one. Never allocates, locks, blocks or logs. Real-time safe.
///
/// # Safety
///
/// `input` is null or a live input handle and `writer` null or a live
/// writer handle, both used by this thread only during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_input_forward_move(
    input: *mut AscAirPlayInput,
    writer: *mut AscRingWriter,
) -> bool {
    // SAFETY: by the caller's contract `writer` is null or live and used
    // only by this thread now.
    let Some(writer) = (unsafe { writer.as_mut() }) else {
        return false;
    };
    if input.is_null() {
        return false;
    }
    // SAFETY: the handle is live; like writes, this borrows only `death` and
    // the `feed` field, on the one thread that writes.
    let (death, feed) = unsafe { (&(*input).death, &mut (*input).feed) };
    if !feed.ready || death.dead.load(Ordering::Acquire) {
        return false;
    }
    let Some(moved) = feed.writer.take_move() else {
        return false;
    };
    let ahead = moved.position as i64 - feed.writer.position() as i64;
    let end = writer.writer.ring().frames_written();
    let rate = feed.applied as u32;
    let mapped = RingMove::after(end, ahead, moved.frames, SAMPLE_RATE, rate);
    writer.writer.announce_move(mapped);
    true
}

/// Any thread, at a session stop: asks the input to fade out over the next
/// F capture-rate frames written and to hand zeros after them, until the
/// next [`asc_airplay_input_set_rate`] fades it in again (S186, S189). Does
/// nothing for a null handle. Real-time safe.
///
/// # Safety
///
/// `input` is null or a live input handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_input_request_fade_out(input: *mut AscAirPlayInput) {
    if input.is_null() {
        return;
    }
    // SAFETY: the handle is live; this call borrows only an atomic, which
    // writes read but never borrow mutably.
    let closing = unsafe { &(*input).closing };
    closing.store(true, Ordering::Release);
}

/// Frees an input handle. Sets `*input` to null, so destroying through the
/// same pointer again does nothing.
///
/// # Safety
///
/// `input` is null or points to a pointer that is null or was returned by
/// [`asc_airplay_take_input`] and not destroyed yet; no other call on that
/// handle runs now or later.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asc_airplay_input_destroy(input: *mut *mut AscAirPlayInput) {
    if input.is_null() {
        return;
    }
    // SAFETY: by the caller's contract `input` points to a readable and
    // writable handle pointer.
    let handle = unsafe { input.replace(ptr::null_mut()) };
    if handle.is_null() {
        return;
    }
    // SAFETY: the pointer came from Box::into_raw in asc_airplay_take_input,
    // and by the caller's contract it is destroyed once, with no call in
    // progress.
    let freed = panic::catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(handle) })));
    // As in asc_airplay_destroy: the host's pointer is null either way.
    drop(freed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volume::row_level;
    use std::ffi::CStr;
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::{Duration, Instant};

    use std::io::{self, Read, Write};
    use std::net::{TcpListener, TcpStream, UdpSocket};
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    use audiosync_airplay::discovery::{BrowseEvent, Browser, DeviceId, ScopedAddr, ServiceRecord};
    use audiosync_airplay::homekit::HomeKitCredentials;
    use audiosync_airplay::latency::LatencySources;
    use audiosync_airplay::rtsp::{Message, Method, Parser, Response};
    use audiosync_airplay::volume::{MIN_DB, parse_reported};

    /// A browser that hands over a fixed list of events, one per poll.
    struct Script(Vec<BrowseEvent>);

    impl Browser for Script {
        fn poll_event(&mut self) -> Option<BrowseEvent> {
            (!self.0.is_empty()).then(|| self.0.remove(0))
        }
    }

    /// A browser that finds nothing and never dies.
    struct Quiet;

    impl Browser for Quiet {
        fn poll_event(&mut self) -> Option<BrowseEvent> {
            None
        }
    }

    fn quiet() -> Option<Box<dyn Browser + Send>> {
        Some(Box::new(Quiet))
    }

    /// No test browses the real network: a live `mdns-sd` daemon binds
    /// multicast DNS on every interface, and the system firewall then asks
    /// the user to allow the test program.
    fn assert_no_live_discovery() {
        assert_eq!(
            audiosync_airplay::discovery::mdns::daemons_started(),
            0,
            "a test started a live mDNS daemon"
        );
    }

    /// A RAOP record at a documentation address.
    /// At an address of its own: a later record takes a shared one (P18).
    fn raop(id: &str, name: &str, txt: &[&str]) -> ServiceRecord {
        let last = u8::from_str_radix(&id[10..], 16).expect("a device id");
        ServiceRecord {
            kind: ServiceKind::Raop,
            instance: format!("{id}@{name}"),
            host: format!("{}.local", name.replace(' ', "-")),
            port: 7000,
            txt: txt.iter().map(|s| s.as_bytes().to_vec()).collect(),
            addresses: vec![ScopedAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, last)))],
        }
    }

    const OPEN: &[&str] = &[
        "txtvers=1",
        "ch=2",
        "cn=0,1",
        "et=0",
        "sr=44100",
        "ss=16",
        "tp=UDP",
        "am=Speaker1,1",
    ];

    const APPLE_TV: &[&str] = &[
        "txtvers=1",
        "ch=2",
        "cn=0,1",
        "et=0,3,5",
        "sr=44100",
        "ss=16",
        "tp=UDP",
        "am=AppleTV3,2",
        "sf=0x8",
    ];

    const PASSWORD: &[&str] = &[
        "txtvers=1",
        "ch=2",
        "cn=0,1",
        "et=0",
        "sr=44100",
        "ss=16",
        "tp=UDP",
        "pw=true",
    ];

    const RSA_ONLY: &[&str] = &["txtvers=1", "cn=0,1", "et=1", "tp=UDP"];

    /// An `_airplay._tcp`-only device with an AirPlay 2 features bit.
    fn airplay2_only() -> ServiceRecord {
        ServiceRecord {
            kind: ServiceKind::AirPlay,
            instance: "Living Room".to_owned(),
            host: "living.local".to_owned(),
            port: 7000,
            txt: vec![
                b"deviceid=02:00:5E:00:53:05".to_vec(),
                b"features=0x0,0x40".to_vec(),
                b"model=AudioAccessory5,1".to_vec(),
            ],
            addresses: vec![ScopedAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 21)))],
        }
    }

    /// A receiver event with its strings copied out.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Seen {
        event: i32,
        id: String,
        name: String,
        model: String,
        availability: i32,
        unsupported: i32,
        flags: u32,
    }

    fn text(pointer: *const c_char) -> String {
        assert!(!pointer.is_null());
        // SAFETY: a string the handle owns until the next call on it.
        unsafe { CStr::from_ptr(pointer) }
            .to_str()
            .expect("UTF-8")
            .to_owned()
    }

    fn empty() -> AscAirPlayReceiver {
        AscAirPlayReceiver {
            event: 0,
            id: ptr::null(),
            name: ptr::null(),
            model: ptr::null(),
            availability: -1,
            unsupported: -1,
            flags: 0,
            target: ptr::null(),
            control: ptr::null(),
            missing: ptr::null(),
            product: -1,
            denon: -1,
        }
    }

    /// The next `count` receiver events, waiting at most 10 s for them.
    fn next(handle: *mut AscAirPlay, count: usize) -> Vec<Seen> {
        let mut seen = Vec::new();
        let until = Instant::now() + Duration::from_secs(10);
        while seen.len() < count && Instant::now() < until {
            match next_now(handle) {
                Some(event) => seen.push(event),
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        seen
    }

    /// The receiver event waiting now, if any.
    fn next_now(handle: *mut AscAirPlay) -> Option<Seen> {
        let mut receiver = empty();
        // SAFETY: a live handle, used by this thread only; a local out struct.
        unsafe { asc_airplay_next_receiver(handle, &mut receiver) }.then(|| Seen {
            event: receiver.event,
            id: text(receiver.id),
            name: text(receiver.name),
            model: text(receiver.model),
            availability: receiver.availability,
            unsupported: receiver.unsupported,
            flags: receiver.flags,
        })
    }

    fn start_with(handle: *mut AscAirPlay, events: Vec<BrowseEvent>) {
        // SAFETY: a live handle, used by this thread only.
        let airplay = unsafe { &*handle };
        airplay
            .sender
            .start_discovery_with(Box::new(Script(events)));
    }

    #[test]
    fn the_pcm_debug_hook_allows_the_named_receivers_only() {
        assert!(pcm_debug_allows("kitchen", Some("den, kitchen")));
        assert!(pcm_debug_allows("den", Some("den, kitchen")));
        assert!(!pcm_debug_allows("study", Some("den, kitchen")));
        assert!(!pcm_debug_allows("kitchen", Some("")));
        assert!(!pcm_debug_allows("kitchen", None));
        assert!(pcm_debug_allows(
            "A1B2C3D4E5F6",
            Some("raop:A1B2C3D4E5F6@Kitchen, a1:b2:c3:d4:e5:f6")
        ));
        assert!(!pcm_debug_allows("A1B2C3D4E5F7", Some("a1:b2:c3:d4:e5:f6")));
    }

    #[test]
    fn null_handles_and_null_outputs_are_harmless() {
        let mut receiver = empty();
        // SAFETY: null handles and pointers are part of the contract.
        unsafe {
            asc_airplay_destroy(ptr::null_mut());
            let mut none: *mut AscAirPlay = ptr::null_mut();
            asc_airplay_destroy(&mut none);
            assert!(none.is_null());
            assert!(!asc_airplay_start_discovery(ptr::null_mut()));
            asc_airplay_stop_discovery(ptr::null_mut());
            assert!(!asc_airplay_next_receiver(ptr::null_mut(), &mut receiver));
        }
        assert_eq!(receiver.event, 0, "untouched");

        let mut handle = asc_airplay_create();
        assert!(!handle.is_null());
        // SAFETY: a live handle and a null out pointer.
        assert!(!unsafe { asc_airplay_next_receiver(handle, ptr::null_mut()) });
        // Nothing found without discovery.
        // SAFETY: a live handle and a local out struct.
        assert!(!unsafe { asc_airplay_next_receiver(handle, &mut receiver) });
        assert_eq!(receiver.event, 0, "untouched");
        // SAFETY: destroyed once; the second call sees the nulled pointer.
        unsafe {
            asc_airplay_destroy(&mut handle);
            assert!(handle.is_null());
            asc_airplay_destroy(&mut handle);
        }
    }

    #[test]
    fn discovered_receivers_cross_the_boundary_with_their_verdicts() {
        let mut handle = asc_airplay_create();
        assert!(!handle.is_null());
        // The AirPlay 2 flag off (S312).
        inside(handle).airplay2 = false;
        start_with(
            handle,
            vec![
                BrowseEvent::Resolved(raop("02005E005301", "Kitchen", OPEN)),
                BrowseEvent::Resolved(raop("02005E005302", "Den TV", APPLE_TV)),
                BrowseEvent::Resolved(raop("02005E005303", "Office", PASSWORD)),
                BrowseEvent::Resolved(raop("02005E005304", "Old", RSA_ONLY)),
                BrowseEvent::Resolved(airplay2_only()),
            ],
        );
        let mut seen = next(handle, 5);
        seen.sort_by(|a, b| a.id.cmp(&b.id));
        let raop_only = AIRPLAY_FLAG_RAOP;
        assert_eq!(
            seen,
            [
                Seen {
                    event: AIRPLAY_APPEARED,
                    id: "02005E005301".to_owned(),
                    name: "Kitchen".to_owned(),
                    model: "Speaker1,1".to_owned(),
                    availability: AIRPLAY_AVAILABLE,
                    unsupported: AIRPLAY_REASON_NONE,
                    flags: raop_only,
                },
                Seen {
                    event: AIRPLAY_APPEARED,
                    id: "02005E005302".to_owned(),
                    name: "Den TV".to_owned(),
                    model: "AppleTV3,2".to_owned(),
                    availability: AIRPLAY_NEEDS_PIN,
                    unsupported: AIRPLAY_REASON_NONE,
                    flags: raop_only
                        | AIRPLAY_FLAG_APPLE_TV
                        | AIRPLAY_FLAG_PAIRING
                        | AIRPLAY_FLAG_LEGACY_PAIRING,
                },
                Seen {
                    event: AIRPLAY_APPEARED,
                    id: "02005E005303".to_owned(),
                    name: "Office".to_owned(),
                    model: String::new(),
                    availability: AIRPLAY_NEEDS_PASSWORD,
                    unsupported: AIRPLAY_REASON_NONE,
                    flags: raop_only | AIRPLAY_FLAG_PASSWORD,
                },
                Seen {
                    event: AIRPLAY_APPEARED,
                    id: "02005E005304".to_owned(),
                    name: "Old".to_owned(),
                    model: String::new(),
                    availability: AIRPLAY_UNSUPPORTED,
                    unsupported: AIRPLAY_REASON_ENCRYPTION,
                    flags: raop_only,
                },
                Seen {
                    event: AIRPLAY_APPEARED,
                    id: "02005E005305".to_owned(),
                    name: "Living Room".to_owned(),
                    model: "AudioAccessory5,1".to_owned(),
                    availability: AIRPLAY_AIRPLAY2_ONLY,
                    unsupported: AIRPLAY_REASON_AIRPLAY2_ONLY,
                    flags: AIRPLAY_FLAG_AIRPLAY | AIRPLAY_FLAG_AIRPLAY2,
                },
            ]
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn a_receiver_that_leaves_and_every_one_after_a_stop_is_reported_gone() {
        let mut handle = asc_airplay_create();
        start_with(
            handle,
            vec![
                BrowseEvent::Resolved(raop("02005E005311", "Kitchen", OPEN)),
                BrowseEvent::Resolved(raop("02005E005312", "Bedroom", OPEN)),
                BrowseEvent::Removed {
                    kind: ServiceKind::Raop,
                    instance: "02005E005311@Kitchen".to_owned(),
                },
            ],
        );
        let seen = next(handle, 3);
        let events: Vec<(i32, &str, &str)> = seen
            .iter()
            .map(|s| (s.event, s.id.as_str(), s.name.as_str()))
            .collect();
        assert!(
            events.contains(&(AIRPLAY_GONE, "02005E005311", "")),
            "{events:?}"
        );
        let gone = seen.iter().find(|s| s.event == AIRPLAY_GONE).unwrap();
        assert_eq!(
            (
                gone.model.as_str(),
                gone.availability,
                gone.unsupported,
                gone.flags
            ),
            ("", AIRPLAY_AVAILABLE, AIRPLAY_REASON_NONE, 0)
        );

        // SAFETY: a live handle, used by this thread only.
        unsafe { asc_airplay_stop_discovery(handle) };
        let after = next(handle, 1);
        assert_eq!(
            after
                .iter()
                .map(|s| (s.event, s.id.as_str()))
                .collect::<Vec<_>>(),
            [(AIRPLAY_GONE, "02005E005312")]
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn ids_names_and_strings_follow_the_hosts_conventions() {
        assert_eq!(
            receiver_id(&DeviceKey::Instance(ServiceKind::Raop, "odd".to_owned())),
            "raop:odd"
        );
        assert_eq!(
            receiver_id(&DeviceKey::Instance(
                ServiceKind::AirPlay,
                "Living Room".to_owned()
            )),
            "airplay:Living Room"
        );
        assert_eq!(c_string("a\0b").to_str(), Ok("a\u{FFFD}b"));
    }

    #[test]
    fn airplay2_stays_off_without_the_environment_variable() {
        assert!(!sender_config(None, Some("0")).airplay2);
        assert!(!sender_config(Some("0"), Some("0")).airplay2);
    }

    #[test]
    fn the_app_hands_the_sender_the_key_of_the_encrypted_airplay_1_form() {
        assert_eq!(
            sender_config(None, None).receiver_key,
            Some(ReceiverKey::SHARED)
        );
    }

    #[test]
    fn the_environment_variable_turns_airplay2_on() {
        let config = sender_config(Some("1"), Some("0"));
        assert!(config.airplay2);
        assert!(!config.airplay2_preferred, "the flag is off");
    }

    #[test]
    fn only_a_debug_launch_reads_the_bad_network_switch() {
        let unread = || -> Option<String> { panic!("a normal launch reads nothing") };
        assert_eq!(bad_network_for(false, unread), (None, None));
        let (config, line) = bad_network_for(true, || Some("loss=3,delay=85,spread=65".into()));
        assert_eq!(config.map(|c| c.loss_percent), Some(3.0));
        assert_eq!(
            line.as_deref(),
            Some("bad network: loss 3%, delay 85 ms, spread 65 ms")
        );
        assert_eq!(
            bad_network_for(true, || None),
            (None, Some("bad network: off".to_owned()))
        );
        let (config, line) = bad_network_for(true, || Some("loss=60".into()));
        assert_eq!(config, None);
        assert!(line.is_some_and(|line| line.starts_with("bad network: off, ")));
    }

    // covers: S323
    #[test]
    fn the_sender_config_installs_the_driver_thread_hook() {
        assert!(sender_config(None, None).on_driver_thread.is_some());
    }

    // covers: S323
    #[cfg(target_os = "macos")]
    #[test]
    fn the_driver_thread_setup_gives_the_thread_user_interactive_qos() {
        let class = std::thread::spawn(|| {
            let _held = raise_driver_thread();
            let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
            let mut relative = 0;
            // SAFETY: reads the calling thread's QoS into two locals.
            unsafe {
                libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut relative)
            };
            class as u32
        })
        .join()
        .expect("the thread ends");
        assert_eq!(class, libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE as u32);
    }

    // covers: S312
    #[test]
    fn with_the_flag_on_the_path_is_on_and_airplay2_preferred() {
        assert!(sender_config(None, None).airplay2_preferred);
        for switch in [None, Some("1")] {
            let on = sender_config(switch, Some("1"));
            assert!(on.airplay2 && on.airplay2_preferred);
        }
    }

    // covers: S312
    #[test]
    fn only_the_preference_lists_a_dual_receiver_on_airplay2() {
        let mut handle = create_with(quiet);
        // The path on without the preference: the flag off, the switch on.
        inside(handle).airplay2 = true;
        inside(handle).airplay2_preferred = false;
        let airplay = airplay2_only();
        let only =
            Device::from_records(airplay.device_key(), None, Some(&airplay)).expect("a device");
        let report =
            inside(handle).report(ReceiverEvent::Changed(Box::new(ReceiverInfo::new(only))));
        assert_eq!(report.availability, AIRPLAY_AVAILABLE, "it can play");
        assert_ne!(report.flags & AIRPLAY_FLAG_OVER_AIRPLAY2, 0);

        let own = raop("02005E005305", "Living Room", OPEN);
        let both = Device::from_records(airplay.device_key(), Some(&own), Some(&airplay))
            .expect("a device");
        let info = ReceiverInfo::new(both);
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info.clone())));
        assert_eq!(report.availability, AIRPLAY_AVAILABLE);
        assert_eq!(
            report.flags & AIRPLAY_FLAG_OVER_AIRPLAY2,
            0,
            "AirPlay 1 drives it"
        );

        // The flag on prefers AirPlay 2.
        inside(handle).airplay2_preferred = true;
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info)));
        assert_ne!(report.flags & AIRPLAY_FLAG_OVER_AIRPLAY2, 0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // A dual Apple TV paired over AirPlay 1 stays there under the
    // preference, so its PIN flags ask for nothing (P214).
    // covers: P214
    #[test]
    fn a_dual_apple_tv_with_legacy_credentials_stays_on_airplay1_under_the_preference() {
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        inside(handle).airplay2_preferred = true;
        let mut airplay = airplay2_only();
        airplay.txt.push(b"flags=0x200".to_vec());
        let own = raop("02005E005305", "Den TV", APPLE_TV);
        let tv = Device::from_records(airplay.device_key(), Some(&own), Some(&airplay))
            .expect("a device");
        let credentials = audiosync_airplay::pairing::Credentials::new(
            "0123456789ABCDEF",
            [7; audiosync_airplay::pairing::SECRET_BYTES],
        )
        .expect("valid credentials");
        let _ = inside(handle).store.insert("02005E005305", credentials);
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(ReceiverInfo::new(tv))));
        assert_eq!(report.availability, AIRPLAY_AVAILABLE);
        assert_eq!(report.flags & AIRPLAY_FLAG_OVER_AIRPLAY2, 0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S313
    #[test]
    fn a_dual_receiver_is_listed_on_the_path_its_session_takes() {
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        inside(handle).airplay2_preferred = true;
        let airplay = airplay2_only();
        let own = raop("02005E005305", "Living Room", OPEN);
        let both = Device::from_records(airplay.device_key(), Some(&own), Some(&airplay))
            .expect("a device");
        let key = both.key.clone();
        let info = ReceiverInfo::new(both);
        inside(handle).take_in(SenderEvent::Receiver(ReceiverEvent::Appeared(Box::new(
            info.clone(),
        ))));
        let speaker = |event| SenderEvent::Speaker {
            key: key.clone(),
            event,
        };
        let over_airplay2 = |handle: *mut AscAirPlay| {
            let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info.clone())));
            report.flags & AIRPLAY_FLAG_OVER_AIRPLAY2 != 0
        };
        assert!(
            over_airplay2(handle),
            "the preference sends it to AirPlay 2"
        );

        // The AirPlay 2 place is taken: it plays over AirPlay 1 (P214).
        inside(handle).take_in(speaker(SpeakerEvent::Path(ProtocolPath::AirPlay1)));
        assert!(!over_airplay2(handle), "its row says AirPlay");
        inside(handle).take_in(speaker(SpeakerEvent::State(SpeakerState::Stopped)));
        assert!(
            over_airplay2(handle),
            "stopped: the path a new session takes"
        );
        inside(handle).take_in(speaker(SpeakerEvent::Path(ProtocolPath::AirPlay1)));
        inside(handle).take_in(speaker(SpeakerEvent::Path(ProtocolPath::AirPlay2)));
        assert!(over_airplay2(handle), "a later session got the place");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // A refusal the sender didn't remember, as an AirPlay 2 session's,
    // moves nothing: only the sender's PathLog records an outcome (P218).
    // covers: P218
    #[test]
    fn a_refusal_the_sender_didnt_remember_keeps_no_outcome() {
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        // Only without the preference does AirPlay 1 come first (P2).
        inside(handle).airplay2_preferred = false;
        let airplay = airplay2_only();
        let own = raop("02005E005305", "Living Room", OPEN);
        let both = Device::from_records(airplay.device_key(), Some(&own), Some(&airplay))
            .expect("a device");
        let key = both.key.clone();
        let info = ReceiverInfo::new(both);
        inside(handle).take_in(SenderEvent::Receiver(ReceiverEvent::Appeared(Box::new(
            info.clone(),
        ))));
        inside(handle).take_in(SenderEvent::Speaker {
            key,
            event: SpeakerEvent::Error(SpeakerError {
                error: audiosync_airplay::error::SessionError::new(ErrorKind::Refused),
                reason: UserReason::Refused,
                retry_at: Some(Instant::now()),
            }),
        });
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info)));
        assert_eq!(report.flags & AIRPLAY_FLAG_OVER_AIRPLAY2, 0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: P218
    #[test]
    fn a_remembered_airplay1_outcome_survives_the_hosts_removal() {
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        // Only without the preference does AirPlay 1 come first (P2).
        inside(handle).airplay2_preferred = false;
        let airplay = airplay2_only();
        let own = raop("02005E005305", "Living Room", OPEN);
        let both = Device::from_records(airplay.device_key(), Some(&own), Some(&airplay))
            .expect("a device");
        let key = both.key.clone();
        let id = receiver_id(&key);
        let info = ReceiverInfo::new(both);
        inside(handle).take_in(SenderEvent::Receiver(ReceiverEvent::Appeared(Box::new(
            info.clone(),
        ))));
        let over_airplay2 = |handle: *mut AscAirPlay| {
            let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info.clone())));
            report.flags & AIRPLAY_FLAG_OVER_AIRPLAY2 != 0
        };
        assert!(!over_airplay2(handle), "AirPlay 1 first");
        let added = Added::new(key.clone(), 50.0, None, Vec::new(), Vec::new());
        inside(handle).added.insert(id.clone(), added);
        inside(handle).take_in(SenderEvent::Speaker {
            key: key.clone(),
            event: SpeakerEvent::Error(SpeakerError {
                error: audiosync_airplay::error::SessionError::new(ErrorKind::Refused),
                reason: UserReason::Refused,
                retry_at: Some(Instant::now()),
            }),
        });
        inside(handle).take_in(SenderEvent::PathLog {
            key: key.clone(),
            line: "AirPlay 1 outcome Refused remembered".to_owned(),
            remembered: Some(ErrorKind::Refused),
        });
        assert!(over_airplay2(handle), "the refusal moved it");

        let c_id = c_string(&id);
        // SAFETY: a live handle, used by this thread only; a C string.
        assert!(unsafe { asc_airplay_remove_speaker(handle, c_id.as_ptr()) });
        assert!(over_airplay2(handle), "the sender still remembers it");
        inside(handle).take_in(SenderEvent::PathLog {
            key,
            line: "AirPlay 1 outcome Refused forgotten".to_owned(),
            remembered: None,
        });
        assert!(!over_airplay2(handle), "the sender forgot it");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn discovery_starts_on_the_handles_browser_and_destroy_is_prompt() {
        let mut handle = create_with(quiet);
        assert!(!handle.is_null());
        // SAFETY: a live handle, used by this thread only.
        assert!(unsafe { asc_airplay_start_discovery(handle) });
        // SAFETY: as above.
        assert!(unsafe { asc_airplay_latency_ms(handle) } > 0.0, "alive");
        let started = Instant::now();
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert!(handle.is_null());
        assert_no_live_discovery();
    }

    fn kitchen_and_den() -> Option<Box<dyn Browser + Send>> {
        Some(Box::new(Script(vec![
            BrowseEvent::Resolved(raop("02005E005341", "Kitchen", OPEN)),
            BrowseEvent::Resolved(raop("02005E005342", "Den", OPEN)),
        ])))
    }

    // covers: S352
    #[test]
    fn starting_discovery_again_browses_afresh_and_keeps_the_list() {
        let mut handle = create_with(kitchen_and_den);
        start_with(
            handle,
            vec![BrowseEvent::Resolved(raop("02005E005341", "Kitchen", OPEN))],
        );
        let first: Vec<(i32, String)> = next(handle, 1)
            .into_iter()
            .map(|s| (s.event, s.id))
            .collect();
        assert_eq!(first, [(AIRPLAY_APPEARED, "02005E005341".to_owned())]);
        // SAFETY: a live handle, used by this thread only.
        assert!(unsafe { asc_airplay_start_discovery(handle) });
        let again: Vec<(i32, String)> = next(handle, 1)
            .into_iter()
            .map(|s| (s.event, s.id))
            .collect();
        assert_eq!(again, [(AIRPLAY_APPEARED, "02005E005342".to_owned())]);
        let after = more_within(handle, Duration::from_millis(500));
        assert!(after.is_empty(), "the kept receiver changed: {after:?}");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        assert_no_live_discovery();
    }

    #[test]
    fn discovery_that_cannot_start_fails_cleanly() {
        // In the core's tests the C constructor's browser refuses, as live
        // multicast DNS does on a host without multicast: the call says so
        // and the handle stays usable, with a prompt destroy.
        let mut handle = asc_airplay_create();
        assert!(!handle.is_null());
        // SAFETY: a live handle, used by this thread only.
        assert!(!unsafe { asc_airplay_start_discovery(handle) });
        // SAFETY: as above.
        assert!(unsafe { asc_airplay_latency_ms(handle) } > 0.0, "alive");
        assert!(next(handle, 0).is_empty());
        let started = Instant::now();
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert!(handle.is_null());
        assert_no_live_discovery();
    }
    // ---- Speakers, their events and the audio input ----

    /// A sender event with its strings copied out.
    #[derive(Debug, Clone, PartialEq)]
    struct Event {
        kind: i32,
        id: String,
        state: i32,
        error: i32,
        unsupported: i32,
        retry_ms: i64,
        latency_ms: f64,
        receiver_latency_frames: i64,
        restarted: bool,
        detail: String,
        volume: f64,
        warning: i32,
        remote: i32,
        receiver_latency_us: i64,
        receiver_latency_sources: u32,
        device_level: f64,
    }

    fn blank_event() -> AscAirPlayEvent {
        AscAirPlayEvent {
            kind: 0,
            id: ptr::null(),
            state: 0,
            error: 0,
            unsupported: 0,
            retry_ms: 0,
            latency_ms: 0.0,
            receiver_latency_frames: 0,
            restarted: false,
            detail: ptr::null(),
            volume: 0.0,
            warning: 0,
            remote: 0,
            receiver_latency_us: 0,
            receiver_latency_sources: 0,
            device_level: 0.0,
            standby: 0,
        }
    }

    /// Sender events, waiting at most 10 s, until `done` holds for the
    /// events taken so far.
    fn events_until(handle: *mut AscAirPlay, done: impl Fn(&[Event]) -> bool) -> Vec<Event> {
        let mut seen = Vec::new();
        let until = Instant::now() + Duration::from_secs(10);
        while !done(&seen) && Instant::now() < until {
            match take_event(handle) {
                Some(event) => seen.push(event),
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        seen
    }

    /// The next sender event, if one waits. A latency event is answered
    /// with the stream's Lf, as both hosts do (P201).
    fn take_event(handle: *mut AscAirPlay) -> Option<Event> {
        let mut raw = blank_event();
        // SAFETY: a live handle, used by this thread only; a local out struct.
        let taken = unsafe { asc_airplay_next_event(handle, &mut raw) };
        if taken && raw.kind == AIRPLAY_EVENT_LATENCY {
            let frames = (inside(handle).sender.latency().as_secs_f64() * 44_100.0).round();
            // SAFETY: as above.
            unsafe { asc_airplay_set_latency(handle, frames as u32) };
        }
        taken.then(|| Event {
            kind: raw.kind,
            id: text(raw.id),
            state: raw.state,
            error: raw.error,
            unsupported: raw.unsupported,
            retry_ms: raw.retry_ms,
            latency_ms: raw.latency_ms,
            receiver_latency_frames: raw.receiver_latency_frames,
            restarted: raw.restarted,
            detail: text(raw.detail),
            volume: raw.volume,
            warning: raw.warning,
            remote: raw.remote,
            receiver_latency_us: raw.receiver_latency_us,
            receiver_latency_sources: raw.receiver_latency_sources,
            device_level: raw.device_level,
        })
    }

    fn has_state(events: &[Event], id: &str, state: i32) -> bool {
        events
            .iter()
            .any(|e| e.kind == AIRPLAY_EVENT_STATE && e.id == id && e.state == state)
    }

    /// Waits at most 10 s for `condition`.
    fn wait_for(mut condition: impl FnMut() -> bool) -> bool {
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            if condition() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        condition()
    }

    /// A RAOP record of a receiver that can play, on 127.0.0.1 at `port`.
    fn loopback_record(id: &str, name: &str, port: u16) -> ServiceRecord {
        ServiceRecord {
            port,
            addresses: vec![ScopedAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST))],
            ..raop(id, name, OPEN)
        }
    }

    /// Requests a [`Loopback`] received: method and body.
    type Requests = Arc<Mutex<Vec<(Method, String)>>>;

    /// The level a television [`Loopback`] holds, in dB, once it has one.
    type Level = Arc<Mutex<Option<f64>>>;

    /// A receiver on 127.0.0.1 that answers every RTSP request with 200 and
    /// the headers its method calls for, and keeps each request's method and
    /// body. Its UDP ports take the audio and are never read.
    struct Loopback {
        port: u16,
        requests: Requests,
        stop: Arc<AtomicBool>,
        hang_up: Arc<AtomicBool>,
        level: Level,
        thread: Option<JoinHandle<()>>,
    }

    impl Loopback {
        fn start() -> Loopback {
            Loopback::start_with(false)
        }

        /// A loopback that answers every request with 401 and a digest
        /// challenge, as a receiver whose password never matches.
        fn start_with(unauthorized: bool) -> Loopback {
            Loopback::serving(unauthorized, false)
        }

        /// A loopback that acts as the measured television (S289, S291): a
        /// volume SET_PARAMETER sets the level it holds, across sessions,
        /// and a volume GET_PARAMETER is answered with that level.
        fn television() -> Loopback {
            Loopback::serving(false, true)
        }

        fn serving(unauthorized: bool, television: bool) -> Loopback {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a TCP port");
            listener.set_nonblocking(true).expect("non-blocking");
            let port = listener.local_addr().expect("its address").port();
            let udp: Vec<UdpSocket> = (0..3)
                .map(|_| UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("a UDP port"))
                .collect();
            let ports: Vec<u16> = udp
                .iter()
                .map(|socket| socket.local_addr().expect("its address").port())
                .collect();
            let transport = format!(
                "RTP/AVP/UDP;unicast;mode=record;server_port={};control_port={};timing_port={}",
                ports[0], ports[1], ports[2]
            );
            let requests = Requests::default();
            let stop = Arc::new(AtomicBool::new(false));
            let hang_up = Arc::new(AtomicBool::new(false));
            let level = Level::default();
            let thread = {
                let (requests, stop, hang_up) = (requests.clone(), stop.clone(), hang_up.clone());
                let held = television.then(|| level.clone());
                std::thread::spawn(move || {
                    let _udp = udp;
                    serve(
                        &listener,
                        &transport,
                        &requests,
                        (&stop, &hang_up),
                        unauthorized,
                        held.as_ref(),
                    );
                })
            };
            Loopback {
                port,
                requests,
                stop,
                hang_up,
                level,
                thread: Some(thread),
            }
        }

        /// A television's own remote sets its level to `db`.
        fn press(&self, db: f64) {
            *self.level.lock().unwrap() = Some(db);
        }

        /// The level a television holds now, in dB.
        fn level(&self) -> Option<f64> {
            *self.level.lock().unwrap()
        }

        /// The volume SET_PARAMETERs received, in order, as their dB.
        fn volume_sets(&self) -> Vec<f64> {
            self.bodies(Method::SetParameter)
                .iter()
                .filter_map(|body| parse_reported(body.as_bytes()))
                .collect()
        }

        /// Closes every open connection once, as a receiver that dropped
        /// the session; new ones are answered as before.
        fn hang_up(&self) {
            self.hang_up.store(true, Ordering::Relaxed);
        }

        fn methods(&self) -> Vec<Method> {
            let requests = self.requests.lock().unwrap();
            requests.iter().map(|(method, _)| *method).collect()
        }

        fn bodies(&self, wanted: Method) -> Vec<String> {
            let requests = self.requests.lock().unwrap();
            requests
                .iter()
                .filter(|(method, _)| *method == wanted)
                .map(|(_, body)| body.clone())
                .collect()
        }
    }

    impl Drop for Loopback {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn serve(
        listener: &TcpListener,
        transport: &str,
        requests: &Requests,
        (stop, hang_up): (&AtomicBool, &AtomicBool),
        unauthorized: bool,
        level: Option<&Level>,
    ) {
        let mut connections: Vec<(TcpStream, Parser, bool)> = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            if hang_up.swap(false, Ordering::Relaxed) {
                connections.clear();
            }
            if let Ok((stream, _)) = listener.accept() {
                stream.set_nonblocking(true).expect("non-blocking");
                connections.push((stream, Parser::new(), true));
            }
            for (stream, parser, open) in connections.iter_mut().filter(|c| c.2) {
                let mut buffer = [0u8; 4096];
                match stream.read(&mut buffer) {
                    Ok(0) => *open = false,
                    Ok(read) => parser.push(&buffer[..read]),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => *open = false,
                }
                while let Ok(Some(Message::Request(request))) = parser.next_message() {
                    let body = String::from_utf8_lossy(&request.body).into_owned();
                    requests.lock().unwrap().push((request.method, body));
                    let mut response = Response::new(200, "OK");
                    if unauthorized {
                        response = Response::new(401, "Unauthorized");
                        response
                            .headers
                            .push("WWW-Authenticate", "Digest realm=\"raop\", nonce=\"0123\"");
                    }
                    if let Some(cseq) = request.headers.get("CSeq") {
                        response.headers.push("CSeq", cseq);
                    }
                    if unauthorized {
                        let _ = stream.write_all(&response.encode());
                        continue;
                    }
                    match request.method {
                        Method::Options => response.headers.push(
                            "Public",
                            "ANNOUNCE, SETUP, RECORD, FLUSH, TEARDOWN, OPTIONS, SET_PARAMETER",
                        ),
                        Method::Setup => {
                            response.headers.push("Transport", transport);
                            response.headers.push("Session", "1");
                        }
                        Method::Record => response.headers.push("Audio-Latency", "2205"),
                        Method::SetParameter => {
                            if let (Some(level), Some(db)) = (level, parse_reported(&request.body))
                            {
                                *level.lock().unwrap() = Some(db);
                            }
                        }
                        Method::GetParameter => {
                            if let Some(db) = level.and_then(|level| *level.lock().unwrap()) {
                                response.headers.push("Content-Type", "text/parameters");
                                response.body = format!("volume: {db:.6}\r\n").into_bytes();
                            }
                        }
                        _ => {}
                    }
                    let _ = stream.write_all(&response.encode());
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// A port nothing listens on: one the system just handed out and took
    /// back.
    fn closed_port() -> u16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a TCP port");
        listener.local_addr().expect("its address").port()
    }

    /// A handle whose discovery listed `records`, each taken through
    /// `asc_airplay_next_receiver`.
    fn listing(records: Vec<ServiceRecord>) -> *mut AscAirPlay {
        let handle = asc_airplay_create();
        assert!(!handle.is_null());
        let count = records.len();
        start_with(
            handle,
            records.into_iter().map(BrowseEvent::Resolved).collect(),
        );
        assert_eq!(next(handle, count).len(), count);
        handle
    }

    #[test]
    fn speaker_calls_with_null_or_unknown_arguments_do_nothing() {
        let mut event = blank_event();
        let id = c"02005E005301";
        // SAFETY: null handles and pointers are part of the contract.
        unsafe {
            assert!(!asc_airplay_next_event(ptr::null_mut(), &mut event));
            assert!(!asc_airplay_add_speaker(ptr::null_mut(), id.as_ptr(), 50.0));
            assert!(!asc_airplay_remove_speaker(ptr::null_mut(), id.as_ptr()));
            assert!(!asc_airplay_set_volume(ptr::null_mut(), id.as_ptr(), 50.0));
            asc_airplay_set_master(ptr::null_mut(), 50.0);
            asc_airplay_pause(ptr::null_mut());
            asc_airplay_resume(ptr::null_mut());
            assert_eq!(asc_airplay_latency_ms(ptr::null()), 0.0);
            assert!(asc_airplay_take_input(ptr::null_mut()).is_null());
            assert!(!asc_airplay_input_set_rate(ptr::null_mut(), 48_000.0));
            assert_eq!(asc_airplay_input_write(ptr::null_mut(), ptr::null(), 0), 0);
            asc_airplay_input_destroy(ptr::null_mut());
            let mut none: *mut AscAirPlayInput = ptr::null_mut();
            asc_airplay_input_destroy(&mut none);
        }
        assert_eq!(event.kind, 0, "untouched");

        let mut handle = listing(vec![raop("02005E005301", "Kitchen", OPEN)]);
        // SAFETY: a live handle, used by this thread only; C string literals.
        unsafe {
            assert!(!asc_airplay_next_event(handle, ptr::null_mut()));
            assert!(!asc_airplay_add_speaker(handle, ptr::null(), 50.0));
            assert!(
                !asc_airplay_add_speaker(handle, c"02005E005399".as_ptr(), 50.0),
                "not listed"
            );
            assert!(
                !asc_airplay_add_speaker(handle, id.as_ptr(), f64::NAN),
                "no volume"
            );
            assert!(
                !asc_airplay_remove_speaker(handle, id.as_ptr()),
                "never added"
            );
            assert!(
                !asc_airplay_set_volume(handle, id.as_ptr(), 50.0),
                "never added"
            );
            asc_airplay_set_master(handle, f64::NAN);
            asc_airplay_destroy(&mut handle);
        }
    }

    #[test]
    fn the_first_event_is_the_timeline_with_the_base_latency() {
        let mut handle = asc_airplay_create();
        let events = events_until(handle, |seen| !seen.is_empty());
        // SAFETY: a live handle, used by this thread only.
        let latency = unsafe { asc_airplay_latency_ms(handle) };
        assert!(
            (latency - 100.0).abs() < 0.01,
            "Lf 4410 frames at 44.1 kHz (P98): {latency}"
        );
        assert_eq!(events.len(), 1, "{events:?}");
        assert!((events[0].latency_ms - 100.0).abs() < 0.01, "{events:?}");
        assert_eq!(
            events[0],
            Event {
                kind: AIRPLAY_EVENT_TIMELINE,
                id: String::new(),
                state: 0,
                error: 0,
                unsupported: AIRPLAY_REASON_NONE,
                retry_ms: -1,
                latency_ms: events[0].latency_ms,
                receiver_latency_frames: -1,
                restarted: false,
                detail: String::new(),
                volume: 0.0,
                warning: 0,
                remote: 0,
                receiver_latency_us: 0,
                receiver_latency_sources: 0,
                device_level: 0.0,
            }
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S290
    #[test]
    fn an_added_speaker_keeps_an_own_volume_above_100() {
        let id = "02005E005332";
        let mut handle = listing(vec![loopback_record(id, "Den", closed_port())]);
        let c_id = c_string(id);
        let own = 80.0 / 0.63;
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_set_zone_volume(handle, c_id.as_ptr(), 63.0));
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), own));
        }
        assert_eq!(inside(handle).added[id].position, own);
        assert!((inside(handle).added[id].level - 80.0).abs() < 1e-9);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S222
    #[test]
    fn an_error_event_gives_a_retry_time_only_when_the_retry_can_play_without_the_user() {
        let mut handle = create_with(quiet);
        let record = airplay2_only();
        let key = Device::from_records(record.device_key(), None, Some(&record))
            .expect("a device")
            .key;
        for (kind, stays_on) in [
            (ErrorKind::Lost, true),
            (
                ErrorKind::Unsupported(audiosync_airplay::error::UnsupportedReason::Methods),
                true,
            ),
            (ErrorKind::PairingCancelled, false),
        ] {
            inside(handle).take_in(SenderEvent::Speaker {
                key: key.clone(),
                event: SpeakerEvent::Error(SpeakerError {
                    error: audiosync_airplay::error::SessionError::new(kind),
                    reason: kind.user_reason(),
                    retry_at: Some(Instant::now() + Duration::from_secs(1)),
                }),
            });
            let events = events_until(handle, |seen| {
                seen.iter().any(|e| e.kind == AIRPLAY_EVENT_ERROR)
            });
            let error = events
                .iter()
                .find(|e| e.kind == AIRPLAY_EVENT_ERROR)
                .unwrap_or_else(|| panic!("{kind:?}: {events:?}"));
            assert_eq!(error.retry_ms >= 0, stays_on, "{kind:?}");
        }
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn a_speaker_that_does_not_answer_reports_why_and_when_it_retries() {
        let id = "02005E005331";
        let mut handle = listing(vec![loopback_record(id, "Attic", closed_port())]);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        assert!(unsafe { asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0) });
        let events = events_until(handle, |seen| has_state(seen, id, AIRPLAY_STATE_RETRYING));
        assert!(
            has_state(&events, id, AIRPLAY_STATE_CONNECTING),
            "{events:?}"
        );
        let error = events
            .iter()
            .find(|e| e.kind == AIRPLAY_EVENT_ERROR)
            .unwrap_or_else(|| panic!("no error in {events:?}"));
        assert_eq!(
            (error.id.as_str(), error.error, error.unsupported),
            (id, AIRPLAY_ERROR_NOT_RESPONDING, AIRPLAY_REASON_NONE)
        );
        assert!(error.retry_ms >= 0, "retried by the sender (P142)");
        assert!(
            ["Unreachable", "Timeout"]
                .iter()
                .any(|kind| error.detail.starts_with(kind)),
            "{}",
            error.detail
        );
        let retrying = events
            .iter()
            .find(|e| e.kind == AIRPLAY_EVENT_STATE && e.state == AIRPLAY_STATE_RETRYING)
            .unwrap();
        assert!(retrying.retry_ms >= 0);

        // SAFETY: a live handle, used by this thread only; a C string.
        assert!(unsafe { asc_airplay_remove_speaker(handle, c_id.as_ptr()) });
        let stopped = events_until(handle, |seen| has_state(seen, id, AIRPLAY_STATE_STOPPED));
        assert!(
            has_state(&stopped, id, AIRPLAY_STATE_STOPPED),
            "{stopped:?}"
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn a_speaker_plays_reports_its_latency_and_takes_volume_and_master() {
        let receiver = Loopback::start();
        let id = "02005E005321";
        let mut handle = listing(vec![loopback_record(id, "Desk", receiver.port)]);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            asc_airplay_set_master(handle, 50.0);
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 100.0));
        }
        let events = events_until(handle, |seen| {
            seen.iter()
                .any(|e| e.kind == AIRPLAY_EVENT_LATENCY && e.id == id)
        });
        assert_eq!(events[0].kind, AIRPLAY_EVENT_TIMELINE, "{events:?}");
        let states: Vec<i32> = events
            .iter()
            .filter(|e| e.kind == AIRPLAY_EVENT_STATE && e.id == id)
            .map(|e| e.state)
            .collect();
        assert_eq!(
            states,
            [AIRPLAY_STATE_CONNECTING, AIRPLAY_STATE_PLAYING],
            "{events:?}"
        );
        // L + d_s with no delay of its own, and the receiver's Audio-Latency
        // (P113).
        let latency = events.last().unwrap();
        assert!((latency.latency_ms - 100.0).abs() < 0.01, "{latency:?}");
        assert_eq!(latency.receiver_latency_frames, 2205);
        // Its own position alone, whatever the master (P119, S413).
        assert!(
            wait_for(|| receiver
                .bodies(Method::SetParameter)
                .contains(&"volume: 0.000000\r\n".to_owned())),
            "{:?}",
            receiver.bodies(Method::SetParameter)
        );
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_volume(handle, c_id.as_ptr(), 80.0)) };
        assert!(wait_for(|| receiver
            .bodies(Method::SetParameter)
            .contains(&"volume: -6.000000\r\n".to_owned())));
        // Its zone at 25 %: 80 % of 25 % is −24 dB, live (S249).
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_zone_volume(handle, c_id.as_ptr(), 25.0)) };
        assert!(wait_for(|| receiver
            .bodies(Method::SetParameter)
            .contains(&"volume: -24.000000\r\n".to_owned())));

        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_remove_speaker(handle, c_id.as_ptr()));
            assert!(
                !asc_airplay_remove_speaker(handle, c_id.as_ptr()),
                "removed once"
            );
        }
        let stopped = events_until(handle, |seen| has_state(seen, id, AIRPLAY_STATE_STOPPED));
        assert!(
            has_state(&stopped, id, AIRPLAY_STATE_STOPPED),
            "{stopped:?}"
        );
        assert!(receiver.methods().contains(&Method::Teardown));
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S413
    #[test]
    fn a_master_move_sends_a_speaker_no_volume_and_its_own_volume_is_its_level() {
        let receiver = Loopback::start();
        let id = "02005E005322";
        let mut handle = listing(vec![loopback_record(id, "Desk", receiver.port)]);
        let c_id = c_string(id);
        let volumes = || -> Vec<String> {
            receiver
                .bodies(Method::SetParameter)
                .into_iter()
                .filter(|body| body.starts_with("volume:"))
                .collect()
        };
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            asc_airplay_set_master(handle, 50.0);
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 20.0));
        }
        // Own 20 is device level 20, −24 dB, with the master at 50.
        assert!(
            wait_for(|| volumes().contains(&"volume: -24.000000\r\n".to_owned())),
            "{:?}",
            volumes()
        );
        assert_eq!(device_level(20.0, NO_ZONE_POSITION), 20.0);
        let before = volumes();
        // SAFETY: a live handle, used by this thread only.
        unsafe {
            asc_airplay_set_master(handle, 80.0);
            asc_airplay_set_master(handle, 10.0);
        }
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(volumes(), before, "the master sends no volume");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn counters_cross_the_boundary_with_the_c_layout() {
        use std::mem::{align_of, offset_of, size_of};
        assert_eq!(size_of::<AscAirPlayCounters>(), 96);
        assert_eq!(align_of::<AscAirPlayCounters>(), 8);
        let offsets = [
            offset_of!(AscAirPlayCounters, packets_sent),
            offset_of!(AscAirPlayCounters, resend_requests),
            offset_of!(AscAirPlayCounters, packets_resent),
            offset_of!(AscAirPlayCounters, not_held),
            offset_of!(AscAirPlayCounters, timing_replies),
            offset_of!(AscAirPlayCounters, late_packets),
            offset_of!(AscAirPlayCounters, silent_frames),
            offset_of!(AscAirPlayCounters, input_frames_dropped),
            offset_of!(AscAirPlayCounters, foreign_datagrams),
            offset_of!(AscAirPlayCounters, sessions),
            offset_of!(AscAirPlayCounters, second_copies_sent),
            offset_of!(AscAirPlayCounters, second_copies_skipped),
        ];
        assert_eq!(offsets, [0, 8, 16, 24, 32, 40, 48, 56, 64, 72, 80, 88]);
        assert_eq!(size_of::<AscAirPlayStreamCounters>(), 32);
        assert_eq!(align_of::<AscAirPlayStreamCounters>(), 8);
        let offsets = [
            offset_of!(AscAirPlayStreamCounters, rate_hz),
            offset_of!(AscAirPlayStreamCounters, packets_encoded),
            offset_of!(AscAirPlayStreamCounters, silent_frames),
            offset_of!(AscAirPlayStreamCounters, input_frames_dropped),
        ];
        assert_eq!(offsets, [0, 8, 16, 24]);
    }

    fn stale_counters() -> AscAirPlayCounters {
        AscAirPlayCounters {
            packets_sent: 7,
            sessions: 3,
            ..AscAirPlayCounters::default()
        }
    }

    fn stale_stream() -> AscAirPlayStreamCounters {
        AscAirPlayStreamCounters {
            rate_hz: 1.0,
            packets_encoded: 7,
            ..AscAirPlayStreamCounters::default()
        }
    }

    #[test]
    fn counters_of_null_dead_or_unknown_speakers_are_zero() {
        let id = c"02005E005331";
        let mut counters = stale_counters();
        let mut stream = stale_stream();
        // SAFETY: null handles and pointers are part of the contract.
        unsafe {
            assert!(!asc_airplay_speaker_counters(
                ptr::null(),
                id.as_ptr(),
                &mut counters
            ));
            assert_eq!(counters, AscAirPlayCounters::default());
            assert!(!asc_airplay_stream_counters(ptr::null(), &mut stream));
            assert_eq!(stream, AscAirPlayStreamCounters::default());
        }

        let mut handle = listing(vec![raop("02005E005331", "Kitchen", OPEN)]);
        // SAFETY: a live handle, used by this thread only; C string literals.
        unsafe {
            assert!(!asc_airplay_speaker_counters(
                handle,
                id.as_ptr(),
                ptr::null_mut()
            ));
            assert!(!asc_airplay_stream_counters(handle, ptr::null_mut()));
            counters = stale_counters();
            assert!(!asc_airplay_speaker_counters(
                handle,
                ptr::null(),
                &mut counters
            ));
            assert_eq!(counters, AscAirPlayCounters::default());
            counters = stale_counters();
            assert!(
                !asc_airplay_speaker_counters(handle, id.as_ptr(), &mut counters),
                "listed but never added"
            );
            assert_eq!(counters, AscAirPlayCounters::default());
            assert!(asc_airplay_stream_counters(handle, &mut stream));
        }
        inside(handle).death.dead.store(true, Ordering::Release);
        stream = stale_stream();
        // SAFETY: a dead handle is still a live pointer, used by this thread
        // only.
        unsafe {
            assert!(!asc_airplay_stream_counters(handle, &mut stream));
            assert_eq!(stream, AscAirPlayStreamCounters::default());
            asc_airplay_destroy(&mut handle);
        }
    }

    fn session_fields(counters: &SpeakerCounters) -> [u64; 11] {
        [
            counters.packets_sent(),
            counters.resend_requests(),
            counters.packets_resent(),
            counters.not_held(),
            counters.timing_replies(),
            counters.late_packets(),
            counters.silent_frames(),
            counters.input_frames_dropped(),
            counters.foreign_datagrams(),
            counters.second_copies_sent(),
            counters.second_copies_skipped(),
        ]
    }

    fn copied_fields(counters: &AscAirPlayCounters) -> [u64; 11] {
        [
            counters.packets_sent,
            counters.resend_requests,
            counters.packets_resent,
            counters.not_held,
            counters.timing_replies,
            counters.late_packets,
            counters.silent_frames,
            counters.input_frames_dropped,
            counters.foreign_datagrams,
            counters.second_copies_sent,
            counters.second_copies_skipped,
        ]
    }

    #[test]
    fn a_playing_speakers_counters_are_its_sessions() {
        let receiver = Loopback::start();
        let id = "02005E005332";
        let mut handle = listing(vec![loopback_record(id, "Desk", receiver.port)]);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 50.0)) };
        // Taking its latency event answers it, so the speaker sends (P201).
        events_until(handle, |seen| {
            seen.iter()
                .any(|e| e.kind == AIRPLAY_EVENT_LATENCY && e.id == id)
        });
        let mut copied = AscAirPlayCounters::default();
        assert!(wait_for(|| {
            // SAFETY: a live handle, used by this thread only; a C string.
            unsafe { asc_airplay_speaker_counters(handle, c_id.as_ptr(), &mut copied) };
            copied.packets_sent > 0
        }));
        // The sender keeps counting while the copy is made, so each field
        // lies between the session's reads just before and just after.
        let session = inside(handle).added[id].counters[0].1.clone();
        for _ in 0..3 {
            let before = session_fields(&session);
            // SAFETY: a live handle, used by this thread only; a C string.
            assert!(unsafe { asc_airplay_speaker_counters(handle, c_id.as_ptr(), &mut copied) });
            let after = session_fields(&session);
            let within = before
                .iter()
                .zip(&copied_fields(&copied))
                .zip(&after)
                .all(|((low, field), high)| low <= field && field <= high);
            assert!(within, "{before:?} {copied:?} {after:?}");
            assert_eq!(copied.sessions, 1);
        }

        let stream = inside(handle).sender.stream_counters();
        let before = stream.packets_encoded();
        let mut copied = AscAirPlayStreamCounters::default();
        // SAFETY: a live handle, used by this thread only.
        assert!(unsafe { asc_airplay_stream_counters(handle, &mut copied) });
        let after = stream.packets_encoded();
        assert!(
            before <= copied.packets_encoded && copied.packets_encoded <= after,
            "{before} {copied:?} {after}"
        );
        assert!(copied.packets_encoded > 0, "{copied:?}");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn a_targets_counters_sum_its_members_and_each_member_has_its_own() {
        let mut handle = create_with(quiet);
        let (left, right) = (pair_member(0x21, "0x2004"), pair_member(0x22, "0x4"));
        let found = audiosync_airplay::targets::find_targets([&left, &right]);
        let pair = found.first().cloned().expect("a pair");
        inside(handle).airplay2 = true;
        inside(handle).take_in(SenderEvent::Receiver(ReceiverEvent::Target(
            TargetChange::Updated(Box::new(pair.clone())),
        )));
        let pair_id = CString::new(pair.id.to_string()).expect("an ID");
        let left_id = CString::new(receiver_id(&left.key)).expect("an ID");
        let mut copied = stale_counters();
        // SAFETY: a live handle and NUL-terminated IDs.
        unsafe {
            assert!(!asc_airplay_speaker_counters(
                handle,
                left_id.as_ptr(),
                &mut copied
            ));
            assert!(asc_airplay_add_speaker(handle, pair_id.as_ptr(), 40.0));
            assert!(asc_airplay_speaker_counters(
                handle,
                pair_id.as_ptr(),
                &mut copied
            ));
            assert_eq!(copied.sessions, 2);
            assert!(asc_airplay_speaker_counters(
                handle,
                left_id.as_ptr(),
                &mut copied
            ));
            assert_eq!(copied.sessions, 1);
            assert!(asc_airplay_remove_speaker(handle, pair_id.as_ptr()));
            assert!(!asc_airplay_speaker_counters(
                handle,
                left_id.as_ptr(),
                &mut copied
            ));
            asc_airplay_destroy(&mut handle);
        }
    }

    #[test]
    fn the_hold_back_delays_every_speaker_up_to_the_sender_limit() {
        // SAFETY: a null handle is allowed.
        let null = unsafe { asc_airplay_set_hold_back(ptr::null_mut(), 500.0) };
        assert_eq!(null, 0.0);
        let receiver = Loopback::start();
        let id = "02005E005322";
        let mut handle = listing(vec![loopback_record(id, "Den", receiver.port)]);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert_eq!(
                f64::from(AIRPLAY_MAX_DELAY_MS),
                crate::policy::delay::MAX_DELAY_MS
            );
            assert_eq!(asc_airplay_set_hold_back(handle, 13_000.0), 13_000.0);
            assert_eq!(asc_airplay_set_hold_back(handle, 25_000.0), 20_000.0);
            assert_eq!(asc_airplay_set_hold_back(handle, f64::NAN), 0.0);
            assert_eq!(asc_airplay_set_hold_back(handle, -20.0), 0.0);
            assert_eq!(asc_airplay_set_hold_back(handle, 1000.0), 1000.0);
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 100.0));
        }
        let events = events_until(handle, |seen| {
            seen.iter()
                .any(|e| e.kind == AIRPLAY_EVENT_LATENCY && e.id == id)
        });
        // A speaker added later starts at L + the hold-back.
        let latency = events.last().unwrap();
        assert!((latency.latency_ms - 1100.0).abs() < 0.01, "{latency:?}");
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert_eq!(asc_airplay_set_hold_back(handle, 1250.0), 1250.0);
            assert!(asc_airplay_remove_speaker(handle, c_id.as_ptr()));
        }
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn adding_a_speaker_again_keeps_its_own_offset() {
        let receiver = Loopback::start();
        let id = "02005E005323";
        let mut handle = listing(vec![loopback_record(id, "Den", receiver.port)]);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert_eq!(asc_airplay_set_hold_back(handle, 1000.0), 1000.0);
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 100.0));
            assert_eq!(
                asc_airplay_set_speaker_offset(handle, c_id.as_ptr(), 500.0),
                500.0
            );
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 80.0));
        }
        assert_eq!(inside(handle).added[id].offset, Duration::from_millis(500));
        let events = events_until(handle, |seen| {
            seen.iter()
                .any(|e| e.kind == AIRPLAY_EVENT_LATENCY && e.id == id)
        });
        // L + the hold-back + its offset.
        let latency = events.last().unwrap();
        assert!((latency.latency_ms - 1600.0).abs() < 0.01, "{latency:?}");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn now_playing_reaches_a_speaker_that_shows_it_and_bad_input_is_refused() {
        let jpeg: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        let none = ptr::null::<c_char>();
        // SAFETY: null handles and pointers are part of the contract.
        unsafe {
            assert!(!asc_airplay_set_now_playing(
                ptr::null_mut(),
                c"Track One".as_ptr(),
                none,
                none,
                ptr::null(),
                0,
                ptr::null(),
                0
            ));
        }

        let receiver = Loopback::start();
        let id = "02005E005331";
        let mut txt = OPEN.to_vec();
        txt.push("md=0,1,2");
        let record = ServiceRecord {
            port: receiver.port,
            addresses: vec![ScopedAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST))],
            ..raop(id, "Den", &txt)
        };
        let mut handle = listing(vec![record]);
        let c_id = c_string(id);
        let not_utf8: [u8; 3] = [0xC3, 0x28, 0x00];
        let mut large = vec![0u8; audiosync_airplay::metadata::MAX_ARTWORK_BYTES + 1];
        large[..3].copy_from_slice(&[0xFF, 0xD8, 0xFF]);
        // SAFETY: a live handle, used by this thread only; C strings and
        // byte buffers of the lengths given.
        unsafe {
            assert!(
                !asc_airplay_set_now_playing(
                    handle,
                    not_utf8.as_ptr().cast(),
                    none,
                    none,
                    ptr::null(),
                    0,
                    ptr::null(),
                    0
                ),
                "a title that isn't UTF-8"
            );
            assert!(
                !asc_airplay_set_now_playing(
                    handle,
                    none,
                    none,
                    none,
                    ptr::null(),
                    4,
                    ptr::null(),
                    0
                ),
                "a length without artwork"
            );
            assert!(
                !asc_airplay_set_now_playing(
                    handle,
                    none,
                    none,
                    none,
                    b"GIF89a".as_ptr(),
                    6,
                    ptr::null(),
                    0
                ),
                "artwork that isn't a JPEG"
            );
            assert!(
                !asc_airplay_set_now_playing(
                    handle,
                    none,
                    none,
                    none,
                    large.as_ptr(),
                    large.len(),
                    ptr::null(),
                    0
                ),
                "artwork over 512 KiB"
            );
            assert!(
                asc_airplay_set_now_playing(
                    handle,
                    none,
                    none,
                    none,
                    ptr::null(),
                    0,
                    ptr::null(),
                    0
                ),
                "nothing playing"
            );
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 50.0));
        }
        let events = events_until(handle, |seen| has_state(seen, id, AIRPLAY_STATE_PLAYING));
        assert!(has_state(&events, id, AIRPLAY_STATE_PLAYING), "{events:?}");
        // SAFETY: a live handle, used by this thread only; C strings and a
        // byte buffer of the length given.
        unsafe {
            assert!(asc_airplay_set_now_playing(
                handle,
                c"Track One".as_ptr(),
                c"Some Artist".as_ptr(),
                c"Some Album".as_ptr(),
                jpeg.as_ptr(),
                jpeg.len(),
                ptr::null(),
                0
            ));
        }
        assert!(
            wait_for(|| receiver
                .bodies(Method::SetParameter)
                .iter()
                .any(|body| body.contains("Track One")
                    && body.contains("Some Artist")
                    && !body.contains("Some Album"))),
            "{:?}",
            receiver.bodies(Method::SetParameter)
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S272
    #[test]
    fn now_playing_carries_two_images_and_an_airplay1_speaker_gets_the_small_one() {
        let jpeg = |fill: u8, len: usize| [&[0xFF, 0xD8, 0xFF][..], &vec![fill; len]].concat();
        let (large, small) = (jpeg(b'L', 300), jpeg(b'S', 100));
        let none = ptr::null::<c_char>();
        let receiver = Loopback::start();
        let id = "02005E005333";
        let mut txt = OPEN.to_vec();
        txt.push("md=0,1,2");
        let record = ServiceRecord {
            port: receiver.port,
            addresses: vec![ScopedAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST))],
            ..raop(id, "Den", &txt)
        };
        let mut handle = listing(vec![record]);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only, nothing else
        // running on it; byte buffers of the lengths given.
        unsafe {
            assert!(asc_airplay_set_now_playing(
                handle,
                none,
                none,
                none,
                large.as_ptr(),
                large.len(),
                ptr::null(),
                0
            ));
            assert_eq!(
                (*handle).now_playing.artwork,
                Some(Artwork::single(large.clone())),
                "one image serves both paths"
            );
            assert!(
                !asc_airplay_set_now_playing(
                    handle,
                    none,
                    none,
                    none,
                    large.as_ptr(),
                    large.len(),
                    b"GIF89a".as_ptr(),
                    6
                ),
                "a small image that isn't a JPEG"
            );
            assert!(
                !asc_airplay_set_now_playing(
                    handle,
                    none,
                    none,
                    none,
                    large.as_ptr(),
                    large.len(),
                    ptr::null(),
                    4
                ),
                "a length without a small image"
            );
            assert!(asc_airplay_set_now_playing(
                handle,
                none,
                none,
                none,
                large.as_ptr(),
                large.len(),
                small.as_ptr(),
                small.len()
            ));
            assert_eq!(
                (*handle).now_playing.artwork,
                Some(Artwork {
                    large: large.clone(),
                    small: small.clone()
                })
            );
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 50.0));
        }
        let events = events_until(handle, |seen| has_state(seen, id, AIRPLAY_STATE_PLAYING));
        assert!(has_state(&events, id, AIRPLAY_STATE_PLAYING), "{events:?}");
        let small_text = String::from_utf8_lossy(&small).into_owned();
        assert!(
            wait_for(|| receiver.bodies(Method::SetParameter).contains(&small_text)),
            "{:?}",
            receiver.bodies(Method::SetParameter)
        );
        let large_text = String::from_utf8_lossy(&large).into_owned();
        assert!(!receiver.bodies(Method::SetParameter).contains(&large_text));
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn host_progress_needs_a_length_and_keeps_elapsed_within_it() {
        let progress = |elapsed: u64, length: u64| Progress {
            elapsed: Duration::from_millis(elapsed),
            length: Duration::from_millis(length),
        };
        assert_eq!(
            host_progress(30_000.0, 200_000.0),
            Some(progress(30_000, 200_000))
        );
        assert_eq!(host_progress(-5.0, 1000.0), Some(progress(0, 1000)));
        assert_eq!(host_progress(f64::NAN, 1000.0), Some(progress(0, 1000)));
        assert_eq!(host_progress(9000.0, 1000.0), Some(progress(1000, 1000)));
        for length in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::MAX] {
            assert_eq!(host_progress(10.0, length), None, "{length}");
        }
        assert_eq!(
            moved_on(progress(1000, 5000), Duration::from_secs(2)),
            progress(3000, 5000)
        );
        assert_eq!(
            moved_on(progress(4000, 5000), Duration::from_secs(2)),
            progress(5000, 5000)
        );
    }

    #[test]
    fn progress_reaches_a_speaker_as_rtp_bounds_and_a_new_track_drops_it() {
        // SAFETY: a null handle is part of the contract.
        assert!(!unsafe { asc_airplay_set_progress(ptr::null_mut(), 0.0, 1000.0) });

        let receiver = Loopback::start();
        let id = "02005E005332";
        let mut txt = OPEN.to_vec();
        txt.push("md=0,1,2");
        let record = ServiceRecord {
            port: receiver.port,
            addresses: vec![ScopedAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST))],
            ..raop(id, "Den", &txt)
        };
        let mut handle = listing(vec![record]);
        let c_id = c_string(id);
        let none = ptr::null::<c_char>();
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 50.0)) };
        let events = events_until(handle, |seen| has_state(seen, id, AIRPLAY_STATE_PLAYING));
        assert!(has_state(&events, id, AIRPLAY_STATE_PLAYING), "{events:?}");
        let progress_bodies = || -> Vec<[u32; 3]> {
            receiver
                .bodies(Method::SetParameter)
                .iter()
                .filter_map(|body| body.strip_prefix("progress: "))
                .map(|bounds| {
                    let bounds: Vec<u32> = bounds
                        .trim()
                        .split('/')
                        .map(|n| n.parse().unwrap())
                        .collect();
                    [bounds[0], bounds[1], bounds[2]]
                })
                .collect()
        };
        // SAFETY: a live handle, used by this thread only; C strings.
        unsafe {
            assert!(asc_airplay_set_now_playing(
                handle,
                c"Track One".as_ptr(),
                none,
                none,
                ptr::null(),
                0,
                ptr::null(),
                0
            ));
            assert!(asc_airplay_set_progress(handle, 30_000.0, 200_000.0));
        }
        assert!(wait_for(|| !progress_bodies().is_empty()));
        let [start, current, end] = progress_bodies()[0];
        assert_eq!(current.wrapping_sub(start), 30 * SAMPLE_RATE);
        assert_eq!(end.wrapping_sub(start), 200 * SAMPLE_RATE);

        // SAFETY: a live handle, used by this thread only, nothing else
        // running on it; C strings.
        unsafe {
            assert!(asc_airplay_set_now_playing(
                handle,
                c"Track One".as_ptr(),
                none,
                none,
                ptr::null(),
                0,
                ptr::null(),
                0
            ));
            assert!((*handle).now_playing.progress.is_some(), "the same track");
            assert!(asc_airplay_set_now_playing(
                handle,
                c"Track Two".as_ptr(),
                none,
                none,
                ptr::null(),
                0,
                ptr::null(),
                0
            ));
            assert!((*handle).now_playing.progress.is_none(), "another track");
            assert!(asc_airplay_set_progress(handle, 0.0, 0.0));
            assert!(asc_airplay_set_now_playing(
                handle,
                c"Track Three".as_ptr(),
                none,
                none,
                ptr::null(),
                0,
                ptr::null(),
                0
            ));
        }
        // Each request follows the one before on the connection, so once
        // the third track arrives, every progress sent before it has too.
        assert!(wait_for(|| receiver
            .bodies(Method::SetParameter)
            .iter()
            .any(|body| body.contains("Track Three"))));
        assert_eq!(progress_bodies().len(), 2, "the same track's, then none");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn a_receivers_name_and_model_reach_the_host_without_hidden_characters() {
        let mut handle = asc_airplay_create();
        let txt = ["txtvers=1", "et=0", "am=Speaker\u{202E}1,1\n\u{200B}"];
        start_with(
            handle,
            vec![BrowseEvent::Resolved(raop(
                "02005E005342",
                "Hall\nWay\u{2067}",
                &txt,
            ))],
        );
        let seen = next(handle, 1);
        let shown: Vec<(&str, &str, &str)> = seen
            .iter()
            .map(|s| (s.id.as_str(), s.name.as_str(), s.model.as_str()))
            .collect();
        assert_eq!(shown, [("02005E005342", "Hall Way", "Speaker1,1")]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn receiver_and_event_strings_stay_valid_independently() {
        let mut handle = asc_airplay_create();
        start_with(
            handle,
            vec![BrowseEvent::Resolved(raop("02005E005341", "Hall", OPEN))],
        );
        let mut event = blank_event();
        let until = Instant::now() + Duration::from_secs(10);
        // SAFETY: a live handle, used by this thread only; a local out struct.
        while !unsafe { asc_airplay_next_event(handle, &mut event) } && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut receiver = empty();
        let until = Instant::now() + Duration::from_secs(10);
        // SAFETY: as above.
        while !unsafe { asc_airplay_next_receiver(handle, &mut receiver) } && Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        // Taking a receiver leaves the last event's strings alone.
        assert_eq!(event.kind, AIRPLAY_EVENT_TIMELINE);
        assert_eq!(
            (text(event.id), text(event.detail)),
            (String::new(), String::new())
        );
        assert_eq!(text(receiver.name), "Hall");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn the_input_is_handed_over_once_and_resamples_to_44_1_khz() {
        let mut handle = asc_airplay_create();
        // SAFETY: a live handle, used by this thread only.
        let mut input = unsafe { asc_airplay_take_input(handle) };
        assert!(!input.is_null());
        // SAFETY: as above.
        assert!(unsafe { asc_airplay_take_input(handle) }.is_null(), "once");
        let block = vec![0.25f32; 4800 * 2];
        // SAFETY: a live input, written by this thread only; `block` holds
        // 4800 stereo frames.
        unsafe {
            assert_eq!(
                asc_airplay_input_write(input, block.as_ptr(), 4800),
                0,
                "dropped until a rate is set"
            );
            for rate in [f64::NAN, 0.0, 7_999.0, 384_001.0, 1e12, -48_000.0] {
                assert!(!asc_airplay_input_set_rate(input, rate), "{rate}");
            }
            assert!(asc_airplay_input_set_rate(input, 48_000.0));
            // 100 ms at 48 kHz become 100 ms at 44.1 kHz: ceil(4800 × 44 100
            // / 48 000) frames (S85).
            assert_eq!(asc_airplay_input_write(input, block.as_ptr(), 4800), 4410);
            assert_eq!(asc_airplay_input_write(input, block.as_ptr(), 4800), 4410);
            // A null buffer with frames, or an odd count of no frames, is
            // nothing.
            assert_eq!(asc_airplay_input_write(input, ptr::null(), 10), 0);
            assert_eq!(asc_airplay_input_write(input, block.as_ptr(), 0), 0);
            assert!(asc_airplay_input_set_rate(input, 44_100.4));
            assert_eq!(asc_airplay_input_write(input, block.as_ptr(), 441), 441);
        }
        // The input outlives its sender; its audio then goes nowhere.
        // SAFETY: each handle destroyed once, by this thread.
        unsafe {
            asc_airplay_destroy(&mut handle);
            assert_eq!(asc_airplay_input_write(input, block.as_ptr(), 441), 441);
            asc_airplay_input_destroy(&mut input);
            assert!(input.is_null());
            asc_airplay_input_destroy(&mut input);
        }
    }

    // covers: S289
    #[test]
    fn speaker_volume_spreads_the_product_of_both_sliders_over_30_db() {
        let no_zone = NO_ZONE_POSITION;
        assert_eq!(speaker_volume(100.0, no_zone), Volume::Db(0.0));
        let lowest = speaker_volume(1.0, no_zone).wire_db();
        assert!(
            (lowest + 29.7).abs() < 1e-9,
            "level 1 is -29.7 dB: {lowest}"
        );
        assert_eq!(speaker_volume(50.0, no_zone), Volume::Db(-15.0));
        assert_eq!(speaker_volume(100.0, 50.0), Volume::Db(-15.0));
        assert_eq!(speaker_volume(0.0, no_zone), Volume::Muted);
        assert_eq!(speaker_volume(100.0, 0.0), Volume::Muted);
        assert_eq!(speaker_volume(150.0, 200.0), Volume::Db(0.0), "clamped");
        assert_eq!(speaker_volume(-5.0, no_zone), Volume::Muted, "clamped");
    }

    // covers: S249
    #[test]
    fn the_airplay_level_is_own_times_zone() {
        assert_eq!(speaker_volume(80.0, 50.0), Volume::Db(-18.0));
        assert_eq!(speaker_volume(100.0, 25.0), Volume::Db(-22.5));
        assert_eq!(speaker_volume(100.0, 0.0), Volume::Muted, "zone 0");
        for own in [80.0, 37.0, 1.0, 0.0] {
            let before = (own / 100.0_f64).clamp(0.0, 1.0);
            let expected = if before > 0.0 {
                Volume::Db(MIN_DB * (1.0 - before))
            } else {
                Volume::Muted
            };
            assert_eq!(
                speaker_volume(own, NO_ZONE_POSITION),
                expected,
                "no zone: as before zones"
            );
        }
    }

    // covers: S252, S518
    #[test]
    fn a_zone_and_an_own_volume_set_together_give_the_speaker_one_level() {
        let mut handle = create_with(quiet);
        let id = "02005E005368";
        let c_id = c_string(id);
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x68]));
        // SAFETY: a live handle, used by this thread only; a C string.
        let set = |zone, own| unsafe {
            asc_airplay_set_zone_and_own_volume(handle, c_id.as_ptr(), zone, own)
        };
        assert!(set(0.0, 50.0), "before it is added");
        add_for_volume(handle, id, key.clone(), 50.0);
        // SAFETY: as above.
        unsafe { asc_airplay_read_volumes(handle) };
        report_volume(handle, &key, -6.0);
        let level = || inside(handle).added[id].level;
        assert!((level() - 80.0).abs() < 1e-9, "set on the speaker itself");
        assert!(!just_sent(handle, id), "read, not sent");

        assert!(set(100.0, 80.0));
        assert!(!just_sent(handle, id), "out of the zone at that level");
        assert!((level() - 80.0).abs() < 1e-9);
        assert_eq!(inside(handle).added[id].position, 80.0);
        assert!(!inside(handle).zones.contains_key(id));

        assert!(set(50.0, 50.0));
        assert!(just_sent(handle, id));
        assert!((level() - 25.0).abs() < 1e-9, "{}", level());
        assert!(!set(f64::NAN, 50.0) && !set(50.0, f64::NAN));
        // SAFETY: a null ID is refused; the handle is destroyed once, by this thread.
        unsafe {
            assert!(!asc_airplay_set_zone_and_own_volume(
                handle,
                ptr::null(),
                50.0,
                50.0
            ));
            asc_airplay_destroy(&mut handle);
        }
    }

    // covers: S250
    #[test]
    fn a_read_back_at_zone_50_restores_the_own_volume() {
        let mut handle = create_with(quiet);
        let id = "02005E005366";
        let c_id = c_string(id);
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x66]));
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_zone_volume(handle, c_id.as_ptr(), 50.0)) };
        add_for_volume(handle, id, key.clone(), 50.0);
        // SAFETY: as above.
        unsafe { asc_airplay_read_volumes(handle) };
        // Its own level back: 50 × 50 % is −22.5 dB, nothing moved.
        report_volume(handle, &key, -22.5);
        assert!(inside(handle).events.is_empty());
        // SAFETY: as above.
        unsafe { asc_airplay_read_volumes(handle) };
        // −18 dB is level 0.4: own 0.4 ÷ 0.5, so 80.
        report_volume(handle, &key, -18.0);
        let events = events_until(handle, |events| !events.is_empty());
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].kind, AIRPLAY_EVENT_VOLUME);
        assert_eq!(events[0].volume, 80.0);
        assert_eq!(inside(handle).added[id].position, 80.0);
        assert_eq!(inside(handle).zones[id], 50.0, "the zone stays");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S250, S290
    #[test]
    fn a_read_back_with_zone_0_leaves_the_own_volume() {
        let mut handle = create_with(quiet);
        let id = "02005E005367";
        let c_id = c_string(id);
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x67]));
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_zone_volume(handle, c_id.as_ptr(), 0.0)) };
        add_for_volume(handle, id, key.clone(), 50.0);
        // SAFETY: as above.
        unsafe { asc_airplay_read_volumes(handle) };
        report_volume(handle, &key, -6.0);
        // The row shows the speaker's level; the own volume stays.
        let levels: Vec<(String, f64, f64)> = inside(handle)
            .events
            .drain(..)
            .filter_map(|(_, pending)| match pending {
                Pending::Volume(id, position, level) => Some((id, position, level)),
                _ => None,
            })
            .collect();
        assert_eq!(levels, vec![(id.to_owned(), 50.0, 80.0)]);
        assert_eq!(inside(handle).added[id].position, 50.0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// The host's last set of `id` was `ago` back.
    fn set_ago(handle: *mut AscAirPlay, id: &str, ago: Duration) {
        inside(handle)
            .added
            .get_mut(id)
            .expect("added")
            .volume_set_at = Instant::now().checked_sub(ago);
    }

    fn read_back(handle: *mut AscAirPlay, key: &DeviceKey, db: f64) {
        // SAFETY: a live handle, used by this thread only.
        unsafe { asc_airplay_read_volumes(handle) };
        report_volume(handle, key, db);
    }

    // covers: S291
    #[test]
    fn the_first_read_near_a_sent_level_is_its_echo_and_the_baseline() {
        let mut handle = create_with(quiet);
        let id = "02005E005370";
        let c_id = c_string(id);
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x70]));
        add_for_volume(handle, id, key.clone(), 50.0);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_volume(handle, c_id.as_ptr(), 10.0)) };
        // Sent −27 dB; the speaker rounds it on the same row: its echo, however late.
        set_ago(handle, id, Duration::from_secs(10));
        read_back(handle, &key, -26.97);
        assert_eq!(inside(handle).added[id].position, 10.0);
        read_back(handle, &key, -26.97);
        assert_eq!(inside(handle).added[id].position, 10.0);
        assert!(volume_events(handle).is_empty());
        // Two presses down from the baseline: level 8, so own 8.
        read_back(handle, &key, -27.6);
        assert_eq!(own_of(handle, id), 8.0);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 8.0)]);
        // More than 0.5 dB from a level just sent is a change at once.
        // SAFETY: as above.
        unsafe { assert!(asc_airplay_set_volume(handle, c_id.as_ptr(), 10.0)) };
        read_back(handle, &key, -26.4);
        assert_eq!(own_of(handle, id), 12.0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S291
    #[test]
    fn only_a_playing_speaker_is_read() {
        let mut handle = create_with(quiet);
        let id = "02005E005377";
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x77]));
        add_for_volume(handle, id, key.clone(), 50.0);
        let state = |state| SenderEvent::Speaker {
            key: key.clone(),
            event: SpeakerEvent::State(state),
        };
        inside(handle).take_in(state(SpeakerState::Stopped));
        // SAFETY: a live handle, used by this thread only.
        unsafe { asc_airplay_read_volumes(handle) };
        assert!(!inside(handle).added[id].reads.reading);
        inside(handle).take_in(state(SpeakerState::Playing));
        // SAFETY: as above.
        unsafe { asc_airplay_read_volumes(handle) };
        assert!(inside(handle).added[id].reads.reading);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S290, S291
    #[test]
    fn each_new_reading_reaches_the_host_unrounded() {
        let mut handle = create_with(quiet);
        let id = "02005E005377";
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x77]));
        add_for_volume(handle, id, key.clone(), 50.0);
        let rows = |handle: *mut AscAirPlay| -> Vec<(f64, f64)> {
            inside(handle)
                .events
                .drain(..)
                .filter_map(|(_, pending)| match pending {
                    Pending::Volume(_, position, level) => Some((nine(position), row_level(level))),
                    _ => None,
                })
                .collect()
        };
        // Level 20.6: own 20.6 unrounded, row 20.
        read_back(handle, &key, -23.82);
        assert_eq!(rows(handle), vec![(20.6, 20.0)]);
        read_back(handle, &key, -23.82);
        assert!(rows(handle).is_empty());
        // Level 21: own 21, row 21.
        read_back(handle, &key, -23.7);
        assert_eq!(rows(handle), vec![(21.0, 21.0)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S290, S291
    #[test]
    fn a_row_move_on_a_0_6_db_grid_keeps_the_row_until_the_speaker_moves() {
        let mut handle = create_with(quiet);
        let id = "02005E005376";
        let c_id = c_string(id);
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x76]));
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_zone_volume(handle, c_id.as_ptr(), 63.0)) };
        add_for_volume(handle, id, key.clone(), 50.0);
        // The row moved to 20 in a zone at 63: own 20 ÷ 0.63, level 20 sent.
        let moved = crate::volume::row_move(20.0, 63.0).expect("k above 0");
        // SAFETY: as above; a C string.
        unsafe {
            assert!(asc_airplay_set_device_level(
                handle,
                c_id.as_ptr(),
                moved.own_position,
                moved.device_level
            ));
        }
        assert_eq!(own_of(handle, id), nine(20.0 / 0.63));
        assert_eq!(inside(handle).added[id].read_back.echo_of(), Some(-24.0));
        // The television reads −24 back on its 0.6 dB grid: no event.
        read_back(handle, &key, -24.000_001);
        read_back(handle, &key, -24.000_001);
        assert!(volume_events(handle).is_empty());
        assert_eq!(own_of(handle, id), nine(20.0 / 0.63));
        // Its remote moves it to −23.6 dB: level 21.3, row 21, own 21.3 ÷ 0.63.
        read_back(handle, &key, -23.6);
        let levels: Vec<(f64, f64)> = inside(handle)
            .events
            .drain(..)
            .filter_map(|(_, pending)| match pending {
                Pending::Volume(_, position, level) => Some((nine(position), row_level(level))),
                _ => None,
            })
            .collect();
        let own = (-23.6 + 30.0) / 0.3 / 0.63;
        assert_eq!(levels, vec![(nine(own), 21.0)]);
        // A master move keeps the own volume and sends nothing (S413).
        let before = inside(handle).added[id].read_back.echo_of();
        // SAFETY: as above.
        unsafe { asc_airplay_set_master(handle, 50.0) };
        assert_eq!(own_of(handle, id), nine(own));
        assert_eq!(inside(handle).added[id].read_back.echo_of(), before);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S271
    #[test]
    fn a_read_back_while_the_slider_is_dragged_is_ignored() {
        let mut handle = create_with(quiet);
        let id = "02005E005371";
        let c_id = c_string(id);
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x71]));
        add_for_volume(handle, id, key.clone(), 50.0);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_set_volume_dragging(handle, c_id.as_ptr(), true));
            assert!(!asc_airplay_set_volume_dragging(handle, ptr::null(), true));
        }
        read_back(handle, &key, -6.0);
        assert_eq!(inside(handle).added[id].position, 50.0);
        // A read asked during the drag and answered after it is dropped too.
        // SAFETY: as above.
        unsafe {
            asc_airplay_read_volumes(handle);
            assert!(asc_airplay_set_volume_dragging(
                handle,
                c_id.as_ptr(),
                false
            ));
        }
        report_volume(handle, &key, -6.0);
        assert_eq!(inside(handle).added[id].position, 50.0);
        read_back(handle, &key, -6.0);
        assert_eq!(inside(handle).added[id].position, 80.0);
        // A row closed mid-drag never lets go; turning the speaker off and
        // on starts it undragged.
        // SAFETY: as above.
        unsafe {
            assert!(asc_airplay_set_volume_dragging(handle, c_id.as_ptr(), true));
            assert!(asc_airplay_remove_speaker(handle, c_id.as_ptr()));
        }
        add_for_volume(handle, id, key.clone(), 50.0);
        read_back(handle, &key, -6.0);
        assert_eq!(inside(handle).added[id].position, 80.0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S250, S271
    #[test]
    fn a_read_back_one_remote_step_away_moves_only_that_speakers_volume() {
        let mut handle = create_with(quiet);
        let (a, b) = ("02005E005372", "02005E005373");
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x72]));
        let other = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x73]));
        let c_a = c_string(a);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_zone_volume(handle, c_a.as_ptr(), 50.0)) };
        add_for_volume(handle, a, key.clone(), 50.0);
        add_for_volume(handle, b, other, 50.0);
        // Sent −22.5 dB (level 0.25), read back as its echo; one press up
        // is −22.2 dB, level 0.26, so 0.26 ÷ 0.5 = 52.
        read_back(handle, &key, -22.5);
        read_back(handle, &key, -22.2);
        let events = events_until(handle, |events| {
            events.iter().any(|e| e.kind == AIRPLAY_EVENT_VOLUME)
        });
        let volumes: Vec<&Event> = events
            .iter()
            .filter(|e| e.kind == AIRPLAY_EVENT_VOLUME)
            .collect();
        assert_eq!(volumes.len(), 1, "{events:?}");
        assert_eq!((volumes[0].id.as_str(), nine(volumes[0].volume)), (a, 52.0));
        assert_eq!(own_of(handle, a), 52.0);
        assert_eq!(inside(handle).added[b].position, 50.0);
        // With the zone at 0 every position sounds the same: the row stays.
        // SAFETY: as above.
        unsafe { assert!(asc_airplay_set_zone_volume(handle, c_a.as_ptr(), 0.0)) };
        set_ago(handle, a, Duration::from_secs(4));
        read_back(handle, &key, -144.0);
        assert_eq!(own_of(handle, a), 52.0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn latency_event_carries_receiver_latency_us_and_sources() {
        let mut handle = create_with(quiet);
        let id = "02005E005375";
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x75]));
        add_for_volume(handle, id, key.clone(), 50.0);
        let latency = |frames, us, sources| SpeakerLatency {
            arrival_to_sound: Duration::from_millis(1750),
            receiver_latency_frames: frames,
            receiver_latency_us: us,
            receiver_latency_sources: sources,
            first_sound: Instant::now(),
        };
        let reported = latency(
            Some(11_025),
            400_000,
            LatencySources::AUDIO_LATENCY.union(LatencySources::AUDIO_LATENCIES),
        );
        for event in [reported, latency(None, 0, LatencySources::NONE)] {
            inside(handle).take_in(SenderEvent::Speaker {
                key: key.clone(),
                event: SpeakerEvent::Latency(event),
            });
        }
        let events = events_until(handle, |events| {
            events
                .iter()
                .filter(|e| e.kind == AIRPLAY_EVENT_LATENCY)
                .count()
                == 2
        });
        let latencies: Vec<(i64, i64, u32)> = events
            .iter()
            .filter(|e| e.kind == AIRPLAY_EVENT_LATENCY && e.id == id)
            .map(|e| {
                (
                    e.receiver_latency_frames,
                    e.receiver_latency_us,
                    e.receiver_latency_sources,
                )
            })
            .collect();
        assert_eq!(
            latencies,
            [
                (
                    11_025,
                    400_000,
                    AIRPLAY_LATENCY_SOURCE_AUDIO_LATENCY | AIRPLAY_LATENCY_SOURCE_AUDIO_LATENCIES
                ),
                (-1, 0, 0)
            ]
        );

        // A shortfall is a warning that names R_s and Lf; a held Lf is its
        // own event.
        inside(handle).take_in(SenderEvent::Speaker {
            key: key.clone(),
            event: SpeakerEvent::Warning(Warning::LatencyShortfall {
                reported_us: 1_800_000,
                latency_frames: 77_175,
            }),
        });
        inside(handle).take_in(SenderEvent::LatencyHeld { frames: 88_200 });
        let events = events_until(handle, |events| {
            events.iter().any(|e| e.kind == AIRPLAY_EVENT_LATENCY_HELD)
        });
        let warning = events
            .iter()
            .find(|e| e.kind == AIRPLAY_EVENT_WARNING)
            .expect("warning");
        assert_eq!(warning.warning, AIRPLAY_WARNING_LATENCY_SHORTFALL);
        assert!(warning.detail.contains("1800 ms") && warning.detail.contains("77175"));
        let held = events
            .iter()
            .find(|e| e.kind == AIRPLAY_EVENT_LATENCY_HELD)
            .expect("held");
        assert!((held.latency_ms - 2000.0).abs() < 1e-9);

        // The host's own delay per speaker sits on top of the hold-back.
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert_eq!(
                asc_airplay_set_speaker_offset(handle, c_id.as_ptr(), 170.0),
                170.0
            );
            assert_eq!(
                asc_airplay_set_speaker_offset(handle, c_id.as_ptr(), -5.0),
                0.0
            );
            assert_eq!(
                asc_airplay_set_speaker_offset(handle, c_id.as_ptr(), f64::NAN),
                0.0
            );
            assert_eq!(
                asc_airplay_set_speaker_offset(handle, c_id.as_ptr(), 30_000.0),
                20_000.0
            );
            let other = c_string("02005E0053FF");
            assert_eq!(
                asc_airplay_set_speaker_offset(handle, other.as_ptr(), 10.0),
                -1.0
            );
            assert_eq!(
                asc_airplay_set_speaker_offset(handle, ptr::null(), 10.0),
                -1.0
            );
            assert_eq!(
                asc_airplay_set_speaker_offset(ptr::null_mut(), c_id.as_ptr(), 10.0),
                -1.0
            );
            assert!(!asc_airplay_sounding(ptr::null()));
            assert!(!asc_airplay_sounding(handle));
        }
        assert_eq!(inside(handle).added[id].offset, MAX_DELAY);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S271
    #[test]
    fn a_speaker_whose_reads_stopped_is_not_asked_again() {
        let mut handle = create_with(quiet);
        let id = "02005E005374";
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x74]));
        add_for_volume(handle, id, key.clone(), 50.0);
        // SAFETY: a live handle, used by this thread only.
        unsafe { asc_airplay_read_volumes(handle) };
        assert!(inside(handle).added[id].reads.reading);
        inside(handle).take_in(SenderEvent::Speaker {
            key: key.clone(),
            event: SpeakerEvent::Warning(Warning::VolumeReadsStopped),
        });
        let events = events_until(handle, |events| {
            events.iter().any(|e| e.kind == AIRPLAY_EVENT_WARNING)
        });
        assert!(
            events.iter().any(|e| e.kind == AIRPLAY_EVENT_WARNING
                && e.warning == AIRPLAY_WARNING_VOLUME_READS_STOPPED),
            "{events:?}"
        );
        report_volume(handle, &key, -6.0);
        // SAFETY: as above.
        unsafe { asc_airplay_read_volumes(handle) };
        assert!(!inside(handle).added[id].reads.reading);
        assert_eq!(inside(handle).added[id].position, 50.0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S271
    #[test]
    fn a_new_session_asks_a_speaker_whose_reads_stopped_again() {
        let refused = Warning::RequestFailed {
            method: Method::GetParameter,
            status: 501,
        };
        let retrying = SpeakerState::Retrying { at: Instant::now() };
        for (warning, states) in [
            (
                Warning::VolumeReadsStopped,
                vec![retrying, SpeakerState::Connecting, SpeakerState::Playing],
            ),
            (
                refused,
                vec![SpeakerState::Connecting, SpeakerState::Playing],
            ),
        ] {
            let mut handle = create_with(quiet);
            let id = "02005E005379";
            let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x79]));
            add_for_volume(handle, id, key.clone(), 50.0);
            inside(handle).take_in(SenderEvent::Speaker {
                key: key.clone(),
                event: SpeakerEvent::Warning(warning.clone()),
            });
            for state in states {
                inside(handle).take_in(SenderEvent::Speaker {
                    key: key.clone(),
                    event: SpeakerEvent::State(state),
                });
            }
            // SAFETY: a live handle, used by this thread only.
            unsafe { asc_airplay_read_volumes(handle) };
            assert!(inside(handle).added[id].reads.reading, "{warning:?}");
            // SAFETY: destroyed once, by this thread.
            unsafe { asc_airplay_destroy(&mut handle) };
        }
    }

    // covers: S249
    #[test]
    fn bad_zone_volumes_change_nothing() {
        let mut handle = create_with(quiet);
        let c_id = c_string("02005E005368");
        // SAFETY: a null handle and ID are refused; a live handle, used by
        // this thread only; a C string.
        unsafe {
            assert!(!asc_airplay_set_zone_volume(
                ptr::null_mut(),
                c_id.as_ptr(),
                50.0
            ));
            assert!(!asc_airplay_set_zone_volume(handle, ptr::null(), 50.0));
            assert!(!asc_airplay_set_zone_volume(
                handle,
                c_id.as_ptr(),
                f64::NAN
            ));
            assert!(asc_airplay_set_zone_volume(handle, c_id.as_ptr(), 150.0));
        }
        assert!(inside(handle).zones.is_empty(), "150 is clamped to no zone");
        // SAFETY: as above.
        unsafe {
            assert!(asc_airplay_set_zone_volume(handle, c_id.as_ptr(), 40.0));
            assert!(asc_airplay_set_zone_volume(handle, c_id.as_ptr(), 100.0));
        }
        assert!(inside(handle).zones.is_empty(), "back to no zone");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn user_reasons_have_their_codes() {
        assert_eq!(
            error_code(UserReason::Unsupported(UnsupportedReason::Codec)),
            (AIRPLAY_ERROR_UNSUPPORTED, AIRPLAY_REASON_CODEC)
        );
        let codes: Vec<i32> = [
            UserReason::NotResponding,
            UserReason::ConnectionLost,
            UserReason::Busy,
            UserReason::Refused,
            UserReason::Incompatible,
            UserReason::PasswordRequired,
            UserReason::WrongPassword,
            UserReason::PairingRequired,
            UserReason::Unsupported(UnsupportedReason::AirPlay2Only),
        ]
        .into_iter()
        .map(|reason| error_code(reason).0)
        .collect();
        assert_eq!(codes, (1..=9).collect::<Vec<i32>>());
        assert_eq!(
            error_code(UserReason::ReceiverUnverified),
            (AIRPLAY_ERROR_RECEIVER_UNVERIFIED, AIRPLAY_REASON_NONE)
        );
        assert_eq!(
            error_code(UserReason::CodeRefused),
            (AIRPLAY_ERROR_CODE_REFUSED, AIRPLAY_REASON_NONE)
        );
        assert_eq!(
            error_code(UserReason::Unsupported(UnsupportedReason::Timing)),
            (AIRPLAY_ERROR_UNSUPPORTED, AIRPLAY_REASON_TIMING)
        );
        assert_eq!(
            error_code(UserReason::Unsupported(
                UnsupportedReason::TooManyAirPlay2Sessions
            )),
            (AIRPLAY_ERROR_UNSUPPORTED, AIRPLAY_REASON_TOO_MANY_AIRPLAY2)
        );
        assert_eq!(
            error_code(UserReason::Unsupported(UnsupportedReason::PtpOtherNetwork)),
            (AIRPLAY_ERROR_UNSUPPORTED, AIRPLAY_REASON_PTP_OTHER_NETWORK)
        );
    }

    /// A browser whose first poll panics on the driver thread, as a bug in
    /// discovery would.
    struct Panicking;

    impl Browser for Panicking {
        fn poll_event(&mut self) -> Option<BrowseEvent> {
            panic!("a bug in discovery (test)");
        }
    }

    thread_local! {
        /// The next guarded call on this thread panics inside its guard.
        pub(super) static PANIC_NEXT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Handles this thread creates retry a receiver's close at once:
        /// it stands for any loss (P142), not a takeover (P249).
        pub(super) static NO_EVIDENCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// The next guarded call on this thread panics inside its guard.
    fn panic_in_next_call() {
        PANIC_NEXT.with(|next| next.set(true));
    }

    fn failure_event() -> Event {
        Event {
            kind: AIRPLAY_EVENT_FAILED,
            id: String::new(),
            state: 0,
            error: 0,
            unsupported: AIRPLAY_REASON_NONE,
            retry_ms: -1,
            latency_ms: 0.0,
            receiver_latency_frames: -1,
            restarted: false,
            detail: String::new(),
            volume: 0.0,
            warning: 0,
            remote: 0,
            receiver_latency_us: 0,
            receiver_latency_sources: 0,
            device_level: 0.0,
        }
    }

    /// `event` with an empty detail: a failure's detail is checked on its
    /// own (S205).
    fn without_detail(event: &Event) -> Event {
        Event {
            detail: String::new(),
            ..event.clone()
        }
    }

    fn failed(events: &[Event]) -> bool {
        events
            .iter()
            .any(|event| event.kind == AIRPLAY_EVENT_FAILED)
    }

    #[test]
    fn a_panic_inside_a_call_returns_its_failure_value_and_kills_the_handle() {
        panic_in_next_call();
        assert!(asc_airplay_create().is_null(), "a create that panics");
        let mut handle = asc_airplay_create();
        assert!(!handle.is_null());
        let first = events_until(handle, |seen| !seen.is_empty());
        assert_eq!(first.len(), 1, "{first:?}");
        assert_eq!(first[0].kind, AIRPLAY_EVENT_TIMELINE);
        panic_in_next_call();
        // SAFETY: a live handle, used by this thread only.
        let latency = unsafe { asc_airplay_latency_ms(handle) };
        assert_eq!(latency, 0.0, "the call that panicked returns 0");
        // SAFETY: as above; the handle is dead, not freed.
        unsafe {
            assert_eq!(asc_airplay_latency_ms(handle), 0.0);
            assert!(!asc_airplay_start_discovery(handle));
            assert!(!asc_airplay_add_speaker(
                handle,
                c"02005E005301".as_ptr(),
                50.0
            ));
            assert!(asc_airplay_take_input(handle).is_null());
            asc_airplay_set_master(handle, 50.0);
            asc_airplay_pause(handle);
            asc_airplay_resume(handle);
            let mut receiver = empty();
            assert!(!asc_airplay_next_receiver(handle, &mut receiver));
        }
        let events = events_until(handle, |seen| !seen.is_empty());
        assert_eq!(
            events.iter().map(without_detail).collect::<Vec<_>>(),
            [failure_event()],
            "the failure, once, and only it"
        );
        let mut raw = blank_event();
        // SAFETY: as above; a local out struct.
        let more = unsafe { asc_airplay_next_event(handle, &mut raw) };
        assert!(!more, "nothing after it");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        assert!(handle.is_null());
    }

    #[test]
    fn a_panic_while_taking_an_event_reports_the_failure_at_once() {
        let mut handle = asc_airplay_create();
        panic_in_next_call();
        let mut raw = blank_event();
        // SAFETY: a live handle, used by this thread only; a local out struct.
        unsafe {
            assert!(asc_airplay_next_event(handle, &mut raw));
            assert_eq!(raw.kind, AIRPLAY_EVENT_FAILED);
            assert!(!asc_airplay_next_event(handle, &mut raw));
            asc_airplay_destroy(&mut handle);
        }
    }

    #[test]
    fn a_panic_in_an_input_write_stops_the_input_and_fails_its_sender() {
        let mut handle = asc_airplay_create();
        // SAFETY: a live handle, used by this thread only.
        let mut input = unsafe { asc_airplay_take_input(handle) };
        assert!(!input.is_null());
        let block = vec![0.0f32; 480 * 2];
        // SAFETY: a live input written by this thread only; a block of 480
        // stereo frames.
        unsafe {
            assert!(asc_airplay_input_set_rate(input, 48_000.0));
            assert_eq!(asc_airplay_input_write(input, block.as_ptr(), 480), 441);
            panic_in_next_call();
            assert_eq!(asc_airplay_input_write(input, block.as_ptr(), 480), 0);
            assert_eq!(
                asc_airplay_input_write(input, block.as_ptr(), 480),
                0,
                "a dead input writes nothing more"
            );
        }
        let events = events_until(handle, failed);
        assert_eq!(
            events.last().map(without_detail),
            Some(failure_event()),
            "{events:?}"
        );
        // SAFETY: each destroyed once, by this thread.
        unsafe {
            asc_airplay_input_destroy(&mut input);
            asc_airplay_destroy(&mut handle);
        }
    }

    #[test]
    fn a_driver_ended_by_a_panic_reports_the_failure_once() {
        let mut handle = asc_airplay_create();
        // SAFETY: a live handle, used by this thread only.
        unsafe { &*handle }
            .sender
            .start_discovery_with(Box::new(Panicking));
        let events = events_until(handle, failed);
        assert_eq!(
            events.last().map(without_detail),
            Some(failure_event()),
            "{events:?}"
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind == AIRPLAY_EVENT_FAILED)
                .count(),
            1
        );
        let mut raw = blank_event();
        // SAFETY: as above; a local out struct.
        unsafe {
            assert!(
                !asc_airplay_next_event(handle, &mut raw),
                "nothing after it"
            );
            assert_eq!(
                asc_airplay_latency_ms(handle),
                0.0,
                "a dead handle's calls fail"
            );
        }
        let started = Instant::now();
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        assert!(started.elapsed() < Duration::from_secs(1), "destroy waited");
    }

    /// Whether a failure's detail names where a panic happened, as
    /// `panic at <path>:<line>` with forward slashes, in a file whose path
    /// ends with `file`.
    fn is_panic_location(detail: &str, file: &str) -> bool {
        detail
            .strip_prefix("panic at ")
            .and_then(|at| at.rsplit_once(':'))
            .is_some_and(|(path, line)| {
                path.ends_with(file)
                    && !path.contains('\\')
                    && !line.is_empty()
                    && line.chars().all(|c| c.is_ascii_digit())
            })
    }

    // The debug log learns where the bug is, and nothing the panic said
    // (its message may hold anything, a receiver's reply included).
    // covers: S205
    #[test]
    fn a_failure_after_a_caught_panic_says_where_it_happened_and_never_what_it_said() {
        let mut handle = asc_airplay_create();
        assert!(!handle.is_null());
        panic_in_next_call();
        // SAFETY: a live handle, used by this thread only.
        assert_eq!(unsafe { asc_airplay_latency_ms(handle) }, 0.0);
        let events = events_until(handle, failed);
        let failure = events.last().expect("the failure");
        assert_eq!(failure.kind, AIRPLAY_EVENT_FAILED, "{events:?}");
        assert!(
            is_panic_location(&failure.detail, "src/ffi/airplay.rs"),
            "{failure:?}"
        );
        assert!(!failure.detail.contains("injected"), "{failure:?}");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S205
    #[test]
    fn a_failure_after_a_panic_in_an_input_write_says_where_it_happened() {
        let mut handle = asc_airplay_create();
        // SAFETY: a live handle, used by this thread only.
        let mut input = unsafe { asc_airplay_take_input(handle) };
        let block = vec![0.0f32; 480 * 2];
        // SAFETY: a live input written by this thread only; a block of 480
        // stereo frames.
        unsafe {
            assert!(asc_airplay_input_set_rate(input, 48_000.0));
            panic_in_next_call();
            assert_eq!(asc_airplay_input_write(input, block.as_ptr(), 480), 0);
        }
        let events = events_until(handle, failed);
        let failure = events.last().expect("the failure");
        assert_eq!(failure.kind, AIRPLAY_EVENT_FAILED, "{events:?}");
        assert!(
            is_panic_location(&failure.detail, "src/ffi/airplay.rs"),
            "{failure:?}"
        );
        assert!(!failure.detail.contains("injected"), "{failure:?}");
        // SAFETY: each destroyed once, by this thread.
        unsafe {
            asc_airplay_input_destroy(&mut input);
            asc_airplay_destroy(&mut handle);
        }
    }

    // A panic on the sender's own driver thread: no call caught it, so the
    // detail is the latest panic the process saw since the sender started,
    // and says so, since a session thread may have recovered from that one
    // (other tests panic in parallel here, so only its form is checked).
    // covers: S205
    #[test]
    fn a_failure_after_the_driver_panicked_says_where_the_latest_panic_happened() {
        let mut handle = asc_airplay_create();
        // SAFETY: a live handle, used by this thread only.
        unsafe { &*handle }
            .sender
            .start_discovery_with(Box::new(Panicking));
        let events = events_until(handle, failed);
        let failure = events.last().expect("the failure");
        assert_eq!(failure.kind, AIRPLAY_EVENT_FAILED, "{events:?}");
        let detail = failure
            .detail
            .strip_prefix("latest ")
            .unwrap_or_else(|| panic!("not marked as the latest panic: {failure:?}"));
        assert!(is_panic_location(detail, ".rs"), "{failure:?}");
        assert!(!failure.detail.contains("a bug in"), "{failure:?}");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn panic_locations_keep_the_crate_and_drop_the_home_folder() {
        for (file, short) in [
            ("src/ffi/airplay.rs", "src/ffi/airplay.rs"),
            (r"src\ffi\airplay.rs", "src/ffi/airplay.rs"),
            (
                "/Users/<you>/Projects/audiosync/airplay/src/sender/driver.rs",
                "airplay/src/sender/driver.rs",
            ),
            (
                r"C:\Users\<you>\.cargo\registry\src\index.crates.io-0000\mdns-sd-0.21.5\src\service_daemon.rs",
                "mdns-sd-0.21.5/src/service_daemon.rs",
            ),
            (
                "/rustc/0123abcd/library/core/src/option.rs",
                "core/src/option.rs",
            ),
            ("/home/<you>/generated/out/bindings.rs", "bindings.rs"),
            (
                "/Users/<you>/src/audiosync/core/target/release/build/out/gen.rs",
                "gen.rs",
            ),
            (r"C:\Users\<you>\src\gen.rs", "gen.rs"),
            ("lib.rs", "lib.rs"),
        ] {
            assert_eq!(panic_location(file, 42), format!("{short}:42"), "{file}");
        }
    }

    /// A browser whose daemon is already gone, as one a bug ended leaves it.
    struct Dead;

    impl Browser for Dead {
        fn poll_event(&mut self) -> Option<BrowseEvent> {
            None
        }

        fn is_dead(&self) -> bool {
            true
        }
    }

    // Discovery that died is the sender's failure too: the host gets the
    // same failed state and Retry, not a list that silently stops changing.
    #[test]
    fn dead_discovery_reports_the_failure_once() {
        let mut handle = asc_airplay_create();
        // SAFETY: a live handle, used by this thread only.
        unsafe { &*handle }
            .sender
            .start_discovery_with(Box::new(Dead));
        let events = events_until(handle, failed);
        assert_eq!(
            events.last().map(without_detail),
            Some(failure_event()),
            "{events:?}"
        );
        let mut raw = blank_event();
        // SAFETY: as above; a local out struct.
        unsafe {
            assert!(
                !asc_airplay_next_event(handle, &mut raw),
                "nothing after it"
            );
            asc_airplay_destroy(&mut handle);
        }
    }

    /// An Apple TV record that asks for the PIN pairing, on 127.0.0.1 at
    /// `port`.
    fn apple_tv_at(id: &str, name: &str, port: u16) -> ServiceRecord {
        ServiceRecord {
            port,
            addresses: vec![ScopedAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST))],
            ..raop(id, name, APPLE_TV)
        }
    }

    #[test]
    fn a_receiver_reached_over_airplay2_is_listed_on_that_path_only_with_the_switch_on() {
        let mut handle = create_with(quiet);
        // The AirPlay 2 flag off (S312).
        inside(handle).airplay2 = false;
        let mut record = airplay2_only();
        record.txt.push(b"flags=0x200".to_vec());
        let device =
            Device::from_records(record.device_key(), None, Some(&record)).expect("a device");
        let id = receiver_id(&device.key);
        let info = ReceiverInfo::new(device);
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info.clone())));
        assert_eq!(
            report.availability, AIRPLAY_AIRPLAY2_ONLY,
            "the switch is off"
        );
        assert_eq!(report.flags & AIRPLAY_FLAG_OVER_AIRPLAY2, 0);

        inside(handle).airplay2 = true;
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info.clone())));
        assert_eq!(
            report.availability, AIRPLAY_NEEDS_PIN,
            "it asks for pairing: a PIN"
        );
        assert_ne!(report.flags & AIRPLAY_FLAG_OVER_AIRPLAY2, 0);
        assert_eq!(report.flags & AIRPLAY_FLAG_PAIRED, 0, "nothing kept yet");

        let mut blob = vec![1u8];
        blob.extend_from_slice(b"01234567-89AB-CDEF-0123-456789ABCDEF");
        blob.extend_from_slice(&[5; 64]);
        blob.extend_from_slice(b"receiver");
        let credentials = HomeKitCredentials::from_bytes(&blob).expect("a credential blob");
        let _ = inside(handle).identity.insert(&id, credentials);
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info)));
        assert_eq!(
            report.availability, AIRPLAY_AVAILABLE,
            "paired on AirPlay 2"
        );
        assert_ne!(
            report.flags & AIRPLAY_FLAG_PAIRED,
            0,
            "Forget Pairing applies"
        );

        let kitchen = raop("02005E005306", "Kitchen", OPEN);
        let device =
            Device::from_records(kitchen.device_key(), Some(&kitchen), None).expect("a device");
        let report =
            inside(handle).report(ReceiverEvent::Changed(Box::new(ReceiverInfo::new(device))));
        assert_eq!(
            report.flags & AIRPLAY_FLAG_OVER_AIRPLAY2,
            0,
            "AirPlay 1 drives it"
        );
        assert_eq!(report.availability, AIRPLAY_AVAILABLE);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // Any host on the LAN can publish a RAOP record under the speaker's
    // device id, so stored HomeKit credentials pin it to AirPlay 2 (P2).
    #[test]
    fn a_forged_raop_record_never_lists_a_homekit_paired_receiver_on_airplay1() {
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        let airplay = airplay2_only();
        let forged = raop("02005E005305", "Living Room", PASSWORD);
        let both = Device::from_records(airplay.device_key(), Some(&forged), Some(&airplay))
            .expect("a device");
        let id = receiver_id(&both.key);
        let forged_only =
            Device::from_records(airplay.device_key(), Some(&forged), None).expect("a device");
        let _ = inside(handle).identity.insert(&id, homekit_blob(3));

        for (device, what) in [(both, "next to its own record"), (forged_only, "alone")] {
            let mut info = ReceiverInfo::new(device);
            info.plan = Ok(());
            let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info)));
            assert_ne!(
                report.flags & AIRPLAY_FLAG_OVER_AIRPLAY2,
                0,
                "forged record {what}"
            );
            assert_eq!(
                report.availability, AIRPLAY_AVAILABLE,
                "forged record {what}: no password asked"
            );
            assert_ne!(
                report.flags & AIRPLAY_FLAG_PAIRED,
                0,
                "forged record {what}"
            );
        }
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// The handle behind `handle`, for a test that looks inside.
    fn inside<'a>(handle: *mut AscAirPlay) -> &'a mut AscAirPlay {
        // SAFETY: a live handle, used by this thread only.
        unsafe { &mut *handle }
    }

    /// A fresh folder for one test under the crate's own `target`.
    fn scratch(name: &str) -> PathBuf {
        let folder = crate::test_scratch().join(name);
        let _ = std::fs::remove_dir_all(&folder);
        folder
    }

    #[test]
    fn the_airplay2_identity_is_kept_only_with_the_switch_on() {
        let folder = scratch("airplay2-identity");
        let path = folder.join("identity.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let mut handle = create_with(quiet);
        // SAFETY: a live handle, used by this thread only; the path is a
        // NUL-terminated string.
        unsafe {
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, ptr::null()),
                AIRPLAY_PAIRINGS_FAILED
            );
            inside(handle).airplay2 = false;
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, c_path.as_ptr()),
                0
            );
            assert!(!path.exists(), "nothing is written with the switch off");
            inside(handle).airplay2 = true;
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, c_path.as_ptr()),
                0
            );
            assert!(path.exists(), "the new device ID is written at once");
        }
        let device_id = inside(handle).identity.device_id();
        let mut blob = vec![1u8];
        blob.extend_from_slice(b"01234567-89AB-CDEF-0123-456789ABCDEF");
        blob.extend_from_slice(&[9; 64]);
        blob.extend_from_slice(b"receiver");
        let credentials = HomeKitCredentials::from_bytes(&blob).expect("a credential blob");
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x50]));
        let queued = inside(handle).events.len();
        inside(handle).take_in(SenderEvent::Speaker {
            key,
            event: SpeakerEvent::HomeKitPaired(credentials.clone()),
        });
        assert_eq!(
            inside(handle).events.len(),
            queued,
            "credentials never cross to the host"
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        let (again, loaded) = IdentityStore::open(path);
        assert_eq!(loaded, Loaded::Receivers(1));
        assert_eq!(again.device_id(), device_id);
        assert_eq!(again.get("02005E005350"), Some(&credentials));
    }

    // covers: P217
    #[test]
    fn a_timing_entry_leaves_the_airplay2_identity_file_at_format_1() {
        use audiosync_airplay::ap2::Timing;
        use audiosync_airplay::sender::TimingMemory;

        let folder = scratch("airplay2-timing");
        let path = folder.join("identity.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        // SAFETY: a live handle, used by this thread only; the path is a
        // NUL-terminated string.
        unsafe {
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, c_path.as_ptr()),
                0
            );
        }
        let mut blob = vec![1u8];
        blob.extend_from_slice(b"01234567-89AB-CDEF-0123-456789ABCDEF");
        blob.extend_from_slice(&[5; 64]);
        blob.extend_from_slice(b"receiver");
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x51]));
        inside(handle).take_in(SenderEvent::Speaker {
            key: key.clone(),
            event: SpeakerEvent::HomeKitPaired(
                HomeKitCredentials::from_bytes(&blob).expect("a credential blob"),
            ),
        });
        let before = std::fs::read(&path).expect("the identity file");
        let memory = TimingMemory {
            timing: Timing::Ptp,
            features: 0x1_0240_0000_0000,
            srcvers: Some("366.0".to_owned()),
        };
        inside(handle).take_in(SenderEvent::Speaker {
            key,
            event: SpeakerEvent::TimingRemembered(memory.clone()),
        });
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        // An older AudioSync reads only identity format 1, and a newer one
        // would cost it every AirPlay 2 pairing.
        let after = std::fs::read(&path).expect("the identity file");
        assert_eq!(after, before, "the identity file is left as it was");
        assert_eq!(after[crate::airplay2_identity::MAGIC.len()], 1);

        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        // SAFETY: as above.
        unsafe {
            asc_airplay_open_airplay2_identity(handle, c_path.as_ptr());
        }
        assert_eq!(inside(handle).timing.get("02005E005351"), Some(&memory));
        // A forgotten pairing takes the entry with it.
        assert!(inside(handle).forget_homekit("02005E005351").0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        let reopened = TimingStore::open(folder.join(airplay2_timing::FILE_NAME));
        assert_eq!(reopened.get("02005E005351"), None);
    }

    // covers: P217
    #[test]
    fn a_timing_entry_goes_with_a_forgotten_pairing_without_airplay2_credentials() {
        use audiosync_airplay::ap2::Timing;
        use audiosync_airplay::sender::TimingMemory;

        let id = "02005E005312";
        let mut handle = listing(vec![raop(id, "Den TV", APPLE_TV)]);
        let credentials = audiosync_airplay::pairing::Credentials::new(
            "0123456789ABCDEF",
            [7; audiosync_airplay::pairing::SECRET_BYTES],
        )
        .expect("valid credentials");
        let _ = inside(handle).store.insert(id, credentials);
        let memory = TimingMemory {
            timing: Timing::Ptp,
            features: 0x1_0240_0000_0000,
            srcvers: Some("366.0".to_owned()),
        };
        let _ = inside(handle).timing.keep(id, memory);
        let c_id = CString::new(id).expect("no NUL");
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            assert_eq!(
                asc_airplay_forget_pairing(handle, c_id.as_ptr()),
                AIRPLAY_FORGET_FORGOTTEN
            );
        }
        assert_eq!(inside(handle).timing.get(id), None, "the entry goes too");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S224
    #[test]
    fn forget_with_the_airplay2_switch_off_drops_the_airplay2_credentials_on_disk() {
        use audiosync_airplay::ap2::Timing;
        use audiosync_airplay::sender::TimingMemory;

        let folder = scratch("airplay2-identity-forget-switched-off");
        let path = folder.join("identity.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let id = "02005E005354";
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        // SAFETY: a live handle, used by this thread only; the path is a
        // NUL-terminated string.
        unsafe {
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, c_path.as_ptr()),
                0
            );
        }
        inside(handle)
            .identity
            .insert(id, homekit_blob(4))
            .expect("written");
        let memory = TimingMemory {
            timing: Timing::Ptp,
            features: 0x1_0240_0000_0000,
            srcvers: Some("366.0".to_owned()),
        };
        inside(handle).timing.keep(id, memory).expect("written");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };

        let mut handle = create_with(quiet);
        inside(handle).airplay2 = false;
        // SAFETY: as above.
        unsafe {
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, c_path.as_ptr()),
                0
            );
        }
        let credentials = audiosync_airplay::pairing::Credentials::new(
            "0123456789ABCDEF",
            [7; audiosync_airplay::pairing::SECRET_BYTES],
        )
        .expect("valid credentials");
        let _ = inside(handle).store.insert(id, credentials);
        let c_id = CString::new(id).expect("no NUL");
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            assert_eq!(
                asc_airplay_forget_pairing(handle, c_id.as_ptr()),
                AIRPLAY_FORGET_FORGOTTEN
            );
        }
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        let (again, _) = IdentityStore::open(path);
        assert_eq!(
            again.get(id),
            None,
            "no PIN-less pairing once it is on again"
        );
        let timing = TimingStore::open(folder.join(airplay2_timing::FILE_NAME));
        assert_eq!(timing.get(id), None);
    }

    // covers: S224
    #[test]
    fn forget_with_the_switch_off_reports_a_newer_identity_file_holding_it_unwritten() {
        let folder = scratch("airplay2-identity-forget-newer");
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        let path = folder.join("identity.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let id = "02005E005358";
        let c_id = CString::new(id).expect("no NUL");
        let (mut identity, _) = IdentityStore::open(path.clone());
        identity.insert(id, homekit_blob(5)).expect("written");
        drop(identity);
        let mut newer = std::fs::read(&path).expect("read");
        newer[crate::airplay2_identity::MAGIC.len()] += 1;
        std::fs::write(&path, &newer).expect("written");
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = false;
        // SAFETY: a live handle, used by this thread only; local C strings.
        unsafe {
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, c_path.as_ptr()),
                0
            );
            assert_eq!(
                asc_airplay_forget_pairing(handle, c_id.as_ptr()),
                AIRPLAY_FORGET_UNWRITTEN
            );
        }
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        assert_eq!(std::fs::read(&path).expect("read"), newer);
    }

    // covers: S224
    #[test]
    fn the_host_is_told_how_private_the_files_were_found() {
        assert_eq!(access_code(Access::Private), AIRPLAY_FILE_PRIVATE);
        assert_eq!(access_code(Access::Tightened), AIRPLAY_FILE_TIGHTENED);
        assert_eq!(access_code(Access::StillOpen), AIRPLAY_FILE_STILL_OPEN);
        assert_eq!(access_code(Access::Unread), AIRPLAY_FILE_UNREAD);
        let folder = scratch("file-access");
        let pairings = folder.join("pairings.dat");
        let identity = folder.join("identity.dat");
        let c_pairings = CString::new(pairings.to_str().expect("UTF-8")).expect("no NUL");
        let c_identity = CString::new(identity.to_str().expect("UTF-8")).expect("no NUL");
        let mut handle = create_with(quiet);
        // SAFETY: a live handle, or null, used by this thread only; the
        // paths are NUL-terminated strings.
        unsafe {
            assert_eq!(
                asc_airplay_pairings_access(ptr::null()),
                AIRPLAY_FILE_UNREAD
            );
            assert_eq!(
                asc_airplay_airplay2_identity_access(ptr::null()),
                AIRPLAY_FILE_UNREAD
            );
            inside(handle).airplay2 = false;
            assert_eq!(
                asc_airplay_airplay2_identity_access(handle),
                AIRPLAY_FILE_UNREAD,
                "the identity file isn't read with the switch off"
            );
            inside(handle).airplay2 = true;
            assert_eq!(asc_airplay_open_pairings(handle, c_pairings.as_ptr()), 0);
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, c_identity.as_ptr()),
                0
            );
            assert_eq!(asc_airplay_pairings_access(handle), AIRPLAY_FILE_PRIVATE);
            assert_eq!(
                asc_airplay_airplay2_identity_access(handle),
                AIRPLAY_FILE_PRIVATE
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let credentials = audiosync_airplay::pairing::Credentials::new(
                "0123456789ABCDEF",
                [7; audiosync_airplay::pairing::SECRET_BYTES],
            )
            .expect("valid credentials");
            inside(handle)
                .store
                .insert("02005E005377", credentials)
                .expect("written");
            let open = std::fs::Permissions::from_mode(0o644);
            std::fs::set_permissions(&pairings, open.clone()).expect("mode set");
            std::fs::set_permissions(&identity, open).expect("mode set");
            // SAFETY: as above.
            unsafe {
                assert_eq!(asc_airplay_open_pairings(handle, c_pairings.as_ptr()), 1);
                assert_eq!(
                    asc_airplay_open_airplay2_identity(handle, c_identity.as_ptr()),
                    0
                );
                assert_eq!(asc_airplay_pairings_access(handle), AIRPLAY_FILE_TIGHTENED);
                assert_eq!(
                    asc_airplay_airplay2_identity_access(handle),
                    AIRPLAY_FILE_TIGHTENED
                );
            }
        }
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// HomeKit credentials made from `fill`, for telling two pairings apart.
    fn homekit_blob(fill: u8) -> HomeKitCredentials {
        let mut blob = vec![1u8];
        blob.extend_from_slice(b"01234567-89AB-CDEF-0123-456789ABCDEF");
        blob.extend_from_slice(&[fill; 64]);
        blob.extend_from_slice(b"receiver");
        HomeKitCredentials::from_bytes(&blob).expect("a credential blob")
    }

    /// The error a session that needed a pairing ends with.
    fn pairing_required() -> SpeakerEvent {
        SpeakerEvent::Error(SpeakerError {
            error: audiosync_airplay::error::SessionError::new(ErrorKind::PairingRequired),
            reason: UserReason::PairingRequired,
            retry_at: None,
        })
    }

    // A turn-down proves nothing (a reset receiver and an impostor look the
    // same), so the credentials stay on disk until a new pairing succeeds.
    #[test]
    fn airplay2_credentials_turned_down_stay_on_disk_until_a_new_pairing_replaces_them() {
        let folder = scratch("airplay2-identity-turned-down");
        let path = folder.join("identity.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        // SAFETY: a live handle, used by this thread only; the path is a
        // NUL-terminated string.
        unsafe {
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, c_path.as_ptr()),
                0
            );
        }
        let mut record = airplay2_only();
        record.txt.push(b"flags=0x200".to_vec());
        let device =
            Device::from_records(record.device_key(), None, Some(&record)).expect("a device");
        let id = receiver_id(&device.key);
        let key = device.key.clone();
        let mut info = ReceiverInfo::new(device);
        info.plan = Ok(());
        inside(handle).listed.insert(id.clone(), info.clone());
        let first = homekit_blob(7);
        let second = homekit_blob(8);
        inside(handle).pairing.insert(id.clone(), key.clone());
        inside(handle).take_in(SenderEvent::Pairing {
            key: key.clone(),
            event: PairingEvent::HomeKitPaired(first.clone()),
        });
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info.clone())));
        assert_eq!(report.availability, AIRPLAY_AVAILABLE);

        inside(handle).take_in(SenderEvent::Speaker {
            key: key.clone(),
            event: pairing_required(),
        });
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info.clone())));
        assert_eq!(
            report.availability, AIRPLAY_NEEDS_PIN,
            "it asks for its PIN"
        );
        assert_eq!(report.flags & AIRPLAY_FLAG_PAIRED, 0);
        assert_ne!(
            report.flags & AIRPLAY_FLAG_CREDENTIALS_KEPT,
            0,
            "Forget Pairing stays on offer"
        );
        assert_eq!(inside(handle).identity.get(&id), Some(&first));
        let (on_disk, _) = IdentityStore::open(path.clone());
        assert_eq!(on_disk.get(&id), Some(&first), "still on disk");

        inside(handle).pairing.insert(id.clone(), key.clone());
        inside(handle).take_in(SenderEvent::Pairing {
            key,
            event: PairingEvent::HomeKitPaired(second.clone()),
        });
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info)));
        assert_eq!(report.availability, AIRPLAY_AVAILABLE);
        let (on_disk, _) = IdentityStore::open(path);
        assert_eq!(on_disk.get(&id), Some(&second), "replaced");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // Playing on them shows that whatever turned them down is gone (P154).
    #[test]
    fn turned_down_credentials_a_session_plays_on_list_as_paired_again() {
        let folder = scratch("airplay2-identity-plays-again");
        let path = folder.join("identity.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        // SAFETY: a live handle, used by this thread only; the path is a
        // NUL-terminated string.
        unsafe {
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, c_path.as_ptr()),
                0
            );
        }
        let mut record = airplay2_only();
        record.txt.push(b"flags=0x200".to_vec());
        let device =
            Device::from_records(record.device_key(), None, Some(&record)).expect("a device");
        let id = receiver_id(&device.key);
        let key = device.key.clone();
        let mut info = ReceiverInfo::new(device);
        info.plan = Ok(());
        inside(handle).listed.insert(id.clone(), info.clone());
        inside(handle).pairing.insert(id.clone(), key.clone());
        inside(handle).take_in(SenderEvent::Pairing {
            key: key.clone(),
            event: PairingEvent::HomeKitPaired(homekit_blob(7)),
        });
        inside(handle).take_in(SenderEvent::Speaker {
            key: key.clone(),
            event: pairing_required(),
        });
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info.clone())));
        assert_eq!(report.availability, AIRPLAY_NEEDS_PIN);

        inside(handle).take_in(SenderEvent::Speaker {
            key,
            event: SpeakerEvent::State(SpeakerState::Playing),
        });
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info)));
        assert_eq!(report.availability, AIRPLAY_AVAILABLE);
        assert_ne!(report.flags & AIRPLAY_FLAG_PAIRED, 0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn a_turned_down_legacy_pairing_stays_on_disk_until_a_new_pairing_replaces_it() {
        let folder = scratch("airplay-pairings-turned-down");
        let path = folder.join("pairings.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let id = "02005E005376";
        let mut handle = listing(vec![raop(id, "Den TV", APPLE_TV)]);
        // SAFETY: a live handle, used by this thread only; the path is a
        // NUL-terminated string.
        unsafe {
            assert_eq!(asc_airplay_open_pairings(handle, c_path.as_ptr()), 0);
        }
        let _ = next(handle, 1);
        let key = inside(handle).listed[id].device.key.clone();
        let credentials = |client: &str, fill: u8| {
            audiosync_airplay::pairing::Credentials::new(
                client,
                [fill; audiosync_airplay::pairing::SECRET_BYTES],
            )
            .expect("valid credentials")
        };
        let first = credentials("0123456789ABCDEF", 7);
        let second = credentials("FEDCBA9876543210", 8);
        inside(handle).pairing.insert(id.to_owned(), key.clone());
        inside(handle).take_in(SenderEvent::Pairing {
            key: key.clone(),
            event: PairingEvent::Paired(first.clone()),
        });
        assert_eq!(next(handle, 1)[0].availability, AIRPLAY_AVAILABLE);

        inside(handle).take_in(SenderEvent::Speaker {
            key: key.clone(),
            event: pairing_required(),
        });
        assert_eq!(
            next(handle, 1)[0].availability,
            AIRPLAY_NEEDS_PIN,
            "it asks for its PIN"
        );
        let (on_disk, _) = PairingStore::open(path.clone());
        assert_eq!(on_disk.get(id), Some(&first), "still on disk");

        inside(handle).pairing.insert(id.to_owned(), key.clone());
        inside(handle).take_in(SenderEvent::Pairing {
            key,
            event: PairingEvent::Paired(second.clone()),
        });
        assert_eq!(next(handle, 1)[0].availability, AIRPLAY_AVAILABLE);
        let (on_disk, _) = PairingStore::open(path);
        assert_eq!(on_disk.get(id), Some(&second), "replaced");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// A speaker the host added, straight into the handle, at `position`
    /// and set long enough ago for its volume reads to count.
    fn add_for_volume(handle: *mut AscAirPlay, id: &str, key: DeviceKey, position: f64) {
        let mut added = Added::new(key, position, None, Vec::new(), Vec::new());
        added.volume_set_at = None;
        added.playing = true;
        // As a real add sends it: the first read near it is its echo (S291).
        let zone = zone_in(&inside(handle).zones, id);
        added.sent(speaker_volume(position, zone));
        inside(handle).added.insert(id.to_owned(), added);
    }

    fn report_volume(handle: *mut AscAirPlay, key: &DeviceKey, db: f64) {
        inside(handle).take_in(SenderEvent::Speaker {
            key: key.clone(),
            event: SpeakerEvent::VolumeReported(db),
        });
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn the_event_layout_matches_the_header() {
        // The Swift smoke test checks the same size against the header.
        assert_eq!(std::mem::size_of::<AscAirPlayEvent>(), 120);
        assert_eq!(std::mem::offset_of!(AscAirPlayEvent, standby), 112);
        assert_eq!(std::mem::offset_of!(AscAirPlayEvent, device_level), 104);
        assert_eq!(std::mem::offset_of!(AscAirPlayEvent, volume), 72);
        assert_eq!(std::mem::offset_of!(AscAirPlayEvent, warning), 80);
        assert_eq!(
            std::mem::offset_of!(AscAirPlayEvent, receiver_latency_us),
            88
        );
        assert_eq!(
            std::mem::offset_of!(AscAirPlayEvent, receiver_latency_sources),
            96
        );
        assert_eq!(std::mem::offset_of!(AscAirPlayEvent, remote), 84);
    }

    fn remote(
        handle: *mut AscAirPlay,
        key: &DeviceKey,
        target: Option<&str>,
        command: RemoteCommand,
    ) {
        inside(handle).take_in(SenderEvent::Remote {
            key: key.clone(),
            target: target.map(|id| TargetId::parse(id).expect("a target ID")),
            command,
        });
    }

    /// The volume events waiting, as row and position to 1e-9; every
    /// waiting event is taken.
    fn volume_events(handle: *mut AscAirPlay) -> Vec<(String, f64)> {
        inside(handle)
            .events
            .drain(..)
            .filter_map(|(_, pending)| match pending {
                Pending::Volume(id, position, _) => Some((id, nine(position))),
                _ => None,
            })
            .collect()
    }

    /// `value` to 9 decimals: the unrounded own volume of S290 without its
    /// float error.
    fn nine(value: f64) -> f64 {
        (value * 1e9).round() / 1e9
    }

    /// The own volume of the speaker added under `id`, to 9 decimals.
    fn own_of(handle: *mut AscAirPlay, id: &str) -> f64 {
        nine(inside(handle).added[id].position)
    }

    /// Whether a remote control or volume event waits; other events, such
    /// as the stream's timeline, are passed over.
    fn acted(handle: *mut AscAirPlay) -> bool {
        inside(handle)
            .events
            .iter()
            .any(|(_, pending)| matches!(pending, Pending::Remote(..) | Pending::Volume(..)))
    }

    /// Whether the host's last set of `id`, its own or a remote's, was just
    /// now: the speaker got a level and S271's window runs.
    fn just_sent(handle: *mut AscAirPlay, id: &str) -> bool {
        inside(handle).added[id]
            .volume_set_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
    }

    fn speaker_key(last: u8) -> DeviceKey {
        DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x54, last]))
    }

    // covers: S274
    #[test]
    fn a_remote_transport_reaches_the_host_as_a_remote_event() {
        let mut handle = create_with(quiet);
        let key = speaker_key(0x01);
        add_for_volume(handle, "02005E005401", key.clone(), 50.0);
        remote(handle, &key, None, RemoteCommand::Next);
        assert!(!acted(handle), "no app to control");
        let app = c_string("Music");
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_set_playback(
                handle,
                app.as_ptr(),
                AIRPLAY_PLAYBACK_PAUSED
            ));
        }
        remote(handle, &key, None, RemoteCommand::Pause);
        assert!(!acted(handle), "already paused");
        remote(handle, &key, None, RemoteCommand::Play);
        let events = events_until(handle, |events| !events.is_empty());
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].kind, AIRPLAY_EVENT_REMOTE);
        assert_eq!(events[0].id, "02005E005401");
        assert_eq!(events[0].remote, AIRPLAY_REMOTE_PLAY_PAUSE);
        // SAFETY: as above; null is no app.
        unsafe {
            assert!(asc_airplay_set_playback(handle, ptr::null(), 0));
            assert!(!asc_airplay_set_playback(ptr::null_mut(), ptr::null(), 0));
        }
        remote(handle, &key, None, RemoteCommand::Previous);
        assert!(!acted(handle));
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // The Mac stops reading the player when nothing shows the track: the
    // paused state it read last no longer holds.
    // covers: S274
    #[test]
    fn a_remote_pause_after_the_reading_stopped_goes_as_play_pause() {
        let mut handle = create_with(quiet);
        let key = speaker_key(0x07);
        add_for_volume(handle, "02005E005407", key.clone(), 50.0);
        let app = c_string("Music");
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_set_playback(
                handle,
                app.as_ptr(),
                AIRPLAY_PLAYBACK_PAUSED
            ));
            assert!(asc_airplay_set_playback(
                handle,
                app.as_ptr(),
                AIRPLAY_PLAYBACK_UNKNOWN
            ));
        }
        remote(handle, &key, None, RemoteCommand::Pause);
        let events = events_until(handle, |events| !events.is_empty());
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].kind, AIRPLAY_EVENT_REMOTE);
        assert_eq!(events[0].remote, AIRPLAY_REMOTE_PLAY_PAUSE);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S275, S250, S290
    #[test]
    fn a_remote_volume_up_moves_only_that_speakers_row_by_5() {
        let mut handle = create_with(quiet);
        let kitchen = speaker_key(0x02);
        add_for_volume(handle, "02005E005402", kitchen.clone(), 40.0);
        add_for_volume(handle, "02005E005403", speaker_key(0x03), 60.0);
        inside(handle).zones.insert("02005E005402".to_owned(), 80.0);
        // Own 40 in a zone at 80 is row 32; up 5 is row 37, own 37 ÷ 0.8.
        remote(handle, &kitchen, None, RemoteCommand::VolumeUp);
        assert_eq!(
            volume_events(handle),
            vec![("02005E005402".to_owned(), 46.25)]
        );
        assert_eq!(own_of(handle, "02005E005402"), 46.25);
        let inner = inside(handle);
        assert_eq!(inner.added["02005E005403"].position, 60.0);
        assert!(!just_sent(handle, "02005E005403"));
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S275, S271
    #[test]
    fn a_remote_volume_step_is_sent_and_starts_the_3_s_window() {
        let mut handle = create_with(quiet);
        let key = speaker_key(0x04);
        let id = "02005E005404";
        add_for_volume(handle, id, key.clone(), 50.0);
        remote(handle, &key, None, RemoteCommand::VolumeDown);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 45.0)]);
        assert!(just_sent(handle, id));
        // Sent −16.5 dB; the receiver echoes it on that row, by DACP or a read.
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Db(-16.4)),
        );
        read_back(handle, &key, -16.45);
        assert!(volume_events(handle).is_empty());
        assert_eq!(inside(handle).added[id].position, 45.0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S276, S271
    #[test]
    fn a_device_volume_near_the_sent_level_is_ignored_for_3_s_only() {
        let mut handle = create_with(quiet);
        let id = "02005E005405";
        let c_id = c_string(id);
        let key = speaker_key(0x05);
        add_for_volume(handle, id, key.clone(), 50.0);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_volume(handle, c_id.as_ptr(), 10.0)) };
        // Sent −27 dB; a level on its row is the echo.
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Db(-27.0)),
        );
        set_ago(handle, id, Duration::from_millis(2_900));
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Db(-26.97)),
        );
        assert!(volume_events(handle).is_empty());
        assert_eq!(inside(handle).added[id].position, 10.0);
        // After 3 s the same level is the receiver's own: level 0.09, so 9.
        set_ago(handle, id, Duration::from_secs(3));
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Db(-27.3)),
        );
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 9.0)]);
        // Within 3 s, a level further than 0.5 dB off counts at once.
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Db(-26.4)),
        );
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 12.0)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S276, S291
    #[test]
    fn one_step_inside_the_echo_window_is_a_change_on_the_speaker() {
        let mut handle = create_with(quiet);
        let id = "02005E005411";
        let c_id = c_string(id);
        let key = speaker_key(0x11);
        add_for_volume(handle, id, key.clone(), 50.0);
        // The row moved to 60 sent −12 dB; the remote pressed down once at
        // once holds level 59, by DACP.
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_volume(handle, c_id.as_ptr(), 60.0)) };
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Db(-12.3)),
        );
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 59.0)]);
        // By a read before any echo: the row moved to 40, the speaker holds 39.
        // SAFETY: as above.
        unsafe { assert!(asc_airplay_set_volume(handle, c_id.as_ptr(), 40.0)) };
        read_back(handle, &key, -18.3);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 39.0)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S276, S291
    #[test]
    fn one_step_from_an_odd_row_on_an_exact_receiver_is_a_change() {
        let mut handle = create_with(quiet);
        let id = "02005E005413";
        let c_id = c_string(id);
        let key = speaker_key(0x13);
        add_for_volume(handle, id, key.clone(), 50.0);
        // Row 49 sent −15.3 dB; a receiver that keeps it exactly reads
        // −15 dB after one press up: level 50, by DACP.
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_volume(handle, c_id.as_ptr(), 49.0)) };
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Db(-15.0)),
        );
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 50.0)]);
        // Row 51 sent −14.7 dB; one press up reads −14.4 dB: level 52.
        // SAFETY: as above.
        unsafe { assert!(asc_airplay_set_volume(handle, c_id.as_ptr(), 51.0)) };
        read_back(handle, &key, -14.4);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 52.0)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S276
    #[test]
    fn a_device_volume_on_a_silenced_speaker_is_kept_and_stays_muted() {
        let mut handle = create_with(quiet);
        let id = "02005E005412";
        let c_id = c_string(id);
        let key = speaker_key(0x12);
        add_for_volume(handle, id, key.clone(), 50.0);
        // Another speaker is measured: this one stays muted.
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_silenced(handle, c_id.as_ptr(), true)) };
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Db(-6.0)),
        );
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 80.0)]);
        let muted = Some(Volume::Muted.wire_db());
        assert_eq!(inside(handle).added[id].read_back.echo_of(), muted);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S291
    #[test]
    fn a_reading_on_a_silenced_speaker_is_kept_muted() {
        let mut handle = create_with(quiet);
        let id = "02005E005414";
        let c_id = c_string(id);
        let key = speaker_key(0x14);
        add_for_volume(handle, id, key.clone(), 50.0);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_silenced(handle, c_id.as_ptr(), true)) };
        // Turned up on the speaker while another one is measured: the row
        // follows, and a reconnect would still start it muted.
        read_back(handle, &key, -6.0);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 80.0)]);
        assert_eq!(inside(handle).added[id].level, 0.0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S276
    #[test]
    fn a_silenced_speaker_added_again_stays_muted() {
        let id = "02005E005416";
        let mut handle = listing(vec![loopback_record(id, "Den", closed_port())]);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 50.0));
            assert!(asc_airplay_set_silenced(handle, c_id.as_ptr(), true));
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 60.0));
        }
        assert!(inside(handle).added[id].silenced);
        assert_eq!(inside(handle).added[id].level, 0.0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: P176
    #[test]
    fn a_speaker_added_again_as_a_target_tears_its_own_session_down() {
        let receiver = Loopback::start();
        let id = "02005E005417";
        let mut handle = listing(vec![loopback_record(id, "Den", receiver.port)]);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 50.0)) };
        let playing = events_until(handle, |seen| has_state(seen, id, AIRPLAY_STATE_PLAYING));
        assert!(
            has_state(&playing, id, AIRPLAY_STATE_PLAYING),
            "{playing:?}"
        );
        let (left, right) = (pair_member(0x41, "0x2004"), pair_member(0x42, "0x4"));
        let found = audiosync_airplay::targets::find_targets([&left, &right]);
        let pair = found.first().cloned().expect("a pair");
        inside(handle).targets.insert(id.to_owned(), pair);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 50.0)) };
        assert!(wait_for(|| receiver.methods().contains(&Method::Teardown)));
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// Sets the AirPlay `features` the receiver `id` announced.
    fn announce_features(handle: *mut AscAirPlay, id: &str, features: u64) {
        let listed = inside(handle).listed.get_mut(id).expect("listed");
        let txt = listed
            .device
            .airplay_txt
            .get_or_insert_with(Default::default);
        txt.features = Some(audiosync_airplay::discovery::Features(features));
    }

    // covers: S291
    #[test]
    fn the_recorded_television_features_take_its_grid_without_a_make() {
        let id = "02005E005415";
        let mut handle = listing(vec![raop(id, "Television", OPEN)]);
        let c_id = c_string(id);
        let key = speaker_key(0x15);
        add_for_volume(handle, id, key.clone(), 50.0);
        // The television traced on 2026-10-25 announced these features and
        // no manufacturer; it keeps row 49 (−15.3 dB) as −15.6: the echo.
        announce_features(handle, id, 0x038B_CB46_007F_8AD0);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_volume(handle, c_id.as_ptr(), 49.0)) };
        read_back(handle, &key, -15.6);
        assert!(volume_events(handle).is_empty());
        // Other features and no make: the row rule alone, so −15.6 after
        // row 47 (−15.9 dB) is one press up, level 48.
        announce_features(handle, id, 0x0001_0040_0000_0000);
        // SAFETY: as above.
        unsafe { assert!(asc_airplay_set_volume(handle, c_id.as_ptr(), 47.0)) };
        read_back(handle, &key, -15.6);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 48.0)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S276
    #[test]
    fn a_device_volume_while_the_slider_is_dragged_is_ignored() {
        let mut handle = create_with(quiet);
        let id = "02005E005406";
        let c_id = c_string(id);
        let key = speaker_key(0x06);
        add_for_volume(handle, id, key.clone(), 50.0);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_volume_dragging(handle, c_id.as_ptr(), true)) };
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Db(-6.0)),
        );
        assert!(volume_events(handle).is_empty());
        assert_eq!(inside(handle).added[id].position, 50.0);
        // SAFETY: as above.
        unsafe {
            assert!(asc_airplay_set_volume_dragging(
                handle,
                c_id.as_ptr(),
                false
            ))
        };
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Db(-6.0)),
        );
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 80.0)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S276, S250
    #[test]
    fn a_device_volume_moves_the_own_volume_and_is_sent_back() {
        let mut handle = create_with(quiet);
        let id = "02005E005407";
        let key = speaker_key(0x07);
        add_for_volume(handle, id, key.clone(), 50.0);
        add_for_volume(handle, "02005E005408", speaker_key(0x08), 50.0);
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Db(-6.0)),
        );
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 80.0)]);
        assert!(just_sent(handle, id), "sent back as after a drag");
        let inner = inside(handle);
        assert_eq!(inner.added["02005E005408"].position, 50.0);
        // The level the row already has changes nothing.
        set_ago(handle, id, Duration::from_secs(3));
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Db(-6.0)),
        );
        assert!(volume_events(handle).is_empty());
        assert!(!just_sent(handle, id));
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S276, S290
    #[test]
    fn a_device_volume_at_k_0_reports_its_level_and_keeps_the_own_volume() {
        let mut handle = create_with(quiet);
        let id = "02005E005410";
        let key = speaker_key(0x10);
        add_for_volume(handle, id, key.clone(), 50.0);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_zone_volume(handle, c_id.as_ptr(), 0.0)) };
        inside(handle).events.clear();
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Db(-18.0)),
        );
        let moved: Vec<(String, f64, f64)> = inside(handle)
            .events
            .drain(..)
            .filter_map(|(_, pending)| match pending {
                Pending::Volume(id, position, level) => Some((id, nine(position), nine(level))),
                _ => None,
            })
            .collect();
        assert_eq!(moved, [(id.to_owned(), 50.0, 40.0)]);
        assert!(just_sent(handle, id), "sent back as after a drag");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S276
    #[test]
    fn a_muted_device_volume_sets_the_own_volume_to_0() {
        let mut handle = create_with(quiet);
        let id = "02005E005409";
        let key = speaker_key(0x09);
        add_for_volume(handle, id, key.clone(), 50.0);
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Muted),
        );
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 0.0)]);
        add_for_volume(handle, id, key.clone(), 50.0);
        remote(
            handle,
            &key,
            None,
            RemoteCommand::DeviceVolume(Volume::Db(-30.0)),
        );
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 0.0)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S277
    #[test]
    fn a_second_mute_toggle_brings_back_a_level_below_one_exactly() {
        let mut handle = create_with(quiet);
        let id = "02005E00540C";
        let key = speaker_key(0x0C);
        add_for_volume(handle, id, key.clone(), 0.5);
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 0.0)]);
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 0.5)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S277
    #[test]
    fn a_users_volume_change_forgets_the_muted_position() {
        let mut handle = create_with(quiet);
        let id = "02005E00540A";
        let c_id = c_string(id);
        let key = speaker_key(0x0A);
        add_for_volume(handle, id, key.clone(), 50.0);
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 0.0)]);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_volume(handle, c_id.as_ptr(), 0.0)) };
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert!(volume_events(handle).is_empty());
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S277
    #[test]
    fn a_read_that_echoes_the_muted_level_keeps_the_muted_position() {
        let mut handle = create_with(quiet);
        let id = "02005E00540E";
        let key = speaker_key(0x0E);
        add_for_volume(handle, id, key.clone(), 50.0);
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 0.0)]);
        inside(handle)
            .added
            .get_mut(id)
            .expect("added")
            .volume_set_at = None;
        for db in [-30.0, MUTED_DB] {
            // SAFETY: a live handle, used by this thread only.
            unsafe { asc_airplay_read_volumes(handle) };
            report_volume(handle, &key, db);
            assert!(volume_events(handle).is_empty(), "read {db}");
        }
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 50.0)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // A level set on the TV itself and read back is the user moving the volume.
    // covers: S277
    #[test]
    fn a_level_set_on_the_speaker_and_read_back_forgets_the_muted_position() {
        let mut handle = create_with(quiet);
        let id = "02005E00540D";
        let key = speaker_key(0x0D);
        add_for_volume(handle, id, key.clone(), 50.0);
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 0.0)]);
        inside(handle)
            .added
            .get_mut(id)
            .expect("added")
            .volume_set_at = None;
        for (db, level) in [(MUTED_DB, None), (-24.0, Some(20.0)), (MUTED_DB, Some(0.0))] {
            // SAFETY: a live handle, used by this thread only.
            unsafe { asc_airplay_read_volumes(handle) };
            report_volume(handle, &key, db);
            let expected: Vec<(String, f64)> =
                level.map(|l| (id.to_owned(), l)).into_iter().collect();
            assert_eq!(volume_events(handle), expected, "read {db}");
        }
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert!(
            volume_events(handle).is_empty(),
            "the user moved the volume since the mute"
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// Adds the listed receiver `id` through the host's call at `own` and
    /// lets its remote's commands count; returns its key.
    fn add_playing(handle: *mut AscAirPlay, id: &str, own: f64) -> DeviceKey {
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), own)) };
        let added = inside(handle).added.get_mut(id).expect("added");
        added.volume_set_at = None;
        added.playing = true;
        added.key.clone()
    }

    // covers: S277
    #[test]
    fn a_restart_the_app_makes_keeps_the_muted_position() {
        let id = "02005E00540D";
        let mut handle = listing(vec![loopback_record(id, "Den", closed_port())]);
        let key = add_playing(handle, id, 50.0);
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 0.0)]);
        // A sleep, a take-back or a reconnect adds it again at its row's 0.
        add_playing(handle, id, 0.0);
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 50.0)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// The Mac host follows every add with the row's level
    /// (`syncNativeSpeakers` calls `sendNativeRowLevel`), which is no move
    /// of the user's.
    // covers: S277
    #[test]
    fn the_row_level_the_mac_sends_after_an_add_keeps_the_muted_position() {
        let id = "02005E00540F";
        let mut handle = listing(vec![loopback_record(id, "Den", closed_port())]);
        let c_id = c_string(id);
        let key = add_playing(handle, id, 50.0);
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 0.0)]);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_remove_speaker(handle, c_id.as_ptr())) };
        add_playing(handle, id, 0.0);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_set_device_level(
                handle,
                c_id.as_ptr(),
                0.0,
                0.0
            ))
        };
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert_eq!(
            volume_events(handle),
            vec![(id.to_owned(), 50.0)],
            "a sleep or take-back re-add on the Mac keeps the remote's muted level"
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S277
    #[test]
    fn a_users_row_move_forgets_the_muted_position() {
        let id = "02005E005410";
        let mut handle = listing(vec![loopback_record(id, "Den", closed_port())]);
        let c_id = c_string(id);
        let key = add_playing(handle, id, 50.0);
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 0.0)]);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_set_device_level(
                handle,
                c_id.as_ptr(),
                30.0,
                30.0
            ))
        };
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_set_device_level(
                handle,
                c_id.as_ptr(),
                0.0,
                0.0
            ))
        };
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert!(volume_events(handle).is_empty());
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// Calibrate ends with the row's level after the user moved it 0, 30,
    /// 0 while the speaker stayed silent: the same level, but a move.
    // covers: S277
    #[test]
    fn the_same_level_long_after_the_add_forgets_the_muted_position() {
        let id = "02005E005411";
        let mut handle = listing(vec![loopback_record(id, "Den", closed_port())]);
        let c_id = c_string(id);
        let key = add_playing(handle, id, 50.0);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_set_device_level(
                handle,
                c_id.as_ptr(),
                50.0,
                50.0
            ))
        };
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 0.0)]);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_set_device_level(
                handle,
                c_id.as_ptr(),
                0.0,
                0.0
            ))
        };
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert!(volume_events(handle).is_empty());
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S277
    #[test]
    fn switching_a_speaker_off_forgets_the_muted_position() {
        let id = "02005E00540E";
        let mut handle = listing(vec![loopback_record(id, "Den", closed_port())]);
        let c_id = c_string(id);
        let key = add_playing(handle, id, 50.0);
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert_eq!(volume_events(handle), vec![(id.to_owned(), 0.0)]);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            asc_airplay_switched_off(handle, c_id.as_ptr());
            assert!(asc_airplay_remove_speaker(handle, c_id.as_ptr()));
        }
        add_playing(handle, id, 0.0);
        remote(handle, &key, None, RemoteCommand::MuteToggle);
        assert!(volume_events(handle).is_empty());
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S278
    #[test]
    fn a_members_command_moves_the_targets_row() {
        let mut handle = create_with(quiet);
        let member = speaker_key(0x0B);
        let pair = "pair:remote-pair";
        let added = Added::new(
            DeviceKey::Instance(ServiceKind::AirPlay, pair.to_owned()),
            40.0,
            Some(TargetId::parse(pair).expect("a target ID")),
            vec!["02005E00540B".to_owned()],
            Vec::new(),
        );
        inside(handle).added.insert(pair.to_owned(), added);
        remote(handle, &member, Some(pair), RemoteCommand::VolumeUp);
        assert_eq!(volume_events(handle), vec![(pair.to_owned(), 45.0)]);
        let app = c_string("Music");
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_set_playback(handle, app.as_ptr(), 1)) };
        remote(handle, &member, Some(pair), RemoteCommand::Next);
        let events = events_until(handle, |events| !events.is_empty());
        assert_eq!(events[0].kind, AIRPLAY_EVENT_REMOTE);
        assert_eq!(events[0].id, pair);
        // A target that is no longer added does nothing.
        inside(handle).added.remove(pair);
        remote(handle, &member, Some(pair), RemoteCommand::VolumeUp);
        assert!(!acted(handle));
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S276, S290
    #[test]
    fn a_device_volume_reports_the_level_it_was_sent() {
        for zone in [NO_ZONE_POSITION, 50.0, 25.0] {
            for position in (1..=100).map(f64::from) {
                let db = speaker_volume(position, zone).wire_db();
                let level = device_level_for_db(db).expect("a finite reading");
                assert!(
                    (level - device_level(position, zone)).abs() < 1e-9,
                    "{position} at {zone}: {level}"
                );
            }
        }
        assert_eq!(device_level_for_db(-144.0), Some(0.0), "muted");
        assert_eq!(device_level_for_db(-40.0), Some(0.0));
        assert_eq!(device_level_for_db(3.0), Some(100.0));
        assert_eq!(device_level_for_db(f64::NAN), None);
    }

    #[test]
    fn a_volume_changed_on_the_speaker_moves_its_slider_once() {
        let mut handle = create_with(quiet);
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x60]));
        add_for_volume(handle, "02005E005360", key.clone(), 50.0);
        // The live sender's timeline can post at any moment; only the
        // speaker's own events are under test.
        let speaker_events = |handle: *mut AscAirPlay| {
            inside(handle)
                .events
                .iter()
                .filter(|(_, p)| !matches!(p, Pending::Timeline { .. }))
                .count()
        };
        // Nobody asked: an answer that isn't the host's is dropped.
        report_volume(handle, &key, -6.0);
        assert_eq!(speaker_events(handle), 0);
        // SAFETY: a live handle, used by this thread only.
        unsafe { asc_airplay_read_volumes(handle) };
        assert!(inside(handle).added["02005E005360"].reads.reading);
        // Its own level back (−15 dB at 50 with the master at 100), within
        // the speaker's rounding: nothing moved.
        report_volume(handle, &key, -14.95);
        assert_eq!(speaker_events(handle), 0);
        // SAFETY: as above.
        unsafe { asc_airplay_read_volumes(handle) };
        report_volume(handle, &key, -6.0);
        let events: Vec<Event> = events_until(handle, |events| {
            events.iter().any(|e| e.kind != AIRPLAY_EVENT_TIMELINE)
        })
        .into_iter()
        .filter(|e| e.kind != AIRPLAY_EVENT_TIMELINE)
        .collect();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].kind, AIRPLAY_EVENT_VOLUME);
        assert_eq!(events[0].id, "02005E005360");
        assert_eq!(events[0].volume, 80.0);
        assert_eq!(events[0].detail, "");
        assert_eq!(inside(handle).added["02005E005360"].position, 80.0);
        // The same level again is no news, and nothing went back to the
        // speaker: its position only follows.
        // SAFETY: as above.
        unsafe { asc_airplay_read_volumes(handle) };
        report_volume(handle, &key, -6.0);
        assert_eq!(speaker_events(handle), 0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn a_speaker_reconnects_at_the_volume_changed_on_it() {
        NO_EVIDENCE.with(|off| off.set(true));
        let receiver = Loopback::start();
        let id = "02005E005364";
        let mut handle = listing(vec![loopback_record(id, "Shelf", receiver.port)]);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 50.0)) };
        let volumes = || -> Vec<String> {
            receiver
                .bodies(Method::SetParameter)
                .into_iter()
                .filter(|body| body.starts_with("volume:"))
                .collect()
        };
        let first = "volume: -15.000000\r\n".to_owned();
        let reported = "volume: -6.000000\r\n".to_owned();
        assert!(wait_for(|| volumes().contains(&first)), "{:?}", volumes());
        let key = {
            let added = inside(handle).added.get_mut(id).expect("added");
            added.volume_set_at = None;
            added.reads.reading = true;
            added.key.clone()
        };
        // Turned up to −6 dB on the speaker: slider 80 with the master at 100.
        report_volume(handle, &key, -6.0);
        assert_eq!(inside(handle).added[id].position, 80.0);
        // Never sent back: a receiver that rounds sets more coarsely than
        // its remote steps would undo the press (S291).
        std::thread::sleep(Duration::from_millis(500));
        assert!(!volumes().contains(&reported), "{:?}", volumes());
        let before = volumes().len();
        receiver.hang_up();
        assert!(
            wait_for(|| volumes().len() > before),
            "no reconnect: {:?}",
            volumes()
        );
        assert_eq!(volumes()[before], reported, "{:?}", volumes());
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S291
    #[test]
    fn a_reading_below_the_wire_range_is_kept_at_its_bottom_not_muted() {
        NO_EVIDENCE.with(|off| off.set(true));
        let receiver = Loopback::start();
        let id = "02005E005365";
        let mut handle = listing(vec![loopback_record(id, "Shelf", receiver.port)]);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 50.0)) };
        let volumes = || -> Vec<String> {
            receiver
                .bodies(Method::SetParameter)
                .into_iter()
                .filter(|body| body.starts_with("volume:"))
                .collect()
        };
        assert!(wait_for(|| !volumes().is_empty()), "{:?}", volumes());
        let key = {
            let added = inside(handle).added.get_mut(id).expect("added");
            added.volume_set_at = None;
            added.reads.reading = true;
            added.key.clone()
        };
        // −40 dB, below the wire range: row 0, kept as −30 dB as on Windows.
        report_volume(handle, &key, -40.0);
        assert_eq!(inside(handle).added[id].position, 0.0);
        let before = volumes().len();
        receiver.hang_up();
        assert!(
            wait_for(|| volumes().len() > before),
            "no reconnect: {:?}",
            volumes()
        );
        assert_eq!(volumes()[before], "volume: -30.000000\r\n");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// What the host's row shows for an own volume outside a zone, at any
    /// master (S290, S413).
    fn shown_row(own: f64) -> f64 {
        row_level(device_level(own, NO_ZONE_POSITION))
    }

    /// Whether the television got `db` on the wire, to its six decimals.
    fn same_db(got: f64, db: f64) -> bool {
        (got - db).abs() < 5e-6
    }

    /// The speaker `id` on a television [`Loopback`], with the master at
    /// `master` and its zone at `zone`, added at own volume `own` and
    /// playing with its first level on the television.
    fn on_television(
        receiver: &Loopback,
        id: &str,
        master: f64,
        zone: f64,
        own: f64,
    ) -> *mut AscAirPlay {
        let handle = listing(vec![loopback_record(id, "Television", receiver.port)]);
        let c_id = c_string(id);
        let sets = receiver.volume_sets().len();
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            asc_airplay_set_master(handle, master);
            assert!(asc_airplay_set_zone_volume(handle, c_id.as_ptr(), zone));
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), own));
        }
        let events = events_until(handle, |seen| has_state(seen, id, AIRPLAY_STATE_PLAYING));
        assert!(has_state(&events, id, AIRPLAY_STATE_PLAYING), "{events:?}");
        assert!(
            wait_for(|| receiver.volume_sets().len() > sets),
            "no volume set: {:?}",
            receiver.volume_sets()
        );
        handle
    }

    /// One read of the speaker `id` (S291): the host asks, the television
    /// answers with the level it holds, and the volume events that answer
    /// led to come back.
    fn read_once(handle: *mut AscAirPlay, id: &str) -> Vec<Event> {
        // SAFETY: a live handle, used by this thread only.
        unsafe { asc_airplay_read_volumes(handle) };
        assert!(inside(handle).added[id].reads.reading, "not asked");
        let mut events = events_until(handle, |_| !inside(handle).added[id].reads.reading);
        assert!(!inside(handle).added[id].reads.reading, "no answer");
        events.extend(std::iter::from_fn(|| take_event(handle)));
        events
            .into_iter()
            .filter(|event| event.kind == AIRPLAY_EVENT_VOLUME && event.id == id)
            .collect()
    }

    /// A row move to `row` as the Mac host makes it (S290): the core's
    /// result goes to the speaker. Returns the own volume to store.
    fn move_row(handle: *mut AscAirPlay, id: &str, row: f64, zone: f64) -> f64 {
        let (mut own, mut level) = (f64::NAN, f64::NAN);
        // SAFETY: both point to live doubles.
        let moved = unsafe { crate::ffi::asc_airplay_row_move(row, zone, &mut own, &mut level) };
        assert!(moved, "row {row} in a zone at {zone} sends nothing");
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        assert!(unsafe { asc_airplay_set_device_level(handle, c_id.as_ptr(), own, level) });
        own
    }

    /// A passed dry-run cell for `scripts/fake_tv_cells.sh`, which runs
    /// these tests with `--nocapture`; a plain `cargo test` swallows it.
    fn cell(id: &str, measured: &str) {
        eprintln!("CELL {id} {measured}");
    }

    /// Waits for the television to get `db` as its latest volume set and its level.
    fn lands(receiver: &Loopback, db: f64) {
        let landed = || {
            receiver
                .volume_sets()
                .last()
                .is_some_and(|&got| same_db(got, db))
                && receiver.level().is_some_and(|got| same_db(got, db))
        };
        assert!(
            wait_for(landed),
            "{db} dB never landed: {:?}, level {:?}",
            receiver.volume_sets(),
            receiver.level()
        );
    }

    /// Waits for a volume set after the first `before` to bring `db`. A set
    /// equal to the last one sent may still be queued behind P120's spacing,
    /// so [`lands`] alone would let it leave inside the next step.
    fn lands_after(receiver: &Loopback, before: usize, db: f64) {
        assert!(
            wait_for(|| receiver.volume_sets().len() > before),
            "nothing sent after {before}: {:?}",
            receiver.volume_sets()
        );
        lands(receiver, db);
    }

    #[test]
    fn lands_waits_for_the_level_not_only_the_request() {
        let receiver = Loopback::television();
        receiver.press(-30.0);
        receiver
            .requests
            .lock()
            .unwrap()
            .push((Method::SetParameter, "volume: -24.000000\r\n".into()));
        // `serve` keeps the request before it writes the level; this is that late write.
        let level = receiver.level.clone();
        let late = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            *level.lock().unwrap() = Some(-24.0);
        });
        lands(&receiver, -24.0);
        late.join().unwrap();
    }

    // covers: S290, S291, S413
    #[test]
    fn k1_at_master_63_the_row_and_the_television_agree_both_ways() {
        let receiver = Loopback::television();
        let id = "02005E005391";
        let master = 63.0;
        let mut handle = on_television(&receiver, id, master, NO_ZONE_POSITION, 50.0);
        // Own 50 is device level 50 (-15 dB) and the row 50, whatever the master.
        let sets = receiver.volume_sets();
        assert!(sets.iter().all(|&db| same_db(db, -15.0)), "{sets:?}");
        assert!(read_once(handle, id).is_empty(), "the echo moved the row");
        cell(
            "K1.m63.echo",
            &format!(
                "own 50 at master 63 sent {:.2} dB (row 50), echo moved nothing",
                sets[0]
            ),
        );

        // The television's remote to 20 (−24 dB): the row and the own volume show 20.
        receiver.press(-24.0);
        let events = read_once(handle, id);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(row_level(events[0].device_level), 20.0, "{events:?}");
        assert!((events[0].volume - 20.0).abs() < 1e-6, "{events:?}");
        assert_eq!(shown_row(events[0].volume), 20.0);
        assert_eq!(row_level(inside(handle).added[id].level), 20.0);
        cell(
            "K1.m63.tv20",
            &format!(
                "TV -24.00 dB shows row {}, own {:.2}",
                row_level(events[0].device_level),
                events[0].volume
            ),
        );

        // Its remote to 50, then the row moved to 20: 20 lands on it.
        receiver.press(-15.0);
        let events = read_once(handle, id);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(row_level(events[0].device_level), 50.0, "{events:?}");
        let own = move_row(handle, id, 20.0, NO_ZONE_POSITION);
        lands(&receiver, -24.0);
        assert!(
            receiver
                .bodies(Method::SetParameter)
                .contains(&"volume: -24.000000\r\n".to_owned())
        );
        assert_eq!(shown_row(own), 20.0);
        assert_eq!(row_level(inside(handle).added[id].level), 20.0);
        let tv_row = row_level(device_level_for_db(receiver.level().unwrap()).unwrap());
        assert_eq!(tv_row, 20.0, "the television shows another number");
        assert!(read_once(handle, id).is_empty(), "the echo moved the row");
        cell(
            "K1.m63.row20",
            &format!(
                "row 20 sent {:.2} dB, TV shows {tv_row}, echo moved nothing",
                receiver.level().unwrap_or(f64::NAN)
            ),
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S290, S291, S276, S271, S289, S413
    #[test]
    fn the_s290_vector_cases_land_on_the_television() {
        use serde_json::Value;
        let doc: Value = serde_json::from_str(include_str!("../../tests/vectors/s290_volume.json"))
            .expect("valid JSON");
        let number = |value: &Value, key: &str| value.get(key).and_then(Value::as_f64);
        // The dB each step leaves on the television, worked out by hand
        // from S289 (-30 + 0.3 x D, -144 at D = 0) rather than through the
        // code under test; every case starts with an add at own volume 0.
        // The first of each is its dry-run cell.
        let wire: [(&str, &str, &[f64]); 9] = [
            ("S290.row100", "row 100 in a zone at 63 sends 100", &[0.0]),
            (
                "S290.tv80.z64",
                "TV at 80 in a zone at 63, zone to 64 gives 81",
                &[-6.0, -5.619048],
            ),
            (
                "S290.row100.z50",
                "row 100 in a zone at 63, zone to 50 gives 79",
                &[0.0, -6.190476],
            ),
            (
                "S290.tv80.cap",
                "TV at 80 in a zone at 63, zone to 100 caps at 100, back to 63 gives 80",
                &[-6.0, 0.0, -6.0],
            ),
            (
                "DV.100.z63",
                "DeviceVolume 100 in a zone at 63, zone to 100 and back keeps 100",
                &[0.0, 0.0, 0.0],
            ),
            (
                "DV.80-99.z63",
                "DeviceVolume 80 then 99 in a zone at 63 stores own 126.98 then 157.14",
                &[-6.0, -0.3],
            ),
            (
                "DV.40.z0",
                "DeviceVolume 40 in a zone at 0 keeps own and shows 40 until the zone moves",
                &[-144.0, -18.0, -15.0],
            ),
            (
                "S413.held.z0",
                "TV at 40 in a zone at 0 stays 40 when the master moves",
                &[-144.0, -18.0, -18.0],
            ),
            (
                "S413.master",
                "TV at 20 stays 20 whatever the master",
                &[-24.0, -24.0, -24.0, -24.0, -21.0],
            ),
        ];
        let cases = doc["cases"].as_array().expect("cases");

        let receiver = Loopback::television();
        for (index, (cell_id, name, dbs)) in wire.into_iter().enumerate() {
            let case = cases
                .iter()
                .find(|case| case["name"].as_str() == Some(name))
                .unwrap_or_else(|| panic!("{name} missing from the vectors"));
            let steps = case["steps"].as_array().expect("steps");
            assert_eq!(steps.len(), dbs.len(), "{name}");
            let id = format!("02005E0054{index:02X}");
            let c_id = c_string(&id);
            let mut zone = number(case, "zone").expect("zone");
            let mut own = 0.0;
            let mut handle = on_television(&receiver, &id, 100.0, zone, own);
            let listed = inside(handle).listed.get_mut(&id).expect("listed");
            let txt = listed
                .device
                .airplay_txt
                .get_or_insert_with(Default::default);
            txt.manufacturer = Some("Samsung".to_owned());
            lands(&receiver, -144.0);
            let mut measured = Vec::new();
            for (step, &db) in steps.iter().zip(dbs) {
                let level = number(step, "level").expect("level");
                let sets = receiver.volume_sets().len();
                // What the host's row shows: a level from the speaker as it
                // came, any other change through the core's level.
                let shown;
                if let Some(value) = number(step, "own") {
                    own = value;
                    // SAFETY: a live handle, used by this thread only; a C string.
                    assert!(unsafe { asc_airplay_set_volume(handle, c_id.as_ptr(), own) });
                    lands_after(&receiver, sets, db);
                    shown = device_level(own, zone);
                } else if number(step, "tv_level").is_some() {
                    receiver.press(db);
                    let events = read_once(handle, &id);
                    assert_eq!(events.len(), 1, "{name}: {step}: {events:?}");
                    (own, shown) = (events[0].volume, events[0].device_level);
                    assert_eq!(receiver.volume_sets().len(), sets, "{name}: sent back");
                } else if number(step, "device_volume").is_some() {
                    // As slow as a CI runner: a set still queued by the last step
                    // would leave inside this one (P120 spaces sets 100 ms apart).
                    std::thread::sleep(Duration::from_millis(150));
                    receiver.press(db);
                    let key = inside(handle).added[&id].key.clone();
                    let command = RemoteCommand::DeviceVolume(Volume::Db(db));
                    remote(handle, &key, None, command);
                    let events = volume_events_of(handle, &id);
                    assert_eq!(events.len(), 1, "{name}: {step}: {events:?}");
                    (own, shown) = (events[0].volume, events[0].device_level);
                    // Sent back as after a drag, which starts S271's window.
                    lands_after(&receiver, sets, db);
                    assert_eq!(receiver.volume_sets().len(), sets + 1, "{name}");
                    // The speaker echoes that set inside the window, as sent
                    // and as its 0.6 dB grid keeps it: nothing.
                    for echoed in [db, (db / 0.6).round() * 0.6] {
                        let near = RemoteCommand::DeviceVolume(Volume::Db(echoed));
                        remote(handle, &key, None, near);
                        let echo = volume_events_of(handle, &id);
                        assert!(echo.is_empty(), "{name}: {echoed} moved: {echo:?}");
                    }
                    std::thread::sleep(Duration::from_millis(200));
                    let after = receiver.volume_sets();
                    assert_eq!(after.len(), sets + 1, "{name}: echo sent: {after:?}");
                } else if let Some(value) = number(step, "zone") {
                    zone = value;
                    // SAFETY: a live handle, used by this thread only; a C string.
                    assert!(unsafe { asc_airplay_set_zone_volume(handle, c_id.as_ptr(), zone) });
                    lands_after(&receiver, sets, db);
                    shown = device_level(own, zone);
                } else if let Some(value) = number(step, "master") {
                    // SAFETY: a live handle, used by this thread only.
                    unsafe { asc_airplay_set_master(handle, value) };
                    std::thread::sleep(Duration::from_millis(300));
                    let after = receiver.volume_sets();
                    assert_eq!(after.len(), sets, "{name}: the master sent {after:?}");
                    shown = inside(handle).added[&id].level;
                } else if let Some(row) = number(step, "row_move") {
                    own = move_row(handle, &id, row, zone);
                    lands_after(&receiver, sets, db);
                    shown = device_level(own, zone);
                } else {
                    panic!("{name}: no fake for step {step}");
                }
                let row = number(step, "row").expect("row");
                let held = receiver.level().expect("a level on the television");
                assert!(same_db(held, db), "{name}: {step}: television at {held}");
                assert!(
                    (shown - level).abs() < 1e-6,
                    "{name}: {step}: level {shown}"
                );
                assert_eq!(row_level(shown), row, "{name}: {step}: row");
                assert_eq!(row_level(inside(handle).added[&id].level), row, "{name}");
                let own_after = number(step, "own_after").expect("own_after");
                assert!((own - own_after).abs() < 1e-6, "{name}: {step}: own {own}");
                measured.push(format!("TV {held:.2} dB row {row} own {own:.2}"));
            }
            assert!(read_once(handle, &id).is_empty(), "{name}: the echo moved");
            let echo = if cell_id.starts_with("DV.") {
                ", echo as sent and 0.2 dB off sent nothing"
            } else {
                ""
            };
            cell(cell_id, &format!("{}{echo}", measured.join("; ")));
            // SAFETY: destroyed once, by this thread.
            unsafe { asc_airplay_destroy(&mut handle) };
        }
    }

    /// The volume events waiting for the speaker `id`, all taken.
    fn volume_events_of(handle: *mut AscAirPlay, id: &str) -> Vec<Event> {
        std::iter::from_fn(|| take_event(handle))
            .filter(|event| event.kind == AIRPLAY_EVENT_VOLUME && event.id == id)
            .collect()
    }

    // covers: S290, S291
    #[test]
    fn k1_keep_a_row_at_40_comes_back_at_40_after_a_restart() {
        let receiver = Loopback::television();
        let id = "02005E005392";
        let c_id = c_string(id);
        let master = 63.0;
        let forty = -18.0;
        let mut handle = on_television(&receiver, id, master, NO_ZONE_POSITION, 50.0);
        let own = move_row(handle, id, 40.0, NO_ZONE_POSITION);
        lands(&receiver, forty);
        let mut rows = read_once(handle, id);
        let mut reads = 1;

        // Paused and played again: the session stays.
        // SAFETY: a live handle, used by this thread only.
        unsafe {
            asc_airplay_pause(handle);
        }
        assert!(wait_for(|| receiver.methods().contains(&Method::Flush)));
        // SAFETY: as above.
        unsafe { asc_airplay_resume(handle) };
        rows.extend(read_once(handle, id));
        reads += 1;

        // The speaker turned off and on again, as the host stored it.
        let sets = receiver.volume_sets().len();
        // SAFETY: a live handle, used by this thread only; a C string.
        assert!(unsafe { asc_airplay_remove_speaker(handle, c_id.as_ptr()) });
        let stopped = events_until(handle, |seen| has_state(seen, id, AIRPLAY_STATE_STOPPED));
        assert!(
            has_state(&stopped, id, AIRPLAY_STATE_STOPPED),
            "{stopped:?}"
        );
        // SAFETY: as above.
        assert!(unsafe { asc_airplay_add_speaker(handle, c_id.as_ptr(), own) });
        let playing = events_until(handle, |seen| has_state(seen, id, AIRPLAY_STATE_PLAYING));
        assert!(
            has_state(&playing, id, AIRPLAY_STATE_PLAYING),
            "{playing:?}"
        );
        assert!(wait_for(|| receiver.volume_sets().len() > sets));
        let first = receiver.volume_sets()[sets];
        assert!(
            same_db(first, forty),
            "the first set after the add: {first}"
        );
        rows.extend(read_once(handle, id));
        reads += 1;

        // The engine stopped and started: a new handle, as the host makes it.
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        let sets = receiver.volume_sets().len();
        let mut handle = on_television(&receiver, id, master, NO_ZONE_POSITION, own);
        let first = receiver.volume_sets()[sets];
        assert!(
            same_db(first, forty),
            "the first set after a start: {first}"
        );
        rows.extend(read_once(handle, id));
        reads += 1;

        let after_move = receiver.volume_sets();
        let index = after_move
            .iter()
            .position(|&db| same_db(db, forty))
            .unwrap();
        assert!(
            after_move[index..].iter().all(|&db| same_db(db, forty)),
            "{after_move:?}"
        );
        // A read of the level the host sent is its echo and moves no row
        // (S291), so no event is the expected answer; any event must say 40.
        assert!(
            rows.is_empty() || rows.iter().all(|e| row_level(e.device_level) == 40.0),
            "the row reported another value: {rows:?}"
        );
        let answered = if rows.is_empty() {
            "no row move"
        } else {
            "all row 40"
        };
        assert_eq!(shown_row(own), 40.0);
        assert_eq!(row_level(inside(handle).added[id].level), 40.0);
        cell(
            "K1.keep.m63",
            &format!(
                "row 40 at master 63 starts the TV at {first:.2} dB after pause, off/on and restart; {reads} reads, {answered}"
            ),
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn a_volume_read_before_the_host_set_one_is_dropped() {
        let mut handle = create_with(quiet);
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x61]));
        add_for_volume(handle, "02005E005361", key.clone(), 50.0);
        let id = CString::new("02005E005361").expect("no NUL");
        // SAFETY: a live handle, used by this thread only; a NUL-terminated ID.
        unsafe {
            asc_airplay_read_volumes(handle);
            assert!(asc_airplay_set_volume(handle, id.as_ptr(), 70.0));
        }
        report_volume(handle, &key, -15.0);
        assert_eq!(inside(handle).added["02005E005361"].position, 70.0);
        // The zone moves its speakers, so a read asked before it is old too.
        // SAFETY: as above.
        unsafe {
            asc_airplay_read_volumes(handle);
            assert!(asc_airplay_set_zone_volume(handle, id.as_ptr(), 50.0));
        }
        report_volume(handle, &key, -3.0);
        assert!(inside(handle).events.is_empty());
        assert_eq!(inside(handle).added["02005E005361"].position, 70.0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S291
    #[test]
    fn a_target_reads_its_volume_through_a_member() {
        let mut handle = create_with(quiet);
        let member = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x62]));
        let target = TargetId::parse("pair:volume-pair").expect("a target ID");
        let mut added = Added::new(
            DeviceKey::Instance(ServiceKind::AirPlay, "pair:volume-pair".to_owned()),
            40.0,
            Some(target),
            vec!["02005E005362".to_owned()],
            Vec::new(),
        );
        added.volume_set_at = None;
        inside(handle)
            .added
            .insert("pair:volume-pair".to_owned(), added);
        // A stopped target isn't asked (S291).
        // SAFETY: a live handle, used by this thread only.
        unsafe { asc_airplay_read_volumes(handle) };
        assert!(!inside(handle).added["pair:volume-pair"].reads.reading);
        inside(handle)
            .target_states
            .insert("pair:volume-pair".to_owned(), SpeakerState::Playing);
        // SAFETY: as above.
        unsafe { asc_airplay_read_volumes(handle) };
        report_volume(handle, &member, -144.0);
        let events = events_until(handle, |events| !events.is_empty());
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].kind, AIRPLAY_EVENT_VOLUME);
        assert_eq!(events[0].id, "pair:volume-pair");
        assert_eq!(events[0].volume, 0.0, "muted on the speaker");
        assert_eq!(
            inside(handle).added["pair:volume-pair"].read_back.echo_of(),
            Some(-144.0),
            "the members get the level as a set"
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn warnings_reach_the_host_in_order_with_their_strings() {
        let mut handle = create_with(quiet);
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x63]));
        add_for_volume(handle, "02005E005363", key.clone(), 50.0);
        let warn = |warning: Warning| {
            inside(handle).take_in(SenderEvent::Speaker {
                key: key.clone(),
                event: SpeakerEvent::Warning(warning),
            });
        };
        warn(Warning::PtpUnavailable);
        inside(handle).take_in(SenderEvent::Speaker {
            key: key.clone(),
            event: SpeakerEvent::State(SpeakerState::Connecting),
        });
        warn(Warning::RequestFailed {
            method: Method::GetParameter,
            status: 501,
        });
        warn(Warning::PtpOutsideFamily);
        warn(Warning::JackDisconnected);
        inside(handle).take_in(SenderEvent::Speaker {
            key: key.clone(),
            event: SpeakerEvent::PtpOpened,
        });
        let mut kinds = Vec::new();
        let mut raw = blank_event();
        // SAFETY: a live handle, used by this thread only; a local out
        // struct, whose strings are read before the next call.
        while unsafe { asc_airplay_next_event(handle, &mut raw) } {
            // The live sender's timeline can post at any moment; only the
            // speaker's own events are under test.
            if raw.kind != AIRPLAY_EVENT_TIMELINE {
                kinds.push((raw.kind, raw.warning, text(raw.id), text(raw.detail)));
            }
        }
        let id = "02005E005363".to_owned();
        assert_eq!(
            kinds,
            [
                (
                    AIRPLAY_EVENT_WARNING,
                    AIRPLAY_WARNING_PTP_PORTS_TAKEN,
                    id.clone(),
                    "PtpUnavailable".to_owned()
                ),
                (AIRPLAY_EVENT_STATE, 0, id.clone(), String::new()),
                (
                    AIRPLAY_EVENT_WARNING,
                    AIRPLAY_WARNING_REQUEST_FAILED,
                    id.clone(),
                    format!(
                        "{:?}",
                        Warning::RequestFailed {
                            method: Method::GetParameter,
                            status: 501
                        }
                    )
                ),
                (
                    AIRPLAY_EVENT_WARNING,
                    AIRPLAY_WARNING_PTP_OUTSIDE_FAMILY,
                    id.clone(),
                    "PtpOutsideFamily".to_owned()
                ),
                (
                    AIRPLAY_EVENT_WARNING,
                    AIRPLAY_WARNING_JACK_DISCONNECTED,
                    id.clone(),
                    "JackDisconnected".to_owned()
                ),
                (
                    AIRPLAY_EVENT_WARNING,
                    AIRPLAY_WARNING_PTP_FREE,
                    id.clone(),
                    "PtpOpened".to_owned()
                ),
            ]
        );
        // It turned a volume read down: it isn't asked again.
        // SAFETY: as above.
        unsafe { asc_airplay_read_volumes(handle) };
        assert!(!inside(handle).added["02005E005363"].reads.reading);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn an_airplay2_pin_pairing_stores_its_credentials_and_reports_paired() {
        let folder = scratch("airplay2-identity-pin");
        let path = folder.join("identity.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        // SAFETY: a live handle, used by this thread only; the path is a
        // NUL-terminated string.
        unsafe {
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, c_path.as_ptr()),
                0
            );
        }
        let mut blob = vec![1u8];
        blob.extend_from_slice(b"01234567-89AB-CDEF-0123-456789ABCDEF");
        blob.extend_from_slice(&[9; 64]);
        blob.extend_from_slice(b"receiver");
        let credentials = HomeKitCredentials::from_bytes(&blob).expect("a credential blob");
        let id = "02005E005352";
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x52]));
        inside(handle).pairing.insert(id.to_owned(), key.clone());
        inside(handle).take_in(SenderEvent::Pairing {
            key,
            event: PairingEvent::HomeKitPaired(credentials.clone()),
        });
        let events = events_until(handle, |events| {
            events.iter().any(|e| e.kind == AIRPLAY_EVENT_PAIRED)
        });
        assert_eq!(
            pairing_events(&events),
            vec![(AIRPLAY_EVENT_PAIRED, id.to_owned(), 0)]
        );
        assert!(inside(handle).pairing.is_empty());
        assert_eq!(inside(handle).identity.get(id), Some(&credentials));
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        let (again, _) = IdentityStore::open(path);
        assert_eq!(again.get(id), Some(&credentials));
    }

    #[test]
    fn credentials_of_a_pin_pairing_whose_verify_failed_are_stored_and_it_fails() {
        let folder = scratch("airplay2-identity-unverified");
        let path = folder.join("identity.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        // SAFETY: a live handle, used by this thread only; the path is a
        // NUL-terminated string.
        unsafe {
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, c_path.as_ptr()),
                0
            );
        }
        let credentials = homekit_blob(7);
        let id = "02005E005352";
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x52]));
        inside(handle).pairing.insert(id.to_owned(), key.clone());
        inside(handle).take_in(SenderEvent::Pairing {
            key: key.clone(),
            event: PairingEvent::PairedUnverified(credentials.clone()),
        });
        inside(handle).take_in(SenderEvent::Pairing {
            key,
            event: PairingEvent::Failed {
                error: audiosync_airplay::error::SessionError::new(ErrorKind::Lost),
                wrong_pin: false,
            },
        });
        let mut events = events_until(handle, |events| {
            events
                .iter()
                .any(|e| e.kind == AIRPLAY_EVENT_PAIRING_FAILED)
        });
        events.extend(std::iter::from_fn(|| take_event(handle)));
        // Every event the host gets besides the sender's timeline ticks: the
        // write of the credentials and the failure, and no PAIRED or state
        // that would turn the speaker on.
        let all: Vec<_> = events
            .iter()
            .filter(|e| e.kind != AIRPLAY_EVENT_TIMELINE)
            .map(|e| (e.kind, e.id.as_str()))
            .collect();
        assert_eq!(
            all,
            [
                (AIRPLAY_EVENT_STORED, id),
                (AIRPLAY_EVENT_PAIRING_FAILED, id)
            ]
        );
        assert!(
            events
                .iter()
                .any(|e| e.kind == AIRPLAY_EVENT_STORED && e.detail.is_empty()),
            "the file was written"
        );
        assert!(inside(handle).pairing.is_empty());
        assert_eq!(inside(handle).identity.get(id), Some(&credentials));
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn an_airplay2_pin_pairing_reads_as_paired_and_forget_removes_it() {
        let folder = scratch("airplay2-identity-forget");
        let path = folder.join("identity.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        // SAFETY: a live handle, used by this thread only; the path is a
        // NUL-terminated string.
        unsafe {
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, c_path.as_ptr()),
                0
            );
        }
        let mut record = airplay2_only();
        record.txt.push(b"flags=0x200".to_vec());
        let device =
            Device::from_records(record.device_key(), None, Some(&record)).expect("a device");
        let id = receiver_id(&device.key);
        let mut info = ReceiverInfo::new(device);
        // Planned as the sender plans it with the AirPlay 2 switch on.
        info.plan = Ok(());
        inside(handle).listed.insert(id.clone(), info.clone());
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info.clone())));
        assert_eq!(
            report.availability, AIRPLAY_NEEDS_PIN,
            "reached over AirPlay 2, it pairs with a PIN, as on Windows"
        );
        assert_eq!(
            report.flags & AIRPLAY_FLAG_CODE_EVERY_TIME,
            0,
            "it asks once, so auto-connect may turn it on"
        );

        let mut blob = vec![1u8];
        blob.extend_from_slice(b"01234567-89AB-CDEF-0123-456789ABCDEF");
        blob.extend_from_slice(&[7; 64]);
        blob.extend_from_slice(b"receiver");
        let credentials = HomeKitCredentials::from_bytes(&blob).expect("a credential blob");
        inside(handle)
            .identity
            .insert(&id, credentials)
            .expect("written");
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info.clone())));
        assert_eq!(
            report.availability, AIRPLAY_AVAILABLE,
            "paired on AirPlay 2"
        );

        let c_id = CString::new(id.clone()).expect("no NUL");
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            assert_eq!(
                asc_airplay_forget_pairing(handle, c_id.as_ptr()),
                AIRPLAY_FORGET_FORGOTTEN
            );
            assert_eq!(
                asc_airplay_forget_pairing(handle, c_id.as_ptr()),
                AIRPLAY_FORGET_NOT_PAIRED
            );
        }
        assert_eq!(inside(handle).identity.get(&id), None);
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info)));
        assert_eq!(report.availability, AIRPLAY_NEEDS_PIN);
        assert_eq!(report.flags & AIRPLAY_FLAG_PAIRED, 0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        let (again, _) = IdentityStore::open(path);
        assert_eq!(again.get(&id), None, "gone from the file too");
    }

    // covers: P154, S223
    #[test]
    fn a_receiver_that_asks_every_time_with_credentials_turned_down_never_reads_as_paired() {
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        let mut record = airplay2_only();
        record.txt.push(b"flags=0x4c".to_vec());
        let device =
            Device::from_records(record.device_key(), None, Some(&record)).expect("a device");
        let id = receiver_id(&device.key);
        let key = device.key.clone();
        let mut info = ReceiverInfo::new(device);
        info.plan = Ok(());
        inside(handle).listed.insert(id.clone(), info.clone());
        // Credentials kept from before the TV was set to ask every time,
        // which then rejected the verify with them.
        let mut blob = vec![1u8];
        blob.extend_from_slice(b"01234567-89AB-CDEF-0123-456789ABCDEF");
        blob.extend_from_slice(&[7; 64]);
        blob.extend_from_slice(b"receiver");
        let credentials = HomeKitCredentials::from_bytes(&blob).expect("a credential blob");
        let _ = inside(handle).identity.insert(&id, credentials.clone());
        inside(handle).credentials_turned_down.insert(id.clone());
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info.clone())));
        assert_eq!(report.availability, AIRPLAY_NEEDS_PIN);
        assert_eq!(report.flags & AIRPLAY_FLAG_PAIRED, 0);
        assert_ne!(report.flags & AIRPLAY_FLAG_CODE_EVERY_TIME, 0);

        // A PIN pairing stores nothing and keeps the stored keys; the
        // receiver can play until its session ends.
        inside(handle).pairing.insert(id.clone(), key.clone());
        inside(handle).take_in(SenderEvent::Pairing {
            key: key.clone(),
            event: PairingEvent::PairedForSession,
        });
        let relisted = next(handle, 1);
        assert_eq!(relisted.len(), 1);
        assert_eq!(relisted[0].availability, AIRPLAY_AVAILABLE);
        assert_eq!(relisted[0].flags & AIRPLAY_FLAG_PAIRED, 0);
        assert_ne!(
            relisted[0].flags & AIRPLAY_FLAG_CODE_EVERY_TIME,
            0,
            "paired for this session, it still asks next time"
        );
        let events = events_until(handle, |events| {
            events.iter().any(|e| e.kind == AIRPLAY_EVENT_PAIRED)
        });
        assert_eq!(
            pairing_events(&events),
            vec![(AIRPLAY_EVENT_PAIRED, id.clone(), AIRPLAY_PAIRED_FOR_SESSION)]
        );
        assert_eq!(
            inside(handle).identity.get(&id),
            Some(&credentials),
            "an answer during the pairing proves nothing about them"
        );
        // Playing proves nothing either: a PIN session runs no pair-verify.
        inside(handle).take_in(SenderEvent::Speaker {
            key: key.clone(),
            event: SpeakerEvent::State(SpeakerState::Playing),
        });
        assert!(inside(handle).credentials_turned_down.contains(&id));
        inside(handle).take_in(SenderEvent::Speaker {
            key,
            event: SpeakerEvent::Error(SpeakerError {
                error: audiosync_airplay::error::SessionError::new(ErrorKind::PairingRequired),
                reason: UserReason::PairingRequired,
                retry_at: None,
            }),
        });
        let relisted = next(handle, 1);
        assert_eq!(relisted.len(), 1, "the session ended");
        assert_eq!(relisted[0].availability, AIRPLAY_NEEDS_PIN);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S223
    #[test]
    fn a_receiver_asking_every_time_with_credentials_no_answer_turned_down_reads_as_paired() {
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        let mut record = airplay2_only();
        record.txt.push(b"flags=0x4c".to_vec());
        let device =
            Device::from_records(record.device_key(), None, Some(&record)).expect("a device");
        let id = receiver_id(&device.key);
        let key = device.key.clone();
        let mut info = ReceiverInfo::new(device);
        info.plan = Ok(());
        inside(handle).listed.insert(id.clone(), info.clone());
        let _ = inside(handle).identity.insert(&id, homekit_blob(7));
        let paired = |handle: *mut AscAirPlay| {
            let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info.clone())));
            (
                report.availability,
                report.flags & AIRPLAY_FLAG_PAIRED != 0,
                report.flags & AIRPLAY_FLAG_CODE_EVERY_TIME != 0,
            )
        };
        assert_eq!(paired(handle), (AIRPLAY_AVAILABLE, true, false));

        // Error 1 or 3 to 6 to the verify describes the receiver, not the
        // credentials: nothing is marked, and the host hears a refusal.
        for (kind, code) in [
            (ErrorKind::PairingFailed, AIRPLAY_ERROR_REFUSED),
            (ErrorKind::Busy, AIRPLAY_ERROR_BUSY),
            (ErrorKind::Refused, AIRPLAY_ERROR_REFUSED),
            (ErrorKind::Lost, AIRPLAY_ERROR_CONNECTION_LOST),
        ] {
            inside(handle).take_in(SenderEvent::Speaker {
                key: key.clone(),
                event: SpeakerEvent::Error(SpeakerError {
                    error: audiosync_airplay::error::SessionError::new(kind),
                    reason: kind.user_reason(),
                    retry_at: None,
                }),
            });
            let events = events_until(handle, |seen| {
                seen.iter().any(|e| e.kind == AIRPLAY_EVENT_ERROR)
            });
            let reported = events
                .iter()
                .find(|e| e.kind == AIRPLAY_EVENT_ERROR)
                .map(|e| e.error);
            assert_eq!(reported, Some(code), "{kind:?}: {events:?}");
            assert_eq!(paired(handle), (AIRPLAY_AVAILABLE, true, false), "{kind:?}");
        }

        // A rejected verify turns them down: it asks for a code every time.
        inside(handle).take_in(SenderEvent::Speaker {
            key,
            event: SpeakerEvent::Error(SpeakerError {
                error: audiosync_airplay::error::SessionError::new(ErrorKind::PairingRequired),
                reason: UserReason::PairingRequired,
                retry_at: None,
            }),
        });
        assert_eq!(paired(handle), (AIRPLAY_NEEDS_PIN, false, true));
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: P154, S223
    #[test]
    fn credentials_a_failed_sender_saw_turned_down_stay_turned_down_on_the_next_handle() {
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        let mut record = airplay2_only();
        record.txt.push(b"flags=0x4c".to_vec());
        let device =
            Device::from_records(record.device_key(), None, Some(&record)).expect("a device");
        let id = receiver_id(&device.key);
        let mut info = ReceiverInfo::new(device);
        info.plan = Ok(());
        inside(handle).listed.insert(id.clone(), info.clone());
        let _ = inside(handle).identity.insert(&id, homekit_blob(7));
        let c_id = CString::new(id.clone()).expect("no NUL");
        let c_other = CString::new("not-listed").expect("no NUL");
        // SAFETY: a live handle, used by this thread only; local C strings.
        let (marked, unknown) = unsafe {
            (
                asc_airplay_credentials_turned_down(handle, c_id.as_ptr()),
                asc_airplay_credentials_turned_down(handle, c_other.as_ptr()),
            )
        };
        assert!(marked && !unknown, "only stored credentials are marked");
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(info)));
        assert_eq!(report.availability, AIRPLAY_NEEDS_PIN);
        assert_eq!(report.flags & AIRPLAY_FLAG_PAIRED, 0);
        assert_ne!(report.flags & AIRPLAY_FLAG_CODE_EVERY_TIME, 0);
        assert_ne!(report.flags & AIRPLAY_FLAG_CREDENTIALS_TURNED_DOWN, 0);
        assert_ne!(report.flags & AIRPLAY_FLAG_CREDENTIALS_KEPT, 0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn forget_reaches_the_senders_airplay2_credentials_of_a_receiver_no_longer_listed() {
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        let mut blob = vec![1u8];
        blob.extend_from_slice(b"01234567-89AB-CDEF-0123-456789ABCDEF");
        blob.extend_from_slice(&[5; 64]);
        blob.extend_from_slice(b"receiver");
        let credentials = HomeKitCredentials::from_bytes(&blob).expect("a credential blob");
        let id = "02005E005353";
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x53]));
        inside(handle).pairing.insert(id.to_owned(), key.clone());
        inside(handle).take_in(SenderEvent::Pairing {
            key: key.clone(),
            event: PairingEvent::HomeKitPaired(credentials),
        });
        inside(handle).take_in(SenderEvent::Receiver(ReceiverEvent::Gone(key.clone())));
        assert!(!inside(handle).listed.contains_key(id) && !inside(handle).added.contains_key(id));
        assert_eq!(
            inside(handle).homekit_key(id),
            Some(key),
            "the sender keeps the credentials it paired with after the receiver is gone"
        );
        let c_id = CString::new(id).expect("no NUL");
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            assert_eq!(
                asc_airplay_forget_pairing(handle, c_id.as_ptr()),
                AIRPLAY_FORGET_FORGOTTEN
            );
        }
        assert_eq!(inside(handle).identity.get(id), None);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // The host cancels the pairing and then forgets it, while the pairing's
    // verify step still runs: the credentials it reports after that are
    // the forgotten pairing's.
    // covers: S224
    #[test]
    fn credentials_a_pairing_ending_after_a_forget_reports_are_dropped() {
        let folder = scratch("airplay2-identity-forget-while-ending");
        let path = folder.join("identity.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        let id = "02005E005355";
        let c_id = CString::new(id).expect("no NUL");
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x55]));
        inside(handle).pairing.insert(id.to_owned(), key.clone());
        // SAFETY: a live handle, used by this thread only; local C strings.
        unsafe {
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, c_path.as_ptr()),
                0
            );
            asc_airplay_cancel_pairing(handle, c_id.as_ptr());
            assert_eq!(
                asc_airplay_forget_pairing(handle, c_id.as_ptr()),
                AIRPLAY_FORGET_NOT_PAIRED
            );
        }
        inside(handle).take_in(SenderEvent::Pairing {
            key,
            event: PairingEvent::HomeKitPaired(homekit_blob(6)),
        });
        assert_eq!(inside(handle).identity.get(id), None);
        assert_eq!(
            inside(handle).homekit_key(id),
            None,
            "the sender's copy goes"
        );
        assert!(!inside(handle).ending.contains_key(id));
        // The sender keeps unverified credentials too, so forgetting them,
        // late or not, must reach its copy.
        let key = DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x57]));
        inside(handle).take_in(SenderEvent::Pairing {
            key: key.clone(),
            event: PairingEvent::PairedUnverified(homekit_blob(7)),
        });
        assert_eq!(inside(handle).homekit_key("02005E005357"), Some(key));
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        let (again, _) = IdentityStore::open(path);
        assert_eq!(again.get(id), None);
    }

    // covers: S223, S224
    #[test]
    fn credentials_a_session_reports_after_a_forget_are_dropped() {
        let id = "02005E005334";
        let mut handle = listing(vec![loopback_record(id, "Attic", closed_port())]);
        let c_id = c_string(id);
        inside(handle)
            .identity
            .insert(id, homekit_blob(6))
            .expect("kept");
        let late = |byte| SenderEvent::Speaker {
            key: DeviceKey::Id(DeviceId([0x02, 0, 0x5E, 0, 0x53, 0x34])),
            event: SpeakerEvent::HomeKitPaired(homekit_blob(byte)),
        };
        // SAFETY: a live handle, used by this thread only and destroyed
        // once; a local C string.
        unsafe {
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 50.0));
            assert_eq!(
                asc_airplay_forget_pairing(handle, c_id.as_ptr()),
                AIRPLAY_FORGET_FORGOTTEN
            );
            inside(handle).take_in(late(7));
            assert_eq!(inside(handle).identity.get(id), None);
            asc_airplay_remove_speaker(handle, c_id.as_ptr());

            // Switched on again, it pairs for good.
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 50.0));
            inside(handle).take_in(late(8));
            assert_eq!(inside(handle).identity.get(id), Some(&homekit_blob(8)));
            asc_airplay_destroy(&mut handle);
        }
    }

    // covers: S224
    #[test]
    fn forget_tells_the_host_when_the_identity_file_cant_be_written() {
        let folder = scratch("airplay2-identity-forget-unwritten");
        let path = folder.join("identity.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let id = "02005E005356";
        let c_id = CString::new(id).expect("no NUL");
        let mut handle = create_with(quiet);
        inside(handle).airplay2 = true;
        // SAFETY: a live handle, used by this thread only; the path is a
        // NUL-terminated string.
        unsafe {
            assert_eq!(
                asc_airplay_open_airplay2_identity(handle, c_path.as_ptr()),
                0
            );
        }
        inside(handle)
            .identity
            .insert(id, homekit_blob(3))
            .expect("written");
        // A folder where the file goes: nothing can be written there.
        std::fs::remove_file(&path).expect("the file is removed");
        std::fs::create_dir(&path).expect("the folder is made");
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            assert_eq!(
                asc_airplay_forget_pairing(handle, c_id.as_ptr()),
                AIRPLAY_FORGET_UNWRITTEN
            );
        }
        assert_eq!(
            inside(handle).identity.get(id),
            None,
            "forgotten all the same"
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S224
    #[test]
    fn what_the_files_lost_carries_over_to_the_next_sender_until_a_write_works() {
        let folder = scratch("airplay-pairings-carried");
        std::fs::create_dir_all(&folder).expect("the folder is made");
        let path = folder.join("pairings.dat");
        let identity_path = folder.join("identity.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let c_identity = CString::new(identity_path.to_str().expect("UTF-8")).expect("no NUL");
        let (forgotten, unsaved, saved) = ("02005E005360", "02005E005361", "02005E005362");
        let credentials = |fill: u8| {
            Credentials::new(
                "0123456789ABCDEF",
                [fill; audiosync_airplay::pairing::SECRET_BYTES],
            )
            .expect("valid credentials")
        };
        let open = |handle: *mut AscAirPlay| {
            inside(handle).airplay2 = true;
            // SAFETY: a live handle, used by this thread only; the paths are
            // NUL-terminated strings.
            unsafe {
                (
                    asc_airplay_open_pairings(handle, c_path.as_ptr()),
                    asc_airplay_open_airplay2_identity(handle, c_identity.as_ptr()),
                )
            }
        };
        let mut handle = create_with(quiet);
        assert_eq!(open(handle), (0, 0));
        inside(handle)
            .store
            .insert(forgotten, credentials(1))
            .expect("written");
        inside(handle)
            .identity
            .insert(forgotten, homekit_blob(1))
            .expect("written");
        let files = [&path, &identity_path].map(|file| std::fs::read(file).expect("the file"));
        // Folders where the files go: nothing can be written there.
        for file in [&path, &identity_path] {
            std::fs::remove_file(file).expect("the file is removed");
            std::fs::create_dir(file).expect("the folder is made");
        }
        assert!(
            inside(handle)
                .store
                .insert(unsaved, credentials(2))
                .is_err()
        );
        assert!(
            inside(handle)
                .identity
                .insert(unsaved, homekit_blob(2))
                .is_err()
        );
        let c_forgotten = CString::new(forgotten).expect("no NUL");
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            assert_eq!(
                asc_airplay_forget_pairing(handle, c_forgotten.as_ptr()),
                AIRPLAY_FORGET_UNWRITTEN
            );
        }
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        // The files read again as they were before their writes failed.
        for (file, bytes) in [&path, &identity_path].into_iter().zip(&files) {
            std::fs::remove_dir(file).expect("the folder goes");
            std::fs::write(file, bytes).expect("the file is back");
        }
        let mut handle = create_with(quiet);
        assert_eq!(open(handle), (1, 1), "the stores kept, not the files");
        let ap1 = &inside(handle).store;
        assert!(ap1.contains(unsaved) && !ap1.contains(forgotten));
        let ap2 = &inside(handle).identity;
        assert!(ap2.get(unsaved).is_some() && ap2.get(forgotten).is_none());
        // A write that works ends it: the next sender reads the files.
        inside(handle)
            .store
            .insert(saved, credentials(3))
            .expect("written");
        inside(handle)
            .identity
            .insert(saved, homekit_blob(3))
            .expect("written");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        for file in [&path, &identity_path] {
            std::fs::remove_file(file).expect("the file was written");
        }
        let mut handle = create_with(quiet);
        assert_eq!(open(handle), (0, 0));
        assert!(inside(handle).store.is_empty());
        assert!(inside(handle).identity.get(unsaved).is_none());
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S224
    #[test]
    fn a_store_kept_after_a_newer_sender_read_the_file_is_dropped_when_that_one_goes() {
        let folder = scratch("airplay-pairings-kept-stale");
        std::fs::create_dir_all(&folder).expect("the folder is made");
        let path = folder.join("pairings.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let (lost, saved) = ("02005E005363", "02005E005364");
        let credentials = |fill: u8| {
            Credentials::new(
                "0123456789ABCDEF",
                [fill; audiosync_airplay::pairing::SECRET_BYTES],
            )
            .expect("valid credentials")
        };
        // SAFETY: a live handle, used by this thread only; the path is a
        // NUL-terminated string.
        let open = |handle| unsafe { asc_airplay_open_pairings(handle, c_path.as_ptr()) };
        let mut failed = create_with(quiet);
        assert_eq!(open(failed), 0);
        // A folder where the file goes: nothing can be written there.
        std::fs::create_dir(&path).expect("the folder is made");
        assert!(inside(failed).store.insert(lost, credentials(1)).is_err());
        std::fs::remove_dir(&path).expect("the folder goes");
        // The retry's sender reads the file before the failed one is gone.
        let mut retry = create_with(quiet);
        assert_eq!(open(retry), 0);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut failed) };
        inside(retry)
            .store
            .insert(saved, credentials(2))
            .expect("written");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut retry) };
        let mut handle = create_with(quiet);
        assert_eq!(open(handle), 1, "the file, not the failed sender's store");
        assert!(inside(handle).store.contains(saved) && !inside(handle).store.contains(lost));
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S224
    #[test]
    fn a_sender_destroyed_after_a_newer_one_saved_keeps_no_store() {
        let folder = scratch("airplay-pairings-kept-order");
        std::fs::create_dir_all(&folder).expect("the folder is made");
        let path = folder.join("pairings.dat");
        let identity_path = folder.join("identity.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let c_identity = CString::new(identity_path.to_str().expect("UTF-8")).expect("no NUL");
        let (lost, saved) = ("02005E005365", "02005E005366");
        let credentials = |fill: u8| {
            Credentials::new(
                "0123456789ABCDEF",
                [fill; audiosync_airplay::pairing::SECRET_BYTES],
            )
            .expect("valid credentials")
        };
        let open = |handle: *mut AscAirPlay| {
            inside(handle).airplay2 = true;
            // SAFETY: a live handle, used by this thread only; the paths are
            // NUL-terminated strings.
            unsafe {
                (
                    asc_airplay_open_pairings(handle, c_path.as_ptr()),
                    asc_airplay_open_airplay2_identity(handle, c_identity.as_ptr()),
                )
            }
        };
        let mut failed = create_with(quiet);
        assert_eq!(open(failed), (0, 0));
        // Folders where the files go: nothing can be written there.
        for file in [&path, &identity_path] {
            let _ = std::fs::remove_file(file);
            std::fs::create_dir(file).expect("the folder is made");
        }
        assert!(inside(failed).store.insert(lost, credentials(1)).is_err());
        assert!(
            inside(failed)
                .identity
                .insert(lost, homekit_blob(1))
                .is_err()
        );
        for file in [&path, &identity_path] {
            std::fs::remove_dir(file).expect("the folder goes");
        }
        // The retry's sender opens, saves and goes before the failed one.
        let mut retry = create_with(quiet);
        assert_eq!(open(retry), (0, 0));
        inside(retry)
            .store
            .insert(saved, credentials(2))
            .expect("written");
        inside(retry)
            .identity
            .insert(saved, homekit_blob(2))
            .expect("written");
        // SAFETY: destroyed once each, by this thread.
        unsafe {
            asc_airplay_destroy(&mut retry);
            asc_airplay_destroy(&mut failed);
        }
        let mut handle = create_with(quiet);
        assert_eq!(
            open(handle),
            (1, 1),
            "the files, not the failed sender's stores"
        );
        assert!(inside(handle).store.contains(saved) && !inside(handle).store.contains(lost));
        let identity = &inside(handle).identity;
        assert!(identity.get(saved).is_some() && identity.get(lost).is_none());
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    fn pairing_events(events: &[Event]) -> Vec<(i32, String, i32)> {
        events
            .iter()
            .filter(|e| e.kind >= AIRPLAY_EVENT_PIN_NEEDED)
            .map(|e| (e.kind, e.id.clone(), e.error))
            .collect()
    }

    #[test]
    fn pairing_calls_with_null_or_unknown_arguments_do_nothing() {
        let id = c"02005E005301";
        let path = c"pairings.dat";
        // SAFETY: null handles and pointers are part of the contract.
        unsafe {
            assert_eq!(
                asc_airplay_open_pairings(ptr::null_mut(), path.as_ptr()),
                AIRPLAY_PAIRINGS_FAILED
            );
            assert!(!asc_airplay_start_pairing(ptr::null_mut(), id.as_ptr()));
            assert!(!asc_airplay_submit_pin(
                ptr::null_mut(),
                id.as_ptr(),
                c"1234".as_ptr()
            ));
            asc_airplay_cancel_pairing(ptr::null_mut(), id.as_ptr());
            assert!(!asc_airplay_set_password(
                ptr::null_mut(),
                id.as_ptr(),
                c"secret".as_ptr()
            ));
            assert_eq!(
                asc_airplay_forget_pairing(ptr::null_mut(), id.as_ptr()),
                AIRPLAY_FORGET_NOT_PAIRED
            );
        }
        let mut handle = asc_airplay_create();
        assert!(!handle.is_null());
        // SAFETY: a live handle, used by this thread only; null strings are
        // part of the contract.
        unsafe {
            assert_eq!(
                asc_airplay_open_pairings(handle, ptr::null()),
                AIRPLAY_PAIRINGS_FAILED
            );
            assert_eq!(
                asc_airplay_open_pairings(handle, c"".as_ptr()),
                AIRPLAY_PAIRINGS_FAILED
            );
            assert!(!asc_airplay_start_pairing(handle, ptr::null()));
            assert!(
                !asc_airplay_start_pairing(handle, id.as_ptr()),
                "only a listed receiver pairs"
            );
            assert!(
                !asc_airplay_submit_pin(handle, id.as_ptr(), c"1234".as_ptr()),
                "no pairing runs"
            );
            assert!(!asc_airplay_submit_pin(handle, id.as_ptr(), ptr::null()));
            asc_airplay_cancel_pairing(handle, id.as_ptr());
            asc_airplay_cancel_pairing(handle, ptr::null());
            assert!(!asc_airplay_set_password(
                handle,
                ptr::null(),
                c"secret".as_ptr()
            ));
            assert!(asc_airplay_set_password(
                handle,
                id.as_ptr(),
                c"secret".as_ptr()
            ));
            assert_eq!(inside(handle).passwords.len(), 1);
            assert!(!asc_airplay_set_password(
                handle,
                id.as_ptr(),
                c"\xff\xfe".as_ptr()
            ));
            assert_eq!(
                inside(handle).passwords.len(),
                1,
                "a password that isn't UTF-8 keeps the stored one"
            );
            assert!(asc_airplay_set_password(handle, id.as_ptr(), ptr::null()));
            assert!(inside(handle).passwords.is_empty(), "null forgets it");
            assert_eq!(
                asc_airplay_forget_pairing(handle, id.as_ptr()),
                AIRPLAY_FORGET_NOT_PAIRED
            );
            assert_eq!(
                asc_airplay_forget_pairing(handle, ptr::null()),
                AIRPLAY_FORGET_NOT_PAIRED
            );
            asc_airplay_destroy(&mut handle);
        }
    }

    #[test]
    fn a_pin_pairing_asks_for_the_pin_and_reports_how_it_ended() {
        let receiver = Loopback::start();
        let id = "02005E005308";
        let mut handle = listing(vec![apple_tv_at(id, "Den TV", receiver.port)]);
        let c_id = c"02005E005308";
        // SAFETY: a live handle, used by this thread only; local C strings.
        unsafe {
            assert!(asc_airplay_start_pairing(handle, c_id.as_ptr()));
        }
        // The loopback answers the pairing's first step with an empty 200,
        // which no Apple TV sends: the pairing fails before a PIN, without
        // credentials.
        let events = events_until(handle, |events| !pairing_events(events).is_empty());
        assert_eq!(
            pairing_events(&events),
            vec![(
                AIRPLAY_EVENT_PAIRING_FAILED,
                id.to_owned(),
                AIRPLAY_ERROR_INCOMPATIBLE
            )]
        );
        assert!(
            receiver.methods().contains(&Method::Post),
            "the Apple TV was asked to show a PIN"
        );
        assert!(inside(handle).store.is_empty() && inside(handle).pairing.is_empty());
        // SAFETY: as above.
        unsafe {
            assert!(
                !asc_airplay_submit_pin(handle, c_id.as_ptr(), c"1234".as_ptr()),
                "the pairing is over"
            );
        }

        // A pairing whose Apple TV shows a PIN (its SRP answer is the
        // crate's to test) waits for it.
        let key = inside(handle).listed[id].device.key.clone();
        inside(handle).pairing.insert(id.to_owned(), key.clone());
        inside(handle).take_in(SenderEvent::Pairing {
            key,
            event: PairingEvent::PinRequested,
        });
        let events = events_until(handle, |events| !pairing_events(events).is_empty());
        assert_eq!(
            pairing_events(&events),
            vec![(AIRPLAY_EVENT_PIN_NEEDED, id.to_owned(), 0)]
        );
        // SAFETY: as above.
        unsafe {
            assert!(
                !asc_airplay_submit_pin(handle, c_id.as_ptr(), c"12a4".as_ptr()),
                "digits only"
            );
            assert!(!asc_airplay_submit_pin(handle, c_id.as_ptr(), c"".as_ptr()));
            assert!(asc_airplay_submit_pin(
                handle,
                c_id.as_ptr(),
                c"1234".as_ptr()
            ));
        }
        // Turned down, it says why before asking again, in the debug log only.
        let key = inside(handle).listed[id].device.key.clone();
        for event in [
            PairingEvent::PinTurnedDown("error 2 (authentication) in answer to M3".to_owned()),
            PairingEvent::PinRequested,
        ] {
            inside(handle).take_in(SenderEvent::Pairing {
                key: key.clone(),
                event,
            });
        }
        let events = events_until(handle, |events| {
            events.iter().any(|e| e.kind == AIRPLAY_EVENT_PIN_NEEDED)
        });
        let lines: Vec<_> = events
            .iter()
            .map(|e| (e.kind, e.id.as_str(), e.detail.as_str()))
            .collect();
        let why = (
            AIRPLAY_EVENT_TRACE,
            id,
            "pairing: error 2 (authentication) in answer to M3",
        );
        let prompt = (AIRPLAY_EVENT_PIN_NEEDED, id, "");
        if debug_trace_on() {
            assert_eq!(lines, [why, prompt]);
        } else {
            assert_eq!(lines, [prompt]);
        }
        // SAFETY: as above.
        unsafe {
            asc_airplay_cancel_pairing(handle, c_id.as_ptr());
            assert!(inside(handle).pairing.is_empty(), "cancelled");
            assert!(
                !asc_airplay_submit_pin(handle, c_id.as_ptr(), c"1234".as_ptr()),
                "a cancelled pairing takes no PIN"
            );
            asc_airplay_destroy(&mut handle);
        }
    }

    #[test]
    fn a_pairing_asks_for_the_password_and_forgets_one_turned_down() {
        let receiver = Loopback::start_with(true);
        let id = "02005E005309";
        let mut handle = listing(vec![apple_tv_at(id, "Den TV", receiver.port)]);
        let c_id = c"02005E005309";
        // SAFETY: a live handle, used by this thread only; local C strings.
        unsafe {
            assert!(asc_airplay_start_pairing(handle, c_id.as_ptr()));
        }
        let events = events_until(handle, |events| {
            events
                .iter()
                .any(|e| e.kind == AIRPLAY_EVENT_PASSWORD_NEEDED)
        });
        assert_eq!(
            pairing_events(&events),
            vec![(
                AIRPLAY_EVENT_PASSWORD_NEEDED,
                id.to_owned(),
                AIRPLAY_ERROR_PASSWORD_REQUIRED
            )]
        );
        // SAFETY: as above.
        unsafe {
            assert!(asc_airplay_set_password(
                handle,
                c_id.as_ptr(),
                c"not it".as_ptr()
            ));
            assert!(asc_airplay_start_pairing(handle, c_id.as_ptr()));
        }
        let events = events_until(handle, |events| {
            events
                .iter()
                .any(|e| e.kind == AIRPLAY_EVENT_PASSWORD_NEEDED)
        });
        let needed = pairing_events(&events);
        assert_eq!(
            needed,
            vec![(
                AIRPLAY_EVENT_PASSWORD_NEEDED,
                id.to_owned(),
                AIRPLAY_ERROR_WRONG_PASSWORD
            )]
        );
        assert!(
            inside(handle).passwords.is_empty(),
            "a password turned down is forgotten"
        );
        assert!(events.iter().all(|e| !e.detail.contains("not it")));
        // SAFETY: as above.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn credentials_make_an_apple_tv_available_until_it_turns_them_down() {
        let id = "02005E005310";
        let mut handle = listing(vec![raop(id, "Den TV", APPLE_TV)]);
        let key = inside(handle).listed[id].device.key.clone();
        let credentials = audiosync_airplay::pairing::Credentials::new(
            "0123456789ABCDEF",
            [7; audiosync_airplay::pairing::SECRET_BYTES],
        )
        .expect("valid credentials");
        inside(handle).pairing.insert(id.to_owned(), key.clone());
        inside(handle).take_in(SenderEvent::Pairing {
            key: key.clone(),
            event: PairingEvent::Paired(credentials),
        });
        let seen = next(handle, 1);
        assert_eq!(seen[0].event, AIRPLAY_CHANGED);
        assert_eq!(seen[0].availability, AIRPLAY_AVAILABLE, "paired");
        let events = events_until(handle, |events| {
            events.iter().any(|e| e.kind == AIRPLAY_EVENT_PAIRED)
        });
        let paired = events
            .iter()
            .find(|e| e.kind == AIRPLAY_EVENT_PAIRED)
            .expect("paired");
        assert_eq!(
            (paired.id.as_str(), paired.detail.as_str()),
            (id, ""),
            "stored (in memory: no file opened)"
        );
        assert!(!paired.detail.contains("0123456789ABCDEF"));
        assert!(inside(handle).pairing.is_empty());

        // A device at its address that can't sign as it: the user is told,
        // and the credentials stay, so it can't wipe the pairing.
        inside(handle).take_in(SenderEvent::Speaker {
            key: key.clone(),
            event: SpeakerEvent::Error(SpeakerError {
                error: audiosync_airplay::error::SessionError::new(ErrorKind::ReceiverUnverified),
                reason: UserReason::ReceiverUnverified,
                retry_at: None,
            }),
        });
        let events = events_until(handle, |events| {
            events.iter().any(|e| e.kind == AIRPLAY_EVENT_ERROR)
        });
        assert!(
            events
                .iter()
                .any(|e| e.kind == AIRPLAY_EVENT_ERROR
                    && e.error == AIRPLAY_ERROR_RECEIVER_UNVERIFIED)
        );
        assert!(inside(handle).store.contains(id), "kept");

        // The Apple TV was reset, or something at its address answers in
        // its place: it turns the credentials down, and they stay.
        inside(handle).take_in(SenderEvent::Speaker {
            key,
            event: SpeakerEvent::Error(SpeakerError {
                error: audiosync_airplay::error::SessionError::new(ErrorKind::PairingRequired),
                reason: UserReason::PairingRequired,
                retry_at: None,
            }),
        });
        let seen = next(handle, 1);
        assert_eq!(seen[0].availability, AIRPLAY_NEEDS_PIN, "asks for its PIN");
        assert!(inside(handle).store.contains(id), "kept");
        let events = events_until(handle, |events| {
            events.iter().any(|e| e.kind == AIRPLAY_EVENT_ERROR)
        });
        assert!(
            events
                .iter()
                .any(|e| e.kind == AIRPLAY_EVENT_ERROR && e.error == AIRPLAY_ERROR_PAIRING_REQUIRED)
        );
        // SAFETY: a live handle, used by this thread only.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn a_wrong_pin_and_a_cancelled_pairing_are_told_apart() {
        let id = "02005E005311";
        let mut handle = listing(vec![raop(id, "Den TV", APPLE_TV)]);
        let key = inside(handle).listed[id].device.key.clone();
        let mut error = audiosync_airplay::error::SessionError::new(ErrorKind::PairingFailed);
        error.status = Some(470);
        inside(handle).take_in(SenderEvent::Pairing {
            key: key.clone(),
            event: PairingEvent::Failed {
                error: error.clone(),
                wrong_pin: true,
            },
        });
        inside(handle).take_in(SenderEvent::Pairing {
            key: key.clone(),
            event: PairingEvent::Failed {
                error: audiosync_airplay::error::SessionError::new(ErrorKind::Timeout),
                wrong_pin: false,
            },
        });
        inside(handle).take_in(SenderEvent::Pairing {
            key,
            event: PairingEvent::Stopped,
        });
        let events = events_until(handle, |events| pairing_events(events).len() >= 2);
        assert_eq!(
            pairing_events(&events),
            vec![
                (
                    AIRPLAY_EVENT_PAIRING_FAILED,
                    id.to_owned(),
                    AIRPLAY_ERROR_WRONG_PIN
                ),
                (
                    AIRPLAY_EVENT_PAIRING_FAILED,
                    id.to_owned(),
                    AIRPLAY_ERROR_NOT_RESPONDING
                ),
            ],
            "a stopped pairing reports nothing"
        );
        // SAFETY: a live handle, used by this thread only.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// A receiver on 127.0.0.1 whose port takes connections and never
    /// answers: a pairing with it stays open, waiting, until it is
    /// cancelled.
    fn silent_receiver() -> (TcpListener, u16) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a TCP port");
        let port = listener.local_addr().expect("its address").port();
        (listener, port)
    }

    /// Waits at most 10 s for the sender itself, not the handle's queues,
    /// to report that its pairing with `id` stopped: it does once a cancel
    /// reached it.
    fn sender_stopped_pairing(handle: *mut AscAirPlay, id: &str) -> bool {
        wait_for(|| {
            while let Some(event) = inside(handle).sender.poll_event() {
                if let SenderEvent::Pairing {
                    key,
                    event: PairingEvent::Stopped,
                } = &event
                    && receiver_id(key) == id
                {
                    return true;
                }
            }
            false
        })
    }

    // The PIN wait has no timeout (P51), so the Apple TV may drop out of
    // discovery while the user reads its PIN: the pairing still takes the
    // PIN, and turning the speaker off still cancels it at the sender
    // instead of leaving it waiting on an open connection.
    #[test]
    fn a_receiver_that_goes_away_mid_pairing_still_takes_the_pin_and_the_cancel() {
        let (_receiver, port) = silent_receiver();
        let id = "02005E005313";
        let c_id = c"02005E005313";
        let mut handle = listing(vec![apple_tv_at(id, "Den TV", port)]);
        let key = inside(handle).listed[id].device.key.clone();
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            assert!(asc_airplay_start_pairing(handle, c_id.as_ptr()));
        }
        inside(handle).take_in(SenderEvent::Pairing {
            key: key.clone(),
            event: PairingEvent::PinRequested,
        });
        inside(handle).take_in(SenderEvent::Receiver(ReceiverEvent::Gone(key)));
        assert_eq!(next(handle, 1)[0].event, AIRPLAY_GONE);
        // SAFETY: as above; local C strings.
        unsafe {
            assert!(
                asc_airplay_submit_pin(handle, c_id.as_ptr(), c"1234".as_ptr()),
                "the PIN still goes to the pairing"
            );
            asc_airplay_cancel_pairing(handle, c_id.as_ptr());
        }
        assert!(
            sender_stopped_pairing(handle, id),
            "the cancel reached the sender"
        );
        // SAFETY: as above; local C strings.
        unsafe {
            assert!(
                !asc_airplay_submit_pin(handle, c_id.as_ptr(), c"1234".as_ptr()),
                "a cancelled pairing takes no PIN"
            );
            asc_airplay_destroy(&mut handle);
        }
    }

    // A group click can cancel a member's pairing and start it again back
    // to back: the cancelled pairing's Stopped, reported after the new one
    // started, doesn't end the new one, whose PIN would then be refused.
    #[test]
    fn a_late_stopped_from_a_cancelled_pairing_does_not_end_the_next_one() {
        let (_receiver, port) = silent_receiver();
        let id = "02005E005314";
        let c_id = c"02005E005314";
        let mut handle = listing(vec![apple_tv_at(id, "Den TV", port)]);
        let key = inside(handle).listed[id].device.key.clone();
        // Marked as running without a pairing on the sender, so its real
        // end can't arrive before the one below (see the next test).
        inside(handle).pairing.insert(id.to_owned(), key.clone());
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            asc_airplay_cancel_pairing(handle, c_id.as_ptr());
            assert!(asc_airplay_start_pairing(handle, c_id.as_ptr()));
        }
        assert!(
            inside(handle).ending.contains_key(id),
            "the new pairing waits for the cancelled one's end"
        );
        inside(handle).take_in(SenderEvent::Pairing {
            key,
            event: PairingEvent::Stopped,
        });
        // SAFETY: as above; local C strings.
        unsafe {
            assert!(
                asc_airplay_submit_pin(handle, c_id.as_ptr(), c"1234".as_ptr()),
                "the new pairing takes its PIN"
            );
            asc_airplay_destroy(&mut handle);
        }
    }

    /// The events the handle has ready now, taken without waiting.
    fn waiting_events(handle: *mut AscAirPlay) -> Vec<Event> {
        let mut seen = Vec::new();
        loop {
            let mut raw = blank_event();
            // SAFETY: a live handle, used by this thread only; a local out struct.
            if !unsafe { asc_airplay_next_event(handle, &mut raw) } {
                return seen;
            }
            seen.push(Event {
                kind: raw.kind,
                id: text(raw.id),
                state: raw.state,
                error: raw.error,
                unsupported: raw.unsupported,
                retry_ms: raw.retry_ms,
                latency_ms: raw.latency_ms,
                receiver_latency_frames: raw.receiver_latency_frames,
                restarted: raw.restarted,
                detail: text(raw.detail),
                volume: raw.volume,
                warning: raw.warning,
                remote: raw.remote,
                receiver_latency_us: raw.receiver_latency_us,
                receiver_latency_sources: raw.receiver_latency_sources,
                device_level: raw.device_level,
            });
        }
    }

    // A cancelled pairing may have failed before the cancel reached the
    // sender: its failure, taken after a new pairing started back to back,
    // belongs to the cancelled one. It neither reaches the host nor ends
    // the new pairing, which still takes its PIN once it asks for one.
    #[test]
    fn a_late_failure_from_a_cancelled_pairing_does_not_end_the_next_one() {
        let (_receiver, port) = silent_receiver();
        let id = "02005E005315";
        let c_id = c"02005E005315";
        let mut handle = listing(vec![apple_tv_at(id, "Den TV", port)]);
        let key = inside(handle).listed[id].device.key.clone();
        waiting_events(handle);
        // The first pairing is marked as running without a pairing on the
        // sender, so no real end of it can arrive before the one below and
        // let the next pairing start at once (the test would then race the
        // sender's thread).
        inside(handle).pairing.insert(id.to_owned(), key.clone());
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            asc_airplay_cancel_pairing(handle, c_id.as_ptr());
            assert!(asc_airplay_start_pairing(handle, c_id.as_ptr()));
        }
        assert!(
            inside(handle).ending.contains_key(id),
            "the new pairing waits for the cancelled one's end"
        );
        inside(handle).take_in(SenderEvent::Pairing {
            key: key.clone(),
            event: PairingEvent::Failed {
                error: audiosync_airplay::error::SessionError::new(ErrorKind::PairingCancelled),
                wrong_pin: false,
            },
        });
        assert_eq!(
            pairing_events(&waiting_events(handle)),
            vec![],
            "the cancelled pairing's end isn't the host's news"
        );
        inside(handle).take_in(SenderEvent::Pairing {
            key,
            event: PairingEvent::PinRequested,
        });
        assert_eq!(
            pairing_events(&waiting_events(handle)),
            vec![(AIRPLAY_EVENT_PIN_NEEDED, id.to_owned(), 0)],
            "the new pairing asks for its PIN"
        );
        // SAFETY: as above; local C strings.
        unsafe {
            assert!(
                asc_airplay_submit_pin(handle, c_id.as_ptr(), c"1234".as_ptr()),
                "the new pairing takes its PIN"
            );
            asc_airplay_destroy(&mut handle);
        }
    }

    /// A late success from a cancelled pairing, as the sender reports it.
    fn late_success(key: DeviceKey) -> SenderEvent {
        SenderEvent::Pairing {
            key,
            event: PairingEvent::Paired(
                audiosync_airplay::pairing::Credentials::new(
                    "0123456789ABCDEF",
                    [5; audiosync_airplay::pairing::SECRET_BYTES],
                )
                .expect("valid credentials"),
            ),
        }
    }

    /// After a late success: the credentials are stored, the receiver is
    /// listed as able to play, and the host was told `told` of pairings.
    fn stored_and_told(handle: *mut AscAirPlay, id: &str, told: Vec<(i32, String, i32)>) {
        assert_eq!(
            pairing_events(&waiting_events(handle)),
            vec![],
            "nothing is told before the receiver change it follows"
        );
        assert_eq!(next(handle, 1)[0].availability, AIRPLAY_AVAILABLE, "stored");
        assert!(inside(handle).store.contains(id));
        assert_eq!(pairing_events(&waiting_events(handle)), told);
    }

    // A pairing replaced by a new one may have succeeded just before. Its
    // credentials are real, so they are stored and the receiver is listed
    // as able to play; and the Apple TV is paired now, so the new pairing,
    // still waiting for that end, never starts (no second PIN): the host
    // hears of it as a pairing that paired.
    #[test]
    fn a_late_success_from_a_replaced_pairing_finishes_the_new_one_as_paired() {
        let (_receiver, port) = silent_receiver();
        let id = "02005E005316";
        let c_id = c"02005E005316";
        let mut handle = listing(vec![apple_tv_at(id, "Den TV", port)]);
        let key = inside(handle).listed[id].device.key.clone();
        waiting_events(handle);
        // The first pairing is marked as running without a pairing on the
        // sender, so no real end of it can arrive before the one below.
        inside(handle).pairing.insert(id.to_owned(), key.clone());
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe { assert!(asc_airplay_start_pairing(handle, c_id.as_ptr())) };
        assert!(
            matches!(inside(handle).ending.get(id), Some(Some(_))),
            "the new pairing waits for the replaced one's end"
        );
        inside(handle).take_in(late_success(key));
        stored_and_told(handle, id, vec![(AIRPLAY_EVENT_PAIRED, id.to_owned(), 0)]);
        assert!(
            !inside(handle).ending.contains_key(id),
            "nothing waits any more"
        );
        // SAFETY: as above; local C strings.
        unsafe {
            assert!(
                !asc_airplay_submit_pin(handle, c_id.as_ptr(), c"1234".as_ptr()),
                "no pairing runs to take a PIN"
            );
            asc_airplay_destroy(&mut handle);
        }
    }

    // The user cancels a pairing and starts it again at once, but the
    // cancelled pairing had already succeeded. The pairing started since
    // waits for that end and then never starts, so no second PIN shows for
    // an Apple TV that is paired: the host hears of it as a pairing that
    // paired, and the credentials are stored.
    #[test]
    fn a_late_success_from_a_cancelled_pairing_finishes_the_next_one_as_paired() {
        let (_receiver, port) = silent_receiver();
        let id = "02005E005318";
        let c_id = c"02005E005318";
        let mut handle = listing(vec![apple_tv_at(id, "Den TV", port)]);
        let key = inside(handle).listed[id].device.key.clone();
        waiting_events(handle);
        // Marked as running without a pairing on the sender (see above).
        inside(handle).pairing.insert(id.to_owned(), key.clone());
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            asc_airplay_cancel_pairing(handle, c_id.as_ptr());
            assert!(asc_airplay_start_pairing(handle, c_id.as_ptr()));
        }
        assert!(
            matches!(inside(handle).ending.get(id), Some(Some(_))),
            "the new pairing waits for the cancelled one's end"
        );
        inside(handle).take_in(late_success(key));
        stored_and_told(handle, id, vec![(AIRPLAY_EVENT_PAIRED, id.to_owned(), 0)]);
        assert!(
            !inside(handle).ending.contains_key(id),
            "nothing waits any more"
        );
        // SAFETY: as above; local C strings.
        unsafe {
            assert!(
                !asc_airplay_submit_pin(handle, c_id.as_ptr(), c"1234".as_ptr()),
                "no pairing runs to take a PIN"
            );
            asc_airplay_destroy(&mut handle);
        }
    }

    // With no pairing waiting for it (the one started since was cancelled
    // too), a cancelled pairing's success is stored and the receiver listed
    // again, but the host hears nothing of it.
    #[test]
    fn a_late_success_with_no_pairing_waiting_is_only_stored() {
        let (_receiver, port) = silent_receiver();
        let id = "02005E005319";
        let c_id = c"02005E005319";
        let mut handle = listing(vec![apple_tv_at(id, "Den TV", port)]);
        let key = inside(handle).listed[id].device.key.clone();
        waiting_events(handle);
        inside(handle).pairing.insert(id.to_owned(), key.clone());
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            asc_airplay_cancel_pairing(handle, c_id.as_ptr());
            assert!(asc_airplay_start_pairing(handle, c_id.as_ptr()));
            asc_airplay_cancel_pairing(handle, c_id.as_ptr());
        }
        assert!(
            matches!(inside(handle).ending.get(id), Some(None)),
            "nothing waits for the cancelled pairing's end"
        );
        inside(handle).take_in(late_success(key));
        stored_and_told(handle, id, vec![]);
        assert!(!inside(handle).ending.contains_key(id));
        assert!(!inside(handle).pairing.contains_key(id), "none started");
        // SAFETY: a live handle, used by this thread only.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // The host takes the receiver changes first, then the events. An Apple
    // TV that turns its stored credentials down is listed as needing a PIN
    // again before its error is queued; when that happens while the host
    // takes events, the error waits for the next round, after the change,
    // so the host pairs it again instead of switching it off.
    #[test]
    fn an_event_waits_for_the_receiver_change_queued_before_it() {
        let id = "02005E005317";
        let mut handle = listing(vec![raop(id, "Den TV", APPLE_TV)]);
        let key = inside(handle).listed[id].device.key.clone();
        let credentials = audiosync_airplay::pairing::Credentials::new(
            "0123456789ABCDEF",
            [3; audiosync_airplay::pairing::SECRET_BYTES],
        )
        .expect("valid credentials");
        inside(handle)
            .store
            .insert(id, credentials)
            .expect("in memory");
        waiting_events(handle);

        // The host's round: no receiver change waits, so it takes events.
        let mut receiver = empty();
        // SAFETY: a live handle, used by this thread only; a local out struct.
        assert!(!unsafe { asc_airplay_next_receiver(handle, &mut receiver) });
        inside(handle).take_in(SenderEvent::Pairing {
            key: key.clone(),
            event: PairingEvent::PinRequested,
        });
        inside(handle).take_in(SenderEvent::Speaker {
            key,
            event: SpeakerEvent::Error(SpeakerError {
                error: audiosync_airplay::error::SessionError::new(ErrorKind::PairingRequired),
                reason: UserReason::PairingRequired,
                retry_at: None,
            }),
        });
        let first = waiting_events(handle);
        assert_eq!(
            first.iter().map(|e| e.kind).collect::<Vec<_>>(),
            vec![AIRPLAY_EVENT_PIN_NEEDED],
            "an event queued before the change goes out; the error waits: {first:?}"
        );

        // The next round takes the change, then the error.
        let seen = next(handle, 1);
        assert_eq!(seen[0].availability, AIRPLAY_NEEDS_PIN, "forgotten");
        let second = waiting_events(handle);
        assert_eq!(
            second.iter().map(|e| (e.kind, e.error)).collect::<Vec<_>>(),
            vec![(AIRPLAY_EVENT_ERROR, AIRPLAY_ERROR_PAIRING_REQUIRED)]
        );
        // SAFETY: a live handle, used by this thread only.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn pairings_last_across_handles_through_the_store_file() {
        let folder = scratch("ffi-pairings");
        let path = folder.join("AudioSync").join("airplay-pairings.dat");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let id = "02005E005312";

        let mut first = asc_airplay_create();
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            assert_eq!(asc_airplay_open_pairings(first, c_path.as_ptr()), 0);
        }
        start_with(
            first,
            vec![BrowseEvent::Resolved(raop(id, "Den TV", APPLE_TV))],
        );
        assert_eq!(next(first, 1)[0].availability, AIRPLAY_NEEDS_PIN);
        let key = inside(first).listed[id].device.key.clone();
        inside(first).take_in(SenderEvent::Pairing {
            key,
            event: PairingEvent::Paired(
                audiosync_airplay::pairing::Credentials::new(
                    "0123456789ABCDEF",
                    [9; audiosync_airplay::pairing::SECRET_BYTES],
                )
                .expect("valid credentials"),
            ),
        });
        assert_eq!(next(first, 1)[0].availability, AIRPLAY_AVAILABLE);
        assert!(path.exists(), "written at once");
        // SAFETY: as above.
        unsafe { asc_airplay_destroy(&mut first) };

        let mut second = asc_airplay_create();
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            assert_eq!(asc_airplay_open_pairings(second, c_path.as_ptr()), 1);
        }
        start_with(
            second,
            vec![BrowseEvent::Resolved(raop(id, "Den TV", APPLE_TV))],
        );
        assert_eq!(
            next(second, 1)[0].availability,
            AIRPLAY_AVAILABLE,
            "paired at the last run"
        );
        let c_id = CString::new(id).expect("no NUL");
        // SAFETY: as above.
        unsafe {
            assert_eq!(
                asc_airplay_forget_pairing(second, c_id.as_ptr()),
                AIRPLAY_FORGET_FORGOTTEN
            );
            assert_eq!(
                asc_airplay_forget_pairing(second, c_id.as_ptr()),
                AIRPLAY_FORGET_NOT_PAIRED
            );
        }
        assert_eq!(next(second, 1)[0].availability, AIRPLAY_NEEDS_PIN);
        assert!(!path.exists(), "nothing paired, no file");
        // SAFETY: as above.
        unsafe { asc_airplay_destroy(&mut second) };

        // A file in no known format is ignored.
        std::fs::create_dir_all(path.parent().expect("its folder")).expect("folder");
        std::fs::write(&path, b"something else").expect("written");
        let mut third = asc_airplay_create();
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            assert_eq!(
                asc_airplay_open_pairings(third, c_path.as_ptr()),
                AIRPLAY_PAIRINGS_IGNORED
            );
            asc_airplay_destroy(&mut third);
        }
        let _ = std::fs::remove_dir_all(&folder);
    }

    // covers: S224
    #[test]
    fn an_unreadable_pairings_file_is_told_apart_from_one_in_the_wrong_format() {
        // A folder in the file's place can't be read, as a permission or disk
        // error would: it is left as it is, so pairings made now aren't saved.
        let folder = scratch("ffi-pairings-unreadable");
        let path = folder.join("airplay-pairings.dat");
        std::fs::create_dir_all(&path).expect("a folder");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let mut handle = asc_airplay_create();
        // SAFETY: a live handle, used by this thread only; a local C string.
        unsafe {
            assert_eq!(
                asc_airplay_open_pairings(handle, c_path.as_ptr()),
                AIRPLAY_PAIRINGS_UNREADABLE
            );
            asc_airplay_destroy(&mut handle);
        }
        let _ = std::fs::remove_dir_all(&folder);
    }

    // covers: S224
    #[test]
    fn forget_deletes_a_kept_aside_copy_that_holds_a_receiver_the_store_no_longer_pairs() {
        let folder = scratch("ffi-forget-copy");
        std::fs::create_dir_all(&folder).expect("folder");
        let path = folder.join("airplay-pairings.dat");
        let id = "02005E005322";
        let mut copy = crate::airplay_pairings::MAGIC.to_vec();
        copy.push(crate::airplay_pairings::VERSION);
        copy.extend_from_slice(&u16::try_from(id.len()).expect("short").to_le_bytes());
        copy.extend_from_slice(id.as_bytes());
        copy.extend_from_slice(&[3, 0, 1, 2, 3]);
        let kept = folder.join("airplay-pairings.ignored-1.dat");
        std::fs::write(&kept, &copy).expect("written");
        let c_path = CString::new(path.to_str().expect("UTF-8")).expect("no NUL");
        let c_id = CString::new(id).expect("no NUL");
        let mut handle = asc_airplay_create();
        // SAFETY: a live handle, used by this thread only; local C strings.
        unsafe {
            assert_eq!(asc_airplay_open_pairings(handle, c_path.as_ptr()), 0);
            assert_eq!(
                asc_airplay_forget_pairing(handle, c_id.as_ptr()),
                AIRPLAY_FORGET_NOT_PAIRED,
                "it wasn't paired"
            );
            asc_airplay_destroy(&mut handle);
        }
        assert!(!kept.exists(), "the copy holding its ID is deleted");
        let _ = std::fs::remove_dir_all(&folder);
    }

    fn pair_member(last: u8, flags: &str) -> Device {
        let mut record = airplay2_only();
        record.instance = format!("HomePod {last}");
        record.txt = vec![
            format!("deviceid=02:00:5E:00:53:{last:02X}").into_bytes(),
            b"features=0x0,0x40".to_vec(),
            b"model=AudioAccessory5,1".to_vec(),
            format!("flags={flags}").into_bytes(),
            b"tsid=A1B2C3D4-0000-4000-8000-00000000AAAA".to_vec(),
            b"gpn=Kitchen".to_vec(),
        ];
        Device::from_records(record.device_key(), None, Some(&record)).expect("a device")
    }

    #[test]
    fn a_target_named_in_the_pcm_variable_gives_every_member_pcm() {
        let mut handle = create_with(quiet);
        let (left, right) = (pair_member(0x31, "0x2004"), pair_member(0x32, "0x4"));
        let found = audiosync_airplay::targets::find_targets([&left, &right]);
        let pair = found.first().cloned().expect("a pair");
        let pair_id = pair.id.to_string();
        let member_ids = format!("{}, {}", receiver_id(&left.key), receiver_id(&right.key));
        for (list, pcm) in [
            (format!("{pair_id}, 0011223344AA"), true),
            (member_ids, false),
            (String::new(), false),
        ] {
            let airplay = inside(handle);
            let options = target_options(airplay, &pair_id, 40.0, Duration::ZERO, Some(&list));
            let members = audiosync_airplay::sender::member_options(
                &pair,
                &options,
                member_credentials(airplay),
            );
            let keys: Vec<_> = members.iter().map(|(key, _)| key.clone()).collect();
            assert_eq!(keys, [left.key.clone(), right.key.clone()], "{list}");
            assert!(members.iter().all(|(_, own)| own.pcm == pcm), "{list}");
        }
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn adding_a_stereo_pair_again_keeps_its_own_offset() {
        let mut handle = create_with(quiet);
        let (left, right) = (pair_member(0x13, "0x2004"), pair_member(0x14, "0x4"));
        let found = audiosync_airplay::targets::find_targets([&left, &right]);
        let pair = found.first().cloned().expect("a pair");
        let pair_id = pair.id.to_string();
        inside(handle).airplay2 = true;
        inside(handle).take_in(SenderEvent::Receiver(ReceiverEvent::Target(
            TargetChange::Updated(Box::new(pair)),
        )));
        let c_id = c_string(&pair_id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0));
            assert_eq!(
                asc_airplay_set_speaker_offset(handle, c_id.as_ptr(), 500.0),
                500.0
            );
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 60.0));
        }
        assert_eq!(
            inside(handle).added[&pair_id].offset,
            Duration::from_millis(500)
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn a_stereo_pair_is_listed_and_added_as_one_target_only_with_the_switch_on() {
        let mut handle = create_with(quiet);
        // The AirPlay 2 flag off (S312).
        inside(handle).airplay2 = false;
        let (left, right) = (pair_member(0x11, "0x2004"), pair_member(0x12, "0x4"));
        let found = audiosync_airplay::targets::find_targets([&left, &right]);
        let pair = found.first().cloned().expect("a pair");
        let pair_id = pair.id.to_string();
        let mut member = ReceiverInfo::new(left.clone());
        member.target = Some(pair.id.clone());
        let updated = || {
            SenderEvent::Receiver(ReceiverEvent::Target(TargetChange::Updated(Box::new(
                pair.clone(),
            ))))
        };

        inside(handle).take_in(updated());
        assert!(inside(handle).targets.is_empty(), "the switch is off");
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(member.clone())));
        assert_eq!(text(report.target), "");

        inside(handle).airplay2 = true;
        inside(handle).take_in(updated());
        let queued = inside(handle).receivers.pop_back().expect("queued");
        let report = inside(handle).report(queued);
        assert_eq!(report.event, AIRPLAY_APPEARED);
        assert_eq!(text(report.id), pair_id);
        assert_eq!(text(report.name), "Kitchen");
        assert_ne!(report.flags & AIRPLAY_FLAG_TARGET, 0);
        assert_eq!(report.flags & AIRPLAY_FLAG_INCOMPLETE, 0);
        assert_eq!(text(report.target), "");
        let report = inside(handle).report(ReceiverEvent::Target(TargetChange::Updated(Box::new(
            pair.clone(),
        ))));
        assert_eq!(report.event, AIRPLAY_CHANGED);
        let report = inside(handle).report(ReceiverEvent::Changed(Box::new(member)));
        assert_eq!(text(report.target), pair_id);

        let c_id = CString::new(pair_id.clone()).expect("an ID");
        // SAFETY: a live handle and a NUL-terminated ID.
        unsafe {
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0));
        }
        for (key, state) in [
            (&left.key, SpeakerState::Connecting),
            (&right.key, SpeakerState::Playing),
            (&left.key, SpeakerState::Playing),
        ] {
            let event = SpeakerEvent::State(state);
            inside(handle).take_in(SenderEvent::Speaker {
                key: key.clone(),
                event,
            });
        }
        let states: Vec<_> = inside(handle)
            .events
            .iter()
            .filter_map(|(_, pending)| match pending {
                Pending::Speaker(id, SpeakerEvent::State(state)) if *id == pair_id => Some(*state),
                _ => None,
            })
            .collect();
        assert_eq!(states, [SpeakerState::Connecting, SpeakerState::Playing]);
        inside(handle).take_in(SenderEvent::TargetMissing {
            id: pair.id.clone(),
            missing: vec![left.key.clone()],
        });
        let queued = inside(handle).receivers.pop_back().expect("queued");
        let report = inside(handle).report(queued);
        assert_ne!(report.flags & AIRPLAY_FLAG_INCOMPLETE, 0);
        let silent = pair.members.iter().find(|member| member.key == left.key);
        assert_eq!(text(report.missing), silent.expect("a member").name);
        // SAFETY: a live handle and a NUL-terminated ID.
        unsafe {
            assert!(asc_airplay_set_volume(handle, c_id.as_ptr(), 60.0));
            assert!(asc_airplay_remove_speaker(handle, c_id.as_ptr()));
        }
        inside(handle).take_in(SenderEvent::Receiver(ReceiverEvent::Target(
            TargetChange::Gone(pair.id.clone()),
        )));
        assert!(inside(handle).targets.is_empty());
        let queued = inside(handle).receivers.pop_back().expect("queued");
        let report = inside(handle).report(queued);
        assert_eq!(report.event, AIRPLAY_GONE);
        assert_eq!(text(report.id), pair_id);
        // SAFETY: the handle is live and used by no other call.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn removing_a_stereo_pair_reports_it_again_without_its_missing_side() {
        let mut handle = create_with(quiet);
        let (left, right) = (pair_member(0x18, "0x2004"), pair_member(0x19, "0x4"));
        let found = audiosync_airplay::targets::find_targets([&left, &right]);
        let pair = found.first().cloned().expect("a pair");
        let pair_id = pair.id.to_string();
        inside(handle).airplay2 = true;
        inside(handle).take_in(SenderEvent::Receiver(ReceiverEvent::Target(
            TargetChange::Updated(Box::new(pair.clone())),
        )));
        let c_id = c_string(&pair_id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0)) };
        inside(handle).take_in(SenderEvent::TargetMissing {
            id: pair.id.clone(),
            missing: vec![right.key.clone()],
        });
        while let Some(queued) = inside(handle).receivers.pop_front() {
            inside(handle).report(queued);
        }

        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_remove_speaker(handle, c_id.as_ptr())) };
        let queued = inside(handle).receivers.pop_back().expect("queued");
        let report = inside(handle).report(queued);
        assert_eq!(report.event, AIRPLAY_CHANGED);
        assert_eq!(text(report.id), pair_id);
        assert_eq!(report.flags & AIRPLAY_FLAG_INCOMPLETE, 0);
        assert_eq!(text(report.missing), "");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    #[test]
    fn a_missing_side_sent_after_a_stereo_pair_is_removed_is_ignored() {
        let mut handle = create_with(quiet);
        let (left, right) = (pair_member(0x1C, "0x2004"), pair_member(0x1D, "0x4"));
        let found = audiosync_airplay::targets::find_targets([&left, &right]);
        let pair = found.first().cloned().expect("a pair");
        let pair_id = pair.id.to_string();
        inside(handle).airplay2 = true;
        inside(handle).take_in(SenderEvent::Receiver(ReceiverEvent::Target(
            TargetChange::Updated(Box::new(pair.clone())),
        )));
        let c_id = c_string(&pair_id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0));
            assert!(asc_airplay_remove_speaker(handle, c_id.as_ptr()));
        }
        while let Some(queued) = inside(handle).receivers.pop_front() {
            inside(handle).report(queued);
        }

        inside(handle).take_in(SenderEvent::TargetMissing {
            id: pair.id.clone(),
            missing: vec![right.key.clone()],
        });
        let report =
            inside(handle).report(ReceiverEvent::Target(TargetChange::Updated(Box::new(pair))));
        assert_eq!(report.flags & AIRPLAY_FLAG_INCOMPLETE, 0);
        assert_eq!(text(report.missing), "");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// What an added stereo pair reports to the host once its left (`true`)
    /// and right members send `events`.
    fn pair_reports(events: Vec<(bool, SpeakerEvent)>) -> Vec<SpeakerEvent> {
        let mut handle = create_with(quiet);
        let (left, right) = (pair_member(0x1A, "0x2004"), pair_member(0x1B, "0x4"));
        let found = audiosync_airplay::targets::find_targets([&left, &right]);
        let pair = found.first().cloned().expect("a pair");
        let pair_id = pair.id.to_string();
        inside(handle).airplay2 = true;
        inside(handle).take_in(SenderEvent::Receiver(ReceiverEvent::Target(
            TargetChange::Updated(Box::new(pair)),
        )));
        let c_id = c_string(&pair_id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0)) };
        for (is_left, event) in events {
            let key = if is_left { &left.key } else { &right.key };
            inside(handle).take_in(SenderEvent::Speaker {
                key: key.clone(),
                event,
            });
        }
        let reported = inside(handle)
            .events
            .iter()
            .filter_map(|(_, pending)| match pending {
                Pending::Speaker(id, event) if *id == pair_id => Some(event.clone()),
                _ => None,
            })
            .collect();
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        reported
    }

    fn member_error(
        kind: ErrorKind,
        reason: UserReason,
        retry_at: Option<Instant>,
    ) -> SpeakerEvent {
        SpeakerEvent::Error(SpeakerError {
            error: audiosync_airplay::error::SessionError::new(kind),
            reason,
            retry_at,
        })
    }

    // covers: P176
    #[test]
    fn a_pair_member_failing_while_the_other_connects_leaves_the_pair_on() {
        let retry = Instant::now() + Duration::from_secs(1);
        let one_fails = vec![
            (true, SpeakerEvent::State(SpeakerState::Connecting)),
            (false, SpeakerEvent::State(SpeakerState::Connecting)),
            (
                false,
                member_error(ErrorKind::Lost, UserReason::ConnectionLost, Some(retry)),
            ),
            (
                false,
                SpeakerEvent::State(SpeakerState::Retrying { at: retry }),
            ),
            (
                false,
                member_error(ErrorKind::Refused, UserReason::Refused, None),
            ),
            (false, SpeakerEvent::State(SpeakerState::Failed)),
        ];
        let reported = pair_reports(one_fails.clone());
        assert!(
            matches!(
                reported.as_slice(),
                [SpeakerEvent::State(SpeakerState::Connecting)]
            ),
            "{reported:?}"
        );

        let mut both_fail = one_fails;
        both_fail.push((
            true,
            member_error(ErrorKind::Refused, UserReason::Refused, None),
        ));
        both_fail.push((true, SpeakerEvent::State(SpeakerState::Failed)));
        let reported = pair_reports(both_fail);
        assert!(
            matches!(
                reported.as_slice(),
                [
                    SpeakerEvent::State(SpeakerState::Connecting),
                    SpeakerEvent::Error(SpeakerError {
                        reason: UserReason::Refused,
                        ..
                    }),
                    SpeakerEvent::State(SpeakerState::Failed),
                ]
            ),
            "{reported:?}"
        );
    }

    // covers: P176
    #[test]
    fn the_only_playing_pair_member_lost_reports_its_error_for_the_pair() {
        let retry = Instant::now() + Duration::from_secs(1);
        let reported = pair_reports(vec![
            (true, SpeakerEvent::State(SpeakerState::Playing)),
            (false, SpeakerEvent::State(SpeakerState::Failed)),
            (
                true,
                member_error(ErrorKind::Lost, UserReason::ConnectionLost, Some(retry)),
            ),
            (
                true,
                SpeakerEvent::State(SpeakerState::Retrying { at: retry }),
            ),
        ]);
        assert!(
            matches!(
                reported.as_slice(),
                [
                    SpeakerEvent::State(SpeakerState::Playing),
                    SpeakerEvent::Error(SpeakerError {
                        reason: UserReason::ConnectionLost,
                        ..
                    }),
                    SpeakerEvent::State(SpeakerState::Retrying { .. }),
                ]
            ),
            "{reported:?}"
        );
    }

    #[test]
    fn a_home_theater_group_names_its_apple_tv_and_a_pair_none() {
        let mut handle = create_with(quiet);
        let (left, right) = (pair_member(0x15, "0x2004"), pair_member(0x16, "0x4"));
        let apple_tv = pair_member(0x17, "0x4");
        let pair = audiosync_airplay::targets::find_targets([&left, &right])
            .first()
            .cloned()
            .expect("a pair");
        let mut group = pair.clone();
        group.control = Some(apple_tv.key.clone());
        inside(handle).airplay2 = true;
        let report = inside(handle).report(ReceiverEvent::Target(TargetChange::Updated(Box::new(
            group,
        ))));
        assert_eq!(text(report.control), receiver_id(&apple_tv.key));
        let report =
            inside(handle).report(ReceiverEvent::Target(TargetChange::Updated(Box::new(pair))));
        assert_eq!(text(report.control), "");
        // SAFETY: the handle is live and used by no other call.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// A browser that hands over what the test queues while it runs.
    #[derive(Clone, Default)]
    struct Announcements(Arc<Mutex<std::collections::VecDeque<BrowseEvent>>>);

    impl Announcements {
        fn push(&self, event: BrowseEvent) {
            self.0.lock().unwrap().push_back(event);
        }
    }

    impl Browser for Announcements {
        fn poll_event(&mut self) -> Option<BrowseEvent> {
            self.0.lock().unwrap().pop_front()
        }
    }

    /// The receiver events that come within `quiet`.
    fn more_within(handle: *mut AscAirPlay, quiet: Duration) -> Vec<Seen> {
        let until = Instant::now() + quiet;
        let mut seen = Vec::new();
        while Instant::now() < until {
            seen.extend(next_now(handle));
            std::thread::sleep(Duration::from_millis(10));
        }
        seen
    }

    // The weekend sheet's stale row on loopback: discovery withdraws one of
    // two announced receivers. Only its row goes (the one GONE the app logs
    // as "removed <name>"), and its next announcement lists it again and
    // it plays.
    #[test]
    fn a_withdrawn_receiver_loses_only_its_row_and_comes_back_when_announced() {
        let kitchen_tv = Loopback::start();
        let den_tv = Loopback::start();
        let (kitchen, den) = ("02005E005331", "02005E005332");
        let kitchen_record = loopback_record(kitchen, "Kitchen", kitchen_tv.port);
        let mut handle = asc_airplay_create();
        let browser = Announcements::default();
        browser.push(BrowseEvent::Resolved(kitchen_record.clone()));
        browser.push(BrowseEvent::Resolved(loopback_record(
            den,
            "Den",
            den_tv.port,
        )));
        // SAFETY: a live handle, used by this thread only.
        unsafe { &*handle }
            .sender
            .start_discovery_with(Box::new(browser.clone()));
        let listed = next(handle, 2);
        assert_eq!(listed.len(), 2, "{listed:?}");
        assert!(
            listed.iter().all(|seen| seen.event == AIRPLAY_APPEARED),
            "{listed:?}"
        );

        browser.push(BrowseEvent::Removed {
            kind: ServiceKind::Raop,
            instance: kitchen_record.instance.clone(),
        });
        let gone = next(handle, 1);
        assert_eq!(
            gone.len(),
            1,
            "the withdrawn receiver was never reported gone"
        );
        assert_eq!(
            (gone[0].event, gone[0].id.as_str()),
            (AIRPLAY_GONE, kitchen)
        );
        let after = more_within(handle, Duration::from_millis(500));
        assert!(after.is_empty(), "other rows changed: {after:?}");
        let rows: Vec<String> = inside(handle).listed.keys().cloned().collect();
        assert_eq!(rows, [den.to_owned()]);

        browser.push(BrowseEvent::Resolved(kitchen_record));
        let back = next(handle, 1);
        assert_eq!(back.len(), 1, "the announcement listed nothing");
        assert_eq!(
            (back[0].event, back[0].id.as_str(), back[0].name.as_str()),
            (AIRPLAY_APPEARED, kitchen, "Kitchen")
        );
        let c_id = c_string(kitchen);
        // SAFETY: a live handle, used by this thread only; a C string.
        assert!(unsafe { asc_airplay_add_speaker(handle, c_id.as_ptr(), 50.0) });
        let events = events_until(handle, |seen| {
            has_state(seen, kitchen, AIRPLAY_STATE_PLAYING)
        });
        assert!(
            has_state(&events, kitchen, AIRPLAY_STATE_PLAYING),
            "{events:?}"
        );
        assert!(den_tv.methods().is_empty(), "the Den row was never touched");
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
        cell(
            "Stale.row",
            "Kitchen withdrawn: 1 GONE (Kitchen), 0 events for Den in 500 ms, Den still listed; Kitchen announced again: listed and playing",
        );
    }

    // The Mac holds a receiver's close for evidence, as Windows and Linux
    // do, so a speaker another sender took is yielded, not retried.
    // covers: P249
    #[test]
    fn the_mac_sender_holds_a_close_for_evidence() {
        assert_eq!(
            sender_config(None, None).evidence_window,
            Some(audiosync_airplay::takeover::EVIDENCE_WINDOW)
        );
    }

    // A take-back the Mac never added for ends when its speaker goes off, so
    // the user's own switch on later is no take-back.
    // covers: P249
    #[test]
    fn a_switch_off_ends_a_take_back_that_never_joined() {
        let id = "02005E005341";
        let mut handle = listing(vec![loopback_record(id, "Den", closed_port())]);
        let c_id = c_string(id);
        inside(handle).demand_switched_on(id);
        inside(handle).let_go(id.to_owned(), false);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe { asc_airplay_switched_off(handle, c_id.as_ptr()) };
        assert!(inside(handle).taking_back.is_empty());
        assert_eq!(demand_events(handle), [], "no start for a speaker off");
        assert_eq!(inside(handle).on_demand.status(&id.to_owned()), None);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// The let-go or yielded (true) and take-back (false) events waiting now,
    /// after the receiver changes, which a host takes first and events wait
    /// behind.
    fn demand_events(handle: *mut AscAirPlay) -> Vec<(String, bool)> {
        while next_now(handle).is_some() {}
        std::iter::from_fn(|| take_event(handle))
            .filter(|e| {
                [
                    AIRPLAY_EVENT_LET_GO,
                    AIRPLAY_EVENT_YIELDED,
                    AIRPLAY_EVENT_TAKE_BACK,
                ]
                .contains(&e.kind)
            })
            .map(|e| (e.id, e.kind != AIRPLAY_EVENT_TAKE_BACK))
            .collect()
    }

    /// Feeds `seconds` of windows at `peak` from `*at`.
    fn feed_for(handle: *mut AscAirPlay, at: &mut Instant, seconds: f64, peak: f32) {
        for _ in 0..(seconds / on_demand::WINDOW).round() as u32 {
            *at += Duration::from_secs_f64(on_demand::WINDOW);
            inside(handle).feed_demand(peak, *at);
        }
    }

    // The Mac host runs the core's yield rule over its FFI: a taken speaker
    // is let go, its removal keeps it switched on, and fresh lasting sound
    // takes it back.
    // covers: S482
    #[test]
    fn a_taken_speaker_is_let_go_and_comes_back_on_fresh_lasting_sound() {
        let id = "02005E005341";
        let mut handle = listing(vec![loopback_record(id, "Den", closed_port())]);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        assert!(unsafe { asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0) });
        let key = inside(handle).listed[id].device.key.clone();
        let mut at = inside(handle).created_at;
        feed_for(handle, &mut at, 8.0, 0.1);
        inside(handle).take_in(SenderEvent::Speaker {
            key,
            event: SpeakerEvent::Takeover(TakeoverReport::Taken { group: None }),
        });
        assert_eq!(demand_events(handle), [(id.to_owned(), true)]);
        // SAFETY: as above.
        assert!(unsafe { asc_airplay_remove_speaker(handle, c_id.as_ptr()) });
        assert!(matches!(
            inside(handle).on_demand.status(&id.to_owned()),
            Some(on_demand::Status::Waiting { .. })
        ));
        // Sound running straight on never brings it back; a fresh start does.
        feed_for(handle, &mut at, 10.0, 0.1);
        assert_eq!(demand_events(handle), []);
        feed_for(handle, &mut at, 2.5, 0.0);
        feed_for(handle, &mut at, 5.0, 0.1);
        assert_eq!(demand_events(handle), [(id.to_owned(), false)]);
        // SAFETY: as above.
        assert!(unsafe { asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0) });
        assert_eq!(
            inside(handle).on_demand.status(&id.to_owned()),
            Some(on_demand::Status::Active)
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // A pair or group reports "no evidence" once per member: the first
    // starts the speaker again, and a later one must not let it go.
    // covers: S482
    #[test]
    fn a_second_no_evidence_report_leaves_a_restarted_speaker_playing() {
        let id = "02005E005344";
        let mut handle = listing(vec![loopback_record(id, "Den", closed_port())]);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        assert!(unsafe { asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0) });
        let key = inside(handle).listed[id].device.key.clone();
        let mut at = inside(handle).created_at;
        feed_for(handle, &mut at, 8.0, 0.1);
        for report in [
            TakeoverReport::ClosedByReceiver,
            TakeoverReport::NoEvidence,
            TakeoverReport::NoEvidence,
        ] {
            inside(handle).take_in(SenderEvent::Speaker {
                key: key.clone(),
                event: SpeakerEvent::Takeover(report),
            });
        }
        assert_eq!(demand_events(handle), [(id.to_owned(), false)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // A receiver that gave up on the sleeping Mac closes at the first packet
    // after the wake: with the music paused that is the sleep's loss and
    // retried, not a takeover.
    // covers: S482
    #[test]
    fn a_close_at_the_wake_is_retried_with_the_music_paused() {
        let id = "02005E005345";
        let mut handle = listing(vec![loopback_record(id, "Den", closed_port())]);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0));
            asc_airplay_set_asleep(handle, true);
            asc_airplay_set_asleep(handle, false);
        }
        let key = inside(handle).listed[id].device.key.clone();
        for report in [TakeoverReport::ClosedByReceiver, TakeoverReport::NoEvidence] {
            inside(handle).take_in(SenderEvent::Speaker {
                key: key.clone(),
                event: SpeakerEvent::Takeover(report),
            });
        }
        assert_eq!(demand_events(handle), [(id.to_owned(), false)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // Each member of a pair is its own receiver: one member answering after
    // the wake proves nothing about the other, whose close is still the
    // sleep's loss and retried, not a takeover of the whole pair.
    // covers: S482
    #[test]
    fn a_pair_members_close_at_the_wake_is_retried_after_the_other_member_answered() {
        let mut handle = create_with(quiet);
        let (left, right) = (pair_member(0x1A, "0x2004"), pair_member(0x1B, "0x4"));
        let found = audiosync_airplay::targets::find_targets([&left, &right]);
        let pair = found.first().cloned().expect("a pair");
        let pair_id = pair.id.to_string();
        inside(handle).airplay2 = true;
        inside(handle).take_in(SenderEvent::Receiver(ReceiverEvent::Target(
            TargetChange::Updated(Box::new(pair)),
        )));
        let c_id = c_string(&pair_id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0));
            asc_airplay_set_asleep(handle, true);
            asc_airplay_set_asleep(handle, false);
        }
        inside(handle).take_in(SenderEvent::Speaker {
            key: left.key.clone(),
            event: SpeakerEvent::State(SpeakerState::Playing),
        });
        for report in [TakeoverReport::ClosedByReceiver, TakeoverReport::NoEvidence] {
            inside(handle).take_in(SenderEvent::Speaker {
                key: right.key.clone(),
                event: SpeakerEvent::Takeover(report),
            });
        }
        assert_eq!(
            inside(handle).on_demand.status(&pair_id),
            Some(on_demand::Status::Active)
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// A handle with a stereo pair added and playing music, its ID and the
    /// keys of its members.
    fn pair_playing_music() -> (*mut AscAirPlay, String, [DeviceKey; 2]) {
        let handle = create_with(quiet);
        let (left, right) = (pair_member(0x1C, "0x2004"), pair_member(0x1D, "0x4"));
        let found = audiosync_airplay::targets::find_targets([&left, &right]);
        let pair = found.first().cloned().expect("a pair");
        let pair_id = pair.id.to_string();
        inside(handle).airplay2 = true;
        inside(handle).take_in(SenderEvent::Receiver(ReceiverEvent::Target(
            TargetChange::Updated(Box::new(pair)),
        )));
        let c_id = c_string(&pair_id);
        // SAFETY: a live handle, used by this thread only; a C string.
        assert!(unsafe { asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0) });
        let mut at = inside(handle).created_at;
        feed_for(handle, &mut at, 8.0, 0.1);
        let members = [left.key, right.key];
        for key in &members {
            inside(handle).take_in(SenderEvent::Speaker {
                key: key.clone(),
                event: SpeakerEvent::State(SpeakerState::Playing),
            });
        }
        (handle, pair_id, members)
    }

    fn take_over(handle: *mut AscAirPlay, key: &DeviceKey, report: TakeoverReport) {
        inside(handle).take_in(SenderEvent::Speaker {
            key: key.clone(),
            event: SpeakerEvent::Takeover(report),
        });
    }

    // A take-back makes the Mac app end every session of the pair and start
    // it again, so one member's close must never lead to one: its partner
    // plays on, or waits out a window of its own.
    // covers: P181, P249, S482
    #[test]
    fn a_pair_member_retried_after_its_close_never_restarts_the_pair() {
        for partner_closes in [false, true] {
            let (mut handle, pair_id, [left, right]) = pair_playing_music();
            take_over(handle, &left, TakeoverReport::ClosedByReceiver);
            if partner_closes {
                take_over(handle, &right, TakeoverReport::ClosedByReceiver);
            }
            take_over(handle, &left, TakeoverReport::NoEvidence);
            assert_eq!(demand_events(handle), [], "partner {partner_closes}");
            assert_eq!(
                inside(handle).on_demand.status(&pair_id),
                Some(on_demand::Status::Active)
            );
            // SAFETY: destroyed once, by this thread.
            unsafe { asc_airplay_destroy(&mut handle) };
        }
    }

    // Left closes with no evidence while nothing plays, and one short sound
    // follows inside its window: Left is started again only while Right plays
    // that sound. With Right closed too, or dropped, the pair is let go.
    // covers: P181, S482
    #[test]
    fn a_short_sound_starts_a_closed_member_again_only_while_its_partner_plays() {
        let closed = SpeakerEvent::Takeover(TakeoverReport::ClosedByReceiver);
        let dropped = SpeakerEvent::State(SpeakerState::Retrying { at: Instant::now() });
        for right_event in [None, Some(closed), Some(dropped)] {
            let (mut handle, pair_id, [left, right]) = pair_playing_music();
            let mut at = inside(handle).created_at + Duration::from_secs(8);
            feed_for(handle, &mut at, 10.0, 0.0);
            take_over(handle, &left, TakeoverReport::ClosedByReceiver);
            if let Some(event) = right_event.clone() {
                inside(handle).take_in(SenderEvent::Speaker { key: right, event });
            }
            feed_for(handle, &mut at, 0.3, 0.1);
            take_over(handle, &left, TakeoverReport::NoEvidence);
            let let_go = right_event.as_ref().map(|_| (pair_id, true));
            assert_eq!(
                demand_events(handle),
                let_go.into_iter().collect::<Vec<_>>(),
                "Right: {right_event:?}"
            );
            // SAFETY: destroyed once, by this thread.
            unsafe { asc_airplay_destroy(&mut handle) };
        }
    }

    // A pair taken back for fresh sound keeps its members' closes in memory,
    // as a single speaker's take-back does, so a Busy member is Taken; the
    // user's own switch on later is no take-back.
    // covers: P249
    #[test]
    fn a_pairs_take_back_is_told_to_the_sender_once() {
        let (mut handle, pair_id, _) = pair_playing_music();
        let take_back = |handle: *mut AscAirPlay| {
            let airplay = inside(handle);
            target_options(airplay, &pair_id, 40.0, Duration::ZERO, None).take_back
        };
        assert!(!take_back(handle));
        inside(handle).let_go(pair_id.clone(), false);
        assert!(take_back(handle));
        let c_id = c_string(&pair_id);
        // SAFETY: a live handle, used by this thread only; a C string.
        assert!(unsafe { asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0) });
        assert!(!take_back(handle));
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // Another sender took one member: to the user the pair is one speaker,
    // so the app is asked to let all of it go.
    // covers: P181, S482
    #[test]
    fn a_pair_with_one_member_taken_yields_as_a_whole() {
        let (mut handle, pair_id, [left, _]) = pair_playing_music();
        take_over(handle, &left, TakeoverReport::Taken { group: None });
        assert_eq!(demand_events(handle), [(pair_id, true)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    /// Adds the home theater group of the members of the pair `pair_id`, as
    /// the user does before switching the old pair off, and returns its ID.
    fn add_group_of(handle: *mut AscAirPlay, pair_id: &str) -> String {
        let mut group = inside(handle).targets[pair_id].clone();
        group.id.kind = audiosync_airplay::targets::TargetKind::HomeTheater;
        let group_id = group.id.to_string();
        inside(handle).take_in(SenderEvent::Receiver(ReceiverEvent::Target(
            TargetChange::Updated(Box::new(group)),
        )));
        let c_id = c_string(&group_id);
        // SAFETY: a live handle, used by this thread only; a C string.
        assert!(unsafe { asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0) });
        group_id
    }

    // A pair and the home theater group of the same speakers are both on:
    // when one member is lost to another sender both yield, the pair first,
    // or the one left on would play on one side.
    // covers: P181, S482
    #[test]
    fn every_added_target_that_holds_a_taken_speaker_yields_in_id_order() {
        for quiet_close in [false, true] {
            let (mut handle, pair_id, [left, _]) = pair_playing_music();
            let group_id = add_group_of(handle, &pair_id);
            if quiet_close {
                let mut at = inside(handle).created_at + Duration::from_secs(8);
                feed_for(handle, &mut at, 10.0, 0.0);
                take_over(handle, &left, TakeoverReport::ClosedByReceiver);
                take_over(handle, &left, TakeoverReport::NoEvidence);
            } else {
                take_over(handle, &left, TakeoverReport::Taken { group: None });
            }
            assert_eq!(
                demand_events(handle),
                [(pair_id, true), (group_id, true)],
                "closed while quiet: {quiet_close}"
            );
            // SAFETY: destroyed once, by this thread.
            unsafe { asc_airplay_destroy(&mut handle) };
        }
    }

    // The Mac row says "In use by another device" from the kind of the
    // let-go event: yielded for a takeover, a plain let-go for a release.
    // covers: S482
    #[test]
    fn a_speaker_let_go_for_a_takeover_is_told_yielded_and_a_released_one_is_not() {
        let id = "02005E005343";
        let mut handle = listing(vec![loopback_record(id, "Den", closed_port())]);
        let c_id = c_string(id);
        let kinds = |handle: *mut AscAirPlay| -> Vec<i32> {
            std::iter::from_fn(|| take_event(handle))
                .map(|e| e.kind)
                .filter(|kind| *kind >= AIRPLAY_EVENT_LET_GO)
                .collect()
        };
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0));
            asc_airplay_set_release_minutes(handle, 1);
        }
        let mut at = inside(handle).created_at;
        feed_for(handle, &mut at, 61.0, 0.0);
        assert_eq!(kinds(handle), [AIRPLAY_EVENT_LET_GO]);
        // SAFETY: as above.
        unsafe { asc_airplay_set_release_minutes(handle, 0) };
        assert_eq!(kinds(handle), [AIRPLAY_EVENT_TAKE_BACK]);
        let key = inside(handle).listed[id].device.key.clone();
        inside(handle).take_in(SenderEvent::Speaker {
            key,
            event: SpeakerEvent::Takeover(TakeoverReport::Taken { group: None }),
        });
        assert_eq!(kinds(handle), [AIRPLAY_EVENT_YIELDED]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // covers: S483
    #[test]
    fn speakers_are_released_after_the_idle_time_and_a_stream_stop_keeps_them() {
        let id = "02005E005342";
        let mut handle = listing(vec![loopback_record(id, "Den", closed_port())]);
        let c_id = c_string(id);
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0));
            asc_airplay_set_release_minutes(handle, 1);
        }
        let mut at = inside(handle).created_at;
        feed_for(handle, &mut at, 59.0, 0.0);
        assert_eq!(demand_events(handle), []);
        feed_for(handle, &mut at, 1.5, 0.0);
        assert_eq!(demand_events(handle), [(id.to_owned(), true)]);
        // Turned off, the release ends at once.
        // SAFETY: as above.
        unsafe { asc_airplay_set_release_minutes(handle, 0) };
        assert_eq!(demand_events(handle), [(id.to_owned(), false)]);
        // A stream stop removes it, and the policy keeps it as the desktop
        // does; the host passes over events for a speaker switched off.
        // SAFETY: as above.
        unsafe {
            assert!(asc_airplay_add_speaker(handle, c_id.as_ptr(), 40.0));
            assert!(asc_airplay_remove_speaker(handle, c_id.as_ptr()));
        }
        assert_eq!(
            inside(handle).on_demand.status(&id.to_owned()),
            Some(on_demand::Status::Active)
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // The Mac's Cast speaker runs under the same policy as its AirPlay
    // speakers, as one policy holds both on Windows and Linux.
    // covers: S483
    #[test]
    fn a_host_run_speaker_is_released_and_waits_after_a_quiet_outage() {
        let id = "cast:0123456789abcdef0123456789abcdef";
        let mut handle = create_with(quiet);
        let c_id = c_string(id);
        let mut at = inside(handle).created_at;
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            asc_airplay_demand_switched_on(handle, c_id.as_ptr());
            asc_airplay_set_release_minutes(handle, 1);
        }
        feed_for(handle, &mut at, 61.0, 0.0);
        assert_eq!(demand_events(handle), [(id.to_owned(), true)]);
        // SAFETY: as above.
        unsafe {
            asc_airplay_demand_switched_on(handle, c_id.as_ptr());
            asc_airplay_demand_quiet_end(handle, c_id.as_ptr());
        }
        assert!(matches!(
            inside(handle).on_demand.status(&id.to_owned()),
            Some(on_demand::Status::Waiting { .. })
        ));
        // SAFETY: as above.
        assert!(!unsafe { asc_airplay_demand_playing(handle) });
        feed_for(handle, &mut at, 6.0, 0.1);
        // SAFETY: as above.
        assert!(unsafe { asc_airplay_demand_playing(handle) });
        assert_eq!(demand_events(handle), [(id.to_owned(), false)]);
        // SAFETY: as above.
        unsafe {
            asc_airplay_demand_switched_on(ptr::null_mut(), c_id.as_ptr());
            asc_airplay_demand_taken(handle, ptr::null());
            asc_airplay_demand_quiet_end(handle, ptr::null());
            assert!(!asc_airplay_demand_playing(ptr::null()));
            asc_airplay_destroy(&mut handle);
        }
    }

    // A browse finds the Mac's Cast speaker while it waits for sound: the
    // sound takes it back under its own ID, one already due included.
    // covers: S482
    #[test]
    fn a_host_run_speaker_a_browse_finds_is_taken_back_under_its_id() {
        let (typed, id) = (
            "cast:manual:192.0.2.9:8009",
            "cast:0123456789abcdef0123456789abcdef",
        );
        for found_first in [true, false] {
            let mut handle = create_with(quiet);
            let (c_typed, c_id) = (c_string(typed), c_string(id));
            let mut at = inside(handle).created_at;
            let found = || {
                // SAFETY: a live handle, used by this thread only; C strings.
                unsafe {
                    asc_airplay_demand_identified(handle, c_typed.as_ptr(), c_id.as_ptr());
                }
            };
            // SAFETY: as above.
            unsafe {
                asc_airplay_demand_switched_on(handle, c_typed.as_ptr());
                asc_airplay_demand_taken(handle, c_typed.as_ptr());
            }
            if found_first {
                found();
            }
            feed_for(handle, &mut at, 3.0, 0.0);
            feed_for(handle, &mut at, 6.0, 0.1);
            if !found_first {
                found();
            }
            assert_eq!(demand_events(handle), [(id.to_owned(), false)]);
            // SAFETY: as above, and destroyed once.
            unsafe {
                asc_airplay_demand_identified(ptr::null_mut(), c_typed.as_ptr(), c_id.as_ptr());
                asc_airplay_demand_identified(handle, ptr::null(), c_id.as_ptr());
                asc_airplay_destroy(&mut handle);
            }
        }
    }

    // The Mac's Cast speaker whose device went idle over a sleep with the
    // music paused ends Quiet at the wake: it waits, and lasting sound
    // starts it (S482, C141).
    // covers: S482
    #[test]
    fn a_host_run_speaker_that_ends_quiet_after_a_noticed_wake_waits_for_sound() {
        let id = "cast:0123456789abcdef0123456789abcdef";
        let mut handle = create_with(quiet);
        let c_id = c_string(id);
        let mut at = inside(handle).created_at;
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            asc_airplay_demand_switched_on(handle, c_id.as_ptr());
            asc_airplay_set_asleep(handle, true);
            asc_airplay_set_asleep(handle, false);
            asc_airplay_demand_quiet_end(handle, c_id.as_ptr());
        }
        assert_eq!(demand_events(handle), []);
        assert!(matches!(
            inside(handle).on_demand.status(&id.to_owned()),
            Some(on_demand::Status::Waiting { .. })
        ));
        feed_for(handle, &mut at, 60.0, 0.0);
        assert_eq!(demand_events(handle), []);
        feed_for(handle, &mut at, 6.0, 0.1);
        assert_eq!(demand_events(handle), [(id.to_owned(), false)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // The music of before a sleep tells the Mac's Cast sender nothing: from
    // the sleep notice until sound has lasted after the wake an outage ends
    // its session, and that sound starts it again. AirPlay stays Playing.
    // covers: S481, S482
    #[test]
    fn a_host_run_speaker_is_quiet_from_the_sleep_until_sound_lasts_after_the_wake() {
        let id = "cast:0123456789abcdef0123456789abcdef";
        for music_goes_on in [false, true] {
            let peak = if music_goes_on { 0.1 } else { 0.0 };
            let mut handle = create_with(quiet);
            let c_id = c_string(id);
            let mut at = inside(handle).created_at;
            // SAFETY: a live handle, used by this thread only; a C string.
            unsafe { asc_airplay_demand_switched_on(handle, c_id.as_ptr()) };
            feed_for(handle, &mut at, 8.0, 0.1);
            // SAFETY: as above.
            unsafe {
                assert!(asc_airplay_demand_playing(handle));
                asc_airplay_set_asleep(handle, true);
                assert!(!asc_airplay_demand_playing(handle), "asleep");
                asc_airplay_set_asleep(handle, false);
                assert!(!asc_airplay_demand_playing(handle), "just woken");
            }
            at += Duration::from_millis(250);
            inside(handle).feed_demand(0.1, at);
            assert!(inside(handle).on_demand.playing(), "AirPlay's Playing");
            // SAFETY: as above.
            unsafe {
                assert!(!asc_airplay_demand_playing(handle), "the old peak");
                asc_airplay_demand_quiet_end(handle, c_id.as_ptr());
            }
            feed_for(handle, &mut at, 4.0, peak);
            assert_eq!(demand_events(handle), []);
            feed_for(handle, &mut at, 2.0, peak);
            // SAFETY: as above.
            let playing = unsafe { asc_airplay_demand_playing(handle) };
            assert_eq!(playing, music_goes_on);
            let back = [(id.to_owned(), false)];
            assert_eq!(demand_events(handle), back[..usize::from(music_goes_on)]);
            // SAFETY: destroyed once, by this thread.
            unsafe { asc_airplay_destroy(&mut handle) };
        }
    }

    // Sound starts after a wake and the Cast sender finds the device in use
    // before the sound has lasted: only fresh sound asks it again.
    // covers: S482
    #[test]
    fn a_host_run_speaker_taken_after_a_noticed_wake_waits_for_fresh_sound() {
        let id = "cast:0123456789abcdef0123456789abcdef";
        let mut handle = create_with(quiet);
        let c_id = c_string(id);
        let mut at = inside(handle).created_at;
        // SAFETY: a live handle, used by this thread only; a C string.
        unsafe {
            asc_airplay_demand_switched_on(handle, c_id.as_ptr());
            asc_airplay_set_asleep(handle, true);
            asc_airplay_set_asleep(handle, false);
        }
        // The take is timed by the clock, which these feeds run behind.
        inside(handle).created_at -= Duration::from_secs(6);
        at -= Duration::from_secs(6);
        feed_for(handle, &mut at, 3.0, 0.0);
        feed_for(handle, &mut at, 2.9, 0.1);
        // SAFETY: as above.
        unsafe { asc_airplay_demand_taken(handle, c_id.as_ptr()) };
        feed_for(handle, &mut at, 30.0, 0.1);
        assert_eq!(demand_events(handle), [], "the sound it was asked with");
        feed_for(handle, &mut at, 2.5, 0.0);
        feed_for(handle, &mut at, 5.0, 0.1);
        assert_eq!(demand_events(handle), [(id.to_owned(), false)]);
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // A poll shorter than a window keeps its peak for the window it ends in.
    // covers: S481
    #[test]
    fn the_demand_feed_takes_whole_windows_only() {
        let mut handle = create_with(quiet);
        let start = inside(handle).created_at;
        inside(handle).feed_demand(0.0, start);
        inside(handle).feed_demand(0.5, start + Duration::from_millis(40));
        assert_eq!(inside(handle).demand_peak, 0.5);
        inside(handle).feed_demand(0.0, start + Duration::from_millis(250));
        assert_eq!(inside(handle).demand_peak, 0.0);
        assert_eq!(
            inside(handle).demand_fed,
            Some(start + Duration::from_millis(200))
        );
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }

    // A feed 6 s late after silence, the main queue busy, whose peak is one
    // short blip is not lasting sound.
    // covers: S481
    #[test]
    fn one_blip_after_a_late_demand_feed_is_not_lasting_sound() {
        let mut handle = create_with(quiet);
        let start = inside(handle).created_at;
        inside(handle).feed_demand(0.0, start);
        inside(handle).feed_demand(0.0, start + Duration::from_millis(100));
        inside(handle).feed_demand(0.5, start + Duration::from_millis(6_100));
        assert!(!inside(handle).on_demand.playing());
        // SAFETY: destroyed once, by this thread.
        unsafe { asc_airplay_destroy(&mut handle) };
    }
}
