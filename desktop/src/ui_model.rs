//! What the interface shows and what it can ask for, independent of how the
//! audio work is done.
//!
//! The UI reads an [`AppState`] snapshot from a [`Backend`] and calls the
//! backend's methods for every user action, then reads a new snapshot. On
//! Windows the backend is `crate::adapter::AudioAdapter` over the WASAPI audio
//! backend. [`MockBackend`], built only with the `mock-backend` feature, stands
//! in with example data for UI work: off Windows always, on Windows for
//! `AUDIOSYNC_PREVIEW_ZONES` and `AUDIOSYNC_PREVIEW_PRESETS`. Nothing here
//! makes a sound or opens an audio
//! device.

use audiosync_core::eq::{self, CurveMatch, EqSettings, UserCurve};
use audiosync_core::policy::device_volume::{DeviceVolume, Hint};
#[cfg(any(test, feature = "mock-backend"))]
use audiosync_core::policy::presets as policy_presets;
use audiosync_core::policy::presets::{Preset, Scene, SpeakerNow};
use audiosync_core::policy::source_quit::WhenSourceQuits;
use audiosync_core::policy::speakers::compare_names;
use audiosync_core::policy::zones::{self, ClickAction, MemberKind, Situation, Zone, Zones};
#[cfg(any(test, feature = "mock-backend"))]
use audiosync_core::volume;

#[cfg(any(test, feature = "mock-backend"))]
use crate::speaker_names;
use audiosync_core::calibrate_all::{AirPlayMoves, AirPlayShared, Class, EndReason, RowState};

pub use crate::audio::backend::{CastMembers, InTarget, ProductKind};
use crate::audio::calibration::{Failure, Missing, Phase};
pub use crate::audio::outputs::MicKind;
#[cfg(any(test, feature = "mock-backend"))]
use crate::audio::system_master::MasterSilence;
use crate::audio::system_master::MasterView;

pub use crate::settings::Appearance;

/// The largest offset the sync controls accept, in milliseconds (the macOS
/// app's limit too).
pub const MAX_DELAY_MS: f64 = 20_000.0;

/// The smallest offset the sync controls accept, in milliseconds: a speaker
/// that sounds up to two seconds late.
pub const MIN_DELAY_MS: f64 = -2000.0;

/// The most notices kept at once; the oldest drops off past it.
#[cfg(any(test, feature = "mock-backend"))]
pub const NOTICE_CAPACITY: usize = 4;

/// Where a source's audio comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// Everything the PC plays.
    System,
    /// One app's audio.
    App,
    /// An input device (line in, microphone).
    Input,
    /// Every app except those named; the UI words it around the names.
    AppsExcept,
}

/// How long the AirPlay speakers make every speaker wait, as the live input
/// note names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AirPlayWait {
    /// In tenths of a second.
    Tenths(u32),
    /// No AirPlay sender reports its delay yet.
    Unknown,
}

/// An app the several-apps list offers, by executable file name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MixApp {
    pub id: String,
    pub name: String,
    /// Checked in the mode the list shows.
    pub checked: bool,
    /// False for an app the list keeps only because a chosen source holds it.
    pub running: bool,
}

/// Something AudioSync can capture.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub kind: SourceKind,
    /// An input device's channels, which offer pairs above two; 0 for
    /// anything else and for a device that doesn't say.
    pub channels: u16,
    /// The apps a chosen mix plays or leaves out, for the UI to list in its
    /// own words; empty for anything else.
    pub apps: Vec<String>,
    /// The chosen input device, listed under its saved name while unplugged.
    pub unplugged: bool,
}

impl Source {
    /// The row's name: a mix's apps joined with `separator`, else `name`.
    pub fn shown(&self, separator: &str) -> String {
        if self.apps.is_empty() {
            self.name.clone()
        } else {
            self.apps.join(separator)
        }
    }
}

/// The kind of output a speaker is, shown as a small icon and read by Narrator.
// The mock lists only a few kinds.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeakerKind {
    AirPlay,
    /// An AirPlay speaker AudioSync reaches over AirPlay 2.
    AirPlay2,
    /// A Google Cast speaker.
    Cast,
    BuiltIn,
    Headphones,
    Bluetooth,
    Usb,
    /// Shown with the headphones glyph and "USB" as its kind.
    UsbHeadphones,
    /// Shown with the speakers glyph and "USB" as its kind.
    UsbSpeakers,
    Hdmi,
    DisplayPort,
    Virtual,
    Other,
}

impl SpeakerKind {
    /// The PC's own outputs, listed under "This PC" (like "This Mac").
    pub fn is_this_pc(self) -> bool {
        matches!(self, SpeakerKind::BuiltIn | SpeakerKind::Headphones)
    }
}

/// Whether an AirPlay speaker can simply play.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Open,
    /// It asks for a PIN or a password, which the user types when switching
    /// it on.
    NeedsCode,
    /// A pairing with it runs: the PIN prompt is open or about to open.
    #[cfg_attr(
        all(not(os_backend), not(test)),
        expect(dead_code, reason = "only the Windows backend pairs")
    )]
    Pairing,
    /// It was switched on while another Apple TV has the PIN prompt; its
    /// pairing gets the prompt once that one ends.
    #[cfg_attr(
        all(not(os_backend), not(test)),
        expect(dead_code, reason = "only the Windows backend pairs")
    )]
    WaitingToPair,
    /// It needs a kind of pairing AudioSync for Windows can't do yet.
    #[cfg_attr(
        all(not(os_backend), not(test)),
        expect(dead_code, reason = "only the Windows backend lists real receivers")
    )]
    PairingNotYet,
    /// Only AirPlay 2 can play it, which AudioSync for Windows doesn't speak
    /// yet.
    AirPlay2NotYet,
    /// It wants an encryption, codec or format AudioSync can't send.
    #[cfg_attr(
        all(not(os_backend), not(test)),
        expect(dead_code, reason = "only the Windows backend lists real receivers")
    )]
    Unsupported,
}

impl Availability {
    /// Whether a switch-on may start it, at once or after its PIN or
    /// password (S257).
    pub fn can_switch_on(self) -> bool {
        matches!(self, Availability::Open | Availability::NeedsCode)
    }
}

/// What went wrong with an AirPlay speaker, as a notice words it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    all(not(os_backend), not(test)),
    expect(dead_code, reason = "only the Windows backend posts notices")
)]
pub enum AirPlayProblem {
    /// It doesn't answer; AudioSync keeps trying.
    NotResponding,
    /// The connection was lost while it played; AudioSync keeps trying.
    ConnectionLost,
    /// Another device seems to play to it; AudioSync keeps trying.
    Busy,
    /// It turned the stream down; AudioSync tries again.
    Refused,
    /// It asks for a password AudioSync doesn't have, or turned the one it
    /// had down; switching it on asks for it.
    NeedsPassword,
    /// An Apple TV that needs pairing with a PIN first; switching it on
    /// pairs it.
    NeedsPin,
    /// It still asks for a code right after pairing, so it is off.
    StillNeedsCode,
    /// It turned the session down without asking for a PIN or password, so
    /// it is off; the notice names no code.
    NotAccepted,
    /// Pairing with an Apple TV failed, so it is off.
    PairingFailed,
    /// It turned down the request to show a pairing code, so it is off.
    CodeRefused,
    /// It needs pairing, which AudioSync for Windows can't do yet.
    PairingNotYet,
    /// Only AirPlay 2 can play it.
    AirPlay2NotYet,
    /// It turned NTP timing down, and PTP timing isn't available.
    TimingUnavailable,
    /// Sixteen AirPlay 2 speakers play; it starts once one of them stops.
    TooManyAirPlay2Speakers,
    /// It takes only PTP, which runs for speakers on another network; it
    /// starts once those stop.
    PtpOtherNetwork,
    /// An Apple TV whose home theater group plays, so it is off.
    PlaysThroughSpeakers,
    /// It didn't prove it is the speaker that was paired, so it is off.
    ReceiverUnverified,
    /// A home theater group whose Apple TV plays by itself, so it is off.
    AppleTvPlays,
    /// A member of a pair or group that plays as part of it, so it is off.
    PlaysInGroup,
    /// AudioSync can't play to it.
    Unsupported,
}

/// One output: a local device or an AirPlay speaker.
#[derive(Clone, Debug, PartialEq)]
pub struct Speaker {
    pub id: String,
    /// The name the user gave it, else its system name.
    pub name: String,
    /// The name Windows or AirPlay discovery reports.
    pub system_name: String,
    pub kind: SpeakerKind,
    /// A network speaker's kind from its records; unknown for the rest.
    pub product: ProductKind,
    /// Chosen by the user; it plays while streaming is on.
    pub enabled: bool,
    /// 0 to 100: an AirPlay row's device level rounded down (spec S290),
    /// any other row's own volume.
    pub volume: f64,
    /// An AirPlay row's own volume sits behind `volume`, which a preset keeps
    /// (spec S290); a Cast row's `volume` once it is known (spec S251).
    pub own_volume: Option<f64>,
    /// The offset of a local output relative to the reference; the
    /// reference has none, and neither do AirPlay speakers (the AirPlay
    /// sender keeps them in sync, and local outputs follow it).
    pub delay_ms: Option<f64>,
    pub auto_connect: bool,
    pub availability: Availability,
    /// An Apple TV AudioSync keeps pairing credentials for, which the user
    /// can forget.
    pub paired: bool,
    /// An AirPlay speaker whose password AudioSync holds until it quits,
    /// which the user can forget.
    pub holds_password: bool,
    /// An AirPlay speaker AudioSync stores pairing credentials for, also
    /// ones it turned down, which the user can forget.
    pub holds_credentials: bool,
    /// An AirPlay speaker that asks for a code every time it connects:
    /// auto-connect leaves it off, and its row says why.
    pub code_every_time: bool,
    /// A Denon or Marantz receiver asleep off the network (P262): its row
    /// says Standby and names the receiver's network standby setting.
    pub standby: bool,
    /// An AirPlay speaker turned off because it refused a session for want
    /// of a pairing (S223): the web remote can't turn it on.
    pub refused_for_code: bool,
    /// A local output that is on, whose own volume in Windows is low or
    /// muted (spec S196): the hint under its volume slider, with the fix.
    pub device_volume: Option<Hint>,
    /// A local output's own volume and mute in Windows as last read, while
    /// it is on: the reference row's System value and slider (spec S197).
    pub system_volume: Option<DeviceVolume>,
    /// Why a speaker that is on can't play right now, while streaming is
    /// on; it plays again by itself. `None` while it plays or is off.
    pub waiting: Option<Waiting>,
    /// What only a Google Cast speaker's row shows.
    pub cast: Option<CastRow>,
    /// A stereo pair or home theater group: what kind, and its members.
    pub group: Option<crate::audio::backend::AirPlayGroup>,
    /// A local output microphone calibration leaves out by its kind.
    pub mic_left_out: Option<MicKind>,
    /// The stereo pair or home theater this AirPlay speaker plays only as
    /// part of, which keeps it off by itself; by the target's speaker ID.
    pub in_target: Option<InTarget>,
}

/// A speaker hidden with Hide Speaker, as Settings > Hidden Speakers lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct HiddenSpeaker {
    /// The ID its row had, its speaker key.
    pub id: String,
    /// Its name now while it is listed, else the name it had when hidden.
    pub name: String,
    /// The kind its row showed when it was hidden, for while it isn't listed.
    pub kind_text: String,
    /// Its kind while it is listed; `None` while it isn't.
    pub present: Option<SpeakerKind>,
}

/// A zone member that isn't listed and isn't hidden: its row says it isn't
/// found and offers only Move to Zone and Remove from Zone.
#[derive(Clone, Debug, PartialEq)]
pub struct AbsentMember {
    /// Its speaker key.
    pub id: String,
    /// The name the user gave it, else the one it had when last listed in
    /// this run; empty when neither is known.
    pub name: String,
    pub kind: SpeakerKind,
    /// The kind it showed when last listed, kept with its zone (P244).
    pub product: ProductKind,
    /// A stereo pair or home theater this launch can't play, since AirPlay 2
    /// is off.
    pub needs_airplay2: bool,
    /// The stereo pair or home theater it plays as part of (spec S247).
    pub in_target: Option<InTarget>,
}

/// A row under a zone's header (spec S245): every member but the hidden ones,
/// so the rows and the header's count agree.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ZoneRow<'a> {
    Listed(&'a Speaker),
    /// Not listed right now, by speaker key.
    NotFound(&'a str),
}

/// What a zone member's row says in place of its own note (spec S246, S247).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoneNote<'a> {
    /// A stereo pair or home theater while AirPlay 2 is off.
    NeedsAirPlay2,
    /// It plays only as part of this stereo pair or home theater, by name.
    InTarget(&'a str),
    NotFound,
    /// A Cast speaker the zone's click left off: one Cast speaker plays at a
    /// time.
    CastStayedOff,
}

/// A Google Cast speaker's own state. Its delay is the measured offset the
/// user sets, since Cast can't be kept in sync automatically.
#[derive(Clone, Debug, PartialEq)]
pub struct CastRow {
    pub state: CastState,
    /// The speaker reports itself muted.
    pub muted: bool,
    /// The speaker's volume can't be changed from here.
    pub volume_fixed: bool,
    /// How far the volume keys move it, 0 to 100 (the device's own step).
    pub volume_step: f64,
    /// Set for a Cast group, which plays as one speaker.
    pub group: Option<CastGroup>,
    /// The user added it by address (spec C18): its row says so, and its
    /// menu removes it.
    pub added_by_address: bool,
    /// Nothing vouches for it now, so it can't start (spec C17, C18).
    pub offline: bool,
    /// Another app took it over: it stays off until the user switches it on
    /// (spec S246).
    pub taken_over: bool,
}

/// A Google Cast group and what its row knows of its members.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CastGroup {
    pub members: CastMembers,
}

/// Where a Google Cast speaker that is on is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    all(not(os_backend), not(test)),
    expect(dead_code, reason = "only the Windows backend plays to Cast")
)]
pub enum CastState {
    /// Off, or on while streaming is off.
    Idle,
    Connecting,
    Playing,
    /// Someone paused the device itself.
    Paused,
    /// It played, and AudioSync is reaching it again.
    Reconnecting,
}

/// What the speaker list says about Google Cast while no Cast speaker is
/// listed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    all(not(os_backend), not(test)),
    expect(dead_code, reason = "only the Windows backend looks for Cast")
)]
pub enum CastList {
    /// Nothing: a Cast speaker is listed, or Cast isn't running.
    #[default]
    Quiet,
    /// Discovery runs and has found nothing yet.
    Searching,
    /// Discovery has found nothing for a while.
    NoneFound,
    /// Discovery couldn't start or stopped.
    Failed,
}

/// Why a Google Cast speaker can't play, as a notice words it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    all(not(os_backend), not(test)),
    expect(dead_code, reason = "only the Windows backend posts notices")
)]
pub enum CastProblem {
    /// Another Cast speaker is on; one plays at a time.
    Busy,
    NotResponding,
    /// It turned the stream down.
    Refused,
    /// It couldn't fetch the stream from this PC.
    Blocked,
    /// The speaker ended the stream: another app cast to it, or its own controls stopped it.
    TakenOver,
    ConnectionLost,
    SearchStopped,
    /// Its answer to device authentication failed the checks.
    NotGenuine,
    /// It didn't prove it's genuine and plays anyway; it stays on.
    Unauthenticated,
}

/// Why a speaker that is on can't play right now. Its row says so instead
/// of showing it as playing; it stays on and plays again by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    all(not(os_backend), not(test)),
    expect(
        dead_code,
        reason = "only the Windows backend reports a waiting speaker"
    )
)]
pub enum Waiting {
    /// Another app holds its device for itself (exclusive mode); it plays
    /// once that app lets go.
    ForDevice,
    /// An AirPlay speaker that stopped playing, which AudioSync keeps trying
    /// to reach.
    Reconnecting,
    /// An AirPlay speaker that waits for an AirPlay 2 place, 16 being in
    /// use; it starts once one of them stops.
    ForAirPlay2Slot,
    /// An AirPlay 2 speaker that takes only PTP while PTP runs for speakers
    /// on another network; it starts once those stop.
    ForPtp,
    /// An AirPlay speaker that stopped announcing itself on the network; it
    /// plays once it is announced again (P215). Or a let-go Cast speaker off
    /// the network, which waits for sound once it is back (S339).
    NotOnNetwork,
    /// Its password prompt is open or queued (S223).
    ForPassword,
    /// Its PIN pairing runs (S223).
    ForPin,
    /// An AirPlay or Cast speaker another sender took: it stays on and
    /// comes back on fresh lasting sound or the user's switch (S482).
    Taken,
    /// A Cast device its last start found in standby; it waits as a taken
    /// one does (CAST_SPEC C152).
    Standby,
}

/// Where a pairing's PIN prompt is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    all(not(os_backend), not(test)),
    expect(dead_code, reason = "only the Windows backend pairs")
)]
pub enum PinPhase {
    /// The Apple TV is asked to show a PIN.
    Starting,
    /// The Apple TV shows a PIN for the user to type.
    Ready,
    /// The PIN went to the Apple TV, which checks it.
    Checking,
}

/// The PIN prompt of a running pairing: a dialog asks for the PIN an Apple
/// TV shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinPrompt {
    /// The speaker's ID.
    pub speaker_id: String,
    /// The speaker's name.
    pub name: String,
    pub phase: PinPhase,
    /// The Apple TV turned the last PIN down and shows a PIN again.
    pub wrong_pin: bool,
}

/// The password prompt of an AirPlay speaker the user switched on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordPrompt {
    /// The speaker's ID.
    pub speaker_id: String,
    /// The speaker's name.
    pub name: String,
    /// The speaker turned the last password down.
    pub wrong: bool,
}

impl Speaker {
    /// Whether it is on and left to another device or in standby, or a Cast
    /// speaker that is listed and gave no answer, so that a pick starts it
    /// (S339, S482).
    pub fn yielded(&self) -> bool {
        match self.waiting {
            Some(Waiting::Taken | Waiting::Standby) => true,
            Some(Waiting::NotOnNetwork) => self.cast.as_ref().is_some_and(|cast| !cast.offline),
            _ => false,
        }
    }

    /// The reference output: the one local output with no offset of its own.
    pub fn is_reference(&self) -> bool {
        self.delay_ms.is_none()
            && !matches!(
                self.kind,
                SpeakerKind::AirPlay | SpeakerKind::AirPlay2 | SpeakerKind::Cast
            )
    }

    /// Whether the speaker lists show it. A virtual output (a loopback
    /// driver, a voice changer, a meeting app's device) is listed only while
    /// Show Virtual Devices is on or while it is turned on. The main window
    /// also lists one set to auto-connect, in a zone or in a preset, and keeps
    /// one listed once it was shown (`ListedVirtual` in
    /// src/view.rs), so turning it off doesn't remove its row.
    pub fn is_listed(&self, show_virtual: bool) -> bool {
        show_virtual || self.enabled || self.kind != SpeakerKind::Virtual
    }
}

/// A problem worth telling the user about. A newer notice about the same
/// subject replaces the older one.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub id: u64,
    pub subject: String,
    pub message: NoticeMessage,
    /// Local time it was posted, in the user's short time format ("09.40",
    /// "9:40 AM").
    pub time: String,
    /// The window posts its own notices again under their fixed ids, so a
    /// new number from [`next_post`] marks a repost; the backend's take a
    /// new id instead and keep 0.
    pub post: u64,
}

/// A number no earlier notice post took.
pub fn next_post() -> u64 {
    static POSTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    POSTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// A source other than the whole system, as a notice names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceName {
    /// An app or an input device, by the name shown for it.
    Named(String),
    /// Several apps, by name; the UI joins the list.
    Apps(Vec<String>),
    /// Every app except the listed ones; the UI words it around the list.
    AllAppsExcept(Vec<String>),
}

/// What a source switch that couldn't start names: a source as the picker
/// shows it, or an input device's channel pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwitchName {
    System,
    Source(SourceName),
    /// Channels numbered from 1; the same one twice for a lone channel.
    Channels {
        first: u16,
        last: u16,
    },
}

/// What the updater's notice says (spec S297 to S305); the UI words it
/// from `strings.slint`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum UpdaterNotice {
    Available {
        new: String,
        running: String,
        /// Why this version didn't install last time (spec S316).
        last: Option<UpdateRecordReason>,
    },
    /// A manual check waits for the server (spec S305).
    Checking,
    Downloading {
        percent: Option<u8>,
    },
    Installed {
        version: String,
    },
    UpToDate {
        running: String,
    },
    Unreachable,
    /// The server answered a manual check with no feed AudioSync can read.
    Unreadable,
    DownloadFailed,
    BadSignature,
    BrokenDownload,
    DiskFull,
    ReadOnly,
    InUse,
    Failed,
    /// Each pair is a `.bak` file and the name it goes back to, the exe
    /// first.
    RestoreFailed {
        renames: Vec<(String, String)>,
    },
    RelaunchFailed,
    /// Windows security removed or blocked an update file (spec S315).
    Blocked,
    /// A Linux copy not started from an AppImage, which only the release
    /// page updates (spec S424).
    NotAppImage,
}

/// A version the updater stopped offering at launch (spec S316), saved in
/// the settings.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UpdateRecord {
    pub version: String,
    pub reason: UpdateRecordReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateRecordReason {
    /// The new version gave no start signal (spec S314).
    FailedStart,
    /// Windows security blocked an update file (spec S315).
    Blocked,
    /// The user chose Skip This Version (spec S297).
    Skipped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum UpdaterButton {
    Download,
    NotNow,
    SkipThisVersion,
    Cancel,
    TryAgain,
    OpenReleasePage,
    RestartNow,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl UpdaterNotice {
    pub fn buttons(&self) -> &'static [UpdaterButton] {
        use UpdaterButton::*;
        match self {
            UpdaterNotice::Available { .. } => &[NotNow, SkipThisVersion, Download],
            UpdaterNotice::Downloading { .. } => &[Cancel],
            UpdaterNotice::Installed { .. } => &[RestartNow],
            UpdaterNotice::ReadOnly
            | UpdaterNotice::RelaunchFailed
            | UpdaterNotice::Blocked
            | UpdaterNotice::BadSignature
            | UpdaterNotice::BrokenDownload
            | UpdaterNotice::Failed
            | UpdaterNotice::NotAppImage => &[OpenReleasePage],
            UpdaterNotice::Unreachable
            | UpdaterNotice::Unreadable
            | UpdaterNotice::DownloadFailed
            | UpdaterNotice::DiskFull
            | UpdaterNotice::InUse => &[TryAgain],
            _ => &[],
        }
    }
}

/// What a notice says. The UI words it (the notice texts in
/// `ui/strings.slint`), so no backend builds user-facing text.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    all(not(os_backend), not(test)),
    expect(dead_code, reason = "only the Windows backend posts notices")
)]
pub enum NoticeMessage {
    /// Streaming was asked to start with no speaker on.
    NoSpeaker,
    /// The app being captured quit, so streaming stopped.
    SourceQuit { source: SourceName },
    /// The app being captured quit, so streaming went on with the whole
    /// system (spec S227).
    /// `started` false when streaming couldn't start with it.
    SourceSwitched { source: SourceName, started: bool },
    /// A source or channel pair picked while streaming couldn't start, so
    /// the one before it plays on, to the same speakers (spec S141).
    SwitchFailed { new: SwitchName, old: SwitchName },
    /// The chosen app isn't running, so streaming didn't start.
    SourceNotRunning { source: SourceName },
    /// Capturing the chosen app would capture AudioSync's own sound too, so
    /// streaming didn't start.
    SourceRefused { source: SourceName },
    /// The chosen input device isn't connected, so streaming didn't start.
    InputNotConnected { source: String },
    /// The chosen input device is a Bluetooth headset's hands-free
    /// microphone, which AudioSync doesn't capture, so streaming didn't
    /// start.
    InputHandsFree,
    /// The input device being captured was disconnected, so streaming
    /// stopped.
    InputDisconnected { source: String },
    /// Windows' privacy settings block microphone access for desktop apps,
    /// so the input device can't be captured. The notice opens those
    /// settings.
    MicrophoneBlocked { source: String },
    /// Capture couldn't start.
    CaptureFailed,
    /// Capture stopped working while streaming, so streaming stopped.
    CaptureLost,
    /// Streaming is on but the source hasn't played anything yet (S350);
    /// `app` names the one app captured, `None` for any other source.
    WaitingForAudio { app: Option<String> },
    /// A speaker couldn't start, so it was turned off.
    SpeakerFailed { speaker: String },
    /// A speaker's device went away while it played. It stays on and plays
    /// again once the device is back.
    SpeakerLost { speaker: String },
    /// Another app holds a speaker's device for itself (exclusive mode). It
    /// stays on and plays once that app lets go; the notice then clears.
    SpeakerBusy { speaker: String },
    /// A speaker's device ran away again soon after its reopen (S347). It
    /// plays on; switching it off, or streaming stopping, clears this.
    SpeakerStruggling { speaker: String },
    /// A zone or preset the web remote turned on left this speaker off: it
    /// asks for a code, which only the PC can answer.
    PairFirst { speaker: String },
    /// An AirPlay speaker stopped playing; it stays on while AudioSync keeps
    /// trying to reach it.
    AirPlayRetrying {
        speaker: String,
        problem: AirPlayProblem,
    },
    /// An AirPlay speaker can't play from AudioSync, so it is off.
    AirPlayCantPlay {
        speaker: String,
        problem: AirPlayProblem,
    },
    /// A member of the stereo pair or home theater group `target` stays off
    /// by itself while the target is listed.
    AirPlayPlaysInGroup { speaker: String, target: String },
    /// A member of a stereo pair or home theater group asks for a password,
    /// so the target is off.
    AirPlayMemberNeedsPassword { target: String, member: String },
    /// AudioSync's AirPlay sender stopped after an internal error or
    /// couldn't start, so AirPlay speakers aren't listed or playing. The
    /// notice offers Retry ([`Backend::retry_airplay`]).
    AirPlayStopped,
    /// Another app holds PTP port 319 or 320, so AirPlay speakers that need
    /// PTP timing can't play. An AirPlay speaker that plays clears it.
    AirPlayPtpPortsTaken,
    /// The settings file couldn't be written, so changes made now last only
    /// until AudioSync quits. Posted once until a save works again, which
    /// clears it.
    SettingsNotSaved,
    /// The pairings' file couldn't be written, so pairings added or
    /// forgotten now last only until AudioSync quits. Posted once until a
    /// write works again, which clears it.
    PairingsNotSaved,
    /// The settings file couldn't be read at launch (or was damaged), so
    /// AudioSync started with the defaults; once it could be read again, it
    /// was kept aside as `file`, in the app's data folder, before the first
    /// save over it. `newer`: a newer AudioSync wrote it, which updating
    /// AudioSync brings back.
    SettingsKeptAside { file: String, newer: bool },
    /// The pairings' file couldn't be read at launch (or decrypted, or
    /// parsed), so AudioSync started without the pairings in it; once it
    /// could be read again, it was kept aside as `file`, in the app's data
    /// folder, before the first write over it.
    PairingsKeptAside { file: String },
    /// The master became the system volume and reads `now` instead of
    /// `before` at the same loudness (S507).
    MasterLowerNumber { before: i32, now: i32 },
    /// The first start with the system volume as the master found the
    /// computer muted.
    MasterStartsMuted,
    /// The same at volume 0.
    MasterStartsAtZero,
    /// Windows has no active sound output while an AirPlay or Cast speaker is
    /// on, so apps have nowhere to play and nothing reaches the speaker.
    /// Clears itself once an output is back or no AirPlay or Cast speaker is
    /// on.
    NoSoundOutput,
    /// The source also plays straight from these outputs, undelayed, so it
    /// is heard twice. `source` names the app, or is `None` for the whole
    /// system. `mute` names the outputs AudioSync doesn't play to, which the
    /// user may mute; `shared` the ones AudioSync plays to as well, where
    /// only sending the source elsewhere helps. `default_output` is the one
    /// of them that counts because it is Windows' default output (the whole
    /// system only); any other plays the source because an app plays there.
    HeardTwice {
        source: Option<SourceName>,
        mute: Vec<String>,
        shared: Vec<String>,
        default_output: Option<String>,
        /// The offer to add a silent output, and how far it got.
        silent_output: SilentOutput,
    },
    /// Windows refused the Run value, so Launch at Sign-In stays off.
    LaunchAtLoginFailed,
    /// Windows refused to remove the Run value, so Launch at Sign-In stays on.
    LaunchAtLoginNotRemoved,
    /// The Run value is written, but Task Manager or Settings has AudioSync
    /// turned off as a startup app; it is turned on again there.
    LaunchAtLoginOffInSettings,
    /// The web remote listens while a connected network is Public, where
    /// anyone on it can reach the pairing page.
    RemoteOnPublicNetwork,
    /// A Google Cast speaker can't play, so it is off.
    CastCantPlay {
        speaker: String,
        problem: CastProblem,
    },
    /// The Google Cast sender stopped working with `speaker` on, so it is off.
    CastSenderStopped { speaker: String },
    /// The AirPlay speakers can't wait long enough for the Google Cast
    /// speaker that is on, so they play about `tenths` tenths of a second
    /// ahead of it. Clears itself once they keep up again.
    AirPlayAheadOfCast { speaker: String, tenths: u32 },
    /// The saved groups became zones at this launch (spec S248); posted once.
    GroupsBecameZones,
    /// The Windows updater's notice.
    #[cfg_attr(not(windows), allow(dead_code))]
    Update(UpdaterNotice),
    /// A preset recall left stored members off (spec S265), each by its
    /// shown name with why; `nothing_changed`: none could go on, so the
    /// recall changed nothing.
    PresetLeftOff {
        preset: String,
        left_off: Vec<(String, PresetLeftOff)>,
        nothing_changed: bool,
    },
    /// What the name dialog would have shown while it was open for a name,
    /// its heading and text in the UI's words.
    DialogMessage { title: String, text: String },
}

impl NoticeMessage {
    /// Whether the notice tells of a change AudioSync made or will make, or
    /// that it waits for audio, with nothing that failed, so it shows the
    /// info glyph.
    pub fn reports_a_change(&self) -> bool {
        matches!(
            self,
            Self::SourceSwitched { started: true, .. }
                | Self::WaitingForAudio { .. }
                | Self::GroupsBecameZones
                | Self::MasterLowerNumber { .. }
                | Self::MasterStartsMuted
                | Self::MasterStartsAtZero
                | Self::Update(
                    UpdaterNotice::Available { .. }
                        | UpdaterNotice::Checking
                        | UpdaterNotice::Downloading { .. }
                        | UpdaterNotice::Installed { .. }
                        | UpdaterNotice::UpToDate { .. }
                )
        )
    }
}

/// What the double-audio notice says about a silent output
/// (docs/WINDOWS_SILENT_OUTPUT_SPEC.md).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SilentOutput {
    /// Nothing: the notice is as it was before the offer existed.
    #[default]
    None,
    /// Fix It, with the line of the last failure.
    Offered {
        failed: Option<SilentFailure>,
    },
    Downloading,
    /// The setup was launched: the UAC prompt, then the silent install.
    Waiting,
    /// The cable is installed but its endpoints aren't active, or the
    /// source still plays out loud: a restart finishes it.
    Restart,
    /// An ARM64 PC, where AudioSync doesn't install it yet.
    NotOnArm64,
}

/// Why adding the silent output failed (VC35).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SilentFailure {
    Refused,
    Download,
    Mismatch,
    Installer,
    Restart,
}

/// Why a preset's member stayed off at recall (spec S252, S265).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresetLeftOff {
    NotFound,
    Hidden,
    NeedsAirPlay2,
    /// Plays as part of the stereo pair or home theater with this shown name.
    InTarget(String),
    /// A Google Cast speaker another app casts to.
    Busy,
    /// A Google Cast speaker not found on the network now.
    Offline,
    /// The recall switched it on, and it failed to start (spec S266).
    CantPlay,
}

/// At most this many presets: the settings file keeps no more (spec S251).
pub const MAX_PRESETS: usize = crate::settings::MAX_ENTRIES;

/// The speakers on now as a preset sees them (spec S251, S253): list
/// order, the reference output included, no own volume for a fixed-volume
/// Cast speaker or one with no known volume. A hidden speaker is never
/// listed, so never captured.
pub fn speakers_on_now(state: &AppState) -> Vec<SpeakerNow> {
    state
        .speakers
        .iter()
        .filter(|speaker| speaker.enabled)
        .map(|speaker| SpeakerNow {
            key: speaker.id.clone(),
            volume: match &speaker.cast {
                Some(cast) if cast.volume_fixed => None,
                Some(_) => speaker.own_volume,
                None => Some(speaker.own_volume.unwrap_or(speaker.volume)),
            },
        })
        .collect()
}

/// Use <target> Instead (spec S247), as on the Mac: in the zone that holds
/// `member`, `target` takes the place of the first member that is `member`
/// or that `holds`, the others leave that zone, and `target` leaves any other.
pub fn use_target_instead(
    zones: &mut Zones,
    member: &str,
    target: &str,
    holds: impl Fn(&str) -> bool,
) {
    let Some(here) = zones.zone_of(member).map(|zone| zone.id.clone()) else {
        return;
    };
    let held = |key: &String| key == member || holds(key);
    let mut list = std::mem::take(zones).into_list();
    for zone in &mut list {
        zone.members.retain(|key| key != target);
        if zone.id == here {
            if let Some(first) = zone.members.iter().position(held) {
                zone.members[first] = target.to_owned();
            }
            zone.members.retain(|key| !held(key));
        }
    }
    *zones = Zones::from_stored(list);
}

/// The preset that `state` plays exactly (spec S253): only `chosen` while one
/// of its speakers is on, else the first in list order, which is `chosen` from
/// then on (S264), as the Mac's `PresetInUse`. For a preset in
/// `leaving_reference` the reference output is left out (S252).
fn current_preset(
    presets: &[Preset],
    leaving_reference: &std::collections::BTreeSet<String>,
    state: &AppState,
    chosen: &mut Option<String>,
) -> Option<String> {
    let on = speakers_on_now(state);
    let without_reference: Vec<SpeakerNow> = on
        .iter()
        .filter(|now| !state.speaker(&now.key).is_some_and(Speaker::is_reference))
        .cloned()
        .collect();
    let zones = Zones::from_stored(state.zones.clone());
    let scene = |on| Scene {
        on,
        zones: &zones,
        master: state.master_volume,
        master_model: state.master.model(),
        gains_db: state.equalizer.gains_db,
    };
    let plays = |preset: &&Preset| {
        let on = if leaving_reference.contains(&preset.id) {
            &without_reference
        } else {
            &on
        };
        preset.is_current(&scene(on))
    };
    let in_use = presets
        .iter()
        .find(|preset| {
            chosen.as_ref() == Some(&preset.id)
                && preset
                    .members
                    .iter()
                    .any(|member| on.iter().any(|now| now.key == member.key))
        })
        .or_else(|| presets.iter().find(plays));
    *chosen = in_use.map(|preset| preset.id.clone());
    in_use.filter(plays).map(|preset| preset.id.clone())
}

/// What `state` plays now as preset `id` named `name` (spec S251); `None`
/// with no speaker on.
pub fn capture_preset(id: &str, name: &str, state: &AppState) -> Option<Preset> {
    let on = speakers_on_now(state);
    if on.is_empty() {
        return None;
    }
    let zones = Zones::from_stored(state.zones.clone());
    let scene = Scene {
        on: &on,
        zones: &zones,
        master: state.master_volume,
        master_model: state.master.model(),
        gains_db: state.equalizer.gains_db,
    };
    Some(Preset::capture(id, name, &scene))
}

/// Fills in `state`'s preset list and the preset it plays now (spec S264),
/// `chosen` as [`current_preset`] takes and leaves it.
pub fn show_presets(
    state: &mut AppState,
    presets: &[Preset],
    leaving_reference: &std::collections::BTreeSet<String>,
    chosen: &mut Option<String>,
) {
    state.current_preset = current_preset(presets, leaving_reference, state, chosen);
    state.presets = presets
        .iter()
        .map(|preset| PresetItem {
            id: preset.id.clone(),
            name: preset.name.clone(),
            current: state.current_preset.as_deref() == Some(preset.id.as_str()),
            members: preset
                .members
                .iter()
                .map(|member| member.key.clone())
                .collect(),
            master: preset
                .held_at()
                .and(preset.master)
                .map(|master| master.round() as i32),
        })
        .collect();
}

/// The next N for a `<prefix>N` ID: above `last`, the highest given out, and
/// above every ID in `ids`, so a deleted ID never comes back. Past
/// `u64::MAX` (an edited settings file) it is the lowest N no ID in `ids` has.
pub fn next_id<'a>(prefix: &str, ids: impl Iterator<Item = &'a str>, last: u64) -> u64 {
    let taken: Vec<u64> = ids
        .filter_map(|id| id.strip_prefix(prefix)?.parse::<u64>().ok())
        .collect();
    let highest = taken.iter().copied().fold(last, u64::max);
    highest
        .checked_add(1)
        .or_else(|| (1..).find(|n| !taken.contains(n)))
        .unwrap_or(highest)
}

/// The preset notice after a recall of `preset` (spec S265); `None` when
/// the recall left no member off, so the notice clears.
pub fn preset_notice(
    preset: &str,
    left_off: Vec<(String, PresetLeftOff)>,
    nothing_changed: bool,
) -> Option<NoticeMessage> {
    (!left_off.is_empty()).then(|| NoticeMessage::PresetLeftOff {
        preset: preset.to_owned(),
        left_off,
        nothing_changed,
    })
}

/// How a speaker or group row shows: playing only while streaming is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeakerState {
    Off,
    /// Chosen, and plays once streaming starts.
    WillPlay,
    Playing,
    /// On while streaming is on, but it can't play right now (a group:
    /// none of its present members can).
    Waiting(Waiting),
}

impl SpeakerState {
    pub fn new(enabled: bool, streaming: bool) -> Self {
        match (enabled, streaming) {
            (false, _) => SpeakerState::Off,
            (true, false) => SpeakerState::WillPlay,
            (true, true) => SpeakerState::Playing,
        }
    }

    /// What a click on the row does: off or waiting for streaming turns on;
    /// playing, or on but waiting for its device, turns off.
    pub fn click_turns_on(self) -> bool {
        matches!(self, SpeakerState::Off | SpeakerState::WillPlay)
    }
}

/// Everything the windows show.
#[derive(Clone, Debug, PartialEq)]
pub struct AppState {
    /// Streaming is on.
    pub running: bool,
    /// Streaming is on with every speaker off: the speaker list says the
    /// first one turned on plays (spec S162).
    pub no_speaker_on: bool,
    pub sources: Vec<Source>,
    pub source_id: String,
    /// The channel pair saved for the chosen input device, as an index (1
    /// for channels 3-4); 0 for 1-2 and for any other source.
    pub input_pair: u16,
    /// The several-apps list: the apps to check.
    pub mix_apps: Vec<MixApp>,
    /// The list shows "every app except the checked ones", not "only them".
    pub mix_all_except: bool,
    /// 0 to 100.
    pub master_volume: f64,
    /// Whose volume the master is, and why speakers are silent (S493).
    pub master: MasterView,
    /// The level the master's unmute brings back, as last kept (S489).
    pub master_unmute: Option<f64>,
    /// The speakers listed; a hidden one never is.
    pub speakers: Vec<Speaker>,
    /// The hidden speakers, by name (case-insensitively), then by ID.
    pub hidden: Vec<HiddenSpeaker>,
    /// The zones (spec S245), in order.
    pub zones: Vec<Zone>,
    /// The zone members that aren't listed and aren't hidden.
    pub absent: Vec<AbsentMember>,
    pub equalizer: EqSettings,
    /// The equalizer curves the user saved, in the picker's order (spec S270).
    pub equalizer_curves: Vec<UserCurve>,
    /// The speaker presets in list order (spec S259), the current one
    /// marked (spec S253).
    pub presets: Vec<PresetItem>,
    /// The ID of the preset that plays exactly now (spec S253, S264).
    pub current_preset: Option<String>,
    /// The ID of the preset recalled, saved or updated last, until it is
    /// deleted: the Presets rows name it (spec S264).
    pub picked_preset: Option<String>,
    /// Newest first.
    pub notices: Vec<Notice>,
    /// The PIN prompt to show, while a pairing asks for a PIN.
    pub pin_prompt: Option<PinPrompt>,
    /// The password prompt to show, while a speaker asks for its password.
    pub password_prompt: Option<PasswordPrompt>,
    /// The name of the reference output, which the other outputs' offsets
    /// are relative to; `None` without one (spec S174, S181).
    pub reference_name: Option<String>,
    /// The AirPlay latency L in milliseconds that local speakers wait for,
    /// while an AirPlay sender runs (spec S178).
    pub airplay_delay_ms: Option<f64>,
    /// The user's extra AirPlay delay A in milliseconds, the only part the
    /// AirPlay delay field shows and takes (spec S178, S181).
    pub airplay_extra_ms: f64,
    /// AirPlay discovery runs but has found no speaker for a while: the
    /// speaker list says to check the network and Windows Firewall.
    pub airplay_none_found: bool,
    /// AirPlay discovery runs and has listed no speaker yet, short of
    /// `airplay_none_found`: the main window and the flyout say they look.
    pub airplay_searching: bool,
    /// What a session does when the app it captures quits (spec S227).
    pub when_source_quits: WhenSourceQuits,
    /// Settings > Resume Playback After Sleep (spec S465).
    pub resume_after_sleep: bool,
    /// Settings > Auto-disconnect AirPlay and Cast, and its idle minutes
    /// (S483).
    pub release_when_quiet: bool,
    pub release_minutes: u32,
    /// The speaker list's note about Google Cast discovery.
    pub cast_list: CastList,
    /// A Google Cast sender runs, so Add by Address… can list a speaker.
    pub cast_by_address: bool,
    /// A Cast speaker is on, listed or not, so another one is refused.
    pub cast_on: bool,
    /// The microphone calibration a row shows.
    pub calibration: CalibrationState,
    /// Calibrate All Speakers, in its own card.
    pub calibrate_all: CalibrateAllState,
}

/// A speaker preset as the windows and the web remote list it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresetItem {
    pub id: String,
    pub name: String,
    /// The speakers play it exactly now, the first such preset in list order.
    pub current: bool,
    /// The stored members' keys, in order.
    pub members: Vec<String>,
    /// Its master volume, 0 to 100, rounded as the Presets list shows it;
    /// none where a recall leaves the master as it is (S503).
    pub master: Option<i32>,
}

/// Calibrate All Speakers (spec S235 to S240): where a run stands and the
/// results of the last one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CalibrateAllState {
    pub phase: AllPhase,
    /// Why a run can't start now; `None` when the button may try.
    pub blocked: Option<Failure>,
    /// A one-speaker calibration holds the outputs.
    pub other_running: bool,
    /// The sheet is open, before a run too.
    pub shown: bool,
    /// The results, while they still describe the stored delays.
    pub sheet: Option<SheetState>,
    /// Counts each ending, Apply and Undo, so Narrator hears each once.
    pub endings: u64,
    /// The outputs that are on but left out by their kind.
    pub left_out: Vec<LeftOutRow>,
    /// The zone a Calibrate Zone run measures or measured (spec S255).
    pub zone: Option<ZoneSheet>,
}

/// What a Calibrate Zone sheet says besides Calibrate All's (spec S255).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ZoneSheet {
    /// "Bring the computer into <name>".
    pub name: String,
    /// The sheet's rows that are members that were off: "Off".
    pub off_rows: Vec<usize>,
    /// Whom the shared AirPlay delay moves besides the zone.
    pub airplay_moves: AirPlayMoves,
}

/// An output that is on, which Calibrate All leaves out by its kind unless
/// the user chose Include Anyway.
#[derive(Clone, Debug, PartialEq)]
pub struct LeftOutRow {
    /// Its endpoint ID.
    pub id: String,
    pub name: String,
    pub kind: MicKind,
    pub included: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum AllPhase {
    #[default]
    Idle,
    Running(AllProgress),
    /// It couldn't start, or the microphone or the capture stopped it.
    Failed(Failure),
    /// Measure Again couldn't start: streaming, the reference or the named
    /// row's speaker is off.
    CannotMeasureAgain(String, Missing),
    /// Measure Again of the named row's speaker couldn't start, or stopped
    /// midway, so its row stayed.
    AgainFailed(String, Failure),
    /// A delay changed after the run, so its results went.
    Stale,
    /// A whole run stopped before it measured any speaker but the reference.
    Ended(EndReason),
}

#[derive(Clone, Debug, PartialEq)]
pub enum AllProgress {
    /// The music fades out and plays out.
    Preparing,
    /// The sweep plays on speaker `name` alone: the reference's one sweep,
    /// or sweep `take` (1 or 2) of another speaker.
    Measuring {
        name: String,
        reference: bool,
        take: usize,
        searching: bool,
    },
    Estimating,
}

/// The results of a run.
#[derive(Clone, Debug, PartialEq)]
pub struct SheetState {
    pub rows: Vec<SheetRow>,
    pub airplay: Option<AirPlayShared>,
    /// Why the run ended before it could be applied.
    pub ended: Option<EndReason>,
    /// The microphone or the capture stopped the run.
    pub failure: Option<Failure>,
    /// The last Measure Again ended early, so the named speaker's row stayed.
    pub again_ended: Option<(String, EndReason)>,
    pub can_apply: bool,
    pub applied: bool,
    /// Undo restores what Apply replaced, in one step.
    pub can_undo: bool,
    pub undone: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SheetRow {
    pub name: String,
    pub class: Class,
    /// The stored delay before the run.
    pub old_ms: Option<f64>,
    pub state: RowState,
    pub can_measure_again: bool,
}

/// The microphone calibration of one local speaker (spec S232): where it
/// stands, on the row of the speaker it concerns.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CalibrationState {
    /// The speaker it concerns; `None` when none ran.
    pub speaker_id: Option<String>,
    pub phase: Phase,
    /// A run holds the outputs (it runs, or a cut-off sweep plays out),
    /// this one or Calibrate All: no other may start.
    pub busy: bool,
    /// The run holding the outputs is `speaker_id`'s own, not Calibrate All.
    pub own_run_holds: bool,
}

impl AppState {
    pub fn speaker(&self, id: &str) -> Option<&Speaker> {
        self.speakers.iter().find(|s| s.id == id)
    }

    /// A speaker that is on while streaming is on plays, unless it waits.
    pub fn speaker_state(&self, speaker: &Speaker) -> SpeakerState {
        match (
            SpeakerState::new(speaker.enabled, self.running),
            speaker.waiting,
        ) {
            (SpeakerState::Playing, waiting) => {
                waiting.map_or(SpeakerState::Playing, SpeakerState::Waiting)
            }
            // A prompt waits for the user whether or not it streams (S223).
            (SpeakerState::WillPlay, Some(prompt @ (Waiting::ForPassword | Waiting::ForPin))) => {
                SpeakerState::Waiting(prompt)
            }
            (state, _) => state,
        }
    }

    /// Whether a click on the speaker's row, in the window or the tray
    /// flyout, switches it on; otherwise it switches it off. One that will
    /// play but can't be switched on goes off, as the phone may (S257).
    pub fn row_click_turns_on(&self, speaker: &Speaker) -> bool {
        match self.speaker_state(speaker) {
            SpeakerState::Off => true,
            SpeakerState::WillPlay => speaker.availability.can_switch_on(),
            SpeakerState::Playing | SpeakerState::Waiting(_) => false,
        }
    }

    /// The zone that holds speaker `id`, if one does.
    pub fn zone_of(&self, id: &str) -> Option<&Zone> {
        self.zones
            .iter()
            .find(|zone| zone.members.iter().any(|member| member == id))
    }

    /// The members of `zone` that are listed right now, in zone order.
    pub fn zone_members<'a>(&'a self, zone: &'a Zone) -> impl Iterator<Item = &'a Speaker> {
        zone.members.iter().filter_map(|id| self.speaker(id))
    }

    /// The rows under `zone`'s header, in zone order: a listed member, the
    /// virtual outputs View hides included, or one not found; a hidden
    /// member has none.
    pub fn zone_rows<'a>(&'a self, zone: &'a Zone) -> Vec<ZoneRow<'a>> {
        zone.members
            .iter()
            .filter(|id| !self.hidden.iter().any(|hidden| hidden.id == **id))
            .map(|id| {
                self.speaker(id)
                    .map_or(ZoneRow::NotFound(id.as_str()), ZoneRow::Listed)
            })
            .collect()
    }

    /// What a zone header counts, from its rows.
    pub fn zone_counts(&self, zone: &Zone) -> ZoneCounts {
        let rows = self.zone_rows(zone);
        let on: Vec<&Speaker> = rows
            .iter()
            .filter_map(|row| match row {
                ZoneRow::Listed(speaker) if speaker.enabled => Some(*speaker),
                _ => None,
            })
            .collect();
        ZoneCounts {
            total: rows.len(),
            present: rows
                .iter()
                .filter(|row| matches!(row, ZoneRow::Listed(s) if s.in_target.is_none()))
                .count(),
            in_pair: rows
                .iter()
                .filter(|row| match row {
                    ZoneRow::Listed(s) => s.in_target.is_some(),
                    ZoneRow::NotFound(id) => self.member_target(id).is_some(),
                })
                .count(),
            on: on.len(),
            waiting: if self.running {
                on.iter().filter(|s| s.waiting.is_some()).count()
            } else {
                0
            },
        }
    }

    /// Whether zone `zone`'s Calibrate Zone… can be chosen: a member is
    /// here, not playing as part of a target, and no calibration holds the
    /// outputs, since a start then does nothing (spec S255).
    pub fn offers_zone_run(&self, zone: &Zone) -> bool {
        self.zone_rows(zone)
            .iter()
            .any(|row| matches!(row, ZoneRow::Listed(s) if s.in_target.is_none()))
            && !self.calibration.busy
    }

    /// The note on `row` under `zone`, if it has one. The Cast note needs
    /// another member on and a Cast speaker on, as on the Mac: the click
    /// plan switches on one Cast member at most.
    pub fn zone_note<'a>(&'a self, zone: &Zone, row: ZoneRow<'a>) -> Option<ZoneNote<'a>> {
        let speaker = match row {
            ZoneRow::NotFound(id) => {
                let absent = self.absent_member(id);
                return Some(if absent.is_some_and(|member| member.needs_airplay2) {
                    ZoneNote::NeedsAirPlay2
                } else if let Some(target) = absent.and_then(|member| member.in_target.as_ref()) {
                    ZoneNote::InTarget(&target.name)
                } else {
                    ZoneNote::NotFound
                });
            }
            ZoneRow::Listed(speaker) => speaker,
        };
        if speaker.group.is_some() && speaker.availability == Availability::AirPlay2NotYet {
            return Some(ZoneNote::NeedsAirPlay2);
        }
        if let Some(target) = &speaker.in_target {
            return Some(ZoneNote::InTarget(&target.name));
        }
        let other_on = || {
            self.zone_members(zone)
                .any(|member| member.enabled && member.id != speaker.id)
        };
        (speaker.kind == SpeakerKind::Cast
            && !speaker.enabled
            && speaker.availability == Availability::Open
            && self.cast_on
            && other_on())
        .then_some(ZoneNote::CastStayedOff)
    }

    /// The name and kind of zone member `id` while it isn't listed.
    pub fn absent_member(&self, id: &str) -> Option<&AbsentMember> {
        self.absent.iter().find(|member| member.id == id)
    }

    /// The stereo pair or home theater speaker `id` plays as part of,
    /// whether or not it has a row of its own (spec S247).
    pub fn member_target(&self, id: &str) -> Option<&InTarget> {
        match self.speaker(id) {
            Some(speaker) => speaker.in_target.as_ref(),
            None => self.absent_member(id)?.in_target.as_ref(),
        }
    }

    /// A zone is on when a click with streaming on would switch it off
    /// (spec S246), so a Cast member the click leaves off counts toward
    /// neither. Playing, it waits when each member it counts waits.
    pub fn zone_state(&self, zone: &Zone) -> SpeakerState {
        let on = self.zone_plan(zone, true, &[]).action == ClickAction::TurnOff;
        match SpeakerState::new(on, self.running) {
            SpeakerState::Playing => {
                let waiting: Option<Vec<Waiting>> =
                    self.zone_counted(zone).iter().map(|s| s.waiting).collect();
                waiting
                    .and_then(|w| w.first().copied())
                    .map_or(SpeakerState::Playing, SpeakerState::Waiting)
            }
            state => state,
        }
    }

    /// The plan of a click on `zone`, one step per member `zone_members` lists;
    /// the members in `keep_off` count as not found, as in the adapter.
    fn zone_plan(&self, zone: &Zone, streaming: bool, keep_off: &[String]) -> zones::ClickPlan {
        let members: Vec<zones::Member> = self
            .zone_members(zone)
            .map(|s| zones::Member {
                // The action tells only Cast members apart.
                kind: if s.kind == SpeakerKind::Cast {
                    MemberKind::Cast
                } else {
                    MemberKind::Local
                },
                listed: !keep_off.contains(&s.id),
                on: s.enabled,
                busy: s
                    .cast
                    .as_ref()
                    .is_some_and(|cast| cast.offline || cast.taken_over),
                needs_airplay2: false,
                in_target: s.in_target.is_some(),
            })
            .collect();
        let situation = Situation {
            streaming,
            cast_on_elsewhere: self.speakers.iter().any(|s| {
                s.kind == SpeakerKind::Cast
                    && s.enabled
                    && s.waiting != Some(Waiting::NotOnNetwork)
                    && !zone.members.contains(&s.id)
            }),
            ..Situation::default()
        };
        zones::click_plan(&members, situation)
    }

    /// The members a playing zone waits on: every switched member but Cast,
    /// and the first Cast member on.
    fn zone_counted<'a>(&'a self, zone: &'a Zone) -> Vec<&'a Speaker> {
        let (cast, mut others): (Vec<&Speaker>, Vec<&Speaker>) = self
            .zone_members(zone)
            .filter(|s| s.in_target.is_none())
            .partition(|s| s.kind == SpeakerKind::Cast);
        others.extend(cast.into_iter().filter(|s| s.enabled).take(1));
        others
    }

    /// The member whose wait a waiting zone shows, named in its note.
    pub fn zone_waiter<'a>(&'a self, zone: &'a Zone) -> Option<&'a str> {
        self.zone_counted(zone).first().map(|s| s.name.as_str())
    }

    /// Whether a hidden speaker that is present belongs under This PC
    /// (`this_pc`) or Connected Speakers: that section's empty text then
    /// says its speakers are hidden.
    pub fn hidden_in(&self, this_pc: bool) -> bool {
        self.hidden.iter().any(|hidden| {
            hidden
                .present
                .is_some_and(|kind| kind.is_this_pc() == this_pc)
        })
    }

    /// Whether the speakers present are all hidden, at least one of them.
    pub fn all_hidden(&self) -> bool {
        self.speakers.is_empty() && self.hidden.iter().any(|hidden| hidden.present.is_some())
    }

    /// Whether the tray flyout lists only the PC's own speakers because
    /// every connected speaker present is hidden and there is no zone.
    pub fn connected_all_hidden(&self) -> bool {
        self.zones.is_empty()
            && !self.speakers.is_empty()
            && self.speakers.iter().all(|s| s.kind.is_this_pc())
            && self.hidden_in(false)
    }

    /// Speakers switched on right now.
    pub fn active_speakers(&self) -> usize {
        self.speakers.iter().filter(|s| s.enabled).count()
    }

    /// The note under the source while an input device plays and an AirPlay
    /// speaker is on: every speaker then waits the AirPlay delay, which is
    /// too late for live sound. `None` hides the note.
    pub fn live_input_airplay_wait(&self) -> Option<AirPlayWait> {
        let input = self
            .sources
            .iter()
            .any(|s| s.id == self.source_id && s.kind == SourceKind::Input);
        let airplay_on = self
            .speakers
            .iter()
            .any(|s| s.enabled && matches!(s.kind, SpeakerKind::AirPlay | SpeakerKind::AirPlay2));
        if !input || !airplay_on {
            return None;
        }
        Some(match self.airplay_delay_ms {
            Some(ms) => AirPlayWait::Tenths((ms.max(0.0) / 100.0).round() as u32),
            None => AirPlayWait::Unknown,
        })
    }

    /// What the AirPlay delay field shows, while an AirPlay sender runs.
    pub fn airplay_field_ms(&self) -> Option<f64> {
        self.airplay_delay_ms.map(|_| self.airplay_extra_ms)
    }

    /// The speaker lists both windows show: the PC's own outputs in their
    /// order, then every other speaker by name, case-insensitively, numbers
    /// by value.
    pub fn layout(&self) -> (Vec<&Speaker>, Vec<&Speaker>) {
        let this_pc = self
            .speakers
            .iter()
            .filter(|s| s.kind.is_this_pc())
            .collect();
        let mut connected: Vec<&Speaker> = self
            .speakers
            .iter()
            .filter(|s| !s.kind.is_this_pc())
            .collect();
        // A stable sort keeps the order of equal names.
        connected.sort_by(|a, b| compare_names(&a.name, &b.name));
        (this_pc, connected)
    }

    /// The IDs of the speakers that are on, in [`AppState::layout`]'s order.
    pub fn on_in_order(&self) -> Vec<String> {
        let (this_pc, connected) = self.layout();
        this_pc
            .into_iter()
            .chain(connected)
            .filter(|s| s.enabled)
            .map(|s| s.id.clone())
            .collect()
    }

    /// A section's speakers split into its full rows and, after them, the
    /// compact rows of those in a zone, each with its zone, grouped by zone
    /// in the order of each zone's first row, as the Mac's; order kept.
    pub fn split_zoned<'a>(
        &'a self,
        section: Vec<&'a Speaker>,
    ) -> (Vec<&'a Speaker>, Vec<(&'a Speaker, &'a Zone)>) {
        let mut full = Vec::new();
        let mut zoned: Vec<(&Speaker, &Zone)> = Vec::new();
        for speaker in section {
            match self.zone_of(&speaker.id) {
                Some(zone) => {
                    let after = zoned
                        .iter()
                        .rposition(|(_, z)| z.id == zone.id)
                        .map_or(zoned.len(), |last| last + 1);
                    zoned.insert(after, (speaker, zone));
                }
                None => full.push(speaker),
            }
        }
        (full, zoned)
    }

    /// The switches Only This Speaker makes for zone member `id`, in order:
    /// it comes on unless it plays, and every other present member of its zone
    /// that is on goes off. Another Cast member goes off before it comes on,
    /// since one Cast speaker plays at a time; the rest after, so streaming
    /// never stops in between. A hidden member is left alone, and nobody
    /// leaves the zone. An offline Cast member that is off switches nothing:
    /// the others would go off for nothing.
    pub fn only_this_steps(&self, id: &str) -> Vec<(String, bool)> {
        let (Some(zone), Some(this)) = (self.zone_of(id), self.speaker(id)) else {
            return Vec::new();
        };
        let hidden = |key: &str| self.hidden.iter().any(|hidden| hidden.id == key);
        let offline = this.cast.as_ref().is_some_and(|cast| cast.offline);
        if hidden(id) || (offline && !this.enabled) {
            return Vec::new();
        }
        let (cast, rest): (Vec<&Speaker>, Vec<&Speaker>) = self
            .zone_members(zone)
            .filter(|s| s.id != id && s.enabled && !hidden(&s.id))
            .partition(|s| s.kind == SpeakerKind::Cast);
        let off = |s: &&Speaker| (s.id.clone(), false);
        let comes_on = !this.enabled || this.yielded();
        let mut steps = Vec::new();
        if comes_on {
            if this.kind == SpeakerKind::Cast {
                steps.extend(cast.iter().map(off));
            }
            steps.push((this.id.clone(), true));
        }
        if !comes_on || this.kind != SpeakerKind::Cast {
            steps.extend(cast.iter().map(off));
        }
        steps.extend(rest.iter().map(off));
        steps
    }
}

/// Why Add by Address… turned an address down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CastAddressError {
    /// It isn't a host name or IPv4 address with an optional port.
    Invalid,
    /// It doesn't resolve, or nothing answers on its port.
    NotFound,
}

/// An address Add by Address… took, with the check of whether something
/// answers there, which can wait up to 3 s and so runs off the UI thread.
#[derive(Clone, Debug)]
pub struct CastAddressCheck {
    pub address: crate::audio::cast_address::CastAddress,
    pub answers: fn(&crate::audio::cast_address::CastAddress) -> bool,
}

impl CastAddressCheck {
    /// Whether something answers at the address.
    pub fn run(&self) -> bool {
        (self.answers)(&self.address)
    }
}

/// What a zone header counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZoneCounts {
    /// Its members but the hidden ones.
    pub total: usize,
    /// Those listed right now, but the ones playing as part of a stereo pair
    /// or home theater, which the Mac doesn't list.
    pub present: usize,
    /// Those playing as part of a stereo pair or home theater, listed or not.
    pub in_pair: usize,
    /// Those switched on.
    pub on: usize,
    /// Those on that can't play right now, while streaming is on.
    pub waiting: usize,
}

/// Why a new zone wasn't made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoneError {
    /// No speaker is on, so the zone would be empty.
    NoActiveSpeakers,
}

/// Why Save as Preset… or Update to Current Settings saved nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetError {
    /// No speaker is on, so the preset would hold none (spec S262).
    NoSpeakerOn,
    /// There are [`MAX_PRESETS`] already (spec S251).
    Full,
}

/// What moved the master volume, named in the debug log with the Mac's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MasterSource {
    /// The speaker button beside the master slider.
    Mute,
    Slider,
    Remote,
    Preset,
    /// The saved level, at launch.
    Restore,
}

impl MasterSource {
    pub fn word(self) -> &'static str {
        match self {
            MasterSource::Mute => "mute",
            MasterSource::Slider => "slider",
            MasterSource::Remote => "remote",
            MasterSource::Preset => "preset",
            MasterSource::Restore => "restore",
        }
    }
}

/// The control that switched streaming on or off, for the debug log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerControl {
    /// The power switch in the main window or the tray panel.
    Switch,
    TrayMenu,
}

/// The audio side, as the UI sees it. Every method is called on the UI
/// thread, and the next snapshot shows what it did. Most calls return at
/// once, but on Windows a call that starts or stops streams waits for them:
/// starting or stopping streaming, picking another source while streaming,
/// turning a speaker or group on or off while streaming, and a poll that
/// brings a speaker back. Each stream takes a moment to open (longer for a
/// Bluetooth device, and starting capture waits up to 5 s for Windows), and
/// the windows don't respond meanwhile.
pub trait Backend {
    fn snapshot(&self) -> AppState;
    fn set_running(&mut self, on: bool);
    /// [`Backend::set_running`], naming the control for the debug log.
    fn set_running_by(&mut self, on: bool, _by: PowerControl) {
        self.set_running(on);
    }
    fn select_source(&mut self, id: &str);
    /// Plays channel pair `pair` (1 for channels 3-4) of the chosen input
    /// device, and keeps it for that device.
    fn select_input_pair(&mut self, pair: u16);
    /// Checks or unchecks an app of the several-apps list, by executable.
    fn toggle_mix_app(&mut self, executable: &str);
    /// Picks the source the several-apps list builds in "only these" mode
    /// with exactly these of its apps checked, by executable (S353).
    fn select_mix(&mut self, executables: &[String]);
    /// Switches the several-apps list to "all except" (true) or "only" (false).
    fn set_mix_all_except(&mut self, on: bool);
    fn set_master_volume(&mut self, volume: f64);
    /// [`Backend::set_master_volume`], naming the source for the debug log.
    fn set_master_volume_by(&mut self, volume: f64, _by: MasterSource) {
        self.set_master_volume(volume);
    }
    /// The master's [`epoch`](MasterView::epoch) now.
    fn master_epoch(&self) -> u32 {
        self.snapshot().master.epoch
    }
    /// A move of a master slider that was taken at `epoch`: its position is
    /// none on the number AudioSync has put the master on since (S502).
    fn slide_master_volume(&mut self, volume: f64, epoch: u32, by: MasterSource) {
        if self.master_epoch() == epoch {
            self.set_master_volume_by(volume, by);
        }
    }
    /// Mutes or unmutes the computer where its volume is the master (S496).
    fn mute_master(&mut self, muted: bool);
    /// Follows the volume changes the system just reported, and says
    /// whether anything shown changed (S501).
    #[cfg_attr(test, allow(dead_code))]
    fn follow_volumes(&mut self) -> bool {
        false
    }
    /// Keeps the level the master's unmute brings back, to save it (S489).
    fn keep_master_unmute(&mut self, level: f64);
    fn set_speaker_enabled(&mut self, id: &str, on: bool);
    /// A switch from the web remote: a speaker it turns on never pairs or
    /// asks for a password (spec S257).
    fn set_speaker_enabled_from_phone(&mut self, id: &str, on: bool) {
        self.set_speaker_enabled(id, on);
    }
    fn set_speaker_volume(&mut self, id: &str, volume: f64);
    /// The speaker's volume slider is held (true) or let go (false).
    fn set_speaker_volume_editing(&mut self, _id: &str, _on: bool) {}
    /// A phone's volume step: it holds an AirPlay row as a drag does until
    /// its steps rest, since the page sends no release (S291).
    fn hold_speaker_volume_for_phone(&mut self, id: &str) {
        self.set_speaker_volume_editing(id, true);
    }
    /// The now-playing card's play-pause went to `app`, which the card shows
    /// playing or paused: the AirPlay speakers may pause with it (P213).
    fn play_pause_pressed(&mut self, _app: &str, _playing: bool) {}
    fn set_speaker_delay(&mut self, id: &str, ms: f64);
    /// Mutes or unmutes a Google Cast speaker on the speaker itself.
    fn set_speaker_muted(&mut self, _id: &str, _muted: bool) {}
    /// The Resync button of a Google Cast speaker: it restarts its stream so
    /// it plays at its set offset again.
    fn resync_speaker(&mut self, _id: &str) {}
    /// Add by Address…, first half: takes `text`, a host name or IPv4
    /// address with an optional port (spec C18), and returns the check that
    /// the caller runs off the UI thread.
    fn check_cast_address(&mut self, _text: &str) -> Result<CastAddressCheck, CastAddressError> {
        Err(CastAddressError::NotFound)
    }
    /// Add by Address…, second half: once the check `answered`, lists the
    /// Google Cast speaker at `address` and keeps it for the next launch.
    fn add_checked_cast_address(
        &mut self,
        _address: crate::audio::cast_address::CastAddress,
        _answered: bool,
    ) -> Result<(), CastAddressError> {
        Err(CastAddressError::NotFound)
    }
    /// Both halves of Add by Address… in a row, on the calling thread.
    #[cfg(test)]
    fn add_cast_address(&mut self, text: &str) -> Result<(), CastAddressError> {
        let check = self.check_cast_address(text)?;
        let answered = check.run();
        self.add_checked_cast_address(check.address, answered)
    }
    /// Remove, on the row of a speaker added by address.
    fn remove_cast_address(&mut self, _id: &str) {}
    /// The user entered `ms` in the AirPlay delay field.
    fn set_airplay_delay(&mut self, ms: f64);
    fn set_auto_connect(&mut self, id: &str, on: bool);
    /// Gives speaker `id` the name `name`; an empty one brings back its
    /// system name (spec S228).
    fn rename_speaker(&mut self, id: &str, name: &str);
    /// Hide Speaker on speaker `id`'s row: a speaker that is on goes off
    /// first, as its own switch turns it off, then it leaves every list.
    /// What was set for it stays. `kind` is the kind its row shows, kept so
    /// Hidden Speakers can name it while it isn't listed.
    fn hide_speaker(&mut self, _id: &str, _kind: &str) {}
    /// A Hidden Speakers entry: speaker `id` is listed again, off.
    fn unhide_speaker(&mut self, _id: &str) {}
    /// Switches zone `id`'s members as the core's click plan says (spec
    /// S246, S247).
    fn toggle_zone(&mut self, id: &str);
    /// Makes a zone of the speakers that are on now, each leaving the zone
    /// that held it (S245). The UI names it ("Zone 2") when the user leaves
    /// the name empty.
    fn new_zone(&mut self, name: &str) -> Result<(), ZoneError>;
    /// New Zone… in a speaker's menu: a zone of speaker `speaker_id` alone.
    fn new_zone_with(&mut self, speaker_id: &str, name: &str);
    /// Renames zone `id`; a blank name keeps the old one (S150).
    fn rename_zone(&mut self, id: &str, name: &str);
    /// Deletes zone `id`; its members go back to the plain lists.
    fn delete_zone(&mut self, id: &str);
    /// Moves speaker `speaker_id` into zone `zone_id`, out of the one that
    /// held it.
    fn move_to_zone(&mut self, speaker_id: &str, zone_id: &str);
    /// Takes speaker `speaker_id` out of its zone.
    fn remove_from_zone(&mut self, speaker_id: &str);
    /// Only This Speaker in a zone member's menu, through each speaker's
    /// own switch.
    fn only_this_speaker(&mut self, speaker_id: &str) {
        for (id, on) in self.snapshot().only_this_steps(speaker_id) {
            self.set_speaker_enabled(&id, on);
        }
    }
    /// Sets zone `id`'s volume, 0 to 100, which scales each member's own
    /// volume (spec S249).
    fn set_zone_volume(&mut self, id: &str, volume: f64);
    /// Use … Instead in a zone's menu: the stereo pair or home theater that
    /// member `speaker_id` plays as part of takes its place in the zone.
    fn use_target_instead(&mut self, speaker_id: &str);
    /// A zone click from the web remote: the members in `keep_off`, which
    /// ask for a code, stay off with a notice each (spec S257).
    fn toggle_zone_from_phone(&mut self, id: &str, keep_off: &[String]);
    /// A recall from the web remote, `keep_off` as for a zone click.
    fn recall_preset_from_phone(&mut self, id: &str, keep_off: &[String]);
    fn set_equalizer(&mut self, settings: EqSettings);
    /// Replaces the saved equalizer curves; the backend keeps them as the
    /// core cleans a stored list (spec S270).
    fn set_equalizer_curves(&mut self, curves: Vec<UserCurve>);
    /// Save as Preset…: what plays now becomes preset `name`, last in the
    /// list (spec S251, S262). The UI names it ("Preset 2") when the user
    /// leaves the name empty.
    fn save_preset(&mut self, name: &str) -> Result<(), PresetError>;
    /// Renames preset `id`; a blank name keeps the old one (spec S254).
    fn rename_preset(&mut self, id: &str, name: &str);
    /// Update to Current Settings: what plays now goes into preset `id`,
    /// which keeps its ID, name and place.
    fn update_preset(&mut self, id: &str) -> Result<(), PresetError>;
    /// Deletes preset `id`; nothing that plays changes.
    fn delete_preset(&mut self, id: &str);
    /// Recalls preset `id` (spec S252, S265) and posts or clears the preset
    /// notice.
    fn recall_preset(&mut self, id: &str);
    fn dismiss_notice(&mut self, id: u64);
    /// Test helper: clears every backend notice.
    #[cfg(test)]
    fn dismiss_all_notices(&mut self);
    /// Test helper: AudioSync itself puts the master on another number, as
    /// the fold does (S502).
    #[cfg(test)]
    fn renumber_master(&mut self, _volume: f64) {}
    fn refresh_devices(&mut self);
    #[cfg(test)]
    fn set_when_source_quits(&mut self, setting: WhenSourceQuits);
    fn set_resume_after_sleep(&mut self, on: bool);
    fn set_release_when_quiet(&mut self, on: bool, minutes: u32);

    /// The fix under speaker `id`'s device-volume hint: raises its own
    /// volume in Windows to 75 % when low and unmutes it when muted
    /// (spec S197).
    fn fix_device_volume(&mut self, _id: &str) {}

    /// The reference row's System slider moved by the user: sets output
    /// `id`'s own volume in Windows to `level`, 0 to 1 (spec S197).
    /// Whether Windows took the write.
    fn set_system_volume(&mut self, _id: &str, _level: f64) -> bool {
        true
    }

    /// The PIN the user typed for the pairing with speaker `id`.
    fn submit_pin(&mut self, _id: &str, _pin: &str) {}

    /// The user cancelled the pairing with speaker `id`; it stays off.
    fn cancel_pairing(&mut self, _id: &str) {}

    /// The password the user typed for speaker `id`.
    fn submit_password(&mut self, _id: &str, _password: &str) {}

    /// The user cancelled the password prompt of speaker `id`; it is off.
    fn cancel_password(&mut self, _id: &str) {}

    /// Forgets the pairing with speaker `id`: it asks for a PIN again next
    /// time.
    fn forget_pairing(&mut self, _id: &str) {}

    /// Retry on the notice that AirPlay stopped: starts a new AirPlay
    /// sender, and the speakers that were on come back once it lists them.
    fn retry_airplay(&mut self) {}

    /// The double-audio notice's Fix It: downloads VB-CABLE and runs its
    /// setup (docs/WINDOWS_SILENT_OUTPUT_SPEC.md).
    fn add_silent_output(&mut self) {}

    /// Calibrate with Microphone on local speaker `id`'s row.
    fn start_calibration(&mut self, _id: &str) {}

    /// Cancel on the running calibration: its speaker's delay stays.
    fn cancel_calibration(&mut self) {}

    /// Calibrate All Speakers: measures every speaker that is on.
    fn start_calibrate_all(&mut self) {}

    /// "Calibrate Zone…" in zone `id`'s Options menu (spec S255): Calibrate
    /// All over the zone, every other speaker that plays silenced for the
    /// run.
    fn start_calibrate_zone(&mut self, _id: &str) {}

    /// Cancel on the running Calibrate All or Measure Again: nothing
    /// changes.
    fn cancel_calibrate_all(&mut self) {}

    /// Measure Again on the results' row `row`.
    fn measure_again(&mut self, _row: usize) {}

    /// Include Anyway (`true`) or Leave Out on the Calibrate All card's
    /// row of output `id`, an endpoint ID.
    fn include_in_calibration(&mut self, _id: &str, _included: bool) {}

    /// Apply on the results: the certain rows' delays, as one change.
    fn apply_calibrate_all(&mut self) {}

    /// Undo after Apply: every replaced delay back, in one step.
    fn undo_calibrate_all(&mut self) {}

    /// Close on the results.
    fn close_calibrate_all(&mut self) {}

    /// Moves a calibration on; the UI calls it every few tens of ms while
    /// [`CalibrationState::busy`]. Returns whether the snapshot changed.
    fn tick_calibration(&mut self) -> bool {
        false
    }

    /// Takes in what happened since the last call (devices that came or went,
    /// a source that quit, an output that failed) and says whether the
    /// snapshot may have changed. The UI calls it about twice a second.
    fn poll(&mut self) -> bool {
        false
    }

    /// Holds out at once the outputs an app that just started or resumed
    /// plays on, and hands back those it left (S470); the UI calls it when
    /// Windows reports a new audio session or one changing state.
    #[cfg_attr(any(test, not(windows)), allow(dead_code))]
    fn follow_new_sessions(&mut self) {}

    /// Stops the copy on an output that just became the default (S470); the UI
    /// calls it as soon as Windows or PipeWire reports a change of the outputs.
    #[cfg_attr(test, allow(dead_code))]
    fn stop_new_defaults_copy(&mut self) {}

    /// Starts and stops the copies a new default output asks for while the
    /// whole system streams (S470, S473); the UI calls it when Windows or
    /// PipeWire reports a change of the outputs, and again soon while it
    /// returns true.
    #[cfg_attr(test, allow(dead_code))]
    fn follow_outputs(&mut self) -> bool {
        false
    }

    /// While an input device is captured, the largest sample magnitude
    /// since the last call (1 is full scale), for the level meter; `None`
    /// for any other source and while stopped. The UI calls it every
    /// `METER_POLL_MS` while the meter shows.
    fn input_peak(&mut self) -> Option<f32> {
        None
    }

    /// While streaming captures apps or the system, the largest sample
    /// magnitude since the last call, for the Now Playing card's cover tint;
    /// `None` otherwise. The UI calls it every `METER_POLL_MS` while the art
    /// shows and moves.
    fn sound_peak(&mut self) -> Option<f32> {
        None
    }

    /// While streaming runs, the peak of the captured sound's bass, mid and
    /// treble since the last call, for the Now Playing art; `None` otherwise.
    /// The UI calls it about 30 times a second while the art shows and moves.
    fn sound_bands(&mut self) -> Option<[f32; 3]> {
        None
    }

    /// The windows' own settings as last saved: what the UI shows them with
    /// at launch.
    fn view_settings(&self) -> ViewSettings {
        ViewSettings::default()
    }

    /// Whether [`Backend::view_settings`] were replaced since the last call
    /// by a settings file read after launch (S212): the UI shows them again,
    /// as at launch, so its next save doesn't send the old ones back.
    fn take_view_restored(&mut self) -> bool {
        false
    }

    /// The windows' own settings changed; they are saved with the rest.
    fn set_view_settings(&mut self, _settings: ViewSettings) {}

    /// Saves the settings now, without waiting for the next poll: the app
    /// is about to quit. A save a busy disk still works on goes on. Returns
    /// whether no change is left unsaved.
    fn save_settings(&mut self) -> bool {
        true
    }

    /// Runs Quit's teardown now, for a process that may end before the
    /// backend drops, and then waits for the saves. Returns whether no
    /// change is left unsaved.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn shut_down(&mut self) -> bool {
        true
    }

    /// Puts Windows' default output back as Windows asks to end the
    /// session (S469).
    #[cfg_attr(not(windows), allow(dead_code))]
    fn restore_default_output(&mut self) {}
}

/// Where the main window was and how big: the position of its outer frame
/// in physical pixels, its inner size in logical pixels, both as it last
/// showed normally; and whether it was maximized (a file from before this
/// flag reads as not maximized).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WindowFrame {
    pub x: i32,
    pub y: i32,
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub maximized: bool,
}

/// Where a window's outer frame was, in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WindowPlace {
    pub x: i32,
    pub y: i32,
    /// The inner width and height in logical pixels; a file saved before
    /// the size was kept has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<(f64, f64)>,
}

/// How the main window shows when its frame is remembered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MainWindowShows {
    /// Hidden or minimized: nothing to learn from it.
    Not,
    /// Shown normally, with this frame.
    Normal(WindowFrame),
    /// Maximized; the frame it covers now.
    Maximized(WindowFrame),
}

/// The main window frame to keep, given how the window `shows` and the frame
/// kept so far (`saved`): a normal window's own frame; for a maximized one,
/// the last normal frame marked maximized (or, with none yet, the maximized
/// frame itself); for a hidden or minimized one, what was kept.
pub fn frame_to_keep(shows: MainWindowShows, saved: Option<WindowFrame>) -> Option<WindowFrame> {
    match shows {
        MainWindowShows::Not => saved,
        MainWindowShows::Normal(frame) => Some(WindowFrame {
            maximized: false,
            ..frame
        }),
        MainWindowShows::Maximized(frame) => Some(WindowFrame {
            maximized: true,
            ..saved.unwrap_or(frame)
        }),
    }
}

/// What the windows themselves keep across restarts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewSettings {
    /// Settings > Show Virtual Devices.
    pub show_virtual_devices: bool,
    /// The main window's Presets list is open (spec S259).
    pub presets_list_open: bool,
    /// Settings > Appearance.
    pub appearance: Appearance,
    /// The main window's place and size, once it has been shown.
    pub window: Option<WindowFrame>,
    /// The Guide's place, once it has been shown.
    pub guide: Option<WindowPlace>,
    /// Web Remote.
    pub remote: crate::remote::RemoteSettings,
    /// Settings > Check for Updates Automatically.
    pub check_updates_automatically: bool,
    /// The last update check that read the appcast, Unix seconds.
    pub last_update_check: Option<u64>,
    pub update_record: Option<UpdateRecord>,
}

/// Clamps a typed or stepped offset to what the sync controls accept, in
/// whole milliseconds.
pub fn clamp_delay_ms(ms: f64) -> f64 {
    if ms.is_nan() {
        0.0
    } else {
        ms.clamp(MIN_DELAY_MS, MAX_DELAY_MS).round()
    }
}

/// Parses what the user typed in a milliseconds field ("120", "+120",
/// "−250", "-250", "120,5"), rounded to whole milliseconds; `None` while it
/// isn't a number yet.
pub fn parse_ms(text: &str) -> Option<f64> {
    let value: f64 = text
        .trim()
        .replace(',', ".")
        .replace('\u{2212}', "-")
        .parse()
        .ok()?;
    value.is_finite().then(|| value.round())
}

/// Parses what the user typed in an offset field, clamped to what the sync
/// controls accept; `None` while it isn't a number yet.
pub fn parse_delay_ms(text: &str) -> Option<f64> {
    parse_ms(text).map(clamp_delay_ms)
}

/// The text a delay field takes from a keystroke or a paste: digits after one
/// leading "+" or "−" (or hyphen-minus). Anything else is blocked whole, so a
/// paste of "1,5" can't leave "15" behind.
pub fn delay_field_text(typed: &str) -> Option<&str> {
    let digits = typed.strip_prefix(['+', '-', '\u{2212}']).unwrap_or(typed);
    digits.bytes().all(|b| b.is_ascii_digit()).then_some(typed)
}

/// While a test holds it, the check of a host under `.held` waits.
#[cfg(test)]
pub static MOCK_CAST_HOLD: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A host under `.invalid` (RFC 6761) stands for one nothing answers.
#[cfg(any(test, feature = "mock-backend"))]
fn mock_cast_answers(address: &crate::audio::cast_address::CastAddress) -> bool {
    #[cfg(test)]
    if address.host().ends_with(".held") {
        drop(MOCK_CAST_HOLD.lock());
    }
    !address.host().ends_with(".invalid")
}

/// The subject of the example data's preset notice.
#[cfg(any(test, feature = "mock-backend"))]
const PRESETS: &str = "Presets";

/// What the Presets card shows for `AUDIOSYNC_PREVIEW_PRESETS`.
#[cfg(any(test, feature = "mock-backend"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetsPreview {
    /// `list`: three presets, the first one current.
    List,
    /// `left-off`: a recall that left a hidden speaker and one not found
    /// off, with its notice.
    LeftOff,
    /// `empty`: no preset yet.
    Empty,
}

#[cfg(any(test, feature = "mock-backend"))]
impl PresetsPreview {
    /// The preview a value of `AUDIOSYNC_PREVIEW_PRESETS` asks for.
    pub fn from_value(value: &str) -> Option<Self> {
        match value {
            "list" => Some(PresetsPreview::List),
            "left-off" => Some(PresetsPreview::LeftOff),
            "empty" => Some(PresetsPreview::Empty),
            _ => None,
        }
    }
}

/// Example data for UI work and tests: no device is opened, nothing plays.
#[cfg(any(test, feature = "mock-backend"))]
pub struct MockBackend {
    state: AppState,
    next_id: u64,
    last_preset_id: u64,
    view: ViewSettings,
    /// The rows of the hidden speakers, to list them again as they were.
    hidden_rows: Vec<Speaker>,
    presets: Vec<Preset>,
    /// As the adapter's.
    chosen_preset: std::cell::RefCell<Option<String>>,
    /// The preset the preset notice is about.
    preset_notice: Option<String>,
    /// Each play-pause of the now-playing card: its app and whether it
    /// showed playing.
    pub play_pauses: std::rc::Rc<std::cell::RefCell<Vec<(String, bool)>>>,
    /// Each AirPlay delay applied, as asked.
    pub airplay_delays: std::rc::Rc<std::cell::RefCell<Vec<f64>>>,
    /// Calibrate All's left-out list, read at each snapshot.
    pub left_out: std::rc::Rc<std::cell::RefCell<Vec<LeftOutRow>>>,
    /// Calibrate All's phase while `Some`, read at each snapshot.
    pub calibrate_all_phase: std::rc::Rc<std::cell::RefCell<Option<AllPhase>>>,
    /// Each Include Anyway (true) or Leave Out, by output ID.
    pub includes: std::rc::Rc<std::cell::RefCell<Vec<(String, bool)>>>,
    /// Each volume slider hold (true) or release (false), by speaker key.
    pub volume_editing: std::rc::Rc<std::cell::RefCell<Vec<(String, bool)>>>,
    /// Writes to an output's own volume fail, as on a device that refuses
    /// them.
    pub refuses_system_volume: bool,
    /// Window settings the next poll takes in, as a settings file read
    /// after launch brings them.
    pub late_view: std::rc::Rc<std::cell::RefCell<Option<ViewSettings>>>,
    /// The window settings each save found.
    pub saved_views: std::rc::Rc<std::cell::RefCell<Vec<ViewSettings>>>,
    /// While `Some`, an input device is captured, and it counts the level
    /// meter's reads of its peak.
    pub input_peak_reads: std::rc::Rc<std::cell::Cell<Option<u32>>>,
    /// What each read of the captured sound's bands gets.
    pub sound_bands: std::rc::Rc<std::cell::Cell<Option<[f32; 3]>>>,
    /// What each read of the captured sound's peak gets.
    pub sound_peak: std::rc::Rc<std::cell::Cell<Option<f32>>>,
    /// How many times Refresh Devices ran.
    pub refreshes: std::rc::Rc<std::cell::Cell<u32>>,
    /// Runs at each save, to look at the app as the save happens.
    pub on_save: std::rc::Rc<std::cell::OnceCell<Box<dyn Fn()>>>,
    view_restored: bool,
    /// The speaker that asks for its password once it is turned on.
    password_on: Option<String>,
}

#[cfg(any(test, feature = "mock-backend"))]
impl Default for MockBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, feature = "mock-backend"))]
impl MockBackend {
    /// [`capture_preset`] with the example's members kept: their IDs are no
    /// speaker keys, so the core's clean-up would drop them all.
    fn capture_preset(&self, id: &str, name: &str) -> Result<Preset, PresetError> {
        let state = self.snapshot();
        let mut preset = capture_preset(id, name, &state).ok_or(PresetError::NoSpeakerOn)?;
        preset.members = speakers_on_now(&state)
            .into_iter()
            .map(|speaker| policy_presets::PresetMember {
                key: speaker.key,
                volume: speaker.volume,
            })
            .collect();
        Ok(preset)
    }

    pub fn new() -> Self {
        let source = |id: &str, name: &str, kind| Source {
            id: id.into(),
            name: name.into(),
            kind,
            channels: 0,
            apps: Vec::new(),
            unplugged: false,
        };
        let speaker = |id: &str, name: &str, kind, enabled, delay_ms| Speaker {
            id: id.into(),
            name: name.into(),
            system_name: name.into(),
            kind,
            enabled,
            volume: volume::DEFAULT_LOCAL_POSITION,
            delay_ms,
            auto_connect: false,
            availability: Availability::Open,
            paired: false,
            holds_password: false,
            holds_credentials: false,
            code_every_time: false,
            standby: false,
            refused_for_code: false,
            own_volume: None,
            device_volume: None,
            system_volume: None,
            waiting: None,
            cast: None,
            group: None,
            product: ProductKind::Unknown,
            mic_left_out: None,
            in_target: None,
        };
        let mut speakers = vec![
            // The reference: no delay of its own.
            speaker(
                "local:speakers",
                "Speakers",
                SpeakerKind::BuiltIn,
                true,
                None,
            ),
            speaker(
                "local:headphones",
                "Headphones",
                SpeakerKind::Headphones,
                false,
                Some(0.0),
            ),
            speaker(
                "airplay:kitchen",
                "Kitchen",
                SpeakerKind::AirPlay,
                true,
                None,
            ),
            speaker(
                "airplay:living",
                "Living Room",
                SpeakerKind::AirPlay,
                false,
                None,
            ),
            speaker(
                "local:desk",
                "Desk Speaker",
                SpeakerKind::Usb,
                false,
                Some(120.0),
            ),
            speaker(
                "local:bt",
                "Headset",
                SpeakerKind::Bluetooth,
                false,
                Some(-250.0),
            ),
            speaker(
                "airplay:bedroom",
                "Bedroom",
                SpeakerKind::AirPlay,
                false,
                None,
            ),
        ];
        speakers[3].availability = Availability::NeedsCode;
        speakers[2].auto_connect = true;
        // The PC's speakers left at 13 % in Windows.
        speakers[0].device_volume = Some(Hint::Low { percent: 13 });
        speakers[0].system_volume = Some(DeviceVolume {
            volume: Some(0.13),
            muted: Some(false),
        });
        let state = AppState {
            running: false,
            no_speaker_on: false,
            sources: vec![
                source("system", "All System Audio", SourceKind::System),
                source("app:player", "Music Player", SourceKind::App),
                source("app:browser", "Web Browser", SourceKind::App),
                Source {
                    channels: 5,
                    ..source("input:line", "Line In", SourceKind::Input)
                },
            ],
            source_id: "system".into(),
            input_pair: 0,
            mix_apps: vec![
                MixApp {
                    id: "player.exe".into(),
                    name: "Music Player".into(),
                    checked: false,
                    running: true,
                },
                MixApp {
                    id: "browser.exe".into(),
                    name: "Web Browser".into(),
                    checked: false,
                    running: true,
                },
            ],
            mix_all_except: false,
            master_volume: volume::DEFAULT_MASTER_POSITION,
            master: MasterView::default(),
            master_unmute: None,
            speakers,
            hidden: Vec::new(),
            zones: Vec::new(),
            absent: Vec::new(),
            equalizer: EqSettings::default(),
            equalizer_curves: Vec::new(),
            presets: Vec::new(),
            current_preset: None,
            picked_preset: None,
            notices: Vec::new(),
            pin_prompt: None,
            password_prompt: None,
            reference_name: Some("Speakers".into()),
            airplay_delay_ms: Some(1750.0),
            airplay_extra_ms: 0.0,
            airplay_none_found: false,
            airplay_searching: false,
            when_source_quits: WhenSourceQuits::Stop,
            resume_after_sleep: false,
            release_when_quiet: false,
            release_minutes: audiosync_core::policy::on_demand::DEFAULT_RELEASE_MINUTES,
            cast_list: CastList::Quiet,
            cast_by_address: true,
            cast_on: false,
            calibration: CalibrationState::default(),
            calibrate_all: CalibrateAllState::default(),
        };
        MockBackend {
            state,
            next_id: 1,
            last_preset_id: 0,
            view: ViewSettings::default(),
            hidden_rows: Vec::new(),
            presets: Vec::new(),
            chosen_preset: std::cell::RefCell::default(),
            preset_notice: None,
            play_pauses: std::rc::Rc::default(),
            airplay_delays: std::rc::Rc::default(),
            left_out: std::rc::Rc::default(),
            calibrate_all_phase: std::rc::Rc::default(),
            includes: std::rc::Rc::default(),
            volume_editing: std::rc::Rc::default(),
            refuses_system_volume: false,
            late_view: std::rc::Rc::default(),
            saved_views: std::rc::Rc::default(),
            input_peak_reads: std::rc::Rc::default(),
            sound_bands: std::rc::Rc::default(),
            sound_peak: std::rc::Rc::default(),
            refreshes: std::rc::Rc::default(),
            on_save: std::rc::Rc::default(),
            view_restored: false,
            password_on: None,
        }
    }

    /// Posts a notice about `subject`, replacing an older one about it.
    pub fn post(&mut self, subject: &str, message: NoticeMessage, time: &str) {
        self.state.notices.retain(|n| n.subject != subject);
        self.state.notices.insert(
            0,
            Notice {
                id: self.next_id,
                subject: subject.into(),
                message,
                time: time.into(),
                post: 0,
            },
        );
        self.next_id += 1;
        self.state.notices.truncate(NOTICE_CAPACITY);
    }

    /// Adds a speaker the example data lacks, such as a virtual output.
    #[cfg(test)]
    pub fn add_speaker(&mut self, speaker: Speaker) {
        self.state.speakers.push(speaker);
    }

    /// Has the speaker `id` ask for its password; `wrong`: it turned the
    /// last one down.
    #[cfg(test)]
    pub fn ask_password(&mut self, id: &str, wrong: bool) {
        let name = self
            .speaker_mut(id)
            .map(|s| s.name.clone())
            .unwrap_or_default();
        self.state.password_prompt = Some(PasswordPrompt {
            speaker_id: id.into(),
            name,
            wrong,
        });
    }

    /// Has the speaker `id` ask for its password when it is turned on, as a
    /// speaker with a password does in the adapter.
    #[cfg(test)]
    pub fn ask_password_when_on(&mut self, id: &str) {
        self.password_on = Some(id.into());
    }

    /// The computer's own volume as the master (S493), `silent` for a reason
    /// or not, and the output it belongs to.
    #[cfg(test)]
    pub fn set_system_master(&mut self, output: Option<&str>, silence: MasterSilence) {
        self.state.master = MasterView {
            system: output.is_some(),
            output: output.map(str::to_owned),
            silence,
            ..MasterView::default()
        };
    }

    /// AudioSync's own master (S505) over the default output `output`.
    #[cfg(test)]
    pub fn set_own_master(&mut self, output: &str) {
        self.state.master = MasterView {
            own: Some(output.to_owned()),
            ..MasterView::default()
        };
    }

    /// How far under their rows the other speakers play under that master.
    #[cfg(test)]
    pub fn set_others_under_db(&mut self, db: i32) {
        self.state.master.others_under_db = Some(db);
    }

    /// AirPlay discovery has found nothing for a while: Connected Speakers
    /// shows its note.
    #[cfg(test)]
    pub fn set_airplay_none_found(&mut self, on: bool) {
        self.state.airplay_none_found = on;
    }

    /// AirPlay discovery runs and has listed no speaker yet.
    #[cfg(test)]
    pub fn set_airplay_searching(&mut self, on: bool) {
        self.state.airplay_searching = on;
    }

    /// How the Google Cast search goes while it lists no speaker.
    #[cfg(test)]
    pub fn set_cast_list(&mut self, list: CastList) {
        self.state.cast_list = list;
    }

    /// Streaming is on with every speaker off.
    #[cfg(test)]
    pub fn set_no_speaker_on(&mut self, on: bool) {
        self.state.no_speaker_on = on;
    }

    /// Speaker `id` asks for a code each time it connects.
    #[cfg(test)]
    pub fn set_code_every_time(&mut self, id: &str) {
        if let Some(speaker) = self.speaker_mut(id) {
            speaker.code_every_time = true;
        }
    }

    /// Keeps only the example speakers `keep` accepts, and the zones.
    #[cfg(test)]
    pub fn retain_speakers(&mut self, keep: impl Fn(&Speaker) -> bool) {
        self.state.speakers.retain(keep);
    }

    /// Makes the example input the source, unplugged, last seen as `name`.
    #[cfg(test)]
    pub fn unplug_chosen_input(&mut self, name: &str) {
        self.state.source_id = "input:line".into();
        if let Some(input) = self.state.sources.iter_mut().find(|s| s.id == "input:line") {
            input.name = name.into();
            input.unplugged = true;
        }
    }

    /// Names source `id` `name`.
    #[cfg(test)]
    pub fn rename_source(&mut self, id: &str, name: &str) {
        if let Some(source) = self.state.sources.iter_mut().find(|s| s.id == id) {
            source.name = name.into();
        }
    }

    /// Adds preset `id` of the speakers `members` at the master and the
    /// curve now, with no own volumes.
    pub fn add_preset(&mut self, id: &str, name: &str, members: &[&str]) {
        self.presets.push(Preset {
            id: id.to_owned(),
            name: name.to_owned(),
            members: members
                .iter()
                .map(|key| policy_presets::PresetMember {
                    key: (*key).to_owned(),
                    volume: None,
                })
                .collect(),
            zones: Vec::new(),
            master: Some(self.state.master_volume),
            gains_db: self.state.equalizer.gains_db,
        });
    }

    /// Adds a zone of the speakers `members`, which leave any other zone.
    #[cfg(test)]
    pub fn add_zone(&mut self, id: &str, name: &str, members: &[&str]) {
        self.zones_mut(|zones| add_zone(zones, id, name, members));
    }

    /// The example data with zones, for `AUDIOSYNC_PREVIEW_ZONES`: Living
    /// Room holds a waiting speaker, a stereo pair, a Google Cast speaker
    /// kept off while Porch plays, a hidden one (not counted) and one not
    /// found yet; Upstairs a speaker
    /// that plays as part of the pair; Office is empty. Streaming is on, and
    /// the notice of groups that became zones shows.
    pub fn zones_preview() -> Self {
        let mut mock = MockBackend::new();
        let state = &mut mock.state;
        state.running = true;
        let template = state.speakers[2].clone();
        let pair = Speaker {
            id: "airplay:pair".into(),
            name: "Living Room Pair".into(),
            system_name: "Living Room Pair".into(),
            kind: SpeakerKind::AirPlay2,
            enabled: true,
            auto_connect: false,
            group: Some(crate::audio::backend::AirPlayGroup {
                kind: crate::audio::backend::AirPlayGroupKind::StereoPair,
                members: vec!["Left".into(), "Right".into()],
                member_ids: Vec::new(),
                missing: Vec::new(),
                missing_ids: Vec::new(),
                incomplete: false,
            }),
            ..template.clone()
        };
        let left = Speaker {
            id: "airplay:left".into(),
            name: "Left".into(),
            system_name: "Left".into(),
            enabled: false,
            auto_connect: false,
            in_target: Some(InTarget {
                id: pair.id.clone(),
                name: pair.name.clone(),
            }),
            ..template.clone()
        };
        let attic = Speaker {
            id: "cc:attic".into(),
            name: "Attic".into(),
            system_name: "Attic".into(),
            kind: SpeakerKind::Cast,
            enabled: false,
            auto_connect: false,
            delay_ms: Some(0.0),
            cast: Some(CastRow {
                state: CastState::Idle,
                muted: false,
                volume_fixed: false,
                volume_step: 1.0,
                group: None,
                added_by_address: false,
                offline: false,
                taken_over: false,
            }),
            ..template
        };
        let porch = Speaker {
            id: "cc:porch".into(),
            name: "Porch".into(),
            system_name: "Porch".into(),
            enabled: true,
            ..attic.clone()
        };
        state.speakers.extend([pair, left, attic, porch]);
        if let Some(kitchen) = state
            .speakers
            .iter_mut()
            .find(|s| s.id == "airplay:kitchen")
        {
            kitchen.waiting = Some(Waiting::Reconnecting);
        }
        state.hidden.push(HiddenSpeaker {
            id: "airplay:den".into(),
            name: "Den".into(),
            kind_text: "AirPlay".into(),
            present: None,
        });
        state.absent.push(AbsentMember {
            id: "airplay:theater:4C2D".into(),
            name: "Home Theater".into(),
            kind: SpeakerKind::AirPlay2,
            product: ProductKind::SetTop,
            needs_airplay2: false,
            in_target: None,
        });
        state.notices.push(Notice {
            id: 1,
            subject: "Zones".into(),
            message: NoticeMessage::GroupsBecameZones,
            time: "09.40".into(),
            post: 0,
        });
        mock.next_id = 2;
        mock.zones_mut(|zones| {
            add_zone(
                zones,
                "zone:living",
                "Living Room",
                &[
                    "airplay:kitchen",
                    "airplay:pair",
                    "cc:attic",
                    "local:desk",
                    "airplay:den",
                    "airplay:theater:4C2D",
                ],
            );
            add_zone(
                zones,
                "zone:upstairs",
                "Upstairs",
                &["airplay:bedroom", "airplay:left"],
            );
            add_zone(zones, "zone:office", "Office", &[]);
        });
        mock
    }

    /// The example data with presets, for `AUDIOSYNC_PREVIEW_PRESETS`:
    /// Evening plays now, Movie Night and Whole House don't. For
    /// [`PresetsPreview::LeftOff`], Whole House was recalled with Den hidden
    /// and Patio, the Outdoors zone's only member, not found.
    pub fn presets_preview(which: PresetsPreview) -> Self {
        let mut mock = MockBackend::new();
        if which == PresetsPreview::Empty {
            return mock;
        }
        mock.state.running = true;
        mock.save_preset("Evening")
            .expect("the example has speakers on");
        mock.add_preset(
            "preset:2",
            "Movie Night",
            &["local:speakers", "airplay:living"],
        );
        mock.add_preset(
            "preset:3",
            "Whole House",
            &[
                "airplay:kitchen",
                "airplay:bedroom",
                "local:desk",
                "airplay:den",
                "airplay:patio",
            ],
        );
        if which == PresetsPreview::LeftOff {
            mock.state.hidden.push(HiddenSpeaker {
                id: "airplay:den".into(),
                name: "Den".into(),
                kind_text: "AirPlay".into(),
                present: None,
            });
            mock.state.absent.push(AbsentMember {
                id: "airplay:patio".into(),
                name: "Patio".into(),
                kind: SpeakerKind::AirPlay,
                product: ProductKind::Unknown,
                needs_airplay2: false,
                in_target: None,
            });
            mock.zones_mut(|zones| {
                add_zone(zones, "zone:outdoors", "Outdoors", &["airplay:patio"])
            });
            mock.recall_preset("preset:3");
        }
        mock
    }

    fn speaker_mut(&mut self, id: &str) -> Option<&mut Speaker> {
        self.state.speakers.iter_mut().find(|s| s.id == id)
    }

    /// Changes the zones through the core's rules (S245).
    fn zones_mut<R>(&mut self, change: impl FnOnce(&mut Zones) -> R) -> R {
        let mut zones = Zones::from_stored(std::mem::take(&mut self.state.zones));
        let changed = change(&mut zones);
        self.state.zones = zones.into_list();
        changed
    }

    fn next_zone_id(&mut self) -> String {
        let id = format!("zone:{}", self.next_id);
        self.next_id += 1;
        id
    }
}

/// Adds zone `id` with the speakers `members`, which leave any other zone.
#[cfg(any(test, feature = "mock-backend"))]
fn add_zone(zones: &mut Zones, id: &str, name: &str, members: &[&str]) {
    zones.new_zone(id, name, |n| format!("Zone {n}"));
    for member in members {
        zones.move_speaker(member, id);
    }
}

#[cfg(any(test, feature = "mock-backend"))]
impl Backend for MockBackend {
    fn poll(&mut self) -> bool {
        let Some(view) = self.late_view.borrow_mut().take() else {
            return false;
        };
        self.view = view;
        self.view_restored = true;
        true
    }

    fn input_peak(&mut self) -> Option<f32> {
        let reads = self.input_peak_reads.get()?;
        self.input_peak_reads.set(Some(reads + 1));
        Some(0.5)
    }

    fn sound_peak(&mut self) -> Option<f32> {
        self.sound_peak.get()
    }

    fn sound_bands(&mut self) -> Option<[f32; 3]> {
        self.sound_bands.get()
    }

    fn take_view_restored(&mut self) -> bool {
        std::mem::take(&mut self.view_restored)
    }

    fn play_pause_pressed(&mut self, app: &str, playing: bool) {
        self.play_pauses
            .borrow_mut()
            .push((app.to_owned(), playing));
    }

    fn snapshot(&self) -> AppState {
        let mut state = self.state.clone();
        state.cast_on = state
            .speakers
            .iter()
            .any(|speaker| speaker.kind == SpeakerKind::Cast && speaker.enabled);
        let mut chosen = self.chosen_preset.borrow_mut();
        show_presets(&mut state, &self.presets, &Default::default(), &mut chosen);
        state.calibrate_all.left_out = self.left_out.borrow().clone();
        // The list shows only in the sheet, so a listed output opens it.
        state.calibrate_all.shown = !state.calibrate_all.left_out.is_empty();
        if let Some(phase) = self.calibrate_all_phase.borrow().clone() {
            state.calibrate_all.phase = phase;
        }
        state
    }

    fn view_settings(&self) -> ViewSettings {
        self.view.clone()
    }

    fn set_view_settings(&mut self, settings: ViewSettings) {
        self.view = settings;
    }

    fn save_settings(&mut self) -> bool {
        if let Some(look) = self.on_save.get() {
            look();
        }
        self.saved_views.borrow_mut().push(self.view.clone());
        true
    }

    fn set_running(&mut self, on: bool) {
        self.state.running = on;
    }

    fn select_source(&mut self, id: &str) {
        if self.state.sources.iter().any(|s| s.id == id) {
            self.state.source_id = id.into();
            self.state.input_pair = 0;
        }
    }

    fn select_input_pair(&mut self, pair: u16) {
        let chosen = self
            .state
            .sources
            .iter()
            .find(|source| source.id == self.state.source_id);
        if chosen.is_some_and(|source| source.kind == SourceKind::Input) {
            self.state.input_pair = pair;
        }
    }

    fn select_mix(&mut self, executables: &[String]) {
        for app in &mut self.state.mix_apps {
            app.checked = executables.contains(&app.id);
        }
    }

    fn toggle_mix_app(&mut self, executable: &str) {
        if let Some(app) = self
            .state
            .mix_apps
            .iter_mut()
            .find(|app| app.id == executable)
        {
            app.checked = !app.checked;
        }
        let checked: Vec<&str> = self
            .state
            .mix_apps
            .iter()
            .filter(|app| app.checked)
            .map(|app| app.id.as_str())
            .collect();
        // Two apps make a mix, as the real backend's source key shows it.
        self.state.source_id = if checked.len() > 1 {
            format!("mix:only:{}", checked.join(","))
        } else {
            "system".into()
        };
    }

    fn set_mix_all_except(&mut self, on: bool) {
        self.state.mix_all_except = on;
    }

    #[cfg(test)]
    fn set_when_source_quits(&mut self, setting: WhenSourceQuits) {
        self.state.when_source_quits = setting;
    }

    fn set_resume_after_sleep(&mut self, on: bool) {
        self.state.resume_after_sleep = on;
    }

    fn set_release_when_quiet(&mut self, on: bool, minutes: u32) {
        self.state.release_when_quiet = on;
        self.state.release_minutes = minutes;
    }

    fn set_master_volume(&mut self, position: f64) {
        self.state.master_volume = volume::clamp_position(position);
    }

    fn mute_master(&mut self, muted: bool) {
        // Like the controller, with no level of the system's known.
        if !muted && self.state.master.silence == MasterSilence::Zero {
            self.state.master_volume =
                audiosync_core::policy::master_mute::system_unmute_to(None, None);
        }
        self.state.master.silence = if muted {
            MasterSilence::Muted
        } else {
            MasterSilence::None
        };
    }

    fn keep_master_unmute(&mut self, level: f64) {
        self.state.master_unmute = Some(level);
    }

    fn set_speaker_enabled(&mut self, id: &str, on: bool) {
        if let Some(speaker) = self.speaker_mut(id) {
            speaker.enabled = on;
        }
        // Like the adapter: an unpaired speaker that asks for a code prompts for it.
        if let Some(speaker) = self.state.speaker(id).filter(|speaker| {
            on && speaker.availability == Availability::NeedsCode && !speaker.paired
        }) {
            self.state.pin_prompt = Some(PinPrompt {
                speaker_id: speaker.id.clone(),
                name: speaker.name.clone(),
                phase: PinPhase::Ready,
                wrong_pin: false,
            });
        }
        if let Some(speaker) = self
            .state
            .speaker(id)
            .filter(|_| on && self.password_on.as_deref() == Some(id))
        {
            self.state.password_prompt = Some(PasswordPrompt {
                speaker_id: speaker.id.clone(),
                name: speaker.name.clone(),
                wrong: false,
            });
        }
        // Like the Mac: turning a speaker on starts streaming.
        if on {
            self.state.running = true;
        }
    }

    fn set_speaker_volume(&mut self, id: &str, position: f64) {
        if let Some(speaker) = self.speaker_mut(id) {
            speaker.volume = volume::clamp_position(position);
        }
    }

    fn set_speaker_volume_editing(&mut self, id: &str, on: bool) {
        self.volume_editing.borrow_mut().push((id.to_owned(), on));
    }

    fn set_speaker_delay(&mut self, id: &str, ms: f64) {
        if let Some(speaker) = self.speaker_mut(id)
            && speaker.delay_ms.is_some()
        {
            speaker.delay_ms = Some(clamp_delay_ms(ms));
        }
    }

    fn include_in_calibration(&mut self, id: &str, included: bool) {
        self.includes.borrow_mut().push((id.to_owned(), included));
    }

    fn set_airplay_delay(&mut self, ms: f64) {
        self.airplay_delays.borrow_mut().push(ms);
        if !ms.is_nan() && self.state.airplay_delay_ms.is_some() {
            self.state.airplay_extra_ms = ms.clamp(MIN_DELAY_MS, MAX_DELAY_MS).round();
        }
    }

    fn set_auto_connect(&mut self, id: &str, on: bool) {
        if let Some(speaker) = self.speaker_mut(id) {
            speaker.auto_connect = on;
        }
    }

    fn rename_speaker(&mut self, id: &str, name: &str) {
        if let Some(speaker) = self.speaker_mut(id) {
            speaker.name = speaker_names::shown_after(name, &speaker.system_name);
        }
    }

    fn hide_speaker(&mut self, id: &str, kind: &str) {
        let Some(index) = self.state.speakers.iter().position(|s| s.id == id) else {
            return;
        };
        if self.state.speakers[index].is_reference() {
            return;
        }
        let mut row = self.state.speakers.remove(index);
        row.enabled = false;
        self.state.hidden.push(HiddenSpeaker {
            id: row.id.clone(),
            name: row.name.clone(),
            kind_text: kind.to_owned(),
            present: Some(row.kind),
        });
        self.hidden_rows.push(row);
    }

    fn unhide_speaker(&mut self, id: &str) {
        self.state.hidden.retain(|hidden| hidden.id != id);
        if let Some(index) = self.hidden_rows.iter().position(|s| s.id == id) {
            let row = self.hidden_rows.remove(index);
            self.state.speakers.push(row);
        }
    }

    fn toggle_zone(&mut self, id: &str) {
        self.toggle_zone_from_phone(id, &[]);
    }

    fn toggle_zone_from_phone(&mut self, id: &str, keep_off: &[String]) {
        let Some(zone) = self.state.zones.iter().find(|z| z.id == id).cloned() else {
            return;
        };
        let plan = self.state.zone_plan(&zone, self.state.running, keep_off);
        let turn_on = match plan.action {
            ClickAction::Nothing => return,
            ClickAction::TurnOn { .. } => true,
            ClickAction::TurnOff => false,
        };
        let members: Vec<String> = self
            .state
            .zone_members(&zone)
            .map(|s| s.id.clone())
            .collect();
        for (member, step) in members.iter().zip(&plan.steps) {
            let on = match step {
                zones::Step::On | zones::Step::Waiting => true,
                zones::Step::Off | zones::Step::CastLeftOff(_) => false,
                _ => continue,
            };
            if let Some(speaker) = self.speaker_mut(member) {
                speaker.enabled = on;
            }
        }
        if turn_on {
            self.state.running = true;
        }
    }

    fn new_zone(&mut self, name: &str) -> Result<(), ZoneError> {
        let members = self.state.on_in_order();
        if members.is_empty() {
            return Err(ZoneError::NoActiveSpeakers);
        }
        let id = self.next_zone_id();
        let members: Vec<&str> = members.iter().map(String::as_str).collect();
        self.zones_mut(|zones| add_zone(zones, &id, name, &members));
        Ok(())
    }

    fn new_zone_with(&mut self, speaker_id: &str, name: &str) {
        let id = self.next_zone_id();
        self.zones_mut(|zones| add_zone(zones, &id, name, &[speaker_id]));
    }

    fn rename_zone(&mut self, id: &str, name: &str) {
        let name = speaker_names::normalized(name);
        self.zones_mut(|zones| zones.rename(id, &name));
    }

    fn delete_zone(&mut self, id: &str) {
        self.zones_mut(|zones| zones.delete(id));
    }

    fn move_to_zone(&mut self, speaker_id: &str, zone_id: &str) {
        self.zones_mut(|zones| zones.move_speaker(speaker_id, zone_id));
    }

    fn remove_from_zone(&mut self, speaker_id: &str) {
        self.zones_mut(|zones| zones.remove_speaker(speaker_id));
    }

    fn set_zone_volume(&mut self, id: &str, volume: f64) {
        self.zones_mut(|zones| zones.set_volume(id, volume));
    }

    /// A zone run holds the outputs as soon as it starts.
    fn start_calibrate_zone(&mut self, id: &str) {
        if self.state.zones.iter().any(|zone| zone.id == id) {
            self.state.calibration.busy = true;
            self.state.calibrate_all.phase = AllPhase::Running(AllProgress::Preparing);
        }
    }

    fn use_target_instead(&mut self, speaker_id: &str) {
        let state = self.state.clone();
        let Some(target) = state.member_target(speaker_id) else {
            return;
        };
        self.zones_mut(|zones| {
            use_target_instead(zones, speaker_id, &target.id, |key| {
                state.member_target(key) == Some(target)
            });
        });
    }

    fn check_cast_address(&mut self, text: &str) -> Result<CastAddressCheck, CastAddressError> {
        let address = crate::audio::cast_address::CastAddress::parse(text)
            .ok_or(CastAddressError::Invalid)?;
        Ok(CastAddressCheck {
            address,
            answers: mock_cast_answers,
        })
    }

    fn add_checked_cast_address(
        &mut self,
        address: crate::audio::cast_address::CastAddress,
        answered: bool,
    ) -> Result<(), CastAddressError> {
        if !answered {
            return Err(CastAddressError::NotFound);
        }
        let id = format!("cc:{}", address.text());
        if self.state.speaker(&id).is_none() {
            self.state.speakers.push(Speaker {
                id,
                name: address.text(),
                system_name: address.text(),
                kind: SpeakerKind::Cast,
                enabled: false,
                volume: 100.0,
                delay_ms: Some(0.0),
                auto_connect: false,
                availability: Availability::Open,
                paired: false,
                holds_password: false,
                holds_credentials: false,
                code_every_time: false,
                standby: false,
                refused_for_code: false,
                own_volume: None,
                device_volume: None,
                system_volume: None,
                waiting: None,
                cast: Some(CastRow {
                    state: CastState::Idle,
                    muted: false,
                    volume_fixed: false,
                    volume_step: 1.0,
                    group: None,
                    added_by_address: true,
                    offline: false,
                    taken_over: false,
                }),
                group: None,
                product: ProductKind::Unknown,
                mic_left_out: None,
                in_target: None,
            });
        }
        Ok(())
    }

    fn remove_cast_address(&mut self, id: &str) {
        self.state.speakers.retain(|speaker| {
            speaker.id != id
                || !speaker
                    .cast
                    .as_ref()
                    .is_some_and(|cast| cast.added_by_address)
        });
    }

    fn set_equalizer(&mut self, settings: EqSettings) {
        self.state.equalizer = settings.quantized();
    }

    fn save_preset(&mut self, name: &str) -> Result<(), PresetError> {
        if self.presets.len() >= MAX_PRESETS {
            return Err(PresetError::Full);
        }
        let ids = self.presets.iter().map(|preset| preset.id.as_str());
        let n = next_id("preset:", ids, self.last_preset_id);
        let preset = self.capture_preset(&format!("preset:{n}"), name)?;
        self.last_preset_id = n;
        self.state.picked_preset = Some(preset.id.clone());
        self.chosen_preset.replace(self.state.picked_preset.clone());
        self.presets.push(preset);
        Ok(())
    }

    fn rename_preset(&mut self, id: &str, name: &str) {
        let Some(preset) = self.presets.iter_mut().find(|preset| preset.id == id) else {
            return;
        };
        preset.name = policy_presets::renamed_preset(&preset.name, name);
        let name = preset.name.clone();
        if self.preset_notice.as_deref() == Some(id)
            && let Some(notice) = self.state.notices.iter_mut().find(|n| n.subject == PRESETS)
            && let NoticeMessage::PresetLeftOff { preset, .. } = &mut notice.message
        {
            *preset = name;
        }
    }

    fn update_preset(&mut self, id: &str) -> Result<(), PresetError> {
        let Some(index) = self.presets.iter().position(|preset| preset.id == id) else {
            return Ok(());
        };
        let name = self.presets[index].name.clone();
        self.presets[index] = self.capture_preset(id, &name)?;
        self.state.picked_preset = Some(id.to_owned());
        self.chosen_preset.replace(self.state.picked_preset.clone());
        Ok(())
    }

    fn delete_preset(&mut self, id: &str) {
        self.presets.retain(|preset| preset.id != id);
        if self.state.picked_preset.as_deref() == Some(id) {
            self.state.picked_preset = None;
        }
        if self.preset_notice.as_deref() == Some(id) {
            self.state.notices.retain(|n| n.subject != PRESETS);
            self.preset_notice = None;
        }
    }

    fn recall_preset(&mut self, id: &str) {
        self.recall_preset_from_phone(id, &[]);
    }

    fn recall_preset_from_phone(&mut self, id: &str, keep_off: &[String]) {
        let Some(preset) = self.presets.iter().find(|preset| preset.id == id).cloned() else {
            return;
        };
        self.state.picked_preset = Some(preset.id.clone());
        self.chosen_preset.replace(self.state.picked_preset.clone());
        let mut left_off = Vec::new();
        let mut members = Vec::new();
        // A phone's recall leaves the members that ask for a code off (S257).
        for member in preset.members.iter().filter(|m| !keep_off.contains(&m.key)) {
            if let Some(hidden) = self.state.hidden.iter().find(|h| h.id == member.key) {
                left_off.push((hidden.name.clone(), PresetLeftOff::Hidden));
            } else if self.state.speaker(&member.key).is_some() {
                members.push((member.key.clone(), member.volume));
            } else {
                let name = self
                    .state
                    .absent_member(&member.key)
                    .map_or_else(|| member.key.clone(), |absent| absent.name.clone());
                left_off.push((name, PresetLeftOff::NotFound));
            }
        }
        let nothing_changed = members.is_empty();
        if !nothing_changed {
            for speaker in &mut self.state.speakers {
                if !members.iter().any(|(key, _)| *key == speaker.id) {
                    speaker.enabled = false;
                }
            }
            // As its own switch does, so one that asks for a code asks.
            for (key, _) in &members {
                if self
                    .state
                    .speaker(key)
                    .is_some_and(|speaker| !speaker.enabled)
                {
                    self.set_speaker_enabled(key, true);
                }
            }
            for (key, volume) in members {
                if let (Some(speaker), Some(volume)) = (self.speaker_mut(&key), volume) {
                    speaker.volume = volume;
                }
            }
            self.zones_mut(|zones| {
                let volumes: Vec<(String, f64)> =
                    policy_presets::recall_zone_volumes(&preset, zones)
                        .into_iter()
                        .map(|(zone, volume)| (zone.to_owned(), volume))
                        .collect();
                for (zone, volume) in volumes {
                    zones.set_volume(&zone, volume);
                }
            });
            if let Some(master) = policy_presets::recall_master(&preset, self.state.master.model())
            {
                self.state.master_volume = master;
            }
            self.state.equalizer.gains_db = preset.gains_db;
            self.state.running = true;
        }
        match preset_notice(&preset.name, left_off, nothing_changed) {
            Some(message) => {
                self.post(PRESETS, message, "09.41");
                self.preset_notice = Some(preset.id);
            }
            None => {
                self.state.notices.retain(|n| n.subject != PRESETS);
                self.preset_notice = None;
            }
        }
    }

    fn set_equalizer_curves(&mut self, curves: Vec<UserCurve>) {
        self.state.equalizer_curves = eq::sanitized_curves(curves);
    }

    fn dismiss_notice(&mut self, id: u64) {
        self.state.notices.retain(|n| n.id != id);
    }

    #[cfg(test)]
    fn renumber_master(&mut self, volume: f64) {
        self.state.master_volume = volume;
        self.state.master.epoch += 1;
    }
    #[cfg(test)]
    fn dismiss_all_notices(&mut self) {
        self.state.notices.clear();
    }

    fn refresh_devices(&mut self) {
        self.refreshes.set(self.refreshes.get() + 1);
    }

    /// As Windows would report it once the level is written.
    fn set_system_volume(&mut self, id: &str, level: f64) -> bool {
        if self.refuses_system_volume {
            return false;
        }
        if let Some(volume) = self
            .speaker_mut(id)
            .and_then(|speaker| speaker.system_volume.as_mut())
        {
            volume.volume = Some(level);
        }
        true
    }

    /// As Windows would report it once the fix is written.
    fn fix_device_volume(&mut self, id: &str) {
        if let Some(speaker) = self.speaker_mut(id) {
            speaker.device_volume = None;
        }
    }

    fn submit_password(&mut self, id: &str, password: &str) {
        if !password.is_empty() && self.state.password_prompt.take().is_some() {
            self.set_speaker_enabled(id, true);
        }
    }

    fn cancel_password(&mut self, id: &str) {
        self.state.password_prompt = None;
        self.set_speaker_enabled(id, false);
    }
}

/// The curve the equalizer picker shows: `chosen`, the curve last picked or
/// saved, while it has the current gains; else the first saved curve, then
/// the first preset, with them (spec S270).
pub fn shown_curve(state: &AppState, chosen: Option<CurveMatch>) -> Option<CurveMatch> {
    let gains_db = |curve| match curve {
        CurveMatch::Preset(index) => eq::PRESETS.get(index).map(|p| p.gains_db),
        CurveMatch::User(index) => state.equalizer_curves.get(index).map(|c| c.gains_db),
    };
    chosen
        .filter(|&curve| gains_db(curve) == Some(state.equalizer.gains_db))
        .or_else(|| eq::matching_curve(&state.equalizer.gains_db, &state.equalizer_curves))
}

/// `curve`'s entry in the picker, presets first; -1 for none ("Custom").
pub fn picker_index(curve: Option<CurveMatch>) -> i32 {
    let index = match curve {
        Some(CurveMatch::Preset(index)) => index,
        Some(CurveMatch::User(index)) => eq::PRESETS.len() + index,
        None => return -1,
    };
    i32::try_from(index).unwrap_or(-1)
}

/// The picker's entry `index` as a curve, presets first.
pub fn picked_curve(index: i32, saved: usize) -> Option<CurveMatch> {
    let index = usize::try_from(index).ok()?;
    match index.checked_sub(eq::PRESETS.len()) {
        None => Some(CurveMatch::Preset(index)),
        Some(user) if user < saved => Some(CurveMatch::User(user)),
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: S220
    #[test]
    fn a_delay_field_takes_digits_after_one_leading_sign_and_blocks_the_rest() {
        for typed in ["", "+", "-", "150", "+150", "\u{2212}250", "-25"] {
            assert_eq!(delay_field_text(typed), Some(typed), "{typed:?}");
        }
        for typed in ["1a2", "15x", "1-2", "--5", "1.5", "1,5", " 7", "\u{2212}2x"] {
            assert_eq!(delay_field_text(typed), None, "{typed:?}");
        }
    }

    fn frame(x: i32, width: f64, maximized: bool) -> WindowFrame {
        WindowFrame {
            x,
            y: 40,
            width,
            height: 700.0,
            maximized,
        }
    }

    #[test]
    fn a_maximized_window_keeps_its_last_normal_frame_marked_maximized() {
        let normal = frame(100, 1000.0, false);
        let maximized = MainWindowShows::Maximized(frame(-8, 1920.0, false));
        assert_eq!(
            frame_to_keep(maximized, Some(normal)),
            Some(frame(100, 1000.0, true))
        );
        // Maximized before any normal frame was kept: its own frame.
        assert_eq!(
            frame_to_keep(maximized, None),
            Some(frame(-8, 1920.0, true))
        );
        // Back to normal, the flag goes.
        let shows = MainWindowShows::Normal(frame(120, 1100.0, false));
        assert_eq!(
            frame_to_keep(shows, Some(frame(100, 1000.0, true))),
            Some(frame(120, 1100.0, false))
        );
        // Hidden or minimized: what was kept stays.
        let kept = Some(frame(100, 1000.0, true));
        assert_eq!(frame_to_keep(MainWindowShows::Not, kept), kept);
    }

    #[test]
    fn the_live_input_note_shows_only_while_an_input_plays_through_airplay() {
        let mut state = MockBackend::new().snapshot();
        let airplay = |s: &Speaker| matches!(s.kind, SpeakerKind::AirPlay | SpeakerKind::AirPlay2);
        for speaker in &mut state.speakers {
            speaker.enabled = !airplay(speaker);
        }
        state.source_id = "input:line".to_owned();
        state.airplay_delay_ms = Some(1750.0);
        assert_eq!(
            state.live_input_airplay_wait(),
            None,
            "no AirPlay speaker is on"
        );

        let first = state
            .speakers
            .iter()
            .position(airplay)
            .expect("an AirPlay speaker");
        state.speakers[first].enabled = true;
        assert_eq!(
            state.live_input_airplay_wait(),
            Some(AirPlayWait::Tenths(18))
        );
        state.airplay_delay_ms = None;
        assert_eq!(state.live_input_airplay_wait(), Some(AirPlayWait::Unknown));

        for other in ["system", "app:player"] {
            state.source_id = other.to_owned();
            assert_eq!(state.live_input_airplay_wait(), None, "{other}");
        }
    }

    #[test]
    fn the_flyout_says_so_when_only_connected_speakers_are_hidden() {
        let mut backend = MockBackend::new();
        backend.add_zone("zone:1", "Zone 1", &[]);
        let connected: Vec<String> = backend
            .snapshot()
            .speakers
            .iter()
            .filter(|s| !s.kind.is_this_pc())
            .map(|s| s.id.clone())
            .collect();
        for id in &connected {
            backend.hide_speaker(id, "AirPlay");
        }
        let state = backend.snapshot();
        assert!(!state.connected_all_hidden(), "a zone is still listed");
        backend.delete_zone("zone:1");
        let state = backend.snapshot();
        assert!(state.connected_all_hidden());
        assert!(!state.all_hidden(), "the PC's own speakers are listed");

        backend.unhide_speaker(&connected[0]);
        assert!(!backend.snapshot().connected_all_hidden());
        let mut only_this_pc = MockBackend::new();
        only_this_pc.hide_speaker("local:headphones", "Headphones");
        assert!(!only_this_pc.snapshot().connected_all_hidden());
    }

    #[test]
    fn a_speaker_plays_only_while_streaming() {
        assert_eq!(SpeakerState::new(false, true), SpeakerState::Off);
        assert_eq!(SpeakerState::new(true, false), SpeakerState::WillPlay);
        assert_eq!(SpeakerState::new(true, true), SpeakerState::Playing);
        assert!(SpeakerState::WillPlay.click_turns_on());
        assert!(!SpeakerState::Playing.click_turns_on());
    }

    #[test]
    fn a_speaker_on_that_cant_play_waits_instead_of_playing() {
        let mut backend = MockBackend::new();
        backend.set_running(true);
        let mut state = backend.snapshot();
        let mut kitchen = state.speaker("airplay:kitchen").unwrap().clone();
        kitchen.waiting = Some(Waiting::Reconnecting);
        assert_eq!(
            state.speaker_state(&kitchen),
            SpeakerState::Waiting(Waiting::Reconnecting)
        );
        assert!(
            !SpeakerState::Waiting(Waiting::ForDevice).click_turns_on(),
            "it is on, so a click turns it off"
        );
        // Without streaming it just plays once streaming starts; off is off.
        state.running = false;
        assert_eq!(state.speaker_state(&kitchen), SpeakerState::WillPlay);
        state.running = true;
        kitchen.enabled = false;
        assert_eq!(state.speaker_state(&kitchen), SpeakerState::Off);
    }

    // covers: S223
    #[test]
    fn a_code_prompt_shows_on_the_row_with_streaming_off() {
        let mut state = MockBackend::new().snapshot();
        state.running = false;
        let mut kitchen = state.speaker("airplay:kitchen").unwrap().clone();
        for waiting in [Waiting::ForPassword, Waiting::ForPin] {
            kitchen.waiting = Some(waiting);
            assert_eq!(
                state.speaker_state(&kitchen),
                SpeakerState::Waiting(waiting),
                "the Mac row note names the prompt whether or not it streams"
            );
        }
        kitchen.waiting = Some(Waiting::Reconnecting);
        assert_eq!(state.speaker_state(&kitchen), SpeakerState::WillPlay);
    }

    // covers: S257
    #[test]
    fn a_row_click_turns_off_a_will_play_speaker_that_cant_be_switched_on() {
        let mut state = MockBackend::new().snapshot();
        state.running = false;
        let mut kitchen = state.speaker("airplay:kitchen").unwrap().clone();
        for (availability, enabled, turns_on) in [
            (Availability::Unsupported, true, false),
            (Availability::AirPlay2NotYet, true, false),
            (Availability::Pairing, true, false),
            (Availability::WaitingToPair, true, false),
            (Availability::PairingNotYet, true, false),
            (Availability::Open, true, true),
            (Availability::NeedsCode, true, true),
            (Availability::Unsupported, false, true),
        ] {
            kitchen.availability = availability;
            kitchen.enabled = enabled;
            assert_eq!(
                state.row_click_turns_on(&kitchen),
                turns_on,
                "{availability:?}, on: {enabled}"
            );
        }
    }

    // covers: S381
    #[test]
    fn this_pc_comes_first_then_the_rest_by_name() {
        let state = MockBackend::new().snapshot();
        let (this_pc, connected) = state.layout();
        let names = |list: &[&Speaker]| list.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&this_pc), ["Speakers", "Headphones"]);
        assert_eq!(
            names(&connected),
            [
                "Bedroom",
                "Desk Speaker",
                "Headset",
                "Kitchen",
                "Living Room"
            ]
        );
    }

    // covers: S152
    #[test]
    fn connected_speakers_sort_numbers_by_value() {
        let mut state = MockBackend::new().snapshot();
        let mut others = state.speakers.iter_mut().filter(|s| !s.kind.is_this_pc());
        others.next().unwrap().name = "Room 10".into();
        others.next().unwrap().name = "Room 2".into();
        let (_, connected) = state.layout();
        let rooms: Vec<&str> = connected
            .iter()
            .map(|s| s.name.as_str())
            .filter(|name| name.starts_with("Room"))
            .collect();
        assert_eq!(rooms, ["Room 2", "Room 10"]);
    }

    // covers: S165
    #[test]
    fn a_built_in_output_and_sixteen_connected_speakers_are_all_listed_by_name() {
        let mut state = MockBackend::new().snapshot();
        let template = state.speakers[0].clone();
        let built_in = Speaker {
            kind: SpeakerKind::BuiltIn,
            ..template.clone()
        };
        state.speakers = (1..=16)
            .rev()
            .map(|n| Speaker {
                id: format!("speaker-{n}"),
                name: format!("Speaker {n}"),
                kind: if n % 2 == 0 {
                    SpeakerKind::Usb
                } else {
                    SpeakerKind::AirPlay
                },
                ..template.clone()
            })
            .chain([built_in])
            .collect();
        let (this_pc, connected) = state.layout();
        assert_eq!(this_pc.len(), 1);
        let names: Vec<&str> = connected.iter().map(|s| s.name.as_str()).collect();
        let expected: Vec<String> = (1..=16).map(|n| format!("Speaker {n}")).collect();
        assert_eq!(names, expected);
    }

    #[test]
    fn virtual_outputs_are_listed_only_when_shown_or_on() {
        let speaker = |kind, enabled| Speaker {
            id: "local:x".into(),
            name: "X".into(),
            system_name: "X".into(),
            kind,
            enabled,
            volume: 60.0,
            delay_ms: Some(0.0),
            auto_connect: false,
            availability: Availability::Open,
            paired: false,
            holds_password: false,
            holds_credentials: false,
            code_every_time: false,
            standby: false,
            refused_for_code: false,
            own_volume: None,
            device_volume: None,
            system_volume: None,
            waiting: None,
            cast: None,
            group: None,
            product: ProductKind::Unknown,
            mic_left_out: None,
            in_target: None,
        };
        assert!(!speaker(SpeakerKind::Virtual, false).is_listed(false));
        assert!(speaker(SpeakerKind::Virtual, false).is_listed(true));
        assert!(speaker(SpeakerKind::Virtual, true).is_listed(false));
        for kind in [
            SpeakerKind::BuiltIn,
            SpeakerKind::Usb,
            SpeakerKind::Bluetooth,
        ] {
            assert!(speaker(kind, false).is_listed(false), "{kind:?}");
        }
    }

    // covers: S119
    #[test]
    fn turning_a_speaker_on_starts_streaming() {
        let mut backend = MockBackend::new();
        backend.set_speaker_enabled("local:desk", true);
        let state = backend.snapshot();
        assert!(state.running);
        assert_eq!(
            state.speaker_state(state.speaker("local:desk").unwrap()),
            SpeakerState::Playing
        );
    }

    // covers: S246
    #[test]
    fn a_zone_is_on_when_all_its_present_members_are() {
        let mut backend = MockBackend::new();
        backend.add_zone(
            "zone:a",
            "Downstairs",
            &["airplay:kitchen", "airplay:living"],
        );
        let zone = backend.snapshot().zones[0].clone();
        assert_eq!(backend.snapshot().zone_state(&zone), SpeakerState::Off);
        backend.toggle_zone(&zone.id);
        let state = backend.snapshot();
        assert_eq!(state.zone_state(&zone), SpeakerState::Playing);
        backend.toggle_zone(&zone.id);
        let state = backend.snapshot();
        assert!(state.zone_members(&zone).all(|s| !s.enabled));
    }

    // covers: S246
    #[test]
    fn a_zone_waits_when_all_its_present_members_wait() {
        let mut backend = MockBackend::new();
        backend.add_zone(
            "zone:a",
            "Downstairs",
            &["airplay:kitchen", "airplay:living"],
        );
        let zone = backend.snapshot().zones[0].clone();
        backend.toggle_zone(&zone.id);
        let mut state = backend.snapshot();
        let wait = |state: &mut AppState, id: &str, waiting| {
            state
                .speakers
                .iter_mut()
                .find(|s| s.id == id)
                .unwrap()
                .waiting = waiting;
        };
        wait(&mut state, "airplay:kitchen", Some(Waiting::Reconnecting));
        assert_eq!(
            state.zone_state(&zone),
            SpeakerState::Playing,
            "one member still plays"
        );
        wait(&mut state, "airplay:living", Some(Waiting::Reconnecting));
        assert_eq!(
            state.zone_state(&zone),
            SpeakerState::Waiting(Waiting::Reconnecting),
            "every present member waits"
        );
        state.speakers.retain(|s| s.id != "airplay:living");
        assert_eq!(
            state.zone_state(&zone),
            SpeakerState::Waiting(Waiting::Reconnecting),
            "a member that went doesn't count"
        );
        assert!(
            !state.zone_state(&zone).click_turns_on(),
            "a click turns a waiting zone off"
        );
        state.running = false;
        assert_eq!(state.zone_state(&zone), SpeakerState::WillPlay);
    }

    #[test]
    fn only_notices_that_report_a_change_show_the_info_glyph() {
        assert!(NoticeMessage::GroupsBecameZones.reports_a_change());
        // As on the Mac (AppDelegate+Outputs.swift:156).
        for master in [
            NoticeMessage::MasterLowerNumber {
                before: 64,
                now: 38,
            },
            NoticeMessage::MasterStartsMuted,
            NoticeMessage::MasterStartsAtZero,
        ] {
            assert!(master.reports_a_change(), "{master:?}");
        }
        assert!(
            NoticeMessage::SourceSwitched {
                source: SourceName::Named("Spotify".into()),
                started: true,
            }
            .reports_a_change()
        );
        assert!(
            !NoticeMessage::SpeakerFailed {
                speaker: "Den".into()
            }
            .reports_a_change()
        );
        assert!(!NoticeMessage::AirPlayStopped.reports_a_change());
    }

    // covers: S360
    #[test]
    fn a_zone_counts_its_members_but_the_hidden_ones() {
        let state = MockBackend::zones_preview().snapshot();
        let living = &state.zones[0];
        assert_eq!(
            state.zone_counts(living),
            ZoneCounts {
                total: 5,
                present: 4,
                in_pair: 0,
                on: 2,
                waiting: 1
            },
            "Den is hidden; the home theater isn't found yet"
        );
        let office = &state.zones[2];
        assert_eq!(state.zone_counts(office), ZoneCounts::default());
    }

    // covers: S256
    #[test]
    fn the_web_remote_counts_a_hidden_zone_member_nowhere() {
        let mut mock = MockBackend::zones_preview();
        mock.hide_speaker("airplay:kitchen", "AirPlay");
        let page = crate::remote::snapshot(
            &mock.snapshot(),
            |_| true,
            None,
            "Desk PC",
            &crate::remote::tests::Text,
        );
        let living = &page.zones[0];
        assert_eq!(
            living.members,
            ["airplay:pair", "cc:attic", "local:desk"],
            "Den and Kitchen are hidden; the home theater isn't found yet"
        );
        assert_eq!(
            (living.counts.on, living.counts.total, living.counts.all),
            (1, 3, 4),
            "Kitchen was on"
        );
        assert!(page.speaker("airplay:kitchen").is_none());
    }

    // covers: S255
    #[test]
    fn calibrate_zone_is_offered_while_a_member_is_here_and_no_calibration_holds_the_outputs() {
        let mut state = MockBackend::zones_preview().snapshot();
        let (living, office) = (state.zones[0].clone(), state.zones[2].clone());
        assert!(state.offers_zone_run(&living));
        assert!(
            !state.offers_zone_run(&office),
            "none of its members is here"
        );
        state.calibration.busy = true;
        assert!(
            !state.offers_zone_run(&living),
            "a start would do nothing while a calibration holds the outputs"
        );
    }

    // covers: S255
    #[test]
    fn calibrate_zone_is_not_offered_when_every_member_plays_through_a_pair() {
        let mut state = MockBackend::zones_preview().snapshot();
        let upstairs = state.zones[1].clone();
        let target = state
            .speaker("airplay:left")
            .and_then(|s| s.in_target.clone());
        assert!(state.offers_zone_run(&upstairs));
        let bedroom = state
            .speakers
            .iter_mut()
            .find(|s| s.id == "airplay:bedroom")
            .expect("the preview lists Bedroom");
        bedroom.in_target = target;
        assert!(
            !state.offers_zone_run(&upstairs),
            "a member that plays as part of a pair is left out of the run"
        );
    }

    // covers: S246
    #[test]
    fn a_zone_with_a_cast_member_is_on_with_one_cast_speaker() {
        let mut backend = MockBackend::new();
        backend.add_speaker(Speaker {
            id: "cc:attic".into(),
            kind: SpeakerKind::Cast,
            enabled: false,
            ..backend.snapshot().speakers[3].clone()
        });
        backend.add_speaker(Speaker {
            id: "cc:porch".into(),
            kind: SpeakerKind::Cast,
            enabled: false,
            ..backend.snapshot().speakers[3].clone()
        });
        backend.add_zone(
            "zone:a",
            "Garden",
            &["airplay:bedroom", "cc:attic", "cc:porch"],
        );
        backend.toggle_zone("zone:a");
        let state = backend.snapshot();
        let on: Vec<&str> = state
            .speakers
            .iter()
            .filter(|s| s.enabled && state.zone_of(&s.id).is_some())
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(on, ["airplay:bedroom", "cc:attic"]);
        assert_eq!(state.zone_state(&state.zones[0]), SpeakerState::Playing);
    }

    // covers: S246
    #[test]
    fn a_zone_click_passes_over_a_taken_over_cast_member_like_the_adapter() {
        let mut backend = MockBackend::new();
        for id in ["cc:attic", "cc:porch"] {
            backend.add_speaker(Speaker {
                id: id.into(),
                kind: SpeakerKind::Cast,
                enabled: false,
                cast: Some(CastRow {
                    state: CastState::Idle,
                    muted: false,
                    volume_fixed: false,
                    volume_step: 1.0,
                    group: None,
                    added_by_address: false,
                    offline: false,
                    taken_over: id == "cc:attic",
                }),
                ..backend.snapshot().speakers[3].clone()
            });
        }
        backend.add_zone(
            "zone:a",
            "Garden",
            &["airplay:bedroom", "cc:attic", "cc:porch"],
        );
        backend.toggle_zone("zone:a");
        let state = backend.snapshot();
        let on: Vec<&str> = state
            .speakers
            .iter()
            .filter(|s| s.enabled && state.zone_of(&s.id).is_some())
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(on, ["airplay:bedroom", "cc:porch"]);
    }

    // covers: S246
    #[test]
    fn a_cast_member_left_off_counts_toward_neither_in_the_zone_header() {
        let mut backend = MockBackend::new();
        let cast = Speaker {
            kind: SpeakerKind::Cast,
            enabled: false,
            ..backend.snapshot().speakers[3].clone()
        };
        backend.add_speaker(Speaker {
            id: "cc:kitchen".into(),
            ..cast.clone()
        });
        backend.add_speaker(Speaker {
            id: "cc:living".into(),
            enabled: true,
            ..cast
        });
        backend.add_zone("zone:a", "Kitchen", &["local:speakers", "cc:kitchen"]);
        backend.set_speaker_enabled("local:speakers", true);
        let state = backend.snapshot();
        assert_eq!(
            state.zone_state(&state.zones[0]),
            SpeakerState::Playing,
            "another Cast speaker plays"
        );
        backend.set_speaker_enabled("cc:living", false);
        backend.speaker_mut("cc:kitchen").unwrap().cast = Some(CastRow {
            state: CastState::Idle,
            muted: false,
            volume_fixed: false,
            volume_step: 1.0,
            group: None,
            added_by_address: false,
            offline: true,
            taken_over: false,
        });
        let state = backend.snapshot();
        assert_eq!(
            state.zone_state(&state.zones[0]),
            SpeakerState::Playing,
            "an offline Cast member"
        );
        if let Some(cast) = backend.speaker_mut("cc:kitchen").unwrap().cast.as_mut() {
            cast.offline = false;
            cast.taken_over = true;
        }
        let state = backend.snapshot();
        assert_eq!(
            state.zone_state(&state.zones[0]),
            SpeakerState::Playing,
            "a Cast member another app took over"
        );
    }

    // covers: S245
    #[test]
    fn a_new_zone_needs_a_speaker_that_is_on_and_takes_it_from_its_zone() {
        let mut backend = MockBackend::new();
        backend.add_zone("zone:a", "Desk", &["local:desk"]);
        for id in ["local:speakers", "airplay:kitchen"] {
            backend.set_speaker_enabled(id, false);
        }
        assert_eq!(backend.new_zone("Office"), Err(ZoneError::NoActiveSpeakers));
        backend.set_speaker_enabled("local:desk", true);
        assert_eq!(backend.new_zone(" Office "), Ok(()));
        let state = backend.snapshot();
        let zone = state.zones.last().cloned().unwrap();
        assert_eq!(zone.name, "Office");
        assert_eq!(zone.members, ["local:desk"]);
        assert!(state.zones[0].members.is_empty(), "the empty zone stays");
    }

    #[test]
    fn a_zone_member_keeps_a_compact_row_after_its_sections_full_rows() {
        let mut backend = MockBackend::new();
        backend.add_zone(
            "zone:a",
            "Upstairs",
            &["airplay:bedroom", "local:headphones"],
        );
        let state = backend.snapshot();
        let (this_pc, connected) = state.layout();
        let ids = |rows: &[&Speaker]| rows.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        let (full, zoned) = state.split_zoned(this_pc);
        assert_eq!(ids(&full), ["local:speakers"]);
        let zoned: Vec<(&str, &str)> = zoned
            .iter()
            .map(|(s, zone)| (s.id.as_str(), zone.name.as_str()))
            .collect();
        assert_eq!(zoned, [("local:headphones", "Upstairs")]);
        let (full, zoned) = state.split_zoned(connected);
        assert!(!ids(&full).contains(&"airplay:bedroom".to_owned()));
        assert_eq!(zoned.len(), 1);
        assert_eq!(zoned[0].0.id, "airplay:bedroom");
    }

    #[test]
    fn the_compact_rows_group_by_zone_in_the_order_of_each_zones_first_row() {
        let mut backend = MockBackend::new();
        backend.add_zone("zone:a", "Upstairs", &["airplay:bedroom", "airplay:living"]);
        backend.add_zone("zone:b", "Downstairs", &["airplay:kitchen"]);
        let state = backend.snapshot();
        let (_, connected) = state.layout();
        let (_, zoned) = state.split_zoned(connected);
        let ids: Vec<&str> = zoned.iter().map(|(s, _)| s.id.as_str()).collect();
        assert_eq!(
            ids,
            ["airplay:bedroom", "airplay:living", "airplay:kitchen"]
        );
    }

    // covers: S246
    #[test]
    fn only_this_speaker_turns_the_zones_others_off_and_keeps_them_in_it() {
        let mut backend = MockBackend::new();
        backend.add_zone(
            "zone:a",
            "Living",
            &["airplay:kitchen", "local:speakers", "local:desk", "gone"],
        );
        backend.set_speaker_enabled("local:bt", true);
        backend.only_this_speaker("local:desk");
        let state = backend.snapshot();
        let on = |id: &str| state.speaker(id).is_some_and(|s| s.enabled);
        assert!(on("local:desk"), "it plays");
        assert!(!on("airplay:kitchen") && !on("local:speakers"));
        assert!(on("local:bt"), "a speaker in no zone stays on");
        assert_eq!(
            state.zones[0].members,
            ["airplay:kitchen", "local:speakers", "local:desk", "gone"],
            "nobody leaves the zone"
        );
        backend.only_this_speaker("local:bt");
        assert!(
            backend.snapshot().speaker("local:bt").unwrap().enabled,
            "no zone: nothing"
        );
    }

    // covers: S246
    #[test]
    fn only_this_speaker_leaves_hidden_members_alone() {
        let mut backend = MockBackend::new();
        backend.add_zone("zone:a", "Living", &["local:speakers", "local:desk"]);
        backend.set_speaker_enabled("local:speakers", true);
        let mut state = backend.snapshot();
        state.hidden.push(HiddenSpeaker {
            id: "local:speakers".into(),
            name: "Speakers".into(),
            kind_text: String::new(),
            present: Some(SpeakerKind::BuiltIn),
        });
        assert_eq!(
            state.only_this_steps("local:desk"),
            [("local:desk".to_owned(), true)]
        );
        assert!(state.only_this_steps("local:speakers").is_empty());
    }

    // covers: S246
    #[test]
    fn only_this_speaker_frees_the_cast_place_before_a_cast_member_comes_on() {
        let mut backend = MockBackend::new();
        let template = backend.snapshot().speakers[2].clone();
        for (id, name) in [("cc:attic", "Attic"), ("cc:den", "Den")] {
            backend.add_speaker(Speaker {
                id: id.into(),
                name: name.into(),
                kind: SpeakerKind::Cast,
                enabled: id == "cc:attic",
                ..template.clone()
            });
        }
        backend.add_zone(
            "zone:a",
            "Living",
            &["cc:attic", "local:speakers", "cc:den"],
        );
        let state = backend.snapshot();
        assert_eq!(
            state.only_this_steps("cc:den"),
            [
                ("cc:attic".to_owned(), false),
                ("cc:den".to_owned(), true),
                ("local:speakers".to_owned(), false),
            ]
        );
        assert_eq!(
            state.only_this_steps("local:speakers"),
            [("cc:attic".to_owned(), false)],
            "already on: only the others switch"
        );
    }

    // covers: S246
    #[test]
    fn only_this_speaker_on_an_offline_cast_member_that_is_on_still_switches_the_others() {
        let mut backend = MockBackend::new();
        let template = backend.snapshot().speakers[2].clone();
        backend.add_speaker(Speaker {
            id: "cc:den".into(),
            name: "Den".into(),
            kind: SpeakerKind::Cast,
            enabled: true,
            cast: Some(CastRow {
                state: CastState::Playing,
                muted: false,
                volume_fixed: false,
                volume_step: 1.0,
                group: None,
                added_by_address: true,
                offline: true,
                taken_over: false,
            }),
            ..template
        });
        backend.add_zone("zone:a", "Living", &["cc:den", "local:speakers"]);
        backend.set_speaker_enabled("local:speakers", true);
        assert_eq!(
            backend.snapshot().only_this_steps("cc:den"),
            [("local:speakers".to_owned(), false)]
        );
    }

    // covers: S247
    #[test]
    fn use_target_instead_puts_the_pair_in_its_members_place() {
        let mut backend = MockBackend::zones_preview();
        backend.use_target_instead("airplay:left");
        let state = backend.snapshot();
        assert_eq!(state.zones[1].members, ["airplay:bedroom", "airplay:pair"]);
        assert_eq!(
            state.zone_of("airplay:pair").map(|zone| zone.id.as_str()),
            Some("zone:upstairs"),
            "the pair leaves the zone it was in"
        );
    }

    #[test]
    fn delays_are_whole_milliseconds_within_the_limit() {
        assert_eq!(parse_delay_ms("120"), Some(120.0));
        assert_eq!(parse_delay_ms(" 99,6 "), Some(100.0));
        assert_eq!(parse_delay_ms("-5"), Some(-5.0));
        assert_eq!(parse_delay_ms("999999"), Some(MAX_DELAY_MS));
        assert_eq!(parse_delay_ms(""), None);
        assert_eq!(parse_delay_ms("12a"), None);
        assert_eq!(parse_delay_ms("inf"), None);
        let mut backend = MockBackend::new();
        backend.set_speaker_delay("airplay:kitchen", 50.0);
        let state = backend.snapshot();
        assert_eq!(state.speaker("airplay:kitchen").unwrap().delay_ms, None);
    }

    // covers: S175, S181
    #[test]
    fn an_offset_takes_a_leading_plus_or_minus_and_other_text_is_ignored() {
        assert_eq!(parse_delay_ms("+150"), Some(150.0));
        assert_eq!(parse_delay_ms("−250"), Some(-250.0));
        assert_eq!(parse_delay_ms("-250"), Some(-250.0));
        assert_eq!(parse_delay_ms(" −99,6 "), Some(-100.0));
        assert_eq!(parse_delay_ms("−3000"), Some(-2000.0), "clamped");
        assert_eq!(parse_delay_ms("+"), None);
        assert_eq!(parse_delay_ms("−"), None);
        assert_eq!(parse_delay_ms("+-5"), None);
        assert_eq!(parse_delay_ms("1−2"), None);
        assert_eq!(clamp_delay_ms(-2400.0), -2000.0);
        assert_eq!(clamp_delay_ms(25_000.0), 20_000.0);
    }

    // covers: S153
    #[test]
    fn a_newer_notice_about_the_same_subject_replaces_the_older_one() {
        let quit = |source: &str| NoticeMessage::SourceQuit {
            source: SourceName::Named(source.into()),
        };
        let mut backend = MockBackend::new();
        backend.post("source", quit("first"), "09.40");
        backend.post("start", NoticeMessage::NoSpeaker, "09.41");
        backend.post("source", quit("second"), "09.42");
        let messages: Vec<_> = backend
            .snapshot()
            .notices
            .iter()
            .map(|n| n.message.clone())
            .collect();
        assert_eq!(messages, [quit("second"), NoticeMessage::NoSpeaker]);
        for n in 0..10 {
            backend.post(&format!("s{n}"), NoticeMessage::CaptureLost, "09.43");
        }
        assert_eq!(backend.snapshot().notices.len(), NOTICE_CAPACITY);
    }

    // covers: S33
    #[test]
    fn the_equalizer_is_quantized_and_matches_presets() {
        let mut backend = MockBackend::new();
        assert_eq!(
            shown_curve(&backend.snapshot(), None),
            Some(CurveMatch::Preset(0))
        );
        let mut settings = EqSettings::default();
        settings.gains_db[0] = 3.3;
        backend.set_equalizer(settings);
        assert_eq!(backend.snapshot().equalizer.gains_db[0], 3.5);
        assert_eq!(shown_curve(&backend.snapshot(), None), None);
        assert_eq!(picker_index(None), -1, "Custom is not an entry");
    }

    // covers: S270
    #[test]
    fn the_picker_lists_the_presets_then_the_saved_curves() {
        let mut backend = MockBackend::new();
        let mut gains = [0.0; eq::BAND_COUNT];
        gains[3] = 2.5;
        backend.set_equalizer_curves(vec![
            UserCurve {
                name: "Desk".into(),
                gains_db: gains,
            },
            UserCurve {
                name: "desk".into(),
                gains_db: [1.0; eq::BAND_COUNT],
            },
        ]);
        let state = backend.snapshot();
        assert_eq!(state.equalizer_curves.len(), 1, "a name is kept once");
        backend.set_equalizer(EqSettings {
            enabled: true,
            preamp_db: -4.0,
            gains_db: gains,
        });
        let shown = shown_curve(&backend.snapshot(), None);
        assert_eq!(shown, Some(CurveMatch::User(0)), "the preamp never counts");
        let index = picker_index(shown);
        assert_eq!(index, i32::try_from(eq::PRESETS.len()).unwrap());
        assert_eq!(picked_curve(index, 1), shown);
        assert_eq!(picked_curve(0, 1), Some(CurveMatch::Preset(0)));
        assert_eq!(picked_curve(index + 1, 1), None);
        assert_eq!(picked_curve(-1, 1), None);
    }

    // covers: S270
    #[test]
    fn a_saved_flat_curve_shows_by_the_name_the_user_gave_it() {
        let mut backend = MockBackend::new();
        backend.set_equalizer_curves(vec![UserCurve {
            name: "Netral".into(),
            gains_db: [0.0; eq::BAND_COUNT],
        }]);
        backend.set_equalizer(EqSettings::default());
        let state = backend.snapshot();
        assert_eq!(shown_curve(&state, None), Some(CurveMatch::User(0)));
        assert_eq!(
            shown_curve(&state, Some(CurveMatch::Preset(0))),
            Some(CurveMatch::Preset(0)),
            "Reset shows Flat"
        );
    }

    // covers: S270
    #[test]
    fn a_picked_saved_curve_shows_beside_a_curve_with_the_same_gains() {
        let rock = eq::PRESETS.iter().position(|p| p.id == "rock").unwrap();
        let gains_db = eq::PRESETS[rock].gains_db;
        let mut backend = MockBackend::new();
        backend.set_equalizer_curves(vec![
            UserCurve {
                name: "Mine".into(),
                gains_db,
            },
            UserCurve {
                name: "Twin".into(),
                gains_db,
            },
        ]);
        backend.set_equalizer(EqSettings {
            enabled: true,
            preamp_db: 0.0,
            gains_db,
        });
        let state = backend.snapshot();
        assert_eq!(shown_curve(&state, None), Some(CurveMatch::User(0)));
        for picked in [
            CurveMatch::User(0),
            CurveMatch::User(1),
            CurveMatch::Preset(rock),
        ] {
            assert_eq!(shown_curve(&state, Some(picked)), Some(picked));
        }
        let mut moved = gains_db;
        moved[0] += 1.0;
        backend.set_equalizer(EqSettings {
            enabled: true,
            preamp_db: 0.0,
            gains_db: moved,
        });
        let state = backend.snapshot();
        assert_eq!(shown_curve(&state, Some(CurveMatch::User(0))), None);
    }

    #[test]
    fn the_presets_preview_reads_the_values_of_its_switch() {
        assert_eq!(
            PresetsPreview::from_value("list"),
            Some(PresetsPreview::List)
        );
        assert_eq!(
            PresetsPreview::from_value("left-off"),
            Some(PresetsPreview::LeftOff)
        );
        assert_eq!(
            PresetsPreview::from_value("empty"),
            Some(PresetsPreview::Empty)
        );
        for other in ["", "1", "List", "left_off"] {
            assert_eq!(PresetsPreview::from_value(other), None, "{other:?}");
        }
    }

    #[test]
    fn the_presets_preview_lists_three_presets_with_the_first_current() {
        let state = MockBackend::presets_preview(PresetsPreview::List).snapshot();
        let shown: Vec<(&str, bool)> = state
            .presets
            .iter()
            .map(|preset| (preset.name.as_str(), preset.current))
            .collect();
        assert_eq!(
            shown,
            [
                ("Evening", true),
                ("Movie Night", false),
                ("Whole House", false)
            ]
        );
        assert!(state.running);
        assert!(state.notices.is_empty());
    }

    #[test]
    fn the_left_off_preview_names_the_hidden_speaker_and_the_one_not_found() {
        let state = MockBackend::presets_preview(PresetsPreview::LeftOff).snapshot();
        assert_eq!(state.presets.len(), 3);
        let notices: Vec<&NoticeMessage> = state.notices.iter().map(|n| &n.message).collect();
        assert_eq!(
            notices,
            [&NoticeMessage::PresetLeftOff {
                preset: "Whole House".into(),
                left_off: vec![
                    ("Den".into(), PresetLeftOff::Hidden),
                    ("Patio".into(), PresetLeftOff::NotFound),
                ],
                nothing_changed: false,
            }]
        );
        assert!(
            state
                .zones
                .iter()
                .any(|zone| zone.members.iter().any(|m| m == "airplay:patio")),
            "Patio is a zone member not found, as the real adapter lists one"
        );
        assert!(state.absent_member("airplay:patio").is_some());
        for id in ["airplay:kitchen", "airplay:bedroom", "local:desk"] {
            assert!(state.speaker(id).is_some_and(|s| s.enabled), "{id} is on");
        }
    }

    #[test]
    fn the_empty_presets_preview_has_no_preset_and_no_notice() {
        let state = MockBackend::presets_preview(PresetsPreview::Empty).snapshot();
        assert!(state.presets.is_empty());
        assert!(state.notices.is_empty());
    }
}
